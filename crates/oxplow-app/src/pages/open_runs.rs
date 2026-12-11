//! The page runs windows have open: each run kept with the request that
//! made it, re-run when a dataset one of its loaders read changes (or its
//! params change), so a window hears which loaders' rows changed
//! (`OxplowEvent::PageRunChanged`) and fetches only those. The change loop
//! (`datasets_changed::spawn`) tells it what changed; nothing here listens to
//! the event bus.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use oxplow_db::SqlCell;
use oxplow_domain::{Actor, DomainError, Timestamp};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::runner::{PageRun, PageRunner, RunNode, RunRequest};
use super::spec::ViewContext;

/// What a re-run changed: the loaders whose rows differ (embedded pages'
/// as `<embed id>/<loader>`), whether its tree did, and whether its params
/// did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RunChange {
    pub run_id: String,
    /// Counts up with each change, so a window drops a fetch older than
    /// one it applied.
    #[specta(type = oxplow_domain::JsNumber)]
    pub seq: u64,
    pub loaders: Vec<String>,
    pub tree: bool,
    /// Its params changed, though maybe no rows did: a re-run that took over
    /// a request to set them is the one the window must fetch.
    pub params: bool,
}

/// A run and the sequence of that exact snapshot, captured under one lock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RunSnapshot {
    pub run: PageRun,
    #[specta(type = oxplow_domain::JsNumber)]
    pub seq: u64,
    /// A left-nav panel's part: what this run gives the panel
    /// (`panels::part_view`); none for a page run.
    pub panel: Option<super::panels::PartView>,
}

/// The panel a part run belongs to, and which part it is.
type PanelRole = (
    crate::extension::extensions::ExtensionPanel,
    super::panels::PanelPart,
);

/// What the change loop tells the open runs.
#[derive(Debug, Clone)]
enum Signal {
    Datasets(Vec<String>),
    /// Datasets changed at these keys (`oxplow_db::KeyedChange`).
    Keyed(Vec<oxplow_db::KeyedChange>),
    Measures(Vec<String>),
    Everything,
}

/// Latest invalidation per dependency. Opening a page may itself record
/// command runs: unrelated writes must not keep its first read retrying.
#[derive(Default)]
struct Invalidations {
    serial: u64,
    everything: u64,
    datasets: HashMap<String, u64>,
    measures: HashMap<String, u64>,
    /// `(dataset, column)` to each key changed and when. Kept only while an
    /// open that began before it is still reading (`opening`).
    keyed: HashMap<(String, String), HashMap<String, u64>>,
    /// The serial each open in flight began at: only changes after the
    /// oldest can concern one of them.
    opening: Vec<u64>,
}

impl Invalidations {
    /// An open begins reading: the serial it asks `reaches` since.
    fn begin(&mut self) -> u64 {
        self.opening.push(self.serial);
        self.serial
    }

    /// The open that began at `observed` is over.
    fn end(&mut self, observed: u64) {
        if let Some(at) = self.opening.iter().position(|o| *o == observed) {
            self.opening.swap_remove(at);
        }
        self.forget_seen();
    }

    /// Drop what no open in flight can still ask about.
    fn forget_seen(&mut self) {
        let horizon = self.opening.iter().copied().min().unwrap_or(self.serial);
        self.datasets.retain(|_, serial| *serial > horizon);
        self.measures.retain(|_, serial| *serial > horizon);
        self.keyed.retain(|_, keys| {
            keys.retain(|_, serial| *serial > horizon);
            !keys.is_empty()
        });
    }

    fn record(&mut self, signal: &Signal) {
        self.record_one(signal);
        self.forget_seen();
    }

    fn record_one(&mut self, signal: &Signal) {
        self.serial += 1;
        match signal {
            Signal::Everything => self.everything = self.serial,
            Signal::Datasets(names) => {
                for name in names {
                    self.datasets.insert(name.clone(), self.serial);
                }
            }
            Signal::Measures(names) => {
                for name in names {
                    self.measures.insert(name.clone(), self.serial);
                }
            }
            Signal::Keyed(changes) => {
                for c in changes {
                    let keys = self
                        .keyed
                        .entry((c.dataset.clone(), c.column.clone()))
                        .or_default();
                    for k in &c.keys {
                        keys.insert(k.clone(), self.serial);
                    }
                }
            }
        }
    }

    fn reaches(&self, run: &PageRun, since: u64) -> bool {
        self.everything > since
            || reads_any(
                run,
                &self
                    .datasets
                    .iter()
                    .filter(|(_, serial)| **serial > since)
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
                &self
                    .measures
                    .iter()
                    .filter(|(_, serial)| **serial > since)
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
                &self
                    .keyed
                    .iter()
                    .map(|((dataset, column), keys)| oxplow_db::KeyedChange {
                        dataset: dataset.clone(),
                        column: column.clone(),
                        keys: keys
                            .iter()
                            .filter(|(_, serial)| **serial > since)
                            .map(|(k, _)| k.clone())
                            .collect(),
                    })
                    .filter(|c| !c.keys.is_empty())
                    .collect::<Vec<_>>(),
            )
    }
}

