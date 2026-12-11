//! Assets (P7.B1, `.context/semantic-layer.md` "Assets"): derived data
//! whose inputs are tables, recomputed when a commit touches one.
//!
//! Two spine mechanisms, chosen by what a computation reads
//! (`.context/semantic-layer.md` "Assets"): inputs that are **tables** make an
//! asset — level-triggered by the database's own change notifications
//! (`Database::subscribe_changes`), recomputed in its own transactions,
//! with a persisted `asset_state` row; inputs from **outside the tables**
//! (a snapshot's blobs, a program, a provider) are ingestion — a
//! collector or a pump consumer.
//!
//! A [`Materializer`] names its asset and input tables and recomputes it.
//! The [`Assets`] runner hears which tables each commit touched (from the
//! one change loop in `datasets_changed.rs`), marks the materializers that
//! read them dirty, and recomputes each once its inputs have been quiet
//! for the coalesce window (a sweep's burst of writes is one recompute,
//! not one per commit), or [`MAX_WAIT_FACTOR`] windows after the first
//! change when they never go quiet — then records `asset_state { computed_at,
//! events_to, snapshot_id, elapsed_ms }`. A recompute that fails is
//! logged; the next change tries again.
//!
//! An asset on a **clock** (`every()`, a dataset's `materialize: { every: 1h }`,
//! P8.B2) ignores its inputs' changes: it recomputes when its last
//! recompute (`asset_state.computed_at`, persisted) is `every` old — at
//! once when it never ran or is overdue, so a restart doesn't rebuild a
//! fresh one — and every `every` after.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use oxplow_db::Database;
use oxplow_domain::{DomainError, Timestamp};
use tokio::sync::Notify;

/// How long an asset's inputs must be quiet before it recomputes.
pub const COALESCE: Duration = Duration::from_secs(1);

/// The most coalesce windows a dirty asset waits for its inputs to go quiet
/// before it recomputes anyway: an input written all the time (the event
/// log while agents work) would otherwise never let it run.
pub const MAX_WAIT_FACTOR: u32 = 3;

/// What a recompute covered, beyond when it ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recomputed {
    /// The snapshot it was computed against, when it has one.
    pub snapshot_id: Option<i64>,
    /// For a materialized dataset: `full` or `incremental`.
    pub mode: Option<&'static str>,
    /// For an incremental dataset: the highest watermark value it holds.
    pub watermark: Option<i64>,
    /// For a materialized dataset: how many rows it holds.
    pub row_count: Option<i64>,
}

/// One asset: its name, the tables it reads, and how to recompute it.
#[async_trait]
pub trait Materializer: Send + Sync {
    /// `metric_cube`, or a materialized dataset's view.
    fn asset(&self) -> &str;
    /// The tables whose commits make it stale — or another asset by name:
    /// this one then recomputes after that one does, never while that one
    /// is pending (its first build waits for the other's).
    fn inputs(&self) -> Vec<String>;
    /// Recomputed on this clock instead of on its inputs' changes.
    fn every(&self) -> Option<Duration> {
        None
    }
    /// A fingerprint of what it computes (a dataset's SELECT), recorded with
    /// each recompute: a clocked asset whose definition changed is due at
    /// once. `None` when there's nothing to tell apart.
    fn definition(&self) -> Option<String> {
        None
    }
    /// Tables it writes, when they're its own (a materialized dataset's):
    /// a rebuilt or emptied one means it isn't current, whatever its
    /// inputs did.
    fn outputs(&self) -> Vec<String> {
        Vec::new()
    }
    /// `full`: refill whole — an input saw a rewrite, or this is the first
    /// build since it registered. Only an incremental dataset does less
    /// otherwise.
    async fn recompute(&self, full: bool) -> Result<Recomputed, DomainError>;
}

struct Entry {
    materializer: Arc<dyn Materializer>,
    inputs: BTreeSet<String>,
    dirty: Arc<Notify>,
    /// Sticky until a recompute succeeds: an input was rewritten (an
    /// UPDATE or a DELETE, not only inserts) or it hasn't built since it
    /// registered (an open, a contract change).
    needs_full: Arc<std::sync::atomic::AtomicBool>,
    /// Its recompute loop, stopped when the asset goes.
    task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Recomputes asked for, and asked-for ones done: pending while
    /// `done < wanted`. An asset reading this one waits until it isn't.
    wanted: std::sync::atomic::AtomicU64,
    done: std::sync::atomic::AtomicU64,
    /// Woken after each recompute.
    settled: Notify,
}

impl Entry {
    fn mark(&self) {
        self.wanted
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.dirty.notify_one();
    }

