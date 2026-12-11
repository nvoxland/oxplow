//! Hook ingest: where every agent harness's activity enters oxplow.
//!
//! Claude/Codex/opencode hooks (via the control plane) and the Codex observer
//! all hand a Claude-shaped [`HookEnvelope`] to [`HookIngestService::ingest`].
//! One envelope is **one transaction** (P3.3): the state it changes
//! (the thread's resume session, the agent turn) and the `agent.*` events
//! that record it commit together, anchored to the thread's stream and its
//! open turn. Large bodies (tool input and output)
//! go into `event_content` by hash. Reactors on the event pump do the rest
//! (tool-call rows, collection, token usage).
//!
//! Per kind:
//! - `UserPromptSubmit`: `agent.prompt.submitted`; opens a turn when none
//!   is open (`agent.turn.started`); status Running.
//! - `PreToolUse` / `PostToolUse`: `agent.tool.requested` (with the
//!   policy's decision) / `agent.tool.finished`, deduped by the harness's
//!   `tool_use_id` so a re-posted hook logs once.
//! - `Stop` / `Interrupt`: closes the open turns (`agent.turn.ended`);
//!   status Idle / AwaitingUser / Stopped; then the turn-end snapshot.
//! - `SessionStart` (a harness process starting or resuming a session —
//!   Claude's command hook, Codex's hook, the Codex observer; not a `compact`):
//!   closes the turns the previous process left open (`session_restarted`), logs
//!   `agent.session.started`, status Idle.
//! - A session id seen for the first time on a thread (on any kind)
//!   becomes its resume id and logs `agent.session.started` once.
//! - `SessionEnd`: closes the turns that session left open
//!   (`session_ended` — an exit mid-turn sends no Stop) with its
//!   transcript, so their tokens are theirs, status
//!   Stopped when it closed one; `agent.session.ended`; `reason: clear` of
//!   the resume session clears the resume id.
//!
//! Agent status is the log: a thread's status is its newest
//! `agent.status.changed`, read and compared inside the same transaction
//! that logs a change. Announcements (`AgentStatusChanged`) go out under
//! one lock held from the transaction to the emit, so they reach the UI
//! in commit order.

use oxplow_domain::agent_session::BindingOrigin;
use oxplow_domain::vocabulary::VocabularyHandle;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use thiserror::Error;

use oxplow_db::agent_job_store::{self, JobSighting};
use oxplow_db::agent_message_store;
use oxplow_db::agent_stores::{
    activity_anchors_tx, close_turn_tx, last_status_tx, log_status_tx, open_harness_turn_ids_tx,
    open_turn_ids_in_tx, open_turn_tx, turn_by_harness_id_tx, TurnEnd, TurnOpening,
};
use oxplow_db::event_log_store::{append_unique_tx, EventCtx};
use oxplow_db::{event_content_store, Database};
use oxplow_domain::agent::observe::Prompt;
use oxplow_domain::agent::tool::{Subagent, ToolKind, ToolUse};
use oxplow_domain::events::schema::{
    AgentContextCompacted, AgentContextCompactedV2, AgentPromptSubmitted, AgentPromptSubmittedV3,
    AgentSessionEnded, AgentSessionEndedV2, AgentSessionStarted, AgentSessionStartedV3,
    AgentSubagentFinished, AgentSubagentFinishedV2, AgentSubagentStarted, AgentSubagentStartedV2,
    AgentToolFinished, AgentToolFinishedV4, AgentToolRequested, AgentToolRequestedV4, ContentRef,
    SubagentRef, ToolDecision as Decision,
};
use oxplow_domain::uri::build::{thread_uri, turn_uri};
use oxplow_domain::{
    AgentStatus, AgentStatusState, AgentTurnId, DomainError, HookKind, StreamId, ThreadId,
    Timestamp,
};

use crate::events::{EventBus, OxplowEvent};
use oxplow_domain::hook::{CauseBasis, TurnOutcome, TurnRun, TurnSource};

/// The Stop-body key a transport puts a turn's own token counts under
/// (a structured session's per-turn counts, from the Codex observer); they ride `agent.turn.ended@2 { usage }`.
pub const TURN_USAGE_KEY: &str = "oxplow_turn_usage";

/// What the agent policy decided about a tool call (PreToolUse), carried
/// on the envelope so the log records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ToolDecision {
    pub allowed: bool,
    pub reason: Option<String>,
}

/// What the hook subprocess sends us.
///
/// The renderer / Claude Code emit JSON envelopes; the daemon receives
/// them and lands them here. `payload_json` is the verbatim envelope
/// minus the routing fields we hoist into typed columns.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct HookEnvelope {
    pub kind: HookKind,
    pub thread_id: Option<ThreadId>,
    pub stream_id: Option<StreamId>,
    /// The agent session it came from (`X-Oxplow-Session`, the Codex observer,
    /// the UI's interrupt), when the sender knows it.
    #[serde(default)]
    pub agent_session_id: Option<oxplow_domain::AgentSessionId>,
    /// The harness's own session id.
    pub session_id: Option<String>,
    pub payload_json: String,
    /// UserPromptSubmit: what the prompt is, as its harness read it — who
    /// opened the turn (a person, a background job, a subagent handing
    /// back, another session) and the text delivered, stored on the turn
    /// it opens; a person's is logged with `agent.prompt.submitted` too
    /// (every prompt, a re-prompt too). In-process only, as `tool` is.
    #[serde(skip)]
    #[specta(skip)]
    pub prompt: Option<Prompt>,
    /// PreToolUse only: the policy's verdict (`None` reads as allowed).
    #[serde(default)]
    pub decision: Option<ToolDecision>,
    /// A tool hook's call in oxplow's vocabulary, as the sender mapped it
    /// (the hook route, with the bearer's harness; the Codex observer, by the
    /// protocol's item kinds). `None`: the body names no tool, and nothing
    /// is recorded of it. In-process only: an envelope that crosses a wire
    /// (a person's interrupt) is never a tool hook.
    #[serde(skip)]
    #[specta(skip)]
    pub tool: Option<ToolUse>,
    /// The subagent a `SubagentStart` / `SubagentStop` is about, as its
    /// harness read it. In-process only, as `tool` is.
    #[serde(skip)]
    #[specta(skip)]
    pub subagent: Option<Subagent>,
    /// On a `UserPromptSubmit`: the harness's own id of the turn it opens
    /// (Claude Code's `prompt_id`). In-process only.
    #[serde(skip)]
    #[specta(skip)]
    pub harness_turn: Option<String>,
    /// The name its harness gives the session's conversation, when the
    /// hook says (Claude's `session_title` on a prompt). In-process only.
    #[serde(skip)]
    #[specta(skip)]
    pub session_title: Option<String>,
    /// A `Stop`'s model and effort, as its harness read them (the hook
    /// route, with the bearer's harness; the chat host, from the agent's
    /// own reports). In-process only.
    #[serde(skip)]
    #[specta(skip)]
    pub turn_run: Option<TurnRun>,
    /// What the body means, as its harness read it (the transcript, a
    /// final message, a notification's wait, a compaction, a session's
    /// end): core reads no harness's body keys. In-process only.
    #[serde(skip)]
    #[specta(skip)]
    pub reading: oxplow_domain::hook::HookReading,
}

#[derive(Debug, Error)]
pub enum HookIngestError {
    #[error("storage: {0}")]
    Storage(#[from] DomainError),
}

/// What one ingest did, for the request path that follows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IngestOutcome {
    /// The turn a Stop / Interrupt closed.
    pub closed_turn: Option<AgentTurnId>,
    /// The harness of the agent session the hook came from (its registry
    /// key): what renders the answer. `None` when no session claims it.
    pub harness: Option<String>,
    /// The finished tool event this hook appended, if any.
    pub finished_tool_seq: Option<i64>,
}

/// What the transaction decided, applied after it commits.
#[derive(Default)]
struct Applied {
    /// The agent session the hook came from.
    session: Option<oxplow_domain::AgentSessionId>,
    /// Its harness's registry key.
    harness: Option<String>,
    turn: Option<AgentTurnId>,
    opened_turn: bool,
    closed_turn: Option<AgentTurnId>,
    status: Option<(AgentStatusState, Option<String>)>,
    finished_tool_seq: Option<i64>,
}

#[derive(Clone)]
pub struct HookIngestService {
    db: Database,
    vocabulary: VocabularyHandle,
    /// Paths the tools name are made relative to the thread's worktree; a
    /// stream with none recorded works in the project directory.
    project_dir: PathBuf,
    /// Reads recent activity to derive a thread's status.
    log: oxplow_db::SqliteEventLogStore,
    /// One lock per thread, held from a status-deciding transaction to its
    /// announcement, so a thread's `AgentStatusChanged` reaches the UI in
    /// commit order. Per thread: one agent's hooks never queue behind
    /// another thread's.
    status_order: Arc<parking_lot::Mutex<HashMap<ThreadId, Arc<tokio::sync::Mutex<()>>>>>,
    events: EventBus,
    pump: Option<Arc<crate::event_pump::EventPump>>,
    /// Snapshots the worktree when a turn ends (P2.3); `None` in bare tests.
    turn_snapshots: Option<Arc<dyn crate::turn_snapshots::TurnSnapshots>>,
}

impl HookIngestService {
    pub fn new(
        db: Database,
        vocabulary: VocabularyHandle,
        project_dir: PathBuf,
        events: EventBus,
    ) -> Self {
        Self {
            log: oxplow_db::SqliteEventLogStore::new(db.clone(), vocabulary.clone()),
            db,
            vocabulary,
            project_dir,
            status_order: Arc::default(),
            events,
            pump: None,
            turn_snapshots: None,
        }
    }

    /// Wake the event pump after each ingest, so reactors see the events.
    pub fn with_event_pump(mut self, pump: Arc<crate::event_pump::EventPump>) -> Self {
        self.pump = Some(pump);
        self
    }

    /// Take a `turn_end` snapshot whenever a turn closes.
    pub fn with_turn_snapshots(
        mut self,
        snapshots: Arc<dyn crate::turn_snapshots::TurnSnapshots>,
    ) -> Self {
        self.turn_snapshots = Some(snapshots);
        self
    }

    /// `thread`'s ordering lock.
    fn order_of(&self, thread: ThreadId) -> Arc<tokio::sync::Mutex<()>> {
        self.status_order.lock().entry(thread).or_default().clone()
    }

    /// Record the envelope and drive the turn / status state machine. It
    /// runs as its own task, so a caller that stops waiting (the hook
    /// route's budget ran out) can't cut it short between its commit and
    /// what follows: the status, the pump's wake, a closed turn's end
    /// snapshot.
    pub async fn ingest(&self, env: HookEnvelope) -> Result<IngestOutcome, HookIngestError> {
        let this = self.clone();
        tokio::spawn(async move { this.ingest_now(env).await })
            .await
            .map_err(|e| HookIngestError::Storage(DomainError::Invariant(e.to_string())))?
    }

    async fn ingest_now(&self, env: HookEnvelope) -> Result<IngestOutcome, HookIngestError> {
        let mut outcome = IngestOutcome::default();
        let kind = env.kind;
        let Some(thread) = env.thread_id else {
            return Ok(outcome); // no thread: nothing to anchor a record to
        };

        let order_lock = self.order_of(thread);
        let order = order_lock.lock().await;
        // Read under the thread's lock, so hooks commit in time order: a
        // turn never ends before it started.
        let now = Timestamp::now();
        let vocabulary = self.vocabulary.clone();
        let project_dir = self.project_dir.clone();
        let applied = self
            .db
            .transaction(move |tx| {
                let vocabulary = vocabulary.current();
                let ev = EventCtx::system(&vocabulary, "hook_ingest");
                record_tx(tx, &ev, &project_dir, thread, &env, now)
            })
            .await?;

        // The activity log and the Work panel's live turn rows re-read
        // `v_event` / `v_agent_turn` on the commit's `DatasetsChanged`.
        outcome.closed_turn = applied.closed_turn;
        outcome.harness = applied.harness.clone();
        outcome.finished_tool_seq = applied.finished_tool_seq;
        match applied.status {
            Some((state, detail)) => self.announce(thread, applied.session, state, detail).await,
            None => {
                self.announce_derived_status(&thread, applied.session, kind)
                    .await
            }
        }
        drop(order);
        if let Some(pump) = &self.pump {
            pump.wake();
        }
        // The status is out first: the snapshot is bookkeeping and must
        // not hold the UI on "running".
        if let (Some(snapshots), Some(turn)) = (&self.turn_snapshots, applied.closed_turn) {
            snapshots.take_turn_end(thread, turn).await;
        }
        Ok(outcome)
    }

    /// How agent session `session`'s process ending with `exit_code` is to
    /// be told to the person (`session_outcome`); a database that can't
    /// answer reads as an ordinary end.
    pub async fn exit_outcome(
        &self,
        session: oxplow_domain::AgentSessionId,
        launch: crate::session_outcome::LaunchInfo,
        launched_at: Timestamp,
        exit_code: Option<i32>,
    ) -> crate::session_outcome::ExitOutcome {
        match self
            .db
            .read(move |c| crate::session_outcome::exit_facts(c, session, launched_at))
            .await
        {
            Ok(facts) => crate::session_outcome::classify_exit(launch, exit_code, facts),
            Err(err) => {
                tracing::warn!(?err, "reading how an agent's session ended failed");
                crate::session_outcome::ExitOutcome::Ended
            }
        }
    }

    /// Record the OS pid of the process just spawned for agent session
    /// `session` (every spawn, so a restarted agent's new pid replaces
    /// the old).
    pub async fn record_agent_pid(
        &self,
        session: oxplow_domain::AgentSessionId,
        pid: u32,
    ) -> Result<(), HookIngestError> {
        self.db
            .transaction(move |tx| {
                oxplow_db::agent_session_store::set_pid_tx(tx, session, pid, Timestamp::now())
            })
            .await?;
        Ok(())
    }

    /// Name agent session `session`'s conversation `title`, as its harness
    /// named it outside a hook (a Codex thread's name), while the session
    /// is still bound to conversation `native_id`.
    pub async fn name_conversation(
        &self,
        session: oxplow_domain::AgentSessionId,
        native_id: String,
        title: String,
    ) -> Result<(), HookIngestError> {
        self.db
            .transaction(move |tx| {
                oxplow_db::agent_session_store::set_native_title_tx(
                    tx,
                    session,
                    &native_id,
                    &title,
                    Timestamp::now(),
                )
            })
            .await?;
        Ok(())
    }

    /// The harness named the open turn of `session` after it opened (Codex's
    /// `turn/started` follows the prompt oxplow sent): keep its id on the
    /// turn.
    pub async fn identify_turn(
        &self,
        thread: ThreadId,
        session: oxplow_domain::AgentSessionId,
        harness_turn: String,
    ) -> Result<(), HookIngestError> {
        self.db
            .transaction(move |tx| {
                oxplow_db::agent_stores::set_harness_turn_tx(tx, thread, session, &harness_turn)
            })
            .await?;
        Ok(())
    }

    /// Log and announce an agent session's status outside a hook (the Codex
    /// observer's approval waits). `session` resolves as a hook's does.
    pub async fn set_status(
        &self,
        thread: &ThreadId,
        session: Option<oxplow_domain::AgentSessionId>,
        state: AgentStatusState,
        detail: Option<String>,
    ) -> Result<(), HookIngestError> {
        let order_lock = self.order_of(*thread);
        let _order = order_lock.lock().await;
        let vocabulary = self.vocabulary.clone();
        let (thread_c, detail_c) = (*thread, detail.clone());
        let slot = self
            .db
            .transaction(move |tx| {
                let vocabulary = vocabulary.current();
                let ev = EventCtx::system(&vocabulary, "hook_ingest");
                let slot = oxplow_db::agent_session_store::resolve_tx(tx, thread_c, session, None)?
                    .map(|s| s.id);
                let current = last_status_tx(tx, &vocabulary, thread_c, slot)?;
                let detail_c = kept_detail(current.as_ref(), state, detail_c.clone());
                if changed(current.as_ref(), state, detail_c.as_deref()) {
                    log_status_tx(tx, &ev, thread_c, slot, None, state, detail_c.clone())?;
                }
                Ok((slot, detail_c))
            })
            .await?;
        let (slot, detail) = slot;
        self.announce(*thread, slot, state, detail).await;
        Ok(())
    }

    /// Tell the renderer `session`'s status on `thread`, with the thread's
    /// stream. A thread that's gone has nothing to show.
    async fn announce(
        &self,
        thread: ThreadId,
        session: Option<oxplow_domain::AgentSessionId>,
        state: AgentStatusState,
        detail: Option<String>,
    ) {
        let stream = self
            .db
            .read(move |conn| {
                oxplow_db::thread_store::get_tx(conn, thread)
                    .map(|t| t.map(|t| t.stream_id))
                    .map_err(oxplow_db::map_sql_err)
            })
            .await;
        let Ok(Some(stream_id)) = stream else {
            return;
        };
        self.events.emit(OxplowEvent::AgentStatusChanged {
            thread_id: thread,
            stream_id,
            agent_session_id: session,
            state,
            detail,
        });
    }

    /// Tool hooks set no status of their own, but they change what the
    /// renderer derives (an open `Task` keeps a session working). Re-derive
    /// from the session's logged activity and announce it, keeping a
    /// status that parked it on the person.
    async fn announce_derived_status(
        &self,
        thread: &ThreadId,
        session: Option<oxplow_domain::AgentSessionId>,
        kind: HookKind,
    ) {
        if kind != HookKind::PreToolUse && !kind.finishes_tool() {
            return;
        }
        let current = {
            use oxplow_domain::stores::AgentStatusStore as _;
            oxplow_db::SqliteAgentStatusStore::new(self.db.clone(), self.vocabulary.clone())
                .get(thread, session)
                .await
                .ok()
                .flatten()
        };
        let (state, detail) = match current {
            Some(s) if s.state == AgentStatusState::AwaitingUser => {
                (AgentStatusState::AwaitingUser, s.detail)
            }
            _ => {
                let recent =
                    crate::agent_status_derive::recent_activity(&self.log, *thread, session)
                        .await
                        .unwrap_or_default();
                // A hook just came: its output says no more.
                let derived = crate::agent_status_derive::derive_session_status(
                    &recent,
                    None,
                    Timestamp::now(),
                );
                (derived, None)
            }
        };
        self.announce(*thread, session, state, detail).await;
    }
}

/// The detail a move to `state` keeps: a wait already on the person that
/// says what it waits on (the question) keeps saying it, since what follows
/// in the same wait (Claude's permission hook, its notification) says less.
fn kept_detail(
    current: Option<&AgentStatus>,
    state: AgentStatusState,
    detail: Option<String>,
) -> Option<String> {
    match current {
        Some(c)
            if c.state == AgentStatusState::AwaitingUser
                && state == AgentStatusState::AwaitingUser
                && c.detail.is_some() =>
        {
            c.detail.clone()
        }
        _ => detail,
    }
}

/// Whether moving to `state`/`detail` is a change from `current`.
fn changed(current: Option<&AgentStatus>, state: AgentStatusState, detail: Option<&str>) -> bool {
    match current {
        Some(c) => c.state != state || c.detail.as_deref() != detail,
        None => true,
    }
}