struct OpenRun {
    req: RunRequest,
    run: PageRun,
    /// Opened as a panel's part (`open_part`).
    panel: Option<PanelRole>,
    client: String,
    seq: u64,
    /// A later refresh/parameter request supersedes earlier async work.
    revision: u64,
    opened_at: Timestamp,
    reported: bool,
    /// Its tab is not on screen: a change marks it `stale` and does not
    /// re-run it.
    hidden: bool,
    /// A change reached it while it was hidden: showing it runs it once.
    stale: bool,
    /// Showing it started a full run that has not published yet: a change's
    /// re-run meanwhile runs every loader too, as the old run still holds
    /// the loaders the hidden-time change reached.
    catching_up: bool,
    /// Its last re-run of the request it holds failed (a deploy took its
    /// page away, or changed the page's params so they no longer fit): why.
    /// What it shows is from a page no longer live, so nothing of it is
    /// pressed until a re-run succeeds. A refused ask for new params is
    /// not this: it leaves the run and its request as they were.
    defunct: Option<String>,
}

/// Where a pass sends each run's change as soon as it is ready.
type Sink<'a> = dyn Fn(RunChange) + Send + Sync + 'a;

/// What a change reached: datasets changed whole, measures whose facts
/// landed, and datasets changed at named keys.
#[derive(Clone, Copy)]
struct Changed<'a> {
    datasets: &'a [String],
    measures: &'a [String],
    keyed: &'a [oxplow_db::KeyedChange],
}

/// The open runs.
#[derive(Clone, Default)]
pub struct PageRuns {
    runs: Arc<Mutex<HashMap<String, OpenRun>>>,
    /// Where the change loop's signals go once [`PageRuns::start`] ran.
    signals: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<Signal>>>>,
    connections: Arc<Mutex<HashMap<String, uuid::Uuid>>>,
    /// Register interest before the first read. Publishing a new run and
    /// invalidation use this same fence, so neither can miss the other.
    revision: Arc<Mutex<Invalidations>>,
}

/// An open reading the invalidation record: the changes since it began are
/// kept until it ends.
struct OpenWatch {
    revision: Arc<Mutex<Invalidations>>,
    observed: u64,
}

impl OpenWatch {
    fn begin(revision: &Arc<Mutex<Invalidations>>) -> Self {
        let observed = revision.lock().begin();
        Self {
            revision: revision.clone(),
            observed,
        }
    }
}

impl Drop for OpenWatch {
    fn drop(&mut self) {
        self.revision.lock().end(self.observed);
    }
}

/// One event socket's ownership of a window. A late drop from a socket
/// replaced on reconnect cannot close the new socket's runs.
pub struct PageClient {
    runs: PageRuns,
    client: String,
    connection: uuid::Uuid,
}

impl Drop for PageClient {
    fn drop(&mut self) {
        let mut connections = self.runs.connections.lock();
        if connections.get(&self.client) != Some(&self.connection) {
            return;
        }
        connections.remove(&self.client);
        self.runs.runs.lock().retain(|_, r| r.client != self.client);
    }
}

/// How long signals gather before the open runs re-run: a burst of
/// commits is one re-run.
const COALESCE: std::time::Duration = std::time::Duration::from_millis(100);
/// A change's re-run of one open run taking this long is logged: the
/// window waits on it, so it shows up as lag.
const SLOW_RERUN: std::time::Duration = std::time::Duration::from_millis(250);

impl PageRuns {
    pub fn connect_client(&self, client: &str) -> PageClient {
        let connection = uuid::Uuid::now_v7();
        let mut connections = self.connections.lock();
        connections.insert(client.to_string(), connection);
        self.runs.lock().retain(|_, r| r.client != client);
        PageClient {
            runs: self.clone(),
            client: client.to_string(),
            connection,
        }
    }

    /// Re-run open runs as the change loop says datasets change, and tell
    /// the windows (`PageRunChanged`), for the life of `svc`.
    pub fn start(&self, svc: &Arc<crate::Services>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Signal>();
        *self.signals.lock() = Some(tx);
        let weak = Arc::downgrade(svc);
        let runs = self.clone();
        tokio::spawn(async move {
            while let Some(first) = rx.recv().await {
                tokio::time::sleep(COALESCE).await;
                let mut signals = vec![first];
                while let Ok(more) = rx.try_recv() {
                    signals.push(more);
                }
                let Some(svc) = weak.upgrade() else { return };
                // Each run's change goes out as soon as it is ready, not
                // when the whole pass is done.
                let emit = |change: RunChange| {
                    svc.events
                        .emit(crate::events::OxplowEvent::PageRunChanged(change));
                };
                if signals.iter().any(|s| matches!(s, Signal::Everything)) {
                    runs.rerun_all_live(&svc, Some(&emit)).await;
                } else {
                    let mut datasets = Vec::new();
                    let mut measures = Vec::new();
                    let mut keyed = Vec::new();
                    for s in signals {
                        match s {
                            Signal::Datasets(m) => datasets.extend(m),
                            Signal::Measures(m) => measures.extend(m),
                            Signal::Keyed(k) => keyed.extend(k),
                            Signal::Everything => {}
                        }
                    }
                    runs.rerun_reached(&svc, &datasets, &measures, &keyed, Some(&emit))
                        .await;
                }
            }
        });
    }

    fn invalidate(&self, signal: &Signal) {
        self.revision.lock().record(signal);
    }

    fn signal(&self, signal: Signal) {
        self.invalidate(&signal);
        if let Some(tx) = self.signals.lock().as_ref() {
            let _ = tx.send(signal);
        }
    }

