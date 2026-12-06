//! Proposals (`.context/commands.md` "Proposals"): an agent's or an effect's
//! run that needs a person's confirmation is kept for one — dry-run, kept,
//! then approved (run as the person) or declined.

use super::*;
use oxplow_domain::run::{Mode, RunContext};

impl CommandBus {
    /// A run that needs a confirmation it doesn't have. A person (or the
    /// system) is asked: `NeedsConfirmation`. An agent's or an effect's run
    /// (`Actor::proposes`) is kept for a person instead: dry-run (a `Tx` handler, confirmed, in a rolled-back
    /// transaction — what it would have done; an `External` one never
    /// runs), then the proposal and `command.proposed` in one transaction,
    /// and `Proposed`. A dry run that fails is the run's failure, recorded
    /// like one. No command run row for a proposal: nothing ran.
    pub(super) async fn unconfirmed(
        &self,
        run_ctx: &RunContext,
        origin: RunOrigin,
        run: Prepared<'_>,
        input: Value,
        mut preview: Preview,
        gates: Gates,
    ) -> CommandError {
        let Prepared { command, resolved } = run;
        let actor = run_ctx.actor();
        let private_configuration = run_ctx.trace().summary().contains_key("config.secret");
        if private_configuration {
            preview.input = serde_json::json!({"redacted": true});
            preview.details.clear();
        }
        if !actor.proposes() {
            return CommandError::NeedsConfirmation {
                preview: Box::new(preview),
            };
        }
        // A proposal is a plain call (an effect's included); an undo kept
        // as one would lose the row it undoes (an approval is a person's,
        // so never here).
        if !matches!(origin, RunOrigin::Call | RunOrigin::Effect(..)) {
            return CommandError::Denied {
                reason: format!(
                    "`{}` needs a person's confirmation; ask them to undo it",
                    command.spec.id
                ),
            };
        }
        let spec = &command.spec;
        // Proposals retain replayable inputs in a published read dataset.
        // An operation's private fields must never enter that storage. A
        // direct confirmed human invocation can use the ordinary redacted
        // command run path; unattended callers cannot retain a payload for approval.
        if private_configuration
            || spec
                .unrecorded
                .iter()
                .any(|field| field == "*" || input.get(field).is_some())
        {
            let error = CommandError::Denied {
                reason: "private command input requires a direct confirmed invocation".into(),
            };
            self.record_unapplied(
                run_ctx,
                spec,
                &input,
                Outcome::Denied,
                Some(error.to_string()),
            )
            .await;
            return error;
        }
        let dry_run = match resolved {
            Resolved::Tx(handler) => {
                match self.dry_run(handler.clone(), run_ctx, &input, gates).await {
                    Ok(result) => Some(result),
                    Err(err) => {
                        let recorded = match err {
                            CommandError::Denied { .. } => Outcome::Denied,
                            _ => Outcome::Error,
                        };
                        self.record_unapplied(
                            run_ctx,
                            spec,
                            &input,
                            recorded,
                            Some(err.to_string()),
                        )
                        .await;
                        return err;
                    }
                }
            }
            // Nothing outside the transaction runs before a person decides.
            Resolved::External(_) | Resolved::Steps(_) => None,
        };
        // A finisher or transactional read can discover sensitive data only
        // during rehearsal. Such a proposal cannot safely retain a replay or
        // its debug result; require a direct confirmed invocation instead.
        if run_ctx.trace().summary().contains_key("config.secret") {
            let error = CommandError::Denied {
                reason: "private configuration requires a direct confirmed invocation".into(),
            };
            self.record_unapplied(
                run_ctx,
                spec,
                &input,
                Outcome::Denied,
                Some(error.to_string()),
            )
            .await;
            return error;
        }
        let row = NewProposal {
            command: spec.id.clone(),
            input,
            actor_kind: actor.kind(),
            actor_id: actor.id(),
            thread_id: actor.thread_id(),
            stream_id: actor.anchors().stream_id,
            preview: serde_json::to_value(&preview).expect("a preview serializes"),
            dry_run,
            events: match &origin {
                RunOrigin::Effect(key, _, _, events) if !events.is_empty() => {
                    Some(serde_json::json!({ "cause": key.event_id, "events": **events }))
                }
                _ => None,
            },
        };
        let (actor_c, vocabulary, destructive) = (
            actor.clone(),
            self.log.vocabulary().clone(),
            preview.destructive,
        );
        let effect = match &origin {
            RunOrigin::Effect(key, _, run, _) => Some((key.clone(), run.clone())),
            _ => None,
        };
        let stored = self
            .db
            .transaction(move |tx| {
                let inserted = proposal_store::insert_tx(tx, &row)?;
                let supersedes = inserted.superseded.clone();
                let proposed = Envelope::typed::<CommandProposed>(
                    actor_c.source(),
                    &CommandProposedV4 {
                        proposal: inserted.id,
                        command: row.command.clone(),
                        actor_kind: actor_c.kind().try_into()?,
                        actor_id: actor_c.id(),
                        destructive,
                        supersedes: supersedes.clone(),
                    },
                )
                .with_anchors(actor_c.anchors())
                .with_subject([proposal_uri(inserted.id), command_uri(&row.command)]);
                append_tx(tx, &vocabulary.current(), &proposed)?;
                // An effect's reaction ends here: a person decides the rest.
                if let Some((key, run)) = &effect {
                    crate::effects::finished_tx(
                        tx,
                        &vocabulary.current(),
                        key,
                        &oxplow_db::effect_run_store::Finished {
                            outcome: oxplow_domain::run::Outcome::Skipped,
                            reason: None,
                            command_run_id: None,
                            proposal_id: Some(inserted.id),
                        },
                        Some(run),
                        Some(proposed.id.clone()),
                        false,
                    )?;
                }
                Ok((inserted.id, supersedes))
            })
            .await;
        match stored {
            Ok((id, supersedes)) => {
                self.pump.wake();
                CommandError::Proposed {
                    proposal: id,
                    preview: Box::new(preview),
                    supersedes,
                }
            }
            Err(e) => CommandError::from(e),
        }
    }

