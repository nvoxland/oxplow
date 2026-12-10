//! Delivery from the event log to its consumers (`.context/data-model.md`
//! "event_log").
//!
//! **At least once, forward only.** Each consumer has a checkpoint (the
//! last `seq` it handled). The pump reads `seq > checkpoint` in batches
//! and, for every event, runs the handler and advances the checkpoint in
//! **one transaction**, so a consumer's writes and its position can never
//! disagree. A handler that fails has its writes rolled back to a
//! savepoint, the event is parked in the dead-letter table with the
//! error, and the checkpoint still advances: one poison event never
//! stalls the pump, and nothing is skipped silently — a person retries
//! or discards the letter (`retry_dead_letter` / `discard_dead_letter`).
//!
//! **Async consumers** (P2.6.2) do work that can't live in a
//! SQLite transaction — take a snapshot, call a service. The pump runs the
//! handler outside any transaction and checkpoints only after it returns,
//! so a crash mid-work re-delivers the event on the next run: an async
//! handler must be idempotent. A `Busy` failure leaves the checkpoint
//! where it is (the event is retried on the next run, and later events for
//! that consumer wait behind it); any other failure or a panic parks the
//! event as a dead letter and moves on, like the sync kind.
//!
//! **Order a consumer can rely on.** An async consumer (a collector, an
//! effect) handles an event only after every sync consumer has handled
//! it and every earlier event: `run_slot` catches the projections up
//! before each batch. Between async consumers there is no order unless one
//! declares `after`.
//!
//! [`EventPump::settle`] runs the pump now and waits (bounded) for it — a
//! caller whose answer depends on a consumer's effect (a turn-end
//! advisory reads the turn's checkpoint) settles instead of
//! re-implementing the effect inline. One run at a time: the loop and a
//! settle never deliver the same event concurrently.
//!
//! **Waking.** Producers call [`EventPump::wake`] after their transaction
//! commits (the in-memory `OxplowEvent` broadcast is the UI's wake-up;
//! this is the pump's). The sync loop reads the new events once and wakes
//! only the async consumers that handle one of their types
//! ([`EventPump::route`]). The loops also run on boot and on a slow timer,
//! so a producer without a wake still delivers.

use oxplow_domain::events::at_latest;
use oxplow_domain::vocabulary::{Vocabulary, VocabularyHandle};
use std::sync::Arc;
use std::time::Duration;

use oxplow_db::event_log_store::{
    dead_letter_tx, read_after_tx, set_checkpoint_tx, set_dead_letter_state_tx, DeadLetter,
    SqliteEventLogStore,
};
use oxplow_db::Database;
use oxplow_domain::{DomainError, StoredEvent};
use tokio::sync::Notify;

/// Core's own event consumers, by name: what an extension's `after:` may
/// name as `oxplow:oxplow/consumer?name=<name>` (`oxplow_domain::ordering`). The two that run
/// extensions' effects and collectors aren't here: an `after:` names the
/// effect or collector itself.
pub const CORE_CONSUMERS: &[&str] = &[
    "advisories.post_tool",
    "advisories.post_tool.immediate",
    "advisories.turn_end",
    "agent.context_changes",
    "capabilities.agent_text",
    "change.analyze",
    "collection",
    "collection.run_reports",
    "config.extensions",
    "config.file_kinds",
    "config.metrics",
    "config.providers",
    "config.scripts",
    "extension.auto_enable",
    "extension_datasets.entities",
    "metrics.entity_states",
    "record.file_reads",
    "refs.drift",
    "search.index",
    "snapshots.switch",
    "symbols.collect",
    "thread.checkpoint",
    "token_usage.otlp",
    "token_usage.turns",
    "tool_call.project",
    "tree.head",
    "ui.push",
];

/// A consumer whose work runs outside the pump's transaction (see the
/// module docs). `handle` must be idempotent: it is re-run after a crash
/// between the work and the checkpoint.
#[async_trait::async_trait]
pub trait AsyncEventConsumer: Send + Sync {
    /// Stable name, keying the checkpoint and dead letters.
    fn name(&self) -> &'static str;
    /// Consumers whose effect this one reads: an event reaches this one
    /// only once each of theirs has checkpointed past it (until then it is
    /// deferred, and later events wait behind it). Owned names: a
    /// collector consumer's list comes from what collectors declare.
    fn after(&self) -> Vec<String> {
        Vec::new()
    }
    /// The consumers an event of `event_type` waits on — a subset of
    /// [`Self::after`] for a consumer whose predecessors depend on what it
    /// is handling (`collector.triggers`). `after` alone orders the
    /// consumers when the pump settles.
    fn after_for(&self, event_type: &str) -> Vec<String> {
        let _ = event_type;
        self.after()
    }
    fn handles(&self, event_type: &str) -> bool;
    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError>;
}

/// Something that reacts to events: a projection, an ingester, an effect.
pub trait EventConsumer: Send + Sync {
    /// Stable name; the checkpoint and dead letters are keyed by it, so
    /// renaming a consumer restarts it from the beginning of the log.
    fn name(&self) -> &'static str;

    /// Whether this consumer wants `event_type`. Events it doesn't want
    /// are skipped (the checkpoint still advances past them).
    fn handles(&self, event_type: &str) -> bool;

    /// Handle one event inside the pump's transaction. Any write made
    /// through `conn` commits with the checkpoint, or rolls back with the
    /// dead letter if this returns `Err`.
    fn handle(&self, conn: &rusqlite::Connection, event: &StoredEvent) -> Result<(), DomainError>;
}

/// What one [`EventPump::run_once`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PumpReport {
    pub handled: usize,
    pub skipped: usize,
    pub dead_lettered: usize,
    /// Async deliveries that failed transiently and wait for the next run.
    pub deferred: usize,
}

impl PumpReport {
    fn add(&mut self, other: PumpReport) {
        self.handled += other.handled;
        self.skipped += other.skipped;
        self.dead_lettered += other.dead_lettered;
        self.deferred += other.deferred;
    }
}

pub struct EventPump {
    db: Database,
    log: SqliteEventLogStore,
    consumers: Vec<Arc<dyn EventConsumer>>,
    async_consumers: parking_lot::RwLock<Vec<Arc<AsyncSlot>>>,
    /// One sync-consumer run at a time.
    run_lock: tokio::sync::Mutex<()>,
    notify: Notify,
    batch: usize,
    /// Reads of the log and of checkpoints ([`Self::log_reads`]).
    log_reads: std::sync::atomic::AtomicU64,
    /// Every sync consumer has handled the log up to here (memory only): an
    /// async batch ending at or before it needs no sync catch-up.
    sync_through: std::sync::atomic::AtomicI64,
    /// The newest `seq` the loop has routed to the consumers that handle it
    /// (`-1`: not started).
    routed_through: std::sync::atomic::AtomicI64,
    /// The event each consumer waits on, its handler answering that storage
    /// can't take the work now, and since when ([`Self::waited_too_long`]).
    waiting: parking_lot::Mutex<std::collections::HashMap<&'static str, (i64, std::time::Instant)>>,
    /// [`MAX_WAIT`]; a test's own.
    max_wait: Duration,
    /// Set by [`Self::spawn`], so a consumer registered later gets its loop.
    spawned: std::sync::OnceLock<std::sync::Weak<EventPump>>,
}

/// One async consumer and what keeps it independent of the others: its
/// own run lock (the loop, a settle and a manual run never deliver the same
/// event twice) and its own wake-up, so a slow consumer (a model call)
/// delays only itself.
struct AsyncSlot {
    consumer: Arc<dyn AsyncEventConsumer>,
    lock: tokio::sync::Mutex<()>,
    notify: Notify,
    checkpoint_changed: Notify,
    /// A delivery failed transiently: the slot is woken again by the loop
    /// until it catches up, wake or no wake.
    retry: std::sync::atomic::AtomicBool,
}

/// How long the loop sleeps between unprompted runs.
const IDLE_INTERVAL: Duration = Duration::from_secs(5);

/// How long one event may wait for storage to take its handler's work. What
/// looks passing may not be (a temporary folder that is gone, a query that
/// needs more room than the disk will have), and every later event of its
/// consumer waits behind it.
const MAX_WAIT: Duration = Duration::from_secs(30 * 60);

impl EventPump {
    pub fn new(
        db: Database,
        log: SqliteEventLogStore,
        consumers: Vec<Arc<dyn EventConsumer>>,
    ) -> Self {
        Self {
            db,
            log,
            consumers,
            async_consumers: parking_lot::RwLock::new(Vec::new()),
            run_lock: tokio::sync::Mutex::new(()),
            notify: Notify::new(),
            batch: 64,
            log_reads: std::sync::atomic::AtomicU64::new(0),
            sync_through: std::sync::atomic::AtomicI64::new(0),
            routed_through: std::sync::atomic::AtomicI64::new(-1),
            waiting: Default::default(),
            max_wait: MAX_WAIT,
            spawned: std::sync::OnceLock::new(),
        }
    }

