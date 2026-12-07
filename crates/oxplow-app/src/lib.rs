//! Application services / use-cases layer.
//!
//! Constructs the dependency graph: Database → store impls →
//! services. The Tauri command crate and the MCP crate both call into
//! this layer; they never reach into infrastructure crates directly.
//!
//! Held inside `Arc<Services>` and registered as Tauri state. Methods
//! on `Services` are the high-level "use cases" the IPC layer calls.

pub mod advisories;
pub mod agent_context;
pub mod agent_observer;
mod agent_overhead;
pub mod agent_path;
pub mod agent_policy;
pub mod agent_prompt;
pub mod agent_sessions;
pub mod agent_stall_watch;
pub mod agent_status_derive;
pub mod agent_tools;
pub mod ai_calls;
pub mod ai_compute;
pub mod ai_service;
pub mod assets;
pub mod attribution;
pub mod background_task;
pub mod blob_store;
pub mod boot;
pub mod branch_reconciler;
pub mod built_in_pages;
pub mod bundled_extensions;
pub mod capabilities;
#[cfg(test)]
mod catalog_datasets_tests;
pub mod change_analysis;
pub(crate) mod change_diff;
pub mod change_reactor;
pub mod churn;
pub mod client_host;
pub mod client_reports;
pub mod code_analysis;
pub mod code_intel;
pub mod code_intel_conformance;
pub mod code_quality_runner;
pub mod collection;
pub mod collection_coverage;
pub mod collector_runner;
pub mod collector_triggers;
pub mod commands;
pub mod commit_indexer;
pub mod commit_links;
pub mod component_bundles;
pub mod component_http;
pub mod config_reactors;
pub mod config_service;
pub mod config_watch;
pub mod conformance;
pub mod context_watch;
pub mod contribution_health;
pub mod credential_lint;
#[cfg(test)]
mod cte_read_guard_tests;
pub mod daemon_supervisor;
pub mod datasets_changed;
pub mod diagnostics;
pub mod duplication_scan;
pub mod effect_triggers;
pub mod effective_config;
pub mod effects;
pub mod entity_metrics;
pub mod event_bodies;
pub mod event_lineage;
pub mod event_pump;
#[cfg(test)]
mod event_view_tests;
pub mod events;
pub mod extension;
pub mod external_process;
#[cfg(test)]
mod file_derived_tests;
pub mod file_ref_version;
#[cfg(test)]
pub(crate) mod filesystem_conformance;
pub(crate) mod filesystems;
pub(crate) mod folder_roots;
pub mod grants;
pub mod harness_conformance;
pub mod harnesses;
pub mod hook_ingest;
pub mod indexer;
pub mod kind_search;
pub mod link_check;
pub mod live_datasets;
#[cfg(test)]
mod live_datasets_tests;
pub mod lsp_diagnostics;
#[cfg(test)]
mod lsp_fake;
pub mod lsp_installer;
pub mod lsp_sessions;
pub mod metric_bucket;
pub mod metric_cube;
pub mod metric_engine;
pub mod metric_findings;
pub mod metric_grid;
pub mod metric_scaffold;
pub mod metric_visibility;
#[cfg(test)]
mod metrics_authoring_tests;
pub mod metrics_service;
pub(crate) mod models;
pub mod net_sandbox;
pub mod observe_conformance;
pub(crate) mod observer_triggers;
pub mod on_demand;
pub mod otlp_ingest;
pub mod otlp_tokens;
#[cfg(test)]
mod outcome_plan_tests;
pub mod output_activity;
pub mod pacing;
pub mod page_ref_backfill;
pub mod pages;
pub mod param_pattern;
pub(crate) mod pin_drift;
pub mod post_tool_reactors;
pub mod providers;
#[cfg(test)]
mod reading_data_tests;
#[cfg(test)]
mod real_watch_tests;
pub(crate) mod record_reads;
pub mod recovery;
pub(crate) mod ref_drift;
pub mod ref_moves;
pub mod ref_read;
pub mod ref_resolver;
pub(crate) mod request_analysis;
#[cfg(test)]
mod review_plan_tests;
pub(crate) mod revision_tree;
pub mod run_context;
#[cfg(test)]
mod run_context_tests;
pub(crate) mod saved_conversations;
pub mod scope_calls;
#[cfg(test)]
mod secret_values_tests;
pub mod semantic_catalog;
pub mod services;
#[cfg(test)]
mod services_tests;
pub mod session_auth;
pub mod session_outcome;
mod settings;
pub mod snapshot_capture;
pub mod snapshot_capture_registry;
pub mod snapshot_conformance;
pub mod snapshot_content;
pub mod snapshot_files;
pub mod snapshots;
#[cfg(test)]
mod source_guards;
pub mod sql_gateway;
pub(crate) mod stream_head;
#[cfg(test)]
mod stream_service_tests;
pub mod stream_watch;
#[cfg(test)]
mod subagent_tests;
pub mod symbol_collector;
pub mod symbol_resolve;
pub mod terminal_sessions;
pub mod test_conventions;
#[cfg(test)]
pub(crate) mod test_fixtures;
pub mod thread_checkpoint;
pub mod token_usage;
pub mod tool_call_reactors;
pub mod tool_calls;
pub mod trees;
pub mod turn_snapshots;
pub mod ui_push;
pub mod vcs;
#[cfg(test)]
pub mod vcs_conformance;
pub mod viz_actions;
pub mod viz_text;
pub mod vocabulary_reactor;
pub mod workspace_files;
pub mod worktrees;

pub use agent_prompt::{build_session_context_block, OtherAgent, Surroundings};
pub use events::{event_channels, EventBus, OxplowEvent};
pub use hook_ingest::{
    HookEnvelope, HookIngestError, HookIngestService, IngestOutcome, ToolDecision,
};
pub use oxplow_lsp::{LspError, LspProxy};

use oxplow_domain::vocabulary::VocabularyHandle;
use std::path::PathBuf;
use std::sync::Arc;

pub use background_task::{
    BackgroundTask, BackgroundTaskChange, BackgroundTaskChangeKind, BackgroundTaskKind,
    BackgroundTaskStatus, BackgroundTaskStore, StartInput, UpdateInput,
};

use thiserror::Error;
use tracing::info;

use std::sync::RwLock;

use oxplow_config::OxplowConfig;
use oxplow_db::{
    Database, SqliteAgentNudgeStore, SqliteAgentSessionStore, SqliteAgentTurnStore,
    SqliteCodeQualityStore, SqliteEventLogStore, SqliteFactStore, SqlitePageRefStore,
    SqlitePageVisitStore, SqliteSearchStore, SqliteSnapshotStore, SqliteStreamStore,
    SqliteThreadStore, SqliteTokenUsageStore, SqliteUsageStore,
};
use oxplow_domain::stores::AgentStatusStore;
use oxplow_session::{StreamService, ThreadService, WorkspaceLayout};

#[derive(Debug, Error)]
pub enum AppInitError {
    #[error("config: {0}")]
    Config(#[from] oxplow_config::ConfigError),
    #[error("db: {0}")]
    Db(#[from] oxplow_db::DbInitError),
    #[error("contribution run recovery: {0}")]
    ContributionRunRecovery(oxplow_domain::DomainError),
    #[error("session: {0}")]
    Session(#[from] oxplow_session::SessionError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("capabilities: {0}")]
    Capabilities(String),
    #[error("extensions: {0}")]
    Extensions(String),
}

/// One project's paths: its checkout (`project_dir`) and every file under
/// it or in its local-state folder ([`oxplow_config::layout::Layout`]).
#[derive(Debug, Clone)]
pub struct AppLayout {
    pub project_dir: PathBuf,
    pub paths: oxplow_config::layout::Layout,
}

impl AppLayout {
    /// The project at `project_dir`, its local state in its own `.oxplow/`:
    /// for tests and the SDK's throwaway projects only. Everywhere else the
    /// state is under the home ([`boot::local_state_move`]).
    pub fn in_checkout(project_dir: impl Into<PathBuf>) -> Self {
        Self::new(oxplow_config::layout::Layout::in_checkout(project_dir))
    }

    pub fn new(paths: oxplow_config::layout::Layout) -> Self {
        Self {
            project_dir: paths.checkout().to_path_buf(),
            paths,
        }
    }

    /// Path of the per-project single-instance lock file.
    pub fn instance_lock_path(&self) -> PathBuf {
        self.paths.instance_lock()
    }
}

/// Ensure the checkout's `.oxplow/` exists and carries a `.gitignore` that
/// keeps only what the team shares.
///
/// Creates `state_dir` (recursively) and drops a `.gitignore` that ignores
/// everything in it except `project.yaml` and the `.gitignore` itself:
/// extension sources stay ignored until shared (`extension_deploy::share`
/// adds their lines), and the marker files and the checkout's
/// `instance.lock` are never tracked. Idempotent: an existing `.gitignore`
/// is left untouched. Whether the folder as a whole is tracked is the host
/// repo's call (its root `.gitignore`); oxplow doesn't manage that.
pub fn ensure_state_dir(state_dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let gitignore = state_dir.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(gitignore, "*\n!.gitignore\n!project.yaml\n")?;
    }
    Ok(())
}

/// Make `checkout` an oxplow project (`oxplow_config::is_project`): its
/// `.oxplow/` with the `.gitignore`, and a `project.yaml` that names the
/// project. Idempotent.
pub fn init_project(checkout: &std::path::Path) -> std::io::Result<()> {
    ensure_state_dir(&checkout.join(oxplow_config::OXPLOW_STATE_DIR))?;
    oxplow_config::local_state::ensure_project_id(checkout)
        .map_err(|e| std::io::Error::other(format!("cannot name the project: {e}")))?;
    Ok(())
}

/// Try to take the per-project single-instance lock. On success the
/// held [`std::fs::File`] is returned — keep it alive for the whole
/// process (the OS releases the advisory lock when it drops). `None`
/// means another live oxplow process already holds it, so this process
/// must not boot a second `Services` on the same `local.sqlite`
/// (double fs/git watchers + a serialized SQLite writer lock).
pub fn try_acquire_instance_lock(layout: &AppLayout) -> std::io::Result<Option<std::fs::File>> {
    use fs2::FileExt;
    std::fs::create_dir_all(layout.paths.state_dir())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(layout.instance_lock_path())?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// The locks a process running a project holds for its whole life: its
/// state folder's instance lock and the checkout's own
/// (`Layout::checkout_lock`).
pub struct ProjectLocks {
    _instance: std::fs::File,
    _checkout: Option<std::fs::File>,
}

/// Who holds a project's lock already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Another process with this home (its state folder's lock).
    Here,
    /// Another oxplow on the checkout: one with another home, or an older
    /// one.
    Checkout,
}

/// Take both of a project's locks ([`ProjectLocks`]), or say who holds one.
pub fn try_acquire_project_locks(
    layout: &AppLayout,
) -> std::io::Result<Result<ProjectLocks, Taken>> {
    use fs2::FileExt;
    let Some(instance) = try_acquire_instance_lock(layout)? else {
        return Ok(Err(Taken::Here));
    };
    let checkout = match layout.paths.checkout_lock() {
        None => None,
        Some(path) => {
            let file = open_checkout_lock(&path)?;
            match file.try_lock_exclusive() {
                Ok(()) => Some(file),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    return Ok(Err(Taken::Checkout))
                }
                Err(e) => return Err(e),
            }
        }
    };
    Ok(Ok(ProjectLocks {
        _instance: instance,
        _checkout: checkout,
    }))
}

/// Open the checkout's own lock (`Layout::checkout_lock`), made when
/// missing. A commit controls what is there, so a link is never followed
/// and anything but a regular file (a folder, a link) is refused.
pub fn open_checkout_lock(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let refuse = || {
        std::io::Error::other(format!(
            "{} is not a regular file (a commit may have put a folder or a link there); \
             remove it, then open the project again",
            path.display()
        ))
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => return Err(refuse()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|e| match e.raw_os_error() {
        #[cfg(unix)]
        Some(libc::ELOOP) => refuse(),
        _ => e,
    })?;
    if !file.metadata()?.is_file() {
        return Err(refuse());
    }
    Ok(file)
}

/// Whether another process holds the checkout's own lock
/// (`Layout::checkout_lock`): an oxplow with another home, or an older one.
pub fn is_checkout_locked(layout: &oxplow_config::layout::Layout) -> bool {
    // A link or a folder there is no lock (and a link is never followed):
    // the process that opens the project refuses it.
    layout.checkout_lock().is_some_and(|path| {
        std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) && is_locked(&path)
    })
}

fn is_locked(path: &std::path::Path) -> bool {
    use fs2::FileExt;
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return false; // no lock file → never opened (or not yet)
    };
    // Taken here → nobody else held it; dropping it releases it at once.
    file.try_lock_exclusive().is_err()
}

