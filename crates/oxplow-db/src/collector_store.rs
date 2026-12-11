//! Storage for extension-declared sources: each entity's rows in a
//! prefixed table (`ext__<namespace>__<entity>`) exposed through its
//! semantic-layer view (`v_<namespace>_<entity>`), plus per-source run
//! state. The data is a re-syncable cache: every successful run replaces
//! it, and a changed column set just rebuilds the table.
//!
//! Oxplow does all the writing from the declared schema; no
//! extension-provided SQL runs here. See `.context/semantic-layer.md`.

use oxplow_domain::DomainError;
use serde::{Deserialize, Serialize};

use rusqlite::{params, OptionalExtension};

use crate::database::{map_sql_err, ts_to_string};
use crate::semantic_layer::SqlCell;
use crate::Database;

/// SQLite storage class for a declared column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredType {
    Text,
    Integer,
    Real,
}

impl StoredType {
    pub fn sql(self) -> &'static str {
        match self {
            StoredType::Text => "TEXT",
            StoredType::Integer => "INTEGER",
            StoredType::Real => "REAL",
        }
    }
}

/// The table/view shape for one entity, and what documents it.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityTable {
    /// The extension that declares it, which owns its table and view.
    pub extension: String,
    /// Its manifest's `namespace:`, which names them: extensions sharing
    /// one share its names.
    pub namespace: String,
    pub entity: String,
    /// `v_<namespace>_<entity>`.
    pub view: String,
    pub key: String,
    /// What the entity is, for the catalog (`v_dataset.description`).
    pub description: String,
    pub columns: Vec<EntityColumn>,
    /// A collector that reads repo files writes it: its rows are
    /// file-derived (`dataset.file_origin`).
    pub from_files: bool,
}

/// One column of an entity: stored as `stored`, documented by `doc` (its
/// contract in `v_field`).
#[derive(Debug, Clone, PartialEq)]
pub struct EntityColumn {
    pub name: String,
    pub stored: StoredType,
    pub doc: String,
}

/// How one entity's rows land in a run.
#[derive(Debug, Clone, PartialEq)]
pub enum EntityWrite {
    /// These rows are the entity now.
    Replace(Vec<Vec<SqlCell>>),
    /// Add or update these rows by key, and remove the `deleted` keys.
    Upsert {
        rows: Vec<Vec<SqlCell>>,
        deleted: Vec<SqlCell>,
    },
}

/// Last run and successful checkpoint of one collector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CollectorRun {
    /// The collector's namespace.
    pub owner: String,
    pub id: String,
    pub outcome: String,
    pub last_run_at: String,
    pub error: Option<String>,
    /// Row counts per entity from the last successful run.
    #[specta(type = std::collections::BTreeMap<String, oxplow_domain::JsNumber>)]
    pub row_counts: std::collections::BTreeMap<String, i64>,
    /// The checkpoint the last successful run returned (opaque).
    #[specta(type = Option<oxplow_domain::Json>)]
    pub cursor: Option<serde_json::Value>,
    /// The seq of the last trigger event it ran for.
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub last_event_id: Option<i64>,
    /// The last finished run (`contribution_run.run_id`).
    #[serde(default)]
    pub run_id: Option<String>,
}

/// What one collector run observed. A failed or skipped run advances the
/// trigger checkpoint while retaining the last successful cursor and counts.
#[derive(Debug, Default)]
pub struct CollectorObservation {
    pub row_counts: std::collections::BTreeMap<String, i64>,
    pub cursor: Option<serde_json::Value>,
    pub last_event_id: Option<i64>,
    /// Report parsing supplies elapsed time but no usage measurements.
    pub unmeasured_cost: bool,
}

#[derive(Clone)]
pub struct SqliteCollectorStore {
    db: Database,
}

