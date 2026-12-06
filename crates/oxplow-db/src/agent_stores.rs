//! Agent turns (`agent_turn` rows and their `agent.turn.*` events) and
//! agent status, which is read from the log: an agent session's status is
//! its newest `agent.status.changed`.

use oxplow_domain::vocabulary::{Vocabulary, VocabularyHandle};

use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use oxplow_domain::events::schema::{
    AgentStatusChanged, AgentTurnEnded, AgentTurnEndedV5, AgentTurnStarted, AgentTurnStartedV3,
    EventType,
};
use oxplow_domain::events::Anchors;
use oxplow_domain::hook::{CauseBasis, TurnOutcome, TurnSource};
use oxplow_domain::stores::{AgentStatusStore, AgentTurnStore};
use oxplow_domain::uri::build::{thread_uri, turn_uri};
use oxplow_domain::{
    AgentSessionId, AgentStatus, AgentTurn, AgentTurnId, DomainError, StreamId, ThreadId, Timestamp,
};

use crate::database::{map_sql_err, Database};
use crate::database::{string_to_ts, ts_to_string};
use crate::event_log_store::{anchors_for_thread_tx, EventCtx};

fn map_err_text(e: DomainError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

// -- AgentTurn ---------------------------------------------------------

/// When turn `id` last did anything: its newest logged event, never
/// before it started.
fn last_activity_tx(
    conn: &rusqlite::Connection,
    id: AgentTurnId,
) -> Result<Timestamp, DomainError> {
    let (started, last): (String, Option<String>) = conn
        .query_row(
            "SELECT t.started_at, (SELECT max(at) FROM event_log WHERE turn_id = t.id)
               FROM agent_turn t WHERE t.id = ?1",
            params![id.value()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(map_sql_err)?;
    let started = string_to_ts(&started)?;
    Ok(match last.map(|l| string_to_ts(&l)).transpose()? {
        Some(last) if last > started => last,
        _ => started,
    })
}

fn row_to_turn(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentTurn> {
    let id: i64 = row.get("id")?;
    let thread_id: i64 = row.get("thread_id")?;
    let prompt: String = row.get("prompt")?;
    let answer: Option<String> = row.get("answer")?;
    let session_id: Option<String> = row.get("session_id")?;
    let started_at: String = row.get("started_at")?;
    let ended_at: Option<String> = row.get("ended_at")?;
    Ok(AgentTurn {
        id: AgentTurnId::new(id),
        thread_id: ThreadId::new(thread_id),
        agent_session_id: row
            .get::<_, Option<i64>>("agent_session_id")?
            .map(AgentSessionId::new),
        prompt,
        answer,
        session_id,
        started_at: string_to_ts(&started_at).map_err(map_err_text)?,
        ended_at: ended_at
            .map(|s| string_to_ts(&s))
            .transpose()
            .map_err(map_err_text)?,
        source: row
            .get::<_, Option<String>>("source")?
            .as_deref()
            .and_then(TurnSource::parse),
    })
}

/// The anchors agent activity in agent session `session` on `thread`
/// carries (P3.3): the thread, its stream, the session and the session's
/// open turn. `None` is activity no session claims (a hook from an agent
/// oxplow didn't start).
pub fn activity_anchors_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<AgentSessionId>,
) -> Result<Anchors, DomainError> {
    let mut anchors = anchors_for_thread_tx(conn, thread)?;
    anchors.agent_session_id = session;
    anchors.turn_id = open_turn_ids_in_tx(conn, thread, session)?
        .first()
        .map(|t| t.value());
    Ok(anchors)
}

/// The turn of agent session `session` on `thread` that something measured
/// at `at` happened in: the newest one started at or before `at` — the one whose span holds it, or
/// the last before it when it fell between turns. `None` before the
/// thread's first turn. What places a report that arrives after its turn
/// ended (an agent's telemetry export).
pub fn turn_at_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<AgentSessionId>,
    at: Timestamp,
) -> Result<Option<AgentTurnId>, DomainError> {
    conn.query_row(
        "SELECT id FROM agent_turn
          WHERE thread_id = ?1 AND agent_session_id IS ?3 AND started_at <= ?2
          ORDER BY started_at DESC, id DESC LIMIT 1",
        params![thread.value(), ts_to_string(at), session.map(|s| s.value())],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|id| id.map(AgentTurnId::new))
    .map_err(map_sql_err)
}

/// The turn of agent session `session` on `thread` a report covering
/// `from..to` measured:
/// the one whose span (an open turn's runs to `to`) overlaps the window
/// most, the earlier on a tie; when none overlaps, [`turn_at_tx`] at `to`.
/// A telemetry export is stamped with when it was collected, so its window
/// can reach into the turn after the one that used the tokens.
pub fn turn_for_window_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<AgentSessionId>,
    from: Timestamp,
    to: Timestamp,
) -> Result<Option<AgentTurnId>, DomainError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, started_at, ended_at FROM agent_turn
              WHERE thread_id = ?1 AND agent_session_id IS ?4 AND started_at <= ?3
                AND (ended_at IS NULL OR ended_at >= ?2)
              ORDER BY started_at, id",
        )
        .map_err(map_sql_err)?;
    let spans = stmt
        .query_map(
            params![
                thread.value(),
                ts_to_string(from),
                ts_to_string(to),
                session.map(|s| s.value())
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(map_sql_err)?;
    let mut best: Option<(i64, i64)> = None;
    for (id, started, ended) in spans {
        let start = crate::database::string_to_ts(&started)?
            .unix_ms()
            .max(from.unix_ms());
        let end = match ended {
            Some(e) => crate::database::string_to_ts(&e)?.unix_ms(),
            None => to.unix_ms(),
        }
        .min(to.unix_ms());
        let overlap = end - start;
        if best.is_none_or(|(_, most)| overlap > most) {
            best = Some((id, overlap));
        }
    }
    match best {
        Some((id, _)) => Ok(Some(AgentTurnId::new(id))),
        None => turn_at_tx(conn, thread, session, to),
    }
}

/// How long after a prompt's transcript line its turn opens, at most:
/// Claude writes the line, then its hook opens the turn.
pub const PROMPT_OPENS_TURN_WITHIN_MS: i64 = 2_000;

/// The turn the prompt written at `at` opened: the session's first one
/// starting at or after it, within [`PROMPT_OPENS_TURN_WITHIN_MS`].
pub fn turn_opened_at_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<AgentSessionId>,
    at: Timestamp,
) -> Result<Option<AgentTurnId>, DomainError> {
    let until = Timestamp::from_unix_ms(at.unix_ms() + PROMPT_OPENS_TURN_WITHIN_MS);
    conn.query_row(
        "SELECT id FROM agent_turn
          WHERE thread_id = ?1 AND agent_session_id IS ?2
            AND started_at >= ?3 AND started_at <= ?4
          ORDER BY started_at, id LIMIT 1",
        params![
            thread.value(),
            session.map(|s| s.value()),
            ts_to_string(at),
            ts_to_string(until)
        ],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|id| id.map(AgentTurnId::new))
    .map_err(map_sql_err)
}

