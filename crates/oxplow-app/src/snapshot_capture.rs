//! Request-driven file-snapshot capture.
//!
//! A singleton manager subscribes to `oxplow_fs_watch` events for
//! the project worktree and accumulates a *dirty set* of paths that
//! changed since the last capture. **Nothing is written to the
//! `file_snapshot` table until someone calls `request_snapshot()`.**
//! That call drains the dirty set, captures each path once, and
//! returns the new snapshot ids.
//!
//! Bytes are persisted to a content-addressed blob store under
//! `<state>/snapshots/<aa>/<aaaa...>`, keyed by the
//! content hash. The `local_blame` overlay and `snapshot_files`
//! (read / restore) both read through `BlobStore::read` to recover past
//! file content.
//!
//! Cheap to clone — the underlying state is held in an `Arc`. Spawn
//! the watcher loop once at boot via `spawn_watcher()`; everything
//! else is method calls on the cloned handle.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use std::time::UNIX_EPOCH;

use oxplow_db::analytics_stores::TakeOutcome;
use oxplow_db::{FileSnapshot, SnapshotStorage, SqliteSnapshotStore, TakeRecord};
use oxplow_domain::snapshot::SnapshotTrigger;
use oxplow_domain::vcs::{ObjectStore, Revision, Vcs};
use oxplow_domain::ThreadId;

/// What a snapshot take is for: why it runs, what it belongs to, and how
/// long its caller will wait (P2.2/P2.3; `.context/data-model.md`
/// "snapshot_op"). A bare [`SnapshotTrigger`] converts into one with no
/// anchors and no budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeRequest {
    pub trigger: SnapshotTrigger,
    pub thread_id: Option<ThreadId>,
    /// `agent_turn.id`.
    pub turn_id: Option<i64>,
    /// The caller's time budget; recorded on the op, reported when
    /// exceeded.
    pub budget: Option<Duration>,
    /// The snapshot implementation taking it (its id), recorded on the op;
    /// `None` when the caller names none.
    pub provider: Option<String>,
}

/// Whether a take keeps the bytes of the files it records. Under
/// `HashesOnly` a changed file is read and hashed (so every identity, diff
/// and "unchanged" comparison still works) but no blob is written: its row
/// is `storage = oxplow` with the hash as its address and nothing behind
/// it — the state retention GC leaves an expired row in. Read at each take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentPolicy {
    /// Write each changed file's bytes to the blob store.
    #[default]
    Keep,
    /// Record identities only.
    HashesOnly,
}

impl ContentPolicy {
    /// Whether a take under it keeps file contents.
    pub fn keeps(self) -> bool {
        self == ContentPolicy::Keep
    }
}

/// `path` from the worktree root, as `file_snapshot` holds it.
fn rel_of(project_dir: &Path, path: &Path) -> String {
    path.strip_prefix(project_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

impl From<SnapshotTrigger> for TakeRequest {
    fn from(trigger: SnapshotTrigger) -> Self {
        TakeRequest {
            trigger,
            thread_id: None,
            turn_id: None,
            budget: None,
            provider: None,
        }
    }
}

/// How long a path must persist on disk after we first hear about it
/// before we'll write a content row. Editor atomic-write temp files
/// (e.g. `foo.tsx.tmp.NNNNN.HASH`) live for a few milliseconds; a 1 s
/// settle window is comfortably above that floor and below human
/// perception. Tests override this via [`SnapshotCaptureService::with_settle_duration`].
pub const DEFAULT_SETTLE_DURATION: Duration = Duration::from_millis(1000);

/// How long [`SnapshotCaptureService::request_snapshot`] waits before
/// draining the dirty set when no watch is running to send a marker through,
/// giving the fs-watch debouncer (250 ms in
/// `stream_watch`) time to deliver any in-flight events through
/// the broadcast channel and into the dirty set. Without this, an
/// edit followed almost immediately by a turn's end produces an empty
/// take — the edit hasn't propagated yet, so the turn's end snapshot
/// equals its start and its diff reports the file as unchanged.
///
/// 300 ms = 250 ms debouncer + a 50 ms cushion for the broadcast
/// hop + run_watcher loop. Tests override via
/// [`SnapshotCaptureService::with_predrain_delay`].
pub const DEFAULT_PREDRAIN_DELAY: Duration = Duration::from_millis(300);

/// How long a take waits for its marker to come back through the watch.
/// Everything written before the marker arrives first, so this bounds a
/// watch that has stalled: past it, the take goes with what it has, and the
/// late events reach the next take.
pub const DEFAULT_MARKER_WAIT: Duration = Duration::from_secs(2);

/// What a marker's file is called, in `.oxplow/`, before its number.
const MARKER_NAME: &str = ".take-marker-";

/// How long the worktree must stay still (no fs-watch change) before a
/// `quiet` take records what changed, whoever changed it and whatever
/// turns are open.
pub const DEFAULT_QUIET_PERIOD: Duration = Duration::from_secs(3);

/// A capped rayon pool for the startup sweep's read+hash+blob fan-out,
/// so hashing a large worktree doesn't peg every core — the sweep is
/// one-time background work and the UI/agents need headroom. Leaves a
/// couple of cores free (never fewer than 2 threads). `None` ⇒ caller
/// falls back to the global rayon pool.
fn sweep_thread_pool() -> Option<rayon::ThreadPool> {
    let cores = std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(4);
    let threads = cores.saturating_sub(2).max(2);
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .ok()
}

/// Whether `bytes` (whose xxh3 is `xxh3`) are the content `prior`'s row
/// already records. By content hash when the prior has one; a VCS-backed
/// prior not hashed yet is compared by object id — the same bytes hash
/// to its address — so touching a clean file isn't a change.
fn same_content(
    prior: Option<(&SnapshotStorage, Option<&str>, Option<&str>)>,
    xxh3: &str,
    bytes: &[u8],
    objects: &dyn ObjectStore,
) -> bool {
    match prior {
        Some((_, Some(content), _)) => content == xxh3,
        Some((SnapshotStorage::Git, None, Some(oid))) => objects.id_of(bytes).0 == oid,
        _ => false,
    }
}

/// Extract `mtime` from a `Metadata` and convert to unix
/// milliseconds. Returns `None` when the platform / filesystem
/// doesn't expose mtime (rare) — callers fall back to hashing.
fn mtime_to_unix_ms(m: &std::fs::Metadata) -> Option<i64> {
    m.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}
use oxplow_domain::{StreamId, Timestamp};
use oxplow_fs_watch::{FsWatcher, WatchEventKind, WorkspaceFilter};

use crate::blob_store::BlobStore;

/// Whether each folder from `root` down lists the next name of `rel`
/// spelled exactly so: on a case-insensitive volume another spelling opens
/// too, but only this one is there.
fn spelled_as_listed(root: &Path, rel: &Path) -> bool {
    let mut dir = root.to_path_buf();
    for part in rel.components() {
        let std::path::Component::Normal(name) = part else {
            return false;
        };
        let listed = std::fs::read_dir(&dir).is_ok_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| entry.file_name() == name)
        });
        if !listed {
            return false;
        }
        dir.push(name);
    }
    true
}

/// Pre-computed metadata supplied to `mark_dirty_with_staging` by
/// callers that already read + hashed the file (and wrote the blob).
/// When attached to a dirty-set entry, the capture loop skips re-stat
/// / re-read / re-hash / re-write and builds the DB row directly.
///
/// `blob_hash` is an xxh3-128 (`storage = Oxplow`), a git blob OID
/// (`storage = Git`), or `None` for `Oversize` / `Deleted` rows — the
/// `storage` field is the discriminator.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureStaging {
    pub size_bytes: i64,
    pub mtime_ms: Option<i64>,
    pub blob_hash: Option<String>,
    pub storage: SnapshotStorage,
    /// The content identity when the sweep already knows it (it read the
    /// bytes): always for `oxplow`, sometimes for `git`.
    pub content_hash: Option<String>,
}

/// State per path tracked in the dirty set between snapshot drains.
/// `first_seen` is the earliest moment fs-watch told us *something*
/// happened to this path; it's the input to the settle gate that
/// drops short-lived temp files. `staging`, when populated by the
/// startup sweep, lets the capture loop skip stat/read/hash/write.
#[derive(Debug, Clone)]
struct DirtyEntry {
    staging: Option<CaptureStaging>,
    first_seen: Instant,
    last_kind: WatchEventKind,
    /// When the watcher first and last reported the path changed since the
    /// previous take. `None` for a path the startup sweep found: no one
    /// heard it change, so its time lies only between two takes.
    changed: Option<(Timestamp, Timestamp)>,
}

/// What a `git_refs` take left the worktree at.
struct GitRefsTake {
    /// The snapshot the worktree is at.
    snapshot: i64,
    /// Whether it was re-stamped with the new HEAD (the tree was clean).
    restamped: bool,
}

#[derive(Clone)]
pub struct SnapshotCaptureService {
    inner: Arc<Inner>,
}

/// Brings a worktree stream's HEAD part to its HEAD (`stream_head`), which a
/// take compares with: what core sets, so this pipeline needs no `Services`.
#[async_trait::async_trait]
pub trait HeadSync: Send + Sync {
    /// Sync `stream`'s HEAD part; a failure is logged and the take goes on.
    /// `restate` reads it again though HEAD hasn't moved: what the filter
    /// keeps may have changed (a sweep's).
    async fn sync(&self, stream: StreamId, restate: bool);
}

/// The size above which a file's bytes aren't kept, read each time it is
/// asked: a changed setting holds from the next take.
#[derive(Clone)]
pub struct SizeLimit(Arc<dyn Fn() -> u64 + Send + Sync>);