impl SqliteCollectorStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Replace every entity's rows for one source run (the all-`replace`
    /// form of [`Self::write_rows`]).
    pub async fn replace_rows(
        &self,
        entities: Vec<(EntityTable, Vec<Vec<SqlCell>>)>,
    ) -> Result<(), DomainError> {
        self.write_rows(
            entities
                .into_iter()
                .map(|(t, rows)| (t, EntityWrite::Replace(rows)))
                .collect(),
        )
        .await
        .map(|_| ())
    }

    /// Write one run's entities, atomically: on any error nothing
    /// changes. Returns each entity's row count afterwards, in order.
    pub async fn write_rows(
        &self,
        entities: Vec<(EntityTable, EntityWrite)>,
    ) -> Result<Vec<i64>, DomainError> {
        self.db
            .transaction(move |tx| write_rows_tx(tx, &entities))
            .await
    }

    /// Record a collector run's outcome. A failed run keeps the last good
    /// counts and checkpoint; `last_event_id` only moves forward.
    pub async fn record_run(
        &self,
        run: oxplow_domain::run::RunContext,
        outcome: oxplow_domain::run::Outcome,
        error: Option<String>,
        observation: CollectorObservation,
    ) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                record_run_in(tx, &run, outcome, error.as_deref(), &observation, None)
            })
            .await
    }

    /// One collector's last run, if it has run.
    pub async fn run_of(&self, owner: &str, id: &str) -> Result<Option<CollectorRun>, DomainError> {
        let (owner, id) = (owner.to_string(), id.to_string());
        self.db
            .call(move |conn| {
                let mut st = conn.prepare(&format!("{RUN_SELECT} WHERE owner = ?1 AND id = ?2"))?;
                let mut rows = st.query_map([&owner, &id], run_row)?;
                rows.next().transpose()
            })
            .await
    }

    pub async fn list_runs(&self) -> Result<Vec<CollectorRun>, DomainError> {
        self.db
            .call(|conn| {
                let mut st = conn.prepare(&format!("{RUN_SELECT} ORDER BY owner, id"))?;
                let rows = st.query_map([], run_row)?;
                rows.collect()
            })
            .await
    }

    /// Defer `owner`/`id`'s run over `stream` (`None`: a run of no one
    /// stream) to event `seq`: the latest event wins, `since` stays the first
    /// deferral, `touched` is `now`.
    pub async fn mark_pending(
        &self,
        owner: &str,
        id: &str,
        stream: Option<i64>,
        seq: i64,
        now: &str,
    ) -> Result<(), DomainError> {
        let (owner, id, now) = (owner.to_string(), id.to_string(), now.to_string());
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO pending_run (owner, id, event_seq, since, touched, stream_id)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5)
                     ON CONFLICT (owner, id, ifnull(stream_id, 0)) DO UPDATE SET
                       event_seq = max(pending_run.event_seq, excluded.event_seq),
                       touched = excluded.touched",
                    rusqlite::params![owner, id, seq, now, stream],
                )
                .map_err(map_sql_err)
                .map(|_| ())
            })
            .await
    }

    /// Every deferred run, oldest first.
    pub async fn list_pending(&self) -> Result<Vec<PendingRun>, DomainError> {
        self.db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT owner, id, event_seq, since, touched, stream_id FROM pending_run
                         ORDER BY since, owner, id, stream_id",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(PendingRun {
                            owner: r.get(0)?,
                            id: r.get(1)?,
                            event_seq: r.get(2)?,
                            since: r.get(3)?,
                            touched: r.get(4)?,
                            stream_id: r.get(5)?,
                        })
                    })
                    .map_err(map_sql_err)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql_err)
            })
            .await
    }

    /// Clear `owner`/`id`'s deferral over `stream` once its run for event `seq` is done —
    /// unless a newer event deferred it again meanwhile. Whether it cleared.
    pub async fn clear_pending(
        &self,
        owner: &str,
        id: &str,
        stream: Option<i64>,
        seq: i64,
    ) -> Result<bool, DomainError> {
        let (owner, id) = (owner.to_string(), id.to_string());
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "DELETE FROM pending_run
                      WHERE owner = ?1 AND id = ?2 AND event_seq <= ?3 AND stream_id IS ?4",
                    rusqlite::params![owner, id, seq, stream],
                )
                .map_err(map_sql_err)
                .map(|n| n > 0)
            })
            .await
    }

    /// Drop every table, view and state row an extension owns.
    pub async fn drop_extension(&self, extension: &str) -> Result<(), DomainError> {
        if !is_ext_name(extension) {
            return Err(DomainError::Invalid(format!(
                "bad extension name `{extension}`"
            )));
        }
        let ext = extension.to_string();
        self.db
            .transaction(move |tx| {
                let names = |sql: &str, param: &str| -> Result<Vec<String>, DomainError> {
                    let mut st = tx.prepare(sql).map_err(map_sql_err)?;
                    let rows = st
                        .query_map([param], |r| r.get::<_, String>(0))
                        .map_err(map_sql_err)?;
                    rows.collect::<rusqlite::Result<_>>().map_err(map_sql_err)
                };
                // Its entities' tables: each view's `source` input in the
                // registry. Never by name prefix: extensions share a
                // namespace, and with it the `ext__<namespace>__` prefix.
                for table in names(
                    "SELECT i.input FROM dataset d JOIN dataset_input i ON i.view = d.view
                      WHERE d.owner = ?1 AND d.kind = 'entity' AND i.kind = 'source'
                        AND substr(i.input, 1, 5) = 'ext__'",
                    &ext,
                )? {
                    tx.execute_batch(&format!("DROP TABLE IF EXISTS {}", quote(&table)))
                        .map_err(map_sql_err)?;
                }
                // Its views, from the registry: entities and SQL datasets alike.
                for view in names("SELECT view FROM dataset WHERE owner = ?1", &ext)? {
                    tx.execute_batch(&format!("DROP VIEW IF EXISTS {}", quote(&view)))
                        .map_err(map_sql_err)?;
                }
                tx.execute("DELETE FROM dataset WHERE owner = ?1", [&ext])
                    .map_err(map_sql_err)?;
                tx.execute(
                    "DELETE FROM collector_checkpoint WHERE last_run_id IN (
                        SELECT run_id FROM contribution_run WHERE extension = ?1 AND kind = 'collector'
                    )",
                    [&ext],
                ).map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }
}

/// Write entities on a caller's transaction (a collector run commits its
/// rows, its run state and its `collector.synced` event together).
/// Returns each entity's row count afterwards, in order.
pub fn write_rows_tx(
    tx: &rusqlite::Transaction<'_>,
    entities: &[(EntityTable, EntityWrite)],
) -> Result<Vec<i64>, DomainError> {
    for (t, _) in entities {
        validate_table(t)?;
    }
    let mut counts = Vec::with_capacity(entities.len());
    for (t, write) in entities {
        write_entity(tx, t, write)?;
        counts.push(
            tx.query_row(
                &format!("SELECT count(*) FROM {}", quote(&table_name(t))),
                [],
                |r| r.get(0),
            )
            .map_err(map_sql_err)?,
        );
    }
    Ok(counts)
}

