//! The `effect.triggers` pump consumer (P8.D10, `.context/extensions-events.md` →
//! "Effects"): runs each extension effect whose `on:` names a logged event.
//!
//! One async consumer for every effect, like `collector.triggers`. For
//! each event, each effect of an enabled extension in the primary worktree
//! whose `on` names the event's type and whose `where` matches its payload
//! **reacts** at most once:
//!
//! 1. Already reacted (`effect_run`): nothing — a redelivery writes
//!    nothing. A `started` row is a run interrupted after it claimed a
//!    step outside the transaction: recorded `interrupted` ([`cut_off`]) and,
//!    when its claim kept what it composed, sent again by itself like a
//!    failure that may pass; otherwise a person's.
//! 2. Not started yet, or the event is from before it started
//!    (`effects::gate`): nothing — it never reacts to the past.
//! 3. The loop guard: an event its own run caused is never its trigger,
//!    and a chain of more than [`MAX_CHAIN`] effect runs stops (`skipped`).
//! 4. Its script composes, over the event and its `input` rows:
//!    `{ skip: "why" }` is `skipped`; `{ commands, events? }` runs as
//!    `oxplow.command.sequence` by `Actor::Effect` (`CommandBus::run_effect`),
//!    whose `effect_run` row and `effect.result@5` land with the run, its
//!    proposal, or — when it failed before anything ran — here.
//!
//! An effect that fails is recorded, never dead-letters the event: one
//! broken effect doesn't hold up the others. It holds `Services` weakly:
//! the pump that runs it is part of it.
//!
//! [`run_reaction`] is that reaction, and it is also what a person's
//! `oxplow.effect.retry` of a failed one runs (P9.D4): the next **attempt**, the
//! same steps from 3 on, with what started it (`ReactionOrigin`) recorded.
//!
//! **Sent again by itself** (P10, [`auto_retry_due`]): an attempt that
//! failed while every step it composed was a write to a provider keeping
//! `idempotent_writes` ([`safe_to_resend`]) — each step's key is the same
//! on every attempt, so a write that landed lands once — is retried at
//! most twice, 10 s then 60 s after the failure before. While waiting, it doesn't count against the effect's
//! health, and the attempt that exhausts the retries counts once.
//! The retry sends exactly what the failed attempt composed, kept with it
//! while the retry is scheduled ([`Resend`]); a `oxtask.task.create` in it
//! files on the tracker active when it's sent, as every create does.
//! An
//! attempt cut off by oxplow stopping is retried the same way, timed from
//! when it started — found at start by [`recover_interrupted`] when no
//! pump delivery will find it. Anything else — a step inside oxplow,
//! another provider — waits for a person's retry, asked first
//! (`.context/providers.md` "Idempotency"). An attempt oxplow itself
//! couldn't run (its script worker didn't start) composed and sent nothing,
//! so it is retried the same way but composed afresh ([`oxplows_retry`]).

use oxplow_domain::events::EventView;
use oxplow_domain::run::{Mode, RunContext};
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use oxplow_db::effect_run_store::{AutomaticRetry, EffectRunKey, Finished, ReactionOrigin};
use oxplow_domain::run::Outcome;
use oxplow_domain::{CommandCall, CommandError, DomainError, StoredEvent};
use serde_json::json;
use std::time::Duration;

use crate::effects::{self, EffectDecl, Gate, Reaction};
use crate::event_pump::AsyncEventConsumer;
use crate::extension::extension_commands::own_events;
use crate::extension::extensions::descriptors::{gates, placement};
use crate::extension::extensions::Extension;
use crate::Services;
use oxplow_domain::contribution::ContributionKind;

/// The consumer's name: its checkpoint and dead letters.
pub const NAME: &str = "effect.triggers";

pub use crate::event_lineage::MAX_CHAIN;

pub struct EffectTriggers {
    services: Weak<Services>,
}

impl EffectTriggers {
    pub fn new(services: Weak<Services>) -> Self {
        Self { services }
    }
}

/// Register the consumer on `svc`'s pump (boot, before it spawns), and
/// start the operations a person runs effects with (`oxplow.effect.retry`,
/// `oxplow.effect.backfill` and its plan): they hold `Services` as the
/// consumer does.
pub fn register(svc: &Arc<Services>) {
    svc.event_pump
        .register_async(Arc::new(EffectTriggers::new(Arc::downgrade(svc))));
    svc.services_slot.fill(svc);
}

/// The enabled extensions' effects, in the primary worktree (where, like
/// providers and commands, they run from).
pub(crate) fn effects(svc: &Services) -> Vec<(Extension, EffectDecl)> {
    effects_of(&svc.extension_catalog.unpinned(
        &svc.layout.project_dir,
        "an effect is matched on its declaration; its run pins through the bus",
    ))
}

/// The enabled extensions' effects in the order one event runs them: by
/// their compiled level (each after the effects its `after:` names), then
/// by ref.
fn effects_of(load: &[Extension]) -> Vec<(Extension, EffectDecl)> {
    let mut out: Vec<(u32, String, Extension, EffectDecl)> = load
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|e| {
            e.effects.iter().map(move |d| {
                let (level, _) = placement(e, ContributionKind::Effect, &d.id);
                (level, d.name(), e.clone(), d.clone())
            })
        })
        .collect();
    out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    out.into_iter().map(|(_, _, e, d)| (e, d)).collect()
}

fn reacts_to(decl: &EffectDecl, event: &StoredEvent) -> bool {
    effects::reacts_to(decl, &event.envelope.event_type, &event.envelope.payload)
}

impl EffectTriggers {
    /// The consumers the effects `event_type` triggers wait on (all of
    /// them for `None`): the core consumers their `after:` names, and
    /// `collector.triggers` when one runs after a collector.
    fn predecessors(&self, event_type: Option<&str>) -> Vec<String> {
        let Some(svc) = self.services.upgrade() else {
            return Vec::new();
        };
        // Load checked every name against core's consumers; one this pump
        // doesn't run (a test's partial pump) has nothing to wait for.
        let running = svc.event_pump.consumer_names();
        let mut out: Vec<String> = Vec::new();
        for (ext, decl) in effects(&svc) {
            if event_type.is_some_and(|t| !decl.on.iter().any(|o| o == t)) {
                continue;
            }
            let (_, after) = placement(&ext, ContributionKind::Effect, &decl.id);
            for gate in gates(ContributionKind::Effect, &after) {
                if running.contains(&gate.as_str()) && !out.contains(&gate) {
                    out.push(gate);
                }
            }
        }
        out
    }
}

#[async_trait]
impl AsyncEventConsumer for EffectTriggers {
    fn name(&self) -> &'static str {
        NAME
    }

    fn after(&self) -> Vec<String> {
        self.predecessors(None)
    }

    fn after_for(&self, event_type: &str) -> Vec<String> {
        self.predecessors(Some(event_type))
    }

    fn handles(&self, event_type: &str) -> bool {
        let Some(svc) = self.services.upgrade() else {
            return false;
        };
        effects(&svc)
            .iter()
            .any(|(_, d)| d.on.iter().any(|t| t == event_type))
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        // Shutting down: the checkpoint stays, a restart delivers it.
        let Some(svc) = self.services.upgrade() else {
            return Err(DomainError::Busy("services are shutting down".into()));
        };
        self.react(&svc, event).await
    }
}

impl EffectTriggers {
    /// Every effect that reacts to `event`. The generation isn't held: a
    /// script can run for minutes, so each step pins for itself.
    async fn react(&self, svc: &Arc<Services>, event: &StoredEvent) -> Result<(), DomainError> {
        let health = crate::contribution_health::ContributionHealth::new(
            svc.db.clone(),
            svc.vocabulary.clone(),
        );
        let load = svc.extension_catalog.unpinned(
            &svc.layout.project_dir,
            "an effect is matched on its declaration; its run pins through the bus",
        );
        for (ext, decl) in effects_of(&load) {
            if !reacts_to(&decl, event) {
                continue;
            }
            // Off after three failures in a row, until a person enables it.
            let key = contribution_key(&decl);
            if !matches!(health.disabled_reason(&key).await, Ok(None)) {
                continue;
            }
            let reacted = run_reaction(svc, &ext, &decl, event, ReactionOrigin::Live, None).await;
            match reacted {
                Ok(_) => {}
                Err(error) if matches!(error, DomainError::Busy(_)) => return Err(error),
                Err(error) => {
                    tracing::warn!(effect = %decl.name(), %error, "effect failed");
                }
            }
        }
        Ok(())
    }
}

/// Its health's key: its namespace, `effect`, its id.
pub fn contribution_key(decl: &EffectDecl) -> oxplow_db::ContributionKey {
    oxplow_db::ContributionKey {
        namespace: decl.namespace.clone(),
        contribution: decl.id.clone(),
        kind: "effect",
    }
}

/// How an attempt at a reaction went, as health counts it: only `Failed`
/// is a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reacted {
    /// Its commands ran.
    Ran,
    Failed(String),
    /// Its script decided there was nothing to do, or the loop guard
    /// stopped it: recorded `skipped`, with why.
    Skipped(String),
    /// A command it composed asks a person: recorded with its proposal.
    Proposed,
    /// It was stopped (cancelled, or revoked mid-run): the attempt is
    /// recorded, and it says nothing of the effect's health.
    Stopped(String),
    /// It failed, and will be sent again by itself: not counted yet.
    Retrying(String),
    /// A scheduled automatic retry that wasn't sent: the failed
    /// attempt's failure stands, a person's to retry, and counts now.
    NotResent(String),
    /// Nothing was attempted: not its to run (not started, from before it
    /// started, its own event) or already recorded by another delivery.
    Nothing,
}