/// Non-destructive probe: is `layout`'s project held — its instance lock,
/// or the checkout's own lock ([`is_checkout_locked`])? Backs
/// [`wait_for_project_unlock`].
pub fn is_project_locked(layout: &oxplow_config::layout::Layout) -> bool {
    is_locked(&layout.instance_lock()) || is_checkout_locked(layout)
}

/// Wait for `layout`'s locks to come free, up to `timeout`.
/// Returns whether it did.
///
/// Used before starting a daemon for a project whose previous one is
/// ending (its app's stdin closed, so it is stopping on its own): starting
/// a replacement while the old one still holds the lock just makes the new
/// daemon exit. Polls the lock
/// itself rather than the pid — the lock is the thing that has to be
/// free, and a zombie pid would still look alive.
pub fn wait_for_project_unlock(
    layout: &oxplow_config::layout::Layout,
    timeout: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !is_project_locked(layout) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(test)]
mod instance_lock_tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_releases() {
        let dir = tempfile::tempdir().unwrap();
        let layout = AppLayout::in_checkout(dir.path());

        let held = try_acquire_instance_lock(&layout).unwrap();
        assert!(held.is_some(), "first acquire succeeds");
        assert!(
            is_project_locked(&oxplow_config::layout::Layout::in_checkout(dir.path())),
            "probe sees the lock while held"
        );

        drop(held);
        assert!(
            !is_project_locked(&oxplow_config::layout::Layout::in_checkout(dir.path())),
            "probe is clear once the lock is released"
        );
    }

    /// Two homes give one checkout two state folders: the checkout's own
    /// lock still lets only one of them run it, and an older oxplow
    /// (which held only the checkout's lock) is seen.
    #[test]
    fn one_checkout_runs_in_one_home_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("app");
        std::fs::create_dir_all(checkout.join(".oxplow")).unwrap();
        let a = AppLayout::new(oxplow_config::layout::Layout::new(
            &checkout,
            dir.path().join("home-a/projects/prj-1"),
        ));
        let b = AppLayout::new(oxplow_config::layout::Layout::new(
            &checkout,
            dir.path().join("home-b/projects/prj-1"),
        ));
        let held = try_acquire_project_locks(&a).unwrap().unwrap();
        assert!(matches!(
            try_acquire_project_locks(&a).unwrap(),
            Err(Taken::Here)
        ));
        assert!(matches!(
            try_acquire_project_locks(&b).unwrap(),
            Err(Taken::Checkout)
        ));
        assert!(is_project_locked(&b.paths), "another home's holder is seen");
        drop(held);
        assert!(!is_project_locked(&b.paths));
        let _b = try_acquire_project_locks(&b).unwrap().unwrap();
        // An in-checkout layout has one lock, which is both.
        let own = tempfile::tempdir().unwrap();
        let _own = try_acquire_project_locks(&AppLayout::in_checkout(own.path()))
            .unwrap()
            .unwrap();
    }

    #[test]
    fn unopened_project_is_not_locked() {
        let dir = tempfile::tempdir().unwrap();
        // No instance lock yet.
        assert!(!is_project_locked(
            &oxplow_config::layout::Layout::in_checkout(dir.path())
        ));
    }

    /// The common case: no daemon is ending, nothing holds the lock, so
    /// the new one can start at once.
    #[test]
    fn waiting_on_a_free_lock_returns_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        assert!(wait_for_project_unlock(
            &oxplow_config::layout::Layout::in_checkout(dir.path()),
            std::time::Duration::from_secs(5)
        ));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "a free lock should not be waited on"
        );
    }

    /// A lock that never frees has to time out rather than hang the
    /// window that's trying to open.
    #[test]
    fn waiting_on_a_held_lock_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let layout = AppLayout::in_checkout(dir.path());
        let _held = try_acquire_instance_lock(&layout).unwrap().unwrap();

        assert!(!wait_for_project_unlock(
            &oxplow_config::layout::Layout::in_checkout(dir.path()),
            std::time::Duration::from_millis(150)
        ));
    }

    /// The point of the wait: a lock released while we're waiting is
    /// picked up, not slept through.
    #[test]
    fn waiting_returns_as_soon_as_the_lock_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let layout = AppLayout::in_checkout(dir.path());
        let held = try_acquire_instance_lock(&layout).unwrap().unwrap();

        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(held);
        });
        assert!(wait_for_project_unlock(
            &oxplow_config::layout::Layout::in_checkout(dir.path()),
            std::time::Duration::from_secs(5)
        ));
        releaser.join().unwrap();
    }

    #[test]
    fn ensure_state_dir_writes_gitignore_tracking_only_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join(".oxplow");

        ensure_state_dir(&state_dir).unwrap();

        assert!(state_dir.is_dir());
        let gitignore = std::fs::read_to_string(state_dir.join(".gitignore")).unwrap();
        // Ignore everything except the shareable config (and the gitignore).
        assert_eq!(gitignore, "*\n!.gitignore\n!project.yaml\n");
    }

    /// Making a project leaves a `project.yaml` that names it, so the folder
    /// is a project, and a second call changes nothing.
    #[test]
    fn init_project_makes_a_folder_a_project() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!oxplow_config::is_project(dir.path()));

        init_project(dir.path()).unwrap();

        assert!(oxplow_config::is_project(dir.path()));
        let id = oxplow_config::local_state::project_id(dir.path()).unwrap();
        init_project(dir.path()).unwrap();
        assert_eq!(
            oxplow_config::local_state::project_id(dir.path()).as_deref(),
            Some(id.as_str())
        );
    }

    #[test]
    fn ensure_state_dir_is_idempotent_and_preserves_existing_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join(".oxplow");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join(".gitignore"), "custom\n").unwrap();

        ensure_state_dir(&state_dir).unwrap();

        let gitignore = std::fs::read_to_string(state_dir.join(".gitignore")).unwrap();
        assert_eq!(
            gitignore, "custom\n",
            "existing .gitignore is not clobbered"
        );
    }
}

/// What differs between the app and [`Services::in_memory`]: this
/// machine's keychain and global config dir (stand-ins in tests), and how
/// long a failed provider waits before restarting.
struct MachineEnv {
    secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
    config_dir: Option<PathBuf>,
    /// A failed provider's first restart wait (doubling from there).
    provider_backoff: std::time::Duration,
    /// How long a provider's `check` or `invoke` may take.
    provider_call_timeout: std::time::Duration,
    /// How long a provider asked to `shutdown` has to exit.
    provider_shutdown_grace: std::time::Duration,
    /// The most records a provider's read streams between checkpoints.
    provider_max_uncheckpointed: usize,
    /// How long a code-intelligence request waits for its language server.
    lsp_request_timeout: std::time::Duration,
    /// The environment a provider's declared `env` is read from: this
    /// process's, or the one a test or `extension test` run names.
    host_env: providers::host::HostEnv,
    /// Where `files:` folders outside the project are: this machine's home
    /// and harness folders, or (a test) a folder of the test's own.
    outside: folder_roots::Outside,
}

