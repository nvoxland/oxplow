//! Each worktree stream's HEAD part (`.context/data-model.md` "A stream's
//! recorded tree"): the files as its HEAD commit has them, in `recorded_file`
//! under what the stream recorded itself. A worktree's log is sparse — it
//! holds only what changed in that worktree — so this is what makes its
//! recorded tree (`v_recorded_file`) whole. The primary stream's log holds every
//! file and has no HEAD part.
//!
//! The `tree.head` pump consumer moves a stream's HEAD part when its HEAD
//! moves (`vcs.head.moved`), when a stream is made (`oxplow.stream.create`'s
//! `command.executed`), on a take of a stream with none, and clears it when
//! the stream is archived; boot reconciles every stream before its sweeps. A move writes only the paths whose object
//! changed and logs `stream.head_tree_changed`, which what follows a
//! stream's current files reacts to (the symbol collector).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Weak};

use oxplow_domain::stores::StreamStore;
use oxplow_domain::{DomainError, StoredEvent, StreamId, StreamKind};

use crate::event_pump::AsyncEventConsumer;
use crate::Services;

pub const TREE_HEAD: &str = "tree.head";

/// A HEAD lock per stream ([`crate::Services::stream_head_locks`]).
#[derive(Clone, Default)]
pub struct HeadLocks(
    Arc<std::sync::Mutex<std::collections::HashMap<StreamId, Arc<tokio::sync::Mutex<()>>>>>,
);

impl HeadLocks {
    /// `stream`'s lock.
    pub fn of(&self, stream: StreamId) -> Arc<tokio::sync::Mutex<()>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(stream)
            .or_default()
            .clone()
    }
}

/// Register the consumer on `svc`'s pump (boot, before the symbol
/// collector). Boot reconciles every stream before its sweeps
/// (`boot::sweep_all`'s task), so a sweep compares with the current HEAD.
pub fn register(svc: &Arc<Services>) {
    svc.event_pump.register_async(Arc::new(TreeHead {
        services: Arc::downgrade(svc),
    }));
    // And each worktree take first: a merge moves files and HEAD together,
    // and a take before the `vcs.head.moved` reached this consumer would
    // record what HEAD brought as the worktree's own edits.
    svc.snapshot_captures
        .set_head_sync(Arc::new(SyncBeforeTake {
            services: Arc::downgrade(svc),
        }));
}

struct SyncBeforeTake {
    services: Weak<Services>,
}

#[async_trait::async_trait]
impl crate::snapshot_capture::HeadSync for SyncBeforeTake {
    async fn sync(&self, stream: StreamId, restate: bool) {
        let Some(svc) = self.services.upgrade() else {
            return;
        };
        // The take about to run records the moved paths itself.
        match move_head(&svc, stream, restate).await {
            Ok(Some(retake)) => {
                mark_dirty(&svc, stream, retake);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, %stream, "syncing a stream's HEAD tree before a take failed")
            }
        }
    }
}

struct TreeHead {
    services: Weak<Services>,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for TreeHead {
    fn name(&self) -> &'static str {
        TREE_HEAD
    }

    fn handles(&self, event_type: &str) -> bool {
        matches!(
            event_type,
            "vcs.head.moved" | "snapshot.taken" | "stream.archived" | "command.executed"
        )
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let Some(svc) = self.services.upgrade() else {
            return Err(DomainError::Busy("services are shutting down".into()));
        };
        // A stream made while oxplow runs records nothing until it changes
        // a file, and its HEAD doesn't move: reconcile on its creation (the
        // others are current, so each costs a HEAD read).
        if event.envelope.event_type == "command.executed" {
            let payload = &event.envelope.payload;
            if payload["command"].as_str() == Some(crate::commands::stream::CREATE)
                && payload["outcome"].as_str() == Some("ok")
            {
                reconcile_all(&svc).await?;
            }
            return Ok(());
        }
        let Some(stream) = event.envelope.payload["stream"]
            .as_str()
            .and_then(|s| s.parse::<StreamId>().ok())
        else {
            return Ok(());
        };
        // A take only matters to a stream with no HEAD part yet.
        if event.envelope.event_type == "snapshot.taken"
            && svc.snapshot_store.head_commit(stream).await?.is_some()
        {
            return Ok(());
        }
        reconcile(&svc, stream).await.map(|_| ())
    }
}

