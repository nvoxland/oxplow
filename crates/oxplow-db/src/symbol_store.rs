//! The symbol index (`symbol`, `symbol_capture`; read as `v_symbol`,
//! `v_symbol_capture`): what each stream's files define, as oxplow's
//! tree-sitter extraction reads them, restated per changed file at each
//! snapshot by the symbol collector (`.context/language-support.md`
//! "Symbols").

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

/// A file's definitions as read at a snapshot; `None` rows means the file
/// is gone (or no longer in a supported language).
#[derive(Debug, Clone)]
pub struct FileSymbols {
    pub path: String,
    pub language: String,
    pub rows: Option<Vec<SymbolRow>>,
    /// Its relations to other code (`code_relation`), restated with its
    /// symbols; empty for a deleted file.
    pub relations: Vec<RelationRow>,
}

/// A relation written in a file (`code_relation`): an import, for now.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationRow {
    pub kind: String,
    pub from_symbol: Option<String>,
    pub target_name: String,
    pub target_path: Option<String>,
    pub target_symbol: Option<String>,
    pub line: i64,
    pub end_line: i64,
    pub certainty: String,
    pub raw: Option<String>,
    /// The files it may name, most specific first (a JSON array when
    /// stored), and a path ending for one in any folder: what the
    /// resolution pass resolves an import's `target_path` from.
    pub candidates: Vec<String>,
    pub candidate_suffix: Option<String>,
    /// The bare name an implements or extends relation's target is found
    /// by (its trait, base or interface).
    pub candidate_name: Option<String>,
}

/// A stored relation as the resolution pass reads it: what it may name and
/// what it is resolved to now.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationTarget {
    pub id: i64,
    pub kind: String,
    pub language: String,
    pub candidates: Vec<String>,
    pub candidate_suffix: Option<String>,
    pub candidate_name: Option<String>,
    pub target_path: Option<String>,
    pub target_symbol: Option<String>,
    pub certainty: String,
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

