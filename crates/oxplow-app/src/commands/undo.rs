//! Undo (`.context/commands.md` "The pipeline"): the inverse an recorded run
//! recorded, run through the same pipeline; the row is claimed with it so
//! two undos — or two approvals — can't both apply.

use super::*;
use oxplow_domain::run::{Mode, RunContext};

impl CommandBus {
    /// Apply the inverse recorded for `command_run_id`, as `actor`, through the
    /// normal pipeline (policy, confirmation and command run included). The
    /// original row is marked `undone_by` the new run.
    pub async fn undo(
        &self,
        actor: &Actor,
        command_run_id: i64,
        confirmed: bool,
    ) -> Result<CommandOutcome, CommandError> {
        self.undo_in(
            &RunContext::core(actor.clone(), Mode::External),
            command_run_id,
            confirmed,
        )
        .await
    }

    /// [`Self::undo`] as `run`'s actor and caller (a person's request from a
    /// device): the undo's command run keeps the device it was asked from.
    pub async fn undo_in(
        &self,
        run: &RunContext,
        command_run_id: i64,
        confirmed: bool,
    ) -> Result<CommandOutcome, CommandError> {
        let row = self
            .command_runs
            .get(command_run_id)
            .await?
            .ok_or_else(|| CommandError::Failed {
                message: format!("command run {command_run_id} not found"),
            })?;
        let inverse = undoable(&row)?;
        self.run_inner(
            &run.clone().replaying_inverse(),
            &inverse.name,
            inverse.input.clone(),
            confirmed,
            RunOrigin::Undo(command_run_id),
        )
        .await
    }

    /// Before an `External` run with an origin: mark the command run as
    /// being undone (`undone_by = UNDO_PENDING`), or the proposal as being
    /// approved (approved, no command run yet). Fails when it's already
    /// undone or decided, or being so.
    pub(super) async fn claim(&self, origin: &RunOrigin) -> Result<(), CommandError> {
        match origin {
            RunOrigin::Call => Ok(()),
            RunOrigin::Undo(command_run_id) => {
                let command_run_id = *command_run_id;
                self.db
                    .transaction(move |tx| mark_undone_tx(tx, command_run_id, UNDO_PENDING))
                    .await
                    .map_err(|e| lost_race(origin, e).unwrap_or_else(CommandError::from))
            }
            RunOrigin::Approval(id) => {
                let id = *id;
                self.db
                    .transaction(move |tx| proposal_store::claim_tx(tx, id))
                    .await
                    .map_err(|e| lost_race(origin, e).unwrap_or_else(CommandError::from))
            }
            // A step will leave the transaction: claim the reaction first,
            // so a redelivery finds it — keeping what it composed when it
            // may be sent again by itself.
            RunOrigin::Effect(key, resend, run, _) => {
                let (key, resend, run) = (key.clone(), resend.clone(), run.clone());
                self.db
                    .transaction(move |tx| {
                        oxplow_db::effect_run_store::claim_tx(tx, &key, &run, resend.as_deref())
                    })
                    .await
                    .map_err(|e| lost_race(origin, e).unwrap_or_else(CommandError::from))
            }
        }
    }

    /// Let go of every claim: at a start no run is in flight, so a row still
    /// marked as being undone, or a proposal approved with no run, was cut
    /// off by a crash (or a dropped future) and is undoable or pending again.
    pub async fn release_stale_claims(&self) {
        let released = self
            .db
            .transaction(|tx| {
                let storage =
                    |e: rusqlite::Error| oxplow_domain::DomainError::Storage(e.to_string());
                tx.execute(
                    "UPDATE command_run SET undone_by = NULL WHERE undone_by = ?1",
                    [UNDO_PENDING],
                )
                .map_err(storage)?;
                tx.execute(
                    "UPDATE command_proposal SET decision = 'pending', decided_at = NULL
                      WHERE decision = 'approved' AND command_run_id IS NULL AND unrecorded = 0",
                    [],
                )
                .map_err(storage)?;
                Ok(())
            })
            .await;
        if let Err(e) = released {
            tracing::error!(error = %e, "releasing stale claims failed");
        }
    }

    /// The `External` run failed: the row is undoable again, the proposal
    /// pending again.
    pub(super) async fn release(&self, origin: &RunOrigin) {
        release_claim(&self.db, origin).await;
    }
}

/// [`CommandBus::release`] over the database alone, so a guard can run it
/// when the run's future is dropped.
pub(super) async fn release_claim(db: &oxplow_db::Database, origin: &RunOrigin) {
    let released = match *origin {
        // A claimed reaction stays `started`: the effect's runner
        // records it failed (`effect_triggers::run_reaction`), never
        // runs it again — and one cut off before that is recorded at
        // the next start (a person's retry or backfill) or by the
        // pump's redelivery (a live one).
        RunOrigin::Call | RunOrigin::Effect(..) => return,
        RunOrigin::Undo(command_run_id) => {
            db.transaction(move |tx| {
                tx.execute(
                    "UPDATE command_run SET undone_by = NULL
                      WHERE id = ?1 AND undone_by = ?2",
                    rusqlite::params![command_run_id, UNDO_PENDING],
                )
                .map(|_| ())
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
            })
            .await
        }
        RunOrigin::Approval(id) => {
            db.transaction(move |tx| proposal_store::release_claim_tx(tx, id))
                .await
        }
    };
    if let Err(e) = released {
        tracing::error!(?origin, error = %e, "releasing a claim failed");
    }
}

