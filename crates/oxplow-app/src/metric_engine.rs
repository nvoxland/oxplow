//! The metric aggregation engine — the heart of
//! "metrics are definitions computed over facts."
//!
//! A metric is NOT a stored row stream; it's a spec (a source measure + an
//! aggregation + an optional filter) evaluated over the durable [`FactRow`]s. The
//! engine turns those facts into a time series (one point per CAPTURE, aggregated
//! ACROSS the subjects measured in that capture) and into a by-dimension rollup.
//!
//! Additivity is respected at the two seams:
//!   * WITHIN a capture, subjects combine per the [`Aggregation`] (sum the
//!     per-file counts, count the matching functions, Σnum/Σden for a ratio).
//!   * ACROSS time, a measure's `temporal_semantics` governs how the series
//!     collapses to one number ([`range_value`]): semi-additive snapshots take the
//!     LAST capture; additive events SUM the captures; ratios re-derive Σnum/Σden.
//!
//! The producers feed facts; SQL reads these results through
//! `metric_grid()` and `metric_findings()` (P4.5, P4.8); and the materialized
//! fold lives in `metric_cube` — this engine's fact path remains the
//! ORACLE the cube is verified against.
//!
//! Visibility policy: items are `pub` only when a sibling crate uses
//! them (the shared types — `Aggregation`, `FactFilter`, `FactFinding`,
//! `SeriesPoint` — plus `MetricEngine` itself) or the
//! `cube_equivalence` example needs them (noted on each). Everything else the
//! fold machinery shares stays `pub(crate)`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use specta::Type;

use oxplow_db::{FactRow, FactSliceKey, Measure, MetricCapture, MetricSpec, SqliteFactStore};
use oxplow_domain::{DomainError, Timestamp};

/// How the subjects measured in a single capture combine into the capture's
/// value. (Cross-time collapse is [`fold`], driven by the measure's `fold`.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Aggregation {
    /// Number of facts (e.g. count of functions over a complexity threshold).
    Count,
    /// Σ of the fact values (e.g. total complexity; a per-file count headline).
    Sum,
    /// Mean of the fact values.
    Avg,
    Min,
    Max,
    /// Value of the last fact in the capture (single-subject/tree metrics).
    Last,
    /// Σnumerator / Σdenominator across the capture's facts (coverage %, pass rate).
    Ratio,
}

impl Aggregation {
    /// Parse the spec string (`sum` | `avg` | `last` | `min` | `max` | `count` |
    /// `ratio`). Unknown ⇒ `None`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "count" => Self::Count,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "last" => Self::Last,
            "ratio" => Self::Ratio,
            _ => return None,
        })
    }
}

/// `additive` | `semi-additive` | `non-additive` — a measure's additivity OVER
/// TIME (the BI distinction that governs how a series collapses to one number).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Temporal {
    Additive,
    SemiAdditive,
    NonAdditive,
}

impl Temporal {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "additive" => Self::Additive,
            "semi-additive" => Self::SemiAdditive,
            "non-additive" => Self::NonAdditive,
            _ => return None,
        })
    }
}

/// Parse a measure's `temporal_semantics`, naming the measure in the error —
/// malformed additivity is a data-integrity problem, not an empty read.
fn parse_temporal(measure_key: &str, temporal_semantics: &str) -> Result<Temporal, DomainError> {
    Temporal::parse(temporal_semantics).ok_or_else(|| {
        DomainError::Invalid(format!(
            "measure `{measure_key}` has unknown temporal_semantics `{temporal_semantics}`"
        ))
    })
}

/// How a measure's series combines OVER TIME into one number — the ONE rule
/// a chart's bucket and a grid's headline both apply ([`fold`]). Declared by
/// the measure (`fold:`); `temporal_semantics` stays only the gate for which
/// captures are current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fold {
    /// Total the captures (events); points carrying components re-divide Σn/Σd.
    Sum,
    /// The latest capture (a level: a count of hits, coverage).
    Last,
    /// The earliest capture.
    First,
    /// The mean of the captures (a scalar series; components re-divide too).
    Avg,
    /// The series has no meaningful single number: a metric over it is a
    /// check error, and a read has no answer.
    None,
}

impl Fold {
    /// `sum` | `last` | `first` | `avg` | `none`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "sum" => Self::Sum,
            "last" => Self::Last,
            "first" => Self::First,
            "avg" => Self::Avg,
            "none" => Self::None,
            _ => return None,
        })
    }

    /// Whether a single number can come out of a series at all.
    pub fn folds(self) -> bool {
        self != Self::None
    }
}

/// A measure's declared fold, naming the measure in the error: an unknown
/// fold is a data-integrity problem, and an undeclared one is `Fold::None`
/// (a metric over it is refused when the catalog is checked).
pub(crate) fn parse_fold(measure: &Measure) -> Result<Fold, DomainError> {
    match measure.fold.as_deref() {
        None => Ok(Fold::None),
        Some(s) => Fold::parse(s).ok_or_else(|| {
            DomainError::Invalid(format!("measure `{}` has unknown fold `{s}`", measure.key))
        }),
    }
}

/// A series folded to one point: the number, and the components it was
/// divided from (when the points carried any).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Folded {
    pub value: f64,
    pub numerator: Option<f64>,
    pub denominator: Option<f64>,
}

/// Fold `points` (oldest first) by `how`. The one rule behind a chart's
/// bucket and a grid's headline:
///
/// - `last` / `first` take that point; one with components reads its raw
///   `n / d` (a percent spec scales downstream, once);
/// - `sum` / `avg` over points that carry components re-divide Σn / Σd (never
///   an average of ratios), and Σd = 0 is no data (`None`), never 0;
/// - `sum` / `avg` over plain points total or average the values;
/// - `none`, or no points, has no answer.
pub fn fold(points: &[SeriesPoint], how: Fold) -> Option<Folded> {
    let point = match how {
        Fold::None => return None,
        Fold::Last => points.last(),
        Fold::First => points.first(),
        Fold::Sum | Fold::Avg => None,
    };
    if points.is_empty() {
        return None;
    }
    if let Some(p) = point {
        let value = match (p.numerator, p.denominator) {
            (Some(n), Some(d)) if d != 0.0 => n / d,
            _ => p.value,
        };
        return Some(Folded {
            value,
            numerator: p.numerator,
            denominator: p.denominator,
        });
    }
    if points
        .iter()
        .any(|p| p.numerator.is_some() || p.denominator.is_some())
    {
        let num: f64 = points.iter().filter_map(|p| p.numerator).sum();
        let den: f64 = points.iter().filter_map(|p| p.denominator).sum();
        return (den != 0.0).then(|| Folded {
            value: num / den,
            numerator: Some(num),
            denominator: Some(den),
        });
    }
    let sum: f64 = points.iter().map(|p| p.value).sum();
    let value = match how {
        Fold::Avg => sum / points.len() as f64,
        _ => sum,
    };
    Some(Folded {
        value,
        numerator: None,
        denominator: None,
    })
}

/// `complete` | `per-path` | `per-subject` — what ONE capture RESTATES (V54;
/// per-subject V55). A **separate axis** from [`Temporal`]:
/// additivity says how values combine over time, completeness says how much of
/// the population a single capture speaks for.
///
/// The two compose. A tree gauge measure is `semi-additive` (last value per file
/// wins) AND `per-path` (a capture only speaks for the files in its snapshot).
/// Reading it as `semi-additive` alone — "take the last capture" — is what made
/// `oxplow.rust.unsafe_blocks` report 0 while the repo had 15: the last capture
/// was a per-commit delta of 8 files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureScope {
    /// Every capture restates the whole population — a coverage report, a clippy
    /// run, a whole-tree duplication scan. (NOT a test run — those went
    /// per-subject in V55.) The temporal fold applies directly to the
    /// per-capture series.
    Complete,
    /// A capture restates only **the paths in its snapshot** (a tree gauge over a
    /// per-commit delta). The value must first be folded to the latest capture per
    /// `(producer, path)` — see `SqliteFactStore::latest_tree_facts` and
    /// [`tree_state_series`].
    PerPath,
    /// A capture restates only **the subjects it emitted facts for** — for
    /// `oxplow.test_case`, the cases the run actually executed (V55). The
    /// value is the latest fact per `(producer, subject)`, so a PARTIAL test run
    /// updates just the tests it ran instead of making the metric report a 4-test
    /// repo. Unlike `PerPath` there's no external scanned set (a run has no snapshot
    /// file rows) — the restated set IS the capture's own facts, which is why a
    /// deleted/renamed test lingers. See `SqliteFactStore::latest_subject_facts`.
    PerSubject,
}

impl CaptureScope {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "complete" => Self::Complete,
            "per-path" => Self::PerPath,
            "per-subject" => Self::PerSubject,
            _ => return None,
        })
    }

    /// True when a capture speaks only for part of the population, so the value must
    /// be folded across captures before it's aggregated. Exhaustive so a future
    /// fourth scope must DECIDE, not inherit complete-read semantics silently.
    pub(crate) fn is_partial(self) -> bool {
        match self {
            Self::PerPath | Self::PerSubject => true,
            Self::Complete => false,
        }
    }
}

/// Parse a measure's `capture_scope`, naming the measure in the error.
/// Fully `pub` (not `pub(crate)`) for the `cube_equivalence` example, which
/// probes `cube_series` the way the engine does.
pub fn parse_capture_scope(
    measure_key: &str,
    capture_scope: &str,
) -> Result<CaptureScope, DomainError> {
    CaptureScope::parse(capture_scope).ok_or_else(|| {
        DomainError::Invalid(format!(
            "measure `{measure_key}` has unknown capture_scope `{capture_scope}`"
        ))
    })
}

/// A simple conjunctive predicate over a fact. Covers the common metric filters
/// (count-over-threshold; severity/dimension equality). This is the deserialized
/// shape of a spec's `filter_json`. Richer predicates land with the config layer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FactFilter {
    /// Keep facts with `value >= min_value` (e.g. complexity ≥ threshold).
    #[serde(default)]
    pub min_value: Option<f64>,
    /// Keep facts with `value <= max_value` (e.g. coverage == 0 → an untested
    /// file). The upper-bound analog of `min_value`; both may be set to bracket.
    #[serde(default)]
    pub max_value: Option<f64>,
    /// Keep facts whose reported `severity` equals this (e.g. `error`).
    #[serde(default)]
    pub severity: Option<String>,
    /// Keep facts whose `dims_json[key]` equals this value (a `[key, value]` pair).
    #[serde(default)]
    pub dim_eq: Option<(String, String)>,
}

impl FactFilter {
    /// Parse a spec's `filter_json` into a filter. A malformed predicate is a
    /// config/spec error (surfaced), never silently ignored.
    pub fn from_json(s: &str) -> Result<Self, DomainError> {
        serde_json::from_str(s).map_err(|e| DomainError::Invalid(format!("bad filter_json: {e}")))
    }

    /// True when the filter keeps every fact — no predicate is set. Lets a
    /// caller skip work whose only purpose is to feed [`Self::matches`]: the
    /// zero-splice producer discovery in `collection` answers "which producers
    /// emit this measure's slice" with the memoized `producers_for_measure`
    /// instead of a ~900k-row representative scan when nothing can be filtered
    /// out anyway.
    pub fn is_unconstrained(&self) -> bool {
        self.min_value.is_none()
            && self.max_value.is_none()
            && self.severity.is_none()
            && self.dim_eq.is_none()
    }

    /// True when every predicate reads only fields carried by a [`FactSliceKey`],
    /// so [`Self::matches_slice`] decides the filter without loading a fact.
    ///
    /// `min_value`/`max_value` read `value` and are never slice-decidable. A
    /// `dim_eq` is decidable exactly when its dimension is (see
    /// [`dim_is_slice_key`]).
    pub fn slice_key_only(&self, db: &oxplow_db::Database) -> bool {
        self.min_value.is_none()
            && self.max_value.is_none()
            && self
                .dim_eq
                .as_ref()
                .is_none_or(|(key, _)| dim_is_slice_key(db, key))
    }

    /// [`slice_key_only`](Self::slice_key_only) for everything but the value
    /// bounds: the severity and dimension predicates ride the slice key.
    pub fn slice_key_only_besides_value(&self, db: &oxplow_db::Database) -> bool {
        self.dim_eq
            .as_ref()
            .is_none_or(|(key, _)| dim_is_slice_key(db, key))
    }

    /// [`Self::matches`] against a slice key instead of a fact. Only meaningful
    /// when [`Self::slice_key_only`] holds — the caller must check first; this
    /// silently ignores the value bounds it cannot evaluate.
    pub fn matches_slice(&self, k: &FactSliceKey) -> bool {
        if let Some(sev) = &self.severity {
            if k.severity.as_deref() != Some(sev.as_str()) {
                return false;
            }
        }
        if let Some((key, val)) = &self.dim_eq {
            if slice_dim_value(k, key).as_deref() != Some(val.as_str()) {
                return false;
            }
        }
        true
    }

    pub fn matches(&self, f: &FactRow) -> bool {
        if let Some(min) = self.min_value {
            if f.value < min {
                return false;
            }
        }
        if let Some(max) = self.max_value {
            if f.value > max {
                return false;
            }
        }
        if let Some(sev) = &self.severity {
            if f.severity.as_deref() != Some(sev.as_str()) {
                return false;
            }
        }
        if let Some((key, val)) = &self.dim_eq {
            if dim_value(f, key).as_deref() != Some(val.as_str()) {
                return false;
            }
        }
        true
    }
}

/// One point in a metric's time series: a single capture's aggregated value.
/// A capture has one branch + one provenance, so a point carries them directly
/// (the read surface renders them without a second lookup).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SeriesPoint {
    pub capture_id: i64,
    pub captured_at: Timestamp,
    pub value: f64,
    /// Carried for ratio metrics so downstream roll-ups re-aggregate correctly.
    pub numerator: Option<f64>,
    pub denominator: Option<f64>,
    /// The group-by dimension value, when the series is sliced by a dimension.
    pub group: Option<String>,
    /// The capture's branch (`None` for operational facts with no worktree).
    pub branch: Option<String>,
    /// The capture's trust label (`observed` | `asserted` | …).
    pub provenance: Option<String>,
    /// The capture's closest VCS revision (a short sha), for the recordings table.
    pub vcs_rev: Option<String>,
    /// The capture's collector source (e.g. `nextest`, `agent-reported`).
    pub source: Option<String>,
}

/// An inclusive `captured_at` window for a series read. Bounds the
/// series to the caller's visible range so the read cost tracks the window, not
/// the measure's whole history. Either bound may be open. `None` (the default)
/// reads everything.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeWindow {
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
}

impl TimeWindow {
    /// Build from epoch-ms bounds; `None` if neither bound is set (= no window).
    pub fn from_ms(from_ms: Option<i64>, to_ms: Option<i64>) -> Option<Self> {
        match (from_ms, to_ms) {
            (None, None) => None,
            (f, t) => Some(TimeWindow {
                from: f.map(Timestamp::from_unix_ms),
                to: t.map(Timestamp::from_unix_ms),
            }),
        }
    }

    pub fn contains(&self, at: Timestamp) -> bool {
        self.from.is_none_or(|f| f <= at) && self.to.is_none_or(|t| at <= t)
    }
}

/// Keep only the points inside `window` (a no-op when `window` is `None`). This
/// is the exact filter the renderer used to apply client-side (`filterByRange`),
/// moved server-side — parity-safe for every read path.
fn apply_window(points: Vec<SeriesPoint>, window: Option<TimeWindow>) -> Vec<SeriesPoint> {
    match window {
        None => points,
        Some(w) => points
            .into_iter()
            .filter(|p| w.contains(p.captured_at))
            .collect(),
    }
}

/// Read options for [`MetricEngine::series_for_spec_read`].
#[derive(Debug, Clone, Default)]
pub struct SeriesRead {
    /// Slice by a dimension (conformed, `dims_json`, or a spine dim such as
    /// a derived dimension).
    pub group_by: Option<String>,
    /// Scope to one stream; `None` reads all.
    pub stream: Option<i64>,
    pub window: Option<TimeWindow>,
    /// Keep only facts with this dimension value, on top of the spec's filter.
    pub dim_eq: Option<(String, String)>,
    /// Collapse into calendar buckets.
    pub bucket: Option<crate::metric_bucket::TimeBucket>,
}

/// A located item behind a metric — the read-time "finding" view over a spec's
/// filtered facts (the offenders drill-in), replacing the baked `metric_finding`.
/// `severity` is the fact's reported severity (lint) or,
/// absent one, DERIVED from the value against the spec's thresholds × direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FactFinding {
    pub subject_kind: Option<String>,
    pub subject: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub value: f64,
    pub severity: Option<String>,
    pub rule: Option<String>,
    pub message: Option<String>,
    pub branch: Option<String>,
    pub captured_at: Timestamp,
}

/// The package (parent directory, repo-relative) of a path; root files ⇒ `"."`.
fn package_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => ".".to_string(),
    }
}

/// Read a conformed-dimension value off a fact: the reported `severity`/`rule`
/// columns for those keys, `package` derived from the path, otherwise the
/// `dims_json` entry under the (namespaced) dimension key.
pub(crate) fn dim_value(f: &FactRow, dimension: &str) -> Option<String> {
    dim_value_cached(f, dimension, &mut DimsCache::default())
}

/// A fact's `dims_json`, parsed **at most once** and reused across that fact's
/// dimension lookups.
///
/// Without this, resolving N JSON-backed dimensions for one fact meant N full
/// `serde_json` parses of the same string, each allocating a map to read a
/// single key. `dims_key` does exactly that — once per promoted dim, over every
/// live fact, for every capture — which made `dim_value` 11.5% of on-CPU time
/// in the profile. Column- and spine-backed dims never touch the JSON at
/// all, so a cache that only materializes on first JSON-backed lookup costs
/// nothing on the cheap paths.
#[derive(Default)]
pub(crate) struct DimsCache(Option<Option<serde_json::Map<String, serde_json::Value>>>);