/// The thread's open turns, newest first.
pub fn open_turn_ids_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Vec<AgentTurnId>, DomainError> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM agent_turn WHERE thread_id = ?1 AND ended_at IS NULL
              ORDER BY started_at DESC, id DESC",
        )
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map([thread.value()], |r| r.get::<_, i64>(0))
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(map_sql_err)?;
    Ok(rows.into_iter().map(AgentTurnId::new).collect())
}

/// The open turns of agent session `session` on `thread`, newest first;
/// `None` is the turns no session claims.
pub fn open_turn_ids_in_tx(
    conn: &Connection,
    thread: ThreadId,
    session: Option<AgentSessionId>,
) -> Result<Vec<AgentTurnId>, DomainError> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM agent_turn
              WHERE thread_id = ?1 AND agent_session_id IS ?2 AND ended_at IS NULL
              ORDER BY started_at DESC, id DESC",
        )
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map(params![thread.value(), session.map(|s| s.value())], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(map_sql_err)?;
    Ok(rows.into_iter().map(AgentTurnId::new).collect())
}

/// The thread's open turns that harness session `session` opened, in agent
/// session `slot` when the hook names one (two slots can run one
/// conversation after a resume), newest first.
pub fn open_harness_turn_ids_tx(
    conn: &Connection,
    thread: ThreadId,
    slot: Option<AgentSessionId>,
    session: &str,
) -> Result<Vec<AgentTurnId>, DomainError> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM agent_turn
              WHERE thread_id = ?1 AND session_id = ?2 AND ended_at IS NULL
                AND (?3 IS NULL OR agent_session_id = ?3)
              ORDER BY started_at DESC, id DESC",
        )
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map(
            rusqlite::params![thread.value(), session, slot.map(|s| s.value())],
            |r| r.get::<_, i64>(0),
        )
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(map_sql_err)?;
    Ok(rows.into_iter().map(AgentTurnId::new).collect())
}

