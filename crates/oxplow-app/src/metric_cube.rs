//! The metric aggregate cube's BUILDER — the write side of the
//! materialized fold.
//!
//! A `per-path` / `per-subject` measure's series is a stateful replay:
//! `state[N] = state[N-1] − restated(N) + facts(N)`, `point[N] = agg(state[N])`,
//! with one state per `(stream, branch)` — a capture folds only into its own
//! worktree's, own branch's partition, and a new branch SEEDS from the history
//! visible at its first capture (50fd1760).
//! [`metric_engine::tree_state_series`] does that in memory on every read, which
//! is why one sparkline over `oxplow.test_case` decodes 240k facts. This module
//! runs the SAME fold once at WRITE time and stores its output, so a read becomes
//! a GROUP BY over a few hundred cube rows.
//!
//! **It lives in oxplow-app, not oxplow-db, on purpose:** the bucketing needs
//! [`metric_engine::dim_value`] and [`metric_engine::Cell`], and oxplow-db cannot
//! depend on oxplow-app. Doing it in SQL instead would mean a SECOND
//! implementation of dimension extraction, free to drift from the one the read
//! uses. One implementation, called from both sides, is the whole point.
//!
//! Consequently the build runs OUTSIDE `record_facts`' transaction. That is safe
//! because of two properties, and only those two:
//! 1. **Whole-capture idempotence** — applying a capture evicts-then-inserts, and
//!    `write_cube_rows` deletes the capture's rows before writing. Re-running a
//!    capture lands in the same place.
//! 2. **The watermark is advanced last, atomically with the rows.** A torn build
//!    leaves the watermark un-advanced, and an un-advanced watermark reads as
//!    "not cubed yet ⇒ use the facts". Failure degrades to slow, never to wrong.
//!
//! The cube is an ACCELERATOR and is DISPOSABLE — see `.context/metrics.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use oxplow_db::{FactRow, Measure, MetricCapture, NewCubeRow, SqliteFactStore};
use oxplow_domain::{DomainError, Timestamp};

use crate::metric_engine::{
    dim_value_cached, fold_key, parse_capture_scope, ratio_empty, splice_zero_points, Aggregation,
    CaptureScope, Cell, DimsCache, FactFilter, SeriesPoint, Visibility, SCALAR_SUBJECT,
};

/// Folds a measure's captures into `metric_cube`, incrementally from the
/// watermark.
#[derive(Clone)]
pub struct MetricCubeBuilder {
    facts: SqliteFactStore,
    /// The SAME ancestry resolver the engine's fact fold uses — the
    /// seed must compute the exact visibility `tree_state_series` computes, or
    /// the cube diverges from the facts. `None` ⇒ blind, matching an
    /// unresolved engine.
    visibility: Option<std::sync::Arc<crate::metric_visibility::VisibilityResolver>>,
    /// Per measure, the producers' capture token and the cube epoch its last
    /// complete pass ran at: a pass where neither moved has nothing to fold.
    built: std::sync::Arc<std::sync::Mutex<HashMap<i64, BuiltAt>>>,
    /// Passes that loaded a measure's captures (tests).
    #[cfg(test)]
    loads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// What a measure's last complete pass saw: its producers' capture token
/// and the cube epoch.
type BuiltAt = ((i64, Option<i64>), i64, String);

/// Captures folded per build transaction. Large enough to amortize
/// the WAL page rewrites the profile flagged; small enough to bound the
/// transaction and the in-memory step list.
const BUILD_CHUNK: usize = 256;

/// One branch partition's in-memory live state during a batched build:
/// `(producer, subject_key)` → that key's live facts — the durable
/// `metric_live_fact` shape, held in Rust for the chunk.
type LivePartition = HashMap<(String, String), Vec<FactRow>>;

/// A value threshold a spec of the measure filters on — `min_value` or
/// `max_value` — as a bucketing term. A cube bucket is the facts that agree on
/// the promoted dims **and on whether they pass each bound**, so a threshold
/// count is a sum over the buckets that pass instead of a fold of raw facts
/// (the cube drops the individual values, which is why it once declined these
/// specs). The terms are exactly the bounds the measure's specs use, so the
/// bucket count stays bounded by them, not by the distinct values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ValueBound {
    min: bool,
    at: f64,
}

impl ValueBound {
    /// The bounds `filter` reads.
    pub(crate) fn of(filter: &FactFilter) -> Vec<ValueBound> {
        let mut out = Vec::new();
        if let Some(at) = filter.min_value {
            out.push(ValueBound { min: true, at });
        }
        if let Some(at) = filter.max_value {
            out.push(ValueBound { min: false, at });
        }
        out
    }

    /// Its `dims_key` entry: `value>=11` or `value<=0.5`.
    fn key(&self) -> String {
        format!("value{}{}", if self.min { ">=" } else { "<=" }, self.at)
    }

    /// The same test `FactFilter::matches` makes of a fact's value.
    fn passes(&self, value: f64) -> bool {
        if self.min {
            value >= self.at
        } else {
            value <= self.at
        }
    }
}

/// What a measure's cube is bucketed by: the promoted dimensions and the value
/// bounds its specs use. A change to either is a different grain, which is a
/// cube REBUILD, never a schema change.
#[derive(Debug, Clone, Default)]
struct Grain {
    promoted: Vec<String>,
    bounds: Vec<ValueBound>,
}

impl Grain {
    /// The bound entries a `dims_key` of this grain carries.
    fn bound_keys(&self) -> BTreeSet<String> {
        self.bounds.iter().map(ValueBound::key).collect()
    }
}

/// The bound entries (`value>=…` / `value<=…`) a stored `dims_key` carries.
fn stored_bound_keys(dims_key: &str) -> BTreeSet<String> {
    let dims: BTreeMap<String, String> = serde_json::from_str(dims_key).unwrap_or_default();
    dims.into_keys()
        .filter(|k| k.starts_with("value>=") || k.starts_with("value<="))
        .collect()
}