    fn pending(&self) -> bool {
        self.done.load(std::sync::atomic::Ordering::SeqCst)
            < self.wanted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

type Entries = Arc<std::sync::RwLock<Vec<Arc<Entry>>>>;

/// Wait until no asset `entry` reads is pending.
async fn wait_for_upstream(entries: &Entries, entry: &Entry) {
    loop {
        let upstream: Vec<Arc<Entry>> = entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| {
                e.materializer.asset() != entry.materializer.asset()
                    && entry.inputs.contains(e.materializer.asset())
            })
            .cloned()
            .collect();
        let Some(up) = upstream.iter().find(|e| e.pending()) else {
            return;
        };
        let settled = up.settled.notified();
        if up.pending() {
            // Bounded, so a wake-up between the check and the wait is
            // never lost for long.
            let _ = tokio::time::timeout(Duration::from_millis(250), settled).await;
        }
    }
}

/// The generations of `tables` (`table_generations`), `None` when one
/// isn't tracked — then the asset can never be shown current.
async fn generations(db: &Database, tables: Vec<String>) -> Option<BTreeMap<String, i64>> {
    db.read(move |tx| oxplow_db::table_generations::generations_tx(tx, &tables))
        .await
        .ok()?
        .into_iter()
        .map(|(t, g)| g.map(|g| (t, g)))
        .collect()
}

/// What an asset is built from: this build, its definition, its inputs'
/// generations as its recompute began and its own tables' as it ended.
fn built_from(
    definition: Option<String>,
    inputs: &BTreeMap<String, i64>,
    outputs: &BTreeMap<String, i64>,
) -> String {
    serde_json::json!({
        "build": oxplow_db::table_generations::build_identity(),
        "definition": definition,
        "inputs": inputs,
        "outputs": outputs,
    })
    .to_string()
}

/// Whether `entry` is current as stored: nothing it reads or writes has
/// changed since its last recompute, by this build and definition.
async fn is_current(db: &Database, entry: &Entry) -> bool {
    let m = entry.materializer.as_ref();
    let (Some(inputs), Some(outputs)) = (
        generations(db, entry.inputs.iter().cloned().collect()).await,
        generations(db, m.outputs()).await,
    ) else {
        return false;
    };
    let asset = m.asset().to_string();
    let stored: Option<String> = db
        .read(move |tx| {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT built_from FROM asset_state WHERE asset = ?1",
                [asset],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .ok()
        .flatten();
    stored == Some(built_from(m.definition(), &inputs, &outputs))
}

/// Track the tables `entry` reads and writes, so its changes are known
/// across restarts.
async fn track(db: &Database, entry: &Entry) {
    let tables: Vec<String> = entry
        .inputs
        .iter()
        .cloned()
        .chain(entry.materializer.outputs())
        .collect();
    // After the first start every table is tracked: that is a read, and
    // the write lock is taken only for a table that is not.
    let wanted = tables.clone();
    let todo = match db
        .read(move |tx| oxplow_db::table_generations::untracked_tx(tx, &wanted))
        .await
    {
        Ok(todo) if todo.is_empty() => return,
        Ok(todo) => todo,
        Err(_) => tables,
    };
    if let Err(error) = db
        .transaction(move |tx| oxplow_db::table_generations::track_tx(tx, &todo))
        .await
    {
        tracing::warn!(asset = %entry.materializer.asset(), %error, "tracking an asset's tables failed");
    }
}

/// Its first build — skipped when what it stores is current (a restart
/// with nothing changed): marked done, nothing announced.
async fn first_build(db: &Database, entries: &Entries, entry: &Entry, now: &Now) {
    track(db, entry).await;
    if is_current(db, entry).await {
        entry
            .needs_full
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let asked = entry.wanted.load(std::sync::atomic::Ordering::SeqCst);
        entry
            .done
            .fetch_max(asked, std::sync::atomic::Ordering::SeqCst);
        entry.settled.notify_waiters();
        tracing::debug!(asset = %entry.materializer.asset(), "unchanged since its last build; not rebuilt");
        return;
    }
    run_once(db, entries, entry, now).await;
}

/// Recompute `entry` once nothing it reads is pending, then tell the
/// assets that read it.
async fn run_once(db: &Database, entries: &Entries, entry: &Entry, now: &Now) {
    wait_for_upstream(entries, entry).await;
    let asked = entry.wanted.load(std::sync::atomic::Ordering::SeqCst);
    recompute(db, entry, now).await;
    entry
        .done
        .fetch_max(asked, std::sync::atomic::Ordering::SeqCst);
    entry.settled.notify_waiters();
    let asset = entry.materializer.asset();
    for downstream in entries.read().unwrap_or_else(|e| e.into_inner()).iter() {
        if downstream.materializer.asset() != asset && downstream.inputs.contains(asset) {
            downstream.mark();
        }
    }
}

/// A materialized dataset as the registry has it: its compiled SELECT, its
/// contract (the columns its table is made of, and its key, the table's
/// primary key) and the tables it reads, transitively. Any of them changing
/// re-registers it, so a table the compiler recreated — its contract
/// changed though its SELECT didn't (an input's column changed type, a key
/// was added) — gets its first build.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DatasetAsset {
    sql: String,
    contract: Option<String>,
    tables: Vec<String>,
    /// Its policy as recorded (`on_change`, `every 1h`).
    materialize: String,
}

/// What time it is, for an asset's clock and its records.
pub type Now = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// The registered assets. Cloning shares them.
#[derive(Clone)]
pub struct Assets {
    db: Database,
    coalesce: Duration,
    now: Now,
    entries: Entries,
    /// The materialized datasets registered from the dataset registry
    /// ([`Assets::sync_datasets`]), by view.
    datasets: Arc<tokio::sync::Mutex<BTreeMap<String, DatasetAsset>>>,
    /// The searchable extension ref kinds whose index is registered
    /// ([`Assets::sync_search_kinds`], `kind_search`), by kind.
    pub(crate) search_kinds:
        Arc<tokio::sync::Mutex<BTreeMap<String, crate::kind_search::SearchableKind>>>,
    /// Cancelled by [`Assets::stop`]: every recompute loop ends on it, and
    /// none starts after. A loop holds the database, so only this frees it.
    stopping: tokio_util::sync::CancellationToken,
}

impl Assets {
    pub fn new(db: Database, coalesce: Duration) -> Self {
        Self {
            db,
            coalesce,
            now: Arc::new(Timestamp::now),
            entries: Arc::default(),
            datasets: Arc::default(),
            search_kinds: Arc::default(),
            stopping: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// End every recompute loop, and start none after (the services
    /// stopping, [`crate::Services::stop`]).
    pub fn stop(&self) {
        self.stopping.cancel();
    }

    /// The database its assets are computed in.
    pub(crate) fn db(&self) -> &Database {
        &self.db
    }

    /// These assets on clock `now` (tests: one that follows tokio's
    /// paused clock).
    pub fn with_now(self, now: Now) -> Self {
        Self { now, ..self }
    }

    /// Add `materializer` and start its recompute loop: once now (its
    /// first build), then after each quiet burst of changes to its inputs.
    pub fn register(&self, materializer: Arc<dyn Materializer>) {
        if self.stopping.is_cancelled() {
            return;
        }
        let entry = Arc::new(Entry {
            inputs: materializer.inputs().into_iter().collect(),
            materializer,
            dirty: Arc::new(Notify::new()),
            needs_full: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            task: std::sync::Mutex::new(None),
            // Its first build is asked for.
            wanted: std::sync::atomic::AtomicU64::new(1),
            done: std::sync::atomic::AtomicU64::new(0),
            settled: Notify::new(),
        });
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(entry.clone());
        let (db, coalesce, now, looping, entries) = (
            self.db.clone(),
            self.coalesce,
            self.now.clone(),
            entry.clone(),
            self.entries.clone(),
        );
        let stopping = self.stopping.clone();
        let recompute = async move {
            let entry = looping;
            if let Some(every) = entry.materializer.every() {
                let mut wait = until_due(
                    &db,
                    entry.materializer.asset(),
                    entry.materializer.definition(),
                    every,
                    now(),
                )
                .await;
                loop {
                    tokio::time::sleep(wait).await;
                    entry.mark();
                    run_once(&db, &entries, &entry, &now).await;
                    wait = every;
                }
            }
            first_build(&db, &entries, &entry, &now).await;
            loop {
                entry.dirty.notified().await;
                // Wait until its inputs have been quiet for the window, or
                // at most MAX_WAIT_FACTOR windows from the first change.
                let deadline = tokio::time::Instant::now() + coalesce * MAX_WAIT_FACTOR;
                loop {
                    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if left.is_zero()
                        || tokio::time::timeout(coalesce.min(left), entry.dirty.notified())
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                // A wake-up the last recompute already covered (it asked
                // for this one before running) needs nothing.
                if entry.pending() {
                    run_once(&db, &entries, &entry, &now).await;
                }
            }
        };
        let task = tokio::spawn(async move {
            tokio::select! {
                _ = stopping.cancelled() => {}
                _ = recompute => {}
            }
        });
        *entry.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
    }

    /// Stop and forget `asset` (a materialized dataset no longer published).
    pub fn remove(&self, asset: &str) {
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| {
            let keep = e.materializer.asset() != asset;
            if !keep {
                if let Some(task) = e.task.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    task.abort();
                }
            }
            keep
        });
    }

    /// Keep one [`SqlDatasetMaterializer`] per dataset the registry says is
    /// `materialize: on_change` (P7.B2): new ones registered (their first
    /// recompute fills the table), gone or changed ones replaced or
    /// stopped. Run when the registry changes.
    pub async fn sync_datasets(&self) -> Result<(), DomainError> {
        let wanted = materialized_datasets(&self.db).await?;
        let mut have = self.datasets.lock().await;
        for (view, old) in have.clone() {
            if wanted.get(&view) != Some(&old) {
                self.remove(&view);
                have.remove(&view);
            }
        }
        for (view, dataset) in wanted {
            if have.contains_key(&view) {
                continue;
            }
            let policy = oxplow_db::datasets::recorded_materialize(&dataset.materialize)
                .unwrap_or(oxplow_db::datasets::Materialize::ON_CHANGE);
            self.register(Arc::new(SqlDatasetMaterializer::new(
                self.db.clone(),
                &view,
                &dataset.sql,
                dataset.contract.as_deref(),
                dataset.tables.clone(),
                &policy,
            )));
            have.insert(view, dataset);
        }
        Ok(())
    }

    /// A commit changed some tables: mark every asset reading one dirty —
    /// but one on a clock, which runs on its clock whatever changed: asked
    /// for a recompute it won't make until then, it would count as pending
    /// and hold every asset reading it till its next run.
    pub fn changed(&self, changed: &oxplow_db::changes::Changed) {
        for entry in self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.materializer.every().is_none())
        {
            if entry.inputs.iter().any(|t| changed.rewrote.contains(t)) {
                entry
                    .needs_full
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if entry.inputs.iter().any(|t| changed.contains(t)) {
                entry.mark();
            }
        }
    }

    /// Recompute every asset now, each after those it reads — one on a
    /// clock too, which ignores its inputs' changes — without waiting out
    /// the coalesce window: what a test, which has no clock to wait on and
    /// reads right after it writes, reads datasets after.
    pub async fn recompute_all(&self) {
        let mut left: Vec<Arc<Entry>> = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        while !left.is_empty() {
            // Those that read none of the others left; a cycle runs as is.
            let ready: Vec<Arc<Entry>> = left
                .iter()
                .filter(|e| {
                    !left
                        .iter()
                        .any(|up| !Arc::ptr_eq(up, e) && e.inputs.contains(up.materializer.asset()))
                })
                .cloned()
                .collect();
            let ready = if ready.is_empty() {
                left.clone()
            } else {
                ready
            };
            for entry in &ready {
                run_once(&self.db, &self.entries, entry, &self.now).await;
            }
            left.retain(|e| !ready.iter().any(|r| Arc::ptr_eq(r, e)));
        }
    }

    /// Returns once no asset is pending: each has built what it was asked
    /// to, and an asset that reads another has followed it. The done signal
    /// of a test that asserts a change was (or was not) acted on, in place
    /// of a clock. Call it after the `changed` it waits on; one on a clock
    /// is left out (it runs when due, not when asked).
    #[cfg(test)]
    pub(crate) async fn quiesce(&self) {
        let idle = || {
            self.entries
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|e| e.materializer.every().is_none())
                .all(|e| !e.pending())
        };
        // An asset marks the ones that read it right after it is done; two
        // looks apart see past that hand-over.
        let settled = crate::test_fixtures::until(Duration::from_secs(10), || async {
            if !idle() {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
            idle()
        })
        .await;
        assert!(settled, "the assets never settled");
    }

    /// Anything may have changed (a lagged listener): every asset is dirty
    /// (but one on a clock, as [`Assets::changed`] says).
    pub fn all_changed(&self) {
        for entry in self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.materializer.every().is_none())
        {
            entry
                .needs_full
                .store(true, std::sync::atomic::Ordering::SeqCst);
            entry.mark();
        }
    }
}

/// The dataset registry as an asset reads it: each dataset's compiled SELECT,
/// its policy when materialized, its contract, and what each reads.
struct Registry {
    /// view → (sql, materialize, contract: its columns and key).
    datasets: BTreeMap<String, (String, Option<String>, Option<String>)>,
    /// view → the views and tables it reads.
    inputs: BTreeMap<String, Vec<String>>,
}

impl Registry {
    fn load(tx: &rusqlite::Connection) -> Result<Registry, DomainError> {
        let mut st = tx
            .prepare(
                "SELECT m.view, m.sql, m.materialize, c.columns_json || ' key ' || coalesce(c.key_json, '[]')
                 FROM dataset m
                 LEFT JOIN dataset_contract c ON c.view = m.view AND c.version = m.version",
            )
            .map_err(oxplow_db::map_sql_err)?;
        let datasets = st
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))
            .map_err(oxplow_db::map_sql_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(oxplow_db::map_sql_err)?;
        let mut st = tx
            .prepare("SELECT view, input FROM dataset_input")
            .map_err(oxplow_db::map_sql_err)?;
        let mut inputs: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(oxplow_db::map_sql_err)?
        {
            let (view, input) = row.map_err(oxplow_db::map_sql_err)?;
            inputs.entry(view).or_default().push(input);
        }
        Ok(Registry { datasets, inputs })
    }

    /// The tables `view`'s SELECT reads: its inputs followed through live
    /// datasets to tables — and to a materialized dataset's own table, which
    /// is where that one's changes come from.
    fn input_tables(&self, view: &str) -> Vec<String> {
        let mut tables = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut todo: Vec<&String> = self.inputs.get(view).into_iter().flatten().collect();
        while let Some(input) = todo.pop() {
            if !seen.insert(input.clone()) {
                continue;
            }
            match self.datasets.get(input) {
                Some((_, Some(_), _)) => {
                    tables.insert(oxplow_db::datasets::materialized_table(input));
                }
                Some((_, None, _)) => todo.extend(self.inputs.get(input).into_iter().flatten()),
                None => {
                    tables.insert(input.clone());
                }
            }
        }
        tables.into_iter().collect()
    }
}

/// The registry's materialized datasets, with the tables each reads.
async fn materialized_datasets(
    db: &Database,
) -> Result<BTreeMap<String, DatasetAsset>, DomainError> {
    db.read(|tx| {
        let registry = Registry::load(tx)?;
        Ok(registry
            .datasets
            .iter()
            .filter_map(|(view, (sql, materialize, contract))| {
                Some((
                    view.clone(),
                    DatasetAsset {
                        sql: sql.clone(),
                        contract: contract.clone(),
                        tables: registry.input_tables(view),
                        materialize: materialize.clone()?,
                    },
                ))
            })
            .collect())
    })
    .await
}

/// The tables whose commits change what each of `views` returns — a
/// materialized one's own table, a live one's inputs — for those the
/// registry lists (an unpublished view has no entry).
pub(crate) async fn tables_behind(
    db: &Database,
    views: &[String],
) -> Result<BTreeMap<String, Vec<String>>, DomainError> {
    let views = views.to_vec();
    db.read(move |tx| {
        let registry = Registry::load(tx)?;
        Ok(views
            .into_iter()
            .filter_map(|view| {
                let tables = match registry.datasets.get(&view)? {
                    (_, Some(_), _) => vec![oxplow_db::datasets::materialized_table(&view)],
                    (_, None, _) => registry.input_tables(&view),
                };
                Some((view, tables))
            })
            .collect())
    })
    .await
}

/// A materialized dataset (P7.B2): its table refilled, whole, from its
/// SELECT in one transaction — when an input changes, or on its `every:`
/// clock (P8.B2). An incremental one (P8.B4) appends the rows past its
/// watermark — its key — instead, unless a refill is asked for. Either
/// fails on SQL that emits one key twice; the failure is the asset's in
/// `asset_failure`, and the last good rows stand.
pub struct SqlDatasetMaterializer {
    db: Database,
    view: String,
    sql: String,
    /// The table's contract (its columns and key): a new one recreates the
    /// table, so it is part of what the table is built from.
    contract: Option<String>,
    tables: Vec<String>,
    every: Option<Duration>,
    incremental: Option<String>,
}

impl SqlDatasetMaterializer {
    /// A materializer for `view`, stored in `m_<view>` as `contract` shapes
    /// it, reading `tables`.
    pub fn new(
        db: Database,
        view: &str,
        sql: &str,
        contract: Option<&str>,
        tables: Vec<String>,
        materialize: &oxplow_db::datasets::Materialize,
    ) -> Self {
        Self {
            db,
            view: view.to_string(),
            sql: sql.to_string(),
            contract: contract.map(str::to_string),
            tables,
            every: materialize.every(),
            incremental: materialize.incremental().map(str::to_string),
        }
    }

