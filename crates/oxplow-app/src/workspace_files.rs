//! A workspace's files (`.context/vcs.md`): list, read, write, create,
//! rename and delete under a stream's workspace, with path-traversal
//! protection, annotated with the VCS's status. Plain file I/O — no VCS
//! call beyond `status` — so it lives beside the router, not in a
//! provider. A write announces `WorkspaceChanged` for its stream.
//!
//! Every path resolves through `resolve_workspace_path`, which rejects
//! anything that escapes the root.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use thiserror::Error;

use oxplow_domain::vcs::{FileStatus, Vcs};
use oxplow_domain::StreamId;

use crate::events::{EventBus, OxplowEvent};
use crate::worktrees::WorktreeRouter;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct WorkspaceFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIndexedFile {
    pub path: String,
    pub status: Option<FileStatus>,
}

/// A file or folder of a workspace that its filter keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePath {
    pub path: String,
    pub is_dir: bool,
    /// A file's change against HEAD; none on a folder.
    pub status: Option<FileStatus>,
}

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("path resolves outside workspace")]
    PathEscape,
    /// `a/../b` is refused as written, though it stays inside the
    /// root: through a symlink `a` it need not.
    #[error("a path can't contain `..`")]
    ParentComponent,
    /// The repository's own metadata (hooks, config) isn't a workspace file.
    #[error("the repository's `.git` isn't a workspace file")]
    GitDirectory,
    #[error("path does not exist")]
    NotFound,
    #[error("path already exists")]
    AlreadyExists,
    /// A change names no stream, or one that doesn't exist: refused
    /// rather than landing in the primary worktree.
    #[error("{0}")]
    NoStream(String),
    /// The path is the workspace itself.
    #[error("the path names the whole workspace")]
    WholeWorkspace,
}

/// A stream's files. Held in `Services` as `workspace_files`.
pub struct WorkspaceFiles {
    router: Arc<WorktreeRouter>,
    vcs: Arc<dyn Vcs>,
    events: EventBus,
    /// The project's `build-output` globs, which its filters judge by.
    build_output: oxplow_fs_watch::BuildOutputGlobs,
}

impl WorkspaceFiles {
    pub fn new(
        router: Arc<WorktreeRouter>,
        vcs: Arc<dyn Vcs>,
        events: EventBus,
        build_output: oxplow_fs_watch::BuildOutputGlobs,
    ) -> Self {
        Self {
            router,
            vcs,
            events,
            build_output,
        }
    }

    /// Path → status for the workspace; empty when it isn't under
    /// version control.
    async fn statuses(&self, root: &Path) -> HashMap<String, FileStatus> {
        self.vcs
            .status(root)
            .await
            .map(|s| s.entries.into_iter().map(|e| (e.path, e.status)).collect())
            .unwrap_or_default()
    }

    fn announce(&self, stream_id: Option<&str>) {
        if let Some(id) = stream_id.and_then(StreamId::try_from_str) {
            self.events.emit(OxplowEvent::WorkspaceChanged {
                stream_id: id,
                paths: Vec::new(),
                overflow: false,
            });
        }
    }

    /// Where a change to `stream_id`'s files goes: its own worktree,
    /// never the primary's by default ([`WorktreeRouter::resolve_strict`]).
    async fn root_for_change(&self, stream_id: Option<&str>) -> Result<PathBuf, WorkspaceError> {
        self.router
            .resolve_strict(stream_id)
            .await
            .map(|r| r.into_local_path())
            .map_err(|e| WorkspaceError::NoStream(e.to_string()))
    }

