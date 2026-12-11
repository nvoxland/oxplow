use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use oxplow_domain::{DomainError, Timestamp};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::Connection;
use tracing::info;

pub(crate) mod embedded {
    refinery::embed_migrations!("migrations");
}

/// Database-scoped memo cells for expensive read-only lookups whose
/// invalidation the owning store controls.
///
/// It lives on [`Database`] rather than on the store that uses it because the
/// app builds **several store instances over the same `Database`** — `Services`
/// holds one `SqliteFactStore`, `MetricEngine` constructs another, and tests
/// build more from the same `db.clone()`. A per-store cache would let a write
/// through one instance leave another instance's copy stale, which is a
/// correctness bug (a new producer's facts silently missing from reads), not
/// just a missed optimization. Cloning a `Database` shares this, exactly as it
/// already shares the pool.
///
/// Every read here is a property of one measure's facts, so each measure has
/// its own entry and write generation: a fact write forgets only the
/// measures it wrote. A deletion (a prune) can't cheaply say which measures
/// lost facts, so it bumps the epoch, which every entry is read under.
#[derive(Default)]
pub struct QueryMemo {
    measures: Mutex<HashMap<i64, MeasureMemo>>,
    /// Bumped by a deletion of facts: everything memoized is forgotten.
    epoch: std::sync::atomic::AtomicU64,
}

/// What's memoized about one measure, and its write generation.
#[derive(Default)]
struct MeasureMemo {
    generation: u64,
    epoch: u64,
    /// The producers that have emitted facts for it.
    producers: Option<Vec<String>>,
    /// Its distinct `(producer, rule, severity, dims_json)` slices, and the
    /// highest capture id they cover. A write can only add slices (facts are
    /// append-only between prunes), so a write keeps this and a read extends
    /// it from the captures after that id ([`SliceMemo`]).
    slice_keys: Option<SliceMemo<crate::fact_store::FactSliceKey>>,
    /// One representative fact per slice (the slice's lowest-id fact, which
    /// later facts can't displace), and the capture id they cover.
    representatives: Option<SliceMemo<crate::fact_store::FactRow>>,
}

/// A slice read and the highest capture id of the measure it covers; the
/// facts of later captures are the ones a read still has to look at.
pub(crate) type SliceMemo<T> = (Vec<T>, i64);

/// The generation a memoized read was taken under: the epoch and the
/// measure's write generation.
pub(crate) type MemoGeneration = (u64, u64);

impl QueryMemo {
    /// A poisoned memo is not a reason to take the process down: it's a cache,
    /// and the worst a poisoned map holds is a value we'd have recomputed.
    fn measures(&self) -> std::sync::MutexGuard<'_, HashMap<i64, MeasureMemo>> {
        self.measures.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Read `field` of `measure_id`'s entry, with the generation it's under —
    /// pass that back to [`Self::put`]. An entry from an earlier epoch reads
    /// as empty.
    fn get<T: Clone>(
        &self,
        measure_id: i64,
        field: impl Fn(&MeasureMemo) -> &Option<T>,
    ) -> (MemoGeneration, Option<T>) {
        let epoch = self.epoch();
        let memo = self.measures();
        let entry = memo.get(&measure_id);
        let generation = entry.map_or(0, |e| e.generation);
        let hit = entry
            .filter(|e| e.epoch == epoch)
            .and_then(|e| field(e).clone());
        ((epoch, generation), hit)
    }

    /// Memoize `value` into `field`, but **only if no fact write (to this
    /// measure) or deletion landed since `generation`**. Without that check a
    /// query that started before a write and finished after it would install
    /// a result missing the new rows, and nothing would clear it until the
    /// *next* write — a metric silently blind to a producer.
    fn put<T>(
        &self,
        measure_id: i64,
        generation: MemoGeneration,
        value: T,
        field: impl Fn(&mut MeasureMemo) -> &mut Option<T>,
    ) {
        if self.epoch() != generation.0 {
            return;
        }
        let mut memo = self.measures();
        let entry = memo.entry(measure_id).or_default();
        if entry.generation != generation.1 {
            return;
        }
        if entry.epoch != generation.0 {
            // A stale epoch's fields are forgotten as the entry is reused.
            *entry = MeasureMemo {
                generation: entry.generation,
                epoch: generation.0,
                ..MeasureMemo::default()
            };
        }
        *field(entry) = Some(value);
    }

    pub(crate) fn producers_get(&self, measure_id: i64) -> (MemoGeneration, Option<Vec<String>>) {
        self.get(measure_id, |e| &e.producers)
    }

    pub(crate) fn producers_put(
        &self,
        measure_id: i64,
        generation: MemoGeneration,
        value: Vec<String>,
    ) {
        self.put(measure_id, generation, value, |e| &mut e.producers)
    }

    pub(crate) fn slice_keys_get(
        &self,
        measure_id: i64,
    ) -> (
        MemoGeneration,
        Option<SliceMemo<crate::fact_store::FactSliceKey>>,
    ) {
        self.get(measure_id, |e| &e.slice_keys)
    }

    pub(crate) fn slice_keys_put(
        &self,
        measure_id: i64,
        generation: MemoGeneration,
        value: SliceMemo<crate::fact_store::FactSliceKey>,
    ) {
        self.put(measure_id, generation, value, |e| &mut e.slice_keys)
    }

    pub(crate) fn representatives_get(
        &self,
        measure_id: i64,
    ) -> (
        MemoGeneration,
        Option<SliceMemo<crate::fact_store::FactRow>>,
    ) {
        self.get(measure_id, |e| &e.representatives)
    }

    pub(crate) fn representatives_put(
        &self,
        measure_id: i64,
        generation: MemoGeneration,
        value: SliceMemo<crate::fact_store::FactRow>,
    ) {
        self.put(measure_id, generation, value, |e| &mut e.representatives)
    }

    /// Called after `producer`'s facts for `measures` are committed: bump
    /// those measures' generations (so an in-flight read of one declines to
    /// cache) and keep what a write can only add to. The producers gain
    /// `producer`; the slice reads are extended from the captures after what
    /// they cover. Other measures keep theirs.
    pub(crate) fn facts_written(&self, measures: impl IntoIterator<Item = i64>, producer: &str) {
        let epoch = self.epoch();
        let mut memo = self.measures();
        for m in measures {
            let entry = memo.entry(m).or_default();
            let mut producers = entry.producers.take().filter(|_| entry.epoch == epoch);
            if let Some(known) = producers.as_mut() {
                if !known.iter().any(|p| p == producer) {
                    known.push(producer.to_string());
                }
            }
            *entry = MeasureMemo {
                generation: entry.generation + 1,
                epoch: entry.epoch,
                producers,
                slice_keys: entry.slice_keys.take(),
                representatives: entry.representatives.take(),
            };
        }
    }

