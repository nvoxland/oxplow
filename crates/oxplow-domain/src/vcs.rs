//! The VCS capability (P5, `.context/vcs.md`): what core needs from a version-control system,
//! with no git in it. The default provider is git
//! (`oxplow_app::vcs::GitProvider`); a second provider (jj, Sapling) implements
//! this trait and passes the same conformance suite
//! (`oxplow_app::vcs_conformance`).
//!
//! Every call takes a **workspace root** — a directory the VCS manages —
//! never a stream: routing a stream to its worktree is core's job
//! (`WorktreeRouter`), so the provider stays testable against a tempdir.
//! Mutations are reached only through the `vcs.*` bus commands, which
//! also announce the change; the provider itself emits nothing.

use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use specta::Type;

/// A content address in the provider's object store (a git blob oid).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type)]
#[serde(transparent)]
pub struct ObjectId(pub String);

/// What the provider supports beyond the floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VcsFeatures {
    /// Several working copies of one repository (git worktrees) — what
    /// backs streams.
    pub isolated_workspaces: bool,
    /// Remotes to fetch from and push to.
    pub remotes: bool,
    /// `diff` reports renames rather than a delete plus an add.
    pub rename_detection: bool,
}

/// Where a workspace is: the revision it's on and its branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Head {
    /// The full revision id; `None` before the first commit.
    pub revision: Option<String>,
    /// The branch checked out; `None` when detached.
    pub branch: Option<String>,
}

/// Which revisions `log` walks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LogQuery {
    /// At most this many (newest first); `None` for the provider's default.
    pub limit: Option<u32>,
    /// Every branch's history, not only the head's.
    pub all: bool,
    /// Where the walk starts: any revision (a branch, a tag, an id); the
    /// head when absent. Ignored with `all`.
    pub from: Option<String>,
    /// Only the revisions that changed this workspace-relative path.
    pub path: Option<String>,
    /// Resume after this revision: the walk up to and including it is
    /// skipped (the last id of the previous page).
    pub after: Option<String>,
}

/// One revision, as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RevisionInfo {
    pub id: String,
    pub short_id: String,
    pub author: String,
    pub email: String,
    /// Seconds since the Unix epoch.
    #[specta(type = crate::JsNumber)]
    pub time: i64,
    pub subject: String,
    pub parents: Vec<String>,
}

/// One revision in full: its message and the files it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RevisionDetail {
    pub info: RevisionInfo,
    pub body: String,
    pub files: Vec<RevisionFile>,
}

/// A file a revision changed, against its first parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RevisionFile {
    pub path: String,
    pub status: FileStatus,
    pub additions: u32,
    pub deletions: u32,
}

/// How a path differs from the head, or how a revision changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl FileStatus {
    /// Its wire name (`added`, `modified`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            FileStatus::Added => "added",
            FileStatus::Modified => "modified",
            FileStatus::Deleted => "deleted",
            FileStatus::Renamed => "renamed",
            FileStatus::Untracked => "untracked",
            FileStatus::Conflicted => "conflicted",
        }
    }
}

/// One changed path in a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StatusEntry {
    pub path: String,
    pub status: FileStatus,
    /// The change is in the index, ready to commit (`git add`ed); false
    /// for a provider with no staging.
    pub staged: bool,
}

/// An operation paused mid-way, waiting on its conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum InProgressOp {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

/// A workspace's changes against its head.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WorkspaceStatus {
    /// Changed paths, sorted.
    pub entries: Vec<StatusEntry>,
    /// The operation in progress, if one is.
    pub in_progress: Option<InProgressOp>,
}

/// A branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Branch {
    pub name: String,
    /// The remote it tracks a copy of; `None` for a local branch.
    pub remote: Option<String>,
    /// The revision it points at, when it resolves.
    pub head: Option<String>,
    /// The repository's default branch (`main`).
    pub is_default: bool,
    /// For a local branch that tracks one, its remote-tracking branch
    /// (`origin/main`).
    pub upstream: Option<String>,
    /// Commits the branch has that its upstream lacks; 0 without one.
    pub ahead: u32,
    /// Commits its upstream has that the branch lacks; 0 without one.
    pub behind: u32,
    /// Its head revision's subject (the message's first line).
    pub subject: Option<String>,
    /// When its head revision was made, in seconds since the Unix epoch.
    #[specta(type = Option<crate::JsNumber>)]
    pub time: Option<i64>,
}