    async fn blocking<R: Send + 'static>(
        f: impl FnOnce() -> Result<R, WorkspaceError> + Send + 'static,
    ) -> Result<R, WorkspaceError> {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|e| WorkspaceError::Io(std::io::Error::other(e.to_string())))?
    }

    /// The filter for `root`: rooted at that workspace (a stream's, not the
    /// primary's).
    fn filter_for(&self, root: &Path) -> oxplow_fs_watch::WorkspaceFilter {
        oxplow_fs_watch::WorkspaceFilter::for_project(root, &self.build_output)
    }

    /// Every file, pruned by the stream's filter ([`Self::filter_for`]),
    /// which also bounds the walk.
    pub async fn list_files(
        &self,
        stream_id: Option<&str>,
    ) -> Result<Vec<WorkspaceIndexedFile>, WorkspaceError> {
        let root = self.router.resolve(stream_id).await.into_local_path();
        let filter = self.filter_for(&root);
        let statuses = self.statuses(&root).await;
        Self::blocking(move || {
            list_workspace_files(&root, &statuses, "", &|path| {
                filter.ignore(Path::new(path), false)
            })
        })
        .await
    }

    /// The files and folders the stream's filter keeps
    /// ([`list_workspace_paths`]): in `folder` alone, or the whole tree.
    pub async fn list_paths(
        &self,
        stream_id: Option<&str>,
        folder: Option<String>,
    ) -> Result<Vec<WorkspacePath>, WorkspaceError> {
        let root = self.router.resolve(stream_id).await.into_local_path();
        let filter = self.filter_for(&root);
        let statuses = self.statuses(&root).await;
        Self::blocking(move || {
            let ignore = |path: &str, is_dir: bool| filter.ignore(Path::new(path), is_dir);
            match folder {
                Some(folder) => list_workspace_paths(&root, &statuses, &folder, false, &ignore),
                None => list_workspace_paths(&root, &statuses, "", true, &ignore),
            }
        })
        .await
    }

    /// Lines containing `query` across the files the stream's filter
    /// keeps ([`search_workspace_text`]).
    pub async fn search_text(
        &self,
        stream_id: Option<&str>,
        query: String,
        limit: usize,
    ) -> Result<Vec<TextSearchHit>, WorkspaceError> {
        let root = self.router.resolve(stream_id).await.into_local_path();
        let filter = self.filter_for(&root);
        Self::blocking(move || {
            search_workspace_text(&root, &query, limit, &|path| {
                filter.ignore(Path::new(path), false)
            })
        })
        .await
    }

    pub async fn read(
        &self,
        stream_id: Option<&str>,
        relative_path: String,
    ) -> Result<WorkspaceFile, WorkspaceError> {
        let root = self.router.resolve(stream_id).await.into_local_path();
        Self::blocking(move || read_workspace_file(&root, &relative_path)).await
    }

    pub async fn write(
        &self,
        stream_id: Option<&str>,
        relative_path: String,
        content: String,
    ) -> Result<WorkspaceFile, WorkspaceError> {
        let root = self.root_for_change(stream_id).await?;
        let out =
            Self::blocking(move || write_workspace_file(&root, &relative_path, &content)).await?;
        self.announce(stream_id);
        Ok(out)
    }

    pub async fn create_file(
        &self,
        stream_id: Option<&str>,
        relative_path: String,
        content: String,
    ) -> Result<WorkspaceFile, WorkspaceError> {
        let root = self.root_for_change(stream_id).await?;
        let out =
            Self::blocking(move || create_workspace_file(&root, &relative_path, &content)).await?;
        self.announce(stream_id);
        Ok(out)
    }

    pub async fn create_directory(
        &self,
        stream_id: Option<&str>,
        relative_path: String,
    ) -> Result<String, WorkspaceError> {
        let root = self.root_for_change(stream_id).await?;
        Self::blocking(move || create_workspace_directory(&root, &relative_path)).await
    }

    pub async fn rename(
        &self,
        stream_id: Option<&str>,
        from_path: String,
        to_path: String,
    ) -> Result<(String, String), WorkspaceError> {
        let root = self.root_for_change(stream_id).await?;
        let out =
            Self::blocking(move || rename_workspace_path(&root, &from_path, &to_path)).await?;
        self.announce(stream_id);
        Ok(out)
    }

    pub async fn delete(
        &self,
        stream_id: Option<&str>,
        relative_path: String,
    ) -> Result<String, WorkspaceError> {
        let root = self.root_for_change(stream_id).await?;
        let out = Self::blocking(move || delete_workspace_path(&root, &relative_path)).await?;
        self.announce(stream_id);
        Ok(out)
    }
}

