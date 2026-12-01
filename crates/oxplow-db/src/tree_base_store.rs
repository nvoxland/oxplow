//! Each stream's base: the tree of its HEAD commit, stored as a small
//! difference from a shared **reference tree** (one commit's tree, flattened
//! once, shared by every stream whose HEAD is near it). A stream's current
//! tree (`v_tree_file`) is its own snapshot rows (`file_snapshot_latest`)
//! over its base: a worktree's takes record only what changed in it, and
//! the files it never changed come from its HEAD. Worktrees of one
//! repository share the reference instead of each storing its whole tree.
//! `.context/data-model.md` "A stream's base".

use std::collections::HashMap;

use oxplow_domain::{DomainError, StreamId, Timestamp};

use crate::database::{map_sql_err, ts_to_string};
use crate::Database;

/// A reference tree: one commit's files, `path -> git object id`.
pub type TreeFiles = HashMap<String, String>;

#[derive(Clone)]
pub struct SqliteTreeBaseStore {
    db: Database,
}

impl SqliteTreeBaseStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// The reference trees some stream's base is on: `(id, commit)`.
    pub async fn references(&self) -> Result<Vec<(i64, String)>, DomainError> {
        self.db
            .read(|tx| {
                let mut st = tx
                    .prepare("SELECT id, commit_oid FROM tree_ref ORDER BY id")
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
            })
            .await
    }

    /// A reference tree's files.
    pub async fn reference_files(&self, tree: i64) -> Result<TreeFiles, DomainError> {
        self.db
            .read(move |tx| {
                let mut st = tx
                    .prepare("SELECT path, oid FROM tree_ref_file WHERE tree = ?1")
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([tree], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(map_sql_err)?;
                rows.collect::<Result<TreeFiles, _>>().map_err(map_sql_err)
            })
            .await
    }

    /// `stream`'s base: its HEAD commit and the reference it is a
    /// difference from.
    pub async fn base(&self, stream: StreamId) -> Result<Option<(String, i64)>, DomainError> {
        self.db
            .read(move |tx| {
                use rusqlite::OptionalExtension;
                tx.query_row(
                    "SELECT commit_oid, tree FROM stream_base WHERE stream_id = ?1",
                    [stream.value()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)
            })
            .await
    }

    /// Store `commit`'s tree as a reference (once: a commit stored already
    /// answers its id).
    pub async fn add_reference(
        &self,
        commit: String,
        files: TreeFiles,
    ) -> Result<i64, DomainError> {
        let at = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO tree_ref (commit_oid, created_at) VALUES (?1, ?2)
                     ON CONFLICT (commit_oid) DO NOTHING",
                    rusqlite::params![commit, at],
                )
                .map_err(map_sql_err)?;
                if tx.changes() == 0 {
                    return tx
                        .query_row(
                            "SELECT id FROM tree_ref WHERE commit_oid = ?1",
                            [&commit],
                            |r| r.get(0),
                        )
                        .map_err(map_sql_err);
                }
                let tree = tx.last_insert_rowid();
                let mut st = tx
                    .prepare(
                        "INSERT INTO tree_ref_file (tree, path, name, oid) VALUES (?1, ?2, ?3, ?4)",
                    )
                    .map_err(map_sql_err)?;
                for (path, oid) in &files {
                    st.execute(rusqlite::params![tree, path, name_of(path), oid])
                        .map_err(map_sql_err)?;
                }
                Ok(tree)
            })
            .await
    }

    /// Set `stream`'s base: its HEAD `commit`, the reference `tree` it is a
    /// difference from, and that difference (`path -> Some(object)` for a
    /// file HEAD has otherwise, `None` for one HEAD hasn't). References no
    /// stream's base is on any more go.
    pub async fn set_base(
        &self,
        stream: StreamId,
        commit: String,
        tree: i64,
        difference: HashMap<String, Option<String>>,
    ) -> Result<(), DomainError> {
        let at = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO stream_base (stream_id, commit_oid, tree, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (stream_id) DO UPDATE SET commit_oid = excluded.commit_oid,
                       tree = excluded.tree, updated_at = excluded.updated_at",
                    rusqlite::params![stream.value(), commit, tree, at],
                )
                .map_err(map_sql_err)?;
                tx.execute(
                    "DELETE FROM stream_base_file WHERE stream_id = ?1",
                    [stream.value()],
                )
                .map_err(map_sql_err)?;
                let mut st = tx
                    .prepare(
                        "INSERT INTO stream_base_file (stream_id, path, name, oid)
                         VALUES (?1, ?2, ?3, ?4)",
                    )
                    .map_err(map_sql_err)?;
                for (path, oid) in &difference {
                    st.execute(rusqlite::params![stream.value(), path, name_of(path), oid])
                        .map_err(map_sql_err)?;
                }
                drop_unused_references(tx)
            })
            .await
    }

    /// Forget `stream`'s base (its worktree is no repository, or it was
    /// archived); references no base is on go.
    pub async fn clear_base(&self, stream: StreamId) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                for table in ["stream_base_file", "stream_base"] {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE stream_id = ?1"),
                        [stream.value()],
                    )
                    .map_err(map_sql_err)?;
                }
                drop_unused_references(tx)
            })
            .await
    }
}