impl SizeLimit {
    pub fn new(read: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    pub fn get(&self) -> u64 {
        (self.0)()
    }
}

impl From<u64> for SizeLimit {
    fn from(bytes: u64) -> Self {
        Self::new(move || bytes)
    }
}

struct Inner {
    store: Arc<SqliteSnapshotStore>,
    blobs: BlobStore,
    project_dir: PathBuf,
    /// The VCS: its clean baseline backs committed files by their head
    /// objects, and its head names the revision a take captured.
    vcs: Arc<dyn Vcs>,
    stream_id: StreamId,
    /// Files larger than this skip blob hashing and are flagged
    /// `oversize`. Pulled from `OxplowConfig::snapshot_max_file_bytes`.
    max_file_bytes: SizeLimit,
    /// Workspace-relative path filter — drives BOTH the fs-watch
    /// event handler's "should I react to this change" check and the
    /// startup-sweep WalkDir's filter_entry. Built from the project's
    /// `build-output` config at bootstrap; the default segments
    /// (`.git`, `.oxplow`, `target`, `node_modules`, …) are always
    /// in effect even with an empty user list.
    ///
    /// Whether this stream's history holds only what it touched (a worktree
    /// stream), not its whole tree. A sweep then records no clean file it has
    /// no row for.
    sparse_history: bool,
    /// Whether a watch is feeding this service, so a take can send a marker
    /// through it.
    watching: std::sync::atomic::AtomicBool,
    /// How long a take waits for its marker.
    marker_wait: Duration,
    /// The markers on their way, by file name.
    markers: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    next_marker: AtomicU64,
    /// How many times HEAD has moved under this stream's paths, bumped with
    /// the dirty set held: a sweep that compared with an older HEAD stages
    /// nothing ([`SnapshotCaptureService::stage_swept`]).
    head_moves: AtomicU64,
    /// What this stream's watch could not cover.
    uncovered: Mutex<oxplow_fs_watch::Uncovered>,
    /// A handle shared with this stream's watches: one filter, rooted at
    /// this stream's worktree, which follows the `build-output` file kinds
    /// ([`SnapshotCaptureService::refilter`]) and `.oxplow/.gitignore`.
    workspace_filter: WorkspaceFilter,
    /// Whether takes keep file bytes; read at each take, set by the
    /// registry when the active snapshot implementation changes.
    content_policy: RwLock<ContentPolicy>,
    /// Brings a worktree stream's HEAD part to its HEAD before a take
    /// compares with it ([`HeadSync`]); set by the registry.
    head_sync: RwLock<Option<Arc<dyn HeadSync>>>,
    /// The snapshot implementation its takes are recorded as (the active
    /// one), for a take whose request names none: its own quiet, git-refs
    /// and sweep takes.
    provider: RwLock<Option<String>>,
    /// Set while a snapshot provider process is the active implementation:
    /// the pipeline takes nothing of its own ([`SnapshotCaptureService::
    /// set_idle`]).
    idle: std::sync::atomic::AtomicBool,
    /// Paths that have changed since the last `request_snapshot()`.
    /// The watcher loop pushes into this map; `request_snapshot`
    /// drains it. Keyed by path so repeated edits between requests
    /// collapse into a single capture.
    ///
    /// The value carries optional pre-staged metadata: callers that
    /// already read + hashed the file (currently just the startup
    /// sweep, after writing the blob inline) supply
    /// `Some(CaptureStaging)`, letting `request_snapshot` skip the
    /// stat / read / hash / blob.write entirely and just build the DB
    /// row. fs-watch and explicit `mark_dirty` callers store `None`;
    /// those paths go through the full parallel-process pipeline in
    /// `request_snapshot`.
    dirty: Mutex<HashMap<PathBuf, DirtyEntry>>,
    /// How long a newly-observed path must persist on disk before we
    /// accept it as real. Entries whose `first_seen` is younger than
    /// `now - settle_duration` defer to the next snapshot drain. See
    /// [`DEFAULT_SETTLE_DURATION`]. Tests set this to `Duration::ZERO`
    /// to bypass the gate.
    settle_duration: Duration,
    /// How long `request_snapshot` waits before draining the dirty
    /// set. Lets the fs-watch debouncer flush in-flight events. See
    /// [`DEFAULT_PREDRAIN_DELAY`]. Tests set this to `Duration::ZERO`
    /// to capture immediately.
    predrain_delay: Duration,
    /// How long the worktree must be still before a `quiet` take.
    quiet_period: Duration,
    /// When the fs-watcher last reported a change (the quiet deadline is
    /// this + `quiet_period`), and the wake-up for the quiet trigger.
    last_activity: Mutex<Option<Instant>>,
    activity: tokio::sync::Notify,
    /// Tells the quiet trigger to exit (see [`SnapshotCaptureService::shutdown`]).
    quiet_shutdown: tokio::sync::Notify,
    /// Set once the quiet trigger runs: a second `spawn_watcher` (the
    /// registry hands back an existing service) mustn't start another.
    quiet_spawned: std::sync::atomic::AtomicBool,
    /// Serializes takes. Each caller gets its own op (its own trigger
    /// and anchors — two threads' turn ends are two ops); a caller that
    /// waited behind another drains whatever landed meanwhile, usually
    /// nothing, and records an unchanged op on the same snapshot.
    take_lock: tokio::sync::Mutex<()>,
    /// One tree sweep at a time: a sweep that asks while another runs
    /// waits, then reads what the first found as its prior, so no
    /// file is read and hashed twice.
    sweep_lock: tokio::sync::Mutex<()>,
    /// Signalled by [`SnapshotCaptureService::shutdown`] to tear down
    /// the `spawn_watcher` task. `run_watcher` selects on this
    /// alongside `rx.recv()`, so a registry `unregister` ends the
    /// otherwise-immortal watcher (its `FsWatcher` is a task-local, and
    /// the task holds its own clone of the service — dropping the
    /// registry's `Arc` alone never wakes it). `notify_one` stores a
    /// permit when no waiter is parked yet, so a shutdown that races
    /// ahead of the watcher's first poll is not lost.
    shutdown: tokio::sync::Notify,
    /// Signalled by [`SnapshotCaptureService::refilter`] so the watch moves
    /// to match the filter. Without this, registration-time pruning would
    /// freeze the watch set at boot and a folder no longer build output would
    /// never be watched until restart.
    refilter: tokio::sync::Notify,
    /// `true` once this stream's initial startup sweep has completed (or
    /// there was nothing to sweep). Starts `true` so a service that
    /// never runs a startup sweep (non-primary streams) never gates;
    /// boot flips it `false` for the duration of the primary's sweep via
    /// [`SnapshotCaptureService::begin_initial_sweep`]. A run's mark and
    /// the startup diff await this
    /// ([`SnapshotCaptureService::await_initial_ready`]) so they read the
    /// whole tree, not a half-swept one.
    initial_ready: tokio::sync::watch::Sender<bool>,
    /// `true` once the git-refs listener has read the HEAD it counts moves
    /// from.
    head_seeded: tokio::sync::watch::Sender<bool>,
}

impl SnapshotCaptureService {
    pub fn new(
        store: Arc<SqliteSnapshotStore>,
        blobs: BlobStore,
        project_dir: PathBuf,
        vcs: Arc<dyn Vcs>,
        stream_id: StreamId,
        max_file_bytes: impl Into<SizeLimit>,
        workspace_filter: WorkspaceFilter,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                blobs,
                project_dir,
                vcs,
                stream_id,
                max_file_bytes: max_file_bytes.into(),
                workspace_filter,
                sparse_history: false,
                watching: std::sync::atomic::AtomicBool::new(false),
                marker_wait: DEFAULT_MARKER_WAIT,
                markers: Mutex::default(),
                next_marker: AtomicU64::new(0),
                head_moves: AtomicU64::new(0),
                uncovered: Mutex::default(),
                content_policy: RwLock::new(ContentPolicy::default()),
                head_sync: RwLock::new(None),
                provider: RwLock::new(None),
                idle: std::sync::atomic::AtomicBool::new(false),
                dirty: Mutex::new(HashMap::new()),
                settle_duration: DEFAULT_SETTLE_DURATION,
                predrain_delay: DEFAULT_PREDRAIN_DELAY,
                take_lock: tokio::sync::Mutex::new(()),
                sweep_lock: tokio::sync::Mutex::new(()),
                quiet_period: DEFAULT_QUIET_PERIOD,
                last_activity: Mutex::new(None),
                activity: tokio::sync::Notify::new(),
                quiet_shutdown: tokio::sync::Notify::new(),
                quiet_spawned: std::sync::atomic::AtomicBool::new(false),
                shutdown: tokio::sync::Notify::new(),
                refilter: tokio::sync::Notify::new(),
                initial_ready: tokio::sync::watch::channel(true).0,
                head_seeded: tokio::sync::watch::channel(false).0,
            }),
        }
    }

    /// Mark that a startup sweep is about to run for this stream —
    /// [`await_initial_ready`] will block until [`mark_initial_complete`].
    pub fn begin_initial_sweep(&self) {
        let _ = self.inner.initial_ready.send_replace(false);
    }

    /// Signal that the initial sweep finished (or had nothing to do),
    /// releasing any waiters.
    pub fn mark_initial_complete(&self) {
        let _ = self.inner.initial_ready.send_replace(true);
    }

    /// Wait until this stream's initial startup snapshot is complete —
    /// returns immediately when it already is (or when this stream never
    /// sweeps). A run's mark awaits this so the baseline is whole.
    pub async fn await_initial_ready(&self) {
        let mut rx = self.inner.initial_ready.subscribe();
        // Err only if the sender dropped (it lives in `inner`'s Arc, so
        // that won't happen while we hold a handle) — treat as ready.
        let _ = rx.wait_for(|&ready| ready).await;
    }

    /// Choose whether takes keep file bytes (see [`ContentPolicy`]); the next
    /// take reads it.
    pub fn set_content_policy(&self, policy: ContentPolicy) {
        *self
            .inner
            .content_policy
            .write()
            .unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// What brings this stream's HEAD part to its HEAD before a take.
    pub fn set_head_sync(&self, sync: Option<Arc<dyn HeadSync>>) {
        *self
            .inner
            .head_sync
            .write()
            .unwrap_or_else(|e| e.into_inner()) = sync;
    }

    /// A worktree stream's take compares each file with its HEAD part where
    /// it recorded nothing: a merge, a pull or a checkout rewrites the files
    /// and moves HEAD together, and a take that ran before the move reached
    /// the HEAD part would record what HEAD brought as this stream's own
    /// edits. So the HEAD part follows HEAD first, before the predrain (whose
    /// look at unwatched folders compares too) and outside the take lock (a
    /// moved HEAD's own take waits for it). The primary stream's log holds
    /// every file and has none.
    async fn sync_head(&self, restate: bool) {
        if !self.inner.sparse_history {
            return;
        }
        let sync = self
            .inner
            .head_sync
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sync) = sync {
            sync.sync(self.inner.stream_id, restate).await;
        }
    }

    /// The snapshot implementation a take whose request names none is
    /// recorded as.
    pub fn set_provider(&self, provider: Option<String>) {
        *self
            .inner
            .provider
            .write()
            .unwrap_or_else(|e| e.into_inner()) = provider;
    }

    /// Stop (or resume) the takes the pipeline starts itself — the
    /// startup sweep, the quiet, git-refs and baseline takes — while a
    /// snapshot provider process is the active implementation: the
    /// provider marks the worktree, and a take of the pipeline's own would
    /// interleave a snapshot it never marked. The watcher keeps the dirty
    /// set, so the first take after resuming records what changed.
    pub fn set_idle(&self, idle: bool) {
        self.inner
            .idle
            .store(idle, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.inner.idle.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether takes keep file bytes now.
    pub fn content_policy(&self) -> ContentPolicy {
        *self
            .inner
            .content_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// What the filter judges by moved outside it (the `build-output` file
    /// kinds): the watch looks again. The watch SET is derived from the
    /// filter, not just the per-event check, so it has to move, or a folder
    /// no longer build output would stay unwatched until restart.
    pub fn refilter(&self) {
        self.inner.refilter.notify_one();
    }

    /// This stream's filter: the one its watches judge by.
    pub fn workspace_filter(&self) -> WorkspaceFilter {
        self.inner.workspace_filter.clone()
    }

    /// This stream's history holds only what it touched: a worktree stream.
    pub fn with_sparse_history(mut self, sparse: bool) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.sparse_history = sparse;
        } else {
            warn!("with_sparse_history called after the service was shared; ignoring");
        }
        self
    }

    pub fn has_sparse_history(&self) -> bool {
        self.inner.sparse_history
    }

    /// Override the settle window (default [`DEFAULT_SETTLE_DURATION`]).
    /// Setting this to `Duration::ZERO` disables the gate and captures
    /// every newly-observed path on the next snapshot — used by tests
    /// to keep the existing capture semantics.
    pub fn with_settle_duration(mut self, settle: Duration) -> Self {
        // We're the sole reference until the service is shared via
        // Arc::clone — Arc::get_mut is safe here in the builder.
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.settle_duration = settle;
        } else {
            warn!("with_settle_duration called after the service was shared; ignoring");
        }
        self
    }

    /// Override the predrain delay (default [`DEFAULT_PREDRAIN_DELAY`]).
    /// Setting this to `Duration::ZERO` makes `request_snapshot` drain
    /// the dirty set immediately — used by tests that drive
    /// `mark_dirty` directly and don't need to wait for fs-watch.
    /// Override the quiet period (tests use a few ms).
    pub fn with_quiet_period(mut self, period: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.quiet_period = period;
        } else {
            warn!("with_quiet_period called after the service was shared; ignoring");
        }
        self
    }

    pub fn with_predrain_delay(mut self, delay: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.predrain_delay = delay;
        } else {
            warn!("with_predrain_delay called after the service was shared; ignoring");
        }
        self
    }

    pub fn project_dir(&self) -> &Path {
        &self.inner.project_dir
    }

    pub fn stream_id(&self) -> &StreamId {
        &self.inner.stream_id
    }

    /// The branch the workspace has checked out (`None` when detached).
    pub async fn branch(&self) -> Option<String> {
        let (vcs, ws) = (&self.inner.vcs, &self.inner.project_dir);
        vcs.head(ws).await.ok().and_then(|h| h.branch)
    }

    /// The workspace's branch, and its head revision when the workspace is
    /// clean at it: the snapshot's files git tracks are that revision's. (Its
    /// tree may hold more: files git ignores, which oxplow tracks too.)
    async fn clean_head(&self) -> (Option<String>, Option<Revision>) {
        let (vcs, ws) = (&self.inner.vcs, &self.inner.project_dir);
        let Ok(before) = vcs.head(ws).await else {
            return (None, None);
        };
        let clean = vcs.status(ws).await.is_ok_and(|s| s.entries.is_empty());
        // A commit between the reads would pair this tree with the wrong
        // head: read it again, and stamp only when it held still.
        let after = vcs.head(ws).await.ok().and_then(|h| h.revision);
        let revision =
            clean_revision(before.revision.as_deref(), clean, after.as_deref()).map(|rev| {
                Revision::Vcs {
                    kind: vcs.rev_kind().into(),
                    rev: rev.to_string(),
                }
            });
        (before.branch, revision)
    }

    /// Reads this stream's captured bytes from whichever store holds them.
    pub fn content(&self) -> crate::snapshot_content::SnapshotContent {
        crate::snapshot_content::SnapshotContent::new(
            self.inner.blobs.clone(),
            self.inner.vcs.object_store(&self.inner.project_dir),
        )
    }

    pub fn blobs(&self) -> &BlobStore {
        &self.inner.blobs
    }

    pub fn store(&self) -> &Arc<SqliteSnapshotStore> {
        &self.inner.store
    }

    /// Spawn the fs-watch listener. The listener only updates the
    /// in-memory dirty set; it never writes to the database. Returns
    /// the `JoinHandle` so callers can await teardown if needed.
    /// Start the fs-watcher and, beside it, the quiet trigger (P2.4). The
    /// returned handle is the watcher's; both end on [`Self::shutdown`].
    pub fn spawn_watcher(&self, watch: Arc<FsWatcher>) -> tokio::task::JoinHandle<()> {
        self.set_uncovered(watch.uncovered());
        self.spawn_quiet_trigger();
        // The markers come through this subscription, with everything else:
        // when one is read, what was written before it has been read too.
        let changes = watch.subscribe_to(
            oxplow_fs_watch::Scope::default()
                .all_kept()
                .prefix(format!(".oxplow/{MARKER_NAME}")),
        );
        std::fs::create_dir_all(self.inner.project_dir.join(".oxplow")).ok();
        self.inner.watching.store(true, Ordering::SeqCst);
        let this = self.clone();
        tokio::spawn(async move {
            this.run_watcher(watch, changes).await;
            this.inner.watching.store(false, Ordering::SeqCst);
        })
    }

    /// Record that the worktree changed (fs-watch), arming the quiet
    /// trigger. The boot sweep and explicit `mark_dirty` callers don't
    /// arm it: they are followed by an explicit take.
    fn note_activity(&self) {
        *self
            .inner
            .last_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.inner.activity.notify_one();
    }

    /// The quiet trigger: after the worktree has been still for
    /// `quiet_period`, take a `quiet` snapshot of what changed — unless a
    /// take already drained everything. The worktree's record does not
    /// depend on turns: edits get their own snapshot whoever made them and
    /// whatever turns are open.
    pub fn spawn_quiet_trigger(&self) -> tokio::task::JoinHandle<()> {
        if self.inner.quiet_spawned.swap(true, Ordering::SeqCst) {
            debug!("snapshot: quiet trigger already running for this stream");
            return tokio::spawn(async {});
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = this.inner.quiet_shutdown.notified() => return,
                    _ = this.inner.activity.notified() => {}
                }
                // Debounce: wait until nothing changed for a whole period.
                loop {
                    let Some(last) = *this
                        .inner
                        .last_activity
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                    else {
                        break;
                    };
                    let deadline = last + this.inner.quiet_period;
                    tokio::select! {
                        _ = this.inner.quiet_shutdown.notified() => return,
                        _ = tokio::time::sleep_until(deadline.into()) => {}
                    }
                    let latest = *this
                        .inner
                        .last_activity
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if latest == Some(last) {
                        break;
                    }
                }
                this.quiet_take().await;
            }
        })
    }

    /// One quiet-period firing (see [`Self::spawn_quiet_trigger`]).
    async fn quiet_take(&self) {
        if self
            .inner
            .dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return; // a take already drained it
        }
        if let Err(e) = self.request_snapshot(SnapshotTrigger::Quiet).await {
            debug!(error = %e, "snapshot: quiet take failed");
        }
        // Entries the settle gate deferred are still dirty: go again once
        // they've had time to settle, rather than waiting for the next
        // external trigger.
        if !self
            .inner
            .dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            self.note_activity();
        }
    }

    /// Signal the `spawn_watcher` task (if any) to exit. Idempotent and
    /// safe to call even when no watcher was spawned — the notification
    /// is just dropped. Called by `SnapshotCaptureRegistry::unregister`
    /// when a stream is archived/removed so its watcher doesn't linger
    /// until process exit.
    pub fn shutdown(&self) {
        self.inner.shutdown.notify_one();
        self.inner.quiet_shutdown.notify_one();
    }

    /// Spawn a listener that turns a move of this stream's HEAD into a
    /// snapshot request and a `vcs.head.moved` event. `moves` is the VCS
    /// watcher's channel, which fires for any change under the repository's
    /// `refs/` (a commit in another worktree, a fetch, a `packed-refs`
    /// rewrite, a lock file): the listener reads this worktree's own HEAD
    /// (branch and commit) and acts only when it differs from the one it
    /// last saw. The HEAD at start is the first one seen, so starting is
    /// not a move. A move is spent only once its take returned a snapshot
    /// and the event is logged: a take that fails, or finds the stream with
    /// no snapshot yet, leaves it to the next ref event. A fresh commit
    /// therefore shows up in Local History as a snapshot tagged with the new
    /// HEAD even when the worktree itself didn't change between snapshots,
    /// and however many file or ref events the commit made, it is one take
    /// and one event.
    pub fn spawn_git_refs_listener(
        &self,
        moves: &crate::ref_moves::RefMoves,
    ) -> tokio::task::JoinHandle<()> {
        let mut rx = moves.subscribe();
        let this = self.clone();
        tokio::spawn(async move {
            let mut seen = this.current_head().await;
            this.inner.head_seeded.send_replace(true);
            // A missed move may have been this stream's: reading HEAD
            // decides, so it is looked at as if it were.
            while let Some(moved) = rx.recv().await {
                if !moved.may_concern(this.inner.stream_id) {
                    continue;
                }
                let Some(head) = this.current_head().await else {
                    continue;
                };
                if seen.as_ref() == Some(&head) {
                    continue; // another worktree's ref, a fetch, a lock file
                }
                let take = match this.git_refs_take().await {
                    Ok(Some(take)) => take,
                    Ok(None) => {
                        debug!("snapshot: no snapshot to follow the HEAD move yet; kept");
                        continue;
                    }
                    Err(e) => {
                        debug!(error = %e, "snapshot: git-refs trigger failed; the move is kept");
                        continue;
                    }
                };
                let (from, to) = (
                    seen.as_ref().and_then(|(_, rev)| rev.clone()),
                    head.1.clone(),
                );
                let logged = this
                    .inner
                    .store
                    .log_head_moved(
                        this.inner.stream_id,
                        from,
                        to,
                        take.restamped.then_some(take.snapshot),
                        "system:snapshot_capture".into(),
                    )
                    .await;
                match logged {
                    Ok(()) => seen = Some(head),
                    Err(e) => warn!(error = %e, "snapshot: logging the HEAD move failed; kept"),
                }
            }
        })
    }

    /// This worktree's HEAD as the git-refs listener tells moves: its
    /// branch and its commit. `None` when it can't be read.
    async fn current_head(&self) -> Option<(Option<String>, Option<String>)> {
        let head = self.inner.vcs.head(&self.inner.project_dir).await.ok()?;
        Some((head.branch, head.revision))
    }

    /// Resolves once the git-refs listener has read the HEAD it counts moves
    /// from (a test commits only after this).
    pub async fn git_refs_listener_ready(&self) {
        let mut ready = self.inner.head_seeded.subscribe();
        let _ = ready.wait_for(|up| *up).await;
    }

    /// Drain any pending dirty files (a `git_refs` take), then — if the
    /// worktree is clean and HEAD moved past what the current snapshot
    /// records — re-stamp it with the new HEAD
    /// (`SqliteSnapshotStore::record_head_moved`: a `head_moved` op). In the
    /// primary stream the tree didn't change: the existing snapshot just now
    /// also is a new commit. In a worktree the tree holds HEAD's files, so a
    /// HEAD that changed them made the drain's take a new snapshot (its files
    /// are what HEAD changed), and the stamp names its commit. The snapshot
    /// the worktree is at after it.
    pub async fn request_snapshot_for_git_refs(
        &self,
    ) -> Result<Option<i64>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.git_refs_take().await?.map(|take| take.snapshot))
    }

    async fn git_refs_take(
        &self,
    ) -> Result<Option<GitRefsTake>, Box<dyn std::error::Error + Send + Sync>> {
        if self.is_idle() {
            return Ok(None);
        }
        // One lock from the drain to the stamp: a take slipping in between
        // would capture a fresh edit that the stamp would then call HEAD.
        let started = Instant::now();
        self.sync_head(false).await;
        self.predrain().await;
        let _serialized = self.inner.take_lock.lock().await;
        let after_drain = self
            .capture_inner(SnapshotTrigger::GitRefs.into(), started)
            .await?
            .map(|o| o.snapshot_id);
        let Some(current) = after_drain else {
            return Ok(None);
        };
        let unstamped = GitRefsTake {
            snapshot: current,
            restamped: false,
        };
        let head = self.clean_head().await.1;
        let Some(head) = head else {
            // Dirty (the next take records the commit) or not a repo.
            return Ok(Some(unstamped));
        };
        let Some(moved) = self
            .inner
            .store
            .record_head_moved(self.inner.stream_id, current, head)
            .await?
        else {
            return Ok(Some(unstamped));
        };
        info!(
            snapshot_id = moved.snapshot_id,
            "snapshot: re-stamped the current snapshot with the new HEAD",
        );
        Ok(Some(GitRefsTake {
            snapshot: moved.snapshot_id,
            restamped: true,
        }))
    }

    /// `watcher` is this stream's watch, which judges by this stream's filter.
    async fn run_watcher(
        &self,
        watcher: Arc<FsWatcher>,
        mut changes: oxplow_fs_watch::Subscription,
    ) {
        // At once, with no window: the dirty set must be current the instant
        // a snapshot is requested, so we mark paths dirty as soon as the OS
        // reports them. The general-purpose `WorkspaceChanged` feed
        // (stream_watch) is the one that waits for a burst to end.
        loop {
            tokio::select! {
                _ = self.inner.shutdown.notified() => {
                    debug!("snapshot capture: watcher shutting down");
                    return;
                }
                _ = self.inner.refilter.notified() => watcher.refilter(),
                batch = changes.next_batch() => match batch {
                    Some(batch) => self.on_batch(batch).await,
                    None => return,
                },
            }
        }
    }

    /// What the watch heard (judged by this stream's filter). Where it says
    /// changes were lost, the disk is checked against the last snapshot, so
    /// they reach the next take anyway.
    async fn on_batch(&self, batch: oxplow_fs_watch::Batch) {
        let (markers, paths): (Vec<_>, Vec<_>) = batch.paths.into_iter().partition(|(path, _)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(MARKER_NAME))
        });
        let heard = !paths.is_empty();
        let mut rescans = batch.rescans;
        for (path, kind) in paths {
            if !rescans.iter().any(|dir| path.starts_with(dir))
                && self.is_folder_change(&path).await
            {
                rescans.push(path.clone());
            }
            self.mark_dirty(path, kind);
        }
        // A removal reports the folders inside first: one rescan of the
        // top-most covers them.
        let all = rescans.clone();
        rescans.retain(|dir| {
            !all.iter()
                .any(|other| other != dir && dir.starts_with(other))
        });
        let mut found = 0;
        for dir in rescans {
            let under = self.relative_dir(&dir);
            match self.enqueue_tree_diff(&under).await {
                Ok(n) => found += n,
                Err(e) => warn!(error = %e, ?dir, "snapshot capture: rescan failed"),
            }
        }
        if heard || found > 0 {
            self.note_activity();
        }
        // Last: what the markers' takes wait for is all of the above.
        for (path, _) in markers {
            let name = path.file_name().and_then(|name| name.to_str());
            let waiter = name.and_then(|name| {
                self.inner
                    .markers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(name)
            });
            if let Some(waiter) = waiter {
                let _ = waiter.send(());
            }
        }
    }

    /// Whether a heard `path` is a folder's change, which the OS reports as
    /// that one path: a folder there now (made, or renamed or moved in), or
    /// a missing path the tree has live files under (removed, or renamed or
    /// moved away). Its files change with it, so it is rescanned.
    async fn is_folder_change(&self, path: &Path) -> bool {
        // A symlink is no folder of the stream's, wherever it points.
        if let Ok(meta) = path.symlink_metadata() {
            return meta.is_dir();
        }
        let Some(rel) = self.inside(path) else {
            return false;
        };
        let rel = rel.to_string_lossy();
        if rel.is_empty() {
            return false;
        }
        match self
            .inner
            .store
            .latest_stat_under(self.inner.stream_id, &rel)
            .await
        {
            Ok(under) => under.values().any(|row| !row.storage.is_deleted()),
            Err(e) => {
                warn!(error = %e, ?path, "snapshot capture: reading what is under a gone path failed");
                false
            }
        }
    }

    /// Send a marker through the watch and wait for it: the OS reports changes
    /// in order, so once it is back, every change written before now is in the
    /// dirty set. False when there is no watch to send it through, or it
    /// couldn't be written.
    async fn wait_for_marker(&self) -> bool {
        if !self.inner.watching.load(Ordering::SeqCst) {
            return false;
        }
        let number = self.inner.next_marker.fetch_add(1, Ordering::SeqCst);
        let name = format!("{MARKER_NAME}{number}");
        let file = self.inner.project_dir.join(".oxplow").join(&name);
        let (heard, back) = tokio::sync::oneshot::channel();
        self.inner
            .markers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), heard);
        let written = {
            let file = file.clone();
            tokio::task::spawn_blocking(move || std::fs::write(file, b""))
                .await
                .is_ok_and(|res| res.is_ok())
        };
        if written
            && tokio::time::timeout(self.inner.marker_wait, back)
                .await
                .is_err()
        {
            debug!("snapshot: a take's marker didn't come back in time");
        }
        self.inner
            .markers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name);
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(file)).await;
        written
    }

    /// `dir` from the worktree root; the whole root for a directory outside
    /// it. The OS may report the root's other spelling (macOS reports
    /// `/private/var` for `/var`).
    fn relative_dir(&self, dir: &Path) -> PathBuf {
        self.inside(dir).unwrap_or_default()
    }

    /// `path` from the worktree root, in either spelling of the root; `None`
    /// outside it.
    fn inside(&self, path: &Path) -> Option<PathBuf> {
        let root = &self.inner.project_dir;
        let canonical = root.canonicalize().ok();
        path.strip_prefix(root)
            .ok()
            .or_else(|| path.strip_prefix(canonical.as_ref()?).ok())
            .map(Path::to_path_buf)
    }

    /// Add a path to the dirty set. The next `request_snapshot` will
    /// stat + read + hash + blob.write + INSERT for it. fs-watch and
    /// most call sites use this; the startup sweep prefers
    /// [`mark_dirty_with_staging`] to skip the redundant re-read of
    /// bytes it already had in memory.
    ///
    /// `kind` records the most recent fs-watch verdict for this path
    /// — used by the settle gate to distinguish transient creates
    /// from real ones. Callers without an event source (tests, manual
    /// triggers) pass `WatchEventKind::Other`.
    /// Mark `path` dirty because HEAD moved under it: a staging a sweep made
    /// compared it with the HEAD before, so it goes, and the take compares
    /// again.
    pub fn mark_head_moved(&self, path: PathBuf) {
        {
            let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
            self.inner.head_moves.fetch_add(1, Ordering::SeqCst);
            if let Some(entry) = set.get_mut(&path) {
                entry.staging = None;
            }
        }
        self.mark_dirty(path, WatchEventKind::Other);
    }

    /// The count of HEAD moves (see `Inner::head_moves`).
    fn head_moves(&self) -> u64 {
        self.inner.head_moves.load(Ordering::SeqCst)
    }

    /// Queue what a sweep found: with its staged rows when HEAD hasn't
    /// moved since the sweep read it (`seen`), else as plain dirty paths,
    /// which the take compares with the new HEAD.
    fn stage_swept(&self, queued: Vec<(PathBuf, CaptureStaging)>, seen: u64) {
        let unstaged = {
            let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let moved = self.inner.head_moves.load(Ordering::SeqCst) != seen;
            if !moved {
                for (path, staging) in queued {
                    Self::stage_in(&mut set, path, staging);
                }
                return;
            }
            queued
        };
        for (path, _) in unstaged {
            self.mark_dirty(path, WatchEventKind::Other);
        }
    }

    pub fn mark_dirty(&self, path: PathBuf, kind: WatchEventKind) {
        let now = Timestamp::now();
        self.mark_dirty_changed(path, kind, (now, now));
    }

    /// [`Self::mark_dirty`] for a path whose change was heard at `changed`
    /// (first, last): a path put back after a failed take keeps the times
    /// it was first heard at.
    fn mark_dirty_changed(
        &self,
        path: PathBuf,
        kind: WatchEventKind,
        changed: (Timestamp, Timestamp),
    ) {
        let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        set.entry(path)
            .and_modify(|e| {
                // Preserve the earliest `first_seen` so a path that's
                // been bouncing in the dirty set still measures its
                // age from when we first heard about it. A staged row is
                // the file as a sweep read it, and this change may be
                // newer: it goes, and the take reads the disk.
                e.staging = None;
                e.last_kind = kind.clone();
                e.changed = Some(match e.changed {
                    Some((first, last)) => (first.min(changed.0), last.max(changed.1)),
                    None => changed,
                });
            })
            .or_insert_with(|| DirtyEntry {
                staging: None,
                first_seen: now,
                last_kind: kind,
                changed: Some(changed),
            });
    }

    /// Add a path to the dirty set along with pre-computed staging
    /// metadata. `request_snapshot` will build the DB row from the
    /// staging fields and skip the file-read / blob-write — the
    /// caller must have already written the blob (when applicable).
    /// If the path already has a staging entry from a prior call,
    /// the newer staging wins; a change heard with no row staged stays
    /// as it is, so the take reads the disk.
    ///
    /// Staged entries set `first_seen` far enough in the past that
    /// the settle gate always lets them through — the startup sweep
    /// already proved the file existed when it staged the row, so
    /// there's no transient-file concern.
    pub fn mark_dirty_with_staging(&self, path: PathBuf, staging: CaptureStaging) {
        let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
        Self::stage_in(&mut set, path, staging);
    }

    /// [`Self::mark_dirty_with_staging`] into the held dirty set.
    fn stage_in(set: &mut HashMap<PathBuf, DirtyEntry>, path: PathBuf, staging: CaptureStaging) {
        // Anchor `first_seen` to a point comfortably before any
        // realistic settle window so staged entries are never gated.
        let bypass = Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .unwrap_or_else(Instant::now);
        // A change the watcher heard while no row was staged may be newer
        // than what the sweep read: the take reads the disk.
        if set.get(&path).is_some_and(|e| e.staging.is_none()) {
            return;
        }
        // A change the watcher already heard keeps its times; the sweep
        // itself heard nothing.
        let changed = set.get(&path).and_then(|e| e.changed);
        set.insert(
            path,
            DirtyEntry {
                staging: Some(staging),
                first_seen: bypass,
                last_kind: WatchEventKind::Other,
                changed,
            },
        );
    }

    /// Expire snapshot CONTENT older than `retention_days` — the on-disk blob
    /// copies — while keeping every `file_snapshot` ROW forever.
    ///
    /// Retention's job is bounding the blob directory; the rows are durable
    /// records other subsystems replay (the per-path metric fold's scanned
    /// sets, the ancestry anchors), and they weigh bytes where blobs weigh
    /// megabytes. The GC keep-set is every row inside the window plus each
    /// `(stream, path)`'s newest row at any age, so every worktree's current
    /// tree stays viewable/rollbackable forever; older content reads degrade
    /// to "expired" (`read_snapshot_file_content` → `None`; restores refuse
    /// with a clear message). Returns the number of blobs removed.
    pub async fn run_cleanup(
        &self,
        retention_days: u32,
    ) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
        // `0` is documented as "retention disabled" (`snapshotRetentionDays`
        // in oxplow-config) — and without this guard it silently meant the
        // OPPOSITE: a cutoff of `now`, i.e. expire everything but each path's
        // newest content.
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = Timestamp::from_unix_ms(
            Timestamp::now().unix_ms() - (retention_days as i64) * 86_400_000,
        );
        // A take or a sweep writes its blobs first and its rows when it is
        // done, so a blob of the last day may have a row to come.
        let before = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let keep = self.inner.store.retained_blob_hashes(cutoff).await?;
        let blobs = self.inner.blobs.clone();
        let removed = tokio::task::spawn_blocking(move || blobs.gc(&keep, before)).await??;
        Ok(removed)
    }

    /// Spawn a long-running cleanup loop: runs once shortly after
    /// boot, then every 24h, each pass over the window `retention_days` says
    /// then. When `bts` is provided, each iteration
    /// surfaces as a row in the BackgroundTask HUD.
    pub fn spawn_cleanup_loop(
        &self,
        retention_days: impl Fn() -> u32 + Send + 'static,
        bts: Option<crate::background_task::BackgroundTaskStore>,
    ) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            // Brief delay so we don't pile cleanup on top of the
            // startup sweep's hashing work.
            tokio::time::sleep(Duration::from_secs(60)).await;
            loop {
                let task = bts.as_ref().map(|s| {
                    s.start(crate::background_task::StartInput {
                        kind: crate::background_task::BackgroundTaskKind::Snapshot,
                        label: "Expiring old snapshot content".into(),
                        detail: None,
                        progress: None,
                    })
                });
                let cleanup_started = Instant::now();
                let retention_days = retention_days();
                match this.run_cleanup(retention_days).await {
                    Ok(blobs) => {
                        tracing::info!(
                            blobs_removed = blobs,
                            retention_days,
                            elapsed_ms = cleanup_started.elapsed().as_millis() as u64,
                            "snapshot content cleanup pass (records are permanent)",
                        );
                        if let (Some(s), Some(t)) = (bts.as_ref(), task.as_ref()) {
                            s.complete(
                                &t.id,
                                Some(serde_json::json!({
                                    "blobsRemoved": blobs,
                                })),
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "snapshot cleanup failed");
                        if let (Some(s), Some(t)) = (bts.as_ref(), task.as_ref()) {
                            s.fail(&t.id, e.to_string(), None);
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
            }
        })
    }

    /// Walk the worktree and mark every file whose current content
    /// differs from the most recent snapshot. Also marks paths that
    /// had a non-deleted latest snapshot but are no longer on disk —
    /// those get a deletion row when the dirty set is captured.
    ///
    /// Honors the service's `WorkspaceFilter`, so build dirs
    /// and `.oxplow/` internals are skipped.
    ///
    /// Doesn't write anything itself — call `request_snapshot` after
    /// to flush the dirty set.
    pub async fn enqueue_startup_diff(
        &self,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        if self.is_idle() {
            return Ok(0);
        }
        // The old `enqueue_full_tree` variant (enqueue EVERY path so the next
        // snapshot lists the whole tree) is gone: metric baselines now
        // run `scan_kind = 'full'` captures over the RECONSTRUCTED tree of an
        // ordinary snapshot, so nothing needs a fabricated full-tree snapshot
        // any more — and fabricating one polluted file attribution.
        self.enqueue_tree_diff(Path::new("")).await
    }

    /// [`Self::enqueue_startup_diff`] for what is under `under` (from the
    /// worktree root; empty: all of it).
    async fn enqueue_tree_diff(
        &self,
        under: &Path,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        // A sweep compares with the HEAD part: bring it to HEAD, read through
        // the filter as it is now (a rescan follows every change of it: the
        // build-output kinds, declared folders, `.oxplow/.gitignore`).
        let _one_sweep = self.inner.sweep_lock.lock().await;
        // A take that has drained its rows but not stored them yet would
        // leave this pass reading a prior without them.
        drop(self.inner.take_lock.lock().await);
        self.sync_head(true).await;
        // What this pass compares with is HEAD as of now.
        let head_seen = self.head_moves();
        let sweep_started = Instant::now();
        let db_started = Instant::now();
        // What was last recorded of what this pass looks at. A path elsewhere
        // is not this pass's to call deleted.
        let mut latest = self
            .inner
            .store
            .latest_stat_under(self.inner.stream_id, &under.to_string_lossy())
            .await?;
        // What an earlier sweep found and no take has stored yet is the
        // newer prior: without it, every sweep before the first take starts
        // from nothing.
        {
            let set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
            for (path, entry) in set.iter() {
                let Some(staging) = &entry.staging else {
                    continue;
                };
                let Ok(rel) = path.strip_prefix(&self.inner.project_dir) else {
                    continue;
                };
                if !rel.starts_with(under) {
                    continue;
                }
                latest.insert(
                    rel.to_string_lossy().into_owned(),
                    oxplow_db::analytics_stores::LatestStat {
                        blob_hash: staging.blob_hash.clone(),
                        size_bytes: staging.size_bytes,
                        mtime_ms: staging.mtime_ms,
                        storage: staging.storage,
                        content_hash: staging.content_hash.clone().or_else(|| {
                            (staging.storage == SnapshotStorage::Oxplow)
                                .then(|| staging.blob_hash.clone())
                                .flatten()
                        }),
                    },
                );
            }
        }
        let prior_rows = latest.len();
        let db_load_ms = db_started.elapsed().as_millis() as u64;
        info!(
            prior_rows,
            db_load_ms, "snapshot startup sweep: loaded latest_stat_per_path",
        );
        let walk_from = self.inner.project_dir.join(under);
        let under_listed = spelled_as_listed(&self.inner.project_dir, under);
        let project_dir = self.inner.project_dir.clone();
        let max_bytes = self.inner.max_file_bytes.get();
        let blobs = self.inner.blobs.clone();
        let keep_bytes = self.content_policy().keeps();
        let sparse = self.inner.sparse_history;
        let vcs = self.inner.vcs.clone();
        let objects = vcs.object_store(&project_dir);
        let filter = self.workspace_filter();

        // Walk + stat off the async runtime — it's all blocking I/O.
        // The walk + per-file stat-shortcircuit stays single-threaded
        // (cheap; ~50 ms / ~17k files). The expensive read+hash+
        // blob-write for paths that fall through is fanned out across
        // the rayon thread pool — embarrassingly parallel.
        //
        // Phase 2 also writes the blob inline (we already have the
        // bytes in memory). The resulting `CaptureStaging` is shipped
        // back across the spawn_blocking boundary and queued via
        // `mark_dirty_with_staging`, so `request_snapshot` can build
        // each `file_snapshot` row without touching disk or hashing
        // again.
        let queued = tokio::task::spawn_blocking(move || -> Vec<(PathBuf, CaptureStaging)> {
            use rayon::prelude::*;

            // Git baseline: HEAD tree OIDs + the git index's cached stat,
            // so phase 1 can decide "is this committed file still
            // byte-clean?" from the stat it already takes — no extra
            // status/stat pass. Clean files are backed by the git odb
            // (`storage = 'git'`) instead of being read + hashed + copied,
            // so a clean checkout of a large repo writes almost no blobs.
            // Built once (in-memory tree walk + one index read); empty
            // when not a git repo.
            let baseline_started = Instant::now();
            let clean_baseline = vcs.clean_baseline(&project_dir);
            info!(
                clean_candidates = clean_baseline.candidates(),
                baseline_ms = baseline_started.elapsed().as_millis() as u64,
                "snapshot startup sweep: git baseline ready",
            );

            // Phase 1 (sequential): walk, stat each file, decide
            // which paths fall through to read+hash. Outputs:
            //   - `staged`: oversize-new (already known) +
            //     reverse-deletions (path missing on disk). No
            //     read needed — staging built from stat only.
            //   - `needs_hash`: paths whose (size, mtime) didn't
            //     match the stored stat — fall through to phase 2.
            // One file handed to phase 2, which decides per item (in
            // parallel) between a git-back (clean vs HEAD) and a
            // read+hash+blob. `mtime` is full-precision for the git
            // stat-shortcut; `mtime_ms` feeds the stored row.
            struct Pending {
                path: PathBuf,
                size: i64,
                mtime_ms: Option<i64>,
                mtime: Option<(i64, u32)>,
                prior_hash: Option<String>,
                /// The prior row's content identity, when known.
                prior_content: Option<String>,
                prior_storage: Option<SnapshotStorage>,
            }
            let mut staged: Vec<(PathBuf, CaptureStaging)> = Vec::new();
            let mut needs_hash: Vec<Pending> = Vec::new();
            let mut files_seen: u64 = 0;
            let mut shortcircuit_hits: u64 = 0;
            let mut oversize_new: u64 = 0;
            let phase1_started = Instant::now();
            // What the walk couldn't read (not one that is gone): what is
            // recorded under it isn't missing, only unseen.
            let mut unreadable: Vec<String> = Vec::new();
            for entry in walkdir::WalkDir::new(&walk_from)
                .into_iter()
                .filter_entry(|e| {
                    // A folder its parent lists under another spelling
                    // (a case-only rename) is gone: nothing under it is
                    // walked, so what was recorded there is deleted.
                    if e.depth() == 0 {
                        return under_listed;
                    }
                    let rel = e.path().strip_prefix(&project_dir).unwrap_or(e.path());
                    !filter.ignore(rel, e.file_type().is_dir())
                })
                .filter_map(|entry| match entry {
                    Ok(entry) => Some(entry),
                    Err(e) => {
                        let gone = e
                            .io_error()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound);
                        match (gone, e.path()) {
                            (true, _) => {}
                            (false, Some(path)) => {
                                debug!(?path, error = %e, "snapshot sweep: couldn't read");
                                let rel = path.strip_prefix(&project_dir).unwrap_or(path);
                                unreadable.push(rel.to_string_lossy().into_owned());
                            }
                            // A folder's listing failed part way: which
                            // folder walkdir doesn't say, so nothing
                            // unseen is taken for deleted.
                            (false, None) => {
                                debug!(error = %e, "snapshot sweep: a listing failed");
                                unreadable.push(String::new());
                            }
                        }
                        None
                    }
                })
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                files_seen += 1;
                let rel = entry
                    .path()
                    .strip_prefix(&project_dir)
                    .unwrap_or(entry.path())
                    .to_string_lossy()
                    .into_owned();
                let prior = latest.remove(&rel);
                let metadata = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                let size = metadata.len() as i64;
                let mtime_ms = mtime_to_unix_ms(&metadata);
                // Full-precision mtime for the git stat-shortcut (the ms
                // form above loses the nanoseconds git compares against).
                let mtime_secnsec = metadata.modified().ok().and_then(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
                });
                // Fast equality check: when both size and mtime
                // match (and we have an mtime to compare against —
                // pre-V15 rows have None), the file hasn't been
                // touched since the last capture. Skip read+hash.
                if let Some(p) = prior.as_ref() {
                    if let (Some(prior_mtime), Some(cur_mtime)) = (p.mtime_ms, mtime_ms) {
                        // One too large to keep then may fit now.
                        let fits_now = p.storage.is_oversize() && size as u64 <= max_bytes;
                        if p.size_bytes == size && prior_mtime == cur_mtime && !fits_now {
                            shortcircuit_hits += 1;
                            continue;
                        }
                    }
                }
                // Oversize files are tracked by metadata-only rows, so we
                // can't hash-compare. One still too large with the same size+mtime was
                // short-circuited above, so any file reaching here changed:
                // new, grown past the cap from a normal row, recreated over
                // a tombstone, or an oversize file touched.
                if size as u64 > max_bytes {
                    {
                        oversize_new += 1;
                        staged.push((
                            entry.path().to_path_buf(),
                            CaptureStaging {
                                size_bytes: size,
                                mtime_ms,
                                blob_hash: None,
                                storage: SnapshotStorage::Oversize,
                                content_hash: None,
                            },
                        ));
                    }
                    continue;
                }
                // Defer the git-back-vs-read decision to phase 2 so the
                // 19k-file fan-out stays parallel (doing it here, in the
                // sequential walk, regressed phase 1 badly).
                needs_hash.push(Pending {
                    path: entry.path().to_path_buf(),
                    size,
                    mtime_ms,
                    mtime: mtime_secnsec,
                    prior_content: prior.as_ref().and_then(|s| s.content_hash.clone()),
                    prior_storage: prior.as_ref().map(|s| s.storage),
                    prior_hash: prior.and_then(|s| s.blob_hash),
                });
            }
            let phase1_ms = phase1_started.elapsed().as_millis() as u64;
            let needs_hash_count = needs_hash.len() as u64;
            info!(
                files_seen,
                shortcircuit_hits,
                oversize_new,
                needs_hash = needs_hash_count,
                phase1_ms,
                "snapshot startup sweep: phase 1 (walk + stat) done",
            );

            // Phase 2 (parallel): read + hash + write-blob the
            // fall-through set across the rayon pool. Each worker
            // is independent — we only emit a staging entry when
            // the new hash differs from the stored one (or there
            // was no stored hash). `BlobStore::write` short-circuits
            // when the content-addressed blob is already on disk,
            // so re-runs are cheap.
            let bytes_read = AtomicU64::new(0);
            let blobs_written = AtomicU64::new(0);
            let git_backed = AtomicU64::new(0);
            let phase2_started = Instant::now();
            let run_phase2 = || -> Vec<(PathBuf, CaptureStaging)> {
                needs_hash
                    .into_par_iter()
                    .filter_map(|p| {
                        let Pending {
                            path,
                            size,
                            mtime_ms,
                            mtime,
                            prior_hash,
                            prior_content,
                            prior_storage,
                        } = p;
                        // Git-sourced baseline: a committed file still
                        // byte-clean vs HEAD (judged from the walk's stat —
                        // no read) is recorded by its HEAD blob OID, which
                        // lives in the git odb. Decided here so the 19k-file
                        // fan-out stays parallel.
                        let rel = path
                            .strip_prefix(&project_dir)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .into_owned();
                        // A stream that holds only what it touched has no
                        // history of this file, and nothing changed. A row
                        // now would be every file in the tree "added".
                        if sparse
                            && prior_storage.is_none()
                            && mtime
                                .is_some_and(|mt| clean_baseline.unmodified(&rel, size as u64, mt))
                        {
                            return None;
                        }
                        let clean_oid = mtime.and_then(|mt| {
                            clean_baseline
                                .clean_object(&rel, size as u64, mt)
                                .map(|id| id.0)
                        });
                        if let Some(oid) = clean_oid {
                            // Prior row already at this OID → unchanged.
                            if prior_hash.as_deref() == Some(oid.as_str()) {
                                return None;
                            }
                            // The prior row is in the other identity space
                            // (an xxh3): compare content, not addresses.
                            // Clean means the disk bytes ARE the
                            // HEAD blob, so hash the file; equal bytes are
                            // not a change. A fresh path (no prior) is
                            // still recorded without a read.
                            let content_hash = match &prior_content {
                                Some(prior) => {
                                    let bytes = std::fs::read(&path).ok()?;
                                    bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                                    let h = BlobStore::hash(&bytes);
                                    if &h == prior {
                                        return None;
                                    }
                                    Some(h)
                                }
                                None => None,
                            };
                            git_backed.fetch_add(1, Ordering::Relaxed);
                            return Some((
                                path,
                                CaptureStaging {
                                    size_bytes: size,
                                    mtime_ms,
                                    blob_hash: Some(oid),
                                    storage: SnapshotStorage::Git,
                                    content_hash,
                                },
                            ));
                        }
                        // Genuinely dirty/new → read + hash + blob.
                        let bytes = std::fs::read(&path).ok()?;
                        bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        // Git's stat couldn't vouch for it, as for every file
                        // of a fresh worktree. With no history here, the same
                        // bytes as HEAD are no change either.
                        if sparse && prior_storage.is_none() {
                            let head = clean_baseline.head_object(&rel);
                            if head.is_some_and(|head| {
                                head == objects.id_of(&bytes) || clean_baseline.stores_as_head(&rel)
                            }) {
                                return None;
                            }
                        }
                        let hash = BlobStore::hash(&bytes);
                        let prior = prior_storage
                            .as_ref()
                            .map(|st| (st, prior_content.as_deref(), prior_hash.as_deref()));
                        if same_content(prior, &hash, &bytes, &*objects) {
                            return None;
                        }
                        // Persist the blob now — we already have the
                        // bytes in memory. The serial capture path
                        // would otherwise re-read the same bytes off
                        // disk a moment later.
                        // Hashes-only keeps no bytes: the row carries the
                        // identity and nothing is behind it.
                        if keep_bytes {
                            match blobs.write(&bytes) {
                                Ok(_) => {
                                    blobs_written.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    warn!(?path, error = %e, "snapshot sweep: blob write failed");
                                    return None;
                                }
                            }
                        }
                        Some((
                            path,
                            CaptureStaging {
                                size_bytes: size,
                                mtime_ms,
                                content_hash: (!keep_bytes).then(|| hash.clone()),
                                blob_hash: Some(hash),
                                storage: SnapshotStorage::Oxplow,
                            },
                        ))
                    })
                    .collect()
            };
            // Run the read+hash+blob fan-out on a capped pool so a large
            // worktree sweep leaves cores for the UI / agents instead of
            // pegging the machine (it's one-time background work).
            let hashed: Vec<(PathBuf, CaptureStaging)> = match sweep_thread_pool() {
                Some(pool) => pool.install(run_phase2),
                None => run_phase2(),
            };
            let phase2_ms = phase2_started.elapsed().as_millis() as u64;
            let phase2_bytes = bytes_read.load(Ordering::Relaxed);
            info!(
                rows = hashed.len() as u64,
                git_backed = git_backed.load(Ordering::Relaxed),
                blobs_written = blobs_written.load(Ordering::Relaxed),
                bytes_read = phase2_bytes,
                mb_read = phase2_bytes as f64 / 1_048_576.0,
                phase2_ms,
                throughput_mb_per_s = if phase2_ms == 0 {
                    0.0
                } else {
                    (phase2_bytes as f64 / 1_048_576.0) / (phase2_ms as f64 / 1000.0)
                },
                "snapshot startup sweep: phase 2 (parallel read+hash+blob) done",
            );
            staged.extend(hashed);

            // Any paths still in `latest` had a snapshot but no
            // file on disk now. Re-record deletions only for
            // those whose latest row wasn't already a deletion.
            latest.retain(|path, _| {
                !unreadable.iter().any(|u| {
                    u.is_empty()
                        || path == u
                        || path
                            .strip_prefix(u.as_str())
                            .is_some_and(|r| r.starts_with('/'))
                })
            });
            for (path, stat) in latest {
                if !stat.storage.is_deleted() {
                    staged.push((
                        project_dir.join(path),
                        CaptureStaging {
                            size_bytes: 0,
                            mtime_ms: None,
                            blob_hash: None,
                            storage: SnapshotStorage::Deleted,
                            content_hash: None,
                        },
                    ));
                }
            }
            staged
        })
        .await?;

        let count = queued.len();
        self.stage_swept(queued, head_seen);
        info!(
            queued = count,
            elapsed_ms = sweep_started.elapsed().as_millis() as u64,
            "snapshot startup sweep: done",
        );
        Ok(count)
    }

    /// Take a snapshot: drain the dirty set, capture what changed, and
    /// record the take (`SqliteSnapshotStore::record_take`: the snapshot,
    /// its rows, a `snapshot_op` and `snapshot.taken`, in one
    /// transaction). Drains first so fs-events landing during the capture
    /// accumulate for the next take rather than being lost or captured
    /// twice.
    ///
    /// Returns the **`snapshot.id`** the worktree is at after the take: a
    /// new one when something changed, else the current one (the op still
    /// records that this take happened). `None` only for a stream with no
    /// snapshot yet and nothing to record.
    ///
    /// Takes are serialized; each caller records its own op, so two
    /// threads ending turns on one worktree get two ops (usually on the
    /// same snapshot).
    pub async fn request_snapshot(
        &self,
        req: impl Into<TakeRequest>,
    ) -> Result<Option<i64>, Box<dyn std::error::Error + Send + Sync>> {
        // A take the pipeline starts itself: none while idle.
        if self.is_idle() {
            return Ok(None);
        }
        self.request_take(req)
            .await
            .map(|o| o.map(|o| o.snapshot_id))
    }

    /// The take a built-in's mark asks for, answering with the whole
    /// outcome: the snapshot, its parent, whether nothing changed, the
    /// files recorded and whether the take ran over its budget. It takes
    /// even while idle: only the active implementation marks.
    pub async fn request_take(
        &self,
        req: impl Into<TakeRequest>,
    ) -> Result<Option<TakeOutcome>, Box<dyn std::error::Error + Send + Sync>> {
        let req = req.into();
        // The clock starts before the lock: waiting behind another take
        // counts against this one's budget.
        let started = Instant::now();
        self.sync_head(false).await;
        self.predrain().await;
        let _serialized = self.inner.take_lock.lock().await;
        self.capture_inner(req, started).await
    }

    /// Let in-flight events reach the dirty set. Without this, an edit that
    /// landed on disk just before a take hasn't propagated yet and the take
    /// misses it. A marker says exactly when they have ([`Self::wait_for_marker`]);
    /// `DEFAULT_PREDRAIN_DELAY` is the wait with no watch. Done BEFORE taking the
    /// lock, so queued takes wait for it in parallel rather than one after
    /// another.
    async fn predrain(&self) {
        // With no watch to ask, a fixed wait is all there is.
        if !self.wait_for_marker().await {
            let predrain = self.inner.predrain_delay;
            if !predrain.is_zero() {
                tokio::time::sleep(predrain).await;
            }
        }
        // What the watch could not cover (the OS's limit on watches) told no
        // one of its changes: look. Slower, and correct.
        let uncovered = self
            .inner
            .uncovered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list();
        for dir in uncovered {
            let under = self.relative_dir(&dir);
            if let Err(e) = self.enqueue_tree_diff(&under).await {
                warn!(error = %e, ?dir, "snapshot capture: checking an unwatched directory failed");
            }
        }
    }

    /// Where the watch reports what it could not cover.
    fn set_uncovered(&self, uncovered: oxplow_fs_watch::Uncovered) {
        *self
            .inner
            .uncovered
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = uncovered;
    }

    /// Body of `request_snapshot`: drain → classify / read / hash /
    /// blob-write → [`Self::record`]. Runs under `take_lock`.
    async fn capture_inner(
        &self,
        req: TakeRequest,
        started: Instant,
    ) -> Result<Option<TakeOutcome>, Box<dyn std::error::Error + Send + Sync>> {
        // One policy for the whole take, read once.
        let policy = self.content_policy();
        let drained: Vec<(PathBuf, DirtyEntry)> = {
            let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
            set.drain().collect()
        };
        if drained.is_empty() {
            return self
                .record(req, Vec::new(), HashMap::new(), started, policy)
                .await;
        }
        // When the watcher heard each path change, kept for the rows.
        let changed: HashMap<String, (Timestamp, Timestamp)> = drained
            .iter()
            .filter_map(|(path, entry)| {
                entry
                    .changed
                    .map(|c| (rel_of(&self.inner.project_dir, path), c))
            })
            .collect();
        let capture_started = Instant::now();
        let drained_count = drained.len();
        // Split into:
        //   - staged   — short-circuit straight to a row.
        //   - unstaged — parallel stat / read / hash / blob.write.
        let mut staged_paths: Vec<(PathBuf, CaptureStaging)> = Vec::new();
        let mut unstaged_entries: Vec<(PathBuf, DirtyEntry)> = Vec::new();
        for (path, mut entry) in drained {
            // `take()` moves the staging out when present (leaving the
            // entry valid for the unstaged branch) — no unwrap needed.
            match entry.staging.take() {
                Some(staging) => staged_paths.push((path, staging)),
                None => unstaged_entries.push((path, entry)),
            }
        }
        let staged_count = staged_paths.len() as u64;
        let unstaged_count = unstaged_entries.len() as u64;
        // Settle classification + "have we seen this path before?" depend on
        // the current contents of `file_snapshot`, of only the paths this take
        // looks at: a take costs what changed, never the size of the tree or
        // its history.
        let looked_at: Vec<String> = unstaged_entries
            .iter()
            .map(|(path, _)| rel_of(&self.inner.project_dir, path))
            .collect();
        // Two spellings of one path in a take is a case-only rename: on a
        // case-insensitive volume both open, so only the one its folder
        // lists is there.
        let mut spellings: HashMap<String, usize> = HashMap::new();
        for rel in &looked_at {
            *spellings.entry(rel.to_lowercase()).or_default() += 1;
        }
        let case_renamed: HashSet<String> = looked_at
            .iter()
            .filter(|rel| spellings[&rel.to_lowercase()] > 1)
            .cloned()
            .collect();
        let latest = self
            .inner
            .store
            .latest_stat_for_paths(self.inner.stream_id, &looked_at)
            .await?;

        let project_dir = self.inner.project_dir.clone();
        let stream_id = self.inner.stream_id;
        let max_bytes = self.inner.max_file_bytes.get();
        let blobs = self.inner.blobs.clone();
        let keep_bytes = policy.keeps();
        let objects = self.inner.vcs.object_store(&project_dir);
        let settle = self.inner.settle_duration;
        let classify_now = Instant::now();

        // The rayon worker yields one of three outcomes per entry: a
        // row to insert, a deferral (re-queue for the next snapshot),
        // or a drop (silently ignore).
        enum Outcome {
            Row(FileSnapshot),
            Defer(PathBuf, DirtyEntry),
        }

        let (rows, deferred): (Vec<FileSnapshot>, Vec<(PathBuf, DirtyEntry)>) =
            tokio::task::spawn_blocking(move || {
                use rayon::prelude::*;

                let now = Timestamp::now();
                let mut rows: Vec<FileSnapshot> =
                    Vec::with_capacity(staged_paths.len() + unstaged_entries.len());

                // Staged: trivial — staging already carries everything
                // the row needs. The settle gate doesn't apply because
                // mark_dirty_with_staging anchors first_seen in the past.
                for (path, s) in staged_paths {
                    rows.push(FileSnapshot {
                        id: 0,
                        stream_id,
                        path: rel_of(&project_dir, &path),
                        blob_hash: s.blob_hash,
                        size_bytes: s.size_bytes,
                        captured_at: now,
                        storage: s.storage,
                        snapshot_id: None,
                        mtime_ms: s.mtime_ms,
                        content_hash: s.content_hash,
                    });
                }

                // Unstaged: classify per the truth table —
                //   exists, has prior        → capture content
                //   exists, no prior, fresh  → defer (settle gate)
                //   exists, no prior, aged   → capture content
                //   missing, has prior       → deletion row
                //   missing, no prior        → drop (transient temp)
                // A path that holds anything but a file (a folder, a link,
                // wherever it points) has no file: it is missing.
                let outcomes: Vec<Outcome> = unstaged_entries
                    .into_par_iter()
                    .filter_map(|(path, entry)| {
                        let rel = rel_of(&project_dir, &path);
                        let prior = latest.get(&rel);
                        let has_prior = prior.is_some();
                        let prior_gone = prior.is_none_or(|p| p.storage.is_deleted());
                        let metadata = match std::fs::symlink_metadata(&path) {
                            Ok(m) if !m.is_file() => None,
                            Ok(_) if case_renamed.contains(&rel)
                                && !spelled_as_listed(&project_dir, Path::new(&rel)) =>
                            {
                                None
                            }
                            Ok(m) => Some(m),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                            Err(e) => {
                                debug!(?path, error = %e, "snapshot capture: stat failed");
                                return None;
                            }
                        };
                        match (metadata, has_prior) {
                            (None, false) => None,
                            // Already a tombstone: nothing new to record.
                            (None, true) if prior_gone => None,
                            (None, true) => Some(Outcome::Row(FileSnapshot {
                                id: 0,
                                stream_id,
                                path: rel,
                                blob_hash: None,
                                size_bytes: 0,
                                captured_at: now,
                                storage: SnapshotStorage::Deleted,
                                snapshot_id: None,
                                mtime_ms: None,
                                content_hash: None,
                            })),
                            (Some(metadata), has_prior) => {
                                // Settle gate: only applies when this
                                // path has never been captured before.
                                // Established paths skip straight to
                                // capture.
                                let age = classify_now.saturating_duration_since(entry.first_seen);
                                if !has_prior && age < settle {
                                    return Some(Outcome::Defer(path, entry));
                                }
                                let size = metadata.len();
                                let mtime_ms = mtime_to_unix_ms(&metadata);
                                let oversize = size > max_bytes;
                                // Touched but not changed: same
                                // bytes as the path's latest row → no row.
                                // A too-big file compares by size + mtime.
                                if oversize
                                    && prior.is_some_and(|p| {
                                        p.storage.is_oversize()
                                            && p.size_bytes == size as i64
                                            && p.mtime_ms == mtime_ms
                                    })
                                {
                                    return None;
                                }
                                let blob_hash = if oversize {
                                    None
                                } else {
                                    match std::fs::read(&path) {
                                        Ok(bytes) => match BlobStore::hash(&bytes) {
                                            h if same_content(
                                                prior.map(|p| {
                                                    (
                                                        &p.storage,
                                                        p.content_hash.as_deref(),
                                                        p.blob_hash.as_deref(),
                                                    )
                                                }),
                                                &h,
                                                &bytes,
                                                &*objects,
                                            ) =>
                                            {
                                                return None;
                                            }
                                            h if !keep_bytes => Some(h),
                                            h => match blobs.write_hashed(&h, &bytes) {
                                                Ok(h) => Some(h),
                                                Err(e) => {
                                                    debug!(?path, error = %e, "snapshot capture: blob write failed");
                                                    return None;
                                                }
                                            },
                                        },
                                        Err(e) => {
                                            debug!(?path, error = %e, "snapshot capture: read failed");
                                            return None;
                                        }
                                    }
                                };
                                let content_hash = if keep_bytes { None } else { blob_hash.clone() };
                                Some(Outcome::Row(FileSnapshot {
                                    id: 0,
                                    stream_id,
                                    path: rel,
                                    blob_hash,
                                    size_bytes: size as i64,
                                    captured_at: now,
                                    storage: if oversize {
                                        SnapshotStorage::Oversize
                                    } else {
                                        SnapshotStorage::Oxplow
                                    },
                                    snapshot_id: None,
                                    mtime_ms,
                                    content_hash,
                                }))
                            }
                        }
                    })
                    .collect();
                let mut deferred: Vec<(PathBuf, DirtyEntry)> = Vec::new();
                for outcome in outcomes {
                    match outcome {
                        Outcome::Row(r) => rows.push(r),
                        Outcome::Defer(p, e) => deferred.push((p, e)),
                    }
                }
                (rows, deferred)
            })
            .await?;

        // Re-queue deferred entries so they're reconsidered on the
        // next drain. We deliberately don't spawn an auto-followup
        // `request_snapshot` here: doing so would create a recursive
        // Send-bound cycle on the anonymous Future types
        // (request_snapshot → capture_inner → tokio::spawn(...) →
        // request_snapshot). The quiet trigger re-arms for entries left
        // dirty (see `quiet_take`), and any other take — a turn end, a
        // run's mark, a git-refs change — picks them up too. Fresh-file
        // captures may land in a later snapshot than the one that
        // first observed them — a small latency cost for completely
        // suppressing transient-file rows.
        let deferred_count = deferred.len() as u64;
        if !deferred.is_empty() {
            let mut set = self.inner.dirty.lock().unwrap_or_else(|e| e.into_inner());
            for (path, entry) in deferred {
                set.entry(path).or_insert(entry);
            }
        }

        // The rayon worker left `snapshot_id = None` because the
        // snapshot_id wasn't known yet. We only create the snapshot
        // row once we know there's actually something to insert, so a
        // drain that resolves entirely to "defer" or "drop" doesn't
        // leak an empty snapshot.
        if rows.is_empty() {
            info!(
                drained = drained_count as u64,
                staged = staged_count,
                unstaged = unstaged_count,
                deferred = deferred_count,
                trigger = ?req.trigger,
                "snapshot request: nothing to capture (all deferred or dropped)",
            );
            return self
                .record(req, Vec::new(), HashMap::new(), started, policy)
                .await;
        }

        debug!(
            drained = drained_count as u64,
            staged = staged_count,
            unstaged = unstaged_count,
            deferred = deferred_count,
            capture_ms = capture_started.elapsed().as_millis() as u64,
            "snapshot request: rows assembled",
        );
        self.record(req, rows, changed, started, policy).await
    }

    /// Record a take with `rows` (possibly none): stamp the branch HEAD is
    /// on and, when the worktree is clean, its commit, then write
    /// everything in one transaction and announce it after commit.
    ///
    /// The git status is read here, after the drain, so any in-flight edit
    /// that made it into `rows` is reflected in "clean". It bypasses
    /// GitService's caches: we may be running on the same `VcsRefsChanged`
    /// event GitService is invalidating on.
    async fn record(
        &self,
        req: TakeRequest,
        rows: Vec<FileSnapshot>,
        changed: HashMap<String, (Timestamp, Timestamp)>,
        started: Instant,
        policy: ContentPolicy,
    ) -> Result<Option<TakeOutcome>, Box<dyn std::error::Error + Send + Sync>> {
        // A take with no rows records no new snapshot, so it needs no
        // branch or revision — skip the VCS probes (a status on a big repo
        // is most of an empty take's cost).
        let (branch, revision) = if rows.is_empty() {
            (None, None)
        } else {
            self.clean_head().await
        };
        // The git blob id of each oxplow-stored row's bytes, read back from
        // the blobs just written: what lets a commit's blob be compared with
        // a row without reading bytes later.
        let git_oids = if policy.keeps() {
            let blobs = self.inner.blobs.clone();
            let objects = self.inner.vcs.object_store(&self.inner.project_dir);
            let stored: Vec<(String, String)> = rows
                .iter()
                .filter(|r| r.storage == SnapshotStorage::Oxplow)
                .filter_map(|r| Some((r.path.clone(), r.blob_hash.clone()?)))
                .collect();
            tokio::task::spawn_blocking(move || {
                stored
                    .into_iter()
                    .filter_map(|(path, hash)| {
                        let bytes = blobs.read(&hash).ok()?;
                        Some((path, objects.id_of(&bytes).0))
                    })
                    .collect::<HashMap<_, _>>()
            })
            .await
            .unwrap_or_default()
        } else {
            HashMap::new()
        };
        let take = TakeRecord {
            stream_id: self.inner.stream_id,
            rows,
            trigger: req.trigger,
            thread_id: req.thread_id,
            turn_id: req.turn_id,
            branch,
            revision,
            elapsed_ms: started.elapsed().as_millis() as u64,
            budget_ms: req.budget.map(|b| b.as_millis() as u64),
            source: "system:snapshot_capture".into(),
            provider: req.provider.clone().or_else(|| {
                self.inner
                    .provider
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            }),
            contents: policy.keeps(),
            handle: None,
            changed_at: changed,
            git_oids,
        };
        let paths: Vec<String> = take.rows.iter().map(|r| r.path.clone()).collect();
        let heard = take.changed_at.clone();
        let outcome = match self.inner.store.record_take(take).await {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(None),
            Err(e) => {
                // The drained paths go back in the dirty set, so the next
                // take records them rather than losing the edits.
                for path in paths {
                    let times = heard.get(&path).copied();
                    let full = self.inner.project_dir.join(&path);
                    match times {
                        Some(times) => self.mark_dirty_changed(full, WatchEventKind::Other, times),
                        None => self.mark_dirty(full, WatchEventKind::Other),
                    }
                }
                return Err(e.into());
            }
        };
        if outcome.over_budget {
            warn!(
                snapshot_id = outcome.snapshot_id,
                trigger = ?req.trigger,
                elapsed_ms = started.elapsed().as_millis() as u64,
                budget_ms = req.budget.map(|b| b.as_millis() as u64),
                "snapshot take ran over its budget",
            );
        }
        info!(
            snapshot_id = outcome.snapshot_id,
            op = ?outcome.op_seq,
            unchanged = outcome.unchanged,
            files = outcome.file_count,
            trigger = ?req.trigger,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "snapshot take recorded",
        );
        Ok(Some(outcome))
    }
}

