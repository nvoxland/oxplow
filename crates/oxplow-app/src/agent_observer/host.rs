//! What an observed session asks of the rest of oxplow: the policy, the
//! context to inject, and the same recording a terminal agent's hooks get.
//! [`ObserverHost`] is the seam (tests use a recording double);
//! [`ServicesObserverHost`] is the real one, routing through `AgentPolicy`,
//! `AgentContext` and hook ingest so an observed turn lands in the same
//! tables as a hooked one.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use oxplow_domain::{AgentStatusState, HookKind, StreamId, ThreadId};
use oxplow_runtime::policy::PolicyDecision;
use tracing::warn;

use oxplow_domain::agent::observe::Prompt;
use oxplow_domain::agent::tool::ToolUse;
use oxplow_domain::hook::TurnRun;

use super::conn::TurnTokens;
use crate::agent_context::PendingContext;
use crate::hook_ingest::HookEnvelope;
use crate::Services;

#[async_trait]
pub trait ObserverHost: Send + Sync + 'static {
    /// May the thread run this tool call? Logged as the call's PreToolUse;
    /// `content` is its input as the agent sent it (`mapping::content`).
    async fn check_tool(
        &self,
        thread: &ThreadId,
        session_id: &str,
        tool: &ToolUse,
        content: &serde_json::Value,
    ) -> PolicyDecision;
    /// A session is up (new or loaded): remember it for the next resume.
    async fn session_started(&self, thread: &ThreadId, session_id: &str) -> Result<(), String>;
    #[cfg(unix)]
    async fn check_resume(&self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }
    /// Context to attach to the person's next prompt, built and not yet
    /// taken: the host commits it ([`Self::context_delivered`]) once the
    /// agent has it.
    async fn prompt_context(&self, thread: &ThreadId, session_id: &str) -> Option<PendingContext>;
    /// The agent has the context [`Self::prompt_context`] built: record it
    /// as sent.
    async fn context_delivered(&self, context: PendingContext);
    /// A signal that bumps whenever what [`Self::prompt_context`] would
    /// say may have changed (an item in the thread's basket, an agent arriving in
    /// its worktree, a recorded decision); `None` for a host that has no
    /// such events.
    fn context_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
    /// The person's prompt: it opens a turn (`harness_turn`: the agent's own
    /// id for it, when it said first), or lands in the one that runs.
    async fn prompted(
        &self,
        thread: &ThreadId,
        session_id: &str,
        prompt: &str,
        harness_turn: Option<&str>,
    );
    /// The agent named the turn in flight (after it opened): keep its id.
    async fn turn_identified(&self, _thread: &ThreadId, _session_id: &str, _harness_turn: &str) {}
    /// A tool call began (its request): recorded open until it finishes.
    async fn tool_started(&self, _thread: &ThreadId, _session_id: &str, _tool: &ToolUse) {}
    /// A tool call finished: record it. What it leaves for the agent
    /// (nudges) waits in the store for the next prompt's context.
    async fn tool_finished(
        &self,
        thread: &ThreadId,
        session_id: &str,
        tool: &ToolUse,
        content: &serde_json::Value,
    );
    /// The turn ended: record it, with its final answer and the counts,
    /// model and effort the agent reported.
    async fn turn_ended(
        &self,
        thread: &ThreadId,
        session_id: &str,
        answer: Option<&str>,
        tokens: Option<&TurnTokens>,
        run: Option<&TurnRun>,
    );
    /// The agent named the conversation.
    async fn named(&self, thread: &ThreadId, session_id: &str, title: &str);
    /// The agent summarized its context to make room.
    async fn compacted(&self, thread: &ThreadId, session_id: &str);
    /// The agent waits (or no longer waits) on the person in its own UI.
    async fn awaiting_user(&self, thread: &ThreadId, question: Option<String>);
    /// A child agent of the session started or finished. Recorded; oxplow
    /// never drives the child.
    async fn subagent(
        &self,
        thread: &ThreadId,
        session_id: &str,
        change: &super::conn::SubagentChange,
        id: &str,
        kind: Option<&str>,
        spawned_in: Option<&str>,
    );
    /// The agent went away mid-session.
    async fn interrupted(&self, thread: &ThreadId);
    /// The agent did something (stall-watch liveness).
    fn activity(&self, thread: &ThreadId);
}