/// All the long-lived services oxplow needs to serve a UI.
///
/// Registered with Tauri as `tauri::State<Arc<Services>>`, so the
/// renderer never clones `Services` directly — every reader bumps the
/// `Arc` refcount instead. The inner pieces (PtyManager, EventBus,
/// SqliteSnapshotStore, etc.) all derive `Clone` and route through
/// shared owner tasks via `mpsc`/`broadcast`, so even an accidental
/// `Services.clone()` doesn't spawn a duplicate runtime — it just
/// hands out another sender into the same backing task.
pub struct Services {
    pub(crate) global_config_dir: PathBuf,
    pub config: Arc<RwLock<OxplowConfig>>,
    pub db: Database,
    pub layout: AppLayout,
    pub streams: StreamService,
    pub threads: ThreadService,
    pub stream_store: Arc<SqliteStreamStore>,
    pub thread_store: Arc<SqliteThreadStore>,
    /// A thread's agent sessions (`agent_session`).
    pub agent_session_store: Arc<SqliteAgentSessionStore>,
    /// The event log (`.context/data-model.md` "event_log"). Producers
    /// append inside their own transaction via `event_log_store::append_tx`;
    /// this handle is for reads and the pump.
    pub event_log_store: Arc<SqliteEventLogStore>,
    /// The one way a query reaches the semantic layer (P4.1).
    pub sql: sql_gateway::SqlGateway,
    /// When each dataset last changed (P4.6); `datasets_changed::spawn` keeps
    /// it and announces `DatasetsChanged`.
    pub dataset_watermarks: Arc<datasets_changed::DatasetWatermarks>,
    /// The assets (P7.B1): derived data recomputed when its input tables
    /// change — the metric cube; `datasets_changed::spawn` tells them.
    pub assets: assets::Assets,
    /// The page runs windows have open, re-run as the change loop says
    /// what changed (`pages::open_runs`).
    pub page_runs: pages::open_runs::PageRuns,
    /// Every event `type@v` the log accepts, with its schema. Core types
    /// at boot; extension types join when their manifests load.
    pub vocabulary: VocabularyHandle,
    /// Delivers the log to its consumers (checkpoints, dead letters).
    /// Producers `wake()` it after they commit; `boot.rs` spawns the loop.
    pub event_pump: Arc<event_pump::EventPump>,
    /// Loaded extensions per worktree root, reloaded when a file under
    /// `.oxplow/extensions/` or the project config changes.
    pub extension_catalog: Arc<extension::extension_catalog::ExtensionCatalog>,
    pub jobs: Arc<extension::job_runs::JobRuns>,
    pub extension_secrets: Arc<extension::extension_secrets::ExtensionSecrets>,
    /// Shared activation and reader boundary. Every service that reads a
    /// generation holds it; boot activates the first one (a repairable
    /// baseline), and until then they serve the current load.
    pub extension_activation: Arc<extension::extension_activation::ExtensionActivation>,
    /// Custom components' bundles as their frames loaded them, by version:
    /// what the daemon serves a frame, and what its invoke names.
    pub component_bundles: Arc<component_bundles::ComponentBundles>,
    /// The primary worktree's extensions' SQL datasets, and their errors (P4.9).
    /// Rebuilds `vocabulary` from the primary worktree's extensions, and
    /// their refused declarations (P8.D3).
    pub vocabulary_service: Arc<vocabulary_reactor::VocabularyService>,
    /// The command bus: the one write path (`.context/commands.md`).
    pub commands: Arc<commands::CommandBus>,
    /// The agent harnesses the project's extensions declare, by key.
    pub harnesses: oxplow_domain::agent::registry::HarnessRegistry,
    /// Where each folder root of an extension's `files:` is on this machine
    /// ([`Self::folder_base`]).
    pub(crate) folder_roots: Arc<folder_roots::FolderRoots>,
    /// Where the harnesses' saved conversations are read: the machine's,
    /// or a throwaway's stand-in (`saved_conversations`).
    pub saved_conversations: Arc<saved_conversations::SavedConversations>,
    /// Each agent session's bearer: who a hook, an export or an MCP call
    /// comes from (`.context/agent-model.md` "Caller identity").
    pub session_auth: Arc<session_auth::SessionAuth>,
    /// Every capability's implementations and which is active.
    pub capabilities: Arc<capabilities::CapabilityRegistry>,
    /// The snapshot implementations, and the one the project uses
    /// (`snapshots::CoreSnapshots` for both built-ins).
    pub snapshots: Arc<oxplow_domain::snapshot::SnapshotRegistry>,
    /// The enabled external provider instances (`.context/providers.md`).
    pub providers: Arc<providers::ProviderRegistry>,
    /// Enabled extensions' `commands:` on the bus (P6b).
    pub extension_commands: Arc<extension::extension_commands::ExtensionCommands>,
    /// Filled once services are in an `Arc`: what the operations that
    /// reach across services (effects, the agent's reads) run against.
    pub services_slot: commands::util::ServicesSlot,
    /// The extension checks `oxplow-sdk` implements (the host that links it
    /// installs them).
    pub extension_checks: commands::agent_reads::extensions::ExtensionChecksSlot,
    /// The daemon's line to its window: the window's capabilities' calls.
    pub client_host: Arc<client_host::ClientHost>,
    /// Which collectors feed which datasets (`collection_coverage`).
    pub feeds: Arc<collection_coverage::Feeds>,
    /// The shared models the enabled extensions declare and fill
    /// (`.context/models.md`).
    pub models: models::Models,
    /// The programming languages the enabled extensions declare
    /// (`extension::language_set`), swapped beside `models`.
    pub languages: extension::language_set::LanguagesHandle,
    /// What the enabled extensions say makes a test (`test_conventions:`).
    pub test_conventions: test_conventions::TestConventionsHandle,
    pub page_visit_store: Arc<SqlitePageVisitStore>,
    pub usage_store: Arc<SqliteUsageStore>,
    pub code_quality_store: Arc<SqliteCodeQualityStore>,
    pub snapshot_store: Arc<SqliteSnapshotStore>,
    /// Unified site-wide search index (FTS5/BM25). Written by the search
    /// kinds' assets (`kind_search.rs`) and, for files, the `search.index`
    /// consumer (`indexer.rs`); read by the `search` IPC/MCP surface.
    pub search_store: Arc<SqliteSearchStore>,
    /// Per-stream snapshot capture registry. Holds one service per
    /// active stream (each watching its own worktree). Callers that know which stream they're acting on `get(&stream_id)`
    /// here; those about the primary stream's worktree (the oxwiki watcher)
    /// use `snapshot_captures.primary()`.
    pub snapshot_captures: snapshot_capture_registry::SnapshotCaptureRegistry,
    /// Each stream's one file watch.
    pub stream_watches: stream_watch::StreamWatchRegistry,
    pub agent_status_store: Arc<dyn AgentStatusStore>,
    pub agent_turn_store: Arc<SqliteAgentTurnStore>,
    /// What the person's windows show: their tabs per thread (`client_reports`).
    pub client_reports: Arc<client_reports::ClientReports>,
    /// The devices connected now, as they named themselves (`client_reports::devices`).
    pub client_devices: Arc<client_reports::devices::ClientDevices>,
    /// Durable atomic fact layer — the unified metric substrate
    /// (the V38 `metric_*` cluster is retired, T-E3). Producers write facts
    /// here; the read surface aggregates them through `metric_engine`.
    pub fact_store: Arc<SqliteFactStore>,
    /// Aggregation engine over `fact_store` (metrics-as-specs).
    pub metric_engine: metric_engine::MetricEngine,
    /// The metric-ancestry resolver — ONE instance shared by the
    /// engine's fact fold and the cube builder's seed, so the two can never
    /// disagree on what a branch sees.
    pub metric_visibility: Arc<metric_visibility::VisibilityResolver>,
    /// Runs config-declared `metrics:` gauges into the substrate (P3):
    /// seeds definitions, runs on-snapshot/manual triggers.
    pub metrics: metrics_service::MetricsService,
    /// Persisted agent nudges (report-less-run / coverage-target) — the
    /// human-facing record of what oxplow steered the agent to do.
    pub nudge_store: Arc<SqliteAgentNudgeStore>,
    /// A stream's terminals: shells in its worktree, as rows.
    pub terminal_store: Arc<oxplow_db::SqliteTerminalStore>,
    /// Extension-source entity data + run state (see `collector_runner`).
    pub collector_store: Arc<oxplow_db::SqliteCollectorStore>,
    /// Runs collectors (the `oxplow.collector.sync` command and the scheduler).
    pub collector_runner: collector_runner::CollectorRunner,
    /// The person's left-nav layout (P6.G1).
    pub panel_layout_store: oxplow_db::SqlitePanelLayoutStore,
    /// The person's page memory and app preferences (`ui_preference`).
    pub ui_preference_store: oxplow_db::SqliteUiPreferenceStore,
    /// Each device's tabs of each thread.
    pub tab_session_store: Arc<oxplow_db::tab_session_store::TabSessionStore>,
    /// Tabs an agent opened for a device that was away.
    pub tab_queue_store: Arc<oxplow_db::tab_queue_store::TabQueueStore>,
    /// Persisted agent tool calls (`v_tool_call` and derived views).
    pub tool_call_store: Arc<oxplow_db::SqliteToolCallStore>,
    /// Git history and branches (`v_commit`, `v_branch`, …).
    pub git_store: Arc<oxplow_db::SqliteGitStore>,
    pub diagnostic_store: Arc<oxplow_db::SqliteDiagnosticStore>,
    /// The symbol index (`v_symbol`), written by the symbol collector.
    pub symbol_store: oxplow_db::SqliteSymbolStore,
    /// One HEAD reconcile at a time per stream ([`stream_head::reconcile`]):
    /// a boot pass and a HEAD move reading HEAD in turn, so the last write
    /// is the newest HEAD. Per stream: one worktree's commit (its git read,
    /// its hashing) never holds up another's takes.
    pub stream_head_locks: stream_head::HeadLocks,
    /// One symbol-index restate at a time ([`symbol_collector::backfill`]):
    /// two pack toggles close together would otherwise interleave, and the
    /// first to finish mark the index current for a set that has moved on.
    pub symbol_backfill: Arc<tokio::sync::Mutex<()>>,
    /// Oxplow's own model calls by role (`v_ai_call` records each one).
    pub ai: Arc<ai_service::AiService>,
    /// Recorded AI computations over `ai` (`ai_result`).
    pub ai_compute: Arc<ai_compute::AiCompute>,
    /// Stored change analysis (`v_change*`) and its producer state.
    pub change_store: Arc<oxplow_db::SqliteChangeStore>,
    pub change_analyzer: Arc<change_analysis::ChangeAnalyzer>,
    /// Reads an analysed change's changed lines (`change_diff`).
    pub change_diffs: Arc<change_diff::ChangeDiffReader>,
    /// Runs extension advisories for the hooks (see `advisories`).
    pub advisories: Arc<advisories::AdvisoryRunner>,
    pub request_analysis_store: Arc<oxplow_db::SqliteRequestAnalysisStore>,
    /// Secrets store (the OS keychain in the app): AI provider keys and
    /// extension-source credentials. Values never go to the UI or agents.
    pub secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
    /// Collection engine (passive Bash-hook detection + coverage ingest).
    pub collection: collection::CollectionService,
    /// Per-turn agent token usage parsed from the hook transcript.
    pub token_usage_store: Arc<SqliteTokenUsageStore>,
    /// Captures token usage on Stop from the agent transcript.
    pub token_usage: token_usage::TokenUsageService,
    /// Logs an agent's OTLP token exports as `agent.tokens.reported`.
    pub otlp_ingest: otlp_ingest::OtlpIngestService,
    /// Unified cross-page reference graph. Every writer that owns a
    /// source's slice mirrors its outbound URIs into this store
    /// at write time; the reader IPC (`list_backlinks` /
    /// `list_outbound`) exposes the inverse view.
    pub page_ref_store: Arc<SqlitePageRefStore>,
    pub hook_ingest: HookIngestService,
    pub background_tasks: BackgroundTaskStore,
    pub pty: oxplow_pty::PtyManager,
    pub blobs: blob_store::BlobStore,
    /// Reads a captured file's bytes from whichever store holds them.
    pub snapshot_content: snapshot_content::SnapshotContent,
    pub lsp_sessions: lsp_sessions::LspSessionManager,
    /// Code intelligence from the language servers (`.context/lsp.md`).
    pub code_intel: Arc<dyn oxplow_domain::code_intel::CodeIntelligence>,
    /// The write guard, shared by every agent transport (the hook route,
    /// the Codex observer).
    pub agent_policy: Arc<agent_policy::AgentPolicy>,
    /// Recording and prompt context shared by every agent transport.
    pub agent_context: Arc<agent_context::AgentContext>,
    /// Bumped when the log records a fact an agent's context reads
    /// (`context_watch`): a session without a prompt hook rebuilds its
    /// context on it.
    pub context_changes: tokio::sync::watch::Sender<u64>,
    /// Open Codex observer sessions. Sessions get a
    /// `agent_observer::host::ServicesObserverHost` holding `Services` weakly.
    pub observer: Arc<agent_observer::manager::ObserverManager>,
    pub lsp_installer: lsp_installer::LspInstallerService,
    pub terminal_sessions: terminal_sessions::TerminalSessionRegistry,
    /// Shared per-thread PTY liveness, written by the terminal forwarder
    /// and read by the agent stall watchdog.
    pub output_activity: output_activity::OutputActivity,
    pub recovery: recovery::RecoveryService,
    pub events: EventBus,
    /// Git's own operations beyond the capability (rebase, ignore,
    /// change scopes, ref labels, …); the same provider as `vcs`.
    pub git: vcs::GitProvider,
    /// The VCS capability (`.context/vcs.md`): git, as a provider.
    pub vcs: Arc<dyn oxplow_domain::vcs::Vcs>,
    /// Which directory each stream works in.
    pub worktrees: Arc<worktrees::WorktreeRouter>,
    /// Every version of a workspace's tree — working, snapshot, VCS
    /// revision — read and diffed through one interface.
    pub trees: Arc<trees::Trees>,
    /// The filesystems, by id (`.context/filesystems.md`): where a file's
    /// bytes come from. Readers name one by its id; none is `oxplow:local`.
    pub filesystems: Arc<oxplow_domain::filesystem::FileSystemRegistry>,
    /// `oxplow:temp`, the one filesystem oxplow's own code writes: `put`
    /// and `remove` (the registry's entry is the same value).
    pub temp: Arc<filesystems::temp::TempFs>,
    /// Per-file subtree records the change-scoped duplicate scan reuses
    /// between scans (`oxplow_code_dup::DupCache`, bounded in bytes).
    pub dup_cache: Arc<oxplow_code_dup::DupCache>,
    /// A stream's files: list, read, write.
    pub workspace_files: Arc<workspace_files::WorkspaceFiles>,
    /// The project's `build-output` file kinds' globs: what every workspace
    /// filter leaves out (`language_set::refresh_file_kinds` sets them).
    pub build_output: oxplow_fs_watch::BuildOutputGlobs,
    /// Keeps `stream.branch` equal to the checked-out branch; spawned at
    /// boot.
    pub branch_reconciler: Arc<branch_reconciler::BranchReconciler>,
    /// A stream's refs moved (P7.B6): what the backend's ref listeners
    /// subscribe to instead of the event bus.
    pub ref_moves: ref_moves::RefMoves,
    /// Cancelled by [`Self::shutdown`]: what every background loop
    /// ([`Self::spawn_every`]) stops on.
    stopping: tokio_util::sync::CancellationToken,
}