/// What the ingest needs of the thread and the agent session a hook came
/// from.
struct ThreadRow {
    /// The session it came from (`agent_session_store::resolve_tx`); `None`
    /// for an agent oxplow didn't start.
    session: Option<oxplow_domain::AgentSessionId>,
    resume_session_id: String,
    /// The session's harness key; `None` with no session.
    harness: Option<String>,
    worktree: PathBuf,
    /// Its session is closed: a hook its process still sends (one in
    /// flight as oxplow closed it) is recorded, but opens no turn.
    closed: bool,
}

/// The thread's worktree and the session `env` came from.
fn session_row_tx(
    conn: &rusqlite::Connection,
    thread: ThreadId,
    env: &HookEnvelope,
    project_dir: &Path,
) -> Result<Option<ThreadRow>, DomainError> {
    use rusqlite::OptionalExtension as _;
    let Some(worktree) = conn
        .query_row(
            "SELECT COALESCE(s.worktree_path, '')
               FROM threads th LEFT JOIN streams s ON s.id = th.stream_id
              WHERE th.id = ?1",
            [thread.value()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(oxplow_db::map_sql_err)?
    else {
        return Ok(None);
    };
    let session = oxplow_db::agent_session_store::resolve_tx(
        conn,
        thread,
        env.agent_session_id,
        env.session_id.as_deref(),
    )?;
    if let Some(s) = &session {
        oxplow_db::agent_session_store::touch_seen_tx(conn, s.id, Timestamp::now())?;
    }
    Ok(Some(ThreadRow {
        closed: session.as_ref().is_some_and(|s| s.closed_at.is_some()),
        session: session.as_ref().map(|s| s.id),
        resume_session_id: session
            .as_ref()
            .map(|s| s.resume_session_id.clone())
            .unwrap_or_default(),
        harness: session.map(|s| s.harness),
        worktree: if worktree.is_empty() {
            project_dir.to_path_buf()
        } else {
            PathBuf::from(worktree)
        },
    }))
}

/// The envelope's state changes and events, in one transaction.
fn record_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    project_dir: &Path,
    thread: ThreadId,
    env: &HookEnvelope,
    now: Timestamp,
) -> Result<Applied, DomainError> {
    let Some(row) = session_row_tx(conn, thread, env, project_dir)? else {
        return Ok(Applied::default()); // an unknown thread: the hook log only
    };
    let body: serde_json::Value = serde_json::from_str(&env.payload_json).unwrap_or_default();
    let session = env.session_id.as_deref().filter(|s| !s.is_empty());
    let slot = row.session;
    let mut applied = Applied {
        session: slot,
        harness: row.harness.clone(),
        ..Applied::default()
    };
    let mut status = None;
    let starts = starts_session(env.kind, &env.reading);
    let transcript_path = env.reading.transcript.as_deref();
    if starts {
        // The process that owned any open turn is gone: they end
        // interrupted, before the session start that resets the thread.
        let end = TurnEnd::new(now, TurnOutcome::SessionRestarted);
        // A resumed session's own turns keep its transcript: it
        // is the file their tokens are in. Another session's file isn't.
        if let Some(sid) = session {
            let own = TurnEnd {
                transcript_path,
                ..end.clone()
            };
            for id in open_harness_turn_ids_tx(conn, thread, slot, sid)? {
                if close_turn_tx(conn, ev, id, &own)?.is_some() && applied.closed_turn.is_none() {
                    applied.closed_turn = Some(id);
                }
            }
        }
        if let Some(id) = close_open_turns_tx(conn, ev, thread, slot, &end)? {
            applied.closed_turn = applied.closed_turn.or(Some(id));
        }
        // The jobs the gone process ran will never report.
        agent_job_store::lose_unreported_tx(conn, thread, slot, now)?;
        status = Some((AgentStatusState::Idle, None));
    }
    // The harness session a session runs is the one its own prompts and
    // starts name: a tool hook may come from a child session (opencode's
    // subagent posts its calls under its own id), which is not the one to
    // resume.
    if matches!(
        env.kind,
        HookKind::UserPromptSubmit | HookKind::SessionStart
    ) {
        if let Some(sid) = session {
            track_session_tx(conn, ev, thread, &row, sid, starts, now)?;
        }
    }
    // The name the harness gives the conversation, for the slot bound to it.
    if let (Some(id), Some(native), Some(title)) = (slot, session, env.session_title.as_deref()) {
        oxplow_db::agent_session_store::set_native_title_tx(conn, id, native, title, now)?;
    }
    applied.turn = open_turn_ids_in_tx(conn, thread, slot)?.first().copied();
    // A prompt delivered while a turn runs opens none (a re-prompt).
    let reprompt = applied.turn.is_some();
    // The turn a prompt delivered to a session with none open starts: the
    // one open path of the four prompt arms (a person's, a hand-back, a
    // peer's message, a background job's report).
    let open_if_none = |applied: &mut Applied, opening: &TurnOpening<'_>| {
        if applied.turn.is_none() && !row.closed {
            applied.turn = Some(open_turn_tx(conn, ev, thread, slot, opening, session, now)?);
            applied.opened_turn = true;
        }
        Ok::<(), DomainError>(())
    };
    match env.kind {
        // A subagent handing its report back: the agent goes on working on
        // it — a turn, if none is open, that goes on with the one the
        // subagent started in — and the subagent, a job, has reported.
        HookKind::UserPromptSubmit if matches!(env.prompt, Some(Prompt::Handback { .. })) => {
            let Some(Prompt::Handback { subagent, text }) = &env.prompt else {
                unreachable!("matched above")
            };
            // Its start (or this first sight of it) says the turn it was
            // started in.
            let job = agent_job_store::seen_tx(
                conn,
                thread,
                slot,
                &JobSighting {
                    id: &subagent.id,
                    kind: Some(SUBAGENT_JOB),
                    ..JobSighting::default()
                },
                now,
            )?;
            let opening = TurnOpening {
                harness_turn: env.harness_turn.as_deref(),
                cause_ref: Some(subagent.id.as_str()),
                ..TurnOpening::new(TurnSource::Subagent, text)
                    .caused_by(job.started_turn, job.basis.unwrap_or(CauseBasis::Reported))
            };
            open_if_none(&mut applied, &opening)?;
            agent_job_store::reported_tx(conn, job.id, applied.turn, now, None, None)?;
            log_subagent_tx(conn, ev, thread, slot, session, subagent, None)?;
            status = Some((AgentStatusState::Running, None));
        }
        // Another session's message: the agent goes on working on it — a
        // turn, if none is open, that says who sent it.
        HookKind::UserPromptSubmit if matches!(env.prompt, Some(Prompt::PeerMessage { .. })) => {
            let Some(Prompt::PeerMessage {
                from,
                socket,
                message,
                text,
                idle_notice,
            }) = &env.prompt
            else {
                unreachable!("matched above")
            };
            // The turn that sent it, when exactly one recent send of the same
            // text matches (`matched`: the harness names no link).
            // An idle notice has no text: it matches the send that asked for
            // it, to the session it names.
            let sent = match message {
                Some(message) => agent_message_store::find_sent_tx(conn, message, now)?,
                None if *idle_notice => agent_message_store::find_idle_ask_tx(conn, from, now)?,
                None => None,
            };
            let opening = TurnOpening {
                harness_turn: env.harness_turn.as_deref(),
                cause_ref: socket.as_deref(),
                sender: Some(from.as_str()),
                ..TurnOpening::new(TurnSource::Peer, text)
                    .caused_by(sent.map(|(_, turn)| turn), CauseBasis::Matched)
            };
            open_if_none(&mut applied, &opening)?;
            if let (Some((row, _)), Some(turn)) = (sent, applied.turn) {
                if message.is_some() {
                    agent_message_store::mark_received_tx(conn, row, turn)?;
                } else {
                    agent_message_store::mark_idle_notice_tx(conn, row, turn)?;
                }
            }
            status = Some((AgentStatusState::Running, None));
        }
        // A job the agent started in the background reported back: the
        // agent goes on working on it — a turn, if none is open, that goes
        // on with the one the job was started in — and the job has
        // reported. No person spoke.
        HookKind::UserPromptSubmit if matches!(env.prompt, Some(Prompt::BackgroundJob { .. })) => {
            let Some(Prompt::BackgroundJob {
                call,
                job,
                status: ended,
                summary,
                text,
            }) = &env.prompt
            else {
                unreachable!("matched above")
            };
            // The call that started the job names its turn (`reported`);
            // else the job's record says it (its start, or the guess of the
            // Stop that listed it running).
            let by_call = match call {
                Some(call) => tool_call_turn_tx(conn, session, call)?,
                None => None,
            };
            let name = job.as_deref().or(call.as_deref());
            let recorded = match name {
                Some(id) => Some(agent_job_store::seen_tx(
                    conn,
                    thread,
                    slot,
                    &JobSighting {
                        id,
                        start_call: call.as_deref(),
                        started_turn: by_call,
                        basis: Some(CauseBasis::Reported),
                        ..JobSighting::default()
                    },
                    now,
                )?),
                None => None,
            };
            let (started_turn, basis) = match &recorded {
                Some(job) => (job.started_turn, job.basis.unwrap_or(CauseBasis::Reported)),
                None => (by_call, CauseBasis::Reported),
            };
            let opening = TurnOpening {
                harness_turn: env.harness_turn.as_deref(),
                cause_ref: name,
                ..TurnOpening::new(TurnSource::BackgroundJob, text).caused_by(started_turn, basis)
            };
            open_if_none(&mut applied, &opening)?;
            if let Some(job) = recorded {
                agent_job_store::reported_tx(
                    conn,
                    job.id,
                    applied.turn,
                    now,
                    ended.as_deref(),
                    summary.as_deref(),
                )?;
            }
            status = Some((AgentStatusState::Running, None));
        }
        HookKind::SubagentStart | HookKind::SubagentStop => {
            if let Some(subagent) = &env.subagent {
                // What a stopping subagent said last (Claude's
                // `SubagentStop`); a start has nothing to say.
                let phase = if env.kind == HookKind::SubagentStart {
                    SubagentPhase::Started
                } else {
                    SubagentPhase::Finished(
                        env.reading
                            .final_message
                            .as_deref()
                            .filter(|s| !s.trim().is_empty()),
                    )
                };
                let started = matches!(phase, SubagentPhase::Started);
                log_subagent_tx(conn, ev, thread, slot, session, subagent, Some(phase))?;
                // A subagent that stopped has finished its job (a background
                // one's hand-back may still come: it fills the report's turn).
                if !started {
                    if let Some(job) = agent_job_store::find_tx(conn, thread, slot, &subagent.id)? {
                        agent_job_store::reported_tx(conn, job.id, applied.turn, now, None, None)?;
                    }
                }
                if started {
                    // A harness that names the turn that spawned it (Codex's
                    // `rootTurnId`) is believed over the turn open now.
                    let spawning = match env.harness_turn.as_deref() {
                        Some(id) => turn_by_harness_id_tx(conn, thread, id)?,
                        None => None,
                    };
                    agent_job_store::seen_tx(
                        conn,
                        thread,
                        slot,
                        &JobSighting {
                            id: &subagent.id,
                            kind: Some(SUBAGENT_JOB),
                            started_turn: spawning.or(applied.turn),
                            basis: Some(CauseBasis::Reported),
                            running: true,
                            ..JobSighting::default()
                        },
                        now,
                    )?;
                }
            }
        }
        HookKind::UserPromptSubmit => {
            // A person's prompt, or one the harness said nothing of.
            let said = env.prompt.as_ref().map(Prompt::text);
            let source = env
                .prompt
                .as_ref()
                .map_or(TurnSource::Unknown, Prompt::source);
            let opening = TurnOpening {
                harness_turn: env.harness_turn.as_deref(),
                ..TurnOpening::new(source, said.unwrap_or_default())
            };
            open_if_none(&mut applied, &opening)?;
            status = Some((AgentStatusState::Running, None));
        }
        HookKind::PreToolUse | HookKind::PostToolUse | HookKind::PostToolUseFailure => {
            // The call as its harness mapped it: the sender's reading (the
            // hook route maps the body by the bearer's harness, the Codex
            // observer by the protocol's item kinds).
            let tool = env.tool.clone();
            // A call that starts after the person's Escape ended the turn
            // (the UI's synthetic interrupt, the status it left, with no
            // prompt since) is the agent going on: Claude Code's Escape
            // can't be told from a cancel. A call's late finish is not
            // that (Codex's background command failing after its turn was
            // interrupted), and a harness's own reported interrupt leaves
            // the status idle.
            // A background subagent's call is its own work, anchored to
            // the turn that spawned it: it reopens nothing.
            if env.kind == HookKind::PreToolUse
                && tool.as_ref().is_some_and(|t| t.subagent.is_none())
                && applied.turn.is_none()
                && last_status_tx(conn, ev.vocabulary, thread, slot)?.is_some_and(|s| {
                    s.state == AgentStatusState::Stopped && s.detail.as_deref() == Some("interrupt")
                })
            {
                let interrupted = last_turn_tx(conn, thread, slot)?;
                let opening = TurnOpening {
                    harness_turn: env.harness_turn.as_deref(),
                    ..TurnOpening::new(TurnSource::Unknown, "")
                        .caused_by(interrupted, CauseBasis::Matched)
                };
                open_if_none(&mut applied, &opening)?;
                status = Some((AgentStatusState::Running, None));
            }
            // A body that names no tool records nothing.
            if let Some(tool) = &tool {
                let seq = log_tool_tx(conn, ev, thread, &row, env, tool, session)?;
                if env.kind.finishes_tool() {
                    applied.finished_tool_seq = seq;
                }
                // A call that started a background job opens its record: the
                // turn that made the call started it, as the harness reports.
                if let Some(job) = &tool.started_job {
                    agent_job_store::seen_tx(
                        conn,
                        thread,
                        slot,
                        &JobSighting {
                            id: job,
                            kind: Some(job_kind(tool.kind)),
                            start_call: tool.call_id.as_deref(),
                            started_turn: applied.turn,
                            basis: Some(CauseBasis::Reported),
                            running: true,
                            ..JobSighting::default()
                        },
                        now,
                    )?;
                }
            }
            let asking = tool.filter(|t| t.kind.waits_on_person());
            let asks = asking.is_some();
            if let (HookKind::PreToolUse, Some(tool)) = (env.kind, &asking) {
                // A question or a plan put to the person waits on them.
                status = Some((AgentStatusState::AwaitingUser, Some(asked_of(tool))));
            } else if env.kind.finishes_tool()
                && (asks
                    || last_status_tx(conn, ev.vocabulary, thread, slot)?
                        .is_some_and(|s| s.state == AgentStatusState::AwaitingUser))
            {
                // Answered, or the tool it was waiting on permission for ran.
                status = Some((AgentStatusState::Running, None));
            }
        }
        HookKind::Notification => {
            // A permission prompt (or a form to fill) waits on the person;
            // an idle reminder says nothing new.
            if env.reading.waits_on_person {
                let message = env
                    .reading
                    .notice
                    .clone()
                    .unwrap_or_else(|| "Waiting on you".to_string());
                status = Some((AgentStatusState::AwaitingUser, Some(message)));
            }
        }
        // Claude asks the person to allow a tool: a wait that names it.
        // Observed only; the answer to the hook stays `Ack`.
        HookKind::PermissionRequest => {
            let tool = env.tool.as_ref().map_or("a tool", |t| t.name.as_str());
            status = Some((
                AgentStatusState::AwaitingUser,
                Some(format!("Waiting on your permission to use {tool}")),
            ));
        }
        // The person's Escape with no turn running closed a menu or a
        // prompt, not a turn: nothing to end, and a thread waiting on them
        // still is.
        HookKind::Interrupt if applied.turn.is_none() => {}
        HookKind::Stop | HookKind::Interrupt => {
            // The Stop of a turn the person's Escape ended (an Escape that
            // cancelled nothing: the agent answered on) names that turn by
            // the harness's id: it ends it again, with its answer.
            if env.kind == HookKind::Stop && applied.turn.is_none() {
                if let Some(turn) = escaped_turn_tx(conn, ev, thread, slot, env)? {
                    applied.turn = Some(turn);
                }
            }
            let (answer, outcome) = if env.kind == HookKind::Stop {
                let said = env
                    .reading
                    .final_message
                    .as_deref()
                    .filter(|s| !s.trim().is_empty());
                (
                    said,
                    env.turn_run
                        .as_ref()
                        .and_then(|r| r.outcome)
                        .unwrap_or(TurnOutcome::Completed),
                )
            } else {
                (None, TurnOutcome::Interrupted)
            };
            let end = TurnEnd {
                answer,
                transcript_path,
                // Counts a harness reported with the turn itself (the Codex observer).
                usage: body
                    .get(TURN_USAGE_KEY)
                    .and_then(|u| serde_json::from_value(u.clone()).ok()),
                model: env.turn_run.as_ref().and_then(|r| r.model.as_deref()),
                effort: env.turn_run.as_ref().and_then(|r| r.effort.as_deref()),
                context_tokens: env.turn_run.as_ref().and_then(|r| r.context_tokens),
                context_window: env.turn_run.as_ref().and_then(|r| r.context_window),
                left_running: env
                    .turn_run
                    .as_ref()
                    .and_then(|r| r.left_running.as_deref()),
                error: env.turn_run.as_ref().and_then(|r| r.error.as_deref()),
                ..TurnEnd::new(now, outcome)
            };
            // What the turn left running are jobs: one no hook showed was
            // started in this turn, as far as oxplow can tell (`matched`);
            // one already recorded keeps what it knows.
            if let Some(left) = env.turn_run.as_ref().and_then(|r| r.left_running.as_ref()) {
                for work in left {
                    agent_job_store::seen_tx(
                        conn,
                        thread,
                        slot,
                        &JobSighting {
                            id: &work.id,
                            kind: work.kind.as_deref(),
                            description: work.description.as_deref(),
                            started_turn: applied.turn,
                            basis: Some(CauseBasis::Matched),
                            running: true,
                            ..JobSighting::default()
                        },
                        now,
                    )?;
                }
            }
            applied.closed_turn = close_open_turns_tx(conn, ev, thread, slot, &end)?;
            applied.turn = None;
            status = Some(if env.kind == HookKind::Interrupt {
                (AgentStatusState::Stopped, Some("interrupt".to_string()))
            } else if subagents_running_tx(conn, thread, slot)? {
                // Its turn ended with a background subagent still at
                // work: the session is still working.
                (AgentStatusState::Running, None)
            } else {
                (AgentStatusState::Idle, None)
            });
        }
        HookKind::SessionEnd => {
            // A harness's own SessionEnd names its session; a process exit
            // (the PTY's, for a harness that posts none) names only the
            // agent session, and ends the harness session it resumes.
            let exited = session.is_none();
            if !exited || slot.is_some() {
                // A session that ends mid-turn (an exit with no Stop)
                // leaves no one to close its turn.
                // Its transcript, so the turn's tokens are its own.
                let end = TurnEnd {
                    transcript_path,
                    ..TurnEnd::new(now, TurnOutcome::SessionEnded)
                };
                let open = match session {
                    Some(sid) => open_harness_turn_ids_tx(conn, thread, slot, sid)?,
                    None => open_turn_ids_in_tx(conn, thread, slot)?,
                };
                for id in open {
                    if close_turn_tx(conn, ev, id, &end)?.is_some() && applied.closed_turn.is_none()
                    {
                        applied.closed_turn = Some(id);
                    }
                }
                if applied.closed_turn.is_some() {
                    status = Some((AgentStatusState::Stopped, Some("session ended".into())));
                }
                // Its jobs will never report.
                agent_job_store::lose_unreported_tx(conn, thread, slot, now)?;
                applied.turn = open_turn_ids_in_tx(conn, thread, slot)?.first().copied();
                let ended =
                    session.or(Some(row.resume_session_id.as_str()).filter(|s| !s.is_empty()));
                if let Some(sid) = ended {
                    // The harness said so itself before its process went.
                    if !(exited && already_ended_tx(conn, slot)?) {
                        end_session_tx(conn, ev, thread, &row, sid, &env.reading, now)?;
                    }
                }
            }
        }
        // The context was summarized: logged, and nothing else moves.
        HookKind::PostCompact => {
            let turn_id = applied.turn.map(|t| t.to_string());
            let turn = applied.turn.map(turn_uri);
            let summary = env
                .reading
                .compact_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|text| event_content_store::put_text_tx(conn, "agent", text))
                .transpose()?;
            let env = ev
                .typed::<AgentContextCompacted>(&AgentContextCompactedV2 {
                    thread: thread.to_string(),
                    turn: turn_id,
                    trigger: env.reading.compact_trigger.clone(),
                    summary,
                })
                .with_anchors(activity_anchors_tx(conn, thread, slot)?)
                .with_subject([turn.unwrap_or_else(|| thread_uri(thread))]);
            ev.append(conn, &env)?;
        }
        HookKind::SessionStart => {} // handled above
    }
    // Every prompt delivered is logged once, with who it came from and its
    // text, whether it opened a turn or landed in the open one.
    if env.kind == HookKind::UserPromptSubmit {
        log_prompt_tx(conn, ev, thread, slot, env, applied.turn, reprompt)?;
    }
    // A closed session runs nothing, whatever its process still sends.
    if row.closed {
        status = status.filter(|(state, _)| *state != AgentStatusState::Running);
    }
    let status = match status {
        Some((state, detail)) => {
            let current = last_status_tx(conn, ev.vocabulary, thread, slot)?;
            Some((state, kept_detail(current.as_ref(), state, detail)))
        }
        None => None,
    };
    if let Some((state, detail)) = &status {
        if changed(
            last_status_tx(conn, ev.vocabulary, thread, slot)?.as_ref(),
            *state,
            detail.as_deref(),
        ) {
            log_status_tx(
                conn,
                ev,
                thread,
                slot,
                applied.closed_turn,
                *state,
                detail.clone(),
            )?;
        }
    }
    applied.status = status;
    Ok(applied)
}

