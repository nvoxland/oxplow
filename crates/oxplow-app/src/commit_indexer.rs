//! Mirror git commit edges into the unified `page_ref` graph.
//!
//! For every commit we walk:
//! - The diff against parent#0 produces `(git-commit:<sha>) --
//!   touched_file --> (file:<path>)` edges.
//! - The commit message (subject + body) is run through the shared
//!   ref extractor so `(git-commit:<sha>) --record_mention/
//!   wikilink/finding_mention--> (target)` edges appear too.
//!
//! Idempotent. The indexer uses [`SqlitePageRefStore::replace_source`]
//! per commit, so re-walking the same commit set is a no-op. A
//! stored commit is skipped ([`unindexed`]): the diff + edge build is the
//! only expensive step, the probe is one indexed SELECT.
//!
//! The boot path scans the commits reachable from every stream's head
//! down to the ones already stored ([`IndexDepth`]) (so a worktree stream's own commits are in `v_commit`);
//! the [`OxplowEvent::VcsRefsChanged`] subscriber re-runs the same scan
//! on every ref movement (debounced upstream by `GitRefsWatcher`). The
//! same pass restates `v_branch` and `v_tag`. Everything reads through
//! the VCS capability (`.context/vcs.md`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use oxplow_db::page_ref_projections::{
    RT_BODY_COMMIT, RT_BODY_FINDING, RT_BODY_RECORD, RT_TOUCHED_FILE,
};
use oxplow_db::{PageRefEdge, SqlitePageRefStore};
use oxplow_domain::uri::build;
use oxplow_domain::uri::extract;
use oxplow_domain::uri::resources::ResourceRegistry;
use oxplow_domain::vcs::{Branch, LogQuery, RevisionDetail, Vcs};

/// How far a pass walks from a head. It reads `window` revisions, and
/// while the oldest it read was new (new history is longer than the
/// window — a big pull), doubles it and reads on, up to `max`. So new
/// history up to `max` deep is indexed whole, with no gap below a
/// window. `max` is also the horizon: a first boot on a long history
/// indexes the newest `max`, and older history stays out (as does the
/// rest of a single ref move of more than `max` new revisions).
#[derive(Debug, Clone, Copy)]
pub struct IndexDepth {
    pub window: usize,
    pub max: usize,
}

impl IndexDepth {
    /// The boot and ref-change scans: 500 at a time, 5000 at most.
    pub const DEFAULT: IndexDepth = IndexDepth {
        window: 500,
        max: 5000,
    };
}

/// Pure: build the edge set for one commit. Exposed so tests can
/// exercise the projection independently of a real repo.
pub fn commit_edges(kinds: &ResourceRegistry, detail: &RevisionDetail) -> Vec<PageRefEdge> {
    let sha = detail.info.id.as_str();
    let source = build::commit_uri(sha);
    let mut out = Vec::new();
    // touched-file edges from the diff.
    for f in &detail.files {
        if f.path.is_empty() {
            continue;
        }
        out.push(PageRefEdge::new(
            &source,
            build::file_uri(&f.path),
            RT_TOUCHED_FILE,
        ));
    }
    // Parsed-message edges. Subject + body run through the shared
    // extractor so the same wikilink + inline-mention rules that
    // apply to knowledge page bodies and task descriptions also apply to
    // commit messages.
    let mut combined = String::new();
    combined.push_str(&detail.info.subject);
    if !detail.body.is_empty() {
        combined.push('\n');
        combined.push_str(&detail.body);
    }
    let refs = extract(kinds, &combined);
    for record in refs.records {
        out.push(PageRefEdge::new(&source, record, RT_BODY_RECORD));
    }
    for f in refs.findings {
        out.push(PageRefEdge::new(
            &source,
            build::finding_uri(&f),
            RT_BODY_FINDING,
        ));
    }
    for c in refs.commits {
        // Don't self-link if the message happens to mention its own
        // sha; commits referencing OTHER commits is fine.
        if c == sha || sha.starts_with(&c) {
            continue;
        }
        out.push(PageRefEdge::new(
            &source,
            build::commit_uri(&c),
            RT_BODY_COMMIT,
        ));
    }
    out
}