    /// Refill the table whole; report what it now holds. The query and the
    /// comparison run on a read snapshot, outside the write lock, so a slow
    /// dataset keeps no writer waiting. Only the rows that differ are
    /// written (as a multiset: a repeated row counts), so a large table whose
    /// answer moved by a row holds the lock for a row, and a recompute that
    /// finds the same answer takes no write lock and its readers hear
    /// nothing: an `on_change` dataset over a busy input (the event log)
    /// re-announces only when its answer moved. A table another recompute
    /// wrote between the read and the write is compared again.
    async fn refill(&self) -> Result<Recomputed, DomainError> {
        for _ in 0..REFILL_TRIES {
            if let Some(held) = self.refill_once().await? {
                return Ok(held);
            }
        }
        Err(DomainError::Busy(format!(
            "`{}` was written by another recompute each time this one compared it",
            self.view
        )))
    }

    /// One [`refill`](Self::refill); `None` when the table moved under it.
    async fn refill_once(&self) -> Result<Option<Recomputed>, DomainError> {
        let table = oxplow_db::datasets::materialized_table(&self.view);
        let sql = self.sql.clone();
        let watermark = self.incremental.clone();
        let (t, w) = (table.clone(), watermark.clone());
        let found = self
            .db
            .read(move |tx| {
                let diff = Diff::of(tx, &t, &sql)?;
                Ok(if diff.gone.is_empty() && diff.new.is_empty() {
                    Err(held(tx, &t, w.as_deref(), "full")?)
                } else {
                    Ok(diff)
                })
            })
            .await?;
        let diff = match found {
            Err(held) => return Ok(Some(held)),
            Ok(diff) => diff,
        };
        self.db
            .transaction_labeled(format!("refill {}", self.view), move |tx| {
                if !diff.write(tx, &table)? {
                    return Ok(None);
                }
                held(tx, &table, watermark.as_deref(), "full").map(Some)
            })
            .await
    }

