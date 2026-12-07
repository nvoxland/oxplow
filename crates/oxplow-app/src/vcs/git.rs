//! The git provider of the VCS capability (`oxplow_domain::vcs::Vcs`,
//! `.context/vcs.md`): the trait over `oxplow_git`, stateless and
//! path-based. libgit2 and the git CLI block, so every call runs under
//! `spawn_blocking`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use oxplow_domain::vcs::{
    BlameLine, Branch, Checkout, CleanBaseline, CommitRequest, ConflictChoice, Divergence,
    FileStatus, Head, InProgressOp, LogQuery, MergeReadiness, ObjectId, ObjectStore, OpOutcome,
    RemoteBranch, RevisionDetail, RevisionFile, RevisionGraph, RevisionInfo, StatusEntry, Tag, Vcs,
    VcsError, VcsFeatures, VcsRemote, VcsWorkspace, WorkspaceStatus,
};

/// Git, as the VCS provider. It holds the languages the enabled extensions
/// declare, for the structural merge it tries on what a merge-like op
/// leaves conflicted (a provider with none merges by tokens only).
#[derive(Clone, Default)]
pub struct GitProvider {
    languages: crate::extension::language_set::LanguagesHandle,
    /// The `build-output` file kinds: ignored files of that kind don't keep
    /// a worktree from being removed.
    build_output: oxplow_fs_watch::BuildOutputGlobs,
}

impl std::fmt::Debug for GitProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitProvider::default()")
    }
}

impl GitProvider {
    /// Git, merging structurally in the languages `languages` holds.
    pub fn with_languages(languages: crate::extension::language_set::LanguagesHandle) -> Self {
        Self {
            languages,
            build_output: Default::default(),
        }
    }

    /// This provider, judging ignored files by the project's `build-output`
    /// rules.
    pub fn with_build_output(mut self, build_output: oxplow_fs_watch::BuildOutputGlobs) -> Self {
        self.build_output = build_output;
        self
    }
}

/// Git's own shapes for its native reads.
pub use oxplow_git::{ChangeScopes, CommitRefLabel, RemoteBranchEntry};

/// Git's own operations, beyond the VCS capability: history rewriting
/// and `.gitignore` (the `git.*` commands, `commands/vcs.rs`, run them),
/// and the git-native reads behind the `git_*` RPCs.
impl GitProvider {
    /// Make `path` a new repository with an empty root commit (a
    /// throwaway project, such as the conformance kit's host).
    pub async fn init_repository(&self, path: &Path) -> Result<(), VcsError> {
        let path = path.to_path_buf();
        blocking(move || {
            oxplow_git::init_repository(&path).map_err(|e| VcsError::Failed(e.to_string()))
        })
        .await
    }

    /// The main checkout of the repository `path` is a checkout of: its own
    /// top level, or the repository a secondary worktree was added from.
    pub async fn main_checkout(&self, path: &Path) -> Option<std::path::PathBuf> {
        let path = path.to_path_buf();
        blocking(move || Ok(oxplow_git::main_checkout(&path)))
            .await
            .ok()
            .flatten()
    }

    /// Replay the workspace's branch onto `onto`; oxplow's smart merge
    /// then settles the conflicts it can.
    pub async fn rebase(&self, ws: &Path, onto: &str) -> Result<OpOutcome, VcsError> {
        not_an_option("revision", onto)?;
        let (ws, onto) = (ws.to_path_buf(), onto.to_string());
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            with_auto_resolve(&ws, &languages, || oxplow_git::rebase(&ws, &onto))
        })
        .await
    }

    /// Push the branch with no upstream and make the remote's its upstream.
    pub async fn publish(&self, ws: &Path, remote: Option<&str>) -> Result<OpOutcome, VcsError> {
        if let Some(remote) = remote {
            not_an_option("remote", remote)?;
        }
        let (ws, remote) = (ws.to_path_buf(), remote.map(str::to_string));
        blocking(move || {
            repo_check(&ws)?;
            let r = oxplow_git::publish(&ws, remote.as_deref())
                .map_err(|e| VcsError::Failed(e.to_string()))?;
            Ok(outcome(&ws, r))
        })
        .await
    }

    pub async fn cherry_pick(&self, ws: &Path, rev: &str) -> Result<OpOutcome, VcsError> {
        not_an_option("revision", rev)?;
        let (ws, rev) = (ws.to_path_buf(), rev.to_string());
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            with_auto_resolve(&ws, &languages, || oxplow_git::cherry_pick(&ws, &rev))
        })
        .await
    }

    pub async fn revert(&self, ws: &Path, rev: &str) -> Result<OpOutcome, VcsError> {
        not_an_option("revision", rev)?;
        let (ws, rev) = (ws.to_path_buf(), rev.to_string());
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            with_auto_resolve(&ws, &languages, || oxplow_git::revert(&ws, &rev))
        })
        .await
    }

    /// The workspace's changes grouped the way git sees them: staged,
    /// unstaged, and the branch against its base and upstream.
    pub async fn change_scopes(&self, ws: &Path) -> Result<ChangeScopes, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::get_change_scopes(&ws))
        })
        .await
    }

    /// Every branch and tag pointing at each of `shas` (branches first);
    /// a sha no ref points at is absent.
    pub async fn commit_ref_labels(
        &self,
        ws: &Path,
        shas: Vec<String>,
    ) -> Result<HashMap<String, Vec<CommitRefLabel>>, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::resolve_commit_ref_labels(&ws, &shas))
        })
        .await
    }

    /// Remote-tracking branches, most recently committed first.
    pub async fn recent_remote_branches(
        &self,
        ws: &Path,
        limit: usize,
    ) -> Result<Vec<RemoteBranchEntry>, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::list_recent_remote_branches(&ws, limit))
        })
        .await
    }

    /// Append `entry` to the workspace's `.gitignore` (once).
    pub async fn ignore(&self, ws: &Path, entry: &str) -> Result<(), VcsError> {
        let (ws, entry) = (ws.to_path_buf(), entry.to_string());
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::append_to_gitignore(&ws, &entry)
                .map_err(|e| VcsError::Failed(e.to_string()))
        })
        .await
    }
}