impl Services {
    /// Run `tick` after `first`, then again `every` after each one ends,
    /// until [`Self::shutdown`] or until the services are gone: the loop
    /// holds them only while a tick runs.
    pub fn spawn_every<F, Fut>(
        self: &Arc<Self>,
        first: std::time::Duration,
        every: std::time::Duration,
        tick: F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: Fn(Arc<Services>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let services = Arc::downgrade(self);
        let stopping = self.stopping.clone();
        tokio::spawn(async move {
            let mut wait = first;
            loop {
                tokio::select! {
                    _ = stopping.cancelled() => return,
                    _ = tokio::time::sleep(wait) => {}
                }
                let Some(svc) = services.upgrade() else {
                    return;
                };
                tokio::select! {
                    _ = stopping.cancelled() => return,
                    _ = tick(svc) => {}
                }
                wait = every;
            }
        })
    }

    /// Where `root`'s folder is on this machine (a test's: under its own
    /// folder): what a `files:` folder with that root is relative to.
    pub fn folder_base(&self, root: &oxplow_domain::folder_root::FolderRoot) -> Option<PathBuf> {
        oxplow_domain::folder_root::FolderBases::base(&*self.folder_roots, root)
    }

    /// What every background loop stops on: cancelled by [`Self::stop`]. A
    /// loop that holds part of the services (the change loop holds the
    /// database) ends only on this, never by their being dropped.
    pub fn stopping(&self) -> tokio_util::sync::CancellationToken {
        self.stopping.clone()
    }

    /// Stop the loops, the assets' recomputes and the job scheduler (a
    /// running job is cancelled),
    /// at once: what an oxplow that ends without its processes to wait for
    /// (a test's throwaway) runs, and the first part of [`Self::shutdown`].
    pub fn stop(&self) {
        self.stopping.cancel();
        self.jobs.shutdown();
        self.assets.stop();
    }

    /// Stop what runs in the background: the loops, the job scheduler (a
    /// running job is cancelled; recovery decides its end next time), and
    /// every process the daemon started outside its own process group —
    /// the provider processes, the terminals and agent PTYs (each leads a
    /// group of its own) and the LSP servers — which get two seconds,
    /// together. The daemon's `process::exit` runs no destructors, so
    /// what isn't ended here outlives it.
    pub async fn shutdown(&self) {
        self.stop();
        if tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                self.providers.shutdown_all(),
                self.terminal_sessions.close_all(),
                self.lsp_sessions.shutdown_all(),
            )
        })
        .await
        .is_err()
        {
            tracing::warn!("the daemon's processes didn't all end in time");
        }
    }

    /// The extensions under `root` as listed: loaded, with what the
    /// primary worktree's dataset compile and vocabulary refused added to
    /// each one's errors.
    pub async fn listed_extensions(
        &self,
        root: &std::path::Path,
    ) -> Vec<extension::extensions::Extension> {
        match self
            .sql
            .read_generation(async {
                let active = self.extension_catalog.get(root).to_vec();
                let active_names: std::collections::BTreeSet<_> = active
                    .iter()
                    .map(|extension| extension.name.clone())
                    .collect();
                let mut loaded = active;

                let primary = root == self.layout.project_dir;
                let problems = primary.then(|| self.extension_activation.problems());
                if let Some(problems) = &problems {
                    for extension in &mut loaded {
                        // A held extension's problems repeat its own load
                        // errors: each is said once.
                        for key in [extension.name.as_str(), "<host>"] {
                            for error in problems.get(key).into_iter().flatten() {
                                if !extension.errors.iter().any(|d| d.same_as(error)) {
                                    extension.errors.push(error.clone());
                                }
                            }
                        }
                    }
                }

                // Keep changed candidate owners visible for repair without
                // exposing their new runtime contributions before activation.
                for candidate in self
                    .extension_catalog
                    .snapshot(root)
                    .extensions()
                    .iter()
                    .filter(|candidate| !active_names.contains(&candidate.name))
                {
                    let mut pending = candidate.clone();
                    pending.enabled = false;
                    extension::extensions::clear_contributions(&mut pending);
                    pending
                        .errors
                        .push(oxplow_domain::diagnostic::Diagnostic::error(
                            "activation.candidate",
                            "candidate changes are not active until extension activation succeeds",
                        ));
                    if let Some(problems) = &problems {
                        for key in [pending.name.as_str(), "<host>"] {
                            for error in problems.get(key).into_iter().flatten() {
                                if !pending.errors.iter().any(|d| d.same_as(error)) {
                                    pending.errors.push(error.clone());
                                }
                            }
                        }
                    }
                    loaded.push(pending);
                }
                loaded
            })
            .await
        {
            Ok(loaded) => loaded,
            Err(_) => {
                let mut unavailable = self
                    .extension_catalog
                    .unpinned(root, "no generation is available to pin")
                    .to_vec();
                for extension in &mut unavailable {
                    extension.enabled = false;
                    extension::extensions::clear_contributions(extension);
                    extension
                        .errors
                        .push(oxplow_domain::diagnostic::Diagnostic::error(
                            "activation.unavailable",
                            "extension activation is unavailable",
                        ));
                }
                unavailable
            }
        }
    }

    /// Reading and restoring captured files (`snapshot_files`).
    pub fn snapshot_files(&self) -> snapshot_files::SnapshotFiles {
        snapshot_files::SnapshotFiles {
            snapshots: self.snapshot_store.clone(),
            streams: self.stream_store.clone(),
            content: self.snapshot_content.clone(),
            project_dir: self.layout.project_dir.clone(),
        }
    }

    /// The tree a thread works in: its stream's worktree (a sibling
    /// directory for a worktree stream), else the project dir. What its
    /// tool paths are relative to (policy claims).
    /// What running a thread's advisories needs.
    pub fn advisory_deps(&self) -> advisories::AdvisoryDeps {
        advisories::AdvisoryDeps {
            layout: self.layout.paths.clone(),
            advisories: self.advisories.clone(),
            thread_store: self.thread_store.clone(),
            worktrees: self.worktrees.clone(),
            extension_catalog: self.extension_catalog.clone(),
            db: self.db.clone(),
            sql: self.sql.clone(),
            collection: self.collection.clone(),
            capabilities: self.capabilities.clone(),
            config: self.config.clone(),
            global_config_dir: self.global_config_dir.clone(),
        }
    }

    pub async fn thread_worktree(&self, thread: &oxplow_domain::ThreadId) -> PathBuf {
        use oxplow_domain::stores::{StreamStore as _, ThreadStore as _};
        let project = self.layout.project_dir.clone();
        let Some(t) = self.thread_store.get(thread).await.ok().flatten() else {
            return project;
        };
        self.stream_store
            .list()
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.id == t.stream_id)
            .map(|s| PathBuf::from(s.worktree_path))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(project)
    }

    /// Bootstrap. Run once at app startup. `secrets` is where keys,
    /// tokens and the approval key live: the OS keychain for the shipped
    /// daemon, always; memory only for the browser suite's
    /// `oxplow-daemon-sim`.
    pub fn boot(
        layout: AppLayout,
        secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
    ) -> Result<Self, AppInitError> {
        ensure_state_dir(&layout.paths.shared_dir())?;
        std::fs::create_dir_all(layout.paths.state_dir())?;
        // The person commits the id, so every clone names the project alike.
        oxplow_config::local_state::ensure_project_id(&layout.project_dir)
            .map_err(|e| std::io::Error::other(format!("cannot name the project: {e}")))?;
        let config = oxplow_config::load_project_config(&layout.paths)?;
        info!(project = %layout.project_dir.display(), "config loaded");

        let db = Database::open(layout.paths.db())?;
        db.transaction_now(|tx| oxplow_db::contribution_run_store::interrupt_unfinished_tx(tx))
            .map_err(AppInitError::ContributionRunRecovery)?;
        let machine = MachineEnv {
            secrets,
            config_dir: oxplow_config::global_config_dir(),
            provider_backoff: std::time::Duration::from_secs(1),
            provider_call_timeout: std::time::Duration::from_secs(60),
            provider_shutdown_grace: std::time::Duration::from_secs(5),
            provider_max_uncheckpointed: 10_000,
            lsp_request_timeout: std::time::Duration::from_secs(30),
            host_env: providers::host::process_env(),
            outside: folder_roots::Outside::machine(),
        };
        Self::build(layout, config, db, machine)
    }

    /// Shared construction core for [`Self::boot`] and
    /// [`Self::in_memory`]: every store, service, and registry is
    /// wired here, in dependency order, exactly once. The two
    /// entrypoints differ only in how they resolve the layout,
    /// config, and `Database` handle.
    fn build(
        layout: AppLayout,
        config: OxplowConfig,
        db: Database,
        machine: MachineEnv,
    ) -> Result<Self, AppInitError> {
        let stream_store = Arc::new(SqliteStreamStore::new(db.clone()));
        let thread_store = Arc::new(SqliteThreadStore::new(db.clone()));
        let page_ref_store = Arc::new(SqlitePageRefStore::new(db.clone()));
        let vocabulary = VocabularyHandle::core();
        let agent_session_store = Arc::new(SqliteAgentSessionStore::with_vocabulary(
            db.clone(),
            vocabulary.clone(),
        ));
        let event_log_store = Arc::new(SqliteEventLogStore::new(db.clone(), vocabulary.clone()));
        let extension_activation =
            Arc::new(extension::extension_activation::ExtensionActivation::new());
        // The languages the enabled extensions declare, swapped in at each
        // activation: the structural merge, code analysis and the LSP
        // services read them.
        let languages = extension::language_set::LanguagesHandle::default();
        let sql = sql_gateway::SqlGateway::new(db.clone())
            .with_languages(languages.clone())
            .with_vocabulary(vocabulary.clone())
            .with_activation(extension_activation.clone());
        let event_bus = EventBus::new();
        // A live dataset's event re-runs the open runs that read it.
        let page_runs = pages::open_runs::PageRuns::default();
        event_bus.reach_open_runs(page_runs.clone());
        let ref_moves = ref_moves::RefMoves::new(event_bus.clone());
        let models = models::Models::default();
        let config_arc = Arc::new(RwLock::new(config));
        // The agent harnesses, by key; filled from the declarations below.
        let harnesses = oxplow_domain::agent::registry::HarnessRegistry::new();
        let folder_roots = Arc::new(folder_roots::FolderRoots::new(
            layout.project_dir.clone(),
            layout.paths.extension_files(),
            machine.outside.clone(),
            harnesses.clone(),
        ));
        let event_pump = Arc::new(event_pump::EventPump::new(
            db.clone(),
            (*event_log_store).clone(),
            vec![
                Arc::new(tool_call_reactors::ToolCallProjection),
                Arc::new(record_reads::RecordFileReads {
                    models: models.clone(),
                    project_dir: layout.project_dir.clone(),
                    roots: folder_roots.clone(),
                    vocabulary: vocabulary.clone(),
                }),
                Arc::new(ref_drift::RefDrift {
                    vocabulary: vocabulary.clone(),
                }),
                // The log's facts the renderer hears (P7.B6).
                Arc::new(ui_push::UiPush {
                    events: event_bus.clone(),
                }),
            ],
        ));
        let page_visit_store = Arc::new(SqlitePageVisitStore::new(db.clone()));
        let usage_store = Arc::new(SqliteUsageStore::new(db.clone()));
        let code_quality_store = Arc::new(SqliteCodeQualityStore::new(db.clone()));
        // Git-backed snapshot rows are hashed lazily into the one content
        // identity space (xxh3) the first time a comparison needs them
        // (`.context/data-model.md` "snapshot + file_snapshot"). Every
        // worktree shares the repo's object db, so the primary dir serves
        // any stream's OIDs.
        // The project's `build-output` file kinds, which every filter judges by
        // (`language_set::refresh_file_kinds` sets them).
        let build_output = oxplow_fs_watch::BuildOutputGlobs::default();
        let vcs: Arc<dyn oxplow_domain::vcs::Vcs> = Arc::new(
            vcs::GitProvider::with_languages(languages.clone())
                .with_build_output(build_output.clone()),
        );
        let blobs = blob_store::BlobStore::new(layout.paths.snapshots());
        let snapshot_content = snapshot_content::SnapshotContent::new(
            blobs.clone(),
            vcs.object_store(&layout.project_dir),
        );
        let snapshot_store = Arc::new({
            let content = snapshot_content.clone();
            SqliteSnapshotStore::with_vocabulary(db.clone(), vocabulary.clone())
                .with_content_hasher(Arc::new(move |oid: &str| content.object_content_hash(oid)))
        });
        let search_store = Arc::new(SqliteSearchStore::new(db.clone()));
        let client_devices = Arc::new(client_reports::devices::ClientDevices::default());
        let client_reports = Arc::new(client_reports::ClientReports::new(client_devices.clone()));
        let agent_status_store: Arc<dyn AgentStatusStore> = Arc::new(
            oxplow_db::SqliteAgentStatusStore::new(db.clone(), vocabulary.clone()),
        );
        let agent_turn_store = Arc::new(SqliteAgentTurnStore::with_vocabulary(
            db.clone(),
            vocabulary.clone(),
        ));
        let fact_store = Arc::new(SqliteFactStore::new(db.clone()));
        let metric_visibility = Arc::new(metric_visibility::VisibilityResolver::new(
            SqliteSnapshotStore::new(db.clone()),
            vcs.revision_graph(&layout.project_dir),
        ));
        let metric_engine = metric_engine::MetricEngine::new(SqliteFactStore::new(db.clone()))
            .with_layer(sql.clone())
            .with_visibility(metric_visibility.clone());
        let dataset_watermarks = Arc::new(datasets_changed::DatasetWatermarks::default());
        let assets = assets::Assets::new(db.clone(), assets::COALESCE);
        let sql = sql
            .with_engine(metric_engine.clone())
            .with_watermarks(dataset_watermarks.clone());
        let nudge_store = Arc::new(SqliteAgentNudgeStore::new(db.clone()));
        let terminal_store = Arc::new(oxplow_db::SqliteTerminalStore::new(db.clone()));
        let collector_store = Arc::new(oxplow_db::SqliteCollectorStore::new(db.clone()));
        let tool_call_store = Arc::new(oxplow_db::SqliteToolCallStore::new(db.clone()));
        let git_store = Arc::new(oxplow_db::SqliteGitStore::new(db.clone()));
        let diagnostic_store = Arc::new(oxplow_db::SqliteDiagnosticStore::new(db.clone()));
        let symbol_store = oxplow_db::SqliteSymbolStore::new(db.clone());
        let request_analysis_store =
            Arc::new(oxplow_db::SqliteRequestAnalysisStore::new(db.clone()));
        let change_store = Arc::new(oxplow_db::SqliteChangeStore::new(db.clone()));

        let workspace_layout = WorkspaceLayout::for_project(&layout.project_dir);
        let streams = StreamService::new(
            workspace_layout,
            vcs.clone(),
            stream_store.clone(),
            thread_store.clone(),
        );
        let threads = ThreadService::new(thread_store.clone());

        let hook_ingest = HookIngestService::new(
            db.clone(),
            vocabulary.clone(),
            layout.project_dir.clone(),
            event_bus.clone(),
        )
        .with_event_pump(event_pump.clone());
        let recovery_svc = recovery::RecoveryService::new(agent_turn_store.clone(), db.clone());

        let pty = oxplow_pty::PtyManager::spawn();
        // Lazily-built per-(stream, language) LSP proxies. Spawn cost
        // is paid on first request, not at boot.
        // The model providers foundation declares, registered with the
        // other declarations below.
        let model_providers = oxplow_ai::client::ModelProviders::default();
        let ai = Arc::new(
            ai_service::AiService::new(
                model_providers.clone(),
                Arc::new(oxplow_db::SqliteAiCallStore::new(db.clone())),
                crate::settings::store(
                    &layout.paths,
                    &machine
                        .config_dir
                        .clone()
                        .unwrap_or_else(|| layout.paths.global_fallback()),
                    machine.secrets.clone(),
                    &[],
                )
                .map_err(|e| {
                    AppInitError::Config(oxplow_config::ConfigError::Invalid(e.to_string()))
                })?,
            )
            .with_activation(extension_activation.clone()),
        );
        let ai_compute = Arc::new(ai_compute::AiCompute::new(
            ai.clone(),
            oxplow_db::SqliteAiResultStore::new(db.clone()),
        ));
        let lsp = lsp_sessions::LspSessionManager::new(config_arc.clone(), languages.clone());
        // A stream's language servers end with it, however it was archived.
        {
            let lsp = lsp.clone();
            streams.on_ended(Arc::new(move |id| {
                let lsp = lsp.clone();
                Box::pin(async move { lsp.drop_for_stream(&id.to_string()).await })
            }));
        }
        let lsp_installer_svc = lsp_installer::LspInstallerService::new(&layout.paths, lsp.clone());
        if let Err(e) = futures::executor::block_on(lsp_installer_svc.replay_into_sessions()) {
            tracing::warn!(?e, "lsp installer manifest replay failed");
        }
        // Shared PTY liveness — the terminal forwarder stamps it, the
        // stall watchdog reads it.
        let output_activity = output_activity::OutputActivity::new();
        let terminal_sessions =
            terminal_sessions::TerminalSessionRegistry::new(pty.clone(), output_activity.clone());
        terminal_sessions.set_liveness({
            let devices = client_devices.clone();
            Arc::new(move |connection| devices.away_for(connection))
        });
        let worktrees = Arc::new(worktrees::WorktreeRouter::new(
            layout.project_dir.clone(),
            stream_store.clone(),
        ));
        let code_intel: Arc<dyn oxplow_domain::code_intel::CodeIntelligence> =
            Arc::new(code_intel::LspProvider::new(
                lsp.clone(),
                worktrees.clone(),
                (*diagnostic_store).clone(),
                machine.lsp_request_timeout,
            ));
        let workspace_files = Arc::new(workspace_files::WorkspaceFiles::new(
            worktrees.clone(),
            vcs.clone(),
            event_bus.clone(),
            build_output.clone(),
        ));
        let branch_reconciler = Arc::new(branch_reconciler::BranchReconciler::new(
            worktrees.clone(),
            vcs.clone(),
            stream_store.clone(),
            ref_moves.clone(),
        ));
        let git = vcs::GitProvider::with_languages(languages.clone());
        let trees = Arc::new(trees::Trees::new(
            vcs.clone(),
            snapshot_store.clone(),
            blobs.clone(),
            build_output.clone(),
        ));
        let filesystems = Arc::new(oxplow_domain::filesystem::FileSystemRegistry::new());
        filesystems.register(Arc::new(filesystems::local::LocalFs::new(
            trees.clone(),
            worktrees.clone(),
            workspace_files.clone(),
            languages.clone(),
        )));

        // Snapshot capture singleton — owned here so anything in
        // Services can request snapshots. The fs-watcher, startup sweep, and
        // cleanup loop are spawned by the host binary (main.rs).
        let max_bytes = config_arc
            .read()
            .as_ref()
            .map(|c| c.snapshot_max_file_bytes)
            .unwrap_or(5 * 1024 * 1024);
        // Snapshot capture is per-stream: each worktree gets its own
        // service so fs-watch sees edits in the right tree. The
        // registry holds them all and is the lookup point for any
        // code that knows the stream it's acting on.
        let primary_stream = futures::executor::block_on(streams.ensure_primary())?;
        let snapshot_captures = snapshot_capture_registry::SnapshotCaptureRegistry::new(
            snapshot_capture_registry::SnapshotCaptureRegistryConfig {
                vcs: vcs.clone(),
                snapshot_store: snapshot_store.clone(),
                blobs: blobs.clone(),
                max_file_bytes: max_bytes,
                build_output: build_output.clone(),
            },
        );
        let stream_watches = stream_watch::StreamWatchRegistry::new(
            streams.clone(),
            snapshot_captures.clone(),
            vcs.clone(),
            event_bus.clone(),
            ref_moves.clone(),
        );
        // Register every active stream. Streams whose worktree no
        // longer exists on disk (orphaned) are silently skipped — the
        // registry's `register` returns None for those.
        let active_streams = futures::executor::block_on(streams.list_streams())?;
        for s in &active_streams {
            snapshot_captures.register(s);
        }
        snapshot_captures.set_primary(primary_stream.id);
        // Built before the metric runner, which reports whole-tree collector sweeps
        // through it.
        let background_tasks = BackgroundTaskStore::new();
        bridge_background_task_events(&background_tasks, &event_bus);

        // The metric runner (fact collectors → substrate). Holds leaf Arcs
        // only (never `Arc<Services>`); the `collector.triggers` consumer
        // hands it events, and its catalog loop is spawned in `boot.rs`.
        let extension_catalog = Arc::new(
            extension::extension_catalog::ExtensionCatalog::for_project_with_global(
                &layout.paths,
                machine.config_dir.clone(),
            ),
        );
        let temp = Arc::new(
            filesystems::temp::TempFs::new(layout.paths.temp()).with_languages(languages.clone()),
        );
        filesystems.register(temp.clone());
        filesystems.register(Arc::new(
            filesystems::extensions::ExtensionsFs::new(
                layout.paths.clone(),
                extension_catalog.clone(),
            )
            .with_languages(languages.clone()),
        ));
        // The service is built before the catalog: its AI profiles are
        // whatever the active extensions declare, read live.
        ai.set_profiles({
            let catalog = extension_catalog.clone();
            let root = layout.project_dir.clone();
            Arc::new(move || {
                extension::extensions::ai_profiles::profiles_of(
                    &catalog.unpinned(&root, "profiles are read from declarations"),
                )
            })
        });
        let saved_conversations = Arc::new(saved_conversations::SavedConversations::default());
        let services_slot = commands::util::ServicesSlot::default();
        // The live datasets (`live_datasets`) read these when a query names them.
        sql.live_datasets().bind(live_datasets::LiveSources {
            layout: layout.paths.clone(),
            global_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
            ai: ai.clone(),
            lsp: lsp.clone(),
            worktrees: worktrees.clone(),
            project: collector_runner::project_key(&layout.project_dir),
            collector_store: collector_store.clone(),
            db: db.clone(),
            vocabulary: event_log_store.vocabulary().clone(),
            secrets: machine.secrets.clone(),
            catalog: extension_catalog.clone(),
            config: config_arc.clone(),
            workspace_files: workspace_files.clone(),
            streams: stream_store.clone(),
            harnesses: harnesses.clone(),
            vcs: vcs.clone(),
            saved_conversations: saved_conversations.clone(),
            services: services_slot.clone(),
        });
        let extension_secrets = Arc::new(extension::extension_secrets::ExtensionSecrets::new(
            extension_catalog.clone(),
            &layout.project_dir,
            machine.secrets.clone(),
            sql.clone(),
        ));
        let jobs = Arc::new(extension::job_runs::JobRuns::new(
            extension::job_runs::JobsDependencies {
                db: db.clone(),
                catalog: extension_catalog.clone(),
                root: layout.project_dir.clone(),
                ai: ai_compute.clone(),
                threads: thread_store.clone(),
                vocabulary: vocabulary.clone(),
                sql: sql.clone(),
            },
        ));
        // A query's result says which collectors feed what it read and how
        // they stand, and the catalog generation it ran against.
        let feeds = Arc::new(collection_coverage::Feeds::default());
        let extension_services = Arc::new(
            extension::extension_services::ExtensionServices::new(
                extension_catalog.clone(),
                &layout.paths,
            )
            .with_roots(folder_roots.clone())
            .with_links(link_check::LinkDeps {
                project_dir: layout.project_dir.clone(),
                vcs: vcs.clone(),
                db: db.clone(),
                vocabulary: vocabulary.clone(),
            }),
        );
        let sql = sql.with_collection(sql_gateway::Collection {
            ai: ai.clone(),
            jobs: jobs.clone(),
            feeds: feeds.clone(),
            db: db.clone(),
            services: extension_services.clone(),
            catalog: extension_catalog.clone(),
            layout: layout.paths.clone(),
            global_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
            secrets: machine.secrets.clone(),
        });
        // Every capability's implementations (`capabilities`): core's (the
        // VCS here, knowledge once it's built), what the project's
        // extensions declare, and running provider instances'.
        let capabilities = Arc::new(
            capabilities::CapabilityRegistry::new(
                [capabilities::Implementation {
                    capability: "vcs".into(),
                    id: vcs.rev_kind().into(),
                    title: vcs.rev_kind().into(),
                    extension: None,
                    source: capabilities::Source::Core,
                    features: serde_json::to_value(vcs.features())
                        .unwrap_or(serde_json::Value::Null),
                    offered: true,
                    icon: None,
                    config: serde_json::json!({}),
                    description: None,
                }]
                .into_iter()
                .chain(filesystems::implementations())
                .collect(),
                vocabulary.clone(),
            )
            .with_project(
                extension_catalog.clone(),
                layout.project_dir.clone(),
                extension_activation.clone(),
            ),
        );
        // The snapshot implementations: core's own (every version), what
        // the extensions declare (changes only), resolved from the config
        // as it is now; the captures follow the active one's policy.
        let snapshot_files = snapshot_files::SnapshotFiles {
            snapshots: snapshot_store.clone(),
            streams: stream_store.clone(),
            content: snapshot_content.clone(),
            project_dir: layout.project_dir.clone(),
        };
        let snapshots = {
            let (config, capabilities) = (config_arc.clone(), capabilities.clone());
            Arc::new(oxplow_domain::snapshot::SnapshotRegistry::new(Arc::new(
                move || {
                    capabilities
                        .active(&config_service::read_config(&config), snapshots::CAPABILITY)
                },
            )))
        };
        snapshots::apply_active_policy(&snapshots, &snapshot_captures);
        let hook_ingest =
            hook_ingest.with_turn_snapshots(Arc::new(turn_snapshots::CaptureTurnSnapshots {
                snapshots: snapshots.clone(),
                threads: thread_store.clone(),
                config: config_arc.clone(),
            }));
        // An agent's PTY exiting ends its session (Codex posts no SessionEnd).
        terminal_sessions.ingest_exits_into(hook_ingest.clone());
        let metrics = metrics_service::MetricsService::new(
            snapshot_store.clone(),
            snapshot_content.clone(),
            vcs.clone(),
            config_arc.clone(),
            layout.paths.clone(),
        )
        .with_fact_store(fact_store.clone())
        .with_background_tasks(background_tasks.clone())
        .with_extension_catalog(extension_catalog.clone())
        .with_snapshot_captures(snapshot_captures.clone())
        .with_run_log(collector_runner::RunLog {
            db: db.clone(),
            vocabulary: event_log_store.vocabulary().clone(),
            layer: sql.clone(),
        })
        .with_ai(ai_compute.clone())
        .with_languages(languages.clone());
        // What an agent's context reads changing: sessions without a
        // prompt hook inject it between turns.
        let (context_changes, _) = tokio::sync::watch::channel(0u64);
        event_pump.register_async(Arc::new(context_watch::ContextChanges {
            changed: context_changes.clone(),
            contexts_declared: {
                let (catalog, root) = (extension_catalog.clone(), layout.project_dir.clone());
                Arc::new(move || {
                    catalog
                        .live_snapshot(&root)
                        .extensions()
                        .iter()
                        .any(|e| e.enabled && !e.contexts.is_empty())
                })
            },
        }));
        // oxplow-foundation's resources, built in, until the service's first
        // pass adds every enabled extension's (and what its models make text
        // recognize: a store's ids, `tsk42`, a bare `[[slug]]`).
        vocabulary.swap(oxplow_domain::vocabulary::Vocabulary::core());
        let vocabulary_service = Arc::new(vocabulary_reactor::VocabularyService);
        let agent_policy = Arc::new(agent_policy::AgentPolicy);
        let commands = Arc::new(
            commands::CommandBus::new(
                db.clone(),
                (*event_log_store).clone(),
                agent_policy.clone(),
                event_pump.clone(),
            )
            .with_activation(extension_activation.clone())
            .with_sql_gateway(sql.clone())
            // Only an open thread may change the workspace; an unknown or
            // closed one may not.
            .with_write_gate({
                let threads = thread_store.clone();
                Arc::new(move |thread| {
                    let threads = threads.clone();
                    Box::pin(async move {
                        use oxplow_domain::stores::ThreadStore as _;
                        matches!(threads.get(&thread).await, Ok(Some(t)) if t.is_open())
                    })
                })
            })
            // Offered and run only while what it needs is active.
            .with_capabilities(capabilities.clone(), config_arc.clone()),
        );
        // Composition (P6b.A1): several Tx commands as one run.
        commands
            .register(commands::compose::sequence_command())
            .expect("command.sequence registers");
        // A turn's end take becomes a `thread.checkpoint` a policy reads.
        event_pump.register_async(Arc::new(thread_checkpoint::ThreadCheckpointConsumer {
            log: (*event_log_store).clone(),
            sql: sql.clone(),
        }));
        event_pump.register_async(Arc::new(snapshots::SnapshotSwitch {
            registry: snapshots.clone(),
            captures: snapshot_captures.clone(),
        }));
        let config_target = commands::config_commands::ConfigTarget {
            global_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
            secrets: machine.secrets.clone(),
            catalog: Some(extension_catalog.clone()),
            config: config_arc.clone(),
            layout: layout.paths.clone(),
            events: event_bus.clone(),
            extra_definitions: Vec::new(),
        };
        for command in commands::vcs::ops(commands::vcs::VcsTarget {
            vcs: vcs.clone(),
            git: vcs::GitProvider::with_languages(languages.clone()),
            worktrees: worktrees.clone(),
            events: event_bus.clone(),
            ref_moves: ref_moves.clone(),
        }) {
            commands.add_op(command).expect("vcs ops register");
        }
        let observer = Arc::new(agent_observer::manager::ObserverManager::new());
        let session_auth = Arc::new(session_auth::SessionAuth::new());
        let session_processes = agent_sessions::SessionProcesses::new(
            observer.clone(),
            terminal_sessions.clone(),
            session_auth.clone(),
        );
        for command in commands::thread::ops(session_processes.clone())
            .into_iter()
            .chain(commands::agent_session::ops(
                config_target.clone(),
                harnesses.clone(),
                session_processes.clone(),
                observer.clone(),
                capabilities.clone(),
            ))
            .chain(commands::hint::ops())
            .chain(commands::terminal::ops(
                db.clone(),
                terminal_store.clone(),
                terminal_sessions.clone(),
            ))
            .chain(commands::ui::ops())
            .chain(commands::op_error::ops())
            .chain(commands::stream::ops(commands::stream::StreamDeps {
                streams: streams.clone(),
                snapshot_captures: snapshot_captures.clone(),
                stream_watches: stream_watches.clone(),
                ref_moves: ref_moves.clone(),
                threads: thread_store.clone(),
                sessions: agent_session_store.clone(),
                processes: session_processes.clone(),
                log: event_log_store.clone(),
                search: search_store.clone(),
                worktrees: worktrees.clone(),
                db: db.clone(),
                terminals: terminal_store.clone(),
                terminal_sessions: terminal_sessions.clone(),
            }))
        {
            commands.add_op(command).expect("core ops register");
        }
        let providers = providers::ProviderRegistry::new(
            providers::HostDeps {
                layout: layout.paths.clone(),
                project: collector_runner::project_key(&layout.project_dir),
                secrets: machine.secrets.clone(),
                config: config_arc.clone(),
                catalog: extension_catalog.clone(),
                activation: extension_activation.clone(),
                db: db.clone(),
                sql: sql.clone(),
                log: (*event_log_store).clone(),
                host_env: machine.host_env.clone(),
                backoff: machine.provider_backoff,
                call_timeout: machine.provider_call_timeout,
                shutdown_grace: machine.provider_shutdown_grace,
                max_uncheckpointed: machine.provider_max_uncheckpointed,
                global_dir: machine.config_dir.clone(),
                events: event_bus.clone(),
                capabilities: capabilities.clone(),
                captures: snapshot_captures.clone(),
                languages: languages.clone(),
            },
            &commands,
            vec![
                Arc::new(providers::agent_harness::HarnessHost(harnesses.clone())),
                Arc::new(providers::filesystems::FileSystemsHost::new(
                    filesystems.clone(),
                    languages.clone(),
                )),
                Arc::new(providers::snapshots::SnapshotsHost {
                    registry: snapshots.clone(),
                    ledger: providers::snapshots::Ledger {
                        captures: snapshot_captures.clone(),
                        blobs: blobs.clone(),
                        files: snapshot_files.clone(),
                    },
                }),
            ],
        );
        providers.adopt_extension_secrets(extension_secrets.clone());
        // An extension's provider commands run on its instances.
        commands.set_provider_router({
            let router: Arc<dyn commands::ProviderRouter> = providers.clone();
            Arc::downgrade(&router)
        });
        let contribution_health = contribution_health::ContributionHealth::new(
            db.clone(),
            event_log_store.vocabulary().clone(),
        );
        commands
            .add_op(contribution_health::enable_op(
                contribution_health.clone(),
                Arc::downgrade(&providers),
                Arc::downgrade(&extension_activation),
            ))
            .expect("contribution.enable's op registers");
        commands
            .add_op(contribution_health::disable_op(
                contribution_health.clone(),
                Arc::downgrade(&extension_activation),
            ))
            .expect("contribution.disable's op registers");
        commands
            .add_op(contribution_health::enable_all_op(
                contribution_health.clone(),
                Arc::downgrade(&providers),
                Arc::downgrade(&extension_activation),
            ))
            .expect("contribution.enable_all's op registers");
        commands
            .add_op(providers::sync::sync_op(&providers))
            .expect("provider.sync's op registers");
        let extension_commands = Arc::new(extension::extension_commands::ExtensionCommands::new(
            &commands,
            languages.clone(),
            extension_catalog.clone(),
            layout.project_dir.clone(),
        ));
        let collection = collection::CollectionService::new(
            fact_store.clone(),
            nudge_store.clone(),
            thread_store.clone(),
            snapshot_store.clone(),
            snapshot_captures.clone(),
            worktrees.clone(),
            snapshot_content.clone(),
            vcs.clone(),
            config_arc.clone(),
            metric_engine.clone(),
        )
        .with_extensions(extension_catalog.clone())
        .with_marks(snapshots.clone())
        .with_global_dir(
            machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
        )
        .with_vocabulary(vocabulary.clone())
        .with_run_log(collector_runner::RunLog {
            db: db.clone(),
            vocabulary: event_log_store.vocabulary().clone(),
            layer: sql.clone(),
        });
        let change_diffs = Arc::new(change_diff::ChangeDiffReader::new(
            db.clone(),
            change_store.clone(),
            trees.clone(),
            worktrees.clone(),
        ));
        let collector_runner = collector_runner::CollectorRunner {
            change_diffs: change_diffs.clone(),
            trees: trees.clone(),
            global_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
            models: models.clone(),
            languages: languages.clone(),
            project_dir: layout.project_dir.clone(),
            store: collector_store.clone(),
            db: db.clone(),
            vocabulary: event_log_store.vocabulary().clone(),
            secrets: machine.secrets.clone(),
            layer: sql.clone(),
            catalog: extension_catalog.clone(),
            ai: ai_compute.clone(),
            worktrees: worktrees.clone(),
            metrics: metrics.clone(),
            collection: collection.clone(),
        };
        commands
            .add_op(collector_runner::sync_op(collector_runner.clone()))
            .expect("collector.sync's op registers");
        // A query that names a commit or a change by its keys has it made
        // first (`on_demand`), through the services once they exist.
        sql.on_demand().bind(services_slot.clone());
        let panel_layout_store = oxplow_db::SqlitePanelLayoutStore::new(db.clone());
        let ui_preference_store = oxplow_db::SqliteUiPreferenceStore::new(db.clone());
        let tab_session_store = Arc::new(oxplow_db::tab_session_store::TabSessionStore::new(
            db.clone(),
        ));
        let tab_queue_store = Arc::new(oxplow_db::tab_queue_store::TabQueueStore::new(db.clone()));
        for command in commands::config_commands::ops(config_target.clone())
            .into_iter()
            .chain(commands::agent_settings::ops(
                config_target.clone(),
                harnesses.clone(),
            ))
            .chain(commands::metric::ops(commands::metric::MetricTarget {
                config: config_target,
                metrics: metrics.clone(),
                facts: fact_store.clone(),
                primary_stream: primary_stream.id,
            }))
        {
            commands.add_op(command).expect("core ops register");
        }
        for command in commands::test_runs::ops(collection.clone())
            .into_iter()
            .chain([commands::snapshot::restore_file_op(
                snapshot_files::SnapshotFiles {
                    snapshots: snapshot_store.clone(),
                    streams: stream_store.clone(),
                    content: snapshot_content.clone(),
                    project_dir: layout.project_dir.clone(),
                },
                event_bus.clone(),
            )])
            .chain(commands::lsp::ops(commands::lsp::LspDeps {
                installer: lsp_installer_svc.clone(),
                background: background_tasks.clone(),
                events: event_bus.clone(),
            }))
        {
            commands.add_op(command).expect("core ops register");
        }
        let client_host = Arc::new(client_host::ClientHost::new(
            event_bus.clone(),
            client_devices.clone(),
        ));
        // oxplow's own commands are declared in its required extensions
        // over these operations (`commands/ops.rs`).
        for op in commands::bookmark::ops()
            .into_iter()
            .chain(commands::context_basket::ops())
            .chain(commands::job_runs::ops(jobs.clone()))
            .chain(commands::extension_services::ops(
                extension_services.clone(),
                collector_runner.clone(),
            ))
            .chain(commands::model_commands::ops(
                extension_services.clone(),
                models.clone(),
            ))
            .chain(commands::extension_state::ops(
                extension::extension_state::StateHost::new(
                    extension_catalog.clone(),
                    layout.project_dir.clone(),
                ),
            ))
            .chain(commands::effect::ops(services_slot.clone()))
            .chain(commands::delivery::ops(services_slot.clone()))
            .chain(commands::ai_settings::ops(services_slot.clone()))
            .chain(commands::host_devices::ops(services_slot.clone()))
            .chain(commands::credentials::ops(services_slot.clone()))
            .chain(commands::provider_instances::ops(services_slot.clone()))
            .chain([commands::lsp::restart_op(services_slot.clone())])
            .chain(commands::extension_deploy::ops(services_slot.clone()))
            .chain(commands::agent_reads::ops(services_slot.clone()))
            .chain(client_host::ops(&client_host, services_slot.clone()))
            .chain([
                commands::file::save_op(services_slot.clone()),
                commands::file::create_op(workspace_files.clone()),
                commands::file::create_directory_op(workspace_files.clone()),
                commands::file::rename_op(workspace_files.clone()),
                commands::file::delete_op(workspace_files.clone()),
                commands::code_rename::rename_symbol_op(services_slot.clone()),
            ])
        {
            commands.add_op(op).expect("core ops register");
        }
        let token_usage_store = Arc::new(SqliteTokenUsageStore::new(db.clone()));
        let token_usage = token_usage::TokenUsageService::new(
            token_usage_store.clone(),
            thread_store.clone(),
            agent_session_store.clone(),
            fact_store.clone(),
            harnesses.clone(),
        );
        let otlp_ingest = otlp_ingest::OtlpIngestService::new(
            db.clone(),
            vocabulary.clone(),
            event_pump.clone(),
            harnesses.clone(),
        );

        let advisories = Arc::new(advisories::AdvisoryRunner::new((*nudge_store).clone()));
        // State entity metrics re-capture as their rows move (P7.B6).
        event_pump.register_async(Arc::new(metrics_service::EntityStates {
            metrics: metrics.clone(),
        }));
        // An agent's telemetry export is counted once it is logged (P10.M2).
        event_pump.register_async(Arc::new(token_usage::OtlpTokensConsumer {
            tokens: token_usage.clone(),
        }));
        // A turn's tokens are counted when it ends (P3.7).
        event_pump.register_async(Arc::new(token_usage::TurnTokensConsumer {
            tokens: token_usage.clone(),
            turns: oxplow_db::SqliteAgentTurnStore::with_vocabulary(db.clone(), vocabulary.clone()),
        }));
        // Collection and post-tool advisories react to finished tool calls
        // on the pump (P3.6).
        event_pump.register_async(Arc::new(post_tool_reactors::CollectionConsumer {
            collection: collection.clone(),
            db: db.clone(),
        }));
        // A run reported any other way has its coverage read from its event.
        event_pump.register_async(Arc::new(post_tool_reactors::RunReportsConsumer {
            collection: collection.clone(),
        }));
        let advisory_deps = advisories::AdvisoryDeps {
            layout: layout.paths.clone(),
            advisories: advisories.clone(),
            thread_store: thread_store.clone(),
            worktrees: worktrees.clone(),
            extension_catalog: extension_catalog.clone(),
            db: db.clone(),
            sql: sql.clone(),
            collection: collection.clone(),
            capabilities: capabilities.clone(),
            config: config_arc.clone(),
            global_config_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
        };
        event_pump.register_async(Arc::new(post_tool_reactors::PostToolAdvisories {
            deps: advisory_deps.clone(),
            ordered: false,
        }));
        event_pump.register_async(Arc::new(post_tool_reactors::PostToolAdvisories {
            deps: advisory_deps.clone(),
            ordered: true,
        }));
        // Hints a turn's end raises, for the agent's next prompt.
        event_pump.register_async(Arc::new(advisories::TurnEndAdvisories {
            deps: advisory_deps,
        }));
        Ok(Self {
            global_config_dir: machine
                .config_dir
                .clone()
                .unwrap_or_else(|| layout.paths.global_fallback()),
            extension_activation,
            jobs,
            config: config_arc,
            db,
            layout,
            streams,
            threads,
            snapshot_captures,
            stream_watches,
            stream_store,
            thread_store,
            agent_session_store,
            event_log_store,
            sql,
            dataset_watermarks,
            page_runs,
            assets,
            vocabulary,
            event_pump,
            vocabulary_service,
            extension_catalog,
            extension_secrets,
            component_bundles: Arc::new(component_bundles::ComponentBundles::new()),
            extension_commands,
            services_slot,
            extension_checks: Default::default(),
            client_host,
            commands,
            harnesses,
            folder_roots,
            saved_conversations,
            session_auth,
            capabilities,
            snapshots,
            providers,
            feeds,
            models,
            languages,
            test_conventions: Default::default(),
            page_visit_store,
            usage_store,
            code_quality_store,
            snapshot_store,
            search_store,
            agent_status_store,
            agent_turn_store,
            client_reports,
            client_devices,
            fact_store,
            metric_engine,
            metric_visibility,
            metrics,
            nudge_store,
            terminal_store,
            collector_store,
            collector_runner,
            panel_layout_store,
            ui_preference_store,
            tab_session_store,
            tab_queue_store,
            tool_call_store,
            git_store,
            diagnostic_store,
            symbol_store,
            stream_head_locks: stream_head::HeadLocks::default(),
            symbol_backfill: Arc::default(),
            ai,
            ai_compute,
            secrets: machine.secrets,
            request_analysis_store,
            advisories,
            change_store,
            change_analyzer: Arc::new(change_analysis::ChangeAnalyzer::default()),
            change_diffs,
            collection,
            token_usage_store,
            token_usage,
            otlp_ingest,
            page_ref_store,
            hook_ingest,
            background_tasks,
            pty,
            blobs,
            snapshot_content,
            code_intel,
            lsp_sessions: lsp,
            agent_policy,
            agent_context: Arc::new(agent_context::AgentContext::default()),
            context_changes,
            observer,
            lsp_installer: lsp_installer_svc,
            terminal_sessions,
            output_activity,
            recovery: recovery_svc,
            events: event_bus,
            git,
            vcs,
            worktrees,
            workspace_files,
            build_output,
            branch_reconciler,
            ref_moves,
            trees,
            filesystems,
            temp,
            dup_cache: Arc::new(oxplow_code_dup::DupCache::default()),
            stopping: tokio_util::sync::CancellationToken::new(),
        })
    }

    /// Test-only constructor with an in-memory DB. Useful for the
    /// IPC layer's smoke tests where we want a real Services without
    /// hitting the filesystem. Extensions are activated as boot does
    /// (`ExtensionActivation::initialize`), so the services activate
    /// commands, models and providers through the production path; a test
    /// that writes extension files afterwards re-activates with
    /// `test_fixtures::activate`.
    pub async fn in_memory(project_dir: impl Into<PathBuf>) -> Result<Arc<Self>, AppInitError> {
        let project_dir = project_dir.into();
        let global = project_dir.join(".oxplow/global-config");
        Self::in_memory_on_machine(
            project_dir,
            global,
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
            providers::host::process_env(),
        )
        .await
    }

    /// [`Self::in_memory`] before boot's `initialize`: for a test of what
    /// happens before the first generation.
    #[cfg(test)]
    pub(crate) fn in_memory_inactive(
        project_dir: impl Into<PathBuf>,
    ) -> Result<Arc<Self>, AppInitError> {
        let project_dir = project_dir.into();
        let global = project_dir.join(".oxplow/global-config");
        Self::on_machine_inactive(
            project_dir,
            global,
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
            providers::host::process_env(),
            Database::in_memory(),
        )
    }

    /// [`Self::in_memory`] for one of several projects on one machine:
    /// `global_dir`, `secrets` and `host_env` stand in for the machine's
    /// global config dir, keychain and environment, shared by every
    /// project built on them.
    pub async fn in_memory_on_machine(
        project_dir: impl Into<PathBuf>,
        global_dir: PathBuf,
        secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
        host_env: providers::host::HostEnv,
    ) -> Result<Arc<Self>, AppInitError> {
        Self::on_machine_with_database(
            project_dir,
            global_dir,
            secrets,
            host_env,
            Database::in_memory(),
        )
        .await
    }

    /// [`Self::in_memory_on_machine`] over a database the caller opened: a
    /// test's file, reopened to see what survives a restart.
    pub async fn on_machine_with_database(
        project_dir: impl Into<PathBuf>,
        global_dir: PathBuf,
        secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
        host_env: providers::host::HostEnv,
        db: Database,
    ) -> Result<Arc<Self>, AppInitError> {
        let svc = Self::on_machine_inactive(project_dir, global_dir, secrets, host_env, db)?;
        svc.initialize_extensions().await?;
        Ok(svc)
    }

    /// Activate the first extension generation, as boot does.
    pub(crate) async fn initialize_extensions(self: &Arc<Self>) -> Result<(), AppInitError> {
        self.extension_activation
            .initialize(self.clone())
            .await
            .map_err(|e| AppInitError::Extensions(e.to_string()))
    }

    fn on_machine_inactive(
        project_dir: impl Into<PathBuf>,
        global_dir: PathBuf,
        secrets: Arc<dyn oxplow_ai::secrets::SecretStore>,
        host_env: providers::host::HostEnv,
        db: Database,
    ) -> Result<Arc<Self>, AppInitError> {
        let layout = AppLayout::in_checkout(project_dir);
        ensure_state_dir(&layout.paths.shared_dir())?;
        std::fs::create_dir_all(layout.paths.state_dir())?;
        let config =
            oxplow_config::load_project_config_with_global(&layout.paths, Some(&global_dir))?;
        // Tests never touch the real keychain or the user's ai.yaml.
        let machine = MachineEnv {
            secrets,
            config_dir: Some(global_dir.clone()),
            // A test's failing provider restarts at once.
            provider_backoff: std::time::Duration::ZERO,
            // A test's hung provider fails fast.
            provider_call_timeout: std::time::Duration::from_secs(2),
            provider_shutdown_grace: std::time::Duration::from_secs(1),
            provider_max_uncheckpointed: 100,
            lsp_request_timeout: std::time::Duration::from_secs(2),
            host_env,
            // A test never reads the person's home or an agent's folder.
            outside: folder_roots::Outside::Under(global_dir.join("outside")),
        };
        let services = Arc::new(Self::build(layout, config, db, machine)?);
        services.services_slot.fill(&services);
        Ok(services)
    }

    /// What the config commands act on, for a caller that writes settings
    /// itself (`settings_commands::write_logged`).
    pub fn config_target(&self) -> commands::config_commands::ConfigTarget {
        commands::config_commands::ConfigTarget {
            config: self.config.clone(),
            global_dir: self.global_config_dir.clone(),
            secrets: self.secrets.clone(),
            catalog: Some(self.extension_catalog.clone()),
            layout: self.layout.paths.clone(),
            events: self.events.clone(),
            extra_definitions: Vec::new(),
        }
    }

    /// Reload `.oxplow/project.yaml` from disk into the in-memory config, re-apply
    /// derived state (the script limits; the project's file kinds, and with
    /// them the snapshot filter, when `oxplow.files.kinds` moved), and emit
    /// `ConfigChanged`. Called by the config
    /// fs-watcher when the file changes out-of-band — e.g. the agent
    /// running `/oxplow:configure` writes a `testing:` block — so the
    /// edit goes live without a process restart. A full reload from disk
    /// is safe: the in-memory config is always exactly the file's content
    /// plus defaults (the same thing boot computes). A file that reads as
    /// what is applied changes nothing and announces nothing: the watcher
    /// reloads on every rescan (macOS drops events whenever a build writes
    /// thousands of files), and each `ConfigChanged` re-runs every open page
    /// that follows config.
    pub fn reload_config_from_disk(&self) -> Result<(), AppInitError> {
        let fresh = oxplow_config::load_project_config_with_global(
            &self.layout.paths,
            Some(&self.global_config_dir),
        )?;
        if *self.config.read().unwrap_or_else(|e| e.into_inner()) == fresh {
            return Ok(());
        }
        config_reactors::apply_script_limits(&fresh);
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        // No command wrote the file, so no `config.changed` reached the
        // reactors that apply a key as it moves (the file kinds restated, the
        // extension catalog and the provider instances re-read, the metrics
        // reseeded): the reload runs them, as it re-applies the script limits
        // above.
        if let (Ok(svc), Ok(runtime)) = (
            self.services_slot.get(),
            tokio::runtime::Handle::try_current(),
        ) {
            runtime.spawn(async move {
                config_reactors::reapply(&svc).await;
            });
        }
        self.events.emit(OxplowEvent::ConfigChanged);
        Ok(())
    }

    /// A metric file in the global metrics folder changed: it isn't
    /// project.yaml, so a reload would read the same config, but the metrics
    /// runner reads the global scope again on `ConfigChanged`.
    pub fn global_metrics_changed(&self) {
        self.events.emit(OxplowEvent::ConfigChanged);
    }
}