    /// Add an async consumer. Services and boot register them once the
    /// services they drive exist; one registered after [`Self::spawn`]
    /// gets its loop at once.
    /// Every consumer's name, sync and async: what an `after` may name.
    pub fn consumer_names(&self) -> Vec<&'static str> {
        self.consumers
            .iter()
            .map(|c| c.name())
            .chain(
                self.async_consumers
                    .read()
                    .iter()
                    .map(|s| s.consumer.name()),
            )
            .collect()
    }

    pub fn register_async(&self, consumer: Arc<dyn AsyncEventConsumer>) {
        let slot = Arc::new(AsyncSlot {
            consumer,
            lock: tokio::sync::Mutex::new(()),
            notify: Notify::new(),
            checkpoint_changed: Notify::new(),
            retry: std::sync::atomic::AtomicBool::new(false),
        });
        self.async_consumers.write().push(slot.clone());
        if let Some(pump) = self.spawned.get().and_then(std::sync::Weak::upgrade) {
            pump.spawn_slot(slot);
        }
    }

    fn async_slots(&self) -> Vec<Arc<AsyncSlot>> {
        self.async_consumers.read().clone()
    }

    /// Run the named async consumers now and wait up to `timeout` for them
    /// to catch up — for a caller whose answer needs their effect.
    /// `true` when everything outstanding for them was delivered (handled
    /// or parked); `false` on timeout, a run error, or a deferred delivery —
    /// the work then finishes on a later run. The run is spawned, so a
    /// timeout abandons the wait, never the work. Only the named consumers
    /// run: a slow one elsewhere (a model call) never holds a settle up.
    /// [`Self::settle`] over every async consumer: for a caller that needs
    /// everything an event set off to have happened (a test's next step).
    pub async fn settle_all(self: &Arc<Self>, timeout: Duration) -> bool {
        let names: Vec<String> = self
            .async_slots()
            .iter()
            .map(|s| s.consumer.name().to_string())
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.settle(&names, timeout).await
    }

    pub async fn settle(self: &Arc<Self>, consumers: &[&str], timeout: Duration) -> bool {
        self.settle_inner(consumers, timeout).await
    }

    /// Wait for the background consumers to pass this hook's event.
    /// Later arrivals and other consumers are outside this wait.
    pub(crate) async fn wait_for_hook_event(
        &self,
        consumer: &str,
        seq: i64,
        timeout: Duration,
    ) -> bool {
        let Some(slot) = self
            .async_slots()
            .into_iter()
            .find(|s| s.consumer.name() == consumer)
        else {
            return false;
        };
        let wait = async {
            loop {
                // Subscribe before the read so a concurrent checkpoint can't
                // pass between the read and the start of the wait.
                let mut changed = std::pin::pin!(slot.checkpoint_changed.notified());
                changed.as_mut().enable();
                if self.log.checkpoint(consumer.to_owned()).await? >= seq {
                    return Ok::<_, DomainError>(());
                }
                changed.await;
            }
        };
        match tokio::time::timeout(timeout, wait).await {
            Ok(Ok(())) => true,
            Ok(Err(err)) => {
                tracing::warn!(%err, "event pump: hook checkpoint read failed");
                false
            }
            Err(_) => false,
        }
    }

    async fn settle_inner(self: &Arc<Self>, consumers: &[&str], timeout: Duration) -> bool {
        let pump = self.clone();
        let slots: Vec<Arc<AsyncSlot>> = self
            .async_slots()
            .into_iter()
            .filter(|s| consumers.contains(&s.consumer.name()))
            .collect();
        // Side by side within a level, so the wait is the slowest
        // consumer's rather than the sum; a consumer runs in a level after
        // the ones it declares `after`.
        let run = tokio::spawn(async move {
            let mut report = PumpReport::default();
            for level in settle_levels(slots) {
                let runs = level.iter().map(|slot| pump.run_slot(slot));
                for ran in futures::future::join_all(runs).await {
                    report.add(ran?);
                }
            }
            Ok::<_, DomainError>(report)
        });
        match tokio::time::timeout(timeout, run).await {
            Ok(Ok(Ok(report))) => report.deferred == 0,
            Ok(Ok(Err(err))) => {
                tracing::warn!(error = %err, "event pump: settle run failed");
                false
            }
            Ok(Err(join)) => {
                tracing::warn!(error = %join, "event pump: settle run panicked");
                false
            }
            Err(_) => false,
        }
    }

    pub fn consumers(&self) -> &[Arc<dyn EventConsumer>] {
        &self.consumers
    }

    /// A slot's run changed something: the loop routes any events it
    /// logged, and a consumer ordered `after` this one wakes, since it waits
    /// on this one's checkpoint. No other slot has a reason to read.
    fn wake_others(&self, except: &AsyncSlot) {
        self.notify.notify_one();
        let name = except.consumer.name();
        for slot in self.async_slots() {
            if !std::ptr::eq(slot.as_ref(), except)
                && slot.consumer.after().iter().any(|a| a == name)
            {
                slot.notify.notify_one();
            }
        }
    }

    /// Tell the loop there is something new. Cheap; call it after a
    /// producer's transaction commits. The loop reads the new events once
    /// and wakes only the consumers that handle one ([`Self::route`]).
    pub fn wake(&self) {
        self.notify.notify_one();
    }

    /// Read the events logged since the last routing, once, and wake the
    /// async consumers that handle one of their types (and those retrying a
    /// transient failure). A consumer with nothing it handles stays asleep:
    /// its checkpoint moves over the events it skipped on its next run.
    async fn route(&self) -> Result<(), DomainError> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut through = self.routed_through.load(Relaxed);
        let first = through < 0;
        if first {
            // First run: everything older is the boot run's business.
            self.log_reads.fetch_add(1, Relaxed);
            through = self.log.head_seq().await?;
        }
        let mut types = std::collections::HashSet::new();
        loop {
            let events = self.read_after(through).await?;
            let Some(last) = events.last() else { break };
            through = last.seq;
            types.extend(events.iter().map(|e| e.envelope.event_type.clone()));
        }
        self.routed_through.store(through, Relaxed);
        let slots = self.async_slots();
        let mut woken: std::collections::HashSet<&'static str> = slots
            .iter()
            .filter(|slot| {
                slot.retry.load(Relaxed) || types.iter().any(|t| slot.consumer.handles(t))
            })
            .map(|slot| slot.consumer.name())
            .collect();
        // A woken consumer waits on the ones it runs after: those that don't
        // handle these types are woken too, to step past them (their
        // checkpoint moves, and that wakes it), not left to their idle timer.
        let mut grew = true;
        while grew {
            grew = false;
            for slot in &slots {
                if !woken.contains(slot.consumer.name()) {
                    continue;
                }
                for before in types
                    .iter()
                    .flat_map(|t| slot.consumer.after_for(t))
                    .collect::<Vec<_>>()
                {
                    if let Some(prior) = slots.iter().find(|s| s.consumer.name() == before) {
                        grew |= woken.insert(prior.consumer.name());
                    }
                }
            }
        }
        for slot in &slots {
            // Once at the start, every slot: an event appended after its
            // boot run and before the read above is in nobody's `types`.
            if first || woken.contains(slot.consumer.name()) {
                slot.notify.notify_one();
            }
        }
        Ok(())
    }

    /// Run the in-transaction (sync) consumers — the projections — until
    /// each has caught up with the log: what a write's caller reads right
    /// after it (`CommandBus::run`).
    pub async fn deliver_projections(&self) -> Result<PumpReport, DomainError> {
        self.run_sync().await
    }

    /// Run every consumer until each has caught up with the log.
    pub async fn run_once(&self) -> Result<PumpReport, DomainError> {
        let mut report = self.run_sync().await?;
        for slot in self.async_slots() {
            report.add(self.run_slot(&slot).await?);
        }
        Ok(report)
    }

    /// How many times the pump has read the log or a checkpoint: what a
    /// wake costs, so a change that fans out reads shows.
    pub fn log_reads(&self) -> u64 {
        self.log_reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    async fn checkpoint_of(&self, consumer: &str) -> Result<i64, DomainError> {
        self.log_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.log.checkpoint(consumer.to_string()).await
    }

    async fn read_after(&self, after: i64) -> Result<Vec<StoredEvent>, DomainError> {
        self.log_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.log.read_after(after, self.batch).await
    }

    /// The sync consumers, one run at a time.
    async fn run_sync(&self) -> Result<PumpReport, DomainError> {
        let _one_run = self.run_lock.lock().await;
        let mut report = PumpReport::default();
        let mut through = i64::MAX;
        for consumer in &self.consumers {
            loop {
                let cp = self.checkpoint_of(consumer.name()).await?;
                let events = self.read_after(cp).await?;
                if events.is_empty() {
                    through = through.min(cp);
                    break;
                }
                for event in events {
                    match self.deliver(consumer.clone(), Arc::new(event)).await? {
                        Delivery::Handled => report.handled += 1,
                        Delivery::Skipped => report.skipped += 1,
                        Delivery::DeadLettered => report.dead_lettered += 1,
                        Delivery::Deferred => report.deferred += 1,
                    }
                }
            }
        }
        // Only ever forward: a checkpoint never goes back.
        self.sync_through
            .fetch_max(through, std::sync::atomic::Ordering::Relaxed);
        Ok(report)
    }

    /// One async consumer until it has caught up (or deferred), under its
    /// own lock.
    async fn run_slot(&self, slot: &AsyncSlot) -> Result<PumpReport, DomainError> {
        let _one_run = slot.lock.lock().await;
        let consumer = &slot.consumer;
        let mut report = PumpReport::default();
        {
            'consumer: loop {
                let cp = self.checkpoint_of(consumer.name()).await?;
                let events = self.read_after(cp).await?;
                if events.is_empty() {
                    break;
                }
                // Every sync projection has caught up with these events
                // before a handler reads them: the sync loop and this one
                // are independent, so without it a collector can read a
                // projection (tool-call paths) its own event is ahead of.
                // Only a batch with something this consumer will handle reads
                // them, and only past what the projections already reached.
                let wanted_to = events
                    .iter()
                    .rev()
                    .find(|e| delivers(consumer.handles(&e.envelope.event_type), e))
                    .map(|e| e.seq);
                if wanted_to.is_some_and(|seq| {
                    seq > self.sync_through.load(std::sync::atomic::Ordering::Relaxed)
                }) {
                    self.run_sync().await?;
                }
                // The last event the consumer has no handler for, whose
                // checkpoint isn't written yet: a run of them is one write
                // (a handled event's checkpoint covers the ones before it).
                let mut skipped_to: Option<i64> = None;
                for event in events {
                    if !delivers(consumer.handles(&event.envelope.event_type), &event) {
                        report.skipped += 1;
                        skipped_to = Some(event.seq);
                        continue;
                    }
                    match self
                        .deliver_async(consumer.clone(), Arc::new(event))
                        .await?
                    {
                        Delivery::Handled => report.handled += 1,
                        Delivery::Skipped => report.skipped += 1,
                        Delivery::DeadLettered => report.dead_lettered += 1,
                        Delivery::Deferred => {
                            // Later events wait behind this one (per-consumer
                            // order); the next run tries it again.
                            report.deferred += 1;
                            self.checkpoint_skipped(consumer, skipped_to).await?;
                            if skipped_to.is_some() {
                                slot.checkpoint_changed.notify_waiters();
                            }
                            break 'consumer;
                        }
                    }
                    skipped_to = None;
                    slot.checkpoint_changed.notify_waiters();
                }
                self.checkpoint_skipped(consumer, skipped_to).await?;
                if skipped_to.is_some() {
                    slot.checkpoint_changed.notify_waiters();
                }
            }
        }
        Ok(report)
    }

    /// Move `consumer`'s checkpoint over the events it skipped, in one
    /// write.
    async fn checkpoint_skipped(
        &self,
        consumer: &Arc<dyn AsyncEventConsumer>,
        seq: Option<i64>,
    ) -> Result<(), DomainError> {
        let Some(seq) = seq else {
            return Ok(());
        };
        let name = consumer.name();
        self.db
            .transaction(move |tx| set_checkpoint_tx(tx, name, seq))
            .await
    }

    /// One event to one async consumer: the handler outside any
    /// transaction, then the checkpoint (and, on a permanent failure, the
    /// dead letter) in one transaction after it returns.
    async fn deliver_async(
        &self,
        consumer: Arc<dyn AsyncEventConsumer>,
        event: Arc<StoredEvent>,
    ) -> Result<Delivery, DomainError> {
        let name = consumer.name();
        let seq = event.seq;
        let wanted = delivers(consumer.handles(&event.envelope.event_type), &event);
        if wanted
            && !self
                .predecessors_past(consumer.after_for(&event.envelope.event_type), seq)
                .await?
        {
            return Ok(Delivery::Deferred);
        }
        let outcome = if wanted {
            match run_async_handler(self.log.vocabulary().clone(), consumer, event).await {
                Ok(()) => Delivery::Handled,
                Err(err) if err.is_retryable() && !self.waited_too_long(name, seq) => {
                    tracing::warn!(
                        consumer = name,
                        seq,
                        error = %err,
                        "event pump: the event waits for the next run"
                    );
                    return Ok(Delivery::Deferred);
                }
                Err(err) => return self.park(name, seq, &err).await,
            }
        } else {
            Delivery::Skipped
        };
        self.db
            .transaction(move |tx| set_checkpoint_tx(tx, name, seq))
            .await?;
        Ok(outcome)
    }

    /// Whether `consumer` has waited on the event `seq` for [`MAX_WAIT`]:
    /// called each time its handler answers that storage can't take the
    /// work now. On a disk that is full the dead letter can't be written
    /// either, so there the event goes on waiting.
    fn waited_too_long(&self, consumer: &'static str, seq: i64) -> bool {
        let now = std::time::Instant::now();
        let mut waiting = self.waiting.lock();
        match waiting.get(consumer) {
            Some((on, since)) if *on == seq => now.duration_since(*since) >= self.max_wait,
            _ => {
                waiting.insert(consumer, (seq, now));
                false
            }
        }
    }

    /// Park the event `seq` for `consumer` and move past it.
    async fn park(
        &self,
        consumer: &'static str,
        seq: i64,
        error: &DomainError,
    ) -> Result<Delivery, DomainError> {
        let message = error.to_string();
        self.db
            .transaction(move |tx| {
                dead_letter_tx(tx, consumer, seq, &message)?;
                set_checkpoint_tx(tx, consumer, seq)
            })
            .await?;
        Ok(Delivery::DeadLettered)
    }

    /// Whether every consumer in `after` has checkpointed at or past `seq`.
    async fn predecessors_past(&self, after: Vec<String>, seq: i64) -> Result<bool, DomainError> {
        if after.is_empty() {
            return Ok(true);
        }
        self.db
            .read(move |c| {
                for name in &after {
                    if oxplow_db::event_log_store::checkpoint_tx(c, name)? < seq {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
            .await
    }

    /// One event to one consumer: handler (under a savepoint) and
    /// checkpoint in one transaction; a failure becomes a dead letter in
    /// that same transaction.
    async fn deliver(
        &self,
        consumer: Arc<dyn EventConsumer>,
        event: Arc<StoredEvent>,
    ) -> Result<Delivery, DomainError> {
        let vocabulary = self.log.vocabulary().clone();
        let (name, seq) = (consumer.name(), event.seq);
        let delivered = self
            .db
            .transaction(move |tx| {
                let outcome = if delivers(consumer.handles(&event.envelope.event_type), &event) {
                    match run_handler(&vocabulary.current(), consumer.as_ref(), tx, &event) {
                        Ok(()) => Delivery::Handled,
                        // A lock blip isn't a poison event: fail the whole
                        // delivery so the transaction retries it, and if it
                        // stays busy the event waits (checkpoint unmoved),
                        // up to `MAX_WAIT`.
                        Err(err) if err.is_retryable() => return Err(err),
                        Err(err) => {
                            dead_letter_tx(tx, consumer.name(), event.seq, &err.to_string())?;
                            Delivery::DeadLettered
                        }
                    }
                } else {
                    Delivery::Skipped
                };
                set_checkpoint_tx(tx, consumer.name(), event.seq)?;
                Ok(outcome)
            })
            .await;
        match delivered {
            Err(err) if err.is_retryable() && self.waited_too_long(name, seq) => {
                self.park(name, seq, &err).await
            }
            delivered => delivered,
        }
    }

    /// Run the parked event through its consumer again, now. On success
    /// the letter is `retried`; on failure it stays `pending` with the new
    /// error and one more attempt. Returns the letter's new state.
    pub async fn retry_dead_letter(&self, id: i64) -> Result<DeadLetter, DomainError> {
        let letter = self.find_letter(id).await?;
        still_pending(id, &letter.state)?;
        if let Some(slot) = self
            .async_slots()
            .into_iter()
            .find(|s| s.consumer.name() == letter.consumer)
        {
            // Under the consumer's lock: a retry never races its loop, nor
            // another retry, which may have run it while this one waited.
            let _one_run = slot.lock.lock().await;
            still_pending(id, &self.find_letter(id).await?.state)?;
            return self
                .retry_async_letter(slot.consumer.clone(), id, letter.event_seq)
                .await;
        }
        let consumer = self
            .consumers
            .iter()
            .find(|c| c.name() == letter.consumer)
            .cloned()
            .ok_or_else(|| {
                DomainError::Invalid(format!(
                    "no consumer named `{}` is registered; discard the letter instead",
                    letter.consumer
                ))
            })?;
        let seq = letter.event_seq;
        let vocabulary = self.log.vocabulary().clone();
        self.db
            .transaction(move |tx| {
                // Read in the write: a retry that ran first resolved it.
                let state: String = tx
                    .query_row(
                        "SELECT state FROM event_dead_letter WHERE id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .map_err(|e| DomainError::Storage(e.to_string()))?;
                still_pending(id, &state)?;
                let Some(event) = event_by_seq_tx(tx, seq)? else {
                    return Err(DomainError::NotFound);
                };
                retryable(&event, id)?;
                match run_handler(&vocabulary.current(), consumer.as_ref(), tx, &event) {
                    Ok(()) => set_dead_letter_state_tx(tx, id, "retried"),
                    Err(err) => dead_letter_tx(tx, consumer.name(), seq, &err.to_string()),
                }
            })
            .await?;
        self.find_letter(id).await
    }

    async fn retry_async_letter(
        &self,
        consumer: Arc<dyn AsyncEventConsumer>,
        id: i64,
        seq: i64,
    ) -> Result<DeadLetter, DomainError> {
        let event = self
            .db
            .read(move |tx| event_by_seq_tx(tx, seq))
            .await?
            .ok_or(DomainError::NotFound)?;
        retryable(&event, id)?;
        let name = consumer.name();
        let result =
            run_async_handler(self.log.vocabulary().clone(), consumer, Arc::new(event)).await;
        self.db
            .transaction(move |tx| match &result {
                Ok(()) => set_dead_letter_state_tx(tx, id, "retried"),
                Err(err) => dead_letter_tx(tx, name, seq, &err.to_string()),
            })
            .await?;
        self.find_letter(id).await
    }

    /// Give up on the parked event; it stays visible as `discarded`.
    pub async fn discard_dead_letter(&self, id: i64) -> Result<DeadLetter, DomainError> {
        self.log
            .set_dead_letter_state(id, "discarded".into())
            .await?;
        self.find_letter(id).await
    }

    pub async fn list_dead_letters(&self, all: bool) -> Result<Vec<DeadLetter>, DomainError> {
        self.log.list_dead_letters(all).await
    }

    async fn find_letter(&self, id: i64) -> Result<DeadLetter, DomainError> {
        self.list_dead_letters(true)
            .await?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or(DomainError::NotFound)
    }

    /// One async consumer's own loop: catch up, then wait for a wake or
    /// the idle interval.
    fn spawn_slot(self: &Arc<Self>, slot: Arc<AsyncSlot>) {
        let pump = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(p) = pump.upgrade() else { return };
                let ran = p.run_slot(&slot).await;
                slot.retry.store(
                    matches!(&ran, Ok(r) if r.deferred > 0),
                    std::sync::atomic::Ordering::Relaxed,
                );
                // A handler may have logged events (`thread.checkpoint`) that
                // other consumers wait on, and a consumer running `after`
                // this one waits on its checkpoint.
                if matches!(&ran, Ok(r) if r.handled + r.skipped + r.dead_lettered > 0) {
                    p.wake_others(&slot);
                }
                match ran {
                    Ok(report) if report.dead_lettered > 0 => tracing::warn!(
                        consumer = slot.consumer.name(),
                        dead_lettered = report.dead_lettered,
                        "event pump: events parked in the dead-letter queue"
                    ),
                    Ok(_) => {}
                    Err(err) => tracing::warn!(
                        consumer = slot.consumer.name(),
                        error = %err,
                        "event pump: run failed; retrying after the idle interval"
                    ),
                }
                drop(p);
                tokio::select! {
                    _ = slot.notify.notified() => {}
                    _ = tokio::time::sleep(IDLE_INTERVAL) => {}
                }
            }
        });
    }

    /// The delivery loops: one for the sync consumers and one per async
    /// consumer, each running, then waiting for a wake or the idle
    /// interval.
    pub fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let _ = self.spawned.set(Arc::downgrade(&self));
        for slot in self.async_slots() {
            self.spawn_slot(slot);
        }
        tokio::spawn(async move {
            loop {
                match self.run_sync().await {
                    Ok(report) if report.dead_lettered > 0 => {
                        tracing::warn!(
                            dead_lettered = report.dead_lettered,
                            handled = report.handled,
                            "event pump: events parked in the dead-letter queue"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "event pump: run failed; retrying after the idle interval");
                    }
                }
                if let Err(err) = self.route().await {
                    tracing::warn!(error = %err, "event pump: routing failed; every consumer wakes on the idle interval");
                }
                tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = tokio::time::sleep(IDLE_INTERVAL) => {}
                }
            }
        })
    }
}