/// Record how `key`'s reaction ended outside a run (skipped, failed
/// before any command ran, interrupted); whether this recorded it. A
/// reaction already recorded — by its run, its proposal or a concurrent
/// delivery — stays as it is.
async fn finish(
    svc: &Services,
    key: &EffectRunKey,
    run: Option<&RunContext>,
    done: Finished,
) -> Result<bool, DomainError> {
    let account_health = run.is_some() || find_effect(svc, &key.effect).is_some();
    let (key, run, vocabulary) = (key.clone(), run.cloned(), svc.vocabulary.clone());
    let recorded = svc
        .db
        .transaction(move |tx| {
            effects::finished_tx(
                tx,
                &vocabulary.current(),
                &key,
                &done,
                run.as_ref(),
                None,
                account_health,
            )
        })
        .await;
    svc.event_pump.wake();
    match recorded {
        Ok(()) => Ok(true),
        Err(DomainError::Invalid(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

fn ended(outcome: Outcome, reason: impl Into<String>) -> Finished {
    Finished {
        outcome,
        reason: Some(reason.into()),
        command_run_id: None,
        proposal_id: None,
    }
}

/// Why an unfinished claimed attempt now has outcome `interrupted`.
pub(crate) const INTERRUPTED: &str =
    "interrupted: a step outside oxplow may have run, so it isn't sent again";

/// Why a cut-off attempt could be sent again from its saved composition.
pub(crate) const INTERRUPTED_RESENDABLE: &str =
    "interrupted: a step outside oxplow may have run; every step is safe to send again";

/// An attempt found still `started` — cut off between its claim and its
/// record (oxplow stopped) — recorded `interrupted`. When its claim kept what
/// it composed (every step a write to a provider keeping
/// `idempotent_writes`), it is sent again by itself as a failure that may
/// pass is, timed from when it started — so one found long after is a
/// person's (`MAX_RETRY_LATENESS`); otherwise it is a person's now.
/// Serves the pump's redelivery and the start's recovery alike.
async fn cut_off(svc: &Services, key: &EffectRunKey) -> Result<Reacted, DomainError> {
    let claimed = {
        let key = key.clone();
        svc.db
            .read(move |tx| oxplow_db::effect_run_store::claimed_tx(tx, &key))
            .await?
    };
    // Recorded meanwhile, by its run or a concurrent delivery.
    let Some(claimed) = claimed else {
        return Ok(Reacted::Nothing);
    };
    let Some(resend) = claimed.resend else {
        return Ok(
            if finish(svc, key, None, ended(Outcome::Interrupted, INTERRUPTED)).await? {
                Reacted::Failed(INTERRUPTED.into())
            } else {
                Reacted::Nothing
            },
        );
    };
    // A start that can't be read can't be timed against the lateness
    // bound: not sent again, a person's.
    let retry = oxplow_domain::Timestamp::parse(&claimed.started_at)
        .ok()
        .map(|from| AutomaticRetry {
            resend,
            asked: None,
            from,
        });
    Ok(
        match fail(
            svc,
            key,
            None,
            ended(Outcome::Interrupted, INTERRUPTED_RESENDABLE),
            retry,
        )
        .await?
        {
            (false, _) => Reacted::Nothing,
            (true, true) => Reacted::Retrying(INTERRUPTED_RESENDABLE.into()),
            (true, false) => Reacted::Failed(INTERRUPTED_RESENDABLE.into()),
        },
    )
}

/// Record `key`'s attempt failed for `reason` and, with `retry`, schedule
/// it to be sent again — in one transaction, so a failure meant
/// to be sent again is never left recorded without its retry. Whether this
/// recorded it, and whether its retry was scheduled.
async fn fail(
    svc: &Services,
    key: &EffectRunKey,
    run: Option<&RunContext>,
    done: Finished,
    retry: Option<AutomaticRetry>,
) -> Result<(bool, bool), DomainError> {
    let active = run.is_some() || find_effect(svc, &key.effect).is_some();
    let (key, run, vocabulary) = (key.clone(), run.cloned(), svc.vocabulary.clone());
    let outcome = svc
        .db
        .transaction(move |tx| {
            match effects::finish_attempt_tx(
                tx,
                &vocabulary.current(),
                &key,
                &done,
                run.as_ref(),
                effects::Completion {
                    cause: None,
                    account_health: active,
                    retry: retry.as_ref(),
                },
            ) {
                Ok(scheduled) => Ok((true, scheduled)),
                Err(DomainError::Invalid(message))
                    if message.contains(effects::ALREADY_REACTED) =>
                {
                    let scheduled = run.is_some()
                        && oxplow_db::effect_run_store::latest_tx(tx, &key.effect, &key.event_id)?
                            .is_some_and(|latest| {
                                latest.attempt == key.attempt && latest.retry_at.is_some()
                            });
                    Ok((false, scheduled))
                }
                Err(error) => Err(error),
            }
        })
        .await;
    svc.event_pump.wake();
    outcome
}

/// At boot, finish cut-off attempts that redelivery cannot recover.
pub(crate) async fn recover_interrupted(svc: &Arc<Services>) -> Result<usize, DomainError> {
    let started = svc
        .db
        .read(|tx| oxplow_db::effect_run_store::unfinished_tx(tx))
        .await?;
    let declared: BTreeMap<_, _> = effects(svc)
        .into_iter()
        .map(|(_, decl)| (decl.name(), contribution_key(&decl)))
        .collect();
    let health =
        crate::contribution_health::ContributionHealth::new(svc.db.clone(), svc.vocabulary.clone());
    // A live claim past the consumer's checkpoint is redelivered; one at or
    // below it never will be (the consumer moved on: `on:`/`where:` changed
    // after the crash, or `react` swallowed an error and the checkpoint
    // went past), so it would stay open forever.
    let checkpoint = svc.event_log_store.checkpoint(NAME.to_string()).await?;
    let mut recovered = 0;
    for key in started {
        if key.origin == ReactionOrigin::Live {
            if let Some(contribution) = declared.get(&key.effect) {
                if key.event_seq > checkpoint
                    && health.disabled_reason(contribution).await?.is_none()
                {
                    continue;
                }
            }
            let vocabulary = svc.vocabulary.clone();
            svc.db
                .transaction(move |tx| {
                    effects::finished_tx(
                        tx,
                        &vocabulary.current(),
                        &key,
                        &ended(Outcome::Interrupted, INTERRUPTED),
                        None,
                        None,
                        false,
                    )
                })
                .await?;
            recovered += 1;
            continue;
        }
        let reacted = cut_off(svc, &key).await?;
        if matches!(reacted, Reacted::Nothing) {
            continue;
        }
        recovered += 1;
    }
    Ok(recovered)
}

/// Why [`run_reaction`] made no attempt for a person's `origin` (a
/// retry, a backfill): what they asked for isn't there to do.
pub(crate) const NOT_FAILED: &str = "didn't fail";
pub(crate) const NOT_REACTED: &str = "hasn't reacted";

/// An attempt at `decl`'s reaction to `event`, started by `origin`:
///
/// - `Live` (the pump): the first attempt, made only if there was none —
///   a redelivery finds the reaction and runs nothing (an attempt left
///   `started` is recorded `failed`: interrupted) — and only for an event
///   logged after the effect started;
/// - `Retry` (a person's `oxplow.effect.retry`): the next attempt at a reaction
///   whose latest can be retried (`v_effect_run.retryable`, the one rule);
///   `Invalid` otherwise. The person named the
///   event, so when it was logged doesn't matter;
/// - `Backfill`: the first attempt at an event the effect never reacted
///   to, whenever it was logged;
/// - `Auto`: the next attempt at a failed one scheduled to be sent again,
///   sending exactly what that one composed — a person's retry
///   composes afresh, from what the effect reads now.
///
/// Every origin passes the loop guard, and runs within its extension's
/// permissions.
pub(crate) async fn run_reaction(
    svc: &Arc<Services>,
    ext: &Extension,
    decl: &EffectDecl,
    event: &StoredEvent,
    origin: ReactionOrigin,
    under: Option<&RunContext>,
) -> Result<Reacted, DomainError> {
    let (effect, event_id) = (decl.name(), event.envelope.id.to_string());
    let latest = {
        let (effect, event_id) = (effect.clone(), event_id.clone());
        svc.db
            .read(move |tx| oxplow_db::effect_run_store::latest_tx(tx, &effect, &event_id))
            .await?
    };
    let scheduled = latest.as_ref().is_some_and(|l| l.retry_at.is_some());
    let resend = latest.as_ref().and_then(|l| l.resend.clone());
    let attempt = match (
        origin,
        latest.map(|l| (l.attempt, l.state, l.origin, l.retryable)),
    ) {
        (ReactionOrigin::Live | ReactionOrigin::Backfill, None) => 1,
        // A live attempt left `started`: the run that claimed it was cut
        // off. A person's (a retry, a backfill) under way is theirs to
        // record — or the next start's, when it was cut off.
        (ReactionOrigin::Live, Some((attempt, state, ReactionOrigin::Live, _)))
            if state.outcome.is_none() =>
        {
            let key = EffectRunKey {
                effect,
                event_id,
                event_seq: event.seq,
                attempt,
                origin,
            };
            return cut_off(svc, &key).await;
        }
        (ReactionOrigin::Live | ReactionOrigin::Backfill, Some(_)) => return Ok(Reacted::Nothing),
        (ReactionOrigin::Retry, Some((attempt, _, _, true))) => attempt + 1,
        // Sent again by itself: only the failed attempt it was scheduled
        // for (a person's retry since is the latest, and isn't).
        (ReactionOrigin::Auto, Some((attempt, _, _, true))) if scheduled => attempt + 1,
        (ReactionOrigin::Auto, _) => return Ok(Reacted::Nothing),
        (ReactionOrigin::Retry, Some((_, state, _, false))) => {
            return Err(DomainError::Invalid(format!(
                "effect `{effect}`'s reaction to event {event_id} {NOT_FAILED} (it is `{}`): \
                 only a failed reaction is retried",
                state.display()
            )))
        }
        (ReactionOrigin::Retry, None) => {
            return Err(DomainError::Invalid(format!(
                "effect `{effect}` {NOT_REACTED} to event {event_id}: there is nothing to retry"
            )))
        }
    };
    // The reaction's run: the effect, caused by the event, where it
    // happened. Its attempt's row names it.
    let run = crate::run_context::for_effect(
        &svc.extension_catalog,
        &svc.layout.project_dir,
        ext,
        decl,
        event,
    );
    // A person's retry or backfill started it: linked to their run.
    let run = match under {
        Some(parent) => run.under(parent),
        None => run,
    };
    // What it may do: the scopes it declares, within its extension's
    // permissions.
    let run = run.authorized(crate::grants::authority(
        ext,
        crate::grants::script_request(&decl.needs),
    ));
    let key = EffectRunKey {
        effect,
        event_id,
        event_seq: event.seq,
        attempt,
        origin,
    };
    // The live consumer never reacts to the past; a person's retry or
    // backfill names what to react to.
    let runs = match origin {
        ReactionOrigin::Live => {
            let start = effects::start_after(&svc.db, &key.effect).await?;
            effects::gate(start, event.seq) == Gate::Runs
        }
        ReactionOrigin::Retry | ReactionOrigin::Backfill | ReactionOrigin::Auto => true,
    };
    if !runs {
        return Ok(Reacted::Nothing);
    }
    let lineage = crate::event_lineage::lineage(
        &svc.db,
        event,
        &oxplow_domain::uri::build::effect_source(&key.effect),
    )
    .await?;
    // Its own run's events never trigger it, and aren't worth a record.
    if lineage.own {
        return Ok(Reacted::Nothing);
    }
    if let Some(parent) = under {
        parent.track_child(&run);
    }
    let skipped = |why: String| async {
        if finish(svc, &key, Some(&run), ended(Outcome::Skipped, why.clone())).await? {
            Ok(Reacted::Skipped(why))
        } else {
            Ok(Reacted::Nothing)
        }
    };
    if let Some(why) = lineage.refusal() {
        return skipped(why).await;
    }
    // A failure counts once: not when the attempt was already recorded
    // (its run lost a race to another delivery, or finished it failed).
    let failed = |reason: String| async {
        // Stopped (a person's cancel, or its approval or extension revoked):
        // recorded `cancelled`, and no failure of the effect's own.
        let stopped = run.cancel().is_cancelled();
        // oxplow itself couldn't run the script: composed again later.
        if let Some(retry) = oxplows_retry(&run).filter(|_| !stopped) {
            let done = ended(Outcome::Failed, reason.clone());
            return Ok(
                match fail(svc, &key, Some(&run), done, Some(retry)).await? {
                    (false, _) => Reacted::Nothing,
                    (true, true) => Reacted::Retrying(reason),
                    (true, false) => Reacted::Failed(reason),
                },
            );
        }
        let outcome = if stopped {
            Outcome::Cancelled
        } else {
            Outcome::Failed
        };
        Ok(
            if finish(svc, &key, Some(&run), ended(outcome, reason.clone())).await? {
                if stopped {
                    Reacted::Stopped(reason)
                } else {
                    Reacted::Failed(reason)
                }
            } else {
                Reacted::Nothing
            },
        )
    };
    // An automatic attempt sends exactly what the failed one composed:
    // composing afresh could change a step's input — so its
    // key — and make a write that landed again. Unless every step still
    // goes to a provider that keeps `idempotent_writes`, it isn't sent:
    // the failure is a person's.
    // What the script called: a resend composes nothing, so calls nothing.
    let mut scopes = BTreeMap::new();
    let sent = match origin {
        ReactionOrigin::Auto => {
            match resend.and_then(|json| serde_json::from_str::<Resend>(&json).ok()) {
                Some(Resend::Sent { calls, events }) if safe_to_resend(svc, &calls) => {
                    Some((calls, events))
                }
                // The failed attempt composed nothing: compose afresh.
                Some(Resend::Compose) => None,
                _ => {
                    let failed_attempt = EffectRunKey {
                        attempt: key.attempt - 1,
                        ..key.clone()
                    };
                    drop_retry(svc, &failed_attempt, Some(NO_LONGER_RESENT)).await?;
                    return Ok(Reacted::NotResent(NO_LONGER_RESENT.into()));
                }
            }
        }
        _ => None,
    };
    let (calls, events) = if let Some(sent) = sent {
        sent
    } else {
        let (composed, used) = match run_script(svc, &run, decl, event).await {
            Ok(c) => c,
            Err(reason) => return failed(reason).await,
        };
        scopes = used;
        match composed {
            Reaction::Skip(why) => return skipped(why).await,
            Reaction::Run { calls, events } => (calls, events),
        }
    };
    let resend = serde_json::to_string(&Resend::Sent {
        calls: calls.clone(),
        events: events.clone(),
    })
    .map_err(|e| DomainError::Invariant(e.to_string()))?;
    let events = match own_events(
        &svc.vocabulary.current(),
        &ext.name,
        &oxplow_domain::uri::build::effect_source(&key.effect),
        events,
    ) {
        Ok(events) => events,
        Err(e) => return failed(e.to_string()).await,
    };
    let input = json!({ "calls": calls });
    let safe = safe_to_resend(svc, &calls);
    let kept_events = events.clone();
    let command = effect_command(&svc.commands, calls, events, scopes)
        .map_err(|e| DomainError::Invariant(e.to_string()))?;
    // Kept with its claim when it may be sent again by itself: what an
    // attempt cut off before its record sends.
    let kept = safe.then(|| resend.clone());
    match svc
        .commands
        .run_effect(&run, key.clone(), kept, command, input, kept_events)
        .await
    {
        Ok(done) => {
            if done.command_run_id.is_none() {
                finish(
                    svc,
                    &key,
                    Some(&run),
                    Finished {
                        outcome: Outcome::Ok,
                        reason: None,
                        command_run_id: None,
                        proposal_id: None,
                    },
                )
                .await?;
            }
            Ok(Reacted::Ran)
        }
        // Recorded with its proposal: a person decides.
        Err(CommandError::Proposed { .. }) => Ok(Reacted::Proposed),
        Err(CommandError::Busy { message }) => Err(DomainError::Busy(message)),
        // Another delivery recorded it: not this effect's failure.
        Err(CommandError::Invalid { message, .. })
            if message.contains(effects::ALREADY_REACTED) =>
        {
            Ok(Reacted::Nothing)
        }
        // Recorded here, or already by the bus (a step failed partway):
        // a failure either way — sent again by itself when it may have
        // been passing (`Unavailable`), that is safe, and it has
        // retries left.
        Err(e) => {
            let reason = if run.used_private_config() {
                "command using private configuration failed".to_string()
            } else {
                e.to_string()
            };
            let outcome = match &e {
                _ if run.cancel().is_cancelled() => Outcome::Cancelled,
                CommandError::Denied { .. } => Outcome::Denied,
                _ => Outcome::Failed,
            };
            let retry = match e {
                CommandError::Unavailable { retry_after_ms, .. } if safe => Some(AutomaticRetry {
                    resend,
                    asked: retry_after_ms.map(Duration::from_millis),
                    from: oxplow_domain::Timestamp::now(),
                }),
                _ => None,
            };
            Ok(
                match fail(svc, &key, Some(&run), ended(outcome, reason.clone()), retry).await? {
                    (_, true) => Reacted::Retrying(reason),
                    (_, false) => Reacted::Failed(reason),
                },
            )
        }
    }
}

/// What an automatic retry does, kept with the failed attempt while the
/// retry is scheduled: send exactly what the failed attempt composed, or,
/// when it composed nothing because oxplow itself couldn't run its script,
/// compose afresh.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Resend {
    Sent {
        calls: Vec<CommandCall>,
        events: Vec<crate::extension::extension_commands::ComposedEvent>,
    },
    Compose,
}

/// How long a reaction oxplow itself couldn't run waits before it is
/// composed again: its script worker is a sidecar that a rebuild puts back
/// within minutes.
const NO_WORKER_WAIT: Duration = Duration::from_secs(5 * 60);

/// The automatic retry of a reaction oxplow itself couldn't run on `run`
/// (its script worker didn't start): nothing was composed or sent, so
/// composing it again is safe.
fn oxplows_retry(run: &RunContext) -> Option<AutomaticRetry> {
    run.oxplows_failure()?;
    Some(AutomaticRetry {
        resend: serde_json::to_string(&Resend::Compose).expect("a resend serializes"),
        asked: Some(NO_WORKER_WAIT),
        from: oxplow_domain::Timestamp::now(),
    })
}

/// Why a scheduled automatic retry wasn't sent: what it would send no
/// longer goes only to providers that keep `idempotent_writes`.
pub(crate) const NO_LONGER_RESENT: &str =
    "not sent again by itself: a step's provider no longer keeps idempotent writes";

/// Whether sending a reaction's `calls` again by itself is safe (P10):
/// every one is a write to a provider outside oxplow that keeps
/// `idempotent_writes`, so — its key the same on every attempt — a write
/// that landed lands once. A step inside oxplow, or toward any other
/// provider, waits for a person.
fn safe_to_resend(_svc: &Services, _calls: &[CommandCall]) -> bool {
    // Core calls no provider's write any more (a task tracker provider only
    // fills the model), so no step of a reaction is one that keeps
    // `idempotent_writes`: a failed attempt waits for a person.
    false
}

/// How late a retry may be sent by itself: one due longer ago (oxplow was
/// closed meanwhile) is a person's — the write it would send is from
/// another time.
pub(crate) const MAX_RETRY_LATENESS: Duration = Duration::from_secs(60 * 60);

/// Send again every failed attempt whose automatic retry is due by `now`
/// (P10): the next attempt, `auto`, made when the effect is still there
/// and enabled, and the retry not more than
/// [`MAX_RETRY_LATENESS`] overdue — otherwise the retry is dropped and the
/// failure counted, a person's to retry. Its health is counted as a live
/// attempt's. How many were sent.
pub async fn auto_retry_due(
    svc: &Arc<Services>,
    now: oxplow_domain::Timestamp,
) -> Result<usize, DomainError> {
    let now_ms = now.unix_ms();
    let now = now.to_string();
    let due = svc
        .db
        .read(move |tx| oxplow_db::effect_run_store::due_retries_tx(tx, &now))
        .await?;
    let health =
        crate::contribution_health::ContributionHealth::new(svc.db.clone(), svc.vocabulary.clone());
    let mut sent = 0;
    // One row's error is that row's: logged, and the rest go on —
    // it is tried again on the next tick.
    for (key, due_at) in due {
        match Box::pin(retry_one(svc, &health, &key, &due_at, now_ms)).await {
            Ok(true) => sent += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                effect = %key.effect,
                event = %key.event_id,
                %error,
                "sending an effect attempt again failed; tried again next time"
            ),
        }
    }
    Ok(sent)
}

/// One due retry (`key`, due at `due_at`): whether it was sent.
async fn retry_one(
    svc: &Arc<Services>,
    health: &crate::contribution_health::ContributionHealth,
    key: &EffectRunKey,
    due_at: &str,
    now_ms: i64,
) -> Result<bool, DomainError> {
    // A due time that can't be read is as late as can be.
    let late = oxplow_domain::Timestamp::parse(due_at).map_or(true, |at| {
        now_ms - at.unix_ms() > MAX_RETRY_LATENESS.as_millis() as i64
    });
    // At its newest version, as the pump, `oxplow.effect.retry` and backfill
    // hand it over. The attempt sends what the failed one
    // composed, so an expired payload doesn't stop it.
    let event = match svc
        .event_log_store
        .get(oxplow_domain::EventId(key.event_id.clone()))
        .await?
    {
        // One that no longer upcasts can't be reacted to: its retry is
        // dropped below, a person's.
        Some(stored) => oxplow_domain::events::at_latest(&svc.vocabulary.current(), &stored).ok(),
        None => None,
    };
    let effect = find_effect(svc, &key.effect);
    let runnable = match (&effect, &event) {
        // Dropped only when it is disabled; one whose health can't be
        // read is tried again next time.
        (Some((_, decl)), Some(_)) => health
            .disabled_reason(&contribution_key(decl))
            .await?
            .is_none(),
        _ => false,
    };
    let (Some((ext, decl)), Some(event), true, false) = (effect.clone(), event, runnable, late)
    else {
        let why = if late {
            "not sent again by itself: its retry was due more than an hour ago"
        } else {
            "not sent again by itself: the effect can't run as it is"
        };
        drop_retry(svc, key, effect.as_ref().map(|_| why)).await?;
        return Ok(false);
    };
    // Boxed: a reaction is a large future, which a retry loop would otherwise
    // nest in its own frame.
    let reacted = Box::pin(run_reaction(
        svc,
        &ext,
        &decl,
        &event,
        ReactionOrigin::Auto,
        None,
    ))
    .await?;
    Ok(!matches!(reacted, Reacted::Nothing | Reacted::NotResent(_)))
}

/// A scheduled retry that can't run (the effect gone or disabled):
/// dropped, so the failure is a person's.
async fn drop_retry(
    svc: &Services,
    key: &EffectRunKey,
    reason: Option<&str>,
) -> Result<(), DomainError> {
    let health = reason.map(|reason| (svc.vocabulary.current(), reason.to_owned()));
    oxplow_db::effect_run_store::abandon_retry(&svc.db, key.clone(), health).await
}

/// Check for due automatic retries every few seconds, for as long as the
/// services live.
pub fn spawn_auto_retry(state: &Arc<Services>) {
    state.spawn_every(
        Duration::from_secs(5),
        Duration::from_secs(5),
        |svc| async move {
            // Not before the providers the config names are up: a write
            // sent to one not yet registered fails for nothing.
            svc.providers.first_reconciled().await;
            if let Err(error) = auto_retry_due(&svc, oxplow_domain::Timestamp::now()).await {
                tracing::warn!(%error, "sending effect attempts again failed");
            }
        },
    );
}

/// The enabled effect `<extension>/<id>` in the primary worktree, with
/// its extension.
pub(crate) fn find_effect(svc: &Services, name: &str) -> Option<(Extension, EffectDecl)> {
    effects(svc).into_iter().find(|(_, d)| d.name() == name)
}

/// The run of an effect's reaction: the registered `oxplow.command.sequence` —
/// its spec and compiled schema — over what its script composed: `calls`,
/// and its own `events` beside them, with the scopes composing them
/// called (recorded with the run).
fn effect_command(
    bus: &Arc<crate::commands::CommandBus>,
    calls: Vec<CommandCall>,
    events: Vec<oxplow_domain::Envelope>,
    scopes: BTreeMap<String, u32>,
) -> Result<crate::commands::Command, CommandError> {
    use crate::commands::compose::{Compose, Composer, Composition, SEQUENCE};
    let sequence = bus.command(SEQUENCE).ok_or_else(|| CommandError::Failed {
        message: format!("`{SEQUENCE}` isn't registered"),
    })?;
    let composer: Arc<Composer> = Arc::new(move |_composing, run, _input| {
        run.trace().add(&scopes);
        Ok(Composition {
            calls: calls.clone(),
            result: None,
            // Fresh ids for this run's events.
            events: events
                .iter()
                .map(|e| oxplow_domain::Envelope {
                    id: oxplow_domain::EventId::generate(),
                    ..e.clone()
                })
                .collect(),
            inverse: None,
        })
    });
    sequence.with_handler(Compose::handler(composer))
}

/// Run the effect's script over `{ event }`, sandboxed, its `sql.read`
/// calls answered through the SQL gateway (each its own read, so the
/// script never holds a connection). The reaction, and the scopes
/// it called; `Err` is why it failed.
pub(crate) async fn run_script(
    svc: &Services,
    run: &RunContext,
    decl: &EffectDecl,
    event: &StoredEvent,
) -> Result<(Reaction, BTreeMap<String, u32>), String> {
    let event = EventView::of(event, &svc.vocabulary.current())
        .map_err(|e| format!("its event: {e}"))?
        .to_json();
    let (script, needs, layer) = (decl.script.clone(), decl.needs.clone(), svc.sql.clone());
    // The script is the run's pure part: what it calls is counted apart,
    // then added to the run it composes.
    let composing = run.child(None, Mode::Pure);
    let sources = crate::services::Sources::new(svc.languages.current())
        .with_tree(crate::services::Trees::From(Arc::new(svc.metrics.clone())));
    let given = crate::services::prepare(&composing, &script, &needs, &sources).await?;
    let runtime = tokio::runtime::Handle::current();
    // A revocation reaches a script that is computing (no host call to notice by).
    let _watch = crate::run_context::watch_authority(&composing);
    tokio::task::spawn_blocking(move || {
        let read = Box::new(|q: oxplow_db::SqlQuery| runtime.block_on(layer.run_in(&composing, q)));
        let mut calls = crate::scope_calls::Calls::new(&composing, &needs, read)
            .with_host(Some(&layer), &runtime);
        let reaction = effects::run_script(&script, event, given, &mut calls)?;
        // Publication: a revocation during the script is a stopped run, not a reaction.
        composing.check_authority()?;
        Ok((reaction, composing.trace().summary()))
    })
    .await
    .map_err(|e| format!("the script panicked: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_domain::events::schema::{
        ActorKind, CommandExecuted, CommandExecutedV6, CommandOutcome, UiOpFailed, UiOpFailedV3,
    };
    use oxplow_domain::stores::ThreadStore as _;
    use oxplow_domain::Envelope;
    use serde_json::Value;
    use std::path::Path;

    const HEAD: &str = "manifest: 2\nname: acme\nintent: { purpose: Effects., origin: null, examples: [] }\npermissions: [sql.read, commands:oxplow.thread.*, commands:oxplow.effect.retry_all, commands:oxplow.probe.*]\neffects:\n";

    /// Marks the thread's title once an operation labelled `taken` fails on it.
    const MARK_DONE: &str = "  - id: mark-done\n    summary: Mark the thread.\n    on: [ui.op_failed]\n    where: { label: taken }\n    needs: [sql.read]\n    entry: mark.star\n";
    const MARK: &str = "def transform(x):\n    rows = scope(\"sql.read\", {\"sql\": \"SELECT title FROM v_thread WHERE uri = uri('oxplow/thread', 'id', :thread)\", \"params\": {\"thread\": x[\"event\"][\"payload\"][\"thread\"]}})\n    uri = x[\"event\"][\"payload\"][\"thread\"]\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": uri, \"title\": rows[0][\"title\"] + \" (done)\"}}]}\n";

    /// Write extension `acme` into the project and activate the generation
    /// that carries it.
    async fn extension(svc: &std::sync::Arc<Services>, effects: &str, files: &[(&str, &str)]) {
        let dir = svc.layout.project_dir.join(".oxplow/extensions/acme");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.yaml"), format!("{HEAD}{effects}")).unwrap();
        for (name, body) in files {
            std::fs::write(dir.join(name), body).unwrap();
        }
        crate::test_fixtures::activate(svc).await;
    }

    /// Starts every effect of every enabled extension (`acme`'s, and what
    /// ships with oxplow) at the log's head.
    async fn start(svc: &Services) {
        for (_, decl) in effects(svc) {
            effects::start_at_head(&svc.db, &decl.name()).await.unwrap();
        }
    }

    async fn log(svc: &Services, env: Envelope) -> StoredEvent {
        let id = env.id.clone();
        svc.event_log_store.append(env).await.unwrap();
        svc.event_log_store.get(id).await.unwrap().unwrap()
    }

    /// An operation failing on the fixture's thread, labelled `state` (what
    /// the effects filter on), anchored to that thread: an effect reacting
    /// runs for that thread.
    fn settled(fx: &crate::test_fixtures::ThreadFixture, state: &str) -> Envelope {
        settled_by(fx, state, "human")
    }

    fn settled_by(fx: &crate::test_fixtures::ThreadFixture, state: &str, source: &str) -> Envelope {
        let mut env = Envelope::typed::<UiOpFailed>(
            source,
            &UiOpFailedV3 {
                label: state.into(),
                command: None,
                message: None,
                exit_code: None,
                thread: Some(fx.thread.to_string()),
                signal: None,
                duration_ms: None,
                output: None,
                command_run_id: None,
                proposal: None,
            },
        );
        env.anchors.thread_id = Some(fx.thread);
        env
    }

    async fn title(fx: &crate::test_fixtures::ThreadFixture) -> String {
        fx.svc
            .thread_store
            .get(&fx.thread)
            .await
            .unwrap()
            .unwrap()
            .title
    }

    async fn rows(svc: &Services, sql: &str) -> Value {
        serde_json::to_value(svc.sql.query_sql(sql, vec![], None).await.unwrap().rows).unwrap()
    }

    /// On one event, effects run in their compiled order, not their
    /// manifest's: each after the effects its `after:` names.
    #[tokio::test(flavor = "multi_thread")]
    async fn effects_run_after_the_effects_they_name() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let skip = "def transform(x):\n    return {\"skip\": \"noted\"}\n";
        let effect = |id: &str, after: &str| {
            format!(
                "  - id: {id}\n    summary: s\n    on: [ui.op_failed]\n    entry: skip.star\n    after: [{after}]\n"
            )
        };
        extension(
            svc,
            &format!(
                "{}{}{}",
                effect("last", "middle"),
                effect("middle", "first"),
                effect("first", "")
            ),
            &[("skip.star", skip)],
        )
        .await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        let ev = log(svc, settled(&fx, "taken")).await;
        consumer.handle(&ev).await.unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT effect FROM v_effect_run WHERE effect LIKE 'acme/%' ORDER BY id"
            )
            .await,
            json!([["acme/first"], ["acme/middle"], ["acme/last"]])
        );
        assert!(
            consumer.after().is_empty(),
            "effects naming effects gate nothing"
        );
    }

    /// An effect that runs after a collector or a core consumer makes the
    /// consumer wait on that consumer's checkpoint for the events it handles.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_after_a_collector_or_core_consumer_gates_its_events() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(
            svc,
            "  - id: react\n    summary: s\n    on: [ui.op_failed]\n    entry: skip.star\n    after: [refs.drift]\n",
            &[("skip.star", "def transform(x):\n    return {\"skip\": \"x\"}\n")],
        )
        .await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        assert_eq!(
            consumer.after_for("ui.op_failed"),
            vec!["refs.drift".to_string()]
        );
        assert!(consumer.after_for("snapshot.taken").is_empty());
    }

    /// An approved effect reacts once per matching event: its command runs
    /// as the effect, caused by the event; its `effect.result` is caused by
    /// that run; a redelivery writes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_approved_effect_reacts_once_with_its_run_caused_by_the_event() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        let before = title(&fx).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        let ev = log(svc, settled(&fx, "taken")).await;
        assert!(consumer.handles("ui.op_failed"));
        consumer.handle(&ev).await.unwrap();
        consumer.handle(&ev).await.unwrap();
        assert_eq!(title(&fx).await, format!("{before} (done)"));
        assert_eq!(
            rows(
                svc,
                "SELECT effect, outcome FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([["acme/mark-done", "ok"]])
        );
        let executed = rows(
            svc,
            "SELECT id, cause, source FROM v_event WHERE type = 'command.executed' AND source LIKE 'effect:%'",
        )
        .await;
        assert_eq!(executed[0][1], json!(ev.envelope.id.to_string()));
        assert_eq!(executed[0][2], json!("effect:acme/mark-done"));
        assert_eq!(
            rows(
                svc,
                "SELECT json_extract(payload, '$.outcome'), json_extract(payload, '$.event'), cause FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%'",
            )
            .await,
            json!([["ok", ev.envelope.id.to_string(), executed[0][0]]])
        );
    }

    /// An effect's script gets the event's id and seq, so its `sql.read`
    /// can read the event's own row (its subject, its cause) from
    /// `v_event`; the run records the read.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_reads_the_events_own_row() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let stamp = "  - id: stamp\n    summary: Stamp the event's seq.\n    on: [ui.op_failed]\n    where: { label: taken }\n    needs: [sql.read]\n    entry: stamp.star\n";
        let script = "def transform(x):\n    rows = scope(\"sql.read\", {\"sql\": \"SELECT seq, type FROM v_event WHERE id = :event_id AND seq = :event_seq\", \"params\": {\"event_id\": x[\"event\"][\"id\"], \"event_seq\": x[\"event\"][\"seq\"]}})\n    uri = x[\"event\"][\"payload\"][\"thread\"]\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": uri, \"title\": rows[0][\"type\"] + \" #\" + str(rows[0][\"seq\"])}}]}\n";
        extension(svc, stamp, &[("stamp.star", script)]).await;
        start(svc).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        assert_eq!(title(&fx).await, format!("ui.op_failed #{}", ev.seq));
        // The script ran before its reaction; the reaction's run records
        // what the script called.
        let audit = svc
            .commands
            .command_run_store()
            .list_recent(1)
            .await
            .unwrap();
        assert_eq!(audit[0].command, crate::commands::compose::SEQUENCE);
        assert_eq!(audit[0].scopes, [("sql.read".to_string(), 1)].into());
        // The dry run (`extension test`, a change's review) reads alike.
        let (_, decl) = effects(svc).into_iter().next().unwrap();
        let reaction = effects::dry_run(
            &svc.sql,
            &decl,
            &decl.script,
            EventView::of(&ev, &svc.vocabulary.current())
                .unwrap()
                .to_json(),
            &BTreeMap::new(),
            None,
            svc.languages.current(),
        )
        .await
        .unwrap();
        assert!(
            format!("{reaction:?}").contains(&format!("ui.op_failed #{}", ev.seq)),
            "{reaction:?}"
        );
    }

    /// a reaction's command shares `oxplow.command.sequence`'s compiled
    /// input schema rather than compiling its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reactions_command_shares_the_sequences_validator() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let bus = &fx.svc.commands;
        let (a, b) = (
            effect_command(bus, Vec::new(), Vec::new(), BTreeMap::new()).unwrap(),
            effect_command(bus, Vec::new(), Vec::new(), BTreeMap::new()).unwrap(),
        );
        assert!(a.shares_validator(&b));
    }

    /// Nothing before it started, and a `where` that doesn't match skips.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_never_reacts_to_the_past_or_to_what_where_excludes() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let early = log(svc, settled(&fx, "taken")).await;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        consumer.handle(&early).await.unwrap();
        let blocked = log(svc, settled(&fx, "declined")).await;
        consumer.handle(&blocked).await.unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([[0]])
        );
    }

    /// An effect's `where` list matches any of its values; an event it
    /// excludes starts no run (no run row).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_where_list_matches_any_value_and_excludes_the_rest() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(
            svc,
            &MARK_DONE.replace("{ to: done }", "{ label: [taken, withdrawn] }"),
            &[("mark.star", MARK)],
        )
        .await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        let blocked = log(svc, settled(&fx, "declined")).await;
        consumer.handle(&blocked).await.unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([[0]])
        );
        let done = log(svc, settled(&fx, "taken")).await;
        consumer.handle(&done).await.unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([[1]])
        );
    }

    /// A reaction claimed `started` (a step outside oxplow may have run)
    /// and then interrupted is recorded failed and never sent again.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_interrupted_reaction_is_failed_not_sent_again() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        let before = title(&fx).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        interrupt(svc, &ev).await;
        assert_eq!(title(&fx).await, before, "not sent again");
        let run = rows(
            svc,
            "SELECT outcome, error FROM v_effect_run WHERE effect LIKE 'acme/%'",
        )
        .await;
        assert_eq!(run[0][0], json!("interrupted"));
        assert!(run[0][1].as_str().unwrap().contains("interrupted"), "{run}");
    }

    /// A live claim at or below the consumer's checkpoint is never
    /// redelivered (its `on:`/`where:` changed after the crash, or the
    /// checkpoint moved on past a swallowed error), so starting up cuts it off;
    /// one past the checkpoint is the pump's to find.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_live_claim_behind_the_checkpoint_is_cut_off_at_start() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        let key = EffectRunKey::first(
            "acme/mark-done",
            ev.envelope.id.to_string(),
            ev.seq,
            ReactionOrigin::Live,
        );
        svc.db
            .transaction({
                let key = key.clone();
                move |tx| {
                    oxplow_db::effect_run_store::claim_tx(
                        tx,
                        &key,
                        &crate::effects::tests::context(&key),
                        None,
                    )
                }
            })
            .await
            .unwrap();
        svc.event_log_store
            .set_checkpoint(NAME.to_string(), ev.seq - 1)
            .await
            .unwrap();
        assert_eq!(
            recover_interrupted(svc).await.unwrap(),
            0,
            "ahead of the checkpoint"
        );
        svc.event_log_store
            .set_checkpoint(NAME.to_string(), ev.seq)
            .await
            .unwrap();
        assert_eq!(recover_interrupted(svc).await.unwrap(), 1, "behind it");
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_effect_run WHERE effect = 'acme/mark-done'"
            )
            .await,
            json!([["interrupted"]])
        );
    }

    /// a person's retry or backfill claimed `started` and then cut
    /// off (the app quit mid-step) is no pump delivery, so no redelivery
    /// ever finds it. Starting up does: each such attempt is recorded
    /// failed — interrupted — with what started it, so Delivery lists it
    /// and a person may retry it. A live one is the pump's to find.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cut_off_backfill_or_automatic_attempt_is_recovered_at_start() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        register(svc);
        let claim = |ev: &StoredEvent, origin| {
            let key =
                EffectRunKey::first("acme/mark-done", ev.envelope.id.to_string(), ev.seq, origin);
            async move {
                svc.db
                    .transaction(move |tx| {
                        oxplow_db::effect_run_store::claim_tx(
                            tx,
                            &key,
                            &crate::effects::tests::context(&key),
                            None,
                        )
                    })
                    .await
                    .unwrap()
            }
        };
        let cut_off = log(svc, settled(&fx, "taken")).await;
        claim(&cut_off, ReactionOrigin::Backfill).await;
        let live = log(svc, settled(&fx, "taken")).await;
        claim(&live, ReactionOrigin::Live).await;
        // an automatic attempt cut off the same way is recovered too.
        let auto = log(svc, settled(&fx, "taken")).await;
        claim(&auto, ReactionOrigin::Auto).await;
        let orphan = EffectRunKey::first(
            "acme/removed",
            live.envelope.id.to_string(),
            live.seq,
            ReactionOrigin::Live,
        );
        svc.db
            .transaction(move |tx| {
                oxplow_db::effect_run_store::claim_tx(
                    tx,
                    &orphan,
                    &crate::effects::tests::context(&orphan),
                    None,
                )
            })
            .await
            .unwrap();

        assert_eq!(recover_interrupted(svc).await.unwrap(), 3);
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_effect_run WHERE effect = 'acme/removed'"
            )
            .await,
            json!([["interrupted"]])
        );
        let interrupted = svc
            .db
            .read(|tx| {
                tx.query_row(
                    "SELECT count(*) FROM effect_run e
                     JOIN contribution_run r ON r.run_id = e.run_id
                     WHERE e.effect = 'acme/mark-done' AND r.outcome = 'interrupted'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(interrupted, 2);
        assert_eq!(
            rows(
                svc,
                "SELECT origin, outcome, error LIKE 'interrupted%' FROM v_effect_run WHERE effect = 'acme/mark-done' ORDER BY event_seq"
            )
            .await,
            json!([["backfill", "interrupted", 1], ["live", null, null], ["auto", "interrupted", 1]])
        );
        assert_eq!(
            rows(
                svc,
                "SELECT json_extract(payload, '$.origin'), json_extract(payload, '$.outcome') FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%' ORDER BY seq"
            )
            .await,
            json!([["backfill", "failed"], ["auto", "failed"], ["live", "failed"]])
        );
        let human = oxplow_domain::Actor::Human;
        let retried = retry(svc, &human, &cut_off, true).await.unwrap();
        assert_eq!(retried.result["attempt"], json!(2));
        assert_eq!(retried.result["outcome"], json!("ok"));
    }

    /// `acme/mark-done`'s reaction to `ev`, claimed `started` (a step
    /// outside oxplow under way) and then found by a redelivery: failed.
    async fn interrupt(svc: &Arc<Services>, ev: &StoredEvent) {
        let key = EffectRunKey::first(
            "acme/mark-done",
            ev.envelope.id.to_string(),
            ev.seq,
            ReactionOrigin::Live,
        );
        svc.db
            .transaction(move |tx| {
                oxplow_db::effect_run_store::claim_tx(
                    tx,
                    &key,
                    &crate::effects::tests::context(&key),
                    None,
                )
            })
            .await
            .unwrap();
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(ev)
            .await
            .unwrap();
    }

    /// Only a reaction oxplow itself couldn't run (its script worker didn't
    /// start) is composed again by itself, after a wait long enough for a
    /// rebuild to put the worker back.
    #[test]
    fn only_oxplows_own_failure_is_composed_again() {
        let key = EffectRunKey::first("acme/mark-done", "e1", 1, ReactionOrigin::Live);
        let run = crate::effects::tests::context(&key);
        assert!(oxplows_retry(&run).is_none());
        run.failed_in_oxplow("couldn't start the script worker");
        let retry = oxplows_retry(&run).unwrap();
        assert_eq!(retry.asked, Some(NO_WORKER_WAIT));
        assert!(matches!(
            serde_json::from_str::<Resend>(&retry.resend).unwrap(),
            Resend::Compose
        ));
    }

    /// A reaction oxplow itself couldn't run composed nothing, so its
    /// automatic retry composes it afresh: when it is due, the effect's
    /// script runs and its reaction lands.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reaction_oxplow_couldnt_run_is_composed_again_when_due() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        register(svc);
        let before = title(&fx).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        let key = EffectRunKey::first(
            "acme/mark-done",
            ev.envelope.id.to_string(),
            ev.seq,
            ReactionOrigin::Live,
        );
        let vocabulary = svc.vocabulary.current();
        let scheduled = svc
            .db
            .transaction(move |tx| {
                let run = crate::effects::tests::context(&key);
                oxplow_db::effect_run_store::claim_tx(tx, &key, &run, None)?;
                run.failed_in_oxplow("couldn't start the script worker");
                let retry = oxplows_retry(&run).expect("oxplow's own failure is retried");
                oxplow_db::effect_run_store::finish_with_retry_tx(
                    tx,
                    &key,
                    &ended(Outcome::Failed, "couldn't start the script worker"),
                    Some(&run),
                    Some(&vocabulary),
                    Some(&retry),
                )
            })
            .await
            .unwrap();
        assert!(scheduled);
        assert_eq!(title(&fx).await, before);
        let due = oxplow_domain::Timestamp::from_unix_ms(
            oxplow_domain::Timestamp::now().unix_ms() + (NO_WORKER_WAIT.as_millis() as i64) + 1000,
        );
        assert_eq!(auto_retry_due(svc, due).await.unwrap(), 1);
        assert_eq!(title(&fx).await, format!("{before} (done)"));
    }

    /// A reaction of two steps: the item marked inside oxplow, then a
    /// write outside it (`oxplow.probe.write`).
    const PROBE: &str = "def transform(x):\n    ref = x[\"event\"][\"payload\"][\"thread\"]\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": ref, \"title\": \"probed\"}}, {\"name\": \"oxplow.probe.write\", \"input\": {\"n\": 1}}]}\n";

    /// `oxplow.probe.write`: a write outside oxplow that keeps each idempotency
    /// key it is sent, and fails while `fail` is set.
    fn register_probe(
        svc: &Services,
        keys: Arc<parking_lot::Mutex<Vec<Option<String>>>>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    ) {
        use crate::commands::{Command, Handler, HandlerOutput, Invocation};
        use oxplow_domain::{Access, Atomicity, CommandSpec, Confirm, Lifecycle};
        let command = Command::new(
            CommandSpec {
                output_schema: None,
                id: "oxplow.probe.write".into(),
                summary: "Write outside oxplow (a test probe).".into(),
                input_schema: json!({ "type": "object" }),
                job: false,
                confirm: Confirm::Never,
                confirm_says: None,
                undoable: false,
                lifecycle: Lifecycle::Stable,
                atomicity: Atomicity::External,
                access: Access::Write,
                needs: Vec::new(),
                ui: None,
                op: None,
                unrecorded: Vec::new(),
            },
            Handler::External(Arc::new(move |invocation: Invocation, _input| {
                keys.lock().push(invocation.idempotency_key);
                let failing = fail.load(std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    if failing {
                        return Err(CommandError::Failed {
                            message: "the probe's system is down".into(),
                        });
                    }
                    Ok(HandlerOutput::default())
                })
            })),
        )
        .unwrap();
        svc.commands.register(command).unwrap();
    }

    /// P10: a step outside oxplow carries an idempotency key derived from
    /// the reaction — its effect, its event, the step's position and what
    /// it calls — so every attempt at it sends the same one, and a
    /// provider that keeps `idempotent_writes` does it once. A person's
    /// own run of the command carries none.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_step_sends_the_same_key_on_every_attempt() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", PROBE)]).await;
        start(svc).await;
        register(svc);
        let keys: Arc<parking_lot::Mutex<Vec<Option<String>>>> = Arc::default();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        register_probe(svc, keys.clone(), fail.clone());
        let ev = log(svc, settled(&fx, "taken")).await;
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([["failed"]])
        );
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let human = oxplow_domain::Actor::Human;
        let retried = retry(svc, &human, &ev, true).await.unwrap();
        assert_eq!(retried.result["outcome"], json!("ok"));
        let sent = keys.lock().clone();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0], sent[1], "both attempts sent one key");
        let key = sent[0].clone().unwrap_or_default();
        assert!(
            key.starts_with(&format!("effect:acme/mark-done:{}:1:", ev.envelope.id)),
            "{key}"
        );
        svc.commands
            .run(&human, "oxplow.probe.write", json!({ "n": 1 }), false)
            .await
            .unwrap();
        assert_eq!(keys.lock().last(), Some(&None));
    }

    /// a step that landed before a later one failed is sent again
    /// on the retry (its key the same), and its system answers it again —
    /// but its events are logged once, not again under new ids.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_landed_steps_events_are_logged_once_across_a_retry() {
        use crate::commands::{Command, Handler, HandlerOutput, Invocation};
        use oxplow_domain::events::schema::{ConfigChanged, ConfigChangedV3};
        use oxplow_domain::{Access, Atomicity, CommandSpec, Confirm, Lifecycle};
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        const TWO_STEPS: &str = "def transform(x):\n    return {\"commands\": [{\"name\": \"oxplow.probe.note\", \"input\": {\"n\": 1}}, {\"name\": \"oxplow.probe.write\", \"input\": {\"n\": 2}}]}\n";
        extension(svc, MARK_DONE, &[("mark.star", TWO_STEPS)]).await;
        start(svc).await;
        register(svc);
        let keys: Arc<parking_lot::Mutex<Vec<Option<String>>>> = Arc::default();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        register_probe(svc, keys.clone(), fail.clone());
        // A write outside oxplow that always lands, answering with an event.
        let note = Command::new(
            CommandSpec {
                output_schema: None,
                id: "oxplow.probe.note".into(),
                summary: "Note something outside oxplow (a test probe).".into(),
                input_schema: json!({ "type": "object" }),
                job: false,
                confirm: Confirm::Never,
                confirm_says: None,
                undoable: false,
                lifecycle: Lifecycle::Stable,
                atomicity: Atomicity::External,
                access: Access::Write,
                needs: Vec::new(),
                ui: None,
                op: None,
                unrecorded: Vec::new(),
            },
            Handler::External(Arc::new(move |_invocation: Invocation, _input| {
                Box::pin(async move {
                    Ok(HandlerOutput {
                        events: vec![Envelope::typed::<ConfigChanged>(
                            "probe",
                            &ConfigChangedV3 {
                                key: "probe.noted".into(),
                                before: Value::Null,
                                after: json!(1),
                                layer: oxplow_domain::settings::Level::Project,
                            },
                        )],
                        ..HandlerOutput::default()
                    })
                })
            })),
        )
        .unwrap();
        svc.commands.register(note).unwrap();
        let ev = log(svc, settled(&fx, "taken")).await;
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let human = oxplow_domain::Actor::Human;
        let retried = retry(svc, &human, &ev, true).await.unwrap();
        assert_eq!(retried.result["outcome"], json!("ok"));
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_event WHERE type = 'config.changed' \
                 AND json_extract(payload, '$.key') = 'probe.noted'"
            )
            .await,
            json!([[1]])
        );
    }

    async fn retry(
        svc: &Services,
        actor: &oxplow_domain::Actor,
        ev: &StoredEvent,
        confirmed: bool,
    ) -> Result<oxplow_domain::CommandOutcome, CommandError> {
        svc.commands
            .run(
                actor,
                crate::commands::effect::RETRY,
                json!({ "effect": "acme/mark-done", "event": format!("{}", ev.envelope.id).to_string() }),
                confirmed,
            )
            .await
    }

    /// P9.D4: a person retries a reaction that failed — here one
    /// interrupted with a step outside oxplow under way. It is asked
    /// first, runs the effect once more as the next attempt, and is
    /// recorded with which attempt it was and what started it. An agent's
    /// retry is not asked; a reaction that didn't fail isn't retried.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_person_retries_an_interrupted_reaction() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        register(svc);
        let before = title(&fx).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        interrupt(svc, &ev).await;
        assert_eq!(title(&fx).await, before);

        // A person is asked, and told why to think.
        let human = oxplow_domain::Actor::Human;
        match retry(svc, &human, &ev, false).await {
            Err(CommandError::NeedsConfirmation { preview }) => {
                assert!(
                    preview.summary.contains("may already have run"),
                    "{}",
                    preview.summary
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(title(&fx).await, before, "asking ran nothing");

        let out = retry(svc, &human, &ev, true).await.unwrap();
        assert_eq!(
            out.result,
            json!({ "effect": "acme/mark-done", "event": format!("{}", ev.envelope.id).to_string(), "attempt": 2, "outcome": "ok" })
        );
        assert_eq!(
            title(&fx).await,
            format!("{before} (done)"),
            "ran once more"
        );
        assert_eq!(
            rows(
                svc,
                "SELECT attempt, origin, outcome, latest FROM v_effect_run WHERE effect LIKE 'acme/%' ORDER BY attempt"
            )
            .await,
            json!([[1, "live", "interrupted", 0], [2, "retry", "ok", 1]])
        );
        assert_eq!(
            rows(
                svc,
                "SELECT v, json_extract(payload, '$.attempt'), json_extract(payload, '$.origin'), json_extract(payload, '$.outcome') FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%' ORDER BY seq"
            )
            .await,
            json!([[5, 1, "live", "failed"], [5, 2, "retry", "ok"]])
        );
        // It succeeded: nothing left to retry, and a redelivery of the
        // event still runs nothing.
        let refused = retry(svc, &human, &ev, true).await.unwrap_err();
        assert!(refused.to_string().contains("didn't fail"), "{refused}");
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        assert_eq!(title(&fx).await, format!("{before} (done)"));
        // A reaction never made isn't one to retry either.
        let other = log(svc, settled(&fx, "taken")).await;
        let refused = retry(svc, &human, &other, true).await.unwrap_err();
        assert!(refused.to_string().contains("hasn't reacted"), "{refused}");
        // An agent retries an interrupted one without being asked.
        let agent = oxplow_domain::Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let third = log(svc, settled(&fx, "taken")).await;
        interrupt(svc, &third).await;
        let out = retry(svc, &agent, &third, false).await.unwrap();
        assert_eq!(out.result["outcome"], json!("ok"));
    }

    /// An effect's script parses with the active language set: with
    /// the Rust pack on, `ast_query(text, "rust", q)` finds both functions.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_script_parses_with_the_active_languages() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let script = "def transform(x):\n    return {\"skip\": str(len(ast_query(\"fn a() {}\\nfn b() {}\\n\", \"rust\", \"(function_item) @f\")))}\n";
        extension(svc, MARK_DONE, &[("mark.star", script)]).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        let (ext, decl) = effects(svc).into_iter().next().unwrap();
        let run = crate::run_context::for_effect(
            &svc.extension_catalog,
            &svc.layout.project_dir,
            &ext,
            &decl,
            &ev,
        );
        let (reaction, _) = run_script(svc, &run, &decl, &ev).await.unwrap();
        assert_eq!(reaction, effects::Reaction::Skip("2".into()));
    }

    /// P9.D4: a retry runs the effect as it is now, so it needs what a
    /// live reaction needs — the effect enabled. Retry and Retry all both
    /// ask `v_effect_run.retryable`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_retry_needs_an_enabled_effect() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        start(svc).await;
        register(svc);
        let ev = log(svc, settled(&fx, "taken")).await;
        interrupt(svc, &ev).await;
        let human = oxplow_domain::Actor::Human;

        // Disabled (three failures would; here a person's record of one).
        let health = crate::contribution_health::ContributionHealth::new(
            svc.db.clone(),
            svc.vocabulary.clone(),
        );
        let decl = effects(svc).into_iter().next().unwrap().1;
        health
            .disable(&contribution_key(&decl), "off for the test")
            .await
            .unwrap();
        let refused = retry(svc, &human, &ev, true).await.unwrap_err();
        assert!(refused.to_string().contains("is disabled"), "{refused}");
        // Retry all leaves it out: `v_effect_run.retryable` is 0.
        let all = || async {
            svc.commands
                .run(&human, crate::commands::effect::RETRY_ALL, json!({}), true)
                .await
                .unwrap()
                .result
        };
        assert_eq!(all().await["retried"], json!(0));
        health
            .enable(&contribution_key(&decl), "human")
            .await
            .unwrap();
        let out = all().await;
        assert_eq!(
            (out["retried"].clone(), out["ok"].clone()),
            (json!(1), json!(1)),
            "{out}"
        );

        // No such effect, no such event.
        let unknown = svc
            .commands
            .run(
                &human,
                crate::commands::effect::RETRY,
                json!({ "effect": "acme/nope", "event": format!("{}", ev.envelope.id).to_string() }),
                true,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(unknown, CommandError::Invalid { .. }),
            "{unknown:?}"
        );
    }

    /// A retry is open to a page (the Alerts page's failed reactions): a
    /// page a person presses runs it, only once the person confirms; a page
    /// an agent presses runs it without asking.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_a_person_presses_retries_with_confirmation_and_an_agents_does_not_ask() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let page = |presser: oxplow_domain::Actor| oxplow_domain::Actor::Page {
            page_id: "oxplow/alerts-reactions".into(),
            on_behalf_of: Box::new(presser),
        };
        let agent = oxplow_domain::Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let input = json!({ "effect": "acme/nope", "event": "0" });
        // Unconfirmed, it still runs: this one names no effect, so it is
        // invalid, not a question.
        let unasked = svc
            .commands
            .run(
                &page(agent),
                crate::commands::effect::RETRY,
                input.clone(),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(unasked, CommandError::Invalid { .. }),
            "{unasked:?}"
        );
        let asks = svc
            .commands
            .run(
                &page(oxplow_domain::Actor::Human),
                crate::commands::effect::RETRY,
                input.clone(),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(asks, CommandError::NeedsConfirmation { .. }),
            "{asks:?}"
        );
        // Confirmed, it runs: this one names no effect, so it is invalid.
        let invalid = svc
            .commands
            .run(
                &page(oxplow_domain::Actor::Human),
                crate::commands::effect::RETRY,
                input,
                true,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(invalid, CommandError::Invalid { .. }),
            "{invalid:?}"
        );
    }

    /// The loop guard: an effect never reacts to what its own run caused,
    /// and stops after a chain of [`MAX_CHAIN`] effect runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_loop_guard_holds() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let bang = "  - id: bang\n    summary: Add a bang.\n    on: [ui.op_failed]\n    needs: [sql.read]\n    entry: bang.star\n";
        let script = "def transform(x):\n    rows = scope(\"sql.read\", {\"sql\": \"SELECT title FROM v_thread WHERE uri = uri('oxplow/thread', 'id', :thread)\", \"params\": {\"thread\": x[\"event\"][\"payload\"][\"thread\"]}})\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": x[\"event\"][\"payload\"][\"thread\"], \"title\": rows[0][\"title\"] + \"!\"}}]}\n";
        extension(svc, bang, &[("bang.star", script)]).await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        svc.commands
            .run(
                &oxplow_domain::Actor::Human,
                "oxplow.thread.rename",
                json!({ "thread": fx.thread.to_string(), "title": "renamed" }),
                false,
            )
            .await
            .unwrap();
        // A person's event is reacted to; the effect's own is not.
        let theirs = log(svc, settled(&fx, "taken")).await;
        consumer.handle(&theirs).await.unwrap();
        let own = log(svc, settled_by(&fx, "taken", "effect:acme/bang")).await;
        consumer.handle(&own).await.unwrap();
        assert_eq!(title(&fx).await, "renamed!");

        // A chain of four effect runs: the fifth doesn't react.
        let mut cause: Option<oxplow_domain::EventId> = None;
        for i in 0..MAX_CHAIN {
            let mut executed = Envelope::typed::<CommandExecuted>(
                format!("effect:other/e{i}"),
                &CommandExecutedV6 {
                    command: "oxplow.command.sequence".into(),
                    actor_kind: ActorKind::Effect,
                    actor_id: Some(format!("other/e{i}")),
                    outcome: CommandOutcome::Ok,
                    command_run_id: 1,
                    undoable: false,
                },
            );
            executed.cause = cause.clone();
            cause = Some(executed.id.clone());
            log(svc, executed).await;
        }
        let mut chained = settled_by(&fx, "taken", "effect:other/e3");
        chained.cause = cause;
        let chained = log(svc, chained).await;
        consumer.handle(&chained).await.unwrap();
        let guarded = rows(
            svc,
            &format!(
                "SELECT outcome, error FROM v_effect_run WHERE effect LIKE 'acme/%' AND event_id = '{}'",
                chained.envelope.id
            ),
        )
        .await;
        assert_eq!(guarded[0][0], json!("skipped"));
        assert!(
            guarded[0][1].as_str().unwrap().contains("loop guard"),
            "{guarded}"
        );
    }

    /// A composed command that asks a person becomes a proposal; the
    /// reaction is recorded `proposed`, with the proposal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_that_asks_leaves_a_proposal() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let script = "def transform(x):\n    return {\"commands\": [{\"name\": \"oxplow.effect.retry_all\", \"input\": {}}]}\n";
        extension(
            svc,
            &MARK_DONE.replace("entry: mark.star", "entry: drop.star"),
            &[("drop.star", script)],
        )
        .await;
        start(svc).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        let run = rows(
            svc,
            "SELECT outcome, proposal_id FROM v_effect_run WHERE effect LIKE 'acme/%'",
        )
        .await;
        assert_eq!(run[0][0], json!("skipped"));
        assert!(run[0][1].is_number(), "{run}");
        assert_eq!(
            rows(svc, "SELECT json_extract(payload, '$.outcome') FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%'").await,
            json!([["proposed"]])
        );
    }

    /// An effect's events ride with its proposal: approving the proposal
    /// logs them, caused by the run that the trigger caused.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_approved_effect_proposal_logs_the_effects_events() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let script = "def transform(x):\n    return {\"commands\": [{\"name\": \"oxplow.effect.retry_all\", \"input\": {}}], \"events\": [{\"type\": \"acme.done\", \"payload\": {\"n\": 1}, \"subject\": []}]}\n";
        let effects = format!(
            "{}event_types:\n  types:\n    - {{ type: acme.done, v: 1, schema: done.json, summary: Done. }}\n",
            MARK_DONE.replace("entry: mark.star", "entry: drop.star")
        );
        extension(
            svc,
            &effects,
            &[
                ("drop.star", script),
                (
                    "done.json",
                    r#"{"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}"#,
                ),
            ],
        )
        .await;
        start(svc).await;
        let ev = log(svc, settled(&fx, "taken")).await;
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&ev)
            .await
            .unwrap();
        let count = "SELECT count(*) FROM v_event WHERE type = 'acme.done'";
        assert_eq!(
            rows(svc, count).await,
            json!([[0]]),
            "nothing before approval"
        );
        let run = rows(
            svc,
            "SELECT proposal_id FROM v_effect_run WHERE effect LIKE 'acme/%'",
        )
        .await;
        let id = run[0][0].as_i64().expect("a proposal");
        svc.commands
            .approve(&oxplow_domain::Actor::Human, id)
            .await
            .unwrap();
        assert_eq!(rows(svc, count).await, json!([[1]]));
        assert_eq!(
            rows(
                svc,
                "SELECT x.cause FROM v_event e JOIN v_event x ON x.id = e.cause WHERE e.type = 'acme.done'"
            )
            .await,
            json!([[ev.envelope.id.to_string()]]),
            "caused by the run the trigger caused"
        );
    }

    /// P8.D11: three failed reactions in a row disable the effect — it
    /// stops reacting — and log the disable.
    #[tokio::test(flavor = "multi_thread")]
    async fn three_failures_disable_an_effect() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(
            svc,
            MARK_DONE,
            &[("mark.star", "def transform(x):\n    return 1 // 0\n")],
        )
        .await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        for _ in 0..3 {
            let ev = log(svc, settled(&fx, "taken")).await;
            consumer.handle(&ev).await.unwrap();
        }
        assert_eq!(
            rows(
                svc,
                "SELECT kind, state FROM v_contribution_health WHERE namespace = 'acme'"
            )
            .await,
            json!([["effect", "disabled"]])
        );
        let fourth = log(svc, settled(&fx, "taken")).await;
        consumer.handle(&fourth).await.unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([[3]]),
            "disabled: it no longer reacts"
        );
        let disabled = svc
            .event_log_store
            .read_after(0, 10_000)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.envelope.event_type == "contribution.disabled")
            .expect("the disable is logged");
        assert!(
            disabled.envelope.payload["contribution"]
                .as_str()
                .is_some_and(|c| c.starts_with("oxplow:oxplow/effect?")),
            "{}",
            disabled.envelope.payload
        );
    }

    /// A script that computes past any test's wait, with no host call to notice
    /// a revocation by. A shorter one finishes first on a fast interpreter, and
    /// then nothing is left to cancel.
    const SPIN: &str = "def transform(x):\n    n = 0\n    for i in range(100000):\n        for j in range(100000):\n            n += 1\n    return {\"skip\": \"spun \" + str(n)}\n";

    /// An extension turned off while the effect's script runs ends the run
    /// `cancelled`, not `failed`, and it doesn't count toward disabling.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_disabled_extensions_effect_run_is_cancelled_not_failed() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", SPIN)]).await;
        start(svc).await;
        let consumer = Arc::new(EffectTriggers::new(Arc::downgrade(svc)));
        let ev = log(svc, settled(&fx, "taken")).await;
        let running = {
            let (consumer, ev) = (consumer.clone(), ev.clone());
            tokio::spawn(async move { consumer.handle(&ev).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        crate::extension::extension_deploy::set_enabled(svc, "acme", false, true)
            .await
            .unwrap();
        running.await.unwrap().unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_contribution_run WHERE contribution = 'oxplow:oxplow/effect?effect=acme/mark-done'"
            )
            .await,
            json!([["cancelled"]])
        );
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([["cancelled"]]),
            "the attempt records why it stopped"
        );
        assert_eq!(
            rows(
                svc,
                "SELECT consecutive_failures FROM v_contribution_health WHERE namespace = 'acme'"
            )
            .await,
            json!([]),
            "a stopped run says nothing of the effect's health"
        );
    }

    /// Turning an extension off reaches a script that is computing, with no host call to
    /// notice it by: the run ends at once, not when the script's timeout does.
    #[tokio::test(flavor = "multi_thread")]
    async fn turning_off_an_extension_stops_a_script_that_is_computing() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", SPIN)]).await;
        start(svc).await;
        let consumer = Arc::new(EffectTriggers::new(Arc::downgrade(svc)));
        let ev = log(svc, settled(&fx, "taken")).await;
        let running = {
            let (consumer, ev) = (consumer.clone(), ev.clone());
            tokio::spawn(async move { consumer.handle(&ev).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        crate::extension::extension_deploy::set_enabled(svc, "acme", false, true)
            .await
            .unwrap();
        let revoked = std::time::Instant::now();
        running.await.unwrap().unwrap();
        assert!(
            revoked.elapsed() < Duration::from_secs(2),
            "it ran on for {:?} after the revocation",
            revoked.elapsed()
        );
        assert_eq!(
            rows(
                svc,
                "SELECT outcome FROM v_contribution_run WHERE contribution = 'oxplow:oxplow/effect?effect=acme/mark-done'"
            )
            .await,
            json!([["cancelled"]])
        );
    }

    /// Skipped and proposed reactions aren't failures.
    #[tokio::test(flavor = "multi_thread")]
    async fn skipped_and_proposed_reactions_dont_count_as_failures() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let skip = MARK_DONE
            .replace("id: mark-done", "id: skips")
            .replace("entry: mark.star", "entry: skip.star");
        let propose = MARK_DONE
            .replace("id: mark-done", "id: proposes")
            .replace("entry: mark.star", "entry: drop.star");
        extension(svc,
            &format!("{skip}{propose}"),
            &[
                ("skip.star", "def transform(x):\n    return {\"skip\": \"not today\"}\n"),
                (
                    "drop.star",
                    "def transform(x):\n    return {\"commands\": [{\"name\": \"oxplow.effect.retry_all\", \"input\": {}}]}\n",
                ),
            ],
        ).await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        for _ in 0..3 {
            let ev = log(svc, settled(&fx, "taken")).await;
            consumer.handle(&ev).await.unwrap();
        }
        assert_eq!(
            rows(
                svc,
                "SELECT outcome, proposal_id IS NOT NULL, count(*) FROM v_effect_run WHERE effect LIKE 'acme/%' GROUP BY 1, 2 ORDER BY 1, 2"
            )
            .await,
            json!([["skipped", 0, 3], ["skipped", 1, 3]])
        );
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_contribution_health WHERE state != 'ok'"
            )
            .await,
            json!([[0]])
        );
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// P9.D1: an effect of one extension reacts to another's event type,
    /// seeing it at the owner's newest version — a row logged at v1
    /// reaches it as v2 through the owner's upcast — and the loop guard
    /// counts the other extension's runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_reacts_to_another_extensions_type_at_its_latest_version() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let root = svc.layout.project_dir.clone();
        let owner = |types: &str| {
            format!("manifest: 2\nname: acme-pr\nintent: {{ purpose: PRs., origin: null, examples: [] }}\nevent_types:\n  types:\n{types}")
        };
        let v1 = "    - { type: acme_pr.merged, v: 1, schema: merged.v1.json, summary: A pull request merged. }\n";
        let v2 = "    - { type: acme_pr.merged, v: 2, schema: merged.v2.json, summary: A pull request merged by someone., upcast: merged.star }\n";
        write(
            &root,
            ".oxplow/extensions/acme-pr/extension.yaml",
            &owner(v1),
        );
        write(
            &root,
            ".oxplow/extensions/acme-pr/merged.v1.json",
            r#"{"type": "object", "required": ["number"], "properties": {"number": {"type": "integer"}}}"#,
        );
        write(
            &root,
            ".oxplow/extensions/acme-pr/merged.v2.json",
            r#"{"type": "object", "required": ["number", "by"], "properties": {"number": {"type": "integer"}, "by": {"type": "string"}}}"#,
        );
        write(
            &root,
            ".oxplow/extensions/acme-pr/merged.star",
            "def transform(x):\n    p = dict(x[\"payload\"])\n    p[\"by\"] = \"unknown\"\n    return p\n",
        );
        // The subscriber: retitles the fixture's thread with what it saw.
        let thread = fx.thread.to_string();
        write(
            &root,
            ".oxplow/extensions/acme/extension.yaml",
            &format!("{HEAD}  - id: note\n    summary: Note a merge.\n    on: [acme_pr.merged]\n    entry: note.star\n"),
        );
        write(
            &root,
            ".oxplow/extensions/acme/note.star",
            &format!(
                "def transform(x):\n    e = x[\"event\"]\n    return {{\"commands\": [{{\"name\": \"oxplow.thread.rename\", \"input\": {{\"thread\": \"{thread}\", \"title\": \"#%d v%d by %s\" % (e[\"payload\"][\"number\"], e[\"v\"], e[\"payload\"][\"by\"])}}}}]}}\n"
            ),
        );
        crate::test_fixtures::activate_with_problems(svc).await;
        // The subscriber is `acme`; `effects()` lists the owner first.
        let (_, decl) = effects(svc)
            .into_iter()
            .find(|(e, _)| e.name == "acme")
            .unwrap();
        effects::start_at_head(&svc.db, &decl.name()).await.unwrap();

        // Logged at v1, while v1 was the newest.
        let mut merged =
            Envelope::new("acme_pr.merged", 1, "test", json!({ "number": 12 })).unwrap();
        merged.anchors.thread_id = Some(fx.thread);
        let ev = log(svc, merged).await;
        // The owner publishes v2; the pump delivers the old row at it.
        write(
            &root,
            ".oxplow/extensions/acme-pr/extension.yaml",
            &owner(&format!("{v1}{v2}")),
        );
        crate::test_fixtures::activate_with_problems(svc).await;
        let consumer = Arc::new(EffectTriggers::new(Arc::downgrade(svc)));
        assert!(consumer.handles("acme_pr.merged"));
        crate::event_pump::run_async_handler(
            svc.vocabulary.clone(),
            consumer.clone(),
            Arc::new(ev),
        )
        .await
        .unwrap();
        assert_eq!(title(&fx).await, "#12 v2 by unknown");

        // The loop guard spans extensions: an event four effect runs of
        // other extensions led to isn't reacted to.
        let mut cause: Option<oxplow_domain::EventId> = None;
        for i in 0..MAX_CHAIN {
            let mut executed = Envelope::typed::<CommandExecuted>(
                format!("effect:acme-pr/e{i}"),
                &CommandExecutedV6 {
                    command: "oxplow.command.sequence".into(),
                    actor_kind: ActorKind::Effect,
                    actor_id: Some(format!("acme-pr/e{i}")),
                    outcome: CommandOutcome::Ok,
                    command_run_id: 1,
                    undoable: false,
                },
            );
            executed.cause = cause.clone();
            cause = Some(executed.id.clone());
            log(svc, executed).await;
        }
        let mut chained = Envelope::new(
            "acme_pr.merged",
            2,
            "effect:acme-pr/e3",
            json!({ "number": 13, "by": "ann" }),
        )
        .unwrap();
        chained.cause = cause;
        let chained = log(svc, chained).await;
        consumer.handle(&chained).await.unwrap();
        assert_eq!(title(&fx).await, "#12 v2 by unknown");
        let guarded = rows(
            svc,
            &format!(
                "SELECT outcome FROM v_effect_run WHERE effect LIKE 'acme/%' AND event_id = '{}'",
                chained.envelope.id
            ),
        )
        .await;
        assert_eq!(guarded, json!([["skipped"]]));
    }

    /// An effect that retitles the fixture's thread with the first ref its
    /// event is about.
    async fn retitle_by_subject(fx: &crate::test_fixtures::ThreadFixture) {
        let thread = fx.thread.to_string();
        extension(
            &fx.svc,
            "  - id: note\n    summary: Retitle by what the event is about.\n    on: [ui.op_failed]\n    entry: note.star\n",
            &[(
                "note.star",
                &format!(
                    "def transform(x):\n    return {{\"commands\": [{{\"name\": \"oxplow.thread.rename\", \"input\": {{\"thread\": \"{thread}\", \"title\": x[\"event\"][\"subject\"][0]}}}}]}}\n"
                ),
            )],
        )
        .await;
    }

    /// An effect is handed the event the pump delivers, not a second read of
    /// the log: an event the log does not hold (a redelivery with another
    /// subject than its stored row) is reacted to as delivered.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_effect_reacts_to_the_delivered_event_not_the_log() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        retitle_by_subject(&fx).await;
        start(svc).await;
        let mut stored = log(svc, settled(&fx, "taken")).await;
        stored.envelope.id = oxplow_domain::EventId::generate();
        stored.envelope.subject = vec!["oxplow:oxplow/request?id=req77".into()];
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&stored)
            .await
            .unwrap();
        assert_eq!(title(&fx).await, "oxplow:oxplow/request?id=req77");
    }

    async fn run_as_person(
        svc: &Services,
        name: &str,
        input: Value,
    ) -> Result<Value, CommandError> {
        svc.commands
            .run(&oxplow_domain::Actor::Human, name, input, true)
            .await
            .map(|o| o.result)
    }

    /// what was logged after the effect's approval is the live
    /// consumer's — a backfill stops at `start_after_seq`, so the two
    /// never attempt one event at once — and a person's attempt under way
    /// (`started` by a retry or a backfill) isn't the live consumer's to
    /// call interrupted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_and_the_live_consumer_keep_off_each_others_events() {
        use crate::commands::effect::BACKFILL_PLAN;
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        register(svc);
        let past = log(svc, settled(&fx, "taken")).await;
        start(svc).await;
        // The live consumer hasn't reached this one yet.
        let after = log(svc, settled(&fx, "taken")).await;
        let plan = run_as_person(svc, BACKFILL_PLAN, json!({ "effect": "acme/mark-done" }))
            .await
            .unwrap();
        assert_eq!(
            (plan["planned"].clone(), plan["to_seq"].clone()),
            (json!(1), json!(past.seq)),
            "{plan}"
        );
        let plan = run_as_person(
            svc,
            BACKFILL_PLAN,
            json!({ "effect": "acme/mark-done", "to_seq": after.seq }),
        )
        .await
        .unwrap();
        assert_eq!(
            plan["planned"],
            json!(1),
            "a range past it is capped: {plan}"
        );

        // A person's attempt at `after` under way: the pump leaves it be.
        let key = EffectRunKey::first(
            "acme/mark-done",
            after.envelope.id.to_string(),
            after.seq,
            ReactionOrigin::Backfill,
        );
        svc.db
            .transaction(move |tx| {
                oxplow_db::effect_run_store::claim_tx(
                    tx,
                    &key,
                    &crate::effects::tests::context(&key),
                    None,
                )
            })
            .await
            .unwrap();
        EffectTriggers::new(Arc::downgrade(svc))
            .handle(&after)
            .await
            .unwrap();
        assert_eq!(
            rows(
                svc,
                "SELECT origin, outcome FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([["backfill", null]])
        );
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%'"
            )
            .await,
            json!([[0]])
        );
    }

    /// a backfill's plan applies `where` to every candidate in its
    /// range, reading them a page at a time: events its `where` excludes
    /// filling the first pages never hide the matches after them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_plan_reads_past_what_where_excludes() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        for _ in 0..5 {
            log(svc, settled(&fx, "declined")).await;
        }
        let first = log(svc, settled(&fx, "taken")).await;
        let last = log(svc, settled(&fx, "taken")).await;
        start(svc).await;
        let (_, decl) = find_effect(svc, "acme/mark-done").unwrap();
        let vocabulary = svc.vocabulary.current();
        let planned = svc
            .db
            .read(move |tx| {
                crate::commands::effect::unreacted_tx(
                    tx,
                    &vocabulary,
                    &decl,
                    &crate::commands::effect::Range::default(),
                    1,
                    2,
                )
            })
            .await
            .unwrap();
        assert_eq!(planned.count, 2);
        assert_eq!(
            (planned.from_seq, planned.to_seq),
            (Some(first.seq), Some(last.seq))
        );
        assert_eq!(
            planned.first.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![first.seq],
            "only as many as asked for"
        );
    }

    /// an event the effect's own run led to is never its trigger
    /// (the loop guard), so a backfill never plans it either: otherwise
    /// an effect that edits what it reacts to would find its own edits
    /// "unreacted" on every backfill, and never get past them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_never_plans_the_effects_own_events() {
        use crate::commands::effect::BACKFILL_PLAN;
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let bang = "  - id: bang\n    summary: Add a bang.\n    on: [ui.op_failed]\n    needs: [sql.read]\n    entry: bang.star\n";
        let script = "def transform(x):\n    rows = scope(\"sql.read\", {\"sql\": \"SELECT title FROM v_thread WHERE uri = uri('oxplow/thread', 'id', :thread)\", \"params\": {\"thread\": x[\"event\"][\"payload\"][\"thread\"]}})\n    return {\"commands\": [{\"name\": \"oxplow.thread.rename\", \"input\": {\"thread\": x[\"event\"][\"payload\"][\"thread\"], \"title\": rows[0][\"title\"] + \"!\"}}]}\n";
        extension(svc, bang, &[("bang.star", script)]).await;
        register(svc);
        // A person's event, and one the effect's own run made (its source).
        let theirs = log(svc, settled(&fx, "taken")).await;
        log(svc, settled_by(&fx, "taken", "effect:acme/bang")).await;
        start(svc).await;
        let plan = run_as_person(svc, BACKFILL_PLAN, json!({ "effect": "acme/bang" }))
            .await
            .unwrap();
        assert_eq!(plan["planned"], json!(1), "{plan}");
        assert_eq!(plan["from_seq"], json!(theirs.seq));
    }

    /// P9.D5: an effect never reacts to what was logged before its
    /// approval — until someone backfills it. A backfill reacts, once
    /// each and oldest first, to the matching events the effect never
    /// reacted to; a second one has nothing left.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_reacts_to_what_the_effect_never_saw() {
        use crate::commands::effect::{BACKFILL, BACKFILL_PLAN};
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        register(svc);
        let before = title(&fx).await;
        // Before its approval: three it would react to, one its `where`
        // excludes.
        let mut past = Vec::new();
        for _ in 0..3 {
            past.push(log(svc, settled(&fx, "taken")).await);
        }
        log(svc, settled(&fx, "declined")).await;
        start(svc).await;
        let consumer = EffectTriggers::new(Arc::downgrade(svc));
        for ev in &past {
            consumer.handle(ev).await.unwrap();
        }
        assert_eq!(title(&fx).await, before, "the past isn't reacted to");
        assert_eq!(
            rows(
                svc,
                "SELECT count(*) FROM v_effect_run WHERE effect LIKE 'acme/%'"
            )
            .await,
            json!([[0]])
        );

        // What a backfill would do: a read, an agent's too.
        let input = json!({ "effect": "acme/mark-done" });
        let agent = oxplow_domain::Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let plan = svc
            .commands
            .run(&agent, BACKFILL_PLAN, input.clone(), false)
            .await
            .unwrap()
            .result;
        assert_eq!(
            plan,
            json!({ "effect": "acme/mark-done", "planned": 3, "from_seq": past[0].seq, "to_seq": past[2].seq, "batch": crate::commands::effect::BACKFILL_BATCH })
        );
        // Running it asks a person first.
        match svc
            .commands
            .run(&oxplow_domain::Actor::Human, BACKFILL, input.clone(), false)
            .await
        {
            Err(CommandError::NeedsConfirmation { preview }) => {
                assert!(
                    preview.summary.contains("outside oxplow"),
                    "{}",
                    preview.summary
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(title(&fx).await, before, "asking ran nothing");

        // An agent's run is not asked.
        let ran = svc
            .commands
            .run(&agent, BACKFILL, input.clone(), false)
            .await
            .unwrap()
            .result;
        assert_eq!(
            ran,
            json!({ "effect": "acme/mark-done", "planned": 3, "ran": 3, "skipped": 0, "proposed": 0, "failed": 0, "remaining": 0 })
        );
        assert_eq!(title(&fx).await, format!("{before} (done) (done) (done)"));
        assert_eq!(
            rows(
                svc,
                "SELECT event_seq, attempt, origin, outcome FROM v_effect_run WHERE effect LIKE 'acme/%' ORDER BY event_seq"
            )
            .await,
            json!(past
                .iter()
                .map(|e| json!([e.seq, 1, "backfill", "ok"]))
                .collect::<Vec<_>>())
        );
        assert_eq!(
            rows(svc, "SELECT DISTINCT json_extract(payload, '$.origin') FROM v_event WHERE type = 'effect.result' AND json_extract(payload, '$.effect') LIKE 'acme/%'").await,
            json!([["backfill"]])
        );
        // Nothing left, and the live consumer doesn't react to them again.
        let again = run_as_person(svc, BACKFILL, input.clone()).await.unwrap();
        assert_eq!(
            (again["planned"].clone(), again["ran"].clone()),
            (json!(0), json!(0))
        );
        for ev in &past {
            consumer.handle(ev).await.unwrap();
        }
        assert_eq!(title(&fx).await, format!("{before} (done) (done) (done)"));
    }

    /// P9.D5: a backfill is bounded — by the range a person gives, and by
    /// a batch a run (the rest is `remaining`, for another run).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_keeps_to_its_range_and_its_batch() {
        use crate::commands::effect::{backfill, Range, BACKFILL, BACKFILL_PLAN};
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        extension(svc, MARK_DONE, &[("mark.star", MARK)]).await;
        register(svc);
        let mut past = Vec::new();
        for _ in 0..3 {
            past.push(log(svc, settled(&fx, "taken")).await);
        }
        start(svc).await;
        let planned = |input: Value| async move {
            run_as_person(svc, BACKFILL_PLAN, input).await.unwrap()["planned"].clone()
        };
        assert_eq!(
            planned(json!({ "effect": "acme/mark-done", "from_seq": past[1].seq })).await,
            json!(2)
        );
        assert_eq!(
            planned(json!({ "effect": "acme/mark-done", "to_seq": past[0].seq })).await,
            json!(1)
        );
        assert_eq!(
            planned(json!({ "effect": "acme/mark-done", "since": "2999-01-01T00:00:00Z" })).await,
            json!(0)
        );
        // One way to say where it starts.
        let both = run_as_person(
            svc,
            BACKFILL,
            json!({ "effect": "acme/mark-done", "from_seq": 1, "since": "2020-01-01T00:00:00Z" }),
        )
        .await
        .unwrap_err();
        assert!(both.to_string().contains("`from_seq` or `since`"), "{both}");

        // Two a run: the third waits for the next.
        let (ext, decl) = find_effect(svc, "acme/mark-done").unwrap();
        let first = backfill(svc, &ext, &decl, &Range::default(), 2, None)
            .await
            .unwrap();
        assert_eq!((first.planned, first.ran, first.remaining), (3, 2, 1));
        let second = backfill(svc, &ext, &decl, &Range::default(), 2, None)
            .await
            .unwrap();
        assert_eq!((second.planned, second.ran, second.remaining), (1, 1, 0));
    }

    /// P9.D5: a backfill runs the effect as it is now, under the same
    /// health: it needs the effect enabled, and three
    /// failures in a row stop it — and disable the effect, as live.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_backfill_stops_when_the_effect_is_disabled() {
        use crate::commands::effect::BACKFILL;
        let fx = crate::test_fixtures::services_with_thread().await;
        let svc = &fx.svc;
        let broken = "def transform(x):\n    return 1 // 0\n";
        extension(svc, MARK_DONE, &[("mark.star", broken)]).await;
        register(svc);
        for _ in 0..5 {
            log(svc, settled(&fx, "taken")).await;
        }
        let input = json!({ "effect": "acme/mark-done" });
        start(svc).await;
        let out = run_as_person(svc, BACKFILL, input.clone()).await.unwrap();
        assert_eq!(
            (
                out["planned"].clone(),
                out["failed"].clone(),
                out["remaining"].clone()
            ),
            (json!(5), json!(3), json!(2))
        );
        assert!(
            out["stopped"].as_str().unwrap().contains("disabled"),
            "{out}"
        );
        let disabled = run_as_person(svc, BACKFILL, input).await.unwrap_err();
        assert!(disabled.to_string().contains("is disabled"), "{disabled}");
    }
}