/// Reconcile every stream's HEAD part; returns how many moved.
pub async fn reconcile_all(svc: &Services) -> Result<usize, DomainError> {
    let mut changed = 0;
    // One stream that can't be read (a broken worktree) leaves the others
    // to be reconciled.
    for stream in svc.stream_store.list().await? {
        match reconcile(svc, stream.id).await {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, stream = %stream.id, "reconciling a stream's HEAD tree failed")
            }
        }
    }
    Ok(changed)
}

/// Bring `stream`'s HEAD part to its HEAD: nothing when it is there
/// already; else write the paths whose object changed. The primary stream,
/// an archived one, or a worktree with no commit has none (cleared). The
/// store logs `stream.head_tree_changed` when a path moved. Returns whether
/// the commit moved.
pub async fn reconcile(svc: &Services, stream: StreamId) -> Result<bool, DomainError> {
    let Some(retake) = move_head(svc, stream, false).await? else {
        return Ok(false);
    };
    // A HEAD can move without the files changing (`git reset --soft`), and
    // a take before the move compared with the old HEAD: take the paths
    // that moved again, so each records whatever on disk differs from the
    // new HEAD (most record nothing).
    if mark_dirty(svc, stream, retake) {
        if let Some(capture) = svc.snapshot_captures.get(&stream) {
            if let Err(error) = capture
                .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::HeadMoved)
                .await
            {
                tracing::warn!(%error, %stream, "taking a stream's moved HEAD paths failed");
            }
        }
    }
    Ok(true)
}

/// Mark `paths` dirty on `stream`'s capture, for the next take to look at;
/// whether there were any to mark.
fn mark_dirty(svc: &Services, stream: StreamId, paths: Vec<String>) -> bool {
    let Some(capture) = svc.snapshot_captures.get(&stream) else {
        return false;
    };
    let any = !paths.is_empty();
    for path in paths {
        // Whatever a sweep staged for it compared with the HEAD before.
        capture.mark_head_moved(capture.project_dir().join(path));
    }
    any
}