    /// Append the rows past the watermark the table holds. The query runs
    /// on a read snapshot, outside the write lock; finding no new rows
    /// writes nothing.
    async fn append(&self, column: &str) -> Result<Recomputed, DomainError> {
        let table = oxplow_db::datasets::materialized_table(&self.view);
        let sql = self.sql.clone();
        let column = column.to_string();
        let (t, c) = (table.clone(), column.clone());
        let answer = self
            .db
            .read(move |tx| {
                let quoted = c.replace('"', "\"\"");
                let mark: Option<i64> = tx
                    .query_row(&format!("SELECT max(\"{quoted}\") FROM \"{t}\""), [], |r| {
                        r.get(0)
                    })
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = all_rows(
                    tx,
                    &format!("SELECT * FROM ({sql}) WHERE ?1 IS NULL OR \"{quoted}\" > ?1"),
                    [mark],
                )?;
                Ok(if rows.is_empty() {
                    Answer::Same(held(tx, &t, Some(&c), "incremental")?)
                } else {
                    Answer::Rows(rows)
                })
            })
            .await?;
        let rows = match answer {
            Answer::Same(held) => return Ok(held),
            Answer::Rows(rows) => rows,
        };
        self.db
            .transaction_labeled(format!("append {}", self.view), move |tx| {
                insert_rows(tx, &table, &rows)?;
                held(tx, &table, Some(&column), "incremental")
            })
            .await
    }
}

/// How often a refill compares again after the table moved under it.
const REFILL_TRIES: usize = 3;

/// How a table's rows differ from what its query answers now.
struct Diff {
    /// The name the table's rowid answers to.
    rowid: &'static str,
    /// The rows the answer no longer has, by rowid.
    gone: Vec<i64>,
    /// The rows it has that the table doesn't.
    new: Vec<Vec<rusqlite::types::Value>>,
    /// The table's write count as compared (`table_generations::written_tx`).
    written: i64,
}

impl Diff {
    /// Compare `table` with what `sql` answers, on one read snapshot.
    fn of(tx: &rusqlite::Connection, table: &str, sql: &str) -> Result<Self, DomainError> {
        let quoted = table.replace('"', "\"\"");
        let scratch = format!("refill_{quoted}");
        // The scratch table takes the table's own columns, so the answer is
        // held with the values the table would store.
        tx.execute_batch(&format!(
            "DROP TABLE IF EXISTS temp.\"{scratch}\";
             CREATE TEMP TABLE \"{scratch}\" AS SELECT * FROM main.\"{quoted}\" WHERE 0;
             INSERT INTO temp.\"{scratch}\" SELECT * FROM ({sql});"
        ))
        .map_err(oxplow_db::map_sql_err)?;
        let names = tx
            .prepare(&format!(
                "SELECT name FROM pragma_table_info('{}')",
                quoted.replace('\'', "''")
            ))
            .and_then(|mut st| {
                st.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(oxplow_db::map_sql_err)?;
        // A dataset's own column of one of these names hides the rowid.
        let rowid = ["rowid", "_rowid_", "oid"]
            .into_iter()
            .find(|r| !names.iter().any(|n| n.eq_ignore_ascii_case(r)))
            .ok_or_else(|| {
                DomainError::Invalid(format!(
                    "`{table}` has columns named rowid, _rowid_ and oid: rename one"
                ))
            })?;
        let columns = names
            .iter()
            .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(", ");
        // Each row with which copy of itself it is: one that only one side
        // has is the difference. Its rowid says which side.
        let copies = |from: &str, row: &str| {
            format!(
                "SELECT {columns}, row_number() OVER (PARTITION BY {columns}) AS \"#copy\",
                        {row} AS \"#row\" FROM {from}"
            )
        };
        let differing = all_rows(
            tx,
            &format!(
                "SELECT max(\"#row\"), {columns} FROM (
                    {} UNION ALL {}
                 ) GROUP BY {columns}, \"#copy\" HAVING count(*) = 1",
                copies(&format!("main.\"{quoted}\""), rowid),
                copies(&format!("temp.\"{scratch}\""), "NULL"),
            ),
            [],
        )?;
        let (mut gone, mut new) = (Vec::new(), Vec::new());
        for mut row in differing {
            match row.remove(0) {
                rusqlite::types::Value::Integer(id) => gone.push(id),
                _ => new.push(row),
            }
        }
        let written = oxplow_db::table_generations::written_tx(tx, table)?;
        tx.execute_batch(&format!("DROP TABLE temp.\"{scratch}\";"))
            .map_err(oxplow_db::map_sql_err)?;
        Ok(Self {
            rowid,
            gone,
            new,
            written,
        })
    }

    /// Make `table` the answer; false, with nothing written, when it was
    /// written since it was compared.
    fn write(&self, tx: &rusqlite::Connection, table: &str) -> Result<bool, DomainError> {
        if oxplow_db::table_generations::written_tx(tx, table)? != self.written {
            return Ok(false);
        }
        let mut st = tx
            .prepare(&format!(
                "DELETE FROM main.\"{table}\" WHERE {} = ?1",
                self.rowid
            ))
            .map_err(oxplow_db::map_sql_err)?;
        for row in &self.gone {
            st.execute([row]).map_err(oxplow_db::map_sql_err)?;
        }
        insert_rows(tx, table, &self.new)?;
        Ok(true)
    }
}

/// What a read of an append found: nothing to write, or the rows to write.
enum Answer {
    Same(Recomputed),
    Rows(Vec<Vec<rusqlite::types::Value>>),
}

/// Every row `sql` answers, each as its column values.
fn all_rows(
    tx: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Vec<rusqlite::types::Value>>, DomainError> {
    let mut st = tx.prepare(sql).map_err(oxplow_db::map_sql_err)?;
    let width = st.column_count();
    st.query_map(params, |r| {
        (0..width)
            .map(|i| r.get(i))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
    .map_err(oxplow_db::map_sql_err)
}

/// Insert `rows` into `table`, each row's values in the table's column
/// order, and count the write (`table_generations::note_write_tx`).
fn insert_rows(
    tx: &rusqlite::Connection,
    table: &str,
    rows: &[Vec<rusqlite::types::Value>],
) -> Result<(), DomainError> {
    oxplow_db::table_generations::note_write_tx(tx, table)?;
    let Some(width) = rows.first().map(Vec::len) else {
        return Ok(());
    };
    let marks = vec!["?"; width].join(", ");
    let mut st = tx
        .prepare(&format!("INSERT INTO main.\"{table}\" VALUES ({marks})"))
        .map_err(oxplow_db::map_sql_err)?;
    for row in rows {
        st.execute(rusqlite::params_from_iter(row))
            .map_err(oxplow_db::map_sql_err)?;
    }
    Ok(())
}

/// What a materialized table holds after a recompute.
fn held(
    tx: &rusqlite::Connection,
    table: &str,
    watermark: Option<&str>,
    mode: &'static str,
) -> Result<Recomputed, DomainError> {
    let row_count: i64 = tx
        .query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| {
            r.get(0)
        })
        .map_err(oxplow_db::map_sql_err)?;
    let watermark = match watermark {
        Some(column) => tx
            .query_row(
                &format!(
                    "SELECT max(\"{}\") FROM \"{table}\"",
                    column.replace('"', "\"\"")
                ),
                [],
                |r| r.get(0),
            )
            .map_err(oxplow_db::map_sql_err)?,
        None => None,
    };
    Ok(Recomputed {
        snapshot_id: None,
        mode: Some(mode),
        watermark,
        row_count: Some(row_count),
    })
}

#[async_trait]
impl Materializer for SqlDatasetMaterializer {
    fn asset(&self) -> &str {
        &self.view
    }

    fn inputs(&self) -> Vec<String> {
        self.tables.clone()
    }

    fn every(&self) -> Option<Duration> {
        self.every
    }

    /// Its compiled SELECT and its table's contract, hashed: a record of a
    /// recompute that ended after the compiler recreated the table (its
    /// write lands after the new contract's) is not the new table's.
    fn definition(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.sql.as_bytes());
        hash.update([0]);
        hash.update(self.contract.as_deref().unwrap_or("").as_bytes());
        Some(hex::encode(hash.finalize()))
    }

    fn outputs(&self) -> Vec<String> {
        vec![oxplow_db::datasets::materialized_table(&self.view)]
    }

    /// Refill whole, or append past the watermark. An append that hits
    /// the key is a failure like any other: with the watermark the key, it
    /// means the SELECT emitted one key twice, which a refill would hit
    /// too.
    async fn recompute(&self, full: bool) -> Result<Recomputed, DomainError> {
        match self.incremental.as_deref().filter(|_| !full) {
            Some(column) => self.append(column).await,
            None => self.refill().await,
        }
    }
}

/// How long until a clocked asset is due: `every` after its last recorded
/// recompute, nothing when it never ran (or the record is unreadable), is
/// overdue, or last computed another `definition` (its SELECT changed).
async fn until_due(
    db: &Database,
    asset: &str,
    definition: Option<String>,
    every: Duration,
    now: Timestamp,
) -> Duration {
    let asset = asset.to_string();
    let last = db
        .read(move |tx| {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT computed_at, definition FROM asset_state WHERE asset = ?1",
                [&asset],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .ok()
        .flatten()
        .filter(|(_, recorded)| *recorded == definition)
        .and_then(|(at, _)| Timestamp::parse(&at).ok());
    let Some(last) = last else {
        return Duration::ZERO;
    };
    let age_ms = (now.unix_ms() - last.unix_ms()).max(0) as u64;
    every.saturating_sub(Duration::from_millis(age_ms))
}

/// Recompute one asset — whole when it needs it — and record it in
/// `asset_state` at `now` (the clock `until_due` reads too).
async fn recompute(db: &Database, entry: &Entry, now: &Now) {
    let m = entry.materializer.as_ref();
    let full = entry
        .needs_full
        .swap(false, std::sync::atomic::Ordering::SeqCst);
    let asset = m.asset().to_string();
    let events_to = match db
        .read(|tx| {
            tx.query_row("SELECT coalesce(max(seq), 0) FROM event_log", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(oxplow_db::map_sql_err)
        })
        .await
    {
        Ok(seq) => seq,
        Err(error) => {
            if full {
                entry
                    .needs_full
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            tracing::warn!(%asset, %error, "an asset couldn't read the log's position; not recomputed");
            return;
        }
    };
    let started = Instant::now();
    let definition = m.definition();
    // The inputs as the recompute begins: a write during it leaves them
    // moved, so it's never mistaken for current.
    let inputs = generations(db, entry.inputs.iter().cloned().collect()).await;
    match m.recompute(full).await {
        Ok(done) => {
            let elapsed = started.elapsed().as_millis() as i64;
            let built = match (inputs, generations(db, m.outputs()).await) {
                (Some(i), Some(o)) => Some(built_from(definition.clone(), &i, &o)),
                _ => None,
            };
            let at = now().to_string();
            let recorded = db
                .transaction(move |tx| {
                    tx.execute(
                        "INSERT INTO asset_state (asset, computed_at, events_to, snapshot_id, elapsed_ms,
                                                  mode, watermark, row_count, definition, built_from)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                         ON CONFLICT (asset) DO UPDATE SET
                            computed_at = excluded.computed_at, events_to = excluded.events_to,
                            snapshot_id = excluded.snapshot_id, elapsed_ms = excluded.elapsed_ms,
                            mode = excluded.mode, watermark = excluded.watermark,
                            row_count = excluded.row_count, definition = excluded.definition,
                            built_from = excluded.built_from",
                        rusqlite::params![
                            asset,
                            at,
                            events_to,
                            done.snapshot_id,
                            elapsed,
                            done.mode,
                            done.watermark,
                            done.row_count,
                            definition,
                            built
                        ],
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                    tx.execute("DELETE FROM asset_failure WHERE asset = ?1", [&asset])
                        .map(|_| ())
                        .map_err(oxplow_db::map_sql_err)
                })
                .await;
            if let Err(error) = recorded {
                tracing::warn!(asset = %m.asset(), %error, "recording an asset's recompute failed");
            }
        }
        Err(error) => {
            if full {
                entry
                    .needs_full
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            tracing::warn!(asset = %m.asset(), %error, "an asset's recompute failed; the next change tries again");
            let (asset, at, message) =
                (m.asset().to_string(), now().to_string(), error.to_string());
            let recorded = db
                .transaction(move |tx| {
                    tx.execute(
                        "INSERT INTO asset_failure (asset, failed_at, error) VALUES (?1, ?2, ?3)
                         ON CONFLICT (asset) DO UPDATE SET
                            failed_at = excluded.failed_at, error = excluded.error",
                        rusqlite::params![asset, at, message],
                    )
                    .map(|_| ())
                    .map_err(oxplow_db::map_sql_err)
                })
                .await;
            if let Err(error) = recorded {
                tracing::warn!(asset = %m.asset(), %error, "recording an asset's failure failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting {
        runs: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Materializer for Counting {
        fn asset(&self) -> &str {
            "counting"
        }
        fn inputs(&self) -> Vec<String> {
            vec!["task".into()]
        }
        async fn recompute(&self, _full: bool) -> Result<Recomputed, DomainError> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok(Recomputed {
                snapshot_id: Some(7),
                ..Recomputed::default()
            })
        }
    }

    async fn state(db: &Database) -> Option<(i64, Option<i64>)> {
        db.read(|tx| {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT events_to, snapshot_id FROM asset_state WHERE asset = 'counting'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap()
    }

    /// An asset builds once when registered, recomputes once after a burst
    /// of changes to its inputs (not once per change), ignores tables it
    /// doesn't read, and records each recompute.
    #[tokio::test]
    async fn an_asset_recomputes_once_per_quiet_burst_on_its_inputs() {
        let db = Database::in_memory();
        let runs = Arc::new(AtomicUsize::new(0));
        let assets = Assets::new(db.clone(), Duration::from_millis(50));
        assets.register(Arc::new(Counting { runs: runs.clone() }));
        let settle = || tokio::time::sleep(Duration::from_millis(200));
        settle().await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first build");
        assert_eq!(state(&db).await, Some((0, Some(7))));

        let task = oxplow_db::changes::Changed::inserted(["task".to_string()]);
        for _ in 0..5 {
            assets.changed(&task);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        settle().await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "one recompute for the burst"
        );

        assets.changed(&oxplow_db::changes::Changed::inserted([
            "thread".to_string()
        ]));
        settle().await;
        assert_eq!(runs.load(Ordering::SeqCst), 2, "not one of its inputs");
    }

    /// Inputs that never go quiet (the event log while agents work) don't
    /// starve an asset: once dirty, it recomputes at the latest
    /// [`MAX_WAIT_FACTOR`] coalesce windows later, quiet or not.
    #[tokio::test]
    async fn a_busy_input_does_not_starve_an_asset() {
        let db = Database::in_memory();
        let runs = Arc::new(AtomicUsize::new(0));
        let assets = Assets::new(db.clone(), Duration::from_millis(50));
        assets.register(Arc::new(Counting { runs: runs.clone() }));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first build");

        let task = oxplow_db::changes::Changed::inserted(["task".to_string()]);
        // A change every 10 ms for 600 ms: never 50 ms quiet.
        for _ in 0..60 {
            assets.changed(&task);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            runs.load(Ordering::SeqCst) >= 2,
            "no recompute while its input stayed busy"
        );
    }

    /// Counts its runs over the `scratch` table, with a definition.
    struct Scratch {
        runs: Arc<AtomicUsize>,
        definition: Option<&'static str>,
    }

    #[async_trait]
    impl Materializer for Scratch {
        fn asset(&self) -> &str {
            "scratch_asset"
        }
        fn inputs(&self) -> Vec<String> {
            vec!["scratch".into()]
        }
        fn definition(&self) -> Option<String> {
            self.definition.map(str::to_string)
        }
        async fn recompute(&self, _full: bool) -> Result<Recomputed, DomainError> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok(Recomputed::default())
        }
    }

    /// After a restart, an asset whose inputs haven't changed since its
    /// last build skips its first build; a write while it was down, or
    /// another definition, rebuilds it.
    #[tokio::test]
    async fn an_unchanged_asset_skips_its_boot_build() {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE scratch (x)")
                .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let boot = |definition: Option<&'static str>| {
            let (db, runs) = (db.clone(), runs.clone());
            async move {
                let assets = Assets::new(db, Duration::from_millis(20));
                assets.register(Arc::new(Scratch { runs, definition }));
                assets.quiesce().await;
            }
        };
        boot(None).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first build ever");
        boot(None).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "nothing changed: skipped");
        db.transaction(|tx| {
            tx.execute_batch("INSERT INTO scratch VALUES (1)")
                .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        boot(None).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2, "written while down");
        boot(Some("v2")).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3, "another definition");
        boot(Some("v2")).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    /// An asset that logs when it starts and ends, and takes a while.
    struct Logged {
        name: &'static str,
        inputs: Vec<String>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Materializer for Logged {
        fn asset(&self) -> &str {
            self.name
        }
        fn inputs(&self) -> Vec<String> {
            self.inputs.clone()
        }
        async fn recompute(&self, _full: bool) -> Result<Recomputed, DomainError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{} start", self.name));
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.log.lock().unwrap().push(format!("{} end", self.name));
            Ok(Recomputed::default())
        }
    }

    /// An asset that reads another asset recomputes after it, never while
    /// it is pending: its first build waits for the other's, and a change
    /// to the other's inputs reaches it once the other has recomputed.
    #[tokio::test]
    async fn an_asset_reading_another_follows_it() {
        let db = Database::in_memory();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let assets = Assets::new(db.clone(), Duration::from_millis(30));
        assets.register(Arc::new(Logged {
            name: "cube",
            inputs: vec!["fact".into()],
            log: log.clone(),
        }));
        assets.register(Arc::new(Logged {
            name: "evidence",
            inputs: vec!["cube".into()],
            log: log.clone(),
        }));
        let settle = || assets.quiesce();
        settle().await;
        assets.changed(&oxplow_db::changes::Changed::inserted(["fact".to_string()]));
        settle().await;
        assert_eq!(
            *log.lock().unwrap(),
            [
                "cube start",
                "cube end",
                "evidence start",
                "evidence end",
                "cube start",
                "cube end",
                "evidence start",
                "evidence end",
            ]
        );
    }

    struct Clocked {
        runs: Arc<AtomicUsize>,
        every: Duration,
        definition: Option<&'static str>,
    }

    #[async_trait]
    impl Materializer for Clocked {
        fn asset(&self) -> &str {
            "counting"
        }
        fn inputs(&self) -> Vec<String> {
            vec!["task".into()]
        }
        fn every(&self) -> Option<Duration> {
            Some(self.every)
        }
        fn definition(&self) -> Option<String> {
            self.definition.map(str::to_string)
        }
        async fn recompute(&self, _full: bool) -> Result<Recomputed, DomainError> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            Ok(Recomputed::default())
        }
    }

    /// A clock that follows tokio's (paused, in these tests): what the
    /// assets record and what they wait on agree.
    fn paused_now() -> Now {
        let (base, at) = (Timestamp::now(), tokio::time::Instant::now());
        Arc::new(move || Timestamp::from_unix_ms(base.unix_ms() + at.elapsed().as_millis() as i64))
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const MINUTE: Duration = Duration::from_secs(60);

    async fn record(db: &Database, at: Timestamp, definition: Option<&'static str>) {
        let at = at.to_string();
        db.transaction(move |tx| {
            tx.execute(
                "INSERT INTO asset_state (asset, computed_at, events_to, elapsed_ms, definition)
                 VALUES ('counting', ?1, 0, 1, ?2)",
                rusqlite::params![at, definition],
            )
            .map(|_| ())
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
    }

    /// A recompute records itself after it filled the table, in a write of
    /// its own. A compile that recreated the table for a new contract (a key
    /// added, the SELECT the same) can land between the two: the old table's
    /// record must not count as the new one's last build, or the new table
    /// stays empty until its clock comes round.
    #[tokio::test]
    async fn a_record_of_the_table_before_its_contract_changed_is_not_its_last_build() {
        let db = Database::in_memory();
        let every = oxplow_db::datasets::Materialize::Every { every: "1h".into() };
        let sql = "SELECT 1 AS id";
        let old =
            SqlDatasetMaterializer::new(db.clone(), "v_x", sql, Some("id TEXT"), vec![], &every);
        let new = SqlDatasetMaterializer::new(
            db.clone(),
            "v_x",
            sql,
            Some("id TEXT; key id"),
            vec![],
            &every,
        );
        let now = Timestamp::now();
        let (at, definition) = (now.to_string(), old.definition());
        db.transaction(move |tx| {
            tx.execute(
                "INSERT INTO asset_state (asset, computed_at, events_to, elapsed_ms, definition)
                 VALUES ('v_x', ?1, 0, 1, ?2)",
                rusqlite::params![at, definition],
            )
            .map(|_| ())
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        assert_eq!(
            until_due(&db, "v_x", new.definition(), HOUR, now).await,
            Duration::ZERO
        );
        // The record does count for the table it was made for.
        assert!(until_due(&db, "v_x", old.definition(), HOUR, now).await > Duration::ZERO);
    }

    fn clocked(runs: &Arc<AtomicUsize>, definition: Option<&'static str>) -> Arc<Clocked> {
        Arc::new(Clocked {
            runs: runs.clone(),
            every: HOUR,
            definition,
        })
    }

    /// A change to a clocked asset's input asks nothing of it (it runs on
    /// its clock), so an asset reading it doesn't wait for its next hour:
    /// the reader's own change lands within its coalesce window.
    #[tokio::test(start_paused = true)]
    async fn an_asset_reading_a_clocked_one_doesnt_wait_for_its_clock() {
        let db = Database::in_memory();
        let runs = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let assets = Assets::new(db.clone(), Duration::from_millis(10)).with_now(paused_now());
        assets.register(clocked(&runs, None));
        assets.register(Arc::new(Logged {
            name: "evidence",
            inputs: vec!["counting".into(), "other".into()],
            log: log.clone(),
        }));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let built = log.lock().unwrap().len();
        assets.changed(&oxplow_db::changes::Changed::inserted([
            "task".to_string(),
            "other".to_string(),
        ]));
        tokio::time::sleep(MINUTE).await;
        assert!(
            log.lock().unwrap().len() > built,
            "the reader waited on the clocked asset: {:?}",
            log.lock().unwrap()
        );
    }

    /// P8.B2: a clocked asset builds when it never ran, then on its clock —
    /// its inputs' changes don't recompute it.
    #[tokio::test(start_paused = true)]
    async fn a_clocked_asset_recomputes_on_its_clock_not_on_changes() {
        let db = Database::in_memory();
        let runs = Arc::new(AtomicUsize::new(0));
        let assets = Assets::new(db.clone(), Duration::from_millis(10)).with_now(paused_now());
        assets.register(clocked(&runs, None));
        tokio::time::sleep(MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first build");
        assets.changed(&oxplow_db::changes::Changed::inserted(["task".to_string()]));
        tokio::time::sleep(10 * MINUTE).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "a change doesn't recompute it"
        );
        tokio::time::sleep(50 * MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2, "the clock does");
    }

    /// A restart with a fresh `computed_at` waits out the rest of the
    /// clock instead of rebuilding.
    #[tokio::test(start_paused = true)]
    async fn a_fresh_clocked_asset_waits_after_a_restart() {
        let db = Database::in_memory();
        let now = paused_now();
        record(&db, now(), None).await;
        let runs = Arc::new(AtomicUsize::new(0));
        let assets = Assets::new(db.clone(), Duration::from_millis(10)).with_now(now);
        assets.register(clocked(&runs, None));
        tokio::time::sleep(30 * MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0, "still fresh");
        tokio::time::sleep(31 * MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "due, so recomputed");
    }

    /// what a recompute records is on the same clock it waits on,
    /// so a restart 50 minutes after a build waits the other 10, not an
    /// hour.
    #[tokio::test(start_paused = true)]
    async fn a_restart_waits_only_the_rest_of_the_clock() {
        let db = Database::in_memory();
        let now = paused_now();
        let runs = Arc::new(AtomicUsize::new(0));
        let first = Assets::new(db.clone(), Duration::from_millis(10)).with_now(now.clone());
        first.register(clocked(&runs, None));
        tokio::time::sleep(MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first build");
        tokio::time::sleep(50 * MINUTE).await;
        first.remove("counting");
        let restarted = Assets::new(db.clone(), Duration::from_millis(10)).with_now(now);
        restarted.register(clocked(&runs, None));
        tokio::time::sleep(5 * MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "not due yet");
        tokio::time::sleep(6 * MINUTE).await;
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "due an hour after the build"
        );
    }

    /// a fresh record of a *different* definition (the dataset's
    /// SELECT was edited) doesn't hold the clock: it rebuilds at once.
    #[tokio::test(start_paused = true)]
    async fn a_clocked_asset_whose_definition_changed_rebuilds_at_once() {
        let db = Database::in_memory();
        let now = paused_now();
        record(&db, now(), Some("old")).await;
        let runs = Arc::new(AtomicUsize::new(0));
        let assets = Assets::new(db.clone(), Duration::from_millis(10)).with_now(now);
        assets.register(clocked(&runs, Some("new")));
        tokio::time::sleep(MINUTE).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "rebuilt for its new SQL");
        let recorded: Option<String> = db
            .read(|tx| {
                tx.query_row(
                    "SELECT definition FROM asset_state WHERE asset = 'counting'",
                    [],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(recorded.as_deref(), Some("new"));
    }

    /// Records whether each recompute was whole.
    struct Recording {
        fulls: Arc<std::sync::Mutex<Vec<bool>>>,
    }

    #[async_trait]
    impl Materializer for Recording {
        fn asset(&self) -> &str {
            "recording"
        }
        fn inputs(&self) -> Vec<String> {
            vec!["src".into()]
        }
        async fn recompute(&self, full: bool) -> Result<Recomputed, DomainError> {
            self.fulls.lock().unwrap().push(full);
            Ok(Recomputed::default())
        }
    }

    /// the wiring end to end — a real write, the database's change
    /// hook, `Assets::changed`: an insert appends, an update forces a
    /// whole recompute.
    #[tokio::test(start_paused = true)]
    async fn a_real_update_to_an_input_forces_a_whole_recompute() {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE src (id INTEGER PRIMARY KEY, v TEXT)")
                .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        let mut rx = db.subscribe_changes();
        let fulls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let assets = Assets::new(db.clone(), Duration::from_millis(10));
        assets.register(Arc::new(Recording {
            fulls: fulls.clone(),
        }));
        tokio::time::sleep(MINUTE).await;
        let write = |sql: &'static str| {
            let db = db.clone();
            async move {
                db.transaction(move |tx| tx.execute_batch(sql).map_err(oxplow_db::map_sql_err))
                    .await
                    .unwrap()
            }
        };
        // The assets' own records (`asset_state`) come through too: hand
        // on everything up to the write's.
        async fn deliver(
            rx: &mut tokio::sync::broadcast::Receiver<oxplow_db::changes::TablesChanged>,
            assets: &Assets,
        ) {
            loop {
                let changed = rx.recv().await.unwrap();
                assets.changed(&changed);
                if changed.contains("src") {
                    return;
                }
            }
        }
        write("INSERT INTO src (id, v) VALUES (1, 'a')").await;
        deliver(&mut rx, &assets).await;
        tokio::time::sleep(MINUTE).await;
        write("UPDATE src SET v = 'b' WHERE id = 1").await;
        deliver(&mut rx, &assets).await;
        tokio::time::sleep(MINUTE).await;
        assert_eq!(*fulls.lock().unwrap(), vec![true, false, true]);
    }

    /// A table `src` and the table of an incremental dataset over it, keyed
    /// and watermarked on `id`.
    async fn incremental_fixture() -> (Database, SqlDatasetMaterializer) {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE src (id INTEGER PRIMARY KEY, v INTEGER NOT NULL);
                 CREATE TABLE m_v_inc (id INTEGER, v INTEGER, PRIMARY KEY (id));",
            )
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        let m = SqlDatasetMaterializer::new(
            db.clone(),
            "v_inc",
            "SELECT id, v FROM src WHERE v % 3 != 0",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Incremental {
                incremental: "id".into(),
            },
        );
        (db, m)
    }

    async fn rows(db: &Database, sql: &'static str) -> Vec<(i64, i64)> {
        db.read(move |tx| {
            let mut st = tx.prepare(sql).map_err(oxplow_db::map_sql_err)?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(oxplow_db::map_sql_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(oxplow_db::map_sql_err)?;
            Ok(rows)
        })
        .await
        .unwrap()
    }

    async fn write(db: &Database, sql: String) {
        db.transaction(move |tx| tx.execute_batch(&sql).map_err(oxplow_db::map_sql_err))
            .await
            .unwrap();
    }

    async fn mode(db: &Database) -> Option<String> {
        db.read(|tx| {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT mode FROM asset_state WHERE asset = 'v_inc'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap()
        .flatten()
    }

    /// A whole refill whose answer is the rows the table already holds
    /// writes nothing, so its readers don't hear it: an `on_change` dataset
    /// over a busy input (the event log) re-announces only when its answer
    /// moved. A different answer — fewer rows, or a repeated row more — is
    /// written.
    #[tokio::test]
    async fn a_refill_that_finds_the_same_rows_writes_nothing() {
        let db = Database::in_memory();
        write(
            &db,
            "CREATE TABLE src (id INTEGER PRIMARY KEY, v INTEGER NOT NULL);
             CREATE TABLE m_v_same (v INTEGER);
             INSERT INTO src (v) VALUES (1), (1), (2);"
                .into(),
        )
        .await;
        let m = SqlDatasetMaterializer::new(
            db.clone(),
            "v_same",
            "SELECT v FROM src WHERE v < 10",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Named(
                oxplow_db::datasets::MaterializePolicy::OnChange,
            ),
        );
        m.recompute(true).await.unwrap();
        let touched =
            |rx: &mut tokio::sync::broadcast::Receiver<oxplow_db::changes::TablesChanged>| {
                let mut any = false;
                while let Ok(changed) = rx.try_recv() {
                    any |= changed.contains("m_v_same");
                }
                any
            };

        let mut rx = db.subscribe_changes();
        write(&db, "INSERT INTO src (v) VALUES (50);".into()).await;
        m.recompute(true).await.unwrap();
        assert!(!touched(&mut rx), "the same answer was rewritten");

        write(&db, "UPDATE src SET v = 2 WHERE id = 2;".into()).await;
        m.recompute(true).await.unwrap();
        assert!(touched(&mut rx), "a repeated row less is a change");
        assert_eq!(
            rows(
                &db,
                "SELECT v, count(*) FROM m_v_same GROUP BY v ORDER BY v"
            )
            .await,
            vec![(1, 1), (2, 2)]
        );
    }

    /// A refill writes the rows that differ and leaves the others: a large
    /// table whose answer moved by a row holds the write lock for a row.
    /// Repeated rows count, and a NULL equals a NULL.
    #[tokio::test]
    async fn a_refill_writes_only_the_rows_that_differ() {
        let db = Database::in_memory();
        write(
            &db,
            "CREATE TABLE src (id INTEGER PRIMARY KEY, k TEXT, v INTEGER);
             CREATE TABLE m_v_some (k TEXT, v INTEGER);
             CREATE TABLE written (op TEXT, k TEXT, v INTEGER);
             CREATE TRIGGER w_i AFTER INSERT ON m_v_some
               BEGIN INSERT INTO written VALUES ('+', NEW.k, NEW.v); END;
             CREATE TRIGGER w_d AFTER DELETE ON m_v_some
               BEGIN INSERT INTO written VALUES ('-', OLD.k, OLD.v); END;
             INSERT INTO src (k, v) VALUES ('a', 1), ('twice', 2), ('twice', 2), (NULL, NULL);"
                .into(),
        )
        .await;
        let m = SqlDatasetMaterializer::new(
            db.clone(),
            "v_some",
            "SELECT k, v FROM src",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Named(
                oxplow_db::datasets::MaterializePolicy::OnChange,
            ),
        );
        m.recompute(true).await.unwrap();
        write(
            &db,
            "DELETE FROM written;
             UPDATE src SET v = 9 WHERE k = 'a';
             DELETE FROM src WHERE id = 3;
             INSERT INTO src (k, v) VALUES (NULL, NULL);"
                .into(),
        )
        .await;
        assert_eq!(m.recompute(true).await.unwrap().row_count, Some(4));
        let text = |sql: &'static str| {
            let db = db.clone();
            async move {
                db.read(move |c| {
                    c.prepare(sql)
                        .and_then(|mut st| {
                            st.query_map([], |r| r.get::<_, String>(0))?
                                .collect::<rusqlite::Result<Vec<_>>>()
                        })
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(
            text("SELECT op || ifnull(k, '~') || ifnull(v, '~') FROM written ORDER BY 1").await,
            ["+a9", "+~~", "-a1", "-twice2"]
        );
        assert_eq!(
            text("SELECT ifnull(k, '~') || ifnull(v, '~') FROM m_v_some ORDER BY 1").await,
            ["a9", "twice2", "~~", "~~"]
        );
    }

    /// Two refills that compared the same table: the second to write finds
    /// that it moved and writes nothing, also when the first left as many
    /// rows as there were, under the same ids.
    #[tokio::test]
    async fn a_refill_writes_nothing_over_a_table_another_one_wrote() {
        let db = Database::in_memory();
        write(
            &db,
            "CREATE TABLE m_v_some (k INTEGER, v INTEGER, PRIMARY KEY (k));
             INSERT INTO m_v_some VALUES (1, 1), (2, 2);"
                .into(),
        )
        .await;
        db.transaction(move |tx| {
            let first = Diff::of(tx, "m_v_some", "SELECT 1 AS k, 1 AS v UNION SELECT 2, 3")?;
            let second = Diff::of(tx, "m_v_some", "SELECT 1 AS k, 1 AS v UNION SELECT 2, 4")?;
            assert!(first.write(tx, "m_v_some")?);
            assert!(!second.write(tx, "m_v_some")?, "the table moved");
            let rows = all_rows(tx, "SELECT v FROM m_v_some ORDER BY k", [])?;
            assert_eq!(rows, [[1.into()], [3.into()]]);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A recompute runs its dataset's query outside the write lock: one that
    /// finds nothing to write (the same answer, or no rows past the
    /// watermark) finishes while another connection holds the lock, so a
    /// slow dataset never keeps other writers waiting.
    #[tokio::test]
    async fn a_recompute_with_nothing_to_write_takes_no_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refill.sqlite");
        let db = Database::open(&path).unwrap();
        write(
            &db,
            "CREATE TABLE src (id INTEGER PRIMARY KEY, v INTEGER NOT NULL);
             CREATE TABLE m_v_whole (v INTEGER);
             CREATE TABLE m_v_tail (id INTEGER, v INTEGER, PRIMARY KEY (id));
             INSERT INTO src (v) VALUES (1), (2);"
                .into(),
        )
        .await;
        let whole = SqlDatasetMaterializer::new(
            db.clone(),
            "v_whole",
            "SELECT v FROM src",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Named(
                oxplow_db::datasets::MaterializePolicy::OnChange,
            ),
        );
        let tail = SqlDatasetMaterializer::new(
            db.clone(),
            "v_tail",
            "SELECT id, v FROM src",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Incremental {
                incremental: "id".into(),
            },
        );
        whole.recompute(true).await.unwrap();
        tail.recompute(true).await.unwrap();

        let holder = rusqlite::Connection::open(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let limit = Duration::from_secs(2);
        let refilled = tokio::time::timeout(limit, whole.recompute(true)).await;
        let appended = tokio::time::timeout(limit, tail.recompute(false)).await;
        holder.execute_batch("ROLLBACK").unwrap();

        assert_eq!(
            refilled
                .expect("the refill waited for the write lock")
                .unwrap()
                .row_count,
            Some(2)
        );
        assert_eq!(
            appended
                .expect("the append waited for the write lock")
                .unwrap()
                .row_count,
            Some(2)
        );
    }

    /// P8.B4: an incremental dataset's first build is whole, an insert
    /// appends, and a rewrite of an input (an UPDATE, as a payload expiry
    /// is) refills it whole.
    #[tokio::test]
    async fn an_incremental_dataset_appends_until_an_input_is_rewritten() {
        let (db, m) = incremental_fixture().await;
        let assets = Assets::new(db.clone(), Duration::from_millis(20));
        write(&db, "INSERT INTO src (v) VALUES (1), (2), (3);".into()).await;
        assets.register(Arc::new(m));
        let settle = || tokio::time::sleep(Duration::from_millis(150));
        settle().await;
        assert_eq!(mode(&db).await.as_deref(), Some("full"), "the first build");

        write(&db, "INSERT INTO src (v) VALUES (4), (5);".into()).await;
        assets.changed(&oxplow_db::changes::Changed::inserted(["src".to_string()]));
        settle().await;
        assert_eq!(mode(&db).await.as_deref(), Some("incremental"));

        write(&db, "UPDATE src SET v = 7 WHERE id = 1;".into()).await;
        let mut rewrote = oxplow_db::changes::Changed::inserted(["src".to_string()]);
        rewrote.rewrote.insert("src".into());
        assets.changed(&rewrote);
        settle().await;
        assert_eq!(
            mode(&db).await.as_deref(),
            Some("full"),
            "a rewrite refills"
        );
        assert_eq!(
            rows(&db, "SELECT id, v FROM m_v_inc ORDER BY id").await,
            rows(&db, "SELECT id, v FROM src WHERE v % 3 != 0 ORDER BY id").await
        );
    }

    /// One write to `src` in a random sequence.
    #[derive(Debug, Clone)]
    enum Op {
        Insert(i64),
        Update(usize, i64),
        Delete(usize),
    }

    fn op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            4 => (0i64..100).prop_map(Op::Insert),
            1 => (0usize..50, 0i64..100).prop_map(|(i, v)| Op::Update(i, v)),
            1 => (0usize..50).prop_map(Op::Delete),
        ]
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(40))]
        /// Over any sequence of inserts, updates and deletes — a rewrite
        /// asking for a refill, as the change hook reports it — the
        /// incremental table always equals what a full refill would hold.
        #[test]
        fn incremental_equals_full(ops in proptest::collection::vec(op(), 1..30)) {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let (db, m) = incremental_fixture().await;
                m.recompute(true).await.unwrap();
                for op in ops {
                    let ids: Vec<i64> = rows(&db, "SELECT id, v FROM src ORDER BY id")
                        .await
                        .into_iter()
                        .map(|(id, _)| id)
                        .collect();
                    let rewrote = match op {
                        Op::Insert(v) => {
                            write(&db, format!("INSERT INTO src (v) VALUES ({v});")).await;
                            false
                        }
                        Op::Update(i, v) if !ids.is_empty() => {
                            let id = ids[i % ids.len()];
                            write(&db, format!("UPDATE src SET v = {v} WHERE id = {id};")).await;
                            true
                        }
                        Op::Delete(i) if !ids.is_empty() => {
                            let id = ids[i % ids.len()];
                            write(&db, format!("DELETE FROM src WHERE id = {id};")).await;
                            true
                        }
                        _ => false,
                    };
                    m.recompute(rewrote).await.unwrap();
                    assert_eq!(
                        rows(&db, "SELECT id, v FROM m_v_inc ORDER BY id").await,
                        rows(&db, "SELECT id, v FROM src WHERE v % 3 != 0 ORDER BY id").await
                    );
                }
            });
        }
    }

    /// an append that hits the key is a failure, not a silent
    /// refill — with the watermark the key, only SQL that emits a
    /// key twice can hit it, and a refill of the same SQL fails the same
    /// way. (The shape below, the latest row per key, is one the compiler
    /// refuses; the materializer is driven directly.)
    #[tokio::test]
    async fn an_append_that_hits_its_key_fails() {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE src (id INTEGER PRIMARY KEY, k INTEGER NOT NULL);
                 CREATE TABLE m_v_latest (k INTEGER, seq INTEGER, PRIMARY KEY (k));",
            )
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap();
        let m = SqlDatasetMaterializer::new(
            db.clone(),
            "v_latest",
            "SELECT k, id AS seq FROM src s WHERE NOT EXISTS
               (SELECT 1 FROM src n WHERE n.k = s.k AND n.id > s.id)",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Incremental {
                incremental: "seq".into(),
            },
        );
        write(&db, "INSERT INTO src (id, k) VALUES (1, 1), (2, 2);".into()).await;
        m.recompute(true).await.unwrap();
        write(&db, "INSERT INTO src (id, k) VALUES (3, 1);".into()).await;
        let err = m.recompute(false).await.unwrap_err();
        assert!(err.to_string().contains("UNIQUE"), "{err}");
        assert_eq!(
            rows(&db, "SELECT k, seq FROM m_v_latest ORDER BY k").await,
            vec![(1, 1), (2, 2)],
            "nothing appended; the last good rows stand"
        );
    }

    /// `v_asset`'s last failure for `asset`, and when.
    async fn surfaced(db: &Database, asset: &'static str) -> (Option<String>, Option<String>) {
        db.read(move |tx| {
            tx.query_row(
                "SELECT error, failed_at FROM v_asset WHERE asset = ?1",
                [asset],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(oxplow_db::map_sql_err)
        })
        .await
        .unwrap()
    }

    /// a refill that fails — a keyed SELECT that emits one key
    /// twice — is the asset's failure in `v_asset`, not only a log line;
    /// the next success clears it.
    #[tokio::test]
    async fn a_failed_recompute_shows_in_v_asset_until_one_succeeds() {
        let db = Database::in_memory();
        write(
            &db,
            "CREATE TABLE src (id INTEGER, v INTEGER);
             CREATE TABLE m_v_dup (id INTEGER, v INTEGER, PRIMARY KEY (id));
             INSERT INTO src VALUES (1, 1), (1, 2);"
                .into(),
        )
        .await;
        let assets = Assets::new(db.clone(), Duration::from_millis(10));
        assets.register(Arc::new(SqlDatasetMaterializer::new(
            db.clone(),
            "v_dup",
            "SELECT id, v FROM src",
            None,
            vec!["src".into()],
            &oxplow_db::datasets::Materialize::Named(
                oxplow_db::datasets::MaterializePolicy::OnChange,
            ),
        )));
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (error, _) = surfaced(&db, "v_dup").await;
        assert!(
            error.as_deref().is_some_and(|e| e.contains("UNIQUE")),
            "{error:?}"
        );
        write(&db, "DELETE FROM src WHERE v = 2;".into()).await;
        assets.changed(&oxplow_db::changes::Changed {
            tables: ["src".to_string()].into(),
            rewrote: ["src".to_string()].into(),
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(surfaced(&db, "v_dup").await.0, None, "cleared by a success");
    }
}
