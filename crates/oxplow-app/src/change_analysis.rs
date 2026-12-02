//! The change-analysis producer: for one change (a commit, a turn, a request,
//! a range or the working tree) it diffs the two endpoints, analyzes the changed files
//! (function metrics, churn, imports, co-change) and stores the rows
//! behind `v_change*`, which the analytics pages read. See
//! `.context/semantic-layer.md` → "Change analysis".

use std::collections::{BTreeMap, BTreeSet};

use oxplow_db::{ChangeFileRow, ChangeFunctionRow, ChangeHunkRow, ChangeImportRow, ChangeResults};

use crate::code_analysis::{
    analyze_files, AnalyzeFileSpec, AnalyzeFunctionsResult, AnalyzedFunction,
};
use oxplow_domain::vcs::Revision;

/// Most files a change analyzes function-by-function (matching the old UI).
pub const MAX_ANALYZED_FILES: usize = 200;

/// One changed file, with its contents on each side (`None` = absent there).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChangedFile {
    pub path: String,
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    pub base: Option<String>,
    pub head: Option<String>,
    /// A working tree's file: its change is in the index.
    pub staged: Option<bool>,
    /// A working tree's file: git doesn't track it yet.
    pub untracked: Option<bool>,
}

/// What makes a test: the enabled extensions' conventions
/// (`test_conventions:`, [`crate::test_conventions`]) and the project's own
/// test-file globs (`testing.testPaths`), added to them.
#[derive(Clone, Default)]
pub struct TestPaths {
    conventions: std::sync::Arc<crate::test_conventions::TestConventions>,
    extra: Option<globset::GlobSet>,
}

impl TestPaths {
    /// The `conventions` and the globs of `testing.testPaths`. The config
    /// load rejects a bad glob; one that still reaches here (a config built
    /// in memory) is dropped rather than failing an analysis.
    pub fn from_config(
        conventions: std::sync::Arc<crate::test_conventions::TestConventions>,
        globs: &[String],
    ) -> Self {
        let mut set = globset::GlobSetBuilder::new();
        let mut any = false;
        for glob in globs {
            if let Ok(glob) = globset::GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
            {
                set.add(glob);
                any = true;
            }
        }
        Self {
            conventions,
            extra: any.then(|| set.build().ok()).flatten(),
        }
    }

    /// A test file by the conventions or the project's globs.
    pub fn is_test(&self, path: &str) -> bool {
        self.conventions.is_test_path(path)
            || self
                .extra
                .as_ref()
                .is_some_and(|set| set.is_match(path.replace('\\', "/")))
    }

    /// A test function: in a test file, named like one, or inside a test
    /// container (`mod tests`, `FooTest`, `foo.bar-test`).
    pub fn is_test_function(&self, path: &str, name: &str, container: &[String]) -> bool {
        self.is_test(path)
            || self.conventions.is_test_function_name(path, name)
            || container
                .iter()
                .any(|c| self.conventions.is_test_container(path, c))
    }

    /// Assertions and skips in `content`, a file at `path`.
    pub fn signals(&self, path: &str, content: &str) -> crate::test_conventions::TestSignals {
        self.conventions.count(path, content)
    }
}

/// True if a function is a test: in a test file, named like one, or inside
/// a test module/class.
pub fn is_test_function(path: &str, name: &str, container: &[String], tests: &TestPaths) -> bool {
    tests.is_test_function(path, name, container)
}

/// One function's base and head versions (either may be absent).
type BaseHead<'a> = (Option<&'a AnalyzedFunction>, Option<&'a AnalyzedFunction>);

/// Build the stored rows from the diff and the function analysis.
pub fn build_results(
    files: &[ChangedFile],
    analysis: &AnalyzeFunctionsResult,
    tests: &TestPaths,
) -> ChangeResults {
    // (path, symbol id) → (base, head): an overload or a same-named function
    // is its own entry.
    let mut index: BTreeMap<(String, String), BaseHead<'_>> = BTreeMap::new();
    for side in &analysis.sides {
        for f in &side.functions {
            let slot = index.entry((side.path.clone(), f.id.clone())).or_default();
            match side.side.as_str() {
                "base" if slot.0.is_none() => slot.0 = Some(f),
                "head" if slot.1.is_none() => slot.1 = Some(f),
                _ => {}
            }
        }
    }
    let churn_total: u32 = analysis
        .churn
        .iter()
        .flat_map(|c| &c.functions)
        .map(|f| f.added_lines + f.deleted_lines)
        .sum();
    let mut churn = BTreeMap::new();
    for c in &analysis.churn {
        for f in &c.functions {
            churn.insert((c.path.clone(), f.id.clone()), f);
        }
    }

    let mut functions = Vec::new();
    for ((path, key), (before, after)) in &index {
        let (status, sig, body) = match (before, after) {
            (None, Some(_)) => ("added", false, false),
            (Some(_), None) => ("deleted", false, false),
            (Some(b), Some(a)) => {
                let sig = b.parameter_count != a.parameter_count;
                let body = a.complexity != b.complexity || a.length != b.length;
                if !sig && !body {
                    continue;
                }
                ("modified", sig, body)
            }
            (None, None) => continue,
        };
        let f = after.or(*before).expect("one side exists");
        let c = churn.get(&(path.clone(), key.clone()));
        functions.push(ChangeFunctionRow {
            path: path.clone(),
            symbol_ref: oxplow_domain::uri::build::symbol_uri(path, key),
            container: f.container_path.join("::"),
            name: f.name.clone(),
            status: status.into(),
            signature_changed: sig,
            body_changed: body,
            start_line: f.start_line as i64,
            visibility: f.visibility.clone(),
            is_test: is_test_function(path, &f.name, &f.container_path, tests),
            complexity: Some(f.complexity),
            length: Some(f.length as i64),
            params_before: before.map(|b| b.parameter_count as i64),
            params_after: after.map(|a| a.parameter_count as i64),
            complexity_delta: before.zip(*after).map(|(b, a)| a.complexity - b.complexity),
            length_delta: before
                .zip(*after)
                .map(|(b, a)| a.length as i64 - b.length as i64),
            added_lines: c.map(|c| c.added_lines as i64),
            deleted_lines: c.map(|c| c.deleted_lines as i64),
            modified_lines: c.map(|c| c.modified_lines as i64),
            churn_share: c.map(|c| {
                if churn_total == 0 {
                    0.0
                } else {
                    (c.added_lines + c.deleted_lines) as f64 / churn_total as f64
                }
            }),
        });
    }

    let files = file_rows(files, tests);

    let mut imports = Vec::new();
    for d in &analysis.import_deltas {
        for (direction, edges) in [("added", &d.added), ("removed", &d.removed)] {
            for e in edges {
                imports.push(ChangeImportRow {
                    path: d.path.clone(),
                    module: e.module.clone(),
                    direction: direction.into(),
                    start_line: Some(e.start_line as i64),
                });
            }
        }
    }

    ChangeResults {
        files,
        functions,
        imports,
        test_files: Vec::new(),
        hunks: hunk_rows(analysis),
        // The caller knows which files it read.
        analyzed_files: 0,
    }
}

/// One row per changed range of every analysed file (at most
/// `MAX_ANALYZED_FILES`, the files the analysis read).
fn hunk_rows(analysis: &AnalyzeFunctionsResult) -> Vec<ChangeHunkRow> {
    analysis
        .hunks
        .iter()
        .flat_map(|f| {
            f.hunks.iter().map(|h| ChangeHunkRow {
                path: f.path.clone(),
                head_start: h.head_start.map(i64::from),
                head_end: h.head_end.map(i64::from),
                base_start: h.base_start.map(i64::from),
                base_end: h.base_end.map(i64::from),
                head_after: h.head_after.map(i64::from),
            })
        })
        .collect()
}

/// The stored row of each changed file: its status and line counts and
/// whether it's a test — what both stages write.
fn file_rows(files: &[ChangedFile], tests: &TestPaths) -> Vec<ChangeFileRow> {
    files
        .iter()
        .map(|f| ChangeFileRow {
            path: f.path.clone(),
            status: f.status.clone(),
            additions: f.additions,
            deletions: f.deletions,
            is_test: tests.is_test(&f.path),
            staged: f.staged,
            untracked: f.untracked,
        })
        .collect()
}

/// Test functions, assertions and skip markers on each side of every
/// analyzed file that is a test file or has tests on either side (Rust's
/// inline `mod tests` counts). Files with no tests on either side are left
/// out. `paths` lines up with the two content lists.
pub fn test_file_rows(
    paths: &[String],
    base: &[Option<String>],
    head: &[Option<String>],
    analysis: &AnalyzeFunctionsResult,
    tests: &TestPaths,
) -> Vec<oxplow_db::ChangeTestFileRow> {
    let tests_on = |path: &str, side: &str| -> i64 {
        analysis
            .sides
            .iter()
            .filter(|s| s.path == path && s.side == side)
            .flat_map(|s| s.functions.iter())
            .filter(|f| is_test_function(path, &f.name, &f.container_path, tests))
            .count() as i64
    };
    let signals = |path: &str, content: &Option<String>| {
        content
            .as_deref()
            .map(|c| tests.signals(path, c))
            .unwrap_or_default()
    };
    paths
        .iter()
        .zip(base.iter().zip(head.iter()))
        .filter_map(|(path, (b, h))| {
            let (tests_before, tests_after) = (tests_on(path, "base"), tests_on(path, "head"));
            if !tests.is_test(path) && tests_before == 0 && tests_after == 0 {
                return None;
            }
            let (before, after) = (signals(path, b), signals(path, h));
            Some(oxplow_db::ChangeTestFileRow {
                path: path.clone(),
                tests_before,
                tests_after,
                assertions_before: before.assertions,
                assertions_after: after.assertions,
                skips_before: before.skips,
                skips_after: after.skips,
            })
        })
        .collect()
}

/// Stored rows for the surprising files (normal ones are left out).
/// What to analyze.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ChangeTarget {
    /// The stream's uncommitted work: HEAD → the working tree.
    Working {
        #[serde(rename = "streamId")]
        stream_id: String,
    },
    /// One commit against its first parent. `stream_id` picks the repo
    /// (default: the primary stream's).
    Commit {
        sha: String,
        #[serde(rename = "streamId", default)]
        stream_id: Option<String>,
    },
    /// An agent turn: its start snapshot → its end snapshot, "what changed
    /// this turn" (P2.10). A turn still running has no end: `NotFound`.
    Turn {
        #[serde(rename = "turnId")]
        turn_id: String,
    },
    /// A request on one stream: from the last take at or before its first
    /// turn there started to where its last one ended ([`end_take`]; the
    /// working tree while one runs), limited to the files its
    /// turns changed (`v_turn_file`, claimed or sole). `stream_id`
    /// defaults to the stream of the request's first turn; a request can
    /// span streams, so it's keyed by both.
    Request {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "streamId", default)]
        stream_id: Option<String>,
    },
    /// Any two revisions, each spelled as a `rev` is (`working`,
    /// `snap:<id>`, `git:<rev>`); no base is the whole tree at `head`.
    /// Keyed `<base>..<head>` by the sides as resolved (a git side by its
    /// full sha). `stream_id` picks the repo (default: the primary
    /// stream's).
    Range {
        #[serde(rename = "streamId", default)]
        stream_id: Option<String>,
        #[serde(default)]
        base: Option<String>,
        head: String,
    },
}

/// The range a stored `range` change is of, for the consumer that keeps
/// those headed at the working tree current. `None` for any other kind.
pub fn range_target(row: &oxplow_db::ChangeRow) -> Option<ChangeTarget> {
    if row.kind != "range" {
        return None;
    }
    let (base, head) = row.target.split_once("..")?;
    Some(ChangeTarget::Range {
        stream_id: Some(oxplow_domain::StreamId::new(row.stream_id).to_string()),
        base: (!base.is_empty()).then(|| base.to_string()),
        head: head.to_string(),
    })
}

/// Which changes are being computed and the duplicate-scan queue.
#[derive(Default)]
pub struct ChangeAnalyzer {
    state: std::sync::Mutex<AnalyzerState>,
    /// Duplicate scans: one worker per change at a time.
    dup_queue: DupQueue,
}

