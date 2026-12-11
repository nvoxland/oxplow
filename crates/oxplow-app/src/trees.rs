//! Every version of a workspace's tree behind one interface
//! (`.context/vcs.md` "Trees"): list, read and diff the working tree, a
//! local-history snapshot, or a VCS revision, named by
//! [`Revision`]. Diff views, change analysis and the code-quality scans
//! read through here, so none of them knows where the bytes live.
//!
//! Every tree honours the workspace filter (`.git`, oxplow's `.oxplow`
//! state, and the `build-output` file kinds; `.gitignore` decides nothing), on
//! every side of a diff: a path filtered on one side only would show as
//! deleted. Git's own view (what it ignores) is applied only on git pages
//! (`in_vcs_view`).
//!
//! **Identity spaces.** A snapshot compares by content hash (xxh3); VCS
//! trees and the working tree compare by the VCS's object ids. A diff of
//! two sides in the same space compares ids without reading a byte; a
//! mixed diff normalizes the snapshot side into VCS ids
//! (`ObjectStore::id_of` over its bytes).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use oxplow_db::{SnapshotStorage, SnapshotTree, SqliteSnapshotStore};
use oxplow_domain::vcs::{FileStatus, ObjectId, ObjectStore, Revision, Vcs, WorkspaceStatus};
use oxplow_domain::{ChangeStatus, DomainError, FileChange};
use oxplow_fs_watch::WorkspaceFilter;
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use specta::Type;

use crate::blob_store::BlobStore;

/// One path that differs between two revisions. `additions`/`deletions`
/// are line counts, `0` for binary or unreadable content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DiffEntry {
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub status: FileStatus,
    pub additions: u32,
    pub deletions: u32,
}

/// One path that differs between two revisions, without line counts:
/// what a changed-paths view needs, found by comparing ids alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ChangedPath {
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub status: FileStatus,
}

/// Past this many changed paths, looking each one up costs more than comparing
/// the trees.
pub const MAX_PATHS_ASKED: usize = 5_000;

/// Where a path's bytes are.
#[derive(Clone, Debug)]
enum Source {
    /// An address in the oxplow blob store.
    Blob(String),
    /// An object in the VCS's store.
    Object(ObjectId),
    /// A file on disk.
    File(PathBuf),
    /// Oversize or pruned: no bytes.
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Space {
    Snapshot,
    Vcs,
}

/// A path's content within one tree: its identity in the tree's space,
/// and where to read it.
#[derive(Clone, Debug)]
struct Cell {
    id: String,
    source: Source,
    /// Its size in bytes, when the tree knows it without reading.
    size: Option<u64>,
}

type Cells = BTreeMap<String, Cell>;

pub struct Trees {
    vcs: Arc<dyn Vcs>,
    snapshots: Arc<SqliteSnapshotStore>,
    blobs: BlobStore,
    /// The project's `build-output` globs, which every tree leaves out.
    build_output: oxplow_fs_watch::BuildOutputGlobs,
}

fn invalid(m: impl Into<String>) -> DomainError {
    DomainError::Invalid(m.into())
}

async fn blocking<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, DomainError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| DomainError::Invariant(format!("tree read didn't finish: {e}")))
}

/// `path` as a workspace-relative path that can't leave the workspace.
pub(crate) fn relative(path: &str) -> Result<&str, DomainError> {
    let p = Path::new(path);
    if path.is_empty() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(invalid(format!(
            "`{path}` isn't a path inside the workspace"
        )));
    }
    Ok(path)
}

impl Trees {
    pub fn new(
        vcs: Arc<dyn Vcs>,
        snapshots: Arc<SqliteSnapshotStore>,
        blobs: BlobStore,
        build_output: oxplow_fs_watch::BuildOutputGlobs,
    ) -> Self {
        Self {
            vcs,
            snapshots,
            blobs,
            build_output,
        }
    }

    pub(crate) fn filter(&self, ws: &Path) -> WorkspaceFilter {
        WorkspaceFilter::for_project(ws, &self.build_output)
    }