/// The commit graph of a repository (`None`: it couldn't be opened).
struct GitGraph(Option<git2::Repository>);

impl RevisionGraph for GitGraph {
    fn resolve(&self, rev: &str) -> Option<String> {
        // revparse, not Oid::from_str: a short id must expand against the
        // object database (from_str zero-pads it into a nonexistent id).
        let commit = self
            .0
            .as_ref()?
            .revparse_single(rev)
            .ok()?
            .peel_to_commit()
            .ok()?;
        Some(commit.id().to_string())
    }

    /// One walk over every commit the revisions reach, parents first,
    /// carrying each commit's set of known revisions (a bitset) down to
    /// its children — instead of a graph walk per pair, which hundreds of
    /// anchors turn into hundreds of thousands.
    fn ancestry(&self, revisions: &[&str]) -> oxplow_domain::vcs::Ancestry {
        use oxplow_domain::vcs::Ancestry;
        use std::collections::HashMap;
        let Some(repo) = self.0.as_ref() else {
            return Ancestry::default();
        };
        let known: Vec<(&str, git2::Oid)> = revisions
            .iter()
            .filter_map(|r| {
                git2::Oid::from_str(r)
                    .ok()
                    .filter(|o| repo.find_commit(*o).is_ok())
                    .map(|o| (*r, o))
            })
            .collect();
        let mut out = Ancestry::with_revisions(known.iter().map(|(r, _)| *r));
        if out.is_empty() {
            return out;
        }
        let bit_of: HashMap<git2::Oid, usize> = known
            .iter()
            .filter_map(|(r, o)| out.index_of(r).map(|i| (*o, i)))
            .collect();
        let words = out.words();
        let Ok(mut walk) = repo.revwalk() else {
            return Ancestry::default();
        };
        if walk
            .set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::REVERSE)
            .is_err()
        {
            return Ancestry::default();
        }
        for (_, o) in &known {
            if walk.push(*o).is_err() {
                return Ancestry::default();
            }
        }
        let mut sets: HashMap<git2::Oid, Vec<u64>> = HashMap::new();
        for id in walk.flatten() {
            let mut set = vec![0u64; words];
            if let Ok(commit) = repo.find_commit(id) {
                // A parent outside the walk (a shallow clone's edge)
                // contributes nothing.
                for p in commit.parent_ids() {
                    if let Some(ps) = sets.get(&p) {
                        for (w, pw) in set.iter_mut().zip(ps) {
                            *w |= pw;
                        }
                    }
                }
            }
            if let Some(i) = bit_of.get(&id) {
                set[i / 64] |= 1 << (i % 64);
            }
            sets.insert(id, set);
        }
        for (o, i) in &bit_of {
            if let Some(set) = sets.remove(o) {
                out.set_all(*i, set);
            }
        }
        out
    }

    fn time_of(&self, rev: &str) -> Option<oxplow_domain::Timestamp> {
        let repo = self.0.as_ref()?;
        let commit = repo.find_commit(git2::Oid::from_str(rev).ok()?).ok()?;
        Some(oxplow_domain::Timestamp::from_unix_ms(
            commit.time().seconds() * 1000,
        ))
    }

    fn has_file(&self, rev: &str, path: &str) -> Option<bool> {
        let repo = self.0.as_ref()?;
        let tree = repo
            .revparse_single(rev)
            .ok()?
            .peel_to_commit()
            .ok()?
            .tree()
            .ok()?;
        Some(
            tree.get_path(Path::new(path))
                .is_ok_and(|entry| entry.kind() == Some(git2::ObjectType::Blob)),
        )
    }
}

/// The object database of the repository at `.0` (any of its worktrees).
struct GitObjects(PathBuf);

impl ObjectStore for GitObjects {
    fn read(&self, id: &ObjectId) -> Option<Vec<u8>> {
        oxplow_git::read_blob(&self.0, &id.0)
    }

    fn id_of(&self, bytes: &[u8]) -> ObjectId {
        ObjectId(oxplow_git::git_blob_oid(bytes).unwrap_or_default())
    }
}

/// HEAD's blobs, vouched for by the git index's cached stat.
struct GitBaseline(oxplow_git::GitCleanBaseline);

impl CleanBaseline for GitBaseline {
    fn clean_object(&self, path: &str, size: u64, mtime: (i64, u32)) -> Option<ObjectId> {
        self.0
            .clean_head_oid(path, size, mtime)
            .map(|oid| ObjectId(oid.to_string()))
    }

    fn head_object(&self, path: &str) -> Option<ObjectId> {
        self.0.head_oid(path).map(|oid| ObjectId(oid.to_string()))
    }

    fn candidates(&self) -> usize {
        self.0.candidate_count()
    }
}