/// Whether an event reaches a consumer: one it handles, whose payload
/// retention hasn't replaced (an expired event is checkpointed past).
fn delivers(handles: bool, event: &StoredEvent) -> bool {
    handles && !event.payload_expired()
}

/// Refuse to re-run a handler on an event whose payload has expired.
/// Only a pending letter runs again: re-running a resolved or discarded
/// one would run a possibly non-idempotent handler a second time.
fn still_pending(id: i64, state: &str) -> Result<(), DomainError> {
    if state == "pending" {
        return Ok(());
    }
    Err(DomainError::Invalid(format!(
        "dead letter {id} is `{state}`, not `pending`; only a pending letter can be retried"
    )))
}

fn retryable(event: &StoredEvent, id: i64) -> Result<(), DomainError> {
    if event.payload_expired() {
        return Err(DomainError::Invalid(format!(
            "dead letter {id}'s event payload expired under retention; discard the letter"
        )));
    }
    Ok(())
}

/// `slots` grouped so each consumer comes in a level after every consumer
/// it runs `after` (among these slots; one outside the set is the loop's
/// business). The catalog refuses an extension order that would make
/// consumers wait on each other, so a cycle here is core's own mistake:
/// logged as an error, its members put in one last level.
fn settle_levels(mut slots: Vec<Arc<AsyncSlot>>) -> Vec<Vec<Arc<AsyncSlot>>> {
    let mut levels: Vec<Vec<Arc<AsyncSlot>>> = Vec::new();
    let mut placed: Vec<&'static str> = Vec::new();
    while !slots.is_empty() {
        let names: Vec<&'static str> = slots.iter().map(|s| s.consumer.name()).collect();
        let (ready, waiting): (Vec<_>, Vec<_>) = slots.into_iter().partition(|s| {
            s.consumer
                .after()
                .iter()
                .all(|dep| placed.contains(&dep.as_str()) || !names.contains(&dep.as_str()))
        });
        if ready.is_empty() {
            tracing::error!(
                consumers = ?waiting.iter().map(|s| s.consumer.name()).collect::<Vec<_>>(),
                "event pump: these consumers wait on each other"
            );
            levels.push(waiting);
            break;
        }
        placed.extend(ready.iter().map(|s| s.consumer.name()));
        levels.push(ready);
        slots = waiting;
    }
    levels
}