/// Create each entity in `entities` that has no view yet, empty — what a
/// declared entity is before its collector first runs. One that exists is
/// left exactly as it is: its rows are the collector's.
pub fn ensure_entities_tx(
    tx: &rusqlite::Transaction<'_>,
    entities: &[EntityTable],
) -> Result<(), DomainError> {
    for t in entities {
        validate_table(t)?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = ?1)",
                [&t.view],
                |r| r.get(0),
            )
            .map_err(map_sql_err)?;
        if !exists {
            write_entity(tx, t, &EntityWrite::Replace(Vec::new()))?;
        }
    }
    Ok(())
}

const RUN_SELECT: &str = "SELECT owner, id, r.outcome, r.finished_at, r.error, p.row_counts_json,
            p.cursor_json, p.last_event_id, p.last_run_id
     FROM collector_checkpoint p JOIN contribution_run r ON r.run_id = p.last_run_id";

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CollectorRun> {
    let counts: String = r.get(5)?;
    let cursor: Option<String> = r.get(6)?;
    Ok(CollectorRun {
        owner: r.get(0)?,
        id: r.get(1)?,
        outcome: r.get(2)?,
        last_run_at: r.get(3)?,
        error: r.get(4)?,
        row_counts: serde_json::from_str(&counts).unwrap_or_default(),
        cursor: cursor.and_then(|c| serde_json::from_str(&c).ok()),
        last_event_id: r.get(7)?,
        run_id: r.get(8)?,
    })
}

/// Begin a collector run without advancing its last finished checkpoint.
pub fn begin_run_in(
    tx: &rusqlite::Transaction<'_>,
    run: &oxplow_domain::run::RunContext,
) -> Result<(), DomainError> {
    let contribution = run
        .contribution_ref()
        .filter(|r| r.id.kind == oxplow_domain::contribution::ContributionKind::Collector)
        .ok_or_else(|| DomainError::Invariant("collector run needs a collector identity".into()))?;
    crate::contribution_run_store::begin_tx(tx, run)?;
    tx.execute(
        "INSERT INTO collector_run (run_id, owner, id) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            run.run().as_str(),
            contribution.id.namespace,
            contribution.id.local
        ],
    )
    .map(|_| ())
    .map_err(map_sql_err)
}

/// Write the run, its per-run detail and the collector's checkpoint on the
/// transaction that commits its data and event.
pub fn record_run_in(
    tx: &rusqlite::Transaction<'_>,
    run: &oxplow_domain::run::RunContext,
    outcome: oxplow_domain::run::Outcome,
    error: Option<&str>,
    observation: &CollectorObservation,
    vocabulary: Option<&oxplow_domain::vocabulary::Vocabulary>,
) -> Result<(), DomainError> {
    use oxplow_domain::{contribution::ContributionKind, run::Outcome};

    let contribution = run
        .contribution_ref()
        .filter(|r| r.id.kind == ContributionKind::Collector)
        .ok_or_else(|| DomainError::Invariant("collector run needs a collector identity".into()))?;
    crate::contribution_run_store::record_tx(tx, run, outcome, error)?;
    let run_id = run.run().as_str();
    if observation.unmeasured_cost {
        tx.execute(
            "UPDATE contribution_run SET cpu_ms = NULL, peak_bytes = NULL, ai_calls = NULL WHERE run_id = ?1",
            [run_id],
        ).map_err(map_sql_err)?;
    }
    let owner = &contribution.id.namespace;
    let id = &contribution.id.local;
    let counts = serde_json::to_string(&observation.row_counts).expect("row counts serialize");
    let good = outcome == Outcome::Ok;
    tx.execute(
        "INSERT INTO collector_run (run_id, owner, id, row_counts_json) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![run_id, owner, id, counts],
    )
    .map_err(map_sql_err)?;
    let cursor = observation
        .cursor
        .as_ref()
        .map(serde_json::Value::to_string);
    tx.execute(
        "INSERT INTO collector_checkpoint (owner, id, last_run_id, row_counts_json, cursor_json, last_event_id)
         VALUES (?1, ?2, ?3, CASE WHEN ?7 THEN ?4 ELSE '{}' END, CASE WHEN ?7 THEN ?5 END, ?6)
         ON CONFLICT (owner, id) DO UPDATE SET
           last_run_id = excluded.last_run_id,
           row_counts_json = CASE WHEN ?7 THEN excluded.row_counts_json ELSE collector_checkpoint.row_counts_json END,
           cursor_json = coalesce(excluded.cursor_json, collector_checkpoint.cursor_json),
           last_event_id = coalesce(max(excluded.last_event_id, collector_checkpoint.last_event_id),
                                    excluded.last_event_id, collector_checkpoint.last_event_id)",
        rusqlite::params![owner, id, run_id, counts, cursor, observation.last_event_id, good],
    )
    .map_err(map_sql_err)?;
    // A run oxplow itself couldn't do isn't the collector's failure.
    if let Some(vocabulary) = vocabulary.filter(|_| run.oxplows_failure().is_none()) {
        let key = crate::ContributionKey {
            namespace: owner.clone(),
            contribution: id.clone(),
            kind: "collector",
        };
        crate::contribution_health_store::record_completion_tx(
            tx,
            vocabulary,
            &key,
            outcome,
            error,
            Some(run.elapsed().as_secs_f64() * 1000.0),
        )?;
    }
    Ok(())
}

