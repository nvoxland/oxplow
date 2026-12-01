//! Each stream's base (`.context/data-model.md` "A stream's base"): the tree
//! of its HEAD commit, stored as a small difference from the shared
//! reference tree nearest it (`SqliteTreeBaseStore`). A stream's current
//! tree (`v_tree_file`) is its own snapshot rows over its base, so a
//! worktree's takes record only what changed in it and its tree is still
//! whole. The `tree.base` pump consumer sets a stream's base when its HEAD
//! moves (`vcs.head.moved`) and on its first take when it has none (a
//! stream made while oxplow runs); boot reconciles every live stream. A
//! base that changed logs `stream.base_changed`, which what follows a
//! stream's current files reacts to (the symbol collector).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Weak};

use oxplow_domain::events::schema::{StreamBaseChanged, StreamBaseChangedV1};
use oxplow_domain::stores::StreamStore;
use oxplow_domain::{DomainError, Envelope, StoredEvent, StreamId};

use crate::event_pump::AsyncEventConsumer;
use crate::Services;

pub const TREE_BASE: &str = "tree.base";

/// A HEAD this many paths or fewer from a reference is a difference from
/// it; a farther one becomes a reference of its own. A quarter of the
/// tree, and never fewer than this floor (a small repository).
const NEAR_FLOOR: usize = 64;

/// Register the consumer on `svc`'s pump (boot, before the symbol
/// collector), and reconcile every live stream once in the background.
pub fn register(svc: &Arc<Services>) {
    svc.event_pump.register_async(Arc::new(TreeBase {
        services: Arc::downgrade(svc),
    }));
    let svc = svc.clone();
    tokio::spawn(async move {
        match reconcile_all(&svc).await {
            Ok(n) => tracing::info!(changed = n, "stream bases reconciled"),
            Err(error) => tracing::warn!(%error, "reconciling stream bases failed"),
        }
    });
}

struct TreeBase {
    services: Weak<Services>,
}

#[async_trait::async_trait]
impl AsyncEventConsumer for TreeBase {
    fn name(&self) -> &'static str {
        TREE_BASE
    }

    fn handles(&self, event_type: &str) -> bool {
        matches!(event_type, "vcs.head.moved" | "snapshot.taken")
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let Some(svc) = self.services.upgrade() else {
            return Err(DomainError::Busy("services are shutting down".into()));
        };
        let Some(stream) = event.envelope.payload["stream"]
            .as_str()
            .and_then(|s| s.parse::<StreamId>().ok())
        else {
            return Ok(());
        };
        // A take only matters to a stream with no base yet.
        if event.envelope.event_type == "snapshot.taken"
            && svc.tree_base_store.base(stream).await?.is_some()
        {
            return Ok(());
        }
        reconcile(&svc, stream).await.map(|_| ())
    }
}

/// Reconcile every live stream's base; returns how many changed.
pub async fn reconcile_all(svc: &Services) -> Result<usize, DomainError> {
    let mut changed = 0;
    for stream in svc.stream_store.list().await? {
        if reconcile(svc, stream.id).await? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Bring `stream`'s base to its HEAD: nothing when it is there already;
/// else the difference from the nearest reference, or a new reference when
/// none is near. An archived stream, or a worktree with no commit, has no
/// base. Logs `stream.base_changed` when it moved. Returns whether it did.
pub async fn reconcile(svc: &Services, stream: StreamId) -> Result<bool, DomainError> {
    let Some(row) = svc.stream_store.get(&stream).await.ok().flatten() else {
        return Ok(false);
    };
    let store = &svc.tree_base_store;
    if row.archived_at.is_some() {
        store.clear_base(stream).await?;
        return Ok(false);
    }
    let ws = crate::change_analysis::stream_root(&svc.worktrees, stream.value()).await;
    let Some(commit) = svc.vcs.head(&ws).await.ok().and_then(|h| h.revision) else {
        store.clear_base(stream).await?;
        return Ok(false);
    };
    if store.base(stream).await?.map(|(c, _)| c).as_deref() == Some(commit.as_str()) {
        return Ok(false);
    }
    let head = head_files(svc, &ws, &commit).await?;
    let mut nearest: Option<(i64, String, HashMap<String, Option<String>>)> = None;
    for (tree, reference) in store.references().await? {
        let files = store.reference_files(tree).await?;
        let difference = difference(&files, &head);
        if nearest
            .as_ref()
            .is_none_or(|(_, _, d)| difference.len() < d.len())
        {
            nearest = Some((tree, reference, difference));
        }
    }
    let near = |d: &HashMap<String, Option<String>>| d.len() <= NEAR_FLOOR.max(head.len() / 4);
    let (tree, reference, difference) = match nearest {
        Some(n) if near(&n.2) => n,
        _ => {
            let files = head.iter().map(|(p, o)| (p.clone(), o.clone())).collect();
            let tree = store.add_reference(commit.clone(), files).await?;
            (tree, commit.clone(), HashMap::new())
        }
    };
    let count = difference.len() as u32;
    store
        .set_base(stream, commit.clone(), tree, difference)
        .await?;
    svc.event_log_store
        .append(Envelope::typed::<StreamBaseChanged>(
            "system:tree-base",
            &StreamBaseChangedV1 {
                stream: stream.to_string(),
                commit,
                reference,
                difference: count,
            },
        ))
        .await?;
    Ok(true)
}

/// `commit`'s files as the stream's snapshots see them: what the project's
/// filter keeps (generated folders and ignored files left out).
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
        .filter(|(p, _)| !filter.ignore_in_trees(Path::new(p), false))
        .map(|(p, id)| (p, id.0))
        .collect())
}