impl GitProvider {
    /// The paths git's index tracks under `prefix` in the checkout at
    /// `checkout`, relative to it, as the index spells them. The repository
    /// is found from the checkout (a project may be a folder of one), and
    /// `prefix` is matched without case: on a disk that ignores case,
    /// `.OXPLOW/x` is written as `.oxplow/x`. An entry that is `prefix`
    /// itself (a link or a submodule) is one path of one part. None in no
    /// repository. An error when a repository can't say: a bare one, an
    /// index it can't read.
    /// Sync: it runs before a project's services (`boot::local_state_move`).
    pub(crate) fn tracked_under(
        checkout: &Path,
        prefix: &Path,
    ) -> Result<Option<std::collections::BTreeSet<PathBuf>>, String> {
        let repo = match git2::Repository::discover(checkout) {
            Ok(repo) => repo,
            Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(None),
            Err(e) => return Err(e.message().to_string()),
        };
        let workdir = repo
            .workdir()
            .ok_or("the repository has no working folder")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let checkout = checkout.canonicalize().map_err(|e| e.to_string())?;
        let inside = checkout.strip_prefix(&workdir).map_err(|_| {
            format!(
                "{} is not inside the repository's folder {}",
                checkout.display(),
                workdir.display()
            )
        })?;
        let parts = |p: &Path| -> Vec<String> {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect()
        };
        let skip = inside.components().count();
        let want = parts(&inside.join(prefix));
        let index = repo.index().map_err(|e| e.message().to_string())?;
        Ok(Some(
            index
                .iter()
                .filter_map(|entry| {
                    let path = String::from_utf8_lossy(&entry.path).into_owned();
                    let names: Vec<&str> = path.split('/').collect();
                    let under = names.len() >= want.len()
                        && names
                            .iter()
                            .zip(&want)
                            .all(|(name, want)| name.to_lowercase() == *want);
                    under.then(|| names[skip..].iter().collect::<PathBuf>())
                })
                .collect(),
        ))
    }
}

/// Run `f` on the blocking pool; a panicked task is a failure, not a
/// crash of the caller.
/// Refuse a rev, branch or remote name that would read as an option on
/// git's command line (`--upload-pack=…`, `--contents=…`, `-b`). Every
/// caller-supplied name the CLI sees passes through here.
fn not_an_option(what: &str, value: &str) -> Result<(), VcsError> {
    if value.starts_with('-') {
        return Err(VcsError::Failed(format!(
            "{what} `{value}` would be read as a git option; names can't start with `-`"
        )));
    }
    Ok(())
}

async fn blocking<R: Send + 'static>(
    f: impl FnOnce() -> Result<R, VcsError> + Send + 'static,
) -> Result<R, VcsError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| VcsError::Failed(format!("git call didn't finish: {e}")))?
}

/// A scan of the working tree as the VCS capability states it: entries
/// sorted by path, conflicts apart from the rest, the other ends of renames,
/// and the operation in progress. Shared by `status` and `status_of`.
fn workspace_status(ws: &Path, scan: oxplow_git::WorktreeStatus) -> WorkspaceStatus {
    let (conflicted, staged) = (scan.conflicted, scan.staged);
    let mut moved: Vec<String> = scan
        .renamed
        .into_iter()
        .filter(|path| !scan.statuses.contains_key(path) && !conflicted.contains(path))
        .collect();
    moved.sort();
    let mut entries: Vec<StatusEntry> = scan
        .statuses
        .into_iter()
        .filter(|(p, _)| !conflicted.contains(p))
        .map(|(path, s)| StatusEntry {
            staged: staged.contains(&path),
            path,
            status: match s {
                oxplow_git::GitFileStatus::Added => FileStatus::Added,
                oxplow_git::GitFileStatus::Modified => FileStatus::Modified,
                oxplow_git::GitFileStatus::Deleted => FileStatus::Deleted,
                oxplow_git::GitFileStatus::Renamed => FileStatus::Renamed,
                oxplow_git::GitFileStatus::Untracked => FileStatus::Untracked,
            },
        })
        .chain(conflicted.iter().map(|p| StatusEntry {
            path: p.clone(),
            status: FileStatus::Conflicted,
            staged: false,
        }))
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    // The operation alone: `get_repo_conflict_state` counts the unmerged
    // paths too, with a second scan of the whole tree.
    let in_progress = oxplow_git::detect_git_operation(ws).map(|op| match op {
        oxplow_git::GitOperationKind::Merge => InProgressOp::Merge,
        oxplow_git::GitOperationKind::Rebase => InProgressOp::Rebase,
        oxplow_git::GitOperationKind::CherryPick => InProgressOp::CherryPick,
        oxplow_git::GitOperationKind::Revert => InProgressOp::Revert,
    });
    WorkspaceStatus {
        entries,
        moved,
        in_progress,
    }
}

fn repo_check(ws: &Path) -> Result<(), VcsError> {
    if git2::Repository::open(ws).is_ok() {
        Ok(())
    } else {
        Err(VcsError::NotARepository(ws.display().to_string()))
    }
}

fn info(c: oxplow_git::GitLogCommit) -> RevisionInfo {
    RevisionInfo {
        id: c.sha,
        short_id: c.short_sha,
        author: c.author,
        email: c.email,
        time: c.timestamp_secs,
        subject: c.subject,
        parents: c.parents,
    }
}