    /// Called after facts were deleted: forget everything.
    pub(crate) fn invalidate_all(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Pooled SQLite connection used by every store impl in this crate.
///
/// Constructed once at app startup; `Arc` it and hand it to each
/// store. Connections are obtained via `pool.get()`; DB calls run
/// inside `tokio::task::spawn_blocking` from the service layer so
/// the synchronous rusqlite API doesn't block the async runtime.
#[derive(Clone)]
pub struct Database {
    pool: Arc<Pool<SqliteConnectionManager>>,
    memo: Arc<QueryMemo>,
    /// Bounds how many DB tasks are dispatched to the blocking pool at once,
    /// sized to the connection pool.
    gate: Arc<Semaphore>,
    /// Background work (anything not run for a request a person waits on)
    /// takes one of these before the gate, so it can never hold every
    /// connection: the rest are the person's.
    background: Arc<Semaphore>,
    /// Interactive write transactions waiting for, or holding, the write
    /// lock. Background writers let them go first.
    interactive_writers: Arc<std::sync::atomic::AtomicUsize>,
    /// How many write transactions are open on this handle right now.
    writing: Arc<std::sync::atomic::AtomicUsize>,
    /// Which tables commits touched, published after each call (P4.6).
    changes: Arc<crate::changes::Changes>,
    /// How long a call waits for the write lock.
    lock_waits: LockWaits,
    /// The fact dimensions extensions' datasets answer, as the metrics
    /// service last published them: per database, so two apps in one
    /// process (a test's throwaways) never read each other's.
    derived_dimensions: Arc<std::sync::RwLock<Vec<DerivedDimension>>>,
    /// Keeps the WAL checkpointer of a database `open` made running while
    /// any handle lives; none for another.
    _checkpointer: Option<Arc<Checkpointer>>,
}

/// Checkpoints a database's WAL on a thread of its own, outside the write
/// lock, since no commit does (`init_connection`). PASSIVE never waits for
/// a reader or a writer: what a long read still needs is copied on a later
/// pass. The thread ends when the last handle of the database is dropped.
struct Checkpointer {
    stop: std::sync::mpsc::Sender<()>,
}

/// How often the checkpointer copies the WAL into the database file.
const CHECKPOINT_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

impl Checkpointer {
    fn start(path: &Path) -> Result<Self, DbInitError> {
        let conn = Connection::open(path).map_err(DbInitError::Sqlite)?;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("oxplow-db-checkpoint".into())
            .spawn(move || {
                // Ends on the stop signal or when the sender is dropped.
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(CHECKPOINT_EVERY)
                {
                    if let Err(e) = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
                    {
                        tracing::debug!(error = %e, "wal checkpoint didn't run");
                    }
                }
            })
            .map_err(|e| DbInitError::Migration(format!("checkpoint thread: {e}")))?;
        Ok(Self { stop })
    }
}

impl Drop for Checkpointer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

/// A fact dimension an extension's dataset answers (`from:` in its
/// `dimensions:`): the fact's `by` key is looked up in the dataset's column of
/// the same name, and the value is the dataset's `value` column of the first
/// row in `order`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedDimension {
    pub key: String,
    pub dataset: String,
    pub by: String,
    pub value: String,
    pub order: Option<String>,
}

/// How many connections background work may hold at once: all but two,
/// so a request a person waits on never queues for a connection behind it
/// (a one-connection pool, a test's, shares it).
fn background_permits(pool: usize) -> usize {
    pool.saturating_sub(2).max(1)
}

tokio::task_local! {
    /// Set while a request a person waits on runs (`interactive`).
    static INTERACTIVE: ();
}

/// Run `work` as a request a person is waiting on (the UI's IPC): its
/// database work isn't limited like background work's, and its write
/// transactions go ahead of the background's. Everything else — the event
/// pump, a startup sweep, a scan — is background, and yields.
pub async fn interactive<F: std::future::Future>(work: F) -> F::Output {
    INTERACTIVE.scope((), work).await
}

fn is_interactive() -> bool {
    INTERACTIVE.try_with(|_| ()).is_ok()
}

/// The longest a background write waits for interactive ones to finish
/// before it goes ahead anyway: a steady stream of them can't starve it.
const MAX_YIELD: std::time::Duration = std::time::Duration::from_millis(1500);

/// What a database call holds while it runs: a slot of the gate and, for
/// background work, of its share of it.
pub(crate) struct DbPermit {
    interactive: bool,
    lock_wait: std::time::Duration,
    _gate: OwnedSemaphorePermit,
    _background: Option<OwnedSemaphorePermit>,
    /// An interactive write: counted while it waits and runs.
    interactive_write: Option<InteractiveWrite>,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
}

impl DbPermit {
    /// Let interactive write transactions go first: a background writer
    /// waits (up to [`MAX_YIELD`]) while one is waiting or running.
    fn yield_to_interactive(&self) {
        if self.interactive_write.is_some() {
            return;
        }
        let started = std::time::Instant::now();
        while self.waiting.load(std::sync::atomic::Ordering::Acquire) > 0
            && started.elapsed() < MAX_YIELD
        {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

struct InteractiveWrite(Arc<std::sync::atomic::AtomicUsize>);

impl InteractiveWrite {
    fn enter(count: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(count.clone())
    }
}

impl Drop for InteractiveWrite {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// How many times opening retries a locked database (250 ms apart).
const OPEN_RETRIES: u32 = 20;

/// How long a request a person waits on waits for the write lock before
/// giving up with `Busy`.
const INTERACTIVE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long background work waits for it: longer, since it yields to the
/// person's writes and must not fail because it did.
const BACKGROUND_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a call waits for the write lock before giving up with `Busy`.
#[derive(Clone, Copy)]
struct LockWaits {
    interactive: std::time::Duration,
    background: std::time::Duration,
}

impl Default for LockWaits {
    fn default() -> Self {
        Self {
            interactive: INTERACTIVE_LOCK_WAIT,
            background: BACKGROUND_LOCK_WAIT,
        }
    }
}

/// What the SQLite busy handler on this thread needs to know about the
/// call running on it: set for the length of a database call
/// ([`LockWait::enter`]). A plain `fn` is all SQLite's handler can be, so
/// the call's state rides the thread.
struct LockWait {
    interactive: bool,
    limit: std::time::Duration,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
    /// Counted as an interactive writer from the first time it waits.
    counted: Option<InteractiveWrite>,
    started: Option<std::time::Instant>,
}

thread_local! {
    static LOCK_WAIT: std::cell::RefCell<Option<LockWait>> = const { std::cell::RefCell::new(None) };
}

/// Keeps a call's [`LockWait`] on its thread while it runs.
struct LockWaitScope;

impl LockWaitScope {
    fn enter(permit: &DbPermit) -> Self {
        LOCK_WAIT.with(|l| {
            *l.borrow_mut() = Some(LockWait {
                interactive: permit.interactive,
                limit: permit.lock_wait,
                waiting: permit.waiting.clone(),
                counted: None,
                started: None,
            });
        });
        Self
    }
}

impl Drop for LockWaitScope {
    fn drop(&mut self) {
        LOCK_WAIT.with(|l| *l.borrow_mut() = None);
    }
}

/// SQLite's busy handler (installed on every connection): called each time
/// a statement finds the database locked, `count` times so far for it.
/// Returns whether to try again. A call made for a request a person waits
/// on is counted as an interactive writer while it waits — whichever API
/// it wrote through, and only when it actually has to wait — so background
/// writers stand aside for it; background work waits its turn, for longer
/// than the person's does.
fn busy_handler(count: i32) -> bool {
    LOCK_WAIT.with(|l| {
        let mut l = l.borrow_mut();
        let Some(wait) = l.as_mut() else {
            // Not inside a database call (a connection used on its own):
            // the old fixed wait.
            if count > 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            return count < 1000;
        };
        if count == 0 {
            wait.started = Some(std::time::Instant::now());
        }
        let started = *wait.started.get_or_insert_with(std::time::Instant::now);
        if started.elapsed() >= wait.limit {
            return false;
        }
        if wait.interactive {
            if wait.counted.is_none() {
                wait.counted = Some(InteractiveWrite::enter(&wait.waiting));
            }
        } else {
            // Stand aside while a person's write is waiting, up to a cap.
            let yielded = std::time::Instant::now();
            while wait.waiting.load(std::sync::atomic::Ordering::Acquire) > 0
                && yielded.elapsed() < MAX_YIELD
            {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(if count < 10 {
            1
        } else {
            4
        }));
        true
    })
}

/// Per-connection setup, run by the pool for every connection it opens.
///
/// Everything here is connection-local and lock-free. `journal_mode` is
/// deliberately absent: it is a property of the *file*, set once in
/// [`Database::open`], and doing it per connection means contending for
/// an exclusive lock with whatever else is writing.
fn init_connection(c: &mut Connection) -> rusqlite::Result<()> {
    c.pragma_update(None, "foreign_keys", "ON")?;
    c.pragma_update(None, "synchronous", "NORMAL")?;
    // No commit checkpoints the WAL: SQLite's automatic checkpoint runs
    // inside the commit that crosses its limit, holding every other writer
    // for the copy, and again on each commit while a long read keeps it
    // from finishing. A file database checkpoints on its own thread
    // (`Checkpointer`).
    c.pragma_update(None, "wal_autocheckpoint", 0)?;
    // Waiting for the write lock is ours, not SQLite's fixed timeout
    // (`busy_handler`): a person's write goes ahead of the background's.
    c.busy_handler(Some(busy_handler))?;
    // The hot metric store paths use `prepare_cached`;
    // rusqlite's default LRU is 16 statements, small enough that the
    // build/read mix would thrash it and re-parse anyway.
    c.set_prepared_statement_cache_capacity(128);
    crate::sql_functions::register(c)?;
    Ok(())
}

/// Refuse a SQLite built without its math functions (`log2`, `ln`, `pow`,
/// …): SQL datasets and pages may use them (P7.B5: oxplow-bundled's
/// `change_interest` scores with `log2`), and without them such a dataset
/// only surfaces as an extension's compile error. The bundled SQLite gets
/// them from `LIBSQLITE3_FLAGS = -DSQLITE_ENABLE_MATH_FUNCTIONS` in
/// `.cargo/config.toml`, which a build from outside this tree doesn't
/// read — so every open checks, and says how to build.
fn require_math_functions(c: &Connection) -> Result<(), DbInitError> {
    c.query_row("SELECT log2(8)", [], |r| r.get::<_, f64>(0))
        .map(|_| ())
        .map_err(|e| {
            DbInitError::Build(format!(
                "this oxplow's SQLite has no math functions ({e}); build it with \
                 LIBSQLITE3_FLAGS=-DSQLITE_ENABLE_MATH_FUNCTIONS (the repo's .cargo/config.toml \
                 sets it)"
            ))
        })
}

impl Database {
    /// The derived dimensions in force on this database.
    pub fn derived_dimensions(&self) -> Vec<DerivedDimension> {
        self.derived_dimensions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replace the derived dimensions in force: the metrics service does
    /// on every reseed (an extension turned off takes its dimensions with
    /// it).
    pub fn set_derived_dimensions(&self, dims: Vec<DerivedDimension>) {
        *self
            .derived_dimensions
            .write()
            .unwrap_or_else(|e| e.into_inner()) = dims;
    }

    /// Open an existing project database **read-only**, without migrating
    /// or writing anything — for a tool (the `oxplow extension check` CLI)
    /// that may be a different oxplow version than the app that owns the
    /// file. Refuses a file whose schema version differs from this build's
    /// (its views may not match what this build would query).
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, DbInitError> {
        Self::attach(path.as_ref(), true)
    }

    /// Open an existing project database to write, as it is: no migrating
    /// and no recompiling its datasets — for a tool beside the running app
    /// (the `oxplow-dev` helper), whose views it must not rebuild under
    /// it. Refuses a file whose schema version differs from this build's.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self, DbInitError> {
        Self::attach(path.as_ref(), false)
    }

    fn attach(path: &Path, read_only: bool) -> Result<Self, DbInitError> {
        use rusqlite::OpenFlags;
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
        };
        let probe = Connection::open_with_flags(path, flags).map_err(DbInitError::Sqlite)?;
        let have: Option<i64> = probe
            .query_row(
                "SELECT max(version) FROM refinery_schema_history",
                [],
                |r| r.get(0),
            )
            .map_err(DbInitError::Sqlite)?;
        require_math_functions(&probe)?;
        drop(probe);
        let want = embedded::migrations::runner()
            .get_migrations()
            .iter()
            .map(|m| i64::from(m.version()))
            .max();
        if have != want {
            return Err(DbInitError::Migration(format!(
                "schema version {} but this oxplow expects {}; open the project in a matching oxplow first",
                have.map_or("none".into(), |v| v.to_string()),
                want.map_or("none".into(), |v| v.to_string()),
            )));
        }
        let changes = Arc::new(crate::changes::Changes::default());
        let hooks = changes.clone();
        let manager = SqliteConnectionManager::file(path)
            .with_flags(flags)
            .with_init(move |c| {
                if read_only {
                    c.pragma_update(None, "foreign_keys", "ON")?;
                    crate::sql_functions::register(c)?;
                } else {
                    init_connection(c)?;
                }
                c.busy_timeout(std::time::Duration::from_secs(5))?;
                crate::authorizer::install(c)?;
                hooks.install(c)
            });
        let pool = Pool::builder()
            .max_size(2)
            .build(manager)
            .map_err(DbInitError::Pool)?;
        let permits = pool.max_size() as usize;
        Ok(Self {
            pool: Arc::new(pool),
            memo: Arc::new(QueryMemo::default()),
            gate: Arc::new(Semaphore::new(permits)),
            background: Arc::new(Semaphore::new(background_permits(permits))),
            interactive_writers: Arc::default(),
            writing: Arc::default(),
            changes,
            lock_waits: LockWaits::default(),
            derived_dimensions: Arc::default(),
            _checkpointer: None,
        })
    }

    /// Open (or create) the SQLite file at `path` and apply migrations.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbInitError> {
        // `journal_mode` is persisted in the file, so set it once here
        // rather than from every pooled connection. It needs an
        // exclusive lock and SQLite does NOT route it through
        // `busy_timeout`, so a connection coming up while migrations
        // hold a write transaction fails instantly — which is what made
        // every fresh project log `ERROR database is locked`.
        let setup = Connection::open(path.as_ref()).map_err(DbInitError::Sqlite)?;
        setup
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(DbInitError::Sqlite)?;
        require_math_functions(&setup)?;
        drop(setup);

        let changes = Arc::new(crate::changes::Changes::default());
        let hooks = changes.clone();
        let manager = SqliteConnectionManager::file(path.as_ref()).with_init(move |c| {
            init_connection(c)?;
            crate::authorizer::install(c)?;
            hooks.install(c)
        });
        let pool = Pool::builder()
            .max_size(8)
            .build(manager)
            .map_err(DbInitError::Pool)?;

        let mut conn = pool.get().map_err(DbInitError::Pool)?;
        // Another handle on the file — the instance this one replaces, still
        // winding down — may hold the write lock or a schema read just now:
        // migrating is repeatable, so wait it out rather than fail to start.
        let mut attempt = 0;
        loop {
            match migrate_and_compile(&mut conn) {
                Err(DbInitError::Datasets(m) | DbInitError::Migration(m))
                    if attempt < OPEN_RETRIES && m.contains("locked") =>
                {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                done => break done?,
            }
        }
        info!("oxplow db opened at {}", path.as_ref().display());
        let checkpointer = Checkpointer::start(path.as_ref())?;

        let permits = pool.max_size() as usize;
        Ok(Self {
            pool: Arc::new(pool),
            memo: Arc::new(QueryMemo::default()),
            gate: Arc::new(Semaphore::new(permits)),
            background: Arc::new(Semaphore::new(background_permits(permits))),
            interactive_writers: Arc::default(),
            writing: Arc::default(),
            changes,
            lock_waits: LockWaits::default(),
            derived_dimensions: Arc::default(),
            _checkpointer: Some(Arc::new(checkpointer)),
        })
    }

    /// In-memory DB for tests. Each call returns a fresh DB.
    ///
    /// Public so other crates' tests can build a Services graph
    /// without needing a tempfile.
    pub fn in_memory() -> Self {
        Self::memory(|conn| load_migrated(conn).expect("in-memory migrations and datasets"))
    }

    /// A new in-memory database holding what this one (an in-memory one)
    /// holds now: a test's starting state, made once and copied for each
    /// case that needs one of its own. Nothing else may be using this one.
    pub fn copy_in_memory(&self) -> Result<Self, DbInitError> {
        let fail = |e: String| DbInitError::Migration(format!("copying a database: {e}"));
        let copy = Self::memory(|_| {});
        let source = self.pool.get().map_err(|e| fail(e.to_string()))?;
        let mut target = copy.pool.get().map_err(|e| fail(e.to_string()))?;
        rusqlite::backup::Backup::new(&source, &mut target)
            .and_then(|b| b.run_to_completion(1000, std::time::Duration::ZERO, None))
            .map_err(|e| fail(e.to_string()))?;
        drop(target);
        Ok(copy)
    }

    /// An in-memory database whose one connection `load` fills.
    fn memory(load: impl FnOnce(&mut Connection)) -> Self {
        let changes = Arc::new(crate::changes::Changes::default());
        let hooks = changes.clone();
        let manager = SqliteConnectionManager::memory().with_init(move |c| {
            c.pragma_update(None, "foreign_keys", "ON")?;
            crate::sql_functions::register(c)?;
            crate::authorizer::install(c)?;
            hooks.install(c)
        });
        // The one connection is the database: closing it when idle or old
        // (r2d2's defaults, 10 and 30 minutes) would drop the data, and the
        // reaper doing so keeps the pool's threads up to 30 s past a drop.
        let pool = Pool::builder()
            .max_size(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .build(manager)
            .expect("in-memory sqlite pool builds");
        let mut conn = pool.get().expect("in-memory sqlite connection");
        require_math_functions(&conn).expect("SQLite has its math functions");
        load(&mut conn);
        drop(conn);
        let permits = pool.max_size() as usize;
        Self {
            pool: Arc::new(pool),
            memo: Arc::new(QueryMemo::default()),
            gate: Arc::new(Semaphore::new(permits)),
            background: Arc::new(Semaphore::new(background_permits(permits))),
            interactive_writers: Arc::default(),
            writing: Arc::default(),
            changes,
            lock_waits: LockWaits::default(),
            derived_dimensions: Arc::default(),
            _checkpointer: None,
        }
    }

    /// Take a slot before dispatching DB work to the blocking pool.
    ///
    /// Sized to the connection pool: without it, `Database::call` spawns a
    /// blocking thread per caller, and the metric path fanned out to ~197 of
    /// them against 8 connections — ~189 OS threads (2 MB of stack each) whose
    /// entire job was to block inside `pool.get`. Waiting here
    /// instead makes the queue a cheap async wait. Throughput is unchanged:
    /// only `max_size` tasks could ever hold a connection anyway.
    ///
    /// Safe against deadlock because a permit is only held across the
    /// `spawn_blocking` itself, and the closures are synchronous — they cannot
    /// await another gated call, so permits never nest.
    /// How many write transactions are open on this handle right now. A
    /// transaction lives only inside the synchronous closure its caller
    /// hands in, so this is zero at any await point of a caller that holds
    /// none; a test samples it where a long await (a model's reply) happens
    /// to show no transaction is held across it.
    pub fn write_transactions_open(&self) -> usize {
        self.writing.load(std::sync::atomic::Ordering::Acquire)
    }

    async fn db_permit(&self) -> Result<DbPermit, oxplow_domain::DomainError> {
        self.permit(false).await
    }

    /// A slot for a write transaction: counted as interactive while it
    /// waits when it runs for a request a person waits on.
    async fn write_permit(&self) -> Result<DbPermit, oxplow_domain::DomainError> {
        self.permit(true).await
    }

    async fn permit(&self, writing: bool) -> Result<DbPermit, oxplow_domain::DomainError> {
        let closed = |_| oxplow_domain::DomainError::Storage("db gate closed".into());
        let interactive = is_interactive();
        // Visible to background writers from the moment it asks, not when
        // it gets a slot.
        let interactive_write =
            (interactive && writing).then(|| InteractiveWrite::enter(&self.interactive_writers));
        let background = if interactive {
            None
        } else {
            Some(
                self.background
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(closed)?,
            )
        };
        let gate = self.gate.clone().acquire_owned().await.map_err(closed)?;
        Ok(DbPermit {
            interactive,
            lock_wait: if interactive {
                self.lock_waits.interactive
            } else {
                self.lock_waits.background
            },
            _gate: gate,
            _background: background,
            interactive_write,
            waiting: self.interactive_writers.clone(),
        })
    }

    /// This handle's calls give up on the write lock after `wait`: a test of
    /// what happens past the wait doesn't sit through the real one.
    #[cfg(test)]
    pub(crate) fn with_lock_wait(mut self, wait: std::time::Duration) -> Self {
        self.lock_waits = LockWaits {
            interactive: wait,
            background: wait,
        };
        self
    }

    /// The shared memo cells (see [`QueryMemo`]). Scoped to this `Database`,
    /// so every store built over the same handle sees one another's
    /// invalidations.
    pub(crate) fn memo(&self) -> &QueryMemo {
        &self.memo
    }

    /// Borrow a connection from the pool. Most stores should call this
    /// inside a `spawn_blocking` so the synchronous rusqlite API doesn't
    /// stall the tokio runtime.
    pub(crate) fn conn(
        &self,
    ) -> Result<r2d2::PooledConnection<SqliteConnectionManager>, r2d2::Error> {
        self.pool.get()
    }

    /// Best-effort connection-pool drain. Useful at app shutdown so
    /// SQLite file handles release before we exit; under normal Drop
    /// the pool's connections close lazily.
    ///
    /// Note: this only works while no other `Arc<Database>` clones
    /// hold connections — by definition, nothing checked out from the
    /// pool. Call from the daemon shutdown path after services have
    /// been told to stop.
    pub fn close(&self) {
        // r2d2 doesn't expose a public drain API. We can flush the
        // pool by setting an aggressive max_idle_lifetime on a clone,
        // but the simplest correct thing is to let Drop handle it.
        // This method exists as a hook for callers who want to be
        // explicit about shutdown ordering — in practice it's a
        // no-op today but reserves the API contract.
        tracing::debug!("oxplow db close requested");
    }

    /// Run a closure with a borrowed connection. Pure convenience
    /// wrapper that maps pool errors into `oxplow_domain::DomainError`.
    pub(crate) fn with_conn<R>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<R>,
    ) -> Result<R, oxplow_domain::DomainError> {
        let conn = self
            .conn()
            .map_err(|e| oxplow_domain::DomainError::Storage(format!("pool: {e}")))?;
        f(&conn).map_err(map_sql_err)
    }

    /// Run a blocking DB closure off the async runtime. Wraps
    /// `spawn_blocking` + [`Self::with_conn`] and flattens the
    /// `JoinError` (a panicked blocking task) into a `DomainError`
    /// instead of unwrapping it. Store methods should prefer this over
    /// hand-rolling the `spawn_blocking(move || db.with_conn(…)).await
    /// .unwrap()` dance.
    pub(crate) async fn call<R, F>(&self, f: F) -> Result<R, oxplow_domain::DomainError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let permit = self.db_permit().await?;
        let db = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _permit = permit; // held for the duration of the DB work
            _permit.yield_to_interactive();
            let _wait = LockWaitScope::enter(&_permit);
            db.with_conn(f)
        })
        .await
        .map_err(|e| oxplow_domain::DomainError::Storage(format!("db task panicked: {e}")))?;
        self.changes.flush();
        out
    }

    /// Like [`Self::call`] but hands the closure a `&mut Connection`, for
    /// the few stores that need a `rusqlite::Transaction` (which borrows
    /// the connection mutably). The closure returns a `DomainError`
    /// directly — transaction methods already map their own SQL errors —
    /// rather than the `rusqlite::Result` `call` expects.
    pub(crate) async fn call_mut<R, F>(&self, f: F) -> Result<R, oxplow_domain::DomainError>
    where
        F: FnOnce(&mut Connection) -> Result<R, oxplow_domain::DomainError> + Send + 'static,
        R: Send + 'static,
    {
        let permit = self.db_permit().await?;
        let db = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            _permit.yield_to_interactive();
            let _wait = LockWaitScope::enter(&_permit);
            let mut conn = db
                .conn()
                .map_err(|e| oxplow_domain::DomainError::Storage(format!("pool: {e}")))?;
            f(&mut conn)
        })
        .await
        .map_err(|e| oxplow_domain::DomainError::Storage(format!("db task panicked: {e}")))?;
        self.changes.flush();
        out
    }