/// Where `head` differs from `reference`: a path it has otherwise
/// (`Some(object)`) or hasn't (`None`).
fn difference(
    reference: &HashMap<String, String>,
    head: &BTreeMap<String, String>,
) -> HashMap<String, Option<String>> {
    let mut out: HashMap<String, Option<String>> = head
        .iter()
        .filter(|(p, o)| reference.get(*p) != Some(o))
        .map(|(p, o)| (p.clone(), Some(o.clone())))
        .collect();
    out.extend(
        reference
            .keys()
            .filter(|p| !head.contains_key(*p))
            .map(|p| (p.clone(), None)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A HEAD's difference from a reference: files it has otherwise or
    /// newly, and files it hasn't.
    #[test]
    fn a_difference_is_what_head_has_otherwise_or_not() {
        let reference: HashMap<String, String> = [("a", "1"), ("b", "2"), ("c", "3")]
            .iter()
            .map(|(p, o)| (p.to_string(), o.to_string()))
            .collect();
        let head: BTreeMap<String, String> = [("a", "1"), ("b", "9"), ("d", "4")]
            .iter()
            .map(|(p, o)| (p.to_string(), o.to_string()))
            .collect();
        let mut d: Vec<(String, Option<String>)> =
            difference(&reference, &head).into_iter().collect();
        d.sort();
        assert_eq!(
            d,
            vec![
                ("b".to_string(), Some("9".to_string())),
                ("c".to_string(), None),
                ("d".to_string(), Some("4".to_string())),
            ]
        );
    }

    /// Two streams at the same commit share one reference: the second's
    /// difference is empty, its tree is whole from HEAD with no snapshot
    /// row, and a base that is current changes nothing. A commit near the
    /// reference is a difference from it; `stream.base_changed` says so.
    #[tokio::test]
    async fn streams_near_one_commit_share_its_reference() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        std::fs::write(dir.path().join("a.py"), "def a(): pass\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "def b(): pass\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "files");
        let svc = Services::in_memory(dir.path()).await.unwrap();
        let primary = svc.streams.ensure_primary().await.unwrap().id;
        let other = StreamId::new(2);
        let path = dir.path().to_string_lossy().to_string();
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
        assert!(reconcile(&svc, primary).await.unwrap());
        assert!(reconcile(&svc, other).await.unwrap());
        assert!(!reconcile(&svc, other).await.unwrap(), "already at HEAD");
        assert_eq!(svc.tree_base_store.references().await.unwrap().len(), 1);
        let tree = |stream: i64| {
            let db = svc.db.clone();
            async move {
                db.read(move |tx| {
                    let mut st = tx
                        .prepare("SELECT path, origin FROM v_tree_file WHERE stream_id = ?1 AND path LIKE '%.py' ORDER BY path")
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = st
                        .query_map([stream], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(
            tree(2).await,
            vec![
                ("a.py".to_string(), "head".to_string()),
                ("b.py".to_string(), "head".to_string())
            ]
        );
        // A commit that changes one file: a difference of one.
        std::fs::write(dir.path().join("b.py"), "def b2(): pass\n").unwrap();
        crate::test_fixtures::commit_all(dir.path(), "edit");
        assert!(reconcile(&svc, other).await.unwrap());
        assert_eq!(svc.tree_base_store.references().await.unwrap().len(), 1);
        let (difference, has_b): (i64, bool) = svc
            .db
            .read(|tx| {
                tx.query_row(
                    "SELECT json_extract(payload, '$.difference'),
                            EXISTS (SELECT 1 FROM stream_base_file WHERE stream_id = 2 AND path = 'b.py')
                       FROM event_log WHERE type = 'stream.base_changed' ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert!(has_b, "b.py differs from the reference");
        assert!((1..=2).contains(&difference), "{difference}");
    }
}