/// A collector run deferred by its trigger's pacing (`v_pending_run`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRun {
    pub owner: String,
    pub id: String,
    /// The stream it'll run over; `None` for a run of no one stream.
    pub stream_id: Option<i64>,
    /// The latest triggering event it'll run for.
    pub event_seq: i64,
    /// When it was first deferred.
    pub since: String,
    /// When a triggering event last arrived.
    pub touched: String,
}

/// `ext__<namespace>__<entity>`, dashes as underscores.
fn table_name(t: &EntityTable) -> String {
    format!(
        "ext__{}__{}",
        oxplow_domain::contribution::extension_namespace(&t.namespace),
        t.entity
    )
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(ch) if ch.is_ascii_lowercase())
        && c.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn is_ext_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Defense in depth: everything that becomes an identifier is checked
/// here even though the declaration parser already validated it.
fn validate_table(t: &EntityTable) -> Result<(), DomainError> {
    let bad = |m: String| Err(DomainError::Invalid(m));
    if !is_ext_name(&t.extension)
        || !is_ident(&oxplow_domain::contribution::extension_namespace(
            &t.namespace,
        ))
        || !is_ident(&t.entity)
    {
        return bad(format!(
            "bad extension/namespace/entity name `{}`/`{}`/`{}`",
            t.extension, t.namespace, t.entity
        ));
    }
    if t.view
        != format!(
            "v_{}_{}",
            oxplow_domain::contribution::extension_namespace(&t.namespace),
            t.entity
        )
    {
        return bad(format!("view `{}` doesn't match its entity", t.view));
    }
    if t.columns.is_empty() || t.columns.iter().any(|c| !is_ident(&c.name)) {
        return bad(format!("entity `{}` has an invalid column name", t.entity));
    }
    if !t.columns.iter().any(|c| c.name == t.key) {
        return bad(format!(
            "entity `{}`: key `{}` isn't a column",
            t.entity, t.key
        ));
    }
    Ok(())
}