    /// A `Tx` handler's result, run confirmed in a transaction that is
    /// rolled back: what it would do now. Its events and `after_commit`
    /// are dropped with it.
    pub(super) async fn dry_run(
        &self,
        handler: Arc<TxHandler>,
        parent: &RunContext,
        input: &Value,
        gates: Gates,
    ) -> Result<Value, CommandError> {
        let (run, input) = (parent.child(None, Mode::Transactional), input.clone());
        let observed = run.clone();
        let vocabulary = self.log.vocabulary().clone();
        let answer = self
            .db
            .rehearse_or(move |tx| {
                let trace = oxplow_domain::scope::ScopeTrace::default();
                let ctx = TxCtx {
                    conn: tx,
                    run: &run,
                    events: oxplow_db::EventCtx {
                        vocabulary: &vocabulary.current(),
                        source: run.actor().source(),
                        cause: None,
                    },
                    confirmed: true,
                    may_write: gates.may_write,
                    depth: 0,
                    trace: &trace,
                };
                let answer = handler(&ctx, input.clone());
                run.trace().add(&trace.summary());
                match answer {
                    Ok(out) => Ok(out.result),
                    Err(CommandError::Busy { message }) => {
                        Err(TxError::Storage(oxplow_domain::DomainError::Busy(message)))
                    }
                    Err(err) => Err(TxError::Aborted(err)),
                }
            })
            .await
            .map_err(command_error);
        parent.trace().add(&observed.trace().summary());
        answer
    }