/// Forward every BackgroundTaskStore broadcast event onto the typed
/// EventBus as `OxplowEvent::BackgroundTasksChanged`. The store's own
/// channel carries finer-grained `Started`/`Updated`/`Ended` info, but
/// the renderer's coarse `backgroundTasksChanged` listener (re-fetches
/// the row and decides terminal vs non-terminal from `status`) is
/// sufficient. Without this bridge the bottom-bar indicator stays
/// silent and `awaitBackgroundTask` never resolves.
fn bridge_background_task_events(store: &BackgroundTaskStore, bus: &EventBus) {
    let mut rx = store.subscribe();
    let bus = bus.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(_) => {
                    bus.emit(OxplowEvent::BackgroundTasksChanged);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // A laggy subscriber missed some events; emit one
                    // catch-up tick so the UI re-fetches.
                    bus.emit(OxplowEvent::BackgroundTasksChanged);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn boot_creates_state_dir() {
        let project = tempdir().unwrap();
        // Init a git repo so session validation passes for any
        // future calls that go through StreamService.
        let repo = git2::Repository::init(project.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let sig = repo.signature().unwrap();
        let tree_id = {
            let mut idx = repo.index().unwrap();
            idx.write_tree().unwrap()
        };
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();

        let layout = AppLayout::in_checkout(project.path());
        let services = Services::boot(
            layout,
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
        )
        .unwrap();
        assert!(services.layout.paths.state_dir().exists());
        assert!(services.layout.paths.db().exists());
        assert!(
            oxplow_config::local_state::project_id(project.path()).is_some(),
            "the first boot names the project in its project.yaml"
        );
    }

    #[tokio::test]
    async fn boot_interrupts_an_unfinished_contribution_run() {
        use oxplow_domain::contribution::{ContributionId, ContributionKind};
        use oxplow_domain::run::{ContributionRef, Mode, RunContext};

        let project = tempdir().unwrap();
        init_git(project.path());
        let layout = AppLayout::in_checkout(project.path());
        ensure_state_dir(&layout.paths.shared_dir()).unwrap();
        {
            let db = Database::open(layout.paths.db()).unwrap();
            let run = RunContext::contribution(
                ContributionRef {
                    id: ContributionId::new("example", ContributionKind::Implementation, "check"),
                    extension: "example".into(),
                    version: None,
                    generation: None,
                    deployment: None,
                },
                oxplow_domain::Actor::System,
                Mode::External,
            );
            db.transaction_now(|tx| {
                oxplow_db::contribution_run_store::record_unlogged_tx(tx, &run, None, None)
            })
            .unwrap();
        }
        let services = Services::boot(
            layout,
            Arc::new(oxplow_ai::secrets::MemorySecrets::default()),
        )
        .unwrap();
        let outcome: String = services
            .db
            .read(|conn| {
                conn.query_row("SELECT outcome FROM contribution_run", [], |row| row.get(0))
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(outcome, "interrupted");
    }

    #[tokio::test]
    async fn in_memory_does_not_touch_disk_db() {
        let project = tempdir().unwrap();
        // ensure_primary refuses non-git dirs, so init a repo first.
        let repo = git2::Repository::init(project.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let sig = repo.signature().unwrap();
        let tree_id = {
            let mut idx = repo.index().unwrap();
            idx.write_tree().unwrap()
        };
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        let services = Services::in_memory(project.path()).await.unwrap();
        // The state dir is created (config load needs it for fallback
        // basename) but the DB is in-memory.
        assert!(services.layout.paths.state_dir().exists());
        // Writing to db should be fine; the file path will not exist.
        assert!(!services.layout.paths.db().exists());
    }

    fn init_git(dir: &std::path::Path) {
        let repo = git2::Repository::init(dir).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let sig = repo.signature().unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
    }

    /// A reload that reads what is already applied changes nothing and says
    /// nothing: the watcher reloads on every rescan (macOS drops events
    /// whenever a build writes thousands of files, even under an ignored
    /// folder), and each `ConfigChanged` re-runs every open page that
    /// follows config.
    #[tokio::test]
    async fn reloading_an_unchanged_config_announces_nothing() {
        let project = tempdir().unwrap();
        init_git(project.path());
        let services = Services::in_memory(project.path()).await.unwrap();
        let path = oxplow_config::config_path(project.path());
        std::fs::write(&path, "oxplow.snapshots.retentionDays: 3\n").unwrap();
        services.reload_config_from_disk().unwrap();
        let mut rx = services.events.subscribe_ui();
        services.reload_config_from_disk().unwrap();
        let heard = std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, OxplowEvent::ConfigChanged));
        assert!(!heard, "an unchanged reload announced ConfigChanged");
        std::fs::write(&path, "oxplow.snapshots.retentionDays: 4\n").unwrap();
        services.reload_config_from_disk().unwrap();
        let heard = std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, OxplowEvent::ConfigChanged));
        assert!(heard, "a changed reload announced nothing");
    }

    #[tokio::test]
    async fn reload_config_from_disk_picks_up_external_edits() {
        let project = tempdir().unwrap();
        init_git(project.path());
        let services = Services::in_memory(project.path()).await.unwrap();
        // Boot config has no test command.
        assert!(config_service::read_config(&services.config)
            .testing
            .command
            .is_none());

        // Simulate `/oxplow:configure` writing the file out-of-band.
        std::fs::write(
            oxplow_config::config_path(project.path()),
            "oxplow.testing.command: cargo test\n",
        )
        .unwrap();

        services.reload_config_from_disk().unwrap();

        let cfg = config_service::read_config(&services.config);
        assert_eq!(
            cfg.testing.command.as_deref(),
            Some("cargo test"),
            "in-memory config should reflect the on-disk edit after reload"
        );
    }

    /// P5.A1: every `External` command — one that runs outside
    /// the bus's transaction, against a system the bus doesn't own — is
    /// listed here on purpose. Adding one means deciding that its system
    /// owns the state, and saying which system in its summary.
    #[tokio::test]
    async fn the_external_commands_are_the_reviewed_ones() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let services = Services::in_memory(dir.path()).await.unwrap();
        assert_eq!(
            services.commands.external_commands(),
            [
                // Agent reads of live state, each an operation of a read scope
                // (`commands/agent_reads`): they change no record. A model call
                // is recorded as the computation it was.
                "oxplow.agent.set_prompt_append",
                "oxplow.agent.set_setting",
                "oxplow.ai.decide",
                // Settings → AI: the user-global ai.yaml and the keychain,
                // a person's alone.
                "oxplow.ai.remove_provider",
                "oxplow.ai.set_provider",
                "oxplow.ai.set_role",
                "oxplow.ai.summarize",
                "oxplow.ai.test_provider",
                "oxplow.capability.choose",
                "oxplow.change.ensure",
                "oxplow.code.call_hierarchy",
                "oxplow.code.definition",
                "oxplow.code.hover",
                "oxplow.code.references",
                "oxplow.code.rename",
                "oxplow.code.symbols",
                "oxplow.code.workspace_symbols",
                "oxplow.collector.preview",
                // The OS keychain, outside the database.
                "oxplow.collector.set_credential",
                // The collector's own program or script (P7.B3).
                "oxplow.collector.sync",
                // Shared settings use files/keychain outside the DB transaction.
                "oxplow.config.set",
                "oxplow.config.unset",
                "oxplow.config.update",
                // A provider's process restarts (P7.C1; was provider.enable).
                "oxplow.contribution.disable",
                "oxplow.contribution.enable",
                "oxplow.contribution.enable_all",
                // A consumer's handler runs again (the event pump owns the
                // letter; the handler may reach outside oxplow).
                "oxplow.delivery.discard",
                "oxplow.delivery.discard_all",
                "oxplow.delivery.retry",
                "oxplow.delivery.retry_all",
                // The worktree and the snapshot diff a report is checked
                // against (P8.A7).
                "oxplow.effect.backfill",
                "oxplow.effect.retry",
                "oxplow.effect.retry_all",
                // Writes the store, the settings and `.oxplow/.gitignore`.
                "oxplow.extension.deploy",
                "oxplow.extension.disable",
                "oxplow.extension.draft_status",
                "oxplow.extension.enable",
                // Page YAML in the extension source; deployment owns what runs.
                "oxplow.extension.new_dashboard",
                "oxplow.extension.remove",
                "oxplow.extension.revoke_secret",
                "oxplow.extension.rollback",
                "oxplow.extension.set_secret",
                "oxplow.extension.share",
                "oxplow.extension.unshare",
                "oxplow.extension.validate",
                "oxplow.extension.write_page",
                "oxplow.extension_files.delete",
                "oxplow.extension_files.write",
                "oxplow.extension_store.write",
                "oxplow.file.create",
                "oxplow.file.create_directory",
                "oxplow.file.delete",
                "oxplow.file.mark_build_output",
                "oxplow.file.rename",
                "oxplow.file.save",
                "oxplow.git.cherry_pick",
                "oxplow.git.ignore",
                "oxplow.git.publish",
                "oxplow.git.rebase",
                "oxplow.git.revert",
                // The host's own state (its paired devices, devices asking to pair,
                // "Allow other devices"), over its owner socket
                // (`commands/host_devices`): a person's only.
                "oxplow.host.pair",
                "oxplow.host.remove_device",
                "oxplow.host.rename_device",
                "oxplow.host.set_settings",
                // A download into <state>/lsp/, a person's call (P8.A9).
                "oxplow.lsp.install_server",
                "oxplow.lsp.remove_server",
                // The language server is a process on this machine.
                "oxplow.lsp.restart_server",
                "oxplow.metric.enable",
                "oxplow.metric.rebuild",
                // The agent's reads of live state are read-scope operations
                // (`commands/agent_reads`): they change no record.
                "oxplow.page.describe",
                "oxplow.page.find",
                "oxplow.page.list_tabs",
                "oxplow.page.open",
                "oxplow.page.renderers",
                "oxplow.page.run",
                // A page's action runs its command through the bus as the
                // page acting for the presser: the command's own record.
                "oxplow.page.run_action",
                // Keeps a view in memory and opens a tab in the window.
                "oxplow.page.show",
                // Settings → Integrations: a provider's process starts, stops
                // and is checked, and its credentials are in the OS keychain.
                "oxplow.provider.add_instance",
                "oxplow.provider.begin_sign_in",
                "oxplow.provider.cancel_sign_in",
                "oxplow.provider.check_instance",
                "oxplow.provider.complete_sign_in",
                "oxplow.provider.remove_instance",
                "oxplow.provider.set_credential",
                "oxplow.provider.set_instance",
                // The provider process's collectors (P7.A3).
                "oxplow.provider.sync",
                "oxplow.provider.turn_off_here",
                "oxplow.records.read",
                "oxplow.refs.drift",
                "oxplow.replacement.choose",
                "oxplow.search.find",
                "oxplow.skill.read",
                // Overwrites a worktree file (P8.A9).
                "oxplow.snapshot.restore_file",
                "oxplow.sql.query",
                // A stream's worktree and its capture service (P8.A4).
                "oxplow.stream.archive",
                "oxplow.stream.create",
                // A run's capture, through the collection service (P8.A8).
                "oxplow.terminal.close",
                "oxplow.test.record_run",
                "oxplow.vcs.blame",
                "oxplow.vcs.branches",
                "oxplow.vcs.checkout_branch",
                "oxplow.vcs.commit",
                "oxplow.vcs.delete_branch",
                "oxplow.vcs.diff",
                "oxplow.vcs.discard",
                "oxplow.vcs.fetch",
                "oxplow.vcs.log",
                "oxplow.vcs.merge",
                "oxplow.vcs.merge_out",
                "oxplow.vcs.pull",
                "oxplow.vcs.push",
                "oxplow.vcs.rename_branch",
                "oxplow.vcs.resolve_conflict",
                "oxplow.vcs.stage",
                "oxplow.vcs.status",
                "oxplow.vcs.uncommit",
            ]
        );
    }

    /// Every composite — whose calls decide, per input, whether it runs in
    /// the transaction or as steps — is listed here on purpose, like the
    /// `External` commands.
    #[tokio::test]
    async fn the_composite_commands_are_the_reviewed_ones() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let services = Services::in_memory(dir.path()).await.unwrap();
        assert_eq!(
            services.commands.composite_commands(),
            [
                "oxplow.command.sequence",
                // The bundled extension's script commands compose their
                // calls per input.
                // Bundled's forge links: the person's browser or clipboard,
                // through `oxplow.window.open_url` / `copy_text`.
                "oxplow.forge.bitbucket",
                "oxplow.forge.copy_link",
                "oxplow.forge.github",
                "oxplow.forge.gitlab",
                // Bundled's assignment and queue order: oxplow's fields on
                // a task, through `oxplow.model.set_fields`.
                "oxplow.tasks.assign",
                "oxplow.tasks.clear_finished",
                "oxplow.tasks.reorder",
                // oxtask's commands compose a write of its own store; its
                // workflow setting a write of its own settings.
                "oxtask.task.comment",
                "oxtask.task.create",
                "oxtask.task.delete",
                "oxtask.task.link",
                "oxtask.task.move",
                "oxtask.task.restore",
                "oxtask.task.uncomment",
                "oxtask.task.unlink",
                "oxtask.task.unparent",
                "oxtask.task.update",
                "oxtask.tasks.set_workflow",
                // oxwiki's commands compose a write of its own folder.
                "oxwiki.page.delete",
                "oxwiki.page.restore",
                "oxwiki.page.write",
            ]
        );
    }
}