/// One duplicate scan to run for a change.
pub(crate) struct DupJob {
    /// The analysis it belongs to (`change.events_to`): its findings are
    /// stored only if that's still the change's latest.
    events_to: i64,
    root: std::path::PathBuf,
    revision: Revision,
    changed: Vec<String>,
}

/// Coalesces duplicate scans: each parses the whole tree, so one runs at
/// a time across every change (a HEAD move or a turn's end analyzes the
/// working tree and each running request together), and the newest request for
/// a change replaces its queued one.
#[derive(Default)]
pub(crate) struct DupQueue {
    inner: std::sync::Mutex<DupQueueState>,
}

#[derive(Default)]
struct DupQueueState {
    running: bool,
    queued: std::collections::BTreeMap<i64, DupJob>,
}

impl DupQueue {
    /// Queue `job` for `change`. True when the caller must start the
    /// worker (none is running).
    fn submit(&self, change: i64, job: DupJob) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.queued.insert(change, job);
        !std::mem::replace(&mut st.running, true)
    }

    /// The worker's next job and its change; `None` ends the worker.
    fn next(&self) -> Option<(i64, DupJob)> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let next = st.queued.pop_first();
        if next.is_none() {
            st.running = false;
        }
        next
    }
}

/// Marks a change in flight; removed however the computation ends
/// (an error return, a dropped future), so it can't stick.
struct RunningGuard<'a> {
    state: &'a std::sync::Mutex<AnalyzerState>,
    id: i64,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            st.running.remove(&self.id);
        }
    }
}

#[derive(Default)]
struct AnalyzerState {
    running: std::collections::HashSet<i64>,
}

/// Hold change `id` as being analyzed, as a long deep analysis would — a
/// test's stand-in for one still running.
#[cfg(test)]
pub(crate) fn hold_running_for_tests(svc: &crate::Services, id: i64) {
    svc.change_analyzer.state.lock().unwrap().running.insert(id);
}

/// Analyze `target` if it hasn't been (or its head moved — a request
/// finished), store the results, and return the change. A working tree's
/// and a running request's analysis is kept current by the `change.analyze`
/// consumer ([`refresh_change`]); this reads it, computing it the first
/// time. While another call is computing the same change this returns it
/// with status `running`; its rows' commit announces the results
/// (`DatasetsChanged` on `v_change`).
pub async fn ensure_change(
    svc: &crate::Services,
    target: ChangeTarget,
) -> Result<oxplow_db::ChangeRow, oxplow_domain::DomainError> {
    analyze(svc, target, false).await
}

/// `target`'s change, made now because a query named it
/// (`crate::on_demand`): its row is stored before the query reads it, and
/// its analysis runs in the background when it has none for its head yet.
/// The analysis's commit announces `v_change*`, so what read the row reads
/// again. Only a `pending` row (or one whose head moved) starts one, so a
/// page re-reading on that announcement starts nothing more.
pub async fn request(
    svc: &std::sync::Arc<crate::Services>,
    target: ChangeTarget,
) -> Result<(), oxplow_domain::DomainError> {
    let (stream, kind, key, base, head) = resolve(svc, target.clone()).await?;
    let (row, moved) = svc
        .change_store
        .get_or_create(stream.value(), kind, &key, base.as_ref(), &head)
        .await?;
    if row.status == "pending" || moved {
        let svc = svc.clone();
        tokio::spawn(async move {
            if let Err(e) = ensure_change(&svc, target).await {
                tracing::warn!(?e, "analyzing a change a query named failed");
            }
        });
    }
    Ok(())
}

/// Recompute `target` now, however fresh it is (the `change.analyze`
/// consumer, as its stream moves). `Busy` while another computation of it
/// runs, so the consumer retries rather than losing the move.
pub async fn refresh_change(
    svc: &crate::Services,
    target: ChangeTarget,
) -> Result<oxplow_db::ChangeRow, oxplow_domain::DomainError> {
    analyze(svc, target, true).await
}

/// What `target` compares: its stream, kind and key, and its two
/// revisions.
/// Stage one: list `target`'s changed files — status and line
/// counts — and, for a working tree, git's operation in progress and how
/// many files conflict, and store them alone, stamped with what they saw.
/// Cheap: no file is parsed, so the `change.analyze` consumer runs it on
/// every move and the list (the Uncommitted panel's) stays current; the
/// deep analysis keeps its own freshness (`events_to`).
pub async fn refresh_files(
    svc: &crate::Services,
    target: ChangeTarget,
) -> Result<oxplow_db::ChangeRow, oxplow_domain::DomainError> {
    use oxplow_domain::DomainError;
    let (stream, kind, key, base, head) = resolve(svc, target).await?;
    let (row, _) = svc
        .change_store
        .get_or_create(stream.value(), kind, &key, base.as_ref(), &head)
        .await?;
    let root = svc
        .worktrees
        .resolve(Some(&stream.to_string()))
        .await
        .into_local_path();
    let events_to = events_to(svc).await?;
    let only = own_files(svc, kind, &key, stream).await?;
    // A working tree is also asked what git says of it: which of its files
    // are staged or untracked, how many conflict, what is in progress. That
    // also says which files to look at.
    let status = if kind == "working" {
        Some(status_with_renames_apart(svc, &root).await?)
    } else {
        None
    };
    let entries = match &status {
        Some(status) => {
            svc.trees
                .diff_from_status(&root, base.as_ref(), status)
                .await?
        }
        None => svc.trees.diff(&root, base.as_ref(), &head).await?,
    };
    let entries: Vec<_> = entries
        .into_iter()
        .filter(|e| only.as_ref().is_none_or(|own| own.contains(&e.path)))
        .collect();
    let rows = changed_rows(svc, entries, status.as_ref());
    let (conflicted, in_progress) = if let Some(status) = status {
        let conflicted = status
            .entries
            .iter()
            .filter(|e| e.status == oxplow_domain::vcs::FileStatus::Conflicted)
            .count() as i64;
        let op = status
            .in_progress
            .and_then(|op| serde_json::to_value(op).ok())
            .and_then(|v| v.as_str().map(str::to_string));
        (Some(conflicted), op)
    } else {
        (None, None)
    };
    svc.change_store
        .store_files(row.id, rows, events_to, conflicted, in_progress)
        .await?;
    svc.change_store
        .get(row.id)
        .await?
        .ok_or(DomainError::NotFound)
}

/// What git says of the working tree, with each end of a rename said on its
/// own: a rename hides that its new end is untracked, or which end is staged, and
/// the list shows a rename as a deletion and an addition.
async fn status_with_renames_apart(
    svc: &crate::Services,
    root: &std::path::Path,
) -> Result<oxplow_domain::vcs::WorkspaceStatus, oxplow_domain::DomainError> {
    use oxplow_domain::vcs::FileStatus;
    let mut status = svc.vcs.status(root).await?;
    let ends: Vec<String> = status
        .entries
        .iter()
        .filter(|e| e.status == FileStatus::Renamed)
        .map(|e| e.path.clone())
        .chain(status.moved.iter().cloned())
        .collect();
    if ends.is_empty() {
        return Ok(status);
    }
    let apart = svc.vcs.status_of(root, &ends).await?;
    status.entries.retain(|e| !ends.contains(&e.path));
    status.entries.extend(apart.entries);
    status.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(status)
}

/// `entries` as rows of `v_change_file`, with what `status` says of each.
fn changed_rows(
    svc: &crate::Services,
    entries: Vec<crate::trees::DiffEntry>,
    status: Option<&oxplow_domain::vcs::WorkspaceStatus>,
) -> Vec<ChangeFileRow> {
    let flags: std::collections::HashMap<&str, (bool, bool)> = status
        .iter()
        .flat_map(|s| s.entries.iter())
        .map(|e| {
            (
                e.path.as_str(),
                (
                    e.staged,
                    e.status == oxplow_domain::vcs::FileStatus::Untracked,
                ),
            )
        })
        .collect();
    let files: Vec<ChangedFile> = entries
        .into_iter()
        .map(|e| {
            let flag = status.is_some().then(|| {
                flags
                    .get(e.path.as_str())
                    .copied()
                    .unwrap_or((false, false))
            });
            ChangedFile {
                status: e.status.as_str().to_string(),
                additions: e.additions as i64,
                deletions: e.deletions as i64,
                base: None,
                head: None,
                staged: flag.map(|f| f.0),
                untracked: flag.map(|f| f.1),
                path: e.path,
            }
        })
        .collect();
    let cfg = svc.config.read().unwrap_or_else(|e| e.into_inner());
    file_rows(
        &files,
        &TestPaths::from_config(svc.test_conventions.current(), &cfg.testing.test_paths),
    )
}

/// [`refresh_files`] when only `paths` changed: their rows alone, at a cost that
/// follows them and not the tree. False when that can't be trusted and the whole
/// list is needed: there is no list yet, it was made against another base, or a
/// merge is under way (how many files conflict is a question for the whole
/// index). A range headed at the working tree has no status to name what is
/// under a folder, so a folder needs the whole list there.
pub async fn refresh_paths(
    svc: &crate::Services,
    target: ChangeTarget,
    paths: &BTreeSet<String>,
) -> Result<bool, oxplow_domain::DomainError> {
    let (stream, kind, key, base, head) = resolve(svc, target).await?;
    let (Some(Revision::Vcs { rev, .. }), Revision::Working) = (&base, &head) else {
        return Ok(false);
    };
    let Some(row) = svc.change_store.find(stream.value(), kind, &key).await? else {
        return Ok(false);
    };
    let (listed, conflicted, in_progress) = svc.change_store.list_state(row.id).await?;
    if !listed || row.base_revision != base {
        return Ok(false);
    }
    let root = svc
        .worktrees
        .resolve(Some(&stream.to_string()))
        .await
        .into_local_path();
    let events_to = events_to(svc).await?;
    let (status, looked_at) = if kind == "working" {
        if conflicted != 0 || in_progress {
            return Ok(false);
        }
        let asked: Vec<String> = paths.iter().cloned().collect();
        let status = svc.vcs.status_of(&root, &asked).await?;
        let conflicted = status
            .entries
            .iter()
            .any(|e| e.status == oxplow_domain::vcs::FileStatus::Conflicted);
        if status.in_progress.is_some() || conflicted {
            return Ok(false);
        }
        // A path that names a folder (one moved here, or from here) brings
        // what changed under it.
        let looked_at: BTreeSet<String> = paths
            .iter()
            .cloned()
            .chain(status.entries.iter().map(|e| e.path.clone()))
            .collect();
        (Some(status), looked_at)
    } else {
        for path in paths {
            let file = root.join(path);
            let gone_unknown =
                !file.exists() && svc.vcs.object_at(&root, rev, path).await?.is_none();
            if file.is_dir() || gone_unknown {
                return Ok(false);
            }
        }
        (None, paths.clone())
    };
    let entries = svc.trees.diff_paths(&root, rev, &looked_at).await?;
    let rows = changed_rows(svc, entries, status.as_ref());
    svc.change_store
        .store_path_files(row.id, looked_at.into_iter().collect(), rows, events_to)
        .await?;
    Ok(true)
}

async fn resolve(
    svc: &crate::Services,
    target: ChangeTarget,
) -> Result<
    (
        oxplow_domain::StreamId,
        &'static str,
        String,
        Option<Revision>,
        Revision,
    ),
    oxplow_domain::DomainError,