/// A tag: a name fixed to one revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Tag {
    pub name: String,
    pub revision: String,
}

/// Whether `head` would merge into `base` cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum MergeReadiness {
    /// `head` has nothing `base` lacks.
    AlreadyIntegrated,
    /// `head` is ahead and no file changed on both sides.
    Clean,
    /// `head` is ahead and some file changed on both sides.
    Conflict,
}

/// How far `head` and `base` have diverged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Divergence {
    pub ahead: u32,
    pub behind: u32,
    /// The revision they split at; `None` when their histories are
    /// unrelated.
    pub merge_base: Option<String>,
    /// Files changed on both sides since they split, sorted.
    pub overlapping_files: Vec<String>,
    pub readiness: MergeReadiness,
}

/// Who last changed one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct BlameLine {
    /// 1-based.
    pub line: u32,
    /// The revision that last changed the line; `None` for a line not
    /// committed yet (blaming the working tree).
    pub revision: Option<String>,
    pub author: String,
    pub email: String,
    #[specta(type = crate::JsNumber)]
    pub time: i64,
    pub summary: String,
}

/// What a mutation did. `log` is the provider's own account (a CLI's
/// output) for the person to read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct OpOutcome {
    pub success: bool,
    pub log: String,
    /// Paths still conflicted after the operation.
    pub conflicts: Vec<String>,
    /// Conflicts oxplow's smart merge resolved on its own.
    pub auto_resolved: u32,
}

/// A commit to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CommitRequest {
    pub message: String,
    /// Commit untracked files too, not only changes to tracked ones.
    pub include_untracked: bool,
}

/// A remote branch to push to or pull from; `None` means the branch's
/// own upstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RemoteBranch {
    pub remote: String,
    pub branch: String,
}

/// How to settle one conflicted path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConflictChoice {
    /// Keep the workspace's side.
    Ours,
    /// Take the incoming side.
    Theirs,
    /// oxplow's smart merge, when the edits don't overlap.
    Auto,
}

/// One working copy of the repository (feature `isolated_workspaces`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VcsWorkspace {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The repository's primary working copy.
    pub is_main: bool,
}

/// One remote of the repository: its name and where it fetches from
/// (`v_vcs_remote`; a forge link is built from it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VcsRemote {
    pub name: String,
    pub url: String,
}

/// What kind of working copy a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkout {
    /// The repository's own working copy.
    Primary,
    /// Another working copy of a repository whose primary lives elsewhere
    /// (a git worktree).
    Secondary,
}

/// Why a VCS call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VcsError {
    #[error("{0} isn't under version control")]
    NotARepository(String),
    #[error("no revision `{0}`")]
    UnknownRevision(String),
    #[error("{0}")]
    Failed(String),
    /// The VCS declined, saying why (a removal that would lose work).
    #[error("{0}")]
    Refused(String),
}

impl From<VcsError> for crate::DomainError {
    fn from(e: VcsError) -> Self {
        match e {
            VcsError::NotARepository(_) | VcsError::UnknownRevision(_) | VcsError::Refused(_) => {
                crate::DomainError::Invalid(e.to_string())
            }
            VcsError::Failed(m) => crate::DomainError::Invariant(m),
        }
    }
}

/// A VCS's content-addressed object store.
pub trait ObjectStore: Send + Sync {
    /// An object's bytes; `None` when the store doesn't have it (never
    /// written, or collected after a history rewrite).
    fn read(&self, id: &ObjectId) -> Option<Vec<u8>>;
    /// The id `bytes` would have in the store (not written).
    fn id_of(&self, bytes: &[u8]) -> ObjectId;
}