impl DimsCache {
    fn get(&mut self, f: &FactRow) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.0.get_or_insert_with(|| parse_dims(f)).as_ref()
    }
}

/// [`dim_value`] against a caller-owned [`DimsCache`], so a caller resolving
/// several dimensions for the SAME fact pays one parse instead of one per dim.
pub(crate) fn dim_value_cached(
    f: &FactRow,
    dimension: &str,
    dims: &mut DimsCache,
) -> Option<String> {
    match dimension {
        "oxplow.severity" => f.severity.clone(),
        "oxplow.rule" => f.rule.clone(),
        "oxplow.package" => {
            let path = f.path.as_deref().or(f.subject.as_deref())?;
            Some(package_of(path))
        }
        // Pseudo-dimensions off the capture/fact spine (not `dims_json`), so
        // `group_by` is uniform server-side: branch, the raw subject, and
        // the model (an `oxplow:oxplow/ai_model?name=<name>` subject → the bare id, else the dims_json
        // `oxplow.model`).
        "oxplow.branch" => f.branch.clone(),
        "subject" => f.subject.clone(),
        "oxplow.model" => match &f.subject {
            Some(s)
                if f.subject_kind.as_deref() == Some(oxplow_domain::uri::resources::AI_MODEL) =>
            {
                Some(
                    oxplow_domain::uri::build::id_of(s, oxplow_domain::uri::resources::AI_MODEL)
                        .unwrap_or_else(|_| s.clone()),
                )
            }
            _ => dims.get(f).and_then(|d| dim_from_map(d, "oxplow.model")),
        },
        // The capture spine: who/where a fact was measured.
        "oxplow.stream" => Some(f.stream_id.to_string()),
        "oxplow.thread" => f.thread_id.map(|v| v.to_string()),
        "oxplow.request" => f.request_id.map(|v| v.to_string()),
        "oxplow.vcs_rev" => f.closest_vcs_rev.clone(),
        key => dims
            .get(f)
            .and_then(|d| dim_from_map(d, key))
            .or_else(|| f.derived.get(key).cloned()),
    }
}

pub use oxplow_db::DerivedDimension;

fn is_derived_dim(db: &oxplow_db::Database, dimension: &str) -> bool {
    db.derived_dimensions().iter().any(|d| d.key == dimension)
}

/// Dimensions read off the capture spine (stream, thread, request, git
/// version). Sliceable on the fact path only: the cube never buckets by them,
/// because a capture's turn is linked to its request (and the request to its
/// tasks) after the cube may already have folded it.
pub(crate) const SPINE_DIMS: &[&str] = &[
    "oxplow.stream",
    "oxplow.thread",
    "oxplow.request",
    "oxplow.vcs_rev",
];

/// A dimension that reads outside a fact's own slice: the capture spine, and
/// the ones an extension's dataset answers.
pub(crate) fn is_spine_dim(db: &oxplow_db::Database, dimension: &str) -> bool {
    SPINE_DIMS.contains(&dimension) || is_derived_dim(db, dimension)
}

/// Whether a dimension resolves entirely from a [`FactSliceKey`] — i.e. from
/// `rule`, `severity`, or `dims_json` — rather than from a fact column outside
/// the slice key.
///
/// **Keep this in lockstep with [`dim_value_cached`]:** it is the negative image
/// of that match. Every arm there reading `path`, `subject`, `subject_kind`
/// or `branch` must be listed here, because a caller that gets `true` decides
/// the filter from the slice alone and never loads a fact. Getting it wrong
/// doesn't fail loudly — it silently changes which producers zero-fill. The
/// `every_pseudo_dimension_is_classified` test walks the arms and is what
/// actually holds the two together.
pub(crate) fn dim_is_slice_key(db: &oxplow_db::Database, dimension: &str) -> bool {
    !matches!(
        dimension,
        "oxplow.package" | "oxplow.branch" | "subject" | "oxplow.model"
    ) && !is_spine_dim(db, dimension)
}

/// [`dim_value_cached`] restricted to a slice key. Mirrors the arms
/// [`dim_is_slice_key`] admits; panicking arms are unreachable because callers
/// gate on `FactFilter::slice_key_only` first.
pub(crate) fn slice_dim_value(k: &FactSliceKey, dimension: &str) -> Option<String> {
    match dimension {
        "oxplow.severity" => k.severity.clone(),
        "oxplow.rule" => k.rule.clone(),
        key => parse_dims_str(k.dims_json.as_deref()).and_then(|d| dim_from_map(&d, key)),
    }
}

/// Parse a fact's open `dims_json` into its object map — once per lookup.
/// `None` when the fact carries no dims or the JSON isn't an object.
fn parse_dims(f: &FactRow) -> Option<serde_json::Map<String, serde_json::Value>> {
    parse_dims_str(f.dims_json.as_deref())
}

fn parse_dims_str(dims_json: Option<&str>) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::from_str(dims_json?).ok()? {
        serde_json::Value::Object(m) => Some(m),
        _ => None,
    }
}

/// A dimension value read from an already-parsed `dims_json` map (the long tail
/// not promoted to a column or a pseudo-dim).
fn dim_from_map(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    match map.get(key)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Combine the facts measured in one capture into a `(value, numerator,
/// denominator)` triple per `agg`. `facts` is non-empty.
fn aggregate_facts(facts: &[&FactRow], agg: Aggregation) -> (f64, Option<f64>, Option<f64>) {
    match agg {
        Aggregation::Count => (facts.len() as f64, None, None),
        Aggregation::Sum => (facts.iter().map(|f| f.value).sum(), None, None),
        Aggregation::Avg => {
            let sum: f64 = facts.iter().map(|f| f.value).sum();
            let count = facts.len() as f64;
            // Carry (Σvalues, count) as ratio components so the non-additive
            // cross-time collapse (Σn/Σd in `range_value`) yields the mean
            // across ALL facts — the V47 mean-across-closes measures
            // (cycle time, say) die to a den=0 → 0.0 otherwise.
            (sum / count, Some(sum), Some(count))
        }
        Aggregation::Min => (
            facts.iter().map(|f| f.value).fold(f64::INFINITY, f64::min),
            None,
            None,
        ),
        Aggregation::Max => (
            facts
                .iter()
                .map(|f| f.value)
                .fold(f64::NEG_INFINITY, f64::max),
            None,
            None,
        ),
        Aggregation::Last => (facts.last().map(|f| f.value).unwrap_or(0.0), None, None),
        Aggregation::Ratio => {
            let mut num = 0.0;
            let mut den = 0.0;
            for f in facts {
                if let (Some(n), Some(d)) = (f.numerator, f.denominator) {
                    num += n;
                    den += d;
                }
            }
            let value = if den != 0.0 { num / den } else { 0.0 };
            (value, Some(num), Some(den))
        }
    }
}

/// A RATIO cell that is 0/0 is NO DATA, not 0% — a coverage capture over zero
/// instrumented lines must not render the worst possible reading (
/// a ratio over nothing has no value). Every point-emit site skips
/// such a cell — the fact fold, `aggregate_series`, and the cube's serve arms
/// share this ONE predicate so they cannot drift.
///
/// The numerator is part of the test: a zero denominator with a
/// NON-zero numerator is a real numerator-only contribution, not an empty
/// cell. A two-legged append-only ratio is built that way on purpose — one
/// leg appends (num 0 / den spend) and the other (num spend / den 0), so
/// Σn/Σd over the measure is the share. Testing the denominator alone
/// matched the second leg exactly and dropped it, which pinned such a share
/// at 0% for every possible input.
///
/// Only `Ratio`: an `avg` cell's denominator is its fact count, which is
/// nonzero whenever there is anything to emit.
pub(crate) fn ratio_empty(
    agg: Aggregation,
    numerator: Option<f64>,
    denominator: Option<f64>,
) -> bool {
    matches!(agg, Aggregation::Ratio) && denominator == Some(0.0) && numerator.unwrap_or(0.0) == 0.0
}

/// The decomposable aggregate of a BUCKET of facts — the cube's stored cell.
/// It exists so a read can re-derive an aggregation by **merging cells**
/// instead of re-reading the facts: one `(capture × promoted dims)` cube answers
/// several specs that slice it differently, because every aggregation we serve
/// survives bucketing.
///
/// [`Self::project`] is the counterpart of [`aggregate_facts`] and **must agree
/// with it exactly** — that equivalence is the cube's whole license to exist, and
/// `cube_cells_reaggregate_to_the_same_value_as_the_raw_facts` pins it. Keep the
/// two functions edited together.
///
/// Deliberately NOT stored: anything holding the subject axis. A cell that could
/// answer `min_value >= 11` or `group_by = subject` would have to keep a bucket
/// per distinct value / subject — i.e. be the fact table again. Those reads stay
/// on the facts, by design (see `.context/metrics.md`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Cell {
    pub count: i64,
    pub sum: f64,
    /// `None` for an empty cell; the cube never stores one.
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Σnumerator / Σdenominator, accumulated ONLY from facts carrying BOTH.
    pub num: f64,
    pub den: f64,
}

impl Cell {
    /// Whether `agg` survives bucketing at all — the cube's precondition. `false`
    /// only for `last`, whose meaning depends on an ordering that merging
    /// destroys. A read on a non-decomposable aggregation must use the facts.
    pub fn decomposes(agg: Aggregation) -> bool {
        Self::default().project(agg).is_some()
    }

    /// The cell for a bucket of facts.
    pub fn of(facts: &[&FactRow]) -> Self {
        let mut cell = Self::default();
        for f in facts {
            cell.count += 1;
            cell.sum += f.value;
            cell.min = Some(cell.min.map_or(f.value, |m: f64| m.min(f.value)));
            cell.max = Some(cell.max.map_or(f.value, |m: f64| m.max(f.value)));
            // BOTH components or neither — `aggregate_facts` skips a fact with a
            // numerator but no denominator, so a naive Σnumerator would quietly
            // inflate every ratio that has one.
            if let (Some(n), Some(d)) = (f.numerator, f.denominator) {
                cell.num += n;
                cell.den += d;
            }
        }
        cell
    }

    /// Fold another bucket's cell in. Associative and commutative, so the read may
    /// merge the cube's buckets in any order.
    pub fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.sum += other.sum;
        self.min = match (self.min, other.min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.num += other.num;
        self.den += other.den;
    }

    /// The `(value, numerator, denominator)` triple for `agg` — exactly what
    /// [`aggregate_facts`] returns for the same facts. `None` when `agg` is not
    /// decomposable, which is the read's signal to fall back to the raw facts
    /// rather than guess.
    pub fn project(&self, agg: Aggregation) -> Option<(f64, Option<f64>, Option<f64>)> {
        Some(match agg {
            Aggregation::Count => (self.count as f64, None, None),
            Aggregation::Sum => (self.sum, None, None),
            Aggregation::Avg => {
                let count = self.count as f64;
                // Carry (Σvalues, count) so the cross-time Σn/Σd collapse means
                // the mean across ALL facts — mirrors `aggregate_facts`.
                (self.sum / count, Some(self.sum), Some(count))
            }
            // Empty-cell fallbacks mirror `aggregate_facts`' identity folds.
            Aggregation::Min => (self.min.unwrap_or(f64::INFINITY), None, None),
            Aggregation::Max => (self.max.unwrap_or(f64::NEG_INFINITY), None, None),
            Aggregation::Ratio => {
                let value = if self.den != 0.0 {
                    self.num / self.den
                } else {
                    0.0
                };
                (value, Some(self.num), Some(self.den))
            }
            // "The last fact in the capture" depends on an ordering that merging
            // destroys — there is no bucket-independent answer.
            Aggregation::Last => return None,
        })
    }
}

/// Aggregate facts into a time series: one [`SeriesPoint`] per capture (optionally
/// per capture × dimension value), aggregated across the subjects in that capture.
/// Facts are expected oldest-first (as the store returns them), so the series is
/// time-ascending without a re-sort. Facts failing `filter` are dropped; when
/// `group_by` is set, facts missing that dimension are dropped (they can't be
/// placed on an axis).
pub(crate) fn aggregate_series(
    facts: &[FactRow],
    agg: Aggregation,
    filter: &FactFilter,
    group_by: Option<&str>,
) -> Vec<SeriesPoint> {
    // Captures in first-seen (time-ascending) order; groups SORTED within a
    // capture — matching `tree_state_series` and the cube's BTreeMap buckets,
    // so a grouped cube-served read is identical to the fact-served one
    // including point ORDER (an order-sensitive consumer like
    // `range_value`'s `.last()` must land on the same point either way).
    let mut caps: Vec<i64> = Vec::new();
    let mut by_cap: HashMap<i64, BTreeMap<Option<String>, Vec<&FactRow>>> = HashMap::new();
    for f in facts {
        if !filter.matches(f) {
            continue;
        }
        let group = match group_by {
            Some(dim) => match dim_value(f, dim) {
                Some(g) => Some(g),
                None => continue, // can't place a fact missing the slice dim
            },
            None => None,
        };
        by_cap
            .entry(f.capture_id)
            .or_insert_with(|| {
                caps.push(f.capture_id);
                BTreeMap::new()
            })
            .entry(group)
            .or_default()
            .push(f);
    }

    let mut out: Vec<SeriesPoint> = Vec::new();
    for cap in caps {
        let Some(groups) = by_cap.remove(&cap) else {
            continue;
        };
        for (group, fs) in groups {
            let captured_at = fs[0].captured_at;
            let (value, numerator, denominator) = aggregate_facts(&fs, agg);
            // A zero-denominator ratio capture is no data, not 0%.
            if ratio_empty(agg, numerator, denominator) {
                continue;
            }
            out.push(SeriesPoint {
                capture_id: cap,
                captured_at,
                value,
                numerator,
                denominator,
                group,
                // One capture → one branch/provenance/version/source; take the bucket's.
                branch: fs[0].branch.clone(),
                provenance: Some(fs[0].provenance.clone()),
                vcs_rev: fs[0].closest_vcs_rev.clone(),
                source: Some(fs[0].source.clone()),
            });
        }
    }
    out
}

/// Which earlier captures a reading capture may fold in — the ancestry rule,
/// as a PURE lookup so the fold stays unit-testable and never shells out
/// to git per capture per read. A git-backed resolver populates it once per read
/// (cached); the fold only asks.
///
/// # The rule
///
/// ```text
/// visible(C, R)  iff  C.captured_at <= R.captured_at  AND (
///       C.branch == R.branch                      // own history, incl. uncommitted
///    OR is_ancestor_or_equal(effective_commit(C), base_commit(R))
/// )
/// ```
///
/// - **`effective_commit(C)`** — *the first commit that CONTAINS C's tested code*:
///   the commit of the next same-branch snapshot at-or-after C that has one. A
///   dirty run's code lands in the next commit. `None` when never committed
///   (abandoned work) ⇒ C is its own branch's business only.
/// - **`base_commit(R)`** — the closest ANCESTOR commit at-or-before R; R's code is
///   `base_commit(R) + delta`. This is exactly what `closest_vcs_rev` records
///   (HEAD at record time, or the snapshot's own commit when exact).
///
/// # Resolution is as-of-R, and that makes it IMMUTABLE
///
/// `effective` carries the absorbing commit's own timestamp, and [`Self::sees`]
/// treats C as visible when that commit is YOUNGER than R: work not yet absorbed
/// when R ran was plausibly still sitting (uncommitted) in the very worktree R
/// read — a stream is one worktree, and dirty state rides across checkouts. The
/// payoff is determinism: a new commit changes no existing `(C, R)` answer, only
/// future readers' — so the cube's frozen seeds can never diverge from a fresh
/// fact-path read, and no invalidate-on-commit machinery is needed.
///
/// # Why not plain commit ancestry (the original rule — DISPROVEN)
///
/// 100% of test captures are dirty, and a dirty run on a branch stamps
/// `closest_vcs_rev` to the **fork point**, which is on main. Ancestry on that
/// keeps the branch's results visible from main — the very bug being fixed. This
/// rule anchors a dirty run to the commit that **absorbed** it, not the one it
/// **branched from**, which separates them. It also gives the semantic this always
/// wanted for free: once a branch merges, its commits become ancestors of main and
/// its results correctly *become* visible.
///
/// # Degrading
///
/// Unknown capture, unresolvable branch (deleted after merge), no commit anywhere ⇒
/// **visible**. That is today's branch-blind behavior, so an unresolvable ancestry
/// is never a regression and never silently stricter than before.
#[derive(Debug, Clone, Default)]
pub struct Visibility {
    /// capture_id → (the first commit containing that capture's code, that
    /// commit's own timestamp — when the absorption became true).
    pub effective: HashMap<i64, (String, Timestamp)>,
    /// capture_id → the closest ancestor commit at-or-before that capture.
    pub base: HashMap<i64, String>,
    /// Ancestry among the anchors, shared by every read (one compact copy,
    /// never a per-read one). A pair it can't answer (commit gone, repo
    /// unreadable) must degrade to VISIBLE, so it is distinct from `false`.
    pub ancestry: std::sync::Arc<oxplow_domain::vcs::Ancestry>,
}

impl Visibility {
    /// Fold everything into everything — the earlier behavior, and the fallback
    /// whenever ancestry can't be resolved.
    pub fn blind() -> Self {
        Self::default()
    }

    /// Whether `c`'s facts may contribute to the state read at `r`.
    pub fn sees(&self, c: &MetricCapture, r: &MetricCapture) -> bool {
        // A branch's own history is always its own — including uncommitted work,
        // which is exactly what has no commit to be placed by.
        if c.branch == r.branch {
            return true;
        }
        let (Some((ec, absorbed_at)), Some(br)) = (self.effective.get(&c.id), self.base.get(&r.id))
        else {
            // Nothing to reason with ⇒ behave as before (visible). Never invent
            // strictness from missing data.
            return true;
        };
        // Absorbed AFTER r ran ⇒ the work was plausibly still sitting dirty in
        // the worktree r read — visible, and permanently so (as-of-R keeps every
        // resolved answer immutable; see the type docs).
        if *absorbed_at > r.captured_at {
            return true;
        }
        if ec == br {
            return true;
        }
        // Unanswered pair = the resolver couldn't say ⇒ visible, never stricter.
        self.ancestry.is_ancestor_or_equal(ec, br).unwrap_or(true)
    }
}