    /// The VCS revision `rev` names, refusing another VCS's.
    fn vcs_rev<'a>(&self, kind: &str, rev: &'a str) -> Result<&'a str, DomainError> {
        if kind != self.vcs.rev_kind() {
            return Err(invalid(format!(
                "`{kind}:{rev}` is a {kind} revision; this workspace is under {}",
                self.vcs.rev_kind()
            )));
        }
        Ok(rev)
    }

    /// The VCS revision `snapshot`'s tree equals — set when it was taken
    /// on a clean workspace at its head, or when the head later moved onto
    /// an unchanged tree.
    pub async fn revision_of(&self, snapshot: i64) -> Result<Option<Revision>, DomainError> {
        self.snapshots.get_snapshot_revision(snapshot).await
    }

    /// Every file in `rev`, sorted.
    pub async fn files_at(&self, ws: &Path, rev: &Revision) -> Result<Vec<String>, DomainError> {
        Ok(self.cells(ws, rev).await?.0.into_keys().collect())
    }

    /// The bytes of `path` at `rev`; `None` when it isn't there (or has
    /// no bytes: oversize, pruned).
    pub async fn read_at(
        &self,
        ws: &Path,
        rev: &Revision,
        path: &str,
    ) -> Result<Option<Vec<u8>>, DomainError> {
        let path = relative(path)?;
        let source = match rev {
            Revision::Working => Source::File(ws.join(path)),
            Revision::Snapshot(id) => match self.snapshots.content_ref_for_path(*id, path).await? {
                Some(r) => snapshot_source(r.storage, Some(&r.hash)),
                None => return Ok(None),
            },
            Revision::Vcs { kind, rev } => {
                let rev = self.vcs_rev(kind, rev)?;
                match self.vcs.object_at(ws, rev, path).await? {
                    Some(id) => Source::Object(id),
                    None => return Ok(None),
                }
            }
        };
        self.read(ws, &source).await
    }

    /// The text of every file in `rev` that `keep` accepts; binary and
    /// unreadable files are left out. What the code-quality scans parse.
    pub async fn corpus(
        &self,
        ws: &Path,
        rev: &Revision,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, String)>, DomainError> {
        let (cells, _) = self.cells(ws, rev).await?;
        let mut out = Vec::new();
        for (path, cell) in cells.into_iter().filter(|(p, _)| keep(p)) {
            if let Some(bytes) = self.read(ws, &cell.source).await? {
                if let Ok(text) = String::from_utf8(bytes) {
                    out.push((path, text));
                }
            }
        }
        Ok(out)
    }

    /// The text of the files in `rev` that `keep` accepts, one at a time in
    /// path order, each given to `visit` (`true` stops the walk): only a file
    /// `visit` is about to see is read, and one over `max_bytes` is skipped,
    /// not read when its size is known. Binary and unreadable files are left
    /// out. The paths of the oversize files skipped come back. What a grep
    /// reads: a search that has its answer stops reading.
    pub async fn walk_text(
        &self,
        ws: &Path,
        rev: &Revision,
        prefix: &str,
        keep: impl Fn(&str) -> bool,
        max_bytes: u64,
        mut visit: impl FnMut(&str, &str) -> bool,
    ) -> Result<Vec<String>, DomainError> {
        let (cells, _) = self.cells_under(ws, rev, prefix).await?;
        let mut skipped = Vec::new();
        for (path, cell) in cells.into_iter().filter(|(p, _)| keep(p)) {
            if cell.size.is_some_and(|s| s > max_bytes) {
                skipped.push(path);
                continue;
            }
            let Some(bytes) = self.read(ws, &cell.source).await? else {
                continue;
            };
            if bytes.len() as u64 > max_bytes {
                skipped.push(path);
                continue;
            }
            if let Ok(text) = String::from_utf8(bytes) {
                if visit(&path, &text) {
                    break;
                }
            }
        }
        Ok(skipped)
    }

    /// Every file in `rev` that `keep` accepts, each with its content id
    /// and a way to read its text — read only if the duplicate scan's
    /// cache doesn't know the id. The id is qualified by its space (a
    /// snapshot's content hash, a VCS object id), so ids from different
    /// spaces can't meet.
    pub async fn cached_corpus(
        &self,
        ws: &Path,
        rev: &Revision,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Vec<oxplow_code_dup::CachedFile>, DomainError> {
        let (cells, space) = self.cells(ws, rev).await?;
        let space = match space {
            Space::Snapshot => "snapshot",
            Space::Vcs => "vcs",
        };
        let reader = Arc::new(self.reader(ws));
        Ok(cells
            .into_iter()
            .filter(|(p, _)| keep(p))
            .map(|(path, cell)| {
                let (reader, source) = (Arc::clone(&reader), cell.source);
                oxplow_code_dup::CachedFile {
                    path,
                    key: Some(oxplow_code_dup::FileKey {
                        space: space.into(),
                        id: cell.id,
                    }),
                    text: Box::new(move || {
                        reader
                            .read(&source)
                            .and_then(|bytes| String::from_utf8(bytes).ok())
                    }),
                }
            })
            .collect())
    }

    /// What changed from `from` to `to` (from nothing when `from` is
    /// `None`), sorted by path: ids compared, no bytes read for the
    /// changed files. Use this when the line counts aren't shown.
    pub async fn changes(
        &self,
        ws: &Path,
        from: Option<&Revision>,
        to: &Revision,
    ) -> Result<Vec<ChangedPath>, DomainError> {
        let (_, _, changes) = self.compare(ws, from, to).await?;
        Ok(changes
            .into_iter()
            .map(|c| ChangedPath {
                path: c.path,
                status: file_status(c.status),
            })
            .collect())
    }

    /// [`Self::changes`] with line counts. Reading and counting every
    /// changed file is CPU-bound, so it runs as one blocking task: a big
    /// diff never holds an async worker.
    pub async fn diff(
        &self,
        ws: &Path,
        from: Option<&Revision>,
        to: &Revision,
    ) -> Result<Vec<DiffEntry>, DomainError> {
        let (before, after, changes) = self.compare(ws, from, to).await?;
        let reader = self.reader(ws);
        let entries = blocking(move || {
            changes
                .into_iter()
                .map(|c| {
                    let read = |cells: &Cells| {
                        cells
                            .get(&c.path)
                            .and_then(|cell| reader.read(&cell.source))
                    };
                    let (old, new) = (read(&before), read(&after));
                    let (additions, deletions) = count_lines(old.as_deref(), new.as_deref());
                    DiffEntry {
                        status: file_status(c.status),
                        path: c.path,
                        additions,
                        deletions,
                    }
                })
                .collect()
        })
        .await?;
        match (from, to) {
            (Some(Revision::Vcs { .. }), Revision::Working) => self.in_vcs_view(ws, entries).await,
            _ => Ok(entries),
        }
    }

    /// The VCS's view of the working tree against `from`, given what it just
    /// said of it (`status`): what the change views show. When `from` is the
    /// head, `status` already names every path that can differ, so this looks
    /// at those alone, and costs what changed rather than the size of the
    /// tree: this runs on every burst of edits. It gives what [`Self::diff`]
    /// gives, which it falls back to otherwise.
    pub async fn diff_from_status(
        &self,
        ws: &Path,
        from: Option<&Revision>,
        status: &WorkspaceStatus,
    ) -> Result<Vec<DiffEntry>, DomainError> {
        let at_head = self.vcs.head(ws).await.ok().and_then(|h| h.revision);
        let paths: BTreeSet<&String> = status.entries.iter().map(|e| &e.path).collect();
        match from {
            Some(Revision::Vcs { rev, .. })
                if at_head.as_ref() == Some(rev) && paths.len() <= MAX_PATHS_ASKED =>
            {
                self.diff_paths(ws, rev, paths).await
            }
            // No revision yet: the whole tree is new, as the VCS sees it.
            None => {
                let entries = self.diff(ws, None, &Revision::Working).await?;
                self.in_vcs_view(ws, entries).await
            }
            _ => self.diff(ws, from, &Revision::Working).await,
        }
    }

    /// Of `entries` (changes from a VCS revision to the working tree), what
    /// the VCS sees: a file it ignores and doesn't track (a local plan) is
    /// the project's, and in every other view, but not new to the VCS.
    async fn in_vcs_view(
        &self,
        ws: &Path,
        entries: Vec<DiffEntry>,
    ) -> Result<Vec<DiffEntry>, DomainError> {
        let added: Vec<String> = entries
            .iter()
            .filter(|e| e.status == FileStatus::Added)
            .map(|e| e.path.clone())
            .collect();
        if added.is_empty() {
            return Ok(entries);
        }
        let ignored: std::collections::HashSet<String> =
            self.vcs.ignored(ws, &added).await?.into_iter().collect();
        Ok(entries
            .into_iter()
            .filter(|e| e.status != FileStatus::Added || !ignored.contains(&e.path))
            .collect())
    }

    /// What differs from `rev` in the working tree among `paths` alone, as the
    /// VCS sees it: a path the filter drops, one the VCS ignores and doesn't
    /// track, or one with the same bytes as at `rev`, says nothing.
    /// It costs what is asked about, not the size of the tree.
    pub async fn diff_paths(
        &self,
        ws: &Path,
        rev: &str,
        paths: impl IntoIterator<Item = &String>,
    ) -> Result<Vec<DiffEntry>, DomainError> {
        let filter = self.filter(ws);
        let mut heads = Vec::new();
        for path in paths {
            if !filter.ignore(Path::new(path), false) {
                let id = self.vcs.object_at(ws, rev, path).await?;
                heads.push((path.clone(), id));
            }
        }
        let (root, objects) = (ws.to_path_buf(), self.vcs.object_store(ws));
        let entries = blocking(move || {
            heads
                .into_iter()
                .filter_map(|(path, head)| {
                    let file = root.join(&path);
                    // As a walk of the tree finds it: a regular file.
                    let now = std::fs::symlink_metadata(&file)
                        .is_ok_and(|m| m.is_file())
                        .then(|| std::fs::read(&file).ok())
                        .flatten();
                    let status = match (&head, &now) {
                        (None, None) => return None,
                        (Some(head), Some(now)) => {
                            if objects.id_of(now) == *head {
                                return None;
                            }
                            FileStatus::Modified
                        }
                        (None, Some(_)) => FileStatus::Added,
                        (Some(_), None) => FileStatus::Deleted,
                    };
                    let old = head.and_then(|id| objects.read(&id));
                    let (additions, deletions) = count_lines(old.as_deref(), now.as_deref());
                    Some(DiffEntry {
                        status,
                        path,
                        additions,
                        deletions,
                    })
                })
                .collect()
        })
        .await?;
        self.in_vcs_view(ws, entries).await
    }

    /// Both sides' cells, in one identity space, and the paths whose ids
    /// differ.
    async fn compare(
        &self,
        ws: &Path,
        from: Option<&Revision>,
        to: &Revision,
    ) -> Result<(Cells, Cells, Vec<FileChange>), DomainError> {
        let ids = |c: &Cells| -> BTreeMap<String, String> {
            c.iter().map(|(p, c)| (p.clone(), c.id.clone())).collect()
        };
        match (from, to) {
            // Two snapshots: settle un-hashed VCS-backed rows first, so
            // equal bytes compare equal.
            (Some(Revision::Snapshot(a)), Revision::Snapshot(b)) => {
                let mut ta = self.snapshots.tree_at(*a).await?;
                let mut tb = self.snapshots.tree_at(*b).await?;
                self.snapshots.resolve_for_compare(&mut ta, &mut tb).await?;
                let filter = self.filter(ws);
                let before = snapshot_cells(ta, &filter);
                let after = snapshot_cells(tb, &filter);
                let changes = oxplow_domain::diff_trees(&ids(&before), &ids(&after));
                Ok((before, after, changes))
            }
            _ => {
                let (mut before, before_space) = match from {
                    Some(Revision::Snapshot(a)) => {
                        let tree = self.snapshots.tree_at(*a).await?;
                        (
                            snapshot_cells(tree, &self.filter(ws)),
                            Some(Space::Snapshot),
                        )
                    }
                    Some(rev) => {
                        let (c, s) = self.cells(ws, rev).await?;
                        (c, Some(s))
                    }
                    None => (Cells::new(), None),
                };
                let (mut after, after_space) = self.cells(ws, to).await?;
                if before_space.is_some_and(|s| s != after_space) {
                    before = self.normalize(ws, before).await?;
                    after = self.normalize(ws, after).await?;
                }
                let changes = oxplow_domain::diff_trees(&ids(&before), &ids(&after));
                Ok((before, after, changes))
            }
        }
    }

    /// `rev`'s filtered `path → Cell` tree and its identity space.
    async fn cells(&self, ws: &Path, rev: &Revision) -> Result<(Cells, Space), DomainError> {
        self.cells_under(ws, rev, "").await
    }

    /// [`Self::cells`] for the paths starting with `prefix`: a snapshot
    /// reads only the rows under it, the other revisions list the whole
    /// tree and keep those.
    async fn cells_under(
        &self,
        ws: &Path,
        rev: &Revision,
        prefix: &str,
    ) -> Result<(Cells, Space), DomainError> {
        let filter = self.filter(ws);
        let keep = |p: &str| !filter.ignore(Path::new(p), false) && p.starts_with(prefix);
        match rev {
            Revision::Snapshot(id) => {
                let tree = self.snapshots.tree_at_prefix(*id, prefix).await?;
                Ok((snapshot_cells(tree, &filter), Space::Snapshot))
            }
            Revision::Vcs { kind, rev } => {
                let rev = self.vcs_rev(kind, rev)?;
                let cells = self
                    .vcs
                    .files_at(ws, rev)
                    .await?
                    .into_iter()
                    .filter(|(p, _)| keep(p))
                    .map(|(p, id)| {
                        (
                            p,
                            Cell {
                                id: id.0.clone(),
                                source: Source::Object(id),
                                size: None,
                            },
                        )
                    })
                    .collect();
                Ok((cells, Space::Vcs))
            }
            Revision::Working => Ok((self.working_cells(ws, filter).await?, Space::Vcs)),
        }
    }

    /// The working tree in VCS-id space. A file the VCS reports clean
    /// reuses its head object id (no read); anything else is hashed.
    async fn working_cells(
        &self,
        ws: &Path,
        filter: WorkspaceFilter,
    ) -> Result<Cells, DomainError> {
        let head = match self.vcs.head(ws).await.ok().and_then(|h| h.revision) {
            Some(rev) => self.vcs.files_at(ws, &rev).await?,
            None => BTreeMap::new(),
        };
        let changed: BTreeSet<String> = match self.vcs.status(ws).await {
            Ok(s) => s.entries.into_iter().map(|e| e.path).collect(),
            Err(_) => BTreeSet::new(),
        };
        let clean: BTreeMap<String, ObjectId> = head
            .into_iter()
            .filter(|(p, _)| !changed.contains(p))
            .collect();
        let (root, objects) = (ws.to_path_buf(), self.vcs.object_store(ws));
        blocking(move || {
            let mut out = Cells::new();
            for entry in walkdir::WalkDir::new(&root)
                .into_iter()
                .filter_entry(|e| {
                    e.depth() == 0 || {
                        let rel = e.path().strip_prefix(&root).unwrap_or(e.path());
                        !filter.ignore(rel, e.file_type().is_dir())
                    }
                })
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_file())
            {
                let Ok(rel) = entry.path().strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                let id = match clean.get(&rel) {
                    Some(id) => id.0.clone(),
                    None => match std::fs::read(entry.path()) {
                        Ok(bytes) => objects.id_of(&bytes).0,
                        Err(_) => continue,
                    },
                };
                out.insert(
                    rel,
                    Cell {
                        id,
                        source: Source::File(entry.path().to_path_buf()),
                        size: None,
                    },
                );
            }
            out
        })
        .await
    }

    /// Re-key snapshot-space cells into VCS ids (VCS-space cells are
    /// already there). Reads and hashes, so on a blocking thread.
    async fn normalize(&self, ws: &Path, mut cells: Cells) -> Result<Cells, DomainError> {
        let reader = self.reader(ws);
        blocking(move || {
            for cell in cells.values_mut() {
                match &cell.source {
                    Source::Blob(_) => {
                        if let Some(bytes) = reader.read(&cell.source) {
                            cell.id = reader.objects.id_of(&bytes).0;
                        }
                    }
                    Source::Object(id) => cell.id = id.0.clone(),
                    Source::File(_) | Source::Unreadable => {}
                }
            }
            cells
        })
        .await
    }

    fn reader(&self, ws: &Path) -> Reader {
        Reader {
            blobs: self.blobs.clone(),
            objects: self.vcs.object_store(ws),
        }
    }

    async fn read(&self, ws: &Path, source: &Source) -> Result<Option<Vec<u8>>, DomainError> {
        let (reader, source) = (self.reader(ws), source.clone());
        blocking(move || reader.read(&source)).await
    }
}