    /// A person approves proposal `id`: its command runs as them,
    /// confirmed, through the whole pipeline, and the proposal is marked
    /// approved with the run's command run row (and `command.approved` logged) in
    /// the run's own transaction. A run that fails leaves it pending.
    /// Approving is a person's only.
    pub async fn approve(&self, actor: &Actor, id: i64) -> Result<CommandOutcome, CommandError> {
        self.approve_in(&RunContext::core(actor.clone(), Mode::External), id)
            .await
    }

    /// [`Self::approve`] as `run`'s actor and caller: the approved run keeps
    /// the device the person approved from.
    pub async fn approve_in(
        &self,
        run: &RunContext,
        id: i64,
    ) -> Result<CommandOutcome, CommandError> {
        let proposal = self.pending_proposal(run.actor(), id).await?;
        if let Some(kept) = &proposal.events {
            return self.approve_effect(run, id, &proposal, kept).await;
        }
        self.run_inner(
            run,
            &proposal.command,
            proposal.input,
            true,
            RunOrigin::Approval(id),
        )
        .await
    }

    /// Approving an effect's proposal: its sequence runs with the events the
    /// effect composed, which were kept with the proposal (a sequence's own
    /// input carries none), caused by the event that triggered it.
    async fn approve_effect(
        &self,
        run: &RunContext,
        id: i64,
        proposal: &oxplow_db::Proposal,
        kept: &Value,
    ) -> Result<CommandOutcome, CommandError> {
        let corrupt = |what: &str| CommandError::Failed {
            message: format!(
                "the events kept with {} are unreadable: {what}",
                proposal_uri(id)
            ),
        };
        let events: Vec<oxplow_domain::Envelope> =
            serde_json::from_value(kept.get("events").cloned().unwrap_or_default())
                .map_err(|e| corrupt(&e.to_string()))?;
        let run = match kept.get("cause").and_then(Value::as_str) {
            Some(cause) => run
                .clone()
                .caused_by(oxplow_domain::EventId(cause.to_string())),
            None => run.clone(),
        };
        let sequence = self
            .command(&proposal.command)
            .ok_or_else(|| CommandError::Unknown {
                name: proposal.command.clone(),
            })?;
        let command = super::compose::sequence_with_events(&sequence, events)?;
        self.run_prepared(
            &run,
            Arc::new(command),
            proposal.input.clone(),
            true,
            RunOrigin::Approval(id),
        )
        .await
    }

    /// A person declines proposal `id`: the decision and
    /// `command.declined`, nothing run. A person's only.
    pub async fn decline(&self, actor: &Actor, id: i64) -> Result<(), CommandError> {
        self.pending_proposal(actor, id).await?;
        let (actor_c, vocabulary) = (actor.clone(), self.log.vocabulary().clone());
        self.db
            .transaction(move |tx| {
                let declined = proposal_store::decline_tx(tx, id)?;
                let event = Envelope::typed::<CommandDeclined>(
                    actor_c.source(),
                    &CommandDeclinedV2 {
                        proposal: id,
                        command: declined.command.clone(),
                    },
                )
                .with_subject([proposal_uri(id), command_uri(&declined.command)]);
                append_tx(tx, &vocabulary.current(), &event)?;
                Ok(())
            })
            .await?;
        self.pump.wake();
        Ok(())
    }

    /// Proposal `id`, when `actor` is a person and it still waits.
    pub(super) async fn pending_proposal(
        &self,
        actor: &Actor,
        id: i64,
    ) -> Result<oxplow_db::Proposal, CommandError> {
        if !matches!(actor, Actor::Human) {
            return Err(CommandError::Denied {
                reason: "only a person approves or declines a proposal".into(),
            });
        }
        let proposal = self
            .proposals
            .get(id)
            .await?
            .ok_or_else(|| CommandError::Invalid {
                field: Some("/proposal".into()),
                message: format!("{} does not exist", proposal_uri(id)),
            })?;
        if proposal.decision != ProposalDecision::Pending {
            return Err(CommandError::Invalid {
                field: Some("/proposal".into()),
                message: format!(
                    "{} is already {}",
                    proposal_uri(id),
                    proposal.decision.as_str()
                ),
            });
        }
        Ok(proposal)
    }
}