/// The real host. Holds `Services` weakly: sessions live inside
/// `Services.chat`, so a strong reference would be a cycle.
pub struct ServicesObserverHost {
    svc: Weak<Services>,
    stream_id: Option<StreamId>,
    /// The agent session it hosts.
    session: oxplow_domain::AgentSessionId,
    /// The thread status a wait interrupted (an approval in the agent's
    /// UI), restored when it clears (so a question the thread was waiting
    /// on survives one).
    before_card: parking_lot::Mutex<Option<(AgentStatusState, Option<String>)>>,
}

impl ServicesObserverHost {
    /// The host of agent session `session` (in stream `stream_id`): every
    /// envelope and status it records names that session.
    pub fn new(
        svc: &Arc<Services>,
        stream_id: Option<StreamId>,
        session: oxplow_domain::AgentSessionId,
    ) -> Self {
        Self {
            svc: Arc::downgrade(svc),
            stream_id,
            session,
            before_card: parking_lot::Mutex::new(None),
        }
    }

    fn envelope(
        &self,
        kind: HookKind,
        thread: &ThreadId,
        session_id: &str,
        payload: serde_json::Value,
        prompt: Option<String>,
    ) -> HookEnvelope {
        HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind,
            thread_id: Some(*thread),
            stream_id: self.stream_id,
            agent_session_id: Some(self.session),
            session_id: Some(session_id.to_string()),
            payload_json: payload.to_string(),
            prompt: prompt.map(Prompt::from),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        }
    }

    /// The hosted session's harness (its registry key).
    async fn harness(&self, svc: &Services) -> Option<String> {
        use oxplow_domain::stores::AgentSessionStore as _;
        svc.agent_session_store
            .get(&self.session)
            .await
            .ok()
            .flatten()
            .map(|session| session.harness)
    }

    async fn ingest(&self, svc: &Services, env: HookEnvelope) {
        if let Err(err) = svc.hook_ingest.ingest(env).await {
            warn!(?err, "chat: hook ingest failed");
        }
    }
}

#[async_trait]
impl ObserverHost for ServicesObserverHost {
    async fn check_tool(
        &self,
        thread: &ThreadId,
        session_id: &str,
        tool: &ToolUse,
        content: &serde_json::Value,
    ) -> PolicyDecision {
        let Some(svc) = self.svc.upgrade() else {
            return PolicyDecision::Allow;
        };
        let decision = svc
            .agent_policy
            .check_tool(&svc, thread, &crate::agent_policy::intent_of(tool))
            .await;
        let mut env = self.envelope(
            HookKind::PreToolUse,
            thread,
            session_id,
            content.clone(),
            None,
        );
        env.tool = Some(tool.clone());
        env.decision = Some(crate::hook_ingest::ToolDecision {
            allowed: matches!(decision, PolicyDecision::Allow),
            reason: match &decision {
                PolicyDecision::Deny { reason, .. } => Some(reason.clone()),
                PolicyDecision::Allow => None,
            },
        });
        self.ingest(&svc, env).await;
        decision
    }

    async fn session_started(&self, thread: &ThreadId, session_id: &str) -> Result<(), String> {
        let Some(svc) = self.svc.upgrade() else {
            return Err("the project is closing".into());
        };
        let env = self.envelope(
            HookKind::SessionStart,
            thread,
            session_id,
            serde_json::json!({ "session_id": session_id }),
            None,
        );
        // The ingest tracks the session (resume id, `agent.session.started`).
        svc.hook_ingest
            .ingest(env)
            .await
            .map_err(|err| err.to_string())?;
        *self.before_card.lock() = None;
        svc.agent_context.reset_session(Some(session_id));
        Ok(())
    }

    #[cfg(unix)]
    async fn check_resume(&self, session_id: &str) -> Result<(), String> {
        use oxplow_db::agent_session_store::{check_binding_tx, get_tx};
        let svc = self.svc.upgrade().ok_or("the project is closing")?;
        let (slot, native) = (self.session, session_id.to_string());
        svc.db
            .read(move |tx| {
                let session = get_tx(tx, slot)?.ok_or(oxplow_domain::DomainError::NotFound)?;
                check_binding_tx(tx, &session, &native)
            })
            .await
            .map_err(|err| err.message())
    }