/// Which files are, per the VCS's own cached stat, byte-for-byte their
/// head object ([`Vcs::clean_baseline`]).
pub trait CleanBaseline: Send + Sync {
    /// The head object `path`'s bytes still are, given its current size and
    /// mtime `(secs, nanos)`; `None` when that can't be vouched for (not
    /// in the head, edited, or touched too close to the VCS's last stat
    /// to tell).
    fn clean_object(&self, path: &str, size: u64, mtime: (i64, u32)) -> Option<ObjectId>;
    /// Whether the VCS says `path` is as in the head, by the same stat. Its
    /// bytes may still not be the object's (a filter or a line-ending
    /// conversion between them): then `clean_object` vouches for none.
    fn unmodified(&self, path: &str, size: u64, mtime: (i64, u32)) -> bool;
    /// The object `path` is in the head, whatever is on disk now; `None`
    /// when it isn't in the head, or is staged differently.
    fn head_object(&self, path: &str) -> Option<ObjectId>;
    /// Whether what the VCS would store of `path`, as it is on disk now, is
    /// its head object. It reads the file, for one the stat can't vouch for.
    fn stores_as_head(&self, path: &str) -> bool;
    /// How many files it can vouch for at most.
    fn candidates(&self) -> usize;
}

/// Ancestry among a set of revisions, compact: each revision the graph
/// knows gets a small index, and each carries a bitset of the known
/// revisions that are it or in its history. A thousand revisions cost
/// about 128 KB, against tens of MB for the same answers as pairs of ids.
/// A revision the graph doesn't know answers `None` against everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ancestry {
    index: std::collections::HashMap<String, usize>,
    /// Per revision (by index), the indexes of its ancestors-or-self.
    ancestors: Vec<Vec<u64>>,
}

impl Ancestry {
    /// Over `known` revisions, `is_ancestor(a, d)` deciding each pair.
    pub fn from_fn(known: &[&str], is_ancestor: impl Fn(&str, &str) -> bool) -> Self {
        let mut a = Self::with_revisions(known.iter().copied());
        for d in known {
            for anc in known {
                if anc == d || is_ancestor(anc, d) {
                    let (ai, di) = (a.index[*anc], a.index[*d]);
                    a.set(ai, di);
                }
            }
        }
        a
    }

    /// The revisions, indexed in this order, with no ancestry yet.
    pub fn with_revisions<'a>(known: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = std::collections::HashMap::new();
        for r in known {
            let next = index.len();
            index.entry(r.to_string()).or_insert(next);
        }
        let words = index.len().div_ceil(64);
        Self {
            ancestors: vec![vec![0; words]; index.len()],
            index,
        }
    }

    /// The index of `rev`, if known.
    pub fn index_of(&self, rev: &str) -> Option<usize> {
        self.index.get(rev).copied()
    }

    /// Bitset words per revision.
    pub fn words(&self) -> usize {
        self.index.len().div_ceil(64)
    }

    /// Record that revision `ancestor` (by index) is an ancestor-or-self
    /// of `descendant`.
    pub fn set(&mut self, ancestor: usize, descendant: usize) {
        self.ancestors[descendant][ancestor / 64] |= 1 << (ancestor % 64);
    }

    /// Replace `descendant`'s whole ancestor set (a bitset over indexes,
    /// [`Self::words`] long).
    pub fn set_all(&mut self, descendant: usize, ancestors: Vec<u64>) {
        self.ancestors[descendant] = ancestors;
    }

    /// How many revisions it knows.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Is `ancestor` the `descendant` or in its history? `None` when
    /// either is unknown.
    pub fn is_ancestor_or_equal(&self, ancestor: &str, descendant: &str) -> Option<bool> {
        let a = *self.index.get(ancestor)?;
        let d = *self.index.get(descendant)?;
        Some(self.ancestors[d][a / 64] & (1 << (a % 64)) != 0)
    }
}

/// A VCS's revision graph, read synchronously (metric visibility asks it
/// from inside a blocking fold). Unresolvable revisions answer `None`.
pub trait RevisionGraph: Send {
    /// The full id `rev` names (a short id, a branch), if it names one.
    fn resolve(&self, rev: &str) -> Option<String>;
    /// The ancestry among `revisions`, answered together in one pass over
    /// the graph. A revision the graph doesn't have is left unknown.
    fn ancestry(&self, revisions: &[&str]) -> Ancestry;
    /// When `rev` was made.
    fn time_of(&self, rev: &str) -> Option<crate::Timestamp>;
    /// Whether `path` (repo-relative) is a file at `rev`; `None` when `rev`
    /// names nothing.
    fn has_file(&self, rev: &str, path: &str) -> Option<bool>;
}

/// The VCS capability. See the module docs.
#[async_trait]
pub trait Vcs: Send + Sync {
    /// The provider's revision kind — the `@<kind>:<rev>` slot of a ref
    /// (`git`).
    fn rev_kind(&self) -> &'static str;
    fn features(&self) -> VcsFeatures;
    /// What kind of working copy `root` is, or `None` when this provider
    /// doesn't manage it.
    async fn detect(&self, root: &Path) -> Option<Checkout>;