/// The fold's live tree: `(producer, subject_key)` → the facts that subject
/// currently contributes.
type Tree<'a> = HashMap<(String, String), Vec<&'a FactRow>>;

/// The state key for a fact with no path/subject — an agent-asserted repo scalar
/// (`oxplow.metric.record` with no subject). Not a real path, so it can never collide with
/// one (paths are never empty and never contain a NUL).
pub(crate) const SCALAR_SUBJECT: &str = "\u{0}repo-scalar";

/// The path a fact is folded under, or `None` when it carries no location at all
/// (a repo-scalar assertion).
pub(crate) fn repo_scalar_key(f: &FactRow) -> Option<&str> {
    f.path.as_deref().or(f.subject.as_deref())
}

/// The state key a fact folds under for `scope` — and it MUST match the
/// scope's EVICTION key (the restated set), or a fact legally carrying both
/// identities (`subject` + `path`) is inserted under one and evicted by
/// the other, accumulating forever on every path that folds it.
/// `None` = a repo-scalar assertion (no identity at all), same under either
/// preference order.
pub(crate) fn fold_key(scope: CaptureScope, f: &FactRow) -> Option<&str> {
    match scope {
        // Per-subject restates the subjects it executed — the subject IS the
        // identity; a path is just its location.
        CaptureScope::PerSubject => f.subject.as_deref().or(f.path.as_deref()),
        // Per-path restates scanned paths. Complete never folds state, but a
        // fourth scope must decide here rather than inherit.
        CaptureScope::PerPath | CaptureScope::Complete => repo_scalar_key(f),
    }
}

/// The trend for a **partial-scope** measure: the repo-wide value **as of each
/// capture** (V54).
///
/// A partial capture restates only what it scanned/ran, so [`aggregate_series`]
/// (one point per capture, over that capture's own facts) would plot *delta-sized*
/// values — "8 files' worth of unsafe blocks" — not the repo. Instead we replay the
/// captures oldest-first, keeping the folded state per `(stream, branch)`: at each
/// capture, **evict every key it restated** (scoped to that capture's producer)
/// and **insert whatever facts it emitted**, then aggregate that partition's live
/// state into the point.
///
/// This is the same fold `latest_tree_facts` does in SQL, run incrementally so each
/// capture yields a point. It falls out of it that:
/// - a file whose count dropped to 0 emits no fact ⇒ evicted, nothing re-inserted;
/// - a **deleted** path is in `scanned` (a deletion IS a scan result) ⇒ evicted;
/// - symbol-grained / many-facts-per-path measures are replaced *wholesale per file*.
///
/// `captures` must be oldest-first and **include empty captures** (a scan that found
/// nothing still restates its paths). `scanned` maps capture_id → the paths it
/// restated.
///
/// Cost is O(captures × live facts) — the aggregate is recomputed per point. That's
/// fine for a chart read; the HEADLINE never comes through here (it's the last point
/// of this series, or the single-shot SQL fold), so the hot path stays cheap.
/// The read-side parameters of one partial-scope fold — grouped so
/// [`tree_state_series`]' signature stays a readable set of inputs as they
/// accrete (visibility arrived with, scope with).
pub(crate) struct FoldRead<'a> {
    pub agg: Aggregation,
    pub filter: &'a FactFilter,
    pub group_by: Option<&'a str>,
    pub visibility: &'a Visibility,
    pub scope: CaptureScope,
}

pub(crate) fn tree_state_series(
    captures: &[MetricCapture],
    facts: &[FactRow],
    scanned: &HashMap<i64, Vec<String>>,
    read: &FoldRead<'_>,
) -> Vec<SeriesPoint> {
    let FoldRead {
        agg,
        filter,
        group_by,
        visibility,
        scope,
    } = *read;
    let mut by_capture: HashMap<i64, Vec<&FactRow>> = HashMap::new();
    // Captures that asserted a PATH-LESS repo scalar — from the UNFILTERED
    // facts, deliberately. Every eviction set is filter-independent (scanned
    // paths, executed subjects — and this one): a newer assertion supersedes
    // the older no matter which spec's page reads the fold. Deciding it from
    // the filtered list let an error-filtered spec keep a superseded error
    // assertion alive forever — and diverge from the cube, whose durable live
    // state is filter-agnostic by design (review).
    let mut scalar_asserted: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for f in facts {
        if fold_key(scope, f).is_none() {
            scalar_asserted.insert(f.capture_id);
        }
        if !filter.matches(f) {
            continue;
        }
        by_capture.entry(f.capture_id).or_default().push(f);
    }

    /// Apply one capture to a tree: evict what it restated, insert what it emitted.
    /// The fold's step, factored out so the SEED below replays through the exact
    /// same code as the incremental path.
    fn apply<'a>(
        tree: &mut Tree<'a>,
        c: &MetricCapture,
        scanned: &HashMap<i64, Vec<String>>,
        by_capture: &HashMap<i64, Vec<&'a FactRow>>,
        scalar_asserted: &std::collections::HashSet<i64>,
        scope: CaptureScope,
    ) {
        for path in scanned.get(&c.id).into_iter().flatten() {
            tree.remove(&(c.producer.clone(), path.clone()));
        }
        // A capture may also carry PATH-LESS facts — an agent-asserted repo scalar
        // (`oxplow.metric.record` with no subject). Those aren't tree facts: no path means the
        // per-path fold can't place or supersede them, so they keep the plain
        // "latest assertion per producer wins" rule. Emitting one restates it —
        // judged on the capture's UNFILTERED facts, like every other eviction.
        if scalar_asserted.contains(&c.id) {
            tree.remove(&(c.producer.clone(), SCALAR_SUBJECT.to_string()));
        }
        for f in by_capture.get(&c.id).into_iter().flatten() {
            let key = fold_key(scope, f).unwrap_or(SCALAR_SUBJECT).to_string();
            tree.entry((c.producer.clone(), key)).or_default().push(*f);
        }
    }

    // The live tree, per (STREAM, BRANCH).
    //
    // Stream, because a stream is a WORKTREE and the fold reconstructs one
    // worktree's tree — two worktrees running the same gauge share
    // `(producer, path)` keys, so a stream-blind state lets one worktree's capture
    // evict the other's paths and yields a point belonging to neither.
    //
    // Branch, because a capture may only fold in what its own code state descends
    // from. One branch-blind state lets a feature branch's failure land on
    // a point labelled `main` whenever main didn't re-run that test.
    let mut state: HashMap<(i64, Option<String>), Tree<'_>> = HashMap::new();
    let mut out: Vec<SeriesPoint> = Vec::new();

    for c in captures {
        let key = (c.stream_id, c.branch.clone());
        // A branch INHERITS its parent's pre-fork history rather than starting
        // empty — else every new branch reads as a collapsed suite (only what it
        // re-ran). Seeded once, by replaying everything visible from this branch's
        // first capture; its own captures then fold in incrementally.
        //
        // Known limitation: merging main INTO a feature branch mid-work does not
        // retroactively re-inherit main's post-fork results — the seed is computed
        // once. A rebuild picks them up.
        if !state.contains_key(&key) {
            let mut seeded: Tree<'_> = HashMap::new();
            for earlier in captures {
                if earlier.id == c.id {
                    continue;
                }
                if (earlier.captured_at, earlier.id) >= (c.captured_at, c.id) {
                    break;
                }
                if earlier.stream_id == c.stream_id && visibility.sees(earlier, c) {
                    apply(
                        &mut seeded,
                        earlier,
                        scanned,
                        &by_capture,
                        &scalar_asserted,
                        scope,
                    );
                }
            }
            state.insert(key.clone(), seeded);
        }
        let tree = state.get_mut(&key).expect("seeded above");
        apply(tree, c, scanned, &by_capture, &scalar_asserted, scope);

        // This capture's OWN (worktree, branch) tree — an unscoped read replays
        // every stream's captures into one timeline, but each point is still
        // exactly one worktree's state on one branch.
        let live: Vec<&FactRow> = tree.values().flatten().copied().collect();
        let point = |value: f64, numerator, denominator, group| SeriesPoint {
            capture_id: c.id,
            captured_at: c.captured_at,
            value,
            numerator,
            denominator,
            group,
            branch: c.branch.clone(),
            provenance: Some(c.provenance.clone()),
            vcs_rev: c.closest_vcs_rev.clone(),
            source: Some(c.source.clone()),
        };

        match group_by {
            None => {
                let (value, numerator, denominator) = if live.is_empty() {
                    (0.0, None, None)
                } else {
                    aggregate_facts(&live, agg)
                };
                // A live-but-zero-denominator ratio is no data, not 0%.
                if live.is_empty() || !ratio_empty(agg, numerator, denominator) {
                    out.push(point(value, numerator, denominator, None));
                }
            }
            Some(dim) => {
                // Group the LIVE tree (not the capture's own facts) so each group's
                // point is its repo-wide value at this moment.
                let mut buckets: BTreeMap<String, Vec<&FactRow>> = BTreeMap::new();
                for f in &live {
                    let Some(key) = dim_value(f, dim) else {
                        continue;
                    };
                    buckets.entry(key).or_default().push(f);
                }
                for (key, fs) in buckets {
                    let (value, numerator, denominator) = aggregate_facts(&fs, agg);
                    if !ratio_empty(agg, numerator, denominator) {
                        out.push(point(value, numerator, denominator, Some(key)));
                    }
                }
            }
        }
    }
    out
}

/// Splice value-0 points into `points` for every capture in `caps` that produced
/// none — the pure half of [`MetricEngine::zero_fill`], factored out so the CUBE
/// path applies the identical rule instead of reimplementing it (a second
/// copy is a second thing to drift).
///
/// Only count/sum have a meaningful zero (avg/min/max/last/ratio of nothing is
/// undefined → left sparse), and only ungrouped series fill (an empty capture
/// carries no group values). `caps` is the filter-narrowed producers' captures;
/// a stream-scoped read only fills from THAT stream — another worktree's zero-hit
/// scan is not this timeline's zero.
pub(crate) fn splice_zero_points(
    mut points: Vec<SeriesPoint>,
    caps: &[MetricCapture],
    agg: Aggregation,
    group_by: Option<&str>,
    stream: Option<i64>,
) -> Vec<SeriesPoint> {
    if group_by.is_some() || !matches!(agg, Aggregation::Count | Aggregation::Sum) {
        return points;
    }
    let have: std::collections::HashSet<i64> = points.iter().map(|p| p.capture_id).collect();
    for c in caps {
        if stream.is_some_and(|s| c.stream_id != s) {
            continue;
        }
        if !have.contains(&c.id) {
            points.push(SeriesPoint {
                capture_id: c.id,
                captured_at: c.captured_at,
                value: 0.0,
                numerator: None,
                denominator: None,
                group: None,
                branch: c.branch.clone(),
                provenance: Some(c.provenance.clone()),
                vcs_rev: c.closest_vcs_rev.clone(),
                source: Some(c.source.clone()),
            });
        }
    }
    points.sort_by(|a, b| {
        a.captured_at
            .cmp(&b.captured_at)
            .then(a.capture_id.cmp(&b.capture_id))
    });
    points
}

/// A time series as one in-range number, by its measure's [`Fold`]. `None`
/// for an empty series, a fold of `none`, or a ratio whose Σdenominator is 0.
///
/// A `per-path` measure needs no new arm here: [`tree_state_series`] already makes
/// every point the repo-wide value as of that capture, so `last` IS the
/// current repo total.
pub(crate) fn range_value(series: &[SeriesPoint], how: Fold) -> Option<f64> {
    fold(series, how).map(|f| f.value)
}

/// The CURRENT capture per (stream, producer): the newest capture in the union
/// of the kept facts' captures and the producers' capture rows (which include
/// EMPTY zero-hit captures — so a scan that found nothing empties the rollup
/// rather than leaving the previous scan's values standing). A stream is
/// a worktree and a producer is one scan kind, so "the latest scan" is per
/// (stream, producer) — a measure fed by several gauges keeps each gauge's
/// latest capture.
pub(crate) fn current_capture_ids(
    kept: &[FactRow],
    captures: &[MetricCapture],
) -> std::collections::HashSet<i64> {
    fn consider(
        best: &mut HashMap<(i64, String), (Timestamp, i64)>,
        stream: i64,
        producer: &str,
        at: Timestamp,
        id: i64,
    ) {
        let candidate = (at, id);
        best.entry((stream, producer.to_string()))
            .and_modify(|cur| {
                if *cur < candidate {
                    *cur = candidate;
                }
            })
            .or_insert(candidate);
    }
    let mut best: HashMap<(i64, String), (Timestamp, i64)> = HashMap::new();
    for f in kept {
        consider(
            &mut best,
            f.stream_id,
            &f.producer,
            f.captured_at,
            f.capture_id,
        );
    }
    for c in captures {
        consider(&mut best, c.stream_id, &c.producer, c.captured_at, c.id);
    }
    best.values().map(|&(_, id)| id).collect()
}

/// Memoized FACT-FALLBACK series, valid only for one `(max capture,
/// epoch)` generation of a measure.
///
/// The cube path already has its own cache; this covers the reads that
/// BYPASS the cube — `min_value`/`max_value` threshold specs
/// (`oxplow.high_complexity_fns`, `oxplow.long_functions`) and off-cube slices —
/// which re-fold the measure's whole fact history on every call. With N metric
/// views refreshing off one event that was N full folds; now it is one.
///
/// Keyed per MEASURE so the token is per-measure too: a token export advances
/// `oxplow.tokens` only, and must not evict a complexity series it cannot affect
/// (the flaw a global-version key would have had).
/// `((capture count, newest capture id) over the measure's producers, cube epoch)`
/// — the generation an entry was built under. See `capture_token_for_producers`
/// for why this is capture-scoped rather than fact-scoped.
type FoldToken = ((i64, Option<i64>), i64);

#[derive(Default)]
struct FoldMemo {
    /// The generation this entry set was built under. Any change drops the
    /// measure's entries.
    token: HashMap<i64, FoldToken>,
    /// `measure_id -> read-shape key -> the UNWINDOWED series`. Unwindowed so
    /// every window over the same read shares one entry (windowing is a cheap
    /// post-filter).
    entries: HashMap<i64, HashMap<String, Arc<Vec<SeriesPoint>>>>,
}

impl FoldMemo {
    fn get(&self, measure_id: i64, shape: &str, token: FoldToken) -> Option<Arc<Vec<SeriesPoint>>> {
        if self.token.get(&measure_id) != Some(&token) {
            return None;
        }
        self.entries.get(&measure_id)?.get(shape).cloned()
    }

    fn put(
        &mut self,
        measure_id: i64,
        shape: String,
        token: FoldToken,
        points: Arc<Vec<SeriesPoint>>,
    ) {
        // A moved token means every read shape for this measure is stale — its
        // facts changed. Scoped to the measure: another measure's entries (and
        // the fold they cost) survive, which is the whole point of a per-measure
        // token rather than a global one.
        if self.token.get(&measure_id) != Some(&token) {
            self.token.insert(measure_id, token);
            self.entries.remove(&measure_id);
        }
        self.entries
            .entry(measure_id)
            .or_default()
            .insert(shape, points);
    }
}

/// Why there is no spec for metric `key`, given whether the catalog lists
/// it ([`oxplow_db::fact_store::catalog_enabled_tx`]): a metric has a spec
/// only while it's on, so a listed one is "off — how to turn it on";
/// anything else isn't a metric. Every read and write of a metric by key
/// says this.
pub fn missing_metric(key: &str, listed: Option<bool>) -> String {
    match listed {
        Some(_) => format!(
            "`{key}` is off in this project — turn it on with `oxplow.config.set` on `metrics` \
             (add `- use: {key}`)"
        ),
        None => format!("no metric `{key}` (see v_metric_spec)"),
    }
}

/// The engine over a fact store: fetches the right facts and applies the pure
/// aggregation. A metric's facts are fetched by its `source_measure`.
#[derive(Clone)]
pub struct MetricEngine {
    facts: SqliteFactStore,
    fold_memo: Arc<Mutex<FoldMemo>>,
    /// The ancestry resolver for the partial fold's cross-branch rule.
    /// `None` (tests, callers without a repo) ⇒ [`Visibility::blind`]
    /// — earlier behavior, never an error.
    visibility: Option<std::sync::Arc<crate::metric_visibility::VisibilityResolver>>,
    /// Entity metrics and derived dimensions read through the semantic layer.
    layer: crate::sql_gateway::SqlGateway,
}

impl MetricEngine {
    pub fn new(facts: SqliteFactStore) -> Self {
        Self {
            layer: crate::sql_gateway::SqlGateway::new(facts.database()),
            facts,
            fold_memo: Arc::new(Mutex::new(FoldMemo::default())),
            visibility: None,
        }
    }

    /// Read entity metrics and derived dimensions through `layer`: the app's
    /// gateway, which speaks the extensions' datasets (the default one speaks
    /// core's only).
    pub fn with_layer(mut self, layer: crate::sql_gateway::SqlGateway) -> Self {
        self.layer = layer;
        self
    }

    /// Attach the ancestry resolver. **The cube's builder must get the same
    /// treatment** (`MetricCubeBuilder::with_visibility`) — one side resolved
    /// with the other blind is how the cube silently diverges from the facts.
    pub fn with_visibility(
        mut self,
        resolver: std::sync::Arc<crate::metric_visibility::VisibilityResolver>,
    ) -> Self {
        self.visibility = Some(resolver);
        self
    }

    /// The time series for a measure under an aggregation + filter, optionally
    /// sliced by a conformed dimension. Empty when the measure is unknown.
    /// Count/sum series are ZERO-FILLED from the producers' captures:
    /// a scan that found nothing writes an EMPTY capture, and the fill turns it
    /// into an explicit value-0 point so the metric drops back to zero.
    pub async fn series(
        &self,
        measure_key: &str,
        agg: Aggregation,
        filter: &FactFilter,
        group_by: Option<&str>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        self.series_in_stream(measure_key, agg, filter, group_by, None, None)
            .await
    }