    /// Hear which tables commits touched: each message is the tables one or
    /// more calls committed writes to, sent after they committed (P4.6).
    /// A lagging receiver misses messages; treat a lag as "anything may
    /// have changed".
    pub fn subscribe_changes(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::changes::TablesChanged> {
        self.changes.subscribe()
    }
}

impl Database {
    /// Compile the enabled extensions' datasets over the core ones
    /// ([`crate::datasets::compile_extensions`]): each extension's errors.
    pub async fn compile_extension_datasets(
        &self,
        extensions: Vec<crate::datasets::ExtensionDatasets>,
    ) -> Result<std::collections::BTreeMap<String, Vec<String>>, oxplow_domain::DomainError> {
        self.transaction(move |tx| crate::datasets::compile_extensions(tx, &extensions))
            .await
    }

    /// Publish the complete candidate SQL dataset set, or retain the previous
    /// set with structured diagnostics. Validation rejection is never retried;
    /// storage contention uses the normal transaction retry. This coordinates
    /// SQL datasets only, not the runtime's in-memory extension registries.
    pub async fn replace_extension_datasets(
        &self,
        extensions: Vec<crate::datasets::ExtensionDatasets>,
    ) -> Result<(), TxError<crate::datasets::ExtensionDatasetErrors>> {
        self.transaction_or(move |tx| crate::datasets::replace_extensions(tx, &extensions))
            .await
    }

    /// Check the extensions' datasets without publishing them — works on a
    /// read-only database ([`crate::datasets::check_extensions`]); `stubs`
    /// stand in for declared entities that haven't synced.
    pub async fn check_extension_datasets(
        &self,
        extensions: Vec<crate::datasets::ExtensionDatasets>,
        stubs: Vec<crate::datasets::EntityStub>,
    ) -> Result<crate::datasets::CheckedDatasets, oxplow_domain::DomainError> {
        self.read(move |tx| crate::datasets::check_extensions(tx, &extensions, &stubs))
            .await
    }

    /// Run a read-only closure off the async runtime, in a DEFERRED
    /// transaction: one consistent snapshot across its statements, and no
    /// write lock (a [`Self::transaction`] begins IMMEDIATE). Always rolled
    /// back, so a stray write in `f` never lands.
    pub async fn read<R, F>(&self, f: F) -> Result<R, oxplow_domain::DomainError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<R, oxplow_domain::DomainError>
            + Send
            + 'static,
        R: Send + 'static,
    {
        self.read_or(move |tx| f(tx).map_err(TxError::Storage))
            .await
            .map_err(TxError::<std::convert::Infallible>::into_storage)
    }

    /// [`Self::read`] whose closure may end it with a reason of its own
    /// (`TxError::Aborted`), handed back as given.
    pub async fn read_or<R, A, F>(&self, f: F) -> Result<R, TxError<A>>
    where
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<R, TxError<A>> + Send + 'static,
        R: Send + 'static,
        A: Send + 'static,
    {
        let out = self
            .call_mut(move |conn| {
                let tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
                    .map_err(map_sql_err)?;
                let out = match f(&tx) {
                    Ok(v) => Ok(v),
                    Err(TxError::Storage(e)) => return Err(e),
                    Err(TxError::Aborted(a)) => Err(a),
                };
                tx.rollback().map_err(map_sql_err)?;
                Ok(out)
            })
            .await
            .map_err(TxError::Storage)?;
        out.map_err(TxError::Aborted)
    }

    /// Run `f` inside a single SQLite transaction, off the async
    /// runtime. THE composition point for multi-write actions: services
    /// compose sync `*_tx(conn, …)` store cores inside one closure so a
    /// user-visible action commits or rolls back as a unit (see
    /// `.context/data-model.md`, "Transactions").
    ///
    /// Owns the `SQLITE_BUSY` retry: a failed attempt rolled back and
    /// left no trace, so re-running the closure is safe by
    /// construction — which is why `f` is `Fn`, not `FnOnce`, and why
    /// retry lives here and nowhere else. Only [`DomainError::Busy`]
    /// retries (bounded, short backoff); every other error — including
    /// `Constraint` — returns immediately after rollback.
    ///
    /// Event-bus emits, page_ref projections, and snapshot requests
    /// belong AFTER this returns, never inside `f`.
    #[track_caller]
    pub fn transaction<R, F>(
        &self,
        f: F,
    ) -> impl std::future::Future<Output = Result<R, oxplow_domain::DomainError>> + '_
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, oxplow_domain::DomainError> + Send + 'static,
        R: Send + 'static,
    {
        let caller = std::panic::Location::caller();
        async move {
            self.write_transaction(
                caller,
                None,
                move |tx| f(tx).map_err(TxError::Storage),
                true,
            )
            .await
            .map_err(TxError::<std::convert::Infallible>::into_storage)
        }
    }

    /// [`Self::transaction`] that names what it writes in the slow-write
    /// log (`caller=file:line (label)`), for a caller whose one line serves
    /// many things.
    #[track_caller]
    pub fn transaction_labeled<R, F>(
        &self,
        label: impl Into<String>,
        f: F,
    ) -> impl std::future::Future<Output = Result<R, oxplow_domain::DomainError>> + '_
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, oxplow_domain::DomainError> + Send + 'static,
        R: Send + 'static,
    {
        let caller = std::panic::Location::caller();
        let label = label.into();
        async move {
            self.write_transaction(
                caller,
                Some(label),
                move |tx| f(tx).map_err(TxError::Storage),
                true,
            )
            .await
            .map_err(TxError::<std::convert::Infallible>::into_storage)
        }
    }

    /// [`Self::transaction`] whose closure may end it with a reason of its
    /// own (`TxError::Aborted`): rolled back, never retried, handed back
    /// as given — so a caller needn't smuggle its reason out through a
    /// side channel. A `TxError::Storage` that is busy is retried, as ever.
    #[track_caller]
    pub fn transaction_or<R, A, F>(
        &self,
        f: F,
    ) -> impl std::future::Future<Output = Result<R, TxError<A>>> + '_
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, TxError<A>> + Send + 'static,
        R: Send + 'static,
        A: Send + 'static,
    {
        self.write_transaction(std::panic::Location::caller(), None, f, true)
    }

    /// Run a activation transaction on the database worker. Unlike
    /// [`Self::transaction_or`], the closure owns its commit boundary so it
    /// can keep synchronous activation reservations alive across SQL commit
    /// and an infallible in-memory swap. The closure must not perform process
    /// or network work; it must hold the necessary reader/writer boundary and
    /// leave the host fail-closed if the activation panics after commit.
    ///
    /// A returned success without calling `commit` is an invariant error and
    /// rolls back. Errors before commit may retry only for storage contention;
    /// no result is retried after commit, including a post-commit `Busy`.
    pub async fn transaction_with_activation<R, A, F>(&self, f: F) -> Result<R, TxError<A>>
    where
        F: Fn(&mut ActivationTransaction<'_>) -> Result<R, TxError<A>> + Send + 'static,
        R: Send + 'static,
        A: Send + 'static,
    {
        const MAX_ATTEMPTS: u32 = 3;
        const BACKOFF: [std::time::Duration; 2] = [
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(200),
        ];
        let permit = self.write_permit().await.map_err(TxError::Storage)?;
        let db = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            _permit.yield_to_interactive();
            let _wait = LockWaitScope::enter(&_permit);
            let _writing = WritingGuard::enter(&db.writing);
            let _flush_changes = ActivationChangeFlush(db.changes.clone());
            let mut attempt: u32 = 0;
            loop {
                attempt += 1;
                let mut conn = db.conn().map_err(|e| {
                    TxError::Storage(oxplow_domain::DomainError::Storage(format!("pool: {e}")))
                })?;
                let tx = match conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                {
                    Ok(tx) => tx,
                    Err(error) => {
                        let error = map_sql_err(error);
                        if error.is_retryable() && attempt < MAX_ATTEMPTS {
                            std::thread::sleep(BACKOFF[(attempt - 1) as usize % BACKOFF.len()]);
                            continue;
                        }
                        return Err(TxError::Storage(error));
                    }
                };
                let mut activation = ActivationTransaction {
                    transaction: Some(tx),
                    committed: false,
                };
                let result = f(&mut activation);
                let committed = activation.committed;
                drop(activation);
                match result {
                    Ok(value) if committed => return Ok(value),
                    Ok(_) => {
                        return Err(TxError::Storage(oxplow_domain::DomainError::Invalid(
                            "activation transaction returned without committing".into(),
                        )));
                    }
                    Err(error) if committed => return Err(error),
                    Err(TxError::Storage(error))
                        if error.is_retryable() && attempt < MAX_ATTEMPTS =>
                    {
                        // The activation transaction dropped without a
                        // successful commit, so SQLite rolled this attempt back.
                        std::thread::sleep(BACKOFF[(attempt - 1) as usize % BACKOFF.len()]);
                    }
                    Err(error) => return Err(error),
                }
            }
        })
        .await
        .map_err(|e| {
            TxError::Storage(oxplow_domain::DomainError::Storage(format!(
                "db task panicked: {e}"
            )))
        });
        out?
    }

    /// [`Self::transaction`] on the calling thread, once: for construction
    /// before there's a runtime to await on (services publishing what they
    /// hold so the first read sees it). Never call it from async code.
    pub fn transaction_now<R>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<R, oxplow_domain::DomainError>,
    ) -> Result<R, oxplow_domain::DomainError> {
        let mut conn = self
            .conn()
            .map_err(|e| oxplow_domain::DomainError::Storage(format!("pool: {e}")))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let value = f(&tx)?;
        tx.commit().map_err(map_sql_err)?;
        self.changes.flush();
        Ok(value)
    }

    /// [`Self::transaction`], always rolled back: what `f` would do, with
    /// the write lock and the busy retry of a real run, and nothing kept.
    /// A command's dry run (a proposal's preview) runs its handler here.
    #[track_caller]
    pub fn rehearse<R, F>(
        &self,
        f: F,
    ) -> impl std::future::Future<Output = Result<R, oxplow_domain::DomainError>> + '_
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, oxplow_domain::DomainError> + Send + 'static,
        R: Send + 'static,
    {
        let caller = std::panic::Location::caller();
        async move {
            self.write_transaction(
                caller,
                None,
                move |tx| f(tx).map_err(TxError::Storage),
                false,
            )
            .await
            .map_err(TxError::<std::convert::Infallible>::into_storage)
        }
    }

    /// [`Self::rehearse`] whose closure may end it with a reason of its own,
    /// as [`Self::transaction_or`].
    #[track_caller]
    pub fn rehearse_or<R, A, F>(
        &self,
        f: F,
    ) -> impl std::future::Future<Output = Result<R, TxError<A>>> + '_
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, TxError<A>> + Send + 'static,
        R: Send + 'static,
        A: Send + 'static,
    {
        self.write_transaction(std::panic::Location::caller(), None, f, false)
    }

    async fn write_transaction<R, A, F>(
        &self,
        caller: &'static std::panic::Location<'static>,
        label: Option<String>,
        f: F,
        commit: bool,
    ) -> Result<R, TxError<A>>
    where
        F: Fn(&rusqlite::Transaction<'_>) -> Result<R, TxError<A>> + Send + 'static,
        R: Send + 'static,
        A: Send + 'static,
    {
        let queued = std::time::Instant::now();
        const MAX_ATTEMPTS: u32 = 3;
        const BACKOFF: [std::time::Duration; 2] = [
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(200),
        ];
        let permit = self.write_permit().await.map_err(TxError::Storage)?;
        let db = self.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            _permit.yield_to_interactive();
            let _wait = LockWaitScope::enter(&_permit);
            let _writing = WritingGuard::enter(&db.writing);
            let mut attempt: u32 = 0;
            loop {
                attempt += 1;
                let mut conn = db.conn().map_err(|e| {
                    TxError::Storage(oxplow_domain::DomainError::Storage(format!("pool: {e}")))
                })?;
                // IMMEDIATE: take the write lock at BEGIN (waiting under
                // `busy_timeout`). A deferred read-then-write transaction
                // fails with SQLITE_BUSY_SNAPSHOT when another commits
                // between its read and its first write, which no wait fixes.
                // So Busy comes at BEGIN, and is retried like any other.
                let sql = |e| TxError::Storage(map_sql_err(e));
                let outcome = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(sql)
                    .and_then(|tx| {
                        let locked = std::time::Instant::now();
                        let value = f(&tx)?;
                        let ending = std::time::Instant::now();
                        if commit {
                            tx.commit().map_err(sql)?;
                        } else {
                            tx.rollback().map_err(sql)?;
                        }
                        note_write(caller, label.as_deref(), queued, locked, ending);
                        Ok(value)
                    });
                match outcome {
                    Ok(value) => return Ok(value),
                    Err(TxError::Storage(err)) if err.is_retryable() && attempt < MAX_ATTEMPTS => {
                        // Dropped `tx` already rolled back; safe to rerun.
                        std::thread::sleep(BACKOFF[(attempt - 1) as usize % BACKOFF.len()]);
                    }
                    Err(err) => return Err(err),
                }
            }
        })
        .await
        .map_err(|e| {
            TxError::Storage(oxplow_domain::DomainError::Storage(format!(
                "db task panicked: {e}"
            )))
        });
        self.changes.flush();
        out?
    }
}

/// How the slow-write log names a writer: where it asked from, and, for a
/// caller that serves many (a search index restating one kind among many),
/// what it was writing: `file:line (label)`.
pub fn write_caller(caller: &std::panic::Location<'_>, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{}:{} ({label})", caller.file(), caller.line()),
        None => format!("{}:{}", caller.file(), caller.line()),
    }
}

/// A write that waited, or held the write lock, past this is logged.
const SLOW_WRITE: std::time::Duration = std::time::Duration::from_millis(250);

/// Say so when a write transaction was slow: `queued` is when its caller
/// asked, `locked` when it had the write lock, `ending` when its work was
/// done and its commit began (`commit_ms` is the commit's own share of
/// `held_ms`). Every other writer, and every request that writes (a stream
/// switch), waits behind the holder.
fn note_write(
    caller: &std::panic::Location<'_>,
    label: Option<&str>,
    queued: std::time::Instant,
    locked: std::time::Instant,
    ending: std::time::Instant,
) {
    let held = locked.elapsed();
    let waited = locked.saturating_duration_since(queued);
    if held >= SLOW_WRITE || waited >= SLOW_WRITE {
        tracing::warn!(
            caller = %write_caller(caller, label),
            waited_ms = waited.as_millis() as u64,
            held_ms = held.as_millis() as u64,
            commit_ms = ending.elapsed().as_millis() as u64,
            "slow database write"
        );
    }
}

/// How a transaction a caller may end ([`Database::transaction_or`],
/// `rehearse_or`, `read_or`) ended without committing.
#[derive(Debug)]
pub enum TxError<A> {
    /// The database: a busy one is retried; any other comes back as is.
    Storage(oxplow_domain::DomainError),
    /// The caller's own reason: rolled back, never retried, handed back.
    Aborted(A),
}

/// Counts a write transaction open for as long as it is held.
struct WritingGuard<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> WritingGuard<'a> {
    fn enter(count: &'a std::sync::atomic::AtomicUsize) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(count)
    }
}