    /// The change loop: these published datasets changed.
    pub fn notify_datasets(&self, datasets: &[String]) {
        if !datasets.is_empty() {
            self.signal(Signal::Datasets(datasets.to_vec()));
        }
    }

    /// The change loop: these datasets changed at these keys, so a run that
    /// read one only at other keys keeps its rows.
    pub fn notify_keyed(&self, changes: &[oxplow_db::KeyedChange]) {
        if !changes.is_empty() {
            self.signal(Signal::Keyed(changes.to_vec()));
        }
    }

    /// The change loop: facts landed for these measures (empty: unknown).
    pub fn notify_measures(&self, measures: &[String]) {
        self.signal(match measures {
            [] => Signal::Everything,
            m => Signal::Measures(m.to_vec()),
        });
    }

    /// The change loop missed something, or the catalog changed: anything
    /// may have.
    pub fn notify_everything(&self) {
        self.signal(Signal::Everything);
    }

    /// Run `req` and keep it open for `client` (a window).
    pub async fn open(
        &self,
        svc: &crate::Services,
        req: RunRequest,
        client: &str,
    ) -> Result<(String, PageRun), DomainError> {
        self.open_with(svc, req, client, None).await
    }

    /// Run `req`, `part` of `panel`, and keep it open for `client`: its
    /// snapshots carry what it gives the panel (`panels::part_view`).
    pub async fn open_part(
        &self,
        svc: &crate::Services,
        req: RunRequest,
        client: &str,
        panel: &crate::extension::extensions::ExtensionPanel,
        part: super::panels::PanelPart,
    ) -> Result<(String, PageRun), DomainError> {
        self.open_with(svc, req, client, Some((panel.clone(), part)))
            .await
    }

    async fn open_with(
        &self,
        svc: &crate::Services,
        req: RunRequest,
        client: &str,
        panel: Option<PanelRole>,
    ) -> Result<(String, PageRun), DomainError> {
        let connection = self.connections.lock().get(client).copied();
        let mut retried = false;
        loop {
            // Ends the open's claim on the record, after the lock below
            // is let go (it drops first).
            let watch = OpenWatch::begin(&self.revision);
            let observed = watch.observed;
            let run = PageRunner::of(svc).run(req.clone()).await?;
            // Keep the invalidation fence until insertion: a notification
            // either forces another read here or finds the published run.
            let revision = self.revision.lock();
            let connections = self.connections.lock();
            if connections.get(client).copied() != connection {
                return Err(DomainError::Invalid(
                    "the window disconnected while its page opened".into(),
                ));
            }
            let reached = revision.reaches(&run, observed);
            if reached && !retried {
                // One retry; changes that keep coming don't keep it going.
                retried = true;
                continue;
            }
            let id = uuid::Uuid::now_v7().to_string();
            self.runs.lock().insert(
                id.clone(),
                OpenRun {
                    req,
                    run: run.clone(),
                    panel,
                    client: client.to_string(),
                    seq: 0,
                    revision: 0,
                    opened_at: Timestamp::now(),
                    reported: false,
                    hidden: false,
                    stale: false,
                    // A change landed during the second read too: the run
                    // goes in and is run again, every loader, as a change.
                    catching_up: reached,
                    defunct: None,
                },
            );
            if reached {
                if let Some(tx) = self.signals.lock().as_ref() {
                    let _ = tx.send(Signal::Everything);
                }
            }
            return Ok((id, run));
        }
    }

    pub fn close(&self, id: &str) {
        self.runs.lock().remove(id);
    }

    pub fn get(&self, id: &str) -> Option<PageRun> {
        self.runs.lock().get(id).map(|r| r.run.clone())
    }

    /// Run `id` as a press or a form reads it: `Err` names why not, when
    /// there is no such run or its page is no longer what it shows.
    pub fn pressable(&self, id: &str) -> Result<PageRun, String> {
        match self.runs.lock().get(id) {
            None => Err(format!("no open page run `{id}`")),
            Some(open) => match &open.defunct {
                Some(why) => Err(format!(
                    "page `{}` changed under this view and can't run now ({why}); open it again",
                    open.run.page.id
                )),
                None => Ok(open.run.clone()),
            },
        }
    }

    /// The view run `id` was opened in (its stream, thread, device): what a
    /// form opened from it reads its choices in.
    pub fn context(&self, id: &str) -> Option<ViewContext> {
        self.runs.lock().get(id).map(|r| r.req.ctx.clone())
    }

    pub fn snapshot(&self, id: &str) -> Option<RunSnapshot> {
        self.runs.lock().get(id).map(|r| RunSnapshot {
            run: r.run.clone(),
            seq: r.seq,
            panel: r
                .panel
                .as_ref()
                .map(|(panel, part)| super::panels::part_view(panel, *part, &r.run)),
        })
    }

    /// The open runs' ids.
    pub fn ids(&self) -> Vec<String> {
        self.runs.lock().keys().cloned().collect()
    }

    /// Drop every run whose window isn't among `clients`.
    pub fn keep_only_clients(&self, clients: &[String]) {
        self.runs.lock().retain(|_, r| clients.contains(&r.client));
    }

