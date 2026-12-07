//! Activation and reader boundary for prepared extension generations.
//! Boot adopts this boundary before exposing extension runtime consumers.

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxplow_db::TxError;
use oxplow_domain::diagnostic::Diagnostic;
use oxplow_domain::{run::RunContext, DomainError, Timestamp};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use crate::extension::extension_catalog::{CatalogSnapshot, LiveChanges};
use crate::vocabulary_reactor::VocabularyErrors;
use crate::Services;

#[derive(Default)]
struct GenerationState {
    active: Option<Arc<CatalogSnapshot>>,
    unavailable: bool,
    entities: crate::extension::extension_datasets::EntitySignature,
    /// The configuration the active datasets were compiled against.
    configs: crate::extension::extension_generation::ConfigSignature,
}

/// How often an activation waiting on readers says who they are.
const WAITING_LOG_EVERY: Duration = Duration::from_secs(10);

/// A generation reader as a waiting activation sees it: what holds it
/// (the run, or the reading future's type) and for how long.
#[derive(Debug, Clone)]
pub struct Reader {
    pub held_by: String,
    pub held_for: Duration,
}

/// The readers holding a generation now, each until its pin is dropped.
#[derive(Default)]
struct Readers {
    next: AtomicU64,
    held: parking_lot::Mutex<HashMap<u64, (Cow<'static, str>, Instant)>>,
}

/// One entry of [`Readers`], removed when the last clone of its pin goes.
struct Held {
    readers: Arc<Readers>,
    id: u64,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.readers.held.lock().remove(&self.id);
    }
}

/// A host-only reader lifetime. Its private guard excludes activation until
/// the last nested run/query releases it. It conveys no service authority.
#[derive(Clone)]
pub struct GenerationPin {
    owner: Arc<RwLock<GenerationState>>,
    state: Arc<OwnedRwLockReadGuard<GenerationState>>,
    _held: Arc<Held>,
}

impl std::fmt::Debug for GenerationPin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationPin")
            .finish_non_exhaustive()
    }
}

impl GenerationPin {
    /// The activated catalog, or `None` before the first activation: the
    /// boundary then serves the current load.
    pub fn snapshot(&self) -> Option<&Arc<CatalogSnapshot>> {
        self.state.active.as_ref()
    }

    pub fn generation(&self) -> Option<&str> {
        self.snapshot().map(|snapshot| snapshot.generation())
    }
}

tokio::task_local! {
    static READERS: Vec<GenerationPin>;
}

/// One project's activation owner. Readers must enter `read` or retain a pin
/// in RunContext before looking up any generation-owned handler or metadata.
/// Other generation writers must be retired before adopting this coordinator.
#[derive(Default)]
pub struct ExtensionActivation {
    state: Arc<RwLock<GenerationState>>,
    activating: tokio::sync::Mutex<()>,
    requested: tokio::sync::Notify,
    /// A [`Self::request`] no activation has served yet.
    pending: std::sync::atomic::AtomicBool,
    spawned: std::sync::atomic::AtomicBool,
    /// Set once the first generation is activated; before it the boundary
    /// serves the current load.
    activated: std::sync::atomic::AtomicBool,
    problems: parking_lot::Mutex<VocabularyErrors>,
    readers: Arc<Readers>,
    #[cfg(test)]
    panics: parking_lot::Mutex<Vec<(PanicPoint, u32)>>,
}

/// Where in an activation, past its database commit, a test makes the
/// worker panic.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PanicPoint {
    /// Right after the commit: no in-memory map has been swapped.
    AfterCommit,
    /// After the maps, catalog and providers are activated, before the
    /// boundary shows the new generation.
    BeforeBoundary,
}