/// The canonical `dims_key` for a bucket: the promoted dimension values a fact
/// carries, plus `0`/`1` for each value bound, as sorted-key JSON. `{}` when
/// nothing is promoted or bounded and the fact carries none of the promoted dims.
///
/// **`BTreeMap` is load-bearing, not tidiness** — `dims_key` is part of the cube's
/// PRIMARY KEY, so an unstable field order would write the same logical bucket
/// under two keys and double-count it on merge.
fn dims_key(f: &FactRow, grain: &Grain) -> String {
    // ONE `dims_json` parse for the whole promoted set. Most promoted
    // dims are JSON-backed, so a cache per dim meant re-parsing the same string
    // once per dim, per fact, per capture — the bulk of `dim_value`'s 11.5%.
    let mut dims = DimsCache::default();
    let mut map: BTreeMap<String, String> = grain
        .promoted
        .iter()
        .filter_map(|d| dim_value_cached(f, d, &mut dims).map(|v| (d.clone(), v)))
        .collect();
    for bound in &grain.bounds {
        map.insert(
            bound.key(),
            if bound.passes(f.value) { "1" } else { "0" }.into(),
        );
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

impl MetricCubeBuilder {
    pub fn new(facts: SqliteFactStore) -> Self {
        Self {
            facts,
            visibility: None,
            built: Default::default(),
            #[cfg(test)]
            loads: Default::default(),
        }
    }

    /// How many passes loaded a measure's captures.
    #[cfg(test)]
    fn loads(&self) -> usize {
        self.loads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn built_at(&self, measure: i64) -> Option<BuiltAt> {
        self.built
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&measure)
            .cloned()
    }

    /// Attach the ancestry resolver — the same instance the engine holds, so
    /// the seed and the fact fold can never disagree on what a branch sees.
    pub fn with_visibility(
        mut self,
        resolver: std::sync::Arc<crate::metric_visibility::VisibilityResolver>,
    ) -> Self {
        self.visibility = Some(resolver);
        self
    }

    /// Build (incrementally) the cube for one measure, across every stream.
    /// Returns the number of captures folded.
    ///
    /// Two build rules, on purpose:
    /// - **partial** (`per-path`/`per-subject`) — replay the fold, cube the LIVE
    ///   STATE at each capture ([`Self::build_stream`]);
    /// - **complete** — every capture restates the whole population, so the row is
    ///   a GROUP BY over the capture's OWN facts ([`Self::build_stream_complete`]).
    ///
    /// They look mergeable and are not: a state fold evicts per producer, which
    /// would leave another producer's earlier facts standing and make
    /// `agg(state) != agg(the capture's own facts)`. Merging them would silently
    /// change every complete-scope number.
    ///
    /// The caller must treat a failure as non-fatal — an unbuilt cube is a slow
    /// read, not a broken one.
    pub async fn build_measure(&self, measure_key: &str) -> Result<usize, DomainError> {
        let Some(measure) = self.facts.get_measure(measure_key).await? else {
            return Ok(0);
        };
        let scope = parse_capture_scope(measure_key, &measure.capture_scope)?;
        let producers = self.facts.producers_for_measure(measure.id).await?;
        // The grain the specs call for now. A cube built to another grain is
        // dropped and folded again: its rows would answer a bound they don't
        // carry, or carry one nothing reads.
        let grain = self.grain(&measure).await?;
        if let Some(stored) = self.facts.cube_sample_dims_key(measure.id).await? {
            if stored_bound_keys(&stored) != grain.bound_keys() {
                self.facts.reset_cube(measure.id).await?;
            }
        }
        // Nothing recorded since the last complete pass, and no invalidation:
        // nothing past the watermark, so don't load every capture to see so.
        let at: BuiltAt = (
            self.facts
                .capture_token_for_producers(producers.clone())
                .await?,
            self.facts.cube_epoch().await?,
            format!("{:?}", grain.bound_keys()),
        );
        if self.built_at(measure.id).as_ref() == Some(&at) {
            return Ok(0);
        }
        #[cfg(test)]
        self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let folded = self
            .build_measure_from(&measure, scope, producers, &grain, at.1)
            .await?;
        // A pass an invalidation fenced (the epoch moved) isn't complete.
        if self.facts.cube_epoch().await? == at.1 {
            self.built
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(measure.id, at);
        }
        Ok(folded)
    }

    /// The grain `measure`'s cube is built to: the promoted dimensions (a flip
    /// is a rebuild, never a schema change — the raw facts keep every dim) and
    /// the value bounds the specs over the measure use.
    async fn grain(&self, measure: &Measure) -> Result<Grain, DomainError> {
        let promoted: Vec<String> = self
            .facts
            .list_dimensions()
            .await?
            .into_iter()
            .filter(|d| {
                d.promoted && !crate::metric_engine::is_spine_dim(&self.facts.database(), &d.key)
            })
            .map(|d| d.key)
            .collect();
        let mut bounds: Vec<ValueBound> = Vec::new();
        for spec in self.facts.list_specs().await? {
            if spec.source_measure.as_deref() != Some(measure.key.as_str()) {
                continue;
            }
            let Some(filter) = spec
                .filter_json
                .as_deref()
                .and_then(|f| FactFilter::from_json(f).ok())
            else {
                continue;
            };
            for bound in ValueBound::of(&filter) {
                if !bounds.iter().any(|b| b.key() == bound.key()) {
                    bounds.push(bound);
                }
            }
        }
        bounds.sort_by_key(ValueBound::key);
        Ok(Grain { promoted, bounds })
    }

    /// [`Self::build_measure`]'s pass over `producers`' captures.
    /// `epoch` is the cube's as read before anything the pass reads, so
    /// whatever is wiped or replaced from then on fences its writes.
    async fn build_measure_from(
        &self,
        measure: &Measure,
        scope: CaptureScope,
        producers: Vec<String>,
        grain: &Grain,
        epoch: i64,
    ) -> Result<usize, DomainError> {
        // Only the captures past each stream's watermark: a burst after one
        // new capture reads one capture, not the producers' whole history.
        let uncubed = self
            .facts
            .uncubed_captures(measure.id, producers.clone())
            .await?;

        // One fold per stream — a stream is a WORKTREE and the fold reconstructs
        // one worktree's state.
        let mut by_stream: BTreeMap<i64, Vec<MetricCapture>> = BTreeMap::new();
        for c in uncubed {
            by_stream.entry(c.stream_id).or_default().push(c);
        }
        let mut folded = 0;
        for (stream, todo) in by_stream {
            folded += match scope {
                CaptureScope::Complete => {
                    self.build_stream_complete(measure, stream, &todo, grain, epoch)
                        .await?
                }
                _ => {
                    self.build_stream(measure, scope, stream, &todo, &producers, grain, epoch)
                        .await?
                }
            };
        }
        Ok(folded)
    }

    /// Cube one stream's un-cubed **complete-scope** captures: each row is a GROUP
    /// BY over that capture's OWN facts.
    ///
    /// No `metric_live_fact`, no eviction, no reach-back — a complete capture
    /// restates the whole population by definition, so `state[N] = facts(N)`. That
    /// is the entire difference from [`Self::build_stream`], and it is why the two
    /// are separate.
    ///
    /// An empty capture ("scanned, found nothing") legitimately writes ZERO rows.
    /// It still advances the watermark, and the read splices its 0 point back via
    /// `splice_zero_points` — the same rule the fact path uses.
    async fn build_stream_complete(
        &self,
        measure: &Measure,
        stream: i64,
        todo: &[MetricCapture],
        grain: &Grain,
        epoch: i64,
    ) -> Result<usize, DomainError> {
        if todo.is_empty() {
            return Ok(0);
        }
        let mut folded = 0;
        for chunk in todo.chunks(BUILD_CHUNK) {
            let mut steps: Vec<(Option<oxplow_db::BatchApply>, oxplow_db::BatchRows)> = Vec::new();
            for c in chunk {
                let own = self
                    .facts
                    .facts_for_captures(measure.id, vec![c.id])
                    .await?;
                let own_refs: Vec<&FactRow> = own.iter().collect();
                let rows = cube_rows(&own_refs, grain);
                // Complete scope needs no branch STATE (each capture restates
                // the whole population), but the watermark row is per branch,
                // so the capture still advances — and, first time, creates —
                // its own.
                steps.push((
                    None,
                    oxplow_db::BatchRows {
                        branch: c.branch.clone(),
                        capture_id: c.id,
                        captured_at: c.captured_at,
                        rows,
                    },
                ));
            }
            let n = steps.len();
            if !self
                .facts
                .apply_build_batch(measure.id, stream, steps, epoch)
                .await?
            {
                // An invalidation landed mid-pass: the chunk landed NOTHING.
                // Abandon; the next build folds from the post-wipe watermark.
                tracing::debug!(measure = %measure.key, "cube build fenced by an invalidation; abandoning pass");
                return Ok(folded);
            }
            folded += n;
        }
        Ok(folded)
    }

    /// Build every partial-scope measure, returning the captures folded.
    ///
    /// **Failures are logged, never propagated.** An unbuilt cube is a slow read,
    /// not a broken one — the watermark makes an un-advanced measure fall back to
    /// the facts, which answer everything. One sick measure must never stop the
    /// others, and must never take the app down.
    pub async fn build_all(&self) -> usize {
        let measures = match self.facts.list_measures().await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "metric cube: can't list measures; reads use facts");
                return 0;
            }
        };
        let mut folded = 0;
        for m in measures {
            match self.build_measure(&m.key).await {
                Ok(n) => folded += n,
                Err(e) => tracing::warn!(
                    measure = %m.key, error = %e,
                    "metric cube build failed; this measure's reads fall back to facts"
                ),
            }
        }
        folded
    }

    /// Fold one stream's un-cubed captures, `todo`, oldest first. A branch's
    /// first capture seeds from the stream's earlier captures, which are
    /// read only then.
    ///
    /// BATCHED: captures fold in chunks — each touched branch
    /// partition is loaded ONCE, the fold's evict/insert runs in memory
    /// (the same step the SQL apply performed, and the same shapes
    /// [`Self::seed_rows`] already replays), each capture's cube rows are
    /// bucketed from that in-memory state, and one [`SqliteFactStore::
    /// apply_build_batch`] transaction flushes the chunk with a single epoch
    /// check. The profile showed ~10k per-capture transactions
    /// rewriting the same hot B-tree pages into the WAL every backfill; the
    /// chunk transaction writes them once. Crash story unchanged-or-better:
    /// a torn chunk lands NOTHING and replays idempotently.
    #[allow(clippy::too_many_arguments)]
    async fn build_stream(
        &self,
        measure: &Measure,
        scope: CaptureScope,
        stream: i64,
        todo: &[MetricCapture],
        producers: &[String],
        grain: &Grain,
        epoch: i64,
    ) -> Result<usize, DomainError> {
        if todo.is_empty() {
            return Ok(0);
        }
        // The stream's whole capture list, for a seed's history: loaded at
        // most once, and only when a branch needs seeding.
        let mut history: Option<Vec<MetricCapture>> = None;
        let mut folded = 0;
        // Branches this pass already seeded: the DB's seeded marker (the
        // cube_state row) only lands at flush, so a chunk's second capture on
        // a new branch must not re-seed within the pass.
        let mut seeded: std::collections::HashSet<Option<String>> =
            std::collections::HashSet::new();
        for chunk in todo.chunks(BUILD_CHUNK) {
            // Seeds first — rare, and transactional replaces on their own. A
            // branch's FIRST capture seeds its partition with the history
            // visible to it (50fd1760); visibility comes from the SAME
            // resolver the fact fold uses, whose as-of-R rule is
            // what lets a frozen seed never diverge from a fresh fact read.
            for c in chunk {
                if seeded.contains(&c.branch) {
                    continue;
                }
                if !self
                    .facts
                    .cube_branch_seeded(measure.id, stream, c.branch.clone())
                    .await?
                {
                    if history.is_none() {
                        history = Some(
                            self.facts
                                .captures_for_producers(producers.to_vec(), Some(stream))
                                .await?,
                        );
                    }
                    let caps = history.as_deref().unwrap_or_default();
                    let visibility = match &self.visibility {
                        Some(resolver) => resolver.for_captures(caps).await,
                        None => Visibility::blind(),
                    };
                    let seed = self.seed_rows(measure, scope, caps, c, &visibility).await?;
                    self.facts
                        .seed_live_state(measure.id, stream, c.branch.clone(), seed)
                        .await?;
                }
                seeded.insert(c.branch.clone());
            }
            // Load each touched partition once. Keys mirror the stored
            // `subject_key` exactly — both sides are `fold_key`.
            let mut parts: HashMap<Option<String>, LivePartition> = HashMap::new();
            for c in chunk {
                if !parts.contains_key(&c.branch) {
                    let mut part: LivePartition = HashMap::new();
                    for f in self
                        .facts
                        .live_facts(measure.id, stream, c.branch.clone())
                        .await?
                    {
                        let key = (
                            f.producer.clone(),
                            fold_key(scope, &f).unwrap_or(SCALAR_SUBJECT).to_string(),
                        );
                        part.entry(key).or_default().push(f);
                    }
                    parts.insert(c.branch.clone(), part);
                }
            }
            let mut steps: Vec<(Option<oxplow_db::BatchApply>, oxplow_db::BatchRows)> = Vec::new();
            for c in chunk {
                let own = self
                    .facts
                    .facts_for_captures(measure.id, vec![c.id])
                    .await?;
                let restated = self.restated_by(scope, c, &own).await?;
                let part = parts.get_mut(&c.branch).expect("loaded above");
                for key in &restated {
                    part.remove(&(c.producer.clone(), key.clone()));
                }
                let inserted: Vec<(String, i64)> = own
                    .iter()
                    .map(|f| {
                        (
                            fold_key(scope, f).unwrap_or(SCALAR_SUBJECT).to_string(),
                            f.id,
                        )
                    })
                    .collect();
                for f in own {
                    let key = (
                        c.producer.clone(),
                        fold_key(scope, &f).unwrap_or(SCALAR_SUBJECT).to_string(),
                    );
                    part.entry(key).or_default().push(f);
                }
                // Re-aggregate the WHOLE live partition rather than adjusting
                // the previous row: min/max are not decrementable, so a fresh
                // aggregate is correct for every aggregation by construction.
                let live: Vec<&FactRow> = part.values().flatten().collect();
                let rows = cube_rows(&live, grain);
                steps.push((
                    Some(oxplow_db::BatchApply {
                        branch: c.branch.clone(),
                        producer: c.producer.clone(),
                        restated,
                        inserted,
                    }),
                    oxplow_db::BatchRows {
                        branch: c.branch.clone(),
                        capture_id: c.id,
                        captured_at: c.captured_at,
                        rows,
                    },
                ));
            }
            let n = steps.len();
            if !self
                .facts
                .apply_build_batch(measure.id, stream, steps, epoch)
                .await?
            {
                // Fenced: an invalidation landed after this pass was planned.
                // The chunk landed NOTHING; abandon — slow, never wrong.
                tracing::debug!(measure = %measure.key, "cube build fenced by an invalidation; abandoning pass");
                return Ok(folded);
            }
            folded += n;
        }
        Ok(folded)
    }

    /// The live set a NEW branch's partition starts from — the fold's seed,
    /// replayed in memory: every capture of this stream strictly before `first`
    /// (same `(captured_at, id)` order the fold breaks on) that is visible to it,
    /// applied through the same evict-then-insert step the incremental path uses.
    ///
    /// Returned whole so `seed_live_state` writes it in ONE transaction — a torn
    /// seed leaves no half-partition, and because the branch's `metric_cube_state`
    /// row (the seeded marker) only lands with its first `write_cube_rows`, a
    /// crash anywhere between simply re-seeds from scratch.
    ///
    /// One replay per NEW branch, incremental ever after — the same one-time cost
    /// the fact fold pays for its seed.
    async fn seed_rows(
        &self,
        measure: &Measure,
        scope: CaptureScope,
        caps: &[MetricCapture],
        first: &MetricCapture,
        visibility: &Visibility,
    ) -> Result<Vec<(String, String, i64)>, DomainError> {
        let earlier: Vec<&MetricCapture> = caps
            .iter()
            .take_while(|e| (e.captured_at, e.id) < (first.captured_at, first.id))
            .filter(|e| visibility.sees(e, first))
            .collect();
        if earlier.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = earlier.iter().map(|e| e.id).collect();
        // Per-subject's replay has a closed form — a capture restates exactly
        // the keys of its own facts, so the latest visible capture per
        // (producer, key) wins — and the store computes it over the index.
        // Per-path's eviction set is the capture's scanned paths,
        // not its facts, so it is replayed below.
        if scope == CaptureScope::PerSubject {
            return self
                .facts
                .live_seed_per_subject(measure.id, ids, SCALAR_SUBJECT)
                .await;
        }
        let facts = self
            .facts
            .facts_for_captures(measure.id, ids.clone())
            .await?;
        let mut by_capture: HashMap<i64, Vec<&FactRow>> = HashMap::new();
        for f in &facts {
            by_capture.entry(f.capture_id).or_default().push(f);
        }
        let mut scanned: HashMap<i64, Vec<String>> = HashMap::new();
        match scope {
            CaptureScope::PerPath => {
                for (cap, path) in self.facts.scanned_paths_for_captures(ids).await? {
                    scanned.entry(cap).or_default().push(path);
                }
            }
            // Listed, not wildcarded — a fourth scope must decide.
            CaptureScope::PerSubject | CaptureScope::Complete => {}
        }
        let mut tree: HashMap<(String, String), Vec<i64>> = HashMap::new();
        for e in earlier {
            let own: Vec<&FactRow> = by_capture.remove(&e.id).unwrap_or_default();
            for key in restated_keys(scope, &own, scanned.remove(&e.id).unwrap_or_default()) {
                tree.remove(&(e.producer.clone(), key));
            }
            for f in own {
                let key = fold_key(scope, f).unwrap_or(SCALAR_SUBJECT).to_string();
                tree.entry((e.producer.clone(), key))
                    .or_default()
                    .push(f.id);
            }
        }
        Ok(tree
            .into_iter()
            .flat_map(|((producer, key), fact_ids)| {
                fact_ids
                    .into_iter()
                    .map(move |id| (producer.clone(), key.clone(), id))
            })
            .collect())
    }

    /// The eviction set of ONE capture, with the per-path scan list fetched — the
    /// async shell over [`restated_keys`] the incremental step uses.
    async fn restated_by(
        &self,
        scope: CaptureScope,
        c: &MetricCapture,
        own: &[FactRow],
    ) -> Result<Vec<String>, DomainError> {
        let scanned = match scope {
            CaptureScope::PerPath => self
                .facts
                .scanned_paths_for_captures(vec![c.id])
                .await?
                .into_iter()
                .map(|(_, path)| path)
                .collect(),
            // Complete never reaches the state fold (build_measure dispatches
            // it) — listed, not wildcarded, so a fourth scope must decide.
            CaptureScope::PerSubject | CaptureScope::Complete => Vec::new(),
        };
        let own: Vec<&FactRow> = own.iter().collect();
        Ok(restated_keys(scope, &own, scanned))
    }
}