/// Move `stream`'s HEAD part to its HEAD (see [`reconcile`]), taking
/// nothing: `None` when it didn't move; else the paths a take should look
/// at again (none for a first HEAD part, which had no earlier one to
/// compare with: the sweep covers what changed while oxplow was down).
///
/// `restate` reads the HEAD part again though HEAD is where it was: what the
/// filter keeps may have changed (every change of it rescans, and a sweep
/// restates first).
async fn move_head(
    svc: &Services,
    stream: StreamId,
    restate: bool,
) -> Result<Option<Vec<String>>, DomainError> {
    let lock = svc.stream_head_locks.of(stream);
    let _one_at_a_time = lock.lock().await;
    let store = &svc.snapshot_store;
    let Some(row) = svc.stream_store.get(&stream).await.ok().flatten() else {
        return Ok(None);
    };
    let current = store.head_commit(stream).await?;
    let clear = |current: &Option<String>| current.is_some();
    if row.archived_at.is_some() || row.kind != StreamKind::Worktree {
        if clear(&current) {
            store.clear_head_tree(stream).await?;
        }
        return Ok(None);
    }
    let ws = crate::change_analysis::stream_root(&svc.worktrees, stream.value()).await;
    // A HEAD that can't be read now (a lock, a rebase in progress) leaves
    // the HEAD part as it is: clearing it would log every file as gone. Only
    // a HEAD with no commit (a fresh repository) has no files.
    let head = match svc.vcs.head(&ws).await {
        Ok(head) => head,
        Err(e) => {
            tracing::warn!(%stream, "HEAD unreadable; its files stay as they were: {e}");
            return Ok(None);
        }
    };
    let Some(commit) = head.revision else {
        if clear(&current) {
            store.clear_head_tree(stream).await?;
        }
        return Ok(None);
    };
    if current.as_deref() == Some(commit.as_str()) && !restate {
        return Ok(None);
    }
    let moved_from = current;
    let before = store
        .head_tree(stream)
        .await?
        .map(|(_, files)| files)
        .unwrap_or_default();
    let head = head_files(svc, &ws, &commit).await?;
    // A path that is a symlink in the worktree is no file of the stream's
    // (a sweep never records one). Checked for what moved only.
    let moved: Vec<_> = changes(&before, &head)
        .into_iter()
        .map(|(path, oid)| {
            let symlink = ws
                .join(&path)
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink());
            (path, oid.filter(|_| !symlink))
        })
        .filter(|(path, oid)| oid.is_some() || before.contains_key(path))
        .collect();
    // A file the new HEAD doesn't have but that is still on disk (`git rm
    // --cached`, a reset to a commit without it) keeps its row, as git last
    // gave it, until the take below says what it is: the recorded tree trails
    // the disk, but never drops a file that is there.
    // A path the filter now leaves out (marked build output) goes, on disk or not.
    let filter = svc.trees.filter(&ws);
    let tracked = |path: &str| !filter.ignore(Path::new(path), false);
    let (moved, kept): (Vec<_>, Vec<_>) = moved.into_iter().partition(|(path, oid)| {
        oid.is_some()
            || !tracked(path)
            || !ws
                .join(path)
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_file())
    });
    let kept: Vec<String> = kept.into_iter().map(|(path, _)| path).collect();
    let hashes = store
        .git_content_hashes(moved.iter().filter_map(|(_, o)| o.clone()).collect())
        .await?;
    let moved: Vec<oxplow_db::analytics_stores::HeadChange> = moved
        .into_iter()
        .map(|(path, oid)| {
            let object = oid.map(|oid| {
                let hash = hashes.get(&oid).cloned();
                (oid, hash)
            });
            (path, object)
        })
        .collect();
    // What a take looks at again: never a path the filter leaves out.
    let paths: Vec<String> = moved
        .iter()
        .map(|(p, _)| p.clone())
        .chain(kept)
        .filter(|p| tracked(p))
        .collect();
    // A moved path whose file on disk is already the new HEAD's (what a
    // merge, pull or checkout brought) is HEAD's, though this worktree has a
    // row for it: that row stops counting, so no take records it as an edit.
    // A pull moves thousands of files: each is read and hashed off the
    // async workers.
    let wanted: Vec<(String, String)> = moved
        .iter()
        .filter_map(|(path, object)| Some((path.clone(), object.as_ref()?.1.clone()?)))
        .collect();
    let root = ws.clone();
    let yielded: Vec<String> = tokio::task::spawn_blocking(move || {
        wanted
            .into_iter()
            .filter(|(path, hash)| {
                std::fs::read(root.join(path))
                    .is_ok_and(|bytes| &crate::blob_store::BlobStore::hash(&bytes) == hash)
            })
            .map(|(path, _)| path)
            .collect()
    })
    .await
    .map_err(|e| DomainError::Storage(format!("comparing moved files with HEAD: {e}")))?;
    store.set_head_tree(stream, commit, moved, yielded).await?;
    Ok(Some(if moved_from.is_some() {
        paths
    } else {
        Vec::new()
    }))
}