/// The revisions reachable from workspace `ws`'s head that aren't stored
/// yet, as deep as `depth` says, each after its parents. Stored in that
/// order, a stored commit's history is stored too: a pass that is cut off
/// leaves the newest commits out, and the next one finds them all.
async fn unindexed(
    vcs: &dyn Vcs,
    ws: &Path,
    git: &oxplow_db::SqliteGitStore,
    depth: IndexDepth,
) -> Vec<String> {
    // The new ones, newest first, and each one's parents.
    let mut found: Vec<String> = Vec::new();
    let mut parents_of: HashMap<String, Vec<String>> = HashMap::new();
    let mut limit = depth.window.min(depth.max);
    loop {
        let log = vcs
            .log(
                ws,
                LogQuery {
                    limit: Some(limit as u32),
                    ..LogQuery::default()
                },
            )
            .await
            .unwrap_or_default();
        let exhausted = log.len() < limit;
        let oldest = log.last().map(|i| i.id.clone());
        for info in log {
            if parents_of.contains_key(&info.id) || git.has_commit(&info.id).await.unwrap_or(false)
            {
                continue;
            }
            found.push(info.id.clone());
            parents_of.insert(info.id, info.parents);
        }
        // The walk goes on below the window only while its oldest
        // revision was new: new history is longer than the window.
        let oldest_was_new = oldest.is_some_and(|o| parents_of.contains_key(&o));
        if !oldest_was_new || exhausted || limit >= depth.max {
            break;
        }
        limit = (limit * 2).min(depth.max);
    }
    // Then the parents, until a stored commit is reached: history the
    // window's date order left out (a merged branch dated before everything
    // in it) is still new.
    let mut unreached: Vec<String> = parents_of.values().flatten().cloned().collect();
    while let Some(sha) = unreached.pop() {
        if found.len() >= depth.max {
            break;
        }
        if parents_of.contains_key(&sha) || git.has_commit(&sha).await.unwrap_or(false) {
            continue;
        }
        if let Ok(Some(detail)) = vcs.revision(ws, &sha).await {
            unreached.extend(detail.info.parents.iter().cloned());
            found.push(sha.clone());
            parents_of.insert(sha, detail.info.parents);
        }
    }
    parents_first(&found, &parents_of)
}

/// `found`, each after those of its parents that are in `parents_of`.
fn parents_first(found: &[String], parents_of: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut ordered = Vec::with_capacity(found.len());
    let mut seen: HashSet<&str> = HashSet::new();
    for start in found {
        // (revision, whether its parents are done)
        let mut stack = vec![(start.as_str(), false)];
        while let Some((sha, done)) = stack.pop() {
            if done {
                ordered.push(sha.to_string());
                continue;
            }
            let Some(parents) = parents_of.get(sha) else {
                continue;
            };
            if seen.insert(sha) {
                stack.push((sha, true));
                stack.extend(parents.iter().map(|p| (p.as_str(), false)));
            }
        }
    }
    ordered
}

/// Index commit `sha` when the index lacks it: a query named it
/// (`crate::on_demand`), so it is read whatever the index's horizon. Read
/// in `stream`'s workspace (none: the primary checkout). Whether it is
/// indexed now: false when the workspace's VCS doesn't know it by that
/// full id — a dead link, which the query answers with no rows.
///
/// A commit the scan hasn't reached yet is new history: the workspace's
/// scan runs first, so it is indexed and logged as the scan always does
/// (`vcs.commit.indexed`, which links its requests). One still missing is old
/// history, past the horizon: stored and linked, not logged.
pub async fn ensure_commit(
    svc: &crate::Services,
    stream: Option<i64>,
    sha: &str,
) -> Result<bool, oxplow_domain::DomainError> {
    if svc.git_store.has_commit(sha).await? {
        return Ok(true);
    }
    let stream = stream.map(oxplow_domain::StreamId::new);
    let ws = svc
        .worktrees
        .resolve(stream.map(|s| s.to_string()).as_deref())
        .await
        .into_local_path();
    // A query compares the full id: another spelling of it reads no row
    // however it is stored.
    match svc.vcs.resolve(&ws, sha).await {
        Ok(full) if full == sha => {}
        _ => return Ok(false),
    }
    index_workspace(svc, &ws, stream).await;
    if svc.git_store.has_commit(sha).await? {
        return Ok(true);
    }
    let vocabulary = svc.vocabulary.current();
    let Some(committed) = index_one(
        &vocabulary.resources,
        &*svc.vcs,
        &ws,
        &svc.page_ref_store,
        &svc.git_store,
        sha,
    )
    .await
    else {
        return Ok(false);
    };
    crate::commit_links::link_commit(svc, &ws, sha, committed).await?;
    Ok(true)
}

/// Store and project one revision; when it was committed, if it was stored.
async fn index_one(
    kinds: &ResourceRegistry,
    vcs: &dyn Vcs,
    ws: &Path,
    page_refs: &SqlitePageRefStore,
    git: &oxplow_db::SqliteGitStore,
    sha: &str,
) -> Option<oxplow_domain::Timestamp> {
    let Ok(Some(detail)) = vcs.revision(ws, sha).await else {
        return None;
    };
    let edges = commit_edges(kinds, &detail);
    if let Err(e) = page_refs
        .replace_source(&build::commit_uri(sha), edges)
        .await
    {
        tracing::warn!(?e, %sha, "commit indexer write failed");
        return None;
    }
    if let Err(e) = git.upsert_commit(commit_row(&detail)).await {
        tracing::warn!(?e, %sha, "commit indexer: storing the commit failed");
        return None;
    }
    Some(oxplow_domain::Timestamp::from_unix_ms(
        detail.info.time * 1000,
    ))
}