/// The subject keys a capture RESTATES — the fold's eviction set, pure so the
/// SEED replay and the incremental step share one implementation. This is the
/// one place the two partial scopes differ.
fn restated_keys(scope: CaptureScope, own: &[&FactRow], scanned: Vec<String>) -> Vec<String> {
    let mut keys: Vec<String> = match scope {
        // The capture's snapshot's file rows — NOT the facts it emitted. A file
        // whose count dropped to 0 emits no fact but is still scanned, and a
        // deletion IS a scan result.
        CaptureScope::PerPath => scanned,
        // A test run restates exactly the cases it executed — keyed by the
        // scope's FOLD KEY, which the insertion side shares.
        // (Complete is unreachable — dispatched to its own build rule — but
        // listed so a fourth scope is a compile error, not a misfold.)
        CaptureScope::PerSubject | CaptureScope::Complete => own
            .iter()
            .filter_map(|f| fold_key(scope, f).map(str::to_string))
            .collect(),
    };
    // A capture may also carry PATH-LESS facts (an agent-asserted repo scalar).
    // No path means the fold can't place or supersede them, so they keep the
    // plain "latest assertion per producer wins" rule — emitting one restates
    // it. Mirrors `tree_state_series` exactly.
    if own.iter().any(|f| fold_key(scope, f).is_none()) {
        keys.push(SCALAR_SUBJECT.to_string());
    }
    keys
}

/// The cube's asset name: what an asset that reads the cube names as an
/// input, to recompute after it.
pub const ASSET: &str = "metric_cube";

/// The cube is an asset (P7.B1, `assets.rs`): its inputs are the capture and
/// fact tables, so a commit to either makes it stale and the asset runner
/// folds what landed — no bus event, no list of recording sites to keep in
/// step. Its first build at registration is the backfill: the incremental
/// fold from an empty watermark, deliberately not a second SQL-side fold
/// that could drift from it.
///
/// Nothing here is load-bearing for correctness: an unbuilt cube is a slow
/// read (every read takes the fact path), never a wrong one.
#[async_trait::async_trait]
impl crate::assets::Materializer for MetricCubeBuilder {
    fn asset(&self) -> &str {
        ASSET
    }

    /// The captures and facts it folds, and which measures and promoted
    /// dimensions there are: what it builds.
    fn inputs(&self) -> Vec<String> {
        ["metric_capture", "fact", "measure", "dimension"]
            .map(String::from)
            .to_vec()
    }

    async fn recompute(&self, _full: bool) -> Result<crate::assets::Recomputed, DomainError> {
        let folded = self.build_all().await;
        tracing::debug!(folded, "metric cube folded");
        Ok(crate::assets::Recomputed::default())
    }
}

/// The cube-served series, or **`None` when the cube cannot answer this read
/// exactly** — in which case the caller uses the facts, which answer everything.
///
/// This is Kimball aggregate navigation: the query layer picks the smallest table
/// that can answer. `None` is the ordinary, expected outcome for a large class of
/// reads and is never a failure — the cube is a LOSSY projection by construction,
/// and that lossiness is precisely what makes it fast. Reads that stay on the
/// facts permanently, by design:
/// - a **value threshold** — `min_value` (`oxplow.high_complexity_fns`,
///   `oxplow.long_functions`) or `max_value` (`oxplow.coverage.untested_files`)
///   — the cube summed the individual values away;
/// - **`group_by` on an unpromoted dim** (`subject` would need a bucket per test,
///   i.e. the fact table again);
/// - **`last`**, which is not decomposable;
/// - anything the cube has not caught up with (see the watermark below).
///
/// Correctness rule: **never let this return data the facts don't have.** Every
/// branch here either reproduces `tree_state_series` exactly or bails to `None`.
#[allow(clippy::too_many_arguments)]
pub async fn cube_series(
    facts: &SqliteFactStore,
    measure: &Measure,
    scope: CaptureScope,
    agg: Aggregation,
    filter: &FactFilter,
    group_by: Option<&str>,
    stream: Option<i64>,
    window: Option<crate::metric_engine::TimeWindow>,
) -> Result<Option<Vec<SeriesPoint>>, DomainError> {
    // --- eligibility: can the cube answer this EXACTLY? ---
    // A value threshold (min/max) filters on each fact's OWN value, which the
    // cube summed away — except for the bounds its grain carries: each bucket
    // knows whether its facts pass them (`ValueBound`). A bound that isn't in
    // the rows' grain is read from the facts (checked against the rows below).
    if !Cell::decomposes(agg) {
        return Ok(None);
    }
    let bounds = ValueBound::of(filter);
    let promoted: BTreeSet<String> = facts
        .list_dimensions()
        .await?
        .into_iter()
        .filter(|d| d.promoted && !crate::metric_engine::is_spine_dim(&facts.database(), &d.key))
        .map(|d| d.key)
        .collect();
    // Every dim the read filters or slices on must be IN the grain — the cube
    // knows nothing about a dim it didn't bucket by.
    let needed = filter
        .severity
        .as_ref()
        .map(|_| "oxplow.severity")
        .into_iter()
        .chain(filter.dim_eq.iter().map(|(k, _)| k.as_str()))
        .chain(group_by);
    if !needed.into_iter().all(|d| promoted.contains(d)) {
        return Ok(None);
    }

    // The producers whose captures the read may plot.
    let producers = facts.producers_for_measure(measure.id).await?;
    if producers.is_empty() {
        // Leave the empty-producer case to the facts: `oxplow.lint_hit` seeds its
        // producers from `analysis-report` captures there, and this path
        // must never be the reason a metric reads blank.
        return Ok(None);
    }
    // The cube must cover EVERY capture this read would use. "No cube rows for
    // capture N" is otherwise AMBIGUOUS — legitimately-empty state (a real 0
    // point) vs not-cubed-yet — and conflating those is how a materialized read
    // reports 0 instead of admitting it doesn't know. Captures are ordered by
    // `(captured_at, id)` within a stream, so each stream's newest one at or
    // under its watermark means all of them are.
    let newest = facts
        .newest_captures(producers, stream, oxplow_db::NewestPer::Stream)
        .await?;
    if newest.is_empty() {
        return Ok(None);
    }
    let mut watermarks: HashMap<i64, (Timestamp, i64)> = HashMap::new();
    for c in newest {
        let Some(w) = facts.cube_watermark(measure.id, c.stream_id).await? else {
            return Ok(None);
        };
        if (c.captured_at, c.id) > w {
            return Ok(None);
        }
        watermarks.insert(c.stream_id, w);
    }

    // --- serve ---
    // Buckets that pass the FILTER. The group dim is deliberately NOT part of
    // this cut — the fact path derives its capture list from filter-matching
    // facts alone, so a producer whose matching facts carry no group dim must
    // still keep its captures on the axis (its points then plot the OTHER
    // producers' grouped live state, exactly as `tree_state_series` does).
    // A bucket missing the slice dim can't be placed on the axis —
    // `tree_state_series` drops it from the buckets, so the read does too.
    let query = oxplow_db::CubeCellQuery {
        eq: filter
            .severity
            .iter()
            .map(|sev| ("oxplow.severity".to_string(), sev.clone()))
            .chain(filter.dim_eq.iter().cloned())
            .collect(),
        bounds: bounds.iter().map(ValueBound::key).collect(),
        group_by: group_by.map(str::to_string),
        from: window.and_then(|w| w.from),
        to: window.and_then(|w| w.to),
    };
    let cells = facts.cube_cells(measure.id, stream, &query).await?;
    if cells.unbounded {
        // The rows weren't built to a bound: only the facts know.
        return Ok(None);
    }
    // The producers the FILTER narrows to — the fact path derives these from
    // filter-matching facts, and a fact is live at its own capture, so "ever
    // emitted a matching fact" ≡ "ever had a matching bucket".
    if cells.narrowed.is_empty() {
        return Ok(None);
    }
    // The capture list, built exactly as the fact path builds it — but from
    // CAPTURES, never from facts. Deriving it by scanning facts is the 374k-row
    // decode the cube exists to remove, so doing it here would fix nothing.
    // Only the narrowed producers' in-window captures are plotted, so only
    // theirs are read.
    let captures: Vec<MetricCapture> = facts
        .captures_for_producers_between(
            cells.narrowed.iter().cloned().collect(),
            stream,
            query.from,
            query.to,
        )
        .await?
        .into_iter()
        // A capture recorded since the check has no rows in the cells read:
        // plotted, it would read as 0. The next read has it.
        .filter(|c| covered(&watermarks, c.stream_id, (c.captured_at, c.id)))
        .collect();
    // A capture placed in the past moves a watermark back: one recorded
    // since the check may sit under it with no cells read for it.
    for (stream_id, checked) in &watermarks {
        if facts.cube_watermark(measure.id, *stream_id).await? != Some(*checked) {
            return Ok(None);
        }
    }

    // Ungrouped merges ALL matching buckets, the null-dim one included.
    let mut by_capture: HashMap<i64, BTreeMap<Option<String>, Cell>> = HashMap::new();
    for r in &cells.rows {
        by_capture
            .entry(r.capture_id)
            .or_default()
            .entry(r.group.clone())
            .or_default()
            .merge(&Cell {
                count: r.fact_count,
                sum: r.value_sum,
                min: r.value_min,
                max: r.value_max,
                num: r.numerator,
                den: r.denominator,
            });
    }

    // The captures this read plots — the narrowed producers', in capture order,
    // and within the requested window. Windowing here rather than after
    // is safe: each cube row already carries its capture's fully-folded state, so
    // dropping out-of-window captures never changes an in-window point — and the
    // per-capture zero-fill below then only fills in-window captures, matching the
    // renderer's old client-side range filter exactly.
    let used: Vec<&MetricCapture> = captures.iter().collect();
    let mut out: Vec<SeriesPoint> = Vec::new();
    for c in &used {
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
        let groups = by_capture.get(&c.id);
        match group_by {
            None => {
                let cell = groups
                    .and_then(|g| g.get(&None))
                    .copied()
                    .unwrap_or_default();
                match (cell.count, scope.is_partial()) {
                    // PARTIAL: empty live state ⇒ the fold emits an explicit 0
                    // point (NOT `project`, whose avg would be NaN and max −∞ on
                    // an empty cell).
                    (0, true) => out.push(point(0.0, None, None, None)),
                    // COMPLETE: `aggregate_series` only emits a point for a
                    // capture that HAS matching facts — emitting a 0 here would
                    // invent points the fact path never had (and pre-empt the
                    // zero-fill's own, differently-scoped 0). Leave it sparse;
                    // `splice_zero_points` decides below.
                    (0, false) => continue,
                    _ => {
                        // A zero-denominator ratio cell is no data, not 0% —
                        // the same `ratio_empty` skip the fact paths apply.
                        if ratio_empty(agg, Some(cell.num), Some(cell.den)) {
                            continue;
                        }
                        let Some(t) = cell.project(agg) else {
                            return Ok(None);
                        };
                        out.push(point(t.0, t.1, t.2, None));
                    }
                }
            }
            // Grouped: BTreeMap order, matching `tree_state_series`' sorted groups.
            Some(_) => {
                for (group, cell) in groups.into_iter().flatten() {
                    if ratio_empty(agg, Some(cell.num), Some(cell.den)) {
                        continue;
                    }
                    let Some(t) = cell.project(agg) else {
                        return Ok(None);
                    };
                    out.push(point(t.0, t.1, t.2, group.clone()));
                }
            }
        }
    }
    // COMPLETE only: splice back the zero-hit "scanned, found nothing" captures
    //  — the SAME function the fact path calls, never a reimplementation.
    // The partial fold deliberately skips this: an empty partial capture restated
    // nothing, so it means "nothing changed", not "the repo is zero", and filling
    // it would yank the headline to 0.
    if !scope.is_partial() {
        let owned: Vec<MetricCapture> = used.into_iter().cloned().collect();
        out = splice_zero_points(out, &owned, agg, group_by, stream);
    }
    Ok(Some(out))
}