> {
    use oxplow_domain::stores::{StreamStore as _, ThreadStore as _};
    use oxplow_domain::DomainError;

    let invalid = |m: String| DomainError::Invalid(m);
    let primary_stream = || async {
        svc.stream_store
            .list()
            .await
            .ok()
            .and_then(|l| {
                l.into_iter()
                    .find(|s| s.kind == oxplow_domain::StreamKind::Primary)
            })
            .map(|s| s.id)
    };
    let vcs_rev = |rev: String| Revision::Vcs {
        kind: svc.vcs.rev_kind().into(),
        rev,
    };
    // The stream named, else the primary's.
    let stream_of = |stream_id: Option<String>| async move {
        match stream_id.as_deref() {
            Some(s) => oxplow_domain::StreamId::try_from_str(s)
                .ok_or_else(|| invalid(format!("not a stream id: {s}"))),
            None => primary_stream()
                .await
                .ok_or_else(|| invalid("no primary stream".into())),
        }
    };
    Ok(match target {
        ChangeTarget::Working { stream_id } => {
            let sid = oxplow_domain::StreamId::try_from_str(&stream_id)
                .ok_or_else(|| invalid(format!("not a stream id: {stream_id}")))?;
            let root = svc
                .worktrees
                .resolve(Some(&sid.to_string()))
                .await
                .into_local_path();
            let head = svc.vcs.head(&root).await?.revision;
            (
                sid,
                "working",
                String::new(),
                head.map(vcs_rev),
                Revision::Working,
            )
        }
        ChangeTarget::Commit { sha, stream_id } => {
            let sid = stream_of(stream_id).await?;
            let root = svc
                .worktrees
                .resolve(Some(&sid.to_string()))
                .await
                .into_local_path();
            let full = svc.vcs.resolve(&root, &sha).await?;
            let parent = svc
                .vcs
                .revision(&root, &full)
                .await?
                .and_then(|r| r.info.parents.into_iter().next());
            (
                sid,
                "commit",
                full.clone(),
                parent.map(vcs_rev),
                vcs_rev(full),
            )
        }
        ChangeTarget::Range {
            stream_id,
            base,
            head,
        } => {
            let sid = stream_of(stream_id).await?;
            let root = svc
                .worktrees
                .resolve(Some(&sid.to_string()))
                .await
                .into_local_path();
            let base = match base.as_deref().filter(|b| !b.is_empty()) {
                Some(b) => Some(resolve_side(svc, &root, b).await?),
                None => None,
            };
            let head = resolve_side(svc, &root, &head).await?;
            let key = format!(
                "{}..{head}",
                base.as_ref().map(ToString::to_string).unwrap_or_default()
            );
            (sid, "range", key, base, head)
        }
        ChangeTarget::Turn { turn_id } => {
            use oxplow_domain::stores::AgentTurnStore as _;
            let tid = oxplow_domain::AgentTurnId::try_from_str(&turn_id)
                .ok_or_else(|| invalid(format!("not a turn id: {turn_id}")))?;
            let turn = svc
                .agent_turn_store
                .get(&tid)
                .await?
                .ok_or(DomainError::NotFound)?;
            let ended = turn.ended_at.ok_or(DomainError::NotFound)?;
            let thread = svc
                .thread_store
                .get(&turn.thread_id)
                .await?
                .ok_or(DomainError::NotFound)?;
            // The turn's two points on its stream's snapshot line: the last
            // take at or before it began, and where it ended ([`end_take`]).
            let stream = thread.stream_id.value();
            let turn_id_value = tid.value();
            let (began, ended) = (
                oxplow_db::ts_to_string(turn.started_at),
                oxplow_db::ts_to_string(ended),
            );
            let (start, end) = svc
                .db
                .read(move |c| {
                    use rusqlite::OptionalExtension as _;
                    let start: Option<i64> = c
                        .query_row(
                            "SELECT id FROM snapshot WHERE stream_id = ?1 AND created_at <= ?2
                              ORDER BY created_at DESC, id DESC LIMIT 1",
                            rusqlite::params![stream, began],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(oxplow_db::map_sql_err)?;
                    let end = end_take(c, stream, &ended, &[turn_id_value])?;
                    Ok((start, end))
                })
                .await?;
            let end = end.ok_or(DomainError::NotFound)?;
            let start = start.ok_or_else(|| {
                invalid(format!(
                    "turn {turn_id} began before the stream had a snapshot, so there's nothing to diff from"
                ))
            })?;
            (
                thread.stream_id,
                "turn",
                tid.value().to_string(),
                Some(Revision::Snapshot(start)),
                Revision::Snapshot(end),
            )
        }
        ChangeTarget::Request {
            request_id,
            stream_id,
        } => {
            let rid = oxplow_domain::RequestId::try_from_str(&request_id)
                .ok_or_else(|| invalid(format!("not a request id: {request_id}")))?;
            let stream = match stream_id.as_deref() {
                Some(s) => Some(
                    oxplow_domain::StreamId::try_from_str(s)
                        .ok_or_else(|| invalid(format!("not a stream id: {s}")))?
                        .value(),
                ),
                None => None,
            };
            let req = rid.value();
            let span = svc
                .db
                .read(move |c| request_span(c, req, stream))
                .await?
                .ok_or(DomainError::NotFound)?;
            let start = span.start.ok_or_else(|| {
                invalid(format!(
                    "request {request_id} began before the stream had a snapshot, so there's nothing to diff from"
                ))
            })?;
            let head = match span.end {
                Some(end) if !span.running => Revision::Snapshot(end),
                _ => Revision::Working,
            };
            (
                oxplow_domain::StreamId::new(span.stream),
                "request",
                req.to_string(),
                Some(Revision::Snapshot(start)),
                head,
            )
        }
    })
}

/// One side of a range as a revision: a VCS side (`git:HEAD`, a branch,
/// a short sha) resolved in `root` to its full id, so every spelling of a
/// commit names the same change; a snapshot or the working tree as is.
async fn resolve_side(
    svc: &crate::Services,
    root: &std::path::Path,
    spelled: &str,
) -> Result<Revision, oxplow_domain::DomainError> {
    use oxplow_domain::DomainError;
    let rev: Revision = spelled.parse().map_err(DomainError::Invalid)?;
    Ok(match rev {
        Revision::Vcs { kind, rev } if kind == svc.vcs.rev_kind() => Revision::Vcs {
            kind,
            rev: svc.vcs.resolve(root, &rev).await?,
        },
        Revision::Vcs { kind, rev } => {
            return Err(DomainError::Invalid(format!(
                "`{kind}:{rev}` isn't a {} revision",
                svc.vcs.rev_kind()
            )))
        }
        other => other,
    })
}

/// The checkout `stream`'s changes are read in: the analyzer's (and
/// `change_diff`'s) one place that takes a worktree as a local path.
pub(crate) async fn stream_root(
    worktrees: &crate::worktrees::WorktreeRouter,
    stream: i64,
) -> std::path::PathBuf {
    worktrees
        .resolve(Some(&oxplow_domain::StreamId::new(stream).to_string()))
        .await
        .into_local_path()
}

async fn analyze(
    svc: &crate::Services,
    target: ChangeTarget,
    force: bool,
) -> Result<oxplow_db::ChangeRow, oxplow_domain::DomainError> {
    use oxplow_domain::DomainError;

    let invalid = |m: String| DomainError::Invalid(m);
    let (stream, kind, key, base, head) = resolve(svc, target).await?;
    let stream_val = stream.value();
    let (row, head_moved) = svc
        .change_store
        .get_or_create(stream_val, kind, &key, base.as_ref(), &head)
        .await?;
    // Analyzing reads each side's file bytes; a snapshot kept none under
    // "Track changes only". Skipped with the reason, the row as it was —
    // not a failure to retry.
    if let Some(reason) = svc.snapshot_captures.no_contents_reason() {
        if matches!(base, Some(Revision::Snapshot(_))) || matches!(head, Revision::Snapshot(_)) {
            tracing::info!(change = row.id, "change analysis skipped: {reason}");
            return Ok(row);
        }
    }
    let only = own_files(svc, kind, &key, stream).await?;
    let from = analyzed_from(svc, stream, base.as_ref(), &head, only.as_ref()).await?;
    {
        let mut st = svc
            .change_analyzer
            .state
            .lock()
            .map_err(|_| invalid("analyzer lock".into()))?;
        if st.running.contains(&row.id) {
            return if force {
                Err(DomainError::Busy(format!(
                    "change {} is being analyzed",
                    row.id
                )))
            } else {
                Ok(row)
            };
        }
        // Computed from these very inputs: current, however it was asked
        // for (a forced rerun, a request's head now its end snapshot of the
        // same tree). Otherwise results of another head (a request analyzed
        // while running, now finished) are stale however they were computed.
        // Known inputs that differ (a language pack turned on, a new build)
        // are stale too, however it was asked for.
        let same_inputs = from.is_some() && row.analyzed_from == from;
        let other_inputs = from.is_some() && row.analyzed_from.is_some() && !same_inputs;
        if row.status == "done" && (same_inputs || (!head_moved && !force && !other_inputs)) {
            return Ok(row);
        }
        st.running.insert(row.id);
    }
    let running = RunningGuard {
        state: &svc.change_analyzer.state,
        id: row.id,
    };
    svc.change_store.set_status(row.id, "running", None).await?;
    let root = svc
        .worktrees
        .resolve(Some(&stream.to_string()))
        .await
        .into_local_path();
    // What the inputs had seen as it began, and the snapshot it's against.
    let events_to = events_to(svc).await?;
    let snapshot_id = match &head {
        Revision::Snapshot(id) => Some(*id),
        Revision::Working => {
            svc.snapshot_store
                .latest_snapshot_id_for_stream(stream)
                .await?
        }
        Revision::Vcs { .. } => None,
    };
    let dup_head = head.clone();
    let started = std::time::Instant::now();
    let result = compute(svc, &root, base, head, only).await;
    let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    drop(running);
    match result {
        Ok(results) => {
            let changed: Vec<String> = results.files.iter().map(|f| f.path.clone()).collect();
            svc.change_store
                .store_results(row.id, results, snapshot_id, events_to, elapsed_ms, from)
                .await?;
            log_analyzed(&svc.event_log_store, &svc.change_store, row.id, "files").await;
            spawn_duplicates(svc, row.id, events_to, &root, &dup_head, changed);
        }
        Err(e) => {
            svc.change_store
                .set_status(row.id, "failed", Some(e.clone()))
                .await?;
            return Err(invalid(format!("analyzing the change failed: {e}")));
        }
    }
    svc.change_store
        .get(row.id)
        .await?
        .ok_or(DomainError::NotFound)
}

/// What analyzing `base` → `head` (limited to `only`) is computed from:
/// this build, each side's tree (a snapshot by its `tree_hash`, a working
/// tree by its stream's latest snapshot's, a VCS revision by itself), the
/// own files and the language set's fingerprint. `None` when a side's tree can't be named — it's then
/// never taken as unchanged.
async fn analyzed_from(
    svc: &crate::Services,
    stream: oxplow_domain::StreamId,
    base: Option<&Revision>,
    head: &Revision,
    only: Option<&std::collections::HashSet<String>>,
) -> Result<Option<String>, oxplow_domain::DomainError> {
    let tree = |rev: Option<Revision>| async move {
        let snapshot = match rev {
            None => return Ok::<_, oxplow_domain::DomainError>(Some("none".to_string())),
            Some(Revision::Vcs { rev, .. }) => return Ok(Some(format!("vcs:{rev}"))),
            Some(Revision::Snapshot(id)) => Some(id),
            Some(Revision::Working) => {
                svc.snapshot_store
                    .latest_snapshot_id_for_stream(stream)
                    .await?
            }
        };
        let Some(id) = snapshot else {
            return Ok(None);
        };
        Ok(svc
            .snapshot_store
            .tree_hash(id)
            .await?
            .map(|h| format!("tree:{h}")))
    };
    let (Some(base), Some(head)) = (tree(base.cloned()).await?, tree(Some(head.clone())).await?)
    else {
        return Ok(None);
    };
    let mut own: Option<Vec<&String>> = only.map(|o| o.iter().collect());
    if let Some(o) = own.as_mut() {
        o.sort();
    }
    Ok(Some(
        serde_json::json!({
            "build": oxplow_db::table_generations::build_identity(),
            "base": base,
            "head": head,
            "own": own,
            // The languages it parsed with: a pack turned on, off or edited
            // is new input.
            "languages": format!("{:016x}", svc.languages.current().fingerprint()),
            // What makes a file a test: the enabled conventions and the
            // project's own globs.
            "tests": format!("{:016x}", svc.test_conventions.current().fingerprint()),
            "test_paths": svc.config.read().unwrap_or_else(|e| e.into_inner()).testing.test_paths.clone(),
        })
        .to_string(),
    ))
}

/// Queue the duplicate scans a stop cut off: each analyzed change whose
/// duplicates weren't stored for its latest analysis (boot runs this). How
/// many were queued.
pub async fn resume_duplicates(svc: &crate::Services) -> Result<usize, oxplow_domain::DomainError> {
    let awaiting = svc.change_store.awaiting_duplicates().await?;
    let n = awaiting.len();
    for a in awaiting {
        let root = svc
            .worktrees
            .resolve(Some(&oxplow_domain::StreamId::new(a.stream_id).to_string()))
            .await
            .into_local_path();
        spawn_duplicates(svc, a.id, a.events_to, &root, &a.head, a.paths);
    }
    Ok(n)
}

/// The event log's highest seq now.
async fn events_to(svc: &crate::Services) -> Result<i64, oxplow_domain::DomainError> {
    svc.db
        .read(|c| {
            c.query_row("SELECT coalesce(max(seq), 0) FROM event_log", [], |r| {
                r.get(0)
            })
            .map_err(oxplow_db::map_sql_err)
        })
        .await
}

/// Log `change.analyzed` for a change whose `phase` was just stored: what
/// follows changes (a collector on `change.analyzed`) runs on it. A failed
/// write is logged, not raised: the analysis is stored either way.
async fn log_analyzed(
    events: &oxplow_db::SqliteEventLogStore,
    store: &oxplow_db::SqliteChangeStore,
    change_id: i64,
    phase: &str,
) {
    use oxplow_domain::events::schema::{ChangeAnalyzed, ChangeAnalyzedV1};
    let row = match store.get(change_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(change_id, %error, "reading a change to log it analyzed failed");
            return;
        }
    };
    let env = oxplow_domain::Envelope::typed::<ChangeAnalyzed>(
        "system",
        &ChangeAnalyzedV1 {
            change_id,
            kind: row.kind.clone(),
            target: row.target.clone(),
            stream_id: row.stream_id,
            base_revision: row.base_revision.as_ref().map(ToString::to_string),
            head_revision: row.head_revision.as_ref().map(ToString::to_string),
            phase: phase.to_string(),
        },
    )
    .with_anchors(oxplow_domain::events::Anchors {
        stream_id: Some(oxplow_domain::StreamId::new(row.stream_id)),
        // The code state the change ends at: a run for this event reads that
        // tree, not the worktree's.
        revision: row.head_revision.as_ref().map(ToString::to_string),
        ..Default::default()
    });
    if let Err(error) = events.append(env).await {
        tracing::warn!(change_id, %error, "logging change.analyzed failed");
    }
}