impl Drop for WritingGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// A database transaction whose commit is explicit so an activation can keep
/// its reservation guards alive while SQL commits and then swap memory state.
pub struct ActivationTransaction<'conn> {
    transaction: Option<rusqlite::Transaction<'conn>>,
    committed: bool,
}

/// Flush committed table changes when the activation worker exits, even if
/// its async caller was canceled or the callback unwound after committing.
struct ActivationChangeFlush(Arc<crate::changes::Changes>);

impl Drop for ActivationChangeFlush {
    fn drop(&mut self) {
        self.0.flush();
    }
}

impl<'conn> ActivationTransaction<'conn> {
    /// The live SQLite transaction; unavailable after a commit attempt.
    pub fn transaction(&self) -> Result<&rusqlite::Transaction<'conn>, oxplow_domain::DomainError> {
        self.transaction.as_ref().ok_or_else(|| {
            oxplow_domain::DomainError::Invariant(
                "activation transaction is no longer available".into(),
            )
        })
    }

    /// Commit the SQL changes. The committed flag is set only if SQLite
    /// confirms the commit succeeded.
    pub fn commit(&mut self) -> Result<(), oxplow_domain::DomainError> {
        let transaction = self.transaction.take().ok_or_else(|| {
            oxplow_domain::DomainError::Invariant(
                "activation transaction is no longer available".into(),
            )
        })?;
        transaction.commit().map_err(map_sql_err)?;
        self.committed = true;
        Ok(())
    }
}

impl<A> From<oxplow_domain::DomainError> for TxError<A> {
    fn from(e: oxplow_domain::DomainError) -> Self {
        TxError::Storage(e)
    }
}

impl TxError<std::convert::Infallible> {
    /// The storage error of a transaction no caller can end.
    pub fn into_storage(self) -> oxplow_domain::DomainError {
        match self {
            TxError::Storage(e) => e,
            TxError::Aborted(never) => match never {},
        }
    }
}

/// Classify a `rusqlite::Error` into the typed `DomainError` storage
/// variants so upper layers can implement retry / user-message policy
/// instead of pattern-matching on stringified SQL errors:
/// constraint violations → `Constraint`, `SQLITE_BUSY`/`SQLITE_LOCKED`
/// → `Busy` (retryable), everything else → `Storage`.
/// A `Timestamp` as the TEXT SQLite stores: the fixed-width RFC 3339 form
/// (`YYYY-MM-DDTHH:MM:SS.ffffffZ`, 27 chars) that `Timestamp` itself
/// produces, so lexicographic `ORDER BY` / `BETWEEN` on a timestamp column
/// is chronological. Every store goes through this one helper.
pub fn ts_to_string(ts: Timestamp) -> String {
    ts.to_text()
}

/// The inverse of [`ts_to_string`]; accepts any RFC 3339 text (other
/// producers).
pub fn string_to_ts(s: &str) -> Result<Timestamp, DomainError> {
    Timestamp::parse(s).map_err(|e| DomainError::Invalid(format!("bad timestamp `{s}`: {e}")))
}