/// A path's last segment.
fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn drop_unused_references(tx: &rusqlite::Transaction<'_>) -> Result<(), DomainError> {
    tx.execute(
        "DELETE FROM tree_ref_file WHERE tree NOT IN (SELECT tree FROM stream_base)",
        [],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        "DELETE FROM tree_ref WHERE id NOT IN (SELECT tree FROM stream_base)",
        [],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn stream(db: &Database, id: i64) {
        db.call(move |c| {
            c.execute(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                      worktree_path, created_at, updated_at)
                 VALUES (?1, CASE ?1 WHEN 1 THEN 'primary' ELSE 'worktree' END, 's', 'b', 'r', 'r', '/r' || ?1, 'now', 'now')",
                [id],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    }

    /// The stream's take records `path` (`None`: deleted; `git:<oid>`: a
    /// git-backed row).
    async fn own(db: &Database, stream: i64, path: &str, content: Option<&str>) {
        let (path, content) = (path.to_string(), content.map(str::to_string));
        db.call(move |c| {
            c.execute(
                "INSERT OR IGNORE INTO snapshot (id, stream_id, created_at) VALUES (?1, ?1, 'now')",
                [stream],
            )?;
            let (storage, blob) = match content.as_deref() {
                None => ("deleted", None),
                Some(g) if g.starts_with("git:") => ("git", Some(g[4..].to_string())),
                Some(h) => ("oxplow", Some(h.to_string())),
            };
            c.execute(
                "INSERT INTO file_snapshot (stream_id, path, blob_hash, size_bytes, captured_at,
                   storage, snapshot_id)
                 VALUES (?1, ?2, ?3, 1, 'now', ?4, ?1)",
                rusqlite::params![stream, path, blob, storage],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    }

    async fn tree(
        db: &Database,
        stream: i64,
    ) -> Vec<(String, String, Option<String>, Option<String>)> {
        db.read(move |tx| {
            let mut st = tx
                .prepare(
                    "SELECT path, origin, content_hash, oid FROM v_tree_file
                      WHERE stream_id = ?1 ORDER BY path",
                )
                .map_err(map_sql_err)?;
            let rows = st
                .query_map([stream], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(map_sql_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
        })
        .await
        .unwrap()
    }

    fn files(entries: &[(&str, &str)]) -> TreeFiles {
        entries
            .iter()
            .map(|(p, o)| (p.to_string(), o.to_string()))
            .collect()
    }

    /// A stream's current tree is its own rows over its HEAD's difference
    /// over the shared reference: an own row wins (a tombstone hides the
    /// file), a difference replaces or removes a reference file, and every
    /// other path is the reference's. A git object's content hash comes
    /// from the object map, so a base file joins what was parsed from the
    /// same bytes anywhere.
    #[tokio::test]
    async fn a_streams_tree_is_its_rows_over_its_head_over_the_reference() {
        let db = Database::in_memory();
        stream(&db, 2).await;
        let store = SqliteTreeBaseStore::new(db.clone());
        let main = store
            .add_reference(
                "c1".into(),
                files(&[
                    ("a.rs", "oa"),
                    ("b.rs", "ob"),
                    ("c.rs", "oc"),
                    ("d.rs", "od"),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .add_reference("c1".into(), TreeFiles::new())
                .await
                .unwrap(),
            main,
            "a commit is stored once"
        );
        let difference: HashMap<String, Option<String>> = [
            ("b.rs".to_string(), Some("ob2".to_string())),
            ("c.rs".to_string(), None),
            ("e.rs".to_string(), Some("oe".to_string())),
        ]
        .into_iter()
        .collect();
        store
            .set_base(StreamId::new(2), "c2".into(), main, difference)
            .await
            .unwrap();
        own(&db, 2, "a.rs", Some("ha-edited")).await;
        own(&db, 2, "d.rs", None).await;
        own(&db, 2, "new.rs", Some("git:onew")).await;
        db.call(|c| {
            c.execute_batch(
                "INSERT INTO git_blob_hash (oid, content_hash) VALUES ('ob2', 'hb2'), ('oe', 'he'), ('onew', 'hnew');",
            )
        })
        .await
        .unwrap();
        assert_eq!(
            tree(&db, 2).await,
            vec![
                (
                    "a.rs".to_string(),
                    "snapshot".to_string(),
                    Some("ha-edited".to_string()),
                    None
                ),
                (
                    "b.rs".to_string(),
                    "head".to_string(),
                    Some("hb2".to_string()),
                    Some("ob2".to_string())
                ),
                (
                    "e.rs".to_string(),
                    "head".to_string(),
                    Some("he".to_string()),
                    Some("oe".to_string())
                ),
                (
                    "new.rs".to_string(),
                    "snapshot".to_string(),
                    Some("hnew".to_string()),
                    Some("onew".to_string())
                ),
            ]
        );
        assert_eq!(
            store.base(StreamId::new(2)).await.unwrap(),
            Some(("c2".to_string(), main))
        );
    }

    /// A reference no stream's base is on goes with its files.
    #[tokio::test]
    async fn a_reference_no_base_is_on_goes() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        stream(&db, 2).await;
        let store = SqliteTreeBaseStore::new(db.clone());
        let old = store
            .add_reference("c1".into(), files(&[("a.rs", "oa")]))
            .await
            .unwrap();
        store
            .set_base(StreamId::new(1), "c1".into(), old, HashMap::new())
            .await
            .unwrap();
        store
            .set_base(StreamId::new(2), "c1".into(), old, HashMap::new())
            .await
            .unwrap();
        let new = store
            .add_reference("c9".into(), files(&[("a.rs", "oa9")]))
            .await
            .unwrap();
        store
            .set_base(StreamId::new(1), "c9".into(), new, HashMap::new())
            .await
            .unwrap();
        assert_eq!(
            store.references().await.unwrap().len(),
            2,
            "stream 2 is on c1"
        );
        store.clear_base(StreamId::new(2)).await.unwrap();
        assert_eq!(
            store.references().await.unwrap(),
            vec![(new, "c9".to_string())]
        );
        assert!(store.reference_files(old).await.unwrap().is_empty());
        assert_eq!(tree(&db, 2).await, vec![]);
    }
}