/// `undone_by` of a row whose External undo ran but could not be recorded:
/// undone, by a run nobody can name.
pub(super) const UNDO_UNRECORDED: i64 = -1;

/// The claim's handler ran but recording it failed: the claim is spent, so
/// the sweep at a start leaves it (releasing it would run the handler again).
pub(super) async fn spend_claim(db: &oxplow_db::Database, origin: &RunOrigin) {
    let spent = match *origin {
        RunOrigin::Call | RunOrigin::Effect(..) => return,
        RunOrigin::Undo(command_run_id) => {
            db.transaction(move |tx| {
                tx.execute(
                    "UPDATE command_run SET undone_by = ?3 WHERE id = ?1 AND undone_by = ?2",
                    rusqlite::params![command_run_id, UNDO_PENDING, UNDO_UNRECORDED],
                )
                .map(|_| ())
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
            })
            .await
        }
        RunOrigin::Approval(id) => {
            db.transaction(move |tx| {
                tx.execute(
                    "UPDATE command_proposal SET unrecorded = 1 WHERE id = ?1",
                    [id],
                )
                .map(|_| ())
                .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
            })
            .await
        }
    };
    if let Err(e) = spent {
        tracing::error!(?origin, error = %e, "marking a claim as run failed");
    }
}

/// Holds an undo's or an approval's claim while its External handler runs:
/// dropped armed (the run's future was cancelled), it lets the claim go.
pub(super) struct ClaimGuard {
    db: oxplow_db::Database,
    origin: Option<RunOrigin>,
}

impl ClaimGuard {
    pub(super) fn new(db: oxplow_db::Database, origin: RunOrigin) -> Self {
        Self {
            db,
            origin: Some(origin),
        }
    }

    /// The claim ended some other way (finished or released): nothing to let go.
    pub(super) fn disarm(&mut self) {
        self.origin = None;
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if let (Some(origin), Ok(runtime)) =
            (self.origin.take(), tokio::runtime::Handle::try_current())
        {
            let db = self.db.clone();
            runtime.spawn(async move { release_claim(&db, &origin).await });
        }
    }
}

/// Marking an undo or an approval failed with `e`: when the row was
/// undone, or the proposal decided, by a concurrent run (an `Invariant` /
/// `Invalid` from the store), the `Invalid` this run answers — not a failed
/// run, so it is never recorded; anything else (storage) passes through.
pub(super) fn lost_race(
    origin: &RunOrigin,
    e: oxplow_domain::DomainError,
) -> Result<CommandError, oxplow_domain::DomainError> {
    use oxplow_domain::DomainError as D;
    if !matches!(e, D::Invariant(_) | D::Invalid(_)) {
        return Err(e);
    }
    let message = match origin {
        RunOrigin::Undo(command_run_id) => {
            format!("command run {command_run_id} was already undone")
        }
        RunOrigin::Approval(id) => format!(
            "{} was already decided",
            oxplow_domain::uri::build::proposal_uri(*id)
        ),
        RunOrigin::Effect(key, _, _, _) => format!(
            "effect `{}` {} {}",
            key.effect,
            crate::effects::ALREADY_REACTED,
            key.event_id
        ),
        RunOrigin::Call => return Err(e),
    };
    Ok(CommandError::Invalid {
        field: None,
        message,
    })
}

/// `undone_by` while an `External` undo is running (command run IDs start at 1).
pub(super) const UNDO_PENDING: i64 = 0;

/// Replace a pending undo claim with the inverse command's run ID.
pub(super) fn finish_undo_claim_tx(
    tx: &rusqlite::Connection,
    original: i64,
    done_by: i64,
) -> Result<(), oxplow_domain::DomainError> {
    tx.execute(
        "UPDATE command_run SET undone_by = ?2 WHERE id = ?1 AND undone_by = ?3",
        rusqlite::params![original, done_by, UNDO_PENDING],
    )
    .map(|_| ())
    .map_err(|e| oxplow_domain::DomainError::Storage(e.to_string()))
}

/// The inverse of an recorded run, if it can still be applied.
pub(super) fn undoable(row: &CommandRun) -> Result<CommandCall, CommandError> {
    if row.outcome != Outcome::Ok {
        return Err(CommandError::Failed {
            message: format!("command run {} did not complete; nothing to undo", row.id),
        });
    }
    if let Some(by) = row.undone_by {
        return Err(CommandError::Invalid {
            field: None,
            message: format!("command run {} was already undone by {by}", row.id),
        });
    }
    row.inverse.clone().ok_or_else(|| CommandError::Failed {
        message: format!("`{}` (command run {}) is not undoable", row.command, row.id),
    })
}