pub fn map_sql_err(e: rusqlite::Error) -> oxplow_domain::DomainError {
    use rusqlite::ffi::ErrorCode;
    match &e {
        rusqlite::Error::SqliteFailure(f, _) => match f.code {
            ErrorCode::ConstraintViolation => {
                oxplow_domain::DomainError::Constraint(format!("sql: {e}"))
            }
            // A full disk says nothing about the write, which lands once
            // there is room; SQLite can't open its own temporary files then
            // either.
            ErrorCode::DatabaseBusy
            | ErrorCode::DatabaseLocked
            | ErrorCode::DiskFull
            | ErrorCode::CannotOpen => oxplow_domain::DomainError::Busy(format!("sql: {e}")),
            _ => oxplow_domain::DomainError::Storage(format!("sql: {e}")),
        },
        _ => oxplow_domain::DomainError::Storage(format!("sql: {e}")),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DbInitError {
    #[error("connection pool: {0}")]
    Pool(r2d2::Error),
    #[error("migration: {0}")]
    Migration(String),
    #[error("sqlite: {0}")]
    Sqlite(rusqlite::Error),
    #[error("datasets: {0}")]
    Datasets(String),
    /// This build of oxplow lacks something the database needs.
    #[error("build: {0}")]
    Build(String),
}

/// Bring a database to this build: drop the dataset views, apply the
/// migrations, then compile the datasets (P4.2). The views are recreated at
/// every open, so a migration never works around one — and never creates
/// one: a published view is a dataset file.
/// `conn` (empty) as `migrate_and_compile` would leave it, restored from a
/// migrated template kept on disk: 128 migrations and the core datasets
/// cost ~300 ms, and every test builds a fresh database — in its own
/// process under nextest, so only a file outlives one. The template is
/// keyed by this executable's build and today's date (a dataset twin's
/// keep-until compares against today), written once and atomically.
/// Without a usable temp dir it migrates directly.
fn load_migrated(conn: &mut Connection) -> Result<(), DbInitError> {
    let Some(path) = template_path() else {
        return migrate_and_compile(conn);
    };
    if !path.exists() {
        write_template(&path)?;
    }
    match conn.restore(
        rusqlite::MAIN_DB,
        &path,
        None::<fn(rusqlite::backup::Progress)>,
    ) {
        Ok(()) => Ok(()),
        // An unreadable template is dropped; this one migrates directly.
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            migrate_and_compile(conn)
        }
    }
}

/// Where this build's migrated template lives:
/// `<temp>/oxplow-db-templates/<build + date>.sqlite`.
fn template_path() -> Option<std::path::PathBuf> {
    use std::hash::{Hash, Hasher};
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(&exe).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    exe.hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified().ok()?.hash(&mut h);
    crate::datasets::today().hash(&mut h);
    Some(
        std::env::temp_dir()
            .join("oxplow-db-templates")
            .join(format!("{:016x}.sqlite", h.finish())),
    )
}

/// Write a new template at `path` (through a temporary file renamed into
/// place, so a concurrent reader never sees half of one), and drop
/// templates older than a day.
fn write_template(path: &std::path::Path) -> Result<(), DbInitError> {
    let fail = |e: String| DbInitError::Migration(format!("migrated template: {e}"));
    let dir = path.parent().ok_or_else(|| fail("no parent".into()))?;
    std::fs::create_dir_all(dir).map_err(|e| fail(e.to_string()))?;
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    // Migrated in memory, as a test database is (a migration's journal
    // mode switch is refused on a file inside its transaction), then
    // copied out page for page.
    let mut conn = Connection::open_in_memory().map_err(|e| fail(e.to_string()))?;
    migrate_and_compile(&mut conn)?;
    conn.backup(
        rusqlite::MAIN_DB,
        &tmp,
        None::<fn(rusqlite::backup::Progress)>,
    )
    .map_err(|e| fail(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| fail(e.to_string()))?;
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

pub(crate) fn migrate_and_compile(conn: &mut Connection) -> Result<(), DbInitError> {
    // A dataset's SQL may call the shared functions (`uri`).
    crate::sql_functions::register(conn).map_err(DbInitError::Sqlite)?;
    crate::datasets::drop_all(conn).map_err(|e| DbInitError::Datasets(e.to_string()))?;
    with_foreign_keys_off(conn, |conn| {
        embedded::migrations::runner()
            .run(conn)
            .map(|report| !report.applied_migrations().is_empty())
            .map_err(|e| DbInitError::Migration(e.to_string()))
    })?;
    crate::datasets::compile_core(conn).map_err(|e| DbInitError::Datasets(e.to_string()))
}

/// Run `f` (the migrations) with foreign keys off, then, if it changed
/// anything (`f` returns whether it did), require every reference to
/// resolve before turning them back on. SQLite's procedure for
/// rebuilding a table (create, copy, drop, rename) needs them off: with them
/// on, dropping a table other rows reference deletes under those rows and
/// fails, deferred or not. The pragma is a no-op inside a transaction and
/// refinery runs each migration in one, so it's set here, around them all.
pub(crate) fn with_foreign_keys_off(
    conn: &mut Connection,
    f: impl FnOnce(&mut Connection) -> Result<bool, DbInitError>,
) -> Result<(), DbInitError> {
    conn.pragma_update(None, "foreign_keys", "OFF")
        .map_err(DbInitError::Sqlite)?;
    let ran = f(conn).and_then(|changed| {
        if !changed {
            return Ok(());
        }
        let orphaned: Vec<String> = conn
            .prepare("SELECT DISTINCT \"table\" FROM pragma_foreign_key_check ORDER BY 1")
            .and_then(|mut s| {
                s.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .map_err(DbInitError::Sqlite)?;
        if orphaned.is_empty() {
            Ok(())
        } else {
            Err(DbInitError::Migration(format!(
                "migrations left rows referencing nothing in {}",
                orphaned
                    .iter()
                    .map(|t| format!("`{t}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )))
        }
    });
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(DbInitError::Sqlite)?;
    ran
}

#[cfg(test)]
mod tests {
    /// The slow-write log names where a writer asked from, and what it was
    /// writing when its line serves many things.
    #[test]
    fn the_slow_write_log_names_the_caller_and_its_label() {
        let here = std::panic::Location::caller();
        let plain = write_caller(here, None);
        assert_eq!(plain, format!("{}:{}", here.file(), here.line()));
        assert_eq!(
            write_caller(here, Some("search kind task")),
            format!("{plain} (search kind task)")
        );
    }

    /// A person's write (a stream switch) doesn't queue behind the
    /// background's: with one writer holding the lock and a crowd of
    /// background writers behind it, an interactive one gets the lock as
    /// soon as the holder lets go, instead of whenever SQLite's busy wait
    /// happens to favour it (a switch waited minutes behind a
    /// startup's writes).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_interactive_write_goes_ahead_of_queued_background_writes() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("t.sqlite")).unwrap();
        db.transaction(|tx| {
            tx.execute("CREATE TABLE lane_test (n INTEGER)", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        let write = |db: Database, hold: u64| {
            tokio::spawn(async move {
                db.transaction(move |tx| {
                    tx.execute("INSERT INTO lane_test (n) VALUES (1)", [])
                        .map_err(map_sql_err)?;
                    std::thread::sleep(Duration::from_millis(hold));
                    Ok(())
                })
                .await
                .unwrap();
            })
        };
        // One holds the lock for a while; twenty background writers queue.
        let mut background = vec![write(db.clone(), 700)];
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..20 {
            background.push(write(db.clone(), 150));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        let asked = Instant::now();
        interactive(db.transaction(|tx| {
            tx.execute("INSERT INTO lane_test (n) VALUES (2)", [])
                .map_err(map_sql_err)?;
            Ok(())
        }))
        .await
        .unwrap();
        let took = asked.elapsed();
        assert!(
            took < Duration::from_millis(1300),
            "the interactive write waited {took:?}: behind the holder (700 ms) and no queue"
        );
        for b in background {
            b.await.unwrap();
        }
        let count: i64 = db
            .read(|tx| {
                tx.query_row("SELECT count(*) FROM lane_test", [], |r| r.get(0))
                    .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(count, 22, "nothing a background writer did was lost");
    }

    /// The same for a write made through `Database::call`, whatever the
    /// API: counted as an interactive writer when it has to wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_interactive_call_write_goes_ahead_of_queued_background_writes() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("t.sqlite")).unwrap();
        db.transaction(|tx| {
            tx.execute("CREATE TABLE lane_test (n INTEGER)", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        let write = |db: Database, hold: u64| {
            tokio::spawn(async move {
                db.transaction(move |tx| {
                    tx.execute("INSERT INTO lane_test (n) VALUES (1)", [])
                        .map_err(map_sql_err)?;
                    std::thread::sleep(Duration::from_millis(hold));
                    Ok(())
                })
                .await
                .unwrap();
            })
        };
        let mut background = vec![write(db.clone(), 700)];
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..20 {
            background.push(write(db.clone(), 150));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        let asked = Instant::now();
        interactive(db.call(|conn| {
            conn.execute("INSERT INTO lane_test (n) VALUES (2)", [])?;
            Ok(())
        }))
        .await
        .unwrap();
        let took = asked.elapsed();
        assert!(
            took < Duration::from_millis(1300),
            "the interactive call write waited {took:?}"
        );
        for b in background {
            b.await.unwrap();
        }
    }

    /// Standing aside for a person's write never fails a background one:
    /// it waits its turn, and every one of them lands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_background_writer_that_yields_is_never_refused() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("t.sqlite")).unwrap();
        db.transaction(|tx| {
            tx.execute("CREATE TABLE lane_test (n INTEGER)", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        // A steady run of person's writes, each holding the lock a while,
        // under a background `call` write and a background transaction.
        let people: Vec<_> = (0..12)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(interactive(async move {
                    db.transaction(|tx| {
                        tx.execute("INSERT INTO lane_test (n) VALUES (2)", [])
                            .map_err(map_sql_err)?;
                        std::thread::sleep(Duration::from_millis(300));
                        Ok(())
                    })
                    .await
                    .unwrap();
                }))
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let by_call = db.call(|conn| {
            conn.execute("INSERT INTO lane_test (n) VALUES (1)", [])?;
            Ok(())
        });
        let by_transaction = db.transaction(|tx| {
            tx.execute("INSERT INTO lane_test (n) VALUES (1)", [])
                .map_err(map_sql_err)?;
            Ok(())
        });
        let (a, b) = tokio::join!(by_call, by_transaction);
        a.expect("the background call write is not refused");
        b.expect("the background transaction is not refused");
        for p in people {
            p.await.unwrap();
        }
        let count: i64 = db
            .read(|tx| {
                tx.query_row("SELECT count(*) FROM lane_test", [], |r| r.get(0))
                    .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(count, 14);
    }

    /// Background work leaves connections for the person's requests.
    #[test]
    fn background_work_never_holds_every_connection() {
        assert_eq!(background_permits(8), 6);
        assert_eq!(background_permits(2), 1);
        assert_eq!(background_permits(1), 1);
    }
    use super::*;

    /// An in-memory database is its one connection, so its pool never closes
    /// it: an idle timeout or a lifetime would drop the data with it. With
    /// neither, the pool schedules no reaper, and its worker threads end
    /// when it is dropped, not up to 30 s later.
    #[test]
    fn an_in_memory_database_never_closes_its_connection() {
        let db = Database::in_memory();
        let copy = db.copy_in_memory().unwrap();
        for pool in [&db.pool, &copy.pool] {
            assert_eq!(pool.idle_timeout(), None);
            assert_eq!(pool.max_lifetime(), None);
        }
    }

    /// A write transaction counts as open exactly while its closure runs
    /// (committed, rolled back or aborted), and not before or after.
    #[tokio::test]
    async fn a_write_transaction_is_counted_while_it_is_open() {
        let db = Database::in_memory();
        assert_eq!(db.write_transactions_open(), 0);
        let inside = db.clone();
        let seen = db
            .transaction(move |_| Ok(inside.write_transactions_open()))
            .await
            .unwrap();
        assert_eq!(seen, 1);
        let inside = db.clone();
        let aborted: Result<(), TxError<usize>> = db
            .transaction_or(move |_| Err(TxError::Aborted(inside.write_transactions_open())))
            .await;
        assert!(matches!(aborted, Err(TxError::Aborted(1))));
        let inside = db.clone();
        let rehearsed = db
            .rehearse(move |_| Ok(inside.write_transactions_open()))
            .await
            .unwrap();
        assert_eq!(rehearsed, 1);
        assert_eq!(db.write_transactions_open(), 0, "none left open");
    }

    /// An existing database opens to write as it is — its datasets not
    /// rebuilt — and only at this build's schema version.
    #[tokio::test]
    async fn an_existing_database_opens_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.sqlite");
        drop(Database::open(&path).unwrap());
        let views = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'view'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let raw = Connection::open(&path).unwrap();
        raw.execute_batch("CREATE VIEW v_kept_by_attach AS SELECT 1")
            .unwrap();
        let before = views(&raw);
        let db = Database::open_existing(&path).unwrap();
        db.transaction(|tx| {
            tx.execute("CREATE TABLE attached_write (x INTEGER)", [])
                .map(|_| ())
                .map_err(crate::map_sql_err)
        })
        .await
        .unwrap();
        assert_eq!(views(&raw), before, "nothing recompiled");
        raw.execute(
            "INSERT INTO refinery_schema_history (version, name, applied_on, checksum)
             VALUES (99999, 'future', 'now', '0')",
            [],
        )
        .unwrap();
        assert!(
            Database::open_existing(&path).is_err(),
            "another build's schema"
        );
    }

    /// A copy holds what its source held when it was made, and the two
    /// change apart afterwards.
    #[tokio::test]
    async fn an_in_memory_copy_starts_equal_and_changes_apart() {
        let db = Database::in_memory();
        let count = |db: &Database| {
            let db = db.clone();
            async move {
                db.read(|c| {
                    c.query_row("SELECT count(*) FROM copied", [], |r| r.get::<_, i64>(0))
                        .map_err(map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        db.transaction(|c| {
            c.execute_batch("CREATE TABLE copied (x); INSERT INTO copied VALUES (1);")
                .map_err(map_sql_err)
        })
        .await
        .unwrap();
        let copy = db.copy_in_memory().unwrap();
        assert_eq!(count(&copy).await, 1);
        copy.transaction(|c| {
            c.execute("INSERT INTO copied VALUES (2)", [])
                .map(|_| ())
                .map_err(map_sql_err)
        })
        .await
        .unwrap();
        assert_eq!((count(&db).await, count(&copy).await), (1, 2));
    }

    /// V4 gives each ended turn the outcome its `agent.turn.ended` logged,
    /// tells the three ends logged `interrupted` apart by the text oxplow
    /// wrote into the answer, clears that text, and rewrites the events to
    /// @4 with the turn's outcome.
    #[test]
    fn v4_gives_old_turns_their_outcome_and_clears_made_up_answers() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(3))
            .run(&mut conn)
            .unwrap();
        // The turns' thread is beside the point here.
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        let ended = [
            (1, "done", "completed"),
            (2, "interrupted", "interrupted"),
            (3, "session ended", "interrupted"),
            (4, "session restarted", "interrupted"),
            (5, "session closed", "interrupted"),
            (6, "interrupted_by_restart", "restart"),
        ];
        for (id, answer, outcome) in ended {
            conn.execute(
                "INSERT INTO agent_turn (id, thread_id, prompt, answer, started_at, ended_at)
                 VALUES (?1, 1, 'p', ?2, 'a', 'b')",
                rusqlite::params![id, answer],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO event_log (id, type, v, at, source, turn_id, subject, payload)
                 VALUES (?1, 'agent.turn.ended', 3, 'b', 'system:test', ?2, '[]', ?3)",
                rusqlite::params![
                    format!("e{id}"),
                    id,
                    serde_json::json!({"turn": format!("trn{id}"), "thread": "thr1", "outcome": outcome})
                        .to_string()
                ],
            )
            .unwrap();
        }
        // An end no event recorded: told by its text, else unknown.
        conn.execute_batch(
            "INSERT INTO agent_turn (id, thread_id, prompt, started_at) VALUES (7, 1, 'p', 'a');
             INSERT INTO agent_turn (id, thread_id, prompt, answer, started_at, ended_at)
               VALUES (8, 1, 'p', 'session ended', 'a', 'b');
             INSERT INTO agent_turn (id, thread_id, prompt, answer, started_at, ended_at)
               VALUES (9, 1, 'p', 'all done', 'a', 'b');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let rows: Vec<(i64, Option<String>, Option<String>)> = conn
            .prepare("SELECT id, outcome, answer FROM agent_turn ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let outcome = |o: &str| Some(o.to_string());
        assert_eq!(
            rows,
            vec![
                (1, outcome("completed"), Some("done".into())),
                (2, outcome("interrupted"), None),
                (3, outcome("session_ended"), None),
                (4, outcome("session_restarted"), None),
                (5, outcome("session_closed"), None),
                (6, outcome("restart"), None),
                (7, None, None),
                (8, outcome("session_ended"), None),
                (9, outcome("unknown"), Some("all done".into())),
            ]
        );
        let events: Vec<(i64, String)> = conn
            .prepare(
                "SELECT v, json_extract(payload, '$.outcome') FROM event_log
                  WHERE type = 'agent.turn.ended' ORDER BY turn_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // V9 later takes every logged end to @5.
        assert_eq!(events[2], (5, "session_ended".to_string()));
        assert!(events.iter().all(|(v, _)| *v == 5));
    }

    /// V9 lets a turn end `errored` with the harness's words in `error`,
    /// keeps the outcomes already stored, and takes logged ends to @5.
    #[test]
    fn v90_adds_the_errored_outcome_and_keeps_stored_ones() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(6))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        conn.execute(
            "INSERT INTO agent_turn (id, thread_id, prompt, started_at, outcome)
             VALUES (1, 1, 'p', 'a', 'interrupted')",
            [],
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO agent_turn (id, thread_id, prompt, started_at, outcome, error)
             VALUES (2, 1, 'p', 'a', 'errored', 'APIError: overloaded')",
            [],
        )
        .unwrap();
        let rows: Vec<(i64, String, Option<String>)> = conn
            .prepare("SELECT id, outcome, error FROM agent_turn ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, "interrupted".to_string(), None),
                (
                    2,
                    "errored".to_string(),
                    Some("APIError: overloaded".to_string())
                ),
            ]
        );
    }

    /// V25 removes efforts and their data: the effort tables and every
    /// `effort_id` column go, and so do the turn's snapshot columns; a token
    /// row and a capture an effort was stamped on stay (the token row's
    /// effort was ON DELETE CASCADE), an effort's event goes, an effort's
    /// take stays as a manual one, and the database is consistent.
    #[test]
    fn v25_removes_efforts_and_keeps_what_they_were_stamped_on() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(24))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'p', 'main', 'refs/heads/main', 'local', '/r', 'a', 'a');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at) VALUES (1, 1, 't', 'a', 'a');
             INSERT INTO snapshot (id, stream_id, created_at) VALUES (1, 1, 'a'), (2, 1, 'b');
             INSERT INTO agent_turn (id, thread_id, prompt, started_at, ended_at, start_snapshot_id, snapshot_id, effort)
               VALUES (1, 1, 'p', '2026-01-01T00:00:00Z', '2026-01-01T00:01:00Z', 1, 2, 'high');
             INSERT INTO effort (id, thread_id, started_at) VALUES (1, 1, '2026-01-01T00:00:00Z');
             INSERT INTO effort_file (effort_id, path, change_kind, local_snapshot_id)
               VALUES (1, 'a.rs', 'updated', 1);
             INSERT INTO agent_token_usage (id, stream_id, thread_id, effort_id, session_id, agent_kind,
                 provenance, recorded_at, turn_id)
               VALUES (1, 1, 1, 1, 's', 'claude', 'observed', 'a', 1);
             INSERT INTO metric_capture (id, stream_id, thread_id, effort_id, producer, provenance, source, captured_at, turn_id)
               VALUES (1, 1, 1, 1, 'tests', 'observed', 'hook', 'a', 1),
                      (2, 1, 1, 1, 'effort-lifecycle', 'observed', 'builtin', 'a', NULL);
             INSERT INTO fact (capture_id, measure_id, value)
               SELECT 2, id, 1.0 FROM measure WHERE key = 'oxplow.cycle_time';
             INSERT INTO snapshot_op (stream_id, snapshot_id, trigger, effort_id, at, elapsed_ms, file_count)
               VALUES (1, 1, 'effort_start', 1, 'a', 1, 0);
             INSERT INTO event_log (id, type, v, at, source, effort_id, subject, payload)
               VALUES ('e1', 'effort.opened', 3, 'a', 's', 1, '[]', '{}'),
                      ('e2', 'snapshot.taken', 3, 'a', 's', 1,
                       '[\"oxplow:oxplow/effort?id=eff1\",\"oxplow:oxplow/snapshot?id=1\"]',
                       '{\"trigger\":\"effort_start\"}');
             INSERT INTO page_visit (page_kind, page_id, visited_at)
               VALUES ('oxplow/effort', 'oxplow:oxplow/effort?id=eff1', 'a'),
                      ('oxplow/task', 'oxplow:oxplow/task?id=tsk1&provider=oxtask', 'a');
             INSERT INTO once_mark (thread_id, effort_id, mark, fired_at) VALUES (1, 1, 'x/a', 'a');
             INSERT INTO \"change\" (id, stream_id, kind, target, status) VALUES (1, 1, 'effort', '1', 'done');
             INSERT INTO change_file (change_id, path, status, additions, deletions, is_test)
               VALUES (1, 'a.rs', 'modified', 1, 0, 0);",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let columns = |table: &str| -> Vec<String> {
            conn.prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            count("SELECT count(*) FROM agent_token_usage WHERE turn_id = 1"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM metric_capture"),
            1,
            "the effort producer's goes"
        );
        assert_eq!(count("SELECT count(*) FROM fact"), 0);
        assert_eq!(
            count("SELECT count(*) FROM measure WHERE key = 'oxplow.cycle_time'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM snapshot_op WHERE trigger = 'manual'"),
            1
        );
        assert_eq!(count("SELECT count(*) FROM event_log"), 1);
        assert_eq!(
            count("SELECT count(*) FROM event_log WHERE json_extract(payload, '$.trigger') = 'manual'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM once_mark"),
            0,
            "an effort's mark goes"
        );
        assert_eq!(count("SELECT count(*) FROM \"change\""), 0);
        assert_eq!(count("SELECT count(*) FROM change_file"), 0);
        assert_eq!(
            count(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'effort%'"
            ),
            0
        );
        for table in [
            "agent_nudge",
            "agent_token_usage",
            "agent_tool_call",
            "metric_capture",
            "once_mark",
            "snapshot_op",
            "event_log",
            "contribution_run",
        ] {
            let columns = columns(table);
            assert!(!columns.is_empty(), "missing table {table}");
            assert!(
                !columns.iter().any(|column| column == "effort_id"),
                "{table}"
            );
        }
        let turn = columns("agent_turn");
        assert!(!turn.contains(&"snapshot_id".to_string()));
        assert!(!turn.contains(&"start_snapshot_id".to_string()));
        assert!(
            turn.contains(&"effort".to_string()),
            "the reasoning effort stays"
        );
        assert_eq!(
            count("SELECT count(*) FROM agent_turn WHERE effort = 'high'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM sqlite_master WHERE name = 'snapshot_op_turn_file'"),
            1
        );
        assert_eq!(
            count("SELECT seq FROM sqlite_sequence WHERE name = 'metric_capture'"),
            2,
            "the deleted newest capture's id isn't used again"
        );
        assert_eq!(
            count("SELECT count(*) FROM page_visit"),
            1,
            "Go To loses the effort"
        );
        assert_eq!(
            conn.query_row("SELECT subject FROM event_log", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "[\"oxplow:oxplow/snapshot?id=1\"]"
        );
        assert_eq!(count("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    }

    /// V23 carries what efforts knew into `request_task`: a request whose
    /// turn overlapped an effort's window, on its thread, links to the
    /// effort's task; a turn outside the window, or an effort with no task,
    /// links nothing.
    #[test]
    fn v23_backfills_request_tasks_from_efforts() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(22))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO request (id, thread_id) VALUES (1, 1), (2, 1), (3, 1), (4, 2), (5, 1);
             INSERT INTO agent_turn (id, thread_id, prompt, started_at, ended_at, request_id) VALUES
               (1, 1, 'p', '2026-01-01T00:10:00Z', '2026-01-01T00:11:00Z', 1),
               (2, 1, 'p', '2026-01-01T00:50:00Z', '2026-01-01T00:51:00Z', 2),
               (3, 1, 'p', '2026-01-01T02:00:00Z', '2026-01-01T02:01:00Z', 3),
               (4, 2, 'p', '2026-01-01T00:20:00Z', '2026-01-01T00:21:00Z', 4),
               -- Already running when the effort opened (efforts open mid-turn).
               (5, 1, 'p', '2025-12-31T23:59:00Z', '2026-01-01T00:05:00Z', 5);
             INSERT INTO effort (id, thread_id, started_at, ended_at, task) VALUES
               (1, 1, '2026-01-01T00:00:00Z', '2026-01-01T01:00:00Z', 'oxplow:oxplow/task?id=tsk1&provider=oxtask'),
               (2, 2, '2026-01-01T00:00:00Z', '2026-01-01T01:00:00Z', NULL);",
        )
        .unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(23))
            .run(&mut conn)
            .unwrap();
        let rows: Vec<(i64, String, String)> = conn
            .prepare("SELECT request_id, task_uri, basis FROM request_task ORDER BY request_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let task = "oxplow:oxplow/task?id=tsk1&provider=oxtask".to_string();
        assert_eq!(
            rows,
            vec![
                (1, task.clone(), "assigned".to_string()),
                (2, task.clone(), "assigned".to_string()),
                (5, task, "assigned".to_string())
            ]
        );
    }

    /// V6 gives each recorded call (a finished one) its request — its finish
    /// event's cause — the time it was requested and how long it ran, and
    /// moves the tool events to @4.
    #[test]
    fn v6_gives_recorded_calls_their_request_and_duration() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(5))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO event_log (id, type, v, at, source, subject, payload)
               VALUES ('req', 'agent.tool.requested', 3, '2026-01-01T00:00:00.000Z', 's', '[]', '{}');
             INSERT INTO event_log (id, type, v, at, source, subject, payload, cause)
               VALUES ('fin', 'agent.tool.finished', 3, '2026-01-01T00:00:02.500Z', 's', '[]', '{}', 'req');
             INSERT INTO agent_tool_call (thread_id, tool, at, event_id, kind)
               VALUES (1, 'Bash', '2026-01-01T00:00:02.500Z', 'fin', 'shell');
             INSERT INTO agent_tool_call (thread_id, tool, at, kind)
               VALUES (1, 'Read', '2026-01-01T00:00:03Z', 'read');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        type Row = (String, Option<String>, Option<String>, Option<i64>);
        let rows: Vec<Row> = conn
            .prepare(
                "SELECT state, request_event_id, started_at, duration_ms FROM agent_tool_call ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "finished".into(),
                    Some("req".into()),
                    Some("2026-01-01T00:00:00.000Z".into()),
                    Some(2500)
                ),
                ("finished".into(), None, None, None),
            ]
        );
        let versions: Vec<i64> = conn
            .prepare("SELECT v FROM event_log ORDER BY seq")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(versions, vec![4, 4]);
    }

    /// V50 drops `command_audit.via` and keeps the rows.
    #[test]
    fn v50_drops_the_command_audit_via_column_and_keeps_the_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(49))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO command_audit (at, command, actor_kind, input_json, outcome, via)
               VALUES ('2026-11-19T00:00:00Z', 'oxplow.ai.set_role', 'human', '{}', 'ok', 'assistant:ast1');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let has_via: bool = conn
            .query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('command_run') WHERE name = 'via'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!has_via);
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM command_run", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    /// V43 drops the zone columns from a change's files and imports and
    /// keeps the rows.
    #[test]
    fn v43_drops_the_zone_columns_and_keeps_the_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(42))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO change_file (change_id, path, status, additions, deletions, zone, is_test)
               VALUES (1, 'src/a.rs', 'modified', 3, 1, 'core', 0);
             INSERT INTO change_import (change_id, path, module, direction, start_line, from_zone, to_zone, cross_zone)
               VALUES (1, 'src/a.rs', 'std::fs', 'added', 1, 'core', 'external', 0);",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let columns = |table: &str| -> Vec<String> {
            conn.prepare(&format!(
                "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
            ))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        assert_eq!(
            columns("change_file"),
            [
                "change_id",
                "path",
                "status",
                "additions",
                "deletions",
                "is_test",
                "staged",
                "untracked"
            ]
        );
        assert_eq!(
            columns("change_import"),
            ["change_id", "path", "module", "direction", "start_line"]
        );
        let kept: (i64, i64) = conn
            .query_row(
                "SELECT (SELECT count(*) FROM change_file), (SELECT count(*) FROM change_import)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kept, (1, 1));
    }

    /// V45 drops the comment tables, the refs to and from a comment, the
    /// comment events and the `oxplow.comment.*` audit rows; a task
    /// comment's mentions (a model's child markdown) stay.
    #[test]
    fn v45_drops_comments_and_what_named_them() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(44))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO comment (id, stream_id, target_resource, target_uri, quote, selectors_json, author, created_at, updated_at, last_activity_at)
               VALUES (5, 1, 'oxplow/file', 'oxplow:oxplow/file?path=a.rs', 'q', '{}', 'user', 'a', 'a', 'a');
             INSERT INTO comment_message (comment_id, author, body, created_at) VALUES (5, 'user', 'hi', 'a');
             INSERT INTO page_ref (source_uri, target_uri, source_resource, target_resource, ref_type)
               VALUES ('oxplow:oxplow/comment?id=cmt5', 'oxplow:oxplow/file?path=a.rs', 'oxplow/comment', 'oxplow/file', 'comment_file_ref'),
                      ('oxplow:oxplow/task?id=tsk1&provider=oxtask', 'oxplow:oxplow/file?path=a.rs', 'oxplow/task', 'oxplow/file', 'comment_file_ref');
             INSERT INTO event_log (id, type, v, at, source, subject, payload)
               VALUES ('e1', 'comment.written', 1, 'a', 's', '[]', '{}'),
                      ('e2', 'comment.deleted', 1, 'a', 's', '[]', '{}'),
                      ('e3', 'config.changed', 2, 'a', 's', '[]', '{}');
             INSERT INTO command_audit (id, at, command, actor_kind, input_json, outcome)
               VALUES (1, 'a', 'oxplow.comment.add', 'human', '{}', 'ok'),
                      (2, 'a', 'oxplow.context.add', 'human', '{}', 'ok');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ('comment', 'comment_message')"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM page_ref WHERE source_resource = 'oxplow/comment'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM page_ref WHERE source_resource = 'oxplow/task'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM event_log WHERE type LIKE 'comment.%'"),
            0
        );
        assert_eq!(count("SELECT count(*) FROM event_log"), 1);
        assert_eq!(count("SELECT count(*) FROM command_run"), 1);
    }

    /// V60 lets a language be a contribution that is turned off, and keeps
    /// the health rows it had.
    #[test]
    fn v60_lets_a_language_have_a_health_row_and_keeps_the_rest() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(59))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO contribution_health (namespace, contribution, kind, state, updated_at)
               VALUES ('acme', 'sync', 'collector', 'disabled', 'now');",
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO contribution_health (namespace, contribution, kind, state, updated_at)
                 VALUES ('oxplow', 'rust', 'language', 'disabled', 'now')",
                [],
            )
            .is_err());
        embedded::migrations::runner().run(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO contribution_health (namespace, contribution, kind, state, updated_at)
             VALUES ('oxplow', 'rust', 'language', 'disabled', 'now')",
            [],
        )
        .unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM contribution_health", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2, "the earlier row is kept");
    }

    #[test]
    fn migrates_contribution_run_actor_and_resolvable_parent() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(62))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO extension_run
              (run_id, parent_run_id, extension, contribution, kind, actor_kind, actor,
               agent_session_id, mode, started_at, finished_at, outcome,
               wall_ms, cpu_ms, peak_bytes, ai_calls, scopes_json, decisions_json)
             VALUES ('root', 'absent', 'acme', 'acme.sync', 'collector', 'agent', 'agent:thr3',
                     7, 'external', 'start', 'end', 'ok', 3, 2, 1, 0, '{}', '[]'),
                    ('child', 'root', 'acme', 'acme.check', 'command', 'system', 'system',
                     NULL, 'pure', 'start', 'end', 'denied', 3, 2, 1, 0, '{}', '[]');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        assert!(conn
            .query_row(
                "SELECT actor_kind = 'agent' AND actor_id = 'thr3' AND session_id = 7
                    AND parent_run_id IS NULL AND cpu_ms = 2
             FROM contribution_run WHERE run_id = 'root'",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap());
        assert!(conn
            .query_row(
                "SELECT actor_kind = 'system' AND actor_id IS NULL AND parent_run_id = 'root'
                    AND outcome = 'denied'
             FROM contribution_run WHERE run_id = 'child'",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap());
    }

    #[test]
    fn command_run_migration_pairs_every_audit_and_command_run() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(63))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO contribution_run
                 (run_id, extension, contribution, kind, actor_kind, started_at,
                  finished_at, outcome, cpu_ms, mode)
             VALUES
                 ('existing', 'example', 'oxplow:oxplow/command?command=example.item.write',
                  'command', 'agent', '2026-01-01T00:00:00Z', '2026-01-01T00:00:01Z', 'failed', 10, 'external'),
                 ('effect', 'example', 'oxplow:oxplow/effect?effect=example/react',
                  'effect', 'effect', '2026-01-01T00:00:00Z', '2026-01-01T00:00:01Z', 'ok', 20, 'external'),
                 ('read', 'example', 'oxplow:oxplow/command?command=example.item.read',
                  'command', 'human', '2026-01-01T00:00:00Z', '2026-01-01T00:00:01Z', 'ok', 2, 'pure');
             INSERT INTO command_audit
                 (id, at, command, actor_kind, actor_id, input_json, outcome, run_id, undone_by, event_id)
             VALUES
                 (1, '2026-01-01T00:00:01Z', 'example.item.write', 'agent', 'thr1', '{}', 'invalid', 'existing', NULL, NULL),
                 (2, '2026-01-01T00:00:01Z', 'example.item.write', 'effect', 'example/react', '{}', 'ok', 'effect', 3, 'event'),
                 (3, '2026-01-01T00:00:01Z', 'example.item.undo', 'human', NULL, '{}', 'ok', 'missing', NULL, NULL);
             UPDATE sqlite_sequence SET seq = 50 WHERE name = 'command_audit';",
        ).unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT count(*) FROM command_run"), 4);
        assert_eq!(
            count(
                "SELECT count(*) FROM command_run a JOIN contribution_run r USING (run_id)
                           WHERE a.id = 1 AND r.run_id = 'existing' AND r.outcome = 'invalid'
                             AND r.actor_id = 'thr1' AND r.cpu_ms = 10"
            ),
            1
        );
        assert_eq!(count("SELECT count(*) FROM command_run a JOIN contribution_run r USING (run_id)
                           WHERE a.id = 2 AND r.parent_run_id = 'effect' AND r.kind = 'command'
                             AND r.outcome = 'ok' AND r.cpu_ms IS NULL AND a.event_id = 'event' AND a.undone_by = 3"), 1);
        assert_eq!(
            count(
                "SELECT count(*) FROM command_run a JOIN contribution_run r USING (run_id)
                           WHERE a.id = 3 AND r.parent_run_id IS NULL AND r.cpu_ms IS NULL"
            ),
            1
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM command_run
                           WHERE id > 50 AND run_id = 'read' AND input_json IS NULL"
            ),
            1
        );
    }

    #[test]
    fn command_run_names_migration_keeps_event_links_and_expiry() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(67))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO event_log (seq, id, type, v, at, source, subject, payload, cause, payload_expired_at)
             VALUES
                 (8, 'ran', 'command.executed', 5, 'at', 'human', '[]', json_object('audit_id', 41), NULL, NULL),
                 (9, 'approved', 'command.approved', 2, 'at', 'human', '[]',
                     json_object('audit_id', 41, 'proposal', 3), 'ran', NULL),
                 (10, 'failed', 'ui.op_failed', 2, 'at', 'human', '[]',
                     json_object('audit_id', 42, 'proposal', 4), NULL, NULL),
                 (11, 'expired', 'ui.op_failed', 1, 'at', 'human', '[]', '{}', NULL, 'expired');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let mut query = conn
            .prepare(
                "SELECT seq, id, v, payload, cause, payload_expired_at
                 FROM event_log ORDER BY seq",
            )
            .unwrap();
        let mut events = query.query([]).unwrap();
        for (seq, id, version, payload, cause, expired) in [
            (
                8,
                "ran",
                6,
                serde_json::json!({"command_run_id": 41}),
                None,
                None,
            ),
            (
                9,
                "approved",
                3,
                serde_json::json!({"command_run_id": 41, "proposal": 3}),
                Some("ran"),
                None,
            ),
            (
                10,
                "failed",
                3,
                serde_json::json!({"command_run_id": 42, "proposal": 4}),
                None,
                None,
            ),
            (
                11,
                "expired",
                3,
                serde_json::json!({}),
                None,
                Some("expired"),
            ),
        ] {
            let row = events.next().unwrap().unwrap();
            assert_eq!(row.get::<_, i64>(0).unwrap(), seq);
            assert_eq!(row.get::<_, String>(1).unwrap(), id);
            assert_eq!(row.get::<_, i64>(2).unwrap(), version);
            let saved = row.get::<_, String>(3).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&saved).unwrap(),
                payload
            );
            assert_eq!(row.get::<_, Option<String>>(4).unwrap().as_deref(), cause);
            assert_eq!(row.get::<_, Option<String>>(5).unwrap().as_deref(), expired);
        }
        assert!(events.next().unwrap().is_none());
    }

    #[test]
    fn job_attempt_migration_keeps_the_context_fence_and_its_origin() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(66))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO contribution_run
                (run_id, extension, contribution, kind, actor_kind, mode, started_at, finished_at, outcome)
             VALUES ('01234567-89ab-7def-8123-456789abcdef', 'core', 'command', 'command',
                     'system', 'transactional', 'start', 'end', 'ok');
             INSERT INTO extension_job
                (id, contribution_id, operation, invoker, run_id, intent_key, replay_policy,
                 state, attempt, fence, lease_until_ms, created_at_ms, updated_at_ms, revision, request_json)
             VALUES ('job', 'oxplow:oxplow/job?job=acme/review', 'model', 'human',
                     '01234567-89ab-7def-8123-456789abcdef', 'key', 'never', 'running', 1, 1, 200, 0, 100, 2, '{}');
             INSERT INTO extension_job
                (id, contribution_id, package_version, operation, invoker, run_id, intent_key, replay_policy,
                 state, attempt, fence, created_at_ms, updated_at_ms, revision, request_json)
             VALUES ('queued', 'oxplow:oxplow/job?job=acme/review', '1.0', 'model', 'human',
                     '01234567-89ab-7def-8123-456789abcdef', 'queued', 'never', 'queued', 0, 0, 0, 0, 1, '{}');
             INSERT INTO contribution
                (id, extension, kind, local, origin, runs_on_json, needs_json, after_json, file, namespace)
             VALUES ('oxplow:oxplow/job?job=acme/review', 'acme-models', 'job', 'review', 'declared',
                     '{}', '[]', '[]', 'extension.yaml', 'acme');
             INSERT INTO extension_job_attempt
                (job_id, attempt, fence, started_at_ms, lease_until_ms)
             VALUES ('job', 1, 1, 100, 200);
             INSERT INTO extension_job_output
                (job_id, attempt, fence, seq, kind, at_ms, content_json)
             VALUES ('job', 1, 1, 1, 'text', 150, '{}');",
        )
        .unwrap();
        with_foreign_keys_off(&mut conn, |conn| {
            embedded::migrations::runner().run(conn).unwrap();
            Ok(true)
        })
        .unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(
            count(
                "SELECT count(*) FROM job_run_attempt a JOIN contribution_run r USING (run_id)
              JOIN job_run j ON j.id = a.job_id
              WHERE r.parent_run_id = j.queued_by_run_id AND r.kind = 'job' AND r.outcome IS NULL
                AND a.fence = 1 AND a.lease_until_ms = 200",
            ),
            1
        );
        assert_eq!(count("SELECT count(*) FROM job_run_output"), 1);
        let refused = conn
            .execute_batch(
                "INSERT INTO job_run_context (job_id, originating_run_id, context_json)
                 VALUES ('job', 'fedcba98-7654-7321-8123-456789abcdef',
                         '{\"schema_version\":1,\"originating_run_id\":\"fedcba98-7654-7321-8123-456789abcdef\"}');",
            )
            .unwrap_err();
        assert!(
            refused.to_string().contains("job run context origin"),
            "{refused}"
        );
        crate::sql_functions::register(&conn).unwrap();
        crate::datasets::compile_core(&mut conn).unwrap();
        let queued: (String, String, Option<String>) = conn
            .query_row(
                "SELECT extension, version, run_id FROM v_job_run WHERE id = 'queued'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(queued, ("acme-models".into(), "1.0".into(), None));
    }

    /// V88 keeps a component's memory (copied to `component_memory`) and drops
    /// the other preferences: each device starts from the defaults.
    #[test]
    fn v88_keeps_component_memory_and_drops_the_other_preferences() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(87))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO ui_preference (scope, key, value_json, updated_at)
             VALUES ('component:acme/board', 'k', '1', 't'), ('app', 'railWidth', '320', 't');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let memory: Vec<(String, String, String)> = conn
            .prepare("SELECT scope, key, value_json FROM component_memory")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            memory,
            vec![("component:acme/board".into(), "k".into(), "1".into())]
        );
        let kept: i64 = conn
            .query_row("SELECT count(*) FROM ui_preference", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 0);
        conn.execute(
            "INSERT INTO ui_preference (device_id, scope, key, value_json, updated_at)
             VALUES ('d', 'app', 'k', '1', 't')",
            [],
        )
        .unwrap();
    }

    /// V89 drops the shared panel layout rows and keys the new table by
    /// device: the same panel in the same place may be placed by two devices.
    #[test]
    fn v89_drops_the_shared_layout_and_keys_it_by_device() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(88))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO panel_layout (panel, visibility_scope, position) VALUES ('go', 'project', 0);",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM panel_layout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "every device starts from the defaults");
        let insert = |device: &str| {
            conn.execute(
                "INSERT INTO panel_layout (device_id, panel, visibility_scope, position)
                 VALUES (?1, 'go', 'project', 0)",
                [device],
            )
        };
        insert("a").unwrap();
        insert("b").unwrap();
        insert("a").unwrap_err();
    }

    /// V92 makes a queued tab unique for its device and thread and keeps the
    /// oldest row of a repeat.
    #[test]
    fn v92_keeps_the_oldest_of_a_repeated_queued_tab() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(91))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 's', 'main', 'refs/heads/main', 'main', '/r', 't', 't');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at) VALUES (1, 1, 't', 't', 't');
             INSERT INTO tab_queued (device_id, thread_id, uri, queued_at) VALUES
               ('d', 1, 'u', 'first'), ('d', 1, 'u', 'second'), ('d', 1, 'v', 'third');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let rows: Vec<(String, String)> = conn
            .prepare("SELECT uri, queued_at FROM tab_queued ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![("u".into(), "first".into()), ("v".into(), "third".into())]
        );
        conn.execute(
            "INSERT INTO tab_queued (device_id, thread_id, uri, queued_at) VALUES ('d', 1, 'u', 'x')",
            [],
        )
        .unwrap_err();
    }

    /// V54 adds the change_hunk table, which goes with its change.
    #[test]
    fn v54_adds_change_hunk_that_cascades() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(53))
            .run(&mut conn)
            .unwrap();
        let has = |conn: &Connection| -> bool {
            conn.query_row(
                "SELECT count(*) > 0 FROM sqlite_master WHERE name = 'change_hunk'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(!has(&conn));
        embedded::migrations::runner().run(&mut conn).unwrap();
        assert!(has(&conn));
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO change (id, stream_id, kind, target, status) VALUES (1, 1, 'working', '', 'pending');
             INSERT INTO change_hunk (change_id, path, head_start, head_end) VALUES (1, 'a.rs', 1, 2);
             DELETE FROM change WHERE id = 1;",
        )
        .unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM change_hunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    /// V53 drops a session's kind and keeps the sessions.
    #[test]
    fn v53_drops_the_session_kind_and_keeps_the_sessions() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(52))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO agent_session (id, thread_id, kind, harness, title, opened_at, updated_at)
               VALUES (3, 1, 'terminal', 'claude', '', 'a', 'a');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let has_kind: bool = conn
            .query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('agent_session') WHERE name = 'kind'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!has_kind);
        let harness: String = conn
            .query_row("SELECT harness FROM agent_session WHERE id = 3", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(harness, "claude");
    }

    /// V52 drops the recorded plans' events and keeps the rest.
    #[test]
    fn v52_drops_the_plan_events() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(51))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO event_log (id, type, v, at, source, subject, payload)
               VALUES ('e1', 'agent.plan.proposed', 2, 'a', 's', '[]', '{}'),
                      ('e2', 'config.changed', 2, 'a', 's', '[]', '{}');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let types: Vec<String> = conn
            .prepare("SELECT type FROM event_log")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(types, ["config.changed"]);
    }

    /// V51 drops the handoff table and what named a handoff: its refs, its
    /// search entries, its events and the `oxplow.handoff.*` audit rows.
    #[test]
    fn v51_drops_handoffs_and_what_named_them() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(50))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO handoff (id, from_thread_id, from_actor, to_thread_id, body, sent_at)
               VALUES (1, 1, 'agent', 2, 'do it', 'a');
             INSERT INTO page_ref (source_uri, target_uri, source_resource, target_resource, ref_type)
               VALUES ('oxplow:oxplow/turn?id=trn1', 'oxplow:oxplow/handoff?id=hnd1', 'oxplow/turn', 'oxplow/handoff', 'prompt_mention'),
                      ('oxplow:oxplow/turn?id=trn1', 'oxplow:oxplow/file?path=a.rs', 'oxplow/turn', 'oxplow/file', 'prompt_mention');
             INSERT INTO search_entry (rowid, kind, uri, stream_id) VALUES
               (1, 'oxplow/handoff', 'oxplow:oxplow/handoff?id=hnd1', '1'),
               (2, 'oxplow/thread', 'oxplow:oxplow/thread?id=thr1', '1');
             INSERT INTO search_fts (rowid, title, body) VALUES (1, 'h', 'do it'), (2, 't', 'thread');
             INSERT INTO event_log (id, type, v, at, source, subject, payload)
               VALUES ('e1', 'handoff.sent', 3, 'a', 's', '[]', '{}'),
                      ('e2', 'handoff.settled', 2, 'a', 's', '[]', '{}'),
                      ('e3', 'config.changed', 2, 'a', 's', '[]', '{}');
             INSERT INTO command_audit (id, at, command, actor_kind, input_json, outcome)
               VALUES (1, 'a', 'oxplow.handoff.send', 'agent', '{}', 'ok'),
                      (2, 'a', 'oxplow.context.add', 'human', '{}', 'ok');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'handoff'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM page_ref WHERE target_resource = 'oxplow/handoff'"),
            0
        );
        assert_eq!(count("SELECT count(*) FROM page_ref"), 1);
        assert_eq!(count("SELECT count(*) FROM search_entry"), 1);
        assert_eq!(count("SELECT count(*) FROM search_fts"), 1);
        assert_eq!(
            count("SELECT count(*) FROM event_log WHERE type LIKE 'handoff.%'"),
            0
        );
        assert_eq!(count("SELECT count(*) FROM event_log"), 1);
        assert_eq!(count("SELECT count(*) FROM command_run"), 1);
    }

    /// V47 moves the waiting context items into `context_item`, each with
    /// its thread's stream; the delivered ones go with the old table.
    #[test]
    fn v47_keeps_the_waiting_context_items_with_their_stream() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(46))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (4, 'primary', 'p', 'main', 'refs/heads/main', 'local', '/tmp/x', 'a', 'a');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at) VALUES (2, 4, 'T', 'a', 'a');
             INSERT INTO thread_context_item (id, thread_id, kind, source_uri, text, around, note, added_at, delivered_at)
               VALUES (7, 2, 'text', 'oxplow:oxplow/file?path=a.rs', 'fn a', 'x\nfn a\ny', 'look', 'a', NULL),
                      (8, 2, 'page', 'oxplow:oxplow/commit?sha=abc', NULL, NULL, NULL, 'a', 'b');",
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let row: (i64, i64, Option<i64>, i64, String, String, String) = conn
            .query_row(
                "SELECT id, thread_id, basket_id, stream_id, text, around, note FROM context_item",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                7,
                2,
                None,
                4,
                "fn a".into(),
                "x\nfn a\ny".into(),
                "look".into()
            )
        );
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM context_item"), 1);
        assert_eq!(
            count("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'thread_context_item'"),
            0
        );
    }

    #[test]
    fn v40_and_v42_preserve_settings_events_at_the_new_level_versions() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(39))
            .run(&mut conn)
            .unwrap();
        for (id, ty, v, payload, expired) in [
            (
                "personal",
                "config.changed",
                2,
                r#"{"key":"k","before":1,"after":2,"layer":"personal"}"#,
                None,
            ),
            (
                "project",
                "config.changed",
                2,
                r#"{"key":"k","before":1,"after":2,"layer":"project"}"#,
                None,
            ),
            (
                "global",
                "config.changed",
                2,
                r#"{"key":"k","before":1,"after":2,"layer":"global"}"#,
                None,
            ),
            ("expired", "config.changed", 2, "{}", Some("a")),
            (
                "capability",
                "capability.switched",
                1,
                r#"{"capability":"snapshots","from":"a","to":"b","chosen_by":"project"}"#,
                None,
            ),
            (
                "capability-personal",
                "capability.switched",
                1,
                r#"{"capability":"snapshots","from":"a","to":"b","chosen_by":"personal"}"#,
                None,
            ),
        ] {
            conn.execute(
                "INSERT INTO event_log (id, type, v, at, source, subject, payload, payload_expired_at)
                 VALUES (?1, ?2, ?3, 'a', 's', '[]', ?4, ?5)",
                rusqlite::params![id, ty, v, payload, expired],
            ).unwrap();
        }
        embedded::migrations::runner().run(&mut conn).unwrap();
        let registry = oxplow_domain::events::schema::EventSchemaRegistry::core();
        let mut statement = conn
            .prepare("SELECT id, type, v, payload, payload_expired_at FROM event_log ORDER BY seq")
            .unwrap();
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .unwrap();
        for row in rows {
            let (id, ty, version, raw, expired) = row.unwrap();
            assert_eq!(version, 3);
            let payload: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if expired.is_some() {
                assert_eq!(payload, serde_json::json!({}));
            } else {
                registry.validate(&ty, version, &payload).unwrap();
                if id == "personal" {
                    assert_eq!(payload["layer"], "local");
                    assert_eq!(payload["before"], 1);
                    assert_eq!(payload["after"], 2);
                }
                if id == "capability-personal" {
                    assert_eq!(payload["chosen_by"], "local");
                }
            }
        }
    }

    /// V38 drops the events of the task types core no longer defines
    /// (`task.*` and `task.recorded`), with what waited on them, and keeps
    /// every other event.
    #[test]
    fn v38_drops_the_dead_task_events_and_what_was_keyed_to_them() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(37))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        for (id, ty) in [
            ("a", "task.created"),
            ("b", "task.state_changed"),
            ("c", "task.recorded"),
            ("d", "task.assigned"),
            ("k", "thread.closed"),
            ("m", "oxplow.task_record.changed"),
        ] {
            conn.execute(
                "INSERT INTO event_log (id, type, v, at, source, subject, payload)
                 VALUES (?1, ?2, 1, 'a', 's', '[]', '{}')",
                [id, ty],
            )
            .unwrap();
        }
        let seq = |id: &str| -> i64 {
            conn.query_row("SELECT seq FROM event_log WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };
        for id in ["a", "k"] {
            let n = seq(id);
            conn.execute(
                "INSERT INTO event_dead_letter (consumer, event_seq, error, first_failed_at, last_failed_at)
                 VALUES ('x', ?1, 'boom', 'a', 'a')",
                [n],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO effect_run (effect, event_id, event_seq, state, started_at)
                 VALUES ('x/e', ?1, ?2, 'ok', 'a')",
                rusqlite::params![id, n],
            )
            .unwrap();
        }
        let kept = seq("k");
        embedded::migrations::runner().run(&mut conn).unwrap();
        let left = |sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            left("SELECT id FROM event_log ORDER BY seq"),
            vec!["k", "m"]
        );
        assert_eq!(
            left("SELECT CAST(event_seq AS TEXT) FROM event_dead_letter"),
            vec![kept.to_string()]
        );
        assert_eq!(left("SELECT event_id FROM effect_run"), vec!["k"]);
    }

    /// V8 makes every logged prompt and peer message one delivery event at
    /// @3: an old prompt's source is unknown, a peer's message keeps its
    /// sender.
    #[test]
    fn v8_folds_peer_messages_into_prompt_deliveries() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner()
            .set_target(refinery::Target::Version(7))
            .run(&mut conn)
            .unwrap();
        conn.execute_batch(
            r#"INSERT INTO event_log (id, type, v, at, source, subject, payload)
                 VALUES ('p', 'agent.prompt.submitted', 2, 'a', 's', '[]',
                         '{"thread":"thr1","turn":"trn1","reprompt":false}');
               INSERT INTO event_log (id, type, v, at, source, subject, payload)
                 VALUES ('m', 'agent.peer_message.received', 2, 'b', 's', '[]',
                         '{"thread":"thr1","turn":"trn2","from":"oxplow-main"}');"#,
        )
        .unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        let rows: Vec<(String, i64, String)> = conn
            .prepare("SELECT type, v, payload FROM event_log ORDER BY seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let payload = |i: usize| serde_json::from_str::<serde_json::Value>(&rows[i].2).unwrap();
        assert!(rows
            .iter()
            .all(|(t, v, _)| t == "agent.prompt.submitted" && *v == 3));
        assert_eq!(payload(0)["source"], "unknown");
        assert_eq!(
            payload(1),
            serde_json::json!({"thread": "thr1", "turn": "trn2", "reprompt": false,
                               "source": "peer", "sender": "oxplow-main"})
        );
    }

    /// A database restored from the migrated template is exactly what
    /// migrating from scratch makes: same tables, views, indexes and
    /// triggers, same migration history.
    #[test]
    fn an_in_memory_database_matches_a_fresh_migration() {
        let schema = |c: &Connection| -> Vec<(String, String, Option<String>)> {
            let mut stmt = c
                .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let history = |c: &Connection| -> i64 {
            c.query_row("SELECT count(*) FROM refinery_schema_history", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        let mut fresh = Connection::open_in_memory().unwrap();
        migrate_and_compile(&mut fresh).unwrap();
        for _ in 0..2 {
            let db = Database::in_memory();
            let conn = db.conn().unwrap();
            assert_eq!(schema(&conn), schema(&fresh));
            assert_eq!(history(&conn), history(&fresh));
        }
        assert!(
            template_path().is_some_and(|p| p.exists()),
            "the template is kept"
        );
    }

    #[test]
    fn connection_init_never_contends_with_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        // A brand-new file is still journal_mode=delete — the state the
        // pool comes up against on first boot.
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("BEGIN IMMEDIATE; CREATE TABLE probe(x);")
            .unwrap();

        let mut late = Connection::open(&path).unwrap();
        init_connection(&mut late).expect("per-connection init must not need an exclusive lock");
    }

    /// `journal_mode` moved out of the per-connection init, so pin that
    /// opening a database still leaves it in WAL.
    #[test]
    fn open_leaves_the_database_in_wal_mode() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("test.sqlite")).unwrap();
        let mode: String = db
            .conn()
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
    }

    /// A commit never checkpoints the WAL: SQLite's automatic checkpoint
    /// runs inside the commit that crosses its limit, so the writer that
    /// commits holds every other writer for the copy (seconds on a large
    /// database). The pool's connections have it off.
    #[tokio::test]
    async fn a_commit_never_checkpoints_inside_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("test.sqlite")).unwrap();
        let auto: i64 = db
            .read(|tx| {
                tx.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))
                    .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(auto, 0);
    }

    /// What is written reaches the database file soon after, though no
    /// commit checkpoints: the database checkpoints on a thread of its own,
    /// outside the write lock — here a write far under SQLite's own limit.
    #[tokio::test]
    async fn a_write_is_checkpointed_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let db = Database::open(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap().len();
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE blob_probe (b BLOB);
                 INSERT INTO blob_probe VALUES (zeroblob(2 * 1024 * 1024));",
            )
            .map_err(map_sql_err)
        })
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::metadata(&path).unwrap().len() < before + 2 * 1024 * 1024 {
            assert!(
                std::time::Instant::now() < deadline,
                "the write never reached the database file"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Provoke real rusqlite errors through a scratch connection and
    /// check `map_sql_err`'s classification — upper layers key retry /
    /// user-message policy off these variants.
    #[test]
    fn map_sql_err_classifies_constraint_busy_and_other() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT UNIQUE)")
            .unwrap();
        conn.execute("INSERT INTO t (v) VALUES ('a')", []).unwrap();
        let dup = conn
            .execute("INSERT INTO t (v) VALUES ('a')", [])
            .unwrap_err();
        assert!(matches!(
            map_sql_err(dup),
            oxplow_domain::DomainError::Constraint(_)
        ));

        let missing_table = conn
            .execute("INSERT INTO nope (v) VALUES (1)", [])
            .unwrap_err();
        assert!(matches!(
            map_sql_err(missing_table),
            oxplow_domain::DomainError::Storage(_)
        ));

        // Busy is hard to provoke deterministically on :memory:; build
        // the ffi error directly.
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("database is locked".into()),
        );
        let mapped = map_sql_err(busy);
        assert!(matches!(mapped, oxplow_domain::DomainError::Busy(_)));
        assert!(mapped.is_retryable());
        // A full disk, which also keeps SQLite from opening a file of its
        // own, passes as a lock does.
        for code in [
            rusqlite::ffi::SQLITE_FULL,
            rusqlite::ffi::SQLITE_CANTOPEN,
            rusqlite::ffi::SQLITE_IOERR_WRITE,
        ] {
            let e = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
            let retryable = code != rusqlite::ffi::SQLITE_IOERR_WRITE;
            assert_eq!(map_sql_err(e).is_retryable(), retryable, "{code}");
        }
    }

    #[test]
    fn ts_helpers_are_fixed_width_and_accept_old_rows() {
        let half = Timestamp::from_unix_ms(1_700_000_000_500);
        let text = ts_to_string(half);
        assert_eq!(text, "2023-11-14T22:13:20.500000Z");
        assert_eq!(text.len(), Timestamp::TEXT_LEN);
        // Trimmed fractional seconds still read back.
        assert_eq!(string_to_ts("2023-11-14T22:13:20.5Z").unwrap(), half);
        assert_eq!(string_to_ts(&text).unwrap(), half);
        let err = string_to_ts("nope").unwrap_err();
        assert!(matches!(err, DomainError::Invalid(_)), "{err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_read_then_write_transactions_all_commit() {
        // Each transaction reads, pauses, then writes — the shape of the
        // hook ingest. Deferred BEGIN would let a reader's snapshot go stale
        // under another's commit (SQLITE_BUSY_SNAPSHOT, which no busy wait
        // can fix); IMMEDIATE takes the write lock up front and waits.
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("c.db")).unwrap();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE n (v INTEGER NOT NULL)")
                .map_err(map_sql_err)
        })
        .await
        .unwrap();
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move {
                    db.transaction(|tx| {
                        let count: i64 = tx
                            .query_row("SELECT COUNT(*) FROM n", [], |r| r.get(0))
                            .map_err(map_sql_err)?;
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        tx.execute("INSERT INTO n (v) VALUES (?1)", [count])
                            .map_err(map_sql_err)?;
                        Ok(())
                    })
                    .await
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let values: Vec<i64> = db
            .transaction(|tx| {
                let mut s = tx
                    .prepare("SELECT v FROM n ORDER BY v")
                    .map_err(map_sql_err)?;
                let r = s
                    .query_map([], |r| r.get(0))
                    .map_err(map_sql_err)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(map_sql_err)?;
                Ok(r)
            })
            .await
            .unwrap();
        // Serialized: every transaction saw the ones before it.
        assert_eq!(values, (0..16).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn transaction_commits_all_writes() {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE t (v TEXT)")
                .map_err(map_sql_err)?;
            tx.execute("INSERT INTO t (v) VALUES ('a')", [])
                .map_err(map_sql_err)?;
            tx.execute("INSERT INTO t (v) VALUES ('b')", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        let n: i64 = db
            .call(|conn| conn.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 2);
    }

    #[tokio::test]
    async fn transaction_rolls_back_on_closure_error() {
        let db = Database::in_memory();
        db.call(|conn| conn.execute_batch("CREATE TABLE t (v TEXT)"))
            .await
            .unwrap();
        let err = db
            .transaction(|tx| {
                tx.execute("INSERT INTO t (v) VALUES ('a')", [])
                    .map_err(map_sql_err)?;
                Err::<(), _>(oxplow_domain::DomainError::Invariant(
                    "midway failure".into(),
                ))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, oxplow_domain::DomainError::Invariant(_)));
        // The pre-error insert must not survive.
        let n: i64 = db
            .call(|conn| conn.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn transaction_retries_busy_but_not_constraint() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        let db = Database::in_memory();
        // Busy on the first two attempts, success on the third — the
        // bounded retry must absorb the transient contention.
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let out = db
            .transaction(move |_tx| {
                if seen.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(oxplow_domain::DomainError::Busy("locked".into()))
                } else {
                    Ok(42)
                }
            })
            .await
            .unwrap();
        assert_eq!(out, 42);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // Constraint is deterministic — exactly one attempt.
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let err = db
            .transaction(move |_tx| {
                seen.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>(oxplow_domain::DomainError::Constraint("dup".into()))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, oxplow_domain::DomainError::Constraint(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A transaction a caller ends with its own reason rolls back — nothing
    /// it wrote lands — and hands the reason back as it was given, never
    /// retried; a busy one is still retried.
    #[tokio::test]
    async fn a_transaction_ended_by_its_caller_rolls_back_and_says_why() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE t (n INTEGER)")
                .map_err(map_sql_err)
        })
        .await
        .unwrap();
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let out = db
            .transaction_or(move |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])
                    .map_err(|e| TxError::Storage(map_sql_err(e)))?;
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(TxError::Storage(oxplow_domain::DomainError::Busy(
                        "x".into(),
                    )));
                }
                Err::<(), _>(TxError::Aborted("changed my mind"))
            })
            .await;
        assert!(matches!(out, Err(TxError::Aborted("changed my mind"))));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the busy one was retried");
        let n: i64 = db
            .read(|tx| {
                tx.query_row("SELECT count(*) FROM t", [], |r| r.get(0))
                    .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(n, 0, "rolled back");
    }

    /// `Database::transaction` is the one write path — it begins
    /// IMMEDIATE and retries Busy. No store opens a transaction of its own
    /// on a raw connection; an extension's own file (`extension_store.rs`, never the
    /// main database), the open-time dataset compile (`datasets.rs`, run
    /// before the pool serves anyone) and this file's own are the exceptions.
    #[test]
    fn every_store_write_runs_in_the_retried_transaction() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src.clone()];
        let mut own = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let production = text.split("#[cfg(test)]").next().unwrap_or_default();
                let rel = path
                    .strip_prefix(&src)
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                if production.contains(".transaction()")
                    && !matches!(
                        rel.as_str(),
                        "database.rs" | "datasets.rs" | "extension_store.rs"
                    )
                {
                    own.push(rel);
                }
            }
        }
        own.sort();
        assert_eq!(own, Vec::<String>::new());
    }

    /// under IMMEDIATE, Busy comes at `BEGIN` — another writer
    /// holds the lock past `busy_timeout` — and that is retried like a
    /// Busy inside the transaction.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_transaction_that_cant_begin_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.sqlite");
        let db = Database::open(&path)
            .unwrap()
            .with_lock_wait(std::time::Duration::from_millis(50));
        db.transaction(|tx| {
            tx.execute("CREATE TABLE t (x INTEGER)", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .unwrap();
        // Another writer holds the lock past the wait.
        let (held, holding) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            held.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            conn.execute_batch("COMMIT").unwrap();
        });
        holding.recv().unwrap();
        db.transaction(|tx| {
            tx.execute("INSERT INTO t VALUES (1)", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
        .await
        .expect("retried once the lock was free");
        holder.join().unwrap();
    }

    /// A rehearsal keeps nothing it wrote, and absorbs a busy blip like
    /// a real transaction.
    #[tokio::test]
    async fn rehearse_rolls_back_and_retries_busy() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        let db = Database::in_memory();
        let calls = Arc::new(AtomicU32::new(0));
        let seen = calls.clone();
        let out = db
            .rehearse(move |tx| {
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(oxplow_domain::DomainError::Busy("locked".into()));
                }
                tx.execute("CREATE TABLE rehearsed (x INTEGER)", [])
                    .map_err(map_sql_err)?;
                tx.execute("INSERT INTO rehearsed VALUES (1)", [])
                    .map_err(map_sql_err)?;
                Ok(7)
            })
            .await
            .unwrap();
        assert_eq!(out, 7);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let kept: i64 = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'rehearsed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 0, "rolled back");
    }

    #[test]
    fn every_connection_has_sqlite_math_functions() {
        let conn = Connection::open_in_memory().unwrap();
        require_math_functions(&conn).unwrap();
        let (log2, pow): (f64, f64) = conn
            .query_row("SELECT log2(8), pow(2, 10)", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((log2, pow), (3.0, 1024.0));
    }

    #[test]
    fn in_memory_db_runs_migrations() {
        let db = Database::in_memory();
        let conn = db.conn().unwrap();
        // Sanity check: the streams table exists after migrations.
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='streams'")
            .unwrap();
        let row: String = stmt.query_row([], |r| r.get(0)).unwrap();
        assert_eq!(row, "streams");
    }

    /// Schema regression: every table that should exist after all
    /// migrations apply should be present. agent_status + hook_event
    /// were dropped in V2 (now in-memory) — assert they're GONE so a
    /// future migration accidentally re-adding them fails this test.
    #[test]
    fn migrations_produce_expected_table_set() {
        let db = Database::in_memory();
        let conn = db.conn().unwrap();
        let expected_present = [
            "streams",
            "device_view_state",
            "threads",
            "thread_selection",
            "tab_session",
            "tab_queued",
            "component_memory",
            "agent_turn",
            "page_visit",
            "usage_event",
            "code_quality_scan",
            "code_quality_finding",
            "file_snapshot",
            "snapshot",
            "model_field_value",
            "model_field_decl",
            "model_stage_decl",
            "model_store_decl",
            "model_quarantine",
            "page_ref",
            "page_ref_removed",
            // V43 — the durable atomic fact layer (the sole metric substrate
            // since T-E3 dropped the V38 cluster, V49). The `subject` hierarchy
            // table was dropped in V52 — never read/written.
            "measure",
            "dimension",
            "metric_capture",
            "fact",
            // V38 — the distinct subjects, paths and dimension sets a fact
            // points into.
            "fact_subject",
            "fact_path",
            "fact_dims",
            // V39 — the captures that hold facts an earlier one stored.
            "fact_chain",
            // V44 — the metric SPEC layer.
            "metric_spec",
            // V62 — the aggregate cube: the materialized fold, its
            // durable live state, and the watermark — both keyed per
            // (measure, stream, branch) since V63. V66 adds the
            // global invalidation epoch that fences in-flight builds.
            "metric_cube",
            "metric_live_fact",
            "metric_cube_state",
            "metric_cube_epoch",
            // The event log as an outbox, its checkpoints and dead
            // letters, and the command audit.
            "event_log",
            "event_consumer_checkpoint",
            "event_dead_letter",
            "command_run",
            // V47 — the context baskets.
            "context_basket",
            "context_item",
            // V49 — each thread's last send, to put back.
            "context_sent_item",
        ];
        // `effort_observation` was dropped in V39; the V38
        // `metric_*` cluster was dropped in V49 (T-E3) — assert gone.
        let expected_absent = [
            // V82: each device shows its own stream (`device_view_state`).
            "runtime_state",
            // V47: the context items moved to `context_item`.
            "thread_context_item",
            // V45: comments are gone (the context basket's notes do their job).
            "comment",
            "comment_message",
            // The dead per-task audit table is gone.
            "task_event",
            "hook_event",
            "agent_status",
            "effort_observation",
            // V25 removed efforts.
            "effort",
            "effort_file",
            "effort_metric_delta",
            "effort_observation_row",
            "effort_evidence_state",
            "metric_definition",
            "metric_dimension",
            "metric_subject",
            "metric_run",
            "metric_sample",
            "metric_finding",
            // V28: knowledge pages replace the wiki's.
            "wiki_page",
            "wiki_page_thread_update",
            // V34: tasks are the shared model's rows, kept by a store.
            "task",
            "task_link",
            "task_comment",
            "task_assignment",
            "oxtask",
            "oxtask_link",
            "oxtask_note",
            "request_task",
            // V35: knowledge pages are the shared model's rows too.
            "knowledge_page",
            "knowledge_page_touch",
            "knowledge_page_read",
        ];
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap();
        let actual: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .filter_map(|r| r.ok())
            // refinery's migration tracking table is internal noise.
            .filter(|n| !n.starts_with("refinery_"))
            // sqlite's autoindex bookkeeping isn't a "table" we care about.
            .filter(|n| !n.starts_with("sqlite_"))
            .collect();
        for table in expected_present {
            assert!(
                actual.iter().any(|a| a == table),
                "expected table `{table}` to exist; got: {actual:?}"
            );
        }
        for table in expected_absent {
            assert!(
                !actual.iter().any(|a| a == table),
                "expected table `{table}` to be DROPPED; got: {actual:?}"
            );
        }
    }

    /// V34 drops core's task tables with everything on them: their indexes,
    /// triggers, the change-counter rows, and the event-log index for a
    /// provider's item uri. Bundled's `request_task` model table is another
    /// table and stays out of it.
    #[test]
    fn v34_leaves_nothing_of_core_tasks() {
        let db = Database::in_memory();
        let conn = db.conn().unwrap();
        let gone = [
            "task",
            "task_link",
            "task_comment",
            "task_assignment",
            "oxtask",
            "oxtask_link",
            "oxtask_note",
            "request_task",
        ];
        let mut st = conn
            .prepare("SELECT type, name, tbl_name FROM sqlite_master")
            .unwrap();
        let objects: Vec<(String, String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let left: Vec<_> = objects
            .iter()
            .filter(|(_, name, table)| {
                gone.contains(&table.as_str()) || name == "event_log_task_uri"
            })
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let counted: i64 = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM table_generation WHERE name IN ({})",
                    gone.iter()
                        .map(|g| format!("'{g}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(counted, 0, "change counters of dropped tables");
    }

    /// The unique-primary-stream and unique-active-thread invariants
    /// must be enforced by partial indexes, not just by the
    /// application layer. A direct INSERT bypassing the stores should
    /// still fail.
    #[test]
    fn primary_stream_uniqueness_enforced_at_db() {
        let db = Database::in_memory();
        let conn = db.conn().unwrap();
        let now = "2026-04-29T00:00:00Z";
        conn.execute(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
             VALUES (1, 'primary', 'a', 'main', 'refs/heads/main', 'main', '/r', ?1, ?1)",
            [now],
        ).unwrap();
        let result = conn.execute(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
             VALUES (2, 'primary', 'b', 'main', 'refs/heads/main', 'main', '/r', ?1, ?1)",
            [now],
        );
        assert!(result.is_err(), "DB should reject a second primary stream");
    }

    #[test]
    fn foreign_keys_enabled() {
        let db = Database::in_memory();
        let conn = db.conn().unwrap();
        let result = conn.execute(
            "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
             VALUES (1, 999, 't', '2026-01-01', '2026-01-01')",
            [],
        );
        assert!(
            result.is_err(),
            "FK enforcement must be on so dangling stream_id is rejected"
        );
    }

    #[test]
    fn open_read_only_neither_migrates_nor_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.sqlite");
        // Not a database, or another schema version: refused, file untouched.
        std::fs::write(&path, "junk").unwrap();
        assert!(Database::open_read_only(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"junk");
        std::fs::remove_file(&path).unwrap();
        drop(Database::open(&path).unwrap());
        {
            // Recorded by some other build.
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute(
                "UPDATE refinery_schema_history SET version = 9999
                 WHERE version = (SELECT max(version) FROM refinery_schema_history)",
                [],
            )
            .unwrap();
        }
        let err = match Database::open_read_only(&path) {
            Ok(_) => panic!("another schema version must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("schema version 9999"), "{err}");
        // A current database opens and can be read, but not written.
        std::fs::remove_file(&path).unwrap();
        drop(Database::open(&path).unwrap());
        let db = Database::open_read_only(&path).unwrap();
        let conn = db.conn().unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM v_thread", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert!(conn.execute("DELETE FROM threads", []).is_err());
    }

    /// Migrating refuses to open a database whose migrations left a row
    /// pointing at nothing, naming the table.
    #[test]
    fn a_migration_that_orphans_a_row_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::sql_functions::register(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE p (id INTEGER PRIMARY KEY);
             CREATE TABLE c (id INTEGER PRIMARY KEY, p_id INTEGER REFERENCES p(id));
             INSERT INTO p VALUES (1);
             INSERT INTO c VALUES (1, 1);",
        )
        .unwrap();
        let err = with_foreign_keys_off(&mut conn, |conn| {
            conn.execute_batch("DELETE FROM p;")
                .map(|()| true)
                .map_err(|e| DbInitError::Migration(e.to_string()))
        })
        .unwrap_err();
        assert!(err.to_string().contains("`c`"), "{err}");
    }
}