enum Delivery {
    Handled,
    Skipped,
    DeadLettered,
    /// Async only: a transient failure; the checkpoint didn't move.
    Deferred,
}

/// An async handler on its own task, so a panic is a failure the pump
/// parks rather than one that takes the loop down. It gets the event
/// carried to its type's newest version ([`at_latest`]).
pub(crate) async fn run_async_handler(
    vocabulary: VocabularyHandle,
    consumer: Arc<dyn AsyncEventConsumer>,
    event: Arc<StoredEvent>,
) -> Result<(), DomainError> {
    let event = at_latest(&vocabulary.current(), &event)?;
    match tokio::spawn(async move { consumer.handle(&event).await }).await {
        Ok(result) => result,
        Err(join) => {
            let msg = match join.try_into_panic() {
                Ok(panic) => panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "handler panicked".to_string()),
                Err(join) => join.to_string(),
            };
            Err(DomainError::Invariant(format!("handler panicked: {msg}")))
        }
    }
}

/// The handler under a savepoint, so a failing handler's partial writes
/// roll back while the dead letter and checkpoint written afterwards in
/// the same transaction commit. A panicking handler is a failure too:
/// the pump must never stall on one.
fn run_handler(
    vocabulary: &Vocabulary,
    consumer: &dyn EventConsumer,
    conn: &rusqlite::Connection,
    event: &StoredEvent,
) -> Result<(), DomainError> {
    let event = &at_latest(vocabulary, event)?;
    conn.execute_batch("SAVEPOINT handler")
        .map_err(|e| DomainError::Storage(format!("savepoint: {e}")))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        consumer.handle(conn, event)
    }))
    .unwrap_or_else(|panic| {
        let msg = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "handler panicked".to_string());
        Err(DomainError::Invariant(format!("handler panicked: {msg}")))
    });
    match result {
        Ok(()) => conn
            .execute_batch("RELEASE handler")
            .map_err(|e| DomainError::Storage(format!("release savepoint: {e}"))),
        Err(err) => {
            let undone = conn.execute_batch("ROLLBACK TO handler; RELEASE handler");
            // On a full disk SQLite may have rolled the whole transaction
            // back already, the savepoint with it: the delivery fails as a
            // whole, so why it did is what to say.
            match undone {
                Err(e) if !err.is_retryable() => {
                    Err(DomainError::Storage(format!("rollback savepoint: {e}")))
                }
                _ => Err(err),
            }
        }
    }
}