/// Give the open turn of `session` (on `thread`) the harness's own id for
/// it, when it has none yet: a harness that names a turn only after the
/// prompt that opened it was recorded (Codex's `turn/started`).
pub fn set_harness_turn_tx(
    conn: &Connection,
    thread: ThreadId,
    session: oxplow_domain::AgentSessionId,
    harness_turn: &str,
) -> Result<(), DomainError> {
    conn.execute(
        "UPDATE agent_turn SET harness_turn_id = ?3
          WHERE thread_id = ?1 AND agent_session_id = ?2
            AND ended_at IS NULL AND harness_turn_id IS NULL",
        rusqlite::params![thread.value(), session.value(), harness_turn],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

/// The thread's turn the harness itself called `harness_turn` (its own id
/// for the turn), newest first when several share it.
pub fn turn_by_harness_id_tx(
    conn: &Connection,
    thread: ThreadId,
    harness_turn: &str,
) -> Result<Option<AgentTurnId>, DomainError> {
    conn.query_row(
        "SELECT id FROM agent_turn
          WHERE thread_id = ?1 AND harness_turn_id = ?2
          ORDER BY id DESC LIMIT 1",
        rusqlite::params![thread.value(), harness_turn],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|id| id.map(AgentTurnId::new))
    .map_err(map_sql_err)
}

/// What opened a turn: who, the text delivered, and the turn whose work it
/// goes on with, as far as the harness said.
#[derive(Debug, Clone)]
pub struct TurnOpening<'a> {
    /// The text that opened it, as the harness delivered it.
    pub prompt: &'a str,
    pub source: TurnSource,
    /// The harness's own id of the turn (Claude's `prompt_id`).
    pub harness_turn: Option<&'a str>,
    /// The turn whose tool call started the job, or in which the subagent
    /// started.
    pub cause_turn: Option<AgentTurnId>,
    /// The harness's own name for the cause (a tool call id, a subagent
    /// id, a sender's socket).
    pub cause_ref: Option<&'a str>,
    /// How `cause_turn` is known; `None` with no cause turn.
    pub cause_basis: Option<CauseBasis>,
    /// Another session's name for itself, on a peer's turn.
    pub sender: Option<&'a str>,
}

impl<'a> TurnOpening<'a> {
    /// A turn `source` opened with `prompt`, its cause unknown.
    pub fn new(source: TurnSource, prompt: &'a str) -> Self {
        TurnOpening {
            prompt,
            source,
            harness_turn: None,
            cause_turn: None,
            cause_ref: None,
            cause_basis: None,
            sender: None,
        }
    }

    /// The same, going on with `cause`, known as `basis`; unchanged with
    /// no cause.
    pub fn caused_by(self, cause: Option<AgentTurnId>, basis: CauseBasis) -> Self {
        TurnOpening {
            cause_turn: cause,
            cause_basis: cause.map(|_| basis),
            ..self
        }
    }
}

/// Turn `turn` joins its request: the request of `cause`, the turn it goes
/// on with, when that has one; else a request it starts. The cause always
/// opened first, so its request is known now.
fn join_request_tx(
    conn: &Connection,
    thread: ThreadId,
    turn: AgentTurnId,
    cause: Option<AgentTurnId>,
) -> Result<i64, DomainError> {
    let joined: Option<i64> = match cause {
        Some(cause) => conn
            .query_row(
                "SELECT request_id FROM agent_turn WHERE id = ?1",
                [cause.value()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?
            .flatten(),
        None => None,
    };
    let request = match joined {
        Some(request) => request,
        None => {
            conn.execute(
                "INSERT INTO request (thread_id, first_turn_id) VALUES (?1, ?2)",
                params![thread.value(), turn.value()],
            )
            .map_err(map_sql_err)?;
            conn.last_insert_rowid()
        }
    };
    conn.execute(
        "UPDATE agent_turn SET request_id = ?2 WHERE id = ?1",
        params![turn.value(), request],
    )
    .map_err(map_sql_err)?;
    Ok(request)
}

/// Open a turn in agent session `agent_session` on `thread` and log
/// `agent.turn.started`, in the caller's transaction (`session` is the
/// harness's own session id).
pub fn open_turn_tx(
    conn: &Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    agent_session: Option<AgentSessionId>,
    opening: &TurnOpening<'_>,
    session: Option<&str>,
    started_at: Timestamp,
) -> Result<AgentTurnId, DomainError> {
    let anchors = activity_anchors_tx(conn, thread, agent_session)?;
    conn.execute(
        "INSERT INTO agent_turn (thread_id, agent_session_id, prompt, session_id, started_at,
                                 source, harness_turn_id, cause_turn_id, cause_ref, cause_basis,
                                 sender)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            thread.value(),
            anchors.agent_session_id.map(|s| s.value()),
            opening.prompt,
            session,
            ts_to_string(started_at),
            opening.source.as_str(),
            opening.harness_turn,
            opening.cause_turn.map(|t| t.value()),
            opening.cause_ref,
            opening.cause_basis.map(CauseBasis::as_str),
            opening.sender,
        ],
    )
    .map_err(map_sql_err)?;
    let id = AgentTurnId::new(conn.last_insert_rowid());
    join_request_tx(conn, thread, id, opening.cause_turn)?;
    let env = ev
        .typed::<AgentTurnStarted>(&AgentTurnStartedV3 {
            turn: id.to_string(),
            thread: thread.to_string(),
            session: session.map(str::to_string),
            source: opening.source,
            cause_turn: opening.cause_turn.map(|t| t.to_string()),
        })
        .with_anchors(Anchors {
            turn_id: Some(id.value()),
            ..anchors
        })
        .with_subject([turn_uri(id), thread_uri(thread)]);
    ev.append(conn, &env)?;
    Ok(id)
}

/// How a turn ended.
#[derive(Debug, Clone)]
pub struct TurnEnd<'a> {
    /// When: the time of the hook (or command) that ended it.
    pub at: Timestamp,
    pub outcome: TurnOutcome,
    pub answer: Option<&'a str>,
    pub transcript_path: Option<&'a str>,
    /// Counts the harness reported with the turn (the Codex observer).
    pub usage: Option<oxplow_domain::events::schema::TurnUsage>,
    /// The model the turn ran on, when its harness said.
    pub model: Option<&'a str>,
    /// The reasoning effort it ran at, when its harness said.
    pub effort: Option<&'a str>,
    /// Tokens in the context the turn ended on, when its harness said.
    pub context_tokens: Option<i64>,
    /// The size of that context's window, when its harness said.
    pub context_window: Option<i64>,
    /// The work still running when it ended, when its harness said: on
    /// the event only (`agent_job` is the record of each job).
    pub left_running: Option<&'a [oxplow_domain::hook::RunningWork]>,
    /// The harness's own words for an error that ended it.
    pub error: Option<&'a str>,
}

impl TurnEnd<'_> {
    pub fn new(at: Timestamp, outcome: TurnOutcome) -> Self {
        Self {
            at,
            outcome,
            answer: None,
            transcript_path: None,
            usage: None,
            model: None,
            effort: None,
            context_tokens: None,
            context_window: None,
            left_running: None,
            error: None,
        }
    }
}