    /// [`Self::series`] scoped to one stream (worktree) — per-worktree scans
    /// don't interleave into one timeline (the series sibling of the
    /// rollup scoping). `None` reads across all streams. `window` bounds the
    /// series to a `captured_at` range; `None` reads the whole history.
    pub async fn series_in_stream(
        &self,
        measure_key: &str,
        agg: Aggregation,
        filter: &FactFilter,
        group_by: Option<&str>,
        stream: Option<i64>,
        window: Option<TimeWindow>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        for key in group_by
            .into_iter()
            .chain(filter.dim_eq.as_ref().map(|(k, _)| k.as_str()))
        {
            if let Some(problem) = self.bare_dimension(key).await? {
                return Err(DomainError::Invalid(problem));
            }
        }
        let Some(measure) = self.facts.get_measure(measure_key).await? else {
            return Ok(Vec::new());
        };
        let scope = parse_capture_scope(measure_key, &measure.capture_scope)?;

        // The aggregate cube: a GROUP BY over a few hundred PRE-FOLDED
        // rows instead of a replay over every fact. It answers only the reads it
        // can answer exactly and returns `None` for the rest, which fall through
        // to the code below — the base facts answer everything, so this is a
        // navigator, never a gate. Deliberately BEFORE the fact load: that load
        // (and the producer scan under it) IS the cost being removed.
        if let Some(points) = crate::metric_cube::cube_series(
            &self.facts,
            &measure,
            scope,
            agg,
            filter,
            group_by,
            stream,
            window,
        )
        .await?
        {
            return Ok(points);
        }

        // --- fact fallback: the read the cube could not answer ---
        // This is the expensive path (a full re-fold of the measure's history)
        // and it has no cube cache, so memoize the UNWINDOWED series per
        // (measure, read-shape) for one `(max capture, epoch)` generation. N
        // metric views refreshing off one event now cost ONE fold, not N.
        // The token is CAPTURE-scoped over the measure's producers, not
        // fact-scoped: a rescan that finds a file clean emits no fact and
        // supersedes the old count with 0, so a `MAX(fact.capture_id)`
        // token would never move while the series changed — caught by
        // `rescanning_a_fixed_file_supersedes_its_facts_and_drops_the_metric_to_zero`.
        //
        // An EMPTY producer set means the fold derives its capture axis some other
        // way (the `oxplow.lint_hit` clean-analyzer seed), which this token can't
        // track — so don't memoize at all rather than risk serving a stale series.
        // Nor can it track what a spine or derived dimension reads (a request
        // linked to a task after its capture), so a read by one isn't either.
        let producers = self.facts.producers_for_measure(measure.id).await?;
        let db = self.facts.database();
        let by_spine = group_by
            .into_iter()
            .chain(filter.dim_eq.as_ref().map(|(k, _)| k.as_str()))
            .any(|key| is_spine_dim(&db, key));
        let memo_key = if producers.is_empty() || by_spine {
            None
        } else {
            let shape = format!("{agg:?}|{filter:?}|{group_by:?}|{stream:?}");
            let token = (
                self.facts.capture_token_for_producers(producers).await?,
                self.facts.cube_epoch().await?,
            );
            Some((shape, token))
        };
        if let Some((shape, token)) = &memo_key {
            if let Some(hit) = {
                let memo = self.fold_memo.lock().unwrap_or_else(|e| e.into_inner());
                memo.get(measure.id, shape, *token)
            } {
                return Ok(apply_window(hit.as_ref().clone(), window));
            }
        }

        let points = self
            .fold_series(&measure, measure_key, scope, agg, filter, group_by, stream)
            .await?;
        if let Some((shape, token)) = memo_key {
            self.fold_memo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(measure.id, shape, token, Arc::new(points.clone()));
        }
        Ok(apply_window(points, window))
    }

    /// The fact-path series (UNWINDOWED) — the fold the cube could not serve.
    /// Split out of [`Self::series_in_stream`] so its result can be memoized.
    #[allow(clippy::too_many_arguments)]
    async fn fold_series(
        &self,
        measure: &Measure,
        measure_key: &str,
        scope: CaptureScope,
        agg: Aggregation,
        filter: &FactFilter,
        group_by: Option<&str>,
        stream: Option<i64>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        // A trend legitimately reads the measure's history (one point per
        // capture) — but stream-bounded SQL-side, never loaded whole
        // then filtered in Rust.
        let mut facts: Vec<FactRow> = match stream {
            Some(s) => {
                self.facts
                    .facts_for_measure_in_stream(measure.id, s)
                    .await?
            }
            None => self.facts.facts_for_measure(measure.id).await?,
        };
        self.stamp_derived(&mut facts).await;

        // The producers whose scans emit this metric's slice — derived from the
        // facts that (ever) matched the filter, so an unrelated producer's
        // captures never inject zero points.
        let mut producers: std::collections::BTreeSet<String> = facts
            .iter()
            .filter(|f| filter.matches(f))
            .map(|f| f.producer.clone())
            .collect();
        // Chicken-and-egg for the analysis measure: an analyzer that
        // has been CLEAN since day one has zero lint_hit facts, so the
        // fact-derived set is empty and its "ran, found nothing" captures
        // could never zero-fill — `oxplow.analysis.*` read blank forever
        // instead of 0. Analyzer names are dynamic (clippy/eslint/…), but
        // their report-tier captures all carry `source = 'analysis-report'`,
        // so seed from those. Measure-keyed on purpose — no other built-in
        // measure has a "clean forever" empty-capture semantics to surface.
        if producers.is_empty() && measure_key == "oxplow.lint_hit" {
            producers.extend(
                self.facts
                    .producers_for_capture_source("analysis-report")
                    .await?,
            );
        }

        // A PARTIAL-capture measure's captures each speak for only part of the
        // population — a `per-path` tree gauge's snapshot delta, or a `per-subject`
        // test run's executed cases. One point per capture would plot "the files in
        // that commit" / "the tests in that run", not the repo. Replay them into a
        // running state instead. The two differ only in WHAT a capture
        // restates: the snapshot's file rows, or the capture's own subjects.
        //
        // Zero-fill is deliberately NOT applied: an empty capture restated nothing, so
        // it means "nothing changed", not "the repo is zero" — zero-filling would yank
        // the headline to 0.
        if scope.is_partial() {
            let captures = self
                .facts
                .captures_for_producers(producers.into_iter().collect(), stream)
                .await?;
            let restated = match scope {
                CaptureScope::PerPath => self.scanned_paths(&captures).await?,
                // A test run restates exactly the cases it executed.
                CaptureScope::PerSubject => {
                    let mut m: HashMap<i64, Vec<String>> = HashMap::new();
                    for f in &facts {
                        // The scope's fold key, not subject alone — the
                        // eviction set must match the insertion key.
                        if let Some(s) = fold_key(scope, f) {
                            m.entry(f.capture_id).or_default().push(s.to_string());
                        }
                    }
                    m
                }
                // Unreachable — this whole branch is guarded by `is_partial()`
                // above. Listed (not wildcarded) so a future fourth scope must
                // decide its restated set here, at compile time.
                CaptureScope::Complete => HashMap::new(),
            };
            let visibility = match &self.visibility {
                Some(resolver) => resolver.for_captures(&captures).await,
                None => Visibility::blind(),
            };
            // Partial (per-path/per-subject) folds the whole history: the value
            // at capture N depends on every prior capture, so this cannot be
            // bounded by a window. The caller memoizes and windows the result.
            return Ok(tree_state_series(
                &captures,
                &facts,
                &restated,
                &FoldRead {
                    agg,
                    filter,
                    group_by,
                    visibility: &visibility,
                    scope,
                },
            ));
        }

        let points = aggregate_series(&facts, agg, filter, group_by);
        self.zero_fill(points, producers, agg, group_by, stream)
            .await
    }

    /// `capture_id → the paths that capture restated` (its snapshot's file rows,
    /// deletion tombstones included). The scanned set for the per-path fold.
    async fn scanned_paths(
        &self,
        captures: &[MetricCapture],
    ) -> Result<HashMap<i64, Vec<String>>, DomainError> {
        let ids: Vec<i64> = captures.iter().map(|c| c.id).collect();
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        for (capture_id, path) in self.facts.scanned_paths_for_captures(ids).await? {
            out.entry(capture_id).or_default().push(path);
        }
        Ok(out)
    }

    /// Splice value-0 points into `points` for every capture of `producers`
    /// that produced none (the empty "scanned, found nothing" record).
    /// Only count/sum aggregations have a meaningful zero (avg/min/max/last/
    /// ratio of nothing is undefined → left sparse), and only ungrouped series
    /// are filled (an empty capture carries no group values). A stream-scoped
    /// series only fills from THAT stream's captures — another worktree's
    /// zero-hit scan is not this timeline's zero.
    async fn zero_fill(
        &self,
        points: Vec<SeriesPoint>,
        producers: std::collections::BTreeSet<String>,
        agg: Aggregation,
        group_by: Option<&str>,
        stream: Option<i64>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        if group_by.is_some()
            || !matches!(agg, Aggregation::Count | Aggregation::Sum)
            || producers.is_empty()
        {
            return Ok(points);
        }
        let caps = self
            .facts
            .captures_for_producers(producers.into_iter().collect(), stream)
            .await?;
        Ok(splice_zero_points(points, &caps, agg, group_by, stream))
    }

    /// The facts a point-in-time read (findings) should consider, per the
    /// measure's `capture_scope`. For `per-path` this is the SQL tree fold — the
    /// latest capture per (producer, path) — so the read sees the whole repo, not
    /// the last commit's files. For `complete` it's the measure's facts as before.
    async fn scoped_facts(
        &self,
        measure: &oxplow_db::Measure,
        stream: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        // Exhaustive on purpose (review): scope conflation is the V54
        // bug class, and every scope picks a DIFFERENT fold — a wildcard arm
        // would let a future fourth scope compile clean and silently read as
        // whichever default it fell into.
        let mut facts = match parse_capture_scope(&measure.key, &measure.capture_scope)? {
            scope @ (CaptureScope::PerSubject | CaptureScope::PerPath) => {
                self.partial_state_facts(measure, scope, stream).await?
            }
            CaptureScope::Complete => self
                .facts
                .facts_for_measure(measure.id)
                .await?
                .into_iter()
                .filter(|f| stream.is_none_or(|s| f.stream_id == s))
                .collect(),
        };
        self.stamp_derived(&mut facts).await;
        Ok(facts)
    }