/// Record an entity view as its extension's dataset: owner, how it's made
/// (`entity`), its description, the table it reads, and its columns with
/// their docs as its contract. It follows the extension's declaration, so
/// a changed one replaces it; an unchanged one writes nothing.
fn register_entity(
    tx: &rusqlite::Transaction<'_>,
    t: &EntityTable,
    table: &str,
    select: &str,
) -> Result<(), DomainError> {
    let contract = serde_json::to_string(
        &t.columns
            .iter()
            .map(|c| serde_json::json!({ "name": c.name, "type": c.stored.sql(), "doc": c.doc }))
            .collect::<Vec<_>>(),
    )
    .map_err(|e| DomainError::Invalid(e.to_string()))?;
    let file_origin = t.from_files.then(|| t.extension.clone());
    let current: Option<(String, String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT m.description, m.sql, c.columns_json, m.file_origin FROM dataset m
             LEFT JOIN dataset_contract c ON c.view = m.view AND c.version = m.version
             WHERE m.view = ?1",
            [&t.view],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    if current.as_ref()
        == Some(&(
            t.description.clone(),
            select.to_string(),
            Some(contract.clone()),
            file_origin.clone(),
        ))
    {
        return Ok(());
    }
    let now = ts_to_string(oxplow_domain::Timestamp::now());
    tx.execute(
        "INSERT INTO dataset (view, name, owner, version, description, sql, compiled_at, kind,
                              file_origin)
         VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, 'entity', ?7)
         ON CONFLICT (view) DO UPDATE SET description = excluded.description,
             sql = excluded.sql, compiled_at = excluded.compiled_at,
             file_origin = excluded.file_origin",
        params![
            t.view,
            t.entity,
            t.extension,
            t.description,
            select,
            now,
            file_origin
        ],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        "INSERT INTO dataset_contract (view, version, columns_json, recorded_at)
         VALUES (?1, 1, ?2, ?3)
         ON CONFLICT (view, version) DO UPDATE SET columns_json = excluded.columns_json,
             recorded_at = excluded.recorded_at",
        params![t.view, contract, now],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        "INSERT OR IGNORE INTO dataset_input (view, input, kind) VALUES (?1, ?2, 'source')",
        params![t.view, table],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

/// (Re)create the view when it's new or the declared shape changed (the
/// table too, for a new shape), then write the rows.
fn write_entity(
    tx: &rusqlite::Transaction<'_>,
    t: &EntityTable,
    write: &EntityWrite,
) -> Result<(), DomainError> {
    let (rows, deleted) = match write {
        EntityWrite::Replace(rows) => (rows, None),
        EntityWrite::Upsert { rows, deleted } => (rows, Some(deleted)),
    };
    let table = table_name(t);
    // The registry says who owns a view (P4.9): only this extension's own
    // entity may be replaced; any other view by that name is refused.
    let owner: Option<(String, String)> = tx
        .query_row(
            "SELECT owner, kind FROM dataset WHERE view = ?1",
            [&t.view],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    let view_exists: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = ?1)",
            [&t.view],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    match &owner {
        Some((o, kind)) if o == &t.extension && kind == "entity" => {}
        Some((o, _)) => {
            return Err(DomainError::Invalid(format!(
                "`{}` belongs to `{o}`; rename the entity",
                t.view
            )))
        }
        None if view_exists => {
            return Err(DomainError::Invalid(format!(
                "`{}` is already defined; rename the entity",
                t.view
            )))
        }
        None => {}
    }
    let current: Vec<(String, String, i64)> = {
        let mut st = tx
            .prepare(&format!("PRAGMA table_info({})", quote(&table)))
            .map_err(map_sql_err)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(map_sql_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(map_sql_err)?
    };
    let wanted: Vec<(String, String, i64)> = t
        .columns
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                c.stored.sql().to_string(),
                i64::from(c.name == t.key),
            )
        })
        .collect();
    let names = t
        .columns
        .iter()
        .map(|c| quote(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let select = format!("SELECT {names} FROM {}", quote(&table));
    let registered = owner.is_some() && view_exists;
    if current != wanted || !registered {
        let cols = t
            .columns
            .iter()
            .map(|c| format!("{} {}", quote(&c.name), c.stored.sql()))
            .collect::<Vec<_>>()
            .join(", ");
        tx.execute_batch(&format!("DROP VIEW IF EXISTS {}", quote(&t.view)))
            .map_err(map_sql_err)?;
        if current != wanted {
            // The shape changed: the stored rows go with it.
            tx.execute_batch(&format!(
                "DROP TABLE IF EXISTS {table};
                 CREATE TABLE {table} ({cols}, PRIMARY KEY ({key}));",
                table = quote(&table),
                key = quote(&t.key),
            ))
            .map_err(map_sql_err)?;
        }
        tx.execute_batch(&format!("CREATE VIEW {} AS {select}", quote(&t.view)))
            .map_err(map_sql_err)?;
    }
    register_entity(tx, t, &table, &select)?;
    match deleted {
        // Replace: the run's rows are the whole entity.
        None => tx
            .execute_batch(&format!("DELETE FROM {}", quote(&table)))
            .map_err(map_sql_err)?,
        Some(keys) => {
            let mut del = tx
                .prepare(&format!(
                    "DELETE FROM {} WHERE {} = ?1",
                    quote(&table),
                    quote(&t.key)
                ))
                .map_err(map_sql_err)?;
            for k in keys {
                del.execute([k.to_sql()]).map_err(map_sql_err)?;
            }
        }
    }
    let placeholders = (1..=t.columns.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut ins = tx
        .prepare(&format!(
            "INSERT OR REPLACE INTO {} VALUES ({placeholders})",
            quote(&table)
        ))
        .map_err(map_sql_err)?;
    for (i, row) in rows.iter().enumerate() {
        if row.len() != t.columns.len() {
            return Err(DomainError::Invalid(format!(
                "entity `{}` row {i} has {} values, expected {}",
                t.entity,
                row.len(),
                t.columns.len()
            )));
        }
        let vals: Vec<rusqlite::types::Value> = row.iter().map(SqlCell::to_sql).collect();
        ins.execute(rusqlite::params_from_iter(vals.iter()))
            .map_err(map_sql_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SemanticLayer;
    use serde_json::json;

    fn pr_table(cols: &[(&str, StoredType)]) -> EntityTable {
        EntityTable {
            from_files: false,
            extension: "my-gh".into(),
            namespace: "my_gh".into(),
            entity: "pr".into(),
            view: "v_my_gh_pr".into(),
            key: "number".into(),
            description: "A pull request.".into(),
            columns: cols
                .iter()
                .map(|(n, t)| EntityColumn {
                    name: n.to_string(),
                    stored: *t,
                    doc: format!("{n} doc"),
                })
                .collect(),
        }
    }

    fn rows(v: serde_json::Value) -> Vec<Vec<SqlCell>> {
        serde_json::from_value(v).unwrap()
    }

    async fn registered(db: &Database) -> Vec<(String, String, String, String)> {
        db.read(|tx| {
            let mut st = tx
                .prepare(
                    "SELECT m.view, m.owner, m.kind, coalesce(group_concat(i.input), '')
                     FROM dataset m LEFT JOIN dataset_input i ON i.view = m.view
                     WHERE m.owner <> 'core' GROUP BY m.view ORDER BY m.view",
                )
                .map_err(map_sql_err)?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map_err(map_sql_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(map_sql_err)?;
            Ok(rows)
        })
        .await
        .unwrap()
    }

    /// P4.9: an entity view is a dataset its extension owns — in the
    /// registry with its table as input, so lineage and subscriptions see
    /// it; kept across the open that recompiles the SQL datasets; gone with
    /// its extension. Another extension, or a core view, can't take the name.
    #[tokio::test]
    async fn an_entity_view_is_a_dataset_its_extension_owns() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let t = pr_table(&[("number", StoredType::Integer), ("title", StoredType::Text)]);
        store
            .replace_rows(vec![(t.clone(), rows(json!([[1, "one"]])))])
            .await
            .unwrap();
        assert_eq!(
            registered(&db).await,
            vec![(
                "v_my_gh_pr".to_string(),
                "my-gh".to_string(),
                "entity".to_string(),
                "ext__my_gh__pr".to_string()
            )]
        );
        // A second extension whose view name would collide.
        let other = EntityTable {
            from_files: false,
            extension: "my".into(),
            namespace: "my".into(),
            entity: "gh_pr".into(),
            view: "v_my_gh_pr".into(),
            key: "number".into(),
            description: String::new(),
            columns: vec![EntityColumn {
                name: "number".into(),
                stored: StoredType::Integer,
                doc: String::new(),
            }],
        };
        let err = store
            .replace_rows(vec![(other, rows(json!([[1]])))])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("belongs to `my-gh`"), "{err}");
        // A core dataset's view.
        let core = EntityTable {
            from_files: false,
            extension: "turn".into(),
            namespace: "turn".into(),
            entity: "file".into(),
            view: "v_turn_file".into(),
            key: "path".into(),
            description: String::new(),
            columns: vec![EntityColumn {
                name: "path".into(),
                stored: StoredType::Text,
                doc: String::new(),
            }],
        };
        let err = store
            .replace_rows(vec![(core, rows(json!([["a"]])))])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("belongs to `core`"), "{err}");
        // Its contract is the declared columns, docs included: the catalog
        // (`v_field`) documents it like any dataset.
        let columns: Vec<(String, String, String)> = db
            .read(|tx| {
                let mut st = tx
                    .prepare(
                        "SELECT c.name, c.sql_type, c.doc FROM v_field c
                         WHERE c.view = 'v_my_gh_pr' ORDER BY c.position",
                    )
                    .map_err(map_sql_err)?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(map_sql_err)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql_err)?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(
            columns,
            vec![
                (
                    "number".to_string(),
                    "INTEGER".to_string(),
                    "number doc".to_string()
                ),
                (
                    "title".to_string(),
                    "TEXT".to_string(),
                    "title doc".to_string()
                ),
            ]
        );
        // The open that recompiles datasets keeps it.
        db.call_mut(|conn| {
            crate::datasets::drop_all(conn)?;
            crate::datasets::compile_core(conn)
        })
        .await
        .unwrap();
        let sl = SemanticLayer::new(db.clone());
        assert!(sl
            .query_sql("SELECT * FROM v_my_gh_pr", vec![], None)
            .await
            .is_ok());
        store.drop_extension("my-gh").await.unwrap();
        assert!(registered(&db).await.is_empty());
    }

    #[tokio::test]
    async fn a_pending_run_keeps_its_latest_event_and_clears_only_for_it() {
        // A deferred collector run is recorded pending with the
        // latest event it'll run for; clearing it for an older event (one
        // a newer arrived after) leaves it pending.
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        store
            .mark_pending("project", "repo.a", None, 5, "2026-10-06T00:00:00.000000Z")
            .await
            .unwrap();
        store
            .mark_pending("project", "repo.a", None, 9, "2026-10-06T00:00:10.000000Z")
            .await
            .unwrap();
        let pending = store.list_pending().await.unwrap();
        assert_eq!(pending.len(), 1);
        let p = &pending[0];
        assert_eq!(
            (p.owner.as_str(), p.id.as_str(), p.event_seq),
            ("project", "repo.a", 9)
        );
        assert_eq!(
            p.since, "2026-10-06T00:00:00.000000Z",
            "since stays the first deferral"
        );
        assert_eq!(p.touched, "2026-10-06T00:00:10.000000Z");
        assert!(!store
            .clear_pending("project", "repo.a", None, 5)
            .await
            .unwrap());
        assert_eq!(store.list_pending().await.unwrap().len(), 1);
        assert!(store
            .clear_pending("project", "repo.a", None, 9)
            .await
            .unwrap());
        assert!(store.list_pending().await.unwrap().is_empty());
        let rows = db
            .read(|c| {
                c.query_row("SELECT count(*) FROM v_pending_run", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(crate::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn upsert_adds_updates_and_tombstones_by_key() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        let t = pr_table(&[("number", StoredType::Integer), ("title", StoredType::Text)]);
        let counts = store
            .write_rows(vec![(
                t.clone(),
                EntityWrite::Replace(rows(json!([[1, "one"], [2, "two"]]))),
            )])
            .await
            .unwrap();
        assert_eq!(counts, vec![2]);
        let counts = store
            .write_rows(vec![(
                t,
                EntityWrite::Upsert {
                    rows: rows(json!([[2, "TWO"], [3, "three"]])),
                    deleted: vec![SqlCell::Int(1)],
                },
            )])
            .await
            .unwrap();
        assert_eq!(counts, vec![2]);
        let out = sl
            .query_sql(
                "SELECT number, title FROM v_my_gh_pr ORDER BY number",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([[2, "TWO"], [3, "three"]])
        );
    }

    #[tokio::test]
    async fn rows_are_queryable_through_the_view_and_replaced_on_each_run() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        let t = pr_table(&[("number", StoredType::Integer), ("title", StoredType::Text)]);

        store
            .replace_rows(vec![(t.clone(), rows(json!([[1, "one"], [2, "two"]])))])
            .await
            .unwrap();
        let out = sl
            .query_sql(
                "SELECT number, title FROM v_my_gh_pr ORDER BY number",
                vec![],
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&out.rows).unwrap(),
            json!([[1, "one"], [2, "two"]])
        );

        store
            .replace_rows(vec![(t, rows(json!([[3, "three"]])))])
            .await
            .unwrap();
        let out = sl
            .query_sql("SELECT number FROM v_my_gh_pr", vec![], None)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&out.rows).unwrap(), json!([[3]]));
    }

    #[tokio::test]
    async fn a_changed_column_set_rebuilds_the_table() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        store
            .replace_rows(vec![(
                pr_table(&[("number", StoredType::Integer)]),
                rows(json!([[1]])),
            )])
            .await
            .unwrap();
        let t2 = pr_table(&[
            ("number", StoredType::Integer),
            ("merged", StoredType::Integer),
        ]);
        store
            .replace_rows(vec![(t2, rows(json!([[1, 1]])))])
            .await
            .unwrap();
        let out = sl
            .query_sql("SELECT number, merged FROM v_my_gh_pr", vec![], None)
            .await
            .unwrap();
        assert_eq!(out.columns, vec!["number", "merged"]);
    }

    #[tokio::test]
    async fn a_failed_write_changes_nothing() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        let t = pr_table(&[("number", StoredType::Integer), ("title", StoredType::Text)]);
        store
            .replace_rows(vec![(t.clone(), rows(json!([[1, "one"]])))])
            .await
            .unwrap();
        // A row with the wrong arity fails the whole run.
        assert!(store
            .replace_rows(vec![(t, rows(json!([[2]])))])
            .await
            .is_err());
        let out = sl
            .query_sql("SELECT title FROM v_my_gh_pr", vec![], None)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&out.rows).unwrap(), json!([["one"]]));
    }

    #[tokio::test]
    async fn rejects_unsafe_identifiers() {
        let store = SqliteCollectorStore::new(Database::in_memory());
        let mut t = pr_table(&[("number", StoredType::Integer)]);
        t.columns[0].name = "x); DROP TABLE oxtask; --".into();
        assert!(matches!(
            store.replace_rows(vec![(t, vec![])]).await,
            Err(DomainError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn records_state_and_drops_an_extension() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        store
            .replace_rows(vec![(
                pr_table(&[("number", StoredType::Integer)]),
                rows(json!([[1]])),
            )])
            .await
            .unwrap();
        let mut counts = std::collections::BTreeMap::new();
        counts.insert("pr".to_string(), 1);
        use oxplow_domain::run::Outcome;
        let run = test_run("my-gh", "my_gh", "github");
        let state = CollectorObservation {
            row_counts: counts,
            ..CollectorObservation::default()
        };
        store
            .record_run(run.clone(), Outcome::Ok, None, state)
            .await
            .unwrap();
        let last = store.list_runs().await.unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].run_id.as_deref(), Some(run.run().as_str()));

        store.drop_extension("my-gh").await.unwrap();
        assert!(store.list_runs().await.unwrap().is_empty());
        assert!(sl
            .query_sql("SELECT * FROM v_my_gh_pr", vec![], None)
            .await
            .is_err());
    }

    /// A run oxplow itself couldn't run (its script worker didn't start)
    /// is recorded failed but isn't counted against the collector: three
    /// of them don't disable it. The collector's own failure still counts.
    #[tokio::test]
    async fn a_failure_of_oxplows_own_is_not_counted_against_the_collector() {
        use oxplow_domain::run::Outcome;
        let db = Database::in_memory();
        let failures = db
            .transaction(|tx| {
                let vocabulary = oxplow_domain::vocabulary::Vocabulary::core();
                let failed = |run: &oxplow_domain::run::RunContext| {
                    record_run_in(
                        tx,
                        run,
                        Outcome::Failed,
                        Some("couldn't start the script worker"),
                        &CollectorObservation::default(),
                        Some(&vocabulary),
                    )
                };
                for _ in 0..3 {
                    let run = test_run("oxtask", "oxtask", "tasks");
                    run.failed_in_oxplow("couldn't start the script worker");
                    failed(&run)?;
                }
                let count = |tx: &rusqlite::Transaction<'_>| {
                    tx.query_row(
                        "SELECT consecutive_failures FROM contribution_health
                          WHERE namespace = 'oxtask' AND contribution = 'tasks'",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(map_sql_err)
                };
                let before = count(tx)?;
                failed(&test_run("oxtask", "oxtask", "tasks"))?;
                Ok((before, count(tx)?))
            })
            .await
            .unwrap();
        assert_eq!(failures, (None, Some(1)));
    }

    /// P7.B3: a run keeps its checkpoint — the cursor and the last event
    /// it ran for. A failed run keeps the last good cursor and counts, and
    /// the last event never moves back.
    #[tokio::test]
    async fn run_state_keeps_a_cursor_and_last_event() {
        use oxplow_domain::run::Outcome;
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let observed = |count, cursor, event| CollectorObservation {
            row_counts: [("pr".to_string(), count)].into(),
            cursor: Some(json!({"since": cursor})),
            last_event_id: Some(event),
            ..CollectorObservation::default()
        };
        let run = || test_run("project", "project", "repo.scan");
        store
            .record_run(run(), Outcome::Ok, None, observed(3, "a", 7))
            .await
            .unwrap();
        store
            .record_run(
                run(),
                Outcome::Failed,
                Some("boom".into()),
                observed(0, "b", 5),
            )
            .await
            .unwrap();
        let got = store.run_of("project", "repo.scan").await.unwrap().unwrap();
        assert_eq!(got.outcome, "failed");
        assert_eq!(got.cursor, Some(json!({"since": "a"})));
        assert_eq!(got.last_event_id, Some(7));
        assert_eq!(got.error.as_deref(), Some("boom"));
        assert_eq!(got.row_counts, [("pr".to_string(), 3)].into());
        assert!(store.run_of("project", "other").await.unwrap().is_none());
        let rows = db
            .call(|c| {
                let mut stmt = c.prepare(
                    "SELECT r.outcome, c.run_id = p.last_run_id, c.row_counts_json
                 FROM collector_run c JOIN contribution_run r USING (run_id)
                 JOIN collector_checkpoint p USING (owner, id)
                 ORDER BY r.finished_at, r.run_id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            [
                ("ok".into(), false, json!({"pr": 3}).to_string()),
                ("failed".into(), true, json!({"pr": 0}).to_string())
            ]
        );
        let swept = db
            .transaction(|tx| {
                crate::event_retention::sweep_run_batch_tx(tx, "2099-02-01", "2099-01-01", 100)
            })
            .await
            .unwrap();
        assert_eq!(swept, (0, 1));
        let count = db
            .call(|c| {
                c.query_row("SELECT count(*) FROM collector_run", [], |r| {
                    r.get::<_, i64>(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    fn test_run(extension: &str, namespace: &str, id: &str) -> oxplow_domain::run::RunContext {
        use oxplow_domain::{
            contribution::{ContributionId, ContributionKind},
            run::{ContributionRef, Mode, RunContext},
            Actor,
        };
        RunContext::contribution(
            ContributionRef {
                id: ContributionId::new(namespace, ContributionKind::Collector, id),
                extension: extension.into(),
                version: None,
                generation: None,
                deployment: None,
            },
            Actor::System,
            Mode::External,
        )
    }

    /// `_` is a LIKE wildcard: dropping `gh` must leave `gh-extra`'s view
    /// (`ext__gh_extra__…`) alone.
    #[tokio::test]
    async fn dropping_an_extension_leaves_similar_names_alone() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db);
        let table = |extension: &str, view: &str| EntityTable {
            from_files: false,
            extension: extension.into(),
            namespace: extension.replace('-', "_"),
            view: view.into(),
            ..pr_table(&[("number", StoredType::Integer)])
        };
        store
            .replace_rows(vec![
                (table("gh", "v_gh_pr"), rows(json!([[1]]))),
                (table("gh-extra", "v_gh_extra_pr"), rows(json!([[2]]))),
            ])
            .await
            .unwrap();
        store.drop_extension("gh").await.unwrap();
        assert!(sl
            .query_sql("SELECT * FROM v_gh_pr", vec![], None)
            .await
            .is_err());
        let out = sl
            .query_sql("SELECT number FROM v_gh_extra_pr", vec![], None)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(out.rows).unwrap(), json!([[2]]));
    }

    /// Extensions share a namespace (everything oxplow ships is `oxplow`):
    /// an entity's table and view are named by it, and dropping one
    /// extension drops only its own entities.
    #[tokio::test]
    async fn dropping_an_extension_leaves_its_namespace_siblings_alone() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        let sl = SemanticLayer::new(db.clone());
        let table = |extension: &str, entity: &str| EntityTable {
            from_files: false,
            extension: extension.into(),
            namespace: "gh".into(),
            entity: entity.into(),
            view: format!("v_gh_{entity}"),
            ..pr_table(&[("number", StoredType::Integer)])
        };
        store
            .replace_rows(vec![
                (table("gh-prs", "pr"), rows(json!([[1]]))),
                (table("gh-issues", "issue"), rows(json!([[2]]))),
            ])
            .await
            .unwrap();
        assert_eq!(
            registered(&db).await,
            vec![
                (
                    "v_gh_issue".to_string(),
                    "gh-issues".to_string(),
                    "entity".to_string(),
                    "ext__gh__issue".to_string()
                ),
                (
                    "v_gh_pr".to_string(),
                    "gh-prs".to_string(),
                    "entity".to_string(),
                    "ext__gh__pr".to_string()
                ),
            ]
        );
        store.drop_extension("gh-prs").await.unwrap();
        assert!(sl
            .query_sql("SELECT * FROM v_gh_pr", vec![], None)
            .await
            .is_err());
        let out = sl
            .query_sql("SELECT number FROM v_gh_issue", vec![], None)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(out.rows).unwrap(), json!([[2]]));
    }

    #[tokio::test]
    async fn never_replaces_a_core_view() {
        let db = Database::in_memory();
        let store = SqliteCollectorStore::new(db.clone());
        // extension `agent` + entity `turn` would be
        // `v_agent_turn`, a core view.
        let t = EntityTable {
            from_files: false,
            extension: "agent".into(),
            namespace: "agent".into(),
            entity: "turn".into(),
            view: "v_agent_turn".into(),
            key: "id".into(),
            description: String::new(),
            columns: vec![EntityColumn {
                name: "id".into(),
                stored: StoredType::Integer,
                doc: String::new(),
            }],
        };
        let err = store.replace_rows(vec![(t, vec![])]).await.unwrap_err();
        assert!(
            matches!(err, DomainError::Invalid(ref m) if m.contains("belongs to `core`")),
            "{err:?}"
        );
        // The core view still works.
        SemanticLayer::new(db)
            .query_sql("SELECT prompt FROM v_agent_turn", vec![], None)
            .await
            .unwrap();
    }
}