fn event_by_seq_tx(
    conn: &rusqlite::Connection,
    seq: i64,
) -> Result<Option<StoredEvent>, DomainError> {
    // `read_after_tx(seq - 1, 1)` is exactly the row at `seq` when it exists.
    let mut rows = read_after_tx(conn, seq - 1, 1)?;
    Ok(rows.pop().filter(|e| e.seq == seq))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_db::event_log_store::SqliteEventLogStore;
    use oxplow_domain::events::schema::{ConfigChanged, ConfigChangedV3};
    use oxplow_domain::Envelope;
    use parking_lot::Mutex;
    use serde_json::{json, Value};

    /// Records the keys it saw into a table, and fails on a chosen key.
    struct Recorder {
        name: &'static str,
        poison: Mutex<Option<String>>,
    }

    impl Recorder {
        fn new(name: &'static str, poison: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                name,
                poison: Mutex::new(poison.map(str::to_string)),
            })
        }
    }

    impl EventConsumer for Recorder {
        fn name(&self) -> &'static str {
            self.name
        }
        fn handles(&self, event_type: &str) -> bool {
            event_type == "config.changed"
        }
        fn handle(
            &self,
            conn: &rusqlite::Connection,
            event: &StoredEvent,
        ) -> Result<(), DomainError> {
            let key = event.envelope.payload["key"]
                .as_str()
                .unwrap_or("")
                .to_string();
            conn.execute(
                "INSERT INTO seen (consumer, key) VALUES (?1, ?2)",
                rusqlite::params![self.name, key],
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
            if self.poison.lock().as_deref() == Some(key.as_str()) {
                return Err(DomainError::Invariant(format!("cannot handle `{key}`")));
            }
            Ok(())
        }
    }

    struct Panicker;
    impl EventConsumer for Panicker {
        fn name(&self) -> &'static str {
            "panicker"
        }
        fn handles(&self, _: &str) -> bool {
            true
        }
        fn handle(&self, _: &rusqlite::Connection, _: &StoredEvent) -> Result<(), DomainError> {
            panic!("boom");
        }
    }

    async fn setup() -> (Database, SqliteEventLogStore) {
        let db = Database::in_memory();
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE seen (consumer TEXT NOT NULL, key TEXT NOT NULL)")
                .map_err(|e| DomainError::Storage(e.to_string()))
        })
        .await
        .unwrap();
        let store = SqliteEventLogStore::new(db.clone(), VocabularyHandle::core());
        (db, store)
    }

    fn pump(
        db: &Database,
        store: &SqliteEventLogStore,
        consumers: Vec<Arc<dyn EventConsumer>>,
    ) -> EventPump {
        EventPump::new(db.clone(), store.clone(), consumers)
    }

    fn config_changed(key: &str) -> Envelope {
        Envelope::typed::<ConfigChanged>(
            "test",
            &ConfigChangedV3 {
                key: key.into(),
                before: Value::Null,
                after: json!(1),
                layer: oxplow_domain::settings::Level::Project,
            },
        )
    }

    async fn seen(db: &Database, consumer: &str) -> Vec<String> {
        let consumer = consumer.to_string();
        db.transaction(move |tx| {
            let mut stmt = tx
                .prepare("SELECT key FROM seen WHERE consumer = ?1 ORDER BY rowid")
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([consumer.clone()], |r| r.get::<_, String>(0))
                .map_err(|e| DomainError::Storage(e.to_string()))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| DomainError::Storage(e.to_string()))
        })
        .await
        .unwrap()
    }

    /// An async consumer (P2.6.2): work outside the pump's
    /// transaction, checkpoint after it completes. Scripted outcomes per
    /// call; `Ok` once the script runs out.
    struct AsyncRecorder {
        seen: Mutex<Vec<String>>,
        script: Mutex<std::collections::VecDeque<Result<(), DomainError>>>,
    }

    impl AsyncRecorder {
        fn new(script: Vec<Result<(), DomainError>>) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                script: Mutex::new(script.into()),
            })
        }
        fn seen(&self) -> Vec<String> {
            self.seen.lock().clone()
        }
    }

    #[async_trait::async_trait]
    impl AsyncEventConsumer for AsyncRecorder {
        fn name(&self) -> &'static str {
            "async_rec"
        }
        fn handles(&self, event_type: &str) -> bool {
            event_type == "config.changed"
        }
        async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
            let key = event.envelope.payload["key"]
                .as_str()
                .unwrap_or("")
                .to_string();
            self.seen.lock().push(key.clone());
            if key == "panic" {
                panic!("async boom");
            }
            self.script.lock().pop_front().unwrap_or(Ok(()))
        }
    }

    fn async_pump(
        db: &Database,
        store: &SqliteEventLogStore,
        consumer: Arc<AsyncRecorder>,
    ) -> EventPump {
        let pump = EventPump::new(db.clone(), store.clone(), vec![]);
        pump.register_async(consumer);
        pump
    }

    /// What the retention sweep does to an event's payload.
    async fn expire(db: &Database, seq: i64) {
        db.transaction(move |tx| {
            tx.execute(
                "UPDATE event_log SET payload = '{}', payload_expired_at = at WHERE seq = ?1",
                [seq],
            )
            .map_err(|e| DomainError::Storage(e.to_string()))
        })
        .await
        .unwrap();
    }

    /// An event appended after a slot's boot run and before the first
    /// routing read is routed by neither: every slot wakes once at the first
    /// routing, so it isn't left to the idle timer.
    #[tokio::test]
    async fn an_event_between_a_slots_boot_run_and_the_first_routing_wakes_it() {
        let (db, store) = setup().await;
        let rec = AsyncRecorder::new(vec![]);
        let pump = async_pump(&db, &store, rec.clone());
        let slot = pump.async_slots().remove(0);
        pump.run_slot(&slot).await.unwrap();
        store.append(config_changed("late")).await.unwrap();
        pump.route().await.unwrap();
        tokio::time::timeout(Duration::from_millis(200), slot.notify.notified())
            .await
            .expect("the slot was left to its idle timer");
    }

    /// An async consumer that handles none of a run of events writes its
    /// checkpoint once for the run, not once per event: every consumer
    /// reads every event, so a per-event write is a queue slot per
    /// consumer per event behind whatever else is writing.
    #[tokio::test]
    async fn events_an_async_consumer_skips_move_its_checkpoint_in_one_write() {
        struct Deaf;
        #[async_trait::async_trait]
        impl AsyncEventConsumer for Deaf {
            fn name(&self) -> &'static str {
                "deaf"
            }
            fn handles(&self, _: &str) -> bool {
                false
            }
            async fn handle(&self, _: &StoredEvent) -> Result<(), DomainError> {
                unreachable!("it handles nothing")
            }
        }
        let (db, store) = setup().await;
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE checkpoint_writes (n INTEGER);
                 CREATE TRIGGER count_checkpoint_writes AFTER UPDATE ON event_consumer_checkpoint
                 BEGIN INSERT INTO checkpoint_writes VALUES (1); END;
                 CREATE TRIGGER count_checkpoint_inserts AFTER INSERT ON event_consumer_checkpoint
                 BEGIN INSERT INTO checkpoint_writes VALUES (1); END;",
            )
            .map_err(|e| DomainError::Storage(e.to_string()))
        })
        .await
        .unwrap();
        for i in 0..10 {
            store
                .append(config_changed(&format!("k{i}")))
                .await
                .unwrap();
        }
        let pump = EventPump::new(db.clone(), store.clone(), vec![]);
        pump.register_async(Arc::new(Deaf));
        let report = pump.run_once().await.unwrap();
        assert_eq!(report.skipped, 10);
        assert_eq!(store.checkpoint("deaf".into()).await.unwrap(), 10);
        let writes = db
            .read(|c| {
                c.query_row("SELECT count(*) FROM checkpoint_writes", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(|e| DomainError::Storage(e.to_string()))
            })
            .await
            .unwrap();
        assert_eq!(writes, 1, "one checkpoint write for ten skipped events");
    }

    /// A consumer that handles nothing: most of a booted app's.
    struct Deaf(&'static str);
    #[async_trait::async_trait]
    impl AsyncEventConsumer for Deaf {
        fn name(&self) -> &'static str {
            self.0
        }
        fn handles(&self, _: &str) -> bool {
            false
        }
        async fn handle(&self, _: &StoredEvent) -> Result<(), DomainError> {
            unreachable!("it handles nothing")
        }
    }

    /// One event with a loop per consumer costs a handful of log reads, not
    /// hundreds: consumers that handle nothing are not woken by it, and the
    /// sync projections are not re-run for each of them.
    #[tokio::test]
    async fn an_event_costs_reads_in_proportion_to_who_handles_it_not_to_every_consumer() {
        let (db, store) = setup().await;
        let recorder = Recorder::new("rec", None);
        let pump = Arc::new(pump(&db, &store, vec![recorder.clone()]));
        let rec = AsyncRecorder::new(vec![]);
        pump.register_async(rec.clone());
        for i in 0..40 {
            let name: &'static str = Box::leak(format!("deaf{i}").into_boxed_str());
            pump.register_async(Arc::new(Deaf(name)));
        }
        let _loops = pump.clone().spawn();
        // Let the boot run settle.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = pump.log_reads();
        store.append(config_changed("one")).await.unwrap();
        pump.wake();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while rec.seen().is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The cascade of wakes after it, if any.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let reads = pump.log_reads() - before;
        println!("MEASURE reads for one event: {reads}");
        assert_eq!(rec.seen(), vec!["one"]);
        assert!(reads <= 30, "{reads} log reads for one event");
    }

    #[tokio::test]
    async fn an_expired_event_is_skipped_by_every_consumer() {
        let (db, store) = setup().await;
        for key in ["a", "b"] {
            store.append(config_changed(key)).await.unwrap();
        }
        expire(&db, 1).await;
        let recorder = Recorder::new("rec", None);
        let rec = AsyncRecorder::new(vec![]);
        let pump = pump(&db, &store, vec![recorder.clone()]);
        pump.register_async(rec.clone());
        let report = pump.run_once().await.unwrap();
        assert_eq!((report.handled, report.skipped), (2, 2));
        assert_eq!(seen(&db, "rec").await, vec!["b"]);
        assert_eq!(rec.seen(), vec!["b"]);
        assert_eq!(store.checkpoint("rec".into()).await.unwrap(), 2);
        assert_eq!(store.checkpoint("async_rec".into()).await.unwrap(), 2);
        assert!(pump.list_dead_letters(false).await.unwrap().is_empty());
    }

    /// Two retries of one letter at once (a double click, Retry with Retry
    /// all) run its handler once: the second finds it no longer pending.
    #[tokio::test]
    async fn two_retries_of_one_letter_run_it_once() {
        let (db, store) = setup().await;
        store.append(config_changed("bad")).await.unwrap();
        let rec = AsyncRecorder::new(vec![Err(DomainError::Invariant("no".into()))]);
        let first = async_pump(&db, &store, rec.clone());
        first.run_once().await.unwrap();
        let id = first.list_dead_letters(false).await.unwrap()[0].id;
        let (a, b) = tokio::join!(first.retry_dead_letter(id), first.retry_dead_letter(id));
        assert_eq!(rec.seen().len(), 2, "the first run and one retry");
        assert!(
            a.is_ok() != b.is_ok(),
            "one retry runs, the other is refused"
        );

        let (db, store) = setup().await;
        store.append(config_changed("bad")).await.unwrap();
        let recorder = Recorder::new("rec", Some("bad"));
        let sync = pump(&db, &store, vec![recorder.clone()]);
        sync.run_once().await.unwrap();
        let id = sync.list_dead_letters(false).await.unwrap()[0].id;
        *recorder.poison.lock() = None;
        let (a, b) = tokio::join!(sync.retry_dead_letter(id), sync.retry_dead_letter(id));
        assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
        assert_eq!(seen(&db, "rec").await, vec!["bad"]);
    }

    #[tokio::test]
    async fn a_dead_letter_whose_event_expired_cannot_be_retried() {
        let (db, store) = setup().await;
        store.append(config_changed("bad")).await.unwrap();
        let recorder = Recorder::new("rec", Some("bad"));
        let pump = pump(&db, &store, vec![recorder.clone()]);
        pump.run_once().await.unwrap();
        let letter = pump.list_dead_letters(false).await.unwrap()[0].clone();
        expire(&db, 1).await;
        *recorder.poison.lock() = None;
        let err = pump.retry_dead_letter(letter.id).await.unwrap_err();
        assert!(err.to_string().contains("expired"), "{err}");
        assert_eq!(seen(&db, "rec").await, Vec::<String>::new());
    }

    /// Records the order consumers handled events in, shared across them.
    struct Ordered {
        name: &'static str,
        after: &'static [&'static str],
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl AsyncEventConsumer for Ordered {
        fn name(&self) -> &'static str {
            self.name
        }
        fn after(&self) -> Vec<String> {
            self.after.iter().map(|s| s.to_string()).collect()
        }
        fn handles(&self, event_type: &str) -> bool {
            event_type == "config.changed"
        }
        async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
            let key = event.envelope.payload["key"].as_str().unwrap_or("");
            self.log.lock().push(format!("{}:{key}", self.name));
            Ok(())
        }
    }

    /// A consumer that runs after one that doesn't handle the event's type
    /// runs at once: the predecessor is woken to step past it, not left to
    /// its idle timer.
    #[tokio::test]
    async fn a_consumer_after_one_that_ignores_the_type_runs_at_once() {
        let (db, store) = setup().await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let pump = Arc::new(EventPump::new(db.clone(), store.clone(), vec![]));
        pump.register_async(Arc::new(Deaf("first")));
        pump.register_async(Arc::new(Ordered {
            name: "second",
            after: &["first"],
            log: log.clone(),
        }));
        let _loops = pump.clone().spawn();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = std::time::Instant::now();
        store.append(config_changed("e1")).await.unwrap();
        pump.wake();
        while !log.lock().iter().any(|l| l == "second:e1") {
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "second waited {:?}",
                started.elapsed()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn a_consumer_that_runs_after_another_waits_for_its_checkpoint() {
        let (db, store) = setup().await;
        store.append(config_changed("e1")).await.unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let pump = Arc::new(EventPump::new(db.clone(), store.clone(), vec![]));
        // Registered first, so a plain run reaches it first.
        pump.register_async(Arc::new(Ordered {
            name: "second",
            after: &["first"],
            log: log.clone(),
        }));
        pump.register_async(Arc::new(Ordered {
            name: "first",
            after: &[],
            log: log.clone(),
        }));
        let report = pump.run_once().await.unwrap();
        assert_eq!((report.handled, report.deferred), (1, 1));
        assert_eq!(store.checkpoint("second".into()).await.unwrap(), 0);
        pump.run_once().await.unwrap();
        assert_eq!(*log.lock(), vec!["first:e1", "second:e1"]);

        // A settle of both runs them in order and completes.
        store.append(config_changed("e2")).await.unwrap();
        assert!(
            pump.settle(&["second", "first"], Duration::from_secs(5))
                .await
        );
        assert_eq!(
            *log.lock(),
            vec!["first:e1", "second:e1", "first:e2", "second:e2"]
        );
    }

    /// Reads, when it handles an event, what the sync consumer `rec` wrote
    /// for it.
    struct ReadsProjection {
        db: Database,
        found: Arc<Mutex<Vec<Vec<String>>>>,
    }

    #[async_trait::async_trait]
    impl AsyncEventConsumer for ReadsProjection {
        fn name(&self) -> &'static str {
            "reads_projection"
        }
        fn handles(&self, event_type: &str) -> bool {
            event_type == "config.changed"
        }
        async fn handle(&self, _: &StoredEvent) -> Result<(), DomainError> {
            let rows = seen(&self.db, "rec").await;
            self.found.lock().push(rows);
            Ok(())
        }
    }

    /// An async consumer (a collector) sees every sync projection of its
    /// event, whichever loop got there first.
    #[tokio::test]
    async fn an_async_consumer_sees_the_sync_projections_of_its_event() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        let found = Arc::new(Mutex::new(Vec::new()));
        let pump = Arc::new(pump(&db, &store, vec![Recorder::new("rec", None)]));
        pump.register_async(Arc::new(ReadsProjection {
            db: db.clone(),
            found: found.clone(),
        }));
        // Only the async consumer is run: the sync loop has not been.
        assert!(
            pump.settle(&["reads_projection"], Duration::from_secs(5))
                .await
        );
        assert_eq!(*found.lock(), vec![vec!["a".to_string()]]);
    }

    #[tokio::test]
    async fn an_async_consumer_checkpoints_after_its_work() {
        let (db, store) = setup().await;
        for key in ["a", "b"] {
            store.append(config_changed(key)).await.unwrap();
        }
        let rec = AsyncRecorder::new(vec![]);
        let pump = async_pump(&db, &store, rec.clone());
        let report = pump.run_once().await.unwrap();
        assert_eq!(report.handled, 2);
        assert_eq!(rec.seen(), vec!["a", "b"]);
        assert_eq!(store.checkpoint("async_rec".into()).await.unwrap(), 2);
        // A fresh pump over the same log (a restart) has nothing to redo.
        let again = AsyncRecorder::new(vec![]);
        let restarted = async_pump(&db, &store, again.clone());
        restarted.run_once().await.unwrap();
        assert!(again.seen().is_empty());
    }

    #[tokio::test]
    async fn an_async_transient_failure_waits_and_retries_instead_of_parking() {
        let (db, store) = setup().await;
        for key in ["a", "b"] {
            store.append(config_changed(key)).await.unwrap();
        }
        let rec = AsyncRecorder::new(vec![Err(DomainError::Busy("locked".into()))]);
        let pump = async_pump(&db, &store, rec.clone());
        let first = pump.run_once().await.unwrap();
        assert_eq!(
            (first.handled, first.deferred, first.dead_lettered),
            (0, 1, 0)
        );
        assert_eq!(store.checkpoint("async_rec".into()).await.unwrap(), 0);
        assert!(pump.list_dead_letters(false).await.unwrap().is_empty());
        // The next run delivers it again, then moves on.
        let second = pump.run_once().await.unwrap();
        assert_eq!(second.handled, 2);
        assert_eq!(rec.seen(), vec!["a", "a", "b"]);
        assert_eq!(store.checkpoint("async_rec".into()).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn an_async_permanent_failure_or_panic_is_parked_and_retryable() {
        let (db, store) = setup().await;
        for key in ["bad", "panic", "c"] {
            store.append(config_changed(key)).await.unwrap();
        }
        let rec = AsyncRecorder::new(vec![Err(DomainError::Invariant("nope".into()))]);
        let pump = async_pump(&db, &store, rec.clone());
        let report = pump.run_once().await.unwrap();
        assert_eq!((report.handled, report.dead_lettered), (1, 2));
        assert_eq!(store.checkpoint("async_rec".into()).await.unwrap(), 3);
        let letters = pump.list_dead_letters(false).await.unwrap();
        assert_eq!(letters.len(), 2);
        assert!(letters[0].error.contains("nope"), "{}", letters[0].error);
        assert!(
            letters[1].error.contains("async boom"),
            "{}",
            letters[1].error
        );
        // Retrying the first runs the async handler again; it succeeds now.
        let retried = pump.retry_dead_letter(letters[0].id).await.unwrap();
        assert_eq!(retried.state, "retried");
        assert_eq!(rec.seen(), vec!["bad", "panic", "c", "bad"]);
    }

    #[tokio::test]
    async fn settle_delivers_what_is_outstanding_before_returning() {
        let (db, store) = setup().await;
        let rec = AsyncRecorder::new(vec![]);
        let pump = Arc::new(async_pump(&db, &store, rec.clone()));
        store.append(config_changed("a")).await.unwrap();
        assert!(
            pump.settle(&["async_rec"], std::time::Duration::from_secs(5))
                .await
        );
        assert_eq!(rec.seen(), vec!["a"]);
    }

    /// A consumer that takes a while over each event.
    struct Slow(&'static str);
    #[async_trait::async_trait]
    impl AsyncEventConsumer for Slow {
        fn name(&self) -> &'static str {
            self.0
        }
        fn handles(&self, _: &str) -> bool {
            true
        }
        async fn handle(&self, _: &StoredEvent) -> Result<(), DomainError> {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            Ok(())
        }
    }

    /// P3.6: the consumers a settle names catch up side by side —
    /// the hook's wait is the slowest one's, not their sum.
    #[tokio::test]
    async fn settle_runs_the_named_consumers_concurrently() {
        let (db, store) = setup().await;
        let pump = Arc::new(EventPump::new(db.clone(), store.clone(), Vec::new()));
        pump.register_async(Arc::new(Slow("slow_a")));
        pump.register_async(Arc::new(Slow("slow_b")));
        store.append(config_changed("a")).await.unwrap();
        assert!(
            pump.settle(&["slow_a", "slow_b"], std::time::Duration::from_millis(700))
                .await,
            "400 ms each, side by side, fits in 700 ms"
        );
    }

    #[tokio::test]
    async fn a_hook_waits_for_its_checkpoint_without_waiting_for_a_later_event() {
        struct PauseLater(Notify);
        #[async_trait::async_trait]
        impl AsyncEventConsumer for PauseLater {
            fn name(&self) -> &'static str {
                "pause_later"
            }
            fn handles(&self, _: &str) -> bool {
                true
            }
            async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
                if event.envelope.payload["key"] == "later" {
                    self.0.notified().await;
                }
                Ok(())
            }
        }
        let (db, store) = setup().await;
        let pump = Arc::new(EventPump::new(db, store.clone(), Vec::new()));
        let consumer = Arc::new(PauseLater(Notify::new()));
        pump.register_async(consumer.clone());
        let seq = store.append(config_changed("target")).await.unwrap();
        let later = store.append(config_changed("later")).await.unwrap();
        let task = pump.clone().spawn();
        assert!(
            pump.wait_for_hook_event("pause_later", seq, Duration::from_secs(3))
                .await
        );
        assert_eq!(store.checkpoint("pause_later".into()).await.unwrap(), seq);
        consumer.0.notify_one();
        assert!(
            pump.wait_for_hook_event("pause_later", later, Duration::from_secs(3))
                .await
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_poison_event_is_dead_lettered_and_the_pump_moves_on() {
        let (db, store) = setup().await;
        for key in ["a", "bad", "c"] {
            store.append(config_changed(key)).await.unwrap();
        }
        let recorder = Recorder::new("rec", Some("bad"));
        let pump = pump(&db, &store, vec![recorder.clone()]);
        let report = pump.run_once().await.unwrap();
        assert_eq!(
            report,
            PumpReport {
                handled: 2,
                skipped: 0,
                dead_lettered: 1,
                deferred: 0,
            }
        );
        // The failing handler's own write rolled back; the others stuck.
        assert_eq!(seen(&db, "rec").await, vec!["a", "c"]);
        let letters = pump.list_dead_letters(false).await.unwrap();
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].consumer, "rec");
        assert_eq!(letters[0].event_seq, 2);
        assert!(letters[0].error.contains("cannot handle `bad`"));
        // The checkpoint is past the poison event.
        assert_eq!(store.checkpoint("rec".into()).await.unwrap(), 3);
        // Nothing left to do.
        assert_eq!(pump.run_once().await.unwrap(), PumpReport::default());
    }

    /// Records the schema version each event was delivered at.
    struct VersionRecorder;
    impl EventConsumer for VersionRecorder {
        fn name(&self) -> &'static str {
            "versions"
        }
        fn handles(&self, event_type: &str) -> bool {
            event_type == "acme.thing"
        }
        fn handle(
            &self,
            conn: &rusqlite::Connection,
            event: &StoredEvent,
        ) -> Result<(), DomainError> {
            conn.execute(
                "INSERT INTO seen (consumer, key) VALUES ('versions', ?1)",
                [format!("v{} {}", event.envelope.v, event.envelope.payload)],
            )
            .map_err(|e| DomainError::Storage(e.to_string()))?;
            Ok(())
        }
    }

    /// A consumer reads only the newest shape of a type: a row an
    /// extension's type logged at v1 is delivered upcast to its v2.
    #[tokio::test]
    async fn consumers_receive_the_newest_version_of_a_type() {
        use oxplow_domain::events::schema::{DeclaredEventType, EventSchemaRegistry};
        use oxplow_domain::vocabulary::Vocabulary;
        let (db, _) = setup().await;
        let object = |field: &str| {
            json!({ "type": "object", "properties": { field: { "type": "integer" } },
                    "required": [field], "additionalProperties": false })
        };
        let mut registry = EventSchemaRegistry::core();
        for (v, schema) in [(1, object("count")), (2, object("n"))] {
            registry
                .register_declared(
                    "acme",
                    "acme",
                    DeclaredEventType {
                        event_type: "acme.thing".into(),
                        v,
                        schema,
                        summary: "A thing, for the test.".into(),
                        upcast: (v == 2).then(|| {
                            Arc::new(|_: u32, payload: serde_json::Value| {
                                Ok(json!({ "n": payload["count"] }))
                            }) as _
                        }),
                    },
                )
                .unwrap();
        }
        let vocabulary = VocabularyHandle::core();
        vocabulary.swap(Vocabulary::new(
            registry,
            oxplow_domain::uri::resources::foundation().clone(),
        ));
        let store = SqliteEventLogStore::new(db.clone(), vocabulary);
        let v1 = Envelope::new("acme.thing", 1, "test", json!({ "count": 3 })).unwrap();
        store.append(v1).await.unwrap();
        pump(&db, &store, vec![Arc::new(VersionRecorder)])
            .run_once()
            .await
            .unwrap();
        assert_eq!(seen(&db, "versions").await, vec![r#"v2 {"n":3}"#]);
    }

    /// A row whose type the running vocabulary no longer knows (its
    /// extension was removed) is delivered as logged, not dead-lettered.
    #[tokio::test]
    async fn an_unregistered_type_is_delivered_at_its_logged_version() {
        use oxplow_domain::events::schema::EventSchemaRegistry;
        use oxplow_domain::uri::resources::foundation;
        use oxplow_domain::vocabulary::Vocabulary;
        let (db, _) = setup().await;
        let vocabulary = VocabularyHandle::core();
        let store = SqliteEventLogStore::new(db.clone(), vocabulary.clone());
        store.append(config_changed("a")).await.unwrap();
        vocabulary.swap(Vocabulary::new(
            EventSchemaRegistry::new(),
            foundation().clone(),
        ));
        let report = pump(&db, &store, vec![Recorder::new("rec", None)])
            .run_once()
            .await
            .unwrap();
        assert_eq!((report.handled, report.dead_lettered), (1, 0));
        assert_eq!(seen(&db, "rec").await, vec!["a"]);
    }

    #[tokio::test]
    async fn a_new_pump_over_the_same_db_resumes_from_the_checkpoint() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        pump(&db, &store, vec![Recorder::new("rec", None)])
            .run_once()
            .await
            .unwrap();
        store.append(config_changed("b")).await.unwrap();
        // A restart: a fresh pump, same consumer name, same database.
        let report = pump(&db, &store, vec![Recorder::new("rec", None)])
            .run_once()
            .await
            .unwrap();
        assert_eq!(report.handled, 1);
        assert_eq!(seen(&db, "rec").await, vec!["a", "b"]);
        // A consumer under a new name starts from the beginning.
        pump(&db, &store, vec![Recorder::new("other", None)])
            .run_once()
            .await
            .unwrap();
        assert_eq!(seen(&db, "other").await, vec!["a", "b"]);
    }

    #[tokio::test]
    async fn events_a_consumer_does_not_handle_are_skipped_but_checkpointed() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        let mut other = config_changed("x");
        other.event_type = "effect.result".into();
        other.v = 5;
        other.payload = json!({"effect": "effect:notify/desktop", "outcome": "ok",
                               "detail": null, "attempt": 1, "origin": "live"});
        store.append(other).await.unwrap();
        let pump = pump(&db, &store, vec![Recorder::new("rec", None)]);
        let report = pump.run_once().await.unwrap();
        assert_eq!((report.handled, report.skipped), (1, 1));
        assert_eq!(store.checkpoint("rec".into()).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_panicking_handler_is_a_dead_letter_not_a_stall() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        let pump = pump(&db, &store, vec![Arc::new(Panicker)]);
        let report = pump.run_once().await.unwrap();
        assert_eq!(report.dead_lettered, 1);
        let letters = pump.list_dead_letters(false).await.unwrap();
        assert!(letters[0].error.contains("boom"), "{}", letters[0].error);
        assert_eq!(store.checkpoint("panicker".into()).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn retry_reruns_the_consumer_and_discard_parks_for_good() {
        let (db, store) = setup().await;
        store.append(config_changed("bad")).await.unwrap();
        store.append(config_changed("worse")).await.unwrap();
        let recorder = Recorder::new("rec", Some("bad"));
        let pump = pump(&db, &store, vec![recorder.clone()]);
        pump.run_once().await.unwrap();
        let letters = pump.list_dead_letters(false).await.unwrap();
        assert_eq!(letters.len(), 1);
        let id = letters[0].id;
        // Still broken: the retry fails, attempts climb, still pending.
        let again = pump.retry_dead_letter(id).await.unwrap();
        assert_eq!((again.state.as_str(), again.attempts), ("pending", 2));
        assert!(seen(&db, "rec").await.iter().all(|k| k != "bad"));
        // Fixed (the consumer no longer chokes): the retry lands the
        // handler's write and resolves the letter.
        *recorder.poison.lock() = None;
        let fixed = pump.retry_dead_letter(id).await.unwrap();
        assert_eq!(fixed.state, "retried");
        // `worse` landed in the first run; `bad` only on the retry.
        assert_eq!(seen(&db, "rec").await, vec!["worse", "bad"]);
        assert!(pump.list_dead_letters(false).await.unwrap().is_empty());
        // Discard is explicit and visible.
        *recorder.poison.lock() = Some("bad".into());
        store.append(config_changed("bad")).await.unwrap();
        pump.run_once().await.unwrap();
        let id2 = pump.list_dead_letters(false).await.unwrap()[0].id;
        assert_eq!(
            pump.discard_dead_letter(id2).await.unwrap().state,
            "discarded"
        );
        assert!(pump.list_dead_letters(false).await.unwrap().is_empty());
        assert_eq!(pump.list_dead_letters(true).await.unwrap().len(), 2);
        assert!(matches!(
            pump.retry_dead_letter(9999).await.unwrap_err(),
            DomainError::NotFound
        ));
        // Only a pending letter can be retried: re-running a resolved or
        // discarded one would run a possibly non-idempotent handler again.
        *recorder.poison.lock() = None;
        let err = pump.retry_dead_letter(id).await.unwrap_err();
        assert!(err.to_string().contains("retried"), "{err}");
        let err = pump.retry_dead_letter(id2).await.unwrap_err();
        assert!(err.to_string().contains("discarded"), "{err}");
    }

    /// Writes more than its database may hold until `room` says there is some.
    struct Filling {
        room: std::sync::atomic::AtomicBool,
    }
    impl EventConsumer for Filling {
        fn name(&self) -> &'static str {
            "filling"
        }
        fn handles(&self, _event_type: &str) -> bool {
            true
        }
        fn handle(
            &self,
            conn: &rusqlite::Connection,
            _event: &StoredEvent,
        ) -> Result<(), DomainError> {
            // One page is below what the file has: no page can be added.
            let room = self.room.load(std::sync::atomic::Ordering::SeqCst);
            let pages = if room { 1_000_000 } else { 1 };
            conn.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))
                .map_err(oxplow_db::map_sql_err)?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS filling (b BLOB);
                 INSERT INTO filling VALUES (zeroblob(20000000));",
            )
            .map_err(oxplow_db::map_sql_err)
        }
    }

    /// What never passes holds up the consumer's later events only so long:
    /// then the event is parked, where a person sees it and can retry it.
    #[tokio::test]
    async fn an_event_that_waited_too_long_is_parked() {
        let (db, store) = setup().await;
        for key in ["a", "b"] {
            store.append(config_changed(key)).await.unwrap();
        }
        let busy = || Err(DomainError::Busy("unable to open database file".into()));
        let rec = AsyncRecorder::new(vec![busy(), busy()]);
        let mut pump = EventPump::new(db.clone(), store.clone(), vec![]);
        pump.max_wait = Duration::ZERO;
        pump.register_async(rec.clone());
        assert_eq!(pump.run_once().await.unwrap().deferred, 1);
        let second = pump.run_once().await.unwrap();
        assert_eq!((second.dead_lettered, second.handled), (1, 1));
        assert_eq!(rec.seen(), vec!["a", "a", "b"]);

        // A projection's too: every other consumer waits behind it.
        let filling = Arc::new(Filling { room: false.into() });
        let mut pump = EventPump::new(db.clone(), store.clone(), vec![filling]);
        pump.max_wait = Duration::ZERO;
        pump.run_once().await.unwrap_err();
        let letters = || pump.list_dead_letters(false);
        assert_eq!(letters().await.unwrap().len(), 1);
        pump.run_once().await.unwrap_err();
        let letters = letters().await.unwrap();
        let parked = letters.iter().find(|l| l.consumer == "filling").unwrap();
        assert!(parked.error.contains("disk is full"), "{}", parked.error);
        assert_eq!(store.checkpoint("filling".into()).await.unwrap(), 1);
    }

    /// A full disk says nothing about the event: it waits, and is handled
    /// once there is room. It was parked, and its work lost.
    #[tokio::test]
    async fn an_event_waits_while_the_disk_is_full() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        let filling = Arc::new(Filling { room: false.into() });
        let pump = pump(&db, &store, vec![filling.clone()]);
        let err = pump.run_once().await.unwrap_err().to_string();
        assert!(err.contains("database or disk is full"), "{err}");
        assert!(pump.list_dead_letters(true).await.unwrap().is_empty());
        assert_eq!(store.checkpoint("filling".into()).await.unwrap(), 0);
        filling
            .room
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(pump.run_once().await.unwrap().handled, 1);
        assert_eq!(store.checkpoint("filling".into()).await.unwrap(), 1);
    }

    /// Fails with a retryable `Busy` a set number of times, then handles.
    struct Flaky {
        busy_left: parking_lot::Mutex<u32>,
    }
    impl EventConsumer for Flaky {
        fn name(&self) -> &'static str {
            "flaky"
        }
        fn handles(&self, _event_type: &str) -> bool {
            true
        }
        fn handle(
            &self,
            _conn: &rusqlite::Connection,
            _event: &StoredEvent,
        ) -> Result<(), DomainError> {
            let mut left = self.busy_left.lock();
            if *left > 0 {
                *left -= 1;
                return Err(DomainError::Busy("database is locked".into()));
            }
            Ok(())
        }
    }

    /// A lock blip inside a handler is not a poison event: the delivery
    /// is retried, and if the database stays busy the event stays
    /// undelivered (checkpoint unmoved) for the next run — never parked.
    #[tokio::test]
    async fn a_transient_busy_error_is_retried_not_dead_lettered() {
        let (db, store) = setup().await;
        store.append(config_changed("a")).await.unwrap();
        let flaky = Arc::new(Flaky {
            busy_left: parking_lot::Mutex::new(1),
        });
        let pump = pump(&db, &store, vec![flaky.clone()]);
        let report = pump.run_once().await.unwrap();
        assert_eq!(report.handled, 1);
        assert!(pump.list_dead_letters(true).await.unwrap().is_empty());
        // Busy for longer than the transaction's own retries: the run
        // errors, nothing is parked, and the checkpoint stays put.
        store.append(config_changed("b")).await.unwrap();
        *flaky.busy_left.lock() = 10;
        assert!(pump.run_once().await.is_err());
        assert!(pump.list_dead_letters(true).await.unwrap().is_empty());
        assert_eq!(store.checkpoint("flaky".into()).await.unwrap(), 1);
        *flaky.busy_left.lock() = 0;
        assert_eq!(pump.run_once().await.unwrap().handled, 1);
        assert_eq!(store.checkpoint("flaky".into()).await.unwrap(), 2);
    }
}

#[cfg(test)]
mod core_consumer_list {
    /// Every consumer a booted app registers is in
    /// [`super::CORE_CONSUMERS`] or is one of the two that run extensions'
    /// contributions: the list `after:` targets resolve against.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_core_consumer_list_is_what_a_booted_app_registers() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_fixtures::init_git_repo(dir.path());
        let svc = crate::Services::in_memory(dir.path()).await.unwrap();
        crate::boot::run_boot_orchestration(&svc).await.unwrap();
        let mut registered: Vec<&str> = svc
            .event_pump
            .consumer_names()
            .into_iter()
            .filter(|n| {
                ![
                    crate::effect_triggers::NAME,
                    crate::collector_triggers::NAME,
                ]
                .contains(n)
            })
            .collect();
        registered.sort();
        let mut listed = super::CORE_CONSUMERS.to_vec();
        listed.sort();
        assert_eq!(registered, listed);
    }
}