/// Index new revisions from every stream's head and restate the branch
/// and tag lists. Returns the number of revisions newly indexed.
pub async fn refresh(svc: &crate::Services) -> usize {
    use oxplow_domain::stores::StreamStore as _;
    let streams = svc.stream_store.list().await.unwrap_or_default();
    // Each workspace once, with the first stream it's for.
    let mut workspaces: Vec<std::path::PathBuf> = Vec::new();
    let mut stream_of: Vec<Option<oxplow_domain::StreamId>> = Vec::new();
    for s in &streams {
        let ws = svc
            .worktrees
            .resolve(Some(&s.id.to_string()))
            .await
            .into_local_path();
        if !workspaces.contains(&ws) {
            workspaces.push(ws);
            stream_of.push(Some(s.id));
        }
    }
    let primary = svc.worktrees.project_dir().to_path_buf();
    if !workspaces.contains(&primary) {
        workspaces.insert(0, primary.clone());
        stream_of.insert(0, None);
    }
    let mut n = 0;
    for (ws, stream) in workspaces.iter().zip(&stream_of) {
        n += index_workspace(svc, ws, *stream).await;
    }
    // Which stream has a branch checked out is its workspace's head —
    // not the stream row, which the branch reconciler updates later. The
    // same scan says where each workspace is, detached or not.
    let mut checkouts: Vec<(i64, String)> = Vec::new();
    let mut heads: Vec<(i64, String)> = Vec::new();
    for s in &streams {
        let ws = svc
            .worktrees
            .resolve(Some(&s.id.to_string()))
            .await
            .into_local_path();
        if let Ok(head) = svc.vcs.head(&ws).await {
            if let Some(branch) = head.branch {
                checkouts.push((s.id.value(), branch));
            }
            if let Some(revision) = head.revision {
                heads.push((s.id.value(), revision));
            }
        }
    }
    refresh_refs(&*svc.vcs, &primary, &checkouts, &heads, &svc.git_store).await;
    n
}

/// Index the new history reachable from workspace `ws`'s head (found
/// from `stream`, when it is one's): each new commit stored, linked to
/// the requests whose work it holds, and logged. How many.
async fn index_workspace(
    svc: &crate::Services,
    ws: &Path,
    stream: Option<oxplow_domain::StreamId>,
) -> usize {
    let vocabulary = svc.vocabulary.current();
    let mut indexed = 0;
    for sha in unindexed(&*svc.vcs, ws, &svc.git_store, IndexDepth::DEFAULT).await {
        // Linked and logged as it is stored: a stored commit isn't visited
        // again, so one left for the end of a pass that is cut off would
        // never be.
        let Some(committed) = index_one(
            &vocabulary.resources,
            &*svc.vcs,
            ws,
            &svc.page_ref_store,
            &svc.git_store,
            &sha,
        )
        .await
        else {
            continue;
        };
        indexed += 1;
        if let Err(e) = crate::commit_links::link_commit(svc, ws, &sha, committed).await {
            tracing::warn!(?e, %sha, "linking a commit to its requests failed");
        }
        if let Some(stream) = stream {
            log_indexed(svc, stream, &sha, committed).await;
        }
    }
    indexed
}

/// `vcs.commit.indexed` for a commit found from `stream`'s workspace:
/// once per commit, however many streams reach it.
async fn log_indexed(
    svc: &crate::Services,
    stream: oxplow_domain::StreamId,
    sha: &str,
    committed: oxplow_domain::Timestamp,
) {
    use oxplow_domain::events::schema::{VcsCommitIndexed, VcsCommitIndexedV2};
    let env = oxplow_domain::Envelope::typed::<VcsCommitIndexed>(
        oxplow_domain::uri::build::system_source("commit_indexer"),
        &VcsCommitIndexedV2 {
            commit: sha.to_string(),
            stream: stream.to_string(),
            committed_at: committed.to_text(),
        },
    )
    .with_anchors(oxplow_domain::Anchors {
        stream_id: Some(stream),
        ..Default::default()
    })
    .with_subject([oxplow_domain::uri::build::commit_uri(sha)])
    .with_dedupe_key(format!("vcs.commit.indexed:{sha}"));
    match svc.event_log_store.append(env).await {
        Ok(_) | Err(oxplow_domain::DomainError::Constraint(_)) => {}
        Err(e) => tracing::warn!(?e, %sha, "logging an indexed commit failed"),
    }
}