/// What a call that waits on the person asks: its question, or that a
/// plan waits for approval.
fn asked_of(tool: &ToolUse) -> String {
    match (&tool.question, tool.kind) {
        (Some(q), _) => q.clone(),
        (None, ToolKind::Plan) => "A plan to approve".to_string(),
        _ => "A question".to_string(),
    }
}

/// Whether this hook is a harness process starting (or resuming) a
/// session: a `SessionStart`, except the one a context compaction posts
/// mid-turn (Claude's `source: "compact"` keeps the same process and turn).
fn starts_session(kind: HookKind, reading: &oxplow_domain::hook::HookReading) -> bool {
    kind == HookKind::SessionStart && !reading.compaction
}

/// Close every open turn of agent session `session` on the thread; returns
/// the newest one closed, which owns the turn-end snapshot.
fn close_open_turns_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    session: Option<oxplow_domain::AgentSessionId>,
    end: &TurnEnd<'_>,
) -> Result<Option<AgentTurnId>, DomainError> {
    let mut newest = None;
    // Newest first.
    for id in open_turn_ids_in_tx(conn, thread, session)? {
        if close_turn_tx(conn, ev, id, end)?.is_some() && newest.is_none() {
            newest = Some(id);
        }
    }
    Ok(newest)
}

/// Log `agent.session.started` and make the id the thread's resume id, so
/// the next spawn passes `--resume <id>`. It is logged the first time any
/// hook carries the id (Claude posts no HTTP SessionStart for a fresh
/// session), and again on every process start (`starts`) after that — a
/// resume is a start, and it resets the thread's derived status.
fn track_session_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    row: &ThreadRow,
    session: &str,
    starts: bool,
    now: Timestamp,
) -> Result<(), DomainError> {
    let env = ev
        .typed::<AgentSessionStarted>(&AgentSessionStartedV3 {
            session: session.to_string(),
            thread: thread.to_string(),
            harness: row.harness.clone().unwrap_or_default(),
            resumed: row.resume_session_id == session,
        })
        .with_anchors(activity_anchors_tx(conn, thread, row.session)?)
        .with_subject(session_subject(thread, row.session));
    let first = env
        .clone()
        .with_dedupe_key(format!("session:{session}:started"));
    if !append_unique_tx(conn, ev.vocabulary, &first)? && starts {
        ev.append(conn, &env)?;
    }
    if let Some(id) = row.session.filter(|_| row.resume_session_id != session) {
        // A closed slot keeps the conversation it had.
        let Some(slot) =
            oxplow_db::agent_session_store::get_tx(conn, id)?.filter(|s| s.closed_at.is_none())
        else {
            return Ok(());
        };
        // One conversation runs in one open slot: a hook naming one that
        // another open slot holds is still recorded, but this slot keeps
        // its own binding.
        if oxplow_db::agent_session_store::bound_elsewhere_tx(
            conn,
            session,
            slot.host.as_deref(),
            id,
        )?
        .is_some()
        {
            return Ok(());
        }
        // How the slot came to this conversation: its first (or the first
        // since it had none), the copy a fork launch made, or one the
        // harness moved it to.
        let fork_next = slot.fork_next;
        let origin = if row.resume_session_id.is_empty() {
            BindingOrigin::Started
        } else if fork_next {
            BindingOrigin::Forked
        } else {
            BindingOrigin::Switched
        };
        oxplow_db::agent_session_store::bind_tx(conn, id, session, origin, now)?;
    }
    Ok(())
}

/// What an `agent.session.*` event is about: its thread, and its agent
/// session when one claims it.
fn session_subject(thread: ThreadId, slot: Option<oxplow_domain::AgentSessionId>) -> Vec<String> {
    std::iter::once(thread_uri(thread))
        .chain(slot.map(oxplow_domain::uri::build::agent_session_uri))
        .collect()
}

/// Whether agent session `slot`'s last session event is an
/// `agent.session.ended`: its harness ended it before the process exited.
/// A turn since then is a run that has not ended (a `--resume` of the same
/// conversation logs no second start).
fn already_ended_tx(
    conn: &rusqlite::Connection,
    slot: Option<oxplow_domain::AgentSessionId>,
) -> Result<bool, DomainError> {
    use rusqlite::OptionalExtension as _;
    let last: Option<String> = conn
        .query_row(
            "SELECT type FROM event_log
              WHERE agent_session_id = ?1
                AND type IN ('agent.session.started', 'agent.session.ended',
                             'agent.turn.started')
              ORDER BY seq DESC LIMIT 1",
            [slot.map(|s| s.value())],
            |r| r.get(0),
        )
        .optional()
        .map_err(oxplow_db::map_sql_err)?;
    Ok(last.as_deref() == Some("agent.session.ended"))
}

/// `SessionEnd`: log it, and drop the resume id only when an explicit
/// `/clear` ended exactly the session it points at — a normal exit keeps
/// it (a restart should resume), and clearing a stale session must not
/// wipe a newer one. (Until a hook names the post-clear session, a restart
/// would otherwise resurrect the cleared one.)
fn end_session_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    row: &ThreadRow,
    session: &str,
    reading: &oxplow_domain::hook::HookReading,
    now: Timestamp,
) -> Result<(), DomainError> {
    let reason = reading.end_reason.as_deref();
    let env = ev
        .typed::<AgentSessionEnded>(&AgentSessionEndedV2 {
            session: session.to_string(),
            thread: thread.to_string(),
            reason: reason.map(str::to_string),
        })
        .with_anchors(activity_anchors_tx(conn, thread, row.session)?)
        .with_subject(session_subject(thread, row.session));
    ev.append(conn, &env)?;
    if let Some(id) = row.session.filter(|_| reading.clears_conversation) {
        oxplow_db::agent_session_store::unbind_tx(conn, id, Some(session), now)?;
    }
    Ok(())
}

/// `agent.tool.requested` / `agent.tool.finished` for a tool hook, with
/// the input (and output) stored by hash.
/// Which end of a subagent's life is logged, and for a finish what it said.
#[derive(Clone, Copy)]
enum SubagentPhase<'a> {
    Started,
    Finished(Option<&'a str>),
}

/// `agent.subagent.started` / `.finished` for `subagent` of the session:
/// one each per subagent (a hand-back and its `SubagentStop` are one
/// finish; a hand-back, `phase` `None`, says nothing of its own).
fn log_subagent_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    slot: Option<oxplow_domain::AgentSessionId>,
    session: Option<&str>,
    subagent: &Subagent,
    phase: Option<SubagentPhase<'_>>,
) -> Result<(), DomainError> {
    let anchors = activity_anchors_tx(conn, thread, slot)?;
    let started = matches!(phase, Some(SubagentPhase::Started));
    let said = match phase {
        Some(SubagentPhase::Finished(said)) => said,
        _ => None,
    };
    let turn = anchors.turn_id.map(|t| turn_uri(AgentTurnId::new(t)));
    let turn_id = anchors.turn_id.map(|t| AgentTurnId::new(t).to_string());
    let subagent_ref = subagent_ref(subagent);
    let phase = if started { "started" } else { "finished" };
    let envelope = if started {
        ev.typed::<AgentSubagentStarted>(&AgentSubagentStartedV2 {
            thread: thread.to_string(),
            turn: turn_id.clone(),
            subagent: subagent_ref,
        })
    } else {
        ev.typed::<AgentSubagentFinished>(&AgentSubagentFinishedV2 {
            thread: thread.to_string(),
            turn: turn_id.clone(),
            subagent: subagent_ref,
            result: said
                .map(|text| event_content_store::put_text_tx(conn, "agent", text))
                .transpose()?,
        })
    };
    let envelope = envelope
        .with_dedupe_key(subagent_key(slot, session, &subagent.id, phase))
        .with_anchors(anchors)
        .with_subject([turn.unwrap_or_else(|| thread_uri(thread))]);
    append_unique_tx(conn, ev.vocabulary, &envelope)?;
    Ok(())
}

/// The dedupe key of a subagent's `phase` event in the session.
fn subagent_key(
    slot: Option<oxplow_domain::AgentSessionId>,
    session: Option<&str>,
    id: &str,
    phase: &str,
) -> String {
    let who = slot
        .map(|s| s.to_string())
        .or_else(|| session.map(str::to_string))
        .unwrap_or_else(|| "-".into());
    format!("subagent-event/{who}/{id}/{phase}")
}

/// Log the delivery of `env`'s prompt (none: a prompt hook that said
/// nothing) to the agent: `agent.prompt.submitted`, in `turn` (the one it
/// opened, or the open one it landed in when `reprompt`).
fn log_prompt_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    slot: Option<oxplow_domain::AgentSessionId>,
    env: &HookEnvelope,
    turn: Option<AgentTurnId>,
    reprompt: bool,
) -> Result<(), DomainError> {
    let prompt = env.prompt.as_ref();
    let session = env.session_id.as_deref().filter(|s| !s.is_empty());
    let (sender, job) = match prompt {
        Some(Prompt::PeerMessage { from, .. }) => (Some(from.clone()), None),
        Some(Prompt::Handback { subagent, .. }) => (None, Some(subagent.id.clone())),
        Some(Prompt::BackgroundJob { job, call, .. }) => (None, job.clone().or(call.clone())),
        _ => (None, None),
    };
    let text = prompt.map(Prompt::text).filter(|t| !t.is_empty());
    let payload = AgentPromptSubmittedV3 {
        thread: thread.to_string(),
        turn: turn.map(|t| t.to_string()),
        session: session.map(str::to_string),
        reprompt,
        source: prompt.map_or(TurnSource::Unknown, Prompt::source),
        prompt: text
            .map(|t| event_content_store::put_text_tx(conn, "agent", t))
            .transpose()?,
        sender,
        job,
    };
    let env = ev
        .typed::<AgentPromptSubmitted>(&payload)
        .with_anchors(activity_anchors_tx(conn, thread, slot)?)
        .with_subject([turn.map(turn_uri).unwrap_or_else(|| thread_uri(thread))]);
    ev.append(conn, &env)?;
    // What a person's prompt pointed at: links from its turn (a reprompt's
    // are the turn's too), read by the grammar that writes them.
    if let (Some(turn), Some(Prompt::Person { .. }), Some(text)) =
        (turn, prompt, prompt.map(Prompt::text))
    {
        let source = turn_uri(turn);
        // An `@path` is a guess at a file: linked when the file is in the
        // thread's worktree, so no link dangles.
        let worktree: Option<String> = conn
            .query_row(
                "SELECT s.worktree_path FROM threads th JOIN streams s ON s.id = th.stream_id
                  WHERE th.id = ?1",
                [thread.value()],
                |r| r.get(0),
            )
            .ok();
        for found in oxplow_domain::uri::prompt_refs::parse(text) {
            if let Some(path) = &found.guessed_path {
                let there = worktree
                    .as_deref()
                    .is_some_and(|w| std::path::Path::new(w).join(path).exists());
                if !there {
                    continue;
                }
            }
            oxplow_db::page_ref_store::upsert_edge_tx(
                conn,
                &oxplow_db::page_ref_store::PageRefEdge::new(
                    &source,
                    found.target,
                    oxplow_db::page_ref_projections::RT_PROMPT_MENTION,
                ),
            )?;
        }
    }
    Ok(())
}

/// What a job a subagent is, in `agent_job.kind`.
const SUBAGENT_JOB: &str = "subagent";

/// What a job a tool call started is, in `agent_job.kind`: the harness's
/// own word for it (Claude Code's Stop says `shell`).
fn job_kind(tool: oxplow_domain::agent::tool::ToolKind) -> &'static str {
    use oxplow_domain::agent::tool::ToolKind;
    match tool {
        ToolKind::Shell => "shell",
        ToolKind::Subagent => SUBAGENT_JOB,
        _ => "other",
    }
}

/// The dedupe key of harness session `session`'s tool call `call` at
/// `phase` (`requested`, `finished`, `plan`): one occurrence each.
fn tool_key(session: Option<&str>, call: &str, phase: &str) -> String {
    format!("{}:{call}:{phase}", session.unwrap_or("-"))
}

/// The turn in which this session's tool call `call` was made: the turn
/// anchor of its logged request (else its finish).
fn tool_call_turn_tx(
    conn: &rusqlite::Connection,
    session: Option<&str>,
    call: &str,
) -> Result<Option<AgentTurnId>, DomainError> {
    use rusqlite::OptionalExtension as _;
    conn.query_row(
        "SELECT turn_id FROM event_log
          WHERE dedupe_key IN (?1, ?2) AND turn_id IS NOT NULL
          ORDER BY seq LIMIT 1",
        rusqlite::params![
            tool_key(session, call, "requested"),
            tool_key(session, call, "finished")
        ],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|t| t.map(AgentTurnId::new))
    .map_err(oxplow_db::map_sql_err)
}

fn subagent_ref(s: &Subagent) -> SubagentRef {
    SubagentRef {
        id: s.id.clone(),
        kind: s.kind.clone(),
    }
}

/// The session's newest turn, open or not: what a turn that reopens
/// continues.
fn last_turn_tx(
    conn: &rusqlite::Connection,
    thread: ThreadId,
    slot: Option<oxplow_domain::AgentSessionId>,
) -> Result<Option<AgentTurnId>, DomainError> {
    use rusqlite::OptionalExtension as _;
    conn.query_row(
        "SELECT id FROM agent_turn WHERE thread_id = ?1 AND agent_session_id IS ?2
          ORDER BY id DESC LIMIT 1",
        rusqlite::params![thread.value(), slot.map(|s| s.value())],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|t| t.map(AgentTurnId::new))
    .map_err(oxplow_db::map_sql_err)
}

/// The session's last turn when the UI's Escape ended it (the status it
/// left, no prompt since) and `env` is its Stop (named by the turn's id, or
/// by an id no other turn has): open again, for `env` to end.
fn escaped_turn_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    slot: Option<oxplow_domain::AgentSessionId>,
    env: &HookEnvelope,
) -> Result<Option<AgentTurnId>, DomainError> {
    let Some(named) = env.harness_turn.as_deref() else {
        return Ok(None);
    };
    let escaped = last_status_tx(conn, ev.vocabulary, thread, slot)?.is_some_and(|s| {
        s.state == AgentStatusState::Stopped && s.detail.as_deref() == Some("interrupt")
    });
    let Some(last) = last_turn_tx(conn, thread, slot)?.filter(|_| escaped) else {
        return Ok(None);
    };
    let reopened = conn
        .execute(
            // Its Stop names it by its id, or the turn has none (a call
            // opened it) or the Stop names another id of the session's that
            // no other turn has (a second prompt of the turn). A Stop that
            // names another turn is that turn's, late.
            "UPDATE agent_turn SET ended_at = NULL
              WHERE id = ?1 AND outcome = 'interrupted'
                AND (harness_turn_id IS NULL OR harness_turn_id = ?2
                     OR NOT EXISTS (
                         SELECT 1 FROM agent_turn o
                          WHERE o.thread_id = ?3 AND o.agent_session_id IS ?4
                            AND o.id <> ?1 AND o.harness_turn_id = ?2))",
            rusqlite::params![last.value(), named, thread.value(), slot.map(|s| s.value())],
        )
        .map_err(oxplow_db::map_sql_err)?;
    Ok((reopened == 1).then_some(last))
}

/// Whether a subagent of the session started and hasn't finished: its job
/// is neither reported nor lost.
fn subagents_running_tx(
    conn: &rusqlite::Connection,
    thread: ThreadId,
    slot: Option<oxplow_domain::AgentSessionId>,
) -> Result<bool, DomainError> {
    conn.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM agent_job
            WHERE thread_id = ?1 AND agent_session_id IS ?2 AND kind = ?3
              AND reported_at IS NULL AND lost_at IS NULL)",
        rusqlite::params![thread.value(), slot.map(|s| s.value()), SUBAGENT_JOB],
        |r| r.get::<_, bool>(0),
    )
    .map_err(|e| DomainError::Storage(e.to_string()))
}