/// Reads a [`Source`]'s bytes synchronously — for a blocking thread.
struct Reader {
    blobs: BlobStore,
    objects: Arc<dyn ObjectStore>,
}

impl Reader {
    fn read(&self, source: &Source) -> Option<Vec<u8>> {
        match source {
            Source::Blob(addr) => self.blobs.read(addr).ok(),
            Source::Object(id) => self.objects.read(id),
            Source::File(path) => std::fs::read(path).ok(),
            Source::Unreadable => None,
        }
    }
}

fn file_status(status: ChangeStatus) -> FileStatus {
    match status {
        ChangeStatus::Added => FileStatus::Added,
        ChangeStatus::Modified => FileStatus::Modified,
        ChangeStatus::Deleted => FileStatus::Deleted,
    }
}

/// A snapshot's files, filtered, in snapshot space.
fn snapshot_cells(tree: SnapshotTree, filter: &WorkspaceFilter) -> Cells {
    tree.into_iter()
        .filter(|(p, _)| !filter.ignore(Path::new(p), false))
        .map(|(path, entry)| {
            let id = entry.identity();
            let source = snapshot_source(entry.storage, entry.address.as_deref());
            let size = u64::try_from(entry.size_bytes).ok();
            (path, Cell { id, source, size })
        })
        .collect()
}