    // --- revisions ---
    async fn head(&self, ws: &Path) -> Result<Head, VcsError>;
    /// The full id `rev` names (a branch, a short id, `HEAD`).
    async fn resolve(&self, ws: &Path, rev: &str) -> Result<String, VcsError>;
    async fn log(&self, ws: &Path, query: LogQuery) -> Result<Vec<RevisionInfo>, VcsError>;
    async fn revision(&self, ws: &Path, rev: &str) -> Result<Option<RevisionDetail>, VcsError>;
    /// Revisions on `head` that `base` lacks, newest first.
    async fn revisions_between(
        &self,
        ws: &Path,
        base: &str,
        head: &str,
        limit: u32,
    ) -> Result<Vec<RevisionInfo>, VcsError>;
    /// Revisions that changed `path`, newest first.
    async fn file_history(
        &self,
        ws: &Path,
        path: &str,
        limit: u32,
    ) -> Result<Vec<RevisionInfo>, VcsError>;

    // --- trees ---
    /// Every file at `rev`: path → object id. A link is no file, as on disk.
    async fn files_at(&self, ws: &Path, rev: &str) -> Result<BTreeMap<String, ObjectId>, VcsError>;
    /// The file at `path` in `rev` — one lookup, not a tree walk; `None`
    /// for a missing path, a directory or a link.
    async fn object_at(
        &self,
        ws: &Path,
        rev: &str,
        path: &str,
    ) -> Result<Option<ObjectId>, VcsError>;
    /// The object store behind `ws` (every workspace of one repository
    /// shares it). Synchronous: snapshot capture and content hashing read
    /// it from blocking threads.
    fn object_store(&self, ws: &Path) -> std::sync::Arc<dyn ObjectStore>;
    /// What the VCS already knows is unchanged since the head, by file
    /// stat — so a capture can back those files by their head objects
    /// without reading them. Blocking; build it once per sweep.
    fn clean_baseline(&self, ws: &Path) -> Box<dyn CleanBaseline>;
    /// The revision graph of `ws`'s repository; one that can't be read
    /// answers `None` to everything.
    fn revision_graph(&self, ws: &Path) -> Box<dyn RevisionGraph>;
    /// Call `on_change` whenever `ws`'s refs move (a commit, a checkout, a
    /// fetch), debounced, until the returned guard is dropped. Runs on the
    /// caller's async runtime.
    fn watch_refs(
        &self,
        ws: &Path,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn Send>, VcsError>;

    // --- status, branches, blame ---
    async fn status(&self, ws: &Path) -> Result<WorkspaceStatus, VcsError>;
    /// [`Self::status`] of only `paths` (from the root): what it says of
    /// each and of nothing else, at a cost that follows the paths, not the
    /// size of the tree. A rename is not looked for (it shows as a deletion
    /// and an addition), so `moved` is empty.
    async fn status_of(&self, ws: &Path, paths: &[String]) -> Result<WorkspaceStatus, VcsError>;
    /// Of `paths`, those the VCS ignores and doesn't track: what its view of
    /// the working tree leaves out though oxplow tracks them (a local plan).
    async fn ignored(&self, ws: &Path, paths: &[String]) -> Result<Vec<String>, VcsError>;
    async fn branches(&self, ws: &Path) -> Result<Vec<Branch>, VcsError>;
    /// Every tag, sorted by name.
    async fn tags(&self, ws: &Path) -> Result<Vec<Tag>, VcsError>;
    async fn divergence(&self, ws: &Path, base: &str, head: &str) -> Result<Divergence, VcsError>;
    /// Who last changed each line of `path` at `rev`, or in the working
    /// tree when `rev` is `None`.
    async fn blame(
        &self,
        ws: &Path,
        path: &str,
        rev: Option<&str>,
    ) -> Result<Vec<BlameLine>, VcsError>;
    /// Where the histories of `a` and `b` fork; `None` when they share
    /// none.
    async fn merge_base(&self, ws: &Path, a: &str, b: &str) -> Result<Option<String>, VcsError>;

    // --- mutations (through the `vcs.*` commands only) ---
    /// Commit the workspace's changes; the new revision's id.
    async fn commit(&self, ws: &Path, req: CommitRequest) -> Result<String, VcsError>;
    /// Take back the unpushed commit `rev` whose parent is `parent`: the
    /// head returns to `parent`, the commit's changes stay staged. Refused,
    /// nothing changed, when the head is no longer `rev`, a remote holds
    /// it, or an operation (merge, rebase, …) is in progress.
    async fn uncommit(&self, ws: &Path, rev: &str, parent: &str) -> Result<(), VcsError>;
    async fn stage(&self, ws: &Path, paths: &[String]) -> Result<(), VcsError>;
    /// Throw away the workspace's changes to `paths`.
    async fn discard(&self, ws: &Path, paths: &[String]) -> Result<(), VcsError>;
    async fn fetch(&self, ws: &Path, remote: Option<&str>) -> Result<OpOutcome, VcsError>;
    async fn pull(&self, ws: &Path, from: Option<RemoteBranch>) -> Result<OpOutcome, VcsError>;
    async fn push(&self, ws: &Path, to: Option<RemoteBranch>) -> Result<OpOutcome, VcsError>;
    async fn merge(&self, ws: &Path, rev: &str) -> Result<OpOutcome, VcsError>;
    async fn checkout_branch(&self, ws: &Path, name: &str, create: bool) -> Result<(), VcsError>;
    async fn rename_branch(&self, ws: &Path, from: &str, to: &str) -> Result<(), VcsError>;
    async fn delete_branch(&self, ws: &Path, name: &str, force: bool) -> Result<(), VcsError>;
    async fn resolve_conflict(
        &self,
        ws: &Path,
        path: &str,
        choice: ConflictChoice,
    ) -> Result<(), VcsError>;

    // --- feature `isolated_workspaces` ---
    /// A new working copy at `at` on `branch`, created from `from` when
    /// the branch doesn't exist yet.
    async fn create_workspace(
        &self,
        repo: &Path,
        at: &Path,
        branch: &str,
        from: &str,
    ) -> Result<(), VcsError>;
    async fn list_workspaces(&self, repo: &Path) -> Result<Vec<VcsWorkspace>, VcsError>;
    /// The repository's remotes, by name (none for a provider without).
    async fn list_remotes(&self, repo: &Path) -> Result<Vec<VcsRemote>, VcsError>;
    /// Whether the working copy at `ws` may be removed without losing work:
    /// `Refused` says what it holds (uncommitted or ignored files, an
    /// operation in progress, commits on no branch). A VCS that can't tell
    /// refuses.
    async fn removable(&self, ws: &Path) -> Result<(), VcsError>;
    /// Remove the working copy at `at` and forget it, after the same check
    /// as [`Self::removable`]: it never removes what it can't prove safe.
    /// One already gone is only forgotten.
    async fn remove_workspace(&self, repo: &Path, at: &Path) -> Result<(), VcsError>;
}

/// One version of a workspace's tree: the working tree, a local-history
/// snapshot, or a VCS revision. The one "which version of a file" type
/// (it replaced `TreeVersion`, `DiffEndpoint` and the desktop's
/// `FileVersion`); `oxplow_app::trees::Trees` reads and diffs any of
/// them.
///
/// On the wire it is a string: `working`, `snap:<id>`, or the VCS's
/// `<rev_kind>:<rev>` (`git:HEAD`, `git:4c44d4…`) — the ref grammar's
/// `@rev` slot (`.context/resources.md`), where the working tree is the
/// omitted slot ([`Revision::rev_slot`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Revision {
    Working,
    Snapshot(i64),
    /// A revision of the VCS whose `rev_kind` is `kind`.
    Vcs {
        kind: String,
        rev: String,
    },
}

