//! Durable atomic FACT layer — the inverted metric
//! substrate. Backs `V43__metric_facts.sql`:
//!   * [`Measure`] — the catalog of fact TYPES (what a collector may emit).
//!   * [`Dimension`] — the conformed-dimension catalog (cross-metric drill-across).
//!   * [`MetricCapture`] — the ONE context row (renamed from `metric_run`): all
//!     when/where/who/turn/trust metadata lives here, once.
//!   * [`NewFact`] / [`FactRow`] — the durable atomic measurement (folds the V38
//!     `metric_sample` + `metric_finding`). A fact holds ONLY the measurement +
//!     subject + reported finding metadata + dims; its context is reached through
//!     `capture_id` (NOT NULL). [`FactRow`] is the joined read view.
//!
//! Built additively beside `metric_store.rs`; producers and reads
//! move onto it, then a cleanup migration drops the old tables. Modeled on
//! `metric_store.rs` (sync work inside `Database::call`, raw integer ids).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use specta::Type;

use oxplow_domain::{AiContext, DomainError, Timestamp};

use crate::database::{map_sql_err, Database};
use crate::database::{string_to_ts, ts_to_string};

// Timestamp <-> canonical string helpers (mirror `metric_store.rs`; kept local so
// the fact layer doesn't couple to the old module that will be deleted).

fn ts_conv_err(e: DomainError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

// ---------------------------------------------------------------------------
// Measure (the catalog of fact types)
// ---------------------------------------------------------------------------

/// One row in the measure catalog — a kind of atomic fact a collector may emit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Measure {
    pub id: i64,
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    /// The grain's subject kind (`symbol` | `file` | `test` | `model` | …).
    pub subject_kind: Option<String>,
    /// `additive` | `semi-additive` | `non-additive` — additivity OVER TIME.
    pub temporal_semantics: String,
    /// `sum` | `last` | `first` | `avg` | `none` — how the series folds OVER
    /// TIME into one number; `None` is undeclared.
    pub fold: Option<String>,
    /// `complete` | `per-path` | `per-subject` (V54; per-subject V55) — what ONE capture restates. This is a SEPARATE AXIS from
    /// `temporal_semantics`: `complete` means a capture restates the whole
    /// population (a coverage report, an analysis run), so the temporal fold
    /// applies as-is; `per-path` restates only the paths in its snapshot (a
    /// tree gauge over a delta); `per-subject` restates only the subjects it
    /// emitted facts for (a test run — V55 moved test runs here). Partial
    /// scopes fold to the latest capture per key first — see
    /// `latest_tree_facts` / `latest_subject_facts`.
    pub capture_scope: String,
    /// `built-in` | `global` | `project`.
    pub scope: String,
    pub description: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Write-side input for [`SqliteFactStore::upsert_measure`].
#[derive(Debug, Clone, Serialize)]
pub struct NewMeasure {
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    pub subject_kind: Option<String>,
    pub temporal_semantics: String,
    /// See [`Measure::fold`].
    pub fold: Option<String>,
    /// `complete` | `per-path` — see [`Measure::capture_scope`].
    pub capture_scope: String,
    pub scope: String,
    pub description: Option<String>,
}

impl NewMeasure {
    /// A `semi-additive`, `complete`, `built-in` measure (snapshot-measure defaults
    /// — the common case for code metrics).
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            unit: None,
            subject_kind: None,
            temporal_semantics: "semi-additive".into(),
            fold: Some("last".into()),
            capture_scope: "complete".into(),
            scope: "built-in".into(),
            description: None,
        }
    }
}

const MEASURE_COLS: &str = "id, key, title, unit, subject_kind, temporal_semantics, \
     capture_scope, scope, description, created_at, updated_at, extension, fold";

/// How a scope is stored: an extension's `oxplow:oxplow/extension?name=<name>` is kept as
/// `scope = 'global'` plus the `extension` column (V84), because the scope
/// CHECK can't be widened without rebuilding tables whose rows facts
/// cascade from.
fn stored_scope(scope: &str) -> (String, Option<String>) {
    match oxplow_domain::uri::build::id_of(scope, oxplow_domain::uri::resources::EXTENSION) {
        Ok(name) => ("global".to_string(), Some(name)),
        Err(_) => (scope.to_string(), None),
    }
}

/// The inverse of [`stored_scope`].
fn read_scope(scope: String, extension: Option<String>) -> String {
    match extension {
        Some(name) => oxplow_domain::uri::build::extension_uri(&name),
        None => scope,
    }
}

fn row_to_measure(row: &rusqlite::Row<'_>) -> rusqlite::Result<Measure> {
    let created_at: String = row.get(9)?;
    let updated_at: String = row.get(10)?;
    Ok(Measure {
        id: row.get(0)?,
        key: row.get(1)?,
        title: row.get(2)?,
        unit: row.get(3)?,
        subject_kind: row.get(4)?,
        temporal_semantics: row.get(5)?,
        capture_scope: row.get(6)?,
        scope: read_scope(row.get(7)?, row.get(11)?),
        fold: row.get(12)?,
        description: row.get(8)?,
        created_at: string_to_ts(&created_at).map_err(ts_conv_err)?,
        updated_at: string_to_ts(&updated_at).map_err(ts_conv_err)?,
    })
}

// ---------------------------------------------------------------------------
// Dimension (the conformed-dimension catalog)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Dimension {
    pub key: String,
    pub label: String,
    /// `categorical` | `numeric` | `temporal` | `entity-ref`.
    pub value_type: String,
    pub subject_kind: Option<String>,
    pub vocabulary_json: Option<String>,
    pub scope: String,
    /// Whether a generated column + expression index exists on `fact` for this dim.
    pub promoted: bool,
    /// Set for an entity dimension: `{view, expr, join?}` (V88).
    pub entity_json: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewDimension {
    pub key: String,
    pub label: String,
    pub value_type: String,
    pub subject_kind: Option<String>,
    pub vocabulary_json: Option<String>,
    pub scope: String,
    /// This dim is part of the aggregate cube's GRAIN (`metric_cube.dims_key`
    /// buckets by every promoted dim a fact carries — V62/V64). Flipping it on
    /// is a cube REBUILD, gated on measured cardinality; see
    /// `.context/metrics.md`.
    pub promoted: bool,
    /// Set for an entity dimension: `{view, expr, join?}` (V88).
    pub entity_json: Option<String>,
    /// Guidance for an agent reading the dimension.
    pub ai_context: Option<AiContext>,
    /// One sentence saying what it slices by.
    pub description: Option<String>,
}

impl NewDimension {
    /// A `categorical`, `built-in` dimension.
    pub fn categorical(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            value_type: "categorical".into(),
            subject_kind: None,
            vocabulary_json: None,
            scope: "built-in".into(),
            promoted: false,
            entity_json: None,
            ai_context: None,
            description: None,
        }
    }
}

const DIM_COLS: &str = "key, label, value_type, subject_kind, vocabulary_json, scope, promoted, \
     entity_json, extension";

fn row_to_dimension(row: &rusqlite::Row<'_>) -> rusqlite::Result<Dimension> {
    Ok(Dimension {
        key: row.get(0)?,
        label: row.get(1)?,
        value_type: row.get(2)?,
        subject_kind: row.get(3)?,
        vocabulary_json: row.get(4)?,
        scope: read_scope(row.get(5)?, row.get(8)?),
        promoted: row.get::<_, i64>(6)? != 0,
        entity_json: row.get(7)?,
    })
}

// ---------------------------------------------------------------------------
// MetricSpec (the metric-as-a-spec catalog — the third catalog beside measure
// + dimension). A metric is NOT a stored sample stream; it is a spec computed
// over facts: a source measure + an aggregation + an optional filter/formula,
// plus read-time presentation (direction + thresholds + display kind).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MetricSpec {
    pub id: i64,
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    /// The measure whose facts this metric aggregates; `None` for a formula metric.
    pub source_measure: Option<String>,
    /// `count` | `count_distinct` | `sum` | `avg` | `min` | `max` | `last` | `p95`
    /// | `ratio` — how source facts combine WITHIN a capture.
    pub aggregation: String,
    /// Conjunctive fact predicate (min_value / severity / dim equality), JSON.
    pub filter_json: Option<String>,
    /// Derived-metric formula referencing other metric keys; `None` for a base.
    pub formula: Option<String>,
    /// The `expression:` it was written as (canonical): an aggregate with a
    /// filter, or a formula. `aggregation`, `filter_json` and `formula` are
    /// what it compiled to. `None` for an entity metric.
    pub expression: Option<String>,
    /// Conformed dims this metric may be sliced by (JSON array of dim keys).
    pub sliceable_dims_json: Option<String>,
    /// `higher-better` | `lower-better` | `neutral`.
    pub direction: String,
    pub target: Option<f64>,
    pub warn_at: Option<f64>,
    pub fail_at: Option<f64>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub language: Option<String>,
    /// `built-in` | `global` | `project`.
    pub scope: String,
    /// Read-time presentation: `gauge` | `findings` | `test` | `coverage` | `event`.
    pub display_kind: String,
    /// Set for an entity metric: `{view, where?, time?, value?, aggregation}`
    /// (V88). Its `aggregation` column is then `sum` (one value per capture).
    pub entity_json: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Write-side input for [`SqliteFactStore::upsert_spec`]. Build with
/// [`NewMetricSpec::base`] then override fields.
#[derive(Debug, Clone, Serialize)]
pub struct NewMetricSpec {
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    pub source_measure: Option<String>,
    pub aggregation: String,
    pub filter_json: Option<String>,
    pub formula: Option<String>,
    /// See [`MetricSpec::expression`].
    pub expression: Option<String>,
    pub sliceable_dims_json: Option<String>,
    pub direction: String,
    pub target: Option<f64>,
    pub warn_at: Option<f64>,
    pub fail_at: Option<f64>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub language: Option<String>,
    pub scope: String,
    pub display_kind: String,
    pub entity_json: Option<String>,
    /// Guidance for an agent reading the metric.
    pub ai_context: Option<AiContext>,
}

impl NewMetricSpec {
    /// This spec as a stored one would read (id 0, stamped now): what a check
    /// resolves a metric to before the app has stored it.
    pub fn as_stored(&self) -> MetricSpec {
        let now = Timestamp::now();
        MetricSpec {
            id: 0,
            key: self.key.clone(),
            title: self.title.clone(),
            unit: self.unit.clone(),
            source_measure: self.source_measure.clone(),
            aggregation: self.aggregation.clone(),
            filter_json: self.filter_json.clone(),
            formula: self.formula.clone(),
            expression: self.expression.clone(),
            sliceable_dims_json: self.sliceable_dims_json.clone(),
            direction: self.direction.clone(),
            target: self.target,
            warn_at: self.warn_at,
            fail_at: self.fail_at,
            description: self.description.clone(),
            category: self.category.clone(),
            language: self.language.clone(),
            scope: self.scope.clone(),
            display_kind: self.display_kind.clone(),
            entity_json: self.entity_json.clone(),
            created_at: now,
            updated_at: now,
        }
    }

    /// A base metric over `source_measure` with `aggregation`; neutral direction,
    /// `gauge` display, `built-in` scope. For a formula metric, set
    /// `source_measure = None` and populate `formula`.
    pub fn base(
        key: impl Into<String>,
        title: impl Into<String>,
        source_measure: impl Into<String>,
        aggregation: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            unit: None,
            source_measure: Some(source_measure.into()),
            aggregation: aggregation.into(),
            filter_json: None,
            formula: None,
            expression: None,
            sliceable_dims_json: None,
            direction: "neutral".into(),
            target: None,
            warn_at: None,
            fail_at: None,
            description: None,
            category: None,
            language: None,
            scope: "built-in".into(),
            display_kind: "gauge".into(),
            entity_json: None,
            ai_context: None,
        }
    }
}

const SPEC_COLS: &str = "id, key, title, unit, source_measure, aggregation, filter_json, \
     formula, sliceable_dims_json, direction, target, warn_at, fail_at, description, \
     category, language, scope, display_kind, created_at, updated_at, extension, entity_json, \
     expression";

fn row_to_spec(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricSpec> {
    let created_at: String = row.get(18)?;
    let updated_at: String = row.get(19)?;
    Ok(MetricSpec {
        id: row.get(0)?,
        key: row.get(1)?,
        title: row.get(2)?,
        unit: row.get(3)?,
        source_measure: row.get(4)?,
        aggregation: row.get(5)?,
        filter_json: row.get(6)?,
        formula: row.get(7)?,
        sliceable_dims_json: row.get(8)?,
        direction: row.get(9)?,
        target: row.get(10)?,
        warn_at: row.get(11)?,
        fail_at: row.get(12)?,
        description: row.get(13)?,
        category: row.get(14)?,
        language: row.get(15)?,
        scope: read_scope(row.get(16)?, row.get(20)?),
        display_kind: row.get(17)?,
        entity_json: row.get(21)?,
        expression: row.get(22)?,
        created_at: string_to_ts(&created_at).map_err(ts_conv_err)?,
        updated_at: string_to_ts(&updated_at).map_err(ts_conv_err)?,
    })
}

// ---------------------------------------------------------------------------
// Capture (the context row)
// ---------------------------------------------------------------------------

/// Which captures belong to an analysis: the ones a set of turns made (a
/// request's).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Members {
    Turns(Vec<i64>),
}

impl Members {
    /// The SQL condition on `metric_capture` and its one parameter, as `?N`.
    fn condition(&self, n: usize) -> (String, rusqlite::types::Value) {
        match self {
            Members::Turns(turns) => (
                format!("turn_id IN (SELECT value FROM json_each(?{n}))"),
                rusqlite::types::Value::Text(
                    serde_json::to_string(turns).expect("turn ids serialize"),
                ),
            ),
        }
    }

    /// Whether `capture` is one of them.
    pub fn holds(&self, capture: &MetricCapture) -> bool {
        match self {
            Members::Turns(turns) => capture.turn_id.is_some_and(|t| turns.contains(&t)),
        }
    }
}

/// A capture's id and when it was captured.
pub type CaptureAt = (i64, Timestamp);

/// What [`SqliteFactStore::newest_captures`] keeps the newest capture of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewestPer {
    /// Each stream.
    Stream,
    /// Each stream and producer.
    StreamAndProducer,
}

/// The span a window's baseline and current captures are read for
/// ([`SqliteFactStore::window_captures`]). A capture that names a snapshot
/// is placed by it when the edge names one too; any other by its time. The
/// baseline falls strictly before the start (`captured_at < started_at`),
/// the current at or before the end, or is one of `members`' own; an open
/// window's current is the latest capture.
#[derive(Debug, Clone)]
pub struct CaptureWindow {
    /// `None`: every stream's captures.
    pub stream: Option<i64>,
    pub started_at: Timestamp,
    pub start_snapshot_id: Option<i64>,
    pub ended_at: Option<Timestamp>,
    pub end_snapshot_id: Option<i64>,
    pub members: Members,
}

/// An analysis's captures of one producer and trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureGroup {
    pub producer: String,
    pub trigger: Option<String>,
    pub count: i64,
    pub max_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MetricCapture {
    pub id: i64,
    pub stream_id: i64,
    pub thread_id: Option<i64>,
    pub producer: String,
    pub status: String,
    pub error: Option<String>,
    pub scope: Option<String>,
    pub trigger: Option<String>,
    pub basis_ref: Option<String>,
    pub provenance: String,
    pub source: String,
    pub snapshot_id: Option<i64>,
    pub closest_vcs_rev: Option<String>,
    pub vcs_rev_exact: bool,
    pub branch: Option<String>,
    pub captured_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    /// The verbatim per-run detail payload, as an envelope
    /// `{"kind": "<detail kind>", "payload": {…}}` (test suite/case tree,
    /// coverage per-file line-sets, analysis findings; T-E1).
    pub detail_json: Option<String>,
    /// Fingerprint of the LOGIC that produced this capture (V56) — for a
    /// gauge, a hash of its script + compute knobs + `emits`. When a gauge's current
    /// fingerprint no longer matches its latest capture's, its facts were computed by
    /// different logic and are stale, so a re-baseline is due. `None` = unversioned
    /// (pre-V56 rows, and producers whose logic isn't script-defined).
    pub producer_version: Option<String>,
    /// How this capture's SCANNED SET is determined (V58):
    /// `delta` — the snapshot's own file rows (incremental rescan);
    /// `full` — the reconstructed tree as-of the snapshot (a baseline);
    /// `asserted` — exactly the paths it emitted facts for (a snapshot, when
    /// present, is provenance only). See the V58 migration header.
    pub scan_kind: String,
    /// The agent turn it was measured in (V157), when one produced it.
    pub turn_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct NewMetricCapture {
    pub stream_id: i64,
    pub thread_id: Option<i64>,
    pub producer: String,
    pub status: String,
    pub error: Option<String>,
    pub scope: Option<String>,
    pub trigger: Option<String>,
    pub basis_ref: Option<String>,
    pub provenance: String,
    pub source: String,
    pub snapshot_id: Option<i64>,
    pub closest_vcs_rev: Option<String>,
    pub vcs_rev_exact: bool,
    pub branch: Option<String>,
    /// Defaults to now when `None`.
    pub captured_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    /// See [`MetricCapture::detail_json`].
    pub detail_json: Option<String>,
    /// Optional CONTENT IDENTITY for idempotent ingestion: a hash of
    /// producer + basis + verbatim payload. When set and a capture with the
    /// same key already exists, [`SqliteFactStore::record_facts`] skips the
    /// whole write (no duplicate capture, no double-counted facts) and returns
    /// the existing id. `None` (the default) always inserts a fresh row.
    pub idempotency_key: Option<String>,
    /// What this capture's facts are the figures of (a request's URI, say)
    /// when it takes the place of the producer's earlier captures of it
    /// (V26): recording it deletes those captures and their facts in the
    /// same transaction, so the subject counts once, at this capture's
    /// `captured_at`. `None` (the default) replaces nothing.
    pub replaces: Option<String>,
    /// See [`MetricCapture::producer_version`].
    pub producer_version: Option<String>,
    /// See [`MetricCapture::scan_kind`]. Defaults to `delta`; the insert
    /// coerces a snapshot-less `delta` to `asserted` (delta/full semantics
    /// REQUIRE a snapshot to anchor their scanned set on).
    pub scan_kind: String,
    /// See [`MetricCapture::turn_id`]: the turn the producer knows it was
    /// measured in (its causing event's anchor), never guessed here.
    pub turn_id: Option<i64>,
    /// Snapshot files the scan was not given, `(path, reason)`, where `reason`
    /// is `oversize`, `binary` or `unreadable`. They are not part of the
    /// capture's scanned set: the facts they last had stay.
    pub excluded: Vec<(String, String)>,
}

impl NewMetricCapture {
    /// A completed (`status = done`, `provenance = observed`) capture.
    pub fn done(stream_id: i64, producer: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            stream_id,
            thread_id: None,
            producer: producer.into(),
            status: "done".into(),
            error: None,
            scope: None,
            trigger: None,
            basis_ref: None,
            provenance: "observed".into(),
            source: source.into(),
            snapshot_id: None,
            closest_vcs_rev: None,
            vcs_rev_exact: false,
            branch: None,
            captured_at: None,
            ended_at: None,
            detail_json: None,
            idempotency_key: None,
            replaces: None,
            producer_version: None,
            scan_kind: "delta".into(),
            turn_id: None,
            excluded: Vec::new(),
        }
    }
}

const CAPTURE_COLS: &str = "id, stream_id, thread_id, producer, status, error, scope, \
     trigger, basis_ref, provenance, source, snapshot_id, closest_vcs_rev, vcs_rev_exact, \
     branch, captured_at, ended_at, detail_json, producer_version, scan_kind, turn_id";

fn row_to_capture(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricCapture> {
    let captured_at: String = row.get(15)?;
    let ended_at: Option<String> = row.get(16)?;
    Ok(MetricCapture {
        id: row.get(0)?,
        stream_id: row.get(1)?,
        thread_id: row.get(2)?,
        producer: row.get(3)?,
        status: row.get(4)?,
        error: row.get(5)?,
        scope: row.get(6)?,
        trigger: row.get(7)?,
        basis_ref: row.get(8)?,
        provenance: row.get(9)?,
        source: row.get(10)?,
        snapshot_id: row.get(11)?,
        closest_vcs_rev: row.get(12)?,
        vcs_rev_exact: row.get::<_, i64>(13)? != 0,
        branch: row.get(14)?,
        captured_at: string_to_ts(&captured_at).map_err(ts_conv_err)?,
        ended_at: match ended_at {
            Some(s) => Some(string_to_ts(&s).map_err(ts_conv_err)?),
            None => None,
        },
        detail_json: row.get(17)?,
        producer_version: row.get(18)?,
        scan_kind: row.get(19)?,
        turn_id: row.get(20)?,
    })
}

/// Compose catalog activation in a caller-owned transaction.
pub fn upsert_measure_tx(
    tx: &rusqlite::Transaction<'_>,
    m: &NewMeasure,
) -> Result<i64, DomainError> {
    // A `capture_scope` change swaps the cube's BUILD RULE (state
    // fold vs per-capture GROUP BY), so rows built under the old
    // rule must not survive to be served — invalidate that
    // measure's cube in the same transaction (review).
    // Change-detected, never unconditional: `seed_catalog`
    // re-upserts every measure at boot (the lesson).
    let prior_scope: Option<String> = tx
        .query_row(
            "SELECT capture_scope FROM measure WHERE key = ?1",
            params![m.key],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let now = ts_to_string(Timestamp::now());
    let (scope, extension) = stored_scope(&m.scope);
    tx.execute(
        "INSERT INTO measure
           (key, title, unit, subject_kind, temporal_semantics, capture_scope,
            scope, description, created_at, updated_at, extension, fold)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11)
         ON CONFLICT(key) DO UPDATE SET
            title=excluded.title, unit=excluded.unit,
            subject_kind=excluded.subject_kind,
            temporal_semantics=excluded.temporal_semantics,
            fold=excluded.fold,
            capture_scope=excluded.capture_scope,
            scope=excluded.scope, extension=excluded.extension,
            description=excluded.description, updated_at=excluded.updated_at",
        params![
            m.key,
            m.title,
            m.unit,
            m.subject_kind,
            m.temporal_semantics,
            m.capture_scope,
            scope,
            m.description,
            now,
            extension,
            m.fold,
        ],
    )
    .map_err(map_sql_err)?;
    let id: i64 = tx
        .query_row(
            "SELECT id FROM measure WHERE key = ?1",
            params![m.key],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    if prior_scope.is_some_and(|p| p != m.capture_scope) {
        for sql in [
            "DELETE FROM metric_cube WHERE measure_id = ?1",
            "DELETE FROM metric_live_fact WHERE measure_id = ?1",
            "DELETE FROM metric_cube_state WHERE measure_id = ?1",
        ] {
            tx.execute(sql, params![id]).map_err(map_sql_err)?;
        }
        // Fence any build in flight.
        tx.execute("UPDATE metric_cube_epoch SET epoch = epoch + 1", [])
            .map_err(map_sql_err)?;
    }
    Ok(id)
}

/// Compose catalog activation in a caller-owned transaction.
pub fn upsert_dimension_tx(
    tx: &rusqlite::Transaction<'_>,
    d: &NewDimension,
) -> Result<(), DomainError> {
    let (scope, extension) = stored_scope(&d.scope);
    let prior: Option<bool> = tx
        .query_row(
            "SELECT promoted FROM dimension WHERE key = ?1",
            params![d.key],
            |r| r.get::<_, i64>(0).map(|v| v != 0),
        )
        .optional()
        .map_err(map_sql_err)?;
    tx.execute(
        "INSERT INTO dimension (key, label, value_type, subject_kind, vocabulary_json, scope, promoted, entity_json, extension, ai_context_json, description)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(key) DO UPDATE SET
            label=excluded.label, value_type=excluded.value_type,
            subject_kind=excluded.subject_kind,
            vocabulary_json=excluded.vocabulary_json, scope=excluded.scope,
            promoted=excluded.promoted, entity_json=excluded.entity_json,
            extension=excluded.extension, ai_context_json=excluded.ai_context_json,
            description=excluded.description",
        params![d.key, d.label, d.value_type, d.subject_kind, d.vocabulary_json, scope, d.promoted, d.entity_json, extension, AiContext::to_column(&d.ai_context), d.description],
    )
    .map_err(map_sql_err)?;
    let grain_changed = match prior {
        Some(was) => was != d.promoted,
        None => d.promoted,
    };
    if grain_changed {
        for sql in [
            "DELETE FROM metric_cube",
            "DELETE FROM metric_live_fact",
            "DELETE FROM metric_cube_state",
            // Fence any build in flight.
            "UPDATE metric_cube_epoch SET epoch = epoch + 1",
        ] {
            tx.execute(sql, []).map_err(map_sql_err)?;
        }
    }
    Ok(())
}

/// Compose catalog activation in a caller-owned transaction.
pub fn upsert_spec_tx(
    tx: &rusqlite::Transaction<'_>,
    s: &NewMetricSpec,
) -> Result<i64, DomainError> {
    let now = ts_to_string(Timestamp::now());
    let (scope, extension) = stored_scope(&s.scope);
    tx.execute(
        "INSERT INTO metric_spec
           (key, title, unit, source_measure, aggregation, filter_json, formula,
            sliceable_dims_json, direction, target, warn_at, fail_at, description,
            category, language, scope, display_kind, created_at, updated_at, extension,
            entity_json, ai_context_json, expression)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                 ?16, ?17, ?18, ?18, ?19, ?20, ?21, ?22)
         ON CONFLICT(key) DO UPDATE SET
            title=excluded.title, unit=excluded.unit,
            source_measure=excluded.source_measure, aggregation=excluded.aggregation,
            filter_json=excluded.filter_json, formula=excluded.formula,
            sliceable_dims_json=excluded.sliceable_dims_json,
            direction=excluded.direction, target=excluded.target,
            warn_at=excluded.warn_at, fail_at=excluded.fail_at,
            description=excluded.description, category=excluded.category,
            language=excluded.language, scope=excluded.scope,
            extension=excluded.extension, entity_json=excluded.entity_json,
            ai_context_json=excluded.ai_context_json, expression=excluded.expression,
            display_kind=excluded.display_kind, updated_at=excluded.updated_at",
        params![
            s.key,
            s.title,
            s.unit,
            s.source_measure,
            s.aggregation,
            s.filter_json,
            s.formula,
            s.sliceable_dims_json,
            s.direction,
            s.target,
            s.warn_at,
            s.fail_at,
            s.description,
            s.category,
            s.language,
            scope,
            s.display_kind,
            now,
            extension,
            s.entity_json,
            AiContext::to_column(&s.ai_context),
            s.expression,
        ],
    )
    .map_err(map_sql_err)?;
    tx.query_row(
        "SELECT id FROM metric_spec WHERE key = ?1",
        params![s.key],
        |r| r.get(0),
    )
    .map_err(map_sql_err)
}

/// The measure `key`, read on the caller's connection.
pub fn get_measure_tx(conn: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<Measure>> {
    let sql = format!("SELECT {MEASURE_COLS} FROM measure WHERE key = ?1");
    conn.prepare_cached(&sql)?
        .query_row(params![key], row_to_measure)
        .optional()
}

/// The metric spec `key`, read on the caller's connection.
pub fn get_spec_tx(conn: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<MetricSpec>> {
    let sql = format!("SELECT {SPEC_COLS} FROM metric_spec WHERE key = ?1");
    conn.query_row(&sql, params![key], row_to_spec).optional()
}

/// Whether the metric catalog lists `key` (every metric available to the
/// project, on or off): `Some(enabled)`, or `None` when no metric has it.
pub fn catalog_enabled_tx(
    conn: &rusqlite::Connection,
    key: &str,
) -> rusqlite::Result<Option<bool>> {
    conn.query_row(
        "SELECT enabled FROM metric_catalog WHERE key = ?1",
        params![key],
        |r| r.get::<_, i64>(0).map(|e| e != 0),
    )
    .optional()
}

/// Insert a capture and its facts inside the caller's transaction; when
/// `log` is given, append the event it builds from the capture id. A
/// capture already recorded under its idempotency key writes nothing and
/// returns the existing id (the partial unique index is the true guard;
/// this read is the fast path on the serialized write connection). The
/// caller commits, then calls [`SqliteFactStore::facts_committed`].
/// A duration moves enough to be written again when it differs from the last
/// one written by more than this fraction of it…
pub const DURATION_MOVE_RATIO: f64 = 0.5;
/// …and by at least this many milliseconds (a 5 ms test that takes 12 ms
/// didn't get slower in any way a person reads).
pub const DURATION_MOVE_MIN_MS: f64 = 20.0;

/// One test case's result in a run (a JUnit case), as
/// [`SqliteFactStore::record_test_run`] takes it.
#[derive(Debug, Clone, PartialEq)]
pub struct TestCaseResult {
    /// `oxplow:oxplow/test?class=<classname>&name=<name>` — the fact's subject and the summary key.
    pub subject: String,
    /// `passed`, `failed` or `skipped`.
    pub status: String,
    pub time_ms: Option<f64>,
    /// The status fact's (and duration fact's) dims.
    pub dims_json: Option<String>,
}

/// One test's summary on a (stream, branch, producer): `v_test_case_stat`.
#[derive(Debug, Clone, PartialEq)]
pub struct TestCaseStat {
    pub subject: String,
    pub last_status: String,
    pub last_ms: Option<f64>,
    /// The last duration written as a fact (what the tolerance compares to).
    pub recorded_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub mean_ms: Option<f64>,
    pub runs: i64,
    pub failures: i64,
    pub flips: i64,
    pub last_failed_at: Option<String>,
    pub last_passed_at: Option<String>,
    pub last_run_id: Option<i64>,
}

/// Which of a case's facts a run writes, given the test's summary on its
/// branch (`None`: new there): `(status fact, duration fact)`. A failure
/// is always written; a pass or skip only when new or its status changed; a
/// duration when the status fact is written for a new test, or when it moved
/// past the tolerance from the last duration written.
pub fn test_case_writes(prev: Option<&TestCaseStat>, case: &TestCaseResult) -> (bool, bool) {
    let status = match prev {
        _ if case.status == "failed" => true,
        None => true,
        Some(p) => p.last_status != case.status,
    };
    let duration = match (case.time_ms, prev.and_then(|p| p.recorded_ms)) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(ms), Some(was)) => {
            let moved = (ms - was).abs();
            moved > DURATION_MOVE_RATIO * was.max(1.0) && moved >= DURATION_MOVE_MIN_MS
        }
    };
    (status, duration)
}

pub fn record_facts_tx(
    conn: &rusqlite::Connection,
    capture: &NewMetricCapture,
    facts: &[NewFact],
    log: Option<&CaptureEvent>,
) -> Result<i64, DomainError> {
    if let Some(key) = capture.idempotency_key.as_deref() {
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM metric_capture WHERE idempotency_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;
        if let Some(id) = existing {
            return Ok(id);
        }
    }
    for f in facts {
        check_subject(f)?;
        check_dims_tx(conn, f.dims_json.as_deref())?;
    }
    let replaced = match capture.replaces.as_deref() {
        Some(key) => replace_captures_tx(conn, &capture.producer, key).map_err(map_sql_err)?,
        None => Replaced::default(),
    };
    let capture_id = insert_capture(conn, capture).map_err(map_sql_err)?;
    // A complete-scope measure, and each file a code gauge rescans, stores
    // only what changed (V39 chains, V43 path holds: `fact_chain`).
    crate::fact_chain::write(conn, capture_id, capture, facts).map_err(map_sql_err)?;
    // A capture placed in the past, or one that took others' place, lands
    // behind what the cube may have folded already.
    if capture.captured_at.is_some() || !replaced.ids.is_empty() {
        let mut measures = replaced.measures;
        measures.extend(facts.iter().map(|f| f.measure_id));
        let mut streams = replaced.streams;
        streams.insert(capture.stream_id);
        recube_from_tx(
            conn,
            &measures,
            &streams,
            capture_id,
            !replaced.ids.is_empty(),
            replaced.unfolded,
        )
        .map_err(map_sql_err)?;
    }
    if let Some(log) = log {
        let env = (log.build)(capture_id);
        crate::event_log_store::append_unique_tx(conn, &log.vocabulary.current(), &env)?;
    }
    Ok(capture_id)
}

/// The captures a capture took the place of ([`replace_captures_tx`]):
/// their ids, and the measures and streams their facts were in.
#[derive(Debug, Default)]
struct Replaced {
    ids: Vec<i64>,
    /// One of them wasn't in the cube of one of `measures` yet, so a build
    /// in flight may have listed it.
    unfolded: bool,
    measures: std::collections::BTreeSet<i64>,
    streams: std::collections::BTreeSet<i64>,
}

/// Delete `producer`'s captures recorded under `key` (`replace_key`), and
/// their facts: a capture recorded with `replaces: key` takes their place.
/// A fact one of them stored that a kept capture still holds moves up to
/// it first, as a prune does.
fn replace_captures_tx(
    conn: &rusqlite::Connection,
    producer: &str,
    key: &str,
) -> rusqlite::Result<Replaced> {
    let mut out = Replaced::default();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT id, stream_id FROM metric_capture WHERE producer = ?1 AND replace_key = ?2",
        )?;
        for row in stmt.query_map(params![producer, key], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })? {
            let (id, stream) = row?;
            out.ids.push(id);
            out.streams.insert(stream);
        }
    }
    if out.ids.is_empty() {
        return Ok(out);
    }
    let ids = serde_json::to_string(&out.ids).expect("ids serialize");
    {
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT measure_id FROM fact
              WHERE capture_id IN (SELECT value FROM json_each(?1))
             UNION
             SELECT measure_id FROM fact_chain
              WHERE capture_id IN (SELECT value FROM json_each(?1))",
        )?;
        for m in stmt.query_map([&ids], |r| r.get::<_, i64>(0))? {
            out.measures.insert(m?);
        }
    }
    out.unfolded = conn
        .prepare_cached(
            "SELECT EXISTS (
               SELECT 1 FROM metric_capture c, json_each(?2) m
                WHERE c.id IN (SELECT value FROM json_each(?1))
                  AND NOT EXISTS (
                    SELECT 1 FROM metric_cube_state s
                     WHERE s.measure_id = m.value AND s.stream_id = c.stream_id
                       AND (s.last_captured_at, s.last_capture_id) >= (c.captured_at, c.id)))",
        )?
        .query_row(
            params![
                ids,
                serde_json::to_string(&out.measures).expect("ids serialize")
            ],
            |r| r.get(0),
        )?;
    crate::fact_chain::rehome(conn, &out.ids)?;
    conn.execute(
        "DELETE FROM metric_capture WHERE id IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    Ok(out)
}

/// The cube's watermark assumes captures arrive in time order (it folds
/// what is after it). Capture `capture_id` may land behind it — placed at
/// a time it was given, or taking replaced captures' place — so each of
/// `measures` folds it again in `streams`: a complete-scope measure (no
/// state, each capture its own rows) moves its watermark back to just
/// before the capture, and the next build re-folds from there; a
/// partial-scope one (a running state) drops its cube in those streams
/// when the capture is behind its watermark or `replaced` removed others.
/// Until a build catches up, its reads use the facts. A build in flight is
/// fenced when any cube moved, and when a replaced capture was `unfolded`:
/// the build may have listed it, and the next capture recorded can have its
/// id.
fn recube_from_tx(
    conn: &rusqlite::Connection,
    measures: &std::collections::BTreeSet<i64>,
    streams: &std::collections::BTreeSet<i64>,
    capture_id: i64,
    replaced: bool,
    unfolded: bool,
) -> rusqlite::Result<()> {
    let at: String = conn.query_row(
        "SELECT captured_at FROM metric_capture WHERE id = ?1",
        [capture_id],
        |r| r.get(0),
    )?;
    let behind = "measure_id = ?1 AND stream_id = ?2
                  AND (last_captured_at > ?3 OR (last_captured_at = ?3 AND last_capture_id >= ?4))";
    let mut moved = unfolded;
    for &m in measures {
        let scope: Option<String> = conn
            .query_row(
                "SELECT capture_scope FROM measure WHERE id = ?1",
                [m],
                |r| r.get(0),
            )
            .optional()?;
        for &s in streams {
            if scope.as_deref() == Some("complete") {
                moved |= conn.execute(
                    &format!(
                        "UPDATE metric_cube_state SET last_captured_at = ?3, last_capture_id = ?4 - 1
                          WHERE {behind}"
                    ),
                    params![m, s, at, capture_id],
                )? > 0;
                continue;
            }
            let stale = replaced
                || conn
                    .query_row(
                        &format!("SELECT 1 FROM metric_cube_state WHERE {behind} LIMIT 1"),
                        params![m, s, at, capture_id],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
            if stale {
                conn.execute(
                    "DELETE FROM metric_cube WHERE measure_id = ?1 AND capture_id IN
                       (SELECT id FROM metric_capture WHERE stream_id = ?2)",
                    params![m, s],
                )?;
                conn.execute(
                    "DELETE FROM metric_live_fact WHERE measure_id = ?1 AND stream_id = ?2",
                    params![m, s],
                )?;
                moved |= conn.execute(
                    "DELETE FROM metric_cube_state WHERE measure_id = ?1 AND stream_id = ?2",
                    params![m, s],
                )? > 0;
            }
        }
    }
    if moved {
        // Fence any build in flight.
        conn.execute("UPDATE metric_cube_epoch SET epoch = epoch + 1", [])?;
    }
    Ok(())
}

/// A fact's dimension keys have one name each — the namespaced one:
/// a bare key is refused, naming the conformed `oxplow.<key>` when the
/// catalog declares it.
fn check_dims_tx(conn: &rusqlite::Connection, dims_json: Option<&str>) -> Result<(), DomainError> {
    let Some(serde_json::Value::Object(dims)) =
        dims_json.and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
    else {
        return Ok(());
    };
    if let Some(key) = dims.keys().find(|k| !k.contains('.')) {
        let conformed = format!("oxplow.{key}");
        let declared: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM dimension WHERE key = ?1",
                params![conformed],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;
        return Err(DomainError::Invalid(match declared {
            Some(_) => format!(
                "dimension key `{key}` isn't namespaced: its conformed name is `{conformed}`"
            ),
            None => format!(
                "dimension key `{key}` isn't namespaced: namespace it as yours (`<namespace>.{key}`)"
            ),
        }));
    }
    Ok(())
}

/// The summaries of `(stream, branch, producer)`, by subject.
fn test_case_stats_tx(
    conn: &rusqlite::Connection,
    stream_id: i64,
    branch: &str,
    producer: &str,
) -> Result<std::collections::HashMap<String, TestCaseStat>, DomainError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT subject, last_status, last_ms, recorded_ms, max_ms,
                    CASE WHEN timed_runs > 0 THEN total_ms / timed_runs END,
                    runs, failures, flips, last_failed_at, last_passed_at, last_run_id
               FROM test_case_stat
              WHERE stream_id = ?1 AND branch = ?2 AND producer = ?3",
        )
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map(params![stream_id, branch, producer], |r| {
            Ok(TestCaseStat {
                subject: r.get(0)?,
                last_status: r.get(1)?,
                last_ms: r.get(2)?,
                recorded_ms: r.get(3)?,
                max_ms: r.get(4)?,
                mean_ms: r.get(5)?,
                runs: r.get(6)?,
                failures: r.get(7)?,
                flips: r.get(8)?,
                last_failed_at: r.get(9)?,
                last_passed_at: r.get(10)?,
                last_run_id: r.get(11)?,
            })
        })
        .map_err(map_sql_err)?;
    rows.map(|r| r.map(|s| (s.subject.clone(), s)))
        .collect::<rusqlite::Result<_>>()
        .map_err(map_sql_err)
}

fn insert_capture(conn: &rusqlite::Connection, c: &NewMetricCapture) -> rusqlite::Result<i64> {
    let captured = c
        .captured_at
        .map(ts_to_string)
        .unwrap_or_else(|| ts_to_string(Timestamp::now()));
    let ended = c.ended_at.map(ts_to_string);
    // `delta`/`full` scan semantics anchor on a snapshot's file rows; without a
    // snapshot there is nothing to anchor on, so the capture can only restate
    // the paths it emits — i.e. it IS an assertion. Coerce rather than trust
    // every caller to remember (the invariant the fold depends on).
    let scan_kind = if c.snapshot_id.is_none() && c.scan_kind != "asserted" {
        "asserted".to_string()
    } else {
        c.scan_kind.clone()
    };
    conn.execute(
        "INSERT INTO metric_capture
           (stream_id, thread_id, producer, status, error, scope, trigger, basis_ref,
            provenance, source, snapshot_id, closest_vcs_rev, vcs_rev_exact, branch,
            captured_at, ended_at, detail_json, idempotency_key, producer_version, scan_kind,
            turn_id, replace_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
        params![
            c.stream_id,
            c.thread_id,
            c.producer,
            c.status,
            c.error,
            c.scope,
            c.trigger,
            c.basis_ref,
            c.provenance,
            c.source,
            c.snapshot_id,
            c.closest_vcs_rev,
            c.vcs_rev_exact,
            c.branch,
            captured,
            ended,
            c.detail_json,
            c.idempotency_key,
            c.producer_version,
            scan_kind,
            c.turn_id,
            c.replaces,
        ],
    )?;
    let id = conn.last_insert_rowid();
    if !c.excluded.is_empty() {
        let mut insert = conn.prepare_cached(
            "INSERT OR IGNORE INTO metric_capture_exclusion (capture_id, path, reason)
             VALUES (?1, ?2, ?3)",
        )?;
        for (path, reason) in &c.excluded {
            insert.execute(params![id, path, reason])?;
        }
    }
    Ok(id)
}

// ---------------------------------------------------------------------------
// Fact (the durable atomic measurement)
// ---------------------------------------------------------------------------

/// Write-side input for a single fact. `capture_id` is backfilled by
/// [`SqliteFactStore::record_facts`]; set it directly only via `record_fact`.
#[derive(Debug, Clone)]
pub struct NewFact {
    pub capture_id: Option<i64>,
    pub measure_id: i64,
    pub value: f64,
    pub numerator: Option<f64>,
    pub denominator: Option<f64>,
    /// What the fact is about, as one ref (`oxplow:oxplow/file?path=src/a.rs`,
    /// `oxplow:oxplow/symbol?path=src/a.rs&symbol=f`); a string that isn't a ref is refused at the
    /// write. The store derives the kind from it.
    pub subject: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub severity: Option<String>,
    pub rule: Option<String>,
    pub detail: Option<String>,
    pub dims_json: Option<String>,
}

impl NewFact {
    /// A minimal fact of `measure_id` with `value` (capture backfilled).
    pub fn new(measure_id: i64, value: f64) -> Self {
        Self {
            capture_id: None,
            measure_id,
            value,
            numerator: None,
            denominator: None,
            subject: None,
            path: None,
            line: None,
            severity: None,
            rule: None,
            detail: None,
            dims_json: None,
        }
    }
}

/// One `metric_cube` bucket to write (V62) — the decomposable aggregate of
/// the facts sharing a `(capture, promoted dims)` grain. Built by
/// `metric_engine::Cell`, which owns the arithmetic; this is just the wire shape.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCubeRow {
    /// The producer whose live facts this bucket holds — not necessarily the
    /// capture's own producer.
    pub producer: String,
    pub dims_key: String,
    pub fact_count: i64,
    pub value_sum: f64,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub numerator: f64,
    pub denominator: f64,
}

/// One capture's live-partition mutation within a build batch — the
/// fold's step (`evict restated, insert own`), precomputed by the builder.
#[derive(Debug, Clone)]
pub struct BatchApply {
    pub branch: Option<String>,
    pub producer: String,
    pub restated: Vec<String>,
    pub inserted: Vec<(String, i64)>,
}

/// One capture's cube rows + watermark advance within a build batch.
#[derive(Debug, Clone)]
pub struct BatchRows {
    pub branch: Option<String>,
    pub capture_id: i64,
    pub captured_at: Timestamp,
    pub rows: Vec<NewCubeRow>,
}

/// A cube bucket joined to its capture's spine — everything a `SeriesPoint` needs
/// without touching a single fact row. The capture attributes come from the JOIN
/// rather than being denormalized into `metric_cube`: a capture IS one scan/run,
/// so this is the ordinary star-schema shape (aggregate fact + shared dimension),
/// and it's what keeps branch/thread/stream/snapshot reachable from the cube.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeReadRow {
    /// The producer whose live facts this bucket holds — the key the read's
    /// "producers that ever emitted a matching fact" derivation needs.
    pub producer: String,
    pub dims_key: String,
    pub fact_count: i64,
    pub value_sum: f64,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub numerator: f64,
    pub denominator: f64,
    pub capture_id: i64,
    pub captured_at: Timestamp,
    pub stream_id: i64,
    /// The CAPTURE's producer — what the capture list is filtered on. Distinct
    /// from `producer` above: a capture by `nextest` still carries `bun-test`'s
    /// live facts in the state it folds to.
    pub capture_producer: String,
    pub branch: Option<String>,
    pub provenance: String,
    pub source: String,
    pub closest_vcs_rev: Option<String>,
}

/// What a cube read asks of a measure's buckets: those whose dims equal
/// `eq`, whose value bounds (`ValueBound` keys, `value>=11`) read `"1"`,
/// captured in `[from, to]`, with the `group_by` dim pulled out.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeCellQuery {
    pub eq: Vec<(String, String)>,
    pub bounds: Vec<String>,
    pub group_by: Option<String>,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
}

/// One bucket a cube read plots.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeCellRow {
    pub capture_id: i64,
    /// The bucket's `group_by` dim; `None` for an ungrouped read.
    pub group: Option<String>,
    pub fact_count: i64,
    pub value_sum: f64,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub numerator: f64,
    pub denominator: f64,
}

/// A cube read's answer ([`SqliteFactStore::cube_cells`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CubeCells {
    /// Some bucket lacks one of the asked bounds: the buckets weren't built
    /// to it, so only the facts can answer.
    pub unbounded: bool,
    /// The producers with any bucket passing the filter and bounds, over all
    /// time — the window doesn't narrow them.
    pub narrowed: std::collections::BTreeSet<String>,
    /// The passing buckets in the window (holding the group dim, when
    /// grouped), oldest capture first, then by `dims_key`.
    pub rows: Vec<CubeCellRow>,
}

/// One metric's roll-up over a window of work (a request's, on one
/// stream) — what `request_metric_delta` stores (built by
/// `CollectionService::metric_deltas`). Derived from the substrate using the
/// right attribution key per metric family (file-attributed for gauges,
/// window-scoped for operational, a diff for coverage/tests). See metrics.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct MetricDelta {
    pub key: String,
    pub title: String,
    pub unit: Option<String>,
    /// `higher-better` | `lower-better` | `neutral`.
    pub direction: String,
    /// The definition `kind` (`gauge` | `coverage` | `test` | `event` | …).
    pub kind: String,
    pub category: Option<String>,
    pub language: Option<String>,
    /// How this delta was computed: `files` (Σ over the window's files),
    /// `sum` (Σ in-window flow, e.g. tokens), or `level` (before→after).
    pub agg: String,
    /// The value as the window began (`None` for a `sum`/flow metric).
    pub baseline: Option<f64>,
    /// The value as of the window's end (or latest, if open).
    pub current: f64,
    /// `current − baseline` for a level/file metric; the flow total for `sum`.
    pub delta: Option<f64>,
    /// Whether the value moved across the window (false ⇒ show the value only).
    pub changed: bool,
    /// For `files`: how many of the window's files carry this metric.
    pub attributed_files: Option<i64>,
    /// Samples considered (in-window, or per-file for `files`).
    pub sample_count: i64,
    pub target: Option<f64>,
    pub warn_at: Option<f64>,
    pub fail_at: Option<f64>,
    /// `warn` | `fail` when `current` (the repo-total headline for gauges) sits
    /// in that zone, interpreted via `direction`; else `None`.
    pub crossing: Option<String>,
    /// The latest contributing capture, for the findings drill-in.
    pub latest_capture_id: Option<i64>,
}

/// The joined read view of a fact: its own measurement columns PLUS the spine it
/// inherits from its capture (`captured_at`, `branch`, version, turn, trust).
/// This is what the aggregation engine and reads consume.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FactRow {
    pub id: i64,
    pub capture_id: i64,
    pub measure_id: i64,
    pub value: f64,
    pub numerator: Option<f64>,
    pub denominator: Option<f64>,
    /// What the fact is about, as one ref.
    pub subject: Option<String>,
    /// The subject ref's kind (`file`, `symbol`): a filter convenience.
    pub subject_kind: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub severity: Option<String>,
    pub rule: Option<String>,
    pub detail: Option<String>,
    pub dims_json: Option<String>,
    // --- spine, inherited from the capture ---
    pub captured_at: Timestamp,
    pub branch: Option<String>,
    pub closest_vcs_rev: Option<String>,
    pub vcs_rev_exact: bool,
    pub basis_ref: Option<String>,
    pub snapshot_id: Option<i64>,
    pub stream_id: i64,
    pub thread_id: Option<i64>,
    /// The turn the capture was made in (`metric_capture.turn_id`).
    pub turn_id: Option<i64>,
    /// The request of that turn (`agent_turn.request_id`), resolved per read.
    pub request_id: Option<i64>,
    /// The values of the `from:` dimensions an extension declared (key →
    /// value), stamped by the metric engine at read time. Empty when the
    /// fact is read below the engine.
    pub derived: std::collections::BTreeMap<String, String>,
    pub provenance: String,
    pub source: String,
    /// The capture's producer (gauge key / ingest kind) — identifies which scan
    /// emitted the fact, so reads can zero-fill a producer's EMPTY captures and
    /// scope "latest scan" currency per (stream, producer).
    pub producer: String,
}

/// The identity of a fact SLICE: the tuple the zero-splice producer discovery
/// groups by (`SqliteFactStore::distinct_slice_keys`). Every fact in a
/// slice agrees on all four fields, so a predicate reading only these is
/// decided by the slice alone — no representative row needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactSliceKey {
    pub producer: String,
    pub rule: Option<String>,
    pub severity: Option<String>,
    pub dims_json: Option<String>,
}

/// A fact's subject ref, from the dictionary it points into (V38).
const SUBJECT_REF: &str = "(SELECT uri FROM fact_subject WHERE id = f.subject_id)";

/// The [`FactRow`] column list, with `$detail` as the `detail` column's
/// expression: one list for the full and the slim form, so they can't drift.
macro_rules! fact_row_cols {
    ($detail:literal) => {
        concat!(
            "f.id, c.id, f.measure_id, f.value, f.numerator, f.denominator, f.subject_id, \
             f.path_id, f.line, f.severity, f.rule, ",
            $detail,
            ", f.dims_id, c.captured_at, c.branch, c.closest_vcs_rev, c.vcs_rev_exact, \
             c.basis_ref, c.snapshot_id, c.stream_id, c.thread_id, c.turn_id, \
             c.provenance, c.source, c.producer"
        )
    };
}

/// A [`FactRow`]'s columns, for fact `f` as held by capture `c`. The
/// subject, path and dims come as the ids of the dictionaries the fact
/// points into (V38); [`fact_row_mapper`] resolves each id once per read.
pub(crate) const FACT_ROW_COLS: &str = fact_row_cols!("f.detail");

/// [`FACT_ROW_COLS`] without the fact's `detail`: what a bulk read selects.
/// `detail` is the one large text a fact can carry (an analysis finding's
/// message), and the paths that fold, filter or bucket facts never look at
/// it, so a history load shouldn't pull it for every row. The column is
/// there, `NULL`, so the mapper's positions don't move; the few facts
/// something shows are asked for by id ([`SqliteFactStore::fact_details`]).
pub(crate) const FACT_ROW_COLS_SLIM: &str = fact_row_cols!("NULL");

/// A [`FactRow`] mapper that decodes each capture's `captured_at` **once**.
///
/// `captured_at` belongs to the fact's CAPTURE, so every fact in a capture
/// repeats it — ~130 facts per capture here (1.78M facts over 13.4k captures).
/// Decoding per row meant ~130 `String` allocations plus ~130 RFC3339 parses of
/// the identical text, which made row decode the top oxplow-owned cost in the
///  profile once `dim_value` was fixed.
///
/// The memo keys on `capture_id`, and `capture_id -> captured_at` is a function,
/// so a hit is correct **regardless of row order**. Ordering (the queries sort by
/// `captured_at, id`) only decides the hit RATE — never correctness — so no
/// caller has to guarantee adjacency.
pub(crate) fn fact_row_mapper<'c>(
    conn: &'c rusqlite::Connection,
) -> rusqlite::Result<impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<FactRow> + 'c> {
    // Turn → request, resolved once per turn a read meets: a per-row join
    // would cost a lookup on every fact, and a read's facts come from a few
    // turns.
    let mut turns: std::collections::HashMap<i64, Option<i64>> = std::collections::HashMap::new();
    let mut request_of =
        conn.prepare_cached("SELECT t.request_id FROM agent_turn t WHERE t.id = ?1")?;
    let mut last: Option<(i64, Timestamp)> = None;
    let mut text = FactText::new(conn);
    Ok(move |row: &rusqlite::Row<'_>| {
        let capture_id: i64 = row.get(1)?;
        let captured_at = match last {
            Some((id, ts)) if id == capture_id => ts,
            _ => {
                // `get_ref` borrows the column; the `String` allocation only
                // happened to feed the parser.
                let raw = row.get_ref(13)?.as_str().map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        13,
                        rusqlite::types::Type::Text,
                        e.into(),
                    )
                })?;
                let ts = string_to_ts(raw).map_err(ts_conv_err)?;
                last = Some((capture_id, ts));
                ts
            }
        };
        let mut fact = row_to_fact_row_with(row, captured_at, &mut text)?;
        if let Some(turn) = fact.turn_id {
            let request = match turns.get(&turn) {
                Some(hit) => *hit,
                None => {
                    let found = request_of
                        .query_row([turn], |r| r.get::<_, Option<i64>>(0))
                        .optional()?
                        .flatten();
                    turns.insert(turn, found);
                    found
                }
            };
            fact.request_id = request;
        }
        Ok(fact)
    })
}

/// The column-by-column decode, with `captured_at` supplied by the caller so it
/// can be memoized per capture, and the subject, path and dims resolved
/// through the read's [`FactText`] (see [`fact_row_mapper`]).
fn row_to_fact_row_with(
    row: &rusqlite::Row<'_>,
    captured_at: Timestamp,
    text: &mut FactText<'_>,
) -> rusqlite::Result<FactRow> {
    let (subject_kind, subject) = text.subject(row.get(6)?)?;
    Ok(FactRow {
        id: row.get(0)?,
        capture_id: row.get(1)?,
        measure_id: row.get(2)?,
        value: row.get(3)?,
        numerator: row.get(4)?,
        denominator: row.get(5)?,
        subject,
        subject_kind,
        path: text.path(row.get(7)?)?,
        line: row.get(8)?,
        severity: row.get(9)?,
        rule: row.get(10)?,
        detail: row.get(11)?,
        dims_json: text.dims(row.get(12)?)?,
        captured_at,
        branch: row.get(14)?,
        closest_vcs_rev: row.get(15)?,
        vcs_rev_exact: row.get::<_, i64>(16)? != 0,
        basis_ref: row.get(17)?,
        snapshot_id: row.get(18)?,
        stream_id: row.get(19)?,
        thread_id: row.get(20)?,
        turn_id: row.get(21)?,
        request_id: None,
        derived: std::collections::BTreeMap::new(),
        provenance: row.get(22)?,
        source: row.get(23)?,
        producer: row.get(24)?,
    })
}

/// The dictionaries one read resolves its facts' ids through (V38), each id
/// looked up once per read: a read's facts repeat the same subjects, paths
/// and dimension sets across many rows (a test across every run), so a
/// per-row lookup cost a quarter more read time than the text columns it
/// replaced. Per read, so it can never be stale.
struct FactText<'c> {
    conn: &'c rusqlite::Connection,
    subjects: std::collections::HashMap<i64, (Option<String>, Option<String>)>,
    paths: std::collections::HashMap<i64, String>,
    dims: std::collections::HashMap<i64, String>,
}

impl<'c> FactText<'c> {
    fn new(conn: &'c rusqlite::Connection) -> Self {
        Self {
            conn,
            subjects: Default::default(),
            paths: Default::default(),
            dims: Default::default(),
        }
    }

    fn subject(&mut self, id: Option<i64>) -> rusqlite::Result<(Option<String>, Option<String>)> {
        let Some(id) = id else {
            return Ok((None, None));
        };
        if let Some(hit) = self.subjects.get(&id) {
            return Ok(hit.clone());
        }
        let found: (Option<String>, Option<String>) = self
            .conn
            .prepare_cached("SELECT kind, uri FROM fact_subject WHERE id = ?1")?
            .query_row([id], |r| Ok((Some(r.get(0)?), Some(r.get(1)?))))?;
        self.subjects.insert(id, found.clone());
        Ok(found)
    }

    fn path(&mut self, id: Option<i64>) -> rusqlite::Result<Option<String>> {
        Self::text(
            self.conn,
            &mut self.paths,
            "SELECT path FROM fact_path WHERE id = ?1",
            id,
        )
    }

    fn dims(&mut self, id: Option<i64>) -> rusqlite::Result<Option<String>> {
        Self::text(
            self.conn,
            &mut self.dims,
            "SELECT json FROM fact_dims WHERE id = ?1",
            id,
        )
    }

    fn text(
        conn: &rusqlite::Connection,
        cache: &mut std::collections::HashMap<i64, String>,
        sql: &str,
        id: Option<i64>,
    ) -> rusqlite::Result<Option<String>> {
        let Some(id) = id else {
            return Ok(None);
        };
        if let Some(hit) = cache.get(&id) {
            return Ok(Some(hit.clone()));
        }
        let found: String = conn.prepare_cached(sql)?.query_row([id], |r| r.get(0))?;
        cache.insert(id, found.clone());
        Ok(Some(found))
    }
}

pub(crate) fn insert_fact(
    conn: &rusqlite::Connection,
    f: &NewFact,
    capture_id: i64,
) -> rusqlite::Result<i64> {
    let subject = subject_id(conn, f.subject.as_deref())?;
    let path = interned(conn, "fact_path", "path", f.path.as_deref())?;
    let dims = interned(conn, "fact_dims", "json", f.dims_json.as_deref())?;
    conn.prepare_cached(
        "INSERT INTO fact
           (capture_id, measure_id, value, numerator, denominator, subject_id, path_id, line,
            severity, rule, detail, dims_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        capture_id,
        f.measure_id,
        f.value,
        f.numerator,
        f.denominator,
        subject,
        path,
        f.line,
        f.severity,
        f.rule,
        f.detail,
        dims,
    ])?;
    Ok(conn.last_insert_rowid())
}

/// The `fact_subject` id of the subject ref, added when new (its kind
/// derived from the ref); `None` when the fact names no subject. A subject
/// that isn't a ref is refused ([`check_subject`] says so first, with the
/// fact's measure; this is the backstop for any other writer).
fn subject_id(conn: &rusqlite::Connection, subject: Option<&str>) -> rusqlite::Result<Option<i64>> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let found = conn
        .prepare_cached("SELECT id FROM fact_subject WHERE uri = ?1")?
        .query_row(params![subject], |r| r.get(0))
        .optional()?;
    if found.is_some() {
        return Ok(found);
    }
    let kind = oxplow_domain::uri::build::resource_of(subject).ok_or_else(|| {
        rusqlite::Error::ToSqlConversionFailure(
            format!("a fact's subject must be a URI (`oxplow:<extension>/<resource>?…`), not `{subject}`").into(),
        )
    })?;
    conn.prepare_cached("INSERT INTO fact_subject (uri, kind) VALUES (?1, ?2)")?
        .execute(params![subject, kind])?;
    Ok(Some(conn.last_insert_rowid()))
}

/// Refuse a fact whose subject isn't a ref, naming the subject.
fn check_subject(f: &NewFact) -> Result<(), DomainError> {
    match f.subject.as_deref() {
        Some(s) if oxplow_domain::uri::build::resource_of(s).is_none() => {
            Err(DomainError::Invalid(format!(
                "a fact's subject must be a URI (like `oxplow:oxplow/file?path=src/a.rs`), not `{s}`"
            )))
        }
        _ => Ok(()),
    }
}

/// The id of `value` in the one-column dictionary `table`, added when new.
fn interned(
    conn: &rusqlite::Connection,
    table: &str,
    column: &str,
    value: Option<&str>,
) -> rusqlite::Result<Option<i64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let found = conn
        .prepare_cached(&format!("SELECT id FROM {table} WHERE {column} = ?1"))?
        .query_row(params![value], |r| r.get(0))
        .optional()?;
    if found.is_some() {
        return Ok(found);
    }
    conn.prepare_cached(&format!("INSERT INTO {table} ({column}) VALUES (?1)"))?
        .execute(params![value])?;
    Ok(Some(conn.last_insert_rowid()))
}

/// A JSON path naming one key of a cube bucket's `dims_key` object (keys
/// hold dots: `oxplow.severity`).
fn dims_path(key: &str) -> String {
    format!("$.\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
}

/// [`SqliteFactStore::cube_cells`]' reads: whether a bucket lacks a bound,
/// the narrowed producers, and the plotted buckets.
/// The `WITH` of a cube cells read: the measure's distinct `dims_key`s
/// (`k`) and those that pass `pass`, with their `group` (`p`). Both are
/// `MATERIALIZED`: worked out once, not per bucket row (a co-routine `k`
/// re-ran its DISTINCT for every row).
fn cube_cells_keys(group: &str, pass: &str) -> String {
    format!(
        "WITH k AS MATERIALIZED (SELECT DISTINCT mc.dims_key FROM metric_cube mc
                      JOIN metric_capture c ON c.id = mc.capture_id
                     WHERE mc.measure_id = ?1 AND (?2 IS NULL OR c.stream_id = ?2)),
              p AS MATERIALIZED (SELECT k.dims_key, {group} AS grp FROM k WHERE {pass})"
    )
}

fn cube_cells_sql(
    conn: &rusqlite::Connection,
    measure_id: i64,
    stream: Option<i64>,
    query: &CubeCellQuery,
) -> rusqlite::Result<CubeCells> {
    use rusqlite::types::Value;
    // Many buckets share a `dims_key`: the filter, bounds and group dim are
    // read once per distinct key (`k`), and the buckets join the keys that
    // pass (`p`), so `json_extract` runs per key, not per row.
    /// The parameters, numbered as they are added: `?1` the measure, `?2`
    /// the stream.
    struct Params(Vec<Value>);
    impl Params {
        fn add(&mut self, v: impl Into<Value>) -> String {
            self.0.push(v.into());
            format!("?{}", self.0.len())
        }
        fn dim(&mut self, key: &str) -> String {
            format!("json_extract(k.dims_key, {})", self.add(dims_path(key)))
        }
    }
    let mut params = Params(vec![measure_id.into(), stream.into()]);
    let missing: Vec<String> = query
        .bounds
        .iter()
        .map(|b| format!("{} IS NULL", params.dim(b)))
        .collect();
    let mut passes: Vec<String> = query
        .bounds
        .iter()
        .map(|b| format!("{} = '1'", params.dim(b)))
        .collect();
    for (k, v) in &query.eq {
        let d = params.dim(k);
        passes.push(format!("{d} = {}", params.add(v.clone())));
    }
    let group = match &query.group_by {
        Some(g) => params.dim(g),
        None => "NULL".into(),
    };
    let from = params.add(query.from.map(ts_to_string));
    let to = params.add(query.to.map(ts_to_string));
    let unbounded_flag = if missing.is_empty() {
        "0".to_string()
    } else {
        missing.join(" OR ")
    };
    let passing = if passes.is_empty() {
        "1".to_string()
    } else {
        passes.join(" AND ")
    };
    let keys = cube_cells_keys(&group, &passing);
    let scope = "FROM metric_cube mc JOIN p ON p.dims_key = mc.dims_key
                 JOIN metric_capture c ON c.id = mc.capture_id
                WHERE mc.measure_id = ?1 AND (?2 IS NULL OR c.stream_id = ?2)";
    // The window's parameters come last: a statement without them binds
    // the ones before.
    let statement = |sql: String| -> rusqlite::Result<(rusqlite::Statement<'_>, Vec<Value>)> {
        let stmt = conn.prepare(&sql)?;
        let bound = params.0[..stmt.parameter_count()].to_vec();
        Ok((stmt, bound))
    };

    let unbounded = !missing.is_empty() && {
        let (mut stmt, bound) = statement(format!(
            "{keys} SELECT 1 FROM k WHERE {unbounded_flag} LIMIT 1"
        ))?;
        stmt.exists(rusqlite::params_from_iter(bound))?
    };
    if unbounded {
        return Ok(CubeCells {
            unbounded,
            ..Default::default()
        });
    }
    let narrowed = {
        let (mut stmt, bound) = statement(format!(
            "{keys} SELECT DISTINCT mc.producer {scope} ORDER BY mc.producer"
        ))?;
        let producers = stmt
            .query_map(rusqlite::params_from_iter(bound), |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        producers
    };
    let grouped = if query.group_by.is_some() {
        " AND p.grp IS NOT NULL"
    } else {
        ""
    };
    let (mut stmt, bound) = statement(format!(
        "{keys} SELECT c.id, p.grp, mc.fact_count, mc.value_sum, mc.value_min, mc.value_max,
                    mc.numerator, mc.denominator
               {scope}{grouped}
                AND ({from} IS NULL OR c.captured_at >= {from})
                AND ({to} IS NULL OR c.captured_at <= {to})
              ORDER BY c.captured_at ASC, c.id ASC, mc.dims_key ASC"
    ))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bound), |r| {
            Ok(CubeCellRow {
                capture_id: r.get(0)?,
                group: r.get(1)?,
                fact_count: r.get(2)?,
                value_sum: r.get(3)?,
                value_min: r.get(4)?,
                value_max: r.get(5)?,
                numerator: r.get(6)?,
                denominator: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(CubeCells {
        unbounded: false,
        narrowed,
        rows,
    })
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// The cube read cache: the answers served for one `cube_version`.
///
/// Keyed by `(measure_id, stream, query)`: the same measure read for two
/// streams or two filters is two answers. The whole map is dropped when the
/// version moves rather than evicted per entry: a version change means every
/// measure's buckets may have shifted, and it bounds the map to the reads
/// made within a single version. An answer holds only the buckets one read
/// plots, never a measure's whole history.
#[derive(Default)]
struct CubeCellsCache {
    version: i64,
    entries: HashMap<(i64, Option<i64>, String), Arc<CubeCells>>,
}

impl CubeCellsCache {
    fn get(&self, version: i64, key: &(i64, Option<i64>, String)) -> Option<Arc<CubeCells>> {
        (self.version == version)
            .then(|| self.entries.get(key).cloned())
            .flatten()
    }

    fn put(&mut self, version: i64, key: (i64, Option<i64>, String), cells: Arc<CubeCells>) {
        // A moved version invalidates EVERY measure, not just this one — the
        // trigger fires for any cube row, and we can't tell which measure it
        // belonged to. Dropping the map is both correct and what bounds it.
        if self.version != version {
            self.version = version;
            self.entries.clear();
        }
        self.entries.insert(key, cells);
    }
}

/// The event a capture write logs with it: built from the new capture's id
/// and validated against `schemas` on append.
pub struct CaptureEvent {
    pub vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
    pub build: Box<dyn Fn(i64) -> oxplow_domain::Envelope + Send + Sync>,
}

/// The paths HEAD changed in a worktree's tree at a delta capture `c`'s
/// snapshot, besides its own rows: `head_file_log` entries `h` since the
/// stream's snapshot before it, each path at its latest entry, unless a row of
/// the stream's own log still counts for the path there. Join it after
/// `FROM metric_capture c`; `h.oid IS NULL` is a file HEAD dropped. A delta
/// capture restates these (`SqliteSnapshotStore::list_delta_files`' HEAD
/// part; `v_tree_fact` and `v_change_fact` spell the same).
const HEAD_CHANGED_AT_CAPTURE: &str = "JOIN head_file_log h
       ON h.stream_id = c.stream_id
      AND h.after_snapshot < c.snapshot_id
      AND h.after_snapshot >= coalesce(
            (SELECT s.id FROM snapshot s
              WHERE s.id < c.snapshot_id AND s.stream_id = c.stream_id
              ORDER BY s.id DESC LIMIT 1), 0)
      AND h.id = (SELECT h2.id FROM head_file_log h2
                   WHERE h2.stream_id = h.stream_id AND h2.path = h.path
                     AND h2.after_snapshot < c.snapshot_id
                   ORDER BY h2.after_snapshot DESC, h2.id DESC LIMIT 1)
      AND NOT EXISTS (SELECT 1 FROM file_snapshot f
                       WHERE f.stream_id = h.stream_id AND f.path = h.path
                         AND f.snapshot_id IS NOT NULL AND f.snapshot_id <= c.snapshot_id
                         AND (f.yielded_after IS NULL OR f.yielded_after >= c.snapshot_id))";

/// The whole tree at each of `anchors`' snapshots (a table or subquery with
/// `stream_id`, `snapshot_id` and `keys`): `(keys.., stream_id, anchor, path,
/// storage)` per path, tombstones included — each path's latest log row up
/// to the anchor that still counted (`yielded_after`), else HEAD's file then
/// (`head_file_log`, a worktree's; HEAD having no file reads as `deleted`).
/// `SqliteSnapshotStore::tree_at`'s tree; `v_tree_fact` spells the same.
fn anchored_tree_sql(anchors: &str, keys: &[&str]) -> String {
    let select: String = keys.iter().map(|k| format!("a.{k} AS {k}, ")).collect();
    let part: String = keys.iter().map(|k| format!("t.{k}, ")).collect();
    let cols: String = keys.iter().map(|k| format!("{k}, ")).collect();
    format!(
        "SELECT {cols}stream_id, anchor, path, storage FROM (
           SELECT t.*, ROW_NUMBER() OVER (
                    PARTITION BY {part}t.stream_id, t.anchor, t.path
                    ORDER BY t.src DESC, t.ord DESC, t.seq DESC
                  ) AS rn
             FROM (
               SELECT {select}a.stream_id AS stream_id, a.snapshot_id AS anchor,
                      fs.path AS path, fs.storage AS storage,
                      1 AS src, fs.snapshot_id AS ord, fs.id AS seq
                 FROM {anchors} a
                 JOIN file_snapshot fs
                   ON fs.stream_id = a.stream_id
                  AND fs.snapshot_id IS NOT NULL
                  AND fs.snapshot_id <= a.snapshot_id
                WHERE fs.yielded_after IS NULL OR fs.yielded_after >= a.snapshot_id
               UNION ALL
               SELECT {select}a.stream_id, a.snapshot_id, h.path,
                      CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END,
                      0, h.after_snapshot, h.id
                 FROM {anchors} a
                 JOIN head_file_log h
                   ON h.stream_id = a.stream_id AND h.after_snapshot < a.snapshot_id
             ) t
         ) WHERE rn = 1"
    )
}

/// The statement behind [`SqliteFactStore::scanned_paths_for_captures`] for
/// `n` capture ids (each `IN (…)` list takes the ids once).
///
/// The arms are `UNION ALL` under one `DISTINCT`, not a compound `UNION`: a
/// compound select merges its arms in order, so the planner walked a stream's
/// whole `file_snapshot` by path per capture to deliver the first arm sorted
/// (500 delta captures on a 238k-row table: 284 s, now 0.2–0.8 s, the same
/// rows). A full capture's arm lists tree paths without a window.
fn scanned_paths_sql(n: usize) -> String {
    let placeholders = vec!["?"; n].join(", ");
    // Mirrors `latest_tree_facts`' three scan kinds: delta = the
    // snapshot's own paths; full = the reconstructed tree as-of the
    // snapshot; asserted = exactly the paths it emitted facts for.
    let full = format!(
        "(SELECT id AS capture_id, stream_id, snapshot_id FROM metric_capture
                       WHERE snapshot_id IS NOT NULL AND status = 'done' AND scan_kind = 'full'
                         AND id IN ({placeholders}))"
    );
    // The paths of the tree `anchored_tree_sql` rebuilds, without its
    // window: each path's latest row picks a `storage`, which this read
    // doesn't use, so every path with a row that counted at the anchor
    // (and HEAD's, a worktree's) is the same set.
    let tree = format!(
        "SELECT a.capture_id AS capture_id, fs.path AS path
                       FROM {full} a
                       JOIN file_snapshot fs
                         ON fs.stream_id = a.stream_id
                        AND fs.snapshot_id IS NOT NULL
                        AND fs.snapshot_id <= a.snapshot_id
                      WHERE fs.yielded_after IS NULL OR fs.yielded_after >= a.snapshot_id
                     UNION ALL
                     SELECT a.capture_id, h.path
                       FROM {full} a
                       JOIN head_file_log h
                         ON h.stream_id = a.stream_id AND h.after_snapshot < a.snapshot_id"
    );
    format!(
        "SELECT DISTINCT id, path FROM (
                     SELECT c.id, fs.path
                       FROM metric_capture c
                       JOIN file_snapshot fs
                         ON fs.snapshot_id = c.snapshot_id
                        AND fs.stream_id = c.stream_id
                      WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
                        AND c.scan_kind = 'delta'
                        AND c.id IN ({placeholders})
                        AND NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                         WHERE x.capture_id = c.id AND x.path = fs.path)
                     UNION ALL
                     SELECT c.id, h.path
                       FROM metric_capture c
                       {HEAD_CHANGED_AT_CAPTURE}
                      WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
                        AND c.scan_kind = 'delta'
                        AND c.id IN ({placeholders})
                        AND NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                         WHERE x.capture_id = c.id AND x.path = h.path)
                     UNION ALL
                     SELECT t.capture_id, t.path FROM ({tree}) t
                      WHERE NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                        WHERE x.capture_id = t.capture_id AND x.path = t.path)
                     UNION ALL
                     SELECT c.id, fpath.path
                       FROM metric_capture c
                       JOIN fact f ON f.capture_id = c.id
                       JOIN fact_path fpath ON fpath.id = f.path_id
                      WHERE c.scan_kind = 'asserted'
                        AND c.status = 'done'
                        AND c.id IN ({placeholders}))"
    )
}

#[derive(Clone)]
pub struct SqliteFactStore {
    db: Database,
    cube_cells: Arc<Mutex<CubeCellsCache>>,
}

impl SqliteFactStore {
    /// Why the ingest would refuse facts with these dimensions, if it
    /// would: the first bare key, named with its conformed one. A
    /// producer asks before it records, so a refused run is a failed run
    /// rather than a capture rolled back behind one reported as recorded.
    pub async fn refused_dims(&self, dims: Vec<String>) -> Result<Option<String>, DomainError> {
        self.db
            .read(move |conn| {
                for d in &dims {
                    match check_dims_tx(conn, Some(d)) {
                        Ok(()) => {}
                        Err(DomainError::Invalid(why)) => return Ok(Some(why)),
                        Err(e) => return Err(e),
                    }
                }
                Ok(None)
            })
            .await
    }

    /// The database this store reads, for reads that go through the
    /// semantic layer instead (entity metrics).
    pub fn database(&self) -> Database {
        self.db.clone()
    }

    pub fn new(db: Database) -> Self {
        Self {
            db,
            cube_cells: Arc::new(Mutex::new(CubeCellsCache::default())),
        }
    }

    // --- catalogs ---------------------------------------------------------

    /// Insert or update (by `key`) a measure; returns its row id. `created_at` is
    /// preserved across updates.
    pub async fn upsert_measure(&self, m: NewMeasure) -> Result<i64, DomainError> {
        self.db
            .transaction(move |tx| upsert_measure_tx(tx, &m))
            .await
    }

    pub async fn get_measure(&self, key: &str) -> Result<Option<Measure>, DomainError> {
        let key = key.to_string();
        self.db.call(move |conn| get_measure_tx(conn, &key)).await
    }

    pub async fn list_measures(&self) -> Result<Vec<Measure>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!("SELECT {MEASURE_COLS} FROM measure ORDER BY key");
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map([], row_to_measure)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Insert or update (by `key`) a dimension in the conformed catalog.
    ///
    /// A change to `promoted` changes the cube's GRAIN (`dims_key` buckets by
    /// every promoted dim), so it invalidates the WHOLE cube in the same
    /// transaction — otherwise a pre-promotion bucket lacks the new key and a
    /// newly-eligible `dim_eq`/`group_by` read serves explicit 0s over real
    /// history (review; V64 states the rule its migration honors by
    /// hand). Change-detected — `seed_catalog` re-upserts every dim at boot,
    /// and an unconditional wipe would re-fold the cube every start (the
    /// lesson). A brand-new dim arriving already-promoted also clears: facts
    /// may have carried the key in `dims_json` before the catalog knew it.
    pub async fn upsert_dimension(&self, d: NewDimension) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| upsert_dimension_tx(tx, &d))
            .await
    }

    pub async fn list_dimensions(&self) -> Result<Vec<Dimension>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!("SELECT {DIM_COLS} FROM dimension ORDER BY key");
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map([], row_to_dimension)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Insert or update (by `key`) a metric spec; returns its row id. `created_at`
    /// is preserved across updates.
    pub async fn upsert_spec(&self, s: NewMetricSpec) -> Result<i64, DomainError> {
        self.db.transaction(move |tx| upsert_spec_tx(tx, &s)).await
    }

    pub async fn get_spec(&self, key: &str) -> Result<Option<MetricSpec>, DomainError> {
        let key = key.to_string();
        self.db.call(move |conn| get_spec_tx(conn, &key)).await
    }

    /// [`catalog_enabled_tx`] on the read connection.
    pub async fn catalog_enabled(&self, key: &str) -> Result<Option<bool>, DomainError> {
        let key = key.to_string();
        self.db
            .call(move |conn| catalog_enabled_tx(conn, &key))
            .await
    }

    pub async fn list_specs(&self) -> Result<Vec<MetricSpec>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!("SELECT {SPEC_COLS} FROM metric_spec ORDER BY key");
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_spec)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Remove a spec by key (idempotent — a missing key is a no-op). The prune
    /// primitive `seed_catalog` uses to reconcile the `metric_spec` table down to
    /// exactly the enabled set (a disabled metric's row is deleted so all
    /// spec-driven reads go empty).
    pub async fn delete_spec(&self, key: &str) -> Result<(), DomainError> {
        let key = key.to_string();
        self.db
            .call(move |conn| {
                conn.execute("DELETE FROM metric_spec WHERE key = ?1", params![key])?;
                Ok(())
            })
            .await
    }

    /// Whether any spec currently sources this measure. Because `seed_catalog`
    /// prunes disabled specs, the `metric_spec` table equals the *enabled* set —
    /// so this is the producer collection gate: no active metric consumes the
    /// measure ⇒ the producer skips writing its facts (stop-collecting).
    pub async fn measure_has_active_spec(&self, measure_key: &str) -> Result<bool, DomainError> {
        let measure_key = measure_key.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM metric_spec WHERE source_measure = ?1)",
                    params![measure_key],
                    |r| r.get::<_, bool>(0),
                )
            })
            .await
    }

    // --- captures + facts -------------------------------------------------

    /// Insert one capture; returns its id. `captured_at` defaults to now.
    pub async fn record_capture(&self, c: NewMetricCapture) -> Result<i64, DomainError> {
        self.db.call(move |conn| insert_capture(conn, &c)).await
    }

    /// Atomically insert a capture plus all of its facts in one transaction. Each
    /// fact's `capture_id` is forced to the new capture's id, so a producer can't
    /// leave a half-written graph behind on a crash mid-write. Returns the
    /// capture id.
    pub async fn record_facts(
        &self,
        capture: NewMetricCapture,
        facts: Vec<NewFact>,
    ) -> Result<i64, DomainError> {
        self.record_facts_logged(capture, facts, None).await
    }

    /// [`Self::record_facts`], and when `log` is given, the event it builds
    /// from the new capture's id appended in the same transaction (P3.6:
    /// `test.run.recorded` commits with the run). A capture already recorded
    /// under its idempotency key writes nothing — no event either, the first
    /// write logged it.
    pub async fn record_facts_logged(
        &self,
        capture: NewMetricCapture,
        facts: Vec<NewFact>,
        log: Option<CaptureEvent>,
    ) -> Result<i64, DomainError> {
        let measures: std::collections::BTreeSet<i64> =
            facts.iter().map(|f| f.measure_id).collect();
        let producer = capture.producer.clone();
        let result = self
            .db
            .transaction(move |tx| {
                let capture_id = record_facts_tx(tx, &capture, &facts, log.as_ref())?;
                Ok(capture_id)
            })
            .await;
        // New facts can introduce a producer to their own measures. Told
        // AFTER the commit, and only on success — a rolled-back write
        // changed nothing.
        if result.is_ok() {
            self.db.memo().facts_written(measures, &producer);
        }
        result
    }

    /// Record a test run with per-case results: the capture, the
    /// per-case facts that say something new ([`test_case_writes`] against
    /// each test's summary on the capture's branch), and every case's
    /// summary row — one transaction. A replay under the capture's
    /// idempotency key returns the recorded run and changes nothing.
    pub async fn record_test_run(
        &self,
        capture: NewMetricCapture,
        cases: Vec<TestCaseResult>,
        case_measure: i64,
        duration_measure: Option<i64>,
        log: Option<CaptureEvent>,
    ) -> Result<i64, DomainError> {
        let written_by = capture.producer.clone();
        let result = self
            .db
            .transaction(move |tx| {
                if let Some(key) = capture.idempotency_key.as_deref() {
                    let existing: Option<i64> = tx
                        .query_row(
                            "SELECT id FROM metric_capture WHERE idempotency_key = ?1",
                            params![key],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(map_sql_err)?;
                    if let Some(id) = existing {
                        return Ok(id);
                    }
                }
                let stream = capture.stream_id;
                let branch = capture.branch.clone().unwrap_or_default();
                let producer = capture.producer.clone();
                let when = capture.captured_at.unwrap_or_else(Timestamp::now);
                let at = ts_to_string(when);
                // Its own copy per attempt: the retried closure keeps the
                // input to try again with.
                let mut capture = capture.clone();
                capture.captured_at = Some(when);
                let prev = test_case_stats_tx(tx, stream, &branch, &producer)?;
                let mut facts = Vec::new();
                for case in &cases {
                    let (status, duration) = test_case_writes(prev.get(&case.subject), case);
                    if status {
                        facts.push(NewFact {
                            subject: Some(case.subject.clone()),
                            dims_json: case.dims_json.clone(),
                            ..NewFact::new(case_measure, 1.0)
                        });
                    }
                    if let (true, Some(measure), Some(ms)) = (duration, duration_measure, case.time_ms) {
                        facts.push(NewFact {
                            subject: Some(case.subject.clone()),
                            dims_json: case.dims_json.clone(),
                            ..NewFact::new(measure, ms)
                        });
                    }
                }
                let capture_id = record_facts_tx(tx, &capture, &facts, log.as_ref())?;
                let mut upsert = tx
                    .prepare_cached(
                        "INSERT INTO test_case_stat
                           (stream_id, branch, producer, subject, last_status, last_ms, recorded_ms,
                            max_ms, timed_runs, total_ms, runs, failures, flips, first_seen_at,
                            last_seen_at, last_failed_at, last_passed_at, last_run_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?8, coalesce(?6, 0), 1, ?9, 0, ?10,
                                 ?10, CASE WHEN ?5 = 'failed' THEN ?10 END,
                                 CASE WHEN ?5 = 'passed' THEN ?10 END, ?11)
                         ON CONFLICT (stream_id, branch, producer, subject) DO UPDATE SET
                           flips = flips + (last_status <> excluded.last_status),
                           last_status = excluded.last_status,
                           last_ms = coalesce(excluded.last_ms, last_ms),
                           recorded_ms = coalesce(excluded.recorded_ms, recorded_ms),
                           max_ms = CASE WHEN excluded.last_ms IS NULL THEN max_ms
                                         ELSE max(coalesce(max_ms, excluded.last_ms), excluded.last_ms) END,
                           timed_runs = timed_runs + excluded.timed_runs,
                           total_ms = total_ms + excluded.total_ms,
                           runs = runs + 1,
                           failures = failures + excluded.failures,
                           last_seen_at = excluded.last_seen_at,
                           last_failed_at = coalesce(excluded.last_failed_at, last_failed_at),
                           last_passed_at = coalesce(excluded.last_passed_at, last_passed_at),
                           last_run_id = excluded.last_run_id",
                    )
                    .map_err(map_sql_err)?;
                for case in &cases {
                    let (_, duration) = test_case_writes(prev.get(&case.subject), case);
                    let recorded = if duration { case.time_ms } else { None };
                    upsert
                        .execute(params![
                            stream,
                            branch,
                            producer,
                            case.subject,
                            case.status,
                            case.time_ms,
                            recorded,
                            i64::from(case.time_ms.is_some()),
                            i64::from(case.status == "failed"),
                            at,
                            capture_id,
                        ])
                        .map_err(map_sql_err)?;
                }
                drop(upsert);
                Ok(capture_id)
            })
            .await;
        if result.is_ok() {
            self.db.memo().facts_written(
                [case_measure].into_iter().chain(duration_measure),
                &written_by,
            );
        }
        result
    }

    /// Every test's summary on `(stream, branch, producer)`.
    pub async fn test_case_stats(
        &self,
        stream_id: i64,
        branch: Option<String>,
        producer: &str,
    ) -> Result<Vec<TestCaseStat>, DomainError> {
        let branch = branch.unwrap_or_default();
        let producer = producer.to_string();
        self.db
            .call_mut(move |conn| {
                let mut out: Vec<TestCaseStat> =
                    test_case_stats_tx(conn, stream_id, &branch, &producer)?
                        .into_values()
                        .collect();
                out.sort_by(|a, b| a.subject.cmp(&b.subject));
                Ok(out)
            })
            .await
    }

    /// Tell the memoized fact reads of `measures` that `producer` wrote
    /// facts for them — after a caller's own transaction recorded them
    /// through [`record_facts_tx`] and committed.
    pub fn facts_committed(&self, measures: impl IntoIterator<Item = i64>, producer: &str) {
        self.db.memo().facts_written(measures, producer);
    }

    pub async fn get_capture(&self, capture_id: i64) -> Result<Option<MetricCapture>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!("SELECT {CAPTURE_COLS} FROM metric_capture WHERE id = ?1");
                conn.query_row(&sql, params![capture_id], row_to_capture)
                    .optional()
            })
            .await
    }

    /// What `members` hold, per producer and trigger: how many captures and
    /// the newest id. An open analysis holds thousands (a token report every
    /// ~30 s); this is what a recompute asks first, so it reads rows only
    /// for what moved.
    pub async fn capture_groups(&self, members: Members) -> Result<Vec<CaptureGroup>, DomainError> {
        self.db
            .call(move |conn| {
                let (cond, arg) = members.condition(1);
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT producer, trigger, COUNT(*), MAX(id) FROM metric_capture
                      WHERE {cond} GROUP BY producer, trigger"
                ))?;
                let rows = stmt.query_map(params![arg], |r| {
                    Ok(CaptureGroup {
                        producer: r.get(0)?,
                        trigger: r.get(1)?,
                        count: r.get(2)?,
                        max_id: r.get(3)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// `members`' captures by `producers` with an id after `after_id`,
    /// oldest first (`after_id` 0: all of them).
    pub async fn captures_after(
        &self,
        members: Members,
        producers: Vec<String>,
        after_id: i64,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        if producers.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let (cond, arg) = members.condition(1);
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM metric_capture
                      WHERE {cond} AND id > ?2
                        AND producer IN (SELECT value FROM json_each(?3))
                      ORDER BY captured_at ASC, id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let producers = serde_json::to_string(&producers).expect("producers serialize");
                let rows = stmt.query_map(params![arg, after_id, producers], row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// `members`' captures with this `trigger` (a test, coverage or
    /// analysis run), oldest first.
    pub async fn captures_by_trigger(
        &self,
        members: Members,
        trigger: &str,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        let trigger = trigger.to_string();
        self.db
            .call(move |conn| {
                let (cond, arg) = members.condition(1);
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM metric_capture
                      WHERE {cond} AND trigger = ?2
                      ORDER BY captured_at ASC, id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(params![arg, trigger], row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Captures on a thread in a time window, filtered by `trigger` — the
    /// unified OBSERVE for run attribution now that the capture IS the run
    /// (T-E1). All agent-work runs (tests/coverage/analysis) stamp
    /// `trigger = "on-report"` regardless of their (per-analyzer, varying)
    /// producer, so one filter covers all three. Oldest-first.
    pub async fn captures_in_window_by_trigger(
        &self,
        thread_id: i64,
        trigger: &str,
        start: Timestamp,
        end: Option<Timestamp>,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        let trigger = trigger.to_string();
        let start = ts_to_string(start);
        let end = end.map(ts_to_string);
        self.db
            .call(move |conn| {
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM metric_capture
                      WHERE thread_id = ?1 AND trigger = ?2
                        AND captured_at >= ?3
                        AND (?4 IS NULL OR captured_at <= ?4)
                      ORDER BY captured_at ASC, id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![thread_id, trigger, start, end], row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Every capture recorded by the given producers (gauge keys / ingest
    /// kinds), oldest first — INCLUDING empty captures (a scan that found zero
    /// offenders writes a capture with no facts). The engine zero-fills a
    /// series from these so a count metric can drop back to zero. `stream`
    /// keeps one worktree's; `None` reads every stream's.
    pub async fn captures_for_producers(
        &self,
        producers: Vec<String>,
        stream: Option<i64>,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        self.captures_for_producers_between(producers, stream, None, None)
            .await
    }

    /// [`Self::captures_for_producers`] captured from `from` to `to`, both
    /// inclusive; an absent bound is open.
    pub async fn captures_for_producers_between(
        &self,
        producers: Vec<String>,
        stream: Option<i64>,
        from: Option<Timestamp>,
        to: Option<Timestamp>,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        if producers.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let placeholders = (1..=producers.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                // `status = 'done'` keeps the doc rule "non-done captures are
                // invisible to every fold" true for the in-memory fold and the
                // cube build, not just the SQL folds (review): a failed
                // capture is a recorded event, never a data point — folded in,
                // it emits a phantom repeat of prior state, and a complete-
                // scope count/sum would zero-splice it.
                let n = producers.len();
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM metric_capture
                      WHERE producer IN ({placeholders}) AND status = 'done'
                        AND (?{s} IS NULL OR stream_id = ?{s})
                        AND (?{f} IS NULL OR captured_at >= ?{f})
                        AND (?{t} IS NULL OR captured_at <= ?{t})
                      ORDER BY captured_at ASC, id ASC",
                    s = n + 1,
                    f = n + 2,
                    t = n + 3,
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let mut params: Vec<rusqlite::types::Value> =
                    producers.iter().cloned().map(Into::into).collect();
                params.push(stream.into());
                params.push(from.map(ts_to_string).into());
                params.push(to.map(ts_to_string).into());
                let rows = stmt.query_map(rusqlite::params_from_iter(params), row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The done captures of `producers` that `measure_id`'s cube hasn't
    /// folded: past their stream's watermark on `(captured_at, id)`, or every
    /// capture of a stream with no watermark. Oldest first, as
    /// [`Self::captures_for_producers`] lists them. A cube build reads these
    /// instead of every capture its producers ever made.
    ///
    /// This assumes captures arrive in time order within a stream. A capture
    /// recorded at a time it was given (placed in the past) moves the
    /// watermark back in its own transaction ([`recube_from_tx`]), so it is
    /// read here again. A backwards clock jump would still leave one out;
    /// the escape hatch is a rebuild.
    pub async fn uncubed_captures(
        &self,
        measure_id: i64,
        producers: Vec<String>,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        if producers.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let placeholders = (2..=producers.len() + 1)
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM metric_capture c
                      LEFT JOIN (SELECT stream_id AS w_stream, last_captured_at AS w_at,
                                        last_capture_id AS w_id,
                                        row_number() OVER (
                                          PARTITION BY stream_id
                                          ORDER BY last_captured_at DESC, last_capture_id DESC) AS w_rn
                                   FROM metric_cube_state WHERE measure_id = ?1) w
                        ON w.w_stream = c.stream_id AND w.w_rn = 1
                      WHERE c.producer IN ({placeholders}) AND c.status = 'done'
                        AND (w.w_stream IS NULL OR (c.captured_at, c.id) > (w.w_at, w.w_id))
                      ORDER BY c.captured_at ASC, c.id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let mut params: Vec<rusqlite::types::Value> = vec![measure_id.into()];
                params.extend(producers.iter().cloned().map(Into::into));
                let rows = stmt.query_map(rusqlite::params_from_iter(params), row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The newest done capture of `producers` in each stream (or in `stream`
    /// alone), or in each stream for each producer ([`NewestPer`]): newest by
    /// `(captured_at, id)`, the order [`Self::captures_for_producers`] lists
    /// them in. Ordered by stream, then producer.
    pub async fn newest_captures(
        &self,
        producers: Vec<String>,
        stream: Option<i64>,
        per: NewestPer,
    ) -> Result<Vec<MetricCapture>, DomainError> {
        if producers.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let placeholders = (1..=producers.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let partition = match per {
                    NewestPer::Stream => "stream_id",
                    NewestPer::StreamAndProducer => "stream_id, producer",
                };
                let sql = format!(
                    "SELECT {CAPTURE_COLS} FROM (
                       SELECT *, row_number() OVER (PARTITION BY {partition}
                                                    ORDER BY captured_at DESC, id DESC) AS n
                         FROM metric_capture
                        WHERE producer IN ({placeholders}) AND status = 'done'
                          AND (?{s} IS NULL OR stream_id = ?{s}))
                      WHERE n = 1 ORDER BY stream_id, producer",
                    s = producers.len() + 1
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let mut params: Vec<rusqlite::types::Value> =
                    producers.iter().cloned().map(Into::into).collect();
                params.push(stream.into());
                let rows = stmt.query_map(rusqlite::params_from_iter(params), row_to_capture)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The window's baseline and current capture of `producers`, as
    /// `(id, captured_at)`: the latest done capture placed at or before its
    /// start, and the latest at or before its end ([`CaptureWindow`] says
    /// how a capture is placed). One indexed newest-first read per producer
    /// and edge, instead of every capture the producers ever made.
    pub async fn window_captures(
        &self,
        producers: Vec<String>,
        window: CaptureWindow,
    ) -> Result<(Option<CaptureAt>, Option<CaptureAt>), DomainError> {
        if producers.is_empty() {
            return Ok((None, None));
        }
        self.db
            .call(move |conn| {
                let started = ts_to_string(window.started_at);
                let baseline = "CASE WHEN snapshot_id IS NOT NULL AND ?3 IS NOT NULL
                          THEN snapshot_id <= ?3 ELSE captured_at < ?4 END"
                    .to_string();
                let (members, members_value) = window.members.condition(5);
                let current = match window.ended_at {
                    None => "1".to_string(),
                    Some(_) => format!(
                        "CASE WHEN snapshot_id IS NOT NULL AND ?3 IS NOT NULL
                              THEN snapshot_id <= ?3 ELSE (captured_at <= ?4 OR {members}) END"
                    ),
                };
                let newest = |placement: &str,
                              snapshot: Option<i64>,
                              at: &str|
                 -> rusqlite::Result<Option<CaptureAt>> {
                    let sql = format!(
                        "SELECT id, captured_at FROM metric_capture
                          WHERE producer = ?1 AND status = 'done'
                            AND (?2 IS NULL OR stream_id = ?2) AND {placement}
                          ORDER BY captured_at DESC, id DESC LIMIT 1"
                    );
                    let mut stmt = conn.prepare_cached(&sql)?;
                    let mut best: Option<(String, i64)> = None;
                    for producer in &producers {
                        let mut params: Vec<rusqlite::types::Value> = vec![
                            producer.clone().into(),
                            window.stream.into(),
                            snapshot.into(),
                            at.to_string().into(),
                        ];
                        if placement.contains("?5") {
                            params.push(members_value.clone());
                        } else if !placement.contains("?3") {
                            // An open window's current reads no edge.
                            params.truncate(2);
                        }
                        let found = stmt
                            .query_row(rusqlite::params_from_iter(params), |r| {
                                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                            })
                            .optional()?;
                        if let Some((id, captured_at)) = found {
                            if best
                                .as_ref()
                                .is_none_or(|(b_at, b_id)| (&captured_at, id) > (b_at, *b_id))
                            {
                                best = Some((captured_at, id));
                            }
                        }
                    }
                    best.map(|(at, id)| Ok((id, string_to_ts(&at).map_err(ts_conv_err)?)))
                        .transpose()
                };
                let baseline_id = newest(&baseline, window.start_snapshot_id, &started)?;
                let current_id = match window.ended_at {
                    None => newest(&current, None, &started)?,
                    Some(end) => newest(&current, window.end_snapshot_id, &ts_to_string(end))?,
                };
                Ok((baseline_id, current_id))
            })
            .await
    }

    /// The `detail` of those of `fact_ids` that have one: a finding's
    /// message. Bulk reads leave it out ([`FACT_ROW_COLS_SLIM`]); this is how
    /// the few facts something displays get theirs.
    pub async fn fact_details(
        &self,
        fact_ids: Vec<i64>,
    ) -> Result<std::collections::HashMap<i64, String>, DomainError> {
        if fact_ids.is_empty() {
            return Ok(Default::default());
        }
        let ids =
            serde_json::to_string(&fact_ids).map_err(|e| DomainError::Invariant(e.to_string()))?;
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, detail FROM fact
                      WHERE id IN (SELECT value FROM json_each(?1)) AND detail IS NOT NULL",
                )?;
                let rows = stmt.query_map([ids], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()
            })
            .await
    }

    /// All facts of a measure, joined to their capture for the spine, oldest
    /// capture first.
    pub async fn facts_for_measure(&self, measure_id: i64) -> Result<Vec<FactRow>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = crate::fact_chain::held_facts_sql("?1", crate::fact_chain::Holders::All);
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![measure_id], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// [`Self::facts_for_measure`] bounded to one stream, SQL-side.
    /// A request's delta reads are per-worktree by definition — loading every
    /// stream's history just to drop it in Rust made each panel refetch pay
    /// for the whole table.
    pub async fn facts_for_measure_in_stream(
        &self,
        measure_id: i64,
        stream_id: i64,
    ) -> Result<Vec<FactRow>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = crate::fact_chain::held_facts_sql(
                    "?1",
                    crate::fact_chain::Holders::Stream("?2"),
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![measure_id, stream_id], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    // --- the aggregate cube (V62) --------------------------------
    //
    // The cube is an ACCELERATOR and is DISPOSABLE: every row here is derivable
    // from `fact`, and dropping them all costs only speed. Nothing may read data
    // from the cube that the facts don't have. See `.context/metrics.md`.

    /// Every producer that has ever emitted a fact for this measure — the cube
    /// builder's capture-list seed.
    ///
    /// The builder is spec-INDEPENDENT (one cube serves every spec over the
    /// measure), so it folds every producer's captures. The read needs the
    /// narrower "producers matching THIS spec's filter" and derives that from the
    /// cube's own buckets rather than from the facts — deriving it from the facts
    /// is the 374k-row decode the cube exists to remove.
    /// Driven from CAPTURES (thousands) probing `idx_fact_measure_capture`, not
    /// from a DISTINCT over the measure's facts (hundreds of thousands). Same
    /// answer, ~4× cheaper on real data (8ms vs 32ms for `oxplow.test_case`) —
    /// and the builder runs this on every recording, so the constant matters.
    ///
    /// **Memoized**. This was the single biggest backend CPU sink in
    /// the profile — 309 s inclusive, ~46% of all backend CPU — not for
    /// want of an index (`idx_fact_measure_capture` covers it) but from call
    /// volume: it runs once per measure inside the cube build, the cube read
    /// fold, and the facts fallback, so every metric read pays it again for an
    /// answer that only changes when new facts land.
    ///
    /// The memo lives on [`Database`] rather than on this struct because the
    /// app builds several `SqliteFactStore`s over one `Database` — see
    /// [`crate::database::QueryMemo`]. A fact write adds its producer to its
    /// measures' memo instead of clearing it, so the scan below runs once per
    /// measure after start-up and again only after a prune deleted facts.
    pub async fn producers_for_measure(&self, measure_id: i64) -> Result<Vec<String>, DomainError> {
        let (generation, hit) = self.db.memo().producers_get(measure_id);
        if let Some(hit) = hit {
            return Ok(hit);
        }
        let producers = self
            .db
            .call(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT DISTINCT c.producer FROM metric_capture c
                      WHERE EXISTS (SELECT 1 FROM fact f
                                     WHERE f.capture_id = c.id AND f.measure_id = ?1)",
                )?;
                let rows = stmt.query_map(params![measure_id], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        // Declines to cache if a fact write landed while the query ran.
        self.db
            .memo()
            .producers_put(measure_id, generation, producers.clone());
        Ok(producers)
    }

    /// One bucket's `dims_key` of `measure_id`'s cube, or `None` when it has
    /// none: every bucket of a measure is built to one grain, so one tells it.
    pub async fn cube_sample_dims_key(
        &self,
        measure_id: i64,
    ) -> Result<Option<String>, DomainError> {
        self.db
            .call(move |conn| {
                conn.prepare_cached(
                    "SELECT dims_key FROM metric_cube WHERE measure_id = ?1 LIMIT 1",
                )?
                .query_row(params![measure_id], |r| r.get(0))
                .optional()
            })
            .await
    }

    /// Drop `measure_id`'s cube, its live state and watermarks, and fence any
    /// build in flight: the cube is disposable, and a different grain is
    /// folded again from the facts.
    pub async fn reset_cube(&self, measure_id: i64) -> Result<(), DomainError> {
        self.db
            .transaction(move |tx| {
                for sql in [
                    "DELETE FROM metric_cube WHERE measure_id = ?1",
                    "DELETE FROM metric_live_fact WHERE measure_id = ?1",
                    "DELETE FROM metric_cube_state WHERE measure_id = ?1",
                ] {
                    tx.execute(sql, params![measure_id]).map_err(map_sql_err)?;
                }
                tx.execute("UPDATE metric_cube_epoch SET epoch = epoch + 1", [])
                    .map_err(map_sql_err)?;
                Ok(())
            })
            .await
    }

    /// How far the cube is built for `(measure, stream)` — the newest capture
    /// folded in, as `(captured_at, id)` so it compares on the same key the fold
    /// orders by. `None` ⇒ nothing cubed yet.
    ///
    /// This is what disambiguates "no cube rows for capture N": state legitimately
    /// empty at N (a real value-0 point) vs N not cubed yet (fall back to facts).
    ///
    /// `metric_cube_state` rows are per BRANCH (V63); the stream's watermark is
    /// the MAX across them, which equals "the last capture folded" because the
    /// build processes a stream's captures in global `(captured_at, id)` order —
    /// every row it advances is the newest so far.
    pub async fn cube_watermark(
        &self,
        measure_id: i64,
        stream_id: i64,
    ) -> Result<Option<(Timestamp, i64)>, DomainError> {
        self.db
            .call(move |conn| {
                conn.prepare_cached(
                    "SELECT last_captured_at, last_capture_id FROM metric_cube_state
                      WHERE measure_id = ?1 AND stream_id = ?2
                      ORDER BY last_captured_at DESC, last_capture_id DESC
                      LIMIT 1",
                )?
                .query_row(params![measure_id, stream_id], |r| {
                    let at: String = r.get(0)?;
                    Ok((at, r.get::<_, i64>(1)?))
                })
                .optional()
            })
            .await?
            .map(|(at, id)| Ok((string_to_ts(&at).map_err(ts_conv_err)?, id)))
            .transpose()
            .map_err(map_sql_err)
    }

    /// The cube's global invalidation EPOCH — bumped by every wipe (prune with
    /// drops, a dim's promoted flip, a measure's scope change). The builder
    /// reads it before folding and `write_cube_rows` refuses to commit when it
    /// moved, so a wipe landing MID build can't be followed by a stale write
    /// that re-plants a watermark over rowless captures (review).
    pub async fn cube_epoch(&self) -> Result<i64, DomainError> {
        self.db
            .call(move |conn| {
                conn.prepare_cached("SELECT epoch FROM metric_cube_epoch WHERE id = 1")?
                    .query_row([], |r| r.get(0))
            })
            .await
    }

    /// Compact old per-run drill-in payloads: `NULL` out `detail_json` for
    /// captures beyond either retention bound — except a test run's
    /// (`test-detail`), which keeps its counts and failed cases, marked
    /// `"compacted": true` (a request's test outcome is read from them, and
    /// a request recorded again must not lose its old runs). Returns the
    /// number compacted.
    ///
    /// **Compaction, not deletion.** The capture row and every one of
    /// its facts survive, so no metric value, trend point, or count changes —
    /// only the Tests/Coverage detail for old runs is
    /// lost (a test run's passing cases). That is why this is safe to have ON by default, unlike
    /// `prune_aged_captures` (which deletes facts and stays opt-in).
    ///
    /// Two bounds, applied together — a capture is compacted if EITHER matches:
    /// - `max_per_producer`: keep detail only for the newest N captures of each
    ///   producer. The bound that actually holds a busy repo, where the payload
    ///   is ~0.5 MB per coverage run and age never catches up.
    /// - `older_than`: keep detail only for captures at/after this timestamp.
    ///   Reaches a project that has gone quiet, which a count cap never does.
    ///
    /// `None` disables that bound. Dedup is unaffected: `idempotency_key` is
    /// derived from `detail_json` at WRITE time and stored in its own column,
    /// so a replayed report still matches after the payload is gone.
    /// Checkpoint the WAL and truncate it back to zero.
    ///
    /// The WAL grows to the high-water mark of the biggest write burst — a
    /// metric rebuild pushed it to 169MB here — and **never shrinks on its own**:
    /// SQLite's automatic checkpoint is PASSIVE, which copies frames into the
    /// main database and restarts the WAL in place, reusing the space rather
    /// than returning it. Measured on that 169MB file, only **226 frames were
    /// live**, so this is purely a disk-footprint fix; readers index live frames,
    /// not file bytes, so a stale WAL costs nothing to read.
    ///
    /// Best-effort by design: `TRUNCATE` needs every reader to have moved past
    /// the frames it wants to reclaim, so under concurrent readers it can return
    /// busy and reclaim nothing. That's fine — it runs again tomorrow.
    pub async fn checkpoint_wal(&self) -> Result<(), DomainError> {
        self.db
            .call(move |conn| {
                conn.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
                Ok(())
            })
            .await
    }

    pub async fn compact_capture_details(
        &self,
        older_than: Option<Timestamp>,
        max_per_producer: Option<u32>,
    ) -> Result<u64, DomainError> {
        if older_than.is_none() && max_per_producer.is_none() {
            return Ok(0);
        }
        let cutoff = older_than.map(ts_to_string);
        let keep = max_per_producer.map(|n| n as i64);
        self.db
            .call(move |conn| {
                // One statement, both bounds. `ROW_NUMBER` ranks each producer's
                // captures newest-first so the count cap is per producer rather
                // than global — a chatty producer must not evict a quiet one's
                // detail.
                // A test run's detail keeps what a request's outcome reads from
                // it (its counts and its failed cases, `v_test_run` /
                // `v_test_case`), marked `compacted` so no later pass takes
                // it again; every other kind's goes.
                let n = conn.execute(
                    "UPDATE metric_capture SET detail_json = CASE
                       WHEN json_extract(detail_json, '$.kind') = 'test-detail' THEN json_set(
                         CASE WHEN json_type(detail_json, '$.payload.suites') = 'array'
                           THEN json_set(detail_json, '$.payload.suites', json((
                             SELECT json_group_array(json(json_set(s.value, '$.cases', json((
                                      SELECT json_group_array(json(t.value))
                                        FROM json_each(s.value, '$.cases') t
                                       WHERE json_extract(t.value, '$.status') = 'failed')))))
                               FROM json_each(detail_json, '$.payload.suites') s)))
                           ELSE detail_json END,
                         '$.compacted', json('true'))
                       END
                      WHERE detail_json IS NOT NULL
                        AND json_extract(detail_json, '$.compacted') IS NULL
                        AND id IN (
                          SELECT id FROM (
                            SELECT id, captured_at,
                                   ROW_NUMBER() OVER (
                                     PARTITION BY producer
                                     ORDER BY captured_at DESC, id DESC
                                   ) AS rn
                              FROM metric_capture
                             WHERE detail_json IS NOT NULL
                               AND json_extract(detail_json, '$.compacted') IS NULL
                          )
                          WHERE (?1 IS NOT NULL AND rn > ?1)
                             OR (?2 IS NOT NULL AND captured_at < ?2)
                        )",
                    params![keep, cutoff],
                )?;
                Ok(n as u64)
            })
            .await
    }

    /// `(capture count, newest capture id)` over `producers` — a cheap freshness
    /// token for a memoized read of those producers' series.
    ///
    /// **Capture-scoped, deliberately not fact-scoped.** A fact-derived token
    /// (`MAX(fact.capture_id)`) is WRONG here: a rescan that finds the file clean
    /// emits NO fact and supersedes the old count with 0, so the
    /// fact max never moves while the series changes. Counting the producers'
    /// captures sees those empty captures. `COUNT` as well as `MAX` so a delete
    /// that lowers the count still registers.
    ///
    /// Producer-scoped rather than global so the ~10s OTLP token captures (a
    /// different producer) don't invalidate a complexity/coverage series they
    /// cannot affect.
    pub async fn capture_token_for_producers(
        &self,
        producers: Vec<String>,
    ) -> Result<(i64, Option<i64>), DomainError> {
        if producers.is_empty() {
            return Ok((0, None));
        }
        self.db
            .call(move |conn| {
                let placeholders = (1..=producers.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT COUNT(*), MAX(id) FROM metric_capture
                      WHERE status = 'done' AND producer IN ({placeholders})"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                stmt.query_row(rusqlite::params_from_iter(producers.iter()), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
                })
            })
            .await
    }

    /// The cube's read-cache token (V72) — bumped by trigger on EVERY
    /// `metric_cube` insert/update/delete, cascades included.
    ///
    /// Distinct from [`Self::cube_epoch`], which fences concurrent WRITERS and
    /// deliberately does not move on an ordinary fold. This moves on every
    /// mutation, so a reader that saw version V is guaranteed the cube has not
    /// changed while V holds. See the V72 migration for why the two can't be
    /// one counter.
    pub async fn cube_version(&self) -> Result<i64, DomainError> {
        self.db
            .call(move |conn| {
                conn.prepare_cached("SELECT version FROM metric_cube_epoch WHERE id = 1")?
                    .query_row([], |r| r.get(0))
            })
            .await
    }

    /// Whether `(measure, stream, branch)` has a live-state partition yet — the
    /// existence of its `metric_cube_state` row. `false` means the branch's first
    /// capture hasn't been folded and the build must SEED the partition by
    /// replaying the history visible to it. Existence, not row count: a seeded
    /// partition may legitimately hold zero live facts.
    pub async fn cube_branch_seeded(
        &self,
        measure_id: i64,
        stream_id: i64,
        branch: Option<String>,
    ) -> Result<bool, DomainError> {
        // `''` = "no branch" throughout the cube tables (a WITHOUT ROWID PK
        // can't hold NULL). Known, accepted collision: a capture recording
        // `Some("")` would share the partition `None` gets — but git forbids
        // empty branch names and no producer fabricates one, and the fact
        // fold keys on `Option`, where they'd differ (audit note).
        let branch = branch.unwrap_or_default();
        self.db
            .call(move |conn| {
                conn.prepare_cached(
                    "SELECT 1 FROM metric_cube_state
                      WHERE measure_id = ?1 AND stream_id = ?2 AND branch = ?3",
                )?
                .query_row(params![measure_id, stream_id, branch], |_| Ok(()))
                .optional()
                .map(|r| r.is_some())
            })
            .await
    }

    /// The facts currently LIVE for `(measure, stream, branch)` — one branch
    /// partition of the fold's state, read back as whole facts so the caller
    /// buckets them with the same `dim_value` the read path uses (never a second
    /// dim-extraction implementation in SQL).
    pub async fn live_facts(
        &self,
        measure_id: i64,
        stream_id: i64,
        branch: Option<String>,
    ) -> Result<Vec<FactRow>, DomainError> {
        let branch = branch.unwrap_or_default();
        self.db
            .call(move |conn| {
                let sql = format!(
                    "SELECT {FACT_ROW_COLS_SLIM} FROM metric_live_fact lf
                       JOIN fact f ON f.id = lf.fact_id
                       JOIN metric_capture c ON c.id = f.capture_id
                      WHERE lf.measure_id = ?1 AND lf.stream_id = ?2 AND lf.branch = ?3
                      ORDER BY c.captured_at ASC, f.id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(
                    params![measure_id, stream_id, branch],
                    fact_row_mapper(conn)?,
                )?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// A **per-subject** partition's seed: for each `(producer, subject)` among
    /// the facts of `capture_ids` (the captures visible to the branch), every
    /// fact of the LATEST such capture, as `(producer, subject_key, fact_id)`.
    /// The subject key is the fold key — `subject_ref`, else `path`, else
    /// `scalar_key` — so this is exactly what replaying those captures
    /// oldest-first (evict the keys a capture restates, insert its facts)
    /// leaves standing, computed over the index instead of by loading the
    /// history (ten million per-case test facts took 25 s a seed).
    pub async fn live_seed_per_subject(
        &self,
        measure_id: i64,
        capture_ids: Vec<i64>,
        scalar_key: &str,
    ) -> Result<Vec<(String, String, i64)>, DomainError> {
        let ids = serde_json::to_string(&capture_ids).unwrap_or_else(|_| "[]".into());
        let scalar_key = scalar_key.to_string();
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "WITH ranked AS (
                       SELECT c.producer,
                              COALESCE(fs.uri, fp.path, ?3) AS subject_key,
                              f.id AS fact_id,
                              DENSE_RANK() OVER (
                                PARTITION BY c.producer, COALESCE(fs.uri, fp.path, ?3)
                                ORDER BY c.captured_at DESC, c.id DESC
                              ) AS latest
                         FROM fact f
                         JOIN metric_capture c ON c.id = f.capture_id
                         LEFT JOIN fact_subject fs ON fs.id = f.subject_id
                         LEFT JOIN fact_path fp ON fp.id = f.path_id
                        WHERE f.measure_id = ?1
                          AND c.id IN (SELECT value FROM json_each(?2))
                     )
                     SELECT producer, subject_key, fact_id FROM ranked WHERE latest = 1
                      ORDER BY producer, subject_key, fact_id",
                )?;
                let rows = stmt.query_map(params![measure_id, ids, scalar_key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Establish a branch's live partition in ONE transaction: drop whatever the
    /// partition holds and insert `(producer, subject_key, fact_id)` rows — the
    /// final state of the builder's in-memory replay of the history visible to
    /// this branch. Atomic so a torn seed leaves no half-partition: the branch's
    /// `metric_cube_state` row (the seeded marker) only lands later, with its
    /// first `write_cube_rows`, so a crash between the two re-seeds from scratch.
    pub async fn seed_live_state(
        &self,
        measure_id: i64,
        stream_id: i64,
        branch: Option<String>,
        facts: Vec<(String, String, i64)>,
    ) -> Result<(), DomainError> {
        let branch = branch.unwrap_or_default();
        self.db
            .transaction(move |tx| {
                tx.execute(
                    "DELETE FROM metric_live_fact
                      WHERE measure_id = ?1 AND stream_id = ?2 AND branch = ?3",
                    params![measure_id, stream_id, branch],
                )
                .map_err(map_sql_err)?;
                {
                    let mut insert = tx
                        .prepare_cached(
                            "INSERT OR IGNORE INTO metric_live_fact
                               (measure_id, stream_id, branch, producer, subject_key, fact_id)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        )
                        .map_err(map_sql_err)?;
                    for (producer, key, fact_id) in &facts {
                        insert
                            .execute(params![
                                measure_id, stream_id, branch, producer, key, fact_id
                            ])
                            .map_err(map_sql_err)?;
                    }
                }
                Ok(())
            })
            .await
    }

    /// Replace a capture's cube rows and advance its BRANCH's watermark,
    /// atomically. The delete makes a re-run of the same capture idempotent. The
    /// upsert's insert arm is also what creates the branch's `metric_cube_state`
    /// row — the "seeded" marker `cube_branch_seeded` reads.
    ///
    /// Returns `false` — writing NOTHING — when the cube epoch moved past
    /// `expected_epoch`: an invalidation landed after the builder planned this
    /// pass, so its in-memory progress describes wiped state. The stale pass
    /// must abandon; the next build folds from the post-wipe watermark.
    // Eight primitives, all storage-layer plumbing with distinct types-of-
    // meaning; a param struct would add ceremony at every call site for no
    // reader gain (same call CollectionService::new makes).
    #[allow(clippy::too_many_arguments)]
    pub async fn write_cube_rows(
        &self,
        measure_id: i64,
        stream_id: i64,
        branch: Option<String>,
        capture_id: i64,
        captured_at: Timestamp,
        rows: Vec<NewCubeRow>,
        expected_epoch: i64,
    ) -> Result<bool, DomainError> {
        let branch = branch.unwrap_or_default();
        let captured_at = ts_to_string(captured_at);
        self.db
            .transaction(move |tx| {
                let epoch: i64 = tx
                    .prepare_cached("SELECT epoch FROM metric_cube_epoch WHERE id = 1")
                    .map_err(map_sql_err)?
                    .query_row([], |r| r.get(0))
                    .map_err(map_sql_err)?;
                if epoch != expected_epoch {
                    return Ok(false);
                }
                tx.prepare_cached(
                    "DELETE FROM metric_cube WHERE measure_id = ?1 AND capture_id = ?2",
                )
                .map_err(map_sql_err)?
                .execute(params![measure_id, capture_id])
                .map_err(map_sql_err)?;
                {
                    let mut insert = tx
                        .prepare_cached(
                            "INSERT INTO metric_cube
                               (measure_id, capture_id, producer, dims_key, fact_count,
                                value_sum, value_min, value_max, numerator, denominator)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        )
                        .map_err(map_sql_err)?;
                    for r in &rows {
                        insert
                            .execute(params![
                                measure_id,
                                capture_id,
                                r.producer,
                                r.dims_key,
                                r.fact_count,
                                r.value_sum,
                                r.value_min,
                                r.value_max,
                                r.numerator,
                                r.denominator
                            ])
                            .map_err(map_sql_err)?;
                    }
                }
                tx.prepare_cached(
                    "INSERT INTO metric_cube_state
                       (measure_id, stream_id, branch, last_capture_id, last_captured_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(measure_id, stream_id, branch) DO UPDATE SET
                       last_capture_id = excluded.last_capture_id,
                       last_captured_at = excluded.last_captured_at",
                )
                .map_err(map_sql_err)?
                .execute(params![
                    measure_id,
                    stream_id,
                    branch,
                    capture_id,
                    captured_at
                ])
                .map_err(map_sql_err)?;
                Ok(true)
            })
            .await
    }

    /// Every cube bucket for a measure, oldest capture first, joined to its
    /// capture's spine. `stream` bounds it to one worktree; `None` reads every
    /// stream (each row still carries its own, so an unscoped read is a
    /// UNION, never a merge). A whole measure's history: for checks and
    /// tools; a read serves from [`Self::cube_cells`].
    pub async fn cube_rows_for_measure(
        &self,
        measure_id: i64,
        stream: Option<i64>,
    ) -> Result<Vec<CubeReadRow>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = "SELECT mc.producer, mc.dims_key, mc.fact_count, mc.value_sum,
                                  mc.value_min, mc.value_max, mc.numerator, mc.denominator,
                                  c.id, c.captured_at, c.stream_id, c.producer, c.branch,
                                  c.provenance, c.source, c.closest_vcs_rev
                             FROM metric_cube mc
                             JOIN metric_capture c ON c.id = mc.capture_id
                            WHERE mc.measure_id = ?1
                              AND (?2 IS NULL OR c.stream_id = ?2)
                            ORDER BY c.captured_at ASC, c.id ASC, mc.dims_key ASC";
                let mut stmt = conn.prepare_cached(sql)?;
                let rows = stmt.query_map(params![measure_id, stream], |r| {
                    let captured_at: String = r.get(9)?;
                    Ok(CubeReadRow {
                        producer: r.get(0)?,
                        dims_key: r.get(1)?,
                        fact_count: r.get(2)?,
                        value_sum: r.get(3)?,
                        value_min: r.get(4)?,
                        value_max: r.get(5)?,
                        numerator: r.get(6)?,
                        denominator: r.get(7)?,
                        capture_id: r.get(8)?,
                        captured_at: string_to_ts(&captured_at).map_err(ts_conv_err)?,
                        stream_id: r.get(10)?,
                        capture_producer: r.get(11)?,
                        branch: r.get(12)?,
                        provenance: r.get(13)?,
                        source: r.get(14)?,
                        closest_vcs_rev: r.get(15)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The buckets one cube read plots ([`CubeCellQuery`]), filtered,
    /// windowed and grouped in SQL, so a read holds its own buckets rather
    /// than the measure's every row.
    ///
    /// Cached on [`Self::cube_version`]: the UI fires the same read once per
    /// mounted tile on every `metricSamplesChanged`. The version is
    /// trigger-maintained, so a hit is only ever served while the cube is
    /// provably unchanged. A hit shares the cached answer.
    pub async fn cube_cells(
        &self,
        measure_id: i64,
        stream: Option<i64>,
        query: &CubeCellQuery,
    ) -> Result<Arc<CubeCells>, DomainError> {
        // Read the version FIRST: the query then observes a cube at least as
        // new as `version`. Caching newer rows under an older key is harmless
        // (the next reader sees the moved version and misses); the reverse is
        // what this ordering rules out.
        let version = self.cube_version().await?;
        let key = (measure_id, stream, format!("{query:?}"));
        let hit = self
            .cube_cells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(version, &key);
        if let Some(cells) = hit {
            return Ok(cells);
        }
        let query = query.clone();
        let cells = Arc::new(
            self.db
                .call(move |conn| cube_cells_sql(conn, measure_id, stream, &query))
                .await?,
        );
        self.cube_cells
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(version, key, cells.clone());
        Ok(cells)
    }

    /// The PATH-LESS, SUBJECT-LESS facts of a measure — agent-asserted repo
    /// scalars (`oxplow.metric.record` with no subject). The per-path read supplements
    /// its tree fold with these (they have no path, so nothing supersedes them
    /// per-path); it used to load the measure's entire history to find the
    /// usually-zero of them.
    pub async fn pathless_scalar_facts(
        &self,
        measure_id: i64,
        stream_id: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!(
                    "SELECT {FACT_ROW_COLS_SLIM} FROM fact f
                       JOIN metric_capture c ON c.id = f.capture_id
                      WHERE f.measure_id = ?1
                        AND f.path_id IS NULL AND {SUBJECT_REF} IS NULL
                        AND (?2 IS NULL OR c.stream_id = ?2)
                      ORDER BY c.captured_at ASC, f.id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![measure_id, stream_id], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Delete PROJECT-scope metric specs whose key is not in `keep`.
    /// A metric removed from `.oxplow/project.yaml` entirely (not merely
    /// `enabled: false`) used to leave a zombie spec row that rendered as a
    /// forever-blank gauge in the catalog. Built-in/global rows are never
    /// touched — the declared config is only the truth for its own scope.
    pub async fn delete_project_specs_not_in(&self, keep: Vec<String>) -> Result<u64, DomainError> {
        self.db
            .call(move |conn| {
                // `NOT IN ()` isn't valid SQL — an empty keep-set means "no
                // project metrics are declared", i.e. delete them all.
                if keep.is_empty() {
                    let n = conn.execute("DELETE FROM metric_spec WHERE scope = 'project'", [])?;
                    return Ok(n as u64);
                }
                let placeholders = vec!["?"; keep.len()].join(", ");
                let sql = format!(
                    "DELETE FROM metric_spec
                      WHERE scope = 'project' AND key NOT IN ({placeholders})"
                );
                let n = conn.execute(&sql, rusqlite::params_from_iter(keep.iter()))?;
                Ok(n as u64)
            })
            .await
    }

    /// Delete extension-declared specs whose key is not in `keep` — what a
    /// disabled or removed extension leaves behind. Its measures are kept:
    /// dropping one would cascade away its facts, and re-enabling the
    /// extension should find its history.
    pub async fn delete_extension_specs_not_in(
        &self,
        keep: Vec<String>,
    ) -> Result<u64, DomainError> {
        self.db
            .call(move |conn| {
                if keep.is_empty() {
                    let n =
                        conn.execute("DELETE FROM metric_spec WHERE extension IS NOT NULL", [])?;
                    return Ok(n as u64);
                }
                let placeholders = vec!["?"; keep.len()].join(", ");
                let sql = format!(
                    "DELETE FROM metric_spec
                      WHERE extension IS NOT NULL AND key NOT IN ({placeholders})"
                );
                let n = conn.execute(&sql, rusqlite::params_from_iter(keep.iter()))?;
                Ok(n as u64)
            })
            .await
    }

    /// Delete extension-declared dimensions whose key is not in `keep` — a
    /// disabled or removed extension's. Extension dimensions are never
    /// promoted, so this never touches the cube's grain.
    pub async fn delete_extension_dimensions_not_in(
        &self,
        keep: Vec<String>,
    ) -> Result<u64, DomainError> {
        self.db
            .call(move |conn| {
                if keep.is_empty() {
                    let n = conn.execute(
                        "DELETE FROM dimension WHERE extension IS NOT NULL AND promoted = 0",
                        [],
                    )?;
                    return Ok(n as u64);
                }
                let placeholders = vec!["?"; keep.len()].join(", ");
                let sql = format!(
                    "DELETE FROM dimension
                      WHERE extension IS NOT NULL AND promoted = 0 AND key NOT IN ({placeholders})"
                );
                let n = conn.execute(&sql, rusqlite::params_from_iter(keep.iter()))?;
                Ok(n as u64)
            })
            .await
    }

    /// Delete PROJECT-scope measures whose key is not in `keep` — the
    /// measure-side of the same reconciliation. Facts CASCADE via
    /// `fact.measure_id`: a measure the user removed from config is retired,
    /// history included (the same declared-config-is-truth stance as specs).
    pub async fn delete_project_measures_not_in(
        &self,
        keep: Vec<String>,
    ) -> Result<u64, DomainError> {
        self.db
            .call(move |conn| {
                if keep.is_empty() {
                    let n = conn.execute("DELETE FROM measure WHERE scope = 'project'", [])?;
                    return Ok(n as u64);
                }
                let placeholders = vec!["?"; keep.len()].join(", ");
                let sql = format!(
                    "DELETE FROM measure
                      WHERE scope = 'project' AND key NOT IN ({placeholders})"
                );
                let n = conn.execute(&sql, rusqlite::params_from_iter(keep.iter()))?;
                Ok(n as u64)
            })
            .await
    }

    /// Distinct producers of `done` captures recorded under `source`.
    /// Seeds the zero-fill for measures whose producers are only discoverable
    /// from facts: an analyzer that has been CLEAN since day one has zero
    /// `oxplow.lint_hit` facts, so fact-derived producer discovery finds
    /// nothing and its "ran, found nothing" captures could never zero-fill —
    /// the metric read blank forever instead of 0.
    pub async fn producers_for_capture_source(
        &self,
        source: &str,
    ) -> Result<Vec<String>, DomainError> {
        let source = source.to_string();
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT producer FROM metric_capture
                      WHERE source = ?1 AND status = 'done'",
                )?;
                let rows = stmt.query_map(params![source], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The distinct `(producer, rule, severity, dims_json)` slices of a measure
    /// — the slice KEY only, no fact payload.
    ///
    /// This is the cheap half of [`Self::representative_facts_by_slice`]. Both
    /// scan every fact of the measure and spill to a temp b-tree (the key
    /// includes the open `dims_json` TEXT payload, so no index covers it), but
    /// this one carries 4 columns through the sorter instead of 26 and skips
    /// the rowid join-back — measured at 0.40s vs 0.78s over a 917k-fact
    /// measure. Prefer it whenever the caller's predicate reads nothing outside
    /// the slice key (`FactFilter::slice_key_only`).
    pub async fn distinct_slice_keys(
        &self,
        measure_id: i64,
    ) -> Result<Vec<FactSliceKey>, DomainError> {
        let (generation, hit) = self.db.memo().slice_keys_get(measure_id);
        let (mut keys, since) = hit.unwrap_or_default();
        let (fresh, through) = self
            .db
            .call(move |conn| {
                // What this read covers is fixed first, so a capture landing
                // during it is read by the next one, not half-counted.
                let through: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(capture_id), 0) FROM fact WHERE measure_id = ?1",
                    params![measure_id],
                    |r| r.get(0),
                )?;
                let mut stmt = conn.prepare_cached(
                    "SELECT k.producer, k.rule, k.severity,
                            (SELECT json FROM fact_dims WHERE id = k.dims_id)
                       FROM (SELECT DISTINCT c.producer, f.rule, f.severity, f.dims_id
                               FROM fact f JOIN metric_capture c ON c.id = f.capture_id
                              WHERE f.measure_id = ?1
                                AND f.capture_id > ?2 AND f.capture_id <= ?3) k",
                )?;
                let rows = stmt.query_map(params![measure_id, since, through], |r| {
                    Ok(FactSliceKey {
                        producer: r.get(0)?,
                        rule: r.get(1)?,
                        severity: r.get(2)?,
                        dims_json: r.get(3)?,
                    })
                })?;
                let fresh = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((fresh, through))
            })
            .await?;
        for key in fresh {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        self.db
            .memo()
            .slice_keys_put(measure_id, generation, (keys.clone(), through.max(since)));
        Ok(keys)
    }

    /// One representative fact per distinct `(producer, rule, severity,
    /// dims_json)` slice of a measure — the whole `MIN(f.id)` row of
    /// each slice. The zero-splice fallback in a window's delta only needs to
    /// learn WHICH producers emit a metric's slice; it used to load the
    /// measure's entire history to extract a handful of distinct producer
    /// names. Slice combos are bounded (rules × severities × dim payloads),
    /// never fact-count-shaped.
    ///
    /// **This is the expensive fallback — reach for [`Self::distinct_slice_keys`]
    /// first.** It exists only for predicates that read a fact column *outside*
    /// the slice key: `min_value`/`max_value` read `value`, and a `dim_eq` on
    /// `package`/`branch`/`subject`/`model` reads `path`/`subject_ref`/
    /// `subject_kind`/`branch`. Those need a real row, and "the row" is defined
    /// as the slice's lowest-id member.
    ///
    /// The query shape below looks redundant and is not. Folding the join-back
    /// away by projecting bare columns under `MIN(f.id)` (a documented SQLite
    /// extension) was measured **slower** — 1.43s vs 0.78s — because it drags
    /// all 26 columns through the group-by sorter instead of 277 rowid lookups
    /// afterwards. Don't "simplify" it back without re-measuring.
    pub async fn representative_facts_by_slice(
        &self,
        measure_id: i64,
    ) -> Result<Vec<FactRow>, DomainError> {
        let (generation, hit) = self.db.memo().representatives_get(measure_id);
        let (mut reps, since) = hit.unwrap_or_default();
        let (fresh, through) = self
            .db
            .call(move |conn| {
                let through: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(capture_id), 0) FROM fact WHERE measure_id = ?1",
                    params![measure_id],
                    |r| r.get(0),
                )?;
                let sql = format!(
                    "SELECT {FACT_ROW_COLS_SLIM} FROM fact f
                       JOIN metric_capture c ON c.id = f.capture_id
                      WHERE f.id IN (
                        SELECT MIN(f2.id) FROM fact f2
                          JOIN metric_capture c2 ON c2.id = f2.capture_id
                         WHERE f2.measure_id = ?1
                           AND f2.capture_id > ?2 AND f2.capture_id <= ?3
                         GROUP BY c2.producer, f2.rule, f2.severity, f2.dims_id
                      )
                      ORDER BY c.captured_at ASC, f.id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows =
                    stmt.query_map(params![measure_id, since, through], fact_row_mapper(conn)?)?;
                Ok((rows.collect::<rusqlite::Result<Vec<_>>>()?, through))
            })
            .await?;
        // A slice already represented keeps its lowest-id fact: facts only
        // get higher ids, so a later capture's fact of it never displaces it.
        let slice = |f: &FactRow| {
            (
                f.producer.clone(),
                f.rule.clone(),
                f.severity.clone(),
                f.dims_json.clone(),
            )
        };
        let known: std::collections::HashSet<_> = reps.iter().map(slice).collect();
        let added = fresh.into_iter().filter(|f| !known.contains(&slice(f)));
        let grew = reps.len();
        reps.extend(added);
        if reps.len() != grew {
            reps.sort_by(|a, b| a.captured_at.cmp(&b.captured_at).then(a.id.cmp(&b.id)));
        }
        self.db.memo().representatives_put(
            measure_id,
            generation,
            (reps.clone(), through.max(since)),
        );
        Ok(reps)
    }

    /// Facts of a measure belonging to the given captures (the attribution-by-claim
    /// read — a request's facts are those of its turns' captures, not a time
    /// window). Oldest-first. Empty when `capture_ids` is empty.
    pub async fn facts_for_captures(
        &self,
        measure_id: i64,
        capture_ids: Vec<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        if capture_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let sql =
                    crate::fact_chain::held_facts_sql("?1", crate::fact_chain::Holders::Ids("?2"));
                let mut stmt = conn.prepare_cached(&sql)?;
                let ids = serde_json::to_string(&capture_ids).expect("ids serialize");
                let rows = stmt.query_map(params![measure_id, ids], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The CURRENT facts of a `capture_scope = 'per-path'` measure (V54):
    /// the incremental-tree fold.
    ///
    /// A tree gauge's capture restates only **the paths in its snapshot** (a
    /// per-commit delta), so "the last capture" is NOT the repo — it's the last
    /// few files. The repo state is instead: for each `(producer, path)`, the facts
    /// from the **latest capture of that producer whose snapshot contained that
    /// path**. Older captures' facts for that path are superseded.
    ///
    /// The scanned set is taken from the capture's snapshot's `file_snapshot` rows,
    /// NOT from the facts it emitted — which is what makes the whole thing work
    /// without any write-side convention:
    /// - a file whose count drops to **0** emits no fact, but its path is in the new
    ///   snapshot, so the new capture supersedes the stale value (contributes 0);
    /// - a **deleted** file's latest row is a `storage='deleted'` tombstone → dropped
    ///   (the same rule `SqliteSnapshotStore::tree_at` applies);
    /// - **symbol**-grained facts and **many-facts-per-path** (TODO markers) are
    ///   superseded *wholesale per file*, so a removed function/marker disappears.
    ///
    /// "The facts from" a capture are the ones it **holds** for the path: its
    /// own rows, or through its `fact_path_hold` at the lines it saw (V43).
    ///
    /// Partitioning by `producer` matters: the 10 idiom gauges all share
    /// `oxplow.ast_hit` (sliced by `rule`), so without it a later gauge's capture
    /// would supersede an earlier gauge's facts for the same path.
    ///
    /// Oldest-first, like the other fact reads.
    pub async fn latest_tree_facts(
        &self,
        measure_id: i64,
        stream_id: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        self.db
            .call(move |conn| {
                // Partition by stream too: a stream is a worktree, and two worktrees
                // are two independent trees — one's scan must never supersede the
                // other's facts for the same path.
                let tree = anchored_tree_sql("anchors", &[]);
                let sql = format!(
                    "WITH rel AS (
                       -- Producers whose captures can possibly matter to THIS measure.
                       -- The fold partitions by producer and a fact only survives via
                       -- its OWN capture, so captures of unrelated producers can never
                       -- change the result — enumerating them just made every read pay
                       -- for every gauge's history (0.7s/read; ~20 reads blew the 5s
                       -- UserPromptSubmit hook budget).
                       SELECT DISTINCT c2.producer AS producer
                         FROM fact f2 JOIN metric_capture c2 ON c2.id = f2.capture_id
                        WHERE f2.measure_id = ?1
                     ),
                     anchors AS (
                       SELECT DISTINCT stream_id, snapshot_id
                         FROM metric_capture
                        WHERE scan_kind = 'full' AND status = 'done'
                          AND snapshot_id IS NOT NULL
                          AND producer IN (SELECT producer FROM rel)
                     ),
                     anchor_tree AS (
                       -- The reconstructed tree per DISTINCT full-capture anchor
                       -- (`tree_at` semantics, tombstones included). Reconstructed
                       -- once per anchor, not per capture — a boot baseline anchors
                       -- ~30 gauges to one snapshot.
                       SELECT stream_id, anchor, path, storage FROM ({tree})
                     ),
                     restated AS (
                       -- A DELTA capture (the incremental rescan) restates every path in
                       -- its own snapshot — including deletion tombstones, which is how a
                       -- removed file drops out.
                       SELECT c.id AS capture_id, c.stream_id AS stream_id,
                              c.producer AS producer, c.captured_at AS captured_at,
                              fs.path AS path, fs.storage AS storage
                         FROM metric_capture c
                         JOIN file_snapshot fs
                           ON fs.snapshot_id = c.snapshot_id
                          AND fs.stream_id = c.stream_id
                        WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
                          AND c.scan_kind = 'delta'
                          AND c.producer IN (SELECT producer FROM rel)
                          -- A path the scan was not given is not restated: its last
                          -- good facts stay, rather than reading as scanned clean.
                          AND NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                           WHERE x.capture_id = c.id AND x.path = fs.path)
                       UNION
                       -- ...and in a worktree what HEAD changed at that snapshot.
                       SELECT c.id, c.stream_id, c.producer, c.captured_at,
                              h.path, CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END
                         FROM metric_capture c
                         {HEAD_CHANGED_AT_CAPTURE}
                        WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
                          AND c.scan_kind = 'delta'
                          AND c.producer IN (SELECT producer FROM rel)
                          AND NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                           WHERE x.capture_id = c.id AND x.path = h.path)
                       UNION
                       -- A FULL capture (a baseline) restates the RECONSTRUCTED
                       -- tree as-of its snapshot — which lets a baseline anchor to an
                       -- ordinary delta snapshot instead of a fabricated full-tree one.
                       -- Only the LATEST full capture per (stream, producer): an older
                       -- full capture covers a subset of a newer one's paths at an older
                       -- captured_at, so it can never win the rank — skipping it keeps
                       -- reads flat as forced rebuilds accumulate.
                       SELECT c.id, c.stream_id, c.producer, c.captured_at,
                              t.path, t.storage
                         FROM metric_capture c
                         JOIN anchor_tree t
                           ON t.stream_id = c.stream_id AND t.anchor = c.snapshot_id
                        WHERE c.scan_kind = 'full' AND c.status = 'done'
                          AND c.producer IN (SELECT producer FROM rel)
                          AND NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x
                                           WHERE x.capture_id = c.id AND x.path = t.path)
                          AND NOT EXISTS (
                            SELECT 1 FROM metric_capture c3
                             WHERE c3.stream_id = c.stream_id
                               AND c3.producer = c.producer
                               AND c3.scan_kind = 'full' AND c3.status = 'done'
                               AND (c3.captured_at > c.captured_at
                                    OR (c3.captured_at = c.captured_at AND c3.id > c.id))
                          )
                       UNION
                       -- An ASSERTED capture (agent `oxplow.metric.record`, synthetic writes)
                       -- restates exactly the paths it emitted facts for; its snapshot,
                       -- when present, is provenance only — never a scanned set.
                       SELECT c.id, c.stream_id, c.producer, c.captured_at,
                              fp.path, 'oxplow'
                         FROM metric_capture c
                         JOIN fact f ON f.capture_id = c.id
                         JOIN fact_path fp ON fp.id = f.path_id
                        WHERE c.scan_kind = 'asserted'
                          AND c.status = 'done'
                          AND c.producer IN (SELECT producer FROM rel)
                     ),
                     ranked AS (
                       SELECT capture_id, path, storage,
                              ROW_NUMBER() OVER (
                                PARTITION BY stream_id, producer, path
                                ORDER BY captured_at DESC, capture_id DESC
                              ) AS rn
                         FROM restated
                        WHERE (?2 IS NULL OR stream_id = ?2)
                     ),
                     -- Each (stream, producer, path)'s latest restatement…
                     winners AS (
                       SELECT s.capture_id, fp.id AS path_id
                         FROM ranked s JOIN fact_path fp ON fp.path = s.path
                        WHERE s.rn = 1 AND s.storage <> 'deleted'
                     )
                     -- …and the facts it holds for that path: its own rows, or
                     -- through its hold (V43), at the lines it saw.
                     SELECT {FACT_ROW_COLS_SLIM} FROM winners w
                       CROSS JOIN fact f ON f.capture_id = w.capture_id AND f.path_id = w.path_id
                       CROSS JOIN metric_capture c ON c.id = f.capture_id
                      WHERE f.measure_id = ?1 AND {not_held}
                     UNION ALL
                     SELECT {path_cols} FROM winners w
                       CROSS JOIN {path_held}
                      WHERE ph.capture_id = w.capture_id AND ph.path_id = w.path_id
                        AND ph.measure_id = ?1
                      ORDER BY 14, 1",
                    not_held = crate::fact_chain::NOT_PATH_HELD,
                    path_cols = crate::fact_chain::path_held_cols_slim(),
                    path_held = crate::fact_chain::PATH_HELD,
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![measure_id, stream_id], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// Whether a producer already has a `done` capture for `snapshot_id` at exactly
    /// `version` (its current fingerprint). The idempotency guard for a whole-tree
    /// sweep: a re-delivered snapshot event — or a direct baseline run *plus*
    /// the event loop reacting to the same snapshot — must not re-scan the tree.
    /// `version = None` always returns `false` (can't confirm the logic matches, so
    /// don't skip).
    /// The newest snapshot of `stream_id` that `producer` finished a
    /// capture for, any scan kind — where a deferred (paced) run picks up
    ///.
    pub async fn last_done_snapshot(
        &self,
        producer: &str,
        stream_id: i64,
    ) -> Result<Option<i64>, DomainError> {
        let producer = producer.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT max(c.snapshot_id) FROM metric_capture c
                       JOIN snapshot s ON s.id = c.snapshot_id
                      WHERE c.producer = ?1 AND c.status = 'done' AND s.stream_id = ?2",
                    params![producer, stream_id],
                    |r| r.get::<_, Option<i64>>(0),
                )
            })
            .await
    }

    pub async fn collector_done_for_snapshot(
        &self,
        producer: &str,
        snapshot_id: i64,
        version: Option<&str>,
        scan_kind: &str,
    ) -> Result<bool, DomainError> {
        let Some(version) = version else {
            return Ok(false);
        };
        let producer = producer.to_string();
        let version = version.to_string();
        let scan_kind = scan_kind.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    // Kind-scoped: a delta capture for this snapshot must not
                    // satisfy a pending FULL baseline run over it — the
                    // two scans cover different sets.
                    "SELECT EXISTS(
                       SELECT 1 FROM metric_capture
                        WHERE producer = ?1 AND snapshot_id = ?2
                          AND status = 'done' AND producer_version = ?3
                          AND scan_kind = ?4
                     )",
                    params![producer, snapshot_id, version, scan_kind],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n != 0)
            })
            .await
    }

    /// Drop the tree captures a newer baseline has made dead weight.
    ///
    /// By the dominance argument, a **turn-less** `delta`/`full`
    /// capture strictly OLDER than its (stream, producer)'s latest done `full`
    /// capture can never win any per-path fold rank: the baseline restates
    /// every path it ever scanned (live rows AND tombstones), newer. Their
    /// facts are pure dead weight — the per-function code measures had
    /// accumulated ~178k such rows EACH (~69% of the fact table), and every
    /// full-history read paid for them. Facts cascade via
    /// `fact.capture_id ON DELETE CASCADE`.
    ///
    /// Deliberately narrow:
    /// - **turn-stamped captures survive** — they're attribution history
    ///   (a request's analysis reads its turns' captures, `Members::Turns`);
    /// - captures carrying any fact on a **non-per-path measure** survive —
    ///   complete/per-subject folds read past captures;
    /// - producers with **no full capture** are untouched;
    /// - `asserted`/`failed` captures are untouched (assertions are history,
    ///   failure records are gauge-health evidence).
    ///
    /// Trade-off, accepted deliberately: a per-path measure's TREND loses its
    /// pre-baseline points (the current fold and every request window at/after
    /// the baseline are unaffected). Runs after each successful baseline
    /// sweep. Only a producer whose facts land on a per-path measure is a
    /// baseline producer: a whole-tree restate of a complete-scope measure
    /// (`oxplow.duplicate_lines`, empty on a clean tree) is history and is
    /// never dominated.
    ///
    /// **Invalidates that stream's cube when it drops anything**. Deleted
    /// captures' facts cascade, and `metric_live_fact` cascades with them — but
    /// `metric_cube` rows are frozen at build time and would keep counting a fact
    /// the facts no longer have. Usually they'd agree anyway (the baseline already
    /// evicted those paths), but not for a path the sweep never restated, so we
    /// invalidate rather than reason about which prunes are safe. The cube is
    /// disposable; the next build re-folds. A prune that drops NOTHING leaves it
    /// alone — `rebuild_baseline` prunes on every boot, and wiping a healthy
    /// cube each start would turn the fix off for nothing.
    pub async fn prune_dominated_tree_captures(&self, stream_id: i64) -> Result<u64, DomainError> {
        // Working out what is dominated is a read, and most boots find
        // nothing: the write lock is taken only to drop captures. A capture
        // stays dominated once it is (a newer baseline only covers more),
        // so the ids read here are still doomed when the write lands.
        let doomed: Vec<i64> = self
            .db
            .read(move |tx| {
                let doomed: Vec<i64> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT c.id
                          FROM metric_capture c
                          JOIN (
                            SELECT stream_id, producer, captured_at, id
                              FROM (
                                SELECT stream_id, producer, captured_at, id,
                                       ROW_NUMBER() OVER (
                                         PARTITION BY stream_id, producer
                                         ORDER BY captured_at DESC, id DESC
                                       ) AS rn
                                  FROM metric_capture
                                 WHERE scan_kind = 'full' AND status = 'done'
                              ) WHERE rn = 1
                          ) lf ON lf.stream_id = c.stream_id AND lf.producer = c.producer
                         WHERE c.stream_id = ?1
                           -- A baseline producer: its facts land on a per-path
                           -- measure somewhere. A whole-tree restate of a
                           -- complete-scope measure (empty on a clean tree)
                           -- has no fact at all and is history, not a baseline.
                           AND EXISTS (
                             SELECT 1 FROM metric_capture pc
                               JOIN fact pf ON pf.capture_id = pc.id
                               JOIN measure pm ON pm.id = pf.measure_id
                              WHERE pc.stream_id = lf.stream_id
                                AND pc.producer = lf.producer
                                AND pm.capture_scope = 'per-path'
                           )
                           AND c.turn_id IS NULL
                           AND c.status = 'done'
                           AND c.scan_kind IN ('delta', 'full')
                           AND (c.captured_at < lf.captured_at
                                OR (c.captured_at = lf.captured_at AND c.id < lf.id))
                           AND NOT EXISTS (
                             SELECT 1 FROM fact f
                               JOIN measure m ON m.id = f.measure_id
                              WHERE f.capture_id = c.id
                                AND m.capture_scope <> 'per-path'
                           )
                           -- Nor one holding a chain's facts (V39).
                           AND NOT EXISTS (
                             SELECT 1 FROM fact_chain ch WHERE ch.capture_id = c.id
                           )
                           -- Nor one holding the last good facts of a file the
                           -- newest baseline was not given (it did not restate it).
                           AND NOT EXISTS (
                             SELECT 1 FROM fact f2
                               JOIN fact_path fp2 ON fp2.id = f2.path_id
                               JOIN metric_capture_exclusion x
                                 ON x.capture_id = lf.id AND x.path = fp2.path
                              WHERE f2.capture_id = c.id
                           )",
                        )
                        .map_err(map_sql_err)?;
                    let rows = stmt
                        .query_map(params![stream_id], |r| r.get::<_, i64>(0))
                        .map_err(map_sql_err)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(map_sql_err)?;
                    rows
                };
                Ok(doomed)
            })
            .await?;
        if doomed.is_empty() {
            return Ok(0);
        }
        let n = self
            .db
            .transaction(move |tx| {
                // The baseline holds facts the dominated scans stored (V43):
                // they move up to it before those scans go.
                crate::fact_chain::rehome(tx, &doomed).map_err(map_sql_err)?;
                let n = tx
                    .execute(
                        "DELETE FROM metric_capture WHERE id IN (SELECT value FROM json_each(?1))",
                        params![serde_json::to_string(&doomed).expect("ids serialize")],
                    )
                    .map_err(map_sql_err)?;
                // Same transaction as the delete: the cube must never be observable
                // as "built" over history that no longer exists.
                if n > 0 {
                    for sql in [
                        "DELETE FROM metric_cube WHERE capture_id IN
                           (SELECT id FROM metric_capture WHERE stream_id = ?1)",
                        "DELETE FROM metric_live_fact WHERE stream_id = ?1",
                        "DELETE FROM metric_cube_state WHERE stream_id = ?1",
                    ] {
                        tx.execute(sql, params![stream_id]).map_err(map_sql_err)?;
                    }
                    // Fence any build already in flight: its todo-list
                    // predates this wipe, so its next write must abandon.
                    tx.execute("UPDATE metric_cube_epoch SET epoch = epoch + 1", [])
                        .map_err(map_sql_err)?;
                }
                Ok(n as u64)
            })
            .await?;
        // Deleted captures took their facts with them: forget what was
        // memoized about any measure.
        if n > 0 {
            self.db.memo().invalidate_all();
        }
        Ok(n)
    }

    /// Apply one BUILD BATCH — a chunk of captures' folds — in a single
    /// transaction. Per step, in capture order: evict+insert the
    /// live partition, replace the capture's cube rows, advance its branch's
    /// watermark. ONE epoch check guards the whole chunk; `false` means an
    /// invalidation landed after the builder planned it — nothing is written,
    /// the stale pass abandons.
    ///
    /// Batching is what the profile asked for (one tiny transaction per
    /// capture rewrote the same hot B-tree pages into the WAL ~10k times per
    /// backfill) and it STRENGTHENS the crash story: a torn chunk lands
    /// nothing, and re-running it replays whole captures idempotently.
    pub async fn apply_build_batch(
        &self,
        measure_id: i64,
        stream_id: i64,
        steps: Vec<(Option<BatchApply>, BatchRows)>,
        expected_epoch: i64,
    ) -> Result<bool, DomainError> {
        self.db
            .transaction(move |tx| {
                let epoch: i64 = tx
                    .prepare_cached("SELECT epoch FROM metric_cube_epoch WHERE id = 1")
                    .map_err(map_sql_err)?
                    .query_row([], |r| r.get(0))
                    .map_err(map_sql_err)?;
                if epoch != expected_epoch {
                    return Ok(false);
                }
                for (apply, rows) in &steps {
                    if let Some(a) = apply {
                        let branch = a.branch.clone().unwrap_or_default();
                        let mut evict = tx
                            .prepare_cached(
                                "DELETE FROM metric_live_fact
                                  WHERE measure_id = ?1 AND stream_id = ?2 AND branch = ?3
                                    AND producer = ?4 AND subject_key = ?5",
                            )
                            .map_err(map_sql_err)?;
                        for key in &a.restated {
                            evict
                                .execute(params![measure_id, stream_id, branch, a.producer, key])
                                .map_err(map_sql_err)?;
                        }
                        let mut insert = tx
                            .prepare_cached(
                                "INSERT OR IGNORE INTO metric_live_fact
                                   (measure_id, stream_id, branch, producer, subject_key, fact_id)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            )
                            .map_err(map_sql_err)?;
                        for (key, fact_id) in &a.inserted {
                            insert
                                .execute(params![
                                    measure_id, stream_id, branch, a.producer, key, fact_id
                                ])
                                .map_err(map_sql_err)?;
                        }
                    }
                    let branch = rows.branch.clone().unwrap_or_default();
                    let captured_at = ts_to_string(rows.captured_at);
                    tx.prepare_cached(
                        "DELETE FROM metric_cube WHERE measure_id = ?1 AND capture_id = ?2",
                    )
                    .map_err(map_sql_err)?
                    .execute(params![measure_id, rows.capture_id])
                    .map_err(map_sql_err)?;
                    {
                        let mut insert = tx
                            .prepare_cached(
                                "INSERT INTO metric_cube
                                   (measure_id, capture_id, producer, dims_key, fact_count,
                                    value_sum, value_min, value_max, numerator, denominator)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                            )
                            .map_err(map_sql_err)?;
                        for r in &rows.rows {
                            insert
                                .execute(params![
                                    measure_id,
                                    rows.capture_id,
                                    r.producer,
                                    r.dims_key,
                                    r.fact_count,
                                    r.value_sum,
                                    r.value_min,
                                    r.value_max,
                                    r.numerator,
                                    r.denominator
                                ])
                                .map_err(map_sql_err)?;
                        }
                    }
                    tx.prepare_cached(
                        "INSERT INTO metric_cube_state
                           (measure_id, stream_id, branch, last_capture_id, last_captured_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(measure_id, stream_id, branch) DO UPDATE SET
                           last_capture_id = excluded.last_capture_id,
                           last_captured_at = excluded.last_captured_at",
                    )
                    .map_err(map_sql_err)?
                    .execute(params![
                        measure_id,
                        stream_id,
                        branch,
                        rows.capture_id,
                        captured_at
                    ])
                    .map_err(map_sql_err)?;
                }
                Ok(true)
            })
            .await
    }

    /// Prune metric captures older than `cutoff` — the OPT-IN retention knob
    /// (`metricRetentionDays`; the default 0 means this is never
    /// called). Deletes ONLY history no current value stands on; kept
    /// unconditionally:
    /// - **turn-stamped captures** — attribution history (a request's
    ///   analysis reads them);
    /// - each `(stream, producer)`'s **newest capture** — the headline /
    ///   zero-fill anchor;
    /// - any capture owning a **latest-per-partition fact** — latest per
    ///   `(measure, stream, producer, subject_ref)`, per `(…, path)`, or the
    ///   latest repo-scalar per `(measure, stream, producer)` — a
    ///   conservative superset of "live in some fold" regardless of the
    ///   measure's scope. Deleting a live fact would move TODAY's number,
    ///   which retention must never do.
    ///
    /// Points older than the cutoff disappear from series and drill-down
    /// (that IS retention — the trade the knob buys into). Facts cascade via
    /// FK; the affected streams' cube is invalidated in the same transaction
    /// and the epoch fenced (the rule: replay inputs changed).
    pub async fn prune_aged_captures(&self, cutoff: Timestamp) -> Result<u64, DomainError> {
        let cutoff = ts_to_string(cutoff);
        let n = self
            .db
            .transaction(move |tx| {
                // Each partition's latest fact keeps the capture that last
                // holds it — the one that stored it, unless a chain carries
                // it on (V39).
                let latest = |partition: &str, from: &str, filter: &str| {
                    format!(
                        "SELECT {held} FROM (
                           SELECT f.capture_id, f.measure_id, f.path_id, f.last_capture_id,
                                  c.stream_id, c.producer, ROW_NUMBER() OVER (
                             PARTITION BY f.measure_id, c.stream_id, c.producer{partition}
                             ORDER BY c.captured_at DESC, c.id DESC, f.id DESC) rn
                           FROM fact f JOIN metric_capture c ON c.id = f.capture_id
                           {from}
                           WHERE {filter} AND c.status = 'done') f
                         WHERE rn = 1",
                        held = crate::fact_chain::LAST_HOLDER,
                    )
                };
                let doomed_where = &format!(
                    "captured_at < ?1
                       AND turn_id IS NULL
                       AND id NOT IN (
                         SELECT id FROM (
                           SELECT id, ROW_NUMBER() OVER (
                             PARTITION BY stream_id, producer
                             ORDER BY captured_at DESC, id DESC) rn
                           FROM metric_capture)
                         WHERE rn = 1)
                       AND id NOT IN ({by_subject})
                       AND id NOT IN ({by_path})
                       AND id NOT IN ({scalar})",
                    by_subject = latest(
                        ", fs.uri",
                        "JOIN fact_subject fs ON fs.id = f.subject_id",
                        "fs.uri IS NOT NULL"
                    ),
                    by_path = latest(", f.path_id", "", "f.path_id IS NOT NULL"),
                    scalar = latest(
                        "",
                        "LEFT JOIN fact_subject fs ON fs.id = f.subject_id",
                        "fs.uri IS NULL AND f.path_id IS NULL"
                    ),
                );
                let mut streams: Vec<i64> = {
                    let sql = format!(
                        "SELECT DISTINCT stream_id FROM metric_capture WHERE {doomed_where}"
                    );
                    let mut stmt = tx.prepare(&sql).map_err(map_sql_err)?;
                    let rows = stmt
                        .query_map(params![cutoff], |r| r.get::<_, i64>(0))
                        .map_err(map_sql_err)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(map_sql_err)?;
                    rows
                };
                streams.sort_unstable();
                let doomed: Vec<i64> = {
                    let sql = format!("SELECT id FROM metric_capture WHERE {doomed_where}");
                    let mut stmt = tx.prepare(&sql).map_err(map_sql_err)?;
                    let rows = stmt
                        .query_map(params![cutoff], |r| r.get::<_, i64>(0))
                        .map_err(map_sql_err)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(map_sql_err)?;
                    rows
                };
                // A fact a doomed capture stored that a kept one still
                // holds moves up to it first.
                crate::fact_chain::rehome(tx, &doomed).map_err(map_sql_err)?;
                let n = tx
                    .execute(
                        "DELETE FROM metric_capture WHERE id IN (SELECT value FROM json_each(?1))",
                        params![serde_json::to_string(&doomed).expect("ids serialize")],
                    )
                    .map_err(map_sql_err)?;
                if n > 0 {
                    for stream_id in streams {
                        for sql in [
                            "DELETE FROM metric_cube WHERE capture_id IN
                               (SELECT id FROM metric_capture WHERE stream_id = ?1)",
                            "DELETE FROM metric_live_fact WHERE stream_id = ?1",
                            "DELETE FROM metric_cube_state WHERE stream_id = ?1",
                        ] {
                            tx.execute(sql, params![stream_id]).map_err(map_sql_err)?;
                        }
                    }
                    // Fence any build already in flight.
                    tx.execute("UPDATE metric_cube_epoch SET epoch = epoch + 1", [])
                        .map_err(map_sql_err)?;
                }
                Ok(n as u64)
            })
            .await?;
        // Deleted captures took their facts with them: forget what was
        // memoized about any measure.
        if n > 0 {
            self.db.memo().invalidate_all();
        }
        Ok(n)
    }

    /// Whether a producer has EVER completed a `scan_kind = 'full'` baseline
    /// capture in this stream — at `version` when given, at any version when
    /// `None`. This is the "has this gauge been baselined" question:
    /// a gauge with no full capture at its current fingerprint needs a
    /// full-tree run before its per-path metric is trustworthy.
    pub async fn has_full_capture(
        &self,
        producer: &str,
        stream_id: i64,
        version: Option<&str>,
    ) -> Result<bool, DomainError> {
        let producer = producer.to_string();
        let version = version.map(|v| v.to_string());
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT EXISTS(
                       SELECT 1 FROM metric_capture
                        WHERE producer = ?1 AND stream_id = ?2
                          AND status = 'done' AND scan_kind = 'full'
                          AND (?3 IS NULL OR producer_version = ?3)
                     )",
                    params![producer, stream_id, version],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n != 0)
            })
            .await
    }

    /// The mtime of the version of report file `path` last read.
    pub async fn report_read(&self, path: &str) -> Result<Option<i64>, DomainError> {
        let path = path.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT mtime_ms FROM report_read WHERE path = ?1",
                    [&path],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
    }

    /// Report file `path` was read at its version `mtime_ms`.
    pub async fn record_report_read(&self, path: &str, mtime_ms: i64) -> Result<(), DomainError> {
        let path = path.to_string();
        let at = ts_to_string(Timestamp::now());
        self.db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO report_read (path, mtime_ms, read_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(path) DO UPDATE SET mtime_ms = excluded.mtime_ms,
                                                     read_at = excluded.read_at",
                    params![path, mtime_ms, at],
                )
                .map(|_| ())
            })
            .await
    }

    /// The `status` of a producer's LATEST capture (`done` | `failed` | `running`),
    /// or `None` when it has never captured. Lets the runner tell "the gauge found
    /// nothing" apart from "the gauge blew up".
    pub async fn latest_capture_status(
        &self,
        producer: &str,
        stream_id: i64,
    ) -> Result<Option<String>, DomainError> {
        let producer = producer.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT status FROM metric_capture
                      WHERE producer = ?1 AND stream_id = ?2
                      ORDER BY captured_at DESC, id DESC
                      LIMIT 1",
                    params![producer, stream_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            })
            .await
    }

    /// The `producer_version` on a producer's LATEST capture (V56), and
    /// whether it has ever captured at all.
    ///
    /// `Ok(None)` — the producer has no captures in this stream (never run).
    /// `Ok(Some(v))` — its latest capture recorded logic version `v` (`None` inside
    /// = an unversioned/pre-V56 capture). Compare against the gauge's current
    /// fingerprint: a mismatch means its facts were computed by different logic and
    /// a re-baseline is due.
    pub async fn latest_producer_version(
        &self,
        producer: &str,
        stream_id: i64,
    ) -> Result<Option<Option<String>>, DomainError> {
        let producer = producer.to_string();
        self.db
            .call(move |conn| {
                conn.query_row(
                    "SELECT producer_version FROM metric_capture
                      WHERE producer = ?1 AND stream_id = ?2
                      ORDER BY captured_at DESC, id DESC
                      LIMIT 1",
                    params![producer, stream_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
            })
            .await
    }

    /// The CURRENT facts of a `capture_scope = 'per-subject'` measure (V55).
    ///
    /// A capture restates only the **subjects it emitted facts for** — for
    /// `oxplow.test_case`, the test cases the run actually executed. So the value is
    /// the latest fact per `(producer, subject_ref)`: a PARTIAL test run updates just
    /// the tests it ran, and every other test keeps its last-known status. Read as
    /// `complete` ("the last capture restates every test") a partial run would make
    /// the metric report a 4-test repo.
    ///
    /// Unlike `per-path` there is no external scanned set to anchor on (a test run has
    /// no snapshot file rows), so the restated set IS the capture's own facts. The
    /// consequence is that a **deleted/renamed test lingers** — nothing can say "this
    /// subject no longer exists" the way a `storage='deleted'` file row can.
    ///
    /// Oldest-first, like the other fact reads.
    pub async fn latest_subject_facts(
        &self,
        measure_id: i64,
        stream_id: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        self.db
            .call(move |conn| {
                let sql = format!(
                    "WITH ranked AS (
                       SELECT f.id AS fact_id,
                              ROW_NUMBER() OVER (
                                PARTITION BY c.stream_id, c.producer, fs.uri
                                ORDER BY c.captured_at DESC, c.id DESC, f.id DESC
                              ) AS rn
                         FROM fact f
                         JOIN metric_capture c ON c.id = f.capture_id
                         JOIN fact_subject fs ON fs.id = f.subject_id
                        WHERE f.measure_id = ?1
                          AND fs.uri IS NOT NULL
                          AND c.status = 'done'
                          AND (?2 IS NULL OR c.stream_id = ?2)
                     )
                     SELECT {FACT_ROW_COLS_SLIM} FROM fact f
                       JOIN metric_capture c ON c.id = f.capture_id
                       JOIN ranked r ON r.fact_id = f.id
                      WHERE r.rn = 1
                      ORDER BY c.captured_at ASC, f.id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![measure_id, stream_id], fact_row_mapper(conn)?)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }

    /// The paths each capture SCANNED — i.e. the paths in its snapshot, including
    /// `deleted` tombstones (a deletion is a scan result: "this path is gone").
    /// Used by the engine's running fold to build a per-path trend line: at each
    /// capture, the paths it scanned are evicted from the running state and
    /// replaced by whatever facts it emitted for them. Empty when `capture_ids` is
    /// empty.
    pub async fn scanned_paths_for_captures(
        &self,
        capture_ids: Vec<i64>,
    ) -> Result<Vec<(i64, String)>, DomainError> {
        if capture_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .call(move |conn| {
                let sql = scanned_paths_sql(capture_ids.len());
                let placeholders = vec!["?"; capture_ids.len()].join(", ");
                let mut stmt = conn.prepare_cached(&sql)?;
                // The id list appears in every arm (the full arm's anchors
                // twice), so bind it once per appearance.
                let times = sql.matches(&format!("IN ({placeholders})")).count();
                let binds = (0..times).flat_map(|_| capture_ids.iter());
                let rows = stmt.query_map(rusqlite::params_from_iter(binds), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact_chain::MAX_CHAIN_DEPTH;

    /// Measurement against a COPY of a real database (never the live one):
    /// `OXPLOW_PROFILE_DB=<copy> cargo test … -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "measurement"]
    async fn measure_scanned_paths_on_a_copy() {
        let Ok(path) = std::env::var("OXPLOW_PROFILE_DB") else {
            return;
        };
        let store = SqliteFactStore::new(Database::open(std::path::Path::new(&path)).unwrap());
        let ids_of = |kind: &'static str, n: i64| {
            let db = store.db.clone();
            async move {
                db.call(move |c| {
                    let mut s = c.prepare(
                        "SELECT id FROM metric_capture WHERE status='done' AND scan_kind=?1 ORDER BY id DESC LIMIT ?2",
                    )?;
                    let ids = s.query_map(rusqlite::params![kind, n], |r| r.get::<_, i64>(0))?;
                    ids.collect::<rusqlite::Result<Vec<i64>>>()
                })
                .await
                .unwrap()
            }
        };
        if let Ok(out) = std::env::var("OXPLOW_PROFILE_SQL") {
            std::fs::write(out, scanned_paths_sql(3)).unwrap();
            return;
        }
        for (kind, n) in [
            ("delta", 500),
            ("asserted", 500),
            ("full", 1),
            ("full", 5),
            ("full", 25),
        ] {
            let ids = ids_of(kind, n).await;
            let t = std::time::Instant::now();
            let rows = store.scanned_paths_for_captures(ids.clone()).await.unwrap();
            let took = t.elapsed();
            if kind == "full" {
                // The windowed tree's paths, minus the exclusions: the set
                // the windowless arm must equal.
                let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                let full = format!(
                    "(SELECT id AS capture_id, stream_id, snapshot_id FROM metric_capture WHERE id IN ({list}))"
                );
                let sql = format!(
                    "SELECT t.capture_id, t.path FROM ({}) t WHERE NOT EXISTS (SELECT 1 FROM metric_capture_exclusion x WHERE x.capture_id = t.capture_id AND x.path = t.path)",
                    anchored_tree_sql(&full, &["capture_id"])
                );
                let old: std::collections::BTreeSet<(i64, String)> = store
                    .db
                    .call(move |c| {
                        let mut s = c.prepare(&sql)?;
                        let r = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                        r.collect::<rusqlite::Result<_>>()
                    })
                    .await
                    .unwrap();
                let new: std::collections::BTreeSet<(i64, String)> = rows.iter().cloned().collect();
                assert_eq!(old, new, "the windowless tree lists the same paths");
            }
            println!(
                "MEASURE {kind} x{}: {} rows in {:?}",
                ids.len(),
                rows.len(),
                took
            );
        }
    }

    /// a store write runs in the retried write transaction — the
    /// measure seeding that failed a fresh daemon's boot with "database is
    /// locked" lands while another writer holds the lock past the pool's
    /// busy wait, then lets go.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_write_outlasts_another_writers_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("facts.sqlite");
        let store = SqliteFactStore::new(
            Database::open(&path)
                .unwrap()
                .with_lock_wait(std::time::Duration::from_millis(50)),
        );
        let (held, holding) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            held.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            conn.execute_batch("COMMIT").unwrap();
        });
        holding.recv().unwrap();
        store
            .upsert_measure(NewMeasure::new("acme.todo", "TODOs"))
            .await
            .expect("retried once the lock was free");
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn extension_scoped_specs_and_measures_round_trip_and_prune() {
        let store = fixture().await;
        let mut m = NewMeasure::new("acme.todo", "TODOs");
        m.scope = "oxplow:oxplow/extension?name=acme".into();
        store.upsert_measure(m).await.unwrap();
        assert_eq!(
            store.get_measure("acme.todo").await.unwrap().unwrap().scope,
            "oxplow:oxplow/extension?name=acme"
        );
        for key in ["acme.todos", "acme.gone"] {
            let mut s = NewMetricSpec::base(key, key, "acme.todo", "sum");
            s.scope = "oxplow:oxplow/extension?name=acme".into();
            store.upsert_spec(s).await.unwrap();
        }
        let mut p = NewMetricSpec::base("proj.x", "X", "acme.todo", "sum");
        p.scope = "project".into();
        store.upsert_spec(p).await.unwrap();
        assert_eq!(
            store.get_spec("acme.todos").await.unwrap().unwrap().scope,
            "oxplow:oxplow/extension?name=acme"
        );

        // Only extension specs that are no longer declared go; project ones
        // (and measures, which would take their facts with them) stay.
        let n = store
            .delete_extension_specs_not_in(vec!["acme.todos".into()])
            .await
            .unwrap();
        assert_eq!(n, 1);
        let keys: Vec<String> = store
            .list_specs()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.key)
            .collect();
        assert!(keys.contains(&"acme.todos".to_string()) && keys.contains(&"proj.x".to_string()));
        assert!(!keys.contains(&"acme.gone".to_string()));
        assert!(store.get_measure("acme.todo").await.unwrap().is_some());
    }

    /// a dimension key has one name — its namespaced one. A fact
    /// carrying a bare key is refused, naming the conformed key when the
    /// catalog has one; nothing of the capture is written.
    #[tokio::test]
    async fn a_bare_dimension_key_is_refused_naming_the_conformed_one() {
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure::new("acme.lines", "Lines"))
            .await
            .unwrap();
        let with_dims = |dims: &str| NewFact {
            dims_json: Some(dims.into()),
            ..NewFact::new(m, 1.0)
        };
        let err = store
            .record_facts(
                NewMetricCapture::done(1, "acme", "gauge"),
                vec![with_dims(r#"{"language":"rust"}"#)],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, DomainError::Invalid(m) if m.contains("`language`") && m.contains("`oxplow.language`")),
            "{err:?}"
        );
        let err = store
            .record_facts(
                NewMetricCapture::done(1, "acme", "gauge"),
                vec![with_dims(r#"{"area":"api"}"#)],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, DomainError::Invalid(m) if m.contains("`area`") && m.contains("namespace")),
            "{err:?}"
        );
        assert!(store
            .captures_for_producers(vec!["acme".into()], None)
            .await
            .unwrap()
            .is_empty());
        store
            .record_facts(
                NewMetricCapture::done(1, "acme", "gauge"),
                vec![with_dims(r#"{"oxplow.language":"rust","acme.area":"api"}"#)],
            )
            .await
            .unwrap();
    }

    async fn fixture() -> SqliteFactStore {
        let db = Database::in_memory();
        let db2 = db.clone();
        tokio::task::spawn_blocking(move || {
            db2.with_conn(|conn| {
                let now = "2026-06-30T00:00:00Z";
                conn.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                     VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'main', '/r', ?1, ?1)",
                    [now],
                )?;
                conn.execute(
                    "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                     VALUES (1, 1, 't', ?1, ?1)",
                    [now],
                )?;
                // A turn (1) of a request (1), so a capture made in the turn
                // resolves to both.
                conn.execute_batch(
                    "INSERT INTO agent_turn (id, thread_id, prompt, started_at)
                       VALUES (1, 1, 'p', '2026-06-30T10:00:00.000000Z');
                     INSERT INTO request (id, thread_id, first_turn_id) VALUES (1, 1, 1);
                     UPDATE agent_turn SET request_id = 1 WHERE id = 1;",
                )?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
        SqliteFactStore::new(db)
    }

    async fn measure(store: &SqliteFactStore, key: &str) -> i64 {
        store
            .upsert_measure(NewMeasure::new(key, key))
            .await
            .unwrap()
    }

    fn at(ts: &str) -> Timestamp {
        string_to_ts(ts).unwrap()
    }

    /// A `per-path` measure — the scope the tree fold reads.
    async fn tree_measure(store: &SqliteFactStore, key: &str) -> i64 {
        store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new(key, key)
            })
            .await
            .unwrap()
    }

    // --- change-only complete captures (V39) -----------------------------

    /// One scanned block: subject `id`, at `id.rs:1`, valued `value`.
    fn block(m: i64, id: &str, value: f64) -> NewFact {
        NewFact {
            subject: Some(oxplow_domain::uri::build::block_uri(id, "1-2")),
            path: Some(format!("{id}.rs")),
            line: Some(1),
            ..NewFact::new(m, value)
        }
    }

    /// A whole-tree scan by `producer` on stream 1 at `when`.
    async fn scan(store: &SqliteFactStore, producer: &str, when: &str, facts: Vec<NewFact>) -> i64 {
        let mut capture = NewMetricCapture::done(1, producer, "scan");
        capture.captured_at = Some(at(when));
        store.record_facts(capture, facts).await.unwrap()
    }

    /// What a read returns for one capture: `(subject, value)`, sorted.
    fn shape(rows: &[FactRow], capture: i64) -> Vec<(String, f64)> {
        let mut out: Vec<(String, f64)> = rows
            .iter()
            .filter(|r| r.capture_id == capture)
            .map(|r| (r.subject.clone().unwrap_or_default(), r.value))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The fact rows `capture` stored itself.
    async fn stored(store: &SqliteFactStore, capture: i64) -> i64 {
        store
            .db
            .read(move |c| {
                c.query_row(
                    "SELECT count(*) FROM fact WHERE capture_id = ?1",
                    [capture],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)
            })
            .await
            .unwrap()
    }

    /// A whole-tree scan stores only what changed since the producer's
    /// previous scan, and every read of a capture still returns everything
    /// it scanned, as that capture's own facts.
    #[tokio::test]
    async fn a_complete_scan_stores_what_changed_and_reads_back_whole() {
        let store = fixture().await;
        let m = measure(&store, "acme.dup").await;
        let many: Vec<String> = (0..10).map(|i| format!("k{i}")).collect();
        let base = |extra: &[(&str, f64)]| {
            let mut v: Vec<NewFact> = many.iter().map(|k| block(m, k, 1.0)).collect();
            v.extend(extra.iter().map(|(k, x)| block(m, k, *x)));
            v
        };
        let c1 = scan(&store, "dup", "2026-07-01T00:00:00Z", base(&[])).await;
        let c2 = scan(&store, "dup", "2026-07-02T00:00:00Z", base(&[("new", 4.0)])).await;
        let c3 = scan(&store, "dup", "2026-07-03T00:00:00Z", base(&[("new", 5.0)])).await;
        let c4 = scan(&store, "dup", "2026-07-04T00:00:00Z", base(&[])).await;
        assert_eq!(stored(&store, c1).await, 10, "the first scan stores whole");
        assert_eq!(stored(&store, c2).await, 1, "one added");
        assert_eq!(stored(&store, c3).await, 1, "one changed");
        assert_eq!(stored(&store, c4).await, 0, "one removed");

        let mut expected: Vec<(String, f64)> = many
            .iter()
            .map(|k| (oxplow_domain::uri::build::block_uri(k, "1-2"), 1.0))
            .collect();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        let with = |x: f64| {
            let mut v = expected.clone();
            v.push((oxplow_domain::uri::build::block_uri("new", "1-2"), x));
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        for (capture, want) in [
            (c1, expected.clone()),
            (c2, with(4.0)),
            (c3, with(5.0)),
            (c4, expected.clone()),
        ] {
            let one = store.facts_for_captures(m, vec![capture]).await.unwrap();
            assert_eq!(shape(&one, capture), want, "capture {capture}");
            assert!(one
                .iter()
                .all(|r| r.capture_id == capture && r.producer == "dup"));
        }
        let all = store.facts_for_measure(m).await.unwrap();
        for (capture, want) in [
            (c1, expected.clone()),
            (c2, with(4.0)),
            (c3, with(5.0)),
            (c4, expected),
        ] {
            assert_eq!(shape(&all, capture), want, "history, capture {capture}");
        }
        let in_stream = store.facts_for_measure_in_stream(m, 1).await.unwrap();
        assert_eq!(in_stream.len(), all.len());

        // `v_fact` holds the same rows.
        let dataset: Vec<(i64, String, f64)> = store
            .db
            .call(|conn| {
                let mut st = conn.prepare(
                    "SELECT capture_id, subject, value FROM v_fact
                      WHERE measure_key = 'acme.dup' ORDER BY capture_id, subject",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        let mut engine: Vec<(i64, String, f64)> = all
            .iter()
            .map(|r| (r.capture_id, r.subject.clone().unwrap_or_default(), r.value))
            .collect();
        engine.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        assert_eq!(dataset, engine);
    }

    /// A scan that changed most of what it restates, or that ends a long
    /// chain, stores whole: a read never looks far back.
    #[tokio::test]
    async fn a_large_change_or_a_long_chain_stores_the_capture_whole() {
        let store = fixture().await;
        let m = measure(&store, "acme.dup").await;
        let set = |tag: &str| -> Vec<NewFact> {
            (0..4)
                .map(|i| block(m, &format!("{tag}{i}"), 1.0))
                .collect()
        };
        scan(&store, "dup", "2026-07-01T00:00:00Z", set("a")).await;
        let changed = scan(&store, "dup", "2026-07-02T00:00:00Z", set("b")).await;
        assert_eq!(
            stored(&store, changed).await,
            4,
            "a new population stores whole"
        );
        let empty = scan(&store, "dup", "2026-07-03T00:00:00Z", vec![]).await;
        assert!(store
            .facts_for_captures(m, vec![empty])
            .await
            .unwrap()
            .is_empty());

        let first = scan(&store, "dup", "2026-07-04T00:00:00Z", set("c")).await;
        assert_eq!(stored(&store, first).await, 4);
        let mut last = first;
        for day in 0..MAX_CHAIN_DEPTH as u32 {
            last = scan(
                &store,
                "dup",
                &format!("2026-08-01T{:02}:{:02}:00Z", day / 60, day % 60),
                set("c"),
            )
            .await;
        }
        assert_eq!(
            stored(&store, last).await,
            4,
            "the chain's cap restates whole"
        );
        assert_eq!(
            shape(
                &store.facts_for_captures(m, vec![last]).await.unwrap(),
                last
            )
            .len(),
            4
        );
    }

    /// A failed scan found out nothing about the tree: the next scan diffs
    /// against the last one that finished.
    #[tokio::test]
    async fn a_failed_capture_is_never_a_base() {
        let store = fixture().await;
        let m = measure(&store, "acme.dup").await;
        let set = |n: usize| -> Vec<NewFact> {
            (0..n).map(|i| block(m, &format!("k{i}"), 1.0)).collect()
        };
        scan(&store, "dup", "2026-07-01T00:00:00Z", set(10)).await;
        let mut failed = NewMetricCapture::done(1, "dup", "scan");
        failed.status = "failed".into();
        failed.captured_at = Some(at("2026-07-02T00:00:00Z"));
        store.record_facts(failed, vec![]).await.unwrap();
        let next = scan(&store, "dup", "2026-07-03T00:00:00Z", set(11)).await;
        assert_eq!(
            stored(&store, next).await,
            1,
            "diffed against the finished scan"
        );
        assert_eq!(
            store.facts_for_captures(m, vec![next]).await.unwrap().len(),
            11
        );
    }

    /// Pruning the capture that stored facts a kept capture still holds
    /// moves them up to it, so it reads back the same.
    #[tokio::test]
    async fn pruning_a_capture_moves_the_facts_a_kept_one_holds() {
        let store = fixture().await;
        let m = measure(&store, "acme.dup").await;
        let set = |x: f64| -> Vec<NewFact> {
            let mut v: Vec<NewFact> = (0..10).map(|i| block(m, &format!("k{i}"), 1.0)).collect();
            v.push(block(m, "a", x));
            v
        };
        let old = scan(&store, "dup", "2026-07-01T00:00:00Z", set(1.0)).await;
        let kept = scan(&store, "dup", "2026-07-02T00:00:00Z", set(2.0)).await;
        assert_eq!(stored(&store, kept).await, 1);
        let before = shape(
            &store.facts_for_captures(m, vec![kept]).await.unwrap(),
            kept,
        );
        let pruned = store
            .prune_aged_captures(at("2026-07-01T12:00:00Z"))
            .await
            .unwrap();
        assert_eq!(pruned, 1);
        assert!(store.get_capture(old).await.unwrap().is_none());
        let after = shape(
            &store.facts_for_captures(m, vec![kept]).await.unwrap(),
            kept,
        );
        assert_eq!(after, before);
        assert_eq!(stored(&store, kept).await, 11, "moved up to it");
    }

    // --- per-path fold (V54) helpers -------------------------------

    /// A snapshot on stream 1 carrying `files` as `(path, storage)` rows —
    /// `storage` is `"oxplow"` (present) or `"deleted"` (a tombstone). This is the
    /// gauge's SCANNED SET: the fold reads it to know which paths a capture
    /// restated.
    async fn snapshot_with(store: &SqliteFactStore, snap_id: i64, files: &[(&str, &str)]) {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(p, s)| ((*p).to_string(), (*s).to_string()))
            .collect();
        let db = store.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| {
                let now = "2026-06-30T00:00:00Z";
                conn.execute(
                    "INSERT INTO snapshot (id, stream_id, created_at) VALUES (?1, 1, ?2)",
                    params![snap_id, now],
                )?;
                for (path, storage) in &files {
                    conn.execute(
                        "INSERT INTO file_snapshot
                           (stream_id, path, blob_hash, size_bytes, captured_at, snapshot_id, storage)
                         VALUES (1, ?1, 'h', 1, ?2, ?3, ?4)",
                        params![path, now, snap_id, storage],
                    )?;
                }
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
    }

    /// A gauge capture by `producer` over `snap_id`, emitting one fact per
    /// `(path, value)`. Mirrors what `record_collector_facts` writes.
    async fn gauge_capture(
        store: &SqliteFactStore,
        producer: &str,
        snap_id: i64,
        captured_at: &str,
        measure_id: i64,
        facts: &[(&str, f64)],
    ) -> i64 {
        let mut capture = NewMetricCapture::done(
            1,
            producer,
            oxplow_domain::uri::build::keyed(oxplow_domain::uri::resources::METRIC, producer),
        );
        capture.snapshot_id = Some(snap_id);
        capture.captured_at = Some(at(captured_at));
        let rows: Vec<NewFact> = facts
            .iter()
            .map(|(path, value)| NewFact {
                subject: Some(oxplow_domain::uri::build::file_uri(path)),
                path: Some((*path).to_string()),
                ..NewFact::new(measure_id, *value)
            })
            .collect();
        store.record_facts(capture, rows).await.unwrap()
    }

    /// P4.11: the `v_tree_fact` dataset is the engine's fold — for
    /// measure `m` (made per-path, which the model reads) on stream 1, the
    /// same facts `latest_tree_facts` returns.
    async fn dataset_agrees(store: &SqliteFactStore, m: i64) {
        let mut engine: Vec<i64> = store
            .latest_tree_facts(m, Some(1))
            .await
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect();
        engine.sort();
        let dataset: Vec<i64> = store
            .db
            .call(move |conn| {
                conn.execute(
                    "UPDATE measure SET capture_scope = 'per-path' WHERE id = ?1",
                    [m],
                )?;
                let mut st = conn.prepare(
                    "SELECT t.id FROM v_tree_fact t JOIN measure m ON m.key = t.measure_key
                     WHERE m.id = ?1 AND t.stream_id = 1 ORDER BY t.id",
                )?;
                let ids = st
                    .query_map([m], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok(ids)
            })
            .await
            .unwrap();
        assert_eq!(
            dataset, engine,
            "v_tree_fact disagrees with the engine's fold"
        );
    }

    // --- v_change_fact: the fold as of a change's head -----------------

    /// A done change on stream 1 headed at `head` with `paths` changed.
    async fn change_headed(store: &SqliteFactStore, id: i64, head: &str, paths: &[&str]) {
        change_headed_at(store, id, head, None, paths).await;
    }

    /// [`change_headed`] with the snapshot its analysis ran against.
    async fn change_headed_at(
        store: &SqliteFactStore,
        id: i64,
        head: &str,
        snapshot: Option<i64>,
        paths: &[&str],
    ) {
        let (head, paths): (String, Vec<String>) = (
            head.to_string(),
            paths.iter().map(|p| p.to_string()).collect(),
        );
        store
            .db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO change (id, stream_id, kind, target, head_revision, status, snapshot_id)
                     VALUES (?1, 1, 'range', ?2, ?3, 'done', ?4)",
                    params![id, format!("t{id}"), head, snapshot],
                )?;
                for p in &paths {
                    conn.execute(
                        "INSERT INTO change_file (change_id, path, status, additions, deletions, is_test)
                         VALUES (?1, ?2, 'modified', 1, 0, 0)",
                        params![id, p],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// `(path, value)` of `v_change_fact` for `change`, sorted.
    async fn change_facts(store: &SqliteFactStore, change: i64) -> Vec<(String, f64)> {
        store
            .db
            .call(move |conn| {
                let mut st = conn.prepare(
                    "SELECT path, value FROM v_change_fact WHERE change_id = ?1 ORDER BY path, value",
                )?;
                let rows = st
                    .query_map([change], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
    }

    fn pv(path: &str, v: f64) -> (String, f64) {
        (path.to_string(), v)
    }

    /// In a worktree a change's file can be one only HEAD has (no row of the
    /// stream's own log): a full capture restates it, and a delta capture at
    /// the first snapshot after HEAD changed it restates it again.
    #[tokio::test]
    async fn v_change_fact_reads_a_worktrees_head_files() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        head_files(&store, &[("h.rs", Some("o1"), 0)]).await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        full_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("h.rs", 1.0), ("a.rs", 2.0)],
        )
        .await;
        head_files(&store, &[("h.rs", Some("o1b"), 1)]).await;
        snapshot_with(&store, 2, &[]).await;
        gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("h.rs", 5.0)],
        )
        .await;
        change_headed_at(&store, 10, "snap:1", None, &["h.rs"]).await;
        change_headed_at(&store, 11, "snap:2", None, &["h.rs"]).await;
        assert_eq!(change_facts(&store, 10).await, vec![pv("h.rs", 1.0)]);
        assert_eq!(change_facts(&store, 11).await, vec![pv("h.rs", 5.0)]);
    }

    /// At the latest snapshot it is `v_tree_fact` for the change's paths; at
    /// an older one it is the facts then: a fact later fixed is still there,
    /// a file added later is absent, a later deletion hasn't happened.
    #[tokio::test]
    async fn v_change_fact_is_the_fold_as_of_the_changes_head() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;
        // a.rs is fixed (no fact now); c.rs is added later; b.rs is deleted.
        snapshot_with(&store, 2, &[("a.rs", "oxplow"), ("c.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("c.rs", 5.0)],
        )
        .await;
        snapshot_with(&store, 3, &[("b.rs", "deleted")]).await;
        gauge_capture(&store, "g", 3, "2026-06-30T12:00:00.000000Z", m, &[]).await;
        let paths = ["a.rs", "b.rs", "c.rs"];
        change_headed(&store, 1, "snap:1", &paths).await;
        change_headed(&store, 2, "snap:2", &paths).await;
        change_headed(&store, 3, "snap:3", &paths).await;
        change_headed_at(&store, 4, "working", Some(3), &paths).await;
        change_headed(&store, 5, "git:abc", &paths).await;
        assert_eq!(
            change_facts(&store, 1).await,
            [pv("a.rs", 3.0), pv("b.rs", 2.0)],
            "then: c.rs didn't exist"
        );
        assert_eq!(
            change_facts(&store, 2).await,
            [pv("b.rs", 2.0), pv("c.rs", 5.0)],
            "a.rs was fixed, b.rs not yet deleted"
        );
        assert_eq!(change_facts(&store, 3).await, [pv("c.rs", 5.0)]);
        assert_eq!(
            change_facts(&store, 4).await,
            change_facts(&store, 3).await,
            "working is the snapshot its analysis ran against"
        );
        // A snapshot landing after the analysis doesn't move its facts: the
        // hunks are of snapshot 2, so the facts are too.
        change_headed_at(&store, 7, "working", Some(2), &paths).await;
        assert_eq!(
            change_facts(&store, 7).await,
            change_facts(&store, 2).await,
            "a working change reads its analysis snapshot, not the latest"
        );
        assert!(
            change_facts(&store, 5).await.is_empty(),
            "a git head has no snapshot"
        );
        // The oracle: the latest snapshot is `v_tree_fact` over the paths.
        let tree = store
            .db
            .call(move |conn| {
                let mut st = conn.prepare(
                    "SELECT path, value FROM v_tree_fact WHERE stream_id = 1 ORDER BY path, value",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(change_facts(&store, 3).await, tree);
        // Only the change's own files.
        change_headed(&store, 6, "snap:2", &["c.rs"]).await;
        assert_eq!(change_facts(&store, 6).await, [pv("c.rs", 5.0)]);
    }

    /// A path a capture was not given keeps its older facts; a full capture
    /// restates the tree as of its anchor; the latest full capture at or
    /// before the head is the one that counts.
    #[tokio::test]
    async fn v_change_fact_honours_exclusions_and_full_captures() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;
        // A later scan of a.rs that wasn't given the file: its facts stay.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        let mut excluded = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        excluded.snapshot_id = Some(2);
        excluded.captured_at = Some(at("2026-06-30T11:00:00.000000Z"));
        excluded.excluded = vec![("a.rs".into(), "oversize".into())];
        store.record_facts(excluded, vec![]).await.unwrap();
        // A full baseline anchored at snapshot 3 restates both files.
        snapshot_with(&store, 3, &[("b.rs", "oxplow")]).await;
        let mut full = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        full.snapshot_id = Some(3);
        full.scan_kind = "full".into();
        full.captured_at = Some(at("2026-06-30T12:00:00.000000Z"));
        store
            .record_facts(
                full,
                vec![
                    NewFact {
                        subject: Some(oxplow_domain::uri::build::file_uri("a.rs")),
                        path: Some("a.rs".into()),
                        ..NewFact::new(m, 9.0)
                    },
                    NewFact {
                        subject: Some(oxplow_domain::uri::build::file_uri("b.rs")),
                        path: Some("b.rs".into()),
                        ..NewFact::new(m, 8.0)
                    },
                ],
            )
            .await
            .unwrap();
        change_headed(&store, 1, "snap:2", &["a.rs", "b.rs"]).await;
        change_headed(&store, 2, "snap:3", &["a.rs", "b.rs"]).await;
        assert_eq!(
            change_facts(&store, 1).await,
            [pv("a.rs", 3.0), pv("b.rs", 2.0)],
            "the excluded path keeps its older facts"
        );
        assert_eq!(
            change_facts(&store, 2).await,
            [pv("a.rs", 9.0), pv("b.rs", 8.0)],
            "the full capture restates the tree as of its anchor"
        );
    }

    /// A capture with no snapshot (an agent's `oxplow.metric.record`, a
    /// synthetic write) restates the paths it emitted: a working change reads
    /// it at once; a change headed at a snapshot reads only what was asserted
    /// by then.
    #[tokio::test]
    async fn v_change_fact_reads_asserted_captures() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let mut asserted = NewMetricCapture::done(1, "hook", "hook");
        asserted.captured_at = Some(at("2026-07-01T00:00:00.000000Z"));
        store
            .record_facts(
                asserted,
                vec![NewFact {
                    subject: Some(oxplow_domain::uri::build::file_uri("a.rs")),
                    path: Some("a.rs".into()),
                    ..NewFact::new(m, 4.0)
                }],
            )
            .await
            .unwrap();
        change_headed_at(&store, 1, "working", Some(1), &["a.rs"]).await;
        change_headed(&store, 2, "snap:1", &["a.rs"]).await;
        assert_eq!(
            change_facts(&store, 1).await,
            [pv("a.rs", 4.0)],
            "a working change reads it"
        );
        assert!(
            change_facts(&store, 2).await.is_empty(),
            "snapshot 1 (made 2026-06-30) predates it"
        );
    }

    /// Reading one change is a probe of that change's own paths, not a scan:
    /// the plan uses the path and capture indexes, and the cost doesn't grow
    /// with captures of other files.
    #[tokio::test]
    async fn v_change_fact_reads_only_the_changes_paths() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        // 300 files, each scanned across 6 snapshots by one producer (a few
        // hundred rows). `OXPLOW_PERF=1` makes it 8 producers and 60 snapshots:
        // 480 captures, 24,000 facts.
        let (producers, snaps, nfiles) = if std::env::var_os("OXPLOW_PERF").is_some() {
            (8, 60_i64, 50)
        } else {
            (1, 6_i64, 300)
        };
        let names: Vec<String> = (0..nfiles).map(|i| format!("src/f{i}.rs")).collect();
        for snap in 1..=snaps {
            let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "oxplow")).collect();
            snapshot_with(&store, snap, &files).await;
            for producer in 0..producers {
                let facts: Vec<(&str, f64)> =
                    names.iter().map(|n| (n.as_str(), snap as f64)).collect();
                gauge_capture(
                    &store,
                    &format!("g{producer}"),
                    snap,
                    &format!(
                        "2026-06-30T{:02}:{:02}:{producer:02}.000000Z",
                        snap / 60,
                        snap % 60
                    ),
                    m,
                    &facts,
                )
                .await;
            }
        }
        change_headed(&store, 1, "snap:3", &["src/f7.rs", "src/f9.rs"]).await;
        let plan: String = store
            .db
            .call(|conn| {
                let mut st = conn.prepare(
                    "EXPLAIN QUERY PLAN SELECT * FROM v_change_fact WHERE change_id = 1",
                )?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows.join("\n"))
            })
            .await
            .unwrap();
        assert!(
            !plan.contains("SCAN metric_capture")
                && !plan.contains("SCAN file_snapshot")
                && !plan.contains("SCAN fact\n"),
            "{plan}"
        );
        let started = std::time::Instant::now();
        let got = change_facts(&store, 1).await;
        eprintln!(
            "v_change_fact over 2 changed files ({producers} producers, {snaps} snapshots, {nfiles} files): {:?}",
            started.elapsed()
        );
        let want: Vec<(String, f64)> = (0..producers)
            .flat_map(|_| [pv("src/f7.rs", 3.0), pv("src/f9.rs", 3.0)])
            .collect();
        assert_eq!(got.len(), want.len());
        assert!(got.iter().all(|(_, v)| *v == 3.0));
    }

    /// P4.11: `v_function` is each function's latest complexity —
    /// a rescan of its file replaces it, a function removed from the file
    /// goes, and a file not rescanned keeps its functions.
    #[tokio::test]
    async fn v_function_is_the_latest_complexity_per_function() {
        let store = fixture().await;
        let m = store
            .db
            .call(|conn| {
                conn.query_row(
                    "SELECT id FROM measure WHERE key = 'oxplow.complexity'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let capture = |snap: i64, at_: &str, fns: &[(&str, &str, f64)]| {
            let mut c =
                NewMetricCapture::done(1, "complexity", "oxplow:oxplow/metric?metric=complexity");
            c.snapshot_id = Some(snap);
            c.captured_at = Some(at(at_));
            let facts: Vec<NewFact> = fns
                .iter()
                .map(|(path, name, v)| NewFact {
                    subject: Some(oxplow_domain::uri::build::symbol_uri(path, name)),
                    path: Some((*path).to_string()),
                    line: Some(3),
                    dims_json: Some(r#"{"oxplow.language":"rust"}"#.into()),
                    ..NewFact::new(m, *v)
                })
                .collect();
            (c, facts)
        };
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        // The symbol index names them: `v_function` takes a function's
        // name and kind from the `v_symbol` row its ref is.
        let row = |id: &str, container: Option<&str>| crate::SymbolRow {
            id: id.into(),
            name: id.rsplit("::").next().unwrap().into(),
            kind: "function".into(),
            container: container.map(Into::into),
            signature: None,
            line: 3,
            col: 1,
            start_line: 3,
            start_col: 1,
            end_line: 5,
            end_col: 1,
        };
        // `snapshot_with` gives every file the content hash `h`.
        let file = |path: &str, rows: Vec<crate::SymbolRow>| crate::FileVersion {
            path: path.into(),
            content_hash: "h".into(),
            language: "rust".into(),
            language_fp: "fp".into(),
            rows,
            relations: Vec::new(),
        };
        crate::SqliteSymbolStore::new(store.db.clone())
            .record_versions(vec![
                file("a.rs", vec![row("one", None), row("two", None)]),
                file("b.rs", vec![row("Widget::three", Some("Widget"))]),
            ])
            .await
            .unwrap();
        let (c, f) = capture(
            1,
            "2026-06-30T10:00:00.000000Z",
            &[
                ("a.rs", "one", 4.0),
                ("a.rs", "two", 7.0),
                ("b.rs", "Widget::three", 2.0),
            ],
        );
        store.record_facts(c, f).await.unwrap();
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        let (c, f) = capture(2, "2026-06-30T11:00:00.000000Z", &[("a.rs", "one", 9.0)]);
        store.record_facts(c, f).await.unwrap();
        let rows: Vec<(String, String, f64, Option<String>)> = store
            .db
            .call(|conn| {
                let mut st = conn.prepare(
                    "SELECT name, path, complexity, language FROM v_function
                     WHERE stream_id = 1 ORDER BY name",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("one".into(), "a.rs".into(), 9.0, Some("rust".into())),
                ("three".into(), "b.rs".into(), 2.0, Some("rust".into())),
            ]
        );
    }

    fn total(facts: &[FactRow]) -> f64 {
        facts.iter().map(|f| f.value).sum()
    }

    #[tokio::test]
    async fn per_path_fold_supersedes_a_rescanned_file_that_dropped_to_zero() {
        // THE core bug. Baseline: a.rs has 3, b.rs has 2 (total 5). Then a.rs is
        // edited to 0 — the gauge emits NO fact for it (the `if c > 0:` guard), but
        // a.rs IS in the new snapshot, so the new capture supersedes it → 2.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;
        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            5.0
        );

        // Only a.rs changed; it now has zero hits, so the gauge emits nothing.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        gauge_capture(&store, "g", 2, "2026-06-30T11:00:00.000000Z", m, &[]).await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 2.0, "a.rs superseded to 0; b.rs unchanged");
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].path.as_deref(), Some("b.rs"));
        dataset_agrees(&store, m).await;
    }

    #[tokio::test]
    async fn per_path_fold_drops_a_deleted_file() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;

        // a.rs is deleted: its latest row is a tombstone. No gauge fact for it.
        snapshot_with(&store, 2, &[("a.rs", "deleted")]).await;
        gauge_capture(&store, "g", 2, "2026-06-30T11:00:00.000000Z", m, &[]).await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 2.0, "the deleted file's 3 is gone");
        assert_eq!(facts[0].path.as_deref(), Some("b.rs"));
        dataset_agrees(&store, m).await;
    }

    #[tokio::test]
    async fn per_path_fold_keeps_unchanged_files_from_the_baseline() {
        // The incrementality guarantee: a file never rescanned since the baseline
        // keeps contributing. This is what makes delta captures correct.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;

        // Only a.rs is rescanned, now 10. b.rs (untouched) keeps its 2.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 10.0)],
        )
        .await;

        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            12.0
        );
        dataset_agrees(&store, m).await;
    }

    /// A `scan_kind = 'full'` capture by `producer` anchored to `snap_id` —
    /// what the baseline sweep records: its scanned set is the
    /// RECONSTRUCTED tree as-of that snapshot, not the snapshot's own rows.
    async fn full_capture(
        store: &SqliteFactStore,
        producer: &str,
        snap_id: i64,
        captured_at: &str,
        measure_id: i64,
        facts: &[(&str, f64)],
    ) -> i64 {
        let mut capture = NewMetricCapture::done(
            1,
            producer,
            oxplow_domain::uri::build::keyed(oxplow_domain::uri::resources::METRIC, producer),
        );
        capture.snapshot_id = Some(snap_id);
        capture.captured_at = Some(at(captured_at));
        capture.scan_kind = "full".into();
        let rows: Vec<NewFact> = facts
            .iter()
            .map(|(path, value)| NewFact {
                subject: Some(oxplow_domain::uri::build::file_uri(path)),
                path: Some((*path).to_string()),
                ..NewFact::new(measure_id, *value)
            })
            .collect();
        store.record_facts(capture, rows).await.unwrap()
    }

    // --- per-path holds (V43) --------------------------------------------

    async fn per_path_measure(store: &SqliteFactStore) -> i64 {
        store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.complexity", "acme.complexity")
            })
            .await
            .unwrap()
    }

    /// A code gauge's `scan_kind` capture by `fns` over `snap_id`: one fact
    /// per `(path, function, value, line)`.
    async fn fn_scan(
        store: &SqliteFactStore,
        scan_kind: &str,
        snap_id: i64,
        when: &str,
        m: i64,
        fns: &[(&str, &str, f64, i64)],
    ) -> i64 {
        let mut capture = NewMetricCapture::done(1, "fns", "oxplow:oxplow/metric?metric=fns");
        capture.snapshot_id = Some(snap_id);
        capture.captured_at = Some(at(when));
        capture.scan_kind = scan_kind.into();
        let rows: Vec<NewFact> = fns
            .iter()
            .map(|(path, name, value, line)| NewFact {
                subject: Some(oxplow_domain::uri::build::symbol_uri(path, name)),
                path: Some((*path).to_string()),
                line: Some(*line),
                ..NewFact::new(m, *value)
            })
            .collect();
        store.record_facts(capture, rows).await.unwrap()
    }

    /// What a read gives `capture`: `(subject, value, line)`, sorted.
    fn fn_shape(rows: &[FactRow], capture: i64) -> Vec<(String, f64, Option<i64>)> {
        let mut out: Vec<(String, f64, Option<i64>)> = rows
            .iter()
            .filter(|r| r.capture_id == capture)
            .map(|r| (r.subject.clone().unwrap_or_default(), r.value, r.line))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// `(subject, value, line)` of `facts`, sorted.
    fn tree_shape(facts: &[FactRow]) -> Vec<(String, f64, Option<i64>)> {
        let mut out: Vec<(String, f64, Option<i64>)> = facts
            .iter()
            .map(|r| (r.subject.clone().unwrap_or_default(), r.value, r.line))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// `v_tree_fact` and `v_fact` give the same lines the engine does.
    async fn datasets_hold_the_same_lines(store: &SqliteFactStore, m: i64) {
        let engine = tree_shape(&store.latest_tree_facts(m, Some(1)).await.unwrap());
        let dataset: Vec<(String, f64, Option<i64>)> = store
            .db
            .call(|conn| {
                let mut st = conn.prepare(
                    "SELECT subject, value, line FROM v_tree_fact
                      WHERE measure_key = 'acme.complexity' AND stream_id = 1 ORDER BY subject",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(dataset, engine, "v_tree_fact");
        let all = store.facts_for_measure(m).await.unwrap();
        let mut engine: Vec<(i64, String, f64, Option<i64>)> = all
            .iter()
            .map(|r| {
                (
                    r.capture_id,
                    r.subject.clone().unwrap_or_default(),
                    r.value,
                    r.line,
                )
            })
            .collect();
        engine.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let dataset: Vec<(i64, String, f64, Option<i64>)> = store
            .db
            .call(|conn| {
                let mut st = conn.prepare(
                    "SELECT capture_id, subject, value, line FROM v_fact
                      WHERE measure_key = 'acme.complexity' ORDER BY capture_id, subject",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(dataset, engine, "v_fact");
    }

    async fn line_moves(store: &SqliteFactStore) -> i64 {
        store
            .db
            .read(|c| {
                c.query_row("SELECT count(*) FROM fact_line", [], |r| r.get(0))
                    .map_err(map_sql_err)
            })
            .await
            .unwrap()
    }

    fn sym(name: &str, value: f64, line: i64) -> (String, f64, Option<i64>) {
        (
            oxplow_domain::uri::build::symbol_uri("a.rs", name),
            value,
            Some(line),
        )
    }

    /// A rescanned file stores only the functions that changed; one that
    /// only moved is recorded as a line move. Every capture still reads
    /// exactly what it scanned, lines included, and so do the fold and the
    /// datasets.
    #[tokio::test]
    async fn a_rescanned_file_stores_what_changed_and_holds_the_rest() {
        let store = fixture().await;
        let m = per_path_measure(&store).await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        let c1 = fn_scan(
            &store,
            "delta",
            1,
            "2026-06-30T10:00:00Z",
            m,
            &[
                ("a.rs", "f", 1.0, 1),
                ("a.rs", "g", 2.0, 10),
                ("a.rs", "h", 3.0, 20),
                ("b.rs", "k", 1.0, 1),
            ],
        )
        .await;
        // `f` got more complex and two lines longer: `g` and `h` moved.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        let c2 = fn_scan(
            &store,
            "delta",
            2,
            "2026-06-30T11:00:00Z",
            m,
            &[
                ("a.rs", "f", 5.0, 1),
                ("a.rs", "g", 2.0, 12),
                ("a.rs", "h", 3.0, 22),
            ],
        )
        .await;
        assert_eq!(stored(&store, c2).await, 1, "only `f` changed");
        assert_eq!(line_moves(&store).await, 2, "`g` and `h` moved");
        let read = |c: i64| {
            let store = &store;
            async move { fn_shape(&store.facts_for_captures(m, vec![c]).await.unwrap(), c) }
        };
        assert_eq!(read(c1).await.len(), 4);
        assert_eq!(
            read(c1).await[1],
            sym("g", 2.0, 10),
            "c1 keeps its own lines"
        );
        let at_c2 = vec![sym("f", 5.0, 1), sym("g", 2.0, 12), sym("h", 3.0, 22)];
        assert_eq!(read(c2).await, at_c2);
        let tree = tree_shape(&store.latest_tree_facts(m, Some(1)).await.unwrap());
        assert_eq!(tree.len(), 4);
        assert_eq!(tree[1], sym("g", 2.0, 12));
        datasets_hold_the_same_lines(&store, m).await;
        dataset_agrees(&store, m).await;

        // The file is rescanned empty, then as it was: the empty scan holds
        // nothing, and the next stores nothing new.
        snapshot_with(&store, 3, &[("a.rs", "oxplow")]).await;
        let c3 = fn_scan(&store, "delta", 3, "2026-06-30T12:00:00Z", m, &[]).await;
        assert!(read(c3).await.is_empty());
        assert_eq!(
            tree_shape(&store.latest_tree_facts(m, Some(1)).await.unwrap()).len(),
            1
        );
        snapshot_with(&store, 4, &[("a.rs", "oxplow")]).await;
        let c4 = fn_scan(
            &store,
            "delta",
            4,
            "2026-06-30T13:00:00Z",
            m,
            &[
                ("a.rs", "f", 5.0, 1),
                ("a.rs", "g", 2.0, 12),
                ("a.rs", "h", 3.0, 22),
            ],
        )
        .await;
        assert_eq!(stored(&store, c4).await, 0);
        assert_eq!(read(c4).await, at_c2);
        assert_eq!(read(c2).await, at_c2);
        datasets_hold_the_same_lines(&store, m).await;
    }

    /// A file that mostly changed, or whose holds ran 32 scans, is stored
    /// whole: a read never looks far back.
    #[tokio::test]
    async fn a_mostly_changed_or_long_held_file_is_stored_whole() {
        let store = fixture().await;
        let m = per_path_measure(&store).await;
        let fns = |v: f64| -> Vec<(&'static str, &'static str, f64, i64)> {
            vec![("a.rs", "f", v, 1), ("a.rs", "g", v, 10)]
        };
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        fn_scan(&store, "delta", 1, "2026-06-30T10:00:00Z", m, &fns(1.0)).await;
        let changed = fn_scan(&store, "delta", 1, "2026-06-30T10:01:00Z", m, &fns(2.0)).await;
        assert_eq!(stored(&store, changed).await, 2);
        let mut last = changed;
        for i in 0..crate::fact_chain::MAX_CHAIN_DEPTH as u32 {
            last = fn_scan(
                &store,
                "delta",
                1,
                &format!("2026-07-01T{:02}:{:02}:00Z", i / 60, i % 60),
                m,
                &fns(2.0),
            )
            .await;
        }
        assert_eq!(
            stored(&store, last).await,
            2,
            "the hold's cap restates it whole"
        );
        assert_eq!(
            store.facts_for_captures(m, vec![last]).await.unwrap().len(),
            2
        );
    }

    /// Pruning the scans a baseline stands on moves the facts it holds up
    /// to it, at the lines it saw: it reads the same afterwards.
    #[tokio::test]
    async fn pruning_dominated_scans_moves_the_facts_the_baseline_holds() {
        let store = fixture().await;
        let m = per_path_measure(&store).await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        fn_scan(
            &store,
            "delta",
            1,
            "2026-06-30T10:00:00Z",
            m,
            &[
                ("a.rs", "f", 1.0, 1),
                ("a.rs", "g", 2.0, 10),
                ("a.rs", "h", 3.0, 20),
                ("b.rs", "k", 1.0, 1),
            ],
        )
        .await;
        let full = fn_scan(
            &store,
            "full",
            1,
            "2026-06-30T11:00:00Z",
            m,
            &[
                ("a.rs", "f", 1.0, 3),
                ("a.rs", "g", 2.0, 12),
                ("a.rs", "h", 3.0, 22),
                ("b.rs", "k", 1.0, 1),
            ],
        )
        .await;
        assert_eq!(stored(&store, full).await, 0);
        let before = fn_shape(
            &store.facts_for_captures(m, vec![full]).await.unwrap(),
            full,
        );
        let tree_before = tree_shape(&store.latest_tree_facts(m, Some(1)).await.unwrap());
        assert_eq!(store.prune_dominated_tree_captures(1).await.unwrap(), 1);
        assert_eq!(stored(&store, full).await, 4, "moved up to the baseline");
        assert_eq!(
            line_moves(&store).await,
            0,
            "their lines are the baseline's now"
        );
        assert_eq!(
            fn_shape(
                &store.facts_for_captures(m, vec![full]).await.unwrap(),
                full
            ),
            before
        );
        assert_eq!(
            tree_shape(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            tree_before
        );
        datasets_hold_the_same_lines(&store, m).await;
    }

    /// Retention keeps a held fact's last holder, and moves the facts an
    /// aged-out scan stored up to the scan that still holds them.
    #[tokio::test]
    async fn pruning_aged_scans_moves_the_facts_a_kept_scan_holds() {
        let store = fixture().await;
        let m = per_path_measure(&store).await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let old = fn_scan(
            &store,
            "delta",
            1,
            "2026-06-30T10:00:00Z",
            m,
            &[
                ("a.rs", "f", 1.0, 1),
                ("a.rs", "g", 2.0, 10),
                ("a.rs", "h", 3.0, 20),
            ],
        )
        .await;
        let kept = fn_scan(
            &store,
            "delta",
            1,
            "2026-07-02T10:00:00Z",
            m,
            &[
                ("a.rs", "f", 5.0, 1),
                ("a.rs", "g", 2.0, 12),
                ("a.rs", "h", 3.0, 22),
            ],
        )
        .await;
        let before = fn_shape(
            &store.facts_for_captures(m, vec![kept]).await.unwrap(),
            kept,
        );
        assert_eq!(
            store
                .prune_aged_captures(at("2026-07-01T00:00:00Z"))
                .await
                .unwrap(),
            1
        );
        assert!(store.get_capture(old).await.unwrap().is_none());
        assert_eq!(
            fn_shape(
                &store.facts_for_captures(m, vec![kept]).await.unwrap(),
                kept
            ),
            before
        );
        assert_eq!(stored(&store, kept).await, 3);
        assert_eq!(line_moves(&store).await, 0);
    }

    #[tokio::test]
    async fn full_scan_capture_supersedes_the_whole_reconstructed_tree() {
        // The baseline: a full scan anchored to a DELTA snapshot must
        // supersede every path in the reconstructed tree at that snapshot —
        // not just the delta's own rows. b.rs dropped to 0 (no fact emitted);
        // it is NOT in snapshot 2's rows, but it IS in the reconstructed tree,
        // so the full capture supersedes it.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;

        // A delta snapshot listing ONLY a.rs; the baseline runs over it.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        full_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 1.0)],
        )
        .await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(
            total(&facts),
            1.0,
            "the full scan restates the whole tree: b.rs's stale 2 must be gone"
        );
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].path.as_deref(), Some("a.rs"));
        dataset_agrees(&store, m).await;
    }

    #[tokio::test]
    async fn full_scan_capture_excludes_deleted_paths_from_the_reconstruction() {
        // Reconstruction semantics match `tree_at`: a path whose latest row
        // (<= the anchor snapshot) is a tombstone is out of the tree, so the
        // full capture supersedes-to-nothing rather than resurrecting it.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;

        // b.rs deleted; the baseline then runs anchored to snapshot 2.
        snapshot_with(&store, 2, &[("b.rs", "deleted")]).await;
        full_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 1.0)],
        )
        .await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 1.0, "a rescanned to 1; deleted b gone");
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].path.as_deref(), Some("a.rs"));
        dataset_agrees(&store, m).await;
    }

    #[tokio::test]
    async fn asserted_capture_with_snapshot_restates_only_its_emitted_paths() {
        //  direction: `oxplow.metric.record` captures now carry a snapshot for
        // PROVENANCE — but their scanned set stays "exactly what I emitted".
        // If the snapshot were treated as a delta scanned set, this assertion
        // over snapshot 1 (which lists b.rs) would wipe b.rs's gauge fact.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;

        let mut capture = NewMetricCapture::done(1, "g", "agent");
        capture.snapshot_id = Some(1);
        capture.captured_at = Some(at("2026-06-30T11:00:00.000000Z"));
        capture.scan_kind = "asserted".into();
        let rows = vec![NewFact {
            subject: Some(oxplow_domain::uri::build::file_uri("a.rs")),
            path: Some("a.rs".into()),
            ..NewFact::new(m, 7.0)
        }];
        store.record_facts(capture, rows).await.unwrap();

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 9.0, "a.rs updated to 7, b.rs's 2 untouched");
        dataset_agrees(&store, m).await;
    }

    #[tokio::test]
    async fn snapshotless_capture_is_coerced_to_asserted() {
        // delta/full semantics need a snapshot to anchor on; a snapshot-less
        // capture can only be an assertion. The insert coerces so no caller
        // can accidentally record an unanchorable scan.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        let capture = NewMetricCapture::done(1, "g", "agent"); // scan_kind: delta, no snapshot
        let rows = vec![NewFact {
            path: Some("a.rs".into()),
            ..NewFact::new(m, 4.0)
        }];
        store.record_facts(capture, rows).await.unwrap();
        // Behaves as an assertion: its emitted path is its scanned set.
        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 4.0);
    }

    #[tokio::test]
    async fn has_full_capture_tracks_baseline_state_per_producer_and_version() {
        let store = fixture().await;
        let m = measure(&store, "acme.hits").await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;

        // Delta capture alone doesn't count as a baseline.
        gauge_capture(&store, "g", 1, "2026-06-30T10:00:00.000000Z", m, &[]).await;
        assert!(!store.has_full_capture("g", 1, Some("v1")).await.unwrap());

        // A full capture at v1 counts — for v1 (and for "any version").
        let mut capture = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        capture.snapshot_id = Some(1);
        capture.scan_kind = "full".into();
        capture.producer_version = Some("v1".into());
        store.record_facts(capture, Vec::new()).await.unwrap();
        assert!(store.has_full_capture("g", 1, Some("v1")).await.unwrap());
        assert!(store.has_full_capture("g", 1, None).await.unwrap());
        // …but not for a different fingerprint (script changed → re-baseline).
        assert!(!store.has_full_capture("g", 1, Some("v2")).await.unwrap());
    }

    /// HEAD's files as they were at a snapshot (`head_file_log`), for a
    /// worktree whose log holds only what it changed: a row that became
    /// HEAD's file before it reads HEAD's.
    async fn head_files(store: &SqliteFactStore, files: &[(&str, Option<&str>, i64)]) {
        let files: Vec<(String, Option<String>, i64)> = files
            .iter()
            .map(|(p, o, a)| ((*p).to_string(), o.map(str::to_string), *a))
            .collect();
        store
            .db
            .call(move |conn| {
                for (path, oid, after) in &files {
                    conn.execute(
                        "INSERT INTO head_file_log (stream_id, path, oid, after_snapshot, recorded_at)
                         VALUES (1, ?1, ?2, ?3, '2026-06-30T00:00:00Z')",
                        params![path, oid, after],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// A worktree's full capture scans its whole tree: HEAD's files it never
    /// changed too. Their facts count, and a HEAD file with none is scanned
    /// clean; a file HEAD dropped before the capture is scanned as gone, like
    /// a tombstone, so its old facts go.
    #[tokio::test]
    async fn a_worktrees_full_capture_restates_heads_files() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        head_files(
            &store,
            &[
                ("h.rs", Some("o1"), 0),
                ("clean.rs", Some("o2"), 0),
                ("gone.rs", Some("o3"), 0),
            ],
        )
        .await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("clean.rs", 5.0), ("gone.rs", 4.0)],
        )
        .await;
        head_files(&store, &[("gone.rs", None, 1)]).await;
        snapshot_with(&store, 2, &[("b.rs", "oxplow")]).await;
        let cid = full_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 1.0), ("h.rs", 2.0)],
        )
        .await;
        let mut got: Vec<(String, f64)> = store
            .latest_tree_facts(m, Some(1))
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.path.unwrap_or_default(), f.value))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            vec![("a.rs".to_string(), 1.0), ("h.rs".to_string(), 2.0)]
        );
        dataset_agrees(&store, m).await;
        let mut paths: Vec<String> = store
            .scanned_paths_for_captures(vec![cid])
            .await
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["a.rs", "b.rs", "clean.rs", "gone.rs", "h.rs"]);
    }

    /// A HEAD move (a pull, a merge) changes a worktree's files without rows
    /// of its own: the first snapshot after it restates them in its delta,
    /// so a changed file's new facts count and a dropped one's go; a file the
    /// worktree has its own row for keeps its facts.
    #[tokio::test]
    async fn a_delta_capture_restates_what_head_changed() {
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;
        head_files(
            &store,
            &[
                ("h.rs", Some("o1"), 0),
                ("gone.rs", Some("o2"), 0),
                ("mine.rs", Some("o3"), 0),
            ],
        )
        .await;
        snapshot_with(&store, 1, &[("mine.rs", "oxplow")]).await;
        full_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("h.rs", 1.0), ("gone.rs", 2.0), ("mine.rs", 3.0)],
        )
        .await;
        // The pull: h.rs changes, gone.rs goes, mine.rs changes under the
        // worktree's own row.
        head_files(
            &store,
            &[
                ("h.rs", Some("o1b"), 1),
                ("gone.rs", None, 1),
                ("mine.rs", Some("o3b"), 1),
            ],
        )
        .await;
        snapshot_with(&store, 2, &[]).await;
        let cid = gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("h.rs", 5.0)],
        )
        .await;
        let mut got: Vec<(String, f64)> = store
            .latest_tree_facts(m, Some(1))
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.path.unwrap_or_default(), f.value))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            vec![("h.rs".to_string(), 5.0), ("mine.rs".to_string(), 3.0)]
        );
        dataset_agrees(&store, m).await;
        let mut paths: Vec<String> = store
            .scanned_paths_for_captures(vec![cid])
            .await
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["gone.rs", "h.rs"]);
    }

    #[tokio::test]
    async fn scanned_paths_for_full_capture_cover_the_reconstructed_tree() {
        // The series fold's eviction set: a full capture scans the whole
        // reconstructed tree (incl. tombstones — a deletion is a scan result).
        let store = fixture().await;
        let m = measure(&store, "acme.hits").await;
        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        snapshot_with(&store, 2, &[("b.rs", "deleted")]).await;
        let cid = full_capture(&store, "g", 2, "2026-06-30T11:00:00.000000Z", m, &[]).await;

        let mut paths: Vec<String> = store
            .scanned_paths_for_captures(vec![cid])
            .await
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["a.rs".to_string(), "b.rs".to_string()]);
    }

    /// A producer's captures are read for one stream, or every stream's
    /// with none named.
    #[tokio::test]
    async fn captures_for_producers_reads_one_streams_captures_when_named() {
        let store = fixture().await;
        let db = store.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                     VALUES (2, 'worktree', 'w', 'w', 'refs/heads/w', 'main', '/w', ?1, ?1)",
                    ["2026-06-30T00:00:00Z"],
                )?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
        let mut ids = Vec::new();
        for stream in [1, 2] {
            let c = NewMetricCapture::done(stream, "g", "oxplow:oxplow/metric?metric=g");
            ids.push(store.record_facts(c, Vec::new()).await.unwrap());
        }
        let read = |stream| {
            let store = store.clone();
            async move {
                store
                    .captures_for_producers(vec!["g".into()], stream)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|c| c.id)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(read(Some(2)).await, vec![ids[1]]);
        assert_eq!(read(None).await, ids);
    }

    /// The newest done capture of the producers, per stream, by
    /// `(captured_at, id)`: what a cube read checks against each stream's
    /// watermark without reading every capture.
    #[tokio::test]
    async fn newest_captures_are_read_by_time_then_id() {
        let store = fixture().await;
        let record = |producer: &str, when: &str, status: &str| {
            let mut c = NewMetricCapture::done(1, producer, "oxplow:oxplow/metric?metric=g");
            c.captured_at = Some(at(when));
            c.status = status.into();
            store.record_facts(c, Vec::new())
        };
        record("g", "2026-06-30T08:00:00.000000Z", "done")
            .await
            .unwrap();
        let tied_first = record("h", "2026-06-30T09:00:00.000000Z", "done")
            .await
            .unwrap();
        let newest = record("g", "2026-06-30T09:00:00.000000Z", "done")
            .await
            .unwrap();
        assert!(newest > tied_first);
        record("g", "2026-06-30T10:00:00.000000Z", "failed")
            .await
            .unwrap();
        record("other", "2026-06-30T11:00:00.000000Z", "done")
            .await
            .unwrap();

        let ids = |caps: Vec<MetricCapture>| caps.into_iter().map(|c| c.id).collect::<Vec<_>>();
        let read = store
            .newest_captures(vec!["g".into(), "h".into()], None, NewestPer::Stream)
            .await
            .unwrap();
        assert_eq!(ids(read), vec![newest]);
        assert!(store
            .newest_captures(vec!["g".into()], Some(2), NewestPer::Stream)
            .await
            .unwrap()
            .is_empty());
        // Per producer: each producer's own newest, ordered by stream then
        // producer.
        let read = store
            .newest_captures(
                vec!["g".into(), "h".into()],
                Some(1),
                NewestPer::StreamAndProducer,
            )
            .await
            .unwrap();
        assert_eq!(ids(read), vec![newest, tied_first]);
    }

    /// A capture read can be bounded by time, both ends inclusive.
    #[tokio::test]
    async fn captures_for_producers_between_keeps_the_captures_in_its_bounds() {
        let store = fixture().await;
        let mut ids = Vec::new();
        for when in [
            "2026-06-30T08:00:00.000000Z",
            "2026-06-30T09:00:00.000000Z",
            "2026-06-30T10:00:00.000000Z",
        ] {
            let mut c = NewMetricCapture::done(1, "g", "builtin");
            c.captured_at = Some(at(when));
            ids.push(store.record_facts(c, Vec::new()).await.unwrap());
        }
        let read = |from: Option<&str>, to: Option<&str>| {
            let store = store.clone();
            let (from, to) = (from.map(at), to.map(at));
            async move {
                store
                    .captures_for_producers_between(vec!["g".into()], None, from, to)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|c| c.id)
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            read(Some("2026-06-30T09:00:00.000000Z"), None).await,
            vec![ids[1], ids[2]]
        );
        assert_eq!(
            read(None, Some("2026-06-30T09:00:00.000000Z")).await,
            vec![ids[0], ids[1]]
        );
        assert_eq!(read(None, None).await, ids);
    }

    /// A measure's un-cubed captures are the done captures of its producers
    /// past their stream's watermark, oldest first; a stream with no
    /// watermark has all of its captures un-cubed.
    #[tokio::test]
    async fn uncubed_captures_are_the_ones_past_each_streams_watermark() {
        let store = fixture().await;
        let m = measure(&store, "acme.hits").await;
        let db = store.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
                     VALUES (2, 'worktree', 'w', 'w', 'refs/heads/w', 'main', '/w', ?1, ?1)",
                    ["2026-06-30T00:00:00Z"],
                )?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
        let record = |stream: i64, producer: &str, when: &str, status: &str| {
            let mut c = NewMetricCapture::done(stream, producer, "builtin");
            c.captured_at = Some(at(when));
            c.status = status.into();
            store.record_facts(c, vec![NewFact::new(m, 1.0)])
        };
        let cubed = record(1, "g", "2026-06-30T08:00:00.000000Z", "done")
            .await
            .unwrap();
        let tied = record(1, "g", "2026-06-30T08:00:00.000000Z", "done")
            .await
            .unwrap();
        let later = record(1, "g", "2026-06-30T09:00:00.000000Z", "done")
            .await
            .unwrap();
        record(1, "g", "2026-06-30T10:00:00.000000Z", "failed")
            .await
            .unwrap();
        record(1, "other", "2026-06-30T10:00:00.000000Z", "done")
            .await
            .unwrap();
        let elsewhere = record(2, "g", "2026-06-30T07:00:00.000000Z", "done")
            .await
            .unwrap();
        store
            .write_cube_rows(
                m,
                1,
                None,
                cubed,
                at("2026-06-30T08:00:00.000000Z"),
                Vec::new(),
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();

        let read: Vec<i64> = store
            .uncubed_captures(m, vec!["g".into()])
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(read, vec![elsewhere, tied, later]);
    }

    /// A window's baseline is the latest done capture placed at or before
    /// its start, its current the latest at or before its end: a capture
    /// that names a snapshot is placed by it when the window's edge names
    /// one too, any other by its time; a finished window's current may
    /// also be one its own turns made. Only the window's stream counts.
    #[tokio::test]
    async fn a_windows_baseline_and_current_captures_are_read_by_their_placement() {
        let store = fixture().await;
        for snap in 1..=3 {
            snapshot_with(&store, snap, &[("a.rs", "oxplow")]).await;
        }
        let record = |snapshot: Option<i64>, when: &str, turn: Option<i64>, status: &str| {
            let mut c = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
            c.snapshot_id = snapshot;
            c.captured_at = Some(at(when));
            c.turn_id = turn;
            c.status = status.into();
            store.record_facts(c, Vec::new())
        };
        let by_snapshot = record(Some(1), "2026-06-30T08:00:00.000000Z", None, "done")
            .await
            .unwrap();
        // After the start by time, though it names no snapshot.
        record(None, "2026-06-30T09:00:00.000000Z", None, "done")
            .await
            .unwrap();
        // Past the start snapshot, though its time is early.
        record(Some(3), "2026-06-30T08:10:00.000000Z", None, "done")
            .await
            .unwrap();
        // After the end by time, but made by the window's own turn.
        let own = record(None, "2026-06-30T10:00:00.000000Z", Some(1), "done")
            .await
            .unwrap();
        let later = record(None, "2026-06-30T11:00:00.000000Z", None, "done")
            .await
            .unwrap();
        record(None, "2026-06-30T12:00:00.000000Z", None, "failed")
            .await
            .unwrap();

        let bounds = |ended: Option<&str>, stream: i64| CaptureWindow {
            stream: Some(stream),
            started_at: at("2026-06-30T08:30:00.000000Z"),
            start_snapshot_id: Some(2),
            ended_at: ended.map(at),
            end_snapshot_id: None,
            members: Members::Turns(vec![1]),
        };
        let finished = store
            .window_captures(
                vec!["g".into()],
                bounds(Some("2026-06-30T09:15:00.000000Z"), 1),
            )
            .await
            .unwrap();
        let ids = |pair: (Option<CaptureAt>, Option<CaptureAt>)| {
            (pair.0.map(|c| c.0), pair.1.map(|c| c.0))
        };
        assert_eq!(ids(finished), (Some(by_snapshot), Some(own)));
        assert_eq!(
            finished.1.map(|c| c.1),
            Some(at("2026-06-30T10:00:00.000000Z")),
            "each capture comes with its time"
        );
        let running = store
            .window_captures(vec!["g".into()], bounds(None, 1))
            .await
            .unwrap();
        assert_eq!(
            ids(running),
            (Some(by_snapshot), Some(later)),
            "a failed capture never counts"
        );
        let elsewhere = store
            .window_captures(vec!["g".into()], bounds(None, 2))
            .await
            .unwrap();
        assert_eq!(ids(elsewhere), (None, None));
    }

    #[tokio::test]
    async fn prune_drops_tree_captures_dominated_by_the_latest_full() {
        // every turn-less tree capture strictly OLDER than the latest
        // done `full` capture of its (stream, producer) is dead weight — the
        // baseline restates every path it scanned, newer. Their facts were 69%
        // of a 778k-row fact table. Pruning must keep: the latest full, deltas
        // NEWER than it, turn-stamped captures (attribution history), other
        // producers without a full capture, and any capture carrying facts of
        // a non-per-path measure. The fold value must not move.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        snapshot_with(&store, 3, &[("b.rs", "oxplow")]).await;

        // Old delta + old full (both dominated), then the latest full, then a
        // newer delta refreshing a.rs.
        let old_delta = gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T08:00:00.000000Z",
            m,
            &[("a.rs", 9.0), ("b.rs", 9.0)],
        )
        .await;
        let old_full = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            m,
            &[("a.rs", 8.0), ("b.rs", 8.0)],
        )
        .await;
        let latest_full = full_capture(
            &store,
            "g",
            2,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;
        let new_delta = gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 10.0)],
        )
        .await;
        // An old turn-stamped capture — attribution history, never pruned.
        let mut stamped = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        stamped.snapshot_id = Some(1);
        stamped.captured_at = Some(at("2026-06-30T08:30:00.000000Z"));
        stamped.turn_id = Some(1);
        let stamped_id = store.record_facts(stamped, Vec::new()).await.unwrap();
        // A producer with no full capture — untouched.
        let other = gauge_capture(
            &store,
            "h",
            3,
            "2026-06-30T08:00:00.000000Z",
            m,
            &[("b.rs", 4.0)],
        )
        .await;

        let before = total(&store.latest_tree_facts(m, Some(1)).await.unwrap());
        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(pruned, 2, "old delta + old full dropped");

        let after = total(&store.latest_tree_facts(m, Some(1)).await.unwrap());
        assert_eq!(before, after, "the fold must not move");

        let alive: Vec<i64> = store
            .captures_for_producers(vec!["g".into(), "h".into()], None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(!alive.contains(&old_delta), "dominated delta pruned");
        assert!(!alive.contains(&old_full), "dominated full pruned");
        assert!(alive.contains(&latest_full));
        assert!(alive.contains(&new_delta));
        assert!(alive.contains(&stamped_id), "turn-stamped kept");
        assert!(alive.contains(&other), "producer without a baseline kept");
    }

    #[tokio::test]
    async fn a_prune_that_drops_captures_invalidates_that_streams_cube() {
        // . The prune deletes captures and their facts cascade.
        // `metric_live_fact` cascades with them (FK on `fact_id`), so the live
        // state self-heals — but `metric_cube` rows are FROZEN at build time and
        // do NOT. Leave the watermark standing and the read treats those stale
        // rows as authoritative: a wrong NUMBER, this subsystem's worst failure
        // mode.
        //
        // Usually the frozen rows happen to agree (a `full` sweep restates every
        // path it scanned, so a pruned capture's facts were already evicted at
        // every surviving point). But not always — a path live from before the
        // sweep that the sweep didn't restate (a changed gauge glob: neither
        // scanned nor tombstoned) is still live, and pruning deletes it. So
        // INVALIDATE rather than reason about which prunes are safe. The cube is
        // disposable; throwing it away costs only the next rebuild.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        let old_full = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            m,
            &[("a.rs", 8.0)],
        )
        .await;
        let latest_full = full_capture(
            &store,
            "g",
            2,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0)],
        )
        .await;

        // Stand in for a built cube over that history.
        let row = |v: f64| NewCubeRow {
            producer: "g".into(),
            dims_key: "{}".into(),
            fact_count: 1,
            value_sum: v,
            value_min: Some(v),
            value_max: Some(v),
            numerator: 0.0,
            denominator: 0.0,
        };
        for (cap, at_s, v) in [
            (old_full, "2026-06-30T09:00:00.000000Z", 8.0),
            (latest_full, "2026-06-30T10:00:00.000000Z", 3.0),
        ] {
            store
                .write_cube_rows(
                    m,
                    1,
                    None,
                    cap,
                    at(at_s),
                    vec![row(v)],
                    store.cube_epoch().await.unwrap(),
                )
                .await
                .unwrap();
        }
        assert!(store.cube_watermark(m, 1).await.unwrap().is_some());

        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(pruned, 1, "the dominated full is dropped");
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_none(),
            "a prune that dropped captures must invalidate the cube — an un-advanced \
             watermark reads as `not cubed yet` and sends the read back to the facts, \
             which are always right"
        );
        let rows = store.cube_rows_for_measure(m, Some(1)).await.unwrap();
        assert!(
            rows.is_empty(),
            "stale cube rows must not survive the prune"
        );
    }

    #[tokio::test]
    async fn an_empty_whole_tree_restate_is_not_a_baseline_that_prunes() {
        // P7 review: a whole-tree collector on a complete-scope
        // measure (`oxplow.duplicate_lines`) restates the tree on every ref
        // move, and a clean tree's restate is an EMPTY full capture. Empty
        // captures carry no fact at all, so the "carries a non-per-path fact"
        // guard can't tell them from a per-path baseline — and the previous
        // empty restate was pruned on every commit, wiping the stream's cube
        // each time. The prune is about per-path baselines: a producer with
        // no per-path fact anywhere is not one.
        let store = fixture().await;
        let complete = store
            .upsert_measure(NewMeasure::new("acme.dups", "acme.dups"))
            .await
            .unwrap();
        let per_path = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let first = full_capture(
            &store,
            "dup",
            1,
            "2026-06-30T09:00:00.000000Z",
            complete,
            &[],
        )
        .await;
        let second = full_capture(
            &store,
            "dup",
            1,
            "2026-06-30T10:00:00.000000Z",
            complete,
            &[],
        )
        .await;
        // A real per-path baseline beside it, so the cube has something built.
        let hits = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:30:00.000000Z",
            per_path,
            &[("a.rs", 8.0)],
        )
        .await;
        store
            .write_cube_rows(
                per_path,
                1,
                None,
                hits,
                at("2026-06-30T09:30:00.000000Z"),
                vec![NewCubeRow {
                    producer: "g".into(),
                    dims_key: "{}".into(),
                    fact_count: 1,
                    value_sum: 8.0,
                    value_min: Some(8.0),
                    value_max: Some(8.0),
                    numerator: 0.0,
                    denominator: 0.0,
                }],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();

        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(
            pruned, 0,
            "an empty restate of a complete measure dominates nothing"
        );
        let alive: Vec<i64> = store
            .captures_for_producers(vec!["dup".into()], None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(alive, vec![first, second], "the metric's history stands");
        assert!(
            store.cube_watermark(per_path, 1).await.unwrap().is_some(),
            "the stream's cube survives a clean tree's restate"
        );
    }

    /// a per-subject partition's seed is the latest visible capture
    /// per (producer, subject) — every fact of that capture under that key —
    /// computed in SQL over the visible captures, never by loading history.
    #[tokio::test]
    async fn the_per_subject_seed_is_the_latest_visible_capture_per_subject() {
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.test_case", "acme.test_case")
            })
            .await
            .unwrap();
        let subject = |s: &str, v: f64| NewFact {
            subject: Some(oxplow_domain::uri::build::test_uri("t", s)),
            ..NewFact::new(m, v)
        };
        let at = |t: &str| at(t);
        let capture = |producer: &str, when: &str| NewMetricCapture {
            captured_at: Some(at(when)),
            ..NewMetricCapture::done(1, producer, "t")
        };
        // c1: A, B, a scalar (no subject, no path) and a path-only fact.
        let c1 = store
            .record_facts(
                capture("tests", "2026-06-30T08:00:00.000000Z"),
                vec![
                    subject("A", 1.0),
                    subject("B", 1.5),
                    NewFact::new(m, 7.0),
                    NewFact {
                        path: Some("src/p.rs".into()),
                        ..NewFact::new(m, 3.0)
                    },
                ],
            )
            .await
            .unwrap();
        // c2 restates A (twice: two facts under one key both stay).
        let c2 = store
            .record_facts(
                capture("tests", "2026-06-30T09:00:00.000000Z"),
                vec![subject("A", 2.0), subject("A", 2.5)],
            )
            .await
            .unwrap();
        // Another producer's A is its own key.
        let c3 = store
            .record_facts(
                capture("other", "2026-06-30T09:30:00.000000Z"),
                vec![subject("A", 9.0)],
            )
            .await
            .unwrap();
        // c4 is not visible to the seeded branch: ignored.
        let c4 = store
            .record_facts(
                capture("tests", "2026-06-30T10:00:00.000000Z"),
                vec![subject("A", 100.0)],
            )
            .await
            .unwrap();
        let facts_of = |id: i64| {
            let store = &store;
            async move {
                let mut v: Vec<(f64, i64)> = store
                    .facts_for_captures(m, vec![id])
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|f| (f.value, f.id))
                    .collect();
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                v
            }
        };
        let (f1, f2, f3) = (facts_of(c1).await, facts_of(c2).await, facts_of(c3).await);
        let id_of =
            |rows: &[(f64, i64)], value: f64| rows.iter().find(|(v, _)| *v == value).unwrap().1;

        let mut seed = store
            .live_seed_per_subject(m, vec![c1, c2, c3], "\u{0}repo-scalar")
            .await
            .unwrap();
        seed.sort();
        let mut want = vec![
            (
                "other".to_string(),
                oxplow_domain::uri::build::test_uri("t", "A"),
                id_of(&f3, 9.0),
            ),
            (
                "tests".to_string(),
                oxplow_domain::uri::build::test_uri("t", "A"),
                id_of(&f2, 2.0),
            ),
            (
                "tests".to_string(),
                oxplow_domain::uri::build::test_uri("t", "A"),
                id_of(&f2, 2.5),
            ),
            (
                "tests".to_string(),
                oxplow_domain::uri::build::test_uri("t", "B"),
                id_of(&f1, 1.5),
            ),
            ("tests".to_string(), "src/p.rs".to_string(), id_of(&f1, 3.0)),
            (
                "tests".to_string(),
                "\u{0}repo-scalar".to_string(),
                id_of(&f1, 7.0),
            ),
        ];
        want.sort();
        assert_eq!(seed, want);
        let _ = c4;
    }

    /// a test run records per-case facts only where they say
    /// something new — every failure, and a pass or skip only when the test
    /// is new on the branch, changed status, or moved its duration past the
    /// threshold — and keeps a per-test summary row up to date in the same
    /// transaction.
    #[tokio::test]
    async fn a_test_run_records_what_changed_and_keeps_the_per_test_summary() {
        let store = fixture().await;
        let cases = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.test_case", "acme.test_case")
            })
            .await
            .unwrap();
        let durations = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.test_duration", "acme.test_duration")
            })
            .await
            .unwrap();
        let result = |t: &str, status: &str, ms: f64| TestCaseResult {
            subject: oxplow_domain::uri::build::test_uri("t", t),
            status: status.into(),
            time_ms: Some(ms),
            dims_json: Some(format!(r#"{{"oxplow.status":"{status}"}}"#)),
        };
        let run = |branch: &str, when: &str| NewMetricCapture {
            captured_at: Some(at(when)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "t")
        };
        let recorded = |id: i64| {
            let store = &store;
            async move {
                let mut status: Vec<String> = store
                    .facts_for_captures(cases, vec![id])
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|f| f.subject.unwrap())
                    .collect();
                status.sort();
                let mut timed: Vec<String> = store
                    .facts_for_captures(durations, vec![id])
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|f| f.subject.unwrap())
                    .collect();
                timed.sort();
                (status, timed)
            }
        };
        let sets = |a: &[&str]| {
            a.iter()
                .map(|t| oxplow_domain::uri::build::test_uri("t", t))
                .collect::<Vec<_>>()
        };

        // First run on main: everything is new.
        let r1 = store
            .record_test_run(
                run("main", "2026-06-01T08:00:00.000000Z"),
                vec![
                    result("a", "passed", 100.0),
                    result("b", "failed", 10.0),
                    result("c", "skipped", 0.0),
                    result("tiny", "passed", 5.0),
                ],
                cases,
                Some(durations),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            recorded(r1).await,
            (
                sets(&["a", "b", "c", "tiny"]),
                sets(&["a", "b", "c", "tiny"])
            )
        );

        // The same results again, a little slower: only the failure.
        let r2 = store
            .record_test_run(
                run("main", "2026-06-01T09:00:00.000000Z"),
                vec![
                    result("a", "passed", 140.0),
                    result("b", "failed", 10.0),
                    result("c", "skipped", 0.0),
                    result("tiny", "passed", 12.0),
                ],
                cases,
                Some(durations),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            recorded(r2).await,
            (sets(&["b"]), sets(&[])),
            "40% slower and a 7 ms move are both inside the tolerance"
        );

        // a drifts past 50% of its LAST RECORDED duration; b goes green.
        let r3 = store
            .record_test_run(
                run("main", "2026-06-01T10:00:00.000000Z"),
                vec![
                    result("a", "passed", 160.0),
                    result("b", "passed", 10.0),
                    result("c", "skipped", 0.0),
                    result("tiny", "passed", 5.0),
                ],
                cases,
                Some(durations),
                None,
            )
            .await
            .unwrap();
        assert_eq!(recorded(r3).await, (sets(&["b"]), sets(&["a"])));

        // Another branch starts from nothing of its own.
        let r4 = store
            .record_test_run(
                run("feat", "2026-06-01T11:00:00.000000Z"),
                vec![result("a", "passed", 100.0)],
                cases,
                Some(durations),
                None,
            )
            .await
            .unwrap();
        assert_eq!(recorded(r4).await, (sets(&["a"]), sets(&["a"])));

        let stats = store
            .test_case_stats(1, Some("main".into()), "tests")
            .await
            .unwrap();
        let b = stats
            .iter()
            .find(|s| s.subject == oxplow_domain::uri::build::test_uri("t", "b"))
            .unwrap();
        assert_eq!(
            (b.runs, b.failures, b.flips, b.last_status.as_str()),
            (3, 2, 1, "passed")
        );
        assert_eq!(
            b.last_failed_at.as_deref(),
            Some("2026-06-01T09:00:00.000000Z")
        );
        assert_eq!(
            b.last_passed_at.as_deref(),
            Some("2026-06-01T10:00:00.000000Z")
        );
        let a = stats
            .iter()
            .find(|s| s.subject == oxplow_domain::uri::build::test_uri("t", "a"))
            .unwrap();
        assert_eq!(
            (a.last_ms, a.max_ms, a.recorded_ms),
            (Some(160.0), Some(160.0), Some(160.0))
        );
        assert_eq!(a.mean_ms, Some((100.0 + 140.0 + 160.0) / 3.0));
        assert_eq!(a.last_run_id, Some(r3));
        assert_eq!(stats.len(), 4);
    }

    /// A run replayed under the same idempotency key records nothing and
    /// counts nothing twice.
    #[tokio::test]
    async fn a_replayed_test_run_changes_nothing() {
        let store = fixture().await;
        let cases = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.test_case", "acme.test_case")
            })
            .await
            .unwrap();
        let run = || NewMetricCapture {
            idempotency_key: Some("test-run:evt1".into()),
            branch: Some("main".into()),
            ..NewMetricCapture::done(1, "tests", "t")
        };
        let case = || TestCaseResult {
            subject: oxplow_domain::uri::build::test_uri("t", "a"),
            status: "failed".into(),
            time_ms: None,
            dims_json: None,
        };
        let first = store
            .record_test_run(run(), vec![case()], cases, None, None)
            .await
            .unwrap();
        let again = store
            .record_test_run(run(), vec![case()], cases, None, None)
            .await
            .unwrap();
        assert_eq!(first, again);
        let stats = store
            .test_case_stats(1, Some("main".into()), "tests")
            .await
            .unwrap();
        assert_eq!((stats[0].runs, stats[0].failures), (1, 1));
    }

    /// The prune runs on every boot and mostly finds nothing: working that
    /// out is a read, and an interactive writer holding the lock does not
    /// stop it. (It used to read inside the write transaction: 1.5 s of the
    /// lock on a large database, with every other writer queued.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_prune_that_finds_nothing_does_not_wait_for_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("state.sqlite")).unwrap();
        let store = SqliteFactStore::new(db.clone());
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let (held_tx, mut held_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let hold = std::sync::Mutex::new(hold);
        let holder = {
            let db = db.clone();
            tokio::spawn(crate::interactive(async move {
                db.transaction(move |_tx| {
                    let _ = held_tx.send(());
                    let _ = hold.lock().unwrap().recv();
                    Ok(())
                })
                .await
            }))
        };
        held_rx.recv().await.unwrap();
        let pruned = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            store.prune_dominated_tree_captures(1),
        )
        .await;
        release.send(()).unwrap();
        holder.await.unwrap().unwrap();
        assert_eq!(pruned.expect("it must not wait for the lock").unwrap(), 0);
    }

    /// The prune finds a stream's captures of one producer by an index on
    /// both: with the stream alone, each of a stream's ~45 producers
    /// scanned all of its ~100k captures (1.5 s).
    #[test]
    fn captures_are_indexed_by_stream_and_producer() {
        let db = Database::in_memory();
        let plan: Vec<String> = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "EXPLAIN QUERY PLAN SELECT id FROM metric_capture
                      WHERE stream_id = 1 AND producer = 'p'",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(3))?;
                rows.collect()
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|l| l.contains("idx_metric_capture_stream_producer")),
            "{plan:?}"
        );
    }

    #[tokio::test]
    async fn a_prune_that_drops_nothing_leaves_the_cube_alone() {
        // The other half, and NOT hypothetical: `rebuild_baseline` prunes on
        // EVERY boot (the "nothing to baseline" path). Invalidating unconditionally
        // would wipe a healthy cube each start and force a full re-fold — turning
        // the fix back off at boot, for nothing. Only a prune that actually
        // deleted something may invalidate.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let only_full = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            m,
            &[("a.rs", 8.0)],
        )
        .await;
        store
            .write_cube_rows(
                m,
                1,
                None,
                only_full,
                at("2026-06-30T09:00:00.000000Z"),
                vec![NewCubeRow {
                    producer: "g".into(),
                    dims_key: "{}".into(),
                    fact_count: 1,
                    value_sum: 8.0,
                    value_min: Some(8.0),
                    value_max: Some(8.0),
                    numerator: 0.0,
                    denominator: 0.0,
                }],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();

        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(pruned, 0, "nothing is dominated");
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_some(),
            "a no-op prune must leave the cube built — else every boot pays a re-fold"
        );
        assert_eq!(
            store.cube_rows_for_measure(m, Some(1)).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn prune_keeps_captures_carrying_non_per_path_facts() {
        // A capture with any fact on a complete/per-subject measure holds real
        // history (their folds read past captures) — never prune it, even when
        // a same-producer full capture is newer.
        let store = fixture().await;
        let per_path = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        let complete = measure(&store, "acme.level").await; // default: complete
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;

        let mut mixed = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        mixed.snapshot_id = Some(1);
        mixed.captured_at = Some(at("2026-06-30T08:00:00.000000Z"));
        let mixed_id = store
            .record_facts(
                mixed,
                vec![NewFact {
                    path: Some("a.rs".into()),
                    ..NewFact::new(complete, 5.0)
                }],
            )
            .await
            .unwrap();
        full_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            per_path,
            &[("a.rs", 1.0)],
        )
        .await;

        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(pruned, 0, "mixed-measure capture must survive");
        let alive: Vec<i64> = store
            .captures_for_producers(vec!["g".into()], None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(alive.contains(&mixed_id));
    }

    #[tokio::test]
    async fn per_path_fold_partitions_by_producer_so_gauges_dont_supersede_each_other() {
        // The 10 idiom gauges all emit on `oxplow.ast_hit`, sliced by `rule`. If the
        // fold didn't partition by producer, gauge `g2`'s capture on the same
        // snapshot would supersede gauge `g1`'s facts for the same path.
        let store = fixture().await;
        let m = tree_measure(&store, "oxplow.ast_hit").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g1",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0)],
        )
        .await;
        gauge_capture(
            &store,
            "g2",
            1,
            "2026-06-30T10:00:01.000000Z",
            m,
            &[("a.rs", 4.0)],
        )
        .await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 7.0, "both gauges' facts survive");
        assert_eq!(facts.len(), 2);
    }

    #[tokio::test]
    async fn aged_pruning_keeps_everything_a_current_value_stands_on() {
        // . `metricRetentionDays` is OPT-IN (default 0 = this never
        // runs); when enabled it may delete only history no current value
        // stands on: turn-stamped captures are attribution (kept), each
        // producer's newest capture anchors the headline/zero-fill (kept),
        // and any capture owning a latest-per-partition fact is LIVE in the
        // fold (kept) — deleting it would move today's number, which
        // retention must never do. Old, superseded, unstamped history is what
        // goes; its points vanish from the series (that IS retention), and
        // the affected stream's cube is invalidated + the epoch fenced.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.case", "acme.case")
            })
            .await
            .unwrap();
        let cap = |ts: &str| NewMetricCapture {
            captured_at: Some(at(ts)),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        let subject = |s: &str, v: f64| NewFact {
            subject: Some(oxplow_domain::uri::build::test_uri("t", s)),
            ..NewFact::new(m, v)
        };
        // c1 OLD: A=1, later superseded → the one deletable capture.
        let c1 = store
            .record_facts(cap("2026-06-01T10:00:00.000000Z"), vec![subject("A", 1.0)])
            .await
            .unwrap();
        // c2 OLD: B=2, never re-run → LIVE (latest B) → kept.
        let c2 = store
            .record_facts(cap("2026-06-01T11:00:00.000000Z"), vec![subject("B", 2.0)])
            .await
            .unwrap();
        // c3 OLD: A=3 supersedes c1 → LIVE (latest A) → kept.
        let c3 = store
            .record_facts(cap("2026-06-01T12:00:00.000000Z"), vec![subject("A", 3.0)])
            .await
            .unwrap();
        // c4 OLD, superseded, but TURN-STAMPED → attribution → kept.
        let c4 = store
            .record_facts(
                NewMetricCapture {
                    turn_id: Some(1),
                    ..cap("2026-06-01T09:00:00.000000Z")
                },
                vec![subject("A", 0.5)],
            )
            .await
            .unwrap();
        // c5 NEW (inside the window, its own subject so c3 stays A's latest)
        // → kept; also the producer's newest capture.
        let c5 = store
            .record_facts(cap("2026-06-30T10:00:00.000000Z"), vec![subject("C", 4.0)])
            .await
            .unwrap();
        // A stand-in cube build so invalidation is observable.
        store
            .write_cube_rows(
                m,
                1,
                None,
                c5,
                at("2026-06-30T10:00:00.000000Z"),
                vec![NewCubeRow {
                    producer: "tests".into(),
                    dims_key: "{}".into(),
                    fact_count: 1,
                    value_sum: 4.0,
                    value_min: Some(4.0),
                    value_max: Some(4.0),
                    numerator: 0.0,
                    denominator: 0.0,
                }],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();
        let epoch_before = store.cube_epoch().await.unwrap();

        let pruned = store
            .prune_aged_captures(at("2026-06-15T00:00:00.000000Z"))
            .await
            .unwrap();
        assert_eq!(pruned, 1, "exactly c1 — old, superseded, unstamped");

        let alive: Vec<i64> = store
            .captures_for_producers(vec!["tests".into()], None)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(!alive.contains(&c1), "superseded old history pruned");
        assert!(
            alive.contains(&c2),
            "a still-live subject keeps its capture"
        );
        assert!(alive.contains(&c3), "the superseding capture is live");
        assert!(alive.contains(&c4), "turn-stamped = attribution, kept");
        assert!(alive.contains(&c5), "inside the window, kept");
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_none(),
            "the prune changed replay inputs — the stream's cube must go"
        );
        assert!(
            store.cube_epoch().await.unwrap() > epoch_before,
            "and any in-flight build must be fenced"
        );

        // A second pass deletes nothing and must leave the (rebuilt) cube
        // alone — this runs daily once enabled.
        assert_eq!(
            store
                .prune_aged_captures(at("2026-06-15T00:00:00.000000Z"))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            store.cube_epoch().await.unwrap(),
            epoch_before + 1,
            "a no-op pass must not re-fence"
        );
    }

    #[tokio::test]
    async fn a_stale_epoch_batch_lands_nothing() {
        // . The batch's whole point is one transaction per chunk — and
        // the fence must hold at that granularity: an invalidation after the
        // builder planned the chunk means NONE of it may land — not the live
        // applies, not the rows, not the watermark.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.case", "acme.case")
            })
            .await
            .unwrap();
        let cap = store
            .record_facts(
                NewMetricCapture {
                    captured_at: Some(at("2026-06-30T10:00:00.000000Z")),
                    ..NewMetricCapture::done(1, "tests", "builtin")
                },
                vec![NewFact {
                    subject: Some(oxplow_domain::uri::build::test_uri("t", "T")),
                    ..NewFact::new(m, 1.0)
                }],
            )
            .await
            .unwrap();
        let step = |fact_id: i64| {
            (
                Some(BatchApply {
                    branch: None,
                    producer: "tests".into(),
                    restated: vec!["T".into()],
                    inserted: vec![("T".into(), fact_id)],
                }),
                BatchRows {
                    branch: None,
                    capture_id: cap,
                    captured_at: at("2026-06-30T10:00:00.000000Z"),
                    rows: vec![NewCubeRow {
                        producer: "tests".into(),
                        dims_key: "{}".into(),
                        fact_count: 1,
                        value_sum: 1.0,
                        value_min: Some(1.0),
                        value_max: Some(1.0),
                        numerator: 0.0,
                        denominator: 0.0,
                    }],
                },
            )
        };
        let fact_id: i64 = 1;
        let planned = store.cube_epoch().await.unwrap();
        // An invalidation lands after planning (a dim flip is one).
        store
            .upsert_dimension(NewDimension {
                promoted: true,
                ..NewDimension::categorical("acme.kind", "Kind")
            })
            .await
            .unwrap();
        assert!(
            !store
                .apply_build_batch(m, 1, vec![step(fact_id)], planned)
                .await
                .unwrap(),
            "the stale chunk must refuse"
        );
        assert!(store.cube_watermark(m, 1).await.unwrap().is_none());
        assert!(store.live_facts(m, 1, None).await.unwrap().is_empty());
        // The fresh epoch commits the same chunk.
        let fresh = store.cube_epoch().await.unwrap();
        assert!(store
            .apply_build_batch(m, 1, vec![step(fact_id)], fresh)
            .await
            .unwrap());
        assert!(store.cube_watermark(m, 1).await.unwrap().is_some());
        assert_eq!(store.live_facts(m, 1, None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_stale_build_write_is_fenced_after_an_invalidation() {
        //  review. The build runs outside the prune's transaction, so a
        // wipe can land MID pass: the builder's todo-list predates it, and its
        // next write would re-plant a watermark covering captures whose rows
        // the wipe deleted — "covered but rowless", served as explicit 0s.
        // Every invalidation bumps the epoch; a write carrying the stale epoch
        // must refuse and write NOTHING.
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            m,
            &[("a.rs", 8.0)],
        )
        .await;
        let latest = full_capture(
            &store,
            "g",
            2,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0)],
        )
        .await;
        let built = || NewCubeRow {
            producer: "g".into(),
            dims_key: "{}".into(),
            fact_count: 1,
            value_sum: 3.0,
            value_min: Some(3.0),
            value_max: Some(3.0),
            numerator: 0.0,
            denominator: 0.0,
        };
        // The builder plans its pass (reads the epoch)…
        let planned_epoch = store.cube_epoch().await.unwrap();
        // …then the prune drops a capture and wipes+fences.
        let pruned = store.prune_dominated_tree_captures(1).await.unwrap();
        assert_eq!(pruned, 1);
        // The stale write must refuse.
        let written = store
            .write_cube_rows(
                m,
                1,
                None,
                latest,
                at("2026-06-30T10:00:00.000000Z"),
                vec![built()],
                planned_epoch,
            )
            .await
            .unwrap();
        assert!(!written, "a write planned before the wipe must be fenced");
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_none(),
            "the fenced write planted nothing — no watermark over rowless captures"
        );
        // A fresh pass (current epoch) writes normally.
        let fresh = store.cube_epoch().await.unwrap();
        assert!(fresh > planned_epoch, "the wipe bumped the epoch");
        assert!(store
            .write_cube_rows(
                m,
                1,
                None,
                latest,
                at("2026-06-30T10:00:00.000000Z"),
                vec![built()],
                fresh,
            )
            .await
            .unwrap());
        assert!(store.cube_watermark(m, 1).await.unwrap().is_some());
    }

    /// the WAL parks at the high-water mark of the biggest write burst
    /// and never shrinks on its own, so the daily pass truncates it.
    #[tokio::test]
    async fn checkpoint_wal_truncates_the_write_ahead_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        let db = Database::open(&path).unwrap();
        // A capture FKs to `streams`, and this test needs a FILE-backed DB (an
        // in-memory one has no WAL), so seed the row `fixture()` would have.
        db.call(|conn| {
            conn.execute(
                "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source,
                                      worktree_path, created_at, updated_at)
                 VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'main', '/r', ?1, ?1)",
                ["2026-06-30T00:00:00Z"],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let store = SqliteFactStore::new(db);
        let m = store
            .upsert_measure(NewMeasure::new("acme.m", "M"))
            .await
            .unwrap();
        // Write enough to grow the WAL past its automatic-checkpoint threshold.
        for _ in 0..40 {
            store
                .record_facts(
                    NewMetricCapture::done(1, "p", "s"),
                    (0..200).map(|i| NewFact::new(m, i as f64)).collect(),
                )
                .await
                .unwrap();
        }
        let wal = path.with_extension("sqlite-wal");
        let before = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);

        store.checkpoint_wal().await.unwrap();

        let after = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert!(
            after < before || before == 0,
            "checkpoint must return the WAL's space: {before} -> {after}",
        );
        // And the data is still readable — a checkpoint moves frames into the
        // main DB, it never drops them.
        assert_eq!(store.facts_for_measure(m).await.unwrap().len(), 40 * 200);
    }

    /// A bulk read leaves `detail` out — a finding's message is the one
    /// large text a fact can carry, and the read paths that fold or filter
    /// never look at it — and `fact_details` fetches it for the few facts
    /// something does show.
    #[tokio::test]
    async fn bulk_reads_leave_detail_out_and_fact_details_fetches_it() {
        let store = fixture().await;
        let m = measure(&store, "acme.findings").await;
        let mut with = NewFact::new(m, 1.0);
        with.path = Some("src/a.rs".into());
        with.detail = Some("assertion failed at a.rs:3".into());
        let mut without = NewFact::new(m, 1.0);
        without.path = Some("src/b.rs".into());
        let cap = NewMetricCapture::done(1, "analysis", "s");
        store.record_facts(cap, vec![with, without]).await.unwrap();

        let rows = store.facts_for_measure(m).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.detail.is_none()), "{rows:?}");
        let in_stream = store.facts_for_measure_in_stream(m, 1).await.unwrap();
        assert!(in_stream.iter().all(|r| r.detail.is_none()));
        let captured = store
            .facts_for_captures(m, vec![rows[0].capture_id])
            .await
            .unwrap();
        assert!(captured.iter().all(|r| r.detail.is_none()));

        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let details = store.fact_details(ids).await.unwrap();
        assert_eq!(details.len(), 1, "only a fact with one has an entry");
        let with_id = rows
            .iter()
            .find(|r| r.path.as_deref() == Some("src/a.rs"))
            .unwrap()
            .id;
        assert_eq!(details[&with_id], "assertion failed at a.rs:3");
        assert!(store.fact_details(vec![]).await.unwrap().is_empty());
    }

    /// What a write then a slice read costs on a big measure: ignored; prints.
    /// `cargo nextest run -p oxplow-db --release --run-ignored only --no-capture slice_read_after_write_cost`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement"]
    async fn slice_read_after_write_cost() {
        let store = fixture().await;
        let m = measure(&store, "acme.findings").await;
        // 200,000 facts over 400 captures, ~300 distinct slices.
        for h in 0..400 {
            let mut cap = NewMetricCapture::done(1, if h % 2 == 0 { "alpha" } else { "beta" }, "s");
            cap.captured_at = Some(at(&format!(
                "2026-06-{:02}T10:{:02}:00.000000Z",
                1 + h % 28,
                h % 60
            )));
            let facts: Vec<NewFact> = (0..500)
                .map(|i| {
                    let mut f = NewFact::new(m, 1.0);
                    f.path = Some(format!("src/m{}/f{i}.rs", i % 40));
                    f.rule = Some(format!("rule{}", i % 150));
                    f.severity = Some(if i % 2 == 0 { "error" } else { "warning" }.into());
                    f
                })
                .collect();
            store.record_facts(cap, facts).await.unwrap();
        }
        store.distinct_slice_keys(m).await.unwrap();
        store.representative_facts_by_slice(m).await.unwrap();
        let mut times = Vec::new();
        for h in 0..15 {
            let cap = NewMetricCapture::done(1, "alpha", "s");
            let facts = vec![NewFact {
                rule: Some(format!("new{}", h % 3)),
                ..NewFact::new(m, 1.0)
            }];
            store.record_facts(cap, facts).await.unwrap();
            let t = std::time::Instant::now();
            store.distinct_slice_keys(m).await.unwrap();
            store.representative_facts_by_slice(m).await.unwrap();
            times.push(t.elapsed().as_micros());
        }
        times.sort();
        println!(
            "after a write: distinct_slice_keys + representative_facts_by_slice: median {} us of {times:?}",
            times[7]
        );
    }

    /// How long a bulk read of a measure's facts takes when the facts carry
    /// a message each (an analysis finding's `detail`): ignored; prints.
    /// `cargo nextest run -p oxplow-db --release --run-ignored only --no-capture fact_read_cost`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement"]
    async fn fact_read_cost() {
        let store = fixture().await;
        let m = measure(&store, "acme.findings").await;
        let message = "this value is used here but was moved on a previous line; consider cloning it or borrowing instead of moving it ".repeat(2);
        for h in 0..200 {
            let mut cap = NewMetricCapture::done(1, "analysis", "s");
            cap.captured_at = Some(at(&format!(
                "2026-06-{:02}T10:{:02}:00.000000Z",
                1 + h % 28,
                h % 60
            )));
            let facts: Vec<NewFact> = (0..500)
                .map(|i| {
                    let mut f = NewFact::new(m, 1.0);
                    f.path = Some(format!("src/m{}/f{i}.rs", i % 40));
                    f.line = Some(i);
                    f.rule = Some("clippy::needless_borrow".into());
                    f.detail = Some(format!("{message}{i}"));
                    f
                })
                .collect();
            store.record_facts(cap, facts).await.unwrap();
        }
        // Warm, then the median of 5 reads.
        store.facts_for_measure(m).await.unwrap();
        let mut times = Vec::new();
        let mut n = 0;
        let mut with_detail = 0;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let rows = store.facts_for_measure(m).await.unwrap();
            times.push(t.elapsed().as_millis());
            n = rows.len();
            with_detail = rows.iter().filter(|r| r.detail.is_some()).count();
        }
        times.sort();
        println!(
            "facts_for_measure: {n} facts ({with_detail} with a detail): median {} ms of {times:?}",
            times[2]
        );
    }

    /// compaction must bound `detail_json` growth WITHOUT touching a
    /// single metric value — that property is what lets it default to ON.
    #[tokio::test]
    async fn compacting_details_keeps_the_newest_per_producer_and_never_drops_a_fact() {
        let store = fixture().await;
        let m = measure(&store, "acme.m").await;
        let mut ids = Vec::new();
        // Two producers, 4 captures each, oldest → newest.
        for h in 0..4 {
            for p in ["tests", "coverage"] {
                let mut cap = NewMetricCapture::done(1, p, "s");
                cap.captured_at = Some(at(&format!("2026-06-{:02}T10:00:00.000000Z", 10 + h)));
                cap.detail_json = Some(format!(r#"{{"kind":"{p}-detail","h":{h}}}"#));
                ids.push((
                    p,
                    h,
                    store
                        .record_facts(cap, vec![NewFact::new(m, 1.0)])
                        .await
                        .unwrap(),
                ));
            }
        }
        let facts_before = store.facts_for_measure(m).await.unwrap().len();

        // Keep the newest 2 per producer: 2 of each producer's 4 are compacted.
        let n = store.compact_capture_details(None, Some(2)).await.unwrap();
        assert_eq!(n, 4, "2 stale captures for each of the 2 producers");

        for (p, h, id) in &ids {
            let cap = store.get_capture(*id).await.unwrap().unwrap();
            let kept = *h >= 2; // newest two hours per producer
            assert_eq!(
                cap.detail_json.is_some(),
                kept,
                "producer {p} hour {h}: detail retention",
            );
            // The capture itself always survives — this is compaction.
            assert_eq!(cap.producer, *p);
        }
        assert_eq!(
            store.facts_for_measure(m).await.unwrap().len(),
            facts_before,
            "compaction must never delete a fact — no metric value may change",
        );

        // Re-running is a no-op (nothing left to compact at this bound).
        assert_eq!(
            store.compact_capture_details(None, Some(2)).await.unwrap(),
            0
        );

        // The age bound reaches the rest.
        let n = store
            .compact_capture_details(Some(at("2026-06-14T00:00:00.000000Z")), None)
            .await
            .unwrap();
        assert_eq!(n, 4, "the remaining 4 are all older than the cutoff");
        assert_eq!(
            store.facts_for_measure(m).await.unwrap().len(),
            facts_before,
            "still no fact lost",
        );

        // Both bounds disabled = explicit no-op, not "compact everything".
        assert_eq!(store.compact_capture_details(None, None).await.unwrap(), 0);
    }

    /// A test run's detail compacts to what a request's outcome reads from
    /// it — its counts and its failed cases — not to nothing: a request
    /// recorded again after its older runs compacted counts them as before.
    /// Once compacted it is not compacted again.
    #[tokio::test]
    async fn compacting_a_test_runs_detail_keeps_its_counts_and_failed_cases() {
        let store = fixture().await;
        let mut cap = NewMetricCapture::done(1, "tests", "s");
        cap.captured_at = Some(at("2026-06-10T10:00:00.000000Z"));
        cap.detail_json = Some(
            serde_json::json!({
                "kind": "test-detail",
                "payload": {
                    "command": "cargo test", "passed": 1, "failed": 1, "total": 2,
                    "suites": [{ "name": "s", "cases": [
                        { "classname": "t", "name": "a", "status": "failed", "message": "boom" },
                        { "classname": "t", "name": "b", "status": "passed" },
                    ]}],
                },
            })
            .to_string(),
        );
        let id = store.record_facts(cap, vec![]).await.unwrap();
        assert_eq!(
            store.compact_capture_details(None, Some(0)).await.unwrap(),
            1
        );
        let detail: serde_json::Value = serde_json::from_str(
            &store
                .get_capture(id)
                .await
                .unwrap()
                .unwrap()
                .detail_json
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            detail,
            serde_json::json!({
                "kind": "test-detail",
                "compacted": true,
                "payload": {
                    "command": "cargo test", "passed": 1, "failed": 1, "total": 2,
                    "suites": [{ "name": "s", "cases": [
                        { "classname": "t", "name": "a", "status": "failed", "message": "boom" },
                    ]}],
                },
            })
        );
        assert_eq!(
            store.compact_capture_details(None, Some(0)).await.unwrap(),
            0
        );
    }

    /// . The cube's read cache keys on `cube_version`, so the version
    /// must move on EVERY mutation of `metric_cube` — not just the wipes
    /// `cube_epoch` fences. A fold that left the version parked would let the
    /// cache serve pre-fold rows forever, i.e. metrics that silently stop
    /// updating: strictly worse than the CPU cost the cache exists to avoid.
    #[tokio::test]
    async fn cube_version_advances_on_a_fold_even_though_the_epoch_does_not() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.tokens").await;
        let c = store
            .record_facts(
                NewMetricCapture::done(1, "otel-tokens", "otel"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();

        let epoch_before = store.cube_epoch().await.unwrap();
        let version_before = store.cube_version().await.unwrap();

        store
            .write_cube_rows(
                m,
                1,
                None,
                c,
                at("2026-06-30T10:00:00.000000Z"),
                vec![NewCubeRow {
                    producer: "otel-tokens".into(),
                    dims_key: "{}".into(),
                    fact_count: 1,
                    value_sum: 1.0,
                    value_min: Some(1.0),
                    value_max: Some(1.0),
                    numerator: 0.0,
                    denominator: 0.0,
                }],
                epoch_before,
            )
            .await
            .unwrap();

        assert!(
            store.cube_version().await.unwrap() > version_before,
            "the fold must advance the cache's invalidation token"
        );
        assert_eq!(
            store.cube_epoch().await.unwrap(),
            epoch_before,
            "and must NOT advance the epoch — that would abort concurrent folds"
        );
    }

    /// . `metric_cube.capture_id` is `ON DELETE CASCADE`, so deleting a
    /// capture (archiving a stream, a prune) removes cube rows with NO Rust
    /// call site involved. The version is maintained by a trigger precisely so
    /// a path nobody remembered still invalidates the cache.
    #[tokio::test]
    async fn cube_version_advances_when_a_cascade_deletes_cube_rows() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.tokens").await;
        let c = store
            .record_facts(
                NewMetricCapture::done(1, "otel-tokens", "otel"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        store
            .write_cube_rows(
                m,
                1,
                None,
                c,
                at("2026-06-30T10:00:00.000000Z"),
                vec![NewCubeRow {
                    producer: "otel-tokens".into(),
                    dims_key: "{}".into(),
                    fact_count: 1,
                    value_sum: 1.0,
                    value_min: Some(1.0),
                    value_max: Some(1.0),
                    numerator: 0.0,
                    denominator: 0.0,
                }],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();

        let version_before = store.cube_version().await.unwrap();
        let db = store.db.clone();
        tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| {
                conn.execute("DELETE FROM metric_capture WHERE id = ?1", params![c])?;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();

        assert!(
            store.cube_version().await.unwrap() > version_before,
            "a cascade delete must still invalidate the cache"
        );
    }

    /// The distinct keys are worked out once per read: SQLite ran them as a
    /// co-routine, again for every bucket row, which made one read of a
    /// 190k-bucket measure take longer than an hour.
    #[tokio::test]
    async fn cube_cells_work_out_the_keys_once() {
        let db = Database::in_memory();
        let plan: Vec<String> = db
            .call(|c| {
                let sql = format!(
                    "EXPLAIN QUERY PLAN {} SELECT p.grp FROM metric_cube mc
                       JOIN p ON p.dims_key = mc.dims_key
                      WHERE mc.measure_id = ?1",
                    super::cube_cells_keys("NULL", "1")
                );
                let mut stmt = c.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params![1_i64, None::<i64>], |r| {
                    r.get::<_, String>(3)
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert!(
            !plan.iter().any(|l| l.starts_with("CO-ROUTINE")),
            "{plan:#?}"
        );
    }

    /// A cube read gets back only the buckets it plots: those passing its
    /// dim filter and value bounds, in its window, with the group dim pulled
    /// out — and the producers with any passing bucket, over all time. A
    /// bucket built without a bound the read asks for says so. A repeat
    /// read inside a version shares the answer; a fold is seen next read.
    #[tokio::test]
    async fn cube_cells_are_the_filtered_windowed_buckets_cached_per_version() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.tokens").await;
        let row = |producer: &str, dims: &str, v: f64| NewCubeRow {
            producer: producer.into(),
            dims_key: dims.into(),
            fact_count: 1,
            value_sum: v,
            value_min: Some(v),
            value_max: Some(v),
            numerator: 0.0,
            denominator: 0.0,
        };
        let cube = |at_s: &'static str, rows: Vec<NewCubeRow>| {
            let store = &store;
            async move {
                let c = store
                    .record_facts(
                        NewMetricCapture {
                            captured_at: Some(at(at_s)),
                            ..NewMetricCapture::done(1, "otel-tokens", "otel")
                        },
                        vec![NewFact::new(m, 1.0)],
                    )
                    .await
                    .unwrap();
                store
                    .write_cube_rows(
                        m,
                        1,
                        None,
                        c,
                        at(at_s),
                        rows,
                        store.cube_epoch().await.unwrap(),
                    )
                    .await
                    .unwrap();
                c
            }
        };
        let old = cube(
            "2026-06-30T09:00:00.000000Z",
            vec![row("old", r#"{"k":"a","value>=2":"1"}"#, 5.0)],
        )
        .await;
        let mid = cube(
            "2026-06-30T10:00:00.000000Z",
            vec![
                row("p", r#"{"g":"x","k":"a","value>=2":"1"}"#, 3.0),
                row("p", r#"{"k":"a","value>=2":"1"}"#, 4.0),
                row("q", r#"{"g":"y","k":"b","value>=2":"1"}"#, 7.0),
                row("p", r#"{"g":"x","k":"a","value>=2":"0"}"#, 1.0),
            ],
        )
        .await;
        let query = CubeCellQuery {
            eq: vec![("k".into(), "a".into())],
            bounds: vec!["value>=2".into()],
            group_by: Some("g".into()),
            from: Some(at("2026-06-30T09:30:00.000000Z")),
            to: None,
        };
        let cells = store.cube_cells(m, Some(1), &query).await.unwrap();
        assert!(!cells.unbounded);
        assert_eq!(
            cells
                .narrowed
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["old", "p"],
            "the producers with a passing bucket, out of the window too"
        );
        let got: Vec<_> = cells
            .rows
            .iter()
            .map(|r| (r.capture_id, r.group.as_deref(), r.value_sum))
            .collect();
        assert_eq!(
            got,
            [(mid, Some("x"), 3.0)],
            "in the window, past the filter and bound, and holding the group dim"
        );
        let ungrouped = CubeCellQuery {
            group_by: None,
            ..query.clone()
        };
        let got: Vec<_> = store
            .cube_cells(m, Some(1), &ungrouped)
            .await
            .unwrap()
            .rows
            .iter()
            .map(|r| (r.capture_id, r.group.clone(), r.value_sum))
            .collect();
        assert_eq!(got, [(mid, None, 3.0), (mid, None, 4.0)]);
        let _ = old;

        let other_bound = CubeCellQuery {
            bounds: vec!["value>=9".into()],
            ..query.clone()
        };
        assert!(
            store
                .cube_cells(m, Some(1), &other_bound)
                .await
                .unwrap()
                .unbounded,
            "the buckets weren't built to that bound: only the facts know"
        );

        let first = store.cube_cells(m, Some(1), &query).await.unwrap();
        let again = store.cube_cells(m, Some(1), &query).await.unwrap();
        assert!(
            Arc::ptr_eq(&first, &again),
            "a repeat read shares the answer"
        );
        let new = cube(
            "2026-06-30T11:00:00.000000Z",
            vec![row("p", r#"{"g":"x","k":"a","value>=2":"1"}"#, 6.0)],
        )
        .await;
        let after = store.cube_cells(m, Some(1), &query).await.unwrap();
        assert_eq!(
            after.rows.iter().map(|r| r.capture_id).collect::<Vec<_>>(),
            [mid, new],
            "a fold is visible on the very next read"
        );
    }

    #[tokio::test]
    async fn flipping_a_dims_promoted_bit_invalidates_the_cube() {
        //  review. Promotion changes the cube's GRAIN (`dims_key`), and
        // V64's rule is that no old-grain row may survive to be served — a
        // pre-promotion bucket lacks the new key and reads as an explicit 0
        // through a dim filter. The migrations honor that by hand; the CONFIG
        // path (`seed_catalog` → upsert_dimension, which runs EVERY boot) must
        // honor it automatically — and only on an actual FLIP, or every boot
        // wipes a healthy cube and turns the fix back off (the same
        // lesson learned for the boot prune).
        let store = fixture().await;
        let m = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.hits", "acme.hits")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let cap = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            m,
            &[("a.rs", 8.0)],
        )
        .await;
        let built = |v: f64| NewCubeRow {
            producer: "g".into(),
            dims_key: "{}".into(),
            fact_count: 1,
            value_sum: v,
            value_min: Some(v),
            value_max: Some(v),
            numerator: 0.0,
            denominator: 0.0,
        };
        let dim = |promoted: bool| NewDimension {
            promoted,
            ..NewDimension::categorical("acme.kind", "Kind")
        };

        store
            .write_cube_rows(
                m,
                1,
                None,
                cap,
                at("2026-06-30T09:00:00.000000Z"),
                vec![built(8.0)],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();
        // The every-boot reseed with an UNCHANGED flag must leave the cube alone.
        store.upsert_dimension(dim(false)).await.unwrap();
        store.upsert_dimension(dim(false)).await.unwrap();
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_some(),
            "an unchanged promoted bit is the every-boot case — no wipe"
        );
        // Flipping it ON is a grain change: the whole cube must go.
        store.upsert_dimension(dim(true)).await.unwrap();
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_none(),
            "promoting a dim by config must invalidate the cube — old-grain \
             buckets would serve explicit 0s through the newly-eligible filter"
        );
        // And OFF again after a rebuild stand-in: also a grain change.
        store
            .write_cube_rows(
                m,
                1,
                None,
                cap,
                at("2026-06-30T09:00:00.000000Z"),
                vec![built(8.0)],
                store.cube_epoch().await.unwrap(),
            )
            .await
            .unwrap();
        store.upsert_dimension(dim(false)).await.unwrap();
        assert!(
            store.cube_watermark(m, 1).await.unwrap().is_none(),
            "demotion is a grain change too"
        );
    }

    #[tokio::test]
    async fn changing_a_measures_capture_scope_invalidates_only_that_measures_cube() {
        //  review. `capture_scope` picks the BUILD RULE (state fold vs
        // per-capture GROUP BY); rows built under the old rule must not be
        // served under the new one. Scoped to the one measure — and only on an
        // actual change, since `seed_catalog` re-upserts every measure at boot.
        let store = fixture().await;
        let a = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.a", "A")
            })
            .await
            .unwrap();
        let b = store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.b", "B")
            })
            .await
            .unwrap();
        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        let cap = full_capture(
            &store,
            "g",
            1,
            "2026-06-30T09:00:00.000000Z",
            a,
            &[("a.rs", 8.0)],
        )
        .await;
        let built = || NewCubeRow {
            producer: "g".into(),
            dims_key: "{}".into(),
            fact_count: 1,
            value_sum: 8.0,
            value_min: Some(8.0),
            value_max: Some(8.0),
            numerator: 0.0,
            denominator: 0.0,
        };
        for mid in [a, b] {
            store
                .write_cube_rows(
                    mid,
                    1,
                    None,
                    cap,
                    at("2026-06-30T09:00:00.000000Z"),
                    vec![built()],
                    store.cube_epoch().await.unwrap(),
                )
                .await
                .unwrap();
        }
        // Same-scope re-upsert (every boot): untouched.
        store
            .upsert_measure(NewMeasure {
                capture_scope: "per-path".into(),
                ..NewMeasure::new("acme.a", "A")
            })
            .await
            .unwrap();
        assert!(store.cube_watermark(a, 1).await.unwrap().is_some());
        // Scope change: A's cube goes, B's stays.
        store
            .upsert_measure(NewMeasure {
                capture_scope: "per-subject".into(),
                ..NewMeasure::new("acme.a", "A")
            })
            .await
            .unwrap();
        assert!(
            store.cube_watermark(a, 1).await.unwrap().is_none(),
            "a capture_scope change must invalidate that measure's cube"
        );
        assert!(
            store.cube_watermark(b, 1).await.unwrap().is_some(),
            "the other measure's cube is untouched"
        );
    }

    #[tokio::test]
    async fn non_done_captures_stay_out_of_the_fold_inputs() {
        //  review. The doc rule "non-done captures are invisible to
        // every fold" held for the three SQL folds but NOT for
        // `captures_for_producers`, which feeds the in-memory fold and the
        // cube build: a failed capture emitted a phantom point (repeating the
        // prior state at the failure's time) and, for a complete-scope
        // count/sum, would zero-splice — the "one failure zeroes the metric"
        // outcome the substrate promises against.
        let store = fixture().await;
        let m = measure(&store, "acme.case").await;
        store
            .record_facts(
                NewMetricCapture {
                    captured_at: Some(at("2026-06-30T10:00:00.000000Z")),
                    ..NewMetricCapture::done(1, "tests", "builtin")
                },
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        store
            .record_facts(
                NewMetricCapture {
                    captured_at: Some(at("2026-06-30T11:00:00.000000Z")),
                    status: "failed".into(),
                    ..NewMetricCapture::done(1, "tests", "builtin")
                },
                Vec::new(),
            )
            .await
            .unwrap();
        let caps = store
            .captures_for_producers(vec!["tests".into()], None)
            .await
            .unwrap();
        assert_eq!(
            caps.len(),
            1,
            "only the done capture feeds the folds — a failed run is a \
             recorded event, never a data point"
        );
        assert_eq!(caps[0].status, "done");
    }

    #[tokio::test]
    async fn per_path_fold_supersedes_many_facts_per_path_wholesale() {
        // `todos.star` emits one fact PER MARKER (many facts share a path), and the
        // code gauges emit one fact per SYMBOL. Rescanning the file must replace the
        // whole set — so a removed marker/function disappears rather than lingering.
        let store = fixture().await;
        let m = tree_measure(&store, "oxplow.todo").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 1.0), ("a.rs", 1.0), ("a.rs", 1.0)],
        )
        .await;
        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            3.0
        );

        // Two of the three TODOs are fixed.
        snapshot_with(&store, 2, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            2,
            "2026-06-30T11:00:00.000000Z",
            m,
            &[("a.rs", 1.0)],
        )
        .await;

        let facts = store.latest_tree_facts(m, Some(1)).await.unwrap();
        assert_eq!(
            total(&facts),
            1.0,
            "the old 3 facts are replaced, not added to"
        );
        assert_eq!(facts.len(), 1);
    }

    #[tokio::test]
    async fn per_path_fold_ignores_a_capture_that_scanned_nothing() {
        // An empty delta capture (nothing changed) restates NO paths, so it must
        // supersede nothing. Under the old semi-additive reading this was "the repo
        // is zero" — the bug in miniature.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0)],
        )
        .await;

        snapshot_with(&store, 2, &[]).await; // a snapshot with no files
        gauge_capture(&store, "g", 2, "2026-06-30T11:00:00.000000Z", m, &[]).await;

        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            3.0,
            "scanning nothing supersedes nothing"
        );
    }

    /// A test-run capture: one fact per case, `subject = test:<name>`, value 1,
    /// status on the dims (what `record_test_run` writes).
    async fn test_run(
        store: &SqliteFactStore,
        captured_at: &str,
        measure_id: i64,
        cases: &[(&str, &str)],
    ) -> i64 {
        let mut capture = NewMetricCapture::done(1, "tests", "tests");
        capture.captured_at = Some(at(captured_at));
        let rows: Vec<NewFact> = cases
            .iter()
            .map(|(name, status)| NewFact {
                subject: Some(oxplow_domain::uri::build::test_uri("t", name)),
                dims_json: Some(format!("{{\"oxplow.status\":\"{status}\"}}")),
                ..NewFact::new(measure_id, 1.0)
            })
            .collect();
        store.record_facts(capture, rows).await.unwrap()
    }

    #[tokio::test]
    async fn per_subject_fold_survives_a_partial_test_run() {
        // . A FULL run knows 3 tests (one failing). Then someone runs a SINGLE
        // test file — a capture holding just that case. Read as `complete` ("the last
        // capture restates every test") the suite would shrink to 1 test and the
        // failure would vanish. Per-subject, the partial run updates only the test it
        // ran; the other two keep their last-known status.
        let store = fixture().await;
        let m = measure(&store, "oxplow.test_case").await;

        test_run(
            &store,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a", "passed"), ("b", "failed"), ("c", "passed")],
        )
        .await;
        let all = store.latest_subject_facts(m, Some(1)).await.unwrap();
        assert_eq!(all.len(), 3, "the full run knows 3 tests");

        // A partial run: only test `b`, now fixed.
        test_run(&store, "2026-06-30T11:00:00.000000Z", m, &[("b", "passed")]).await;

        let facts = store.latest_subject_facts(m, Some(1)).await.unwrap();
        assert_eq!(
            facts.len(),
            3,
            "the suite is still 3 tests — a partial run must not shrink it"
        );
        let failed = facts
            .iter()
            .filter(|f| {
                f.dims_json
                    .as_deref()
                    .is_some_and(|d| d.contains("\"failed\""))
            })
            .count();
        assert_eq!(
            failed, 0,
            "b's latest status supersedes its earlier failure"
        );
    }

    #[tokio::test]
    async fn a_failed_capture_never_supersedes_good_facts() {
        // the footgun. Recording a gauge FAILURE durably (so it stops being an
        // invisible warn) means writing a capture with NO facts. On a FULL-TREE
        // snapshot that capture restates every path — so if the fold counted it, a
        // single timeout would supersede every fact and silently zero the metric,
        // which is far worse than the bug we're fixing. Non-`done` captures must be
        // invisible to the fold.
        let store = fixture().await;
        let m = tree_measure(&store, "acme.hits").await;

        snapshot_with(&store, 1, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        gauge_capture(
            &store,
            "g",
            1,
            "2026-06-30T10:00:00.000000Z",
            m,
            &[("a.rs", 3.0), ("b.rs", 2.0)],
        )
        .await;
        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            5.0
        );

        // The gauge times out on the next full-tree scan: a failed, fact-less capture
        // whose snapshot covers BOTH files.
        snapshot_with(&store, 2, &[("a.rs", "oxplow"), ("b.rs", "oxplow")]).await;
        let mut failed = NewMetricCapture::done(1, "g", "oxplow:oxplow/metric?metric=g");
        failed.status = "failed".into();
        failed.error = Some("sandbox budget exceeded".into());
        failed.snapshot_id = Some(2);
        failed.captured_at = Some(at("2026-06-30T11:00:00.000000Z"));
        store.record_facts(failed, Vec::new()).await.unwrap();

        assert_eq!(
            total(&store.latest_tree_facts(m, Some(1)).await.unwrap()),
            5.0,
            "a failed run must not supersede anything — the metric keeps its last good value"
        );
    }

    #[tokio::test]
    async fn per_subject_test_durations_sum_to_a_real_suite_total() {
        // . Durations are `per-subject` for the same reason statuses are: a
        // partial run must refresh only the timings it measured. Suite = a(100) +
        // b(200) + c(50) = 350ms. Re-run just `b`, now 20ms → the total must be
        // 100 + 20 + 50 = 170, NOT 20 ("the one test I just ran"), and the slowest
        // must fall to a's 100.
        let store = fixture().await;
        let m = measure(&store, "oxplow.test_duration").await;
        let run = |ms: &[(&str, f64)], at_s: &str| {
            let rows: Vec<NewFact> = ms
                .iter()
                .map(|(name, v)| NewFact {
                    subject: Some(oxplow_domain::uri::build::test_uri("t", name)),
                    ..NewFact::new(m, *v)
                })
                .collect();
            let mut c = NewMetricCapture::done(1, "tests", "tests");
            c.captured_at = Some(at(at_s));
            (c, rows)
        };

        let (c1, r1) = run(
            &[("a", 100.0), ("b", 200.0), ("c", 50.0)],
            "2026-06-30T10:00:00.000000Z",
        );
        store.record_facts(c1, r1).await.unwrap();
        assert_eq!(
            total(&store.latest_subject_facts(m, Some(1)).await.unwrap()),
            350.0
        );

        let (c2, r2) = run(&[("b", 20.0)], "2026-06-30T11:00:00.000000Z");
        store.record_facts(c2, r2).await.unwrap();

        let facts = store.latest_subject_facts(m, Some(1)).await.unwrap();
        assert_eq!(total(&facts), 170.0, "a + c carry forward; b is refreshed");
        let slowest = facts.iter().map(|f| f.value).fold(f64::MIN, f64::max);
        assert_eq!(slowest, 100.0, "b is no longer the slowest");
    }

    #[tokio::test]
    async fn upsert_measure_inserts_then_updates_in_place() {
        let store = fixture().await;
        // A non-seeded key so the insert adds a new row (the migration already
        // seeds the `oxplow.*` built-ins).
        let mut m = NewMeasure::new("acme.api_latency", "API latency");
        m.unit = Some("ms".into());
        m.subject_kind = Some("endpoint".into());
        let id = store.upsert_measure(m.clone()).await.unwrap();

        m.title = "API latency (p95)".into();
        let id2 = store.upsert_measure(m).await.unwrap();
        assert_eq!(id, id2, "same key updates in place");

        let got = store
            .get_measure("acme.api_latency")
            .await
            .unwrap()
            .expect("measure exists");
        assert_eq!(got.title, "API latency (p95)");
        assert_eq!(got.subject_kind.as_deref(), Some("endpoint"));
        assert_eq!(got.temporal_semantics, "semi-additive");
        // The migrations seed 18 built-in measures (V1's 25, less the seven
        // efforts measured, V25); this upsert added one more.
        assert_eq!(store.list_measures().await.unwrap().len(), 19);
    }

    #[tokio::test]
    async fn coverage_measure_is_semi_additive() {
        //  (V50): coverage is a level snapshot — a run replaces the last,
        // so it collapses to the latest capture, not a history-blended Σn/Σd.
        let store = fixture().await;
        let cov = store
            .get_measure("oxplow.coverage")
            .await
            .unwrap()
            .expect("coverage measure seeded");
        assert_eq!(cov.temporal_semantics, "semi-additive");
    }

    #[tokio::test]
    async fn dimensions_seeded_and_upsertable() {
        let store = fixture().await;
        // The migrations seed 11 built-in conformed dims (8 in V43 + oxplow.rule
        // in V45 + oxplow.token_kind in V46 + oxplow.tests_stat in V53).
        let seeded = store.list_dimensions().await.unwrap();
        assert!(seeded.iter().any(|d| d.key == "oxplow.language"));
        assert!(seeded.iter().any(|d| d.key == "oxplow.rule"));
        assert!(seeded.iter().any(|d| d.key == "oxplow.token_kind"));
        assert!(seeded.iter().any(|d| d.key == "oxplow.tests_stat"));
        assert_eq!(seeded.len(), 11);

        store
            .upsert_dimension(NewDimension {
                scope: "project".into(),
                ..NewDimension::categorical("acme.license", "License")
            })
            .await
            .unwrap();
        let after = store.list_dimensions().await.unwrap();
        let lic = after
            .iter()
            .find(|d| d.key == "acme.license")
            .expect("custom dim registered");
        assert_eq!(lic.scope, "project");
        assert!(!lic.promoted);
    }

    #[tokio::test]
    async fn upsert_spec_round_trips_and_updates_in_place() {
        let store = fixture().await;
        // The migration seeds NO specs — this is the first row.
        assert!(store.list_specs().await.unwrap().is_empty());

        let mut s = NewMetricSpec::base(
            "acme.hotspots",
            "Complexity hotspots",
            "oxplow.complexity",
            "count",
        );
        s.unit = Some("count".into());
        s.filter_json = Some("{\"min_value\":10.0}".into());
        s.sliceable_dims_json = Some("[\"oxplow.package\"]".into());
        s.direction = "lower-better".into();
        s.warn_at = Some(5.0);
        s.fail_at = Some(10.0);
        s.scope = "project".into();
        s.display_kind = "gauge".into();
        let id = store.upsert_spec(s.clone()).await.unwrap();

        // Same key updates in place, preserving the id.
        let mut s2 = s.clone();
        s2.title = "Hotspots (\u{2265}10)".into();
        let id2 = store.upsert_spec(s2).await.unwrap();
        assert_eq!(id, id2, "same key updates in place");

        let got = store
            .get_spec("acme.hotspots")
            .await
            .unwrap()
            .expect("spec exists");
        assert_eq!(got.title, "Hotspots (\u{2265}10)");
        assert_eq!(got.source_measure.as_deref(), Some("oxplow.complexity"));
        assert_eq!(got.aggregation, "count");
        assert_eq!(got.filter_json.as_deref(), Some("{\"min_value\":10.0}"));
        assert_eq!(
            got.sliceable_dims_json.as_deref(),
            Some("[\"oxplow.package\"]")
        );
        assert_eq!(got.direction, "lower-better");
        assert_eq!(got.warn_at, Some(5.0));
        assert_eq!(got.fail_at, Some(10.0));
        assert_eq!(got.scope, "project");
        assert_eq!(got.display_kind, "gauge");

        let all = store.list_specs().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].key, "acme.hotspots");
    }

    #[tokio::test]
    async fn upsert_spec_allows_formula_metric_without_source_measure() {
        let store = fixture().await;
        // A derived (formula) metric has no source measure.
        let mut s = NewMetricSpec::base("acme.bugs_per_kloc", "Bugs per KLOC", "", "ratio");
        s.source_measure = None;
        s.formula = Some("{\"op\":\"div\",\"left\":\"acme.bugs\",\"right\":\"acme.kloc\"}".into());
        store.upsert_spec(s).await.unwrap();

        let got = store.get_spec("acme.bugs_per_kloc").await.unwrap().unwrap();
        assert!(got.source_measure.is_none());
        assert_eq!(
            got.formula.as_deref(),
            Some("{\"op\":\"div\",\"left\":\"acme.bugs\",\"right\":\"acme.kloc\"}")
        );
    }

    #[tokio::test]
    async fn delete_spec_removes_row_and_is_idempotent() {
        let store = fixture().await;
        store
            .upsert_spec(NewMetricSpec::base(
                "acme.hotspots",
                "Hotspots",
                "oxplow.complexity",
                "count",
            ))
            .await
            .unwrap();
        assert!(store.get_spec("acme.hotspots").await.unwrap().is_some());

        store.delete_spec("acme.hotspots").await.unwrap();
        assert!(store.get_spec("acme.hotspots").await.unwrap().is_none());
        // Deleting a missing key is a no-op, not an error.
        store.delete_spec("acme.hotspots").await.unwrap();
        store.delete_spec("never.existed").await.unwrap();
    }

    #[tokio::test]
    async fn measure_has_active_spec_tracks_the_spec_table() {
        let store = fixture().await;
        // No spec sources the measure yet — the producer gate is closed.
        assert!(!store
            .measure_has_active_spec("oxplow.complexity")
            .await
            .unwrap());

        let id = store
            .upsert_spec(NewMetricSpec::base(
                "acme.hotspots",
                "Hotspots",
                "oxplow.complexity",
                "count",
            ))
            .await
            .unwrap();
        assert!(id > 0);
        assert!(store
            .measure_has_active_spec("oxplow.complexity")
            .await
            .unwrap());
        // A different measure is still un-consumed.
        assert!(!store
            .measure_has_active_spec("oxplow.tokens")
            .await
            .unwrap());

        // Pruning the last consumer re-closes the gate.
        store.delete_spec("acme.hotspots").await.unwrap();
        assert!(!store
            .measure_has_active_spec("oxplow.complexity")
            .await
            .unwrap());
    }

    /// A subject is one ref: it reads back whole with the kind derived from
    /// it, and a string that isn't a ref is refused at the write.
    #[tokio::test]
    async fn a_facts_subject_is_one_ref_with_its_kind_derived() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        let capture = store
            .record_facts(
                NewMetricCapture::done(1, "t", "builtin"),
                vec![NewFact {
                    subject: Some("oxplow:oxplow/symbol?path=a.rs&symbol=f".into()),
                    ..NewFact::new(m, 1.0)
                }],
            )
            .await
            .unwrap();
        let rows = store.facts_for_captures(m, vec![capture]).await.unwrap();
        assert_eq!(
            rows[0].subject.as_deref(),
            Some("oxplow:oxplow/symbol?path=a.rs&symbol=f")
        );
        assert_eq!(rows[0].subject_kind.as_deref(), Some("oxplow/symbol"));
        let err = store
            .record_facts(
                NewMetricCapture::done(1, "t", "builtin"),
                vec![NewFact {
                    subject: Some("a.rs".into()),
                    ..NewFact::new(m, 1.0)
                }],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, DomainError::Invalid(m) if m.contains("must be a URI") && m.contains("a.rs")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn record_facts_writes_atomically_and_backfills_capture_id() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        // Facts carry no capture_id — record_facts must backfill it.
        let facts = vec![
            NewFact {
                subject: Some(oxplow_domain::uri::build::symbol_uri("src/a.rs", "foo")),
                path: Some("src/a.rs".into()),
                line: Some(10),
                ..NewFact::new(m, 14.0)
            },
            NewFact {
                subject: Some(oxplow_domain::uri::build::symbol_uri("src/a.rs", "bar")),
                path: Some("src/a.rs".into()),
                line: Some(40),
                ..NewFact::new(m, 3.0)
            },
        ];
        let capture = store
            .record_facts(
                NewMetricCapture {
                    branch: Some("main".into()),
                    closest_vcs_rev: Some("abc1234".into()),
                    ..NewMetricCapture::done(1, "metrics", "builtin")
                },
                facts,
            )
            .await
            .unwrap();

        let rows = store.facts_for_measure(m).await.unwrap();
        assert_eq!(rows.len(), 2);
        // Every fact is stitched to the capture, and inherits its spine.
        assert!(rows.iter().all(|f| f.capture_id == capture));
        assert!(rows.iter().all(|f| f.branch.as_deref() == Some("main")));
        assert!(rows
            .iter()
            .all(|f| f.closest_vcs_rev.as_deref() == Some("abc1234")));
        // Oldest-first within the capture is by fact id (insertion order).
        assert_eq!(
            rows[0].subject.as_deref(),
            Some("oxplow:oxplow/symbol?path=src/a.rs&symbol=foo")
        );
        assert_eq!(rows[0].value, 14.0);
        assert_eq!(rows[1].value, 3.0);
    }

    #[tokio::test]
    async fn producers_for_measure_memo_sees_a_write_through_another_store() {
        // `producers_for_measure` is memoized (it was ~46% of backend
        // CPU). The memo lives on `Database`, not on the store, because the app
        // builds SEVERAL stores over one Database — so a write through any of
        // them has to invalidate what the others memoized. This is the test for
        // that: a per-store cache passes the first two asserts and fails the
        // last, silently hiding a producer from every read until the next write.
        let store = fixture().await;
        let m = measure(&store, "acme.hits").await;

        store
            .record_facts(
                NewMetricCapture::done(1, "alpha", "builtin"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        assert_eq!(store.producers_for_measure(m).await.unwrap(), vec!["alpha"]);
        // Served from the memo the second time — same answer.
        assert_eq!(store.producers_for_measure(m).await.unwrap(), vec!["alpha"]);

        let other = SqliteFactStore::new(store.db.clone());
        other
            .record_facts(
                NewMetricCapture::done(1, "beta", "builtin"),
                vec![NewFact::new(m, 2.0)],
            )
            .await
            .unwrap();

        let mut got = store.producers_for_measure(m).await.unwrap();
        got.sort();
        assert_eq!(
            got,
            vec!["alpha", "beta"],
            "a fact write through another store over the same Database must \
             invalidate the memo"
        );
    }

    /// A fact write adds its producer to its own measures' memoized
    /// producers instead of forgetting them: facts land every few seconds,
    /// and re-reading a measure's producers scans every capture.
    #[tokio::test]
    async fn a_fact_write_adds_its_producer_to_its_own_measures_memo() {
        let store = fixture().await;
        let a = measure(&store, "acme.a").await;
        let b = measure(&store, "acme.b").await;
        for m in [a, b] {
            store
                .record_facts(
                    NewMetricCapture::done(1, "alpha", "builtin"),
                    vec![NewFact::new(m, 1.0)],
                )
                .await
                .unwrap();
            store.producers_for_measure(m).await.unwrap();
        }
        let memoized = |m: i64| store.db.memo().producers_get(m).1.is_some();
        assert!(memoized(a) && memoized(b));
        store
            .record_facts(
                NewMetricCapture::done(1, "beta", "builtin"),
                vec![NewFact::new(b, 2.0)],
            )
            .await
            .unwrap();
        assert_eq!(
            store.db.memo().producers_get(a).1,
            Some(vec!["alpha".to_string()]),
            "another measure's write leaves it"
        );
        assert_eq!(
            store.db.memo().producers_get(b).1,
            Some(vec!["alpha".to_string(), "beta".to_string()]),
            "its own write adds its producer, without a re-read"
        );
        // A known producer isn't added twice.
        store
            .record_facts(
                NewMetricCapture::done(1, "beta", "builtin"),
                vec![NewFact::new(b, 3.0)],
            )
            .await
            .unwrap();
        assert_eq!(
            store.producers_for_measure(b).await.unwrap(),
            vec!["alpha", "beta"]
        );
    }

    /// A measure's slice keys and representative rows are memoized: kept
    /// across other measures' writes, extended (not dropped) by its own, and
    /// forgotten by a prune that deleted facts.
    #[tokio::test]
    async fn slice_reads_are_memoized_per_measure() {
        let store = fixture().await;
        let a = measure(&store, "acme.a").await;
        let b = measure(&store, "acme.b").await;
        for m in [a, b] {
            store
                .record_facts(
                    NewMetricCapture::done(1, "alpha", "builtin"),
                    vec![NewFact::new(m, 1.0)],
                )
                .await
                .unwrap();
        }
        store.distinct_slice_keys(a).await.unwrap();
        store.representative_facts_by_slice(a).await.unwrap();
        let memoized = |m: i64| {
            let memo = store.db.memo();
            (
                memo.slice_keys_get(m).1.is_some(),
                memo.representatives_get(m).1.is_some(),
            )
        };
        assert_eq!(memoized(a), (true, true));
        store
            .record_facts(
                NewMetricCapture::done(1, "beta", "builtin"),
                vec![NewFact::new(b, 2.0)],
            )
            .await
            .unwrap();
        assert_eq!(memoized(a), (true, true), "another measure's write");
        store
            .record_facts(
                NewMetricCapture::done(1, "beta", "builtin"),
                vec![NewFact::new(a, 2.0)],
            )
            .await
            .unwrap();
        // Its own write extends the slice memos from the new capture's
        // facts instead of dropping them (a write can only add slices).
        assert_eq!(memoized(a), (true, true), "its own write");
        assert_eq!(store.distinct_slice_keys(a).await.unwrap().len(), 2);
        store.db.memo().invalidate_all();
        assert_eq!(memoized(a), (false, false), "a deletion forgets everything");
    }

    /// The slice memos a write extends are the slices a rescan finds: after
    /// every write of a sequence that adds slices, repeats some and re-uses
    /// others under a later capture, the extended memo equals a fresh scan —
    /// and a slice keeps its LOWEST-id fact as its representative.
    #[tokio::test]
    async fn an_extended_slice_memo_equals_a_fresh_scan() {
        let store = fixture().await;
        let m = measure(&store, "acme.findings").await;
        let fact =
            |rule: Option<&str>, severity: Option<&str>, dims: Option<&str>, value: f64| NewFact {
                rule: rule.map(Into::into),
                severity: severity.map(Into::into),
                dims_json: dims.map(Into::into),
                path: Some(format!("src/{value}.rs")),
                ..NewFact::new(m, value)
            };
        let sorted_keys = |mut v: Vec<FactSliceKey>| {
            v.sort_by(|a, b| {
                (&a.producer, &a.rule, &a.severity, &a.dims_json).cmp(&(
                    &b.producer,
                    &b.rule,
                    &b.severity,
                    &b.dims_json,
                ))
            });
            v
        };
        let writes: Vec<(&str, Vec<NewFact>)> = vec![
            ("alpha", vec![fact(Some("E1"), Some("error"), None, 1.0)]),
            ("beta", vec![fact(Some("E1"), Some("error"), None, 2.0)]),
            (
                "alpha",
                vec![
                    fact(Some("E1"), Some("error"), None, 3.0),
                    fact(
                        Some("W1"),
                        Some("warning"),
                        Some(r#"{"oxplow.language":"rust"}"#),
                        4.0,
                    ),
                ],
            ),
            (
                "alpha",
                vec![fact(
                    Some("W1"),
                    Some("warning"),
                    Some(r#"{"oxplow.language":"ts"}"#),
                    5.0,
                )],
            ),
            (
                "gamma",
                vec![fact(None, None, None, 6.0), fact(None, None, None, 7.0)],
            ),
        ];
        for (producer, facts) in writes {
            // Read first, so every write lands on a memo.
            store.distinct_slice_keys(m).await.unwrap();
            store.representative_facts_by_slice(m).await.unwrap();
            store
                .record_facts(NewMetricCapture::done(1, producer, "s"), facts)
                .await
                .unwrap();
            let extended_keys = sorted_keys(store.distinct_slice_keys(m).await.unwrap());
            let mut extended_reps: Vec<i64> = store
                .representative_facts_by_slice(m)
                .await
                .unwrap()
                .iter()
                .map(|f| f.id)
                .collect();
            extended_reps.sort();

            store.db.memo().invalidate_all();
            let fresh_keys = sorted_keys(store.distinct_slice_keys(m).await.unwrap());
            let mut fresh_reps: Vec<i64> = store
                .representative_facts_by_slice(m)
                .await
                .unwrap()
                .iter()
                .map(|f| f.id)
                .collect();
            fresh_reps.sort();
            assert_eq!(extended_keys, fresh_keys, "after a write by {producer}");
            assert_eq!(extended_reps, fresh_reps, "after a write by {producer}");
        }
    }

    #[tokio::test]
    async fn record_facts_is_idempotent_on_key() {
        // a keyed capture re-recorded (a replayed report) is a no-op —
        // the existing id comes back and no facts double-insert.
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        let build = || {
            (
                NewMetricCapture {
                    idempotency_key: Some("coverage|abc1234||payload".into()),
                    ..NewMetricCapture::done(1, "coverage", "coverage-report")
                },
                vec![NewFact::new(m, 1.0), NewFact::new(m, 2.0)],
            )
        };

        let (c1, f1) = build();
        let id1 = store.record_facts(c1, f1).await.unwrap();
        let (c2, f2) = build();
        let id2 = store.record_facts(c2, f2).await.unwrap();
        assert_eq!(id1, id2, "same key returns the existing capture");
        assert_eq!(
            store.facts_for_measure(m).await.unwrap().len(),
            2,
            "replay must not double-insert facts"
        );

        // A different key inserts a fresh capture + facts.
        let (mut c3, f3) = build();
        c3.idempotency_key = Some("coverage|def5678||payload".into());
        let id3 = store.record_facts(c3, f3).await.unwrap();
        assert_ne!(id3, id1, "a new key is a new capture");
        assert_eq!(store.facts_for_measure(m).await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn record_facts_without_key_always_inserts_fresh() {
        // Keyless captures (gauges, tokens) never dedupe — every run is a row.
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        let id1 = store
            .record_facts(
                NewMetricCapture::done(1, "metrics", "builtin"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        let id2 = store
            .record_facts(
                NewMetricCapture::done(1, "metrics", "builtin"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        assert_ne!(id1, id2);
        assert_eq!(store.facts_for_measure(m).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_fact_reads_its_captures_turn_and_request_and_outlives_the_turn() {
        // A capture made in a turn: its facts read the turn and the turn's
        // request. Deleting the turn SET-NULLs the
        // capture's turn, never deletes a fact.
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        let capture = store
            .record_facts(
                NewMetricCapture {
                    turn_id: Some(1),
                    captured_at: Some(at("2026-06-30T10:30:00Z")),
                    ..NewMetricCapture::done(1, "metrics", "builtin")
                },
                vec![NewFact::new(m, 7.0)],
            )
            .await
            .unwrap();
        let rows = store.facts_for_measure(m).await.unwrap();
        assert_eq!((rows[0].turn_id, rows[0].request_id), (Some(1), Some(1)));
        assert!(rows[0].derived.is_empty(), "the store derives nothing");

        store
            .db
            .call(|conn| conn.execute("DELETE FROM agent_turn WHERE id = 1", []))
            .await
            .unwrap();
        let cap = store.get_capture(capture).await.unwrap().unwrap();
        assert_eq!(cap.turn_id, None, "turn_id SET NULL on delete");
        let rows = store.facts_for_measure(m).await.unwrap();
        assert_eq!(rows.len(), 1, "the fact survives its turn");
        assert_eq!(rows[0].value, 7.0);
        assert_eq!((rows[0].turn_id, rows[0].request_id), (None, None));
    }

    #[tokio::test]
    async fn facts_for_captures_scopes_to_claimed_captures() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.test_case").await;
        let cap_a = store
            .record_facts(
                NewMetricCapture::done(1, "tests", "junit"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        let cap_b = store
            .record_facts(
                NewMetricCapture::done(1, "tests", "junit"),
                vec![NewFact::new(m, 2.0)],
            )
            .await
            .unwrap();

        // Only the claimed capture's facts come back.
        let only_a = store.facts_for_captures(m, vec![cap_a]).await.unwrap();
        assert_eq!(
            only_a.iter().map(|f| f.value).collect::<Vec<_>>(),
            vec![1.0]
        );
        let both = store
            .facts_for_captures(m, vec![cap_a, cap_b])
            .await
            .unwrap();
        assert_eq!(both.len(), 2);
        // Empty short-circuits.
        assert!(store
            .facts_for_captures(m, vec![])
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn representative_facts_by_slice_returns_the_lowest_id_row_of_each_slice() {
        // the rows this returns are FULL facts, and the caller
        // runs a `FactFilter` over them — a filter that can read `value`,
        // `path`, `subject_ref`, `subject_kind` and `branch`, none of which are
        // part of the (producer, rule, severity, dims_json) slice key. So the
        // contract is not just "one row per slice": it is "the MIN(id) row of
        // each slice, whole". Collapsing this to a DISTINCT over the slice
        // tuple would keep this test's LENGTH assert green and silently change
        // which producers get zero-filled.
        let store = fixture().await;
        let m = measure(&store, "oxplow.lint_hit").await;
        let hit = |sev: &str, rule: &str, value: f64, path: &str| NewFact {
            severity: Some(sev.into()),
            rule: Some(rule.into()),
            path: Some(path.into()),
            ..NewFact::new(m, value)
        };
        // Two producers; `alpha` emits the same slice three times with
        // different values/paths, so the representative is unambiguous.
        store
            .record_facts(
                NewMetricCapture::done(1, "alpha", "analysis"),
                vec![
                    hit("error", "E1", 1.0, "src/first.rs"),
                    hit("error", "E1", 9.0, "src/second.rs"),
                    hit("warning", "W1", 2.0, "src/third.rs"),
                ],
            )
            .await
            .unwrap();
        store
            .record_facts(
                NewMetricCapture::done(1, "alpha", "analysis"),
                vec![hit("error", "E1", 7.0, "src/fourth.rs")],
            )
            .await
            .unwrap();
        store
            .record_facts(
                NewMetricCapture::done(1, "beta", "analysis"),
                vec![hit("error", "E1", 5.0, "src/fifth.rs")],
            )
            .await
            .unwrap();

        let reps = store.representative_facts_by_slice(m).await.unwrap();
        // Three slices: (alpha,E1,error), (alpha,W1,warning), (beta,E1,error).
        assert_eq!(reps.len(), 3, "one representative per distinct slice");
        let mut got: Vec<(String, String, f64, String)> = reps
            .iter()
            .map(|f| {
                (
                    f.producer.clone(),
                    f.rule.clone().unwrap(),
                    f.value,
                    f.path.clone().unwrap(),
                )
            })
            .collect();
        got.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(
            got,
            vec![
                // The FIRST alpha/E1/error fact — not the 9.0 one beside it in
                // the same capture, nor the 7.0 one in the later capture.
                (
                    "alpha".to_string(),
                    "E1".to_string(),
                    1.0,
                    "src/first.rs".to_string()
                ),
                (
                    "alpha".to_string(),
                    "W1".to_string(),
                    2.0,
                    "src/third.rs".to_string()
                ),
                (
                    "beta".to_string(),
                    "E1".to_string(),
                    5.0,
                    "src/fifth.rs".to_string()
                ),
            ],
            "each row is the whole MIN(id) fact of its slice"
        );
    }

    #[tokio::test]
    async fn distinct_slice_keys_matches_the_representative_scans_slices() {
        // the cheap producer-discovery path. It must enumerate
        // EXACTLY the slices the expensive one does — it's chosen at runtime as
        // a drop-in for it whenever the caller's predicate reads only the slice
        // key, so any divergence is a silent change in which producers zero-fill.
        let store = fixture().await;
        let m = measure(&store, "oxplow.test_case").await;
        let case = |status: &str, rule: Option<&str>, value: f64| NewFact {
            dims_json: Some(format!(r#"{{"oxplow.status":"{status}"}}"#)),
            rule: rule.map(str::to_string),
            ..NewFact::new(m, value)
        };
        store
            .record_facts(
                NewMetricCapture::done(1, "tests", "junit"),
                vec![
                    case("passed", None, 1.0),
                    case("passed", None, 2.0),
                    case("failed", None, 3.0),
                    case("failed", Some("flaky"), 4.0),
                ],
            )
            .await
            .unwrap();
        store
            .record_facts(
                NewMetricCapture::done(1, "e2e", "junit"),
                vec![case("passed", None, 5.0)],
            )
            .await
            .unwrap();

        let mut keys = store.distinct_slice_keys(m).await.unwrap();
        let mut from_reps: Vec<FactSliceKey> = store
            .representative_facts_by_slice(m)
            .await
            .unwrap()
            .into_iter()
            .map(|f| FactSliceKey {
                producer: f.producer,
                rule: f.rule,
                severity: f.severity,
                dims_json: f.dims_json,
            })
            .collect();
        let sort = |v: &mut Vec<FactSliceKey>| {
            v.sort_by(|a, b| {
                (&a.producer, &a.rule, &a.severity, &a.dims_json).cmp(&(
                    &b.producer,
                    &b.rule,
                    &b.severity,
                    &b.dims_json,
                ))
            })
        };
        sort(&mut keys);
        sort(&mut from_reps);
        assert_eq!(
            keys.len(),
            4,
            "tests×{{passed,failed,failed+flaky}} + e2e×passed"
        );
        assert_eq!(keys, from_reps, "the two scans must enumerate one set");
    }

    #[tokio::test]
    async fn representative_facts_by_slice_separates_slices_by_dims_json() {
        // The slice key includes the open `dims_json` payload, so two facts
        // that agree on producer/rule/severity but carry different dims are
        // different slices (this is why the GROUP BY can't ride an index).
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        let with_dims = |dims: &str, value: f64| NewFact {
            dims_json: Some(dims.into()),
            ..NewFact::new(m, value)
        };
        store
            .record_facts(
                NewMetricCapture::done(1, "metrics", "builtin"),
                vec![
                    with_dims(r#"{"oxplow.language":"rust"}"#, 1.0),
                    with_dims(r#"{"oxplow.language":"rust"}"#, 2.0),
                    with_dims(r#"{"oxplow.language":"ts"}"#, 3.0),
                ],
            )
            .await
            .unwrap();

        let reps = store.representative_facts_by_slice(m).await.unwrap();
        let mut values: Vec<f64> = reps.iter().map(|f| f.value).collect();
        values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(values, vec![1.0, 3.0], "one rep per distinct dims payload");
    }

    #[tokio::test]
    async fn captures_durable_and_branchless_facts_allowed() {
        let store = fixture().await;
        let m = measure(&store, "oxplow.complexity").await;
        // A branch-less capture (detached HEAD / non-git) stays None.
        let capture = store
            .record_facts(
                NewMetricCapture::done(1, "metrics", "builtin"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        let cap = store.get_capture(capture).await.unwrap().unwrap();
        assert_eq!(cap.branch, None);
        assert_eq!(cap.provenance, "observed");
        let rows = store.facts_for_measure(m).await.unwrap();
        assert!(rows[0].branch.is_none());
    }

    /// A capture recorded with `replaces` takes the place of its producer's
    /// earlier captures under the same key: they and their facts go, in the
    /// same transaction, and every other capture stays. It is placed at the
    /// time it's given (`captured_at`), not when it was written.
    #[tokio::test]
    async fn a_capture_replaces_its_producers_earlier_capture_with_its_key() {
        let store = fixture().await;
        let m = measure(&store, "acme.request_cost").await;
        let record = |key: &str, at_: &str, value: f64| {
            let capture = NewMetricCapture {
                replaces: Some(key.into()),
                captured_at: Some(at(at_)),
                ..NewMetricCapture::done(1, "acme.outcome", "acme")
            };
            let fact = NewFact {
                subject: Some(key.into()),
                ..NewFact::new(m, value)
            };
            store.record_facts(capture, vec![fact])
        };
        let req1 = "oxplow:oxplow/request?id=req1";
        let a1 = record(req1, "2026-01-05T00:00:00Z", 10.0).await.unwrap();
        let b = record(
            "oxplow:oxplow/request?id=req2",
            "2026-02-05T00:00:00Z",
            30.0,
        )
        .await
        .unwrap();
        let a2 = record(req1, "2026-01-05T00:00:00Z", 20.0).await.unwrap();
        // Another producer's capture under the same key is its own.
        let other = store
            .record_facts(
                NewMetricCapture {
                    replaces: Some(req1.into()),
                    ..NewMetricCapture::done(1, "acme.other", "acme")
                },
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        assert!(store.get_capture(a1).await.unwrap().is_none(), "replaced");
        let kept = store.get_capture(a2).await.unwrap().unwrap();
        assert_eq!(kept.captured_at, at("2026-01-05T00:00:00Z"));
        assert!(store.get_capture(b).await.unwrap().is_some());
        assert!(store.get_capture(other).await.unwrap().is_some());
        let mut values: Vec<(i64, f64)> = store
            .facts_for_measure(m)
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.capture_id, f.value))
            .collect();
        values.sort_by_key(|v| v.0);
        assert_eq!(values, vec![(b, 30.0), (a2, 20.0), (other, 1.0)]);
    }
}