/// `commit`'s files as the stream's snapshots see them: what the project's
/// filter keeps: the files it watches, what the project marks build output left
/// out (the snapshot part's rule, so the two parts agree).
async fn head_files(
    svc: &Services,
    ws: &Path,
    commit: &str,
) -> Result<BTreeMap<String, String>, DomainError> {
    let filter = svc.trees.filter(ws);
    Ok(svc
        .vcs
        .files_at(ws, commit)
        .await
        .map_err(|e| DomainError::Storage(format!("the files of {commit}: {e}")))?
        .into_iter()
        .filter(|(p, _)| !filter.ignore(Path::new(p), false))
        .map(|(p, id)| (p, id.0))
        .collect())
}

/// What moves `before` to `head`: a path `head` has with another object or
/// newly (`Some(object)`), or no longer has (`None`).
fn changes(
    before: &HashMap<String, String>,
    head: &BTreeMap<String, String>,
) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = head
        .iter()
        .filter(|(p, o)| before.get(*p) != Some(o))
        .map(|(p, o)| (p.clone(), Some(o.clone())))
        .collect();
    out.extend(
        before
            .keys()
            .filter(|p| !head.contains_key(*p))
            .map(|p| (p.clone(), None)),
    );
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A move is what HEAD has otherwise or newly, and what it hasn't.
    #[test]
    fn a_move_is_what_head_has_otherwise_or_not() {
        let before: HashMap<String, String> = [("a", "1"), ("b", "2"), ("c", "3")]
            .iter()
            .map(|(p, o)| (p.to_string(), o.to_string()))
            .collect();
        let head: BTreeMap<String, String> = [("a", "1"), ("b", "9"), ("d", "4")]
            .iter()
            .map(|(p, o)| (p.to_string(), o.to_string()))
            .collect();
        assert_eq!(
            changes(&before, &head),
            vec![
                ("b".to_string(), Some("9".to_string())),
                ("c".to_string(), None),
                ("d".to_string(), Some("4".to_string())),
            ]
        );
    }

    /// The tree rows of `stream`: `(path, origin, content hash)`.
    async fn tree(svc: &Services, stream: i64) -> Vec<(String, String, Option<String>)> {
        svc.db
            .read(move |tx| {
                let mut st = tx
                    .prepare(
                        "SELECT path, origin, content_hash FROM v_recorded_file
                          WHERE stream_id = ?1 ORDER BY path",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([stream], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap()
    }

    /// A worktree stream's tree is whole from its HEAD with no snapshot row,
    /// and follows HEAD as it moves, writing only what moved; a HEAD that is
    /// current changes nothing. Moved step by step, it equals the HEAD part
    /// built from nothing at the last commit. The primary stream has none.
    #[tokio::test]
    async fn a_worktree_streams_tree_follows_its_head() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        std::fs::write(dir.path().join("a.py"), "def a(): pass\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "def b(): pass\n").unwrap();
        let svc = Services::in_memory(dir.path()).await.unwrap();
        crate::test_fixtures::commit_all(dir.path(), "files");
        let primary = svc.streams.ensure_primary().await.unwrap().id;
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let other = StreamId::new(2);
        assert!(!reconcile(&svc, primary).await.unwrap(), "no HEAD part");
        assert!(svc
            .snapshot_store
            .head_tree(primary)
            .await
            .unwrap()
            .is_none());
        assert!(reconcile(&svc, other).await.unwrap());
        assert!(!reconcile(&svc, other).await.unwrap(), "already at HEAD");
        let first = tree(&svc, 2).await;
        assert_eq!(
            first
                .iter()
                .filter(|(p, _, _)| p.ends_with(".py"))
                .map(|(p, o, h)| (p.as_str(), o.as_str(), h.is_some()))
                .collect::<Vec<_>>(),
            vec![("a.py", "head", true), ("b.py", "head", true)]
        );
        // A commit that changes one file and adds one: two moved.
        std::fs::write(dir.path().join("b.py"), "def b2(): pass\n").unwrap();
        std::fs::write(dir.path().join("c.py"), "def c(): pass\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "edit");
        assert!(reconcile(&svc, other).await.unwrap());
        let changed: i64 = svc
            .db
            .read(|tx| {
                tx.query_row(
                    "SELECT json_extract(payload, '$.changed') FROM event_log
                      WHERE type = 'stream.head_tree_changed' ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(changed, 2);
        // A commit that removes a file.
        std::fs::remove_file(dir.path().join("a.py")).unwrap();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let mut idx = repo.index().unwrap();
        idx.remove_path(Path::new("a.py")).unwrap();
        idx.write().unwrap();
        crate::test_fixtures::commit_index(dir.path(), "remove");
        assert!(reconcile(&svc, other).await.unwrap());
        let moved = tree(&svc, 2).await;
        assert_eq!(
            moved
                .iter()
                .map(|(p, _, _)| p.as_str())
                .filter(|p| p.ends_with(".py"))
                .collect::<Vec<_>>(),
            vec!["b.py", "c.py"]
        );
        // Built from nothing at the same commit: the same tree.
        svc.snapshot_store.clear_head_tree(other).await.unwrap();
        assert!(tree(&svc, 2).await.is_empty());
        assert!(reconcile(&svc, other).await.unwrap());
        assert_eq!(tree(&svc, 2).await, moved);
    }

    /// A worktree stream made while oxplow runs gets its HEAD part when the
    /// command that made it has run, before it records anything.
    #[tokio::test]
    async fn a_new_worktree_stream_gets_its_head_part_at_once() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        svc.streams.ensure_primary().await.unwrap();
        register(&svc);
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        use oxplow_domain::events::schema::{
            ActorKind, CommandExecuted, CommandExecutedV6, CommandOutcome,
        };
        svc.event_log_store
            .append(oxplow_domain::Envelope::typed::<CommandExecuted>(
                "system:test",
                &CommandExecutedV6 {
                    command: crate::commands::stream::CREATE.into(),
                    actor_kind: ActorKind::Human,
                    actor_id: None,
                    outcome: CommandOutcome::Ok,
                    command_run_id: 1,
                    undoable: false,
                },
            ))
            .await
            .unwrap();
        svc.event_pump.run_once().await.unwrap();
        assert!(svc
            .snapshot_store
            .head_commit(StreamId::new(2))
            .await
            .unwrap()
            .is_some());
    }

    /// A tracked symlink is not one of the stream's files (a sweep never
    /// records one), so its HEAD part leaves it out: deleting nothing,
    /// capture would otherwise tombstone it.
    #[tokio::test]
    async fn a_tracked_symlink_is_not_in_the_head_part() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        std::fs::write(dir.path().join("a.py"), "def a(): pass\n").unwrap();
        std::os::unix::fs::symlink("a.py", dir.path().join("link.py")).unwrap();
        let svc = Services::in_memory(dir.path()).await.unwrap();
        crate::test_fixtures::commit_all(dir.path(), "files");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        assert!(reconcile(&svc, StreamId::new(2)).await.unwrap());
        let paths: Vec<String> = tree(&svc, 2).await.into_iter().map(|(p, _, _)| p).collect();
        assert!(paths.contains(&"a.py".to_string()), "{paths:?}");
        assert!(!paths.contains(&"link.py".to_string()), "{paths:?}");
    }

    /// A HEAD that moves without the files changing (`git reset --soft`)
    /// leaves the worktree's bytes as they were: the paths that moved are
    /// taken again, so the tree has what is on disk, not the new HEAD's.
    #[tokio::test]
    async fn a_head_move_that_keeps_the_files_records_them() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("a.py"), "v1\n").unwrap();
        let c1 = crate::test_fixtures::commit_all(dir.path(), "v1");
        std::fs::write(dir.path().join("a.py"), "v2\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "v2");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        svc.snapshot_captures.register(&stream).unwrap();
        assert!(reconcile(&svc, stream.id).await.unwrap());
        let repo = git2::Repository::open(dir.path()).unwrap();
        let first = repo.revparse_single(&c1).unwrap();
        repo.reset(&first, git2::ResetType::Soft, None).unwrap();
        assert!(reconcile(&svc, stream.id).await.unwrap());
        let a = tree(&svc, 2)
            .await
            .into_iter()
            .find(|(p, _, _)| p == "a.py")
            .unwrap();
        assert_eq!(
            (a.1.as_str(), a.2),
            (
                "snapshot",
                Some(crate::blob_store::BlobStore::hash(b"v2\n"))
            )
        );
    }

    /// A file the new HEAD doesn't have but that is still on disk (`git rm
    /// --cached`, a reset to a commit without it) stays in the recorded tree
    /// until a take says what it is: never out and back in. One gone from
    /// both goes.
    #[tokio::test]
    async fn a_file_head_dropped_but_still_on_disk_stays_in_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        for name in ["a.py", "kept.py", "gone.py"] {
            std::fs::write(dir.path().join(name), format!("{name}\n")).unwrap();
        }
        crate::test_fixtures::commit_all(dir.path(), "three");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        svc.snapshot_captures.register(&stream).unwrap();
        assert!(reconcile(&svc, stream.id).await.unwrap());
        // A commit without `kept.py` (still on disk) and `gone.py` (deleted).
        std::fs::remove_file(dir.path().join("gone.py")).unwrap();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let mut index = repo.index().unwrap();
        index.remove_path(std::path::Path::new("kept.py")).unwrap();
        index.remove_path(std::path::Path::new("gone.py")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let sig = git2::Signature::now("t", "t@t").unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            "untrack",
            &repo.find_tree(tree_id).unwrap(),
            &[&parent],
        )
        .unwrap();
        assert!(reconcile(&svc, stream.id).await.unwrap());
        let paths: Vec<String> = tree(&svc, 2).await.into_iter().map(|(p, _, _)| p).collect();
        assert!(paths.contains(&"kept.py".to_string()), "{paths:?}");
        assert!(!paths.contains(&"gone.py".to_string()), "{paths:?}");
        assert!(paths.contains(&"a.py".to_string()), "{paths:?}");
    }

    /// A worktree's diff between snapshots reads its first edit of a file
    /// from HEAD as modified (counted against HEAD's version) and its delete
    /// of one as deleted, though its log had no row of either before. Its
    /// tree at a snapshot has the HEAD files it never touched, so a diff from
    /// a snapshot to the working tree doesn't call them added.
    #[tokio::test]
    async fn a_worktrees_first_edit_and_delete_of_head_files_show_in_diffs() {
        use crate::trees::DiffEntry;
        use oxplow_domain::snapshot::SnapshotTrigger;
        use oxplow_domain::vcs::FileStatus;
        use oxplow_domain::vcs::Revision;
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("a.py"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "b\n").unwrap();
        std::fs::write(dir.path().join("c.py"), "c\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "three files");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        let capture = svc.snapshot_captures.register(&stream).unwrap();
        assert!(reconcile(&svc, stream.id).await.unwrap());
        let take = |_changed: &'static str| {
            let capture = capture.clone();
            async move {
                capture.enqueue_startup_diff().await.unwrap();
                capture
                    .request_snapshot(SnapshotTrigger::Manual)
                    .await
                    .unwrap()
                    .unwrap()
            }
        };
        std::fs::write(dir.path().join("notes.txt"), "n\n").unwrap();
        let s1 = take("notes.txt").await;
        std::fs::write(dir.path().join("a.py"), "one\nTWO\n").unwrap();
        let s2 = take("a.py").await;
        std::fs::remove_file(dir.path().join("b.py")).unwrap();
        let s3 = take("b.py").await;
        let diff = |a: i64, b: i64| {
            let svc = svc.clone();
            let ws = dir.path().to_path_buf();
            async move {
                svc.trees
                    .diff(&ws, Some(&Revision::Snapshot(a)), &Revision::Snapshot(b))
                    .await
                    .unwrap()
            }
        };
        let entry = |path: &str, status: FileStatus, additions: u32, deletions: u32| DiffEntry {
            path: path.into(),
            status,
            additions,
            deletions,
        };
        assert_eq!(
            diff(s1, s2).await,
            [entry("a.py", FileStatus::Modified, 1, 1)]
        );
        assert_eq!(
            diff(s2, s3).await,
            [entry("b.py", FileStatus::Deleted, 0, 1)]
        );
        let ws = dir.path().to_path_buf();
        let mut at_s1 = svc
            .trees
            .files_at(&ws, &Revision::Snapshot(s1))
            .await
            .unwrap();
        at_s1.retain(|p| !p.starts_with(".oxplow"));
        assert_eq!(at_s1, ["a.py", "b.py", "c.py", "notes.txt"]);
        assert_eq!(
            svc.trees
                .diff(&ws, Some(&Revision::Snapshot(s1)), &Revision::Working)
                .await
                .unwrap(),
            [
                entry("a.py", FileStatus::Modified, 1, 1),
                entry("b.py", FileStatus::Deleted, 0, 1)
            ]
        );
    }

    /// A merge (or a pull, a rebase) rewrites a worktree's files and moves
    /// its HEAD: a take that runs before the HEAD move is reconciled first
    /// syncs the HEAD part, so the files the merge brought are HEAD's, not
    /// the worktree's own edits; what differs from the new HEAD still is.
    #[tokio::test]
    async fn a_take_after_a_merge_records_only_what_differs_from_the_new_head() {
        use oxplow_domain::snapshot::SnapshotTrigger;
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("a.py"), "a1\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "b1\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "one");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        let capture = svc.snapshot_captures.register(&stream).unwrap();
        register(&svc);
        assert!(reconcile(&svc, stream.id).await.unwrap());
        // What a merge does: the files and the commit move together.
        std::fs::write(dir.path().join("a.py"), "a2\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "merged");
        // And the worktree's own edit beside it.
        std::fs::write(dir.path().join("b.py"), "b-mine\n").unwrap();
        // As the watch hears it.
        for path in ["a.py", "b.py"] {
            capture.mark_dirty(
                dir.path().join(path),
                oxplow_fs_watch::WatchEventKind::Other,
            );
        }
        capture
            .request_snapshot(SnapshotTrigger::Manual)
            .await
            .unwrap();
        let recorded: Vec<String> = svc
            .db
            .read(|c| {
                let mut st = c
                    .prepare(
                        "SELECT DISTINCT path FROM file_snapshot WHERE stream_id = 2 ORDER BY path",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert!(
            !recorded.contains(&"a.py".to_string()),
            "the merge's: {recorded:?}"
        );
        assert!(
            recorded.contains(&"b.py".to_string()),
            "the worktree's: {recorded:?}"
        );
    }

    /// A merge brings a file the worktree had edited (it has a row): the take
    /// after it records nothing for that file, whose disk is the new HEAD's,
    /// and the tree reads HEAD's file; the log keeps the earlier edit.
    #[tokio::test]
    async fn a_merge_over_a_file_the_worktree_edited_is_not_its_edit() {
        use oxplow_domain::snapshot::SnapshotTrigger;
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        std::fs::write(dir.path().join("a.py"), "a1\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "one");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        let capture = svc.snapshot_captures.register(&stream).unwrap();
        register(&svc);
        assert!(reconcile(&svc, stream.id).await.unwrap());
        let take = || {
            let capture = capture.clone();
            let path = dir.path().join("a.py");
            async move {
                capture.mark_dirty(path, oxplow_fs_watch::WatchEventKind::Other);
                capture
                    .request_snapshot(SnapshotTrigger::Manual)
                    .await
                    .unwrap();
            }
        };
        let rows = |svc: Arc<Services>| async move {
            svc.db
                .read(|c| {
                    c.query_row(
                        "SELECT count(*) FROM file_snapshot WHERE stream_id = 2 AND path = 'a.py'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
        };
        // The worktree's own edit: a row.
        std::fs::write(dir.path().join("a.py"), "mine\n").unwrap();
        take().await;
        assert_eq!(rows(svc.clone()).await, 1);
        // The merge: the file and HEAD move together.
        std::fs::write(dir.path().join("a.py"), "merged\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "merged");
        take().await;
        assert_eq!(
            rows(svc.clone()).await,
            1,
            "the merge is not the worktree's edit"
        );
        let snapshot_part = svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT file_snapshot_id IS NOT NULL FROM recorded_file WHERE stream_id = 2 AND path = 'a.py'",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert!(!snapshot_part, "the tree reads HEAD's file");
    }

    /// A worktree's HEAD part follows what is build output: a HEAD file that
    /// becomes build output leaves it (not as a delete the worktree made), and
    /// one unmarked joins it, without waiting for HEAD to move.
    #[tokio::test]
    async fn a_worktrees_head_part_follows_the_build_output_rules() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = Services::in_memory(dir.path()).await.unwrap();
        std::fs::create_dir_all(dir.path().join("gen")).unwrap();
        std::fs::write(dir.path().join("gen/a.py"), "a\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "b\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "one");
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let stream = svc
            .stream_store
            .get(&StreamId::new(2))
            .await
            .unwrap()
            .unwrap();
        let capture = svc.snapshot_captures.register(&stream).unwrap();
        register(&svc);
        assert!(reconcile(&svc, stream.id).await.unwrap());
        // The rescan a refilter starts, run here to its end.
        let rescan = || {
            let capture = capture.clone();
            async move {
                capture.enqueue_startup_diff().await.unwrap();
                capture
                    .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Manual)
                    .await
                    .unwrap();
            }
        };
        let tree = |svc: Arc<Services>| async move {
            svc.db
                .read(|c| {
                    let mut st = c
                        .prepare(
                            "SELECT path || ':' || coalesce(storage, '') FROM v_recorded_file
                              WHERE stream_id = 2 AND path NOT LIKE '.oxplow/%' ORDER BY path",
                        )
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = st
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
        };
        let logged = |svc: Arc<Services>| async move {
            svc.db
                .read(|c| {
                    c.query_row(
                        "SELECT count(*) FROM file_snapshot WHERE stream_id = 2",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
        };
        assert_eq!(tree(svc.clone()).await, ["b.py:git", "gen/a.py:git"]);

        svc.build_output.set(["gen/**".to_string()]);
        rescan().await;
        assert_eq!(tree(svc.clone()).await, ["b.py:git"], "marked: out");
        assert_eq!(
            logged(svc.clone()).await,
            0,
            "not a delete the worktree made"
        );

        svc.build_output.set(Vec::<String>::new());
        rescan().await;
        assert_eq!(
            tree(svc.clone()).await,
            ["b.py:git", "gen/a.py:git"],
            "unmarked: back"
        );
        assert_eq!(logged(svc.clone()).await, 0);
    }

    /// An archived stream's HEAD part is cleared.
    #[tokio::test]
    async fn an_archived_streams_head_part_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        std::fs::write(dir.path().join("a.py"), "def a(): pass\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "files");
        let svc = Services::in_memory(dir.path()).await.unwrap();
        svc.streams.ensure_primary().await.unwrap();
        crate::test_fixtures::add_worktree_stream(&svc, 2, dir.path()).await;
        let other = StreamId::new(2);
        assert!(reconcile(&svc, other).await.unwrap());
        svc.db
            .transaction(|tx| {
                tx.execute(
                    "UPDATE streams SET archived_at = '2026-01-02T00:00:00Z' WHERE id = 2",
                    [],
                )
                .map(|_| ())
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert!(!reconcile(&svc, other).await.unwrap());
        assert!(svc.snapshot_store.head_tree(other).await.unwrap().is_none());
        assert!(tree(&svc, 2).await.is_empty());
    }
}