impl SqliteSymbolStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Restate `files` for `stream_id` as read at `snapshot_id`, and record
    /// the capture — one transaction. A file a newer snapshot already
    /// restated keeps that snapshot's rows.
    pub async fn record(
        &self,
        stream_id: i64,
        snapshot_id: i64,
        files: Vec<FileSymbols>,
        capture: SymbolCapture,
    ) -> Result<(), DomainError> {
        let at = ts_to_string(Timestamp::now());
        self.db
            .transaction(move |tx| {
                for file in &files {
                    // A newer snapshot's rows for the file stand: a restate
                    // that read an older snapshot never overwrites them.
                    let newer: bool = tx
                        .query_row(
                            "SELECT EXISTS (SELECT 1 FROM symbol
                              WHERE stream_id = ?1 AND path = ?2 AND snapshot_id > ?3)
                             OR EXISTS (SELECT 1 FROM code_relation
                              WHERE stream_id = ?1 AND path = ?2 AND snapshot_id > ?3)",
                            rusqlite::params![stream_id, file.path, snapshot_id],
                            |r| r.get(0),
                        )
                        .map_err(map_sql_err)?;
                    if newer {
                        continue;
                    }
                    tx.execute(
                        "DELETE FROM symbol WHERE stream_id = ?1 AND path = ?2",
                        rusqlite::params![stream_id, file.path],
                    )
                    .map_err(map_sql_err)?;
                    tx.execute(
                        "DELETE FROM code_relation WHERE stream_id = ?1 AND path = ?2",
                        rusqlite::params![stream_id, file.path],
                    )
                    .map_err(map_sql_err)?;
                    for r in &file.relations {
                        tx.execute(
                            "INSERT INTO code_relation (stream_id, snapshot_id, path, language,
                               kind, from_symbol, target_name, target_path, target_symbol,
                               line, end_line, certainty, raw, candidates, candidate_suffix,
                               candidate_name)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                                     ?14, ?15, ?16)",
                            rusqlite::params![
                                stream_id,
                                snapshot_id,
                                file.path,
                                file.language,
                                r.kind,
                                r.from_symbol,
                                r.target_name,
                                r.target_path,
                                r.target_symbol,
                                r.line,
                                r.end_line,
                                r.certainty,
                                r.raw,
                                serde_json::to_string(&r.candidates).unwrap_or_default(),
                                r.candidate_suffix,
                                r.candidate_name,
                            ],
                        )
                        .map_err(map_sql_err)?;
                    }
                    for r in file.rows.iter().flatten() {
                        tx.execute(
                            "INSERT INTO symbol (uri, snapshot_id, stream_id, path, name, kind,
                               container, signature, language, line, col, start_line,
                               start_col, end_line, end_col)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                                     ?14, ?15)",
                            rusqlite::params![
                                oxplow_domain::uri::build::symbol_uri(&file.path, &r.id),
                                snapshot_id,
                                stream_id,
                                file.path,
                                r.name,
                                r.kind,
                                r.container,
                                r.signature,
                                file.language,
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
                }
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

    /// `stream_id`'s relations, as the resolution pass reads them.
    pub async fn relation_targets(
        &self,
        stream_id: i64,
    ) -> Result<Vec<RelationTarget>, DomainError> {
        self.db
            .read(move |tx| {
                let mut st = tx
                    .prepare(
                        "SELECT id, kind, candidates, candidate_suffix, candidate_name,
                                target_path, target_symbol, certainty, language
                         FROM code_relation WHERE stream_id = ?1",
                    )
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([stream_id], |r| {
                        let candidates: Option<String> = r.get(2)?;
                        Ok(RelationTarget {
                            id: r.get(0)?,
                            kind: r.get(1)?,
                            candidates: candidates
                                .and_then(|c| serde_json::from_str(&c).ok())
                                .unwrap_or_default(),
                            candidate_suffix: r.get(3)?,
                            candidate_name: r.get(4)?,
                            target_path: r.get(5)?,
                            target_symbol: r.get(6)?,
                            certainty: r.get(7)?,
                            language: r.get(8)?,
                        })
                    })
                    .map_err(map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
            })
            .await
    }

    /// Write what the resolution pass found for each relation it changed:
    /// `(id, target_path, target_symbol, certainty)`.
    pub async fn set_relation_targets(
        &self,
        changed: Vec<(i64, Option<String>, Option<String>, String)>,
    ) -> Result<(), DomainError> {
        if changed.is_empty() {
            return Ok(());
        }
        self.db
            .transaction(move |tx| {
                let mut st = tx
                    .prepare(
                        "UPDATE code_relation SET target_path = ?2, target_symbol = ?3,
                           certainty = ?4 WHERE id = ?1",
                    )
                    .map_err(map_sql_err)?;
                for (id, path, symbol, certainty) in &changed {
                    st.execute(rusqlite::params![id, path, symbol, certainty])
                        .map_err(map_sql_err)?;
                }
                Ok(())
            })
            .await
    }

    /// `stream_id`'s traits, interfaces and classes: what an implements or
    /// extends relation's target is found by. `(name, kind, language, path,
    /// uri)`, by path.
    pub async fn type_names(
        &self,
        stream_id: i64,
    ) -> Result<Vec<(String, String, String, String, String)>, DomainError> {
        self.db
            .read(move |tx| {
                let mut st = tx
                    .prepare(
                        "SELECT name, kind, language, path, uri FROM symbol WHERE stream_id = ?1
                           AND kind IN ('trait', 'interface', 'class')
                         ORDER BY path",
                    )
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([stream_id], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })
                    .map_err(map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_err)
            })
            .await
    }

    /// Whether the index holds nothing (the boot backfill fills it).
    pub async fn is_empty(&self) -> Result<bool, DomainError> {
        self.db
            .call(|c| c.query_row("SELECT NOT EXISTS (SELECT 1 FROM symbol)", [], |r| r.get(0)))
            .await
    }
    /// The language set the index was last filled with (its fingerprint),
    /// or `None` before it ever was.
    pub async fn indexed_languages(&self) -> Result<Option<String>, DomainError> {
        self.db
            .call(|c| {
                use rusqlite::OptionalExtension;
                c.query_row(
                    "SELECT languages FROM symbol_index_state WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// Drop every symbol whose language isn't in `languages` (its pack was
    /// turned off). The set the index holds is [`Self::mark_languages_indexed`]'s:
    /// it is written once every stream is restated, so an error or a quit in
    /// between leaves the index "not current" and the next run restates again.
    pub async fn restate_languages(&self, languages: Vec<String>) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                let keep = serde_json::to_string(&languages)
                    .map_err(|e| DomainError::Invalid(format!("languages: {e}")))?;
                tx.execute(
                    "DELETE FROM symbol WHERE language NOT IN (SELECT value FROM json_each(?1))",
                    [&keep],
                )
                .map_err(map_sql_err)?;
                tx.execute(
                    "DELETE FROM code_relation WHERE language NOT IN (SELECT value FROM json_each(?1))",
                    [&keep],
                )
                .map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }

    /// Record `fingerprint` as the language set the index now holds.
    pub async fn mark_languages_indexed(&self, fingerprint: String) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO symbol_index_state (id, languages) VALUES (1, ?1)
                     ON CONFLICT (id) DO UPDATE SET languages = excluded.languages",
                    [&fingerprint],
                )
                .map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }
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

    /// Restating the languages drops the symbols of a language no longer
    /// in the set and records the set's fingerprint.
    #[tokio::test]
    async fn restating_the_languages_drops_the_others_and_records_the_set() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        let store = SqliteSymbolStore::new(db.clone());
        assert_eq!(store.indexed_languages().await.unwrap(), None);
        let file = |path: &str, language: &str| FileSymbols {
            path: path.into(),
            language: language.into(),
            rows: Some(vec![row("Widget::value", 10)]),
            relations: Vec::new(),
        };
        store
            .record(
                1,
                7,
                vec![file("a.py", "python"), file("b.rs", "rust")],
                SymbolCapture::default(),
            )
            .await
            .unwrap();
        store.restate_languages(vec!["rust".into()]).await.unwrap();
        assert_eq!(
            store.indexed_languages().await.unwrap(),
            None,
            "restating alone doesn't say the index is current"
        );
        store.mark_languages_indexed("f1".into()).await.unwrap();
        let paths: Vec<String> = db
            .call(|c| {
                let mut st = c.prepare("SELECT path FROM symbol ORDER BY path")?;
                let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>();
                rows
            })
            .await
            .unwrap();
        assert_eq!(paths, vec!["b.rs".to_string()]);
        assert_eq!(
            store.indexed_languages().await.unwrap().as_deref(),
            Some("f1")
        );
        store.restate_languages(vec![]).await.unwrap();
        store.mark_languages_indexed("f2".into()).await.unwrap();
        assert!(store.is_empty().await.unwrap());
        assert_eq!(
            store.indexed_languages().await.unwrap().as_deref(),
            Some("f2")
        );
    }

    /// A file's rows are restated whole, each under its rev-less ref; the
    /// same symbol in two streams is a row in each.
    #[tokio::test]
    async fn a_files_symbols_are_restated_under_their_refs_per_stream() {
        let db = Database::in_memory();
        stream(&db, 1).await;
        stream(&db, 2).await;
        let store = SqliteSymbolStore::new(db.clone());
        assert!(store.is_empty().await.unwrap());
        let file = |rows| FileSymbols {
            path: "README.md/w.py".into(),
            language: "python".into(),
            rows,
            relations: Vec::new(),
        };
        for (stream, snap) in [(1, 7), (2, 8)] {
            store
                .record(
                    stream,
                    snap,
                    vec![file(Some(vec![
                        row("Widget::value", 10),
                        row("Widget::value~2", 20),
                    ]))],
                    SymbolCapture::default(),
                )
                .await
                .unwrap();
        }
        store
            .record(
                1,
                9,
                vec![file(Some(vec![row("Widget::spin", 30)]))],
                SymbolCapture {
                    files_collected: 1,
                    files_failed: 0,
                },
            )
            .await
            .unwrap();
        let refs: Vec<(i64, String, i64)> = db
            .call(|c| {
                let mut stmt = c.prepare(
                    "SELECT stream_id, uri, snapshot_id FROM symbol ORDER BY stream_id, line",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>();
                rows
            })
            .await
            .unwrap();
        assert_eq!(
            refs,
            vec![
                (
                    1,
                    "oxplow:oxplow/symbol?path=README.md/w.py&symbol=Widget::spin".into(),
                    9
                ),
                (
                    2,
                    "oxplow:oxplow/symbol?path=README.md/w.py&symbol=Widget::value".into(),
                    8
                ),
                (
                    2,
                    "oxplow:oxplow/symbol?path=README.md/w.py&symbol=Widget::value~2".into(),
                    8
                ),
            ]
        );
        assert!(!store.is_empty().await.unwrap());
    }
}
