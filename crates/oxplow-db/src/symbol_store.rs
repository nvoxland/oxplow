//! The symbol index, stored once per file version: what parsing a file's
//! content gives — its definitions (`code_def`) and its relations to other
//! code (`code_ref`) — keyed by `(path, content hash)` in `code_file`, with
//! no stream in it. A stream's index is its current tree
//! (`file_snapshot_latest`) joined to the versions: `v_symbol`,
//! `v_code_relation` (whose targets resolve against the stream's tree when
//! read). Streams that are worktrees of the same code share every version
//! they agree on. `symbol_capture` (`v_symbol_capture`) records what each
//! snapshot's collection covered. `.context/language-support.md` "The
//! index".

use std::collections::HashSet;

use oxplow_domain::{DomainError, Timestamp};

use crate::database::{map_sql_err, ts_to_string};
use crate::Database;

/// One definition, 1-based positions. `id` is its symbol id within the
/// file (`Parser::parse`, `main~2`) — its ref is `oxplow:oxplow/symbol?path=<path>&symbol=<id>`;
/// `name` its own name, `container` what it's inside (`::`-joined);
/// `line`/`col` is where its name is, `start_*`..`end_*` its whole extent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub container: Option<String>,
    pub signature: Option<String>,
    pub line: i64,
    pub col: i64,
    pub start_line: i64,
    pub start_col: i64,
    pub end_line: i64,
    pub end_col: i64,
}

/// What parsing one version of a file gave: its key — the path and the
/// xxh3 content hash of the bytes parsed — and its definitions and
/// relations. `language_fp` says what it was parsed with (the language's
/// fingerprint and what a pass reads), so a changed pack restates it.
#[derive(Debug, Clone)]
pub struct FileVersion {
    pub path: String,
    pub content_hash: String,
    pub language: String,
    pub language_fp: String,
    pub rows: Vec<SymbolRow>,
    pub relations: Vec<RelationRow>,
}

/// A relation written in a file (`code_ref`): an import, or a type that
/// implements or extends another. What it names is resolved when read
/// (`v_code_relation`), against the reading stream's tree.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationRow {
    pub kind: String,
    pub from_symbol: Option<String>,
    pub target_name: String,
    pub line: i64,
    pub end_line: i64,
    /// What collection could tell alone: `external` when the pack's rule
    /// says nothing in the workspace is named, else `unresolved`.
    pub certainty: String,
    pub raw: Option<String>,
    /// The files an import may name, most specific first, and a path
    /// ending for one in any folder (another crate's `/<name>/src/lib.rs`).
    pub candidates: Vec<String>,
    pub candidate_suffix: Option<String>,
    /// The bare name an implements or extends relation's target is found
    /// by (its trait, base or interface).
    pub candidate_name: Option<String>,
}

/// What one snapshot's collection covered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SymbolCapture {
    pub files_collected: i64,
    /// Content that couldn't be read at the snapshot.
    pub files_failed: i64,
}

#[derive(Clone)]
pub struct SqliteSymbolStore {
    db: Database,
}

/// That no layer of any live stream's current tree names version `c`: no
/// live stream's snapshot row, and no base difference or reference file
/// whose git object hashes to it. Conservative: a reference file every
/// stream overrides still keeps its version. An archived stream's rows
/// name nothing (its base is cleared when it is archived).
const UNNAMED: &str = "NOT EXISTS (
         SELECT 1 FROM file_snapshot_latest t JOIN streams s ON s.id = t.stream_id
          WHERE t.path = c.path AND t.content_hash = c.content_hash
            AND s.archived_at IS NULL)
       AND NOT EXISTS (
         SELECT 1 FROM git_blob_hash g JOIN stream_base_file d ON d.path = c.path AND d.oid = g.oid
          WHERE g.content_hash = c.content_hash)
       AND NOT EXISTS (
         SELECT 1 FROM git_blob_hash g JOIN tree_ref_file r ON r.path = c.path AND r.oid = g.oid
          WHERE g.content_hash = c.content_hash)";