fn snapshot_source(storage: SnapshotStorage, address: Option<&str>) -> Source {
    match (storage, address) {
        (SnapshotStorage::Oxplow, Some(a)) => Source::Blob(a.to_string()),
        (SnapshotStorage::Git, Some(oid)) => Source::Object(ObjectId(oid.to_string())),
        _ => Source::Unreadable,
    }
}

fn count_lines(old: Option<&[u8]>, new: Option<&[u8]>) -> (u32, u32) {
    let binary = |b: &&[u8]| b.contains(&0);
    if old.filter(binary).is_some() || new.filter(binary).is_some() {
        return (0, 0);
    }
    let text = |b: Option<&[u8]>| {
        b.map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    };
    let (old, new) = (text(old), text(new));
    let mut counts = (0u32, 0u32);
    for change in TextDiff::from_lines(old.as_str(), new.as_str()).iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => counts.0 += 1,
            ChangeTag::Delete => counts.1 += 1,
            ChangeTag::Equal => {}
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{commit_all, services_with_thread, ThreadFixture};
    use oxplow_db::FileSnapshot;
    use oxplow_domain::stores::StreamStore as _;

    fn by_path(entries: &[DiffEntry]) -> BTreeMap<&str, (FileStatus, u32, u32)> {
        entries
            .iter()
            .map(|e| (e.path.as_str(), (e.status, e.additions, e.deletions)))
            .collect()
    }

    /// A snapshot of `files` (path → content; `None` = a deletion), with
    /// the bytes in the blob store.
    async fn snapshot(f: &ThreadFixture, files: &[(&str, Option<&str>)]) -> i64 {
        let svc = &f.svc;
        let stream = svc.stream_store.list().await.unwrap()[0].id;
        let id = svc.snapshot_store.create_snapshot(stream).await.unwrap();
        for (path, content) in files {
            let hash = content.map(|c| svc.blobs.write(c.as_bytes()).unwrap());
            svc.snapshot_store
                .capture(FileSnapshot {
                    id: 0,
                    stream_id: stream,
                    path: (*path).into(),
                    blob_hash: hash,
                    size_bytes: content.map_or(0, |c| c.len() as i64),
                    captured_at: oxplow_domain::Timestamp::now(),
                    storage: if content.is_some() {
                        SnapshotStorage::Oxplow
                    } else {
                        SnapshotStorage::Deleted
                    },
                    snapshot_id: Some(id),
                    mtime_ms: None,
                    content_hash: None,
                })
                .await
                .unwrap();
        }
        id
    }

    /// A walk gives the files in path order, stops when told, and skips what
    /// is over the size cap without handing it over.
    #[tokio::test]
    async fn a_walk_stops_when_told_and_skips_oversize_files() {
        let f = services_with_thread().await;
        let (trees, ws) = (&f.svc.trees, f.svc.layout.project_dir.clone());
        let big = "x".repeat(100);
        let snap = snapshot(
            &f,
            &[
                ("b.rs", Some("fn b() {}\n")),
                ("a.rs", Some("fn a() {}\n")),
                ("big.rs", Some(big.as_str())),
                ("c.rs", Some("fn c() {}\n")),
            ],
        )
        .await;
        let rev = Revision::Snapshot(snap);
        let mut seen = Vec::new();
        let skipped = trees
            .walk_text(
                &ws,
                &rev,
                "",
                |_| true,
                50,
                |p, _| {
                    seen.push(p.to_string());
                    false
                },
            )
            .await
            .unwrap();
        assert_eq!(seen, ["a.rs", "b.rs", "c.rs"], "path order, big left out");
        assert_eq!(skipped, ["big.rs"]);
        let mut first = Vec::new();
        trees
            .walk_text(
                &ws,
                &rev,
                "",
                |_| true,
                50,
                |p, _| {
                    first.push(p.to_string());
                    true
                },
            )
            .await
            .unwrap();
        assert_eq!(first, ["a.rs"], "the walk stopped after the first file");
        let mut under = Vec::new();
        let skipped = trees
            .walk_text(
                &ws,
                &rev,
                "b",
                |_| true,
                50,
                |p, _| {
                    under.push(p.to_string());
                    false
                },
            )
            .await
            .unwrap();
        assert_eq!(under, ["b.rs"], "only the paths under the prefix");
        assert_eq!(skipped, ["big.rs"]);
    }

    /// P5.B2: a snapshot reads through `Trees` — its files, one
    /// file's bytes, and its text corpus — whatever the disk holds now.
    #[tokio::test]
    async fn a_snapshot_reads_through_trees() {
        let f = services_with_thread().await;
        let (trees, ws) = (&f.svc.trees, f.svc.layout.project_dir.clone());
        let snap = snapshot(&f, &[("a.rs", Some("fn a() {}\n")), ("b.txt", Some("b\n"))]).await;
        std::fs::write(ws.join("a.rs"), "changed\n").unwrap();
        let rev = Revision::Snapshot(snap);
        assert_eq!(
            trees.files_at(&ws, &rev).await.unwrap(),
            vec!["a.rs", "b.txt"]
        );
        assert_eq!(
            trees.read_at(&ws, &rev, "a.rs").await.unwrap().as_deref(),
            Some(&b"fn a() {}\n"[..])
        );
        assert_eq!(trees.read_at(&ws, &rev, "nope.rs").await.unwrap(), None);
        let corpus = trees
            .corpus(&ws, &rev, |p| p.ends_with(".rs"))
            .await
            .unwrap();
        assert_eq!(
            corpus,
            vec![("a.rs".to_string(), "fn a() {}\n".to_string())]
        );
        assert!(trees.read_at(&ws, &rev, "../x").await.is_err());
    }

    /// Conformance 7 (P5.B3): a snapshot taken on a clean
    /// workspace maps to its head revision and back, and diffs empty
    /// against it; one taken with an edit maps to none.
    #[tokio::test]
    async fn a_clean_snapshot_maps_to_its_revision_and_diffs_empty() {
        use crate::snapshot_capture::{SnapshotCaptureService, TakeRequest};
        use oxplow_domain::snapshot::SnapshotTrigger;
        let f = services_with_thread().await;
        let (trees, ws) = (&f.svc.trees, f.svc.layout.project_dir.clone());
        std::fs::write(ws.join("a.txt"), "one\n").unwrap();
        let head = commit_all(&ws, "c1");
        let capture = SnapshotCaptureService::new(
            f.svc.snapshot_store.clone(),
            f.svc.blobs.clone(),
            ws.clone(),
            f.svc.vcs.clone(),
            f.svc.stream_store.list().await.unwrap()[0].id,
            1_000_000,
            // The filter production captures with — what `Trees` reads by.
            WorkspaceFilter::for_project(&ws, &f.svc.build_output),
        )
        .with_settle_duration(std::time::Duration::ZERO)
        .with_predrain_delay(std::time::Duration::ZERO);
        let take = |capture: SnapshotCaptureService| async move {
            capture.enqueue_startup_diff().await.unwrap();
            capture
                .request_snapshot(TakeRequest {
                    trigger: SnapshotTrigger::Manual,
                    thread_id: None,
                    turn_id: None,
                    budget: None,
                    provider: None,
                })
                .await
                .unwrap()
                .expect("a snapshot")
        };
        let status = f.svc.vcs.status(&ws).await.unwrap();
        assert!(
            status.entries.is_empty(),
            "the fixture commits clean: {status:?}"
        );
        let clean = take(capture.clone()).await;
        let rev = Revision::git(head);
        assert_eq!(trees.revision_of(clean).await.unwrap(), Some(rev.clone()));
        let d = trees
            .diff(&ws, Some(&Revision::Snapshot(clean)), &rev)
            .await
            .unwrap();
        assert!(d.is_empty(), "{d:?}");

        std::fs::write(ws.join("a.txt"), "two\n").unwrap();
        let dirty = take(capture).await;
        assert_ne!(dirty, clean);
        assert_eq!(trees.revision_of(dirty).await.unwrap(), None);
    }

    /// Another VCS's revision is refused, naming this workspace's.
    #[tokio::test]
    async fn another_vcs_revision_is_refused() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        let jj = Revision::Vcs {
            kind: "jj".into(),
            rev: "@".into(),
        };
        let err = f
            .svc
            .trees
            .files_at(&ws, &jj)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("under git"), "{err}");
    }

    #[tokio::test]
    async fn two_snapshots_diff_to_what_changed() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        let p1 = snapshot(&f, &[("a.txt", Some("a1\n")), ("b.txt", Some("b\n"))]).await;
        let p2 = snapshot(
            &f,
            &[
                ("a.txt", Some("a2\n")),
                ("c.txt", Some("c\n")),
                ("b.txt", None),
            ],
        )
        .await;
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::Snapshot(p1)), &Revision::Snapshot(p2))
            .await
            .unwrap();
        assert_eq!(
            by_path(&d),
            BTreeMap::from([
                ("a.txt", (FileStatus::Modified, 1, 1)),
                ("b.txt", (FileStatus::Deleted, 0, 1)),
                ("c.txt", (FileStatus::Added, 1, 0)),
            ])
        );
        // From nothing, everything is added.
        let all = f
            .svc
            .trees
            .diff(&ws, None, &Revision::Snapshot(p1))
            .await
            .unwrap();
        assert!(all.iter().all(|e| e.status == FileStatus::Added), "{all:?}");
    }

    #[tokio::test]
    async fn two_commits_diff_with_line_counts() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join("keep.txt"), "k\n").unwrap();
        std::fs::write(ws.join("m.txt"), "a\nb\nc\n").unwrap();
        let c1 = commit_all(&ws, "c1");
        std::fs::write(ws.join("m.txt"), "a\nB\nc\nd\n").unwrap();
        let c2 = commit_all(&ws, "c2");
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(c1)), &Revision::git(c2))
            .await
            .unwrap();
        assert_eq!(
            by_path(&d),
            BTreeMap::from([("m.txt", (FileStatus::Modified, 2, 1))])
        );
    }

    /// A snapshot and a commit holding the same bytes compare equal once
    /// the snapshot side is normalized into VCS ids.
    #[tokio::test]
    async fn a_snapshot_and_a_commit_compare_by_content() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join("a.txt"), "one\ntwo\n").unwrap();
        let c1 = commit_all(&ws, "c1");
        let snap = Revision::Snapshot(snapshot(&f, &[("a.txt", Some("one\ntwo\n"))]).await);
        let same = f
            .svc
            .trees
            .diff(&ws, Some(&snap), &Revision::git(c1))
            .await
            .unwrap();
        assert!(!same.iter().any(|e| e.path == "a.txt"), "{same:?}");
        std::fs::write(ws.join("a.txt"), "one\nCHANGED\n").unwrap();
        let c2 = commit_all(&ws, "c2");
        let changed = f
            .svc
            .trees
            .diff(&ws, Some(&snap), &Revision::git(c2))
            .await
            .unwrap();
        assert_eq!(
            by_path(&changed).get("a.txt"),
            Some(&(FileStatus::Modified, 1, 1))
        );
    }

    #[tokio::test]
    async fn the_working_tree_diffs_against_its_head() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join("tracked.txt"), "t\n").unwrap();
        let head = commit_all(&ws, "c1");
        std::fs::write(ws.join("w.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(head)), &Revision::Working)
            .await
            .unwrap();
        let d = by_path(&d);
        assert_eq!(d.get("w.txt"), Some(&(FileStatus::Added, 3, 0)));
        assert!(!d.contains_key("tracked.txt"), "{d:?}");
    }

    /// Asking about some paths says what the whole compare says of them: an
    /// edit, an addition, a deletion, and nothing for a clean, an unknown or
    /// a git-ignored one (a diff from a commit is git's view).
    #[tokio::test]
    async fn a_diff_of_some_paths_is_what_the_whole_diff_says_of_them() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join(".gitignore"), "ignored.txt\n").unwrap();
        for path in ["edit.txt", "gone.txt", "same.txt", "elsewhere.txt"] {
            std::fs::write(ws.join(path), "one\ntwo\n").unwrap();
        }
        let head = commit_all(&ws, "c1");
        std::fs::write(ws.join("edit.txt"), "one\nchanged\n").unwrap();
        std::fs::remove_file(ws.join("gone.txt")).unwrap();
        std::fs::write(ws.join("same.txt"), "one\ntwo\n").unwrap();
        std::fs::write(ws.join("new.txt"), "new\n").unwrap();
        std::fs::write(ws.join("ignored.txt"), "x\n").unwrap();
        std::fs::write(ws.join("elsewhere.txt"), "not asked about\n").unwrap();
        let asked: Vec<String> = [
            "edit.txt",
            "gone.txt",
            "same.txt",
            "new.txt",
            "ignored.txt",
            "nowhere.txt",
        ]
        .map(String::from)
        .to_vec();
        let d = f.svc.trees.diff_paths(&ws, &head, &asked).await.unwrap();
        let full = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(head)), &Revision::Working)
            .await
            .unwrap();
        let expected: Vec<_> = full
            .iter()
            .filter(|e| asked.contains(&e.path))
            .cloned()
            .collect();
        assert_eq!(by_path(&d), by_path(&expected));
        let d = by_path(&d);
        assert_eq!(d.get("edit.txt"), Some(&(FileStatus::Modified, 1, 1)));
        assert_eq!(d.get("gone.txt").map(|e| e.0), Some(FileStatus::Deleted));
        assert_eq!(d.get("new.txt"), Some(&(FileStatus::Added, 1, 0)));
        assert_eq!(d.len(), 3, "{d:?}");
    }

    /// Asking git what changed gives what comparing the whole trees gives:
    /// every kind of change, a rename's two ends, a file git ignores, a file
    /// touched with the same bytes, a build-output one and a binary one; from
    /// another base too.
    #[tokio::test]
    async fn a_diff_from_status_is_what_a_full_diff_says() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        let write = |rel: &str, text: &[u8]| {
            let path = ws.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".gitignore", b"ignored.txt\n");
        for path in [
            "edit.txt",
            "gone.txt",
            "same.txt",
            "moved.txt",
            "staged.txt",
            "out/gen.txt",
        ] {
            write(path, b"one\ntwo\nthree\nfour\nfive\nsix\n");
        }
        write("bin.dat", b"a\0b");
        let head = commit_all(&ws, "c1");
        let rev = Revision::git(head);

        write("edit.txt", b"one\ntwo\nthree\nfour\nfive\nchanged\n");
        std::fs::remove_file(ws.join("gone.txt")).unwrap();
        write("same.txt", b"one\ntwo\nthree\nfour\nfive\nsix\n");
        write("new/deep/untracked.txt", b"new\n");
        write("ignored.txt", b"ignored\n");
        write("bin.dat", b"a\0c");
        write("out/gen.txt", b"regenerated\n");
        write("staged.txt", b"one\nstaged\n");
        write("staged-new.txt", b"added\n");
        std::fs::rename(ws.join("moved.txt"), ws.join("renamed.txt")).unwrap();
        let repo = git2::Repository::open(&ws).unwrap();
        let mut index = repo.index().unwrap();
        for path in ["staged.txt", "staged-new.txt", "renamed.txt"] {
            index.add_path(Path::new(path)).unwrap();
        }
        index.remove_path(Path::new("moved.txt")).unwrap();
        index.write().unwrap();

        let same = |fx: &ThreadFixture, rev: Revision| {
            let (trees, vcs, ws) = (fx.svc.trees.clone(), fx.svc.vcs.clone(), ws.clone());
            async move {
                let full = trees
                    .diff(&ws, Some(&rev), &Revision::Working)
                    .await
                    .unwrap();
                let status = vcs.status(&ws).await.unwrap();
                let fast = trees
                    .diff_from_status(&ws, Some(&rev), &status)
                    .await
                    .unwrap();
                assert_eq!(fast, full);
                fast
            }
        };
        let d = same(&f, rev.clone()).await;
        let d = by_path(&d);
        assert_eq!(d.get("edit.txt"), Some(&(FileStatus::Modified, 1, 1)));
        assert_eq!(d.get("gone.txt").map(|e| e.0), Some(FileStatus::Deleted));
        assert_eq!(d.get("moved.txt").map(|e| e.0), Some(FileStatus::Deleted));
        assert_eq!(d.get("renamed.txt").map(|e| e.0), Some(FileStatus::Added));
        assert_eq!(
            d.get("new/deep/untracked.txt"),
            Some(&(FileStatus::Added, 1, 0))
        );
        assert_eq!(d.get("bin.dat"), Some(&(FileStatus::Modified, 0, 0)));
        assert!(
            !d.contains_key("same.txt") && !d.contains_key("ignored.txt"),
            "{d:?}"
        );

        // What a `build-output` kind names is out of both.
        f.svc.build_output.set(["out/**".to_string()]);
        let d = same(&f, rev.clone()).await;
        assert!(!by_path(&d).contains_key("out/gen.txt"));

        // From another base: the whole comparison, less what git ignores.
        std::fs::write(ws.join("later.txt"), "x\n").unwrap();
        commit_all(&ws, "c2");
        let status = f.svc.vcs.status(&ws).await.unwrap();
        let d = f
            .svc
            .trees
            .diff_from_status(&ws, Some(&rev), &status)
            .await
            .unwrap();
        let d = by_path(&d);
        assert_eq!(
            d.get("later.txt").map(|e| e.0),
            Some(FileStatus::Added),
            "tracked at the head"
        );
        assert!(!d.contains_key("ignored.txt"), "{d:?}");
    }

    /// `changes` is the paths-only diff: what changed and how, without
    /// reading a byte to count lines.
    #[tokio::test]
    async fn changes_names_paths_and_statuses_without_counting() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join("gone.txt"), "g\n").unwrap();
        std::fs::write(ws.join("m.txt"), "a\n").unwrap();
        let head = commit_all(&ws, "c1");
        std::fs::remove_file(ws.join("gone.txt")).unwrap();
        std::fs::write(ws.join("m.txt"), "b\n").unwrap();
        std::fs::write(ws.join("new.txt"), "n\n").unwrap();
        let c = f
            .svc
            .trees
            .changes(&ws, Some(&Revision::git(head)), &Revision::Working)
            .await
            .unwrap();
        assert_eq!(
            c,
            vec![
                ChangedPath {
                    path: "gone.txt".into(),
                    status: FileStatus::Deleted
                },
                ChangedPath {
                    path: "m.txt".into(),
                    status: FileStatus::Modified
                },
                ChangedPath {
                    path: "new.txt".into(),
                    status: FileStatus::Added
                },
            ]
        );
    }

    /// a filtered path is out of scope on both sides — never
    /// "deleted" because the working tree hides it.
    #[tokio::test]
    async fn a_filtered_path_is_not_reported_deleted() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::create_dir_all(ws.join(".oxplow")).unwrap();
        std::fs::write(
            ws.join(".oxplow/.gitignore"),
            "*\n!.gitignore\n!project.yaml\n",
        )
        .unwrap();
        std::fs::write(
            ws.join(".oxplow/project.yaml"),
            "oxplow.testing.command: x\n",
        )
        .unwrap();
        std::fs::write(ws.join("normal.txt"), "x\n").unwrap();
        let c1 = commit_all(&ws, "c1");
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(c1)), &Revision::Working)
            .await
            .unwrap();
        let deleted: Vec<_> = d
            .iter()
            .filter(|e| e.status == FileStatus::Deleted)
            .collect();
        assert!(deleted.is_empty(), "{deleted:?}");
    }

    /// A tree is every file oxplow tracks: a plan git ignores is in the
    /// working tree. A diff from a commit to it is git's
    /// view: they are not new to git, but a change to a shared file is.
    #[tokio::test]
    async fn the_working_tree_has_what_git_ignores() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(
            ws.join(".oxplow/.gitignore"),
            "*\n!.gitignore\n!project.yaml\n",
        )
        .unwrap();
        std::fs::write(ws.join(".gitignore"), "ideas/\n").unwrap();
        let c1 = commit_all(&ws, "c1");
        std::fs::create_dir_all(ws.join("ideas")).unwrap();
        std::fs::write(ws.join("ideas/plan.md"), "# Plan\n").unwrap();
        std::fs::write(
            ws.join(".oxplow/project.yaml"),
            "oxplow.testing.command: x\n",
        )
        .unwrap();
        let files = f.svc.trees.files_at(&ws, &Revision::Working).await.unwrap();
        for path in ["ideas/plan.md", ".oxplow/project.yaml"] {
            assert!(files.iter().any(|f| f == path), "{path}: {files:?}");
        }
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(c1)), &Revision::Working)
            .await
            .unwrap();
        let d = by_path(&d);
        assert!(!d.contains_key("ideas/plan.md"), "{d:?}");
        assert!(d.contains_key(".oxplow/project.yaml"), "{d:?}");
    }

    /// A tracked link is none of the tree's files, at a commit as on disk:
    /// one nobody touched is no deletion.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_tracked_link_is_no_file_of_either_side() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        std::fs::write(ws.join("AGENTS.md"), "hi\n").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", ws.join("CLAUDE.md")).unwrap();
        let c1 = commit_all(&ws, "c1");
        std::fs::write(ws.join("AGENTS.md"), "hello\n").unwrap();
        let trees = &f.svc.trees;
        let d = trees
            .diff(&ws, Some(&Revision::git(c1.clone())), &Revision::Working)
            .await
            .unwrap();
        let d: Vec<_> = by_path(&d).into_keys().collect();
        assert_eq!(d, ["AGENTS.md"]);
        let asked = ["AGENTS.md".to_string(), "CLAUDE.md".to_string()];
        let d = trees.diff_paths(&ws, &c1, &asked).await.unwrap();
        let d: Vec<_> = d.into_iter().map(|e| e.path).collect();
        assert_eq!(d, ["AGENTS.md"]);
    }

    /// a diff between two commits honours the workspace filter
    /// like every other pair — a build-output path isn't reported.
    #[tokio::test]
    async fn a_commit_diff_leaves_out_filtered_paths() {
        let f = services_with_thread().await;
        let ws = f.svc.layout.project_dir.clone();
        f.svc.build_output.set(["dist/**".to_string()]);
        std::fs::create_dir_all(ws.join("dist")).unwrap();
        std::fs::write(ws.join("dist/app.js"), "v1\n").unwrap();
        std::fs::write(ws.join("src.txt"), "a\n").unwrap();
        let c1 = commit_all(&ws, "c1");
        std::fs::write(ws.join("dist/app.js"), "v2\n").unwrap();
        std::fs::write(ws.join("src.txt"), "b\n").unwrap();
        let c2 = commit_all(&ws, "c2");
        let d = f
            .svc
            .trees
            .diff(&ws, Some(&Revision::git(c1)), &Revision::git(c2))
            .await
            .unwrap();
        assert_eq!(
            by_path(&d),
            BTreeMap::from([("src.txt", (FileStatus::Modified, 1, 1))])
        );
    }
}