/// Recursive flatten — every file under `root_dir`, sorted by path.
/// `ignore` is consulted with each entry's workspace-relative path;
/// ignored directories are pruned (not descended), so the caller's
/// `build-output` exclusions also bound the walk's cost — a node_modules
/// tree is hundreds of thousands of entries the quick-open index has
/// no use for.
///
/// Exclusion is driven solely by `ignore` (the `build-output` file kinds
/// list), matching fs-watch/snapshots. `.gitignore` is deliberately
/// NOT consulted: a path being absent from git doesn't mean the user
/// doesn't want to find it. The single source of truth for "don't
/// index this" is the `build-output` file kinds. A link to a folder is
/// left out, with what it leads to.
pub fn list_workspace_files(
    root_dir: &Path,
    statuses: &HashMap<String, FileStatus>,
    relative_path: &str,
    ignore: &dyn Fn(&str) -> bool,
) -> Result<Vec<WorkspaceIndexedFile>, WorkspaceError> {
    let dir = resolve_workspace_path(root_dir, relative_path)?;
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = normalize_relative_path(relative_path, &name);
        if ignore(&path) {
            continue;
        }
        let folder = Folder::of(&entry)?;
        if folder == Some(Folder::Own) {
            files.extend(list_workspace_files(root_dir, statuses, &path, ignore)?);
        } else if folder.is_none() {
            files.push(WorkspaceIndexedFile {
                path: path.clone(),
                status: statuses.get(&path).copied(),
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// An entry that is a folder: the tree's own, or a link to one. A walk
/// enters its own alone: a link may lead to a folder above it, or to a tree
/// that is another project's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Folder {
    Own,
    Linked,
}

impl Folder {
    /// What `entry` is; `None` for a file, a link to one, and a link that
    /// leads nowhere.
    fn of(entry: &std::fs::DirEntry) -> std::io::Result<Option<Self>> {
        let kind = entry.file_type()?;
        Ok(if kind.is_dir() {
            Some(Self::Own)
        } else if kind.is_symlink() && entry.path().is_dir() {
            Some(Self::Linked)
        } else {
            None
        })
    }
}

/// The files and folders in `relative_path` that `ignore` keeps (asked
/// with each workspace-relative path and whether it is a folder), and with
/// `recursive` everything below them; an ignored folder is pruned, never
/// entered. So one folder's listing is exactly the rows the whole walk has
/// with that parent: a folder that is ignored, lies under an ignored one,
/// or isn't there has none. A link to a folder is a folder the walk names
/// and doesn't enter: what it leads to is listed when asked for by path.
pub fn list_workspace_paths(
    root_dir: &Path,
    statuses: &HashMap<String, FileStatus>,
    relative_path: &str,
    recursive: bool,
    ignore: &dyn Fn(&str, bool) -> bool,
) -> Result<Vec<WorkspacePath>, WorkspaceError> {
    let mut above = String::new();
    for segment in relative_path.split('/').filter(|s| !s.is_empty()) {
        above = normalize_relative_path(&above, segment);
        if segment == ".git" || ignore(&above, true) {
            return Ok(Vec::new());
        }
    }
    let dir = resolve_workspace_path(root_dir, relative_path)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        // A folder that isn't there, or a file named as one, has no rows.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) && !relative_path.is_empty() =>
        {
            return Ok(Vec::new())
        }
        Err(e) => return Err(e.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = normalize_relative_path(relative_path, &name);
        let folder = Folder::of(&entry)?;
        let is_dir = folder.is_some();
        if ignore(&path, is_dir) {
            continue;
        }
        if folder == Some(Folder::Own) && recursive {
            paths.extend(list_workspace_paths(
                root_dir, statuses, &path, true, ignore,
            )?);
        }
        paths.push(WorkspacePath {
            status: if is_dir {
                None
            } else {
                statuses.get(&path).copied()
            },
            path,
            is_dir,
        });
    }
    paths.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(paths)
}

/// A line of a workspace file that matched a text search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct TextSearchHit {
    pub path: String,
    /// 1-based.
    pub line: u32,
    /// The line, cut at 400 bytes.
    pub snippet: String,
}

/// Every line of the workspace's files containing `query` (a fixed,
/// case-sensitive string, trimmed), at most `limit`, over the files
/// `ignore` keeps — the same walk as quick-open. Binary files (a NUL in
/// the first 8 KiB) are skipped.
pub fn search_workspace_text(
    root_dir: &Path,
    query: &str,
    limit: usize,
    ignore: &dyn Fn(&str) -> bool,
) -> Result<Vec<TextSearchHit>, WorkspaceError> {
    const SNIPPET_BYTES: usize = 400;
    let query = query.trim();
    let mut hits = Vec::new();
    if query.is_empty() || limit == 0 {
        return Ok(hits);
    }
    for file in list_workspace_files(root_dir, &HashMap::new(), "", ignore)? {
        let Ok(bytes) = std::fs::read(root_dir.join(&file.path)) else {
            continue;
        };
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            if !line.contains(query) {
                continue;
            }
            let snippet = if line.len() > SNIPPET_BYTES {
                let mut end = SNIPPET_BYTES;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}…", &line[..end])
            } else {
                line.to_string()
            };
            hits.push(TextSearchHit {
                path: file.path.clone(),
                line: i as u32 + 1,
                snippet,
            });
            if hits.len() >= limit {
                return Ok(hits);
            }
        }
    }
    Ok(hits)
}