impl Revision {
    /// A git revision (a sha, a branch, `HEAD`).
    pub fn git(rev: impl Into<String>) -> Self {
        Revision::Vcs {
            kind: "git".into(),
            rev: rev.into(),
        }
    }

    /// The id a VCS revision names in its VCS (a commit sha); `None`
    /// for the working tree and snapshots.
    pub fn vcs_rev(&self) -> Option<&str> {
        match self {
            Revision::Vcs { rev, .. } => Some(rev),
            _ => None,
        }
    }

    /// The ref grammar's `@rev` slot: `None` for the working tree.
    pub fn rev_slot(&self) -> Option<String> {
        match self {
            Revision::Working => None,
            other => Some(other.to_string()),
        }
    }

    /// Inverse of [`Self::rev_slot`].
    pub fn from_rev_slot(slot: Option<&str>) -> Result<Self, String> {
        match slot {
            None => Ok(Revision::Working),
            Some(s) => s.parse(),
        }
    }
}

impl std::fmt::Display for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Revision::Working => f.write_str("working"),
            Revision::Snapshot(id) => write!(f, "snap:{id}"),
            Revision::Vcs { kind, rev } => write!(f, "{kind}:{rev}"),
        }
    }
}

impl std::str::FromStr for Revision {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if s == "working" {
            return Ok(Revision::Working);
        }
        let (kind, value) = s.split_once(':').ok_or_else(|| {
            format!("`{s}` isn't a revision (`working`, `snap:<id>`, `<vcs>:<rev>`)")
        })?;
        if value.is_empty() {
            return Err(format!("`{s}` names no revision"));
        }
        match kind {
            "snap" => value
                .parse()
                .map(Revision::Snapshot)
                .map_err(|_| format!("`{value}` isn't a snapshot id")),
            "" => Err(format!("`{s}` names no revision kind")),
            // It would read as an option on a VCS's command line.
            _ if value.starts_with('-') => Err(format!(
                "`{value}` isn't a revision (a revision can't start with `-`, an option)"
            )),
            _ => Ok(Revision::Vcs {
                kind: kind.into(),
                rev: value.into(),
            }),
        }
    }
}