impl ExtensionActivation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a generation has been activated: the owner of command,
    /// provider and model activation from then on.
    pub fn is_active(&self) -> bool {
        self.activated.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn request(&self) {
        self.pending
            .store(true, std::sync::atomic::Ordering::Release);
        self.requested.notify_one();
    }

    /// Activate now what was asked for — a [`Self::request`], or a catalog
    /// whose sources moved past the live set — as the owner
    /// ([`Self::spawn`]) would after its debounce: for a host with no owner
    /// running (a test's throwaway) whose next step needs the change in
    /// place. `false` when nothing was asked for.
    pub async fn serve_pending(&self, svc: Arc<Services>) -> bool {
        let moved = svc
            .extension_catalog
            .live_snapshot(&svc.layout.project_dir)
            .source_generation()
            != svc
                .extension_catalog
                .snapshot(&svc.layout.project_dir)
                .source_generation();
        if !self.pending.load(std::sync::atomic::Ordering::Acquire) && !moved {
            return false;
        }
        self.activate_requested(svc).await;
        true
    }

    /// One activation for what was asked for, and what follows a new
    /// generation: the catalog's change signal, the entity states, the
    /// agents' text. A rejected candidate is recorded.
    async fn activate_requested(&self, svc: Arc<Services>) {
        self.pending
            .store(false, std::sync::atomic::Ordering::Release);
        match self.activate(svc.clone()).await {
            Ok(_) => {
                svc.extension_catalog.runtime_changed();
                let _ = svc
                    .sql
                    .read_generation(svc.metrics.capture_entity_states(true))
                    .await;
                crate::capabilities::refresh_agent_text(&svc).await;
            }
            Err(error) => self.record_failure(&svc, error),
        }
    }

    pub fn problems(&self) -> VocabularyErrors {
        self.problems.lock().clone()
    }

    /// The readers holding the generation now, longest-held first: what a
    /// activation waits for.
    pub fn readers(&self) -> Vec<Reader> {
        let mut readers: Vec<Reader> = self
            .readers
            .held
            .lock()
            .values()
            .map(|(held_by, since)| Reader {
                held_by: held_by.to_string(),
                held_for: since.elapsed(),
            })
            .collect();
        readers.sort_by_key(|reader| std::cmp::Reverse(reader.held_for));
        readers
    }

    /// The next activation panics once its database state has committed.
    #[cfg(test)]
    pub(crate) fn panic_once_after_commit(&self) {
        self.panic_at(PanicPoint::AfterCommit, 1);
    }

    /// The next `times` activations reaching `point` panic there.
    #[cfg(test)]
    pub(crate) fn panic_at(&self, point: PanicPoint, times: u32) {
        self.panics.lock().push((point, times));
    }

    #[cfg(test)]
    fn maybe_panic(&self, point: PanicPoint) {
        let mut panics = self.panics.lock();
        if let Some((_, left)) = panics
            .iter_mut()
            .find(|(at, left)| *at == point && *left > 0)
        {
            *left -= 1;
            drop(panics);
            panic!("injected panic at {point:?}");
        }
    }

    /// Data changes do not require provider restarts. Only a changed entity
    /// schema can make an otherwise unchanged dataset candidate compile.
    pub(crate) async fn request_entity_refresh(
        &self,
        db: &oxplow_db::Database,
    ) -> Result<(), DomainError> {
        let pin = self.pin().await?;
        let entities = db
            .read(crate::extension::extension_datasets::entity_signature_tx)
            .await?;
        if pin.state.entities != entities {
            self.request();
        }
        Ok(())
    }

    /// An extension's stored configuration only changes what was activated
    /// when something of it reads it (`configuration_readers`: a dataset's
    /// `config()`, a skill's `when:`): reactivate when it has.
    pub(crate) async fn request_config_refresh(
        &self,
        _db: &oxplow_db::Database,
        project: &std::path::Path,
        global: &std::path::Path,
    ) -> Result<(), DomainError> {
        let pin = self.pin().await?;
        let extensions = pin
            .snapshot()
            .map(|snapshot| snapshot.extensions().clone())
            .unwrap_or_default();
        if !extensions
            .iter()
            .any(crate::extension::extension_generation::reads_configuration)
        {
            return Ok(());
        }
        let configs = crate::extension::extension_generation::config_signature_tx(
            project,
            global,
            &extensions,
        );
        if pin.state.configs != configs {
            self.request();
        }
        Ok(())
    }

    /// Initialize before ingress/background extension consumers are exposed.
    /// The baseline is required bundled code only, with no external instances.
    /// A rejected full candidate keeps this baseline available for repair.
    /// First the live set starts (`extension_deploy::start`) from the
    /// deployments recorded active; boot deploys only what turns itself on
    /// and has no deployment yet.
    pub async fn initialize(&self, svc: Arc<Services>) -> Result<(), DomainError> {
        // The recorded deployments are live before anything deploys: a
        // deploy activates over the live set, so one made over an empty set
        // would record only itself as active.
        // Not read, they are not empty: going on with an empty live set would
        // record every deployment inactive at the first activation.
        let missing = crate::extension::extension_deploy::start(&svc)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "the recorded deployments couldn't be read");
                DomainError::Invalid(format!(
                    "the recorded extension deployments couldn't be read, so nothing was started: {error}"
                ))
            })?;
        // What turns itself on does so before the first activation, so a
        // pack's `generated` rules hold before the first watch and sweep.
        if let Err(error) = crate::extension::auto_enable::at_start(&svc).await {
            tracing::warn!(%error, "turning extensions on by their enabled_when failed");
        }
        // A required extension with nothing to run is the first
        // activation's to list, kept until it runs.
        for (name, why) in &missing {
            tracing::warn!(%name, why = %why.iter().map(|d| d.render("")).collect::<Vec<_>>().join("; "), "oxplow's own extension has nothing to run");
        }
        *self.problems.lock() = missing;
        let changes = LiveChanges::new();
        // An extension that can't activate is held (a bundled one gives way to
        // the copy that ships); a generation that can't activate at all
        // stops the boot.
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.activate_kind(svc.clone(), &changes).await {
                Ok(_) => break,
                Err(TxError::Aborted(problems))
                    if problems.contains_key("<host>") && attempts < 3 => {}
                Err(error) => {
                    self.record_failure(&svc, error);
                    let why = crate::vocabulary_reactor::render_problems(
                        &self.problems(),
                        svc.extension_catalog
                            .snapshot(&svc.layout.project_dir)
                            .extensions(),
                    );
                    return Err(DomainError::Invalid(format!(
                        "the extensions could not activate: {}",
                        why.join("; ")
                    )));
                }
            }
        }
        Ok(())
    }

    fn record_failure(&self, svc: &Services, error: TxError<VocabularyErrors>) {
        *self.problems.lock() = match error {
            TxError::Aborted(problems) => problems,
            TxError::Storage(_) => VocabularyErrors::from([(
                "<host>".into(),
                vec![Diagnostic::error(
                    "activation.commit_failed",
                    "extension activation could not commit its database state",
                )],
            )]),
        };
        svc.extension_catalog.runtime_changed();
        tracing::warn!("extension candidate rejected; retaining the active generation");
    }

    /// One serialized owner responds to file/config/entity changes. Consumers
    /// enqueue work; they never wait for activation while retaining a reader.
    pub fn spawn(self: &Arc<Self>, svc: &Arc<Services>) {
        if self.spawned.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let owner = self.clone();
        let services = Arc::downgrade(svc);
        let mut changes = svc.extension_catalog.changes();
        // File watchers start after initialization. Catch a source edit that
        // rejected an in-flight candidate before this receiver existed.
        if svc
            .extension_catalog
            .live_snapshot(&svc.layout.project_dir)
            .source_generation()
            != svc
                .extension_catalog
                .snapshot(&svc.layout.project_dir)
                .source_generation()
        {
            self.request();
        }
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = owner.requested.notified() => {},
                    changed = changes.recv() => match changed {
                        Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                while changes.try_recv().is_ok() {}
                let Some(svc) = services.upgrade() else {
                    return;
                };
                owner.activate_requested(svc).await;
            }
        });
    }

    /// `spawn_blocking` that keeps the caller's reader scope: a task-local
    /// does not cross into the blocking pool, and the code there reads the
    /// same generation the caller pinned.
    pub fn spawn_blocking<T: Send + 'static>(
        work: impl FnOnce() -> T + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        let pins = READERS.try_with(Clone::clone).unwrap_or_default();
        tokio::task::spawn_blocking(move || READERS.sync_scope(pins, work))
    }

    #[cfg(test)]
    pub(crate) fn reader_in_scope() -> bool {
        READERS.try_with(|pins| !pins.is_empty()).unwrap_or(false)
    }

    fn inherited(&self) -> Option<GenerationPin> {
        READERS
            .try_with(|pins| {
                pins.iter()
                    .find(|pin| Arc::ptr_eq(&pin.owner, &self.state))
                    .cloned()
            })
            .ok()
            .flatten()
    }

    /// The generation already retained by this task's reader scope.
    /// This does not acquire a reader or authorize an operation.
    pub fn current_pin(&self) -> Option<GenerationPin> {
        self.inherited()
    }

    pub async fn pin(&self) -> Result<GenerationPin, DomainError> {
        self.pin_as(Cow::Borrowed("ExtensionActivation::pin")).await
    }

    /// This task's pin, or a new one held by `held_by`.
    async fn pin_as(&self, held_by: Cow<'static, str>) -> Result<GenerationPin, DomainError> {
        if let Some(pin) = self.inherited() {
            return Ok(pin);
        }
        let state = self.state.clone().read_owned().await;
        if state.unavailable {
            return Err(DomainError::Invalid(
                "extension activation is unavailable".into(),
            ));
        }
        let id = self.readers.next.fetch_add(1, Ordering::Relaxed);
        self.readers
            .held
            .lock()
            .insert(id, (held_by, Instant::now()));
        Ok(GenerationPin {
            owner: self.state.clone(),
            state: Arc::new(state),
            _held: Arc::new(Held {
                readers: self.readers.clone(),
                id,
            }),
        })
    }

    /// Nested calls inherit their existing pin, including when a writer is
    /// waiting. Reacquiring Tokio's fair lock there would deadlock the parent.
    ///
    /// The reads box `future` before anything else: they wrap whole command,
    /// AI and hook runs, which nest one another, and a debug build's
    /// generic wrappers each kept a copy of the future they wrap, so the
    /// nest outgrew a default thread stack. Boxed once here, every layer
    /// below holds a pointer.
    pub fn read<'a, F>(
        &'a self,
        future: F,
    ) -> impl Future<Output = Result<F::Output, DomainError>> + 'a
    where
        F: Future + 'a,
    {
        let future = Box::pin(future);
        async move {
            let pin = self
                .pin_as(Cow::Borrowed(std::any::type_name::<F>()))
                .await?;
            self.read_pinned(&pin, future).await
        }
    }

    pub fn read_pinned<'a, F>(
        &'a self,
        pin: &'a GenerationPin,
        future: F,
    ) -> impl Future<Output = Result<F::Output, DomainError>> + 'a
    where
        F: Future + 'a,
    {
        let future = Box::pin(future);
        async move {
            if !Arc::ptr_eq(&pin.owner, &self.state) {
                return Err(DomainError::Invalid(
                    "generation pin belongs to another project".into(),
                ));
            }
            let mut pins = READERS.try_with(Clone::clone).unwrap_or_default();
            if !pins
                .iter()
                .any(|existing| Arc::ptr_eq(&existing.owner, &self.state))
            {
                pins.push(pin.clone());
            }
            Ok(READERS.scope(pins, future).await)
        }
    }

    /// A retained context can carry the same pin across a spawned host task.
    /// A typed downcast and boundary identity check prevent accepting a pin
    /// from another project. Fresh job contexts must acquire a fresh pin.
    pub async fn pin_run(&self, run: &RunContext) -> Result<RunContext, DomainError> {
        let pin = match run.host_generation::<GenerationPin>() {
            Some(pin) if Arc::ptr_eq(&pin.owner, &self.state) => pin.clone(),
            Some(_) => {
                return Err(DomainError::Invalid(
                    "generation pin belongs to another project".into(),
                ))
            }
            None => {
                let held_by = match run.contribution_ref() {
                    Some(contribution) => format!("{} (run {})", contribution.id, run.run()),
                    None => format!("{} (run {})", run.actor().source(), run.run()),
                };
                self.pin_as(Cow::Owned(held_by)).await?
            }
        };
        Ok(run.clone().with_host_generation(Arc::new(pin)))
    }

    /// Stage one candidate, then reserve the command/capability/provider maps,
    /// commit matching SQL and activate the maps while all readers are excluded.
    /// A preparation/SQL rejection leaves the previous pin available. A panic
    /// after SQL commit leaves this boundary unavailable until host recovery.
    /// Provider startup and retired process shutdown happen outside SQL
    /// transactions. Boot and subsequent catalog changes use this path.
    pub async fn activate(
        &self,
        svc: Arc<Services>,
    ) -> Result<Arc<CatalogSnapshot>, TxError<VocabularyErrors>> {
        self.activate_kind(svc, &LiveChanges::new()).await
    }

    /// Activate with `changes` to the live set, holding what doesn't
    /// prepare as any activation does (startup, and tests that stage
    /// sources).
    pub async fn activate_live(
        &self,
        svc: Arc<Services>,
        changes: &LiveChanges,
    ) -> Result<Arc<CatalogSnapshot>, TxError<VocabularyErrors>> {
        self.activate_kind(svc, changes).await
    }

    /// Activate with `changes` to the live set (a deploy, a rollback, a
    /// removal). The activation records which deployments are active. An
    /// extension `changes` names that doesn't go live is held as any broken
    /// one is (its last working version stays) and its problems are the
    /// error.
    pub async fn activate_changes(
        &self,
        svc: Arc<Services>,
        changes: &LiveChanges,
    ) -> Result<Arc<CatalogSnapshot>, TxError<VocabularyErrors>> {
        let activated = self.activate_kind(svc, changes).await?;
        let held = self.problems.lock().clone();
        let failed: VocabularyErrors = changes
            .keys()
            .filter_map(|name| held.get(name).map(|why| (name.clone(), why.clone())))
            .collect();
        if failed.is_empty() {
            Ok(activated)
        } else {
            Err(TxError::Aborted(failed))
        }
    }

    /// Restate the listing rows that follow a source on disk (an
    /// undeployed extension, one named but not here) from the sources as
    /// they are now, without an activation: nothing that runs changes. The
    /// file watcher calls it when the extensions folder changes, so a
    /// deleted or added source shows at once. It waits for an activation in
    /// progress, so an activation's listing is never overwritten by an
    /// older one.
    pub async fn restate_sources(
        &self,
        svc: Arc<Services>,
    ) -> Result<(), oxplow_domain::DomainError> {
        let _one = self.activating.lock().await;
        let snapshot = svc.extension_catalog.snapshot(&svc.layout.project_dir);
        let rows: Vec<_> = snapshot
            .extensions()
            .iter()
            .map(crate::extension::extension_generation::extension_row)
            .collect();
        svc.db
            .transaction(move |tx| {
                oxplow_db::catalog_listing_store::restate_source_backed_tx(tx, &rows)
            })
            .await
    }

    async fn activate_kind(
        &self,
        svc: Arc<Services>,
        changes: &LiveChanges,
    ) -> Result<Arc<CatalogSnapshot>, TxError<VocabularyErrors>> {
        if !std::ptr::eq(self, svc.extension_activation.as_ref()) {
            return Err(rejected(
                "activation owner belongs to another project boundary",
            ));
        }
        if self.inherited().is_some() {
            return Err(rejected("activation cannot wait on its own reader"));
        }
        let _one = self.activating.lock().await;
        // What the person chose before this change: a held deployment
        // keeps its place in it (`give_way` takes it out of the catalog's
        // map while the shipped copy runs).
        let chosen = svc.extension_catalog.live();
        let _staged = svc.extension_catalog.stage_changes(changes);
        let settings = svc.extension_catalog.settings(&svc.layout.project_dir);
        let mut raw = svc.extension_catalog.snapshot(&svc.layout.project_dir);
        // An extension that can't load keeps its last working version (or
        // stays out); the rest activate without it. One whose preparation
        // fails (a model that doesn't compile, a provider that can't stage)
        // is held the same way and the candidate prepared again.
        let mut failed = crate::extension::extension_catalog::Failed::new();
        let mut gave_way = VocabularyErrors::new();
        let mut giving = svc.extension_catalog.gave_way(chosen.clone());
        let mut restaged = false;
        // Whether the settings that offer implementations changed after
        // `prepare` read them (a write since, a carried-forward layer): then
        // the generation's offered set is stale, and another one follows
        // its commit.
        let offer_stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // The language contributions turned off on this machine: read before
        // the activation holds the database. A language that is off holds no
        // names in the conflict check (`admitted`) and leaves the set it
        // activates.
        let disabled_languages = crate::extension::language_set::turned_off(&svc.db)
            .await
            .unwrap_or_default();
        let (activated, retired, mut held) = loop {
            let (snapshot, mut held) = raw.admitted(
                svc.extension_catalog.active().as_deref(),
                &failed,
                &disabled_languages,
            );
            // A deployment of an extension that ships with oxplow that is
            // held with nothing of it running gives way to the copy that
            // ships, and the candidate is admitted again.
            let giving_way: Vec<(String, Vec<Diagnostic>)> = held
                .iter()
                .filter(|(name, _)| {
                    !snapshot
                        .extensions()
                        .iter()
                        .any(|e| &e.name == *name && e.enabled)
                        && raw.extensions().iter().any(|e| {
                            &e.name == *name
                                && matches!(
                                    e.deployment,
                                    crate::extension::extensions::Deployment::Deployed { .. }
                                )
                        })
                        && crate::bundled_extensions::shipped(name, &settings).is_some()
                })
                .map(|(name, why)| (name.clone(), why.clone()))
                .collect();
            if !giving_way.is_empty() {
                for (name, mut why) in giving_way {
                    tracing::warn!(%name, "a deployment of an extension that ships with oxplow doesn't activate; running the shipped one");
                    giving.give(&name);
                    failed.forget(&name);
                    why.retain(|w| {
                        w.code != crate::extension::extension_catalog::HELD_LAST_STAYS
                            && w.code != crate::extension::extension_catalog::HELD_INACTIVE
                    });
                    why.push(Diagnostic::error(
                        "activation.gave_way",
                        "its deployment doesn't activate; the shipped version runs until it is deployed again",
                    ));
                    gave_way.insert(name, why);
                }
                raw = svc.extension_catalog.snapshot(&svc.layout.project_dir);
                continue;
            }
            let prepared = match Self::prepare(&svc, &snapshot).await {
                Ok(prepared) => prepared,
                Err(TxError::Aborted(problems)) if failed.hold(&snapshot, &problems) => continue,
                Err(error) => return Err(error),
            };
            let Prepared {
                offered,
                commands,
                adapters,
                bundles,
                providers,
                metrics,
                capabilities,
                mut database,
            } = prepared;
            Self::explain_required(&settings, &raw, &snapshot, &self.problems(), &mut held);
            database.list_held(&held, &raw);
            // The live set is what the person chose: what runs, except that
            // a held extension keeps the deployment chosen for it, whatever
            // runs in its place (its last working version, the shipped
            // copy, nothing). Recorded active, it is tried again by the next
            // activation and the next boot, which say why it doesn't run,
            // until a person deploys or rolls back. A change that is held
            // was never chosen: it isn't in `chosen`, so it isn't kept.
            let mut live = crate::extension::extension_catalog::live_of(snapshot.extensions());
            for name in held.keys().chain(gave_way.keys()) {
                if let Some(hash) = chosen.get(name) {
                    live.insert(name.clone(), hash.clone());
                }
            }
            let db = svc.db.clone();
            let activated = snapshot.clone();
            // Move the owned writer into the worker closure. Cancelling the async
            // caller must not open readers while that worker can still commit.
            let boundary = Mutex::new(self.write_waiting_on_readers().await);
            // Provider admission may hold this map while awaiting a DB write. Acquire
            // it before the DB permit, otherwise the activation worker can deadlock.
            let running = Mutex::new(svc.providers.reserve_running().await);
            let providers = Mutex::new(providers);
            let adapters = Mutex::new(Some(adapters));
            let bundles = Mutex::new(Some(bundles));
            let svc = svc.clone();
            let stale = offer_stale.clone();
            let disabled_languages = disabled_languages.clone();
            let outcome = db
                .transaction_with_activation(move |activation| {
                    let mut boundary = boundary.lock().unwrap_or_else(|error| error.into_inner());
                    let mut commands = svc.extension_commands.reserve(&commands).map_err(|_| {
                        rejected("command registry changed while activation was staged")
                    })?;
                    // A snapshot, not a held read guard: a provider's live check
                    // below reads the configuration again, and a second read
                    // behind a waiting writer (`reload_config_from_disk`) never
                    // returns. A change after this is a new activation's.
                    let config = crate::config_service::read_config(&svc.config);
                    let mut running = running.lock().unwrap_or_else(|error| error.into_inner());
                    let mut providers = providers.lock().unwrap_or_else(|error| error.into_inner());
                    let mut providers = svc
                        .providers
                        .reserve_generation(&mut providers, &mut running, &config)
                        .map_err(TxError::Aborted)?;
                    let snapshots = capabilities
                        .selected("snapshots")
                        .unwrap_or(oxplow_domain::capability::NONE)
                        .to_string();
                    let mut capabilities = svc
                        .capabilities
                        .reserve_prepared(&capabilities, &config)
                        .map_err(|_| {
                            rejected(
                                "capability registry or choices changed while activation was staged",
                            )
                        })?;
                    if svc
                        .extension_catalog
                        .snapshot(&svc.layout.project_dir)
                        .generation()
                        != activated.source_generation()
                    {
                        return Err(rejected("catalog changed while activation was staged"));
                    }
                    let chosen: Vec<(String, String)> =
                        live.iter().map(|(n, h)| (n.clone(), h.clone())).collect();
                    oxplow_db::extension_deployment_store::set_active_tx(
                        activation.transaction()?,
                        &chosen,
                    )
                    .map_err(TxError::Storage)?;
                    // An effect starts when a generation that runs it
                    // first activates: it never reacts to the past.
                    let now = Timestamp::now().to_string();
                    for ext in activated.extensions().iter().filter(|e| e.enabled) {
                        for effect in &ext.effects {
                            oxplow_db::effect_state_store::start_if_new_tx(
                                activation.transaction()?,
                                &effect.name(),
                                &now,
                            )
                            .map_err(TxError::Storage)?;
                        }
                    }
                    let vocabulary =
                        database.replace_tx(activation.transaction()?, Timestamp::now(), &svc.layout.project_dir, &svc.global_config_dir)?;
                    metrics.replace_tx(activation.transaction()?)?;
                    providers
                        .validate_vocabulary(&vocabulary)
                        .map_err(TxError::Aborted)?;
                    providers.validate_live().map_err(TxError::Aborted)?;
                    let entities =
                        crate::extension::extension_datasets::entity_signature_tx(activation.transaction()?)?;
                    let configs = crate::extension::extension_generation::config_signature_tx(
                        &svc.layout.project_dir,
                        &svc.global_config_dir,
                        activated.extensions(),
                    );
                    stale.store(
                        crate::capabilities::offering_implementations_tx(
                            &svc.layout.project_dir,
                            &svc.global_config_dir,
                            activated.extensions(),
                        ) != offered,
                        std::sync::atomic::Ordering::SeqCst,
                    );
                    // Set this before the commit attempt so an unwind in either commit
                    // or activation cannot expose mismatched database/memory state.
                    boundary.unavailable = true;
                    if let Err(error) = activation.commit() {
                        boundary.unavailable = false;
                        return Err(TxError::Storage(error));
                    }
                    #[cfg(test)]
                    svc.extension_activation
                        .maybe_panic(PanicPoint::AfterCommit);
                    commands.apply();
                    capabilities.apply();
                    svc.vocabulary.swap(vocabulary);
                    svc.models.swap(database.models().clone());
                    let (languages, problems) =
                        crate::extension::language_set::of_without(
                            activated.extensions(),
                            &disabled_languages,
                        );
                    for p in &problems {
                        tracing::warn!(
                            extension = %p.extension,
                            language = %p.language,
                            "language left out: {}",
                            p.message
                        );
                    }
                    svc.test_conventions.swap(crate::test_conventions::TestConventions::of(
                        activated.extensions(),
                        std::sync::Arc::new(languages.clone()),
                    ));
                    if svc.languages.activate(languages) {
                        // The symbol index follows the set (a pack turned on
                        // or off, possibly while oxplow was off).
                        let svc = svc.clone();
                        if let Ok(rt) = tokio::runtime::Handle::try_current() {
                            rt.spawn(async move {
                                match crate::symbol_collector::backfill(&svc).await {
                                    Ok(0) => {}
                                    Ok(n) => tracing::info!(files = n, "symbol index restated"),
                                    Err(error) => {
                                        tracing::warn!(%error, "symbol index restate failed")
                                    }
                                }
                            });
                        }
                    }
                    metrics.activate(&svc.metrics);
                    providers.withdraw_maps();
                    adapters
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .take()
                        .expect("adapter candidate consumed only after successful commit")
                        .activate_maps(&svc);
                    svc.feeds.restate(activated.extensions());
                    // A folder newly declared (or no longer) changes what
                    // the watches keep: they look again, and their rescan
                    // restates each worktree's HEAD part.
                    if oxplow_fs_watch::set_declared_watched_folders(
                        crate::extension::extensions::storage::watched_names(activated.extensions()),
                    ) {
                        svc.snapshot_captures.refilter();
                    }
                    bundles
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .take()
                        .expect("bundle candidate consumed only after successful commit")
                        .activate(&svc.component_bundles);
                    svc.extension_catalog.activate_snapshot(activated.clone());
                    svc.extension_catalog.set_live(live.clone());
                    // Admission enables callbacks and their live-owner checks.
                    // Activate the matching owner catalog before starting them;
                    // readers remain excluded by the owned generation writer.
                    let retired = providers.apply();
                    crate::extension::extension_runtime_adapters::PreparedRuntimeAdapters::follow_selected(
                        &svc, &snapshots,
                    );
                    #[cfg(test)]
                    svc.extension_activation
                        .maybe_panic(PanicPoint::BeforeBoundary);
                    boundary.active = Some(activated.clone());
                    svc.extension_activation
                        .activated
                        .store(true, std::sync::atomic::Ordering::Release);
                    boundary.entities = entities;
                    boundary.configs = configs;
                    boundary.unavailable = false;
                    Ok((activated.clone(), retired))
                })
                .await;
            match outcome {
                Ok((activated, retired)) => {
                    giving.settled();
                    break (activated, retired, held);
                }
                // A dataset or vocabulary that doesn't compile is checked in
                // the transaction, which rolled back: nothing was applied.
                Err(TxError::Aborted(problems)) if failed.hold(&snapshot, &problems) => {}
                // Activation panicked after its database state committed,
                // leaving the in-memory maps part swapped and the boundary
                // refusing readers. The database is the truth: stage the
                // generation again from it, once.
                Err(TxError::Storage(error)) if self.state.read().await.unavailable => {
                    if restaged {
                        return Err(rejected(&format!(
                            "extension activation failed after its database state \
                             committed, and staging it again failed: {error}"
                        )));
                    }
                    tracing::error!(%error, "extension activation failed after commit; staging it again");
                    restaged = true;
                }
                Err(error) => return Err(error),
            }
        };
        retired.finish().await;
        // The file kinds this activation wrote: what is tracked, and what a
        // corpus leaves out.
        crate::extension::language_set::refresh_file_kinds(&svc).await;
        if offer_stale.load(std::sync::atomic::Ordering::SeqCst) {
            self.request();
        }
        for (name, why) in gave_way {
            held.entry(name).or_default().extend(why);
        }
        *self.problems.lock() = held;
        Ok(activated)
    }
}