pub fn read_workspace_file(
    root_dir: &Path,
    relative_path: &str,
) -> Result<WorkspaceFile, WorkspaceError> {
    let path = clean_relative_path(relative_path);
    let abs = resolve_workspace_path(root_dir, &path)?;
    let content = std::fs::read_to_string(abs)?;
    Ok(WorkspaceFile { path, content })
}

pub fn write_workspace_file(
    root_dir: &Path,
    relative_path: &str,
    content: &str,
) -> Result<WorkspaceFile, WorkspaceError> {
    let path = clean_relative_path(relative_path);
    let abs = resolve_target_path(root_dir, &path)?;
    std::fs::write(abs, content.as_bytes())?;
    Ok(WorkspaceFile {
        path,
        content: content.to_string(),
    })
}

pub fn create_workspace_file(
    root_dir: &Path,
    relative_path: &str,
    content: &str,
) -> Result<WorkspaceFile, WorkspaceError> {
    let path = clean_relative_path(relative_path);
    let abs = resolve_target_path(root_dir, &path)?;
    if abs.exists() {
        return Err(WorkspaceError::AlreadyExists);
    }
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&abs, content.as_bytes())?;
    Ok(WorkspaceFile {
        path,
        content: content.to_string(),
    })
}

pub fn create_workspace_directory(
    root_dir: &Path,
    relative_path: &str,
) -> Result<String, WorkspaceError> {
    let path = clean_relative_path(relative_path);
    let abs = resolve_target_path(root_dir, &path)?;
    if abs.exists() {
        return Err(WorkspaceError::AlreadyExists);
    }
    std::fs::create_dir_all(abs)?;
    Ok(path)
}

/// Whether two paths name one file or folder, spelled in another case on a
/// volume where case doesn't count.
fn same_entry(a: &Path, b: &Path) -> bool {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    if lower(a) != lower(b) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let id = |p: &Path| p.symlink_metadata().map(|m| (m.dev(), m.ino()));
        matches!((id(a), id(b)), (Ok(a), Ok(b)) if a == b)
    }
    #[cfg(not(unix))]
    {
        matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    }
}

pub fn rename_workspace_path(
    root_dir: &Path,
    from_path: &str,
    to_path: &str,
) -> Result<(String, String), WorkspaceError> {
    let from = clean_relative_path(from_path);
    let to = clean_relative_path(to_path);
    let from_abs = resolve_target_path(root_dir, &from)?;
    let to_abs = resolve_target_path(root_dir, &to)?;
    if !from_abs.exists() {
        return Err(WorkspaceError::NotFound);
    }
    if to_abs.exists() && !same_entry(&from_abs, &to_abs) {
        return Err(WorkspaceError::AlreadyExists);
    }
    if let Some(parent) = to_abs.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&from_abs, &to_abs)?;
    Ok((from, to))
}

pub fn delete_workspace_path(
    root_dir: &Path,
    relative_path: &str,
) -> Result<String, WorkspaceError> {
    let path = clean_relative_path(relative_path);
    let abs = resolve_target_path(root_dir, &path)?;
    if !abs.exists() {
        return Err(WorkspaceError::NotFound);
    }
    if abs.is_dir() {
        std::fs::remove_dir_all(abs)?;
    } else {
        std::fs::remove_file(abs)?;
    }
    Ok(path)
}