    /// Give each fact its value on every derived dimension (an extension's
    /// `from:` dimension), asking each dimension's dataset once for the keys
    /// the facts carry. A dataset that can't be read (its extension is off)
    /// leaves its dimension absent: the facts have no value on it, and
    /// nothing fails.
    pub(crate) async fn stamp_derived(&self, facts: &mut [FactRow]) {
        for dim in self.facts.database().derived_dimensions() {
            let key_of = |f: &FactRow| -> Option<i64> {
                match dim.by.as_str() {
                    "request_id" => f.request_id,
                    "thread_id" => f.thread_id,
                    "turn_id" => f.turn_id,
                    "stream_id" => Some(f.stream_id),
                    _ => None,
                }
            };
            let keys: std::collections::BTreeSet<i64> = facts.iter().filter_map(key_of).collect();
            if keys.is_empty() {
                continue;
            }
            let order = dim
                .order
                .as_deref()
                .map(|o| format!(" ORDER BY {o}"))
                .unwrap_or_default();
            // The first value of each key, in the dimension's order: a row a
            // key, so as many keys at once as a query gives rows.
            let cap = oxplow_db::semantic_layer::MAX_ROW_LIMIT;
            let keys: Vec<i64> = keys.into_iter().collect();
            let mut rows = Vec::new();
            for keys in keys.chunks(cap) {
                let list = keys.iter().map(i64::to_string).collect::<Vec<_>>();
                let sql = format!(
                    "SELECT k, v FROM (
                       SELECT {by} AS k, {value} AS v,
                              row_number() OVER (PARTITION BY {by}{order}) AS n
                         FROM {dataset} WHERE {by} IN ({list}) AND {value} IS NOT NULL)
                      WHERE n = 1",
                    by = dim.by,
                    value = dim.value,
                    dataset = dim.dataset,
                    list = list.join(", "),
                );
                if let Ok(read) = self.layer.query_sql(&sql, Vec::new(), Some(cap)).await {
                    rows.extend(read.rows);
                }
            }
            let mut values: HashMap<i64, String> = HashMap::new();
            for row in rows {
                let [oxplow_db::SqlCell::Int(k), v] = &row[..] else {
                    continue;
                };
                let v = match v {
                    oxplow_db::SqlCell::Text(t) => t.clone(),
                    oxplow_db::SqlCell::Int(i) => i.to_string(),
                    oxplow_db::SqlCell::Real(r) => r.to_string(),
                    oxplow_db::SqlCell::Bool(b) => b.to_string(),
                    oxplow_db::SqlCell::Null(()) => continue,
                };
                values.entry(*k).or_insert(v);
            }
            for f in facts.iter_mut() {
                if let Some(v) = key_of(f).and_then(|k| values.get(&k)) {
                    f.derived.insert(dim.key.clone(), v.clone());
                }
            }
        }
    }

    /// The CURRENT state of a partial-scope measure: per stream, the newest
    /// capture's `(stream, BRANCH)` partition — exactly the state the series'
    /// last point describes, so the headline and its own breakdown/drill-in
    /// can never disagree (closing the gap for
    /// point-in-time reads).
    ///
    /// Served from the cube's durable live state when the watermark covers the
    /// stream's newest capture — that state is visibility-SEEDED (a branch
    /// inherits its pre-fork history) and branch-partitioned, and reading it
    /// is cheaper than the SQL window fold it replaces. A stream the cube
    /// hasn't caught up with falls back to the branch-BLIND SQL fold — the
    /// earlier approximation, held only for the seconds the cube lags.
    ///
    /// Unscoped reads UNION each stream's own current partition (a
    /// per-worktree breakdown that mixes no states); they do not collapse to
    /// the single newest worktree the unscoped headline shows.
    async fn partial_state_facts(
        &self,
        measure: &oxplow_db::Measure,
        scope: CaptureScope,
        stream: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        let producers = self.facts.producers_for_measure(measure.id).await?;
        // Newest capture per stream, in stream order.
        let newest = self
            .facts
            .newest_captures(producers, stream, oxplow_db::NewestPer::Stream)
            .await?;
        let mut out: Vec<FactRow> = Vec::new();
        let mut fallback_streams: Vec<i64> = Vec::new();
        for c in newest {
            let (stream_id, at, id, branch) = (c.stream_id, c.captured_at, c.id, c.branch);
            let covered = self
                .facts
                .cube_watermark(measure.id, stream_id)
                .await?
                .is_some_and(|w| (at, id) <= w);
            if covered {
                out.extend(self.facts.live_facts(measure.id, stream_id, branch).await?);
            } else {
                fallback_streams.push(stream_id);
            }
        }
        if !fallback_streams.is_empty() {
            let folded = self.fallback_partial_facts(measure, scope, stream).await?;
            out.extend(
                folded
                    .into_iter()
                    .filter(|f| fallback_streams.contains(&f.stream_id)),
            );
        }
        Ok(out)
    }

    /// The branch-blind SQL folds — [`Self::partial_state_facts`]' fallback for
    /// streams the cube hasn't caught up with.
    async fn fallback_partial_facts(
        &self,
        measure: &oxplow_db::Measure,
        scope: CaptureScope,
        stream: Option<i64>,
    ) -> Result<Vec<FactRow>, DomainError> {
        match scope {
            // The restated set is the capture's own facts, so the fold is simply the
            // latest fact per subject — a partial test run updates only the tests it ran.
            CaptureScope::PerSubject => self.facts.latest_subject_facts(measure.id, stream).await,
            CaptureScope::PerPath => {
                let mut folded = self.facts.latest_tree_facts(measure.id, stream).await?;
                // The SQL fold joins on `path`, so PATH-LESS facts — an agent-asserted repo
                // scalar (`oxplow.metric.record` with no subject) — are not in it. They aren't tree
                // facts: with no path there is nothing to supersede them per-path, so they
                // keep the plain per-producer currency rule (latest assertion wins). Without
                // this an asserted number would silently vanish from every read. SQL-side:
                // this used to load the measure's ENTIRE history to find the
                // usually-zero scalars.
                let scalars: Vec<FactRow> =
                    self.facts.pathless_scalar_facts(measure.id, stream).await?;
                if !scalars.is_empty() {
                    let current = self.current_captures(&scalars).await?;
                    folded.extend(
                        scalars
                            .into_iter()
                            .filter(|f| current.contains(&f.capture_id)),
                    );
                }
                Ok(folded)
            }
            // Unreachable — only the partial arms above call this. Listed so a
            // fourth scope must decide its fallback at compile time.
            CaptureScope::Complete => Ok(Vec::new()),
        }
    }

    /// The facts that make up a measure's state NOW, across streams: every
    /// fact of an additive (event) measure; otherwise only the current ones —
    /// the tree fold for a per-path measure, the latest capture per (stream,
    /// producer) for a complete one, so a fixed `unsafe` block or a deleted
    /// file stops showing up, and a zero-hit rescan empties it.
    pub(crate) async fn current_facts(
        &self,
        measure: &oxplow_db::Measure,
    ) -> Result<Vec<FactRow>, DomainError> {
        let facts = self.scoped_facts(measure, None).await?;
        if parse_temporal(&measure.key, &measure.temporal_semantics)? == Temporal::Additive {
            return Ok(facts);
        }
        let current = self.currency(measure, &facts).await?;
        Ok(facts
            .into_iter()
            .filter(|f| current.contains(&f.capture_id))
            .collect())
    }

    /// The currency gate for a point-in-time read, per `capture_scope`.
    ///
    /// - `complete`: every capture restates the whole population, so "current" is
    ///   the latest capture per (stream, producer) — the existing gate.
    /// - `per-path`: currency is *per path*, not per capture, and the fold has
    ///   already applied it — every fact it returned IS current. So the gate must
    ///   be a no-op; applying the capture-level gate here would (wrongly) keep only
    ///   the newest delta's facts and re-introduce the bug.
    async fn currency(
        &self,
        measure: &oxplow_db::Measure,
        kept: &[FactRow],
    ) -> Result<std::collections::HashSet<i64>, DomainError> {
        if parse_capture_scope(&measure.key, &measure.capture_scope)?.is_partial() {
            return Ok(kept.iter().map(|f| f.capture_id).collect());
        }
        self.current_captures(kept).await
    }

    /// The current-capture set for a fact slice: the latest capture per
    /// (stream, producer), including the producers' EMPTY zero-hit captures
    /// (see [`current_capture_ids`]).
    async fn current_captures(
        &self,
        kept: &[FactRow],
    ) -> Result<std::collections::HashSet<i64>, DomainError> {
        let producers: std::collections::BTreeSet<String> =
            kept.iter().map(|f| f.producer.clone()).collect();
        // Only each (stream, producer)'s newest capture can be current.
        let caps = self
            .facts
            .newest_captures(
                producers.into_iter().collect(),
                None,
                oxplow_db::NewestPer::StreamAndProducer,
            )
            .await?;
        Ok(current_capture_ids(kept, &caps))
    }

    // --- spec-driven reads (a metric key → its computed result) -----------

    /// The time series for a metric SPEC: resolve its `source_measure`,
    /// `aggregation`, and `filter`, then aggregate the source measure's facts.
    /// Empty for a formula metric (no source measure) or an unknown measure.
    /// Errors on an aggregation the engine can't yet compute or a malformed
    /// `filter_json`.
    /// The metric spec `key`, if there is one.
    pub async fn spec(&self, key: &str) -> Result<Option<MetricSpec>, DomainError> {
        self.facts.get_spec(key).await
    }

    /// [`missing_metric`] for `key`, read against the catalog.
    pub async fn missing(&self, key: &str) -> String {
        missing_metric(key, self.facts.catalog_enabled(key).await.ok().flatten())
    }

    pub async fn series_for_spec(
        &self,
        spec: &MetricSpec,
        group_by: Option<&str>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        self.series_for_spec_in_stream(spec, group_by, None, None)
            .await
    }

    /// [`Self::series_for_spec`] scoped to one stream (worktree) — see
    /// [`Self::series_in_stream`]. `None` reads across all streams. `window`
    /// bounds the series to a `captured_at` range.
    pub async fn series_for_spec_in_stream(
        &self,
        spec: &MetricSpec,
        group_by: Option<&str>,
        stream: Option<i64>,
        window: Option<TimeWindow>,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        self.series_for_spec_read(
            spec,
            &SeriesRead {
                group_by: group_by.map(str::to_string),
                stream,
                window,
                ..SeriesRead::default()
            },
        )
        .await
    }

    /// A spec's series with the full set of read options: group-by, an extra
    /// dimension filter on top of the spec's own, and time buckets.
    pub async fn series_for_spec_read(
        &self,
        spec: &MetricSpec,
        read: &SeriesRead,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        if let Some(entity) = crate::entity_metrics::entity_of(spec) {
            // An event metric is always live; a state metric only when grouped
            // (its history is the captured facts, read below).
            if entity.time.is_some() || read.group_by.is_some() {
                return self.entity_series(spec, &entity, read).await;
            }
        }
        let Some(measure_key) = spec.source_measure.as_deref() else {
            return Ok(Vec::new());
        };
        let agg = spec_aggregation(spec)?;
        let mut filter = spec_filter(spec)?;
        if let Some(extra) = &read.dim_eq {
            match &filter.dim_eq {
                Some(own) if own != extra => {
                    return Err(DomainError::Invalid(format!(
                        "metric `{}` already filters on {} = {}",
                        spec.key, own.0, own.1
                    )))
                }
                _ => filter.dim_eq = Some(extra.clone()),
            }
        }
        let series = self
            .series_in_stream(
                measure_key,
                agg,
                &filter,
                read.group_by.as_deref(),
                read.stream,
                read.window,
            )
            .await?;
        // Bucket before scaling: a ratio re-divides its raw parts.
        let mut series = match read.bucket {
            Some(b) => self.bucket(measure_key, series, b).await?,
            None => series,
        };
        let scale = spec_value_scale(spec);
        if scale != 1.0 {
            for p in &mut series {
                // Present on the spec's scale; the raw components stay for
                // downstream re-aggregation.
                p.value *= scale;
            }
        }
        Ok(series)
    }

    /// Why `key` can't slice or filter facts, when it's a bare key:
    /// a dimension has one name, its namespaced one (V166), so a bare key
    /// would read nothing — an empty slice that looks like no data. It
    /// names the conformed `oxplow.<key>` when the catalog declares it.
    /// `subject`, the raw-subject pseudo-dimension, isn't a catalog key.
    async fn bare_dimension(&self, key: &str) -> Result<Option<String>, DomainError> {
        if key == "subject" || key.contains('.') {
            return Ok(None);
        }
        let conformed = format!("oxplow.{key}");
        let declared = self
            .facts
            .list_dimensions()
            .await?
            .iter()
            .any(|d| d.key == conformed);
        Ok(Some(if declared {
            format!("dimension `{key}` isn't namespaced: its name is `{conformed}`")
        } else {
            format!("dimension `{key}` isn't namespaced: dimensions are `<namespace>.{key}`")
        }))
    }

    /// The entity dimension `key` over `view`, or an error naming what can
    /// slice it.
    async fn entity_dimension(
        &self,
        spec: &MetricSpec,
        view: &str,
        key: &str,
    ) -> Result<oxplow_config::EntityDimensionSpec, DomainError> {
        let dims = self.facts.list_dimensions().await?;
        let over: Vec<(String, oxplow_config::EntityDimensionSpec)> = dims
            .iter()
            .filter_map(|d| crate::entity_metrics::entity_dim_of(d).map(|e| (d.key.clone(), e)))
            .filter(|(_, e)| e.view == view)
            .collect();
        over.iter()
            .find(|(k, _)| k == key)
            .map(|(_, e)| e.clone())
            .ok_or_else(|| {
                let names: Vec<&str> = over.iter().map(|(k, _)| k.as_str()).collect();
                DomainError::Invalid(format!(
                    "metric `{}` is over {view}; it can be grouped by its entity dimensions {names:?}, not `{key}`",
                    spec.key
                ))
            })
    }

    /// An entity metric's series: an event metric bucketed by its
    /// `time` (daily unless asked otherwise), or a state metric's current value
    /// per group, stamped now.
    async fn entity_series(
        &self,
        spec: &MetricSpec,
        entity: &oxplow_config::EntitySpec,
        read: &SeriesRead,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        if read.dim_eq.is_some() {
            return Err(DomainError::Invalid(format!(
                "metric `{}` is an entity metric; filter it with its `where`, not dim_eq",
                spec.key
            )));
        }
        let dim = match read.group_by.as_deref() {
            Some(g) => Some(self.entity_dimension(spec, &entity.view, g).await?),
            None => None,
        };
        if entity.time.is_some() {
            let bucket = read.bucket.unwrap_or(crate::metric_bucket::TimeBucket::Day);
            return crate::entity_metrics::series(
                &self.layer,
                entity,
                dim.as_ref(),
                bucket,
                read.window,
            )
            .await;
        }
        let now = Timestamp::now();
        Ok(
            crate::entity_metrics::current(&self.layer, entity, dim.as_ref())
                .await?
                .into_iter()
                // No value is no data, never 0.
                .filter_map(|r| {
                    Some(SeriesPoint {
                        capture_id: 0,
                        captured_at: now,
                        value: r.value?,
                        numerator: None,
                        denominator: None,
                        group: r.group,
                        branch: None,
                        provenance: Some("observed".into()),
                        vcs_rev: None,
                        source: Some("entity".into()),
                    })
                })
                .collect(),
        )
    }

    /// Collapse a measure's series into calendar buckets by its temporal rule
    /// (see [`crate::metric_bucket`]).
    pub async fn bucket(
        &self,
        measure_key: &str,
        series: Vec<SeriesPoint>,
        bucket: crate::metric_bucket::TimeBucket,
    ) -> Result<Vec<SeriesPoint>, DomainError> {
        let Some(measure) = self.facts.get_measure(measure_key).await? else {
            return Ok(Vec::new());
        };
        Ok(crate::metric_bucket::bucket_series(
            series,
            bucket,
            parse_fold(&measure)?,
        ))
    }

    /// The single headline number for a spec: its series collapsed across TIME per
    /// the source measure's `temporal_semantics` (semi-additive → last capture;
    /// additive → sum; ratio → Σn/Σd). `None` for a formula / unknown / empty spec.
    pub async fn headline_for_spec(&self, spec: &MetricSpec) -> Result<Option<f64>, DomainError> {
        self.headline_for_spec_in_stream(spec, None).await
    }

    /// [`Self::headline_for_spec`] scoped to one stream (worktree): the collapse
    /// runs over that stream's series, so a semi-additive headline is ITS last
    /// scan — not whichever worktree scanned most recently. `None` = all streams.
    pub async fn headline_for_spec_in_stream(
        &self,
        spec: &MetricSpec,
        stream: Option<i64>,
    ) -> Result<Option<f64>, DomainError> {
        let series = self
            .series_for_spec_in_stream(spec, None, stream, None)
            .await?;
        self.headline_from_series(spec, &series).await
    }

    /// Collapse an ALREADY-COMPUTED (ungrouped) series to the spec's headline per
    /// its source measure's `temporal_semantics` — [`Self::headline_for_spec`]
    /// without paying the fact load + aggregation a second time (the summary
    /// reads compute the series anyway).
    pub async fn headline_from_series(
        &self,
        spec: &MetricSpec,
        series: &[SeriesPoint],
    ) -> Result<Option<f64>, DomainError> {
        if let Some(entity) = crate::entity_metrics::entity_of(spec) {
            if entity.time.is_some() {
                return crate::entity_metrics::headline(&self.layer, &entity, series).await;
            }
        }
        let Some(measure_key) = spec.source_measure.as_deref() else {
            return Ok(None);
        };
        let Some(measure) = self.facts.get_measure(measure_key).await? else {
            return Ok(None);
        };
        // A ratio collapse (semi- or non-additive) re-derives from the RAW
        // components, so the spec's presentation scale applies exactly once
        // here — `range_value` never reads an already-scaled `.value` for a
        // measure carrying num/den.
        Ok(range_value(series, parse_fold(&measure)?).map(|v| v * spec_value_scale(spec)))
    }

    /// The located items behind a spec — its filtered facts projected as
    /// [`FactFinding`]s: what `metric_findings()` reads (P4.8). `capture_id`
    /// scopes to one capture (a recording's drill-in); `None` is the current
    /// state ([`Self::current_facts`]). Empty for a formula /
    /// unknown-measure spec. Severity is the fact's reported severity or, absent
    /// one, derived from the value × the spec's thresholds × direction.
    pub async fn findings_for_spec(
        &self,
        spec: &MetricSpec,
        capture_id: Option<i64>,
    ) -> Result<Vec<FactFinding>, DomainError> {
        let Some(measure_key) = spec.source_measure.as_deref() else {
            return Ok(Vec::new());
        };
        let Some(measure) = self.facts.get_measure(measure_key).await? else {
            return Ok(Vec::new());
        };
        let filter = spec_filter(spec)?;
        let mut facts = match capture_id {
            // Pinned drill-in: exactly that capture's facts — never the whole
            // measure history filtered in Rust.
            Some(c) => self.facts.facts_for_captures(measure.id, vec![c]).await?,
            None => self.current_facts(&measure).await?,
        };
        self.stamp_derived(&mut facts).await;
        let facts: Vec<FactRow> = facts
            .into_iter()
            .filter(|f| filter.matches(f))
            .filter(|f| match capture_id {
                Some(c) => f.capture_id == c,
                None => true,
            })
            .collect();
        // A bulk read leaves a fact's `detail` (a finding's message) out;
        // these are the ones being shown, so ask for theirs.
        let mut details = self
            .facts
            .fact_details(facts.iter().map(|f| f.id).collect())
            .await?;
        Ok(facts
            .into_iter()
            .map(|f| {
                let severity = f.severity.clone().or_else(|| {
                    threshold_state(&spec.direction, f.value, spec.warn_at, spec.fail_at)
                        .map(str::to_string)
                });
                FactFinding {
                    subject_kind: f.subject_kind,
                    subject: f.subject,
                    path: f.path,
                    line: f.line,
                    value: f.value,
                    severity,
                    rule: f.rule,
                    message: details.remove(&f.id),
                    branch: f.branch,
                    captured_at: f.captured_at,
                }
            })
            .collect())
    }
}

/// Classify a value against a metric's thresholds, interpreted via `direction`.
/// Returns `Some("fail")` / `Some("warn")` when the value is in that zone, else
/// `None`. `neutral` metrics (no better/worse) never cross. The worse side is
/// "higher" for `lower-better` and "lower" for `higher-better`. A value AT a
/// threshold hasn't crossed it (`target: 80, warnAt: 80` means 80 is fine),
/// as the Metrics page's `metricStatus` reads it too. Shared by a request's
/// delta read (`collection.rs`) and the fact finding view.
pub fn threshold_state(
    direction: &str,
    value: f64,
    warn_at: Option<f64>,
    fail_at: Option<f64>,
) -> Option<&'static str> {
    let worse_when_above = match direction {
        "lower-better" => true,
        "higher-better" => false,
        // neutral / unknown: no threshold semantics.
        _ => return None,
    };
    let crosses = |t: f64| {
        if worse_when_above {
            value > t
        } else {
            value < t
        }
    };
    if let Some(f) = fail_at {
        if crosses(f) {
            return Some("fail");
        }
    }
    if let Some(w) = warn_at {
        if crosses(w) {
            return Some("warn");
        }
    }
    None
}

/// Map a spec's `aggregation` string onto the engine's [`Aggregation`]. The spec
/// vocabulary is a superset (`count_distinct`/`p95` are reserved in the schema);
/// an aggregation the engine can't yet compute is an honest error, not a silent
/// wrong number.
/// `pub` for the `cube_equivalence` example, like [`parse_capture_scope`].
pub fn spec_aggregation(spec: &MetricSpec) -> Result<Aggregation, DomainError> {
    Aggregation::parse(&spec.aggregation).ok_or_else(|| {
        DomainError::Invalid(format!(
            "aggregation `{}` is not yet supported by the engine",
            spec.aggregation
        ))
    })
}

/// The presentation scale for a spec's aggregated values: a `ratio` spec with
/// unit `%` reads ×100. The facts carry raw components (covered/instrumented
/// lines) and the engine derives a 0..1 fraction, but the spec's unit,
/// target/warn/fail thresholds, and the per-fact `value` column are all on the
/// 0..100 scale — the spec-driven reads must agree with them, or 85% coverage
/// renders as an always-failing "0.85%" (tsk3). Applies only where the spec is
/// in scope; measure-level reads return the raw fraction.
fn spec_value_scale(spec: &MetricSpec) -> f64 {
    if spec.aggregation == "ratio" && spec.unit.as_deref() == Some("%") {
        100.0
    } else {
        1.0
    }
}