/// Find duplicated blocks between the changed files and anything else in
/// the tree at `head`, in the background (it parses the whole tree), then
/// store them if the analysis they belong to (`events_to`) is still the
/// change's latest. The scan is also recorded as a code-quality scan
/// ([`crate::duplication_scan`]).
fn spawn_duplicates(
    svc: &crate::Services,
    change_id: i64,
    events_to: i64,
    root: &std::path::Path,
    head: &Revision,
    changed: Vec<String>,
) {
    if changed.is_empty() {
        return;
    }
    let job = DupJob {
        events_to,
        root: root.to_path_buf(),
        revision: head.clone(),
        changed,
    };
    if !svc.change_analyzer.dup_queue.submit(change_id, job) {
        return; // The worker is running; it picks this up next.
    }
    let recorder = crate::duplication_scan::DuplicationRecorder::new(svc);
    let store = svc.change_store.clone();
    let events = svc.event_log_store.clone();
    let analyzer = svc.change_analyzer.clone();
    tokio::spawn(async move {
        while let Some((change_id, job)) = analyzer.dup_queue.next() {
            let scope = format!("change {change_id}");
            let findings = match recorder
                .record(job.root, job.revision, job.changed.clone(), scope)
                .await
            {
                Ok(f) => f,
                Err(error) => {
                    tracing::warn!(change_id, %error, "duplicate scan failed");
                    continue;
                }
            };
            let rows: Vec<oxplow_db::ChangeDuplicateRow> = findings
                .into_iter()
                .filter(|f| job.changed.contains(&f.path))
                .map(|f| {
                    let extra: serde_json::Value = f
                        .extra_json
                        .as_deref()
                        .and_then(|j| serde_json::from_str(j).ok())
                        .unwrap_or_default();
                    oxplow_db::ChangeDuplicateRow {
                        path: f.path,
                        start_line: f.start_line as i64,
                        end_line: f.end_line as i64,
                        lines: f.metric_value as i64,
                        peer_path: extra["peerPath"].as_str().unwrap_or_default().to_string(),
                        peer_start_line: extra["peerStartLine"].as_i64().unwrap_or_default(),
                        peer_end_line: extra["peerEndLine"].as_i64().unwrap_or_default(),
                    }
                })
                .collect();
            // A newer analysis of this change supersedes these findings.
            match store.store_duplicates(change_id, rows, job.events_to).await {
                Ok(true) => log_analyzed(&events, &store, change_id, "duplicates").await,
                Ok(false) => {}
                Err(error) => tracing::warn!(change_id, %error, "storing duplicates failed"),
            }
        }
    });
}

/// Where `turns` ended on `stream`'s snapshot line: the latest of their
/// own end takes (`snapshot_op`, trigger `turn_end`, which can land just
/// after the turn closed) and the last take at or before `ended`. A take
/// after the end that isn't theirs is another writer's; an unchanged tree
/// records no take, so the end is the take the tree was already at.
fn end_take(
    c: &rusqlite::Connection,
    stream: i64,
    ended: &str,
    turns: &[i64],
) -> Result<Option<i64>, oxplow_domain::DomainError> {
    use rusqlite::OptionalExtension as _;
    let turns = serde_json::to_string(turns).unwrap_or_else(|_| "[]".into());
    c.query_row(
        "SELECT id FROM snapshot
          WHERE stream_id = ?1
            AND (created_at <= ?2
                 OR id IN (SELECT snapshot_id FROM snapshot_op
                            WHERE trigger = 'turn_end'
                              AND turn_id IN (SELECT value FROM json_each(?3))))
          ORDER BY created_at DESC, id DESC LIMIT 1",
        rusqlite::params![stream, ended, turns],
        |r| r.get(0),
    )
    .optional()
    .map_err(oxplow_db::map_sql_err)
}

/// A request's span on one stream's snapshot line.
pub(crate) struct RequestSpan {
    pub stream: i64,
    /// When its first turn there started (RFC 3339).
    pub began: String,
    /// When its last turn there ended; `None` while one runs.
    pub ended: Option<String>,
    /// Its turns there.
    pub turns: Vec<i64>,
    /// The last take at or before its first turn there started.
    pub start: Option<i64>,
    /// Where its turns there ended ([`end_take`]).
    pub end: Option<i64>,
    /// One of its turns there is still running.
    pub running: bool,
}

/// Where request `request` sits on `stream`'s snapshot line (the stream of
/// its first turn when none is given); `None` when it has no turn there.
pub(crate) fn request_span(
    c: &rusqlite::Connection,
    request: i64,
    stream: Option<i64>,
) -> Result<Option<RequestSpan>, oxplow_domain::DomainError> {
    use rusqlite::OptionalExtension as _;
    let map = oxplow_db::map_sql_err;
    let turns: Option<(i64, String, Option<String>, bool)> = c
        .query_row(
            "SELECT th.stream_id, min(t.started_at), max(t.ended_at),
                    max(t.ended_at IS NULL)
               FROM agent_turn t JOIN threads th ON th.id = t.thread_id
              WHERE t.request_id = ?1
                AND th.stream_id = coalesce(?2,
                      (SELECT th2.stream_id FROM agent_turn t2
                         JOIN threads th2 ON th2.id = t2.thread_id
                        WHERE t2.request_id = ?1 ORDER BY t2.id LIMIT 1))
              GROUP BY th.stream_id",
            rusqlite::params![request, stream],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(map)?;
    let Some((stream, began, ended, running)) = turns else {
        return Ok(None);
    };
    let start: Option<i64> = c
        .query_row(
            "SELECT id FROM snapshot WHERE stream_id = ?1 AND created_at <= ?2
              ORDER BY created_at DESC, id DESC LIMIT 1",
            rusqlite::params![stream, began],
            |r| r.get(0),
        )
        .optional()
        .map_err(map)?;
    let turn_ids: Vec<i64> = {
        let mut stmt = c
            .prepare(
                "SELECT t.id FROM agent_turn t JOIN threads th ON th.id = t.thread_id
                  WHERE t.request_id = ?1 AND th.stream_id = ?2",
            )
            .map_err(map)?;
        let ids = stmt
            .query_map(rusqlite::params![request, stream], |r| r.get(0))
            .map_err(map)?
            .collect::<Result<_, _>>()
            .map_err(map)?;
        ids
    };
    let end = end_take(c, stream, ended.as_deref().unwrap_or_default(), &turn_ids)?;
    Ok(Some(RequestSpan {
        stream,
        start,
        end,
        ended: ended.filter(|_| !running),
        began,
        turns: turn_ids,
        running,
    }))
}

/// A request's own files (its turns', `v_turn_file`): what its change is
/// limited to, since its span also holds what other threads and the person
/// changed. `None` for any other kind of change.
async fn own_files(
    svc: &crate::Services,
    kind: &str,
    key: &str,
    stream: oxplow_domain::StreamId,
) -> Result<Option<std::collections::HashSet<String>>, oxplow_domain::DomainError> {
    if kind == "request" {
        return Ok(Some(request_files(svc, key, stream).await?));
    }
    Ok(None)
}

/// The files request `key`'s turns on `stream` changed, as `v_turn_file`
/// joins them: the ones a call of the turn claimed, or that only its turn
/// was running to change. A file another turn could as well have changed
/// is not the request's.
pub(crate) async fn request_files(
    svc: &crate::Services,
    key: &str,
    stream: oxplow_domain::StreamId,
) -> Result<std::collections::HashSet<String>, oxplow_domain::DomainError> {
    let (request, stream) = (key.parse::<i64>().unwrap_or_default(), stream.value());
    svc.db
        .read(move |c| {
            let mut stmt = c
                .prepare(
                    "SELECT DISTINCT f.path FROM v_turn_file f
                      WHERE f.turn_id IN (SELECT id FROM agent_turn WHERE request_id = ?1)
                        -- `+`: by the turns' key, not a scan of the stream's.
                        AND +f.stream_id = ?2
                        AND f.confidence IN ('claimed', 'sole')",
                )
                .map_err(oxplow_db::map_sql_err)?;
            let paths = stmt
                .query_map(rusqlite::params![request, stream], |r| r.get(0))
                .map_err(oxplow_db::map_sql_err)?
                .collect::<Result<_, _>>()
                .map_err(oxplow_db::map_sql_err)?;
            Ok(paths)
        })
        .await
}

/// The paths a change's analysis reads, at most `MAX_ANALYZED_FILES`: the
/// `analysable` ones first (a language parses it; not a `generated` or
/// `vendored` file nor a lockfile), then the rest, each in the order given
/// (by path). A change of more files than that reads its code, not the
/// first files by name.
fn analysis_order<'a>(
    paths: impl Iterator<Item = &'a str>,
    analysable: impl Fn(&str) -> bool,
) -> Vec<String> {
    let (mut first, rest): (Vec<&str>, Vec<&str>) = paths.partition(|p| analysable(p));
    first.extend(rest);
    first
        .into_iter()
        .take(MAX_ANALYZED_FILES)
        .map(str::to_string)
        .collect()
}

/// The enabled `lockfile` file kinds' globs (`v_file_kind_rule`), in
/// `glob_match`'s dialect; one that doesn't parse is left out.
async fn lockfile_globs(svc: &crate::Services) -> Result<globset::GlobSet, String> {
    let globs: Vec<String> = svc
        .db
        .read(|c| {
            let mut st = c
                .prepare("SELECT glob FROM v_file_kind_rule WHERE kind = 'lockfile'")
                .map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(oxplow_db::map_sql_err)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(oxplow_db::map_sql_err)
        })
        .await
        .map_err(|e| e.to_string())?;
    let mut set = globset::GlobSetBuilder::new();
    for glob in globs {
        if let Ok(glob) = globset::GlobBuilder::new(&glob)
            .literal_separator(true)
            .build()
        {
            set.add(glob);
        }
    }
    set.build().map_err(|e| e.to_string())
}