/// Bucket a live state into its cube rows: `(the fact's producer, dims_key)` →
/// [`Cell`].
///
/// Keyed on the FACT's producer, not the capture's — the state at capture N holds
/// every producer's live facts, including ones whose last run was long ago.
fn cube_rows(live: &[&FactRow], grain: &Grain) -> Vec<NewCubeRow> {
    let mut buckets: BTreeMap<(String, String), Vec<&FactRow>> = BTreeMap::new();
    for &f in live {
        buckets
            .entry((f.producer.clone(), dims_key(f, grain)))
            .or_default()
            .push(f);
    }
    buckets
        .into_iter()
        .map(|((producer, dims_key), fs)| {
            let cell = Cell::of(&fs);
            NewCubeRow {
                producer,
                dims_key,
                fact_count: cell.count,
                value_sum: cell.sum,
                value_min: cell.min,
                value_max: cell.max,
                numerator: cell.num,
                denominator: cell.den,
            }
        })
        .collect()
}

/// Whether the capture `at` on `stream` is at or under that stream's
/// watermark as the read checked it.
fn covered(watermarks: &HashMap<i64, (Timestamp, i64)>, stream: i64, at: (Timestamp, i64)) -> bool {
    watermarks.get(&stream).is_some_and(|w| at <= *w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric_engine::MetricEngine;

    /// A read plots only the captures its watermark check covered: one at
    /// or under its stream's watermark, never a later one or one on a
    /// stream the check didn't see.
    #[test]
    fn a_read_plots_only_the_captures_its_check_covered() {
        let w = (ts("2026-12-06T01:00:00.000000Z"), 10);
        let marks = HashMap::from([(1, w)]);
        assert!(covered(&marks, 1, w));
        assert!(covered(&marks, 1, (ts("2026-12-06T00:59:00.000000Z"), 11)));
        assert!(
            !covered(&marks, 1, (ts("2026-12-06T01:00:00.000000Z"), 11)),
            "later, same time"
        );
        assert!(
            !covered(&marks, 1, (ts("2026-12-06T01:00:01.000000Z"), 3)),
            "later"
        );
        assert!(!covered(&marks, 2, w), "a stream the check didn't see");
    }
    use oxplow_db::{
        Database, MetricSpec, NewFact, NewMetricCapture, NewMetricSpec, SqliteFactStore,
    };

    fn ts(s: &str) -> Timestamp {
        serde_json::from_str(&format!("\"{s}\"")).unwrap()
    }

    /// A migrated in-memory store with streams 1 + 2 so capture FKs resolve.
    async fn fixture() -> (MetricEngine, SqliteFactStore, MetricCubeBuilder) {
        let (engine, facts, builder, _db) = fixture_full().await;
        (engine, facts, builder)
    }

    /// [`fixture`] plus the `Database` handle, for tests that need sibling
    /// stores (snapshots) on the same in-memory DB.
    async fn fixture_full() -> (MetricEngine, SqliteFactStore, MetricCubeBuilder, Database) {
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
                    created_at: Timestamp::from_unix_ms(0),
                    updated_at: Timestamp::from_unix_ms(0),
                    archived_at: None,
                })
                .await
                .unwrap();
        }
        let facts = SqliteFactStore::new(db.clone());
        (
            MetricEngine::new(facts.clone()),
            facts.clone(),
            MetricCubeBuilder::new(facts),
            db,
        )
    }

    fn cap_in(stream: i64, captured_at: &str) -> NewMetricCapture {
        NewMetricCapture {
            captured_at: Some(ts(captured_at)),
            ..NewMetricCapture::done(stream, "metrics", "builtin")
        }
    }

    /// The FACT-served series for a spec — the ORACLE.
    ///
    /// Call it **before** the cube is built. Once the cube can answer a read,
    /// `series_for_spec` reads the cube, so an "oracle" taken after a build is
    /// just the cube confirming itself.
    async fn oracle(engine: &MetricEngine, spec: &MetricSpec) -> Vec<SeriesPoint> {
        engine.series_for_spec(spec, None).await.unwrap()
    }

    /// Assert the cube answers `spec` exactly as the facts did — and that it
    /// ANSWERED AT ALL.
    ///
    /// That second half is the point: `cube_series` returns `None` for every read
    /// it can't serve, so without the `expect` a regression that silently disabled
    /// the cube would leave every equality below passing vacuously, green and
    /// meaningless. Specs here must be unscaled — `spec_value_scale` is applied by
    /// `series_for_spec` above this layer, not by `cube_series`.
    async fn assert_cube_answers(
        engine: &MetricEngine,
        facts: &SqliteFactStore,
        measure_key: &str,
        spec: &MetricSpec,
        oracle: &[SeriesPoint],
    ) {
        let measure = facts.get_measure(measure_key).await.unwrap().unwrap();
        let scope = parse_capture_scope(measure_key, &measure.capture_scope).unwrap();
        let agg = crate::metric_engine::spec_aggregation(spec).unwrap();
        let filter = crate::metric_engine::spec_filter(spec).unwrap();
        let served = cube_series(facts, &measure, scope, agg, &filter, None, None, None)
            .await
            .unwrap()
            .expect("the cube must ANSWER this read — a None fall-through passes vacuously");
        assert_eq!(&served, oracle, "cube-served must equal fact-served");
        assert_eq!(
            &engine.series_for_spec(spec, None).await.unwrap(),
            oracle,
            "the wired read must reach the cube and land in the same place"
        );
    }

    async fn spec(facts: &SqliteFactStore, key: &str, measure: &str, agg: &str) -> MetricSpec {
        facts
            .upsert_spec(NewMetricSpec::base(key, key, measure, agg))
            .await
            .unwrap();
        facts.get_spec(key).await.unwrap().unwrap()
    }

    async fn per_subject_measure(facts: &SqliteFactStore, key: &str) -> i64 {
        facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "per-subject".into(),
                ..oxplow_db::NewMeasure::new(key, key)
            })
            .await
            .unwrap()
    }

    fn case(measure: i64, subject: &str, value: f64) -> NewFact {
        NewFact {
            subject: Some(oxplow_domain::uri::build::test_uri("t", subject)),
            ..NewFact::new(measure, value)
        }
    }

    /// A build pass skips a measure whose producers recorded no capture
    /// since its last pass (nor was the cube invalidated): it doesn't load
    /// their captures again just to find nothing past the watermark.
    #[tokio::test]
    async fn a_measure_with_nothing_new_isnt_reloaded() {
        let (_engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(cap_in(1, "2026-06-30T10:00:00Z"), vec![case(m, "t1", 1.0)])
            .await
            .unwrap();
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 1);
        assert_eq!(builder.loads(), 1);
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 0);
        assert_eq!(builder.loads(), 1, "nothing new: not reloaded");
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 2.0)])
            .await
            .unwrap();
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 1);
        assert_eq!(builder.loads(), 2);
    }

    /// A measure restated in place (one capture a day, each taking the
    /// place of the day's earlier one) is folded while the next restatement
    /// deletes the capture the pass already listed. The pass gives up, and
    /// the next one folds the capture that stands.
    #[tokio::test]
    async fn a_capture_replaced_while_its_pass_folds_is_left_to_the_next_pass() {
        let (_engine, facts, builder) = fixture().await;
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "complete".into(),
                ..oxplow_db::NewMeasure::new("acme.pages", "acme.pages")
            })
            .await
            .unwrap();
        let restate = |at: &str| NewMetricCapture {
            replaces: Some("day".into()),
            ..cap_in(1, at)
        };
        facts
            .record_facts(restate("2026-06-30T10:00:00Z"), vec![NewFact::new(m, 1.0)])
            .await
            .unwrap();
        let measure = facts.get_measure("acme.pages").await.unwrap().unwrap();
        let grain = builder.grain(&measure).await.unwrap();
        let epoch = facts.cube_epoch().await.unwrap();
        let listed = facts
            .uncubed_captures(m, vec!["metrics".into()])
            .await
            .unwrap();
        facts
            .record_facts(restate("2026-06-30T11:00:00Z"), vec![NewFact::new(m, 2.0)])
            .await
            .unwrap();
        assert_eq!(
            builder
                .build_stream_complete(&measure, 1, &listed, &grain, epoch)
                .await
                .unwrap(),
            0
        );
        assert!(facts.cube_watermark(m, 1).await.unwrap().is_none());
        assert_eq!(builder.build_measure("acme.pages").await.unwrap(), 1);
        // One already folded is in no pass: replacing it fences none.
        let epoch = facts.cube_epoch().await.unwrap();
        facts
            .record_facts(restate("2026-06-30T12:00:00Z"), vec![NewFact::new(m, 3.0)])
            .await
            .unwrap();
        assert_eq!(facts.cube_epoch().await.unwrap(), epoch);
        assert_eq!(builder.build_measure("acme.pages").await.unwrap(), 1);
    }

    /// The cube wiped after a pass began, before it listed its captures or
    /// after: its folds land nowhere, so no capture counts as folded
    /// without its rows.
    #[tokio::test]
    async fn a_pass_begun_before_a_wipe_lands_nothing() {
        for scope in ["complete", "per-subject"] {
            let (_engine, facts, builder) = fixture().await;
            let m = facts
                .upsert_measure(oxplow_db::NewMeasure {
                    capture_scope: scope.into(),
                    ..oxplow_db::NewMeasure::new("acme.n", "acme.n")
                })
                .await
                .unwrap();
            facts
                .record_facts(cap_in(1, "2026-06-30T10:00:00Z"), vec![case(m, "t1", 1.0)])
                .await
                .unwrap();
            let measure = facts.get_measure("acme.n").await.unwrap().unwrap();
            let grain = builder.grain(&measure).await.unwrap();
            let begun = facts.cube_epoch().await.unwrap();
            facts.reset_cube(m).await.unwrap();
            let folded = builder
                .build_measure_from(
                    &measure,
                    parse_capture_scope("acme.n", scope).unwrap(),
                    vec!["metrics".into()],
                    &grain,
                    begun,
                )
                .await
                .unwrap();
            assert_eq!(folded, 0, "{scope}");
            assert!(facts.cube_watermark(m, 1).await.unwrap().is_none());
            assert_eq!(builder.build_measure("acme.n").await.unwrap(), 1, "{scope}");
        }
    }

    #[tokio::test]
    async fn the_cube_serves_the_partial_folds_series_exactly() {
        // The 95% case: 119 of 125 real captures are PARTIAL, so this is what the
        // cube must get right. Capture 2 re-runs only `t1`, leaving `t2` live from
        // capture 1 — the fold's whole reason to exist. A cube built from each
        // capture's OWN facts (rather than the live state) reads 10, not 11.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "t1", 1.0), case(m, "t2", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 10.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 11.0],
            "the fold, from the facts"
        );
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 2);
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_windowed_cube_read_keeps_pre_window_folded_state(
    ) -> Result<(), oxplow_domain::DomainError> {
        // windowing a PARTIAL cube read must drop out-of-window captures
        // WITHOUT losing the state they contributed — each cube row already holds
        // the fully-folded live state at its capture, so an in-window point still
        // reflects subjects last restated before the window. This is what makes
        // cube windowing safe where a raw-fact window would be wrong.
        let (_engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "t1", 1.0), case(m, "t2", 1.0)],
            )
            .await?;
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 10.0)])
            .await?;
        facts
            .record_facts(cap_in(1, "2026-06-30T12:00:00Z"), vec![case(m, "t2", 5.0)])
            .await?;
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        builder.build_measure("acme.test_case").await?;

        let measure = facts.get_measure("acme.test_case").await?.unwrap();
        let scope = parse_capture_scope("acme.test_case", &measure.capture_scope)?;
        let agg = crate::metric_engine::spec_aggregation(&spec).unwrap();
        let filter = crate::metric_engine::spec_filter(&spec).unwrap();

        let full = cube_series(&facts, &measure, scope, agg, &filter, None, None, None)
            .await?
            .unwrap();
        assert_eq!(full.len(), 3);

        // 11:00 onward — the 10:00 capture is out of the window.
        let window = crate::metric_engine::TimeWindow::from_ms(
            Some(ts("2026-06-30T11:00:00Z").unix_ms()),
            None,
        );
        let windowed = cube_series(&facts, &measure, scope, agg, &filter, None, None, window)
            .await?
            .unwrap();

        let expected: Vec<_> = full
            .iter()
            .filter(|p| window.unwrap().contains(p.captured_at))
            .cloned()
            .collect();
        assert_eq!(
            windowed, expected,
            "windowed == full filtered to the window"
        );
        assert_eq!(windowed.len(), 2, "the 10:00 capture is excluded");
        assert_eq!(
            windowed[0].value, 11.0,
            "the 11:00 point still folds in t2=1 from the out-of-window 10:00 capture",
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_rebuild_folds_only_what_the_watermark_has_not_seen() {
        // Incrementality is the whole economy: a build must cost the NEW capture's
        // facts, not all of history. It must also be safe to re-run — the wiring
        // calls it after every recording, and a torn build re-runs the capture.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "t1", 1.0), case(m, "t2", 1.0)],
            )
            .await
            .unwrap();
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 1);
        assert_eq!(
            builder.build_measure("acme.test_case").await.unwrap(),
            0,
            "nothing new ⇒ the watermark makes the build a no-op"
        );

        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 10.0)])
            .await
            .unwrap();
        assert_eq!(
            builder.build_measure("acme.test_case").await.unwrap(),
            1,
            "only the new capture is folded — not the history before it"
        );
        // Re-running the whole build must not double-insert into the live state.
        builder.build_measure("acme.test_case").await.unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        assert_eq!(
            engine
                .series_for_spec(&spec, None)
                .await
                .unwrap()
                .iter()
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            vec![2.0, 11.0],
            "an incremental build lands where a from-scratch one does"
        );
    }

    #[tokio::test]
    async fn an_uncubed_capture_sends_the_read_back_to_the_facts() {
        // The watermark's real job. Without it, "no cube rows for capture N" is
        // AMBIGUOUS — legitimately-empty state (a real 0 point) vs not-cubed-yet —
        // and a cube that guessed would drop the newest point off every sparkline
        // in the window between a test run and its build.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(cap_in(1, "2026-06-30T10:00:00Z"), vec![case(m, "t1", 1.0)])
            .await
            .unwrap();
        builder.build_measure("acme.test_case").await.unwrap();
        // A capture lands but is NOT yet folded.
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 5.0)])
            .await
            .unwrap();

        let measure = facts.get_measure("acme.test_case").await.unwrap().unwrap();
        let filter = FactFilter::from_json("{}").unwrap();
        assert!(
            cube_series(
                &facts,
                &measure,
                CaptureScope::PerSubject,
                Aggregation::Sum,
                &filter,
                None,
                None,
                None
            )
            .await
            .unwrap()
            .is_none(),
            "an un-advanced watermark must decline, not serve a stale series"
        );
        // The facts still answer — completely.
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        assert_eq!(
            engine
                .series_for_spec(&spec, None)
                .await
                .unwrap()
                .iter()
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            vec![1.0, 5.0],
            "falling back is a SLOW read, never a wrong or short one"
        );
    }

    /// A producer whose first fact lands after the stream's watermark has
    /// passed its captures' times is folded all the same: the cube plots
    /// what the facts plot.
    #[tokio::test]
    async fn a_producer_whose_first_fact_comes_late_is_folded_from_its_first_capture() {
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let by = |producer: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            ..NewMetricCapture::done(1, producer, "builtin")
        };
        // `b` reports nothing at 09:00 (no facts: no producer of the measure
        // yet), `a` reports at 11:00 and is folded; then `b`'s first fact
        // lands, in a capture stamped before `a`'s.
        facts
            .record_facts(by("b", "2026-06-30T09:00:00Z"), vec![])
            .await
            .unwrap();
        facts
            .record_facts(by("a", "2026-06-30T11:00:00Z"), vec![case(m, "t1", 1.0)])
            .await
            .unwrap();
        builder.build_measure("acme.test_case").await.unwrap();
        facts
            .record_facts(by("b", "2026-06-30T10:00:00Z"), vec![case(m, "t2", 4.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        let first = oracle(&engine, &spec).await;
        builder.build_measure("acme.test_case").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &first).await;
        // Then `b` reports again later, as `a` does: still the facts' series.
        facts
            .record_facts(by("b", "2026-06-30T12:00:00Z"), vec![case(m, "t2", 6.0)])
            .await
            .unwrap();
        let before_build = oracle(&engine, &spec).await;
        builder.build_measure("acme.test_case").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &before_build).await;
    }

    #[tokio::test]
    async fn a_value_threshold_no_spec_uses_never_touches_the_cube() {
        // `oxplow.high_complexity_fns` (min_value 11) and `oxplow.long_functions`
        // (min_value 61) filter on each fact's OWN value — which the cube summed
        // away, except for the bounds the measure's specs use (`ValueBound`).
        // With no spec using this one it isn't in the grain, and the read stays
        // on the facts.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.complexity").await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "a", 14.0), case(m, "b", 3.0)],
            )
            .await
            .unwrap();
        builder.build_measure("acme.complexity").await.unwrap();

        let measure = facts.get_measure("acme.complexity").await.unwrap().unwrap();
        let filter = FactFilter::from_json(r#"{"min_value":11.0}"#).unwrap();
        assert!(
            cube_series(
                &facts,
                &measure,
                CaptureScope::PerSubject,
                Aggregation::Count,
                &filter,
                None,
                None,
                None
            )
            .await
            .unwrap()
            .is_none(),
            "the cube cannot threshold values it summed away — it must decline"
        );
        let mut s = NewMetricSpec::base("acme.hot", "Hot", "acme.complexity", "count");
        s.filter_json = Some(r#"{"min_value":11.0}"#.into());
        facts.upsert_spec(s).await.unwrap();
        let s = facts.get_spec("acme.hot").await.unwrap().unwrap();
        assert_eq!(
            engine
                .series_for_spec(&s, None)
                .await
                .unwrap()
                .iter()
                .map(|p| p.value)
                .collect::<Vec<_>>(),
            vec![1.0],
            "the facts answer it, exactly as before the cube existed"
        );
    }

    /// What a threshold spec's first read costs from the facts and from the
    /// cube: ignored; prints.
    /// `cargo nextest run -p oxplow-app --release --run-ignored only --no-capture threshold_read_cost`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement"]
    async fn threshold_read_cost() {
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.complexity").await;
        let hot = threshold_spec(
            &facts,
            "acme.hot",
            "acme.complexity",
            "count",
            r#"{"min_value":11.0}"#,
        )
        .await;
        // 600 captures of 3,000 functions, a tenth re-measured each time.
        for h in 0..600u32 {
            let rows: Vec<NewFact> = (0..3000u32)
                .filter(|f| h == 0 || (f + h) % 10 == 0)
                .map(|f| case(m, &format!("fn{f}"), f64::from((f * 7 + h * 13) % 40)))
                .collect();
            facts
                .record_facts(
                    cap_in(
                        1,
                        &format!(
                            "2026-06-{:02}T{:02}:{:02}:00Z",
                            1 + h / 24 % 28,
                            h % 24,
                            h % 60
                        ),
                    ),
                    rows,
                )
                .await
                .unwrap();
        }
        let t = std::time::Instant::now();
        let from_facts = engine.series_for_spec(&hot, None).await.unwrap();
        let facts_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        builder.build_measure("acme.complexity").await.unwrap();
        let build_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        let from_cube = engine.series_for_spec(&hot, None).await.unwrap();
        let cube_ms = t.elapsed().as_millis();
        assert_eq!(from_facts, from_cube);
        println!(
            "threshold count over {} captures: from the facts {facts_ms} ms, cube build {build_ms} ms, from the cube {cube_ms} ms",
            from_cube.len()
        );
    }

    /// A threshold spec over a measure: the specs a cube is built for.
    async fn threshold_spec(
        facts: &SqliteFactStore,
        key: &str,
        measure: &str,
        agg: &str,
        filter: &str,
    ) -> MetricSpec {
        let mut s = NewMetricSpec::base(key, key, measure, agg);
        s.filter_json = Some(filter.into());
        facts.upsert_spec(s).await.unwrap();
        facts.get_spec(key).await.unwrap().unwrap()
    }

    /// Restated values crossing the threshold both ways, and a value on it.
    async fn complexity_history(facts: &SqliteFactStore, m: i64) {
        for (at, rows) in [
            (
                "2026-06-30T10:00:00Z",
                vec![("a", 14.0), ("b", 3.0), ("c", 11.0), ("d", 61.0)],
            ),
            ("2026-06-30T11:00:00Z", vec![("a", 5.0), ("b", 20.0)]),
            ("2026-06-30T12:00:00Z", vec![("c", 2.0), ("e", 70.0)]),
        ] {
            facts
                .record_facts(
                    cap_in(1, at),
                    rows.into_iter().map(|(s, v)| case(m, s, v)).collect(),
                )
                .await
                .unwrap();
        }
    }

    /// The three specs the cube used to decline — `min_value` counts and a
    /// `max_value` count — are served from it: bucketing by whether a fact
    /// passes each threshold a spec of the measure uses keeps the answer
    /// exactly the facts', whichever way a restated subject crosses.
    #[tokio::test]
    async fn threshold_specs_are_cube_served_and_equal_the_facts() {
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.complexity").await;
        let specs = [
            threshold_spec(
                &facts,
                "acme.hot",
                "acme.complexity",
                "count",
                r#"{"min_value":11.0}"#,
            )
            .await,
            threshold_spec(
                &facts,
                "acme.cold",
                "acme.complexity",
                "count",
                r#"{"max_value":5.0}"#,
            )
            .await,
            threshold_spec(
                &facts,
                "acme.hot_total",
                "acme.complexity",
                "sum",
                r#"{"min_value":11.0}"#,
            )
            .await,
            threshold_spec(
                &facts,
                "acme.long",
                "acme.complexity",
                "count",
                r#"{"min_value":61.0}"#,
            )
            .await,
        ];
        complexity_history(&facts, m).await;
        let mut oracles = Vec::new();
        for s in &specs {
            oracles.push(oracle(&engine, s).await);
        }
        assert_eq!(
            oracles[0].iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![3.0, 3.0, 3.0],
            "the facts: a, c, d; then b, d, c; then b, d, e"
        );
        builder.build_measure("acme.complexity").await.unwrap();
        for (s, o) in specs.iter().zip(&oracles) {
            assert_cube_answers(&engine, &facts, "acme.complexity", s, o).await;
        }
    }

    /// A threshold a spec adds after the cube was built changes its grain:
    /// the cube is rebuilt for it rather than served without it.
    #[tokio::test]
    async fn a_threshold_added_after_the_cube_was_built_rebuilds_it() {
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.complexity").await;
        complexity_history(&facts, m).await;
        let plain = spec(&facts, "acme.total", "acme.complexity", "sum").await;
        let plain_oracle = oracle(&engine, &plain).await;
        builder.build_measure("acme.complexity").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.complexity", &plain, &plain_oracle).await;

        let hot = threshold_spec(
            &facts,
            "acme.hot",
            "acme.complexity",
            "count",
            r#"{"min_value":11.0}"#,
        )
        .await;
        let hot_oracle = engine.series_for_spec(&hot, None).await.unwrap();
        builder.build_measure("acme.complexity").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.complexity", &hot, &hot_oracle).await;
        // The rebuilt grain still answers what it answered.
        assert_cube_answers(&engine, &facts, "acme.complexity", &plain, &plain_oracle).await;
    }

    /// A threshold no spec of the measure uses isn't in the grain, so the
    /// cube declines it rather than guess.
    #[tokio::test]
    async fn a_threshold_outside_the_grain_declines() {
        let (_engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.complexity").await;
        complexity_history(&facts, m).await;
        threshold_spec(
            &facts,
            "acme.hot",
            "acme.complexity",
            "count",
            r#"{"min_value":11.0}"#,
        )
        .await;
        builder.build_measure("acme.complexity").await.unwrap();
        let measure = facts.get_measure("acme.complexity").await.unwrap().unwrap();
        let served = |filter: &str| {
            let (facts, measure) = (facts.clone(), measure.clone());
            let filter = FactFilter::from_json(filter).unwrap();
            async move {
                cube_series(
                    &facts,
                    &measure,
                    CaptureScope::PerSubject,
                    Aggregation::Count,
                    &filter,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap()
            }
        };
        assert!(served(r#"{"min_value":11.0}"#).await.is_some());
        assert!(
            served(r#"{"min_value":12.0}"#).await.is_none(),
            "not a bound any spec reads"
        );
        assert!(
            served(r#"{"max_value":11.0}"#).await.is_none(),
            "nor the other direction"
        );
    }

    #[tokio::test]
    async fn the_cube_tracks_max_across_an_eviction_that_removes_the_maximum() {
        // THE test for why `metric_live_fact` exists. `state[N] = state[N-1] −
        // restated + facts` decrements fine for count/sum, but min/max do NOT:
        // evict the subject holding the max and the new max is unrecoverable from
        // the aggregate alone. `oxplow.tests.slowest_ms` is exactly this shape (a
        // `max` over a per-subject measure), so a delta-maintained cube would have
        // been SILENTLY WRONG for it — it would still read 100 here.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_duration").await;
        // `t1` is the slowest test, then gets fast. The new max is `t2`'s 5 — a
        // value the previous cube row never carried.
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "t1", 100.0), case(m, "t2", 5.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 1.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.slowest", "acme.test_duration", "max").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![100.0, 5.0],
            "the fold, from the facts"
        );
        builder.build_measure("acme.test_duration").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.test_duration", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn the_cube_serves_a_complete_scope_series_including_its_zero_fill() {
        // . A `complete` capture restates the WHOLE population, so its cube
        // row is a GROUP BY over that capture's own facts — no live state, no
        // replay. Deliberately a SECOND build rule, not a reuse of the partial
        // one: a state fold would evict per producer and leave another producer's
        // earlier facts standing, so `agg(state) != agg(the capture's own facts)`
        // and complete-scope numbers would silently change.
        //
        // The zero-fill is the part that makes this more than a rename. An empty
        // "scanned, found nothing" capture emits no facts and therefore no cube
        // rows, and must still read as an explicit 0 — the same splice the fact
        // path applies. Getting this wrong drops the point entirely and
        // the metric looks like it stopped rather than went to zero.
        let (engine, facts, builder) = fixture().await;
        // `NewMeasure::new` defaults to complete scope.
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.lint_hit", "Lint hits"))
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![
                    NewFact::new(m, 1.0),
                    NewFact::new(m, 1.0),
                    NewFact::new(m, 1.0),
                ],
            )
            .await
            .unwrap();
        // The zero-hit scan: ran, found nothing.
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![])
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T12:00:00Z"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        let spec = spec(&facts, "acme.lints", "acme.lint_hit", "count").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![3.0, 0.0, 1.0],
            "the fact path: three hits, then a zero-filled empty scan, then one"
        );
        builder.build_measure("acme.lint_hit").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.lint_hit", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_complete_scope_capture_never_inherits_an_earlier_captures_facts() {
        // The distinction that kept complete scope OUT of the mechanism. Under
        // the partial fold, capture 2 would reach back and keep capture 1's facts
        // live (→ 4). Under complete-scope rules each capture restates everything,
        // so capture 2 is exactly its own 1 fact. If the two build rules ever get
        // merged, this reads 4 and every complete-scope metric is quietly wrong.
        let (engine, facts, builder) = fixture().await;
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.lint_hit", "Lint hits"))
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![
                    NewFact::new(m, 1.0),
                    NewFact::new(m, 1.0),
                    NewFact::new(m, 1.0),
                ],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T11:00:00Z"),
                vec![NewFact::new(m, 1.0)],
            )
            .await
            .unwrap();
        let spec = spec(&facts, "acme.lints", "acme.lint_hit", "count").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![3.0, 1.0],
            "each complete capture speaks for the whole population — no reach-back"
        );
        builder.build_measure("acme.lint_hit").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.lint_hit", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn the_cube_keeps_each_branchs_state_separate_and_a_new_branch_inherits() {
        // , flipped from the decline-guard it used to be (0865a39a): the
        // build's live state is now keyed by branch, so the cube must ANSWER a
        // multi-branch read and land exactly on the branch-aware fact fold.
        //
        // Both halves of the branch rule live in this one series:
        // - ISOLATION — main's last point is 2, not 1: feature-x's failure must
        //   not land on a point labelled `main`. A branch-blind build reads
        //   [2, 1, 1] here.
        // - INHERITANCE — feature-x's point is 1, not 0: its first capture SEEDS
        //   from the pre-fork history (B stays live), else a new branch reads as
        //   a collapsed suite. A seed-less build reads [2, 0, 2].
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let on = |branch: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        facts
            .record_facts(
                on("main", "2026-06-30T10:00:00Z"),
                vec![case(m, "A", 1.0), case(m, "B", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                on("feature-x", "2026-06-30T11:00:00Z"),
                vec![case(m, "A", 0.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(on("main", "2026-06-30T12:00:00Z"), vec![case(m, "B", 1.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0, 2.0],
            "the branch-aware fold, from the facts"
        );
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 3);
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_branchs_second_capture_folds_incrementally_after_its_seed() {
        // The seed runs ONCE per (stream, branch) — its `metric_cube_state` row is
        // the marker — and every later capture folds into the durable state. This
        // pins two things across two build passes with interleaved branches:
        // the fold-count of the second pass (2, not 4 — the watermark and the
        // branch state both survived the first pass), and that each capture lands
        // in ITS OWN branch partition. c4's A=5 is chosen so a misrouted apply is
        // visible: main would read a stale 2 instead of 6.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let on = |branch: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        facts
            .record_facts(
                on("main", "2026-06-30T10:00:00Z"),
                vec![case(m, "A", 1.0), case(m, "B", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                on("feature-x", "2026-06-30T11:00:00Z"),
                vec![case(m, "A", 0.0)],
            )
            .await
            .unwrap();
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 2);

        facts
            .record_facts(
                on("feature-x", "2026-06-30T12:00:00Z"),
                vec![case(m, "B", 0.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(on("main", "2026-06-30T13:00:00Z"), vec![case(m, "A", 5.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        // Still the FACT oracle despite the build above: c3/c4 sit past the
        // watermark, so `series_for_spec` declines the cube and replays the facts.
        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0, 0.0, 6.0],
            "feature-x decays to 0 on its own branch; main reads its own A=5 + B=1"
        );
        assert_eq!(
            builder.build_measure("acme.test_case").await.unwrap(),
            2,
            "only the two new captures fold — the branch states are durable, not re-seeded"
        );
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    /// a new branch's per-subject seed (one SQL over the visible
    /// captures) lands on the fact fold's numbers, with the fold key's
    /// fallbacks in play — a path-only fact and a scalar fact beside the
    /// subjects, and a subject restated twice.
    #[tokio::test]
    async fn a_per_subject_seed_matches_the_fact_fold_with_every_fold_key() {
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let on = |branch: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        facts
            .record_facts(
                on("main", "2026-06-30T10:00:00Z"),
                vec![
                    case(m, "A", 1.0),
                    case(m, "B", 1.0),
                    NewFact::new(m, 7.0),
                    NewFact {
                        path: Some("src/p.rs".into()),
                        ..NewFact::new(m, 3.0)
                    },
                ],
            )
            .await
            .unwrap();
        facts
            .record_facts(on("main", "2026-06-30T11:00:00Z"), vec![case(m, "A", 2.0)])
            .await
            .unwrap();
        // feature-x's first capture: its partition is seeded from main's two.
        facts
            .record_facts(
                on("feature-x", "2026-06-30T12:00:00Z"),
                vec![case(m, "B", 0.0)],
            )
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![12.0, 13.0, 12.0],
            "feature-x = main's A(2) + scalar(7) + p.rs(3) + its own B(0)"
        );
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 3);
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn the_cube_seed_and_the_fact_fold_resolve_ancestry_identically() {
        // , end-to-end: with the resolver attached to BOTH sides, a
        // sibling branch's absorbed work stays out of a new branch's seed — in
        // the facts AND in the cube, landing on the same numbers.
        //
        // History: main asserts S=1 (exact at commit A). feat-a re-runs S=5
        // (dirty at base A, later ABSORBED by its commit FA). feat-b (forked
        // at A) runs T=3. feat-b's point = seed {S:1, from main} + {T:3} = 4.
        // Blind visibility reads 8 — feat-a's S=5 leaking in — so 4 here is
        // the proof the resolver actually engaged on both sides.
        let (engine, facts, builder, db) = fixture_full().await;
        let snapshots = oxplow_db::SqliteSnapshotStore::new(db);

        // Times are NOW-relative because the absorbing stamp row is created
        // with now(): absorption = max(commit time, stamp-row creation), so
        // the reader that must get the STRICT answer sits AFTER both, and the
        // earlier captures sit before.
        let now = Timestamp::now().unix_ms();
        let t = |offset_min: i64| Timestamp::from_unix_ms(now + offset_min * 60_000);

        struct TwoBranchDag {
            a: Timestamp,
            fa: Timestamp,
        }
        impl crate::metric_visibility::AncestryOracle for TwoBranchDag {
            fn ancestry(
                &mut self,
                commits: &[&str],
            ) -> std::sync::Arc<oxplow_domain::vcs::Ancestry> {
                std::sync::Arc::new(oxplow_domain::vcs::Ancestry::from_fn(
                    commits,
                    |anc, desc| anc == "A" && desc == "FA",
                ))
            }
            fn commit_time(&mut self, sha: &str) -> Option<Timestamp> {
                match sha {
                    "A" => Some(self.a),
                    "FA" => Some(self.fa),
                    _ => None,
                }
            }
        }
        let resolver =
            std::sync::Arc::new(crate::metric_visibility::VisibilityResolver::with_oracle(
                snapshots.clone(),
                Box::new(TwoBranchDag {
                    a: t(-180),
                    fa: t(-30),
                }),
            ));
        let engine = engine.with_visibility(resolver.clone());
        let builder = builder.with_visibility(resolver);

        // The stamped snapshot that absorbs feat-a's dirty run: same stream,
        // same branch, created now — before the feat-b reader below at t(+60).
        let snap = snapshots
            .create_snapshot(oxplow_domain::StreamId::new(1))
            .await
            .unwrap();
        snapshots
            .set_snapshot_revision(snap, oxplow_domain::vcs::Revision::git("FA"))
            .await
            .unwrap();
        snapshots
            .set_snapshot_branch(snap, "feat-a".into())
            .await
            .unwrap();

        let m = per_subject_measure(&facts, "acme.test_case").await;
        let on = |branch: &str, at: Timestamp, exact: bool| NewMetricCapture {
            captured_at: Some(at),
            branch: Some(branch.into()),
            closest_vcs_rev: Some("A".into()),
            vcs_rev_exact: exact,
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        facts
            .record_facts(on("main", t(-120), true), vec![case(m, "S", 1.0)])
            .await
            .unwrap();
        facts
            .record_facts(on("feat-a", t(-60), false), vec![case(m, "S", 5.0)])
            .await
            .unwrap();
        // The reader: AFTER the stamp row and FA's commit time ⇒ strict.
        facts
            .record_facts(on("feat-b", t(60), false), vec![case(m, "T", 3.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![1.0, 5.0, 4.0],
            "feat-b inherits main's pre-fork S=1, never sibling feat-a's S=5"
        );
        assert_eq!(builder.build_measure("acme.test_case").await.unwrap(), 3);
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_severity_filtered_spec_is_cube_served_once_severity_is_promoted() {
        // . `oxplow.analysis.errors` / `.warnings` filter on `severity`,
        // which lives in a fact COLUMN, not `dims_json` — `dims_key` must pick it
        // up through the same `dim_value` the read uses, and the read's severity
        // filter must select cube buckets exactly as the fact path selects facts.
        // V64 promotes the dim on real deployments; the fixture promotes it here.
        let (engine, facts, builder) = fixture().await;
        facts
            .upsert_dimension(oxplow_db::NewDimension {
                promoted: true,
                ..oxplow_db::NewDimension::categorical("oxplow.severity", "Severity")
            })
            .await
            .unwrap();
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.analysis", "Analysis"))
            .await
            .unwrap();
        let hit = |sev: &str, v: f64| NewFact {
            severity: Some(sev.into()),
            ..NewFact::new(m, v)
        };
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![hit("error", 1.0), hit("error", 1.0), hit("warning", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![hit("error", 1.0)])
            .await
            .unwrap();
        let mut s = NewMetricSpec::base("acme.errors", "Errors", "acme.analysis", "count");
        s.filter_json = Some(r#"{"severity":"error"}"#.into());
        facts.upsert_spec(s).await.unwrap();
        let spec = facts.get_spec("acme.errors").await.unwrap().unwrap();

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0],
            "the fact path counts only the errors — the warning stays out"
        );
        builder.build_measure("acme.analysis").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.analysis", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_dim_eq_spec_on_a_promoted_dim_is_cube_served() {
        // . The 10 idiom specs filter `dim_eq` on `oxplow.rule` and the 8
        // token/tests specs on `dims_json` keys — all resolve through
        // `dim_value`, so one column-backed case pins the class: the filter must
        // select buckets (and narrow the producer set) exactly as the fact path
        // filters facts. `b`'s `panic` fact never matching is the point — a
        // bucket-blind read would sum it in.
        let (engine, facts, builder) = fixture().await;
        facts
            .upsert_dimension(oxplow_db::NewDimension {
                promoted: true,
                ..oxplow_db::NewDimension::categorical("oxplow.rule", "Rule")
            })
            .await
            .unwrap();
        let m = per_subject_measure(&facts, "acme.ast_hit").await;
        let hit = |subject: &str, rule: &str, v: f64| NewFact {
            rule: Some(rule.into()),
            ..case(m, subject, v)
        };
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![hit("a.rs", "unwrap_expect", 2.0), hit("b.rs", "panic", 3.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T11:00:00Z"),
                vec![hit("a.rs", "unwrap_expect", 1.0)],
            )
            .await
            .unwrap();
        let mut s = NewMetricSpec::base("acme.unwraps", "Unwraps", "acme.ast_hit", "sum");
        s.filter_json = Some(r#"{"dim_eq":["oxplow.rule","unwrap_expect"]}"#.into());
        facts.upsert_spec(s).await.unwrap();
        let spec = facts.get_spec("acme.unwraps").await.unwrap().unwrap();

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 1.0],
            "the fold over unwrap_expect facts only — b.rs's panic hit stays out"
        );
        builder.build_measure("acme.ast_hit").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.ast_hit", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn the_cube_serves_a_per_path_fold_evicting_a_scanned_but_silent_file() {
        //  review: the per-path build rule was covered only by the
        // manual harness. The property that distinguishes per-path from
        // per-subject is pinned here: eviction comes from the SNAPSHOT's
        // scanned set, not the emitted facts — a file whose count dropped to
        // 0 emits nothing but was scanned, and its old facts must go. A build
        // that evicted from emitted facts would keep a.rs=3 alive and read 5.
        let (engine, facts, builder, db) = fixture_full().await;
        let snapshots = oxplow_db::SqliteSnapshotStore::new(db);
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "per-path".into(),
                ..oxplow_db::NewMeasure::new("acme.hit", "Hits")
            })
            .await
            .unwrap();
        let file = |path: &str, snap: i64| oxplow_db::FileSnapshot {
            id: 0,
            stream_id: oxplow_domain::StreamId::new(1),
            path: path.into(),
            blob_hash: Some("h".into()),
            size_bytes: 1,
            captured_at: ts("2026-06-30T09:00:00Z"),
            storage: oxplow_db::SnapshotStorage::Oxplow,
            snapshot_id: Some(snap),
            mtime_ms: None,
            content_hash: None,
        };
        let snap1 = snapshots
            .create_snapshot(oxplow_domain::StreamId::new(1))
            .await
            .unwrap();
        for p in ["a.rs", "b.rs"] {
            snapshots.capture(file(p, snap1)).await.unwrap();
        }
        let snap2 = snapshots
            .create_snapshot(oxplow_domain::StreamId::new(1))
            .await
            .unwrap();
        snapshots.capture(file("a.rs", snap2)).await.unwrap();

        let scan = |snap: i64, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            snapshot_id: Some(snap),
            ..NewMetricCapture::done(1, "gauge", "builtin")
        };
        let hit = |path: &str, v: f64| NewFact {
            path: Some(path.into()),
            ..NewFact::new(m, v)
        };
        facts
            .record_facts(
                scan(snap1, "2026-06-30T10:00:00Z"),
                vec![hit("a.rs", 3.0), hit("b.rs", 2.0)],
            )
            .await
            .unwrap();
        // The second scan RESTATES a.rs (it's in snap2) but emits nothing for
        // it — the count dropped to 0. b.rs is untouched and stays live.
        facts
            .record_facts(scan(snap2, "2026-06-30T11:00:00Z"), vec![])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.hits", "acme.hit", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![5.0, 2.0],
            "a.rs evicted by the scan despite emitting no fact; b.rs lives on"
        );
        assert_eq!(builder.build_measure("acme.hit").await.unwrap(), 2);
        assert_cube_answers(&engine, &facts, "acme.hit", &spec, &oracle).await;
    }

    /// `oxplow.coverage.untested_files` is a per-path `max_value` count: files
    /// whose fact is 0. A file that gains coverage leaves the count and one
    /// that loses it joins, and the cube — bucketing by the bound — says the
    /// same as the facts, evictions by the scan's file list included.
    #[tokio::test]
    async fn a_per_path_max_value_count_is_cube_served_and_equals_the_facts() {
        let (engine, facts, builder, db) = fixture_full().await;
        let snapshots = oxplow_db::SqliteSnapshotStore::new(db);
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure {
                capture_scope: "per-path".into(),
                ..oxplow_db::NewMeasure::new("acme.covered", "Covered")
            })
            .await
            .unwrap();
        let file = |path: &str, snap: i64| oxplow_db::FileSnapshot {
            id: 0,
            stream_id: oxplow_domain::StreamId::new(1),
            path: path.into(),
            blob_hash: Some("h".into()),
            size_bytes: 1,
            captured_at: ts("2026-06-30T09:00:00Z"),
            storage: oxplow_db::SnapshotStorage::Oxplow,
            snapshot_id: Some(snap),
            mtime_ms: None,
            content_hash: None,
        };
        let mut snaps = Vec::new();
        for paths in [
            vec!["a.rs", "b.rs", "c.rs"],
            vec!["a.rs", "b.rs"],
            vec!["b.rs", "c.rs"],
        ] {
            let snap = snapshots
                .create_snapshot(oxplow_domain::StreamId::new(1))
                .await
                .unwrap();
            for p in paths {
                snapshots.capture(file(p, snap)).await.unwrap();
            }
            snaps.push(snap);
        }
        let scan = |snap: i64, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            snapshot_id: Some(snap),
            ..NewMetricCapture::done(1, "gauge", "builtin")
        };
        let cov = |path: &str, v: f64| NewFact {
            path: Some(path.into()),
            ..NewFact::new(m, v)
        };
        let spec = threshold_spec(
            &facts,
            "acme.untested",
            "acme.covered",
            "count",
            r#"{"max_value":0.0}"#,
        )
        .await;
        for (snap, at, rows) in [
            (
                snaps[0],
                "2026-06-30T10:00:00Z",
                vec![cov("a.rs", 0.0), cov("b.rs", 40.0), cov("c.rs", 0.0)],
            ),
            (
                snaps[1],
                "2026-06-30T11:00:00Z",
                vec![cov("a.rs", 12.0), cov("b.rs", 0.0)],
            ),
            (
                snaps[2],
                "2026-06-30T12:00:00Z",
                vec![cov("b.rs", 0.0), cov("c.rs", 0.0)],
            ),
        ] {
            facts.record_facts(scan(snap, at), rows).await.unwrap();
        }
        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 2.0, 2.0],
            "a, c; then c (kept), b; then b, c (a evicted by the scan)"
        );
        builder.build_measure("acme.covered").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.covered", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_fact_carrying_both_identities_still_evicts_by_its_scopes_key() {
        // . A per-subject fact may legally carry BOTH `subject` and
        // `path` (MCP-asserted facts; a test with a file location). Eviction
        // keys on the scope's identity (`subject`), so insertion must too —
        // the old path-first insert key filed the fact where no per-subject
        // eviction could ever find it, and re-runs accumulated forever:
        // [1, 3] instead of [1, 2], on both paths, silently.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let located = |v: f64| NewFact {
            path: Some("tests/a.rs".into()),
            ..case(m, "T", v)
        };
        facts
            .record_facts(cap_in(1, "2026-06-30T10:00:00Z"), vec![located(1.0)])
            .await
            .unwrap();
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![located(2.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![1.0, 2.0],
            "the re-run SUPERSEDES the earlier result — never accumulates"
        );
        builder.build_measure("acme.test_case").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_ratio_over_a_zero_denominator_emits_no_point_on_either_path() {
        // . A coverage capture over zero instrumented lines is NO DATA,
        // not 0% (the worst possible reading) — matching the substrate's
        // stance elsewhere (a ratio over nothing has no value). Both
        // paths must skip the point identically, and the headline collapse
        // must read None rather than 0.
        let (engine, facts, builder) = fixture().await;
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure::new("acme.coverage", "Coverage"))
            .await
            .unwrap();
        let ratio = |n: f64, d: f64| NewFact {
            numerator: Some(n),
            denominator: Some(d),
            ..NewFact::new(m, if d != 0.0 { n / d } else { 0.0 })
        };
        facts
            .record_facts(cap_in(1, "2026-06-30T10:00:00Z"), vec![ratio(2.0, 4.0)])
            .await
            .unwrap();
        // Zero instrumented lines: components present, denominator 0.
        facts
            .record_facts(cap_in(1, "2026-06-30T11:00:00Z"), vec![ratio(0.0, 0.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cov", "acme.coverage", "ratio").await;

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![0.5],
            "the zero-denominator capture contributes NO point — not a 0%"
        );
        builder.build_measure("acme.coverage").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.coverage", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_superseded_repo_scalar_reads_zero_through_a_filter_on_both_paths() {
        //  review. "Latest assertion per producer wins" must be
        // FILTER-INDEPENDENT: a newer path-less assertion supersedes the older
        // one no matter which spec's page you read through. The fact fold used
        // to decide the scalar eviction from the FILTERED fact list, so a
        // warning-severity assertion failed to supersede an error-severity one
        // under an error-filtered spec ([5, 5]) while the cube's live state —
        // whose eviction is unfiltered by design — read [5, 0]. Divergence,
        // silent. The unfiltered eviction is the correct semantic on both.
        let (engine, facts, builder) = fixture().await;
        facts
            .upsert_dimension(oxplow_db::NewDimension {
                promoted: true,
                ..oxplow_db::NewDimension::categorical("oxplow.severity", "Severity")
            })
            .await
            .unwrap();
        let m = per_subject_measure(&facts, "acme.assertion").await;
        let scalar = |sev: &str, v: f64| NewFact {
            severity: Some(sev.into()),
            ..NewFact::new(m, v)
        };
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![scalar("error", 5.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                cap_in(1, "2026-06-30T11:00:00Z"),
                vec![scalar("warning", 7.0)],
            )
            .await
            .unwrap();
        let mut s = NewMetricSpec::base("acme.errors", "Errors", "acme.assertion", "sum");
        s.filter_json = Some(r#"{"severity":"error"}"#.into());
        facts.upsert_spec(s).await.unwrap();
        let spec = facts.get_spec("acme.errors").await.unwrap().unwrap();

        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![5.0, 0.0],
            "the warning assertion SUPERSEDES the error one even under an \
             error filter — eviction is filter-independent"
        );
        builder.build_measure("acme.assertion").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.assertion", &spec, &oracle).await;
    }

    #[tokio::test]
    async fn a_grouped_read_keeps_captures_whose_producer_carries_no_group_dim() {
        //  review. The fact path derives its capture list from producers
        // with FILTER-matching facts — group_by plays no part. The cube's
        // grouped arm used to derive `narrowed` AFTER dropping buckets that
        // lack the group dim, so a producer whose facts carry no group dim
        // lost its captures entirely: the fact path plots a grouped point at
        // q's capture (from p's live facts), the cube plotted nothing there.
        let (engine, facts, builder) = fixture().await;
        facts
            .upsert_dimension(oxplow_db::NewDimension {
                promoted: true,
                ..oxplow_db::NewDimension::categorical("oxplow.rule", "Rule")
            })
            .await
            .unwrap();
        let m = per_subject_measure(&facts, "acme.ast_hit").await;
        let by = |producer: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            ..NewMetricCapture::done(1, producer, "builtin")
        };
        facts
            .record_facts(
                by("p", "2026-06-30T10:00:00Z"),
                vec![NewFact {
                    rule: Some("unwrap_expect".into()),
                    ..case(m, "a.rs", 2.0)
                }],
            )
            .await
            .unwrap();
        // q's fact matches the (empty) filter but carries NO rule dim.
        facts
            .record_facts(by("q", "2026-06-30T11:00:00Z"), vec![case(m, "x", 9.0)])
            .await
            .unwrap();

        let filter = FactFilter::from_json("{}").unwrap();
        // The ORACLE, grouped — taken before the build.
        let fact_series = engine
            .series(
                "acme.ast_hit",
                Aggregation::Sum,
                &filter,
                Some("oxplow.rule"),
            )
            .await
            .unwrap();
        assert_eq!(
            fact_series
                .iter()
                .map(|p| (p.group.as_deref().unwrap_or(""), p.value))
                .collect::<Vec<_>>(),
            vec![("unwrap_expect", 2.0), ("unwrap_expect", 2.0)],
            "two points: p's capture AND q's capture both plot the live \
             unwrap_expect bucket"
        );
        builder.build_measure("acme.ast_hit").await.unwrap();
        let measure = facts.get_measure("acme.ast_hit").await.unwrap().unwrap();
        let served = cube_series(
            &facts,
            &measure,
            CaptureScope::PerSubject,
            Aggregation::Sum,
            &filter,
            Some("oxplow.rule"),
            None,
            None,
        )
        .await
        .unwrap()
        .expect("the cube must answer the grouped read");
        assert_eq!(
            served, fact_series,
            "grouped cube-served must equal fact-served"
        );
        assert_eq!(
            engine
                .series(
                    "acme.ast_hit",
                    Aggregation::Sum,
                    &filter,
                    Some("oxplow.rule")
                )
                .await
                .unwrap(),
            fact_series,
            "the wired grouped read lands in the same place"
        );
    }

    #[tokio::test]
    async fn a_breakdowns_state_matches_the_branch_aware_headline() {
        // . The breakdown must describe THE SAME state as the headline —
        // the newest capture's (stream, branch) partition, visibility-seeded.
        // Before this, `scoped_facts` read the branch-BLIND SQL fold: after
        // feature-x's run, the drill-in showed A=0 (the branch's failure)
        // under a headline of 2 that correctly excluded it — the headline and
        // its own breakdown disagreed.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        let on = |branch: &str, at: &str| NewMetricCapture {
            captured_at: Some(ts(at)),
            branch: Some(branch.into()),
            ..NewMetricCapture::done(1, "tests", "builtin")
        };
        facts
            .record_facts(
                on("main", "2026-06-30T10:00:00Z"),
                vec![case(m, "A", 1.0), case(m, "B", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(
                on("feature-x", "2026-06-30T11:00:00Z"),
                vec![case(m, "A", 0.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(on("main", "2026-06-30T12:00:00Z"), vec![case(m, "B", 1.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;
        builder.build_measure("acme.test_case").await.unwrap();

        assert_eq!(
            engine.headline_for_spec(&spec).await.unwrap(),
            Some(2.0),
            "the headline is main's state — the newest capture's partition"
        );
    }

    #[tokio::test]
    async fn the_cube_keeps_each_streams_state_separate() {
        // The cube-side of. Two worktrees run the same gauge over the same
        // subjects, so they share `(producer, subject)` keys — a stream-blind live
        // state lets worktree 2's run evict worktree 1's subjects, and the point
        // describes a repo state that never existed. `metric_live_fact` keys by
        // stream for exactly this reason. The UNSCOPED read is where they collide.
        let (engine, facts, builder) = fixture().await;
        let m = per_subject_measure(&facts, "acme.test_case").await;
        facts
            .record_facts(
                cap_in(1, "2026-06-30T10:00:00Z"),
                vec![case(m, "t1", 1.0), case(m, "t2", 1.0)],
            )
            .await
            .unwrap();
        facts
            .record_facts(cap_in(2, "2026-06-30T11:00:00Z"), vec![case(m, "t1", 10.0)])
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cases", "acme.test_case", "sum").await;

        let oracle = oracle(&engine, &spec).await;
        // Point 2 is worktree 2's state — `t1` alone. A stream-blind state would
        // yield 11 (worktree 2's t1=10 + worktree 1's stale t2=1).
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![2.0, 10.0],
            "the fold, from the facts"
        );
        builder.build_measure("acme.test_case").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.test_case", &spec, &oracle).await;
    }

    /// A per-request mean (non-additive, `avg`) whose captures each replace
    /// the request's earlier one and are placed at the request's start: a
    /// period's point is the mean of the requests that started in it, and
    /// a request recorded again keeps its period with its new figures —
    /// its old ones leave. The capture lands behind the cube's watermark;
    /// the cube folds it again rather than serve a period without it.
    #[tokio::test]
    async fn a_per_request_mean_is_each_periods_own_and_a_rerecorded_request_keeps_its_period() {
        use crate::metric_bucket::TimeBucket;
        use crate::metric_engine::SeriesRead;
        let (engine, facts, builder) = fixture().await;
        let m = facts
            .upsert_measure(oxplow_db::NewMeasure {
                temporal_semantics: "non-additive".into(),
                fold: Some("sum".into()),
                capture_scope: "complete".into(),
                ..oxplow_db::NewMeasure::new("acme.request_cost", "Request cost")
            })
            .await
            .unwrap();
        let spec = spec(&facts, "acme.cost", "acme.request_cost", "avg").await;
        let record = |request: &'static str, started: &'static str, value: f64| {
            let facts = facts.clone();
            async move {
                let subject = format!("oxplow:oxplow/request?id={request}");
                facts
                    .record_facts(
                        NewMetricCapture {
                            replaces: Some(subject.clone()),
                            captured_at: Some(ts(started)),
                            ..NewMetricCapture::done(1, "acme.outcome", "acme")
                        },
                        vec![NewFact {
                            subject: Some(subject),
                            numerator: Some(value),
                            denominator: Some(1.0),
                            ..NewFact::new(m, value)
                        }],
                    )
                    .await
                    .unwrap();
            }
        };
        let monthly = |engine: MetricEngine, spec: MetricSpec| async move {
            engine
                .series_for_spec_read(
                    &spec,
                    &SeriesRead {
                        bucket: Some(TimeBucket::Month),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .into_iter()
                .map(|p| (p.captured_at.to_string()[..7].to_string(), p.value))
                .collect::<Vec<_>>()
        };
        record("req1", "2026-01-05T09:00:00Z", 10.0).await;
        record("req2", "2026-01-20T09:00:00Z", 30.0).await;
        record("req3", "2026-02-03T09:00:00Z", 50.0).await;
        assert_eq!(
            monthly(engine.clone(), spec.clone()).await,
            vec![("2026-01".to_string(), 20.0), ("2026-02".to_string(), 50.0)]
        );
        builder.build_measure("acme.request_cost").await.unwrap();

        // A later turn of req1 records it again: it stays in January.
        record("req1", "2026-01-05T09:00:00Z", 40.0).await;
        let oracle = oracle(&engine, &spec).await;
        assert_eq!(
            oracle.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![40.0, 30.0, 50.0],
            "one point per request, in start order"
        );
        assert_eq!(
            monthly(engine.clone(), spec.clone()).await,
            vec![("2026-01".to_string(), 35.0), ("2026-02".to_string(), 50.0)]
        );
        builder.build_measure("acme.request_cost").await.unwrap();
        assert_cube_answers(&engine, &facts, "acme.request_cost", &spec, &oracle).await;
        assert_eq!(
            monthly(engine.clone(), spec.clone()).await,
            vec![("2026-01".to_string(), 35.0), ("2026-02".to_string(), 50.0)]
        );
    }
}