fn normalize_relative_path(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

fn clean_relative_path(relative_path: &str) -> String {
    relative_path.trim_start_matches('/').to_string()
}

/// Where the path leads through a symlink isn't checked: a link in a project
/// is there for the project to work with what it names.
///
/// [`resolve_workspace_path`] for something a change acts on: never the
/// workspace root itself (an empty, `.`, `/` or `./` path would otherwise
/// delete, move or overwrite the whole worktree).
fn resolve_target_path(root_dir: &Path, relative_path: &str) -> Result<PathBuf, WorkspaceError> {
    let names_root = Path::new(&clean_relative_path(relative_path))
        .components()
        .all(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::RootDir
            )
        });
    if names_root {
        return Err(WorkspaceError::WholeWorkspace);
    }
    resolve_workspace_path(root_dir, relative_path)
}

/// Resolve `root + relative` and reject anything that escapes the
/// root after canonicalization. The TS version did a string-prefix
/// check; we use the same approach since canonicalize fails on
/// non-existent paths (which is fine for read paths but breaks for
/// create paths).
fn resolve_workspace_path(root_dir: &Path, relative_path: &str) -> Result<PathBuf, WorkspaceError> {
    let clean = clean_relative_path(relative_path);
    let mut parts = Path::new(&clean).components();
    if parts
        .find(|c| !matches!(c, std::path::Component::CurDir))
        .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(WorkspaceError::GitDirectory);
    }
    // Absolutize the root (lexically — no fs access, unlike
    // `canonicalize`) so the separator-prefix containment check below
    // can't false-positive on a relative root like `.`, where
    // `normalize_path` yields `""` and every child then reads as
    // escaping the root. Production roots are already absolute (the
    // launcher canonicalizes `project_dir`); this is defense in depth.
    let root = std::path::absolute(root_dir).unwrap_or_else(|_| root_dir.to_path_buf());
    let abs = if clean.is_empty() {
        root.clone()
    } else {
        root.join(&clean)
    };
    // String-level check: the resolved path must equal root or live
    // under it (separator-aware). This catches `..` traversal without
    // requiring the path to exist.
    let abs_normalized = normalize_path(&abs);
    let root_normalized = normalize_path(&root);
    if abs_normalized != root_normalized
        && !abs_normalized.starts_with(&format!("{root_normalized}{}", std::path::MAIN_SEPARATOR))
    {
        return Err(WorkspaceError::PathEscape);
    }
    if Path::new(&clean)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(WorkspaceError::ParentComponent);
    }
    Ok(abs)
}