/// Diff `base` → `head` in `root` (limited to `only` when given), read the
/// changed files' contents, and analyze them.
async fn compute(
    svc: &crate::Services,
    root: &std::path::Path,
    base: Option<Revision>,
    head: Revision,
    only: Option<std::collections::HashSet<String>>,
) -> Result<ChangeResults, String> {
    let tests = {
        let cfg = svc.config.read().unwrap_or_else(|e| e.into_inner());
        TestPaths::from_config(svc.test_conventions.current(), &cfg.testing.test_paths)
    };
    let entries: Vec<_> = svc
        .trees
        .diff(root, base.as_ref(), &head)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|e| only.as_ref().is_none_or(|own| own.contains(&e.path)))
        .collect();
    let languages = svc.languages.current();
    let lockfiles = lockfile_globs(svc).await?;
    let analyzed = analysis_order(entries.iter().map(|e| e.path.as_str()), |path| {
        languages.for_path(path).is_some()
            && !languages.is_excluded(path)
            && !lockfiles.is_match(path.replace('\\', "/"))
    });
    let text = |b: Option<Vec<u8>>| b.map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut base_contents = Vec::with_capacity(analyzed.len());
    let mut head_contents = Vec::with_capacity(analyzed.len());
    for path in &analyzed {
        base_contents.push(match &base {
            Some(b) => text(
                svc.trees
                    .read_at(root, b, path)
                    .await
                    .map_err(|e| e.to_string())?,
            ),
            None => None,
        });
        head_contents.push(text(
            svc.trees
                .read_at(root, &head, path)
                .await
                .map_err(|e| e.to_string())?,
        ));
    }
    tokio::task::spawn_blocking(move || -> Result<ChangeResults, String> {
        let specs: Vec<AnalyzeFileSpec> = analyzed
            .iter()
            .zip(base_contents.iter().zip(head_contents.iter()))
            .map(|(path, (b, h))| AnalyzeFileSpec {
                path: path.clone(),
                base_content: b.clone(),
                head_content: h.clone(),
            })
            .collect();
        let analysis = analyze_files(&languages, specs);
        let files: Vec<ChangedFile> = entries
            .into_iter()
            .map(|e| ChangedFile {
                path: e.path,
                status: e.status.as_str().to_string(),
                additions: e.additions as i64,
                deletions: e.deletions as i64,
                base: None,
                head: None,
                staged: None,
                untracked: None,
            })
            .collect();
        let mut results = build_results(&files, &analysis, &tests);
        results.analyzed_files = analyzed.len() as i64;
        results.test_files =
            test_file_rows(&analyzed, &base_contents, &head_contents, &analysis, &tests);
        Ok(results)
    })
    .await
    .map_err(|e| format!("analysis task: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every convention oxplow ships (foundation's and the language packs').
    fn shipped_conventions() -> std::sync::Arc<crate::test_conventions::TestConventions> {
        std::sync::Arc::new(crate::test_conventions::TestConventions::shipped())
    }

    /// The shipped conventions and the project's `testing.testPaths`.
    fn shipped_paths(globs: &[String]) -> TestPaths {
        TestPaths::from_config(shipped_conventions(), globs)
    }

    /// The built-in conventions alone.
    fn is_test_function(path: &str, name: &str, container: &[String]) -> bool {
        super::is_test_function(path, name, container, &shipped_paths(&[]))
    }
    use crate::code_analysis::{AnalyzedFileChurn, AnalyzedFileSide, AnalyzedFunctionChurn};

    /// A worktree stream's changes are read in its own checkout, not the
    /// primary one.
    #[tokio::test]
    async fn a_worktree_streams_root_is_its_own_checkout() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = crate::Services::in_memory(dir.path()).await.unwrap();
        svc.streams.ensure_primary().await.unwrap();
        let worktree = dir.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let path = worktree.to_string_lossy().to_string();
        svc.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                          worktree_path, created_at, updated_at)
                     VALUES (2, 'worktree', 'w', 'w', 'refs/heads/w', 'main', ?1,
                             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    [&path],
                )
                .map(|_| ())
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(stream_root(&svc.worktrees, 2).await, worktree);
    }

    /// A duplicate scan a stop cut off is redone at boot: the change still
    /// awaits its duplicates, and `resume_duplicates` stores them.
    #[tokio::test]
    async fn a_cut_off_duplicate_scan_is_redone() {
        let f = crate::thread_checkpoint::tests::with_baseline().await;
        let svc = &f.svc;
        std::fs::write(svc.layout.project_dir.join("a.rs"), "fn a() {}\n").unwrap();
        let stream = svc.streams.list_streams().await.unwrap()[0].id;
        let capture = svc.snapshot_captures.get(&stream).unwrap();
        capture.enqueue_startup_diff().await.unwrap();
        capture
            .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
            .await
            .unwrap();
        refresh_change(
            svc,
            ChangeTarget::Working {
                stream_id: stream.to_string(),
            },
        )
        .await
        .unwrap();
        let awaiting = || async { svc.change_store.awaiting_duplicates().await.unwrap() };
        let settled = || async {
            for _ in 0..200 {
                if awaiting().await.is_empty() {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            false
        };
        assert!(settled().await, "the analysis's own scan stores them");
        // The daemon stopped mid-scan: nothing stored for this analysis.
        svc.db
            .transaction(|tx| {
                tx.execute("UPDATE change SET duplicates_events_to = NULL", [])
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(awaiting().await.len(), 1);
        resume_duplicates(svc).await.unwrap();
        assert!(settled().await, "redone");
    }

    /// A forced rerun of a change whose inputs haven't moved — the same
    /// tree, base and own files, by the same build — keeps what's stored
    /// instead of recomputing; a changed tree recomputes.
    /// A commit that leaves the tree clean leaves the working change with no
    /// files: its list is restated against the new HEAD, not kept.
    #[tokio::test]
    async fn after_a_commit_that_cleans_the_tree_the_working_change_lists_nothing() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("w.rs"), "fn w() {}\n").unwrap();
        let stream = svc.streams.ensure_primary().await.unwrap().id;
        let working = || ChangeTarget::Working {
            stream_id: stream.to_string(),
        };
        let files = |id: i64| async move {
            svc.sql
                .query_sql(
                    "SELECT path FROM v_change_file WHERE change_id = ?1",
                    vec![oxplow_db::SqlCell::Int(id)],
                    None,
                )
                .await
                .unwrap()
                .rows
        };
        let before = refresh_files(svc, working()).await.unwrap();
        assert_eq!(files(before.id).await.len(), 1);
        crate::test_fixtures::commit_all(&root, "w");
        let after = refresh_files(svc, working()).await.unwrap();
        assert_eq!(after.id, before.id, "one working change per stream");
        assert!(
            files(after.id).await.is_empty(),
            "{:?}",
            files(after.id).await
        );
    }

    /// A query that names a change by its kind and target has it made: the
    /// row is there when the query reads it, and its analysis lands after.
    #[tokio::test]
    async fn a_query_that_names_a_change_makes_it() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "a");
        let stream = svc.streams.ensure_primary().await.unwrap().id.value();
        let run = |sql: &'static str, params: Vec<oxplow_db::SqlCell>| async move {
            svc.sql
                .run(
                    oxplow_db::SqlQuery::new(sql)
                        .positional(params)
                        .stream(Some(stream)),
                )
                .await
                .unwrap()
                .rows
        };
        let rows = run(
            "SELECT id FROM v_change WHERE kind = 'commit' AND target = ?1",
            vec![oxplow_db::SqlCell::Text(sha.clone())],
        )
        .await;
        let [row] = rows.as_slice() else {
            panic!("one change: {rows:?}")
        };
        let id = row[0].clone();
        let mut files = Vec::new();
        for _ in 0..200 {
            files = run(
                "SELECT path FROM v_change_file WHERE change_id = ?1",
                vec![id.clone()],
            )
            .await;
            if !files.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            files.contains(&vec![oxplow_db::SqlCell::Text("a.rs".into())]),
            "{files:?}"
        );

        let working = run(
            "SELECT count(*) FROM v_change WHERE kind = 'working' AND target = ''",
            vec![],
        )
        .await;
        assert_eq!(working, vec![vec![oxplow_db::SqlCell::Int(1)]]);

        // A range names its two sides in its target, built in SQL: the
        // query reads the row it just asked for.
        let ranged = run(
            "SELECT kind, target FROM v_change WHERE kind = 'range' AND target = '' || '..' || ?1",
            vec![oxplow_db::SqlCell::Text(format!("git:{sha}"))],
        )
        .await;
        assert_eq!(
            ranged,
            vec![vec![
                oxplow_db::SqlCell::Text("range".into()),
                oxplow_db::SqlCell::Text(format!("..git:{sha}"))
            ]]
        );
    }

    /// A change between any two revisions is a `range`, keyed by its two
    /// sides as resolved (a git side by its full sha, so `HEAD` and the sha
    /// share a row), analyzed as a commit is; one with no base is the whole
    /// tree at its head. A side that isn't a revision is refused, saying so.
    #[tokio::test]
    async fn a_range_between_any_two_revisions_is_analyzed() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        let base = crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        let head = crate::test_fixtures::commit_all(&root, "change");
        let range = |base: Option<&str>, head: &str| ChangeTarget::Range {
            stream_id: None,
            base: base.map(str::to_string),
            head: head.to_string(),
        };

        let c = ensure_change(&f.svc, range(Some(&format!("git:{base}")), "git:HEAD"))
            .await
            .unwrap();
        assert_eq!(
            (c.kind.as_str(), c.target.as_str(), c.status.as_str()),
            ("range", format!("git:{base}..git:{head}").as_str(), "done")
        );
        assert_eq!(
            (c.base_revision, c.head_revision),
            (Some(Revision::git(&base)), Some(Revision::git(&head)))
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status, additions > 0 FROM v_change_file WHERE change_id = ?1",
                c.id
            )
            .await,
            serde_json::json!([["src/lib.rs", "modified", 1]])
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT name, status FROM v_change_function WHERE change_id = ?1 ORDER BY name",
                c.id
            )
            .await,
            serde_json::json!([["fresh", "added"], ["grow", "modified"]])
        );
        let again = ensure_change(
            &f.svc,
            range(Some(&format!("git:{base}")), &format!("git:{head}")),
        )
        .await
        .unwrap();
        assert_eq!(again.id, c.id);

        let whole = ensure_change(&f.svc, range(None, &format!("git:{head}")))
            .await
            .unwrap();
        assert_eq!(whole.target, format!("..git:{head}"));
        assert_eq!(whole.base_revision, None);
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status FROM v_change_file WHERE change_id = ?1 AND path = 'src/lib.rs'",
                whole.id
            )
            .await,
            serde_json::json!([["src/lib.rs", "added"]])
        );

        let err = ensure_change(&f.svc, range(Some("git:HEAD"), "yesterday"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("yesterday") && err.contains("revision"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_forced_rerun_of_an_unchanged_tree_is_skipped() {
        let f = crate::thread_checkpoint::tests::with_baseline().await;
        let svc = &f.svc;
        std::fs::write(svc.layout.project_dir.join("a.rs"), "fn a() {}\n").unwrap();
        let stream = svc.streams.list_streams().await.unwrap()[0].id;
        let capture = svc.snapshot_captures.get(&stream).unwrap();
        capture.enqueue_startup_diff().await.unwrap();
        capture
            .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
            .await
            .unwrap();
        let working = || ChangeTarget::Working {
            stream_id: stream.to_string(),
        };
        let first = refresh_change(svc, working()).await.unwrap();
        assert_eq!(first.status, "done");
        let again = refresh_change(svc, working()).await.unwrap();
        assert_eq!(again.computed_at, first.computed_at, "skipped");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        std::fs::write(svc.layout.project_dir.join("a.rs"), "fn a() { 1; }\n").unwrap();
        capture.enqueue_startup_diff().await.unwrap();
        capture
            .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
            .await
            .unwrap();
        let moved = refresh_change(svc, working()).await.unwrap();
        assert_ne!(
            moved.computed_at, first.computed_at,
            "a new tree recomputes"
        );
    }

    /// `testing.testPaths` adds to the built-in conventions: with
    /// `spec/**` a Ruby spec is a test file, without the key it isn't, and
    /// what was a test by convention stays one.
    #[test]
    fn project_test_paths_add_to_the_built_in_conventions() {
        let file = |path: &str| ChangedFile {
            path: path.into(),
            status: "A".into(),
            additions: 1,
            ..ChangedFile::default()
        };
        let files = vec![
            file("spec/foo_spec.zig"),
            file("src/it/flow.rb"),
            file("src/a.test.ts"),
            file("src/lib.rb"),
        ];
        let is_test = |tests: &TestPaths| {
            file_rows(&files, tests)
                .iter()
                .map(|f| f.is_test)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            is_test(&shipped_paths(&[])),
            [false, false, true, false],
            "without the key"
        );
        let tests = shipped_paths(&["spec/**".into(), "**/it/**".into()]);
        assert_eq!(is_test(&tests), [true, true, true, false]);
        // A function in a project test file is a test function.
        assert!(super::is_test_function(
            "spec/foo_spec.zig",
            "x",
            &[],
            &tests
        ));
        assert!(!super::is_test_function("lib/x.rb", "x", &[], &tests));
    }

    #[test]
    fn test_paths_by_convention() {
        for p in [
            "apps/desktop/src/foo.test.ts",
            "src/bar.spec.tsx",
            "packages/x/tests/helper.ts",
            "crates/foo/src/test_inner.rs",
            "internal/stuff/widget_test.go",
            "src/foo/bar_test.clj",
            "src/foo/bar_test.cljc",
            "test/x.py",
        ] {
            assert!(shipped_conventions().is_test_path(p), "{p}");
        }
        for p in [
            "src/foo.ts",
            "crates/oxplow-app/src/lib.rs",
            "apps/desktop/src/api.ts",
            "src/latest/x.rs",
            "src/contest.ts",
        ] {
            assert!(!shipped_conventions().is_test_path(p), "{p}");
        }
    }

    #[test]
    fn test_functions_by_file_name_or_container() {
        let none: &[String] = &[];
        assert!(is_test_function(
            "apps/desktop/src/foo.test.ts",
            "anything",
            none
        ));
        assert!(is_test_function("crates/foo/tests/bar.rs", "helper", none));
        assert!(is_test_function(
            "crates/foo/src/lib.rs",
            "test_thing",
            none
        ));
        assert!(is_test_function("internal/x.go", "TestSomething", none));
        assert!(is_test_function("internal/x.go", "BenchmarkParse", none));
        assert!(is_test_function("internal/x.go", "ExampleUsage", none));
        assert!(!is_test_function("crates/foo/src/lib.rs", "process", none));
        assert!(!is_test_function("apps/desktop/src/foo.ts", "Tester", none));
        assert!(!is_test_function("apps/desktop/src/foo.ts", "tested", none));
        let c = |s: &str| vec![s.to_string()];
        assert!(is_test_function(
            "crates/foo/src/lib.rs",
            "parses",
            &c("tests")
        ));
        assert!(is_test_function(
            "src/Foo.java",
            "validates",
            &c("FooTests")
        ));
        assert!(is_test_function("src/Foo.java", "validates", &c("FooTest")));
        assert!(is_test_function(
            "src/foo/bar.clj",
            "round-trip",
            &c("foo.bar-test")
        ));
        assert!(!is_test_function(
            "crates/foo/src/lib.rs",
            "helper",
            &c("impl_block")
        ));
    }

    /// Two Java overloads in one change are two functions, each matched to
    /// its own base: distinct symbol refs, and each one's churn is its own.
    #[test]
    fn overloads_are_two_rows_with_distinct_refs() {
        let base = "class P {\n    void parse(String s) {\n        run(s);\n    }\n\n    int parse(int i) {\n        return i;\n    }\n}\n";
        let head = "class P {\n    void parse(String s) {\n        if (s == null) {\n            return;\n        }\n        run(s);\n    }\n\n    int parse(int i) {\n        if (i < 0) {\n            return 0;\n        }\n        return i;\n    }\n}\n";
        let files = vec![ChangedFile {
            path: "src/P.java".into(),
            status: "M".into(),
            additions: 8,
            deletions: 0,
            base: Some(base.into()),
            head: Some(head.into()),
            staged: None,
            untracked: None,
        }];
        let analysis = crate::code_analysis::analyze_files(
            &oxplow_code_metrics::for_tests::shipped(),
            vec![crate::code_analysis::AnalyzeFileSpec {
                path: "src/P.java".into(),
                base_content: Some(base.into()),
                head_content: Some(head.into()),
            }],
        );
        let r = build_results(&files, &analysis, &shipped_paths(&[]));
        let mut refs: Vec<_> = r
            .functions
            .iter()
            .map(|f| (f.symbol_ref.clone(), f.status.clone(), f.added_lines))
            .collect();
        refs.sort();
        assert_eq!(
            refs,
            vec![
                (
                    "oxplow:oxplow/symbol?path=src/P.java&symbol=P::parse(String)".to_string(),
                    "modified".to_string(),
                    Some(3)
                ),
                (
                    "oxplow:oxplow/symbol?path=src/P.java&symbol=P::parse(int)".to_string(),
                    "modified".to_string(),
                    Some(3)
                ),
            ]
        );
    }

    fn qualified_id(name: &str, container: &[&str]) -> String {
        container
            .iter()
            .copied()
            .chain([name])
            .collect::<Vec<_>>()
            .join("::")
    }

    fn func(
        name: &str,
        params: u32,
        complexity: f64,
        length: u32,
        start: u32,
        container: &[&str],
    ) -> AnalyzedFunction {
        AnalyzedFunction {
            id: qualified_id(name, container),
            name: name.into(),
            start_line: start,
            length,
            complexity,
            parameter_count: params,
            nloc: length,
            container_path: container.iter().map(|s| s.to_string()).collect(),
            visibility: "public".into(),
        }
    }

    fn analysis() -> AnalyzeFunctionsResult {
        AnalyzeFunctionsResult {
            sides: vec![
                AnalyzedFileSide {
                    path: "src/foo.ts".into(),
                    side: "base".into(),
                    functions: vec![
                        func("alpha", 1, 3.0, 10, 1, &[]),
                        func("beta", 2, 5.0, 20, 12, &[]),
                        func("gone", 0, 1.0, 4, 33, &[]),
                        func("save", 0, 1.0, 4, 40, &["UserStore"]),
                        func("save", 0, 1.0, 4, 50, &["DocStore"]),
                    ],
                },
                AnalyzedFileSide {
                    path: "src/foo.ts".into(),
                    side: "head".into(),
                    functions: vec![
                        func("alpha", 1, 3.0, 10, 1, &[]),
                        func("beta", 3, 8.0, 22, 12, &[]),
                        func("fresh", 1, 2.0, 70, 28, &[]),
                        func("save", 1, 1.0, 4, 40, &["UserStore"]),
                        func("save", 0, 1.0, 4, 50, &["DocStore"]),
                    ],
                },
            ],
            churn: vec![AnalyzedFileChurn {
                path: "src/foo.ts".into(),
                file_added: 12,
                file_deleted: 4,
                functions: vec![
                    AnalyzedFunctionChurn {
                        id: "beta".into(),
                        name: "beta".into(),
                        container_path: vec![],
                        start_line_head: 12,
                        added_lines: 6,
                        deleted_lines: 2,
                        modified_lines: 2,
                    },
                    AnalyzedFunctionChurn {
                        id: "fresh".into(),
                        name: "fresh".into(),
                        container_path: vec![],
                        start_line_head: 28,
                        added_lines: 8,
                        deleted_lines: 0,
                        modified_lines: 0,
                    },
                ],
            }],
            import_deltas: vec![],
            hunks: vec![],
        }
    }

    #[test]
    fn hunks_cover_an_insertion_a_deletion_and_a_modification() {
        let base = "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n";
        // b modified (line 2), c deleted, e inserted at the end.
        let head = "fn a() {}\nfn b2() {}\nfn d() {}\nfn e() {}\n";
        let analysis = crate::code_analysis::analyze_files(
            &oxplow_code_metrics::for_tests::shipped(),
            vec![crate::code_analysis::AnalyzeFileSpec {
                path: "src/lib.rs".into(),
                base_content: Some(base.into()),
                head_content: Some(head.into()),
            }],
        );
        let r = build_results(&[], &analysis, &shipped_paths(&[]));
        let got: Vec<_> = r
            .hunks
            .iter()
            .map(|h| {
                (
                    h.path.as_str(),
                    h.head_start,
                    h.head_end,
                    h.base_start,
                    h.base_end,
                    h.head_after,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("src/lib.rs", Some(2), Some(2), Some(2), Some(3), None),
                ("src/lib.rs", Some(4), Some(4), None, None, None),
            ]
        );
    }

    #[test]
    fn a_pure_deletion_is_anchored_after_a_head_line() {
        let analysis = crate::code_analysis::analyze_files(
            &oxplow_code_metrics::for_tests::shipped(),
            vec![crate::code_analysis::AnalyzeFileSpec {
                path: "src/lib.rs".into(),
                base_content: Some("fn a() {}\nfn b() {}\nfn c() {}\n".into()),
                head_content: Some("fn a() {}\nfn c() {}\n".into()),
            }],
        );
        let r = build_results(&[], &analysis, &shipped_paths(&[]));
        assert_eq!(
            r.hunks,
            vec![ChangeHunkRow {
                path: "src/lib.rs".into(),
                base_start: Some(2),
                base_end: Some(2),
                head_after: Some(1),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn functions_are_bucketed_like_the_old_ui_and_carry_churn() {
        let files = vec![ChangedFile {
            path: "src/foo.ts".into(),
            status: "modified".into(),
            additions: 12,
            deletions: 4,
            ..Default::default()
        }];
        let r = build_results(&files, &analysis(), &shipped_paths(&[]));
        let by = |c: &str, n: &str| r.functions.iter().find(|f| f.container == c && f.name == n);
        assert!(
            by("", "alpha").is_none(),
            "unchanged functions aren't stored"
        );
        let beta = by("", "beta").unwrap();
        assert_eq!(
            (
                beta.status.as_str(),
                beta.signature_changed,
                beta.body_changed
            ),
            ("modified", true, true)
        );
        assert_eq!((beta.params_before, beta.params_after), (Some(2), Some(3)));
        assert_eq!(
            (beta.complexity_delta, beta.length_delta),
            (Some(3.0), Some(2))
        );
        assert_eq!((beta.added_lines, beta.deleted_lines), (Some(6), Some(2)));
        assert!(
            (beta.churn_share.unwrap() - 0.5).abs() < 1e-9,
            "8 of 16 churned lines"
        );
        assert_eq!(by("", "fresh").unwrap().status, "added");
        assert_eq!(by("", "gone").unwrap().status, "deleted");
        let user = by("UserStore", "save").unwrap();
        assert!(user.signature_changed && !user.body_changed);
        assert!(
            by("DocStore", "save").is_none(),
            "same short name in a sibling container doesn't collide"
        );

        let f = &r.files[0];
        assert_eq!(
            (f.status.as_str(), f.additions, f.is_test),
            ("modified", 12, false)
        );
    }

    #[test]
    fn a_files_added_and_removed_imports_are_recorded() {
        use crate::code_analysis::ImportDelta;
        use oxplow_code_deps::{ImportEdge, ImportKind};
        let edge = |module: &str| ImportEdge {
            from_path: "src/ui/a.ts".into(),
            raw: String::new(),
            module: module.into(),
            kind: ImportKind::Import,
            start_line: 3,
            end_line: 3,
        };
        let mut a = analysis();
        a.import_deltas = vec![ImportDelta {
            path: "src/ui/a.ts".into(),
            added: vec![edge("../store/x")],
            removed: vec![edge("./old")],
        }];
        let files = vec![ChangedFile {
            path: "src/ui/a.ts".into(),
            status: "modified".into(),
            ..Default::default()
        }];
        let r = build_results(&files, &a, &shipped_paths(&[]));
        let imports: Vec<(&str, &str, Option<i64>)> = r
            .imports
            .iter()
            .map(|i| (i.module.as_str(), i.direction.as_str(), i.start_line))
            .collect();
        assert_eq!(
            imports,
            vec![
                ("../store/x", "added", Some(3)),
                ("./old", "removed", Some(3))
            ]
        );
    }

    const BEFORE: &str = "fn keep() -> u32 {\n    1\n}\n\nfn grow(a: u32) -> u32 {\n    a\n}\n";
    const AFTER: &str = "fn keep() -> u32 {\n    1\n}\n\nfn grow(a: u32, b: u32) -> u32 {\n    if a > b {\n        a\n    } else {\n        b\n    }\n}\n\nfn fresh() {}\n";

    async fn rows(svc: &crate::Services, sql: &str, id: i64) -> serde_json::Value {
        let out = crate::sql_gateway::SqlGateway::new(svc.db.clone())
            .query_sql(sql, vec![oxplow_db::SqlCell::Int(id)], None)
            .await
            .unwrap();
        serde_json::to_value(out.rows).unwrap()
    }

    /// A change of more than `MAX_ANALYZED_FILES` files reads the files the
    /// languages parse first (not `vendored` or lockfiles; a `generated` one
    /// isn't tracked at all), so
    /// a source file sorting after them is still analysed, and the change
    /// records how many of its files the analysis read.
    #[tokio::test]
    async fn a_large_change_analyses_its_source_files_first() {
        let f = crate::test_fixtures::services_with_thread().await;
        f.svc.config.write().unwrap().files.kinds.extend(
            [("vendored", "vendor/**"), ("lockfile", "**/Cargo.lock")].map(|(kind, glob)| {
                oxplow_config::FileKindRule {
                    kind: kind.into(),
                    glob: glob.into(),
                    beside: None,
                    label: None,
                }
            }),
        );
        crate::config_reactors::restate_file_kinds(&f.svc)
            .await
            .unwrap();
        let root = f.svc.layout.project_dir.clone();
        std::fs::write(root.join("README.md"), "base\n").unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::create_dir_all(root.join("vendor")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        for i in 0..MAX_ANALYZED_FILES + 5 {
            std::fs::write(
                root.join(format!("vendor/g{i:03}.rs")),
                format!("fn g{i}() {{}}\n"),
            )
            .unwrap();
        }
        std::fs::write(root.join("Cargo.lock"), "version = 3\n").unwrap();
        std::fs::write(root.join("src/z.rs"), "fn fresh() {}\n").unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "big");
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Commit {
                sha,
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, name FROM v_change_function WHERE change_id = ?1 AND path NOT LIKE 'vendor/%'",
                c.id
            )
            .await,
            serde_json::json!([["src/z.rs", "fresh"]])
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT analyzed_files, changed_files FROM v_change WHERE id = ?1",
                c.id
            )
            .await,
            serde_json::json!([[MAX_ANALYZED_FILES, MAX_ANALYZED_FILES + 7]])
        );
    }

    #[tokio::test]
    async fn weakened_tests_are_counted_on_both_sides() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("tests/it.rs"),
            "#[test]\nfn a() {\n    assert_eq!(1, 1);\n    assert!(true);\n}\n\n#[test]\nfn b() {\n    assert!(true);\n}\n",
        )
        .unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(
            root.join("tests/it.rs"),
            "#[test]\n#[ignore]\nfn a() {\n    assert_eq!(1, 1);\n}\n",
        )
        .unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "weaken");
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Commit {
                sha,
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, tests_before, tests_after, assertions_before, assertions_after, \
                 skips_before, skips_after FROM v_change_test_file WHERE change_id = ?1",
                c.id
            )
            .await,
            serde_json::json!([["tests/it.rs", 2, 1, 3, 1, 0, 1]])
        );
    }

    /// Analyzing a change reads each side's bytes: under "Track changes
    /// only" a snapshot-to-snapshot change is left as it was (not done,
    /// not failed) rather than analyzed from nothing.
    #[tokio::test]
    async fn a_snapshot_change_is_not_analyzed_without_contents() {
        let f = crate::test_fixtures::services_with_thread().await;
        f.svc
            .snapshot_captures
            .set_content_policy(crate::snapshot_capture::ContentPolicy::HashesOnly);
        let (start, end): (i64, i64) = (
            f.svc
                .snapshot_store
                .create_snapshot(oxplow_domain::StreamId::new(1))
                .await
                .unwrap(),
            f.svc
                .snapshot_store
                .create_snapshot(oxplow_domain::StreamId::new(1))
                .await
                .unwrap(),
        );
        let turn: i64 = f
            .svc
            .db
            .transaction(move |c| {
                // A turn that began at the first take and ended at the last:
                // its points on the line are found by time.
                c.execute(
                    "INSERT INTO agent_turn (thread_id, prompt, started_at, ended_at)
                     VALUES (1, 'p', (SELECT created_at FROM snapshot WHERE id = ?1),
                                     (SELECT created_at FROM snapshot WHERE id = ?2))",
                    rusqlite::params![start, end],
                )
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))?;
                Ok(c.last_insert_rowid())
            })
            .await
            .unwrap();
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Turn {
                turn_id: oxplow_domain::AgentTurnId::new(turn).to_string(),
            },
        )
        .await
        .unwrap();
        assert_ne!(c.status, "done");
        assert_ne!(c.status, "failed");
    }

    /// P2.10: a turn diffs its start snapshot → its end snapshot
    /// — everything the turn changed, even across a snapshot taken in the
    /// middle (a run's measured take mid-turn).
    #[tokio::test]
    async fn a_turn_diffs_from_where_it_started_to_where_it_ended() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        let capture = crate::snapshot_capture::SnapshotCaptureService::new(
            f.svc.snapshot_store.clone(),
            f.svc.blobs.clone(),
            root.clone(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            oxplow_domain::StreamId::new(1),
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(std::time::Duration::ZERO)
        .with_predrain_delay(std::time::Duration::ZERO);
        let take = |path: &str, body: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
            capture.mark_dirty(full, oxplow_fs_watch::WatchEventKind::Other);
            capture.request_snapshot(crate::snapshot_capture::TakeRequest {
                trigger: oxplow_domain::snapshot::SnapshotTrigger::Manual,
                thread_id: None,
                turn_id: None,
                budget: None,
                provider: None,
            })
        };
        let start = take("src/a.rs", BEFORE).await.unwrap().unwrap();
        let _mid = take("src/a.rs", AFTER).await.unwrap().unwrap();
        let end = take("src/b.rs", "pub fn b() {}\n").await.unwrap().unwrap();
        let (ended, running): (i64, i64) = f
            .svc
            .db
            .transaction(move |c| {
                // A turn that began at the first take and ended at the last
                // (or is still running): its points are found by time.
                let ins = |snap: Option<i64>| {
                    c.execute(
                        "INSERT INTO agent_turn (thread_id, prompt, started_at, ended_at)
                         VALUES (1, 'p', (SELECT created_at FROM snapshot WHERE id = ?1),
                                         (SELECT created_at FROM snapshot WHERE id = ?2))",
                        rusqlite::params![start, snap],
                    )
                    .map(|_| c.last_insert_rowid())
                    .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
                };
                Ok((ins(Some(end))?, ins(None)?))
            })
            .await
            .unwrap();

        let turn_id = oxplow_domain::AgentTurnId::new(ended).to_string();
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Turn {
                turn_id: turn_id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            (c.kind.as_str(), c.target.as_str(), c.status.as_str()),
            ("turn", ended.to_string().as_str(), "done")
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status FROM v_change_file WHERE change_id = ?1 ORDER BY path",
                c.id
            )
            .await,
            serde_json::json!([["src/a.rs", "modified"], ["src/b.rs", "added"]])
        );

        // A turn still running has no end, so no change to analyze.
        let err = ensure_change(
            &f.svc,
            ChangeTarget::Turn {
                turn_id: oxplow_domain::AgentTurnId::new(running).to_string(),
            },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, oxplow_domain::DomainError::NotFound),
            "{err:?}"
        );
    }

    /// A turn ends at the take it left the tree at, not at the next take
    /// after it: one another writer made after the turn closed is not the
    /// turn's.
    #[tokio::test]
    async fn a_turn_ends_at_its_last_take_not_the_next_writers() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        let capture = crate::snapshot_capture::SnapshotCaptureService::new(
            f.svc.snapshot_store.clone(),
            f.svc.blobs.clone(),
            root.clone(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            oxplow_domain::StreamId::new(1),
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(std::time::Duration::ZERO)
        .with_predrain_delay(std::time::Duration::ZERO);
        let take = |path: &str, body: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
            capture.mark_dirty(full, oxplow_fs_watch::WatchEventKind::Other);
            capture.request_snapshot(crate::snapshot_capture::TakeRequest {
                trigger: oxplow_domain::snapshot::SnapshotTrigger::Manual,
                thread_id: None,
                turn_id: None,
                budget: None,
                provider: None,
            })
        };
        let s0 = take("src/a.rs", BEFORE).await.unwrap().unwrap();
        let s1 = take("src/a.rs", AFTER).await.unwrap().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        // The turn closed after its last take.
        let turn: i64 = f
            .svc
            .db
            .transaction(move |c| {
                c.execute(
                    "INSERT INTO agent_turn (thread_id, prompt, started_at, ended_at)
                     VALUES (1, 'p', (SELECT created_at FROM snapshot WHERE id = ?1),
                             strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                    rusqlite::params![s0],
                )
                .map_err(oxplow_db::map_sql_err)?;
                Ok(c.last_insert_rowid())
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let _other = take("src/c.rs", "pub fn c() {}\n").await.unwrap().unwrap();
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Turn {
                turn_id: oxplow_domain::AgentTurnId::new(turn).to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(c.head_revision, Some(Revision::Snapshot(s1)));
    }

    /// A request diffs from where its first turn on the stream started to
    /// where its last one ended, limited to the files its turns changed: a
    /// file the person changed between its turns is not the request's.
    /// While one of its turns runs, its head is the working tree.
    #[tokio::test]
    async fn a_request_diffs_its_turns_span_limited_to_its_files() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        let capture = crate::snapshot_capture::SnapshotCaptureService::new(
            f.svc.snapshot_store.clone(),
            f.svc.blobs.clone(),
            root.clone(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            oxplow_domain::StreamId::new(1),
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(std::time::Duration::ZERO)
        .with_predrain_delay(std::time::Duration::ZERO);
        let take = |path: &str, body: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
            capture.mark_dirty(full, oxplow_fs_watch::WatchEventKind::Other);
            capture.request_snapshot(crate::snapshot_capture::TakeRequest {
                trigger: oxplow_domain::snapshot::SnapshotTrigger::Manual,
                thread_id: None,
                turn_id: None,
                budget: None,
                provider: None,
            })
        };
        // The turns are recorded as they happen: each opens, the take
        // captures its file, it closes. The person's c.rs lands between
        // the request's two turns.
        let exec = |sql: &'static str, args: Vec<i64>| {
            let db = f.svc.db.clone();
            async move {
                db.transaction(move |c| {
                    c.execute(sql, rusqlite::params_from_iter(args.iter()))
                        .map_err(oxplow_db::map_sql_err)?;
                    Ok(c.last_insert_rowid())
                })
                .await
                .unwrap()
            }
        };
        let open = "INSERT INTO agent_turn (thread_id, prompt, request_id, started_at)
                    VALUES (1, 'p', ?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))";
        let close =
            "UPDATE agent_turn SET ended_at = (SELECT created_at FROM snapshot WHERE id = ?2)
                      WHERE id = ?1";
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(5));
        let request = exec("INSERT INTO request (thread_id) VALUES (1)", vec![]).await;
        let _s0 = take("src/a.rs", BEFORE).await.unwrap().unwrap();
        pause().await;
        let first = exec(open, vec![request]).await;
        pause().await;
        let s1 = take("src/a.rs", AFTER).await.unwrap().unwrap();
        exec(close, vec![first, s1]).await;
        pause().await;
        let _s2 = take("src/c.rs", "pub fn c() {}\n").await.unwrap().unwrap();
        pause().await;
        let second = exec(open, vec![request]).await;
        pause().await;
        let s3 = take("src/b.rs", "pub fn b() {}\n").await.unwrap().unwrap();
        exec(close, vec![second, s3]).await;
        let running = exec("INSERT INTO request (thread_id) VALUES (1)", vec![]).await;
        pause().await;
        exec(open, vec![running]).await;

        let c = ensure_change(
            &f.svc,
            ChangeTarget::Request {
                request_id: oxplow_domain::RequestId::new(request).to_string(),
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            (c.kind.as_str(), c.target.as_str(), c.status.as_str()),
            ("request", request.to_string().as_str(), "done")
        );
        assert_eq!(c.head_revision, Some(Revision::Snapshot(s3)));
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status FROM v_change_file WHERE change_id = ?1 ORDER BY path",
                c.id
            )
            .await,
            serde_json::json!([["src/a.rs", "modified"], ["src/b.rs", "added"]])
        );

        let live = ensure_change(
            &f.svc,
            ChangeTarget::Request {
                request_id: oxplow_domain::RequestId::new(running).to_string(),
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(live.head_revision, Some(Revision::Working));
    }

    #[tokio::test]
    async fn a_commit_is_analyzed_again_when_its_languages_change() {
        // Analyzed with no language pack on, a commit has files and no
        // functions; turning the Rust pack on is new input, so the same
        // commit is analyzed again and its functions appear.
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "change");
        let shipped = f.svc.languages.current();
        f.svc
            .languages
            .swap(oxplow_code_metrics::Languages::default());
        let target = || ChangeTarget::Commit {
            sha: sha.clone(),
            stream_id: None,
        };
        let before = ensure_change(&f.svc, target()).await.unwrap();
        let fns = |id| {
            let svc = f.svc.clone();
            async move {
                rows(
                    &svc,
                    "SELECT name FROM v_change_function WHERE change_id = ?1 ORDER BY name",
                    id,
                )
                .await
            }
        };
        assert_eq!(fns(before.id).await, serde_json::json!([]));
        f.svc.languages.swap((*shipped).clone());
        let after = ensure_change(&f.svc, target()).await.unwrap();
        assert_eq!(after.id, before.id);
        assert_eq!(
            fns(after.id).await,
            serde_json::json!([["fresh"], ["grow"]])
        );
    }

    #[tokio::test]
    async fn a_commit_is_analyzed_again_when_what_makes_a_test_changes() {
        // Which files are tests comes from the enabled test conventions and
        // the project's `testPaths`: a change to either is new input, so
        // the same commit is analyzed again and its test files move.
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("checks")).unwrap();
        std::fs::write(root.join("tests/it.rs"), BEFORE).unwrap();
        std::fs::write(root.join("checks/a.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("tests/it.rs"), AFTER).unwrap();
        std::fs::write(root.join("checks/a.rs"), AFTER).unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "change");
        let target = || ChangeTarget::Commit {
            sha: sha.clone(),
            stream_id: None,
        };
        let tests = |id| {
            let svc = f.svc.clone();
            async move {
                rows(
                    &svc,
                    "SELECT path FROM v_change_file WHERE change_id = ?1 AND is_test = 1 ORDER BY path",
                    id,
                )
                .await
            }
        };
        f.svc
            .test_conventions
            .swap(crate::test_conventions::TestConventions::default());
        let none = ensure_change(&f.svc, target()).await.unwrap();
        assert_eq!(tests(none.id).await, serde_json::json!([]));

        f.svc
            .test_conventions
            .swap(crate::test_conventions::TestConventions::shipped());
        let shipped = ensure_change(&f.svc, target()).await.unwrap();
        assert_eq!(shipped.id, none.id);
        assert_eq!(
            tests(shipped.id).await,
            serde_json::json!([["tests/it.rs"]])
        );

        f.svc
            .config
            .write()
            .unwrap()
            .testing
            .test_paths
            .push("checks/**".into());
        let own = ensure_change(&f.svc, target()).await.unwrap();
        assert_eq!(
            tests(own.id).await,
            serde_json::json!([["checks/a.rs"], ["tests/it.rs"]])
        );
    }

    #[tokio::test]
    async fn a_commit_is_analyzed_once_and_stored() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "change");

        let c = ensure_change(
            &f.svc,
            ChangeTarget::Commit {
                sha: sha.clone(),
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            (c.kind.as_str(), c.target.as_str(), c.status.as_str()),
            ("commit", sha.as_str(), "done")
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status, additions > 0 FROM v_change_file WHERE change_id = ?1",
                c.id
            )
            .await,
            serde_json::json!([["src/lib.rs", "modified", 1]])
        );
        assert_eq!(
            rows(&f.svc, "SELECT name, status, signature_changed FROM v_change_function WHERE change_id = ?1 ORDER BY name", c.id).await,
            serde_json::json!([["fresh", "added", 0], ["grow", "modified", 1]])
        );
        // Its duplicate scan has stored (it stamps the change), so what
        // follows hears only the read.
        for _ in 0..200 {
            if f.svc
                .change_store
                .awaiting_duplicates()
                .await
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // HEAD resolves to the same commit, so it's the same change — read,
        // not written: a write announces `v_change`, and a page re-asks on
        // every announcement.
        let mut changes = f.svc.db.subscribe_changes();
        let again = ensure_change(
            &f.svc,
            ChangeTarget::Commit {
                sha: "HEAD".into(),
                stream_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!((again.id, again.computed_at), (c.id, c.computed_at));
        while let Ok(t) = changes.try_recv() {
            assert!(
                !t.tables.contains("change"),
                "a cached change was written: {:?}",
                t.tables
            );
        }
    }

    /// One `change.analyzed` per stored analysis and one per stored
    /// duplicate scan; a rerun whose inputs didn't move logs none.
    #[tokio::test]
    async fn a_stored_analysis_and_its_duplicate_scan_each_log_change_analyzed() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "change");
        let target = || ChangeTarget::Commit {
            sha: sha.clone(),
            stream_id: None,
        };
        let c = ensure_change(&f.svc, target()).await.unwrap();
        let phases = || async {
            f.svc
                .db
                .read(|c| {
                    let mut st = c
                        .prepare(
                            "SELECT json_extract(payload, '$.phase'), json_extract(payload, '$.change_id'),
                                    json_extract(payload, '$.kind'), json_extract(payload, '$.stream_id')
                             FROM event_log WHERE type = 'change.analyzed' ORDER BY seq",
                        )
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = st
                        .query_map([], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?,
                            ))
                        })
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
        };
        for _ in 0..200 {
            if phases().await.len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let want = vec![
            ("files".to_string(), c.id, "commit".to_string(), c.stream_id),
            (
                "duplicates".to_string(),
                c.id,
                "commit".to_string(),
                c.stream_id,
            ),
        ];
        assert_eq!(phases().await, want);
        refresh_change(&f.svc, target()).await.unwrap();
        ensure_change(&f.svc, target()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(phases().await, want, "an unchanged rerun logs nothing");
    }

    #[tokio::test]
    async fn the_working_tree_is_recomputed_when_refreshed() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        let target = ChangeTarget::Working {
            stream_id: oxplow_domain::StreamId::new(1).to_string(),
        };

        let c = ensure_change(&f.svc, target.clone()).await.unwrap();
        assert_eq!(c.kind, "working");
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path FROM v_change_file WHERE change_id = ?1",
                c.id
            )
            .await,
            serde_json::json!([["src/lib.rs"]])
        );
        std::fs::write(root.join("src/other.rs"), "fn x() {}\n").unwrap();
        let cached = ensure_change(&f.svc, target.clone()).await.unwrap();
        assert_eq!(
            rows(
                &f.svc,
                "SELECT count(*) FROM v_change_file WHERE change_id = ?1",
                cached.id
            )
            .await,
            serde_json::json!([[1]]),
            "ensuring reads the stored analysis; the consumer refreshes it"
        );
        let fresh = refresh_change(&f.svc, target).await.unwrap();
        assert_eq!(fresh.id, c.id);
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path FROM v_change_file WHERE change_id = ?1 ORDER BY path",
                fresh.id
            )
            .await,
            serde_json::json!([["src/lib.rs"], ["src/other.rs"]])
        );
    }

    /// Stage one — which files changed, with status and line
    /// counts, and for the working tree git's in-progress operation and
    /// conflicts — is stored on its own, stamped with what it saw, and
    /// leaves the deep analysis alone.
    #[tokio::test]
    async fn refreshing_files_stores_the_file_list_alone() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), BEFORE).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/lib.rs"), AFTER).unwrap();
        std::fs::write(root.join("src/new.rs"), "fn n() {}\n").unwrap();
        let target = ChangeTarget::Working {
            stream_id: oxplow_domain::StreamId::new(1).to_string(),
        };
        let c = refresh_files(&f.svc, target.clone()).await.unwrap();
        assert_eq!(
            rows(
                &f.svc,
                "SELECT path, status, additions > 0 FROM v_change_file WHERE change_id = ?1 ORDER BY path",
                c.id
            )
            .await,
            serde_json::json!([["src/lib.rs", "modified", 1], ["src/new.rs", "added", 1]])
        );
        assert_eq!(
            rows(
                &f.svc,
                "SELECT files_at IS NOT NULL, files_events_to IS NOT NULL, conflicted, in_progress,
                        (SELECT count(*) FROM v_change_function WHERE change_id = ?1)
                 FROM v_change WHERE id = ?1",
                c.id
            )
            .await,
            serde_json::json!([[1, 1, 0, null, 0]]),
            "stamped; no conflicts; the deep analysis untouched"
        );

        // A merge that stopped on a conflict: the operation and the
        // conflicted file show.
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap()
        };
        git(&["checkout", "-q", "--", "src/lib.rs"]);
        std::fs::remove_file(root.join("src/new.rs")).unwrap();
        git(&["checkout", "-q", "-b", "other"]);
        std::fs::write(root.join("src/lib.rs"), "fn a() -> i32 {\n    3\n}\n").unwrap();
        git(&["commit", "-qam", "other"]);
        git(&["checkout", "-q", "-"]);
        std::fs::write(root.join("src/lib.rs"), "fn a() -> i32 {\n    4\n}\n").unwrap();
        git(&["commit", "-qam", "mine"]);
        git(&["merge", "-q", "other"]);
        let c = refresh_files(&f.svc, target).await.unwrap();
        assert_eq!(
            rows(
                &f.svc,
                "SELECT conflicted, in_progress FROM v_change WHERE id = ?1",
                c.id
            )
            .await,
            serde_json::json!([[1, "merge"]])
        );
    }

    #[tokio::test]
    async fn duplicates_of_changed_files_arrive_after_the_main_analysis() {
        let f = crate::test_fixtures::services_with_thread().await;
        let root = f.svc.layout.project_dir.clone();
        let body = "pub fn tally(items: &[u32]) -> u32 {\n    let mut total = 0;\n    for item in items {\n        if *item > 10 {\n            total += item * 2;\n        } else {\n            total += item + 1;\n        }\n    }\n    total\n}\n";
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), body).unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        std::fs::write(root.join("src/b.rs"), body.replace("tally", "count_up")).unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "copy");
        let c = ensure_change(
            &f.svc,
            ChangeTarget::Commit {
                sha: sha.clone(),
                stream_id: None,
            },
        )
        .await
        .unwrap();
        for _ in 0..200 {
            let got = rows(
                &f.svc,
                "SELECT path, peer_path FROM v_change_duplicate WHERE change_id = ?1",
                c.id,
            )
            .await;
            if got != serde_json::json!([]) {
                assert_eq!(got, serde_json::json!([["src/b.rs", "src/a.rs"]]));
                // The scan is on the code-quality record too, at the commit,
                // with both halves of the pair.
                assert_eq!(
                    rows(
                        &f.svc,
                        "SELECT s.status, s.revision, f.path FROM v_code_quality_scan s \
                         JOIN v_code_quality_finding f ON f.scan_id = s.id WHERE ?1 > 0 ORDER BY f.path",
                        c.id,
                    )
                    .await,
                    serde_json::json!([
                        ["done", format!("git:{sha}"), "src/a.rs"],
                        ["done", format!("git:{sha}"), "src/b.rs"]
                    ])
                );
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("no duplicates stored");
    }

    /// Duplicate scans parse the whole tree, so one runs at a time across
    /// every change: a second change's request queues behind the first,
    /// a newer request for a change replaces its queued one, and the
    /// worker drains them before it stops.
    #[test]
    fn duplicate_scans_run_one_at_a_time_and_only_the_latest_per_change() {
        let q = DupQueue::default();
        let job = |g: i64| DupJob {
            events_to: g,
            root: std::path::PathBuf::from("/r"),
            revision: Revision::Working,
            changed: vec!["a.rs".into()],
        };
        assert!(q.submit(1, job(1)), "first request starts the worker");
        assert!(!q.submit(1, job(2)), "the worker is running: queued");
        assert!(
            !q.submit(2, job(5)),
            "another change queues too, no second worker"
        );
        assert!(
            !q.submit(1, job(3)),
            "a newer request replaces the queued one"
        );
        let mut drained: Vec<(i64, i64)> = std::iter::from_fn(|| q.next())
            .map(|(change, j)| (change, j.events_to))
            .collect();
        drained.sort();
        assert_eq!(drained, vec![(1, 3), (2, 5)]);
        assert!(
            q.submit(1, job(4)),
            "drained: the next request starts a new worker"
        );
    }
}