/// The revision a clean take is stamped with: the head, but only when it
/// was the same before and after the status check found the tree clean.
fn clean_revision<'a>(
    before: Option<&'a str>,
    clean: bool,
    after: Option<&'a str>,
) -> Option<&'a str> {
    before.filter(|b| clean && after == Some(*b))
}

#[cfg(test)]
mod tests {

    /// a snapshot is stamped with the head only when the head
    /// read before the status check and the one after it agree — a commit
    /// in between leaves it unstamped rather than stamped wrong.
    #[test]
    fn a_revision_is_stamped_only_when_the_head_held_still() {
        use super::clean_revision;
        assert_eq!(clean_revision(Some("A"), true, Some("A")), Some("A"));
        assert_eq!(
            clean_revision(Some("A"), true, Some("B")),
            None,
            "committed in between"
        );
        assert_eq!(clean_revision(Some("A"), false, Some("A")), None, "dirty");
        assert_eq!(clean_revision(None, true, None), None, "no commit yet");
    }
    use super::*;
    use oxplow_db::Database;
    use tempfile::tempdir;

    const TEST_STREAM: StreamId = StreamId::new(1);

    async fn seed_stream(db: &Database) {
        use oxplow_domain::stores::StreamStore;
        let streams = oxplow_db::SqliteStreamStore::new(db.clone());
        streams
            .upsert(&oxplow_domain::Stream {
                id: TEST_STREAM,
                kind: oxplow_domain::StreamKind::Primary,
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

    async fn svc_for(
        project: &std::path::Path,
    ) -> (SnapshotCaptureService, Arc<SqliteSnapshotStore>) {
        let (svc, store, _db) = svc_with_db(project).await;
        (svc, store)
    }

    async fn svc_with_db(
        project: &std::path::Path,
    ) -> (SnapshotCaptureService, Arc<SqliteSnapshotStore>, Database) {
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db.clone()));
        let blobs = BlobStore::new(project.join(".oxplow/snapshots"));
        // Tests bypass the settle gate so they observe immediate
        // captures; the gate is independently tested elsewhere.
        let svc = SnapshotCaptureService::new(
            store.clone(),
            blobs,
            project.to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::ZERO)
        .with_predrain_delay(Duration::ZERO);
        (svc, store, db)
    }

    /// `(path, first_changed_at, last_changed_at)` of every captured row.
    async fn change_times(db: &Database) -> Vec<(String, Option<Timestamp>, Option<Timestamp>)> {
        db.read(|conn| {
            let bad = |e: rusqlite::Error| oxplow_domain::DomainError::Invalid(e.to_string());
            let mut stmt = conn
                .prepare(
                    "SELECT path, first_changed_at, last_changed_at FROM file_snapshot ORDER BY path",
                )
                .map_err(bad)?;
            let rows = stmt
                .query_map([], |r| {
                    let at = |i: usize| -> rusqlite::Result<Option<Timestamp>> {
                        Ok(r.get::<_, Option<String>>(i)?
                            .map(|t: String| Timestamp::parse(&t).unwrap()))
                    };
                    Ok((r.get::<_, String>(0)?, at(1)?, at(2)?))
                })
                .map_err(bad)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(bad)
        })
        .await
        .unwrap()
    }

    /// Two files the watcher heard changing apart, captured in one take, carry
    /// their own times (first and last report); the take's own time is no
    /// stand-in for them.
    #[tokio::test]
    async fn two_files_changed_apart_and_taken_together_carry_their_own_times() {
        let project = tempdir().unwrap();
        let (svc, _store, db) = svc_with_db(project.path()).await;
        let a = project.path().join("a.txt");
        let b = project.path().join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        tokio::time::sleep(Duration::from_millis(400)).await;
        svc.mark_dirty(b.clone(), WatchEventKind::Other);
        tokio::time::sleep(Duration::from_millis(400)).await;
        // `a` is heard again after `b`.
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let times = change_times(&db).await;
        let [(pa, a_first, a_last), (pb, b_first, b_last)] = &times[..] else {
            panic!("{times:?}");
        };
        assert_eq!((pa.as_str(), pb.as_str()), ("a.txt", "b.txt"));
        let ms = |t: &Option<Timestamp>| t.expect("heard by the watcher").unix_ms();
        assert!(ms(b_first) - ms(a_first) >= 350, "{times:?}");
        assert_eq!(ms(b_first), ms(b_last), "b was heard once");
        assert!(ms(a_last) - ms(a_first) >= 750, "{times:?}");
        assert!(ms(a_last) > ms(b_last), "{times:?}");
    }

    /// A change no one heard (the startup sweep found it) is known only to
    /// lie between two takes: no time.
    #[tokio::test]
    async fn a_file_the_startup_sweep_found_carries_no_change_time() {
        let project = tempdir().unwrap();
        let (svc, _store, db) = svc_with_db(project.path()).await;
        std::fs::write(project.path().join("swept.txt"), "x").unwrap();
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let times = change_times(&db).await;
        assert_eq!(times.len(), 1, "{times:?}");
        assert_eq!((times[0].1, times[0].2), (None, None));
    }

    /// Init a git repo at `dir` and commit `files` so they're clean
    /// tracked content (eligible for git-backed snapshot storage).
    fn init_git_repo_with(dir: &std::path::Path, files: &[(&str, &str)]) {
        let repo = git2::Repository::init(dir).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@e.com").unwrap();
        let mut idx = repo.index().unwrap();
        // Backdate each file to a fixed whole-second time in the past *before*
        // `add_path`, so the index entry caches that mtime while the `.git/index`
        // we write below lands at "now". Without this, `GitCleanBaseline`'s
        // racy-clean rule (file mtime >= index mtime ⇒ untrusted) trips when the
        // write+commit collapse into one filesystem tick — which the capture
        // sweep then resolves to oxplow storage instead of git, making the
        // git-backing assertion pass on macOS but flake on Linux CI. A whole
        // second (zero nanos) also dodges any sub-second mtime truncation.
        let past = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        for (p, c) in files {
            let full = dir.join(p);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&full, c).unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&full)
                .unwrap()
                .set_modified(past)
                .unwrap();
            idx.add_path(std::path::Path::new(p)).unwrap();
        }
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = repo.signature().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
    }

    /// git stores an LFS file or a CRLF text as other bytes than the disk's.
    /// History holds the disk's, so a restore brings the file back, not its
    /// pointer; a stream that records only what it touched records neither.
    #[tokio::test]
    async fn a_sweep_records_a_converted_file_by_its_bytes_on_disk() {
        let project = tempdir().unwrap();
        init_git_repo_with(
            project.path(),
            &[
                (".gitattributes", "*.win text eol=crlf\n"),
                ("a.win", "one\r\ntwo\r\n"),
            ],
        );
        let (svc, store) = svc_for(project.path()).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let rows = store.list_for_path("a.win").await.unwrap();
        assert_eq!(rows.len(), 1);
        let hash = rows[0].blob_hash.clone().unwrap();
        let bytes = svc.content().read(rows[0].storage, &hash).unwrap();
        assert_eq!(bytes, b"one\r\ntwo\r\n");

        let (svc, store) = sparse_svc_for(project.path()).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(store.list_for_path("a.win").await.unwrap().is_empty());

        // Written again as it was, its stat says nothing: what git would
        // store of it still does. Edited, it is a change.
        std::fs::write(project.path().join("a.win"), "one\r\ntwo\r\n").unwrap();
        let (svc, store) = sparse_svc_for(project.path()).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(store.list_for_path("a.win").await.unwrap().is_empty());
        std::fs::write(project.path().join("a.win"), "one\r\nthree\r\n").unwrap();
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(store.list_for_path("a.win").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn startup_sweep_git_backs_clean_tracked_files() {
        let project = tempdir().unwrap();
        init_git_repo_with(project.path(), &[("tracked.txt", "hello world\n")]);
        // An untracked, uncommitted file — must take the oxplow path.
        std::fs::write(project.path().join("dirty.txt"), "scratch").unwrap();

        let (svc, store) = svc_for(project.path()).await;
        let queued = svc.enqueue_startup_diff().await.unwrap();
        assert!(queued >= 2, "both files should queue, got {queued}");
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        // Clean tracked file → git-backed: blob_hash is the HEAD OID and
        // NO blob was copied into the oxplow store.
        let tracked = store.list_for_path("tracked.txt").await.unwrap();
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].storage, SnapshotStorage::Git);
        let oid = tracked[0].blob_hash.clone().unwrap();
        let content = svc.content();
        assert_eq!(
            oid,
            content.objects().id_of(b"hello world\n").0,
            "blob_hash must be the object id"
        );
        assert!(
            !svc.inner.blobs.has(&oid),
            "git-backed file must not write a blob",
        );
        // And it reads back through the seam from the object store.
        let bytes = content.read(SnapshotStorage::Git, &oid).unwrap();
        assert_eq!(bytes, b"hello world\n");

        // Untracked file → oxplow-backed with a real blob on disk.
        let dirty = store.list_for_path("dirty.txt").await.unwrap();
        assert_eq!(dirty.len(), 1);
        assert_eq!(dirty[0].storage, SnapshotStorage::Oxplow);
        assert!(svc.inner.blobs.has(dirty[0].blob_hash.as_ref().unwrap()));
    }

    /// A service as a worktree stream's is: its history holds only what it
    /// touched.
    async fn sparse_svc_for(
        project: &std::path::Path,
    ) -> (SnapshotCaptureService, Arc<SqliteSnapshotStore>) {
        let (svc, store) = svc_for(project).await;
        (svc.with_sparse_history(true), store)
    }

    /// A worktree stream has no row for a file it never touched. A rescan of
    /// its root must not record them all as new: a running turn would see
    /// thousands of files added.
    #[tokio::test]
    async fn a_rescan_of_a_sparse_stream_records_no_clean_file_it_has_no_history_for() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(root, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
        let (svc, store) = sparse_svc_for(root).await;
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: Vec::new(),
            rescans: vec![root.to_path_buf()],
        })
        .await;
        assert!(
            svc.inner.dirty.lock().unwrap().is_empty(),
            "nothing changed, so nothing is queued"
        );
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        assert!(store
            .latest_stat_per_path(TEST_STREAM)
            .await
            .unwrap()
            .is_empty());
    }

    /// What really changed while no one watched is recorded: an edit of a
    /// tracked file with no history, and a new file. A clean neighbour isn't.
    #[tokio::test]
    async fn a_sparse_sweep_records_an_offline_edit_and_an_untracked_file() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(root, &[("edited.txt", "old\n"), ("clean.txt", "c\n")]);
        std::fs::write(root.join("edited.txt"), "changed while off\n").unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        let (svc, store) = sparse_svc_for(root).await;
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 2);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let latest = store.latest_stat_per_path(TEST_STREAM).await.unwrap();
        assert_eq!(latest["edited.txt"].storage, SnapshotStorage::Oxplow);
        assert_eq!(latest["new.txt"].storage, SnapshotStorage::Oxplow);
        assert!(!latest.contains_key("clean.txt"), "{:?}", latest.keys());
    }

    /// A file with history is followed as ever: going back to clean is a
    /// change, and so is going away.
    #[tokio::test]
    async fn a_file_with_history_going_clean_is_still_recorded() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(root, &[("a.txt", "committed\n"), ("gone.txt", "g\n")]);
        std::fs::write(root.join("a.txt"), "edited\n").unwrap();
        std::fs::write(root.join("gone.txt"), "edited too\n").unwrap();
        let (svc, store) = sparse_svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        // Back to what's committed, as git's stat would see it: written well
        // before the index, or git can't vouch for it in this same second.
        std::fs::write(root.join("a.txt"), "committed\n").unwrap();
        let earlier = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::options()
            .write(true)
            .open(root.join("a.txt"))
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        let repo = git2::Repository::open(root).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("a.txt")).unwrap();
        index.write().unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();

        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 2);
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(TEST_STREAM).await.unwrap();
        assert_eq!(latest["a.txt"].storage, SnapshotStorage::Git, "clean again");
        assert!(latest["gone.txt"].storage.is_deleted());
    }

    /// A worktree stream's HEAD part counts as a file's history: deleting a
    /// file it never edited records a tombstone (or its tree would still
    /// have it), even in a take whose log tree equals its parent's; touching
    /// one without changing it records nothing.
    #[tokio::test]
    async fn a_sparse_stream_records_deleting_a_file_it_has_from_head() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(root, &[("gone.txt", "g\n"), ("kept.txt", "k\n")]);
        let (svc, store) = sparse_svc_for(root).await;
        let repo = git2::Repository::open(root).unwrap();
        let tree = repo.head().unwrap().peel_to_tree().unwrap();
        let oid = |p: &str| {
            tree.get_path(std::path::Path::new(p))
                .unwrap()
                .id()
                .to_string()
        };
        store
            .set_head_tree(
                TEST_STREAM,
                "c1".into(),
                vec![
                    (
                        "gone.txt".into(),
                        Some((oid("gone.txt"), Some(BlobStore::hash(b"g\n")))),
                    ),
                    (
                        "kept.txt".into(),
                        Some((oid("kept.txt"), Some(BlobStore::hash(b"k\n")))),
                    ),
                ],
                vec![],
            )
            .await
            .unwrap();
        // An earlier take, so the deleting one has a parent to equal.
        std::fs::write(root.join("new.txt"), "n\n").unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![(
                root.join("new.txt"),
                oxplow_fs_watch::WatchEventKind::Created,
            )],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        assert!(
            store.latest_stat_per_path(TEST_STREAM).await.unwrap()["new.txt"]
                .content_hash
                .is_some()
        );
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::write(root.join("kept.txt"), "k\n").unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![
                (
                    root.join("gone.txt"),
                    oxplow_fs_watch::WatchEventKind::Removed,
                ),
                (
                    root.join("kept.txt"),
                    oxplow_fs_watch::WatchEventKind::Modified,
                ),
            ],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(TEST_STREAM).await.unwrap();
        assert!(latest["gone.txt"].storage.is_deleted(), "{latest:?}");
        assert_eq!(latest["kept.txt"].storage, SnapshotStorage::Git, "HEAD's");
        let rows = store.list_for_path("kept.txt").await.unwrap();
        assert!(
            rows.is_empty(),
            "an unchanged touch records nothing: {rows:?}"
        );
    }

    /// A file git's stat can't vouch for (written in the same second as the
    /// index, as all of a fresh worktree's are; or rewritten with the same bytes)
    /// is compared with HEAD before it counts as a change.
    #[tokio::test]
    async fn a_sparse_sweep_records_nothing_for_the_same_bytes_as_head() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(
            root,
            &[("rewritten.txt", "same\n"), ("edited.txt", "old\n")],
        );
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(root.join("rewritten.txt"), "same\n").unwrap();
        std::fs::write(root.join("edited.txt"), "new\n").unwrap();
        let (svc, store) = sparse_svc_for(root).await;
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 1);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let latest = store.latest_stat_per_path(TEST_STREAM).await.unwrap();
        assert!(!latest.contains_key("rewritten.txt"), "{:?}", latest.keys());
        assert!(latest.contains_key("edited.txt"));
    }

    /// The primary stream keeps its whole baseline.
    #[tokio::test]
    async fn a_stream_with_whole_history_still_records_clean_files() {
        let project = tempdir().unwrap();
        let root = project.path();
        init_git_repo_with(root, &[("a.txt", "a\n")]);
        let (svc, store) = svc_for(root).await;
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 1);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let latest = store.latest_stat_per_path(TEST_STREAM).await.unwrap();
        assert_eq!(latest["a.txt"].storage, SnapshotStorage::Git);
    }

    #[tokio::test]
    async fn a_committed_file_already_captured_as_oxplow_is_not_recorded_again() {
        // . The file was captured dirty (an oxplow row, xxh3), then
        // committed and touched: its stat changed, it is clean vs HEAD, and
        // its HEAD OID differs from the prior row's address — but the bytes
        // are the same, so the sweep must record nothing.
        let project = tempdir().unwrap();
        let path = project.path().join("note.txt");
        std::fs::write(&path, "same bytes\n").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(path.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let first = store.list_for_path("note.txt").await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].storage, SnapshotStorage::Oxplow);

        init_git_repo_with(project.path(), &[("note.txt", "same bytes\n")]);
        let queued = svc.enqueue_startup_diff().await.unwrap();
        assert_eq!(
            queued, 0,
            "same content in the other address space is not a change"
        );

        // A real edit still shows up.
        std::fs::write(&path, "new bytes\n").unwrap();
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn rewriting_a_git_backed_file_with_the_same_bytes_writes_no_row() {
        // after the boot sweep most files are git-backed with no
        // content hash yet; a formatter or `touch` must not read as a change.
        let project = tempdir().unwrap();
        init_git_repo_with(project.path(), &[("lib.rs", "fn a() {}\n")]);
        let (svc, store) = svc_for(project.path()).await;
        svc.enqueue_startup_diff().await.unwrap();
        let base = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        let rows = store.list_for_path("lib.rs").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].storage, SnapshotStorage::Git);

        let path = project.path().join("lib.rs");
        std::fs::write(&path, "fn a() {}\n").unwrap();
        svc.mark_dirty(path.clone(), WatchEventKind::Other);
        let again = svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        assert_eq!(again, Some(base));
        assert_eq!(store.list_for_path("lib.rs").await.unwrap().len(), 1);

        // A real edit is still a change.
        std::fs::write(&path, "fn b() {}\n").unwrap();
        svc.mark_dirty(path.clone(), WatchEventKind::Other);
        let edited = svc
            .request_snapshot(SnapshotTrigger::Quiet)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(edited, base);
        assert_eq!(store.list_for_path("lib.rs").await.unwrap().len(), 2);
    }

    /// While a snapshot provider process is active the pipeline takes
    /// nothing of its own (the sweep, the quiet and git-refs takes): its
    /// takes would interleave snapshots the provider never marked. The
    /// watcher keeps the dirty set, so the first take after it captures
    /// again records what changed meanwhile.
    #[tokio::test]
    async fn an_idle_pipeline_takes_nothing_of_its_own_and_keeps_what_changed() {
        let project = tempdir().unwrap();
        init_git_repo_with(project.path(), &[("lib.rs", "fn a() {}\n")]);
        let (svc, store) = svc_for(project.path()).await;
        svc.set_idle(true);
        let path = project.path().join("new.rs");
        std::fs::write(&path, "fn n() {}\n").unwrap();
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 0);
        svc.mark_dirty(path.clone(), WatchEventKind::Other);
        assert_eq!(
            svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap(),
            None
        );
        assert_eq!(svc.request_snapshot_for_git_refs().await.unwrap(), None);
        assert!(store
            .list_ops(svc.stream_id().to_owned(), 5)
            .await
            .unwrap()
            .is_empty());

        svc.set_idle(false);
        let taken = svc
            .request_snapshot(SnapshotTrigger::Quiet)
            .await
            .unwrap()
            .unwrap();
        let tree = store.tree_at(taken).await.unwrap();
        assert!(tree.contains_key("new.rs"), "{:?}", tree.keys());
    }

    #[tokio::test]
    async fn the_sweep_records_a_file_that_grew_past_the_cap() {
        let project = tempdir().unwrap();
        let path = project.path().join("data.bin");
        std::fs::write(&path, "small").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        std::fs::write(&path, vec![b'x'; 1_100_000]).unwrap();
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 1);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let rows = store.list_for_path("data.bin").await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].storage, SnapshotStorage::Oversize, "{rows:?}");
    }

    #[tokio::test]
    async fn a_failed_take_puts_its_paths_back_in_the_dirty_set() {
        let project = tempdir().unwrap();
        let a = project.path().join("a.txt");
        std::fs::write(&a, "one").unwrap();
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        // A stream with no row: the take's snapshot insert fails its FK.
        let svc = SnapshotCaptureService::new(
            store,
            BlobStore::new(project.path().join(".oxplow/snapshots")),
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            StreamId::new(999),
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::ZERO)
        .with_predrain_delay(Duration::ZERO);
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        assert!(svc.request_snapshot(SnapshotTrigger::Manual).await.is_err());
        assert!(
            svc.inner.dirty.lock().unwrap().contains_key(&a),
            "the edit must be retried by the next take, not lost"
        );
    }

    #[tokio::test]
    async fn the_quiet_trigger_runs_once_per_service() {
        let project = tempdir().unwrap();
        let (svc, _store) = svc_for(project.path()).await;
        let first = svc.spawn_quiet_trigger();
        let second = svc.spawn_quiet_trigger();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(second.is_finished(), "a second trigger must not start");
        assert!(!first.is_finished());
        svc.shutdown();
        tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .expect("the trigger stops on shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn touching_a_file_without_changing_it_writes_no_row() {
        let project = tempdir().unwrap();
        let a = project.path().join("a.txt");
        let b = project.path().join("b.txt");
        std::fs::write(&a, "one").unwrap();
        std::fs::write(&b, "two").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.mark_dirty(b.clone(), WatchEventKind::Other);
        let first = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();

        // Rewrite a with the same bytes, change b: only b gets a row.
        std::fs::write(&a, "one").unwrap();
        std::fs::write(&b, "TWO").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.mark_dirty(b.clone(), WatchEventKind::Other);
        let second = svc
            .request_snapshot(SnapshotTrigger::Manual)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 1);
        assert_eq!(store.list_for_path("b.txt").await.unwrap().len(), 2);

        // Only a touch: nothing to record, the latest snapshot stands.
        std::fs::write(&a, "one").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        let third = svc.request_snapshot(SnapshotTrigger::Manual).await.unwrap();
        assert_eq!(third, Some(second));

        // Every capture records its tree identity.
        let listed = store
            .list_snapshots_for_stream(TEST_STREAM, 10)
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed
            .iter()
            .all(|s| s.tree_hash.as_ref().is_some_and(|h| h.len() == 32)));
        assert_ne!(listed[0].tree_hash, listed[1].tree_hash);
    }

    #[tokio::test]
    async fn a_refilter_signals_the_watcher_to_re_register() {
        // pruning at registration freezes the watch set, so a change of the
        // build-output kinds MUST wake the watcher, or a folder no longer
        // build output would never be watched until restart.
        let project = tempdir().unwrap();
        let (svc, _store) = svc_for(project.path()).await;
        let notified = svc.inner.refilter.notified();
        tokio::pin!(notified);
        svc.refilter();
        tokio::time::timeout(std::time::Duration::from_secs(5), notified)
            .await
            .expect("refilter must signal the watch to move");
    }

    #[tokio::test]
    async fn shutdown_ends_the_spawned_watcher_task() {
        let project = tempdir().unwrap();
        let (svc, _store) = svc_for(project.path()).await;
        let watch = Arc::new(FsWatcher::watch(project.path()).unwrap());
        let handle = svc.spawn_watcher(watch);
        // Give the watcher a moment to park on its subscription. Without the shutdown signal it would stay parked
        // forever (no fs events arrive), so the handle would never join.
        tokio::time::sleep(Duration::from_millis(50)).await;
        svc.shutdown();
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(
            joined.is_ok(),
            "watcher task did not exit within 5s of shutdown()",
        );
    }

    /// What the watch lost is found by a rescan: a change no event told of,
    /// and a deletion, reach the next take.
    #[tokio::test]
    async fn a_rescan_finds_what_the_watch_missed() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "1").unwrap();
        std::fs::write(root.join("src/gone.txt"), "1").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::write(root.join("src/a.txt"), "changed").unwrap();
        std::fs::remove_file(root.join("src/gone.txt")).unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: Vec::new(),
            rescans: vec![root.to_path_buf()],
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["src/a.txt"].size_bytes, 7);
        assert!(latest["src/gone.txt"].storage.is_deleted());
    }

    /// A take waits for its marker, and the marker comes behind what was written
    /// before it: that is in the take, however late it arrives.
    #[tokio::test]
    async fn a_take_waits_for_its_marker_and_holds_what_came_before_it() {
        let project = tempdir().unwrap();
        let root = project.path().to_path_buf();
        std::fs::create_dir(root.join(".oxplow")).unwrap();
        std::fs::write(root.join("a.txt"), "1").unwrap();
        let (svc, store) = svc_for(&root).await;
        svc.inner.watching.store(true, Ordering::SeqCst);
        std::fs::write(root.join("a.txt"), "changed").unwrap();

        let take = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.request_snapshot(SnapshotTrigger::Quiet).await })
        };
        let marker = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let waiting = svc.inner.markers.lock().unwrap().keys().next().cloned();
                if let Some(name) = waiting {
                    let file = root.join(".oxplow").join(&name);
                    if file.exists() {
                        return file;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a marker on disk");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!take.is_finished(), "it waits for the marker");

        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![
                (root.join("a.txt"), WatchEventKind::Modified),
                (marker.clone(), WatchEventKind::Created),
            ],
            rescans: Vec::new(),
        })
        .await;
        take.await.unwrap().unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["a.txt"].size_bytes, 7);
        assert!(!marker.exists(), "it cleans up");
        assert!(
            !latest.keys().any(|path| path.contains(MARKER_NAME)),
            "a marker is no one's change"
        );
    }

    /// A marker that never comes back (a stalled watch) doesn't hold a take.
    #[tokio::test]
    async fn a_take_goes_on_when_its_marker_never_comes_back() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir(root.join(".oxplow")).unwrap();
        let (mut svc, _store) = svc_for(root).await;
        Arc::get_mut(&mut svc.inner).unwrap().marker_wait = Duration::from_millis(20);
        svc.inner.watching.store(true, Ordering::SeqCst);
        tokio::time::timeout(
            Duration::from_secs(5),
            svc.request_snapshot(SnapshotTrigger::Quiet),
        )
        .await
        .expect("the take goes on")
        .unwrap();
        assert!(svc.inner.markers.lock().unwrap().is_empty());
        assert_eq!(
            std::fs::read_dir(root.join(".oxplow"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(MARKER_NAME))
                .count(),
            0
        );
    }

    /// What the watch could not cover told no one of its changes: a take looks
    /// at the disk there.
    #[tokio::test]
    async fn a_take_checks_what_the_watch_could_not_cover() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir(root.join("a")).unwrap();
        std::fs::write(root.join("a/f.txt"), "1").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::write(root.join("a/f.txt"), "changed").unwrap();
        svc.set_uncovered(oxplow_fs_watch::Uncovered::new([root.join("a")]));
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["a/f.txt"].size_bytes, 7);
    }

    /// A rescan of one directory looks only there: what is elsewhere is not
    /// missing, and is not read.
    #[tokio::test]
    async fn a_rescan_of_a_directory_leaves_the_rest_alone() {
        let project = tempdir().unwrap();
        let root = project.path();
        for dir in ["a", "b"] {
            std::fs::create_dir(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("f.txt"), "1").unwrap();
        }
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::write(root.join("a/f.txt"), "changed").unwrap();
        std::fs::write(root.join("b/f.txt"), "changed").unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: Vec::new(),
            rescans: vec![root.join("a")],
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["a/f.txt"].size_bytes, 7);
        assert_eq!(latest["b/f.txt"].size_bytes, 1, "not rescanned");
    }

    /// A folder the sweep can't list is not a deleted folder: its files
    /// stay in the tree.
    #[tokio::test]
    async fn a_folder_the_sweep_cannot_list_keeps_its_files() {
        use std::os::unix::fs::PermissionsExt;
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir(root.join("locked")).unwrap();
        std::fs::write(root.join("locked/f.txt"), "1").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        let locked = root.join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert!(!latest["locked/f.txt"].storage.is_deleted(), "not deleted");
    }

    /// A sweep that HEAD moved under queues what it found without its
    /// staged rows: they compared with the old HEAD, so the take compares
    /// again. A sweep HEAD stayed still under keeps them.
    #[tokio::test]
    async fn a_sweep_head_moved_under_stages_nothing() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::write(root.join("a.rs"), "on disk").unwrap();
        let (svc, store) = svc_for(root).await;
        let staged = |size| CaptureStaging {
            size_bytes: size,
            mtime_ms: None,
            blob_hash: Some("deadbeef".repeat(4)),
            storage: SnapshotStorage::Oxplow,
            content_hash: None,
        };
        let seen = svc.head_moves();
        svc.stage_swept(vec![(root.join("a.rs"), staged(999))], seen);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(
            latest["a.rs"].size_bytes, 999,
            "HEAD stayed: the staged row"
        );

        let seen = svc.head_moves();
        svc.mark_head_moved(root.join("other.rs"));
        svc.stage_swept(vec![(root.join("a.rs"), staged(555))], seen);
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(
            latest["a.rs"].size_bytes,
            "on disk".len() as i64,
            "HEAD moved: read again"
        );
    }

    /// A change heard while a sweep runs, before it stages the file, is
    /// what the take stores: the sweep's row may be the file before it.
    #[tokio::test]
    async fn a_change_heard_before_the_sweep_stages_the_file_is_what_the_take_stores() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::write(root.join("a.rs"), "on disk").unwrap();
        let (svc, store) = svc_for(root).await;
        let seen = svc.head_moves();
        svc.mark_dirty(root.join("a.rs"), WatchEventKind::Other);
        svc.stage_swept(
            vec![(
                root.join("a.rs"),
                CaptureStaging {
                    size_bytes: 999,
                    mtime_ms: None,
                    blob_hash: Some("deadbeef".repeat(4)),
                    storage: SnapshotStorage::Oxplow,
                    content_hash: None,
                },
            )],
            seen,
        );
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["a.rs"].size_bytes, "on disk".len() as i64);
    }

    /// A symlink to a folder is no folder of the stream's: a heard one is
    /// not walked, so nothing under its target is recorded.
    #[tokio::test]
    async fn a_heard_symlink_to_a_folder_records_nothing_under_it() {
        let project = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        std::fs::write(elsewhere.path().join("f.txt"), "x").unwrap();
        let root = project.path();
        std::fs::write(root.join("keep.txt"), "k").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::os::unix::fs::symlink(elsewhere.path(), root.join("link")).unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![(root.join("link"), WatchEventKind::Other)],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert!(
            !latest.contains_key("link/f.txt"),
            "{:?}",
            latest.keys().collect::<Vec<_>>()
        );
    }

    /// A link is no file of the stream's, as a sweep has it: one made is not
    /// recorded, and a file that a link or a folder took the place of is gone.
    #[tokio::test]
    async fn a_link_or_folder_in_a_files_place_is_recorded_as_its_deletion() {
        let project = tempdir().unwrap();
        let root = project.path();
        for f in ["target.txt", "linked.txt", "folder"] {
            std::fs::write(root.join(f), f).unwrap();
        }
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        std::fs::remove_file(root.join("linked.txt")).unwrap();
        std::fs::remove_file(root.join("folder")).unwrap();
        std::fs::create_dir(root.join("folder")).unwrap();
        for link in ["linked.txt", "new-link.txt"] {
            std::os::unix::fs::symlink(root.join("target.txt"), root.join(link)).unwrap();
        }
        let bypass = Instant::now() - Duration::from_secs(60);
        for f in ["linked.txt", "new-link.txt", "folder"] {
            svc.inner.dirty.lock().unwrap().insert(
                root.join(f),
                DirtyEntry {
                    staging: None,
                    first_seen: bypass,
                    last_kind: WatchEventKind::Other,
                    changed: None,
                },
            );
        }
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        let mut held: Vec<&str> = latest
            .iter()
            .filter(|(_, r)| !r.storage.is_deleted())
            .map(|(p, _)| p.as_str())
            .collect();
        held.sort();
        assert_eq!(held, ["target.txt"]);
    }

    /// A change heard after a sweep staged a file is what the take stores:
    /// the staged row is the file as the sweep read it, older than the
    /// change.
    #[tokio::test]
    async fn a_change_after_a_sweep_staged_the_file_is_what_the_take_stores() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::write(root.join("a.rs"), "v1").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::write(root.join("a.rs"), "v2 sweep").unwrap();
        svc.enqueue_startup_diff().await.unwrap();
        std::fs::write(root.join("a.rs"), "v3 after the sweep").unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![(root.join("a.rs"), WatchEventKind::Other)],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest["a.rs"].size_bytes, "v3 after the sweep".len() as i64);
    }

    /// A directory renamed: the OS reports only the two directory paths.
    /// The files under the old one are gone from the tree and those under
    /// the new one are in it, without waiting for a root sweep.
    #[tokio::test]
    async fn a_renamed_directory_moves_its_files_in_the_tree() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir_all(root.join("a/deep")).unwrap();
        std::fs::write(root.join("a/f.txt"), "1").unwrap();
        std::fs::write(root.join("a/deep/g.txt"), "22").unwrap();
        std::fs::write(root.join("keep.txt"), "k").unwrap();
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::rename(root.join("a"), root.join("b")).unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![
                (root.join("a"), WatchEventKind::Other),
                (root.join("b"), WatchEventKind::Other),
            ],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        let live = |p: &str| latest.get(p).is_some_and(|r| !r.storage.is_deleted());
        assert!(
            !live("a/f.txt") && !live("a/deep/g.txt"),
            "the old paths are gone"
        );
        assert!(
            live("b/f.txt") && live("b/deep/g.txt"),
            "the new paths are there"
        );
        assert!(live("keep.txt"));
    }

    /// On a case-insensitive volume the old spelling still opens after a
    /// case-only rename: the tree keeps only the spelling the folder lists.
    #[tokio::test]
    async fn a_case_only_rename_leaves_one_path() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::write(root.join("Foo.txt"), "1").unwrap();
        if !root.join("foo.txt").exists() {
            return; // a case-sensitive volume: two names, nothing to show
        }
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::rename(root.join("Foo.txt"), root.join("foo.txt")).unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![
                (root.join("Foo.txt"), WatchEventKind::Other),
                (root.join("foo.txt"), WatchEventKind::Other),
            ],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        let live = |p: &str| latest.get(p).is_some_and(|r| !r.storage.is_deleted());
        assert!(!live("Foo.txt"), "the old spelling is gone");
        assert!(live("foo.txt"), "the new spelling is there");
    }

    /// A folder's case-only rename moves its files: the old spelling still
    /// opens on a case-insensitive volume, but its folder doesn't list it.
    #[tokio::test]
    async fn a_case_only_folder_rename_moves_its_files() {
        let project = tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir_all(root.join("Src/deep")).unwrap();
        std::fs::write(root.join("Src/a.txt"), "1").unwrap();
        std::fs::write(root.join("Src/deep/b.txt"), "2").unwrap();
        if !root.join("src").exists() {
            return; // a case-sensitive volume
        }
        let (svc, store) = svc_for(root).await;
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        std::fs::rename(root.join("Src"), root.join("src")).unwrap();
        svc.on_batch(oxplow_fs_watch::Batch {
            paths: vec![
                (root.join("Src"), WatchEventKind::Other),
                (root.join("src"), WatchEventKind::Other),
            ],
            rescans: Vec::new(),
        })
        .await;
        svc.request_snapshot(SnapshotTrigger::Quiet).await.unwrap();

        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        let live = |p: &str| latest.get(p).is_some_and(|r| !r.storage.is_deleted());
        assert!(!live("Src/a.txt") && !live("Src/deep/b.txt"), "{latest:?}");
        assert!(live("src/a.txt") && live("src/deep/b.txt"), "{latest:?}");
    }

    #[tokio::test]
    async fn request_snapshot_captures_dirty_files_and_drains_set() {
        let project = tempdir().unwrap();
        let a = project.path().join("a.txt");
        let b = project.path().join("b.txt");
        std::fs::write(&a, "hello").unwrap();
        std::fs::write(&b, "world").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.mark_dirty(b.clone(), WatchEventKind::Other);

        let parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");
        // Both file rows point at the same parent.
        let files = store.list_files_for_snapshot(parent).await.unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|f| f.snapshot_id == Some(parent)));

        // Second request: dirty set was drained, nothing to capture —
        // returns the same parent id (no new row inserted).
        let again = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(again, Some(parent));

        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 1);
        assert_eq!(store.list_for_path("b.txt").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn request_snapshot_concurrent_callers_share_result() {
        let project = tempdir().unwrap();
        // Seed enough files that the capture takes long enough for a
        // racing caller to land on the in-flight slot.
        for i in 0..50 {
            let p = project.path().join(format!("f{i}.txt"));
            std::fs::write(&p, format!("contents-{i}")).unwrap();
        }
        let (svc, store) = svc_for(project.path()).await;
        for i in 0..50 {
            svc.mark_dirty(
                project.path().join(format!("f{i}.txt")),
                WatchEventKind::Other,
            );
        }

        let svc_a = svc.clone();
        let svc_b = svc.clone();
        let (a, b) = tokio::join!(
            tokio::spawn(async move { svc_a.request_snapshot(SnapshotTrigger::Startup).await }),
            tokio::spawn(async move { svc_b.request_snapshot(SnapshotTrigger::Startup).await }),
        );
        let snapshot_a = a.unwrap().unwrap().expect("snapshot id a");
        let snapshot_b = b.unwrap().unwrap().expect("snapshot id b");
        // Both callers see the same snapshot id.
        assert_eq!(snapshot_a, snapshot_b);
        // Only one snapshot row was created — the second caller did
        // not start a fresh capture.
        let all = store
            .list_snapshots_for_stream(TEST_STREAM, 100)
            .await
            .unwrap();
        assert_eq!(
            all.len(),
            1,
            "expected exactly one snapshot row, got {}",
            all.len()
        );
        // Dirty set was drained exactly once.
        assert_eq!(svc.inner.dirty.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn request_snapshot_collapses_repeated_dirty_marks() {
        let project = tempdir().unwrap();
        let file = project.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        for _ in 0..10 {
            svc.mark_dirty(file.clone(), WatchEventKind::Other);
        }
        let parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");
        assert_eq!(
            store.list_files_for_snapshot(parent).await.unwrap().len(),
            1
        );
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn clean_worktree_pins_snapshot_to_head_commit() {
        let project = tempdir().unwrap();
        let repo = git2::Repository::init(project.path()).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@example.com").unwrap();
        // Real projects gitignore `.oxplow/` so the snapshot
        // manager's own writes don't dirty the worktree. Mirror that
        // here.
        std::fs::write(project.path().join(".gitignore"), ".oxplow\n").unwrap();
        let tracked = project.path().join("tracked.txt");
        std::fs::write(&tracked, "v1").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("tracked.txt")).unwrap();
        idx.add_path(std::path::Path::new(".gitignore")).unwrap();
        idx.write().unwrap();
        let tree_id = idx.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = repo.signature().unwrap();
        let head_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        let head_sha = head_oid.to_string();

        let (svc, store) = svc_for(project.path()).await;

        // Clean tree → snapshot records HEAD.
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let clean_id = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.get_snapshot_revision(clean_id).await.unwrap(),
            Some(Revision::git(head_sha.clone()))
        );

        // Mutate the tracked file → worktree now dirty. The next
        // snapshot must NOT carry a git_commit.
        std::fs::write(&tracked, "v2").unwrap();
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let dirty_id = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .get_snapshot_revision(dirty_id)
            .await
            .unwrap()
            .is_none());

        // Gitignored files don't affect cleanliness. Reset the
        // tracked file, then extend .gitignore to also cover junk.log
        // and commit that change so the tree is clean.
        std::fs::write(&tracked, "v1").unwrap();
        std::fs::write(project.path().join(".gitignore"), ".oxplow\njunk.log\n").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new(".gitignore")).unwrap();
        idx.write().unwrap();
        let tree_id = idx.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent = repo.find_commit(head_oid).unwrap();
        let head_oid2 = repo
            .commit(Some("HEAD"), &sig, &sig, "ignore", &tree, &[&parent])
            .unwrap();
        // Create an ignored file — should not break cleanliness.
        std::fs::write(project.path().join("junk.log"), "noise").unwrap();
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let with_ignored = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.get_snapshot_revision(with_ignored).await.unwrap(),
            Some(Revision::git(head_oid2.to_string()))
        );
    }

    /// P7 review: a git-refs listener that fell behind the ref
    /// moves (its own among the dropped) still takes: a missed move may
    /// have been its stream's.
    #[tokio::test]
    async fn a_lagged_git_refs_listener_still_takes() {
        let project = tempdir().unwrap();
        let repo = git2::Repository::init(project.path()).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@example.com").unwrap();
        std::fs::write(project.path().join(".gitignore"), ".oxplow\n").unwrap();
        let tracked = project.path().join("tracked.txt");
        std::fs::write(&tracked, "v1").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("tracked.txt")).unwrap();
        idx.add_path(std::path::Path::new(".gitignore")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = repo.signature().unwrap();
        let head1 = repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let first = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        let moves = crate::ref_moves::RefMoves::new(crate::events::EventBus::new());
        let _listener = svc.spawn_git_refs_listener(&moves);
        svc.git_refs_listener_ready().await;
        let parent = repo.find_commit(head1).unwrap();
        let head2 = repo
            .commit(Some("HEAD"), &sig, &sig, "2", &tree, &[&parent])
            .unwrap();
        // Its move, then more than the channel holds of another stream's,
        // before the listener runs: its own is dropped.
        moves.moved(TEST_STREAM);
        for _ in 0..300 {
            moves.moved(StreamId::new(99));
        }
        let want = Some(Revision::git(head2.to_string()));
        for _ in 0..100 {
            if store.get_snapshot_revision(first).await.unwrap() == want {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the lagged listener never took");
    }

    /// A repo with one commit holding `tracked.txt`.
    fn repo_with_one_commit(
        dir: &std::path::Path,
    ) -> (git2::Repository, git2::Oid, std::path::PathBuf) {
        let repo = git2::Repository::init(dir).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@example.com").unwrap();
        std::fs::write(dir.join(".gitignore"), ".oxplow\n").unwrap();
        let tracked = dir.join("tracked.txt");
        std::fs::write(&tracked, "v1").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("tracked.txt")).unwrap();
        idx.add_path(std::path::Path::new(".gitignore")).unwrap();
        idx.write().unwrap();
        let tree = repo.find_tree(idx.write_tree().unwrap()).unwrap();
        let sig = repo.signature().unwrap();
        let head = repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        drop(tree);
        (repo, head, tracked)
    }

    /// The `vcs.head.moved` events logged for the stream, in order.
    async fn head_moves(db: &Database) -> Vec<serde_json::Value> {
        db.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT payload FROM event_log WHERE type = 'vcs.head.moved' ORDER BY seq")
                .map_err(oxplow_db::map_sql_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(oxplow_db::map_sql_err)?;
            Ok(rows
                .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
                .collect::<Vec<_>>())
        })
        .await
        .unwrap()
    }

    /// A ref that moved somewhere else in the repository (another worktree's
    /// commit, a fetch, a lock file) fires this stream's ref channel too, but
    /// its own HEAD did not move: it takes nothing and logs nothing. Nor is
    /// the app starting a move: the HEAD at start is where moves count from.
    #[tokio::test]
    async fn a_ref_moved_elsewhere_in_the_repository_causes_no_take_on_this_stream() {
        let project = tempdir().unwrap();
        let (_repo, _head, tracked) = repo_with_one_commit(project.path());
        let (svc, store, db) = svc_with_db(project.path()).await;
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let moves = crate::ref_moves::RefMoves::new(crate::events::EventBus::new());
        let _listener = svc.spawn_git_refs_listener(&moves);
        svc.git_refs_listener_ready().await;
        // An edit waits for a take of its own; refs move elsewhere three times.
        for _ in 0..3 {
            moves.moved(TEST_STREAM);
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(store.list_ops(TEST_STREAM, 20).await.unwrap().is_empty());
        assert!(store.list_for_path("tracked.txt").await.unwrap().is_empty());
        assert!(head_moves(&db).await.is_empty());
    }

    /// A commit in this worktree is one take, stamped with the new HEAD, and
    /// one `vcs.head.moved { from, to }`, however many ref events it made.
    #[tokio::test]
    async fn a_commit_in_this_worktree_gives_one_take_and_one_head_move() {
        let project = tempdir().unwrap();
        let (repo, head1, tracked) = repo_with_one_commit(project.path());
        let (svc, store, db) = svc_with_db(project.path()).await;
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let first = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        let moves = crate::ref_moves::RefMoves::new(crate::events::EventBus::new());
        let _listener = svc.spawn_git_refs_listener(&moves);
        svc.git_refs_listener_ready().await;

        let sig = repo.signature().unwrap();
        let parent = repo.find_commit(head1).unwrap();
        let tree = parent.tree().unwrap();
        let head2 = repo
            .commit(Some("HEAD"), &sig, &sig, "second", &tree, &[&parent])
            .unwrap();
        for _ in 0..5 {
            moves.moved(TEST_STREAM);
        }
        let want = Some(Revision::git(head2.to_string()));
        for _ in 0..100 {
            if store.get_snapshot_revision(first).await.unwrap() == want
                && !head_moves(&db).await.is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(store.get_snapshot_revision(first).await.unwrap(), want);
        let triggers: Vec<SnapshotTrigger> = store
            .list_ops(TEST_STREAM, 20)
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.trigger)
            .collect();
        assert_eq!(
            triggers,
            vec![SnapshotTrigger::HeadMoved, SnapshotTrigger::Startup]
        );
        let moved = head_moves(&db).await;
        assert_eq!(moved.len(), 1, "{moved:?}");
        assert_eq!(moved[0]["from"], head1.to_string());
        assert_eq!(moved[0]["to"], head2.to_string());
        assert_eq!(moved[0]["snapshot"], first);
    }

    /// A move is spent only once its take has landed: a take that fails
    /// leaves it for the next ref event.
    #[tokio::test]
    async fn a_failed_take_leaves_the_head_move_for_the_next_event() {
        let project = tempdir().unwrap();
        let (repo, head1, tracked) = repo_with_one_commit(project.path());
        // A stream with no row: the take's snapshot insert fails its FK.
        let db = Database::in_memory();
        let store = Arc::new(SqliteSnapshotStore::new(db.clone()));
        let svc = SnapshotCaptureService::new(
            store.clone(),
            BlobStore::new(project.path().join(".oxplow/snapshots")),
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::ZERO)
        .with_predrain_delay(Duration::ZERO);
        let moves = crate::ref_moves::RefMoves::new(crate::events::EventBus::new());
        let _listener = svc.spawn_git_refs_listener(&moves);
        svc.git_refs_listener_ready().await;
        let sig = repo.signature().unwrap();
        let parent = repo.find_commit(head1).unwrap();
        let tree = parent.tree().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "second", &tree, &[&parent])
            .unwrap();
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        moves.moved(TEST_STREAM);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(head_moves(&db).await.is_empty(), "the take failed");

        // The store is whole again: the next ref event takes the move.
        seed_stream(&db).await;
        moves.moved(TEST_STREAM);
        for _ in 0..100 {
            if !head_moves(&db).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(head_moves(&db).await.len(), 1);
    }

    #[tokio::test]
    async fn git_refs_trigger_restamps_latest_snapshot_when_worktree_unchanged() {
        let project = tempdir().unwrap();
        let repo = git2::Repository::init(project.path()).unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("user.name", "t").unwrap();
        cfg.set_str("user.email", "t@example.com").unwrap();
        std::fs::write(project.path().join(".gitignore"), ".oxplow\n").unwrap();
        let tracked = project.path().join("tracked.txt");
        std::fs::write(&tracked, "v1").unwrap();
        let mut idx = repo.index().unwrap();
        idx.add_path(std::path::Path::new("tracked.txt")).unwrap();
        idx.add_path(std::path::Path::new(".gitignore")).unwrap();
        idx.write().unwrap();
        let tree_id = idx.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = repo.signature().unwrap();
        let head1_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();

        let (svc, store) = svc_for(project.path()).await;

        // Initial snapshot — captures the tracked file and records the
        // first commit.
        svc.mark_dirty(tracked.clone(), WatchEventKind::Other);
        let first_id = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.get_snapshot_revision(first_id).await.unwrap(),
            Some(Revision::git(head1_oid.to_string()))
        );

        // User commits a new revision externally — worktree stays
        // byte-identical to its previous state from oxplow's POV.
        let parent = repo.find_commit(head1_oid).unwrap();
        let head2_oid = repo
            .commit(Some("HEAD"), &sig, &sig, "empty 2", &tree, &[&parent])
            .unwrap();

        // No fs-watch event would fire (no file changed), but the
        // git-refs listener triggers this path. The existing snapshot
        // is re-stamped — no new row is created.
        let second_id = svc.request_snapshot_for_git_refs().await.unwrap().unwrap();
        assert_eq!(
            second_id, first_id,
            "no file changes → must re-use the existing row, not create a new one"
        );
        assert_eq!(
            store.get_snapshot_revision(second_id).await.unwrap(),
            Some(Revision::git(head2_oid.to_string()))
        );

        // Calling again at the same HEAD is a no-op.
        let third_id = svc.request_snapshot_for_git_refs().await.unwrap().unwrap();
        assert_eq!(third_id, second_id);
        assert_eq!(
            store.get_snapshot_revision(third_id).await.unwrap(),
            Some(Revision::git(head2_oid.to_string()))
        );

        // The op log tells the story, newest first: the head move, then the
        // startup take. The git-refs takes found nothing and logged none.
        let triggers: Vec<SnapshotTrigger> = store
            .list_ops(TEST_STREAM, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.trigger)
            .collect();
        assert_eq!(
            triggers,
            vec![SnapshotTrigger::HeadMoved, SnapshotTrigger::Startup]
        );
    }

    /// Poll the op log until `pred` holds or `within` elapses.
    async fn wait_for_ops(
        store: &SqliteSnapshotStore,
        within: Duration,
        pred: impl Fn(&[oxplow_db::SnapshotOp]) -> bool,
    ) -> Vec<oxplow_db::SnapshotOp> {
        let deadline = Instant::now() + within;
        loop {
            let ops = store.list_ops(TEST_STREAM, 20).await.unwrap();
            if pred(&ops) || Instant::now() >= deadline {
                return ops;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_worktree_still_for_the_period_gets_a_quiet_snapshot() {
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;
        let svc = svc.with_quiet_period(Duration::from_millis(40));
        let _quiet = svc.spawn_quiet_trigger();
        // A human edits twice in quick succession: one take, after the
        // second edit has been still for a whole period.
        let a = project.path().join("notes.md");
        std::fs::write(&a, "draft").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.note_activity();
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(&a, "draft 2").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.note_activity();
        let ops = wait_for_ops(&store, Duration::from_secs(3), |ops| !ops.is_empty()).await;
        assert_eq!(ops.len(), 1, "{ops:?}");
        assert_eq!(ops[0].trigger, SnapshotTrigger::Quiet);
        assert_eq!(ops[0].file_count, 1);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(store.list_ops(TEST_STREAM, 20).await.unwrap().len(), 1);
        svc.shutdown();
    }

    /// A take made inside the period empties the set: the quiet firing then
    /// finds nothing waiting, takes nothing and logs no operation.
    #[tokio::test]
    async fn a_take_made_inside_the_period_leaves_the_quiet_firing_nothing_to_do() {
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;
        let svc = svc.with_quiet_period(Duration::from_millis(150));
        let _quiet = svc.spawn_quiet_trigger();
        let a = project.path().join("edit.rs");
        std::fs::write(&a, "fn main() {}").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.note_activity();
        // Another request captures the edit before the period is over.
        svc.request_snapshot(SnapshotTrigger::TurnEnd)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let ops = store.list_ops(TEST_STREAM, 20).await.unwrap();
        assert_eq!(ops.len(), 1, "{ops:?}");
        assert_eq!(ops[0].trigger, SnapshotTrigger::TurnEnd);
        svc.shutdown();
    }

    /// A take that captured files logs one op, anchored to its trigger; what
    /// the renderer hears of it is `ui.push`'s (from the logged event). A
    /// request on a clean worktree answers the current snapshot and logs none.
    #[tokio::test]
    async fn a_take_that_captured_files_logs_one_anchored_op_and_a_clean_request_logs_none() {
        let project = tempdir().unwrap();
        let a = project.path().join("a.txt");
        std::fs::write(&a, "one").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        let first = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .unwrap();
        // Nothing dirty: the current snapshot, and no op.
        let again = svc
            .request_snapshot(TakeRequest {
                trigger: SnapshotTrigger::Manual,
                thread_id: None,
                turn_id: None,
                budget: Some(Duration::from_secs(5)),
                provider: None,
            })
            .await
            .unwrap();
        assert_eq!(again, Some(first));
        let ops = store.list_ops(TEST_STREAM, 5).await.unwrap();
        assert_eq!(ops.len(), 1, "{ops:?}");
        assert_eq!(ops[0].trigger, SnapshotTrigger::Startup);
        assert_eq!(ops[0].snapshot_id, first);
        // A take that captures a file logs its op with who asked.
        std::fs::write(&a, "two").unwrap();
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        let second = svc
            .request_snapshot(TakeRequest {
                trigger: SnapshotTrigger::Manual,
                thread_id: None,
                turn_id: None,
                budget: Some(Duration::from_secs(5)),
                provider: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_ne!(second, first);
        let ops = store.list_ops(TEST_STREAM, 5).await.unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].trigger, SnapshotTrigger::Manual);
        assert_eq!(
            (ops[0].snapshot_id, ops[0].parent_snapshot_id),
            (second, Some(first))
        );
        assert_eq!(ops[0].budget_ms, Some(5000));
        assert!(!ops[0].over_budget);
    }

    #[tokio::test]
    async fn empty_request_returns_latest_snapshot_id() {
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;

        // No snapshots yet — request with empty dirty set returns None.
        let first = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(first.is_none());

        // Take a real snapshot.
        let file = project.path().join("a.txt");
        std::fs::write(&file, "hi").unwrap();
        svc.mark_dirty(file, WatchEventKind::Other);
        let parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");

        // Subsequent empty requests reuse the same snapshot — no new
        // snapshot row is inserted.
        for _ in 0..3 {
            let again = svc
                .request_snapshot(SnapshotTrigger::Startup)
                .await
                .unwrap();
            assert_eq!(again, Some(parent));
        }
        // Only one snapshot row exists.
        let latest = store
            .latest_snapshot_id_for_stream(TEST_STREAM)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest, parent);
    }

    #[tokio::test]
    async fn deleted_file_with_prior_row_records_a_deletion() {
        // A path that has a prior content row, then disappears,
        // gets a real deletion row on the next snapshot.
        let project = tempdir().unwrap();
        let file = project.path().join("real.txt");
        let (svc, store) = svc_for(project.path()).await;

        // Prime: real capture so a content row exists.
        std::fs::write(&file, "hello").unwrap();
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(store.list_for_path("real.txt").await.unwrap().len(), 1);

        // Delete, mark dirty (as fs-watch would), capture again.
        std::fs::remove_file(&file).unwrap();
        svc.mark_dirty(file, WatchEventKind::Removed);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        let rows = store.list_for_path("real.txt").await.unwrap();
        assert_eq!(rows.len(), 2);
        // Newest row is the deletion (no blob).
        assert!(rows[0].blob_hash.is_none());
        assert_eq!(rows[0].size_bytes, 0);
    }

    #[tokio::test]
    async fn dirty_unknown_path_thats_missing_writes_no_row() {
        // A path that fs-watch told us about but that isn't on disk
        // and has no prior content row — the classic "tmp file came
        // and went between snapshot drains" case. Should produce no
        // file_snapshot row at all.
        let project = tempdir().unwrap();
        let file = project.path().join("ghost.txt");
        let (svc, store) = svc_for(project.path()).await;
        svc.mark_dirty(file, WatchEventKind::Removed);
        let snap = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        // No rows written; no snapshot created either.
        assert!(snap.is_none(), "no snapshot should be created");
        let rows = store.list_for_path("ghost.txt").await.unwrap();
        assert!(rows.is_empty());
    }

    #[tokio::test]
    async fn settle_window_defers_a_fresh_new_path() {
        // A path that has no prior content row and was first observed
        // within the settle window must defer to a later snapshot.
        let project = tempdir().unwrap();
        let file = project.path().join("fresh.txt");
        std::fs::write(&file, "x").unwrap();
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let blobs = BlobStore::new(project.path().join(".oxplow/snapshots"));
        let svc = SnapshotCaptureService::new(
            store.clone(),
            blobs,
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::from_millis(100))
        .with_predrain_delay(Duration::ZERO);

        svc.mark_dirty(file.clone(), WatchEventKind::Created);
        let snap = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(snap.is_none(), "first drain should defer the fresh path");
        let rows = store.list_for_path("fresh.txt").await.unwrap();
        assert!(rows.is_empty(), "no row written yet");
        // The deferred entry stays queued. Wait past the settle, then
        // re-request — the entry now ages past the gate and captures.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");
        let rows = store.list_for_path("fresh.txt").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].snapshot_id, Some(parent));
    }

    #[tokio::test]
    async fn settle_window_drops_a_transient_create_then_delete() {
        // Mark a fresh path dirty, then immediately delete it; before
        // the settle window elapses, request a snapshot. No row should
        // be written — the path never had a prior content row and is
        // missing on disk, so it's a pure transient.
        let project = tempdir().unwrap();
        let file = project.path().join("transient.txt");
        std::fs::write(&file, "tmp").unwrap();
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let blobs = BlobStore::new(project.path().join(".oxplow/snapshots"));
        let svc = SnapshotCaptureService::new(
            store.clone(),
            blobs,
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::from_secs(60))
        .with_predrain_delay(Duration::ZERO);

        svc.mark_dirty(file.clone(), WatchEventKind::Created);
        std::fs::remove_file(&file).unwrap();
        svc.mark_dirty(file, WatchEventKind::Removed);
        let snap = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(snap.is_none(), "transient should not create a parent");
        let rows = store.list_for_path("transient.txt").await.unwrap();
        assert!(rows.is_empty(), "no row for a path that came and went");
    }

    async fn bare_service(project: &std::path::Path) -> SnapshotCaptureService {
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let blobs = BlobStore::new(project.join(".oxplow/snapshots"));
        SnapshotCaptureService::new(
            store,
            blobs,
            project.to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            1_000_000,
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
    }

    #[tokio::test]
    async fn initial_ready_gate_blocks_until_complete() {
        let project = tempdir().unwrap();
        let svc = bare_service(project.path()).await;
        svc.begin_initial_sweep();
        let s2 = svc.clone();
        let waiter = tokio::spawn(async move { s2.await_initial_ready().await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !waiter.is_finished(),
            "the initial-sweep gate must block while the sweep is in flight",
        );
        svc.mark_initial_complete();
        tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("gate should release after mark_initial_complete")
            .expect("waiter task panicked");
    }

    #[tokio::test]
    async fn initial_ready_default_does_not_gate() {
        let project = tempdir().unwrap();
        let svc = bare_service(project.path()).await;
        // No begin_initial_sweep → ready by default (a stream that never
        // sweeps must not block a waiter forever).
        tokio::time::timeout(Duration::from_millis(200), svc.await_initial_ready())
            .await
            .expect("an un-swept service must not gate");
    }

    #[tokio::test]
    async fn startup_sweep_short_circuits_when_size_and_mtime_match() {
        let project = tempdir().unwrap();
        let file = project.path().join("a.txt");
        std::fs::write(&file, "v1").unwrap();
        let (svc, store) = svc_for(project.path()).await;

        // Prime: capture once so a baseline row exists with mtime.
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let rows = store.list_for_path("a.txt").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].mtime_ms.is_some(), "mtime should be recorded");

        // No changes at all → sweep queues nothing.
        let queued = svc.enqueue_startup_diff().await.unwrap();
        assert_eq!(queued, 0);

        // Real change: write longer content. Size mismatches → falls
        // through to the read+hash path and queues the file.
        std::fs::write(&file, "v3-much-longer").unwrap();
        let queued = svc.enqueue_startup_diff().await.unwrap();
        assert_eq!(queued, 1);
    }

    #[tokio::test]
    async fn two_sweeps_at_once_read_each_file_once() {
        let project = tempdir().unwrap();
        for i in 0..20 {
            std::fs::write(project.path().join(format!("f{i}.txt")), format!("v{i}")).unwrap();
        }
        let (svc, _store) = svc_for(project.path()).await;
        let (a, b) = tokio::join!(svc.enqueue_startup_diff(), svc.enqueue_startup_diff());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(
            a + b,
            20,
            "each file is found once ({a} and {b}): the second sweep sees what the first queued"
        );
    }

    #[tokio::test]
    async fn a_sweep_after_one_whose_rows_are_not_stored_yet_does_not_start_over() {
        let project = tempdir().unwrap();
        std::fs::write(project.path().join("a.txt"), "one").unwrap();
        std::fs::write(project.path().join("b.txt"), "two").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 2);
        // Queued, not stored: the store has nothing.
        assert!(store.list_for_path("a.txt").await.unwrap().is_empty());
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 0);
        // A change and a deletion since the first sweep are still found.
        std::fs::write(project.path().join("a.txt"), "one!!").unwrap();
        std::fs::remove_file(project.path().join("b.txt")).unwrap();
        assert_eq!(svc.enqueue_startup_diff().await.unwrap(), 2);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 1);
        // `b` was never stored, so its newest row is its deletion.
        let b = store.list_for_path("b.txt").await.unwrap();
        assert!(b.iter().all(|r| r.blob_hash.is_none()), "{b:?}");
    }

    #[tokio::test]
    async fn startup_sweep_captures_only_changed_files() {
        let project = tempdir().unwrap();
        let a = project.path().join("a.txt");
        let b = project.path().join("b.txt");
        let c = project.path().join("c.txt");
        std::fs::write(&a, "one").unwrap();
        std::fs::write(&b, "two").unwrap();
        std::fs::write(&c, "three").unwrap();
        let (svc, store) = svc_for(project.path()).await;

        // Prime: capture all three so they have a baseline row.
        svc.mark_dirty(a.clone(), WatchEventKind::Other);
        svc.mark_dirty(b.clone(), WatchEventKind::Other);
        svc.mark_dirty(c.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 1);

        // Mutate `a`, leave `b` alone, delete `c`.
        std::fs::write(&a, "one!").unwrap();
        std::fs::remove_file(&c).unwrap();

        let queued = svc.enqueue_startup_diff().await.unwrap();
        assert_eq!(queued, 2);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();

        // `a` got a new row, `c` got a deletion row, `b` is unchanged.
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 2);
        assert_eq!(store.list_for_path("b.txt").await.unwrap().len(), 1);
        let c_rows = store.list_for_path("c.txt").await.unwrap();
        assert_eq!(c_rows.len(), 2);
        assert!(c_rows[0].blob_hash.is_none());
    }

    #[tokio::test]
    async fn cleanup_expires_old_content_but_keeps_every_record() {
        // . Retention bounds the on-disk blob copies, NEVER the rows:
        // the records are durable facts other subsystems replay (the per-path
        // metric fold derives each capture's restated set from them), and
        // deleting them rotted the fold's inputs out from under durable
        // captures. Content expires; history doesn't.
        let project = tempdir().unwrap();
        let file = project.path().join("a.txt");
        let single = project.path().join("b.txt");
        let (svc, store) = svc_for(project.path()).await;

        // a.txt: two captures ("v1" then "v2"). b.txt: one capture — its only
        // row IS its stream's newest, so its blob must survive at ANY age.
        std::fs::write(&file, "v1").unwrap();
        std::fs::write(&single, "only").unwrap();
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.mark_dirty(single.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        std::fs::write(&file, "v2").unwrap();
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(store.list_for_path("a.txt").await.unwrap().len(), 2);

        // Backdate the superseded v1 row AND b.txt's only row outside any
        // positive retention window.
        oxplow_db::SqliteSnapshotStore::backdate_for_test(
            store.clone(),
            "a.txt",
            Timestamp::from_unix_ms(0),
        )
        .await;
        oxplow_db::SqliteSnapshotStore::backdate_for_test(
            store.clone(),
            "b.txt",
            Timestamp::from_unix_ms(0),
        )
        .await;
        let v1 = store.list_for_path("a.txt").await.unwrap().remove(1);
        let v1 = v1.blob_hash.unwrap();
        assert_eq!(
            svc.run_cleanup(1).await.unwrap(),
            0,
            "a blob just written may be one whose row isn't recorded yet"
        );
        svc.inner.blobs.backdate_for_test(&v1);
        let blobs = svc.run_cleanup(1).await.unwrap();
        assert_eq!(
            blobs, 1,
            "exactly v1's blob expires — b.txt's only row is its path's newest"
        );

        // EVERY record survives; only v1's content is gone.
        let a_rows = store.list_for_path("a.txt").await.unwrap();
        assert_eq!(
            a_rows.len(),
            2,
            "records are permanent — replay inputs never rot"
        );
        // list_for_path is newest-first.
        assert!(
            svc.inner.blobs.has(a_rows[0].blob_hash.as_ref().unwrap()),
            "the current content stays viewable"
        );
        assert!(
            !svc.inner.blobs.has(a_rows[1].blob_hash.as_ref().unwrap()),
            "the superseded content expired from disk"
        );
        let b_rows = store.list_for_path("b.txt").await.unwrap();
        assert_eq!(b_rows.len(), 1);
        assert!(
            svc.inner.blobs.has(b_rows[0].blob_hash.as_ref().unwrap()),
            "a path's newest row keeps its content at any age"
        );
    }

    /// A changed retention holds from the next daily pass: turned off, what
    /// the old window would have expired stays.
    #[tokio::test(start_paused = true)]
    async fn a_changed_retention_holds_from_the_next_pass() {
        let project = tempdir().unwrap();
        let file = project.path().join("a.txt");
        let (svc, store) = svc_for(project.path()).await;
        for text in ["v1", "v2"] {
            std::fs::write(&file, text).unwrap();
            svc.mark_dirty(file.clone(), WatchEventKind::Other);
            svc.request_snapshot(SnapshotTrigger::Startup)
                .await
                .unwrap();
        }
        oxplow_db::SqliteSnapshotStore::backdate_for_test(
            store.clone(),
            "a.txt",
            Timestamp::from_unix_ms(0),
        )
        .await;
        let v1 = store.list_for_path("a.txt").await.unwrap().remove(1);
        let v1 = v1.blob_hash.unwrap();
        svc.inner.blobs.backdate_for_test(&v1);

        let days = Arc::new(std::sync::atomic::AtomicU32::new(1));
        let passes = Arc::new(AtomicU64::new(0));
        let read = (days.clone(), passes.clone());
        let pass = svc.spawn_cleanup_loop(
            move || {
                read.1.fetch_add(1, Ordering::SeqCst);
                read.0.load(Ordering::SeqCst)
            },
            None,
        );
        days.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(3 * 24 * 60 * 60)).await;
        assert!(passes.load(Ordering::SeqCst) >= 2, "read on each pass");
        assert!(svc.inner.blobs.has(&v1), "no pass expired it");
        pass.abort();
    }

    #[tokio::test]
    async fn zero_retention_days_disables_cleanup_entirely() {
        // . `snapshotRetentionDays: 0` is documented as "disabled", and
        // without the guard it silently meant the OPPOSITE — a cutoff of now,
        // expiring everything but each path's newest content.
        let project = tempdir().unwrap();
        let file = project.path().join("a.txt");
        let (svc, store) = svc_for(project.path()).await;
        std::fs::write(&file, "v1").unwrap();
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        std::fs::write(&file, "v2").unwrap();
        svc.mark_dirty(file.clone(), WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        oxplow_db::SqliteSnapshotStore::backdate_for_test(
            store.clone(),
            "a.txt",
            Timestamp::from_unix_ms(0),
        )
        .await;
        assert_eq!(
            svc.run_cleanup(0).await.unwrap(),
            0,
            "0 = disabled: nothing expires, no matter how old"
        );
        for row in store.list_for_path("a.txt").await.unwrap() {
            assert!(svc.inner.blobs.has(row.blob_hash.as_ref().unwrap()));
        }
    }

    #[tokio::test]
    async fn request_snapshot_uses_staged_metadata_without_reading_disk() {
        // Pre-stage a row for a path whose file doesn't exist on disk.
        // If the capture loop ignored the staging it would either skip
        // the row (stat fails) or record a deletion row. Instead it
        // must emit a row carrying the staged hash + size.
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;
        let path = project.path().join("phantom.txt");
        // File deliberately not created.
        svc.mark_dirty_with_staging(
            path.clone(),
            CaptureStaging {
                size_bytes: 42,
                mtime_ms: Some(1_700_000_000_000),
                blob_hash: Some("deadbeef".repeat(4)),
                storage: SnapshotStorage::Oxplow,
                content_hash: None,
            },
        );
        let _parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");
        // list_for_path is the only read API that surfaces mtime_ms;
        // list_files_for_snapshot drops it. Both are real but only
        // the per-path one verifies staging carried mtime through.
        let rows = store.list_for_path("phantom.txt").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].size_bytes, 42);
        assert_eq!(rows[0].mtime_ms, Some(1_700_000_000_000));
        assert_eq!(
            rows[0].blob_hash.as_deref(),
            Some("deadbeefdeadbeefdeadbeefdeadbeef"),
        );
        assert!(!rows[0].storage.is_oversize());
    }

    #[tokio::test]
    async fn request_snapshot_handles_mixed_staged_and_unstaged() {
        // Half the dirty set is pre-staged; the other half is raw
        // paths that still need stat+read+hash+blob.write. Both must
        // land in the same snapshot and produce real rows.
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;

        let staged = project.path().join("staged.txt");
        std::fs::write(&staged, "staged-body").unwrap();
        let staged_bytes = std::fs::read(&staged).unwrap();
        let staged_hash = svc.inner.blobs.write(&staged_bytes).unwrap();
        svc.mark_dirty_with_staging(
            staged.clone(),
            CaptureStaging {
                size_bytes: staged_bytes.len() as i64,
                mtime_ms: Some(42),
                blob_hash: Some(staged_hash.clone()),
                storage: SnapshotStorage::Oxplow,
                content_hash: None,
            },
        );

        let unstaged = project.path().join("unstaged.txt");
        std::fs::write(&unstaged, "unstaged-body-which-is-longer").unwrap();
        svc.mark_dirty(unstaged.clone(), WatchEventKind::Other);

        let parent = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap()
            .expect("parent id");
        let files = store.list_files_for_snapshot(parent).await.unwrap();
        assert_eq!(files.len(), 2);
        let staged_row = files.iter().find(|f| f.path == "staged.txt").unwrap();
        let unstaged_row = files.iter().find(|f| f.path == "unstaged.txt").unwrap();
        assert_eq!(staged_row.blob_hash.as_deref(), Some(staged_hash.as_str()));
        // Unstaged side actually read+hashed the file and got a real
        // hash from the BlobStore.
        assert!(unstaged_row.blob_hash.is_some());
        assert!(svc
            .inner
            .blobs
            .has(unstaged_row.blob_hash.as_ref().unwrap()));
    }

    #[tokio::test]
    async fn capture_batch_inserts_all_in_one_transaction() {
        // Drive the new store API directly: 100 rows in one call,
        // each gets a distinct id and shows up in latest_stat_per_path.
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = SqliteSnapshotStore::new(db);
        let parent = store.create_snapshot(TEST_STREAM).await.unwrap();
        let snaps: Vec<oxplow_db::FileSnapshot> = (0..100)
            .map(|i| oxplow_db::FileSnapshot {
                id: 0,
                stream_id: TEST_STREAM,
                path: format!("file_{i:03}.txt"),
                blob_hash: Some(format!("{:032x}", i)),
                size_bytes: i as i64,
                captured_at: Timestamp::now(),
                storage: SnapshotStorage::Oxplow,
                snapshot_id: Some(parent),
                mtime_ms: Some(1000 + i as i64),
                content_hash: None,
            })
            .collect();
        let ids = store.capture_batch(snaps).await.unwrap();
        assert_eq!(ids.len(), 100);
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            100
        );
        let latest = store.latest_stat_per_path(StreamId::new(1)).await.unwrap();
        assert_eq!(latest.len(), 100);
    }

    #[tokio::test]
    async fn predrain_delay_lets_late_dirty_marks_join_the_capture() {
        // Datasets the bug fix: a path marked dirty *after*
        // `request_snapshot` was already called must still land in the
        // same capture, provided it arrives within the predrain delay.
        // Without the delay (predrain=ZERO control), the late mark is
        // missed and the snapshot returns None.
        let project = tempdir().unwrap();
        let file = project.path().join("late.txt");
        std::fs::write(&file, "hello").unwrap();
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let blobs = BlobStore::new(project.path().join(".oxplow/snapshots"));
        let svc = Arc::new(
            SnapshotCaptureService::new(
                store.clone(),
                blobs,
                project.path().to_path_buf(),
                std::sync::Arc::new(crate::vcs::GitProvider::default()),
                TEST_STREAM,
                1_000_000,
                oxplow_fs_watch::WorkspaceFilter::default(),
            )
            .with_settle_duration(Duration::ZERO)
            // 200 ms gives the spawned task plenty of room to land
            // its mark_dirty before the drain starts.
            .with_predrain_delay(Duration::from_millis(200)),
        );
        // Kick off the snapshot first — drain is gated by the
        // predrain delay so this races against the spawned mark.
        let svc_for_mark = svc.clone();
        let mark = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            svc_for_mark.mark_dirty(file, WatchEventKind::Other);
        });
        let snap = svc
            .request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        mark.await.unwrap();
        assert!(
            snap.is_some(),
            "predrain delay should have let the late mark join the capture",
        );
        let rows = store.list_for_path("late.txt").await.unwrap();
        assert_eq!(rows.len(), 1, "late file should have been captured");
    }

    #[tokio::test]
    async fn oversize_file_skips_hash_and_blob() {
        let project = tempdir().unwrap();
        let file = project.path().join("big.bin");
        std::fs::write(&file, vec![0u8; 1024]).unwrap();
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let blobs = BlobStore::new(project.path().join(".oxplow/snapshots"));
        let svc = SnapshotCaptureService::new(
            store.clone(),
            blobs,
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            512, // 512 byte cap → 1KB is oversize
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::ZERO)
        .with_predrain_delay(Duration::ZERO);
        svc.mark_dirty(file, WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        let rows = store.list_for_path("big.bin").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].storage.is_oversize());
        assert!(rows[0].blob_hash.is_none());
    }

    /// A raised limit holds from the next take, and the next sweep keeps the
    /// bytes of an unchanged file that now fits.
    #[tokio::test]
    async fn a_raised_size_limit_keeps_what_now_fits() {
        let project = tempdir().unwrap();
        for name in ["edited.bin", "still.bin"] {
            std::fs::write(project.path().join(name), vec![0u8; 1024]).unwrap();
        }
        let db = Database::in_memory();
        seed_stream(&db).await;
        let store = Arc::new(SqliteSnapshotStore::new(db));
        let limit = Arc::new(AtomicU64::new(512));
        let read = limit.clone();
        let svc = SnapshotCaptureService::new(
            store.clone(),
            BlobStore::new(project.path().join(".oxplow/snapshots")),
            project.path().to_path_buf(),
            std::sync::Arc::new(crate::vcs::GitProvider::default()),
            TEST_STREAM,
            SizeLimit::new(move || read.load(Ordering::SeqCst)),
            oxplow_fs_watch::WorkspaceFilter::default(),
        )
        .with_settle_duration(Duration::ZERO)
        .with_predrain_delay(Duration::ZERO);
        let newest = |path: &'static str| {
            let store = store.clone();
            async move { store.list_for_path(path).await.unwrap().remove(0) }
        };
        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(newest("still.bin").await.storage.is_oversize());

        limit.store(4096, Ordering::SeqCst);
        let edited = project.path().join("edited.bin");
        std::fs::write(&edited, vec![1u8; 1024]).unwrap();
        svc.mark_dirty(edited, WatchEventKind::Other);
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(newest("edited.bin").await.blob_hash.is_some());

        svc.enqueue_startup_diff().await.unwrap();
        svc.request_snapshot(SnapshotTrigger::Startup)
            .await
            .unwrap();
        assert!(newest("still.bin").await.blob_hash.is_some());
    }

    // --- ContentPolicy: hashes only -----------------------------------

    /// The reader over a service's store and blobs (a primary checkout).
    fn files_for(
        svc: &SnapshotCaptureService,
        store: &Arc<SqliteSnapshotStore>,
        project: &std::path::Path,
    ) -> crate::snapshot_files::SnapshotFiles {
        let streams = Arc::new(oxplow_db::SqliteStreamStore::new(Database::in_memory()));
        crate::snapshot_files::SnapshotFiles {
            snapshots: store.clone(),
            streams,
            content: svc.content(),
            project_dir: project.to_path_buf(),
        }
    }

    fn take_by(provider: &str) -> TakeRequest {
        TakeRequest {
            provider: Some(provider.into()),
            ..SnapshotTrigger::Manual.into()
        }
    }

    /// A hashes-only take (the capture path and the startup sweep alike)
    /// records each changed file's identity and writes no blob.
    #[tokio::test]
    async fn a_hashes_only_take_writes_identities_and_no_blobs() {
        let project = tempdir().unwrap();
        std::fs::write(project.path().join("swept.txt"), "swept body").unwrap();
        let (svc, store) = svc_for(project.path()).await;
        svc.set_content_policy(ContentPolicy::HashesOnly);
        svc.enqueue_startup_diff().await.unwrap();
        let first = svc
            .request_snapshot(take_by("hashes"))
            .await
            .unwrap()
            .unwrap();
        std::fs::write(project.path().join("marked.txt"), "marked body").unwrap();
        svc.mark_dirty(project.path().join("marked.txt"), WatchEventKind::Other);
        let second = svc
            .request_snapshot(take_by("hashes"))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first, second);

        for (path, body) in [("swept.txt", "swept body"), ("marked.txt", "marked body")] {
            let rows = store.list_for_path(path).await.unwrap();
            assert_eq!(rows.len(), 1, "{path}");
            let hash = BlobStore::hash(body.as_bytes());
            assert_eq!(rows[0].storage, SnapshotStorage::Oxplow);
            assert_eq!(rows[0].blob_hash.as_deref(), Some(hash.as_str()));
            // Its identity is the hash, with no bytes behind it.
            let tree = store.tree_at(second).await.unwrap();
            assert_eq!(tree[path].content_hash.as_deref(), Some(hash.as_str()));
            assert!(!svc.inner.blobs.has(&hash), "{path} wrote a blob");
        }
    }

    /// Two hashes-only snapshots diff to exactly what changed between
    /// them, and an unchanged tree returns its parent, under either policy.
    #[tokio::test]
    async fn hashes_only_snapshots_diff_and_dedupe_like_kept_ones() {
        use oxplow_domain::ChangeStatus;
        for policy in [ContentPolicy::Keep, ContentPolicy::HashesOnly] {
            let project = tempdir().unwrap();
            let (svc, store) = svc_for(project.path()).await;
            svc.set_content_policy(policy);
            let write = |name: &str, body: &str| {
                let full = project.path().join(name);
                std::fs::write(&full, body).unwrap();
                svc.mark_dirty(full, WatchEventKind::Other);
            };
            write("keep.txt", "same");
            write("edit.txt", "v1");
            write("gone.txt", "bye");
            let a = svc.request_snapshot(take_by("p")).await.unwrap().unwrap();
            write("edit.txt", "v2");
            write("new.txt", "hello");
            std::fs::remove_file(project.path().join("gone.txt")).unwrap();
            svc.mark_dirty(project.path().join("gone.txt"), WatchEventKind::Other);
            let b = svc.request_snapshot(take_by("p")).await.unwrap().unwrap();
            let mut changes: Vec<_> = store
                .diff_snapshots(Some(a), b)
                .await
                .unwrap()
                .into_iter()
                .map(|c| (c.path, c.status))
                .collect();
            changes.sort_by(|x, y| x.0.cmp(&y.0));
            assert_eq!(
                changes,
                vec![
                    ("edit.txt".to_string(), ChangeStatus::Modified),
                    ("gone.txt".to_string(), ChangeStatus::Deleted),
                    ("new.txt".to_string(), ChangeStatus::Added),
                ],
                "{policy:?}"
            );
            // Nothing changed: the parent, however often it is asked.
            assert_eq!(svc.request_snapshot(take_by("p")).await.unwrap(), Some(b));
            // Rewriting a file with the same bytes is no change either.
            write("keep.txt", "same");
            assert_eq!(svc.request_snapshot(take_by("p")).await.unwrap(), Some(b));
        }
    }

    /// The op says who took it and whether it kept contents; a read at a
    /// hashes-only snapshot is `NoContents`, not `Expired`, while a kept
    /// file whose blob was pruned stays `Expired`.
    #[tokio::test]
    async fn the_op_records_provider_and_contents_and_a_read_tells_never_kept_from_pruned() {
        use crate::snapshot_files::SnapshotFileError;
        let project = tempdir().unwrap();
        let (svc, store) = svc_for(project.path()).await;
        let files = files_for(&svc, &store, project.path());
        let write = |name: &str, body: &str| {
            let full = project.path().join(name);
            std::fs::write(&full, body).unwrap();
            svc.mark_dirty(full, WatchEventKind::Other);
        };

        write("kept.txt", "kept body");
        let kept = svc
            .request_snapshot(take_by("oxplow"))
            .await
            .unwrap()
            .unwrap();
        svc.set_content_policy(ContentPolicy::HashesOnly);
        write("hashed.txt", "hashed body");
        let hashed = svc
            .request_snapshot(take_by("hashes"))
            .await
            .unwrap()
            .unwrap();

        let kept_op = store.op_for_snapshot(kept).await.unwrap().unwrap();
        assert_eq!(kept_op.provider.as_deref(), Some("oxplow"));
        assert!(kept_op.contents);
        let hashed_op = store.op_for_snapshot(hashed).await.unwrap().unwrap();
        assert_eq!(hashed_op.provider.as_deref(), Some("hashes"));
        assert!(!hashed_op.contents);

        // What was kept reads, even at a later hashes-only snapshot.
        assert_eq!(
            files
                .read_file_at_snapshot(hashed, "kept.txt")
                .await
                .unwrap()
                .as_deref(),
            Some(&b"kept body"[..])
        );
        // What was never kept says so, naming who took it.
        match files.read_file_at_snapshot(hashed, "hashed.txt").await {
            Err(SnapshotFileError::NoContents { snapshot, provider }) => {
                assert_eq!((snapshot, provider.as_deref()), (hashed, Some("hashes")));
            }
            other => panic!("expected NoContents, got {other:?}"),
        }
        // One wording for every reader (MCP, restore): who took it, and how
        // to keep contents.
        let message = files
            .read_file_at_snapshot(hashed, "hashed.txt")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("`hashes`") && message.contains("choose Keep every version"),
            "{message}"
        );
        // The same by file row.
        let row = store.list_for_path("hashed.txt").await.unwrap().remove(0);
        assert!(matches!(
            files.read_file_snapshot(row.id).await,
            Err(SnapshotFileError::NoContents { .. })
        ));
        // A kept file whose blob retention pruned is expired, not never kept.
        svc.inner
            .blobs
            .gc(&Default::default(), std::time::SystemTime::now())
            .unwrap();
        assert!(matches!(
            files.read_file_at_snapshot(kept, "kept.txt").await,
            Err(SnapshotFileError::Expired)
        ));
    }

    /// The registry hands its policy to the services it has and the ones
    /// it registers later.
    #[tokio::test]
    async fn the_registry_sets_the_policy_on_every_service() {
        let project = tempdir().unwrap();
        let db = Database::in_memory();
        let reg = crate::snapshot_capture_registry::SnapshotCaptureRegistry::new(
            crate::snapshot_capture_registry::SnapshotCaptureRegistryConfig {
                snapshot_store: Arc::new(SqliteSnapshotStore::new(db)),
                blobs: BlobStore::new(project.path().join(".oxplow/snapshots")),
                vcs: std::sync::Arc::new(crate::vcs::GitProvider::default()),
                max_file_bytes: 1_000_000.into(),
                build_output: Default::default(),
            },
        );
        let stream = |id: i64| oxplow_domain::Stream {
            id: StreamId::new(id),
            kind: oxplow_domain::StreamKind::Primary,
            title: "t".into(),
            branch: "main".into(),
            branch_ref: "refs/heads/main".into(),
            branch_source: "main".into(),
            worktree_path: project.path().to_string_lossy().into(),
            working_pane: String::new(),
            talking_pane: String::new(),
            working_session_id: String::new(),
            talking_session_id: String::new(),
            host: oxplow_domain::HostId::LOCAL,
            custom_prompt: None,
            created_at: Timestamp::from_unix_ms(0),
            updated_at: Timestamp::from_unix_ms(0),
            archived_at: None,
        };
        let early = reg.register(&stream(1)).unwrap();
        assert_eq!(early.content_policy(), ContentPolicy::Keep);
        reg.set_content_policy(ContentPolicy::HashesOnly);
        let late = reg.register(&stream(2)).unwrap();
        assert_eq!(early.content_policy(), ContentPolicy::HashesOnly);
        assert_eq!(late.content_policy(), ContentPolicy::HashesOnly);
        reg.set_content_policy(ContentPolicy::Keep);
        assert_eq!(late.content_policy(), ContentPolicy::Keep);
    }
}