impl ExtensionActivation {
    /// oxplow's own required extension with nothing of it running
    /// (`oxplow-foundation` while developing oxplow, when nothing ships to
    /// give way to) is the reason agents, Alerts and core's commands are
    /// missing, so its problem says so and how to bring it back. A later
    /// activation doesn't hold it again (nothing of it is live any more),
    /// so its last problems (`previous`) stand until it runs.
    fn explain_required(
        settings: &oxplow_config::ExtensionSettings,
        raw: &CatalogSnapshot,
        snapshot: &CatalogSnapshot,
        previous: &VocabularyErrors,
        held: &mut VocabularyErrors,
    ) {
        let runs = |name: &str| {
            snapshot
                .extensions()
                .iter()
                .any(|e| e.name == name && e.enabled)
        };
        for b in crate::bundled_extensions::BUNDLED
            .iter()
            .filter(|b| b.required)
        {
            if runs(b.name) || crate::bundled_extensions::shipped(b.name, settings).is_some() {
                continue;
            }
            if !held.contains_key(b.name) {
                let Some(why) = previous.get(b.name) else {
                    continue;
                };
                held.insert(b.name.to_string(), why.clone());
                continue;
            }
            let failed = raw
                .extensions()
                .iter()
                .find(|e| e.name == b.name)
                .and_then(|e| match &e.deployment {
                    crate::extension::extensions::Deployment::Deployed { hash } => {
                        Some(format!("its deployment {hash} doesn't activate"))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "it doesn't activate".to_string());
            let line = Diagnostic::error(
                "activation.required_not_running",
                format!(
                    "oxplow's own `{name}` isn't running: {failed}, and while developing oxplow \
                 nothing runs in its place, so what it provides (the agent harnesses, \
                 Alerts, core commands and pages) is missing",
                    name = b.name,
                ),
            )
            .fix(format!(
                "fix its source, quit oxplow, run `{}` in the project, then start oxplow again",
                crate::extension::extension_deploy::DEPLOY_FROM_OUTSIDE
            ));
            tracing::warn!(name = b.name, why = %held[b.name].iter().map(|d| d.render("")).collect::<Vec<_>>().join("; "), "{}", line.render(""));
            let why = held.get_mut(b.name).expect("checked above");
            if !why.iter().any(|d| d.same_as(&line)) {
                why.push(line);
            }
        }
    }

    /// The activation's writer, saying who it waits for while readers
    /// hold the generation. The one write future is kept, so its place in
    /// the fair lock's queue is too.
    async fn write_waiting_on_readers(&self) -> OwnedRwLockWriteGuard<GenerationState> {
        let started = Instant::now();
        let write = self.state.clone().write_owned();
        tokio::pin!(write);
        loop {
            tokio::select! {
                guard = &mut write => return guard,
                _ = tokio::time::sleep(WAITING_LOG_EVERY) => {
                    tracing::warn!(
                        waited = ?started.elapsed(),
                        readers = ?self.readers(),
                        "extension activation is waiting for the generation's readers"
                    );
                }
            }
        }
    }
}

struct Prepared {
    commands: crate::extension::extension_commands::StagedExtensionCommands,
    adapters: crate::extension::extension_runtime_adapters::PreparedRuntimeAdapters,
    bundles: crate::component_bundles::PreparedComponentBundles,
    providers: crate::providers::registry::PreparedProviderGeneration,
    metrics: crate::metrics_service::PreparedMetricCatalog,
    capabilities: crate::capabilities::PreparedCapabilities,
    database: crate::extension::extension_generation::PreparedExtensionDatabase,
    /// The settings that offered implementations (`when:`) as `prepare`
    /// read them, outside the transaction.
    offered: crate::capabilities::Settings,
}

impl ExtensionActivation {
    /// Stage every registry's candidate for `snapshot`, outside SQL.
    async fn prepare(
        svc: &Arc<Services>,
        snapshot: &Arc<CatalogSnapshot>,
    ) -> Result<Prepared, TxError<VocabularyErrors>> {
        let settings = oxplow_config::extension_settings(&svc.layout.project_dir);
        let blocked: VocabularyErrors = snapshot
            .extensions()
            .iter()
            .filter(|extension| {
                extension.public_contracts.blocked
                    && !crate::extension::extensions::is_off(&settings, &extension.name)
            })
            .map(|extension| (extension.name.clone(), extension.errors.clone()))
            .collect();
        if !blocked.is_empty() {
            return Err(TxError::Aborted(blocked));
        }
        let commands = svc
            .extension_commands
            .stage(snapshot)
            .await
            .map_err(TxError::Aborted)?;
        // What a setting offers (`when:` on an implementation), read once
        // for this activation: the adapters and the capability rows agree.
        let offered =
            crate::capabilities::offering_implementations(svc, snapshot.extensions()).await;
        let adapters =
            crate::extension::extension_runtime_adapters::PreparedRuntimeAdapters::prepare(
                svc, snapshot, &offered,
            )
            .map_err(TxError::Aborted)?;
        let bundle_root = svc.layout.project_dir.clone();
        let bundle_snapshot = snapshot.clone();
        let bundles = tokio::task::spawn_blocking(move || {
            crate::component_bundles::PreparedComponentBundles::prepare(
                &bundle_root,
                &bundle_snapshot,
            )
        })
        .await
        .map_err(|_| rejected("component bundle preparation failed"))?
        .map_err(TxError::Aborted)?;
        let providers = svc
            .providers
            .prepare_generation(snapshot)
            .await
            .map_err(TxError::Aborted)?;
        let config = crate::config_service::read_config(&svc.config);
        let metrics: crate::metrics_service::PreparedMetricCatalog = svc
            .metrics
            .prepare_generation(snapshot, &config)
            .map_err(TxError::Aborted)?;
        let capabilities = svc
            .capabilities
            .prepare_with_external(snapshot, &config, providers.implementations(), &offered)
            .map_err(TxError::Aborted)?;
        let database =
            crate::extension::extension_generation::PreparedExtensionDatabase::prepare_with_capabilities(
                snapshot,
                &capabilities,
            )
            .map_err(TxError::Aborted)?;
        Ok(Prepared {
            offered,
            commands,
            adapters,
            bundles,
            providers,
            metrics,
            capabilities,
            database,
        })
    }
}

fn rejected(message: &str) -> TxError<VocabularyErrors> {
    TxError::Aborted(VocabularyErrors::from([(
        "<host>".into(),
        vec![Diagnostic::error("activation.rejected", message)],
    )]))
}