impl SqliteSymbolStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Which of `keys` (`(path, content hash)`) have a version stored: a
    /// file at one of them is neither read nor parsed again.
    pub async fn known_versions(
        &self,
        keys: Vec<(String, String)>,
    ) -> Result<HashSet<(String, String)>, DomainError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        self.db
            .read(move |tx| {
                let mut st = tx
                    .prepare_cached(
                        "SELECT EXISTS (SELECT 1 FROM code_file WHERE path = ?1 AND content_hash = ?2)",
                    )
                    .map_err(map_sql_err)?;
                let mut known = HashSet::new();
                for (path, hash) in keys {
                    let has: bool = st
                        .query_row(rusqlite::params![path, hash], |r| r.get(0))
                        .map_err(map_sql_err)?;
                    if has {
                        known.insert((path, hash));
                    }
                }
                Ok(known)
            })
            .await
    }

    /// Store each version not stored yet with its definitions and
    /// relations, one transaction; a version already there (another
    /// stream's collection got to it first) is left as it is. Returns how
    /// many were new.
    pub async fn record_versions(&self, versions: Vec<FileVersion>) -> Result<usize, DomainError> {
        if versions.is_empty() {
            return Ok(0);
        }
        let at = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                let mut new = 0;
                for v in &versions {
                    let inserted = tx
                        .execute(
                            "INSERT INTO code_file (path, content_hash, language, language_fp, parsed_at)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT (path, content_hash) DO NOTHING",
                            rusqlite::params![v.path, v.content_hash, v.language, v.language_fp, at],
                        )
                        .map_err(map_sql_err)?;
                    if inserted == 0 {
                        continue;
                    }
                    new += 1;
                    let file = tx.last_insert_rowid();
                    for r in &v.rows {
                        tx.execute(
                            "INSERT INTO code_def (file, uri, name, kind, container, signature,
                               line, col, start_line, start_col, end_line, end_col)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                            rusqlite::params![
                                file,
                                oxplow_domain::uri::build::symbol_uri(&v.path, &r.id),
                                r.name,
                                r.kind,
                                r.container,
                                r.signature,
                                r.line,
                                r.col,
                                r.start_line,
                                r.start_col,
                                r.end_line,
                                r.end_col,
                            ],
                        )
                        .map_err(map_sql_err)?;
                    }
                    for r in &v.relations {
                        tx.execute(
                            "INSERT INTO code_ref (file, kind, from_symbol, target_name, line,
                               end_line, raw, candidates, candidate_suffix, candidate_name,
                               collected_certainty)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                            rusqlite::params![
                                file,
                                r.kind,
                                r.from_symbol,
                                r.target_name,
                                r.line,
                                r.end_line,
                                r.raw,
                                serde_json::to_string(&r.candidates).unwrap_or_else(|_| "[]".into()),
                                r.candidate_suffix,
                                r.candidate_name,
                                r.certainty,
                            ],
                        )
                        .map_err(map_sql_err)?;
                    }
                }
                Ok(new)
            })
            .await
    }

    /// Record what `snapshot_id`'s collection for `stream_id` covered.
    pub async fn record_capture(
        &self,
        stream_id: i64,
        snapshot_id: i64,
        capture: SymbolCapture,
    ) -> Result<(), DomainError> {
        let at = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO symbol_capture (snapshot_id, stream_id,
                       files_collected, files_failed, captured_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        snapshot_id,
                        stream_id,
                        capture.files_collected,
                        capture.files_failed,
                        at
                    ],
                )
                .map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }

    /// Delete the versions no live stream's tree names, with their
    /// definitions and relations: of `paths` (a snapshot's changed files),
    /// or of every path when `None` (after a backfill, an archive). A
    /// file back to an earlier content another stream still holds keeps
    /// it. Returns how many versions went.
    pub async fn prune(&self, paths: Option<Vec<String>>) -> Result<usize, DomainError> {
        let paths = match paths {
            Some(p) if p.is_empty() => return Ok(0),
            Some(p) => Some(
                serde_json::to_string(&p)
                    .map_err(|e| DomainError::Invalid(format!("paths: {e}")))?,
            ),
            None => None,
        };
        self.db
            .transaction(move |tx| {
                // Two statements, so the one over a snapshot's paths seeks
                // them (an `OR` over "all" would read every version).
                let sql = match paths {
                    Some(_) => format!(
                        "SELECT c.id FROM code_file c
                          WHERE c.path IN (SELECT value FROM json_each(?1)) AND {UNNAMED}"
                    ),
                    None => format!("SELECT c.id FROM code_file c WHERE ?1 IS NULL AND {UNNAMED}"),
                };
                let ids: Vec<i64> = {
                    let mut st = tx.prepare(&sql).map_err(map_sql_err)?;
                    let ids = st
                        .query_map([&paths], |r| r.get(0))
                        .map_err(map_sql_err)?
                        .collect::<Result<_, _>>()
                        .map_err(map_sql_err)?;
                    ids
                };
                delete_versions(tx, &ids)?;
                Ok(ids.len())
            })
            .await
    }

    /// Whether no version is stored (a new database: the boot backfill
    /// fills it).
    pub async fn is_empty(&self) -> Result<bool, DomainError> {
        self.db
            .call(|c| {
                c.query_row("SELECT NOT EXISTS (SELECT 1 FROM code_file)", [], |r| {
                    r.get(0)
                })
            })
            .await
    }

    /// Drop every version whose language isn't in `current`
    /// (`(language, fingerprint)`: its pack was turned off) or was parsed
    /// with another fingerprint of its language (its pack changed, or what
    /// a pass reads did). The backfill then parses what the trees name and
    /// no version has. Returns how many went.
    pub async fn restate_languages(
        &self,
        current: Vec<(String, String)>,
    ) -> Result<usize, DomainError> {
        let current = serde_json::to_string(
            &current
                .into_iter()
                .collect::<std::collections::BTreeMap<String, String>>(),
        )
        .map_err(|e| DomainError::Invalid(format!("languages: {e}")))?;
        self.db
            .transaction(move |tx| {
                let ids: Vec<i64> = {
                    let mut st = tx
                        .prepare(
                            "SELECT id FROM code_file
                              WHERE language_fp IS NOT (SELECT value FROM json_each(?1) WHERE key = language)",
                        )
                        .map_err(map_sql_err)?;
                    let ids = st
                        .query_map([&current], |r| r.get(0))
                        .map_err(map_sql_err)?
                        .collect::<Result<_, _>>()
                        .map_err(map_sql_err)?;
                    ids
                };
                delete_versions(tx, &ids)?;
                Ok(ids.len())
            })
            .await
    }

    /// `stream_id`'s current files with no version stored — every layer of
    /// its tree (`v_tree_file`): its snapshot rows and the files as its HEAD
    /// has them — by path. A git object not hashed yet has no hash; the
    /// collector hashes it (once, kept) to look it up.
    pub async fn unparsed_files(&self, stream_id: i64) -> Result<Vec<UnparsedFile>, DomainError> {
        self.db
            .read(move |tx| {
                let mut st = tx
                    .prepare(
                        "SELECT t.path, t.content_hash, t.storage,
                                CASE t.storage WHEN 'git' THEN t.oid ELSE t.content_hash END,
                                t.snapshot_id
                           FROM v_tree_file t
                          WHERE t.stream_id = ?1 AND t.storage IN ('oxplow', 'git')
                            AND NOT EXISTS (SELECT 1 FROM code_file c
                                             WHERE c.path = t.path AND c.content_hash = t.content_hash)
                          ORDER BY t.path",
                    )
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([stream_id], |r| {
                        Ok(UnparsedFile {
                            path: r.get(0)?,
                            content_hash: r.get(1)?,
                            storage: r.get(2)?,
                            address: r.get(3)?,
                            snapshot_id: r.get(4)?,
                        })
                    })
                    .map_err(map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
            })
            .await
    }
}