    /// Reconcile an ordered report from one window. A new run whose
    /// response has not reached the renderer yet has never been reported
    /// and must survive an older roster already in flight. The answer is
    /// the reported runs this window doesn't hold here: forgotten while it
    /// was quiet (`reap_expired_clients`), so it opens them again.
    pub fn report_client_runs(&self, client: &str, ids: &[String]) -> Vec<String> {
        let mut runs = self.runs.lock();
        runs.retain(|id, run| {
            if run.client != client {
                return true;
            }
            if ids.contains(id) {
                run.reported = true;
                return true;
            }
            !run.reported
        });
        ids.iter()
            .filter(|id| !runs.get(*id).is_some_and(|run| run.client == client))
            .cloned()
            .collect()
    }

    /// Forget runs of expired windows. Give never-reported new opens the
    /// same first-report grace as a window's heartbeat expiry.
    pub fn reap_expired_clients(&self, clients: &[String], now: Timestamp) {
        self.runs.lock().retain(|_, r| {
            (r.reported && clients.contains(&r.client))
                || now.unix_ms() - r.opened_at.unix_ms() <= crate::client_reports::FORGET_AFTER_MS
        });
    }

    /// A window says whether the tab of run `id` is on screen. A hidden
    /// run is not re-run when datasets change: it is marked stale. Shown
    /// again, a stale run re-runs once; the answer is whether it did (the
    /// window then fetches it).
    pub async fn set_visible(
        &self,
        svc: &crate::Services,
        id: &str,
        visible: bool,
    ) -> Result<bool, DomainError> {
        let rerun = {
            let mut runs = self.runs.lock();
            let open = runs
                .get_mut(id)
                .ok_or_else(|| DomainError::Invalid(format!("no open page run `{id}`")))?;
            open.hidden = !visible;
            let rerun = visible && std::mem::take(&mut open.stale);
            open.catching_up |= rerun;
            rerun
        };
        if rerun {
            self.rerun_with(svc, id, BTreeMap::new(), None, None)
                .await?;
        }
        Ok(rerun)
    }

    /// Re-run `id` with `params` over its own (a pick, a filter, a switch's
    /// param).
    pub async fn set_params(
        &self,
        svc: &crate::Services,
        id: &str,
        params: BTreeMap<String, SqlCell>,
    ) -> Result<(PageRun, RunChange), DomainError> {
        self.rerun_with(svc, id, params, None, None).await
    }

    /// Re-run `id` as it is (Refresh).
    pub async fn rerun(
        &self,
        svc: &crate::Services,
        id: &str,
    ) -> Result<(PageRun, RunChange), DomainError> {
        self.rerun_with(svc, id, BTreeMap::new(), None, None).await
    }

    async fn rerun_with(
        &self,
        svc: &crate::Services,
        id: &str,
        params: BTreeMap<String, SqlCell>,
        changed: Option<Changed<'_>>,
        shared: Option<&mut SharedMemos>,
    ) -> Result<(PageRun, RunChange), DomainError> {
        // Params a caller asks for; a refused ask is undone below.
        let asked = !params.is_empty();
        let (revision, req, seed, before) = {
            let mut runs = self.runs.lock();
            let open = runs
                .get_mut(id)
                .ok_or_else(|| DomainError::Invalid(format!("no open page run `{id}`")))?;
            let before = open.req.params.clone();
            // Merge desired params, reserve this request and capture its
            // memo under one lock. A concurrent refresh cannot reserve a
            // newer ticket with a stale request copied before this update.
            open.req.params.extend(params);
            open.revision = open.revision.wrapping_add(1);
            let seed = match changed {
                Some(c) if !open.catching_up => {
                    super::runner::unreached_by(&open.run, c.datasets, c.measures, c.keyed)
                }
                _ => HashMap::new(),
            };
            (open.revision, open.req.clone(), seed, before)
        };
        // What is active now, not at open: a capability turned on since
        // lets a page that needs it run.
        let mut req = req;
        req.ctx.active = req.ctx.active.as_ref().map(|_| {
            svc.capabilities
                .snapshot(&crate::config_service::read_config(&svc.config))
        });
        let seed_was_empty = seed.is_empty();
        // A change meanwhile is checked against the run as it is, which for
        // new params may not read what changed.
        let watch = asked.then(|| OpenWatch::begin(&self.revision));
        let runner = PageRunner::of(svc);
        let ran = match shared {
            None => runner.run_seeded(req.clone(), seed).await,
            Some(shared) => {
                let slot = shared.slot(&req);
                let mut memo = seed;
                memo.extend(slot.iter().map(|(k, v)| (k.clone(), v.clone())));
                let fresh = runner.run_in(req.clone(), &mut memo).await;
                *slot = memo;
                fresh
            }
        };
        let fresh = match ran {
            Ok(fresh) => fresh,
            Err(error) => {
                // The change that asked for this run is spent: the next one
                // runs every loader, as the old run missed it.
                // A newer request owns the run: its outcome decides.
                if let Some(open) = self
                    .runs
                    .lock()
                    .get_mut(id)
                    .filter(|o| o.revision == revision)
                {
                    open.catching_up = true;
                    if asked {
                        // The page refused the params asked for: the run
                        // stays as it was, its request too.
                        open.req.params = before;
                    } else {
                        // The request it holds no longer runs.
                        open.defunct = Some(error.to_string());
                    }
                }
                tracing::warn!(%error, run = %id, "a page re-run failed; the next one runs every loader");
                return Err(error);
            }
        };
        // Held until the run is published, as an open's is.
        let changes = self.revision.lock();
        let mut runs = self.runs.lock();
        let open = runs
            .get_mut(id)
            .ok_or_else(|| DomainError::Invalid(format!("no open page run `{id}`")))?;
        if open.revision != revision {
            // A newer request owns this run. A stale completion neither
            // publishes its rows nor restores its older params.
            return Ok((
                open.run.clone(),
                RunChange {
                    run_id: id.to_string(),
                    seq: open.seq,
                    loaders: Vec::new(),
                    tree: false,
                    params: false,
                },
            ));
        }
        let missed = watch.as_ref().is_some_and(|w| {
            changes.reaches(&fresh, w.observed) && !changes.reaches(&open.run, w.observed)
        });
        let mut change = diff(&open.run, &fresh);
        open.seq += 1;
        change.run_id = id.to_string();
        change.seq = open.seq;
        open.req = req;
        open.run = fresh.clone();
        open.defunct = None;
        // A run that ran every loader catches the open one up.
        if seed_was_empty {
            open.catching_up = false;
        }
        if missed {
            // The change loop passed it by: it has another look.
            open.catching_up = true;
            if let Some(tx) = self.signals.lock().as_ref() {
                let _ = tx.send(Signal::Everything);
            }
        }
        Ok((fresh, change))
    }