/// Close turn `id` and log `agent.turn.ended`, in the caller's
/// transaction. Returns its thread, or `None` when it was already closed
/// (nothing logged).
pub fn close_turn_tx(
    conn: &Connection,
    ev: &EventCtx<'_>,
    id: AgentTurnId,
    end: &TurnEnd<'_>,
) -> Result<Option<ThreadId>, DomainError> {
    let closed: Option<(i64, Option<i64>)> = conn
        .query_row(
            "UPDATE agent_turn SET ended_at = ?2, answer = COALESCE(?3, answer),
                    model = ?4, effort = ?5, context_tokens = ?6, context_window = ?7,
                    outcome = ?8, error = ?9
              WHERE id = ?1 AND ended_at IS NULL
              RETURNING thread_id, agent_session_id",
            params![
                id.value(),
                ts_to_string(end.at),
                end.answer,
                end.model,
                end.effort,
                end.context_tokens,
                end.context_window,
                end.outcome.as_str(),
                end.error
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some((thread, session)) = closed else {
        return Ok(None);
    };
    let (thread, session) = (ThreadId::new(thread), session.map(AgentSessionId::new));
    let env = ev
        .typed::<AgentTurnEnded>(&AgentTurnEndedV5 {
            turn: id.to_string(),
            thread: thread.to_string(),
            outcome: end.outcome,
            transcript_path: end.transcript_path.map(str::to_string),
            usage: end.usage.clone(),
            left_running: end.left_running.map(<[_]>::to_vec),
            error: end.error.map(str::to_string),
        })
        .with_anchors(Anchors {
            turn_id: Some(id.value()),
            ..activity_anchors_tx(conn, thread, session)?
        })
        .with_subject([turn_uri(id), thread_uri(thread)]);
    ev.append(conn, &env)?;
    Ok(Some(thread))
}

// -- Agent status ------------------------------------------------------

/// One `agent.status.changed` row (`thread_id, agent_session_id, v,
/// payload, at`, and the thread's `stream_id`) as its session's status,
/// read at the type's newest version.
fn row_to_status(
    vocabulary: &Vocabulary,
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<AgentStatus> {
    let thread: i64 = row.get(0)?;
    let session: Option<i64> = row.get(1)?;
    let v: u32 = row.get(2)?;
    let payload: String = row.get(3)?;
    let at: String = row.get(4)?;
    let stream: i64 = row.get(5)?;
    let decode = || -> Result<AgentStatus, DomainError> {
        let value = serde_json::from_str(&payload)
            .map_err(|e| DomainError::Invalid(format!("agent.status.changed payload: {e}")))?;
        let (_, value) = vocabulary.upcast_to_latest(AgentStatusChanged::TYPE, v, value)?;
        let p: <AgentStatusChanged as EventType>::Payload = serde_json::from_value(value)
            .map_err(|e| DomainError::Invalid(format!("agent.status.changed payload: {e}")))?;
        Ok(AgentStatus {
            thread_id: ThreadId::new(thread),
            stream_id: StreamId::new(stream),
            agent_session_id: session.map(AgentSessionId::new),
            state: p.state.into(),
            detail: p.detail,
            updated_at: string_to_ts(&at)?,
        })
    };
    decode().map_err(map_err_text)
}

/// Agent session `session`'s current status on `thread` (`None`: the
/// activity no session claims): its newest `agent.status.changed`.
pub fn last_status_tx(
    conn: &Connection,
    vocabulary: &Vocabulary,
    thread: ThreadId,
    session: Option<AgentSessionId>,
) -> Result<Option<AgentStatus>, DomainError> {
    conn.query_row(
        // An expired payload (the retention sweep) says nothing: the
        // newest event decides, and if it expired there is no status.
        "SELECT thread_id, agent_session_id, v, payload, at, stream_id FROM (
           SELECT e.thread_id, e.agent_session_id, e.v, e.payload, e.at, th.stream_id,
                  e.payload_expired_at
             FROM event_log e JOIN threads th ON th.id = e.thread_id
            WHERE e.thread_id = ?1 AND e.agent_session_id IS ?3 AND e.type = ?2
            ORDER BY e.seq DESC LIMIT 1)
          WHERE payload_expired_at IS NULL",
        params![
            thread.value(),
            AgentStatusChanged::TYPE,
            session.map(|s| s.value())
        ],
        |r| row_to_status(vocabulary, r),
    )
    .optional()
    .map_err(map_sql_err)
}

/// The current status of every open session of an existing thread, and of
/// each thread's unclaimed activity, by thread then session.
fn all_statuses_tx(
    conn: &Connection,
    vocabulary: &Vocabulary,
) -> Result<Vec<AgentStatus>, DomainError> {
    let mut stmt = conn
        .prepare(
            "SELECT e.thread_id, e.agent_session_id, e.v, e.payload, e.at, th.stream_id
               FROM event_log e JOIN threads th ON th.id = e.thread_id
               LEFT JOIN agent_session s ON s.id = e.agent_session_id
              WHERE e.seq IN (SELECT MAX(seq) FROM event_log
                               WHERE type = ?1 AND thread_id IS NOT NULL
                               GROUP BY thread_id, agent_session_id)
                AND e.payload_expired_at IS NULL
                AND (e.agent_session_id IS NULL OR s.closed_at IS NULL)
              ORDER BY e.thread_id, e.agent_session_id IS NOT NULL, e.agent_session_id",
        )
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map([AgentStatusChanged::TYPE], |r| row_to_status(vocabulary, r))
        .map_err(map_sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(map_sql_err)?;
    Ok(rows)
}

/// Log agent session `session`'s status change on `thread`, anchored to
/// the session's open turn — or, for the status a Stop sets, to the turn
/// that Stop closed (`turn`), so the turn's own record says how it ended.
pub fn log_status_tx(
    conn: &Connection,
    ev: &EventCtx<'_>,
    thread: ThreadId,
    session: Option<AgentSessionId>,
    turn: Option<AgentTurnId>,
    state: oxplow_domain::AgentStatusState,
    detail: Option<String>,
) -> Result<(), DomainError> {
    use oxplow_domain::events::schema::{AgentStatusChangedV2, LoggedAgentStatus};
    let mut anchors = activity_anchors_tx(conn, thread, session)?;
    if let Some(turn) = turn {
        anchors.turn_id = Some(turn.value());
    }
    let env = ev
        .typed::<AgentStatusChanged>(&AgentStatusChangedV2 {
            thread: thread.to_string(),
            state: LoggedAgentStatus::of(state).ok_or_else(|| {
                DomainError::Invalid(format!("{state:?} is derived, never logged"))
            })?,
            detail,
        })
        .with_anchors(anchors)
        .with_subject([thread_uri(thread)]);
    ev.append(conn, &env)?;
    Ok(())
}

/// Close agent session `session`'s slot (`reason`), in the caller's
/// transaction: its open turns end `session_closed` and it
/// logs `stopped`. Its process is the caller's to stop once this commits.
/// `false` when it was already closed (nothing done).
pub fn close_session_tx(
    conn: &Connection,
    ev: &EventCtx<'_>,
    session: AgentSessionId,
    reason: oxplow_domain::agent_session::SessionCloseReason,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let Some(row) = crate::agent_session_store::get_tx(conn, session)? else {
        return Ok(false);
    };
    if !crate::agent_session_store::close_tx(conn, session, reason, now)? {
        return Ok(false);
    }
    let end = TurnEnd::new(now, TurnOutcome::SessionClosed);
    // Its jobs will never report.
    crate::agent_job_store::lose_unreported_tx(conn, row.thread_id, Some(session), now)?;
    let mut closed = None;
    for id in open_turn_ids_in_tx(conn, row.thread_id, Some(session))? {
        if close_turn_tx(conn, ev, id, &end)?.is_some() && closed.is_none() {
            closed = Some(id);
        }
    }
    let stopped = oxplow_domain::AgentStatusState::Stopped;
    let current = last_status_tx(conn, ev.vocabulary, row.thread_id, Some(session))?;
    if current.is_none_or(|s| s.state != stopped) {
        log_status_tx(
            conn,
            ev,
            row.thread_id,
            Some(session),
            closed,
            stopped,
            Some("session closed".into()),
        )?;
    }
    Ok(true)
}

/// Agent status read from the event log. There is no write side: the
/// hook ingest logs `agent.status.changed` and that is the record.
#[derive(Clone)]
pub struct SqliteAgentStatusStore {
    db: Database,
    vocabulary: VocabularyHandle,
}

impl SqliteAgentStatusStore {
    pub fn new(db: Database, vocabulary: VocabularyHandle) -> Self {
        Self { db, vocabulary }
    }
}

#[async_trait]
impl AgentStatusStore for SqliteAgentStatusStore {
    async fn get(
        &self,
        thread: &ThreadId,
        session: Option<AgentSessionId>,
    ) -> Result<Option<AgentStatus>, DomainError> {
        let (vocabulary, thread) = (self.vocabulary.clone(), *thread);
        self.db
            .call_mut(move |c| last_status_tx(c, &vocabulary.current(), thread, session))
            .await
    }

    async fn list_all(&self) -> Result<Vec<AgentStatus>, DomainError> {
        let vocabulary = self.vocabulary.clone();
        self.db
            .call_mut(move |c| all_statuses_tx(c, &vocabulary.current()))
            .await
    }
}

/// `agent_turn` rows, and the `agent.turn.started` / `agent.turn.ended`
/// events logged in the same transaction as the row changes (P2.3).
#[derive(Clone)]
pub struct SqliteAgentTurnStore {
    db: Database,
    vocabulary: VocabularyHandle,
}

impl SqliteAgentTurnStore {
    pub fn new(db: Database) -> Self {
        Self::with_vocabulary(db, VocabularyHandle::core())
    }

    pub fn with_vocabulary(db: Database, vocabulary: VocabularyHandle) -> Self {
        Self { db, vocabulary }
    }
}

#[async_trait]
impl AgentTurnStore for SqliteAgentTurnStore {
    async fn open(&self, turn: &AgentTurn) -> Result<AgentTurnId, DomainError> {
        let turn = turn.clone();
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                if turn.id.is_placeholder() {
                    let vocabulary = vocabulary.current();
                    let ev = EventCtx::system(&vocabulary, "hook_ingest");
                    let source = turn.source.unwrap_or(TurnSource::Unknown);
                    return open_turn_tx(
                        tx,
                        &ev,
                        turn.thread_id,
                        turn.agent_session_id,
                        &TurnOpening::new(source, &turn.prompt),
                        turn.session_id.as_deref(),
                        turn.started_at,
                    );
                }
                // Re-writing an existing id is an update, not a new turn.
                tx.execute(
                    "INSERT INTO agent_turn
                       (id, thread_id, agent_session_id, prompt, answer, session_id, started_at, ended_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                        prompt = excluded.prompt,
                        session_id = excluded.session_id",
                    params![
                        turn.id.value(),
                        turn.thread_id.value(),
                        turn.agent_session_id.map(|s| s.value()),
                        turn.prompt,
                        turn.answer,
                        turn.session_id,
                        ts_to_string(turn.started_at),
                        turn.ended_at.map(ts_to_string),
                    ],
                )
                .map_err(map_sql_err)?;
                Ok(turn.id)
            })
            .await
    }

    /// Outside the hook ingest (which closes in its own transaction), a
    /// turn is closed by restart recovery: `Restart` logs as
    /// `system:recovery`.
    async fn close(
        &self,
        id: &AgentTurnId,
        answer: Option<String>,
        outcome: TurnOutcome,
    ) -> Result<bool, DomainError> {
        let id = *id;
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                let component = match outcome {
                    TurnOutcome::Restart => "recovery",
                    _ => "hook_ingest",
                };
                let vocabulary = vocabulary.current();
                let ev = EventCtx::system(&vocabulary, component);
                // A turn recovery closes died with its process: it ended at
                // its last logged activity, not when oxplow started again.
                let at = match outcome {
                    TurnOutcome::Restart => last_activity_tx(tx, id)?,
                    _ => Timestamp::now(),
                };
                let end = TurnEnd {
                    answer: answer.as_deref(),
                    ..TurnEnd::new(at, outcome)
                };
                Ok(close_turn_tx(tx, &ev, id, &end)?.is_some())
            })
            .await
    }

    async fn get(&self, id: &AgentTurnId) -> Result<Option<AgentTurn>, DomainError> {
        let id = *id;
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare("SELECT * FROM agent_turn WHERE id = ?1")?;
                let mut rows = stmt.query_map(params![id.value()], row_to_turn)?;
                rows.next().transpose()
            })
            .await
    }

    async fn list_open(&self, thread: &ThreadId) -> Result<Vec<AgentTurn>, DomainError> {
        let thread = *thread;
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT * FROM agent_turn WHERE thread_id = ?1 AND ended_at IS NULL
                     ORDER BY started_at DESC",
                )?;
                let rows = stmt.query_map(params![thread.value()], row_to_turn)?;
                rows.collect()
            })
            .await
    }

    async fn list_all_open(&self) -> Result<Vec<AgentTurn>, DomainError> {
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT * FROM agent_turn WHERE ended_at IS NULL
                     ORDER BY started_at DESC",
                )?;
                let rows = stmt.query_map([], row_to_turn)?;
                rows.collect()
            })
            .await
    }

    async fn list_for_thread(
        &self,
        thread: &ThreadId,
        limit: usize,
    ) -> Result<Vec<AgentTurn>, DomainError> {
        let thread = *thread;
        self.db
            .call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT * FROM agent_turn WHERE thread_id = ?1
                     ORDER BY started_at DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![thread.value(), limit as i64], row_to_turn)?;
                rows.collect()
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream_store::SqliteStreamStore;
    use crate::thread_store::SqliteThreadStore;
    use oxplow_domain::stores::{StreamStore, ThreadStore};
    use oxplow_domain::{Stream, StreamId, StreamKind, Thread};

    async fn fixture() -> (Database, ThreadId) {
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
        (db, t.id)
    }

    fn log_status(
        db: &Database,
        vocabulary: &Vocabulary,
        thread: ThreadId,
        state: oxplow_domain::AgentStatusState,
        detail: Option<&str>,
    ) {
        use oxplow_domain::events::schema::AgentStatusChangedV2;
        let conn = db.conn().unwrap();
        let ev = EventCtx::system(vocabulary, "test");
        let env = ev
            .typed::<AgentStatusChanged>(&AgentStatusChangedV2 {
                thread: thread.to_string(),
                state: oxplow_domain::events::schema::LoggedAgentStatus::of(state).unwrap(),
                detail: detail.map(str::to_string),
            })
            .with_anchors(anchors_for_thread_tx(&conn, thread).unwrap())
            .with_subject([thread_uri(thread)]);
        ev.append(&conn, &env).unwrap();
    }

    #[tokio::test]
    async fn status_is_the_newest_logged_status_change() {
        use oxplow_domain::AgentStatusState as S;
        let (db, tid) = fixture().await;
        let vocabulary = VocabularyHandle::core();
        let store = SqliteAgentStatusStore::new(db.clone(), vocabulary.clone());
        assert!(store.get(&tid, None).await.unwrap().is_none());
        assert!(store.list_all().await.unwrap().is_empty());

        log_status(&db, &vocabulary.current(), tid, S::Running, None);
        log_status(
            &db,
            &vocabulary.current(),
            tid,
            S::AwaitingUser,
            Some("A or B?"),
        );

        // A fresh store over the same database (a restarted daemon) reads it.
        let store = SqliteAgentStatusStore::new(db.clone(), vocabulary);
        let got = store.get(&tid, None).await.unwrap().unwrap();
        assert_eq!(got.state, S::AwaitingUser);
        assert_eq!(got.detail.as_deref(), Some("A or B?"));
        // It names its thread's stream, so a view over every stream files
        // it without a lookup.
        let stream = crate::thread_store::get_tx(&db.conn().unwrap(), tid)
            .unwrap()
            .unwrap()
            .stream_id;
        assert_eq!(got.stream_id, stream);
        let all = store.list_all().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0], got);
    }

    /// The retention sweep blanks an old event's payload to `{}`. A thread
    /// whose newest status expired reads as having none, not as an error:
    /// `get` and `list_all` ignore the expired event.
    #[tokio::test]
    async fn an_expired_status_reads_as_no_status() {
        use oxplow_domain::AgentStatusState as S;
        let (db, tid) = fixture().await;
        let vocabulary = VocabularyHandle::core();
        let store = SqliteAgentStatusStore::new(db.clone(), vocabulary.clone());
        log_status(&db, &vocabulary.current(), tid, S::Stopped, None);
        db.conn()
            .unwrap()
            .execute(
                "UPDATE event_log SET payload = '{}', payload_expired_at = at
                  WHERE type = 'agent.status.changed'",
                [],
            )
            .unwrap();
        assert!(store.get(&tid, None).await.unwrap().is_none());
        assert!(store.list_all().await.unwrap().is_empty());
    }

    /// Status is per agent session: each session's newest
    /// `agent.status.changed` is its own, and a closed session's isn't
    /// listed.
    #[tokio::test]
    async fn each_session_has_its_own_status() {
        use oxplow_domain::AgentStatusState as S;
        let (db, tid) = fixture().await;
        let vocabulary = VocabularyHandle::core();
        let open = |at| {
            let db = db.clone();
            async move {
                db.transaction(move |tx| {
                    crate::agent_session_store::insert_tx(
                        tx,
                        &oxplow_domain::agent_session::NewAgentSession::terminal(tid, "claude"),
                        Timestamp::from_unix_ms(at),
                    )
                })
                .await
                .unwrap()
                .id
            }
        };
        let (a, b, c) = (open(1).await, open(2).await, open(3).await);
        let log = |session, state| {
            use oxplow_domain::events::schema::AgentStatusChangedV2;
            let conn = db.conn().unwrap();
            let vocabulary = vocabulary.current();
            let ev = EventCtx::system(&vocabulary, "test");
            let env = ev
                .typed::<AgentStatusChanged>(&AgentStatusChangedV2 {
                    thread: tid.to_string(),
                    state: oxplow_domain::events::schema::LoggedAgentStatus::of(state).unwrap(),
                    detail: None,
                })
                .with_anchors(Anchors {
                    agent_session_id: Some(session),
                    ..anchors_for_thread_tx(&conn, tid).unwrap()
                })
                .with_subject([thread_uri(tid)]);
            ev.append(&conn, &env).unwrap();
        };
        log(a, S::Running);
        log(b, S::AwaitingUser);
        log(a, S::Idle);
        log(c, S::Running);
        db.transaction(move |tx| {
            crate::agent_session_store::close_tx(
                tx,
                c,
                oxplow_domain::agent_session::SessionCloseReason::Closed,
                Timestamp::from_unix_ms(4),
            )
        })
        .await
        .unwrap();
        let store = SqliteAgentStatusStore::new(db.clone(), vocabulary);
        assert_eq!(
            store.get(&tid, Some(a)).await.unwrap().unwrap().state,
            S::Idle
        );
        assert_eq!(
            store.get(&tid, Some(b)).await.unwrap().unwrap().state,
            S::AwaitingUser
        );
        let all: Vec<_> = store
            .list_all()
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.agent_session_id, s.state))
            .collect();
        assert_eq!(all, vec![(Some(a), S::Idle), (Some(b), S::AwaitingUser)]);
    }

    /// A subagent's start, finish, kind, turn and calls are read in one
    /// pass over the subagent events and one over the calls that name one,
    /// not by a subquery per subagent: that re-read the events (their id is
    /// inside the payload) and scanned every tool call for each of
    /// thousands of subagents, past `query_sql`'s 5 s.
    #[test]
    fn the_subagent_model_reads_events_and_calls_once() {
        let db = Database::in_memory();
        let plan: Vec<String> = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("EXPLAIN QUERY PLAN SELECT * FROM v_subagent")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(3))?;
                rows.collect()
            })
            .unwrap();
        assert!(
            !plan.iter().any(|step| step.contains("CORRELATED")),
            "{plan:#?}"
        );
    }

    /// A session's status is found from its own events, newest first, not by
    /// walking every status change ever logged: the view backs what a person
    /// waits on, and the log only grows.
    #[test]
    fn the_status_model_starts_from_the_open_sessions() {
        let db = Database::in_memory();
        let plan: Vec<String> = db
            .with_conn(|conn| {
                let mut stmt =
                    conn.prepare("EXPLAIN QUERY PLAN SELECT * FROM v_agent_session_status")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(3))?;
                rows.collect()
            })
            .unwrap();
        assert!(
            !plan.iter().any(|step| step.contains("event_log_type_seq")),
            "{plan:?}"
        );
    }

    /// `v_agent_status` rolls a thread's open sessions up by the same rule
    /// as `oxplow_domain::agent::roll_up_status`, for every pair of logged
    /// states (`stalled` is derived, never logged); `v_agent_session_status`
    /// holds each session's own.
    #[tokio::test]
    async fn the_status_model_rolls_sessions_up_like_the_rule() {
        use oxplow_domain::AgentStatusState as S;
        let logged = [S::Idle, S::Running, S::AwaitingUser, S::Stopped, S::Error];
        for a in logged {
            for b in logged {
                let (db, tid) = fixture().await;
                let vocabulary = VocabularyHandle::core();
                let conn = db.conn().unwrap();
                for (at, state) in [(1, a), (2, b)] {
                    let session = crate::agent_session_store::insert_tx(
                        &conn,
                        &oxplow_domain::agent_session::NewAgentSession::terminal(tid, "claude"),
                        Timestamp::from_unix_ms(at),
                    )
                    .unwrap()
                    .id;
                    use oxplow_domain::events::schema::AgentStatusChangedV2;
                    let vocabulary = vocabulary.current();
                    let ev = EventCtx::system(&vocabulary, "test");
                    let env = ev
                        .typed::<AgentStatusChanged>(&AgentStatusChangedV2 {
                            thread: tid.to_string(),
                            state: oxplow_domain::events::schema::LoggedAgentStatus::of(state)
                                .unwrap(),
                            detail: None,
                        })
                        .with_anchors(Anchors {
                            agent_session_id: Some(session),
                            ..anchors_for_thread_tx(&conn, tid).unwrap()
                        })
                        .with_subject([thread_uri(tid)]);
                    ev.append(&conn, &env).unwrap();
                }
                let rolled: String = conn
                    .query_row(
                        "SELECT state FROM v_agent_status WHERE thread_id = ?1",
                        [tid.value()],
                        |r| r.get(0),
                    )
                    .unwrap();
                let expected = oxplow_domain::agent::roll_up_status([a, b]).unwrap();
                assert_eq!(
                    serde_json::from_value::<S>(serde_json::Value::String(rolled)).unwrap(),
                    expected,
                    "{a:?} + {b:?}"
                );
                let per_session: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM v_agent_session_status WHERE thread_id = ?1",
                        [tid.value()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(per_session, 2);
            }
        }
    }

    /// A turn the harness names only after it opened takes the id once, and
    /// `turn_by_harness_id_tx` then finds it; a closed turn is left alone.
    #[tokio::test]
    async fn a_turn_named_after_it_opened_takes_the_harness_id() {
        let (db, tid) = fixture().await;
        let session = db
            .transaction(move |tx| {
                crate::agent_session_store::insert_tx(
                    tx,
                    &oxplow_domain::agent_session::NewAgentSession::terminal(tid, "codex"),
                    Timestamp::from_unix_ms(1),
                )
            })
            .await
            .unwrap()
            .id;
        let store = SqliteAgentTurnStore::new(db.clone());
        let turn = AgentTurn {
            id: AgentTurnId::placeholder(),
            thread_id: tid,
            agent_session_id: Some(session),
            prompt: "go".into(),
            answer: None,
            session_id: Some("s1".into()),
            started_at: Timestamp::now(),
            ended_at: None,
            source: Some(oxplow_domain::hook::TurnSource::Person),
        };
        let id = store.open(&turn).await.unwrap();
        let found = db
            .transaction(move |tx| {
                set_harness_turn_tx(tx, tid, session, "cx1")?;
                set_harness_turn_tx(tx, tid, session, "cx2")?;
                turn_by_harness_id_tx(tx, tid, "cx1")
            })
            .await
            .unwrap();
        assert_eq!(found, Some(id));
    }

    #[tokio::test]
    async fn agent_turn_open_then_close() {
        let (db, tid) = fixture().await;
        let session = db
            .transaction(move |tx| {
                crate::agent_session_store::insert_tx(
                    tx,
                    &oxplow_domain::agent_session::NewAgentSession::terminal(tid, "claude"),
                    Timestamp::from_unix_ms(1),
                )
            })
            .await
            .unwrap()
            .id;
        let store = SqliteAgentTurnStore::new(db.clone());
        let turn = AgentTurn {
            id: AgentTurnId::placeholder(),
            thread_id: tid,
            agent_session_id: Some(session),
            prompt: "do the thing".into(),
            answer: None,
            session_id: Some("s1".into()),
            started_at: Timestamp::now(),
            ended_at: None,
            source: Some(oxplow_domain::hook::TurnSource::Person),
        };
        let id = store.open(&turn).await.unwrap();
        let open = store.list_open(&tid).await.unwrap();
        assert_eq!(open.len(), 1);
        store
            .close(&id, Some("done".into()), TurnOutcome::Completed)
            .await
            .unwrap();
        // A second close is a no-op: no second event.
        store
            .close(&id, None, TurnOutcome::Interrupted)
            .await
            .unwrap();
        let still_open = store.list_open(&tid).await.unwrap();
        assert!(still_open.is_empty());
        let got = store.get(&id).await.unwrap().unwrap();
        assert!(got.ended_at.is_some());
        assert_eq!(got.answer.as_deref(), Some("done"));
        // The turn ran in its thread's session.
        assert_eq!(got.agent_session_id, Some(session));

        // Both edges are in the log, anchored to the turn, thread, stream
        // and session.
        let stream = r_stream(&db, tid);
        let conn = db.conn().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT type, payload, turn_id, thread_id, stream_id, agent_session_id
                   FROM event_log ORDER BY seq",
            )
            .unwrap();
        struct Logged {
            ty: String,
            payload: serde_json::Value,
            anchors: [Option<i64>; 4],
        }
        let rows: Vec<Logged> = stmt
            .query_map([], |r| {
                Ok(Logged {
                    ty: r.get(0)?,
                    payload: serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
                    anchors: [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                })
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].ty, "agent.turn.started");
        assert_eq!(rows[0].payload["turn"], id.to_string());
        assert_eq!(rows[0].payload["session"], "s1");
        assert_eq!(rows[1].ty, "agent.turn.ended");
        assert_eq!(rows[1].payload["outcome"], "completed");
        for r in &rows {
            let [turn, thread, stream_anchor, session_anchor] = r.anchors;
            assert_eq!(turn, Some(id.value()));
            assert_eq!(thread, Some(tid.value()));
            assert_eq!(stream_anchor, Some(stream));
            assert_eq!(session_anchor, Some(session.value()));
        }
    }

    /// The model, effort and context fill a harness reported with the
    /// turn's end are on the turn (and its model); a turn whose harness said
    /// nothing has none.
    #[tokio::test]
    async fn a_turn_records_the_model_and_effort_it_ended_on() {
        let (db, tid) = fixture().await;
        let store = SqliteAgentTurnStore::new(db.clone());
        let mut ids = Vec::new();
        for prompt in ["with", "without"] {
            let turn = AgentTurn {
                id: AgentTurnId::placeholder(),
                thread_id: tid,
                agent_session_id: None,
                prompt: prompt.into(),
                answer: None,
                session_id: None,
                started_at: Timestamp::now(),
                ended_at: None,
                source: Some(oxplow_domain::hook::TurnSource::Person),
            };
            ids.push(store.open(&turn).await.unwrap());
        }
        let (with, without) = (ids[0], ids[1]);
        let vocabulary = store.vocabulary.clone();
        db.transaction(move |tx| {
            let vocabulary = vocabulary.current();
            let ev = EventCtx::system(&vocabulary, "hook_ingest");
            let run = TurnEnd {
                model: Some("claude-opus-4-8"),
                effort: Some("high"),
                context_tokens: Some(52_000),
                context_window: Some(200_000),
                ..TurnEnd::new(Timestamp::now(), TurnOutcome::Completed)
            };
            close_turn_tx(tx, &ev, with, &run)?;
            close_turn_tx(
                tx,
                &ev,
                without,
                &TurnEnd::new(Timestamp::now(), TurnOutcome::Completed),
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let conn = db.conn().unwrap();
        type RanOn = (Option<String>, Option<String>, Option<i64>, Option<i64>);
        let ran_on = |id: AgentTurnId| -> RanOn {
            conn.query_row(
                "SELECT model, effort, context_tokens, context_window
                   FROM v_agent_turn WHERE id = ?1",
                params![id.value()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        assert_eq!(
            ran_on(with),
            (
                Some("claude-opus-4-8".into()),
                Some("high".into()),
                Some(52_000),
                Some(200_000)
            )
        );
        assert_eq!(ran_on(without), (None, None, None, None));
    }

    fn r_stream(db: &Database, t: ThreadId) -> i64 {
        db.conn()
            .unwrap()
            .query_row(
                "SELECT stream_id FROM threads WHERE id = ?1",
                params![t.value()],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// P3.3: outside the hook ingest a turn is closed by restart
    /// recovery, and its `agent.turn.ended` says so.
    #[tokio::test]
    async fn a_restart_close_is_logged_as_recovery() {
        let db = Database::in_memory();
        let now = "2026-09-29T00:00:00.000000Z";
        let seed = format!(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'a', 'main', 'r', 'r', '/r', '{now}', '{now}');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at)
               VALUES (1, 1, 't', '{now}', '{now}');"
        );
        db.transaction(move |tx| tx.execute_batch(&seed).map_err(map_sql_err))
            .await
            .unwrap();
        let store = SqliteAgentTurnStore::new(db.clone());
        let id = store
            .open(&AgentTurn {
                id: AgentTurnId::placeholder(),
                thread_id: ThreadId::new(1),
                agent_session_id: None,
                prompt: "p".into(),
                answer: None,
                session_id: None,
                started_at: Timestamp::now(),
                ended_at: None,
                source: Some(oxplow_domain::hook::TurnSource::Person),
            })
            .await
            .unwrap();
        assert!(store.close(&id, None, TurnOutcome::Restart).await.unwrap());
        let source: String = db
            .transaction(|tx| {
                tx.query_row(
                    "SELECT source FROM event_log WHERE type = 'agent.turn.ended'",
                    [],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)
            })
            .await
            .unwrap();
        assert_eq!(source, "system:recovery");
    }

    /// A turn recovery closes ended when its last activity was, not when
    /// the app started again: it was dead since then.
    #[tokio::test]
    async fn a_restart_close_is_at_the_turns_last_activity() {
        let db = Database::in_memory();
        let now = "2026-09-29T00:00:00.000000Z";
        let seed = format!(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'a', 'main', 'r', 'r', '/r', '{now}', '{now}');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at)
               VALUES (1, 1, 't', '{now}', '{now}');"
        );
        db.transaction(move |tx| tx.execute_batch(&seed).map_err(map_sql_err))
            .await
            .unwrap();
        let store = SqliteAgentTurnStore::new(db.clone());
        let started = string_to_ts(now).unwrap();
        let id = store
            .open(&AgentTurn {
                id: AgentTurnId::placeholder(),
                thread_id: ThreadId::new(1),
                agent_session_id: None,
                prompt: "p".into(),
                answer: None,
                session_id: None,
                started_at: started,
                ended_at: None,
                source: Some(oxplow_domain::hook::TurnSource::Person),
            })
            .await
            .unwrap();
        let last = "2026-09-29T00:10:00.000000Z";
        let turn = id.value();
        db.transaction(move |tx| {
            // Opening logged its event at the wall clock; place it at the start.
            tx.execute(
                "UPDATE event_log SET at = ?1 WHERE turn_id = ?2",
                params![now, turn],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO event_log (id, type, v, at, source, turn_id, subject, payload)
                 VALUES ('last-activity', 'agent.tool.finished', 1, ?1, 'test', ?2, '[]', '{}')",
                params![last, turn],
            )
            .map_err(map_sql_err)
        })
        .await
        .unwrap();
        assert!(store.close(&id, None, TurnOutcome::Restart).await.unwrap());
        let ended = store.get(&id).await.unwrap().unwrap().ended_at;
        assert_eq!(ended, Some(string_to_ts(last).unwrap()));
    }
}
