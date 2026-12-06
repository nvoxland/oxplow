//! `agent_session` rows: the agent slots a person opened on a thread
//! (`.context/data-model.md` "agent_session").

use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use oxplow_domain::agent_session::{
    AgentSession, BindingOrigin, NewAgentSession, SessionCloseReason,
};
use oxplow_domain::stores::AgentSessionStore;
use oxplow_domain::{AgentSessionId, DomainError, ThreadId, Timestamp};

use crate::database::{map_sql_err, string_to_ts, ts_to_string, Database};
use oxplow_domain::vocabulary::VocabularyHandle;

const COLUMNS: &str = "id, thread_id, harness, title, resume_session_id, host,
                       opened_at, closed_at, closed_reason, updated_at, pid, last_seen_at,
                       native_title, fork_next";

fn conv(e: DomainError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
}

fn invalid(what: &str, value: &str) -> rusqlite::Error {
    conv(DomainError::Storage(format!(
        "unknown agent_session {what}: {value}"
    )))
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentSession> {
    let harness: String = row.get("harness")?;
    let opened_at: String = row.get("opened_at")?;
    let closed_at: Option<String> = row.get("closed_at")?;
    let closed_reason: Option<String> = row.get("closed_reason")?;
    let updated_at: String = row.get("updated_at")?;
    let last_seen_at: Option<String> = row.get("last_seen_at")?;
    Ok(AgentSession {
        id: AgentSessionId::new(row.get("id")?),
        thread_id: ThreadId::new(row.get("thread_id")?),
        harness,
        title: row.get("title")?,
        resume_session_id: row.get("resume_session_id")?,
        host: row.get("host")?,
        opened_at: string_to_ts(&opened_at).map_err(conv)?,
        closed_at: closed_at
            .map(|s| string_to_ts(&s))
            .transpose()
            .map_err(conv)?,
        closed_reason: closed_reason
            .map(|r| SessionCloseReason::parse(&r).ok_or_else(|| invalid("closed_reason", &r)))
            .transpose()?,
        updated_at: string_to_ts(&updated_at).map_err(conv)?,
        pid: row.get("pid")?,
        last_seen_at: last_seen_at
            .map(|s| string_to_ts(&s))
            .transpose()
            .map_err(conv)?,
        native_title: row.get("native_title")?,
        fork_next: row.get::<_, i64>("fork_next")? != 0,
    })
}

fn query(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<AgentSession>, DomainError> {
    let mut stmt = conn
        .prepare(&format!("SELECT {COLUMNS} FROM agent_session {filter}"))
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map(args, row_to_session)
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(map_sql_err)?;
    Ok(rows)
}

pub fn get_tx(conn: &Connection, id: AgentSessionId) -> Result<Option<AgentSession>, DomainError> {
    Ok(query(conn, "WHERE id = ?1", [id.value()])?.pop())
}

/// The thread's open sessions, oldest first: the order their tabs sit in.
pub fn list_open_for_thread_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Vec<AgentSession>, DomainError> {
    query(
        conn,
        "WHERE thread_id = ?1 AND closed_at IS NULL ORDER BY opened_at, id",
        [thread.value()],
    )
}

/// Every session (open or closed) of the stream's threads, oldest first.
pub fn list_for_stream_tx(
    conn: &Connection,
    stream: oxplow_domain::StreamId,
) -> Result<Vec<AgentSession>, DomainError> {
    query(
        conn,
        "WHERE thread_id IN (SELECT id FROM threads WHERE stream_id = ?1)
         ORDER BY opened_at, id",
        [stream.value()],
    )
}

/// How many turns each session ran and the last thing the person said in
/// it, for the sessions of `ids`; a session with no turn has no entry.
pub fn turn_summaries_tx(
    conn: &Connection,
    ids: &[AgentSessionId],
) -> Result<std::collections::HashMap<AgentSessionId, (i64, Option<String>)>, DomainError> {
    let mut out = std::collections::HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    // One grouped read: the count and the newest non-empty prompt (one probe per
    // session, in the same statement).
    let list = ids
        .iter()
        .map(|i| i.value().to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = conn
        .prepare(&format!(
            "SELECT t.agent_session_id, count(*),
                    (SELECT p.prompt FROM agent_turn p
                      WHERE p.agent_session_id = t.agent_session_id AND p.source = 'person'
                        AND p.prompt <> ''
                      ORDER BY p.id DESC LIMIT 1)
               FROM agent_turn t
              WHERE t.agent_session_id IN ({list})
              GROUP BY t.agent_session_id"
        ))
        .map_err(map_sql_err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                AgentSessionId::new(r.get(0)?),
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(map_sql_err)?;
    for (id, turns, last) in rows {
        out.insert(id, (turns, last));
    }
    Ok(out)
}

/// The thread's most recently opened session that is still open.
pub fn newest_open_for_thread_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Option<AgentSession>, DomainError> {
    Ok(query(
        conn,
        "WHERE thread_id = ?1 AND closed_at IS NULL ORDER BY opened_at DESC, id DESC LIMIT 1",
        [thread.value()],
    )?
    .pop())
}

/// The thread's most recently opened session, open or not.
pub fn newest_for_thread_tx(
    conn: &Connection,
    thread: ThreadId,
) -> Result<Option<AgentSession>, DomainError> {
    Ok(query(
        conn,
        "WHERE thread_id = ?1 ORDER BY opened_at DESC, id DESC LIMIT 1",
        [thread.value()],
    )?
    .pop())
}

/// The agent session a report on `thread` came from, by what the sender
/// said, in order: the session it named (`X-Oxplow-Session`; refused when
/// it is another thread's), the session whose resume id is the harness's
/// session id `harness_session` (an open one first, then the newest), the
/// thread's newest open session (one with an open turn first; logged,
/// since every process oxplow starts names its session), or none — a report
/// from an agent oxplow didn't start.
pub fn resolve_tx(
    conn: &Connection,
    thread: ThreadId,
    named: Option<AgentSessionId>,
    harness_session: Option<&str>,
) -> Result<Option<AgentSession>, DomainError> {
    if let Some(id) = named {
        match get_tx(conn, id)? {
            Some(s) if s.thread_id == thread => return Ok(Some(s)),
            _ => {
                tracing::warn!(%id, %thread, "a report named a session not on its thread; ignored")
            }
        }
    }
    if let Some(sid) = harness_session.filter(|s| !s.is_empty()) {
        if let Some(s) = query(
            conn,
            "WHERE thread_id = ?1 AND resume_session_id = ?2
             ORDER BY closed_at IS NULL DESC, opened_at DESC, id DESC LIMIT 1",
            params![thread.value(), sid],
        )?
        .pop()
        {
            return Ok(Some(s));
        }
    }
    let newest = query(
        conn,
        "WHERE thread_id = ?1 AND closed_at IS NULL
         ORDER BY EXISTS (SELECT 1 FROM agent_turn t
                           WHERE t.agent_session_id = agent_session.id AND t.ended_at IS NULL) DESC,
                  opened_at DESC, id DESC
         LIMIT 1",
        [thread.value()],
    )?
    .pop();
    if let Some(s) = &newest {
        tracing::warn!(session = %s.id, %thread, "a report named no session; took the thread's newest");
    }
    Ok(newest)
}

/// Open a session on its thread at `now`.
pub fn insert_tx(
    conn: &Connection,
    new: &NewAgentSession,
    now: Timestamp,
) -> Result<AgentSession, DomainError> {
    let at = ts_to_string(now);
    let id = conn
        .query_row(
            "INSERT INTO agent_session (thread_id, harness, title, opened_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
            params![new.thread_id.value(), new.harness.as_str(), new.title, at],
            |r| r.get::<_, i64>(0),
        )
        .map_err(map_sql_err)?;
    get_tx(conn, AgentSessionId::new(id))?
        .ok_or_else(|| DomainError::Storage("agent_session vanished after insert".into()))
}

/// Close an open session. `false` when it was already closed (or gone).
pub fn close_tx(
    conn: &Connection,
    id: AgentSessionId,
    reason: SessionCloseReason,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let at = ts_to_string(now);
    let n = conn
        .execute(
            "UPDATE agent_session SET closed_at = ?2, closed_reason = ?3, updated_at = ?2
              WHERE id = ?1 AND closed_at IS NULL",
            params![id.value(), at, reason.as_str()],
        )
        .map_err(map_sql_err)?;
    Ok(n == 1)
}

/// Reopen slot `id` that a person closed (`closed`): its close is undone.
/// False when it is open, or closed for another reason (its thread's or
/// stream's close, which reopening that undoes).
pub fn reopen_tx(
    conn: &Connection,
    id: AgentSessionId,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let n = conn
        .execute(
            "UPDATE agent_session SET closed_at = NULL, closed_reason = NULL, updated_at = ?2
              WHERE id = ?1 AND closed_at IS NOT NULL AND closed_reason = 'closed'",
            params![id.value(), ts_to_string(now)],
        )
        .map_err(map_sql_err)?;
    Ok(n == 1)
}

/// Bind the slot to native conversation `native_id`, which it resumes
/// from now on: its open binding ends, one with `origin` opens, the
/// previous conversation's native title goes (never copied across) and a
/// pending fork is done. Binding the conversation it is bound to already
/// changes nothing.
pub fn bind_tx(
    conn: &Connection,
    id: AgentSessionId,
    native_id: &str,
    origin: BindingOrigin,
    now: Timestamp,
) -> Result<(), DomainError> {
    let session = get_tx(conn, id)?.ok_or(DomainError::NotFound)?;
    if session.resume_session_id == native_id {
        return Ok(());
    }
    check_binding_tx(conn, &session, native_id)?;
    write_binding_tx(conn, id, native_id, origin, false, now)
}

/// Bind a new slot to the conversation it will fork (`chosen`, with
/// `fork_next` set), its first launch continuing a copy. The source slot
/// stays on that conversation: a fork doesn't take it, so another open
/// slot on it is no reason to refuse, though a closed slot is. The launch
/// binds the copy with [`bind_tx`].
pub fn bind_fork_tx(
    conn: &Connection,
    id: AgentSessionId,
    native_id: &str,
    now: Timestamp,
) -> Result<(), DomainError> {
    let session = get_tx(conn, id)?.ok_or(DomainError::NotFound)?;
    if !session.is_open() {
        return Err(DomainError::Invalid(
            "This Oxplow session is closed.".into(),
        ));
    }
    write_binding_tx(conn, id, native_id, BindingOrigin::Chosen, true, now)
}

fn write_binding_tx(
    conn: &Connection,
    id: AgentSessionId,
    native_id: &str,
    origin: BindingOrigin,
    fork_next: bool,
    now: Timestamp,
) -> Result<(), DomainError> {
    let at = ts_to_string(now);
    conn.execute(
        "UPDATE agent_session_binding SET unbound_at = ?2
          WHERE agent_session_id = ?1 AND unbound_at IS NULL",
        params![id.value(), at],
    )
    .map_err(map_sql_err)?;
    conn.execute(
        "INSERT INTO agent_session_binding (agent_session_id, native_id, origin, bound_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id.value(), native_id, origin.as_str(), at],
    )
    .map_err(map_sql_err)?;
    conn.execute(
        "UPDATE agent_session SET resume_session_id = ?2, native_title = '', fork_next = ?4,
                updated_at = ?3
          WHERE id = ?1",
        params![id.value(), native_id, at, i64::from(fork_next)],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

pub fn check_binding_tx(
    conn: &Connection,
    session: &AgentSession,
    native_id: &str,
) -> Result<(), DomainError> {
    if !session.is_open() {
        return Err(DomainError::Invalid(
            "This Oxplow session is closed.".into(),
        ));
    }
    if bound_elsewhere_tx(conn, native_id, session.host.as_deref(), session.id)?.is_some() {
        return Err(DomainError::Invalid(
            "This conversation is already bound to another open Oxplow session.".into(),
        ));
    }
    Ok(())
}

/// Leave the slot bound to no conversation (a fresh start, a `/clear`),
/// when it is still bound to `expected` (any, with `None`): a newer one
/// that replaced it stays. Whether it was unbound.
pub fn unbind_tx(
    conn: &Connection,
    id: AgentSessionId,
    expected: Option<&str>,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let at = ts_to_string(now);
    let n = conn
        .execute(
            "UPDATE agent_session SET resume_session_id = '', native_title = '', fork_next = 0,
                    updated_at = ?3
              WHERE id = ?1 AND resume_session_id <> '' AND (?2 IS NULL OR resume_session_id = ?2)",
            params![id.value(), expected, at],
        )
        .map_err(map_sql_err)?;
    if n == 1 {
        conn.execute(
            "UPDATE agent_session_binding SET unbound_at = ?2
              WHERE agent_session_id = ?1 AND unbound_at IS NULL",
            params![id.value(), at],
        )
        .map_err(map_sql_err)?;
    }
    Ok(n == 1)
}

/// The harness's name for the slot's conversation, when `native_id` is
/// still the one it is bound to (a late hook from a previous one changes
/// nothing). Whether it changed.
pub fn set_native_title_tx(
    conn: &Connection,
    id: AgentSessionId,
    native_id: &str,
    title: &str,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let n = conn
        .execute(
            "UPDATE agent_session SET native_title = ?3, updated_at = ?4
              WHERE id = ?1 AND resume_session_id = ?2 AND native_title <> ?3",
            params![id.value(), native_id, title, ts_to_string(now)],
        )
        .map_err(map_sql_err)?;
    Ok(n == 1)
}

/// Whether the next launch forks the bound conversation.
pub fn set_fork_next_tx(
    conn: &Connection,
    id: AgentSessionId,
    fork: bool,
    now: Timestamp,
) -> Result<(), DomainError> {
    conn.execute(
        "UPDATE agent_session SET fork_next = ?2, updated_at = ?3 WHERE id = ?1",
        params![id.value(), i64::from(fork), ts_to_string(now)],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

/// The newest conversation binding's id (0 with none): it moves whenever a
/// slot is bound to a conversation (started, resumed, forked or chosen),
/// so a kept list of the harnesses' conversations knows to read again.
pub fn newest_binding_tx(conn: &Connection) -> Result<i64, DomainError> {
    conn.query_row(
        "SELECT coalesce(max(id), 0) FROM agent_session_binding",
        [],
        |r| r.get(0),
    )
    .map_err(map_sql_err)
}

/// The open slot, other than `except`, bound to `native_id` on `host`
/// (`None` = local): one conversation can't run in two slots.
pub fn bound_elsewhere_tx(
    conn: &Connection,
    native_id: &str,
    host: Option<&str>,
    except: AgentSessionId,
) -> Result<Option<AgentSession>, DomainError> {
    Ok(query(
        conn,
        "WHERE resume_session_id = ?1 AND closed_at IS NULL AND id <> ?2
           AND coalesce(host, '') = coalesce(?3, '')
         ORDER BY id LIMIT 1",
        params![native_id, except.value(), host],
    )?
    .into_iter()
    .next())
}

/// Record the OS pid of the process running the session; every spawn
/// rewrites it.
pub fn set_pid_tx(
    conn: &Connection,
    id: AgentSessionId,
    pid: u32,
    now: Timestamp,
) -> Result<(), DomainError> {
    conn.execute(
        "UPDATE agent_session SET pid = ?2, last_seen_at = ?3, updated_at = ?3 WHERE id = ?1",
        params![id.value(), pid, ts_to_string(now)],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

/// How stale `last_seen_at` may get before a hook rewrites it: a hook per
/// tool call must not become a write per tool call.
const SEEN_GRANULARITY_MS: i64 = 30_000;

/// Note a hook from the session at `now`, at most once per
/// [`SEEN_GRANULARITY_MS`]. Whether it wrote.
pub fn touch_seen_tx(
    conn: &Connection,
    id: AgentSessionId,
    now: Timestamp,
) -> Result<bool, DomainError> {
    let n = conn
        .execute(
            "UPDATE agent_session SET last_seen_at = ?2
              WHERE id = ?1
                AND (last_seen_at IS NULL OR last_seen_at < ?3)",
            params![
                id.value(),
                ts_to_string(now),
                ts_to_string(Timestamp::from_unix_ms(now.unix_ms() - SEEN_GRANULARITY_MS))
            ],
        )
        .map_err(map_sql_err)?;
    Ok(n == 1)
}

/// Rename a session; returns the title it had, `None` when it's gone.
pub fn set_title_tx(
    conn: &Connection,
    id: AgentSessionId,
    title: &str,
    now: Timestamp,
) -> Result<Option<String>, DomainError> {
    let before: Option<String> = conn
        .query_row(
            "SELECT title FROM agent_session WHERE id = ?1",
            [id.value()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    if before.is_some() {
        conn.execute(
            "UPDATE agent_session SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.value(), title, ts_to_string(now)],
        )
        .map_err(map_sql_err)?;
    }
    Ok(before)
}

#[derive(Clone)]
pub struct SqliteAgentSessionStore {
    db: Database,
    vocabulary: VocabularyHandle,
}

impl SqliteAgentSessionStore {
    /// A store with its own core schema registry; `Services` shares one
    /// via [`Self::with_vocabulary`].
    pub fn new(db: Database) -> Self {
        Self::with_vocabulary(db, VocabularyHandle::core())
    }

    pub fn with_vocabulary(db: Database, vocabulary: VocabularyHandle) -> Self {
        Self { db, vocabulary }
    }

    /// When `session`'s first oxplow turn began: what its transcript is
    /// counted from.
    pub async fn first_turn_started_at(
        &self,
        session: AgentSessionId,
    ) -> Result<Option<Timestamp>, DomainError> {
        let at: Option<String> = self
            .db
            .read(move |tx| {
                tx.query_row(
                    "SELECT min(started_at) FROM agent_turn WHERE agent_session_id = ?1",
                    [session.value()],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)
            })
            .await?;
        at.map(|at| string_to_ts(&at)).transpose()
    }

    /// Close every open session of `thread` (`reason`) in one transaction —
    /// their open turns end and each logs `stopped` — and return them: their
    /// processes are the caller's to stop.
    pub async fn close_for_thread(
        &self,
        thread: ThreadId,
        reason: SessionCloseReason,
    ) -> Result<Vec<AgentSessionId>, DomainError> {
        let vocabulary = self.vocabulary.clone();
        self.db
            .transaction(move |tx| {
                let vocabulary = vocabulary.current();
                let ev = crate::event_log_store::EventCtx::system(&vocabulary, "agent_sessions");
                let now = Timestamp::now();
                let mut closed = Vec::new();
                for s in list_open_for_thread_tx(tx, thread)? {
                    if crate::agent_stores::close_session_tx(tx, &ev, s.id, reason, now)? {
                        closed.push(s.id);
                    }
                }
                Ok(closed)
            })
            .await
    }

    /// The thread's most recently opened session, open or not.
    pub async fn newest_for_thread(
        &self,
        thread: ThreadId,
    ) -> Result<Option<AgentSession>, DomainError> {
        self.db
            .read(move |conn| newest_for_thread_tx(conn, thread))
            .await
    }
}

#[async_trait]
impl AgentSessionStore for SqliteAgentSessionStore {
    async fn get(&self, id: &AgentSessionId) -> Result<Option<AgentSession>, DomainError> {
        let id = *id;
        self.db.read(move |conn| get_tx(conn, id)).await
    }

    async fn list_open_for_thread(
        &self,
        thread: &ThreadId,
    ) -> Result<Vec<AgentSession>, DomainError> {
        let thread = *thread;
        self.db
            .read(move |conn| list_open_for_thread_tx(conn, thread))
            .await
    }

    async fn open(&self, new: &NewAgentSession) -> Result<AgentSession, DomainError> {
        let new = new.clone();
        self.db
            .transaction(move |tx| insert_tx(tx, &new, Timestamp::now()))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_unix_ms(1_700_000_000_000 + ms)
    }

    fn fixture() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::database::migrate_and_compile(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO streams (id, kind, title, branch, branch_ref, branch_source, worktree_path, created_at, updated_at)
               VALUES (1, 'primary', 'a', 'main', 'refs/heads/main', 'main', '/r', 't', 't');
             INSERT INTO threads (id, stream_id, title, created_at, updated_at)
               VALUES (1, 1, 'a', 't', 't'), (2, 1, 'b', 't', 't');",
        )
        .unwrap();
        conn
    }

    /// One read gives every session's turn count and last non-empty prompt;
    /// a session with no turn has no entry, a hand-back's empty prompt is
    /// never "the last thing said".
    #[test]
    fn turn_summaries_come_from_one_grouped_read() {
        let conn = fixture();
        let a = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(1),
        )
        .unwrap();
        let b = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(2),
        )
        .unwrap();
        let none = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(2), "claude"),
            at(3),
        )
        .unwrap();
        // A hand-back's text is no person's prompt: the last one is a's
        // second.
        for (session, prompt, source) in [
            (a.id, "first", "person"),
            (a.id, "second", "person"),
            (
                a.id,
                "<agent-message from=\"x\">done</agent-message>",
                "subagent",
            ),
            (b.id, "only", "person"),
        ] {
            conn.execute(
                "INSERT INTO agent_turn (thread_id, agent_session_id, prompt, started_at, source)
                 VALUES (1, ?1, ?2, '2026-10-10T10:00:00Z', ?3)",
                params![session.value(), prompt, source],
            )
            .unwrap();
        }
        let summaries = turn_summaries_tx(&conn, &[a.id, b.id, none.id]).unwrap();
        assert_eq!(summaries.get(&a.id), Some(&(3, Some("second".to_string()))));
        assert_eq!(summaries.get(&b.id), Some(&(1, Some("only".to_string()))));
        assert_eq!(summaries.get(&none.id), None);
        assert_eq!(turn_summaries_tx(&conn, &[]).unwrap().len(), 0);
    }

    #[test]
    fn a_session_round_trips_and_closes_once() {
        let conn = fixture();
        let opened = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(1),
        )
        .unwrap();
        assert_eq!((opened.opened_at, opened.updated_at), (at(1), at(1)));
        assert!(opened.is_open());
        assert_eq!(get_tx(&conn, opened.id).unwrap(), Some(opened.clone()));

        bind_tx(&conn, opened.id, "r9", BindingOrigin::Started, at(2)).unwrap();
        // Unbinding a conversation that was replaced leaves the newer one.
        assert!(!unbind_tx(&conn, opened.id, Some("r8"), at(2)).unwrap());
        assert_eq!(
            set_title_tx(&conn, opened.id, "review", at(3)).unwrap(),
            Some(String::new())
        );
        assert!(close_tx(&conn, opened.id, SessionCloseReason::Closed, at(4)).unwrap());
        assert!(!close_tx(&conn, opened.id, SessionCloseReason::ThreadClosed, at(5)).unwrap());

        let back = get_tx(&conn, opened.id).unwrap().unwrap();
        assert_eq!(back.resume_session_id, "r9");
        assert_eq!(back.title, "review");
        assert_eq!(back.closed_at, Some(at(4)));
        assert_eq!(back.closed_reason, Some(SessionCloseReason::Closed));
        assert_eq!(back.updated_at, at(4));
    }

    /// Each conversation a slot is bound to is a binding, ended when the
    /// next opens or the slot is unbound; the native title belongs to one
    /// conversation and isn't carried to the next; a late title from a
    /// replaced conversation changes nothing; a bind clears a pending fork.
    #[test]
    fn a_slots_bindings_are_its_conversations_in_order() {
        let conn = fixture();
        let s = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(0),
        )
        .unwrap();
        bind_tx(&conn, s.id, "c1", BindingOrigin::Started, at(1)).unwrap();
        bind_tx(&conn, s.id, "c1", BindingOrigin::Switched, at(2)).unwrap();
        assert!(set_native_title_tx(&conn, s.id, "c1", "Login fix", at(3)).unwrap());
        set_fork_next_tx(&conn, s.id, true, at(4)).unwrap();
        assert!(get_tx(&conn, s.id).unwrap().unwrap().fork_next);
        bind_tx(&conn, s.id, "c2", BindingOrigin::Forked, at(5)).unwrap();
        let back = get_tx(&conn, s.id).unwrap().unwrap();
        assert_eq!(
            (
                back.resume_session_id.as_str(),
                back.native_title.as_str(),
                back.fork_next
            ),
            ("c2", "", false)
        );
        assert!(!set_native_title_tx(&conn, s.id, "c1", "Late", at(6)).unwrap());
        assert!(unbind_tx(&conn, s.id, None, at(7)).unwrap());
        assert!(
            !unbind_tx(&conn, s.id, None, at(8)).unwrap(),
            "nothing left to unbind"
        );
        let rows: Vec<(String, String, Option<String>)> = conn
            .prepare("SELECT native_id, origin, unbound_at FROM agent_session_binding WHERE agent_session_id = ?1 ORDER BY id")
            .unwrap()
            .query_map([s.id.value()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    "c1".to_string(),
                    "started".to_string(),
                    Some(ts_to_string(at(5)))
                ),
                (
                    "c2".to_string(),
                    "forked".to_string(),
                    Some(ts_to_string(at(7)))
                ),
            ]
        );
    }

    /// One conversation runs in one open slot per host.
    #[test]
    fn a_conversation_bound_in_another_open_slot_is_found() {
        let conn = fixture();
        let a = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(0),
        )
        .unwrap();
        let b = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(2), "claude"),
            at(0),
        )
        .unwrap();
        bind_tx(&conn, a.id, "c1", BindingOrigin::Started, at(1)).unwrap();
        assert_eq!(
            bound_elsewhere_tx(&conn, "c1", None, b.id)
                .unwrap()
                .map(|s| s.id),
            Some(a.id)
        );
        assert_eq!(bound_elsewhere_tx(&conn, "c1", None, a.id).unwrap(), None);
        assert!(bind_tx(&conn, b.id, "c1", BindingOrigin::Switched, at(2)).is_err());
        assert!(get_tx(&conn, b.id)
            .unwrap()
            .unwrap()
            .resume_session_id
            .is_empty());
        assert_eq!(
            bound_elsewhere_tx(&conn, "c1", Some("box"), b.id).unwrap(),
            None
        );
        close_tx(&conn, a.id, SessionCloseReason::Closed, at(2)).unwrap();
        assert_eq!(bound_elsewhere_tx(&conn, "c1", None, b.id).unwrap(), None);
        bind_tx(&conn, b.id, "c1", BindingOrigin::Switched, at(3)).unwrap();
    }

    /// A pending fork shares the conversation it forks with the open slot
    /// on it (the fork doesn't take it), `chosen` with `fork_next` set; a
    /// closed slot can't take one.
    #[test]
    fn a_pending_fork_binds_beside_the_open_slot_on_its_conversation() {
        let conn = fixture();
        let new = |t| {
            insert_tx(
                &conn,
                &NewAgentSession::terminal(ThreadId::new(t), "claude"),
                at(0),
            )
            .unwrap()
        };
        let (source, fork, closed) = (new(1), new(1), new(1));
        bind_tx(&conn, source.id, "c1", BindingOrigin::Started, at(1)).unwrap();
        bind_fork_tx(&conn, fork.id, "c1", at(2)).unwrap();
        let (s, f) = (
            get_tx(&conn, source.id).unwrap().unwrap(),
            get_tx(&conn, fork.id).unwrap().unwrap(),
        );
        assert_eq!((s.resume_session_id.as_str(), s.fork_next), ("c1", false));
        assert_eq!((f.resume_session_id.as_str(), f.fork_next), ("c1", true));
        let origin: String = conn
            .query_row(
                "SELECT origin FROM agent_session_binding
                  WHERE agent_session_id = ?1 AND unbound_at IS NULL",
                [fork.id.value()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin, "chosen");
        close_tx(&conn, closed.id, SessionCloseReason::Closed, at(3)).unwrap();
        assert!(bind_fork_tx(&conn, closed.id, "c1", at(4)).is_err());
    }

    #[test]
    fn a_session_records_its_pid_and_when_it_was_last_seen() {
        let conn = fixture();
        let s = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(1), "claude"),
            at(0),
        )
        .unwrap();
        assert_eq!((s.pid, s.last_seen_at), (None, None));

        set_pid_tx(&conn, s.id, 4242, at(1_000)).unwrap();
        let back = get_tx(&conn, s.id).unwrap().unwrap();
        assert_eq!((back.pid, back.last_seen_at), (Some(4242), Some(at(1_000))));

        // Within the granularity a hook writes nothing; past it, it does.
        assert!(!touch_seen_tx(&conn, s.id, at(20_000)).unwrap());
        assert_eq!(
            get_tx(&conn, s.id).unwrap().unwrap().last_seen_at,
            Some(at(1_000))
        );
        assert!(touch_seen_tx(&conn, s.id, at(40_000)).unwrap());
        assert_eq!(
            get_tx(&conn, s.id).unwrap().unwrap().last_seen_at,
            Some(at(40_000))
        );

        // A respawn rewrites the pid.
        set_pid_tx(&conn, s.id, 7, at(50_000)).unwrap();
        assert_eq!(get_tx(&conn, s.id).unwrap().unwrap().pid, Some(7));
    }

    #[test]
    fn a_thread_lists_its_open_sessions_oldest_first() {
        let conn = fixture();
        let thread = ThreadId::new(1);
        let open = |ms, harness: &str| {
            insert_tx(&conn, &NewAgentSession::terminal(thread, harness), at(ms))
                .unwrap()
                .id
        };
        let a = open(1, "claude");
        let b = open(2, "codex");
        let c = open(3, "claude");
        insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(2), "claude"),
            at(4),
        )
        .unwrap();
        close_tx(&conn, c, SessionCloseReason::Closed, at(5)).unwrap();

        let ids = |v: Vec<AgentSession>| v.into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(
            ids(list_open_for_thread_tx(&conn, thread).unwrap()),
            vec![a, b]
        );
        assert_eq!(
            newest_open_for_thread_tx(&conn, thread)
                .unwrap()
                .map(|s| s.id),
            Some(b)
        );
        assert_eq!(
            newest_for_thread_tx(&conn, thread).unwrap().map(|s| s.id),
            Some(c)
        );
    }

    /// A harness is a key, stored as given: any one an extension declares.
    #[test]
    fn any_harness_key_round_trips() {
        let conn = fixture();
        for new in [
            NewAgentSession::terminal(ThreadId::new(1), "codex"),
            NewAgentSession::terminal(ThreadId::new(1), "someones-harness"),
            NewAgentSession::terminal(ThreadId::new(1), "claude"),
        ] {
            let s = insert_tx(&conn, &new, at(1)).unwrap();
            let back = get_tx(&conn, s.id).unwrap().unwrap();
            assert_eq!(back.harness, new.harness);
        }
    }

    #[test]
    fn closing_the_thread_row_removes_its_sessions() {
        let conn = fixture();
        let s = insert_tx(
            &conn,
            &NewAgentSession::terminal(ThreadId::new(2), "claude"),
            at(1),
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = 2", [])
            .unwrap();
        assert_eq!(get_tx(&conn, s.id).unwrap(), None);
    }
}