    /// Re-run each open run one of whose loaders read one of `datasets`
    /// (embedded pages' included). What changed, per run that changed.
    pub async fn datasets_changed(
        &self,
        svc: &crate::Services,
        datasets: &[String],
    ) -> Vec<RunChange> {
        self.changed(svc, datasets, &[]).await
    }

    /// Re-run each open run that read one of `datasets` or `measures`.
    pub async fn changed(
        &self,
        svc: &crate::Services,
        datasets: &[String],
        measures: &[String],
    ) -> Vec<RunChange> {
        self.changed_keyed(svc, datasets, measures, &[]).await
    }

    /// [`PageRuns::changed`], with datasets that changed at named keys: a
    /// run that read one only at other keys is not re-run.
    pub async fn changed_keyed(
        &self,
        svc: &crate::Services,
        datasets: &[String],
        measures: &[String],
        keyed: &[oxplow_db::KeyedChange],
    ) -> Vec<RunChange> {
        self.invalidate(&Signal::Datasets(datasets.to_vec()));
        self.invalidate(&Signal::Measures(measures.to_vec()));
        self.invalidate(&Signal::Keyed(keyed.to_vec()));
        self.rerun_reached(svc, datasets, measures, keyed, None)
            .await
    }

    /// [`PageRuns::changed_keyed`] for a change already recorded (the change
    /// loop's: `signal` recorded it when it came in, and a page opening
    /// meanwhile read that record once, not twice).
    async fn rerun_reached(
        &self,
        svc: &crate::Services,
        datasets: &[String],
        measures: &[String],
        keyed: &[oxplow_db::KeyedChange],
        sink: Option<&Sink<'_>>,
    ) -> Vec<RunChange> {
        let ids: Vec<String> = {
            let mut runs = self.runs.lock();
            let mut live = Vec::new();
            for (id, r) in runs.iter_mut() {
                if !reads_any(&r.run, datasets, measures, keyed) {
                    continue;
                }
                if r.hidden {
                    r.stale = true;
                } else {
                    live.push(id.clone());
                }
            }
            live
        };
        self.rerun_changed(
            svc,
            ids,
            Some(Changed {
                datasets,
                measures,
                keyed,
            }),
            sink,
        )
        .await
    }

    /// Re-run every open run (the catalog changed, or the change loop
    /// missed something).
    pub async fn all_changed(&self, svc: &crate::Services) -> Vec<RunChange> {
        self.invalidate(&Signal::Everything);
        self.rerun_all_live(svc, None).await
    }

    /// [`PageRuns::all_changed`] for a change already recorded.
    async fn rerun_all_live(
        &self,
        svc: &crate::Services,
        sink: Option<&Sink<'_>>,
    ) -> Vec<RunChange> {
        let ids: Vec<String> = {
            let mut runs = self.runs.lock();
            let mut live = Vec::new();
            for (id, r) in runs.iter_mut() {
                if r.hidden {
                    r.stale = true;
                } else {
                    live.push(id.clone());
                }
            }
            live
        };
        self.rerun_changed(svc, ids, None, sink).await
    }

    /// Re-run `ids`; with `changed`, keeping the loaders the change didn't
    /// reach. Each change goes to `sink` as its run finishes, and is also
    /// in the answer.
    async fn rerun_changed(
        &self,
        svc: &crate::Services,
        ids: Vec<String>,
        changed: Option<Changed<'_>>,
        sink: Option<&Sink<'_>>,
    ) -> Vec<RunChange> {
        let mut out = Vec::new();
        // One change: runs of one viewer and view context run a loader they
        // share once (the panels that borrow one page's loader).
        let mut shared = SharedMemos::default();
        for id in ids {
            let started = std::time::Instant::now();
            let outcome = self
                .rerun_with(svc, &id, BTreeMap::new(), changed, Some(&mut shared))
                .await;
            let took = started.elapsed();
            if took >= SLOW_RERUN {
                let loaders = match &outcome {
                    Ok((_, change)) => change.loaders.join(","),
                    Err(_) => String::new(),
                };
                tracing::warn!(
                    run = %id,
                    page = %self.get(&id).map(|r| r.page.id.clone()).unwrap_or_default(),
                    %loaders,
                    took_ms = took.as_millis() as u64,
                    "slow page re-run"
                );
            }
            match outcome {
                Ok((_, change)) if !change.loaders.is_empty() || change.tree || change.params => {
                    if let Some(sink) = sink {
                        sink(change.clone());
                    }
                    out.push(change)
                }
                Ok(_) => {}
                // Its page went (a deploy removed it): it stays as it was;
                // the window's next fetch says why.
                Err(error) => tracing::debug!(%error, run = %id, "an open page run didn't re-run"),
            }
        }
        out
    }
}