/// The stored form of a revision.
fn commit_row(d: &RevisionDetail) -> oxplow_db::GitCommitRow {
    oxplow_db::GitCommitRow {
        sha: d.info.id.clone(),
        author: d.info.author.clone(),
        email: d.info.email.clone(),
        committed_secs: d.info.time,
        subject: d.info.subject.clone(),
        body: d.body.clone(),
        parents: d.info.parents.clone(),
        files: d
            .files
            .iter()
            .filter(|f| !f.path.is_empty())
            .map(|f| oxplow_db::GitCommitFileRow {
                path: f.path.clone(),
                status: f.status.as_str().to_string(),
                additions: f.additions as i64,
                deletions: f.deletions as i64,
            })
            .collect(),
    }
}

/// Restate `v_branch` — every local and remote-tracking branch with its
/// head, which stream (`(stream_id, branch)` pairs) has a local one
/// checked out, how far each local one has parted from its upstream, and
/// the default — and `v_tag`, and each stream's HEAD (`heads`, for
/// `v_stream.head_sha`).
pub async fn refresh_refs(
    vcs: &dyn Vcs,
    ws: &Path,
    streams: &[(i64, String)],
    heads: &[(i64, String)],
    git: &oxplow_db::SqliteGitStore,
) {
    let branches = vcs.branches(ws).await.unwrap_or_default();
    if let Err(e) = git.replace_branches(branch_rows(&branches, streams)).await {
        tracing::warn!(?e, "branch refresh failed");
    }
    if let Err(e) = git.replace_stream_heads(heads.to_vec()).await {
        tracing::warn!(?e, "stream head refresh failed");
    }
    let tags = vcs
        .tags(ws)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|t| oxplow_db::GitTagRow {
            name: t.name,
            sha: t.revision,
        })
        .collect();
    if let Err(e) = git.replace_tags(tags).await {
        tracing::warn!(?e, "tag refresh failed");
    }
}