fn outcome(ws: &Path, r: oxplow_git::GitOpResult) -> OpOutcome {
    let log = [r.stdout.trim(), r.stderr.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    OpOutcome {
        success: r.success,
        log,
        conflicts: oxplow_git::list_conflicted_paths(ws),
        auto_resolved: r.auto_resolved,
    }
}

/// A CLI step that must succeed; its output is the error otherwise.
fn cli(r: std::io::Result<oxplow_git::GitOpResult>) -> Result<oxplow_git::GitOpResult, VcsError> {
    let r = r.map_err(|e| VcsError::Failed(e.to_string()))?;
    if r.success {
        Ok(r)
    } else {
        let msg = if r.stderr.trim().is_empty() {
            r.stdout.trim()
        } else {
            r.stderr.trim()
        };
        Err(VcsError::Failed(msg.to_string()))
    }
}

/// A merge-like op, then oxplow's smart merge over the conflicts it made.
/// A path already conflicted before it (a merge in a terminal, a refused
/// op over unmerged files) may be a person's work in progress: left alone.
fn with_auto_resolve(
    ws: &Path,
    languages: &oxplow_code_metrics::Languages,
    op: impl FnOnce() -> std::io::Result<oxplow_git::GitOpResult>,
) -> Result<OpOutcome, VcsError> {
    let before = oxplow_git::list_conflicted_paths(ws);
    let mut r = op().map_err(|e| VcsError::Failed(e.to_string()))?;
    if !r.success {
        r.auto_resolved =
            oxplow_git::auto_resolve_paths(ws, languages, &|p| !before.iter().any(|b| b == p))
                .resolved
                .len() as u32;
    }
    Ok(outcome(ws, r))
}

fn branch_err(e: oxplow_git::BranchOpError) -> VcsError {
    VcsError::Failed(e.to_string())
}

#[async_trait]
impl Vcs for GitProvider {
    fn rev_kind(&self) -> &'static str {
        "git"
    }

    fn features(&self) -> VcsFeatures {
        VcsFeatures {
            isolated_workspaces: true,
            remotes: true,
            // `diff` compares content trees (`oxplow_domain::diff_trees`).
            rename_detection: false,
        }
    }

    async fn detect(&self, root: &Path) -> Option<Checkout> {
        let root = root.to_path_buf();
        blocking(move || {
            Ok(if !oxplow_git::is_git_repo(&root) {
                None
            } else if oxplow_git::is_git_worktree(&root) {
                Some(Checkout::Secondary)
            } else {
                Some(Checkout::Primary)
            })
        })
        .await
        .unwrap_or(None)
    }

    async fn head(&self, ws: &Path) -> Result<Head, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(Head {
                revision: oxplow_git::head_commit_sha(&ws),
                branch: oxplow_git::detect_current_branch(&ws),
            })
        })
        .await
    }

    async fn resolve(&self, ws: &Path, rev: &str) -> Result<String, VcsError> {
        let (ws, rev) = (ws.to_path_buf(), rev.to_string());
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::resolve_revision(&ws, &rev).map_err(|_| VcsError::UnknownRevision(rev))
        })
        .await
    }

    async fn log(&self, ws: &Path, query: LogQuery) -> Result<Vec<RevisionInfo>, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            // A start that names nothing is an error, not an empty history.
            if let (false, Some(from)) = (query.all, &query.from) {
                oxplow_git::resolve_revision(&ws, from)
                    .map_err(|_| VcsError::UnknownRevision(from.clone()))?;
            }
            let log = oxplow_git::get_git_log(
                &ws,
                oxplow_git::GitLogOptions {
                    limit: query.limit.map(|n| n as usize),
                    all: query.all,
                    from: query.from,
                    path: query.path,
                    after: query.after,
                },
            );
            Ok(log.commits.into_iter().map(info).collect())
        })
        .await
    }

    async fn revision(&self, ws: &Path, rev: &str) -> Result<Option<RevisionDetail>, VcsError> {
        let id = match self.resolve(ws, rev).await {
            Ok(id) => id,
            Err(VcsError::UnknownRevision(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let ws = ws.to_path_buf();
        blocking(move || {
            Ok(
                oxplow_git::get_commit_detail(&ws, &id).map(|d| RevisionDetail {
                    info: RevisionInfo {
                        id: d.sha,
                        short_id: d.short_sha,
                        author: d.author,
                        email: d.email,
                        time: d.timestamp_secs,
                        subject: d.subject,
                        parents: d.parents,
                    },
                    body: d.body,
                    files: d
                        .files
                        .into_iter()
                        .map(|f| RevisionFile {
                            status: match f.status.as_str() {
                                "added" | "copied" => FileStatus::Added,
                                "deleted" => FileStatus::Deleted,
                                "renamed" => FileStatus::Renamed,
                                _ => FileStatus::Modified,
                            },
                            path: f.path,
                            additions: f.additions,
                            deletions: f.deletions,
                        })
                        .collect(),
                }),
            )
        })
        .await
    }

    async fn revisions_between(
        &self,
        ws: &Path,
        base: &str,
        head: &str,
        limit: u32,
    ) -> Result<Vec<RevisionInfo>, VcsError> {
        let base = self.resolve(ws, base).await?;
        let head = self.resolve(ws, head).await?;
        let ws = ws.to_path_buf();
        blocking(move || {
            Ok(
                oxplow_git::get_commits_ahead_of(&ws, &base, &head, limit as usize)
                    .into_iter()
                    .map(info)
                    .collect(),
            )
        })
        .await
    }

    async fn file_history(
        &self,
        ws: &Path,
        path: &str,
        limit: u32,
    ) -> Result<Vec<RevisionInfo>, VcsError> {
        let (ws, path) = (ws.to_path_buf(), path.to_string());
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::list_file_commits(&ws, &path, limit as usize)
                .into_iter()
                .map(info)
                .collect())
        })
        .await
    }

    async fn files_at(&self, ws: &Path, rev: &str) -> Result<BTreeMap<String, ObjectId>, VcsError> {
        let (ws, rev) = (ws.to_path_buf(), rev.to_string());
        blocking(move || {
            repo_check(&ws)?;
            let tree = oxplow_git::tree_at_commit(&ws, &rev)
                .map_err(|_| VcsError::UnknownRevision(rev))?;
            Ok(tree.into_iter().map(|(p, id)| (p, ObjectId(id))).collect())
        })
        .await
    }

    async fn object_at(
        &self,
        ws: &Path,
        rev: &str,
        path: &str,
    ) -> Result<Option<ObjectId>, VcsError> {
        let (ws, rev, path) = (ws.to_path_buf(), rev.to_string(), path.to_string());
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::blob_at(&ws, &rev, &path)
                .map(|id| id.map(ObjectId))
                .map_err(|_| VcsError::UnknownRevision(rev))
        })
        .await
    }

    fn object_store(&self, ws: &Path) -> Arc<dyn ObjectStore> {
        Arc::new(GitObjects(ws.to_path_buf()))
    }

    fn clean_baseline(&self, ws: &Path) -> Box<dyn CleanBaseline> {
        Box::new(GitBaseline(oxplow_git::GitCleanBaseline::build(ws)))
    }

    fn revision_graph(&self, ws: &Path) -> Box<dyn RevisionGraph> {
        Box::new(GitGraph(git2::Repository::open(ws).ok()))
    }

    fn watch_refs(
        &self,
        ws: &Path,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn Send>, VcsError> {
        let watcher = oxplow_git::GitRefsWatcher::watch(
            ws.to_path_buf(),
            std::time::Duration::from_millis(250),
        )
        .map_err(|e| VcsError::Failed(e.to_string()))?;
        let mut rx = watcher.subscribe();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            // Runs until the watcher (the returned guard) is dropped.
            while let Ok(_) | Err(RecvError::Lagged(_)) = rx.recv().await {
                on_change();
            }
        });
        Ok(Box::new(watcher))
    }

    async fn status(&self, ws: &Path) -> Result<WorkspaceStatus, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(workspace_status(&ws, oxplow_git::worktree_status(&ws)))
        })
        .await
    }

    async fn status_of(&self, ws: &Path, paths: &[String]) -> Result<WorkspaceStatus, VcsError> {
        let (ws, paths) = (ws.to_path_buf(), paths.to_vec());
        blocking(move || {
            repo_check(&ws)?;
            Ok(workspace_status(
                &ws,
                oxplow_git::worktree_status_of(&ws, &paths),
            ))
        })
        .await
    }

    async fn ignored(&self, ws: &Path, paths: &[String]) -> Result<Vec<String>, VcsError> {
        let (ws, paths) = (ws.to_path_buf(), paths.to_vec());
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::ignored_untracked(&ws, &paths))
        })
        .await
    }

    async fn branches(&self, ws: &Path) -> Result<Vec<Branch>, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            let default = oxplow_git::detect_default_branch(&ws);
            Ok(oxplow_git::list_branches(&ws)
                .into_iter()
                .map(|b| Branch {
                    is_default: b.remote.is_none() && default.as_deref() == Some(&b.name),
                    name: b.name,
                    remote: b.remote,
                    head: b.head,
                    upstream: b.upstream,
                    ahead: b.ahead,
                    behind: b.behind,
                    subject: b.subject,
                    time: b.time,
                })
                .collect())
        })
        .await
    }

    async fn tags(&self, ws: &Path) -> Result<Vec<Tag>, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            Ok(oxplow_git::list_tags(&ws)
                .into_iter()
                .map(|(name, revision)| Tag { name, revision })
                .collect())
        })
        .await
    }

    async fn divergence(&self, ws: &Path, base: &str, head: &str) -> Result<Divergence, VcsError> {
        let (ws, base, head) = (ws.to_path_buf(), base.to_string(), head.to_string());
        blocking(move || {
            repo_check(&ws)?;
            let d = oxplow_git::compute_divergence(&ws, &base, &head);
            Ok(Divergence {
                ahead: d.ahead,
                behind: d.behind,
                merge_base: d.merge_base,
                overlapping_files: d.overlapping_files,
                readiness: match d.readiness {
                    oxplow_git::MergeReadiness::AlreadyIntegrated => {
                        MergeReadiness::AlreadyIntegrated
                    }
                    oxplow_git::MergeReadiness::Clean => MergeReadiness::Clean,
                    oxplow_git::MergeReadiness::Conflict => MergeReadiness::Conflict,
                },
            })
        })
        .await
    }

    async fn blame(
        &self,
        ws: &Path,
        path: &str,
        rev: Option<&str>,
    ) -> Result<Vec<BlameLine>, VcsError> {
        if let Some(r) = rev {
            not_an_option("revision", r)?;
        }
        let (ws, path, rev) = (ws.to_path_buf(), path.to_string(), rev.map(str::to_string));
        blocking(move || {
            repo_check(&ws)?;
            let lines =
                oxplow_git::git_blame(&ws, rev.as_deref(), &path).map_err(VcsError::Failed)?;
            Ok(lines
                .into_iter()
                .map(|l| BlameLine {
                    line: l.line,
                    revision: (l.sha != oxplow_git::BLAME_ZERO_SHA).then_some(l.sha),
                    author: l.author,
                    email: l.author_mail,
                    time: l.author_time,
                    summary: l.summary,
                })
                .collect())
        })
        .await
    }

    async fn merge_base(&self, ws: &Path, a: &str, b: &str) -> Result<Option<String>, VcsError> {
        let (ws, a, b) = (ws.to_path_buf(), a.to_string(), b.to_string());
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::merge_base(&ws, &a, &b).map_err(|e| VcsError::Failed(e.to_string()))
        })
        .await
    }

    async fn commit(&self, ws: &Path, req: CommitRequest) -> Result<String, VcsError> {
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            cli(oxplow_git::commit(&ws, &req.message, req.include_untracked))?;
            oxplow_git::head_commit_sha(&ws)
                .ok_or_else(|| VcsError::Failed("the commit left no head".into()))
        })
        .await
    }

    async fn uncommit(&self, ws: &Path, rev: &str, parent: &str) -> Result<(), VcsError> {
        not_an_option("rev", rev)?;
        not_an_option("parent", parent)?;
        let (ws, rev, parent) = (ws.to_path_buf(), rev.to_string(), parent.to_string());
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::uncommit(&ws, &rev, &parent).map_err(VcsError::Failed)
        })
        .await
    }

    async fn stage(&self, ws: &Path, paths: &[String]) -> Result<(), VcsError> {
        let (ws, paths) = (ws.to_path_buf(), paths.to_vec());
        blocking(move || {
            repo_check(&ws)?;
            for p in &paths {
                cli(oxplow_git::add_path(&ws, p))?;
            }
            Ok(())
        })
        .await
    }

    async fn discard(&self, ws: &Path, paths: &[String]) -> Result<(), VcsError> {
        let (ws, paths) = (ws.to_path_buf(), paths.to_vec());
        blocking(move || {
            repo_check(&ws)?;
            for p in &paths {
                oxplow_git::restore_path(&ws, p).map_err(|e| VcsError::Failed(e.to_string()))?;
            }
            Ok(())
        })
        .await
    }

    async fn fetch(&self, ws: &Path, remote: Option<&str>) -> Result<OpOutcome, VcsError> {
        if let Some(r) = remote {
            not_an_option("remote", r)?;
        }
        let (ws, remote) = (ws.to_path_buf(), remote.map(str::to_string));
        blocking(move || {
            repo_check(&ws)?;
            let r = oxplow_git::fetch(&ws, remote.as_deref())
                .map_err(|e| VcsError::Failed(e.to_string()))?;
            Ok(outcome(&ws, r))
        })
        .await
    }

    async fn pull(&self, ws: &Path, from: Option<RemoteBranch>) -> Result<OpOutcome, VcsError> {
        if let Some(rb) = &from {
            not_an_option("remote", &rb.remote)?;
            not_an_option("branch", &rb.branch)?;
        }
        let ws = ws.to_path_buf();
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            with_auto_resolve(&ws, &languages, || match &from {
                Some(rb) => oxplow_git::pull_remote_into_current(&ws, &rb.remote, &rb.branch),
                None => oxplow_git::pull(&ws),
            })
        })
        .await
    }

    async fn push(&self, ws: &Path, to: Option<RemoteBranch>) -> Result<OpOutcome, VcsError> {
        if let Some(rb) = &to {
            not_an_option("remote", &rb.remote)?;
            not_an_option("branch", &rb.branch)?;
        }
        let ws = ws.to_path_buf();
        blocking(move || {
            repo_check(&ws)?;
            let r = match &to {
                Some(rb) => oxplow_git::push_current_to(&ws, &rb.remote, &rb.branch),
                None => oxplow_git::push(&ws),
            }
            .map_err(|e| VcsError::Failed(e.to_string()))?;
            Ok(outcome(&ws, r))
        })
        .await
    }

    async fn merge(&self, ws: &Path, rev: &str) -> Result<OpOutcome, VcsError> {
        not_an_option("revision", rev)?;
        let (ws, rev) = (ws.to_path_buf(), rev.to_string());
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            with_auto_resolve(&ws, &languages, || oxplow_git::merge(&ws, &rev))
        })
        .await
    }

    async fn checkout_branch(&self, ws: &Path, name: &str, create: bool) -> Result<(), VcsError> {
        not_an_option("branch", name)?;
        let (ws, name) = (ws.to_path_buf(), name.to_string());
        blocking(move || {
            repo_check(&ws)?;
            cli(oxplow_git::checkout_branch(&ws, &name, create)).map(|_| ())
        })
        .await
    }

    async fn rename_branch(&self, ws: &Path, from: &str, to: &str) -> Result<(), VcsError> {
        not_an_option("branch", from)?;
        not_an_option("branch", to)?;
        let (ws, from, to) = (ws.to_path_buf(), from.to_string(), to.to_string());
        blocking(move || oxplow_git::rename_branch(&ws, &from, &to).map_err(branch_err)).await
    }

    async fn delete_branch(&self, ws: &Path, name: &str, force: bool) -> Result<(), VcsError> {
        not_an_option("branch", name)?;
        let (ws, name) = (ws.to_path_buf(), name.to_string());
        blocking(move || oxplow_git::delete_branch(&ws, &name, force).map_err(branch_err)).await
    }

    async fn resolve_conflict(
        &self,
        ws: &Path,
        path: &str,
        choice: ConflictChoice,
    ) -> Result<(), VcsError> {
        let (ws, path) = (ws.to_path_buf(), path.to_string());
        let languages = self.languages.current();
        blocking(move || {
            repo_check(&ws)?;
            match choice {
                ConflictChoice::Ours | ConflictChoice::Theirs => cli(
                    oxplow_git::take_conflict_side(&ws, &path, choice == ConflictChoice::Ours),
                )
                .map(|_| ()),
                ConflictChoice::Auto => {
                    let report = oxplow_git::auto_resolve_paths(&ws, &languages, &|p| p == path);
                    if report.resolved.contains(&path)
                        || !oxplow_git::list_conflicted_paths(&ws).contains(&path)
                    {
                        Ok(())
                    } else {
                        Err(VcsError::Failed(format!(
                            "{path}: the edits overlap; choose a side"
                        )))
                    }
                }
            }
        })
        .await
    }

    async fn create_workspace(
        &self,
        repo: &Path,
        at: &Path,
        branch: &str,
        from: &str,
    ) -> Result<(), VcsError> {
        let (repo, at): (PathBuf, PathBuf) = (repo.to_path_buf(), at.to_path_buf());
        let (branch, from) = (branch.to_string(), from.to_string());
        blocking(move || {
            oxplow_git::ensure_worktree(&repo, &at, &branch, &from).map_err(|e| match e {
                oxplow_git::EnsureWorktreeError::NotRepo(p) => {
                    VcsError::NotARepository(p.display().to_string())
                }
                e => VcsError::Failed(e.to_string()),
            })
        })
        .await
    }

    async fn remove_workspace(&self, repo: &Path, at: &Path) -> Result<(), VcsError> {
        let (repo, at) = (repo.to_path_buf(), at.to_path_buf());
        let build_output = self.build_output.clone();
        blocking(move || {
            repo_check(&repo)?;
            if at.exists() {
                oxplow_git::remove_worktree(&repo, &at, &build_output).map_err(VcsError::Refused)
            } else {
                // A directory already gone is only forgotten.
                oxplow_git::prune_worktrees(&repo).map_err(VcsError::Failed)
            }
        })
        .await
    }

    async fn removable(&self, ws: &Path) -> Result<(), VcsError> {
        let ws = ws.to_path_buf();
        let build_output = self.build_output.clone();
        blocking(move || {
            repo_check(&ws)?;
            oxplow_git::check_removable(&ws, &build_output).map_err(VcsError::Refused)
        })
        .await
    }

    async fn list_workspaces(&self, repo: &Path) -> Result<Vec<VcsWorkspace>, VcsError> {
        let repo = repo.to_path_buf();
        blocking(move || {
            repo_check(&repo)?;
            Ok(oxplow_git::list_existing_worktrees(&repo)
                .into_iter()
                .map(|w| VcsWorkspace {
                    path: w.path,
                    branch: w.branch,
                    head: w.head_sha,
                    is_main: w.is_main,
                })
                .collect())
        })
        .await
    }

    async fn list_remotes(&self, repo: &Path) -> Result<Vec<VcsRemote>, VcsError> {
        let repo = repo.to_path_buf();
        blocking(move || {
            repo_check(&repo)?;
            Ok(oxplow_git::list_remotes(&repo)
                .into_iter()
                .map(|r| VcsRemote {
                    name: r.name,
                    url: r.url,
                })
                .collect())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} in {dir:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write_commit(dir: &Path, contents: &str, message: &str) {
        std::fs::write(dir.join("cfg.txt"), contents).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    /// Both reads of the status name the operation in progress, from git's
    /// marker files, and a clean tree under one has no entries.
    #[tokio::test]
    async fn status_names_the_operation_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        git(ws, &["init", "-q"]);
        git(ws, &["config", "user.email", "t@example.com"]);
        git(ws, &["config", "user.name", "t"]);
        write_commit(ws, "a\n", "first");
        assert_eq!(
            GitProvider::default().status(ws).await.unwrap().in_progress,
            None
        );
        let head = git(ws, &["rev-parse", "HEAD"]);
        std::fs::write(ws.join(".git/MERGE_HEAD"), format!("{head}\n")).unwrap();
        let paths = ["cfg.txt".to_string()];
        for status in [
            GitProvider::default().status(ws).await.unwrap(),
            GitProvider::default().status_of(ws, &paths).await.unwrap(),
        ] {
            assert_eq!(status.in_progress, Some(InProgressOp::Merge));
            assert!(status.entries.is_empty());
        }
    }

    /// a rev or name that reads as an option never reaches git's
    /// command line, whoever passes it.
    #[tokio::test]
    async fn options_are_refused_where_revs_and_names_go() {
        let (_p, wt, _dirs) = diverged("a\n", "b\n", "c\n");
        let bad = "--contents=/etc/hosts";
        let refused = |r: Result<(), VcsError>| {
            let e = r.expect_err("refused");
            assert!(e.to_string().contains("option"), "{e}");
        };
        refused(GitProvider::default().merge(&wt, bad).await.map(|_| ()));
        refused(GitProvider::default().rebase(&wt, bad).await.map(|_| ()));
        refused(
            GitProvider::default()
                .cherry_pick(&wt, bad)
                .await
                .map(|_| ()),
        );
        refused(GitProvider::default().revert(&wt, bad).await.map(|_| ()));
        refused(
            GitProvider::default()
                .blame(&wt, "cfg.txt", Some(bad))
                .await
                .map(|_| ()),
        );
        refused(
            GitProvider::default()
                .checkout_branch(&wt, "-b", false)
                .await,
        );
        refused(
            GitProvider::default()
                .fetch(&wt, Some("--upload-pack=x"))
                .await
                .map(|_| ()),
        );
        refused(
            GitProvider::default()
                .push(
                    &wt,
                    Some(RemoteBranch {
                        remote: "origin".into(),
                        branch: "--force".into(),
                    }),
                )
                .await
                .map(|_| ()),
        );
    }

    /// A repo on `main` and a `feature` worktree beside it that each
    /// committed a different version of the one line in `cfg.txt`, so
    /// bringing main into feature conflicts line-wise. Returns the
    /// primary checkout, the feature worktree, and their tempdirs.
    fn diverged(
        base: &str,
        main: &str,
        feature: &str,
    ) -> (PathBuf, PathBuf, [tempfile::TempDir; 2]) {
        let primary = tempfile::tempdir().unwrap();
        let p = primary.path();
        git(p, &["init", "-q", "--initial-branch=main"]);
        git(p, &["config", "user.email", "test@example.com"]);
        git(p, &["config", "user.name", "test"]);
        write_commit(p, base, "base");
        git(p, &["branch", "feature"]);
        let parent = tempfile::tempdir().unwrap();
        let wt = parent.path().join("feature-wt");
        git(
            p,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "feature"],
        );
        write_commit(p, main, "main edit");
        write_commit(&wt, feature, "feature edit");
        (p.to_path_buf(), wt, [primary, parent])
    }

    fn conflicted(ws: &Path) -> usize {
        oxplow_git::get_repo_conflict_state(ws).conflicted_count as usize
    }

    #[tokio::test]
    async fn a_merge_auto_resolves_edits_to_different_words_of_one_line() {
        let (_p, wt, _dirs) = diverged(
            "alpha beta gamma\n",
            "ALPHA beta gamma\n",
            "alpha beta GAMMA\n",
        );
        let out = GitProvider::default().merge(&wt, "main").await.unwrap();
        assert_eq!(out.auto_resolved, 1, "{}", out.log);
        assert!(out.conflicts.is_empty(), "{:?}", out.conflicts);
        assert_eq!(
            std::fs::read_to_string(wt.join("cfg.txt")).unwrap(),
            "ALPHA beta GAMMA\n"
        );
        assert_eq!(conflicted(&wt), 0);
    }

    /// A conflict made outside oxplow (a merge in a terminal) is a person's
    /// to resolve: a later op that git refuses over it doesn't rewrite it,
    /// though smart merge could.
    #[tokio::test]
    async fn a_refused_op_leaves_a_conflict_made_before_it() {
        let (_p, wt, _dirs) = diverged(
            "alpha beta gamma\n",
            "ALPHA beta gamma\n",
            "alpha beta GAMMA\n",
        );
        let terminal = std::process::Command::new("git")
            .args(["merge", "main"])
            .current_dir(&wt)
            .output()
            .unwrap();
        assert!(
            !terminal.status.success(),
            "control: the terminal merge conflicts"
        );
        let left = std::fs::read_to_string(wt.join("cfg.txt")).unwrap();
        assert!(left.contains("<<<<<<<"), "{left}");
        let out = GitProvider::default().merge(&wt, "main").await.unwrap();
        assert!(!out.success, "{}", out.log);
        assert_eq!(out.auto_resolved, 0, "{}", out.log);
        assert_eq!(std::fs::read_to_string(wt.join("cfg.txt")).unwrap(), left);
        assert_eq!(conflicted(&wt), 1);
    }

    #[tokio::test]
    async fn a_merge_leaves_a_true_overlap_conflicted() {
        let (_p, wt, _dirs) = diverged(
            "let timeout = 10;\n",
            "let timeout = 20;\n",
            "let timeout = 30;\n",
        );
        let out = GitProvider::default().merge(&wt, "main").await.unwrap();
        assert_eq!(out.auto_resolved, 0);
        assert_eq!(out.conflicts, vec!["cfg.txt".to_string()]);
        assert!(std::fs::read_to_string(wt.join("cfg.txt"))
            .unwrap()
            .contains("<<<<<<<"));
        assert_eq!(conflicted(&wt), 1);
    }

    /// Publishing a branch with no upstream pushes it and makes the remote's
    /// branch its upstream, so a plain push and pull work from then on.
    #[tokio::test]
    async fn publish_pushes_a_new_branch_and_sets_its_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let remote = dir.path().join("remote.git");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "side"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(
            &work,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let out = GitProvider::default().publish(&work, None).await.unwrap();
        assert!(out.success, "{}", out.log);
        assert_eq!(
            git(&work, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/side"
        );
    }

    #[tokio::test]
    async fn rebase_and_cherry_pick_auto_resolve_the_same_way() {
        let (_p, wt, _dirs) = diverged(
            "alpha beta gamma\n",
            "ALPHA beta gamma\n",
            "alpha beta GAMMA\n",
        );
        let out = GitProvider::default().rebase(&wt, "main").await.unwrap();
        assert_eq!(out.auto_resolved, 1, "{}", out.log);
        assert_eq!(
            std::fs::read_to_string(wt.join("cfg.txt")).unwrap(),
            "ALPHA beta GAMMA\n"
        );
        assert_eq!(conflicted(&wt), 0);

        let (p, wt, _dirs) = diverged(
            "alpha beta gamma\n",
            "ALPHA beta gamma\n",
            "alpha beta GAMMA\n",
        );
        let main = git(&p, &["rev-parse", "main"]);
        let out = GitProvider::default()
            .cherry_pick(&wt, &main)
            .await
            .unwrap();
        assert_eq!(out.auto_resolved, 1, "{}", out.log);
        assert_eq!(conflicted(&wt), 0);
    }
}