/// The loader runs one pass of re-runs made, per viewer and view context:
/// a loader depends on both (a command loader runs as its viewer), so only
/// runs that agree on them share.
#[derive(Default)]
struct SharedMemos(Vec<(ViewContext, Actor, super::runner::Memo)>);

impl SharedMemos {
    fn slot(&mut self, req: &RunRequest) -> &mut super::runner::Memo {
        let at = match self
            .0
            .iter()
            .position(|(ctx, viewer, _)| *ctx == req.ctx && *viewer == req.viewer)
        {
            Some(at) => at,
            None => {
                self.0
                    .push((req.ctx.clone(), req.viewer.clone(), Default::default()));
                self.0.len() - 1
            }
        };
        &mut self.0[at].2
    }
}

/// Whether a loader of `run` (or of a page embedded in it) read one of
/// `datasets`: a query's reads, a command loader's declared `reads`.
fn reads_any(
    run: &PageRun,
    datasets: &[String],
    measures: &[String],
    keyed: &[oxplow_db::KeyedChange],
) -> bool {
    let own =
        run.page.loaders.iter().any(|decl| {
            decl.reads.iter().any(|m| datasets.contains(m))
                || decl.reads_params.iter().any(|p| {
                    super::runner::context_reads(&run.page, p)
                        .iter()
                        .any(|m| datasets.iter().any(|x| x == m))
                })
                || run.loaders.get(&decl.name).is_some_and(|r| {
                    // A failed loader is tried again by any change: its reads
                    // say nothing of what it missed.
                    r.error.is_some()
                        || r.result.reads.datasets.iter().any(|m| {
                            datasets.contains(m) && !r.result.reads.measure_scoped.contains(m)
                        })
                        || r.result.reads.reached_by(datasets, keyed)
                        || r.result.reads.measures.iter().any(|m| measures.contains(m))
                })
        });
    own || embeds(&run.tree).any(|e| reads_any(e, datasets, measures, keyed))
        || run
            .rail
            .as_ref()
            .is_some_and(|r| embeds(r).any(|e| reads_any(e, datasets, measures, keyed)))
}

fn embeds(node: &RunNode) -> Box<dyn Iterator<Item = &PageRun> + '_> {
    Box::new(
        node.embed
            .as_deref()
            .into_iter()
            .chain(node.children.iter().flat_map(embeds)),
    )
}

/// The loaders whose result or error differs between `old` and `new`
/// (embedded pages' as `<embed id>/<loader>`), and whether either root's
/// tree or embedded page changed.
fn diff(old: &PageRun, new: &PageRun) -> RunChange {
    let mut names: Vec<&str> = new
        .page
        .loaders
        .iter()
        .map(|decl| decl.name.as_str())
        .collect();
    for decl in &old.page.loaders {
        if !names.contains(&decl.name.as_str()) {
            names.push(&decl.name);
        }
    }
    let mut loaders: Vec<String> = names
        .into_iter()
        .filter(|name| {
            let (a, b) = (old.loaders.get(*name), new.loaders.get(*name));
            // Completeness and provenance can change while the retained
            // cells stay identical (for example a newly truncated result).
            a.map(|run| (&run.result, &run.error)) != b.map(|run| (&run.result, &run.error))
        })
        .map(str::to_string)
        .collect();
    let mut tree = shape(&old.tree) != shape(&new.tree)
        || old.rail.as_ref().map(shape) != new.rail.as_ref().map(shape)
        || old.page != new.page;
    let mut old_embeds = embed_runs(&old.tree, "");
    let mut new_embeds = embed_runs(&new.tree, "");
    // Rail nodes share the page's node-id namespace: their action/fetch
    // paths have no additional `rail/` segment.
    if let Some(rail) = &old.rail {
        old_embeds.extend(embed_runs(rail, ""));
    }
    if let Some(rail) = &new.rail {
        new_embeds.extend(embed_runs(rail, ""));
    }
    tree |= old_embeds
        .iter()
        .any(|(path, _)| !new_embeds.iter().any(|(new_path, _)| new_path == path));
    for (path, run) in &new_embeds {
        match old_embeds.iter().find(|(p, _)| p == path) {
            Some((_, before)) => {
                let inner = diff(before, run);
                loaders.extend(inner.loaders.into_iter().map(|l| format!("{path}/{l}")));
                tree |= inner.tree;
            }
            None => tree = true,
        }
    }
    RunChange {
        run_id: String::new(),
        seq: 0,
        loaders,
        tree,
        params: old.params != new.params,
    }
}

/// A tree's node ids and errors, without its embeds' runs.
fn shape(node: &RunNode) -> Vec<(String, Option<String>)> {
    let mut out = vec![(node.id.clone(), node.error.clone())];
    for c in &node.children {
        out.extend(shape(c));
    }
    out
}

fn embed_runs<'r>(node: &'r RunNode, prefix: &str) -> Vec<(String, &'r PageRun)> {
    let path = format!("{prefix}{}", node.id);
    let mut out = Vec::new();
    if let Some(e) = &node.embed {
        out.push((path.clone(), e.as_ref()));
    }
    for c in &node.children {
        out.extend(embed_runs(c, prefix));
    }
    out
}