/// Normalize a path: collapse `.` / `..` segments without requiring
/// the path to exist. Replaces `std::fs::canonicalize` for write
/// paths that don't exist yet.
fn normalize_path(path: &Path) -> String {
    let mut components = Vec::new();
    for c in path.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                components.pop();
            }
            other => components.push(other),
        }
    }
    components
        .iter()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(std::path::MAIN_SEPARATOR_STR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// a path that is the workspace itself is never deleted,
    /// renamed or written.
    #[test]
    fn the_workspace_root_itself_is_never_a_target() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
        for root_path in ["", ".", "/", "./"] {
            assert!(
                matches!(
                    delete_workspace_path(dir.path(), root_path),
                    Err(WorkspaceError::WholeWorkspace)
                ),
                "{root_path:?}"
            );
            assert!(matches!(
                rename_workspace_path(dir.path(), root_path, "moved"),
                Err(WorkspaceError::WholeWorkspace)
            ));
        }
        assert!(dir.path().join("keep.txt").exists());
    }

    /// a write names its stream, and an unknown or missing one is
    /// refused rather than landing in the primary worktree.
    #[tokio::test]
    async fn writes_refuse_an_unknown_stream_instead_of_the_primary() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let files = &fx.svc.workspace_files;
        let primary = fx.svc.layout.project_dir.clone();
        for stream in [None, Some("str999"), Some("junk")] {
            let r = files.write(stream, "leak.txt".into(), "x".into()).await;
            assert!(
                matches!(r, Err(WorkspaceError::NoStream(_))),
                "{stream:?}: {r:?}"
            );
            let r = files.delete(stream, "keep".into()).await;
            assert!(matches!(r, Err(WorkspaceError::NoStream(_))), "{stream:?}");
        }
        assert!(!primary.join("leak.txt").exists());
    }

    /// a stream's file list and text search read its own workspace, every
    /// file of it but what a `build-output` kind names: what git ignores is in.
    #[tokio::test]
    async fn a_streams_files_are_its_own_but_the_generated() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let other = tempdir().unwrap();
        std::fs::write(other.path().join(".gitignore"), "local.txt\n").unwrap();
        std::fs::write(other.path().join("local.txt"), "needle\n").unwrap();
        std::fs::write(other.path().join("kept.txt"), "needle\n").unwrap();
        std::fs::create_dir(other.path().join("gen")).unwrap();
        std::fs::write(other.path().join("gen/out.txt"), "needle\n").unwrap();
        fx.svc.build_output.set(["gen/**".to_string()]);
        let path = other.path().display().to_string();
        fx.svc
            .db
            .transaction(move |c| {
                c.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                          worktree_path, created_at, updated_at)
                     VALUES (77, 'worktree', 'w', 'w', 'r', 'r', ?1,
                             '2026-09-30T00:00:00.000000Z', '2026-09-30T00:00:00.000000Z')",
                    [path.clone()],
                )
                .map(|_| ())
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
            })
            .await
            .unwrap();
        let files = fx
            .svc
            .workspace_files
            .list_files(Some("str77"))
            .await
            .unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"kept.txt"), "{paths:?}");
        assert!(paths.contains(&"local.txt"), "{paths:?}");
        assert!(!paths.contains(&"gen/out.txt"), "{paths:?}");
        let hits = fx
            .svc
            .workspace_files
            .search_text(Some("str77"), "needle".into(), 10)
            .await
            .unwrap();
        let hit_paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(hit_paths, vec!["kept.txt", "local.txt"]);
    }

    #[test]
    fn text_search_finds_fixed_strings_in_the_files_the_filter_keeps() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}\nlet x = foo(1);\n").unwrap();
        std::fs::write(root.join("b.txt"), "foo( twice foo(\n").unwrap();
        std::fs::write(root.join("bin.dat"), b"foo(\0\x01").unwrap();
        std::fs::create_dir(root.join("gen")).unwrap();
        std::fs::write(root.join("gen/out.rs"), "foo(\n").unwrap();
        let skip_gen = |p: &str| p.starts_with("gen");

        let hits = search_workspace_text(root, "foo(", 200, &skip_gen).unwrap();
        assert_eq!(
            hits,
            vec![
                TextSearchHit {
                    path: "b.txt".into(),
                    line: 1,
                    snippet: "foo( twice foo(".into()
                },
                TextSearchHit {
                    path: "src/a.rs".into(),
                    line: 2,
                    snippet: "let x = foo(1);".into()
                },
            ],
            "binary and filtered files are skipped; one hit per line"
        );
        assert_eq!(
            search_workspace_text(root, "foo(", 1, &skip_gen)
                .unwrap()
                .len(),
            1
        );
        assert!(search_workspace_text(root, "  ", 200, &skip_gen)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_long_line_is_cut_on_a_character_boundary() {
        let dir = tempdir().unwrap();
        let line = format!("needle {}", "é".repeat(400));
        std::fs::write(dir.path().join("long.txt"), &line).unwrap();
        let hits = search_workspace_text(dir.path(), "needle", 10, &|_| false).unwrap();
        assert!(hits[0].snippet.ends_with('…'));
        assert!(hits[0].snippet.len() <= 404);
    }

    #[test]
    fn write_then_read_round_trips() {
        let dir = tempdir().unwrap();
        write_workspace_file(dir.path(), "hello.txt", "world").unwrap();
        let f = read_workspace_file(dir.path(), "hello.txt").unwrap();
        assert_eq!(f.path, "hello.txt");
        assert_eq!(f.content, "world");
    }

    #[test]
    fn create_file_rejects_existing() {
        let dir = tempdir().unwrap();
        create_workspace_file(dir.path(), "a.txt", "").unwrap();
        let err = create_workspace_file(dir.path(), "a.txt", "").unwrap_err();
        assert!(matches!(err, WorkspaceError::AlreadyExists));
    }

    #[test]
    fn rename_moves_file() {
        let dir = tempdir().unwrap();
        write_workspace_file(dir.path(), "a.txt", "x").unwrap();
        rename_workspace_path(dir.path(), "a.txt", "b.txt").unwrap();
        assert!(read_workspace_file(dir.path(), "a.txt").is_err());
        assert_eq!(
            read_workspace_file(dir.path(), "b.txt").unwrap().content,
            "x"
        );
    }

    /// Where a name's case doesn't count (macOS, Windows), the new name finds
    /// the file itself: that is no other file in the way.
    #[test]
    fn rename_changes_only_a_names_case() {
        let dir = tempdir().unwrap();
        create_workspace_file(dir.path(), "docs/readme.md", "x").unwrap();
        rename_workspace_path(dir.path(), "docs/readme.md", "docs/README.md").unwrap();
        rename_workspace_path(dir.path(), "docs", "Docs").unwrap();
        let names = |path: &str| -> Vec<String> {
            std::fs::read_dir(dir.path().join(path))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names(""), ["Docs"]);
        assert_eq!(names("Docs"), ["README.md"]);
        // Another file in the way is still refused.
        write_workspace_file(dir.path(), "a.txt", "a").unwrap();
        assert!(matches!(
            rename_workspace_path(dir.path(), "a.txt", "Docs/README.md"),
            Err(WorkspaceError::AlreadyExists)
        ));
    }

    #[test]
    fn delete_removes_directory_recursively() {
        let dir = tempdir().unwrap();
        create_workspace_directory(dir.path(), "sub").unwrap();
        write_workspace_file(dir.path(), "sub/a.txt", "").unwrap();
        delete_workspace_path(dir.path(), "sub").unwrap();
        assert!(!dir.path().join("sub").exists());
    }

    /// A link in a project is there to be worked through, also one that
    /// leads out of it. Deleting the link leaves what it names.
    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_worked_in_and_deleting_the_link_leaves_it() {
        let (dir, outside) = (tempdir().unwrap(), tempdir().unwrap());
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path(), root.join("notes")).unwrap();
        write_workspace_file(root, "notes/a.md", "a").unwrap();
        write_workspace_file(root, "notes/b.md", "b").unwrap();
        let there = |name: &str| std::fs::read_to_string(outside.path().join(name)).ok();
        assert_eq!(there("a.md").as_deref(), Some("a"));
        assert_eq!(
            read_workspace_file(root, "notes/a.md").unwrap().content,
            "a"
        );
        delete_workspace_path(root, "notes/a.md").unwrap();
        assert_eq!(there("a.md"), None);
        delete_workspace_path(root, "notes").unwrap();
        assert!(root.join("notes").symlink_metadata().is_err());
        assert_eq!(there("b.md").as_deref(), Some("b"));
    }

    #[test]
    fn path_escape_is_rejected() {
        let dir = tempdir().unwrap();
        let err = read_workspace_file(dir.path(), "../escape.txt").unwrap_err();
        assert!(matches!(err, WorkspaceError::PathEscape));
    }

    #[test]
    fn relative_root_resolves_children_without_false_escape() {
        // Regression: a relative root like `.` made
        // `normalize_path` collapse to "", so every child
        // false-positived as escaping the root and killed the whole
        // listing. The guard now absolutizes the root so containment is
        // computed correctly — children resolve, real traversal still
        // rejects. (The launcher also canonicalizes `project_dir`, so a
        // relative root never reaches here in production; this is the
        // defense-in-depth half.)
        let resolved = resolve_workspace_path(Path::new("."), "app").unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("app"));

        let err = resolve_workspace_path(Path::new("."), "../escape.txt").unwrap_err();
        assert!(matches!(err, WorkspaceError::PathEscape));
    }

    /// `..` is refused wherever it stands (a symlink before it would walk
    /// out), and the repository's own `.git` is no workspace file; a nested
    /// `.git` further down is only a name.
    #[test]
    fn a_path_may_not_climb_or_enter_the_repositorys_git_directory() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        for bad in ["a/../b", "a/.."] {
            assert!(
                matches!(
                    resolve_workspace_path(root, bad),
                    Err(WorkspaceError::ParentComponent)
                ),
                "{bad}"
            );
        }
        for bad in ["..", "./../x"] {
            assert!(
                matches!(
                    resolve_workspace_path(root, bad),
                    Err(WorkspaceError::PathEscape)
                ),
                "{bad}"
            );
        }
        for bad in [
            ".git",
            ".git/config",
            "./.git/hooks/pre-commit",
            ".GIT/config",
            "/.git/x",
        ] {
            assert!(
                matches!(
                    resolve_workspace_path(root, bad),
                    Err(WorkspaceError::GitDirectory)
                ),
                "{bad}"
            );
        }
        for ok in ["sub/.git/config", ".gitignore", ".github/ci.yml", "a/b.txt"] {
            assert!(resolve_workspace_path(root, ok).is_ok(), "{ok}");
        }
        assert!(write_workspace_file(root, ".git/hooks/pre-commit", "x").is_err());
        assert!(read_workspace_file(root, "a/../b").is_err());
    }

    #[test]
    fn list_files_recurses() {
        let dir = tempdir().unwrap();
        create_workspace_directory(dir.path(), "sub").unwrap();
        write_workspace_file(dir.path(), "sub/deep.txt", "").unwrap();
        write_workspace_file(dir.path(), "top.txt", "").unwrap();
        let files = list_workspace_files(dir.path(), &HashMap::new(), "", &|_| false).unwrap();
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["sub/deep.txt", "top.txt"]);
    }

    /// A link to a folder is a folder to open, whose rows are its own when
    /// it is asked for; a walk of the whole tree names it and stays out of
    /// it, so a link to a folder above it ends. A link to a file is a file,
    /// and one that leads nowhere is too: there is nothing to open in it.
    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_a_folder_the_walk_does_not_enter() {
        use std::os::unix::fs::symlink;
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("far.txt"), "needle").unwrap();
        let dir = tempdir().unwrap();
        let root = dir.path();
        create_workspace_directory(root, "sub").unwrap();
        write_workspace_file(root, "sub/deep.txt", "").unwrap();
        symlink(outside.path(), root.join("linked")).unwrap();
        symlink(root, root.join("sub/up")).unwrap();
        symlink(root.join("sub/deep.txt"), root.join("file")).unwrap();
        symlink(root.join("nowhere"), root.join("broken")).unwrap();
        let list = |folder: &str, recursive: bool| {
            list_workspace_paths(root, &HashMap::new(), folder, recursive, &|_, _| false)
                .unwrap()
                .into_iter()
                .map(|p| (p.path, p.is_dir))
                .collect::<Vec<_>>()
        };
        let row = |path: &str, is_dir: bool| (path.to_string(), is_dir);
        assert_eq!(
            list("", true),
            [
                row("broken", false),
                row("file", false),
                row("linked", true),
                row("sub", true),
                row("sub/deep.txt", false),
                row("sub/up", true),
            ]
        );
        assert_eq!(list("linked", false), [row("linked/far.txt", false)]);
        assert!(list("sub/up", false).contains(&row("sub/up/sub", true)));
        // Quick open and the text search name files, and only the tree's own.
        let files = list_workspace_files(root, &HashMap::new(), "", &|_| false).unwrap();
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["broken", "file", "sub/deep.txt"]);
        assert!(search_workspace_text(root, "needle", 10, &|_| false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn list_files_prunes_ignored_directories_and_files() {
        let dir = tempdir().unwrap();
        create_workspace_directory(dir.path(), "node_modules/pkg").unwrap();
        write_workspace_file(dir.path(), "node_modules/pkg/index.js", "").unwrap();
        create_workspace_directory(dir.path(), "src").unwrap();
        write_workspace_file(dir.path(), "src/main.rs", "").unwrap();
        write_workspace_file(dir.path(), "junk.log", "").unwrap();
        let ignore = |path: &str| path.starts_with("node_modules") || path == "junk.log";
        let files = list_workspace_files(dir.path(), &HashMap::new(), "", &ignore).unwrap();
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["src/main.rs"]);
    }

    #[test]
    fn list_files_does_not_consult_gitignore() {
        // `.gitignore` is deliberately NOT honored — the `build_output:`
        // list (the `ignore` closure) is the single source of truth for
        // exclusions. A gitignored-but-not-build-output path stays visible.
        let dir = tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        write_workspace_file(dir.path(), ".gitignore", "dist/\nsecret.log\n").unwrap();
        create_workspace_directory(dir.path(), "dist").unwrap();
        write_workspace_file(dir.path(), "dist/bundle.js", "").unwrap();
        create_workspace_directory(dir.path(), "src").unwrap();
        write_workspace_file(dir.path(), "src/main.rs", "").unwrap();
        write_workspace_file(dir.path(), "secret.log", "").unwrap();
        let files = list_workspace_files(dir.path(), &HashMap::new(), "", &|_| false).unwrap();
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![".gitignore", "dist/bundle.js", "secret.log", "src/main.rs"]
        );
    }
}