/// A current file with no version stored ([`SqliteSymbolStore::unparsed_files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnparsedFile {
    pub path: String,
    pub content_hash: Option<String>,
    /// `oxplow` or `git`.
    pub storage: String,
    /// The blob store hash or the git object id.
    pub address: Option<String>,
    pub snapshot_id: Option<i64>,
}

/// Delete versions `ids` and what they hold.
fn delete_versions(tx: &rusqlite::Transaction<'_>, ids: &[i64]) -> Result<(), DomainError> {
    if ids.is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(ids).map_err(|e| DomainError::Invalid(format!("ids: {e}")))?;
    for table in ["code_def", "code_ref"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE file IN (SELECT value FROM json_each(?1))"),
            [&json],
        )
        .map_err(map_sql_err)?;
    }
    tx.execute(
        "DELETE FROM code_file WHERE id IN (SELECT value FROM json_each(?1))",
        [&json],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, line: i64) -> SymbolRow {
        SymbolRow {
            id: id.into(),
            name: id.rsplit("::").next().unwrap().into(),
            kind: "method".into(),
            container: Some("Widget".into()),
            signature: None,
            line,
            col: 5,
            start_line: line - 1,
            start_col: 1,
            end_line: line + 2,
            end_col: 1,
        }
    }

    fn import(candidates: &[&str], suffix: Option<&str>, certainty: &str) -> RelationRow {
        RelationRow {
            kind: "import".into(),
            from_symbol: None,
            target_name: "m".into(),
            line: 1,
            end_line: 1,
            certainty: certainty.into(),
            raw: Some("use m;".into()),
            candidates: candidates.iter().map(|c| c.to_string()).collect(),
            candidate_suffix: suffix.map(Into::into),
            candidate_name: None,
        }
    }

    fn version(
        path: &str,
        hash: &str,
        rows: Vec<SymbolRow>,
        relations: Vec<RelationRow>,
    ) -> FileVersion {
        FileVersion {
            path: path.into(),
            content_hash: hash.into(),
            language: "rust".into(),
            language_fp: "fp1".into(),
            rows,
            relations,
        }
    }

    async fn stream(db: &Database, id: i64) {
        db.call(move |c| {
            c.execute(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                      worktree_path, created_at, updated_at)
                 VALUES (?1, CASE ?1 WHEN 1 THEN 'primary' ELSE 'worktree' END, 's', 'main', 'r', 'r', '/r' || ?1, 'now', 'now')",
                [id],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    }

    /// The stream's snapshot records `path` at `hash` (`None`: deleted).
    async fn snap(db: &Database, stream: i64, snapshot: i64, path: &str, hash: Option<&str>) {
        let (path, hash) = (path.to_string(), hash.map(str::to_string));
        db.call(move |c| {
            c.execute(
                "INSERT OR IGNORE INTO snapshot (id, stream_id, created_at) VALUES (?1, ?2, 'now')",
                rusqlite::params![snapshot, stream],
            )?;
            c.execute(
                "INSERT INTO file_snapshot (stream_id, path, blob_hash, size_bytes, captured_at,
                   storage, snapshot_id, content_hash)
                 VALUES (?1, ?2, ?3, 1, 'now', CASE WHEN ?3 IS NULL THEN 'deleted' ELSE 'oxplow' END, ?4, ?3)",
                rusqlite::params![stream, path, hash, snapshot],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    }

    async fn rows(db: &Database, sql: &'static str) -> Vec<Vec<String>> {
        db.read(move |tx| {
            let mut st = tx.prepare(sql).map_err(map_sql_err)?;
            let n = st.column_count();
            let rows = st
                .query_map([], |r| {
                    (0..n)
                        .map(|i| {
                            r.get::<_, rusqlite::types::Value>(i).map(|v| match v {
                                rusqlite::types::Value::Null => "-".to_string(),
                                rusqlite::types::Value::Integer(i) => i.to_string(),
                                rusqlite::types::Value::Text(t) => t,
                                other => format!("{other:?}"),
                            })
                        })
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(map_sql_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
        })
        .await
        .unwrap()
    }

    fn count(rows: &[Vec<String>]) -> usize {
        rows.len()
    }

    /// A file version is stored once and every stream whose tree holds it
    /// reads it: two streams with the same `a.rs` keep one version, one
    /// set of definitions, and each sees them as its own. Its import
    /// resolves in each stream against that stream's files.
    #[tokio::test]
    async fn streams_with_the_same_file_share_one_version() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        stream(&db, 2).await;
        snap(&db, 1, 1, "src/a.rs", Some("h1")).await;
        snap(&db, 1, 1, "src/b.rs", Some("hb")).await;
        snap(&db, 2, 2, "src/a.rs", Some("h1")).await;
        let store = SqliteSymbolStore::new(db.clone());
        assert!(store.is_empty().await.unwrap());
        let a = version(
            "src/a.rs",
            "h1",
            vec![row("Widget::run", 3)],
            vec![import(&["src/b.rs"], None, "unresolved")],
        );
        assert_eq!(store.record_versions(vec![a.clone()]).await.unwrap(), 1);
        // The same version again (another stream's collection) stores nothing.
        assert_eq!(store.record_versions(vec![a]).await.unwrap(), 0);
        assert_eq!(count(&rows(&db, "SELECT id FROM code_file").await), 1);
        assert_eq!(count(&rows(&db, "SELECT id FROM code_def").await), 1);
        assert_eq!(
            rows(
                &db,
                "SELECT stream_id, snapshot_id, uri FROM v_symbol ORDER BY stream_id"
            )
            .await,
            vec![
                vec![
                    "1".to_string(),
                    "1".into(),
                    "oxplow:oxplow/symbol?path=src/a.rs&symbol=Widget::run".into()
                ],
                vec![
                    "2".to_string(),
                    "2".into(),
                    "oxplow:oxplow/symbol?path=src/a.rs&symbol=Widget::run".into()
                ],
            ]
        );
        assert_eq!(
            rows(
                &db,
                "SELECT stream_id, target_path, certainty FROM v_code_relation ORDER BY stream_id"
            )
            .await,
            vec![
                vec!["1".to_string(), "src/b.rs".into(), "exact".into()],
                vec!["2".to_string(), "-".into(), "unresolved".into()],
            ]
        );
        let known = store
            .known_versions(vec![
                ("src/a.rs".into(), "h1".into()),
                ("src/a.rs".into(), "h2".into()),
            ])
            .await
            .unwrap();
        assert_eq!(
            known,
            [("src/a.rs".to_string(), "h1".to_string())]
                .into_iter()
                .collect()
        );
    }

    /// An edit names a new version: until it is parsed the stream shows
    /// none for the file. A version no live stream's tree names is pruned
    /// with its definitions and relations; one another stream holds stays.
    /// An archived stream's tree names nothing.
    #[tokio::test]
    async fn a_version_no_live_tree_names_is_pruned() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        stream(&db, 2).await;
        snap(&db, 1, 1, "a.rs", Some("h1")).await;
        snap(&db, 2, 2, "a.rs", Some("h1")).await;
        let store = SqliteSymbolStore::new(db.clone());
        store
            .record_versions(vec![version(
                "a.rs",
                "h1",
                vec![row("one", 3)],
                vec![import(&[], None, "external")],
            )])
            .await
            .unwrap();
        snap(&db, 2, 3, "a.rs", Some("h2")).await;
        assert_eq!(
            rows(&db, "SELECT stream_id FROM v_symbol").await,
            vec![vec!["1".to_string()]],
            "stream 2's edit isn't parsed yet"
        );
        assert_eq!(
            store.prune(Some(vec!["a.rs".into()])).await.unwrap(),
            0,
            "stream 1 holds h1"
        );
        store
            .record_versions(vec![version("a.rs", "h2", vec![row("two", 3)], vec![])])
            .await
            .unwrap();
        snap(&db, 1, 4, "a.rs", None).await;
        assert_eq!(store.prune(Some(vec!["a.rs".into()])).await.unwrap(), 1);
        assert_eq!(
            rows(&db, "SELECT content_hash FROM code_file").await,
            vec![vec!["h2".to_string()]]
        );
        assert_eq!(count(&rows(&db, "SELECT id FROM code_def").await), 1);
        assert_eq!(count(&rows(&db, "SELECT id FROM code_ref").await), 0);
        db.call(|c| {
            c.execute("UPDATE streams SET archived_at = 'now' WHERE id = 2", [])
                .map(|_| ())
        })
        .await
        .unwrap();
        assert_eq!(
            count(&rows(&db, "SELECT uri FROM v_symbol").await),
            0,
            "archived"
        );
        assert_eq!(store.prune(None).await.unwrap(), 1);
        assert!(store.is_empty().await.unwrap());
    }

    /// A crate root resolves an import by its suffix when no candidate is
    /// there; a name with a suffix and nothing to resolve to is `external`;
    /// one with nothing to look for keeps what collection said. An
    /// implements target is found by name among the stream's traits of the
    /// same language: `name` for one, `ambiguous` (first by path) for
    /// several, `external` for none.
    #[tokio::test]
    async fn relations_resolve_against_the_streams_tree_when_read() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        for (p, h) in [
            ("crates/app/src/main.rs", "m"),
            ("crates/oxplow-db/src/lib.rs", "db"),
            ("a/t.rs", "t1"),
            ("b/t.rs", "t2"),
            ("c/one.rs", "o1"),
        ] {
            snap(&db, 1, 1, p, Some(h)).await;
        }
        let store = SqliteSymbolStore::new(db.clone());
        let mut trait_row = row("Store", 1);
        trait_row.kind = "trait".into();
        trait_row.container = None;
        let mut only = row("Only", 1);
        only.kind = "trait".into();
        only.container = None;
        let implements = |name: &str| RelationRow {
            kind: "implements".into(),
            from_symbol: Some("Widget".into()),
            target_name: name.into(),
            line: 9,
            end_line: 9,
            certainty: "unresolved".into(),
            raw: None,
            candidates: vec![],
            candidate_suffix: None,
            candidate_name: Some(name.into()),
        };
        store
            .record_versions(vec![
                version(
                    "crates/app/src/main.rs",
                    "m",
                    vec![],
                    vec![
                        import(
                            &["crates/app/src/oxplow_db.rs"],
                            Some("/oxplow-db/src/lib.rs"),
                            "unresolved",
                        ),
                        import(
                            &["crates/app/src/serde.rs"],
                            Some("/serde/src/lib.rs"),
                            "unresolved",
                        ),
                        import(&[], None, "external"),
                        implements("Store"),
                        implements("Only"),
                        implements("Missing"),
                    ],
                ),
                version("crates/oxplow-db/src/lib.rs", "db", vec![], vec![]),
                version("a/t.rs", "t1", vec![trait_row.clone()], vec![]),
                version("b/t.rs", "t2", vec![trait_row], vec![]),
                version("c/one.rs", "o1", vec![only], vec![]),
            ])
            .await
            .unwrap();
        assert_eq!(
            rows(&db, "SELECT kind, target_name, target_path, target_symbol, certainty FROM v_code_relation ORDER BY line, target_name, certainty").await,
            vec![
                vec!["import".to_string(), "m".into(), "crates/oxplow-db/src/lib.rs".into(), "-".into(), "exact".into()],
                vec!["import".to_string(), "m".into(), "-".into(), "-".into(), "external".into()],
                vec!["import".to_string(), "m".into(), "-".into(), "-".into(), "external".into()],
                vec!["implements".to_string(), "Missing".into(), "-".into(), "-".into(), "external".into()],
                vec!["implements".to_string(), "Only".into(), "c/one.rs".into(), "oxplow:oxplow/symbol?path=c/one.rs&symbol=Only".into(), "name".into()],
                vec!["implements".to_string(), "Store".into(), "a/t.rs".into(), "oxplow:oxplow/symbol?path=a/t.rs&symbol=Store".into(), "ambiguous".into()],
            ]
        );
    }

    /// Restating the languages drops the versions of a language no longer
    /// in the set, or parsed with another fingerprint of its own.
    #[tokio::test]
    async fn restating_the_languages_drops_versions_of_others_and_stale_ones() {
        let db = Database::in_memory();
        let store = SqliteSymbolStore::new(db.clone());
        let mut py = version("a.py", "p", vec![row("x", 2)], vec![]);
        py.language = "python".into();
        let mut stale = version("c.rs", "c", vec![row("y", 2)], vec![]);
        stale.language_fp = "fp0".into();
        store
            .record_versions(vec![
                py,
                version("b.rs", "b", vec![row("z", 2)], vec![]),
                stale,
            ])
            .await
            .unwrap();
        assert_eq!(
            store
                .restate_languages(vec![("rust".into(), "fp1".into())])
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            rows(&db, "SELECT path FROM code_file").await,
            vec![vec!["b.rs".to_string()]]
        );
        assert_eq!(count(&rows(&db, "SELECT id FROM code_def").await), 1);
    }

    /// Every per-stream read builds the stream's tree once — each layer
    /// searched by the stream, never a table scan — and joins it: by path,
    /// uri or name, a stream's whole index, its relations with each
    /// target's lookups (a crate root found by name in each layer). A
    /// function's symbol is found from its fact by uri, against the trees
    /// built once for the query, never rebuilt per fact.
    #[tokio::test]
    async fn the_per_stream_reads_build_the_tree_once_and_seek() {
        let db = Database::in_memory();
        let plan_of = |sql: &'static str| {
            let db = db.clone();
            async move {
                db.read(move |tx| {
                    let mut st = tx
                        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                        .map_err(map_sql_err)?;
                    let rows = st
                        .query_map([], |r| r.get::<_, String>(3))
                        .map_err(map_sql_err)?;
                    rows.collect::<Result<Vec<String>, _>>()
                        .map_err(map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        for sql in [
            "SELECT * FROM v_symbol WHERE stream_id = 1 AND path = 'a'",
            "SELECT * FROM v_symbol WHERE stream_id = 1 AND uri = 'a'",
            "SELECT * FROM v_symbol WHERE stream_id = 1 AND name = 'a'",
            "SELECT * FROM v_symbol WHERE stream_id = 1",
            "SELECT * FROM v_code_relation WHERE stream_id = 1",
            "SELECT * FROM v_code_relation WHERE stream_id = 1 AND path = 'a'",
        ] {
            let plan = plan_of(sql).await;
            let text = plan.join("\n");
            // The only scans: the stream's built tree, a candidate list,
            // a two-row count.
            let scans: Vec<&String> = plan
                .iter()
                .filter(|l| {
                    l.starts_with("SCAN")
                        && l.as_str() != "SCAN t"
                        && !l.contains("VIRTUAL TABLE")
                        && !l.starts_with("SCAN (subquery")
                })
                .collect();
            assert!(scans.is_empty(), "{sql} scans:\n{text}");
            assert!(
                !text.contains("AUTOMATIC"),
                "{sql} builds an index:\n{text}"
            );
            for layer in [
                "SEARCH o USING PRIMARY KEY (stream_id=?",
                "SEARCH d USING PRIMARY KEY (stream_id=?",
            ] {
                assert!(text.contains(layer), "{sql} without {layer}:\n{text}");
            }
            if sql.contains("v_code_relation") {
                for index in [
                    "idx_file_snapshot_latest_name (stream_id=? AND name=?)",
                    "stream_base_file_by_name (stream_id=? AND name=?)",
                    "tree_ref_file_by_name (tree=? AND name=?)",
                ] {
                    assert!(text.contains(index), "{sql} without {index}:\n{text}");
                }
            }
        }
        let plan = plan_of("SELECT * FROM v_function WHERE stream_id = 1").await;
        let text = plan.join("\n");
        assert!(text.contains("code_def_by_uri (uri=?)"), "{text}");
        assert!(
            text.contains("SEARCH l USING AUTOMATIC COVERING INDEX (stream_id=? AND path=? AND content_hash=?)"),
            "the trees are built once and looked up:\n{text}"
        );
        assert!(
            !plan
                .iter()
                .any(|l| l.contains("CORRELATED") && l.contains("v_tree_file")),
            "{text}"
        );
    }

    /// A version's symbol ids are unique, so a uri names one row of a
    /// stream's index: a writer that repeats one is refused, not stored.
    #[tokio::test]
    async fn a_version_refuses_a_repeated_symbol_id() {
        let db = Database::in_memory();
        let store = SqliteSymbolStore::new(db.clone());
        let twice = version("a.rs", "h", vec![row("run", 2), row("run", 9)], vec![]);
        assert!(store.record_versions(vec![twice]).await.is_err());
        assert!(store.is_empty().await.unwrap());
    }
}