#[cfg(test)]
mod diff_tests {
    use super::*;
    use crate::pages::runner::LoaderRun;

    fn fixture(slug: &str) -> PageRun {
        let page = crate::pages::schema::parse_page(
            "acme",
            "acme",
            slug,
            "diff-test.yaml",
            "title: Diff test\nloaders:\n  value: { rows: [{ n: 1 }] }\nview: { viz: table, from: value }\nrail: { id: rail-embed, embed: { page: acme/child } }\n",
            crate::pages::schema::PageKind::Page,
        )
        .unwrap();
        let tree = RunNode {
            id: page.view.id.clone(),
            children: Vec::new(),
            embed: None,
            error: None,
            replaced_by: None,
            action_point: None,
            link: None,
        };
        PageRun {
            inactive: None,
            page,
            params: BTreeMap::new(),
            loaders: BTreeMap::from([(
                "value".into(),
                LoaderRun {
                    result: oxplow_db::SqlQueryResult {
                        columns: vec!["n".into()],
                        rows: vec![vec![SqlCell::Int(1)]],
                        ..Default::default()
                    },
                    whole: None,
                    error: None,
                    key: "value-key".into(),
                    reads_files: false,
                },
            )]),
            tree,
            rail: None,
            alert: None,
            badge: None,
            see_also: Vec::new(),
        }
    }

    /// Params that changed are a change, though no loader's rows did: a
    /// re-run that took over a request to set them is the one the window
    /// must draw.
    #[test]
    fn changed_params_are_a_change() {
        let old = fixture("p");
        let mut new = fixture("p");
        new.params.insert("days".into(), SqlCell::Int(7));
        let change = diff(&old, &new);
        assert!(change.params && !change.tree && change.loaders.is_empty());
    }

    #[test]
    fn truncation_and_provenance_changes_notify_without_cell_changes() {
        let old = fixture("host");
        let changes: [fn(&mut oxplow_db::SqlQueryResult); 3] = [
            |result| result.truncated = true,
            |result| result.generation = Some("generation-b".into()),
            |result| result.reads.datasets.push("v_task".into()),
        ];
        for change in changes {
            let mut new = old.clone();
            change(&mut new.loaders.get_mut("value").unwrap().result);
            let changed = diff(&old, &new);
            assert_eq!(changed.loaders, ["value"]);
            assert!(!changed.tree);
        }
    }

    #[test]
    fn a_rail_embeds_changed_loader_uses_the_normal_node_path() {
        let mut old = fixture("host");
        old.rail = Some(RunNode {
            id: "rail-embed".into(),
            children: Vec::new(),
            embed: Some(Box::new(fixture("child"))),
            error: None,
            replaced_by: None,
            action_point: None,
            link: None,
        });
        let mut new = old.clone();
        new.rail
            .as_mut()
            .unwrap()
            .embed
            .as_mut()
            .unwrap()
            .loaders
            .get_mut("value")
            .unwrap()
            .result
            .rows[0][0] = SqlCell::Int(2);
        let changed = diff(&old, &new);
        assert_eq!(changed.loaders, ["rail-embed/value"]);
        assert!(!changed.tree);
    }

    #[test]
    fn removing_an_embed_or_rail_notifies_even_when_node_ids_are_unchanged() {
        let mut old = fixture("host");
        old.rail = Some(RunNode {
            id: "rail-embed".into(),
            children: Vec::new(),
            embed: Some(Box::new(fixture("child"))),
            error: None,
            replaced_by: None,
            action_point: None,
            link: None,
        });
        let mut new = old.clone();
        new.rail.as_mut().unwrap().embed = None;
        assert!(diff(&old, &new).tree);
        new.rail = None;
        assert!(diff(&old, &new).tree);
        // The same removal rule applies to the main tree's embeds.
        old.tree.embed = Some(Box::new(fixture("child")));
        new = old.clone();
        new.tree.embed = None;
        assert!(diff(&old, &new).tree);
    }

    #[test]
    fn removing_a_loader_names_its_missing_result() {
        let old = fixture("host");
        let mut new = old.clone();
        new.loaders.clear();
        new.page.loaders.clear();
        let changed = diff(&old, &new);
        assert_eq!(changed.loaders, ["value"]);
        assert!(changed.tree);
    }
}

#[cfg(test)]
mod rerun_tests {
    use super::*;

    fn request(page: &str) -> RunRequest {
        RunRequest {
            target: super::super::runner::RunTarget::Spec(Arc::new(
                crate::pages::schema::parse_inline_page(page).unwrap(),
            )),
            params: BTreeMap::new(),
            ctx: ViewContext::default(),
            viewer: Actor::Human,
        }
    }

    const PAGE: &str = "title: T\nloaders:\n  n: { sql: \"SELECT count(*) AS n FROM v_dataset\" }\nview: { viz: table, from: n }\n";