/// Pure: branch refs + stream checkouts → stored rows.
fn branch_rows(branches: &[Branch], streams: &[(i64, String)]) -> Vec<oxplow_db::GitBranchRow> {
    branches
        .iter()
        .map(|b| {
            let local = b.remote.is_none();
            oxplow_db::GitBranchRow {
                name: b.name.clone(),
                kind: if local { "local" } else { "remote" }.into(),
                remote: b.remote.clone(),
                head_sha: b.head.clone(),
                stream_id: if local {
                    streams
                        .iter()
                        .find(|(_, br)| *br == b.name)
                        .map(|(id, _)| *id)
                } else {
                    None
                },
                is_default: b.is_default,
                upstream: b.upstream.clone(),
                ahead: b.ahead,
                behind: b.behind,
                subject: b.subject.clone(),
                committed_at: b
                    .time
                    .map(|s| oxplow_domain::Timestamp::from_unix_ms(s * 1000).to_text()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One pass over `ws`, stored at once. How many it stored.
    async fn index_new(
        ws: &Path,
        page_refs: &SqlitePageRefStore,
        git: &oxplow_db::SqliteGitStore,
        depth: IndexDepth,
    ) -> usize {
        let vcs = crate::vcs::GitProvider::default();
        let new = unindexed(&vcs, ws, git, depth).await;
        for sha in &new {
            index_one(&tasks_kinds(), &vcs, ws, page_refs, git, sha)
                .await
                .expect("stored");
        }
        new.len()
    }

    /// The core kinds with oxtask as the task tracker (`tsk<n>`).
    fn tasks_kinds() -> oxplow_domain::uri::resources::ResourceRegistry {
        use oxplow_domain::uri::resources::RecordIds;
        oxplow_domain::uri::resources::foundation()
            .clone()
            .with_record_ids(RecordIds::new(
                "oxplow/task",
                "oxtask",
                "provider",
                Some(r"tsk\d+"),
                true,
            ))
            .unwrap()
            .with_record_ids(RecordIds::new(
                "oxplow/knowledge",
                "oxwiki",
                "store",
                Some("[a-z0-9]+(-[a-z0-9]+)*"),
                false,
            ))
            .unwrap()
    }
    use oxplow_domain::vcs::{FileStatus, RevisionFile, RevisionInfo};

    fn commit(sha: &str, subject: &str, body: &str, paths: &[&str]) -> RevisionDetail {
        RevisionDetail {
            info: RevisionInfo {
                id: sha.into(),
                short_id: sha[..7.min(sha.len())].into(),
                author: "a".into(),
                email: "a@b".into(),
                time: 0,
                subject: subject.into(),
                parents: vec![],
            },
            body: body.into(),
            files: paths
                .iter()
                .map(|p| RevisionFile {
                    path: (*p).into(),
                    additions: 0,
                    deletions: 0,
                    status: FileStatus::Modified,
                })
                .collect(),
        }
    }

    #[test]
    fn touched_file_edges_from_diff() {
        let c = commit(
            "abc1234567890",
            "fix bug",
            "",
            &["src/app.rs", "src/lib.rs"],
        );
        let edges = commit_edges(&tasks_kinds(), &c);
        let files: std::collections::BTreeSet<_> = edges
            .iter()
            .filter(|e| e.ref_type == "touched_file")
            .map(|e| e.target.as_str())
            .collect();
        assert!(files.contains(oxplow_domain::uri::build::file_uri("src/app.rs").as_str()));
        assert!(files.contains(oxplow_domain::uri::build::file_uri("src/lib.rs").as_str()));
    }

    #[test]
    fn message_body_picks_up_task_and_knowledge_refs() {
        let c = commit(
            "abc1234567890",
            "Resolve tsk42 and clarify [[architecture]]",
            "see finding:fnd-7 for details",
            &[],
        );
        let edges = commit_edges(&tasks_kinds(), &c);
        let targets: Vec<_> = edges.iter().map(|e| e.target.clone()).collect();
        use oxplow_domain::uri::build;
        assert!(targets.contains(&"oxplow:oxplow/task?id=tsk42&provider=oxtask".to_string()));
        assert!(
            targets.contains(&"oxplow:oxplow/knowledge?id=architecture&store=oxwiki".to_string())
        );
        assert!(targets.contains(&build::finding_uri("fnd-7")));
    }

    #[test]
    fn self_referential_sha_is_dropped() {
        // If a commit message accidentally contains its own short
        // sha (e.g. "revert abc1234"), don't emit a self-loop.
        let c = commit("abc1234567890def", "revert abc1234", "", &[]);
        let edges = commit_edges(&tasks_kinds(), &c);
        assert!(
            !edges.iter().any(|e| e.ref_type == "commit_mention"
                && e.target == oxplow_domain::uri::build::commit_uri("abc1234")),
            "self-ref must be dropped"
        );
    }

    /// P5.B5: the indexer walks every stream's head, so a commit
    /// made only on a worktree stream's branch reaches `v_commit` (with its
    /// parents), `v_branch` marks the default branch, and tags are in
    /// `v_tag`. A stream's history is a recursive read from its head.
    /// A query that names a commit by its sha reads it whether or not the
    /// index has reached it: a new one is indexed as the scan indexes it
    /// (logged, so its requests link), one no head reaches is stored quietly,
    /// and one git doesn't know reads no rows and no error.
    #[tokio::test]
    async fn a_commit_a_query_names_is_indexed_on_demand() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let new = crate::test_fixtures::commit_all(&root, "new history");
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        let gone = crate::test_fixtures::commit_all(&root, "reset away");
        let out = std::process::Command::new("git")
            .args(["reset", "-q", "--hard", &new])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stream = svc.streams.ensure_primary().await.unwrap().id.value();
        let read = |sql: &'static str, sha: String| async move {
            svc.sql
                .run(
                    oxplow_db::SqlQuery::new(sql)
                        .positional(vec![oxplow_db::SqlCell::Text(sha)])
                        .stream(Some(stream)),
                )
                .await
                .unwrap()
                .rows
        };
        let subject = "SELECT subject FROM v_commit WHERE sha = ?1";
        let logged = |sha: String| async move {
            svc.sql
                .query_sql(
                    "SELECT count(*) FROM v_event WHERE type = 'vcs.commit.indexed' \
                     AND json_extract(payload, '$.commit') = ?1",
                    vec![oxplow_db::SqlCell::Text(sha)],
                    None,
                )
                .await
                .unwrap()
                .rows[0][0]
                .clone()
        };

        assert_eq!(
            read(subject, new.clone()).await,
            vec![vec![oxplow_db::SqlCell::Text("new history".into())]]
        );
        assert_eq!(logged(new.clone()).await, oxplow_db::SqlCell::Int(1));

        assert_eq!(
            read(
                "SELECT path FROM v_commit_file WHERE sha = ?1",
                gone.clone()
            )
            .await,
            vec![vec![oxplow_db::SqlCell::Text("b.txt".into())]]
        );
        assert_eq!(logged(gone.clone()).await, oxplow_db::SqlCell::Int(0));

        let unknown = "0".repeat(40);
        assert!(read(subject, unknown).await.is_empty());
        // Only the full id is a sha a query compares.
        assert!(read(subject, new[..7].to_string()).await.is_empty());
    }

    /// A run bounded to some datasets can't make another's rows: a query
    /// naming a commit's sha under a policy that refuses `v_commit` is
    /// refused before anything is indexed.
    #[tokio::test]
    async fn an_ungranted_query_makes_nothing_on_demand() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let sha = crate::test_fixtures::commit_all(&root, "not yet indexed");
        let stream = svc.streams.ensure_primary().await.unwrap().id.value();
        let mut query = oxplow_db::SqlQuery::new("SELECT subject FROM v_commit WHERE sha = ?1")
            .positional(vec![oxplow_db::SqlCell::Text(sha.clone())])
            .stream(Some(stream));
        query.dataset_policy = Some(oxplow_db::semantic_layer::DatasetReadPolicy::new(|_| {
            Err("not granted".into())
        }));
        assert!(svc.sql.run(query).await.is_err());
        let logged = svc
            .sql
            .query_sql(
                "SELECT count(*) FROM v_event WHERE type = 'vcs.commit.indexed' \
                 AND json_extract(payload, '$.commit') = ?1",
                vec![oxplow_db::SqlCell::Text(sha)],
                None,
            )
            .await
            .unwrap()
            .rows[0][0]
            .clone();
        assert_eq!(logged, oxplow_db::SqlCell::Int(0), "nothing was indexed");
    }

    #[tokio::test]
    async fn every_stream_head_is_indexed_and_history_reads_from_its_head() {
        let f = crate::test_fixtures::services_with_thread().await;
        let svc = &f.svc;
        let root = svc.layout.project_dir.clone();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let base = crate::test_fixtures::commit_all(&root, "base");
        let main = svc.vcs.head(&root).await.unwrap().branch.unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&root, &["tag", "v1"]);
        let side = svc
            .streams
            .create_worktree("b5-side", "Side", "b5-side", main.clone())
            .await
            .unwrap();
        let side_dir = std::path::PathBuf::from(&side.worktree_path);
        let _cleanup = scopeguard(side_dir.clone());
        std::fs::write(side_dir.join("side.txt"), "s\n").unwrap();
        git(&side_dir, &["add", "-A"]);
        git(
            &side_dir,
            &["commit", "-q", "-m", "only on the side branch"],
        );

        refresh(svc).await;
        let q = |sql: &'static str| async move {
            serde_json::to_value(svc.sql.query_sql(sql, vec![], None).await.unwrap().rows).unwrap()
        };
        assert_eq!(
            q("SELECT subject, parents FROM v_commit WHERE subject = 'only on the side branch'")
                .await,
            serde_json::json!([["only on the side branch", format!("[\"{base}\"]")]])
        );
        assert_eq!(
            q("SELECT name, is_default FROM v_branch WHERE kind = 'local' ORDER BY name").await,
            serde_json::json!([["b5-side", 0], [main, 1]])
        );
        // Each branch carries its head commit's subject and when it was made.
        assert_eq!(
            q("SELECT subject, committed_at LIKE '20%T%' FROM v_branch WHERE name = 'b5-side'")
                .await,
            serde_json::json!([["only on the side branch", 1]])
        );
        assert_eq!(
            q("SELECT name, sha FROM v_tag").await,
            serde_json::json!([["v1", base.clone()]])
        );
        // The side stream's history, from its branch head.
        assert_eq!(
            q("WITH RECURSIVE reach(sha) AS (
                   SELECT head_sha FROM v_branch WHERE name = 'b5-side' AND kind = 'local'
                   UNION
                   SELECT p.value FROM reach JOIN v_commit c ON c.sha = reach.sha, json_each(c.parents) p
                 )
                 SELECT c.subject FROM v_commit c JOIN reach USING (sha) ORDER BY c.subject")
            .await,
            serde_json::json!([["base"], ["init"], ["only on the side branch"]])
        );

        // a checkout the stream's row doesn't know yet (the branch
        // reconciler hasn't run): the branch a workspace has checked out
        // is its stream's, read from the workspace's head.
        git(&side_dir, &["checkout", "-q", "-b", "b5-moved"]);
        refresh(svc).await;
        let side_id = side.id.value();
        assert_eq!(
            q(
                "SELECT name, stream_id FROM v_branch WHERE kind = 'local' AND name LIKE 'b5-%'
               ORDER BY name"
            )
            .await,
            serde_json::json!([["b5-moved", side_id], ["b5-side", null]])
        );
    }

    /// Removes a sibling worktree directory when the test ends.
    fn scopeguard(dir: std::path::PathBuf) -> impl Drop {
        struct G(std::path::PathBuf);
        impl Drop for G {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        G(dir)
    }

    #[tokio::test]
    async fn a_repos_commits_are_indexed_once() {
        let dir = tempfile::tempdir().unwrap();
        // Build a tiny real git repo with one commit referencing wi-X.
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "a@b"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "a"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn main() {}").unwrap();
        std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(dir.path())
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-q", "-m", "fix tsk42 and touch [[architecture]]"])
            .current_dir(dir.path())
            .status()
            .unwrap();

        let db = oxplow_db::Database::in_memory();
        let page_refs = SqlitePageRefStore::new(db.clone());
        let git = oxplow_db::SqliteGitStore::new(db.clone());
        let n = index_new(
            dir.path(),
            &page_refs,
            &git,
            IndexDepth {
                window: 50,
                max: 50,
            },
        )
        .await;
        assert_eq!(n, 1, "should index the one commit");

        // The commit and its file read through v_*.
        let sl = crate::sql_gateway::SqlGateway::new(db.clone());
        let q = |sql: &'static str| {
            let sl = sl.clone();
            async move {
                serde_json::to_value(sl.query_sql(sql, vec![], None).await.unwrap().rows).unwrap()
            }
        };
        assert_eq!(
            q("SELECT subject, author, parent_count FROM v_commit").await,
            serde_json::json!([["fix tsk42 and touch [[architecture]]", "a", 0]])
        );
        assert_eq!(
            q("SELECT path, status FROM v_commit_file").await,
            serde_json::json!([["a.rs", "added"]])
        );

        // tsk42 has the commit as a backlink.
        let inbound = page_refs
            .list_backlinks("oxplow:oxplow/task?id=tsk42&provider=oxtask", None)
            .await
            .unwrap();
        assert!(inbound
            .iter()
            .any(
                |e| oxplow_domain::uri::build::resource_of(&e.source).as_deref()
                    == Some("oxplow/commit")
            ));
        // file backlink covers a.rs.
        let file_inbound = page_refs
            .list_backlinks(&oxplow_domain::uri::build::file_uri("a.rs"), None)
            .await
            .unwrap();
        assert!(file_inbound
            .iter()
            .any(
                |e| oxplow_domain::uri::build::resource_of(&e.source).as_deref()
                    == Some("oxplow/commit")
            ));

        // Re-index — nothing new.
        let n2 = index_new(
            dir.path(),
            &page_refs,
            &git,
            IndexDepth {
                window: 50,
                max: 50,
            },
        )
        .await;
        assert_eq!(n2, 0, "second pass must skip already-indexed commits");
    }

    /// more new commits than a window are indexed whole — the
    /// walk goes on below the window while its oldest is new — and a
    /// pass stops at its cap.
    #[tokio::test]
    async fn a_pull_larger_than_the_window_leaves_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let commit_n = |from: usize, to: usize| {
            for i in from..to {
                std::fs::write(dir.path().join("n.txt"), i.to_string()).unwrap();
                crate::test_fixtures::commit_all(dir.path(), "c");
            }
        };
        commit_n(0, 7);
        let db = oxplow_db::Database::in_memory();
        let page_refs = SqlitePageRefStore::new(db.clone());
        let git = oxplow_db::SqliteGitStore::new(db.clone());
        let pass = |max: usize| {
            let (page_refs, git) = (page_refs.clone(), git.clone());
            let ws = dir.path().to_path_buf();
            async move { index_new(&ws, &page_refs, &git, IndexDepth { window: 3, max }).await }
        };
        let stored = || {
            let db = db.clone();
            async move {
                db.read(|c| {
                    c.query_row("SELECT count(*) FROM git_commit", [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
                })
                .await
                .unwrap()
            }
        };
        // A first pass walks past its window to the whole history.
        let total = 1 + 7; // init_git_repo's commit and ours
        assert_eq!(pass(100).await, total);
        assert_eq!(stored().await, total as i64);
        // A pull of 5 on top of a window of 3: all 5.
        commit_n(7, 12);
        assert_eq!(pass(100).await, 5);
        assert_eq!(stored().await, total as i64 + 5);
        assert_eq!(pass(100).await, 0);
        // The cap bounds a pass: 4 more new ones, a cap of 2.
        commit_n(12, 16);
        assert_eq!(pass(2).await, 2);
    }

    /// A pass cut off (oxplow quit, or crashed) leaves the newest commits
    /// out, never a hole below them: the next one stores all the rest.
    #[tokio::test]
    async fn a_pass_that_is_cut_off_leaves_no_hole() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        for i in 0..9 {
            std::fs::write(dir.path().join("n.txt"), i.to_string()).unwrap();
            crate::test_fixtures::commit_all(dir.path(), "c");
        }
        let db = oxplow_db::Database::in_memory();
        let page_refs = SqlitePageRefStore::new(db.clone());
        let git = oxplow_db::SqliteGitStore::new(db);
        let vcs = crate::vcs::GitProvider::default();
        let depth = IndexDepth {
            window: 3,
            max: 100,
        };
        let new = unindexed(&vcs, dir.path(), &git, depth).await;
        assert_eq!(new.len(), 10);
        for sha in &new[..4] {
            index_one(&tasks_kinds(), &vcs, dir.path(), &page_refs, &git, sha).await;
        }
        assert_eq!(index_new(dir.path(), &page_refs, &git, depth).await, 6);
    }

    /// A merge brings in commits older than everything in the window: the
    /// walk goes on through the new commits' parents until it meets stored
    /// ones, so the merged branch is not left out.
    #[tokio::test]
    async fn a_merged_branch_older_than_the_window_leaves_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let repo = git2::Repository::open(dir.path()).unwrap();
        let base = repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .time()
            .seconds();
        let tree = repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .tree()
            .unwrap();
        let make = |message: &str, at: i64, parents: &[git2::Oid]| {
            let sig =
                git2::Signature::new("t", "t@example.com", &git2::Time::new(base + at, 0)).unwrap();
            let parents: Vec<git2::Commit<'_>> = parents
                .iter()
                .map(|p| repo.find_commit(*p).unwrap())
                .collect();
            let refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
            repo.commit(None, &sig, &sig, message, &tree, &refs)
                .unwrap()
        };
        let init = repo.head().unwrap().target().unwrap();
        let m1 = make("m1", 100, &[init]);
        let m2 = make("m2", 110, &[m1]);
        let m3 = make("m3", 111, &[m2]);
        repo.reference("refs/heads/main", m3, true, "").unwrap();
        let db = oxplow_db::Database::in_memory();
        let page_refs = SqlitePageRefStore::new(db.clone());
        let git = oxplow_db::SqliteGitStore::new(db.clone());
        let pass = || {
            let (page_refs, git) = (page_refs.clone(), git.clone());
            let ws = dir.path().to_path_buf();
            async move {
                index_new(
                    &ws,
                    &page_refs,
                    &git,
                    IndexDepth {
                        window: 3,
                        max: 100,
                    },
                )
                .await
            }
        };
        assert_eq!(pass().await, 4);
        // A branch cut from m1 long ago (its commits dated before m2), merged.
        let s1 = make("s1", 10, &[m1]);
        let s2 = make("s2", 12, &[s1]);
        let merge = make("merge", 120, &[m3, s2]);
        repo.reference("refs/heads/main", merge, true, "").unwrap();
        assert_eq!(pass().await, 3, "the merge and the branch it brought");
        assert!(git.has_commit(&s1.to_string()).await.unwrap());
    }

    /// The refs scan restates where each stream's workspace is and how far
    /// each local branch has parted from its upstream: `v_stream.head_sha`
    /// and `v_branch.upstream / ahead / behind`, a detached HEAD included.
    #[tokio::test]
    async fn the_refs_scan_says_where_each_stream_is_and_how_far_its_branch_has_parted() {
        let f = crate::test_fixtures::services_with_thread().await;
        let ws = f._dir.path().to_path_buf();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&ws)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["branch", "-M", "main"]);
        // A remote with `main`, then one commit here that it lacks.
        let remote = tempfile::tempdir().unwrap();
        git(&[
            "clone",
            "-q",
            "--bare",
            ".",
            remote.path().to_str().unwrap(),
        ]);
        git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
        git(&["fetch", "-q", "origin"]);
        git(&["branch", "-q", "--set-upstream-to=origin/main", "main"]);
        std::fs::write(ws.join("n.txt"), "1").unwrap();
        crate::test_fixtures::commit_all(&ws, "ahead");
        let head = git(&["rev-parse", "HEAD"]);
        refresh(&f.svc).await;

        let sl = crate::sql_gateway::SqlGateway::new(f.svc.db.clone());
        let q = |sql: &str| {
            let (sl, sql) = (sl.clone(), sql.to_string());
            async move {
                let r = sl.query_sql(&sql, vec![], None).await.unwrap();
                serde_json::to_value(&r.rows).unwrap()
            }
        };
        assert_eq!(
            q("SELECT upstream, ahead, behind FROM v_branch WHERE name = 'main' AND kind = 'local'").await,
            serde_json::json!([["origin/main", 1, 0]])
        );
        assert_eq!(
            q("SELECT head_sha FROM v_stream WHERE kind = 'primary'").await,
            serde_json::json!([[head]])
        );
        // Detached: the stream is still somewhere.
        git(&["checkout", "-q", "--detach", "HEAD~1"]);
        let detached = git(&["rev-parse", "HEAD"]);
        refresh(&f.svc).await;
        assert_eq!(
            q("SELECT head_sha FROM v_stream WHERE kind = 'primary'").await,
            serde_json::json!([[detached]])
        );
    }

    #[test]
    fn local_branches_map_to_the_stream_that_checks_them_out() {
        let b = |name: &str, remote: Option<&str>| Branch {
            name: name.into(),
            remote: remote.map(str::to_string),
            head: Some("abc".into()),
            is_default: name == "main" && remote.is_none(),
            upstream: None,
            ahead: 0,
            behind: 0,
            subject: None,
            time: None,
        };
        let rows = branch_rows(
            &[
                b("main", None),
                b("feature", None),
                b("main", Some("origin")),
            ],
            &[(1, "main".into()), (2, "feature".into())],
        );
        let got: Vec<(&str, &str, Option<i64>)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.kind.as_str(), r.stream_id))
            .collect();
        assert_eq!(
            got,
            vec![
                ("main", "local", Some(1)),
                ("feature", "local", Some(2)),
                ("main", "remote", None)
            ]
        );
    }
}