impl Serialize for Revision {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Revision {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl specta::Type for Revision {
    fn definition(_types: &mut specta::Types) -> specta::datatype::DataType {
        specta::datatype::DataType::Reference(specta_typescript::define("string"))
    }
}

#[cfg(test)]
mod revision_tests {
    use super::Revision;

    /// Ancestry answers each known pair, or-equal included, and nothing
    /// for a revision it doesn't know.
    #[test]
    fn ancestry_answers_known_pairs_only() {
        use super::Ancestry;
        let a = Ancestry::from_fn(&["A", "B", "C"], |x, y| x == "A" && y == "B");
        assert_eq!(a.is_ancestor_or_equal("A", "B"), Some(true));
        assert_eq!(a.is_ancestor_or_equal("B", "A"), Some(false));
        assert_eq!(a.is_ancestor_or_equal("C", "C"), Some(true));
        assert_eq!(a.is_ancestor_or_equal("A", "Z"), None);
        let many: Vec<String> = (0..130).map(|i| format!("r{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let wide = Ancestry::from_fn(&refs, |_, y| y == "r129");
        assert_eq!(wide.is_ancestor_or_equal("r0", "r129"), Some(true));
        assert_eq!(wide.is_ancestor_or_equal("r128", "r0"), Some(false));
    }

    /// a revision that reads as a command-line option is refused,
    /// so it can't reach git's argv as a flag.
    #[test]
    fn a_revision_cannot_be_an_option() {
        for bad in ["git:--contents=/etc/hosts", "git:-p"] {
            assert!(bad.parse::<Revision>().is_err(), "{bad}");
        }
        assert!("git:HEAD~1".parse::<Revision>().is_ok());
    }

    /// P5.B2: a revision round-trips through its wire string and
    /// the ref grammar's `@rev` slot, where the working tree is the
    /// omitted slot.
    #[test]
    fn revisions_round_trip_through_the_wire_and_the_rev_slot() {
        for (rev, wire) in [
            (Revision::Working, "working"),
            (Revision::Snapshot(42), "snap:42"),
            (Revision::git("HEAD"), "git:HEAD"),
            (Revision::git("a:b"), "git:a:b"),
        ] {
            assert_eq!(rev.to_string(), wire);
            assert_eq!(wire.parse::<Revision>().unwrap(), rev);
            assert_eq!(serde_json::to_value(&rev).unwrap(), serde_json::json!(wire));
            assert_eq!(
                Revision::from_rev_slot(rev.rev_slot().as_deref()).unwrap(),
                rev
            );
        }
        assert_eq!(Revision::Working.rev_slot(), None);
        for bad in ["", "HEAD", "snap:x", "git:", ":x"] {
            assert!(bad.parse::<Revision>().is_err(), "{bad}");
        }
    }
}