/// `command.approved` for proposal `id`, caused by the approving run.
pub(super) fn log_approved_tx(
    tx: &rusqlite::Connection,
    vocabulary: &oxplow_domain::vocabulary::Vocabulary,
    actor: &Actor,
    spec: &CommandSpec,
    id: i64,
    recorded: &Recorded,
) -> Result<(), oxplow_domain::DomainError> {
    let approved = Envelope::typed::<CommandApproved>(
        actor.source(),
        &CommandApprovedV3 {
            proposal: id,
            command: spec.id.clone(),
            command_run_id: recorded.command_run_id,
        },
    )
    .with_subject([proposal_uri(id), command_uri(&spec.id)])
    .with_cause(recorded.event_id.clone());
    append_tx(tx, vocabulary, &approved)?;
    Ok(())
}

#[cfg(test)]
mod secret_tests {
    use super::*;
    use crate::commands::compose::{Compose, Composition, Finished};

    /// A secret first read by a finisher during rehearsal must not become a
    /// stored proposal's debug result, even though routing was public.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_secret_read_during_rehearsal_cannot_be_saved_as_a_proposal() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let mut leaf = super::super::compose::sequence_spec();
        leaf.id = "oxplow.secret_test.rehearse_leaf".into();
        leaf.atomicity = oxplow_domain::Atomicity::Tx;
        leaf.confirm = oxplow_domain::Confirm::Always;
        leaf.input_schema = serde_json::json!({"type":"object"});
        fx.svc
            .commands
            .register(
                Command::new(
                    leaf,
                    Handler::Tx(Arc::new(|_, _| Ok(HandlerOutput::default()))),
                )
                .unwrap(),
            )
            .unwrap();
        let mut composed = super::super::compose::sequence_spec();
        composed.id = "oxplow.secret_test.rehearse".into();
        composed.input_schema = serde_json::json!({"type":"object"});
        let composer = Arc::new(
            |_: &super::super::compose::Composing<'_>, _: &RunContext, _: &Value| {
                Ok(Composition {
                    calls: vec![CommandCall {
                        name: "oxplow.secret_test.rehearse_leaf".into(),
                        input: serde_json::json!({}),
                    }],
                    ..Default::default()
                })
            },
        );
        let finisher: Arc<super::super::compose::Finisher> = Arc::new(|_, run, _, _| {
            run.trace().count("config.secret");
            Ok(Finished {
                result: Some(serde_json::json!("rehearsal-secret-marker")),
                inverse: None,
            })
        });
        fx.svc
            .commands
            .register(
                Command::new(
                    composed,
                    Compose::handler_finishing(composer, Some(finisher)),
                )
                .unwrap(),
            )
            .unwrap();
        // Agents deliberately bypass command confirmations; an effect is
        // unattended work whose Confirm::Always call enters proposal rehearsal.
        let actor = Actor::Effect {
            effect: "test/secret-rehearsal".into(),
            thread_id: Some(fx.thread),
            stream_id: None,
        };
        let error = fx
            .svc
            .commands
            .run(
                &actor,
                "oxplow.secret_test.rehearse",
                serde_json::json!({}),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, CommandError::Denied {ref reason} if reason.contains("private configuration")),
            "{error:?}"
        );
        let proposals = oxplow_db::SqliteProposalStore::new(fx.svc.db.clone())
            .list_pending()
            .await
            .unwrap();
        assert!(proposals.is_empty());
        let command_runs = oxplow_db::SqliteCommandRunStore::new(fx.svc.db.clone())
            .list_recent(100)
            .await
            .unwrap();
        assert!(!format!("{command_runs:?}").contains("rehearsal-secret-marker"));
    }
}