/// The subagent a call the harness didn't attribute belongs to: while the
/// session's open turn has a subagent call (`Task`, opencode's child)
/// requested and not finished, a call inside it is the subagent's — the
/// bracket. The subagent is named by that call's id.
fn bracketing_subagent_tx(
    conn: &rusqlite::Connection,
    turn: Option<i64>,
) -> Result<Option<Subagent>, DomainError> {
    use rusqlite::OptionalExtension as _;
    let Some(turn) = turn else {
        return Ok(None);
    };
    let key: Option<String> = conn
        .query_row(
            "SELECT r.dedupe_key FROM event_log r
              WHERE r.turn_id = ?1 AND r.type = 'agent.tool.requested'
                AND json_extract(r.payload, '$.kind') = 'subagent'
                AND r.dedupe_key LIKE '%:requested'
                AND NOT EXISTS (SELECT 1 FROM event_log f
                                 WHERE f.dedupe_key = substr(r.dedupe_key, 1,
                                       length(r.dedupe_key) - length('requested')) || 'finished')
              ORDER BY r.seq DESC LIMIT 1",
            [turn],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| DomainError::Storage(e.to_string()))?;
    // `<harness session>:<call id>:requested`.
    Ok(key.and_then(|k| {
        let call = k.strip_suffix(":requested")?;
        let (_, id) = call.split_once(':')?;
        Some(Subagent {
            id: id.to_string(),
            kind: None,
        })
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the hook, its call and where it lands, read by one writer"
)]
fn log_tool_tx(
    conn: &rusqlite::Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    row: &ThreadRow,
    env: &HookEnvelope,
    tool: &ToolUse,
    session: Option<&str>,
) -> Result<Option<i64>, DomainError> {
    let recorded = crate::tool_calls::recorded(tool, &row.worktree);
    let content = |value: &Option<serde_json::Value>| -> Result<Option<ContentRef>, DomainError> {
        match value {
            Some(v) if !v.is_null() => event_content_store::put_json_tx(conn, "agent", v).map(Some),
            _ => Ok(None),
        }
    };
    let dedupe = |phase: &str| {
        tool.call_id
            .as_deref()
            .map(|id| tool_key(session, id, phase))
    };
    let mut anchors = activity_anchors_tx(conn, thread, row.session)?;
    // Who in the session made the call: the harness's word, else the
    // subagent call it falls inside. A subagent call itself is the
    // session's own.
    let subagent = match &tool.subagent {
        Some(s) => Some(s.clone()),
        None if tool.kind == ToolKind::Subagent => None,
        None => bracketing_subagent_tx(conn, anchors.turn_id)?,
    };
    // A subagent's call is the work of the turn that started it, not of
    // whatever turn is open when it lands (a background subagent goes on
    // after its spawner's turn ended).
    if let Some(job) = subagent
        .as_ref()
        .map(|s| agent_job_store::find_tx(conn, thread, row.session, &s.id))
        .transpose()?
        .flatten()
    {
        if let Some(turn) = job.started_turn {
            anchors.turn_id = Some(turn.value());
        }
    }
    let subagent = subagent.as_ref().map(subagent_ref);
    let subject = anchors
        .turn_id
        .map(|t| turn_uri(AgentTurnId::new(t)))
        .unwrap_or_else(|| thread_uri(thread));
    let envelope = if env.kind == HookKind::PreToolUse {
        let decision = env.decision.clone().unwrap_or(ToolDecision {
            allowed: true,
            reason: None,
        });
        ev.typed::<AgentToolRequested>(&AgentToolRequestedV4 {
            tool: tool.name.clone(),
            kind: tool.kind,
            call: tool.call_id.clone(),
            paths: recorded.paths,
            detail: recorded.detail,
            input: content(&tool.input)?,
            decision: if decision.allowed {
                Decision::Allowed
            } else {
                Decision::Denied
            },
            reason: decision.reason,
            subagent: subagent.clone(),
        })
        .with_dedupe_key_opt(dedupe("requested"))
    } else {
        let finished = ev
            .typed::<AgentToolFinished>(&AgentToolFinishedV4 {
                tool: tool.name.clone(),
                kind: tool.kind,
                call: tool.call_id.clone(),
                duration_ms: tool.duration_ms,
                paths: recorded.paths,
                detail: recorded.detail,
                command: tool.command.clone(),
                ok: tool.ok,
                exit_code: tool.exit_code,
                input: content(&tool.input)?,
                output: content(&tool.output)?,
                subagent,
            })
            .with_dedupe_key_opt(dedupe("finished"));
        // Caused by the call's start, so what reads the run knows when it
        // began (its reports are written after).
        let requested = match dedupe("requested") {
            Some(key) => oxplow_db::event_log_store::id_by_dedupe_tx(conn, &key)?,
            None => None,
        };
        match requested {
            Some(id) => finished.with_cause(id),
            None => finished,
        }
    };
    let turn = anchors.turn_id.map(AgentTurnId::new);
    let envelope = envelope.with_anchors(anchors).with_subject([subject]);
    let seq = oxplow_db::event_log_store::append_unique_seq_tx(conn, ev.vocabulary, &envelope)?;
    // A message the call sends to another session, so its receipt can be
    // matched to this turn: once per call (a re-posted hook records
    // nothing), only when the policy let it run, and only with something to
    // match on.
    let allowed = env.decision.as_ref().is_none_or(|d| d.allowed);
    if let (Some(_), true, HookKind::PreToolUse, Some(sent)) = (seq, allowed, env.kind, &tool.sent)
    {
        if !sent.text.trim().is_empty() {
            agent_message_store::record_sent_tx(
                conn,
                &agent_message_store::Sent {
                    thread,
                    session: row.session,
                    turn,
                    call: tool.call_id.as_deref(),
                    recipient: &sent.to,
                    text: &sent.text,
                    notify_when_idle: sent.notify_when_idle,
                    at: Timestamp::now(),
                },
            )?;
        }
    }
    Ok(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxplow_db::{Database, SqliteStreamStore, SqliteThreadStore};
    use oxplow_domain::stores::AgentTurnStore as _;
    use oxplow_domain::stores::{StreamStore, ThreadStore};
    use oxplow_domain::{Stream, StreamKind, Thread};
    use serde_json::json;

    async fn fixture() -> (HookIngestService, ThreadId) {
        let db = Database::in_memory();
        let streams = SqliteStreamStore::new(db.clone());
        let threads = SqliteThreadStore::new(db.clone());
        let now = Timestamp::from_unix_ms(1);
        let s = Stream {
            id: StreamId::new(1),
            kind: StreamKind::Primary,
            title: "p".into(),
            branch: "main".into(),
            branch_ref: "refs/heads/main".into(),
            branch_source: "main".into(),
            worktree_path: "/p".into(),
            working_pane: String::new(),
            talking_pane: String::new(),
            working_session_id: String::new(),
            talking_session_id: String::new(),
            host: oxplow_domain::HostId::LOCAL,
            custom_prompt: None,
            created_at: now,
            updated_at: now,
            archived_at: None,
        };
        streams.upsert(&s).await.unwrap();
        let t = Thread {
            id: ThreadId::new(1),
            stream_id: s.id,
            title: "x".into(),
            sort_index: 0,
            summary: String::new(),
            summary_updated_at: None,
            closed_at: None,
            custom_prompt: None,
            created_at: now,
            updated_at: now,
            archived_at: None,
            mark: None,
        };
        threads.upsert(&t).await.unwrap();
        db.transaction(move |tx| {
            oxplow_db::agent_session_store::insert_tx(
                tx,
                &oxplow_domain::agent_session::NewAgentSession::terminal(t.id, "claude"),
                now,
            )
        })
        .await
        .unwrap();
        let svc = HookIngestService::new(
            db,
            oxplow_domain::vocabulary::VocabularyHandle::core(),
            std::path::PathBuf::from("/p"),
            EventBus::new(),
        );
        (svc, t.id)
    }

    #[tokio::test]
    async fn set_status_logs_once_and_refreshes_the_activity_log() {
        let (svc, tid) = fixture().await;
        for _ in 0..2 {
            svc.set_status(
                &tid,
                Some(first_session()),
                AgentStatusState::AwaitingUser,
                Some("A?".into()),
            )
            .await
            .unwrap();
        }
        // The second call changed nothing: logged once.
        let events = logged(&svc).await;
        assert_eq!(of_type(&events, "agent.status.changed").len(), 1);
    }

    /// The fixture session's status as a freshly started daemon would
    /// read it.
    async fn status(svc: &HookIngestService, tid: ThreadId) -> Option<AgentStatus> {
        use oxplow_domain::stores::AgentStatusStore as _;
        oxplow_db::SqliteAgentStatusStore::new(svc.db.clone(), svc.vocabulary.clone())
            .get(&tid, Some(first_session()))
            .await
            .unwrap()
    }

    fn turns(svc: &HookIngestService) -> oxplow_db::SqliteAgentTurnStore {
        oxplow_db::SqliteAgentTurnStore::new(svc.db.clone())
    }

    /// Every event in the log, oldest first.
    async fn logged(svc: &HookIngestService) -> Vec<oxplow_domain::StoredEvent> {
        oxplow_db::SqliteEventLogStore::new(svc.db.clone(), svc.vocabulary.clone())
            .read_after(0, 1000)
            .await
            .unwrap()
    }

    fn of_type<'a>(
        events: &'a [oxplow_domain::StoredEvent],
        ty: &str,
    ) -> Vec<&'a oxplow_domain::StoredEvent> {
        events
            .iter()
            .filter(|e| e.envelope.event_type == ty)
            .collect()
    }

    fn hook(
        kind: HookKind,
        tid: ThreadId,
        session: Option<&str>,
        body: serde_json::Value,
    ) -> HookEnvelope {
        HookEnvelope {
            session_title: None,
            turn_run: None,
            kind,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: session.map(str::to_string),
            payload_json: body.to_string(),
            prompt: body
                .get("prompt")
                .and_then(|p| p.as_str())
                .map(Prompt::person),
            decision: None,
            reading: crate::test_fixtures::claude_reading(&body),
            tool: crate::test_fixtures::claude_tool(kind, &body),
            subagent: None,
            harness_turn: None,
        }
    }

    /// The session the fixture opens with its thread.
    fn first_session() -> oxplow_domain::AgentSessionId {
        oxplow_domain::AgentSessionId::new(1)
    }

    /// A hook from agent session `ses` (`X-Oxplow-Session`).
    fn hook_in(
        kind: HookKind,
        tid: ThreadId,
        ses: oxplow_domain::AgentSessionId,
        session: Option<&str>,
        body: serde_json::Value,
    ) -> HookEnvelope {
        HookEnvelope {
            agent_session_id: Some(ses),
            ..hook(kind, tid, session, body)
        }
    }

    /// Open another session on `thread`, after the ones it has.
    async fn open_session(
        svc: &HookIngestService,
        thread: ThreadId,
    ) -> oxplow_domain::AgentSessionId {
        svc.db
            .transaction(move |tx| {
                oxplow_db::agent_session_store::insert_tx(
                    tx,
                    &oxplow_domain::agent_session::NewAgentSession::terminal(thread, "claude"),
                    Timestamp::now(),
                )
            })
            .await
            .unwrap()
            .id
    }

    /// The agent session each `agent.prompt.submitted` was anchored to.
    async fn prompt_sessions(
        svc: &HookIngestService,
    ) -> Vec<Option<oxplow_domain::AgentSessionId>> {
        of_type(&logged(svc).await, "agent.prompt.submitted")
            .iter()
            .map(|e| e.envelope.anchors.agent_session_id)
            .collect()
    }

    /// The open turns and the session each runs in.
    async fn open_turns(
        svc: &HookIngestService,
        tid: ThreadId,
    ) -> Vec<Option<oxplow_domain::AgentSessionId>> {
        let mut open: Vec<_> = turns(svc)
            .list_open(&tid)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.agent_session_id)
            .collect();
        open.sort_by_key(|s| s.map(|s| s.value()));
        open
    }

    /// A subagent hook from `sid`: a start or stop naming `id`, or (with
    /// `UserPromptSubmit`) its hand-back.
    fn subagent_hook(kind: HookKind, tid: ThreadId, sid: &str, id: &str) -> HookEnvelope {
        let subagent = Subagent {
            id: id.into(),
            kind: Some("general-purpose".into()),
        };
        // A prompt from a subagent is its hand-back.
        let handback = kind == HookKind::UserPromptSubmit;
        HookEnvelope {
            prompt: handback.then(|| Prompt::Handback {
                subagent: subagent.clone(),
                text: format!("<agent-message from=\"{id}\">done</agent-message>"),
            }),
            subagent: (!handback).then_some(subagent),
            ..hook(kind, tid, Some(sid), json!({}))
        }
    }

    /// A compaction is logged on the open turn with its trigger and its
    /// summary (kept by hash), changes no status, and one with no summary
    /// or trigger is still a compaction.
    #[tokio::test]
    async fn a_compaction_is_logged_with_its_trigger_and_summary() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::PostCompact,
            tid,
            Some("h1"),
            json!({"trigger": "auto", "compact_summary": "We were fixing the build."}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(HookKind::PostCompact, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        let events = logged(&svc).await;
        let compacted = of_type(&events, "agent.context.compacted");
        assert_eq!(compacted.len(), 2);
        let first = &compacted[0].envelope.payload;
        assert_eq!(first["trigger"], "auto");
        assert!(first["turn"].as_str().unwrap().starts_with("trn"));
        assert_eq!(first["summary"]["size"], 25);
        let bare = &compacted[1].envelope.payload;
        assert!(bare.get("trigger").is_none() && bare.get("summary").is_none());
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Running)
        );
    }

    /// The subagent each finished tool call names.
    async fn finished_subagents(svc: &HookIngestService) -> Vec<(String, Option<String>)> {
        of_type(&logged(svc).await, "agent.tool.finished")
            .iter()
            .map(|e| {
                (
                    e.envelope.payload["tool"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    e.envelope.payload["subagent"]["id"]
                        .as_str()
                        .map(str::to_string),
                )
            })
            .collect()
    }

    /// A call the harness doesn't attribute, inside a subagent call
    /// (requested, not finished) of the session's open turn, is that
    /// subagent's, named by the call's id; the subagent call itself and a
    /// call after it are the session's own.
    #[tokio::test]
    async fn a_call_inside_a_subagent_call_is_the_subagents() {
        let (svc, tid) = fixture().await;
        let task = json!({"tool_name": "Task", "tool_input": {"description": "count"}, "tool_use_id": "toolu_t"});
        let read = json!({"tool_name": "Read", "tool_input": {"file_path": "/p/a.txt"}, "tool_use_id": "toolu_r"});
        let ls =
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_b"});
        for (kind, body) in [
            (HookKind::UserPromptSubmit, json!({"prompt": "go"})),
            (HookKind::PreToolUse, task.clone()),
            (HookKind::PreToolUse, read.clone()),
            (HookKind::PostToolUse, read),
            (HookKind::PostToolUse, task),
            (HookKind::PreToolUse, ls.clone()),
            (HookKind::PostToolUse, ls),
        ] {
            svc.ingest(hook(kind, tid, Some("h1"), body)).await.unwrap();
        }
        assert_eq!(
            finished_subagents(&svc).await,
            vec![
                ("Read".into(), Some("toolu_t".into())),
                ("Task".into(), None),
                ("Bash".into(), None)
            ]
        );
    }

    /// The slot's bindings follow the conversations its prompts name: the
    /// first is `started`, another the harness moved it to `switched`, and
    /// the new one after a fork launch `forked`. A title the harness gives
    /// the conversation a prompt names is the slot's native title, and it
    /// isn't carried to the next.
    #[tokio::test]
    async fn a_slot_records_its_conversations_and_their_titles() {
        let (svc, tid) = fixture().await;
        let prompt = |id: &str, title: Option<&str>| HookEnvelope {
            session_title: title.map(str::to_string),
            turn_run: None,
            reading: Default::default(),
            ..hook(
                HookKind::UserPromptSubmit,
                tid,
                Some(id),
                json!({"prompt": "go"}),
            )
        };
        let slot = |svc: &HookIngestService| {
            let db = svc.db.clone();
            async move {
                db.read(
                    |c| Ok(oxplow_db::agent_session_store::get_tx(c, first_session())?.unwrap()),
                )
                .await
                .unwrap()
            }
        };
        svc.ingest(prompt("c1", Some("Login fix"))).await.unwrap();
        assert_eq!(slot(&svc).await.native_title, "Login fix");
        svc.ingest(prompt("c2", None)).await.unwrap();
        let now = slot(&svc).await;
        assert_eq!(
            (now.resume_session_id.as_str(), now.native_title.as_str()),
            ("c2", "")
        );
        svc.ingest(prompt("c1", Some("Back again"))).await.unwrap();
        assert_eq!(slot(&svc).await.native_title, "Back again");
        svc.db
            .transaction(|tx| {
                oxplow_db::agent_session_store::bind_tx(
                    tx,
                    first_session(),
                    "c2",
                    BindingOrigin::Switched,
                    Timestamp::now(),
                )?;
                oxplow_db::agent_session_store::set_fork_next_tx(
                    tx,
                    first_session(),
                    true,
                    Timestamp::now(),
                )
            })
            .await
            .unwrap();
        svc.ingest(prompt("c3", None)).await.unwrap();
        let origins: Vec<(String, String)> = svc
            .db
            .read(|c| {
                let mut st = c
                    .prepare("SELECT native_id, origin FROM agent_session_binding ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(oxplow_db::map_sql_err)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(oxplow_db::map_sql_err)?;
                Ok(rows)
            })
            .await
            .unwrap();
        let origins: Vec<(&str, &str)> = origins
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(
            origins,
            [
                ("c1", "started"),
                ("c2", "switched"),
                ("c1", "switched"),
                ("c2", "switched"),
                ("c3", "forked")
            ]
        );
        assert!(!slot(&svc).await.fork_next);
    }

    /// A fork opens a new session on the conversation it forks with
    /// `fork_next` set while the source stays on it. The copy's first
    /// prompt (from the new session, which names itself) binds the NEW
    /// session to the copy, `forked`; the source keeps its conversation.
    #[tokio::test]
    async fn a_fork_launch_binds_the_new_session_not_the_source() {
        use oxplow_domain::agent_session::NewAgentSession;
        let (svc, tid) = fixture().await;
        let prompt = |ses, id: &str| {
            hook_in(
                HookKind::UserPromptSubmit,
                tid,
                ses,
                Some(id),
                json!({"prompt": "go"}),
            )
        };
        let source = first_session();
        svc.ingest(prompt(source, "c1")).await.unwrap();
        let new = svc
            .db
            .transaction(move |tx| {
                let now = Timestamp::now();
                let s = oxplow_db::agent_session_store::insert_tx(
                    tx,
                    &NewAgentSession::terminal(tid, "claude"),
                    now,
                )?;
                oxplow_db::agent_session_store::bind_fork_tx(tx, s.id, "c1", now)?;
                Ok(s.id)
            })
            .await
            .unwrap();
        svc.ingest(prompt(new, "c2")).await.unwrap();
        let get = |id| {
            let db = svc.db.clone();
            async move {
                db.read(move |c| Ok(oxplow_db::agent_session_store::get_tx(c, id)?.unwrap()))
                    .await
                    .unwrap()
            }
        };
        let (n, o) = (get(new).await, get(source).await);
        assert_eq!(
            (n.resume_session_id.as_str(), n.fork_next),
            ("c2", false),
            "the new session is on the copy"
        );
        assert_eq!(
            (o.resume_session_id.as_str(), o.fork_next),
            ("c1", false),
            "the source is untouched"
        );
        let origin: String = svc
            .db
            .read(move |c| {
                c.query_row(
                    "SELECT origin FROM agent_session_binding
                      WHERE agent_session_id = ?1 AND native_id = 'c2'",
                    [new.value()],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(origin, "forked");
    }

    /// The harness session a session resumes is the one its own prompts
    /// name: a tool hook from a child session (opencode's subagent) logs
    /// no session start and leaves the resume pointer alone.
    #[tokio::test]
    async fn a_child_sessions_tool_hook_leaves_the_resume_pointer() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("ses_parent"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        let read = json!({"tool_name": "Read", "tool_input": {"file_path": "/p/a.txt"}, "tool_use_id": "c1"});
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("ses_child"), read))
            .await
            .unwrap();
        let resume = svc
            .db
            .read(|c| {
                Ok(oxplow_db::agent_session_store::get_tx(c, first_session())?
                    .map(|s| s.resume_session_id))
            })
            .await
            .unwrap();
        assert_eq!(resume.as_deref(), Some("ses_parent"));
        assert_eq!(
            of_type(&logged(&svc).await, "agent.session.started").len(),
            1
        );
    }

    /// Any hook from a session stamps when it was last seen.
    #[tokio::test]
    async fn a_hook_stamps_when_its_session_was_last_seen() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        let seen = svc
            .db
            .read(|c| {
                Ok(oxplow_db::agent_session_store::get_tx(c, first_session())?
                    .and_then(|s| s.last_seen_at))
            })
            .await
            .unwrap();
        assert!(seen.is_some());
    }

    /// A subagent whose job was lost (its process went) no longer keeps the
    /// session working at a Stop.
    #[tokio::test]
    async fn a_lost_subagent_does_not_keep_the_session_running() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.db
            .transaction(|tx| {
                agent_job_store::lose_all_unreported_tx(tx, Timestamp::now()).map(|_| ())
            })
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            Some("h1"),
            json!({"last_assistant_message": "done"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Idle),
            "its subagent was lost"
        );
    }

    /// An Escape the UI recorded as an interrupt ended the turn, but the
    /// agent went on: its next call to start (a `PreToolUse`) reopens a
    /// turn and the session runs again. A call's late finish (Codex's
    /// background command failing after its turn was interrupted) does not.
    #[tokio::test]
    async fn a_call_after_a_recorded_escape_reopens_a_turn() {
        let (svc, tid) = fixture().await;
        let bash =
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_a"});
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        // A late finish is no sign the agent goes on.
        svc.ingest(hook(HookKind::PostToolUse, tid, Some("h1"), bash.clone()))
            .await
            .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("h1"), bash))
            .await
            .unwrap();
        assert_eq!(turns(&svc).list_open(&tid).await.unwrap().len(), 1);
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Running)
        );
    }

    /// A turn a harness itself reported interrupted (a Stop) is over: a call
    /// after it opens no turn.
    #[tokio::test]
    async fn a_call_after_a_reported_interrupt_opens_no_turn() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(HookEnvelope {
            turn_run: Some(TurnRun {
                outcome: Some(TurnOutcome::Interrupted),
                ..TurnRun::default()
            }),
            ..hook(HookKind::Stop, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();
        let bash =
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_a"});
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("h1"), bash))
            .await
            .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
    }

    /// A background subagent outlives its parent's turn: the Stop leaves
    /// the session working; its hand-back is no person's prompt — the work
    /// on it is a turn with none — and the subagent finishes once, though
    /// its `SubagentStop` follows the hand-back.
    #[tokio::test]
    async fn a_background_subagent_hands_back_without_a_prompt() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            Some("h1"),
            json!({"last_assistant_message": "started it"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Running),
            "a subagent is still at work"
        );
        svc.ingest(subagent_hook(HookKind::UserPromptSubmit, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStop, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            Some("h1"),
            json!({"last_assistant_message": "4 lines"}),
        ))
        .await
        .unwrap();
        let events = logged(&svc).await;
        assert_eq!(
            of_type(&events, "agent.prompt.submitted").len(),
            2,
            "the person's and the hand-back"
        );
        assert_eq!(of_type(&events, "agent.subagent.started").len(), 1);
        assert_eq!(of_type(&events, "agent.subagent.finished").len(), 1);
        let all = turns(&svc).list_for_thread(&tid, 10).await.unwrap();
        let mut sources: Vec<_> = all.iter().map(|t| (t.source, t.prompt.clone())).collect();
        sources.sort_by_key(|(_, p)| p.clone());
        assert_eq!(
            sources,
            [
                (
                    Some(TurnSource::Subagent),
                    "<agent-message from=\"afd\">done</agent-message>".to_string()
                ),
                (Some(TurnSource::Person), "go".to_string()),
            ]
        );
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Idle)
        );
    }

    /// Another session's message is no person's prompt: it opens a turn of
    /// its own (source `peer`, the message its text), is logged with its
    /// sender, and ends with the Stop like any turn. One arriving in an
    /// open turn opens none.
    #[tokio::test]
    async fn a_peers_message_opens_a_turn_of_its_own_with_its_text() {
        let (svc, tid) = fixture().await;
        let peer = |from: &str| HookEnvelope {
            prompt: Some(Prompt::PeerMessage {
                from: from.into(),
                socket: Some("uds:/tmp/cc-socks/21663.sock".into()),
                message: Some("hi".into()),
                text: format!(
                    "<cross-session-message from-name=\"{from}\">hi</cross-session-message>"
                ),
                idle_notice: false,
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        };
        svc.ingest(peer("oxplow-main")).await.unwrap();
        assert_eq!(
            status(&svc, tid).await.map(|s| s.state),
            Some(AgentStatusState::Running)
        );
        let all = turns(&svc).list_for_thread(&tid, 10).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].source, Some(TurnSource::Peer));
        assert!(all[0].prompt.contains(">hi</"), "the message is kept");
        svc.ingest(peer("oxplow-other")).await.unwrap();
        assert_eq!(
            turns(&svc).list_for_thread(&tid, 10).await.unwrap().len(),
            1
        );
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            Some("h1"),
            json!({"last_assistant_message": "done"}),
        ))
        .await
        .unwrap();
        // Both deliveries are logged with their sender, the second inside
        // the turn the first opened.
        let events = logged(&svc).await;
        let received = of_type(&events, "agent.prompt.submitted");
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].envelope.payload["source"], "peer");
        assert_eq!(received[0].envelope.payload["sender"], "oxplow-main");
        assert_eq!(received[1].envelope.payload["sender"], "oxplow-other");
        assert_eq!(received[1].envelope.payload["reprompt"], true);
        assert_eq!(
            received[0].envelope.payload["turn"],
            received[1].envelope.payload["turn"]
        );
        // The turn says where it came from.
        let from: Option<String> = svc
            .db
            .read(|c| {
                c.query_row("SELECT sender FROM v_agent_turn", [], |r| r.get(0))
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(from.as_deref(), Some("oxplow-main"));
    }

    /// Two sessions in one thread run their own turns: a Stop in one
    /// closes only its turn.
    #[tokio::test]
    async fn a_stop_closes_only_its_own_sessions_turn() {
        let (svc, tid) = fixture().await;
        let (a, b) = (first_session(), open_session(&svc, tid).await);
        for (ses, sid) in [(a, "ha"), (b, "hb")] {
            svc.ingest(hook_in(
                HookKind::UserPromptSubmit,
                tid,
                ses,
                Some(sid),
                json!({"prompt": "go"}),
            ))
            .await
            .unwrap();
        }
        assert_eq!(open_turns(&svc, tid).await, vec![Some(a), Some(b)]);
        svc.ingest(hook_in(HookKind::Stop, tid, a, Some("ha"), json!({})))
            .await
            .unwrap();
        assert_eq!(open_turns(&svc, tid).await, vec![Some(b)]);
    }

    /// A process starting in one session interrupts that session's turn,
    /// not the other's.
    #[tokio::test]
    async fn a_session_start_leaves_another_sessions_turn_open() {
        let (svc, tid) = fixture().await;
        let (a, b) = (first_session(), open_session(&svc, tid).await);
        for (ses, sid) in [(a, "ha"), (b, "hb")] {
            svc.ingest(hook_in(
                HookKind::UserPromptSubmit,
                tid,
                ses,
                Some(sid),
                json!({"prompt": "go"}),
            ))
            .await
            .unwrap();
        }
        svc.ingest(hook_in(
            HookKind::SessionStart,
            tid,
            a,
            Some("ha2"),
            json!({"source": "startup"}),
        ))
        .await
        .unwrap();
        assert_eq!(open_turns(&svc, tid).await, vec![Some(b)]);
    }

    /// Which session a hook came from: the header names it; else the
    /// harness's session id finds the session it resumes; else the thread's
    /// newest open session. A header naming another thread's session is
    /// ignored.
    #[tokio::test]
    async fn the_header_beats_the_harness_id_which_beats_the_newest_session() {
        let (svc, tid) = fixture().await;
        let (a, b) = (first_session(), open_session(&svc, tid).await);
        let prompt = |sid: Option<&str>| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                sid,
                json!({"prompt": "go"}),
            )
        };
        // A's first hook makes "ha" its resume id.
        svc.ingest(HookEnvelope {
            agent_session_id: Some(a),
            ..prompt(Some("ha"))
        })
        .await
        .unwrap();
        // No header: "ha" is A's, though B is newer.
        svc.ingest(prompt(Some("ha"))).await.unwrap();
        // The header wins over the harness id (B stays off "ha": A holds it).
        svc.ingest(HookEnvelope {
            agent_session_id: Some(b),
            ..prompt(Some("ha"))
        })
        .await
        .unwrap();
        // Neither: the newest open session.
        svc.ingest(prompt(None)).await.unwrap();
        // Another thread's session in the header: ignored, so the newest
        // open session again.
        let other = svc
            .db
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                       VALUES (2, 1, 'y', 't', 't')",
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .map(|_| ThreadId::new(2))
            .unwrap();
        let foreign = open_session(&svc, other).await;
        svc.ingest(HookEnvelope {
            agent_session_id: Some(foreign),
            ..prompt(None)
        })
        .await
        .unwrap();
        assert_eq!(
            prompt_sessions(&svc).await,
            vec![Some(a), Some(a), Some(b), Some(b), Some(b)]
        );
    }

    /// A process exit (the PTY's SessionEnd, naming only the agent
    /// session) closes that session's turn and ends the harness session it
    /// resumes — once: not again when the harness already ended it.
    #[tokio::test]
    async fn a_process_exit_ends_its_session_once() {
        let (svc, tid) = fixture().await;
        let a = first_session();
        let exit = || HookEnvelope {
            agent_session_id: Some(a),
            ..hook(HookKind::SessionEnd, tid, None, json!({"reason": "exit"}))
        };
        svc.ingest(hook_in(
            HookKind::UserPromptSubmit,
            tid,
            a,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(exit()).await.unwrap();
        assert!(open_turns(&svc, tid).await.is_empty());
        let events = logged(&svc).await;
        let ended = of_type(&events, "agent.session.ended");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].envelope.payload["session"], "h1");
        assert_eq!(ended[0].envelope.payload["reason"], "exit");
        assert_eq!(ended[0].envelope.anchors.agent_session_id, Some(a));
        assert!(ended[0]
            .envelope
            .subject
            .contains(&oxplow_domain::uri::build::agent_session_uri(a)));

        // The harness ends it itself, then its process exits: one more.
        svc.ingest(hook_in(
            HookKind::SessionStart,
            tid,
            a,
            Some("h1"),
            json!({"source": "resume"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook_in(
            HookKind::SessionEnd,
            tid,
            a,
            Some("h1"),
            json!({"reason": "other"}),
        ))
        .await
        .unwrap();
        svc.ingest(exit()).await.unwrap();
        assert_eq!(of_type(&logged(&svc).await, "agent.session.ended").len(), 2);
    }

    /// A hook on a thread with no session (an agent oxplow didn't start)
    /// records with the thread's anchors and no session.
    #[tokio::test]
    async fn a_hook_with_no_session_records_none() {
        let (svc, tid) = fixture().await;
        svc.db
            .transaction(|tx| {
                tx.execute_batch("DELETE FROM agent_session")
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("x"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        assert_eq!(prompt_sessions(&svc).await, vec![None]);
        assert_eq!(open_turns(&svc, tid).await, vec![None]);
    }

    /// P3.3: a finished tool call is an `agent.tool.finished` anchored to
    /// stream, thread, agent session and turn, with its input and output
    /// stored by hash and its path made worktree-relative.
    #[tokio::test]
    async fn a_finished_tool_is_logged_with_four_anchors_and_its_content() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("s1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::PostToolUse,
            tid,
            Some("s1"),
            json!({
                "tool_name": "Edit",
                "tool_use_id": "tu1",
                "tool_input": {"file_path": "/p/src/a.rs", "old_string": "a", "new_string": "b"},
                "tool_response": {"filePath": "/p/src/a.rs"}
            }),
        ))
        .await
        .unwrap();
        let events = logged(&svc).await;
        let finished = of_type(&events, "agent.tool.finished");
        assert_eq!(finished.len(), 1);
        let e = &finished[0].envelope;
        let turn = turns(&svc).list_open(&tid).await.unwrap()[0].id.value();
        assert_eq!(e.anchors.stream_id.map(|s| s.value()), Some(1));
        assert_eq!(e.anchors.thread_id, Some(tid));
        assert_eq!(e.anchors.turn_id, Some(turn));
        assert_eq!(e.anchors.agent_session_id, Some(first_session()));
        assert_eq!(e.payload["tool"], "Edit");
        assert_eq!(e.payload["kind"], "edit");
        assert_eq!(e.payload["paths"], json!(["src/a.rs"]));
        assert_eq!(e.payload["ok"], true);
        let hash = e.payload["input"]["hash"].as_str().unwrap().to_string();
        let input = oxplow_db::event_content_store::read(&svc.db, &hash)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&input).unwrap()["new_string"],
            "b"
        );
        assert!(e.payload["output"]["hash"].is_string());
        // The same hook posted again (a harness retry) logs nothing new.
        svc.ingest(hook(
            HookKind::PostToolUse,
            tid,
            Some("s1"),
            json!({"tool_name": "Edit", "tool_use_id": "tu1", "tool_input": {"file_path": "src/a.rs"}}),
        ))
        .await
        .unwrap();
        assert_eq!(of_type(&logged(&svc).await, "agent.tool.finished").len(), 1);
    }

    /// a call's `agent.tool.finished` is caused by its
    /// `agent.tool.requested` (one tool use id), so what reads the run
    /// knows when it started.
    #[tokio::test]
    async fn a_finished_tool_call_is_caused_by_its_request() {
        let (svc, tid) = fixture().await;
        for kind in [HookKind::PreToolUse, HookKind::PostToolUse] {
            svc.ingest(hook(
                kind,
                tid,
                Some("s1"),
                json!({"tool_name": "Bash", "tool_use_id": "tu9", "tool_input": {"command": "cargo test"}}),
            ))
            .await
            .unwrap();
        }
        let events = logged(&svc).await;
        let requested = of_type(&events, "agent.tool.requested");
        let finished = of_type(&events, "agent.tool.finished");
        assert_eq!(
            finished[0].envelope.cause.as_ref(),
            Some(&requested[0].envelope.id)
        );
    }

    /// A PreToolUse the policy refused is logged with its decision.
    #[tokio::test]
    async fn a_denied_request_is_logged_as_denied() {
        let (svc, tid) = fixture().await;
        let mut env = hook(
            HookKind::PreToolUse,
            tid,
            None,
            json!({"tool_name": "Write", "tool_input": {"file_path": "src/b.rs", "content": "x"}}),
        );
        env.decision = Some(ToolDecision {
            allowed: false,
            reason: Some("the thread is closed".into()),
        });
        svc.ingest(env).await.unwrap();
        let events = logged(&svc).await;
        let requested = of_type(&events, "agent.tool.requested");
        assert_eq!(requested.len(), 1);
        let p = &requested[0].envelope.payload;
        assert_eq!(
            (
                p["tool"].as_str(),
                p["decision"].as_str(),
                p["reason"].as_str()
            ),
            (Some("Write"), Some("denied"), Some("the thread is closed"))
        );
    }

    /// A session id seen for the first time starts a session (once), and
    /// becomes the thread's resume id; `/clear` of that session ends it.
    #[tokio::test]
    async fn sessions_are_tracked_by_the_ingest() {
        let (svc, tid) = fixture().await;
        for _ in 0..2 {
            svc.ingest(hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("s1"),
                json!({"prompt": "go"}),
            ))
            .await
            .unwrap();
        }
        let started = of_type(&logged(&svc).await, "agent.session.started")
            .into_iter()
            .map(|e| e.envelope.payload.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            started,
            vec![json!({"session": "s1", "thread": "thr1", "harness": "claude", "resumed": false})]
        );
        let resume = || async {
            let db = svc.db.clone();
            db.transaction(move |c| {
                c.query_row(
                    "SELECT resume_session_id FROM agent_session WHERE thread_id = 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .map_err(|e| DomainError::Storage(e.to_string()))
            })
            .await
            .unwrap()
        };
        assert_eq!(resume().await, "s1");
        // An exit that isn't a clear keeps the resume id; a clear of a
        // stale session keeps it too; a clear of the resume session drops it.
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("s1"),
            json!({"reason": "other"}),
        ))
        .await
        .unwrap();
        assert_eq!(resume().await, "s1");
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("old"),
            json!({"reason": "clear"}),
        ))
        .await
        .unwrap();
        assert_eq!(resume().await, "s1");
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("s1"),
            json!({"reason": "clear"}),
        ))
        .await
        .unwrap();
        assert_eq!(resume().await, "");
        let ended = of_type(&logged(&svc).await, "agent.session.ended").len();
        assert_eq!(ended, 3, "every end is logged, s1's exit and its clear");
    }

    /// a session that ends without a Stop (an exit mid-turn) closes
    /// its own open turn — `session_ended` — so the turn
    /// doesn't hold the quiet-period trigger open forever. Another
    /// session's end leaves it alone.
    #[tokio::test]
    async fn a_session_ending_mid_turn_closes_its_turn() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("s1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        let open = |svc: &HookIngestService| {
            let db = svc.db.clone();
            async move {
                db.read(move |c| oxplow_db::agent_stores::open_turn_ids_tx(c, tid))
                    .await
                    .unwrap()
            }
        };
        assert_eq!(open(&svc).await.len(), 1);
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("other"),
            json!({"reason": "other"}),
        ))
        .await
        .unwrap();
        assert_eq!(open(&svc).await.len(), 1, "another session's end");
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("s1"),
            json!({"reason": "prompt_input_exit"}),
        ))
        .await
        .unwrap();
        assert!(open(&svc).await.is_empty());
        let events = logged(&svc).await;
        let ended = of_type(&events, "agent.turn.ended");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].envelope.payload["outcome"], "session_ended");
        let status = of_type(&events, "agent.status.changed");
        assert_eq!(status.last().unwrap().envelope.payload["state"], "stopped");
    }

    /// a turn a session end or a restart closes keeps its
    /// transcript, so its tokens are recorded as its own — the session's
    /// own file, for a resume of that session; another session's file is
    /// someone else's.
    #[tokio::test]
    async fn a_turn_closed_by_its_session_keeps_its_transcript() {
        let (svc, tid) = fixture().await;
        let prompt = |sid: &'static str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some(sid),
                json!({"prompt": "go"}),
            )
        };
        svc.ingest(prompt("s1")).await.unwrap();
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("s1"),
            json!({"reason": "prompt_input_exit", "transcript_path": "/s1.jsonl"}),
        ))
        .await
        .unwrap();
        // A resume of s1 closes its open turn with s1's file…
        svc.ingest(prompt("s1")).await.unwrap();
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s1"),
            json!({"source": "resume", "transcript_path": "/s1.jsonl"}),
        ))
        .await
        .unwrap();
        // …a new session's start closes s1's with none of its own.
        svc.ingest(prompt("s1")).await.unwrap();
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s2"),
            json!({"source": "startup", "transcript_path": "/s2.jsonl"}),
        ))
        .await
        .unwrap();
        let events = logged(&svc).await;
        let paths: Vec<serde_json::Value> = of_type(&events, "agent.turn.ended")
            .iter()
            .map(|e| e.envelope.payload["transcript_path"].clone())
            .collect();
        assert_eq!(
            paths,
            vec![
                json!("/s1.jsonl"),
                json!("/s1.jsonl"),
                serde_json::Value::Null
            ]
        );
    }

    /// Every prompt is logged — one inside an open turn is a re-prompt —
    /// and status moves are logged once per transition.
    #[tokio::test]
    async fn prompts_and_status_transitions_are_logged() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            None,
            json!({"prompt": "a"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            None,
            json!({"prompt": "b"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            None,
            json!({"transcript_path": "/t.jsonl"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(HookKind::Stop, tid, None, json!({})))
            .await
            .unwrap();
        let events = logged(&svc).await;
        let reprompts: Vec<bool> = of_type(&events, "agent.prompt.submitted")
            .iter()
            .map(|e| e.envelope.payload["reprompt"].as_bool().unwrap())
            .collect();
        assert_eq!(reprompts, vec![false, true]);
        let states: Vec<String> = of_type(&events, "agent.status.changed")
            .iter()
            .map(|e| e.envelope.payload["state"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(states, vec!["running", "idle"]);
        let ended = of_type(&events, "agent.turn.ended");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].envelope.v, 5);
        assert_eq!(ended[0].envelope.payload["transcript_path"], "/t.jsonl");
    }

    #[tokio::test]
    async fn a_prompt_opens_a_turn_and_a_stop_closes_it() {
        // The Work panel's live turn rows re-read `v_agent_turn`.
        let (svc, tid) = fixture().await;
        let open = |svc: &HookIngestService| {
            let db = svc.db.clone();
            async move {
                db.read(|c| {
                    c.query_row(
                        "SELECT count(*) FROM agent_turn WHERE ended_at IS NULL",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        let envelope = |kind, prompt: Option<&str>| HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: prompt.map(Prompt::person),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        svc.ingest(envelope(HookKind::UserPromptSubmit, Some("p")))
            .await
            .unwrap();
        assert_eq!(open(&svc).await, 1);
        let closed = svc.ingest(envelope(HookKind::Stop, None)).await.unwrap();
        assert!(closed.closed_turn.is_some());
        assert_eq!(open(&svc).await, 0);
        // A Stop with nothing open closes nothing.
        let again = svc.ingest(envelope(HookKind::Stop, None)).await.unwrap();
        assert!(again.closed_turn.is_none());
    }

    /// The model and effort the sender read from a Stop (its harness's
    /// mapping, or the chat host's) are on the turn it closes.
    #[tokio::test]
    async fn a_stop_records_the_model_and_effort_on_its_turn() {
        let (svc, tid) = fixture().await;
        let envelope = |kind, prompt: Option<&str>, turn_run| HookEnvelope {
            session_title: None,
            turn_run,
            reading: Default::default(),
            kind,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: prompt.map(Prompt::person),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        let ran_on = || {
            let db = svc.db.clone();
            async move {
                db.read(|c| {
                    c.query_row(
                        "SELECT model, effort, context_tokens, context_window
                           FROM v_agent_turn ORDER BY id DESC LIMIT 1",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, Option<i64>>(2)?,
                                r.get::<_, Option<i64>>(3)?,
                            ))
                        },
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        svc.ingest(envelope(HookKind::UserPromptSubmit, Some("p"), None))
            .await
            .unwrap();
        let run = TurnRun {
            model: Some("claude-opus-4-8".into()),
            effort: Some("high".into()),
            context_tokens: Some(52_000),
            context_window: Some(200_000),
            ..TurnRun::default()
        };
        svc.ingest(envelope(HookKind::Stop, None, Some(run)))
            .await
            .unwrap();
        assert_eq!(
            ran_on().await,
            (
                Some("claude-opus-4-8".into()),
                Some("high".into()),
                Some(52_000),
                Some(200_000)
            )
        );
        // A harness that says nothing leaves both unset.
        svc.ingest(envelope(HookKind::UserPromptSubmit, Some("q"), None))
            .await
            .unwrap();
        svc.ingest(envelope(HookKind::Stop, None, None))
            .await
            .unwrap();
        assert_eq!(ran_on().await, (None, None, None, None));
    }

    /// A Stop whose harness says the turn was aborted or failed stores that
    /// outcome (and the harness's words for an error), not `completed`; a
    /// Stop that says nothing stays `completed`.
    #[tokio::test]
    async fn a_stop_stores_the_outcome_its_harness_reports() {
        let (svc, tid) = fixture().await;
        let envelope = |kind, prompt: Option<&str>, turn_run| HookEnvelope {
            session_title: None,
            turn_run,
            reading: Default::default(),
            kind,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: prompt.map(Prompt::person),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        let ended = || {
            let db = svc.db.clone();
            async move {
                db.read(|c| {
                    c.query_row(
                        "SELECT outcome, error FROM v_agent_turn ORDER BY id DESC LIMIT 1",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                    )
                    .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        let cases = [
            (None, ("completed", None)),
            (
                Some(TurnRun {
                    outcome: Some(TurnOutcome::Interrupted),
                    ..TurnRun::default()
                }),
                ("interrupted", None),
            ),
            (
                Some(TurnRun {
                    outcome: Some(TurnOutcome::Errored),
                    error: Some("APIError: overloaded".into()),
                    ..TurnRun::default()
                }),
                ("errored", Some("APIError: overloaded")),
            ),
        ];
        for (run, (outcome, error)) in cases {
            svc.ingest(envelope(HookKind::UserPromptSubmit, Some("p"), None))
                .await
                .unwrap();
            svc.ingest(envelope(HookKind::Stop, None, run))
                .await
                .unwrap();
            assert_eq!(
                ended().await,
                (outcome.to_string(), error.map(str::to_string))
            );
        }
    }

    #[tokio::test]
    async fn user_prompt_opens_turn_and_marks_running() {
        let (svc, tid) = fixture().await;
        let env = HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::UserPromptSubmit,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: Some("sess".into()),
            payload_json: "{}".into(),
            prompt: Some("do the thing".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        svc.ingest(env).await.unwrap();
        // Spot-check via stores.
        let turns = turns(&svc).list_open(&tid).await.unwrap();
        assert_eq!(turns.len(), 1);
        let status = status(&svc, tid).await.unwrap();
        assert_eq!(status.state, AgentStatusState::Running);
    }

    #[tokio::test]
    async fn stop_closes_turn_and_marks_idle() {
        let (svc, tid) = fixture().await;
        // Open a turn first.
        let prompt_env = HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::UserPromptSubmit,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: Some("do".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        svc.ingest(prompt_env).await.unwrap();
        let stop = HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::Stop,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: None,
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        svc.ingest(stop).await.unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        let status = status(&svc, tid).await.unwrap();
        assert_eq!(status.state, AgentStatusState::Idle);
    }

    #[tokio::test]
    async fn interrupt_closes_open_turn() {
        let (svc, tid) = fixture().await;
        svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::UserPromptSubmit,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: Some("p".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        })
        .await
        .unwrap();
        svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::Interrupt,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: None,
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        })
        .await
        .unwrap();
        let status = status(&svc, tid).await.unwrap();
        assert_eq!(status.state, AgentStatusState::Stopped);
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
    }

    /// Records each turn-end take it finishes; a take takes a while, as
    /// one behind a busy database writer does.
    #[derive(Default)]
    struct Takes(std::sync::Mutex<Vec<AgentTurnId>>);

    #[async_trait::async_trait]
    impl crate::turn_snapshots::TurnSnapshots for Takes {
        async fn take_turn_end(&self, _thread: ThreadId, turn: AgentTurnId) {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            self.0.lock().unwrap().push(turn);
        }
    }

    /// A Stop whose caller stops waiting (the hook route's budget ran out)
    /// still finishes: the turn it closed gets its end snapshot.
    #[tokio::test]
    async fn a_stop_finishes_though_its_caller_stops_waiting() {
        let (svc, tid) = fixture().await;
        let takes = std::sync::Arc::new(Takes::default());
        let svc = svc.with_turn_snapshots(takes.clone());
        svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::UserPromptSubmit,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: Some("p".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        })
        .await
        .unwrap();
        let stop = svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::Stop,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: None,
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        });
        // The caller gives up while the take is under way: the ingest's
        // future is dropped.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(20), stop).await;
        for _ in 0..200 {
            if !takes.0.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(takes.0.lock().unwrap().len(), 1, "the turn's end take");
    }

    /// The person's Escape only interrupts a turn that's running: with
    /// none open (the agent stopped, and Escape closed a menu) it changes
    /// nothing, so the thread stays idle rather than stopped.
    #[tokio::test]
    async fn an_interrupt_with_no_open_turn_changes_nothing() {
        let (svc, tid) = fixture().await;
        let hook = |kind, prompt: Option<&str>, payload: serde_json::Value| HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: crate::test_fixtures::claude_reading(&payload),
            kind,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: payload.to_string(),
            prompt: prompt.map(Prompt::person),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        };
        svc.ingest(hook(HookKind::UserPromptSubmit, Some("p"), json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            None,
            json!({"last_assistant_message": "Which one should I use?"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Idle
        );
        let ended = of_type(&logged(&svc).await, "agent.turn.ended").len();
        let out = svc
            .ingest(hook(HookKind::Interrupt, None, json!({})))
            .await
            .unwrap();
        assert_eq!(out.closed_turn, None);
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Idle,
            "still idle"
        );
        assert_eq!(
            of_type(&logged(&svc).await, "agent.turn.ended").len(),
            ended
        );
    }

    #[tokio::test]
    async fn stop_without_open_turn_still_marks_idle() {
        // Out-of-order: a Stop arriving with no open turn (e.g. after
        // a daemon restart dropped the in-memory turn, or a duplicate
        // Stop) must not error — it just lands the status transition.
        let (svc, tid) = fixture().await;
        svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::Stop,
            thread_id: Some(tid),
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: None,
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        })
        .await
        .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        let status = status(&svc, tid).await.unwrap();
        assert_eq!(status.state, AgentStatusState::Idle);
    }

    #[tokio::test]
    async fn envelope_without_thread_id_persists_event_only() {
        let (svc, tid) = fixture().await;
        svc.ingest(HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind: HookKind::UserPromptSubmit,
            thread_id: None,
            stream_id: None,
            agent_session_id: None,
            session_id: None,
            payload_json: "{}".into(),
            prompt: Some("orphan".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        })
        .await
        .unwrap();
        // No turn opened, no status row created — the thread-scoped
        // state machine never ran.
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        assert!(status(&svc, tid).await.is_none());
    }

    #[tokio::test]
    async fn reprompt_while_turn_open_does_not_open_second_turn() {
        let (svc, tid) = fixture().await;
        for prompt in ["first", "mid-turn re-prompt"] {
            svc.ingest(HookEnvelope {
                session_title: None,
                turn_run: None,
                reading: Default::default(),
                kind: HookKind::UserPromptSubmit,
                thread_id: Some(tid),
                stream_id: None,
                agent_session_id: None,
                session_id: None,
                payload_json: "{}".into(),
                prompt: Some(prompt.into()),
                decision: None,
                tool: None,
                subagent: None,
                harness_turn: None,
            })
            .await
            .unwrap();
        }
        let open = turns(&svc).list_open(&tid).await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].prompt, "first");
    }

    /// The derived status the rail would show for the fixture session now.
    async fn derived(svc: &HookIngestService, tid: ThreadId) -> AgentStatusState {
        let recent =
            crate::agent_status_derive::recent_activity(&svc.log, tid, Some(first_session()))
                .await
                .unwrap();
        crate::agent_status_derive::derive_session_status(&recent, None, Timestamp::now())
    }

    #[tokio::test]
    async fn a_resumed_session_resets_a_turn_that_died_without_a_stop() {
        // A turn dies on an API error (no Stop); the pane restarts with
        // `--resume s1`. The session start closes the dead process's turn
        // and the thread reads idle, not running-then-stalled.
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("s1"),
            json!({"prompt": "p"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::PreToolUse,
            tid,
            Some("s1"),
            json!({"tool_name": "Bash", "tool_use_id": "u1"}),
        ))
        .await
        .unwrap();
        assert_eq!(derived(&svc, tid).await, AgentStatusState::Running);
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s1"),
            json!({"source": "resume"}),
        ))
        .await
        .unwrap();
        assert_eq!(derived(&svc, tid).await, AgentStatusState::Idle);
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Idle
        );
        let events = logged(&svc).await;
        let started = of_type(&events, "agent.session.started");
        assert_eq!(started.len(), 2, "first sighting, then the resume");
        assert_eq!(started[1].envelope.payload["resumed"], true);

        // A second restart of the same session logs again.
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s1"),
            json!({"source": "resume"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            of_type(&logged(&svc).await, "agent.session.started").len(),
            3
        );
    }

    #[tokio::test]
    async fn a_compaction_mid_turn_is_not_a_session_start() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("s1"),
            json!({"prompt": "p"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s1"),
            json!({"source": "compact"}),
        ))
        .await
        .unwrap();
        assert_eq!(turns(&svc).list_open(&tid).await.unwrap().len(), 1);
        assert_eq!(derived(&svc, tid).await, AgentStatusState::Running);
        assert_eq!(
            of_type(&logged(&svc).await, "agent.session.started").len(),
            1
        );
    }

    #[tokio::test]
    async fn a_session_start_for_a_new_id_logs_it_once() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("s2"),
            json!({"source": "startup"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("s2"),
            json!({"prompt": "p"}),
        ))
        .await
        .unwrap();
        let events = logged(&svc).await;
        let started = of_type(&events, "agent.session.started");
        assert_eq!(started.len(), 1, "the prompt is not a second sighting");
        assert_eq!(started[0].envelope.payload["resumed"], false);
    }

    #[tokio::test]
    async fn each_end_of_a_resumed_session_is_logged() {
        let (svc, tid) = fixture().await;
        for _ in 0..2 {
            svc.ingest(hook(
                HookKind::SessionStart,
                tid,
                Some("s1"),
                json!({"source": "resume"}),
            ))
            .await
            .unwrap();
            svc.ingest(hook(
                HookKind::SessionEnd,
                tid,
                Some("s1"),
                json!({"reason": "exit"}),
            ))
            .await
            .unwrap();
        }
        assert_eq!(of_type(&logged(&svc).await, "agent.session.ended").len(), 2);
    }

    /// How a final message is worded never parks the thread: one that ends
    /// in a question goes idle like any other. Only a question or plan put
    /// to the person, or a permission prompt, waits on them.
    #[tokio::test]
    async fn a_final_message_ending_in_a_question_does_not_wait() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(HookKind::UserPromptSubmit, tid, None, json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            None,
            json!({ "last_assistant_message": "Done with the parser.\n\nShould I also fix the lexer?" }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::Idle);
        assert_eq!(s.detail, None);
    }

    /// A question or plan the agent puts to the person (AskUserQuestion,
    /// ExitPlanMode) waits on them until it's answered.
    #[tokio::test]
    async fn a_pending_question_tool_waits_until_answered() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(HookKind::UserPromptSubmit, tid, None, json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::PreToolUse,
            tid,
            None,
            json!({ "tool_name": "AskUserQuestion",
                    "tool_input": { "questions": [{ "question": "Which store?" }] } }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::AwaitingUser);
        assert_eq!(s.detail.as_deref(), Some("Which store?"));
        svc.ingest(hook(
            HookKind::PostToolUse,
            tid,
            None,
            json!({ "tool_name": "AskUserQuestion" }),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Running
        );
    }

    /// A permission prompt (Claude's Notification hook) waits on the
    /// person until the tool runs; an idle reminder doesn't.
    #[tokio::test]
    async fn a_permission_prompt_waits_until_the_tool_runs() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(HookKind::UserPromptSubmit, tid, None, json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::Notification,
            tid,
            None,
            json!({ "notification_type": "idle_prompt", "message": "Claude is waiting for your input" }),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Running
        );
        svc.ingest(hook(
            HookKind::Notification,
            tid,
            None,
            json!({ "notification_type": "permission_prompt",
                    "message": "Claude needs your permission to use Bash" }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::AwaitingUser);
        assert_eq!(
            s.detail.as_deref(),
            Some("Claude needs your permission to use Bash")
        );
        svc.ingest(hook(
            HookKind::PostToolUse,
            tid,
            None,
            json!({ "tool_name": "Bash" }),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Running
        );
    }

    /// One wait keeps what it waits on: the permission hook and the
    /// notification Claude sends while a question waits say less than the
    /// question, so they don't replace it.
    #[tokio::test]
    async fn a_waits_later_notices_keep_its_question() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(HookKind::UserPromptSubmit, tid, None, json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::PreToolUse,
            tid,
            None,
            json!({ "tool_name": "AskUserQuestion",
                    "tool_input": { "questions": [{ "question": "Which store?" }] } }),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::PermissionRequest,
            tid,
            None,
            json!({ "tool_name": "AskUserQuestion" }),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::Notification,
            tid,
            None,
            json!({ "notification_type": "permission_prompt",
                    "message": "Claude needs your permission" }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::AwaitingUser);
        assert_eq!(s.detail.as_deref(), Some("Which store?"));
    }

    /// Claude's `PermissionRequest` hook names the tool it waits on; the
    /// newer `agent_needs_input` notification waits like a prompt does.
    #[tokio::test]
    async fn a_permission_request_and_an_agent_needing_input_wait_on_the_person() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(HookKind::UserPromptSubmit, tid, None, json!({})))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::PermissionRequest,
            tid,
            None,
            json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf build" } }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::AwaitingUser);
        assert_eq!(
            s.detail.as_deref(),
            Some("Waiting on your permission to use Bash")
        );
        svc.ingest(hook(
            HookKind::PostToolUse,
            tid,
            None,
            json!({ "tool_name": "Bash" }),
        ))
        .await
        .unwrap();
        assert_eq!(
            status(&svc, tid).await.unwrap().state,
            AgentStatusState::Running
        );
        svc.ingest(hook(
            HookKind::Notification,
            tid,
            None,
            json!({ "notification_type": "agent_needs_input", "message": "Which branch?" }),
        ))
        .await
        .unwrap();
        let s = status(&svc, tid).await.unwrap();
        assert_eq!(s.state, AgentStatusState::AwaitingUser);
        assert_eq!(s.detail.as_deref(), Some("Which branch?"));
    }

    /// A turn says what opened it — a person, a background job reporting
    /// back, a subagent handing back, or a prompt the harness said nothing
    /// of — keeps the text it was opened with, and names the turn it goes
    /// on with when the harness named the call or the subagent.
    #[tokio::test]
    async fn a_turn_records_what_opened_it_and_the_turn_it_goes_on_with() {
        let (svc, tid) = fixture().await;
        let stop = || {
            hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let job = |call: &str| HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: Some(call.into()),
                job: None,
                status: None,
                summary: None,
                text: format!("<task-notification>{call}</task-notification>"),
            }),
            harness_turn: Some(format!("p-{call}")),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        };
        svc.ingest(HookEnvelope {
            harness_turn: Some("p1".into()),
            ..hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({"prompt": "go"}),
            )
        })
        .await
        .unwrap();
        let bash = json!({"tool_name": "Bash", "tool_input": {"command": "sleep 9", "run_in_background": true}, "tool_use_id": "toolu_bg"});
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("h1"), bash.clone()))
            .await
            .unwrap();
        svc.ingest(hook(HookKind::PostToolUse, tid, Some("h1"), bash))
            .await
            .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop()).await.unwrap();
        svc.ingest(job("toolu_bg")).await.unwrap();
        svc.ingest(stop()).await.unwrap();
        svc.ingest(subagent_hook(HookKind::UserPromptSubmit, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop()).await.unwrap();
        svc.ingest(job("toolu_gone")).await.unwrap();
        svc.ingest(stop()).await.unwrap();
        svc.ingest(HookEnvelope {
            prompt: None,
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();

        type Row = (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT source, prompt, cause_turn, cause_basis, cause_ref, harness_turn_id
                           FROM v_agent_turn ORDER BY id",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let first = "oxplow:oxplow/turn?id=trn1".to_string();
        let reported = Some("reported".to_string());
        assert_eq!(
            rows,
            vec![
                (
                    "person".into(),
                    "go".into(),
                    None,
                    None,
                    None,
                    Some("p1".into())
                ),
                (
                    "background_job".into(),
                    "<task-notification>toolu_bg</task-notification>".into(),
                    Some(first.clone()),
                    reported.clone(),
                    Some("toolu_bg".into()),
                    Some("p-toolu_bg".into()),
                ),
                (
                    "subagent".into(),
                    "<agent-message from=\"afd\">done</agent-message>".into(),
                    Some(first),
                    reported,
                    Some("afd".into()),
                    None,
                ),
                (
                    "background_job".into(),
                    "<task-notification>toolu_gone</task-notification>".into(),
                    None,
                    None,
                    Some("toolu_gone".into()),
                    Some("p-toolu_gone".into()),
                ),
                ("unknown".into(), "".into(), None, None, None, None),
            ]
        );
        // Every delivery is logged, with who it came from.
        let events = logged(&svc).await;
        let sources: Vec<_> = of_type(&events, "agent.prompt.submitted")
            .iter()
            .map(|e| e.envelope.payload["source"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            sources,
            [
                "person",
                "background_job",
                "subagent",
                "background_job",
                "unknown"
            ]
        );
        let started = of_type(&events, "agent.turn.started");
        assert_eq!(started[1].envelope.payload["source"], "background_job");
        assert_eq!(started[1].envelope.payload["cause_turn"], "trn1");
    }

    /// A turn stores how it ended — the agent stopped, the person
    /// interrupted it, its session ended or restarted with it open — and
    /// `answer` is only ever what the agent said. A Stop's report of what
    /// it left running is kept.
    #[tokio::test]
    async fn a_turn_records_how_it_ended_and_what_it_left_running() {
        let (svc, tid) = fixture().await;
        let prompt = |text: &str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({ "prompt": text }),
            )
        };
        let left = vec![oxplow_domain::hook::RunningWork {
            id: "a105c".into(),
            kind: Some("subagent".into()),
            description: Some("Map desktop".into()),
        }];
        svc.ingest(prompt("one")).await.unwrap();
        svc.ingest(HookEnvelope {
            turn_run: Some(TurnRun {
                left_running: Some(left.clone()),
                ..TurnRun::default()
            }),
            ..hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "started it"}),
            )
        })
        .await
        .unwrap();
        svc.ingest(prompt("two")).await.unwrap();
        svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        svc.ingest(prompt("three")).await.unwrap();
        svc.ingest(hook(
            HookKind::SessionStart,
            tid,
            Some("h1"),
            json!({"source": "resume"}),
        ))
        .await
        .unwrap();
        svc.ingest(prompt("four")).await.unwrap();
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("h1"),
            json!({"reason": "prompt_input_exit"}),
        ))
        .await
        .unwrap();
        type Row = (String, Option<String>, Option<String>);
        let rows: Vec<Row> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare("SELECT prompt, outcome, answer FROM v_agent_turn ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "one".into(),
                    Some("completed".into()),
                    Some("started it".into())
                ),
                ("two".into(), Some("interrupted".into()), None),
                ("three".into(), Some("session_restarted".into()), None),
                ("four".into(), Some("session_ended".into()), None),
            ]
        );
        // What it left running is on its event, and is a job.
        let events = logged(&svc).await;
        let ended = of_type(&events, "agent.turn.ended");
        assert_eq!(ended[0].envelope.payload["left_running"][0]["id"], "a105c");
    }

    /// A background shell's job opens at the call that starts it (its
    /// PostToolUse names the job), in the turn that made the call, before
    /// any Stop lists it; the Stop and the report keep that start.
    #[tokio::test]
    async fn a_background_shell_job_opens_at_its_starting_call() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        let bash = json!({
            "tool_name": "Bash", "tool_use_id": "toolu_bg",
            "tool_input": {"command": "sleep 9", "run_in_background": true},
            "tool_response": {"stdout": "", "backgroundTaskId": "bsh1"}
        });
        svc.ingest(hook(HookKind::PostToolUse, tid, Some("h1"), bash))
            .await
            .unwrap();
        let rows = |svc: &HookIngestService| {
            let db = svc.db.clone();
            async move {
                db.read(|c| {
                    let mut stmt = c
                        .prepare(
                            "SELECT harness_job_id, kind, started_turn, start_basis, state
                               FROM v_agent_job ORDER BY id",
                        )
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, Option<String>>(2)?,
                                r.get::<_, Option<String>>(3)?,
                                r.get::<_, String>(4)?,
                            ))
                        })
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        let expected = vec![(
            "bsh1".to_string(),
            Some("shell".to_string()),
            Some("oxplow:oxplow/turn?id=trn1".to_string()),
            Some("reported".to_string()),
            "running".to_string(),
        )];
        assert_eq!(rows(&svc).await, expected);
        // The Stop that lists it running keeps the start.
        svc.ingest(HookEnvelope {
            turn_run: Some(TurnRun {
                left_running: Some(vec![oxplow_domain::hook::RunningWork {
                    id: "bsh1".into(),
                    kind: Some("shell".into()),
                    description: None,
                }]),
                ..TurnRun::default()
            }),
            ..hook(HookKind::Stop, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();
        assert_eq!(rows(&svc).await, expected);
    }

    /// A job the agent started in the background is one record from its
    /// first sight to its report: a background shell a Stop listed and
    /// whose notice came later; a subagent from its start to its hand-back;
    /// a notice for a job no hook showed. The report's turn goes on with the
    /// turn the job was started in, and names the job.
    #[tokio::test]
    async fn a_background_job_is_a_record_from_start_to_report() {
        let (svc, tid) = fixture().await;
        let stop = |left: Vec<oxplow_domain::hook::RunningWork>| HookEnvelope {
            turn_run: Some(TurnRun {
                left_running: Some(left),
                ..TurnRun::default()
            }),
            ..hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let notice = |job: &str, call: Option<&str>| HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: call.map(str::to_string),
                job: Some(job.into()),
                status: Some("completed".into()),
                summary: Some(format!("{job} finished")),
                text: format!("<task-notification>{job}</task-notification>"),
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        };
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop(vec![oxplow_domain::hook::RunningWork {
            id: "bsh1".into(),
            kind: Some("shell".into()),
            description: Some("sleep 60".into()),
        }]))
        .await
        .unwrap();
        svc.ingest(notice("bsh1", Some("toolu_bg"))).await.unwrap();
        svc.ingest(stop(vec![])).await.unwrap();
        svc.ingest(subagent_hook(HookKind::UserPromptSubmit, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop(vec![])).await.unwrap();
        svc.ingest(notice("ghost", None)).await.unwrap();
        svc.ingest(stop(vec![])).await.unwrap();

        type Job = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        );
        let jobs: Vec<Job> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT harness_job_id, kind, started_turn, report_turn, status, state
                           FROM v_agent_job ORDER BY id",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let trn = |n: i64| Some(format!("oxplow:oxplow/turn?id=trn{n}"));
        assert_eq!(
            jobs,
            vec![
                (
                    "afd".into(),
                    Some("subagent".into()),
                    trn(1),
                    trn(3),
                    None,
                    "reported".into()
                ),
                (
                    "bsh1".into(),
                    Some("shell".into()),
                    trn(1),
                    trn(2),
                    Some("completed".into()),
                    "reported".into()
                ),
                (
                    "ghost".into(),
                    None,
                    None,
                    trn(4),
                    Some("completed".into()),
                    "reported".into()
                ),
            ]
        );
        let causes: Vec<(Option<String>, Option<String>)> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare("SELECT cause_turn, cause_ref FROM v_agent_turn ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(
            causes,
            vec![
                (None, None),
                (trn(1), Some("bsh1".into())),
                (trn(1), Some("afd".into())),
                (None, Some("ghost".into())),
            ]
        );
    }

    /// A job's start known from its call replaces the guess of the Stop that
    /// listed it; a subagent resumed after it reported is a new run; and a
    /// session that ends leaves its unreported jobs lost, not running.
    #[tokio::test]
    async fn a_jobs_start_basis_resumed_runs_and_lost_jobs() {
        let (svc, tid) = fixture().await;
        let prompt = |text: &str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({ "prompt": text }),
            )
        };
        let stop = |left: Vec<&str>| HookEnvelope {
            turn_run: Some(TurnRun {
                left_running: Some(
                    left.into_iter()
                        .map(|id| oxplow_domain::hook::RunningWork {
                            id: id.into(),
                            kind: None,
                            description: None,
                        })
                        .collect(),
                ),
                ..TurnRun::default()
            }),
            ..hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let bash = json!({"tool_name": "Bash", "tool_input": {"command": "sleep 9"}, "tool_use_id": "toolu_x"});
        // Turn 1 starts a shell job; turn 2's Stop is the first to list it.
        svc.ingest(prompt("one")).await.unwrap();
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("h1"), bash))
            .await
            .unwrap();
        svc.ingest(stop(vec![])).await.unwrap();
        svc.ingest(prompt("two")).await.unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop(vec!["bsh", "afd"])).await.unwrap();
        // The notice names the call: the job started in turn 1.
        svc.ingest(HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: Some("toolu_x".into()),
                job: Some("bsh".into()),
                status: Some("completed".into()),
                summary: None,
                text: "<task-notification>bsh</task-notification>".into(),
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();
        svc.ingest(stop(vec![])).await.unwrap();
        svc.ingest(subagent_hook(HookKind::UserPromptSubmit, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(stop(vec![])).await.unwrap();
        // The subagent resumed: a new run, which the session's end loses.
        svc.ingest(prompt("five")).await.unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(hook(
            HookKind::SessionEnd,
            tid,
            Some("h1"),
            json!({"reason": "prompt_input_exit"}),
        ))
        .await
        .unwrap();

        type Job = (String, Option<String>, Option<String>, String);
        let jobs: Vec<Job> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT harness_job_id, started_turn, start_basis, state
                           FROM v_agent_job ORDER BY id",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let trn = |n: i64| Some(format!("oxplow:oxplow/turn?id=trn{n}"));
        let reported = Some("reported".to_string());
        assert_eq!(
            jobs,
            vec![
                ("afd".into(), trn(2), reported.clone(), "reported".into()),
                ("bsh".into(), trn(1), reported.clone(), "reported".into()),
                ("afd".into(), trn(5), reported, "lost".into()),
            ]
        );
    }

    /// A subagent start that names the turn that spawned it (by the
    /// harness's own id) starts its job in that turn, even when a later one
    /// is open.
    #[tokio::test]
    async fn a_subagent_start_naming_its_spawning_turn_starts_there() {
        let (svc, tid) = fixture().await;
        let prompt = |text: &str, turn: &str| HookEnvelope {
            harness_turn: Some(turn.into()),
            ..hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({ "prompt": text }),
            )
        };
        svc.ingest(prompt("one", "cx1")).await.unwrap();
        svc.ingest(hook(HookKind::Stop, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        svc.ingest(prompt("two", "cx2")).await.unwrap();
        svc.ingest(HookEnvelope {
            harness_turn: Some("cx1".into()),
            ..subagent_hook(HookKind::SubagentStart, tid, "h1", "kid")
        })
        .await
        .unwrap();
        let started: Option<String> = svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT started_turn FROM v_agent_job WHERE harness_job_id = 'kid'",
                    [],
                    |r| r.get(0),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(started.as_deref(), Some("oxplow:oxplow/turn?id=trn1"));
    }

    /// What a person's prompt pointed at is a link from its turn: a task, a
    /// file and a URI make three; a prompt with none makes none; a
    /// reprompt's belong to the turn it landed in.
    #[tokio::test]
    async fn a_prompt_links_its_turn_to_what_it_pointed_at() {
        let (svc, tid) = fixture().await;
        // The worktree holds `src/a.rs`; `@types/node` is no file of it.
        let worktree = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(worktree.path().join("src")).unwrap();
        std::fs::write(worktree.path().join("src/a.rs"), "").unwrap();
        let wt = worktree.path().to_string_lossy().to_string();
        svc.db
            .transaction(move |c| {
                c.execute("UPDATE streams SET worktree_path = ?1", [wt.as_str()])
                    .map_err(oxplow_db::map_sql_err)?;
                Ok(())
            })
            .await
            .unwrap();
        let prompt = |text: &str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({"prompt": text}),
            )
        };
        svc.ingest(prompt("nothing to point at")).await.unwrap();
        svc.ingest(hook(HookKind::Stop, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        let task = "oxplow:oxplow/task?id=tsk9&provider=oxtask";
        let text = format!(
            "fix {} in @src/a.rs and @types/node, see [oxplow uri oxplow:oxplow/commit?sha=abc1234]",
            oxplow_domain::uri::prompt_refs::item_mention(task, "Fix it", "todo")
        );
        svc.ingest(prompt(&text)).await.unwrap();
        svc.ingest(prompt("and [oxplow uri oxplow:oxplow/commit?sha=def5678]"))
            .await
            .unwrap();
        let rows: Vec<(String, String)> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT source_uri, target_uri FROM page_ref
                          WHERE ref_type = 'prompt_mention' ORDER BY source_uri, target_uri",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let second = "oxplow:oxplow/turn?id=trn2".to_string();
        assert!(rows.iter().all(|(s, _)| *s == second), "{rows:?}");
        let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(targets.len(), 4, "{targets:?}");
        assert!(targets.contains(&task));
        assert!(targets.iter().any(|t| t.contains("a.rs")));
        assert!(targets.iter().any(|t| t.contains("abc1234")));
        assert!(targets.iter().any(|t| t.contains("def5678")));
    }

    /// A turn's activity counts its compactions, the prompts delivered in
    /// it and how many a person typed: a job's report opens a turn the
    /// person then prompts into.
    #[tokio::test]
    async fn a_turns_activity_counts_its_compactions_and_prompts() {
        let (svc, tid) = fixture().await;
        svc.ingest(HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: None,
                job: Some("bsh".into()),
                status: None,
                summary: None,
                text: "<task-notification>bsh</task-notification>".into(),
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "also fix the test"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::PostCompact,
            tid,
            Some("h1"),
            json!({"trigger": "auto"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook(
            HookKind::Stop,
            tid,
            Some("h1"),
            json!({"last_assistant_message": "ok"}),
        ))
        .await
        .unwrap();
        let row: (i64, i64, i64) = svc
            .db
            .read(|c| {
                c.query_row(
                    "SELECT compactions, deliveries, person_prompts FROM v_turn_activity",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(row, (1, 2, 1));
    }

    /// A subagent's job ends when it stops, not only with a hand-back; and
    /// its calls are the work of the turn that started it, also when they
    /// land after that turn ended or while another turn runs.
    #[tokio::test]
    async fn a_subagents_stop_ends_its_job_and_its_calls_keep_their_turn() {
        let (svc, tid) = fixture().await;
        let prompt = |text: &str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({ "prompt": text }),
            )
        };
        let stop = || {
            hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let call_by = |agent: &str, id: &str| {
            hook(
                HookKind::PostToolUse,
                tid,
                Some("h1"),
                json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": id,
                       "agent_id": agent, "agent_type": "general-purpose"}),
            )
        };
        // Turn 1: a foreground subagent runs and stops; a background one
        // starts.
        svc.ingest(prompt("one")).await.unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "fg"))
            .await
            .unwrap();
        svc.ingest(call_by("fg", "t1")).await.unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStop, tid, "h1", "fg"))
            .await
            .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "bg"))
            .await
            .unwrap();
        svc.ingest(stop()).await.unwrap();
        // The background one works on after turn 1, and into turn 2.
        svc.ingest(call_by("bg", "t2")).await.unwrap();
        svc.ingest(prompt("two")).await.unwrap();
        svc.ingest(call_by("bg", "t3")).await.unwrap();
        svc.ingest(stop()).await.unwrap();
        let read = |sql: &'static str| {
            let db = svc.db.clone();
            async move {
                db.read(move |c| {
                    let mut stmt = c.prepare(sql).map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                        })
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(
            read("SELECT harness_job_id, state FROM v_agent_job ORDER BY id").await,
            vec![
                ("fg".to_string(), Some("reported".to_string())),
                ("bg".to_string(), Some("running".to_string())),
            ]
        );
        let events = logged(&svc).await;
        let turns: Vec<_> = of_type(&events, "agent.tool.finished")
            .iter()
            .map(|e| e.envelope.anchors.turn_id)
            .collect();
        assert_eq!(turns, vec![Some(1), Some(1), Some(1)]);
    }

    /// A turn joins its request when it opens: a person's prompt starts
    /// one; a job's report joins the request of the turn that started the
    /// job — also when a person's prompt came between, and two jobs deep; a
    /// subagent's hand-back joins its spawner's; a prompt the harness said
    /// nothing of starts its own; a re-prompt opens no turn and starts none.
    #[tokio::test]
    async fn a_turn_joins_its_request_when_it_opens() {
        let (svc, tid) = fixture().await;
        let prompt = |text: &str| {
            hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({ "prompt": text }),
            )
        };
        let stop = || {
            hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let start_job = |call: &str| {
            hook(
                HookKind::PreToolUse,
                tid,
                Some("h1"),
                json!({"tool_name": "Bash", "tool_input": {"command": "sleep 9", "run_in_background": true},
                       "tool_use_id": call}),
            )
        };
        let notice = |call: &str| HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: Some(call.into()),
                job: Some(format!("job-{call}")),
                status: Some("completed".into()),
                summary: None,
                text: format!("<task-notification>{call}</task-notification>"),
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        };
        for env in [
            prompt("one"),
            start_job("a"),
            stop(),
            prompt("two"),
            stop(),
            notice("a"),
            start_job("b"),
            stop(),
            notice("b"),
            prompt("a re-prompt"),
            stop(),
            prompt("five"),
            subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"),
            stop(),
            subagent_hook(HookKind::UserPromptSubmit, tid, "h1", "afd"),
            stop(),
            HookEnvelope {
                prompt: None,
                ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
            },
            stop(),
        ] {
            svc.ingest(env).await.unwrap();
        }
        let read = |sql: &'static str| {
            let db = svc.db.clone();
            async move {
                db.read(move |c| {
                    let mut stmt = c.prepare(sql).map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| r.get::<_, Option<i64>>(0))
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(
            read("SELECT CAST(substr(request, instr(request, 'id=req') + 6) AS INTEGER) FROM v_agent_turn ORDER BY id").await,
            [1, 2, 1, 1, 3, 3, 4].map(Some).to_vec()
        );
        assert_eq!(
            read("SELECT first_turn_id FROM request ORDER BY id").await,
            [1, 2, 5, 7].map(Some).to_vec()
        );
    }

    /// Another session's message is matched to the turn that sent it — the
    /// one recent send of the same text — and joins that turn's request;
    /// two sends of the same text match neither, and a message no session
    /// here sent starts its own request.
    #[tokio::test]
    async fn a_peers_message_is_matched_to_the_turn_that_sent_it() {
        let (svc, tid) = fixture().await;
        let sender = first_session();
        let receiver = open_session(&svc, tid).await;
        let send = |call: &str, text: &str| {
            hook_in(
                HookKind::PreToolUse,
                tid,
                sender,
                Some("s1"),
                json!({"tool_name": "SendMessage", "tool_use_id": call,
                       "tool_input": {"to": "oxplow-bugfixes", "message": text}}),
            )
        };
        let receive = |text: &str| {
            HookEnvelope {
            prompt: Some(Prompt::PeerMessage {
                from: "oxplow-main".into(),
                socket: None,
                message: Some(text.into()),
                text: format!("<cross-session-message from-name=\"oxplow-main\">\n{text}\n</cross-session-message>"),
                idle_notice: false,
            }),
            ..hook_in(HookKind::UserPromptSubmit, tid, receiver, Some("r1"), json!({}))
        }
        };
        let stop = |ses, sid| {
            hook_in(
                HookKind::Stop,
                tid,
                ses,
                Some(sid),
                json!({"last_assistant_message": "ok"}),
            )
        };
        // Turn 1 (the sender's) sends one message, and another twice.
        svc.ingest(hook_in(
            HookKind::UserPromptSubmit,
            tid,
            sender,
            Some("s1"),
            json!({"prompt": "tell bugfixes"}),
        ))
        .await
        .unwrap();
        // Two calls send the same text; a re-posted hook records nothing.
        for (call, text) in [
            ("t1", "merge main first"),
            ("t1", "merge main first"),
            ("t2", "twice"),
            ("t3", "twice"),
        ] {
            svc.ingest(send(call, text)).await.unwrap();
        }
        svc.ingest(stop(sender, "s1")).await.unwrap();
        for text in ["merge main first", "twice", "from nowhere"] {
            svc.ingest(receive(text)).await.unwrap();
            svc.ingest(stop(receiver, "r1")).await.unwrap();
        }
        type Row = (Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT cause_turn, cause_basis, request FROM v_agent_turn ORDER BY id",
                    )
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let req = |n: i64| Some(format!("oxplow:oxplow/request?id=req{n}"));
        assert_eq!(
            rows,
            vec![
                (None, None, req(1)),
                (
                    Some("oxplow:oxplow/turn?id=trn1".into()),
                    Some("matched".into()),
                    req(1)
                ),
                (None, None, req(2)),
                (None, None, req(3)),
            ]
        );
    }

    /// The idle notice a `notify_when_idle` send asked for names only the
    /// session that went idle: it joins the turn of the send that asked, to
    /// that recipient. A send that did not ask, one to another recipient,
    /// or two that asked match nothing (the notice then starts its own
    /// request).
    #[tokio::test]
    async fn an_idle_notice_is_matched_to_the_send_that_asked_for_it() {
        let (svc, tid) = fixture().await;
        let sender = first_session();
        let receiver = open_session(&svc, tid).await;
        let send = |call: &str, to: &str, notify: bool| {
            hook_in(
                HookKind::PreToolUse,
                tid,
                sender,
                Some("s1"),
                json!({"tool_name": "SendMessage", "tool_use_id": call,
                       "tool_input": {"to": to, "message": format!("hi {call}"),
                                      "notify_when_idle": notify}}),
            )
        };
        let notice = |from: &str, sid: &str| {
            HookEnvelope {
            prompt: Some(Prompt::PeerMessage {
                from: from.into(),
                socket: None,
                message: None,
                text: format!("[Cross-session idle notice] \"{from}\", which you asked to be notified about, is idle now"),
                idle_notice: true,
            }),
            ..hook_in(HookKind::UserPromptSubmit, tid, sender, Some(sid), json!({}))
        }
        };
        let stop = |sid| {
            hook_in(
                HookKind::Stop,
                tid,
                sender,
                Some(sid),
                json!({"last_assistant_message": "ok"}),
            )
        };
        let _ = receiver;
        svc.ingest(hook_in(
            HookKind::UserPromptSubmit,
            tid,
            sender,
            Some("s1"),
            json!({"prompt": "ask peers"}),
        ))
        .await
        .unwrap();
        for (call, to, notify) in [
            ("t1", "asked", true),
            ("t2", "silent", false),
            ("t3", "twice", true),
            ("t4", "twice", true),
        ] {
            svc.ingest(send(call, to, notify)).await.unwrap();
        }
        svc.ingest(stop("s1")).await.unwrap();
        for (n, from) in ["asked", "silent", "twice", "stranger"].iter().enumerate() {
            let sid = format!("n{n}");
            svc.ingest(notice(from, &sid)).await.unwrap();
            svc.ingest(stop(Box::leak(sid.into_boxed_str())))
                .await
                .unwrap();
        }
        let rows: Vec<(Option<String>, Option<String>)> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare("SELECT cause_turn, cause_basis FROM v_agent_turn ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (None, None),
                (
                    Some("oxplow:oxplow/turn?id=trn1".into()),
                    Some("matched".into())
                ),
                (None, None),
                (None, None),
                (None, None),
            ]
        );
    }

    /// The match does not stop at a thread: a message a session of one
    /// thread sent is received in another thread, and the received turn
    /// joins the sender's request.
    #[tokio::test]
    async fn a_message_is_matched_across_threads() {
        let (svc, tid) = fixture().await;
        svc.db
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO threads (id, stream_id, title, created_at, updated_at)
                     SELECT 2, stream_id, 'other', created_at, updated_at FROM threads WHERE id = 1",
                    [],
                )
                .map_err(oxplow_db::map_sql_err)?;
                Ok(())
            })
            .await
            .unwrap();
        let other = ThreadId::new(2);
        let sender = first_session();
        let receiver = open_session(&svc, other).await;
        svc.ingest(hook_in(
            HookKind::UserPromptSubmit,
            tid,
            sender,
            Some("s1"),
            json!({"prompt": "tell the other thread"}),
        ))
        .await
        .unwrap();
        svc.ingest(hook_in(
            HookKind::PreToolUse,
            tid,
            sender,
            Some("s1"),
            json!({"tool_name": "SendMessage", "tool_use_id": "t1",
                   "tool_input": {"to": "other", "message": "over to you"}}),
        ))
        .await
        .unwrap();
        svc.ingest(HookEnvelope {
            prompt: Some(Prompt::PeerMessage {
                from: "first".into(),
                socket: None,
                message: Some("over to you".into()),
                text: "<cross-session-message from-name=\"first\">\nover to you\n</cross-session-message>".into(),
                idle_notice: false,
            }),
            ..hook_in(HookKind::UserPromptSubmit, other, receiver, Some("r1"), json!({}))
        })
        .await
        .unwrap();
        let rows: Vec<(i64, Option<String>, Option<String>)> = svc
            .db
            .read(|c| {
                let mut stmt = c
                    .prepare("SELECT thread_id, cause_turn, request FROM v_agent_turn ORDER BY id")
                    .map_err(oxplow_db::map_sql_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(oxplow_db::map_sql_err)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(oxplow_db::map_sql_err)
            })
            .await
            .unwrap();
        let req = Some("oxplow:oxplow/request?id=req1".to_string());
        assert_eq!(
            rows,
            vec![
                (1, None, req.clone()),
                (2, Some("oxplow:oxplow/turn?id=trn1".into()), req),
            ]
        );
    }

    /// A request's state is read live from its turns and jobs: running
    /// while a turn is open, waiting on its own work while a job it started
    /// has not reported, waiting on the person while a question is put to
    /// them, else finished; its totals count its turns.
    #[tokio::test]
    async fn a_requests_state_and_totals_are_read_from_its_turns() {
        let (svc, tid) = fixture().await;
        let state = || {
            let db = svc.db.clone();
            async move {
                db.read(|c| {
                    let mut stmt = c
                        .prepare("SELECT state, turns FROM v_request ORDER BY id")
                        .map_err(oxplow_db::map_sql_err)?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                        .map_err(oxplow_db::map_sql_err)?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(oxplow_db::map_sql_err)
                })
                .await
                .unwrap()
            }
        };
        let said = |text: &str| {
            hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({ "last_assistant_message": text }),
            )
        };
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "one"}),
        ))
        .await
        .unwrap();
        assert_eq!(state().await, vec![("running".to_string(), 1)]);
        svc.ingest(HookEnvelope {
            turn_run: Some(TurnRun {
                left_running: Some(vec![oxplow_domain::hook::RunningWork {
                    id: "bsh".into(),
                    kind: Some("shell".into()),
                    description: None,
                }]),
                ..TurnRun::default()
            }),
            ..said("started it")
        })
        .await
        .unwrap();
        assert_eq!(state().await, vec![("waiting_on_work".to_string(), 1)]);
        svc.ingest(HookEnvelope {
            prompt: Some(Prompt::BackgroundJob {
                call: None,
                job: Some("bsh".into()),
                status: Some("completed".into()),
                summary: None,
                text: "<task-notification>bsh</task-notification>".into(),
            }),
            ..hook(HookKind::UserPromptSubmit, tid, Some("h1"), json!({}))
        })
        .await
        .unwrap();
        let ask = |kind: HookKind| {
            hook(
                kind,
                tid,
                Some("h1"),
                json!({ "tool_name": "AskUserQuestion",
                        "tool_input": { "questions": [{ "question": "Should I commit?" }] } }),
            )
        };
        svc.ingest(ask(HookKind::PreToolUse)).await.unwrap();
        assert_eq!(state().await, vec![("waiting_on_person".to_string(), 2)]);
        svc.ingest(ask(HookKind::PostToolUse)).await.unwrap();
        svc.ingest(said("Built it.\nShould I commit?"))
            .await
            .unwrap();
        // A final message ending in a question is not a wait.
        assert_eq!(state().await, vec![("finished".to_string(), 2)]);
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "two"}),
        ))
        .await
        .unwrap();
        svc.ingest(said("Done.")).await.unwrap();
        // The person's answer started a new request: the first stops waiting.
        assert_eq!(
            state().await,
            vec![("finished".to_string(), 2), ("finished".to_string(), 1)]
        );
    }

    /// 1. A Stop for a turn the UI's Escape already closed is dropped: the turn
    /// keeps `interrupted` and no answer, though the Stop names it (`prompt_id`).
    #[tokio::test]
    async fn a_stop_for_a_turn_an_escape_closed_keeps_its_answer() {
        let (svc, tid) = fixture().await;
        svc.ingest(HookEnvelope {
            harness_turn: Some("p1".into()),
            ..hook(
                HookKind::UserPromptSubmit,
                tid,
                Some("h1"),
                json!({"prompt": "go", "prompt_id": "p1"}),
            )
        })
        .await
        .unwrap();
        // An Escape that cancelled nothing (vim mode, a menu): the agent goes on
        // with text only, then stops.
        svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        svc.ingest(HookEnvelope {
            harness_turn: Some("p1".into()),
            ..hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"prompt_id": "p1", "last_assistant_message": "done"}),
            )
        })
        .await
        .unwrap();
        let all = turns(&svc).list_for_thread(&tid, 10).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].answer.as_deref(), Some("done"));
    }

    /// An escaped turn the Stop doesn't name by its own id still gets its
    /// Stop: one with no id (opened by a call) or one the Stop names by
    /// another id (a second prompt). A Stop that names another turn of the
    /// session (a late one) leaves it alone.
    #[tokio::test]
    async fn a_stop_after_an_escape_finds_its_turn_without_a_matching_id() {
        for (opened_as, stop_names) in [(None, "p9"), (Some("p1"), "p2")] {
            let (svc, tid) = fixture().await;
            svc.ingest(HookEnvelope {
                harness_turn: opened_as.map(String::from),
                ..hook(
                    HookKind::UserPromptSubmit,
                    tid,
                    Some("h1"),
                    json!({"prompt": "go"}),
                )
            })
            .await
            .unwrap();
            svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
                .await
                .unwrap();
            svc.ingest(HookEnvelope {
                harness_turn: Some(stop_names.into()),
                ..hook(
                    HookKind::Stop,
                    tid,
                    Some("h1"),
                    json!({"last_assistant_message": "done"}),
                )
            })
            .await
            .unwrap();
            let all = turns(&svc).list_for_thread(&tid, 10).await.unwrap();
            assert_eq!(all.len(), 1, "{opened_as:?}");
            assert_eq!(all[0].answer.as_deref(), Some("done"), "{opened_as:?}");
        }
        // A late Stop of an earlier turn doesn't end the escaped one.
        let (svc, tid) = fixture().await;
        for (id, said) in [("p1", true), ("p2", false)] {
            svc.ingest(HookEnvelope {
                harness_turn: Some(id.into()),
                ..hook(
                    HookKind::UserPromptSubmit,
                    tid,
                    Some("h1"),
                    json!({"prompt": id}),
                )
            })
            .await
            .unwrap();
            if said {
                svc.ingest(HookEnvelope {
                    harness_turn: Some(id.into()),
                    ..hook(
                        HookKind::Stop,
                        tid,
                        Some("h1"),
                        json!({"last_assistant_message": "one"}),
                    )
                })
                .await
                .unwrap();
            }
        }
        svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        svc.ingest(HookEnvelope {
            harness_turn: Some("p1".into()),
            ..hook(
                HookKind::Stop,
                tid,
                Some("h1"),
                json!({"last_assistant_message": "late"}),
            )
        })
        .await
        .unwrap();
        let all = turns(&svc).list_for_thread(&tid, 10).await.unwrap();
        let second = all.iter().find(|t| t.prompt == "p2").unwrap();
        assert_eq!(second.answer, None, "{all:?}");
    }

    /// 2. A background subagent's call after a real Escape opens a turn for the
    /// parent session that no hook will close.
    #[tokio::test]
    async fn a_background_subagents_call_after_an_escape_opens_no_turn() {
        let (svc, tid) = fixture().await;
        svc.ingest(hook(
            HookKind::UserPromptSubmit,
            tid,
            Some("h1"),
            json!({"prompt": "go"}),
        ))
        .await
        .unwrap();
        svc.ingest(subagent_hook(HookKind::SubagentStart, tid, "h1", "afd"))
            .await
            .unwrap();
        svc.ingest(hook(HookKind::Interrupt, tid, Some("h1"), json!({})))
            .await
            .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        let its_call = json!({
            "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_s",
            "agent_id": "afd", "agent_type": "general-purpose"
        });
        svc.ingest(hook(HookKind::PreToolUse, tid, Some("h1"), its_call))
            .await
            .unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
    }

    /// 3. A Claude session resumed under the same id posts no SessionStart; when
    /// that process is killed, its end is not logged.
    #[tokio::test]
    async fn the_exit_of_a_session_resumed_without_a_session_start_is_logged() {
        let (svc, tid) = fixture().await;
        let a = first_session();
        let prompt = || {
            hook_in(
                HookKind::UserPromptSubmit,
                tid,
                a,
                Some("h1"),
                json!({"prompt": "go"}),
            )
        };
        let exit = || HookEnvelope {
            agent_session_id: Some(a),
            ..hook(HookKind::SessionEnd, tid, None, json!({"reason": "exit"}))
        };
        // First process: a turn, Claude's own SessionEnd, then the PTY's exit.
        svc.ingest(prompt()).await.unwrap();
        svc.ingest(hook_in(HookKind::Stop, tid, a, Some("h1"), json!({})))
            .await
            .unwrap();
        svc.ingest(hook_in(
            HookKind::SessionEnd,
            tid,
            a,
            Some("h1"),
            json!({"reason": "prompt_input_exit"}),
        ))
        .await
        .unwrap();
        svc.ingest(exit()).await.unwrap();
        assert_eq!(of_type(&logged(&svc).await, "agent.session.ended").len(), 1);
        // `claude --resume h1`: its first prompt names h1 again; then it is killed.
        svc.ingest(prompt()).await.unwrap();
        svc.ingest(exit()).await.unwrap();
        assert!(open_turns(&svc, tid).await.is_empty());
        assert_eq!(of_type(&logged(&svc).await, "agent.session.ended").len(), 2);
    }

    /// 4. A SessionEnd closes by harness session id over the whole thread: it
    /// ends the turn of another slot that runs the same conversation.
    #[tokio::test]
    async fn a_session_end_leaves_another_slots_turn_open() {
        let (svc, tid) = fixture().await;
        let (a, b) = (first_session(), open_session(&svc, tid).await);
        // Slot b's agent resumed the conversation slot a runs: both name h1.
        for ses in [a, b] {
            svc.ingest(hook_in(
                HookKind::UserPromptSubmit,
                tid,
                ses,
                Some("h1"),
                json!({"prompt": "go"}),
            ))
            .await
            .unwrap();
        }
        assert_eq!(open_turns(&svc, tid).await, vec![Some(a), Some(b)]);
        svc.ingest(hook_in(
            HookKind::SessionEnd,
            tid,
            b,
            Some("h1"),
            json!({"reason": "other"}),
        ))
        .await
        .unwrap();
        assert_eq!(open_turns(&svc, tid).await, vec![Some(a)]);
    }

    /// 5. A prompt from a session oxplow already closed opens a turn in it.
    #[tokio::test]
    async fn a_prompt_from_a_closed_session_opens_no_turn() {
        let (svc, tid) = fixture().await;
        let a = first_session();
        let prompt = || {
            hook_in(
                HookKind::UserPromptSubmit,
                tid,
                a,
                Some("h1"),
                json!({"prompt": "go"}),
            )
        };
        svc.ingest(prompt()).await.unwrap();
        svc.ingest(hook_in(HookKind::Stop, tid, a, Some("h1"), json!({})))
            .await
            .unwrap();
        let vocabulary = svc.vocabulary.clone();
        svc.db
            .transaction(move |tx| {
                let vocabulary = vocabulary.current();
                let ev = EventCtx::system(&vocabulary, "test");
                oxplow_db::agent_stores::close_session_tx(
                    tx,
                    &ev,
                    a,
                    oxplow_domain::agent_session::SessionCloseReason::Closed,
                    Timestamp::now(),
                )
            })
            .await
            .unwrap();
        // Its process, not yet killed, delivers one more prompt (a job's report).
        svc.ingest(prompt()).await.unwrap();
        assert!(turns(&svc).list_open(&tid).await.unwrap().is_empty());
        let status = status(&svc, tid).await.map(|s| s.state);
        assert_ne!(
            status,
            Some(AgentStatusState::Running),
            "a closed session runs nothing"
        );
    }
}