    async fn prompt_context(&self, thread: &ThreadId, session_id: &str) -> Option<PendingContext> {
        let svc = self.svc.upgrade()?;
        let harness = self.harness(&svc).await;
        svc.agent_context
            .build_context(
                &svc,
                thread,
                Some(session_id),
                Some(self.session),
                harness.as_deref(),
            )
            .await
    }

    async fn context_delivered(&self, context: PendingContext) {
        if let Some(svc) = self.svc.upgrade() {
            svc.agent_context.commit(&svc, context).await;
        }
    }

    fn context_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        Some(self.svc.upgrade()?.context_changes.subscribe())
    }

    async fn prompted(
        &self,
        thread: &ThreadId,
        session_id: &str,
        prompt: &str,
        harness_turn: Option<&str>,
    ) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        let mut env = self.envelope(
            HookKind::UserPromptSubmit,
            thread,
            session_id,
            serde_json::json!({ "prompt": prompt, "session_id": session_id }),
            Some(prompt.to_string()),
        );
        env.harness_turn = harness_turn.map(str::to_string);
        self.ingest(&svc, env).await;
    }

    async fn turn_identified(&self, thread: &ThreadId, _session_id: &str, harness_turn: &str) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        if let Err(err) = svc
            .hook_ingest
            .identify_turn(*thread, self.session, harness_turn.to_string())
            .await
        {
            warn!(?err, "chat: naming the turn failed");
        }
    }

    async fn tool_started(&self, thread: &ThreadId, session_id: &str, tool: &ToolUse) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        let mut env = self.envelope(
            HookKind::PreToolUse,
            thread,
            session_id,
            serde_json::json!({ "session_id": session_id }),
            None,
        );
        env.tool = Some(tool.clone());
        self.ingest(&svc, env).await;
    }

    async fn tool_finished(
        &self,
        thread: &ThreadId,
        session_id: &str,
        tool: &ToolUse,
        content: &serde_json::Value,
    ) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        let mut env = self.envelope(
            HookKind::PostToolUse,
            thread,
            session_id,
            content.clone(),
            None,
        );
        env.tool = Some(tool.clone());
        self.ingest(&svc, env).await;
    }

    async fn turn_ended(
        &self,
        thread: &ThreadId,
        session_id: &str,
        answer: Option<&str>,
        tokens: Option<&TurnTokens>,
        run: Option<&TurnRun>,
    ) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        // The turn's own counts ride its `agent.turn.ended`; the
        // `token_usage.turns` reactor records them.
        let mut body = serde_json::json!({ "session_id": session_id });
        if let Some(t) = tokens {
            body[crate::hook_ingest::TURN_USAGE_KEY] = serde_json::json!({
                "input": t.input,
                "output": t.output,
                "cache_write": t.cache_write,
                "cache_read": t.cache_read,
            });
        }
        let mut env = self.envelope(HookKind::Stop, thread, session_id, body, None);
        env.turn_run = run.cloned();
        env.reading.final_message = answer.map(str::to_string);
        if let Err(err) = svc.hook_ingest.ingest(env).await {
            warn!(?err, "chat: hook ingest failed");
        }
    }

    async fn named(&self, _thread: &ThreadId, session_id: &str, title: &str) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        if let Err(err) = svc
            .hook_ingest
            .name_conversation(self.session, session_id.to_string(), title.to_string())
            .await
        {
            warn!(?err, "chat: naming the conversation failed");
        }
    }

    async fn subagent(
        &self,
        thread: &ThreadId,
        session_id: &str,
        change: &super::conn::SubagentChange,
        id: &str,
        kind: Option<&str>,
        spawned_in: Option<&str>,
    ) {
        use super::conn::SubagentChange;
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        let (hook, said) = match change {
            SubagentChange::Started => (HookKind::SubagentStart, None),
            SubagentChange::Finished(said) => (HookKind::SubagentStop, said.as_deref()),
        };
        let body = serde_json::json!({ "session_id": session_id, "agent_id": id });
        let mut env = self.envelope(hook, thread, session_id, body, None);
        env.reading.final_message = said.map(str::to_string);
        env.subagent = Some(oxplow_domain::agent::tool::Subagent {
            id: id.to_string(),
            kind: kind.map(str::to_string),
        });
        env.harness_turn = spawned_in.map(str::to_string);
        self.ingest(&svc, env).await;
    }

    async fn compacted(&self, thread: &ThreadId, session_id: &str) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        // What the agent was told went with the context: the next offer
        // carries the session context and the decisions again.
        svc.agent_context.reset_session(Some(session_id));
        let env = self.envelope(
            HookKind::PostCompact,
            thread,
            session_id,
            serde_json::json!({}),
            None,
        );
        self.ingest(&svc, env).await;
    }

    async fn awaiting_user(&self, thread: &ThreadId, question: Option<String>) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        use oxplow_domain::stores::AgentTurnStore as _;
        let session = Some(self.session);
        let (state, detail) = match question {
            Some(q) => {
                // Remember what the first wait interrupted.
                if self.before_card.lock().is_none() {
                    let now = svc
                        .agent_status_store
                        .get(thread, session)
                        .await
                        .ok()
                        .flatten()
                        .map(|s| (s.state, s.detail));
                    *self.before_card.lock() = now;
                }
                (AgentStatusState::AwaitingUser, Some(q))
            }
            None => {
                // Taken into a local: the guard mustn't live across an await.
                let before = self.before_card.lock().take();
                match before {
                    // The agent had parked on the person before the wait.
                    Some((AgentStatusState::AwaitingUser, detail)) => {
                        (AgentStatusState::AwaitingUser, detail)
                    }
                    // Otherwise: working if a turn of this session is
                    // open, else idle.
                    _ => {
                        let open = svc
                            .agent_turn_store
                            .list_open(thread)
                            .await
                            .map(|t| t.iter().any(|t| t.agent_session_id == session))
                            .unwrap_or(false);
                        let state = if open {
                            AgentStatusState::Running
                        } else {
                            AgentStatusState::Idle
                        };
                        (state, None)
                    }
                }
            }
        };
        if let Err(err) = svc
            .hook_ingest
            .set_status(thread, session, state, detail)
            .await
        {
            warn!(?err, "chat: status update failed");
        }
    }

    async fn interrupted(&self, thread: &ThreadId) {
        let Some(svc) = self.svc.upgrade() else {
            return;
        };
        let env = HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::Interrupt,
            thread_id: Some(*thread),
            stream_id: self.stream_id,
            agent_session_id: Some(self.session),
            session_id: None,
            payload_json: "{}".into(),
            prompt: None,
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        // Its open turn ends interrupted; the agent is gone either way, so
        // the session reads stopped even when no turn was running.
        self.ingest(&svc, env).await;
        if let Err(err) = svc
            .hook_ingest
            .set_status(
                thread,
                Some(self.session),
                AgentStatusState::Stopped,
                Some("interrupt".into()),
            )
            .await
        {
            warn!(?err, "chat: status update failed");
        }
    }

    fn activity(&self, _thread: &ThreadId) {
        if let Some(svc) = self.svc.upgrade() {
            svc.output_activity
                .record(self.session, oxplow_domain::Timestamp::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait clearing in one session reads that session's turns: another
    /// session's open turn on the thread doesn't make it Running.
    #[tokio::test]
    async fn a_cleared_wait_reads_its_own_sessions_turns() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let other = crate::test_fixtures::open_session(&fx.svc, fx.thread).await;
        let thread = fx.thread;
        fx.svc
            .db
            .transaction(move |tx| {
                tx.execute(
                    "INSERT INTO agent_turn (thread_id, agent_session_id, prompt, started_at)
                     VALUES (?1, ?2, 'go', '2026-12-06T10:00:00.000000Z')",
                    rusqlite::params![thread.value(), other.value()],
                )
                .map_err(oxplow_db::map_sql_err)?;
                Ok(())
            })
            .await
            .unwrap();
        let host = ServicesObserverHost::new(&fx.svc, None, fx.session);
        host.awaiting_user(&fx.thread, Some("allow?".into())).await;
        host.awaiting_user(&fx.thread, None).await;
        let mine = fx
            .svc
            .agent_status_store
            .get(&fx.thread, Some(fx.session))
            .await
            .unwrap()
            .map(|s| s.state);
        assert_eq!(mine, Some(AgentStatusState::Idle));
    }
}