    /// What is active is read again for each re-run: a page opened while
    /// a capability it needs was off runs once it is on.
    #[tokio::test]
    async fn a_re_run_sees_what_is_active_now() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let now = fx
            .svc
            .capabilities
            .snapshot(&crate::config_service::read_config(&fx.svc.config));
        assert!(
            now.unmet(&["snapshots".to_string()]).is_empty(),
            "the fixture has snapshots"
        );
        let runs = PageRuns::default();
        let mut req = request(&format!("needs: [snapshots]\n{PAGE}"));
        req.ctx.active = Some(crate::capabilities::Active::default());
        let (id, run) = runs.open(&fx.svc, req, "w").await.unwrap();
        assert!(run.inactive.is_some(), "opened while it was off");
        let (run, _) = runs.rerun(&fx.svc, &id).await.unwrap();
        assert!(run.inactive.is_none(), "{:?}", run.inactive);
    }

    /// A re-run that fails (its page went) has consumed the change that
    /// asked for it: the next re-run runs every loader, so nothing the
    /// change reached is kept as it was.
    #[tokio::test]
    async fn a_failed_re_run_keeps_its_change_for_the_next_one() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let runs = PageRuns::default();
        let (id, _) = runs.open(&fx.svc, request(PAGE), "w").await.unwrap();
        runs.runs.lock().get_mut(&id).unwrap().req.target =
            super::super::runner::RunTarget::Page("nowhere/gone".into());
        runs.changed(&fx.svc, &["v_dataset".to_string()], &[]).await;
        assert!(
            runs.runs.lock().get(&id).unwrap().catching_up,
            "the failed re-run left its change unrecorded"
        );
    }

    /// Changes that keep arriving while a page opens don't keep its first
    /// read retrying: it is kept after one retry and run again as a change.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opening_a_page_stops_retrying_under_a_stream_of_changes() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let runs = PageRuns::default();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spam = {
            let (runs, stop) = (runs.clone(), stop.clone());
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    runs.notify_datasets(&["v_dataset".to_string()]);
                    tokio::task::yield_now().await;
                }
            })
        };
        let opened = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            runs.open(&fx.svc, request(PAGE), "w"),
        )
        .await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = spam.await;
        assert!(opened.is_ok(), "the open kept retrying");
    }

    /// A change that lands while a run reads for new params finds the run
    /// as it was, which may not read what changed: the run is taken again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_while_new_params_are_read_is_not_missed() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let runs = PageRuns::default();
        // Its loader runs only with `q` set.
        let page = PAGE
            .replace("title: T\n", "title: T\nparams: [{ name: q }]\n")
            .replace("from: n }", "from: n, when: { not_empty: [q] } }");
        let (id, _) = runs.open(&fx.svc, request(&page), "w").await.unwrap();
        let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
        *runs.signals.lock() = Some(told);
        let q = |n| BTreeMap::from([("q".to_string(), n)]);
        let (read, _) = runs
            .set_params(&fx.svc, &id, q(SqlCell::Int(1)))
            .await
            .unwrap();
        assert!(read.loaders.contains_key("n"));
        let none = q(SqlCell::Null(()));
        let (unread, _) = runs.set_params(&fx.svc, &id, none).await.unwrap();
        assert!(!unread.loaders.contains_key("n"));
        assert!(heard.try_recv().is_err(), "nothing changed meanwhile");

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spam = {
            let (runs, stop) = (runs.clone(), stop.clone());
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    runs.notify_datasets(&["v_dataset".to_string()]);
                    tokio::task::yield_now().await;
                }
            })
        };
        let set = runs.set_params(&fx.svc, &id, q(SqlCell::Int(2))).await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = spam.await;
        set.unwrap();
        assert!(runs.runs.lock().get(&id).unwrap().catching_up);
        let mut again = false;
        while let Ok(signal) = heard.try_recv() {
            again |= matches!(signal, Signal::Everything);
        }
        assert!(again, "the run waits for another change");
    }

    /// A pass tells the windows of a run's change before it re-runs the
    /// next one, not after all of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_sends_each_change_as_its_run_finishes() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let runs = PageRuns::default();
        for client in ["a", "b"] {
            runs.open(&fx.svc, request(PAGE), client).await.unwrap();
        }
        // Make the next re-run change something.
        let ahead = |runs: &PageRuns| runs.runs.lock().values().filter(|r| r.seq > 0).count();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let (runs, seen) = (runs.clone(), seen.clone());
            move |_: RunChange| seen.lock().push(ahead(&runs))
        };
        for open in runs.runs.lock().values_mut() {
            for loader in open.run.loaders.values_mut() {
                loader.result.rows.clear();
            }
        }
        runs.rerun_reached(&fx.svc, &["v_dataset".to_string()], &[], &[], Some(&sink))
            .await;
        assert_eq!(
            *seen.lock(),
            [1, 2],
            "the first change went out before the second run finished"
        );
    }

    /// What every open has already seen is not kept: the record doesn't
    /// grow with the changes of a long session.
    #[test]
    fn the_invalidation_record_forgets_what_no_open_can_ask_about() {
        let change = |key: &str| {
            Signal::Keyed(vec![oxplow_db::KeyedChange {
                dataset: "v_task".into(),
                column: "id".into(),
                keys: vec![key.into()],
            }])
        };
        let mut record = Invalidations::default();
        record.record(&change("a"));
        assert!(record.keyed.is_empty(), "no open was reading");
        let observed = record.begin();
        record.record(&change("b"));
        record.record(&Signal::Datasets(vec!["v_task".into()]));
        assert_eq!(record.keyed.len(), 1, "an open in flight may ask");
        assert_eq!(record.datasets.len(), 1);
        record.end(observed);
        assert!(record.keyed.is_empty() && record.datasets.is_empty());
    }
}