/// A spec's `filter_json` as a [`FactFilter`] (the empty filter when absent).
/// `pub` for the `cube_equivalence` example, like [`parse_capture_scope`].
pub fn spec_filter(spec: &MetricSpec) -> Result<FactFilter, DomainError> {
    match spec.filter_json.as_deref() {
        Some(j) => FactFilter::from_json(j),
        None => Ok(FactFilter::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        serde_json::from_str(&format!("\"{s}\"")).unwrap()
    }

    /// A fact in `capture_id` captured at `captured_at` with `value`; override the
    /// remaining fields with struct-update syntax in each test as needed.
    fn fact(capture_id: i64, captured_at: &str, value: f64) -> FactRow {
        FactRow {
            id: 0,
            capture_id,
            measure_id: 1,
            value,
            numerator: None,
            denominator: None,
            subject_kind: None,
            subject: None,
            path: None,
            line: None,
            severity: None,
            rule: None,
            detail: None,
            dims_json: None,
            captured_at: ts(captured_at),
            branch: None,
            closest_vcs_rev: None,
            vcs_rev_exact: false,
            basis_ref: None,
            snapshot_id: None,
            stream_id: 1,
            thread_id: None,
            turn_id: None,
            request_id: None,
            derived: Default::default(),
            provenance: "observed".into(),
            source: "test".into(),
            producer: "test.gauge".into(),
        }
    }

    #[test]
    fn cube_cells_reaggregate_to_the_same_value_as_the_raw_facts() {
        // the cube can only exist if every aggregation it serves is
        // DECOMPOSABLE — bucket the facts, aggregate each bucket, merge the
        // buckets, and you must land on exactly what aggregating all the facts
        // at once gives. This is the proof, and it is what lets one
        // (capture × dims) cube answer several specs that slice it differently.
        //
        // Values are chosen to be exactly representable in binary so `==` on the
        // f64s is a real assertion about the arithmetic and not a rounding race.
        let ratio_fact = |value: f64, num: Option<f64>, den: Option<f64>| FactRow {
            numerator: num,
            denominator: den,
            ..fact(1, "2026-06-30T10:00:00Z", value)
        };
        let facts = [
            ratio_fact(2.0, Some(3.0), Some(4.0)),
            ratio_fact(7.0, Some(1.0), Some(5.0)),
            // A numerator with NO denominator: `aggregate_facts` skips it
            // entirely, so a cell that naively accumulated Σnumerator would
            // report 13/9 here instead of 4/9 — a wrong coverage %.
            ratio_fact(5.0, Some(9.0), None),
            ratio_fact(-1.0, None, None),
        ];
        let all: Vec<&FactRow> = facts.iter().collect();
        // An arbitrary, uneven partition — the cube's buckets are whatever the
        // promoted dims happen to carve out, so nothing may depend on the split.
        let buckets: [Vec<&FactRow>; 3] =
            [vec![&facts[0], &facts[2]], vec![&facts[1]], vec![&facts[3]]];

        for agg in [
            Aggregation::Count,
            Aggregation::Sum,
            Aggregation::Avg,
            Aggregation::Min,
            Aggregation::Max,
            Aggregation::Ratio,
        ] {
            let mut merged = Cell::default();
            for bucket in &buckets {
                merged.merge(&Cell::of(bucket));
            }
            assert_eq!(
                merged.project(agg),
                Some(aggregate_facts(&all, agg)),
                "{agg:?} must survive bucketing + merging"
            );
        }
        // `Last` ("the last fact in the capture") has no bucket-independent
        // answer — merging loses the ordering it depends on. It must refuse,
        // not guess, so the read falls back to the raw facts.
        assert_eq!(Cell::of(&all).project(Aggregation::Last), None);
    }

    #[test]
    fn count_series_counts_facts_over_threshold_per_capture() {
        // Capture 1 (10:00): three functions, two over threshold 10.
        // Capture 2 (11:00): one over threshold.
        let facts = vec![
            fact(1, "2026-06-30T10:00:00Z", 14.0),
            fact(1, "2026-06-30T10:00:00Z", 11.0),
            fact(1, "2026-06-30T10:00:00Z", 3.0),
            fact(2, "2026-06-30T11:00:00Z", 20.0),
            fact(2, "2026-06-30T11:00:00Z", 2.0),
        ];
        let series = aggregate_series(
            &facts,
            Aggregation::Count,
            &FactFilter {
                min_value: Some(10.0),
                ..Default::default()
            },
            None,
        );
        // One point per capture, time-ascending: 2 over-threshold, then 1.
        assert_eq!(
            series.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0]
        );
        // A count metric is semi-additive: the in-range value is the LAST capture.
        assert_eq!(range_value(&series, Fold::Last), Some(1.0));
    }

    #[test]
    fn sum_series_totals_per_capture_subjects() {
        let facts = vec![
            fact(1, "2026-06-30T10:00:00Z", 14.0),
            fact(1, "2026-06-30T10:00:00Z", 6.0),
        ];
        let series = aggregate_series(&facts, Aggregation::Sum, &FactFilter::default(), None);
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].value, 20.0);
    }

    #[test]
    fn ratio_series_reaggregates_components_not_naive_average() {
        // File A 1/1 (100%), File B 0/3 (0%). True combined = 1/4 = 25%, not 50%.
        let facts = vec![
            FactRow {
                numerator: Some(1.0),
                denominator: Some(1.0),
                subject: Some("oxplow:oxplow/file?path=a.rs".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 1.0)
            },
            FactRow {
                numerator: Some(0.0),
                denominator: Some(3.0),
                subject: Some("oxplow:oxplow/file?path=b.rs".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 0.0)
            },
        ];
        let series = aggregate_series(&facts, Aggregation::Ratio, &FactFilter::default(), None);
        assert_eq!(series.len(), 1);
        assert!(
            (series[0].value - 0.25).abs() < 1e-9,
            "got {}",
            series[0].value
        );
        // Non-additive across time too: Σnum/Σden, never an average of ratios.
        assert_eq!(range_value(&series, Fold::Sum), Some(0.25));
    }

    #[test]
    fn ratio_keeps_a_numerator_only_capture_so_a_two_legged_share_can_reach_100pct() {
        // a two-legged append-only ratio. One leg contributes
        // (num 0 / den spend); the other contributes (num spend / den 0) in
        // its OWN capture, so Σn/Σd across the measure is the share. The
        //  "zero-denominator ratio is no data" guard matched the second
        // leg's shape exactly and dropped it, pinning the share at 0% for
        // every input. A cell carrying a numerator IS data; only 0/0 is empty.
        let facts = vec![
            FactRow {
                numerator: Some(0.0),
                denominator: Some(5000.0),
                ..fact(1, "2026-06-30T10:00:00Z", 0.0)
            },
            FactRow {
                numerator: Some(5000.0),
                denominator: Some(0.0),
                ..fact(2, "2026-06-30T11:00:00Z", 5000.0)
            },
        ];
        let series = aggregate_series(&facts, Aggregation::Ratio, &FactFilter::default(), None);
        assert_eq!(
            series.len(),
            2,
            "the second leg must survive as its own point"
        );
        // Σnum/Σden = 5000/5000: the whole share.
        assert_eq!(range_value(&series, Fold::Sum), Some(1.0));
    }

    #[test]
    fn range_value_sums_a_non_ratio_read_of_a_non_additive_measure() {
        // , second symptom: a `sum` metric over a non-additive
        // measure. A summed point carries
        // no numerator/denominator, so the Σn/Σd branch found Σden = 0 and
        // reported NO DATA — the MCP headline read empty even with waste
        // recorded. (The desktop UI masked it by recomputing from the series.)
        // Temporal semantics govern combining ACROSS TIME; when the points
        // aren't ratio-shaped the metric's own aggregation already decided how
        // to combine, so total them.
        let facts = vec![
            fact(1, "2026-06-30T10:00:00Z", 100.0),
            fact(2, "2026-06-30T11:00:00Z", 200.0),
        ];
        let series = aggregate_series(&facts, Aggregation::Sum, &FactFilter::default(), None);
        assert_eq!(series.len(), 2, "both captures emit a point");
        assert_eq!(range_value(&series, Fold::Sum), Some(300.0));
    }

    #[test]
    fn ratio_still_drops_a_genuinely_empty_zero_over_zero_capture() {
        // The case must keep working: a coverage capture over zero
        // instrumented lines is no data, not the worst possible reading.
        let facts = vec![FactRow {
            numerator: Some(0.0),
            denominator: Some(0.0),
            ..fact(1, "2026-06-30T10:00:00Z", 0.0)
        }];
        let series = aggregate_series(&facts, Aggregation::Ratio, &FactFilter::default(), None);
        assert!(
            series.is_empty(),
            "0/0 carries no numerator — still no data"
        );
    }

    #[test]
    fn range_value_semi_additive_ratio_reads_the_latest_capture_not_a_blend() {
        // coverage is a semi-additive LEVEL ratio. Capture 1 = 50%
        // (1/2), capture 2 = 85% (17/20). The in-range headline is the
        // latest capture (0.85), NOT the Σn/Σd blend across both (18/22 ≈
        // 0.818) that non-additive accumulation gives.
        let facts = vec![
            FactRow {
                numerator: Some(1.0),
                denominator: Some(2.0),
                subject: Some("oxplow:oxplow/file?path=a.rs".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 0.5)
            },
            FactRow {
                numerator: Some(17.0),
                denominator: Some(20.0),
                subject: Some("oxplow:oxplow/file?path=a.rs".into()),
                ..fact(2, "2026-06-30T11:00:00Z", 0.85)
            },
        ];
        let series = aggregate_series(&facts, Aggregation::Ratio, &FactFilter::default(), None);
        assert_eq!(series.len(), 2);
        assert_eq!(range_value(&series, Fold::Last), Some(0.85));
        // Contrast: non-additive accumulation blends across all captures.
        let blend = range_value(&series, Fold::Sum).unwrap();
        assert!((blend - 18.0 / 22.0).abs() < 1e-9, "got {blend}");
    }

    #[test]
    fn additive_series_sums_across_time_in_range() {
        let facts = vec![
            fact(1, "2026-06-30T10:00:00Z", 100.0),
            fact(2, "2026-06-30T11:00:00Z", 250.0),
        ];
        let series = aggregate_series(&facts, Aggregation::Sum, &FactFilter::default(), None);
        assert_eq!(
            series.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![100.0, 250.0]
        );
        // Additive over time: the in-range value SUMS the captures (350), unlike a
        // semi-additive snapshot which would take just the last (250).
        assert_eq!(range_value(&series, Fold::Sum), Some(350.0));
        assert_eq!(range_value(&series, Fold::Last), Some(250.0));
    }

    #[test]
    fn series_grouped_by_dimension_splits_per_value() {
        let facts = vec![
            FactRow {
                dims_json: Some("{\"oxplow.language\":\"rust\"}".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 10.0)
            },
            FactRow {
                dims_json: Some("{\"oxplow.language\":\"rust\"}".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 4.0)
            },
            FactRow {
                dims_json: Some("{\"oxplow.language\":\"typescript\"}".into()),
                ..fact(1, "2026-06-30T10:00:00Z", 7.0)
            },
        ];
        let mut series = aggregate_series(
            &facts,
            Aggregation::Sum,
            &FactFilter::default(),
            Some("oxplow.language"),
        );
        series.sort_by(|a, b| a.group.cmp(&b.group));
        let by_group: Vec<(Option<String>, f64)> =
            series.iter().map(|p| (p.group.clone(), p.value)).collect();
        assert_eq!(
            by_group,
            vec![
                (Some("rust".to_string()), 14.0),
                (Some("typescript".to_string()), 7.0),
            ]
        );
    }

    #[test]
    fn fact_filter_parses_from_json() {
        let f = FactFilter::from_json("{\"min_value\":10.0}").unwrap();
        assert_eq!(f.min_value, Some(10.0));
        assert!(f.severity.is_none());
        // max_value parses and defaults to None.
        assert!(f.max_value.is_none());
        assert_eq!(
            FactFilter::from_json("{\"max_value\":0.0}")
                .unwrap()
                .max_value,
            Some(0.0)
        );
        // Partial JSON is fine; a full filter round-trips including the dim pair.
        let f2 = FactFilter::from_json(
            "{\"severity\":\"error\",\"dim_eq\":[\"oxplow.language\",\"rust\"]}",
        )
        .unwrap();
        assert_eq!(f2.severity.as_deref(), Some("error"));
        assert_eq!(
            f2.dim_eq,
            Some(("oxplow.language".to_string(), "rust".to_string()))
        );
        // Malformed → surfaced error, never silently dropped.
        assert!(FactFilter::from_json("{not json").is_err());
    }

    #[test]
    fn unconstrained_filter_is_the_one_that_keeps_every_fact() {
        // callers use this to skip work a no-op filter can't
        // change the answer of. It must be conservative — true ONLY when every
        // predicate is absent, since a caller acting on `true` never looks at
        // the facts at all.
        assert!(FactFilter::default().is_unconstrained());
        assert!(FactFilter::from_json("{}").unwrap().is_unconstrained());
        for j in [
            r#"{"min_value":1.0}"#,
            r#"{"max_value":0.0}"#,
            r#"{"severity":"error"}"#,
            r#"{"dim_eq":["oxplow.language","rust"]}"#,
        ] {
            assert!(
                !FactFilter::from_json(j).unwrap().is_unconstrained(),
                "{j} constrains which facts are kept"
            );
        }
    }

    #[test]
    fn every_pseudo_dimension_is_classified_as_slice_key_or_not() {
        let db = oxplow_db::Database::in_memory();
        // `dim_is_slice_key` is the negative image of the match
        // in `dim_value_cached`, and nothing in the compiler holds them
        // together — a new pseudo-dimension reading `path`/`branch`/`subject`
        // silently starts resolving off a slice key that doesn't carry it.
        // This walks every dimension key `dim_value_cached` names and pins BOTH
        // directions: slice-key dims must agree with the fact, and excluded
        // dims must genuinely differ (so the exclusion list stays tight rather
        // than defensively over-broad, which would cost the fast path).
        let f = FactRow {
            path: Some("src/deep/mod.rs".into()),
            subject: Some(oxplow_domain::uri::build::ai_model_uri("opus")),
            subject_kind: Some(oxplow_domain::uri::resources::AI_MODEL.into()),
            branch: Some("feature/x".into()),
            thread_id: Some(4),
            request_id: Some(9),
            closest_vcs_rev: Some("abc123".into()),
            severity: Some("error".into()),
            rule: Some("E1".into()),
            dims_json: Some(
                r#"{"oxplow.language":"rust","oxplow.status":"failed","oxplow.model":"other"}"#
                    .into(),
            ),
            ..fact(1, "2026-06-30T00:00:00Z", 1.0)
        };
        let k = FactSliceKey {
            producer: f.producer.clone(),
            rule: f.rule.clone(),
            severity: f.severity.clone(),
            dims_json: f.dims_json.clone(),
        };

        // Resolvable from the slice key alone.
        for key in [
            "oxplow.severity",
            "oxplow.rule",
            "oxplow.language",
            // The long tail: any un-promoted `dims_json` key.
            "oxplow.status",
        ] {
            assert!(
                dim_is_slice_key(&db, key),
                "{key} resolves from dims/columns"
            );
            assert_eq!(
                slice_dim_value(&k, key),
                dim_value(&f, key),
                "{key} must read the same off a slice key as off the fact"
            );
        }

        // NOT resolvable — each reads a column the slice key doesn't carry.
        for key in [
            "oxplow.package",
            "oxplow.branch",
            "subject",
            "oxplow.model",
            "oxplow.stream",
            "oxplow.thread",
            "oxplow.request",
            "oxplow.vcs_rev",
        ] {
            assert!(
                !dim_is_slice_key(&db, key),
                "{key} reads outside the slice key"
            );
            assert_ne!(
                slice_dim_value(&k, key),
                dim_value(&f, key),
                "{key} is excluded, so the slice key must NOT reproduce it"
            );
        }
    }

    /// A dimension an extension's dataset answers: each fact gets the first
    /// row (in the declared order) of the dataset under its key; with the
    /// dataset unreadable the dimension is absent and nothing fails.
    #[tokio::test]
    async fn a_derived_dimension_is_read_through_its_dataset() {
        let (engine, facts, _) = engine_fixture().await;
        facts
            .database()
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                     VALUES (10, 1, 'first', 'x', 'x'), (11, 1, 'second', 'x', 'x');",
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let derived = |dataset: &str| DerivedDimension {
            key: "acme.title".into(),
            dataset: dataset.into(),
            by: "stream_id".into(),
            value: "title".into(),
            order: Some("id DESC".into()),
        };
        let mut rows = vec![
            FactRow {
                stream_id: 1,
                ..fact(1, "2026-06-30T00:00:00Z", 1.0)
            },
            FactRow {
                stream_id: 2,
                ..fact(1, "2026-06-30T00:00:00Z", 1.0)
            },
        ];
        facts
            .database()
            .set_derived_dimensions(vec![derived("v_thread")]);
        engine.stamp_derived(&mut rows).await;
        assert_eq!(dim_value(&rows[0], "acme.title").as_deref(), Some("second"));
        assert_eq!(dim_value(&rows[1], "acme.title"), None, "no thread there");
        // Read outside a fact's own slice, never bucketed by the cube.
        assert!(is_spine_dim(&facts.database(), "acme.title"));
        assert!(!dim_is_slice_key(&facts.database(), "acme.title"));

        // The dataset isn't there (its extension is off): the dimension is
        // absent and the read goes on.
        facts
            .database()
            .set_derived_dimensions(vec![derived("v_not_there")]);
        let mut rows = vec![FactRow {
            stream_id: 1,
            ..fact(1, "2026-06-30T00:00:00Z", 1.0)
        }];
        engine.stamp_derived(&mut rows).await;
        assert_eq!(dim_value(&rows[0], "acme.title"), None);
        facts.database().set_derived_dimensions(Vec::new());
        assert!(!is_spine_dim(&facts.database(), "acme.title"));
    }

    /// Every key has its value, however many rows the keys before it have.
    #[tokio::test]
    async fn a_derived_dimension_reaches_the_last_key() {
        let (engine, facts, _) = engine_fixture().await;
        facts
            .database()
            .transaction(|tx| {
                for id in 10..610 {
                    tx.execute(
                        "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                         VALUES (?1, iif(?1 = 609, 2, 1), 'thread ' || ?1, 'x', 'x')",
                        [id],
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        facts
            .database()
            .set_derived_dimensions(vec![DerivedDimension {
                key: "acme.title".into(),
                dataset: "v_thread".into(),
                by: "stream_id".into(),
                value: "title".into(),
                order: Some("id".into()),
            }]);
        let mut rows: Vec<FactRow> = [1, 2]
            .map(|stream_id| FactRow {
                stream_id,
                ..fact(1, "2026-06-30T00:00:00Z", 1.0)
            })
            .into();
        engine.stamp_derived(&mut rows).await;
        let titles: Vec<_> = rows.iter().map(|r| dim_value(r, "acme.title")).collect();
        assert_eq!(
            titles,
            [
                Some("thread 10".to_string()),
                Some("thread 609".to_string())
            ]
        );
    }

    /// Two apps in one process (the extension tests' throwaways, run side
    /// by side) each have their own derived dimensions: one's activation
    /// never changes what the other reads.
    #[test]
    fn derived_dimensions_belong_to_their_own_database() {
        let (a, b) = (
            oxplow_db::Database::in_memory(),
            oxplow_db::Database::in_memory(),
        );
        a.set_derived_dimensions(vec![DerivedDimension {
            key: "acme.title".into(),
            dataset: "v_thread".into(),
            by: "stream_id".into(),
            value: "title".into(),
            order: None,
        }]);
        assert!(is_spine_dim(&a, "acme.title"));
        assert!(!is_spine_dim(&b, "acme.title"));
        b.set_derived_dimensions(Vec::new());
        assert!(is_spine_dim(&a, "acme.title"), "b's reseed left a's alone");
    }

    #[test]
    fn spine_dimensions_read_the_capture_it_came_from() {
        let db = oxplow_db::Database::in_memory();
        let f = FactRow {
            thread_id: Some(4),
            request_id: Some(9),
            closest_vcs_rev: Some("abc123".into()),
            ..fact(1, "2026-06-30T00:00:00Z", 1.0)
        };
        let got: Vec<_> = [
            "oxplow.stream",
            "oxplow.thread",
            "oxplow.request",
            "oxplow.vcs_rev",
        ]
        .iter()
        .map(|d| dim_value(&f, d))
        .collect();
        assert_eq!(
            got,
            vec![
                Some(f.stream_id.to_string()),
                Some("4".into()),
                Some("9".into()),
                Some("abc123".into())
            ]
        );
        // Unattributed facts have no request group rather than a blank one.
        let bare = fact(1, "2026-06-30T00:00:00Z", 1.0);
        assert_eq!(dim_value(&bare, "oxplow.request"), None);
        // The cube never buckets by these: a turn is linked to its request
        // after the cube may have folded its captures.
        assert!(SPINE_DIMS.iter().all(|d| is_spine_dim(&db, d)));
        assert!(!is_spine_dim(&db, "oxplow.language"));
    }

    #[test]
    fn slice_key_only_gates_the_cheap_producer_discovery() {
        let db = oxplow_db::Database::in_memory();
        // Value bounds always need a real fact; a dim_eq is decidable exactly
        // when its dimension is.
        assert!(FactFilter::default().slice_key_only(&db));
        assert!(FactFilter::from_json(r#"{"severity":"error"}"#)
            .unwrap()
            .slice_key_only(&db));
        assert!(
            FactFilter::from_json(r#"{"dim_eq":["oxplow.rule","unsafe_block"]}"#)
                .unwrap()
                .slice_key_only(&db)
        );
        assert!(
            FactFilter::from_json(r#"{"dim_eq":["oxplow.status","failed"]}"#)
                .unwrap()
                .slice_key_only(&db),
            "a plain dims_json key rides the slice"
        );
        for j in [
            r#"{"min_value":11.0}"#,
            r#"{"max_value":0.0}"#,
            r#"{"dim_eq":["oxplow.package","src/a"]}"#,
            r#"{"dim_eq":["oxplow.branch","main"]}"#,
            r#"{"dim_eq":["oxplow.model","opus"]}"#,
        ] {
            assert!(
                !FactFilter::from_json(j).unwrap().slice_key_only(&db),
                "{j} reads outside the slice key"
            );
        }
    }

    #[test]
    fn matches_slice_agrees_with_matches_for_slice_key_filters() {
        let db = oxplow_db::Database::in_memory();
        // The two must never disagree, or the cheap branch changes results.
        let mk = |sev: &str, rule: &str, dims: &str| {
            let f = FactRow {
                severity: Some(sev.into()),
                rule: Some(rule.into()),
                dims_json: Some(dims.into()),
                ..fact(1, "2026-06-30T00:00:00Z", 1.0)
            };
            let k = FactSliceKey {
                producer: f.producer.clone(),
                rule: f.rule.clone(),
                severity: f.severity.clone(),
                dims_json: f.dims_json.clone(),
            };
            (f, k)
        };
        let rows = [
            mk("error", "E1", r#"{"oxplow.status":"failed"}"#),
            mk("warning", "E1", r#"{"oxplow.status":"passed"}"#),
            mk("error", "E2", r#"{}"#),
        ];
        for j in [
            "{}",
            r#"{"severity":"error"}"#,
            r#"{"dim_eq":["oxplow.rule","E1"]}"#,
            r#"{"dim_eq":["oxplow.status","failed"]}"#,
            r#"{"severity":"error","dim_eq":["oxplow.status","failed"]}"#,
        ] {
            let filter = FactFilter::from_json(j).unwrap();
            assert!(filter.slice_key_only(&db));
            for (f, k) in &rows {
                assert_eq!(
                    filter.matches_slice(k),
                    filter.matches(f),
                    "{j} disagreed between slice and fact"
                );
            }
        }
    }

    // --- spec-wrapper (DB-backed) -----------------------------------------

    use oxplow_db::{Database, NewFact, NewMetricCapture, NewMetricSpec, SqliteFactStore};

    /// A migrated in-memory store with streams 1 (primary) + 2 (a worktree) so
    /// capture FKs resolve and cross-worktree scoping is exercisable, plus the
    /// engine over it and the seeded `oxplow.complexity` measure id.
    async fn engine_fixture() -> (MetricEngine, SqliteFactStore, i64) {
        use oxplow_domain::stores::StreamStore;
        let db = Database::in_memory();
        let streams = oxplow_db::SqliteStreamStore::new(db.clone());
        for (id, kind) in [
            (1, oxplow_domain::StreamKind::Primary),
            (2, oxplow_domain::StreamKind::Worktree),
        ] {
            streams
                .upsert(&oxplow_domain::Stream {
                    id: oxplow_domain::StreamId::new(id),
                    kind,
                    title: "t".into(),
                    branch: "main".into(),
                    branch_ref: "refs/heads/main".into(),
                    branch_source: "main".into(),
                    worktree_path: "/r".into(),
                    working_pane: String::new(),
                    talking_pane: String::new(),
                    working_session_id: String::new(),
                    talking_session_id: String::new(),
                    host: oxplow_domain::HostId::LOCAL,
                    custom_prompt: None,
                    created_at: oxplow_domain::Timestamp::from_unix_ms(0),
                    updated_at: oxplow_domain::Timestamp::from_unix_ms(0),
                    archived_at: None,
                })
                .await
                .unwrap();
        }
        let facts = SqliteFactStore::new(db);
        // A `complete` measure (the NewMeasure default): these tests exercise the
        // COMPLETE-capture engine path — count-over-threshold, headline-is-the-last-
        // capture, zero-fill, stream scoping — where every capture restates the whole
        // population. The real `oxplow.complexity` is `per-path` (V54) and is
        // covered by the tree-fold tests below, which set up snapshots.
        let complexity = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.complexity", "Complexity"))
            .await
            .unwrap();
        (MetricEngine::new(facts.clone()), facts, complexity)
    }

    fn cap_at(captured_at: &str) -> NewMetricCapture {
        cap_in(1, captured_at)
    }

    fn cap_in(stream: i64, captured_at: &str) -> NewMetricCapture {
        NewMetricCapture {
            captured_at: Some(ts(captured_at)),
            ..NewMetricCapture::done(stream, "metrics", "builtin")
        }
    }

    #[tokio::test]
    async fn clean_analyzer_reads_zero_not_blank() {
        // an analyzer that has been clean since day one has ZERO
        // `oxplow.lint_hit` facts, so fact-derived producer discovery finds
        // nothing and its "ran, found nothing" captures could never zero-fill
        // — `oxplow.analysis.*` read blank forever instead of 0. The seed from
        // `source = 'analysis-report'` captures fixes exactly this.
        let (engine, facts, _complexity) = engine_fixture().await;
        let mut cap = NewMetricCapture::done(1, "clippy", "analysis-report");
        cap.captured_at = Some(ts("2026-06-30T10:00:00Z"));
        facts.record_facts(cap, Vec::new()).await.unwrap();

        let mut spec = NewMetricSpec::base("acme.warnings", "Warnings", "oxplow.lint_hit", "count");
        spec.filter_json = Some(r#"{"severity":"warning"}"#.into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.warnings").await.unwrap().unwrap();
        assert_eq!(
            engine.headline_for_spec(&spec).await.unwrap(),
            Some(0.0),
            "a clean analyzer run must read 0, not blank"
        );
    }

    #[tokio::test]
    async fn the_fold_memo_never_serves_a_stale_series() {
        // the fact-fallback fold is memoized per (measure, read shape)
        // for one (max capture, epoch) generation. The ONLY thing that must not
        // happen is a stale read — a new capture for the measure has to be
        // visible on the very next call.
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact::new(complexity, 14.0),
                    NewFact::new(complexity, 3.0),
                ],
            )
            .await
            .unwrap();
        // A min_value threshold is exactly what bypasses the cube, so this read
        // is the expensive fold path the memo exists for.
        let mut spec =
            NewMetricSpec::base("acme.over", "Over threshold", "acme.complexity", "count");
        spec.filter_json = Some(r#"{"min_value":10}"#.into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.over").await.unwrap().unwrap();

        let first = engine.series_for_spec(&spec, None).await.unwrap();
        // The memo must actually ENGAGE — without this the staleness assertions
        // below would pass vacuously on a memo that never stored anything (the
        // `assert_cube_answers` lesson).
        assert!(
            engine
                .fold_memo
                .lock()
                .unwrap()
                .entries
                .get(&complexity)
                .is_some_and(|shapes| !shapes.is_empty()),
            "the fact-fallback fold must be memoized (this read bypasses the cube)",
        );
        // A repeat read inside the same generation agrees (memo hit).
        assert_eq!(engine.series_for_spec(&spec, None).await.unwrap(), first);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].value, 1.0, "one fact ≥ 10");

        // A NEW capture must invalidate: the next read sees two points.
        facts
            .record_facts(
                cap_at("2026-06-30T11:00:00Z"),
                vec![
                    NewFact::new(complexity, 20.0),
                    NewFact::new(complexity, 11.0),
                ],
            )
            .await
            .unwrap();
        let after = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(
            after.len(),
            2,
            "the new capture must be visible immediately"
        );
        assert_eq!(after[1].value, 2.0, "two facts ≥ 10 in the new capture");
    }

    /// What a fact's derived dimension says can change with no new capture
    /// (a request linked to a task after its tests ran): a series read by one
    /// is never served from the memo.
    #[tokio::test]
    async fn a_series_by_a_derived_dimension_follows_its_dataset() {
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 14.0)],
            )
            .await
            .unwrap();
        facts
            .database()
            .set_derived_dimensions(vec![DerivedDimension {
                key: "acme.title".into(),
                dataset: "v_thread".into(),
                by: "stream_id".into(),
                value: "title".into(),
                order: Some("id DESC".into()),
            }]);
        let filter = FactFilter::default();
        let groups = || async {
            let points = engine
                .series_in_stream(
                    "acme.complexity",
                    Aggregation::Count,
                    &filter,
                    Some("acme.title"),
                    None,
                    None,
                )
                .await
                .unwrap();
            points.into_iter().map(|p| p.group).collect::<Vec<_>>()
        };
        let db = facts.database();
        let thread = |id: i64, title: &'static str| {
            db.transaction(move |tx| {
                tx.execute(
                    "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                     VALUES (?1, 1, ?2, 'x', 'x')",
                    rusqlite::params![id, title],
                )
                .map(|_| ())
                .map_err(oxplow_db::map_sql_err)
            })
        };
        thread(10, "first").await.unwrap();
        assert_eq!(groups().await, [Some("first".to_string())]);
        thread(11, "second").await.unwrap();
        assert_eq!(groups().await, [Some("second".to_string())]);
    }

    #[tokio::test]
    async fn the_fold_memo_is_invalidated_by_an_empty_superseding_capture() {
        //  REGRESSION. The first cut keyed the memo on `MAX(fact.capture_id)`
        // for the measure, which is wrong: a rescan that finds the file clean
        // emits NO fact and supersedes the old count with 0, so the
        // fact max never moved and the memo served the pre-rescan value forever.
        // (`rescanning_a_fixed_file_supersedes_its_facts_and_drops_the_metric_to_zero`
        // caught it.) The token is capture-scoped over the producers, so an empty
        // capture still moves it.
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 14.0)],
            )
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.count", "Count", "acme.complexity", "count");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.count").await.unwrap().unwrap();

        assert_eq!(engine.series_for_spec(&spec, None).await.unwrap().len(), 1);

        // An EMPTY capture from the same producer: no facts at all.
        facts
            .record_facts(cap_at("2026-06-30T11:00:00Z"), Vec::new())
            .await
            .unwrap();
        let after = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(
            after.len(),
            2,
            "the empty capture must invalidate the memo and zero-fill a second point",
        );
        assert_eq!(after[1].value, 0.0, "the 'scanned, found nothing' zero");
    }

    #[tokio::test]
    async fn the_fold_memo_is_scoped_per_measure_not_global() {
        // the whole point of a per-measure token. A write to ANOTHER
        // measure (the ~10s OTLP token export is the real case) must not
        // invalidate this measure's memo — a global version key would have
        // evicted it every 10s and re-folded the whole history.
        let (engine, facts, complexity) = engine_fixture().await;
        let other = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.tokens", "Tokens"))
            .await
            .unwrap();
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 14.0)],
            )
            .await
            .unwrap();
        let mut spec =
            NewMetricSpec::base("acme.over", "Over threshold", "acme.complexity", "count");
        spec.filter_json = Some(r#"{"min_value":10}"#.into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.over").await.unwrap().unwrap();

        let before = engine.series_for_spec(&spec, None).await.unwrap();
        let token_of = |m: i64| {
            let facts = facts.clone();
            async move {
                let producers = facts.producers_for_measure(m).await.unwrap();
                facts.capture_token_for_producers(producers).await.unwrap()
            }
        };
        let token_before = token_of(complexity).await;

        // Write to the OTHER measure under a DIFFERENT producer — the real case
        // is the ~10s `otel-tokens` export. The complexity token must not move.
        let mut cap = NewMetricCapture::done(1, "otel-tokens", "otel");
        cap.captured_at = Some(ts("2026-06-30T11:00:00Z"));
        facts
            .record_facts(cap, vec![NewFact::new(other, 999.0)])
            .await
            .unwrap();
        assert_eq!(
            token_of(complexity).await,
            token_before,
            "another producer's capture must not advance this measure's token",
        );
        assert_eq!(
            engine.series_for_spec(&spec, None).await.unwrap(),
            before,
            "and the series is unchanged",
        );
    }

    #[tokio::test]
    async fn windowed_series_equals_the_full_series_filtered_to_the_window() {
        // a windowed read must return exactly the full series filtered to
        // the window — the same filter the renderer used to apply client-side,
        // moved server-side. This exercises the COMPLETE fact path (no cube built).
        let (engine, facts, complexity) = engine_fixture().await;
        for (t, vals) in [
            ("2026-06-30T10:00:00Z", vec![14.0, 11.0]),
            ("2026-06-30T11:00:00Z", vec![20.0]),
            ("2026-06-30T12:00:00Z", vec![7.0, 8.0, 9.0]),
        ] {
            facts
                .record_facts(
                    cap_at(t),
                    vals.into_iter()
                        .map(|v| NewFact::new(complexity, v))
                        .collect(),
                )
                .await
                .unwrap();
        }
        let spec = NewMetricSpec::base("acme.count", "Count", "acme.complexity", "count");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.count").await.unwrap().unwrap();

        let full = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(full.len(), 3, "one point per capture");

        let window = TimeWindow::from_ms(
            Some(ts("2026-06-30T11:00:00Z").unix_ms()),
            Some(ts("2026-06-30T12:00:00Z").unix_ms()),
        );
        let windowed = engine
            .series_for_spec_in_stream(&spec, None, None, window)
            .await
            .unwrap();

        let expected: Vec<_> = full
            .iter()
            .filter(|p| window.unwrap().contains(p.captured_at))
            .cloned()
            .collect();
        assert_eq!(windowed, expected);
        assert_eq!(windowed.len(), 2, "the 10:00 capture is outside the window");
    }

    #[tokio::test]
    async fn series_for_spec_counts_over_threshold_and_headline_is_last_snapshot() {
        let (engine, facts, complexity) = engine_fixture().await;
        // Capture 1 (10:00): two functions ≥10. Capture 2 (11:00): one ≥10.
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact::new(complexity, 14.0),
                    NewFact::new(complexity, 11.0),
                    NewFact::new(complexity, 3.0),
                ],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_at("2026-06-30T11:00:00Z"),
                vec![
                    NewFact::new(complexity, 20.0),
                    NewFact::new(complexity, 2.0),
                ],
            )
            .await
            .unwrap();

        let mut spec = NewMetricSpec::base("acme.hotspots", "Hotspots", "acme.complexity", "count");
        spec.filter_json = Some("{\"min_value\":10.0}".into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.hotspots").await.unwrap().unwrap();

        let series = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(
            series.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0],
            "one point per capture, time-ascending"
        );
        // complexity is semi-additive → headline is the LAST capture's value.
        assert_eq!(engine.headline_for_spec(&spec).await.unwrap(), Some(1.0));
    }

    #[tokio::test]
    async fn findings_for_spec_projects_offenders_with_derived_severity() {
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact {
                        subject: Some(oxplow_domain::uri::build::symbol_uri("a.rs", "a::f")),
                        path: Some("a.rs".into()),
                        line: Some(3),
                        ..NewFact::new(complexity, 25.0)
                    },
                    NewFact {
                        subject: Some(oxplow_domain::uri::build::symbol_uri("a.rs", "a::g")),
                        ..NewFact::new(complexity, 12.0)
                    },
                    // Below the filter — not an offender.
                    NewFact::new(complexity, 4.0),
                ],
            )
            .await
            .unwrap();
        let mut spec = NewMetricSpec::base("acme.hot", "Hot", "acme.complexity", "count");
        spec.filter_json = Some("{\"min_value\":10.0}".into());
        spec.direction = "lower-better".into();
        spec.warn_at = Some(15.0);
        spec.fail_at = Some(20.0);
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.hot").await.unwrap().unwrap();

        let findings = engine.findings_for_spec(&spec, None).await.unwrap();
        assert_eq!(findings.len(), 2, "the two facts over the threshold");
        let f = |sref: &str| {
            findings
                .iter()
                .find(|x| x.subject.as_deref() == Some(sref))
                .unwrap()
        };
        // 25 ≥ fail_at 20 (lower-better) → derived "fail"; 12 crosses neither.
        let sym = |name: &str| oxplow_domain::uri::build::symbol_uri("a.rs", name);
        assert_eq!(f(&sym("a::f")).severity.as_deref(), Some("fail"));
        assert_eq!(f(&sym("a::f")).line, Some(3));
        assert_eq!(f(&sym("a::g")).severity, None);
    }

    #[tokio::test]
    async fn count_with_max_value_keeps_only_facts_at_or_below() {
        // `oxplow.coverage.untested_files` is a `count` with
        // `max_value: 0` — the files at 0% coverage. The upper-bound filter keeps
        // value ≤ max and drops the rest.
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact {
                        subject: Some("oxplow:oxplow/file?path=a.rs".into()),
                        path: Some("a.rs".into()),
                        ..NewFact::new(complexity, 0.0)
                    },
                    NewFact {
                        subject: Some("oxplow:oxplow/file?path=b.rs".into()),
                        path: Some("b.rs".into()),
                        ..NewFact::new(complexity, 0.0)
                    },
                    // Covered → not untested, excluded by max_value.
                    NewFact {
                        subject: Some("oxplow:oxplow/file?path=c.rs".into()),
                        ..NewFact::new(complexity, 42.0)
                    },
                ],
            )
            .await
            .unwrap();
        let mut spec = NewMetricSpec::base("acme.untested", "Untested", "acme.complexity", "count");
        spec.filter_json = Some("{\"max_value\":0.0}".into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.untested").await.unwrap().unwrap();

        let findings = engine.findings_for_spec(&spec, None).await.unwrap();
        assert_eq!(findings.len(), 2, "the two zero-coverage files");
        assert!(findings
            .iter()
            .all(|x| x.subject.as_deref() != Some("c.rs")));
    }

    #[tokio::test]
    async fn series_carries_branch_and_provenance_and_groups_by_pseudo_dims() {
        let (engine, facts, complexity) = engine_fixture().await;
        let mut cap = cap_at("2026-06-30T10:00:00Z");
        cap.branch = Some("feature/x".into());
        facts
            .record_facts(
                cap,
                vec![NewFact {
                    subject: Some("oxplow:oxplow/file?path=src/a.rs".into()),
                    ..NewFact::new(complexity, 5.0)
                }],
            )
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.c", "C", "acme.complexity", "sum");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.c").await.unwrap().unwrap();

        let series = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(series[0].branch.as_deref(), Some("feature/x"));
        assert_eq!(series[0].provenance.as_deref(), Some("observed"));
        // The branch/subject pseudo-dims are groupable server-side.
        let by_branch = engine
            .series_for_spec(&spec, Some("oxplow.branch"))
            .await
            .unwrap();
        assert_eq!(by_branch[0].group.as_deref(), Some("feature/x"));
        let by_subject = engine
            .series_for_spec(&spec, Some("subject"))
            .await
            .unwrap();
        assert_eq!(
            by_subject[0].group.as_deref(),
            Some("oxplow:oxplow/file?path=src/a.rs")
        );
    }

    #[tokio::test]
    async fn a_grouped_series_applies_the_filter_then_groups() {
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact {
                        subject: Some("oxplow:oxplow/file?path=src/app/a.rs".into()),
                        path: Some("src/app/a.rs".into()),
                        ..NewFact::new(complexity, 12.0)
                    },
                    NewFact {
                        // Below the threshold — must be filtered out before rollup.
                        subject: Some("oxplow:oxplow/file?path=src/app/b.rs".into()),
                        path: Some("src/app/b.rs".into()),
                        ..NewFact::new(complexity, 3.0)
                    },
                    NewFact {
                        subject: Some("oxplow:oxplow/file?path=src/util/c.rs".into()),
                        path: Some("src/util/c.rs".into()),
                        ..NewFact::new(complexity, 20.0)
                    },
                ],
            )
            .await
            .unwrap();

        let mut spec = NewMetricSpec::base("acme.h", "H", "acme.complexity", "sum");
        spec.filter_json = Some("{\"min_value\":10.0}".into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.h").await.unwrap().unwrap();

        let by_package = engine
            .series_for_spec(&spec, Some("oxplow.package"))
            .await
            .unwrap();
        let mut rows: Vec<(String, f64)> = by_package
            .iter()
            .map(|p| (p.group.clone().unwrap(), p.value))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        // b.rs (3.0) is filtered out before grouping.
        assert_eq!(
            rows,
            vec![
                ("src/app".to_string(), 12.0),
                ("src/util".to_string(), 20.0),
            ]
        );
    }

    #[tokio::test]
    async fn spec_wrapper_returns_empty_for_formula_metric() {
        let (engine, facts, _c) = engine_fixture().await;
        let mut spec = NewMetricSpec::base("acme.derived", "Derived", "", "ratio");
        spec.source_measure = None;
        spec.formula = Some("{\"op\":\"div\",\"left\":\"a\",\"right\":\"b\"}".into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.derived").await.unwrap().unwrap();

        assert!(engine
            .series_for_spec(&spec, None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(engine.headline_for_spec(&spec).await.unwrap(), None);
    }

    /// a dimension is requested by its conformed key — the one
    /// name it has. A bare request (`language`, `package`, `branch`,
    /// `model`) is just an undeclared key, never an alias.
    #[test]
    fn a_dimension_is_requested_by_its_conformed_key() {
        let db = oxplow_db::Database::in_memory();
        let f = FactRow {
            dims_json: Some("{\"oxplow.language\":\"rust\"}".into()),
            path: Some("crates/a/src/lib.rs".into()),
            branch: Some("main".into()),
            subject: Some(oxplow_domain::uri::build::ai_model_uri("opus")),
            subject_kind: Some(oxplow_domain::uri::resources::AI_MODEL.into()),
            ..fact(1, "2026-06-30T10:00:00Z", 1.0)
        };
        assert_eq!(dim_value(&f, "oxplow.language").as_deref(), Some("rust"));
        assert!(dim_value(&f, "oxplow.package").is_some());
        assert_eq!(dim_value(&f, "oxplow.branch").as_deref(), Some("main"));
        assert_eq!(dim_value(&f, "oxplow.model").as_deref(), Some("opus"));
        for bare in ["language", "package", "branch", "model"] {
            assert_eq!(dim_value(&f, bare), None, "`{bare}` is no alias");
            assert!(dim_is_slice_key(&db, bare), "`{bare}` is an ordinary key");
        }
    }

    #[test]
    fn avg_series_carries_components_so_the_non_additive_collapse_is_the_mean() {
        // Mean-across-closes measures (cycle time, say; V47) are
        // non-additive with `avg` aggregation: capture 1 has one close (100),
        // capture 2 has two (200, 400).
        let facts = vec![
            fact(1, "2026-06-30T10:00:00Z", 100.0),
            fact(2, "2026-06-30T11:00:00Z", 200.0),
            fact(2, "2026-06-30T11:00:00Z", 400.0),
        ];
        let series = aggregate_series(&facts, Aggregation::Avg, &FactFilter::default(), None);
        assert_eq!(
            series.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![100.0, 300.0]
        );
        // Σn/Σd across points must be the mean across ALL closes (700/3) — not
        // 0.0 (a den=0 short-circuit) and not a mean of the capture means (200).
        let collapsed = range_value(&series, Fold::Sum).unwrap();
        assert!((collapsed - 700.0 / 3.0).abs() < 1e-9, "got {collapsed}");
    }

    #[tokio::test]
    async fn avg_spec_over_non_additive_measure_headlines_the_mean_across_captures() {
        // A cycle-time metric's shape: aggregation `avg` over a non-additive
        // measure, one fact per close carrying numerator=value /
        // denominator=1 (tsk42).
        let (engine, facts, _c) = engine_fixture().await;
        let mut m = oxplow_db::NewMeasure::new("acme.cycle_time", "Cycle time");
        m.temporal_semantics = "non-additive".into();
        m.fold = Some("sum".into());
        m.capture_scope = "complete".into();
        let cycle = facts.upsert_measure(m).await.unwrap();
        for (at, v) in [
            ("2026-06-30T10:00:00Z", 100.0),
            ("2026-06-30T11:00:00Z", 200.0),
        ] {
            facts
                .record_facts(
                    NewMetricCapture {
                        captured_at: Some(ts(at)),
                        ..NewMetricCapture::done(1, "acme-lifecycle", "builtin")
                    },
                    vec![NewFact {
                        numerator: Some(v),
                        denominator: Some(1.0),
                        ..NewFact::new(cycle, v)
                    }],
                )
                .await
                .unwrap();
        }
        let spec = NewMetricSpec::base("acme.cycle", "Cycle", "acme.cycle_time", "avg");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.cycle").await.unwrap().unwrap();
        assert_eq!(
            engine.headline_for_spec(&spec).await.unwrap(),
            Some(150.0),
            "the mean across closes, not a den=0 collapse to 0"
        );
    }

    #[tokio::test]
    async fn series_and_headline_scoped_to_a_stream_ignore_other_worktrees() {
        let (engine, facts, complexity) = engine_fixture().await;
        // The main worktree scans 40; a feature worktree scans 3 an hour later.
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 40.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(2, "2026-06-30T11:00:00Z"),
                vec![NewFact::new(complexity, 3.0)],
            )
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.total", "Total", "acme.complexity", "sum");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.total").await.unwrap().unwrap();

        // Unscoped read: every worktree's captures (the caller asked for all).
        assert_eq!(engine.series_for_spec(&spec, None).await.unwrap().len(), 2);
        // Stream-scoped: only that worktree's timeline, and the semi-additive
        // headline is ITS last capture — not whichever worktree scanned last.
        let scoped = engine
            .series_for_spec_in_stream(&spec, None, Some(1), None)
            .await
            .unwrap();
        assert_eq!(
            scoped.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![40.0]
        );
        assert_eq!(
            engine
                .headline_for_spec_in_stream(&spec, Some(1))
                .await
                .unwrap(),
            Some(40.0)
        );
    }

    #[tokio::test]
    async fn a_feature_branchs_failure_never_lands_on_a_main_point() {
        // , THE bug. The fold reaches back for any subject a capture didn't
        // restate — and 119 of 125 real captures are partial, so reach-back is the
        // NORMAL path. Branch-blind, a feature branch's failure lands on a point
        // labelled `main` whenever main didn't re-run that test:
        //
        //   t1  main       full suite   → A pass, B pass
        //   t2  feature-x  runs A only  → A FAILS (broken on the branch)
        //   t3  main       runs B only  → reaches back for A ... and finds t2's fail
        //
        // Both halves matter and pull against each other: main must NOT see the
        // branch's failure, AND the branch must still INHERIT main's suite (else
        // every new branch reads as a collapsed 1-test suite — the reason plain
        // branch-scoping was rejected).
        let (engine, facts, _c) = engine_fixture().await;
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "per-subject".into(),
                ..oxplow_db::NewMeasure::new("acme.test_case", "Test case")
            })
            .await
            .unwrap();
        let case = |subject: &str, value: f64| oxplow_db::NewFact {
            subject: Some(oxplow_domain::uri::build::test_uri("t", subject)),
            ..oxplow_db::NewFact::new(m, value)
        };
        let on = |branch: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        // pass = 1, fail = 0, summed: the whole suite green reads 2.
        facts
            .record_facts(
                on("main", "2026-06-30T10:00:00Z"),
                vec![case("A", 1.0), case("B", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                on("feature-x", "2026-06-30T11:00:00Z"),
                vec![case("A", 0.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(on("main", "2026-06-30T12:00:00Z"), vec![case("B", 1.0)])
            .await
            .unwrap();
        facts
            .upsert_spec(NewMetricSpec::base(
                "acme.cases",
                "Cases",
                "acme.test_case",
                "sum",
            ))
            .await
            .unwrap();
        let spec = facts.get_spec("acme.cases").await.unwrap().unwrap();

        let series = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(
            series.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0, 2.0],
            "point 2 is the BRANCH (inherits B from main, its own A fails ⇒ 1); \
             point 3 is MAIN, which must still read 2 — a branch-blind fold reads 1 \
             here, reporting a failure that only ever existed on feature-x"
        );
        // ...and the points are labelled with the branch that produced them, so the
        // branch's 1 is never mistaken for main's.
        assert_eq!(
            series
                .iter()
                .map(|p| p.branch.as_deref().unwrap_or("-"))
                .collect::<Vec<_>>(),
            vec!["main", "feature-x", "main"]
        );
    }

    #[tokio::test]
    async fn the_partial_fold_keeps_each_streams_state_separate() {
        // the fold's live state is per WORKTREE. Two worktrees run the
        // same gauge over the same subjects, so they share `(producer, subject)`
        // keys — a state keyed on those alone lets worktree B's run EVICT
        // worktree A's subjects, and the resulting point describes no repo state
        // that ever existed (it's whichever stream wrote last, per subject).
        //
        // The unscoped read is the one that exposes it: it replays every stream's
        // captures into one timeline, so it is where the two states collide.
        let (engine, facts, _c) = engine_fixture().await;
        let test_case = facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "per-subject".into(),
                ..oxplow_db::NewMeasure::new("acme.test_case", "Test case")
            })
            .await
            .unwrap();
        let case = |subject: &str, value: f64| oxplow_db::NewFact {
            subject: Some(oxplow_domain::uri::build::test_uri("t", subject)),
            ..oxplow_db::NewFact::new(test_case, value)
        };
        // Worktree 1 runs both cases; worktree 2 then re-runs only `t1`.
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case("t1", 1.0), case("t2", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(2, "2026-06-30T11:00:00Z"), vec![case("t1", 10.0)])
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.cases", "Cases", "acme.test_case", "sum");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.cases").await.unwrap().unwrap();

        // Point 2 is worktree 2's state — `t1` alone. Folding the streams
        // together would yield 11 (worktree 2's t1=10 + worktree 1's stale t2=1),
        // a number belonging to neither worktree.
        assert_eq!(
            engine
                .series_for_spec(&spec, None)
                .await
                .unwrap()
                .iter()
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            vec![2.0, 10.0]
        );
        // Each stream-scoped read sees only its own captures, unchanged.
        for (stream, expected) in [(1, vec![2.0]), (2, vec![10.0])] {
            assert_eq!(
                engine
                    .series_for_spec_in_stream(&spec, None, Some(stream), None)
                    .await
                    .unwrap()
                    .iter()
                    .map(|p| p.value)
                    .collect::<Vec<_>>(),
                expected,
                "stream {stream}"
            );
        }
    }

    #[tokio::test]
    async fn stream_scoped_zero_fill_skips_other_streams_empty_captures() {
        // A zero-hit scan in ANOTHER worktree must not splice a value-0 point
        // into this stream's series (the fill is per the scoped slice).
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 14.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(2, "2026-06-30T11:00:00Z"), vec![])
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.count", "Count", "acme.complexity", "count");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.count").await.unwrap().unwrap();

        let unscoped = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(
            unscoped.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![1.0, 0.0],
            "unscoped still zero-fills the other stream's empty scan"
        );
        let scoped = engine
            .series_for_spec_in_stream(&spec, None, Some(1), None)
            .await
            .unwrap();
        assert_eq!(
            scoped.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![1.0]
        );
    }

    #[tokio::test]
    async fn percent_ratio_spec_reads_on_the_percent_scale() {
        // oxplow.coverage.abs_pct's shape: a `ratio` spec with unit `%` whose
        // facts carry raw line counts (num/den) and a percent value column. The
        // spec-driven reads must come out on the SAME 0..100 scale as the
        // spec's unit + thresholds + per-fact values — not the raw 0..1
        // fraction (a 100× mismatch that rendered 85% coverage as an
        // always-failing "0.85%").
        let (engine, facts, _c) = engine_fixture().await;
        let cov = facts
            .get_measure("oxplow.coverage")
            .await
            .unwrap()
            .expect("migration seeds oxplow.coverage")
            .id;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![
                    NewFact {
                        numerator: Some(17.0),
                        denominator: Some(20.0),
                        path: Some("src/a.rs".into()),
                        subject: Some("oxplow:oxplow/file?path=src/a.rs".into()),
                        ..NewFact::new(cov, 85.0)
                    },
                    NewFact {
                        numerator: Some(3.0),
                        denominator: Some(5.0),
                        path: Some("src/b.rs".into()),
                        subject: Some("oxplow:oxplow/file?path=src/b.rs".into()),
                        ..NewFact::new(cov, 60.0)
                    },
                ],
            )
            .await
            .unwrap();
        let mut spec = NewMetricSpec::base("acme.cov", "Coverage", "oxplow.coverage", "ratio");
        spec.unit = Some("%".into());
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.cov").await.unwrap().unwrap();

        // (17+3)/(20+5) = 0.8 → presented as 80.0 (%); the raw components stay
        // on the point for downstream re-aggregation.
        let series = engine.series_for_spec(&spec, None).await.unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].value, 80.0);
        assert_eq!(series[0].numerator, Some(20.0));
        assert_eq!(series[0].denominator, Some(25.0));
        assert_eq!(
            engine.headline_for_spec(&spec).await.unwrap(),
            Some(80.0),
            "headline on the percent scale, comparable to target/warn/fail"
        );
        let by_package = engine
            .series_for_spec(&spec, Some("oxplow.package"))
            .await
            .unwrap();
        assert_eq!(by_package.len(), 1);
        assert_eq!(by_package[0].group.as_deref(), Some("src"));
        assert_eq!(by_package[0].value, 80.0, "per-group Σn/Σd, percent scale");
    }

    #[tokio::test]
    async fn headline_from_series_matches_headline_for_spec() {
        // The summary read computes the series anyway; collapsing it must equal
        // the from-scratch headline (one fact load instead of two).
        let (engine, facts, complexity) = engine_fixture().await;
        facts
            .record_facts(
                cap_at("2026-06-30T10:00:00Z"),
                vec![NewFact::new(complexity, 5.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_at("2026-06-30T11:00:00Z"),
                vec![NewFact::new(complexity, 7.0)],
            )
            .await
            .unwrap();
        let spec = NewMetricSpec::base("acme.sum", "Sum", "acme.complexity", "sum");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.sum").await.unwrap().unwrap();

        let series = engine.series_for_spec(&spec, None).await.unwrap();
        let from_series = engine.headline_from_series(&spec, &series).await.unwrap();
        assert_eq!(from_series, engine.headline_for_spec(&spec).await.unwrap());
        assert_eq!(from_series, Some(7.0), "semi-additive → the last capture");
    }

    #[tokio::test]
    async fn spec_wrapper_errors_on_aggregation_the_engine_cannot_compute() {
        let (engine, facts, _c) = engine_fixture().await;
        // `p95` is a valid schema aggregation but not yet implemented by the engine.
        let spec = NewMetricSpec::base("acme.p", "P", "acme.complexity", "p95");
        facts.upsert_spec(spec).await.unwrap();
        let spec = facts.get_spec("acme.p").await.unwrap().unwrap();

        let err = engine.series_for_spec(&spec, None).await.unwrap_err();
        assert!(matches!(err, DomainError::Invalid(_)), "got {err:?}");
    }
}
