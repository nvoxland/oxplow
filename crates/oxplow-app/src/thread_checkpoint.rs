//! The `thread.checkpoint` consumer (`.context/work-tracking.md`): once a
//! turn's end take lands (`snapshot.taken` with `trigger: turn_end`,
//! logged even when the take outruns the Stop hook's budget), log
//! `thread.checkpoint` with what a reactor needs and nothing it would
//! have to dig for: whether files changed during the turn, and how
//! many of the turn's tool calls could have changed them.
//!
//! "Changed" is whether any file changed during the turn: its files joined
//! by time with the stream's snapshot line (`v_turn_file`), so a file
//! changed before the prompt doesn't count. Which tools
//! can change the worktree is harness knowledge kept here, so a reactor
//! never reads tool names.

use async_trait::async_trait;
use oxplow_db::{SqlCell, SqliteEventLogStore};
use oxplow_domain::events::schema::{
    CheckpointReason, EventType as _, SnapshotTaken, SnapshotTakenV3, ThreadCheckpoint,
    ThreadCheckpointV2,
};
use oxplow_domain::snapshot::SnapshotTrigger;
use oxplow_domain::uri::build::{system_source, thread_uri, turn_uri};
use oxplow_domain::{AgentTurnId, DomainError, Envelope, StoredEvent, ThreadId};

use oxplow_domain::agent::tool::ToolKind;

use crate::event_pump::AsyncEventConsumer;
use crate::sql_gateway::SqlGateway;

/// The consumer's name (its checkpoint key; what callers settle on).
pub const NAME: &str = "thread.checkpoint";

/// Whether a call could have changed the worktree: an edit, a shell
/// command or a subagent (`ToolKind::changes_worktree`), whatever its
/// harness calls it, or oxplow's own `run_command` (a command may write).
pub fn can_write(kind: &str, tool: &str) -> bool {
    match serde_json::from_value::<ToolKind>(serde_json::Value::String(kind.to_string())) {
        Ok(ToolKind::Mcp) => tool.ends_with("run_command"),
        Ok(k) => k.changes_worktree(),
        Err(_) => false,
    }
}

pub struct ThreadCheckpointConsumer {
    pub log: SqliteEventLogStore,
    pub sql: SqlGateway,
}

impl ThreadCheckpointConsumer {
    /// The turn's thread and whether files changed during it (the turn's
    /// files joined by time, `v_turn_file`), if the turn exists.
    async fn turn(&self, turn: AgentTurnId) -> Result<Option<(ThreadId, bool)>, DomainError> {
        let rows = self
            .sql
            .query_sql(
                "SELECT t.thread_id,
                        EXISTS (SELECT 1 FROM v_turn_file f WHERE f.turn_id = t.id)
                   FROM v_agent_turn t WHERE t.id = ?1",
                vec![SqlCell::Int(turn.value())],
                None,
            )
            .await?
            .rows;
        Ok(rows.into_iter().next().and_then(|row| match &row[..] {
            [SqlCell::Int(thread), SqlCell::Int(changed)] => {
                Some((ThreadId::new(*thread), *changed != 0))
            }
            _ => None,
        }))
    }

    async fn writing_tools(&self, turn: AgentTurnId) -> Result<u32, DomainError> {
        let rows = self
            .sql
            .query_sql(
                // A row a kind of call, however many the turn made. A denied
                // call never ran.
                "SELECT kind, tool, count(*) FROM v_tool_call
                  WHERE turn_id = ?1 AND state <> 'denied' GROUP BY kind, tool",
                vec![SqlCell::Int(turn.value())],
                Some(oxplow_db::semantic_layer::MAX_ROW_LIMIT),
            )
            .await?
            .rows;
        let n: i64 = rows
            .iter()
            .filter_map(|row| match &row[..] {
                [SqlCell::Text(kind), SqlCell::Text(tool), SqlCell::Int(n)]
                    if can_write(kind, tool) =>
                {
                    Some(n)
                }
                _ => None,
            })
            .sum();
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

#[async_trait]
impl AsyncEventConsumer for ThreadCheckpointConsumer {
    fn name(&self) -> &'static str {
        NAME
    }

    fn handles(&self, event_type: &str) -> bool {
        event_type == SnapshotTaken::TYPE
    }

    async fn handle(&self, event: &StoredEvent) -> Result<(), DomainError> {
        let anchors = &event.envelope.anchors;
        let (Some(turn), Some(snapshot)) = (anchors.turn_id, anchors.snapshot_id) else {
            return Ok(());
        };
        let take: SnapshotTakenV3 = serde_json::from_value(event.envelope.payload.clone())
            .map_err(|e| DomainError::Invalid(format!("snapshot.taken seq {}: {e}", event.seq)))?;
        if take.trigger != SnapshotTrigger::TurnEnd {
            return Ok(());
        }
        let turn = AgentTurnId::new(turn);
        let Some((thread, changed)) = self.turn(turn).await? else {
            return Ok(());
        };
        let env = Envelope::typed::<ThreadCheckpoint>(
            system_source(NAME),
            &ThreadCheckpointV2 {
                thread: thread.to_string(),
                turn: turn.to_string(),
                reason: CheckpointReason::TurnEnd,
                snapshot,
                changed,
                writing_tools: self.writing_tools(turn).await?,
            },
        )
        .with_anchors(oxplow_domain::Anchors {
            thread_id: Some(thread),
            turn_id: Some(turn.value()),
            ..anchors.clone()
        })
        .with_subject([thread_uri(thread), turn_uri(turn)])
        .with_cause(event.envelope.id.clone())
        .with_dedupe_key(format!("thread.checkpoint:{turn}"));
        // A re-delivered take logs the same checkpoint: once.
        match self.log.append(env).await {
            Ok(_) | Err(DomainError::Constraint(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hook_ingest::HookEnvelope;
    use crate::test_fixtures::{services_with_thread, ThreadFixture};
    use oxplow_domain::hook::HookKind;
    use oxplow_domain::stores::AgentTurnStore as _;

    fn envelope(kind: HookKind, thread: ThreadId) -> HookEnvelope {
        HookEnvelope {
            session_title: None,
            turn_run: None,
            reading: Default::default(),
            kind,
            thread_id: Some(thread),
            stream_id: None,
            agent_session_id: None,
            session_id: Some("s".into()),
            payload_json: "{}".into(),
            prompt: Some("go".into()),
            decision: None,
            tool: None,
            subagent: None,
            harness_turn: None,
        }
    }

    /// Run one turn on the fixture's thread: `edit` writes a file before it
    /// ends, `tools` are the kinds of the calls it made (`edit`, `shell`,
    /// …). The checkpoint it logged.
    pub(crate) async fn turn(
        f: &ThreadFixture,
        edit: Option<(&str, &str)>,
        tools: &[&str],
    ) -> ThreadCheckpointV2 {
        let svc = &f.svc;
        svc.hook_ingest
            .ingest(envelope(HookKind::UserPromptSubmit, f.thread))
            .await
            .unwrap();
        let turn = svc.agent_turn_store.list_open(&f.thread).await.unwrap()[0].id;
        for tool in tools {
            svc.tool_call_store
                .record(oxplow_db::NewToolCall {
                    thread_id: f.thread.value(),
                    turn_id: Some(turn.value()),
                    tool: tool.to_string(),
                    kind: tool.to_string(),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        if let Some((path, body)) = edit {
            std::fs::write(svc.layout.project_dir.join(path), body).unwrap();
            let stream = svc.streams.list_streams().await.unwrap()[0].id;
            svc.snapshot_captures
                .get(&stream)
                .unwrap()
                .enqueue_startup_diff()
                .await
                .unwrap();
        }
        svc.hook_ingest
            .ingest(envelope(HookKind::Stop, f.thread))
            .await
            .unwrap();
        svc.event_pump
            .settle(&[NAME], std::time::Duration::from_secs(10))
            .await;
        let events = svc.event_log_store.read_after(0, 10_000).await.unwrap();
        let logged = events
            .iter()
            .rev()
            .find(|e| {
                e.envelope.event_type == ThreadCheckpoint::TYPE
                    && e.envelope.anchors.turn_id == Some(turn.value())
            })
            .expect("a checkpoint for the turn");
        serde_json::from_value(logged.envelope.payload.clone()).unwrap()
    }

    /// The fixture with a baseline snapshot of its worktree, as a running
    /// app has from its startup sweep.
    pub(crate) async fn with_baseline() -> ThreadFixture {
        let f = services_with_thread().await;
        let stream = f.svc.streams.list_streams().await.unwrap()[0].id;
        let capture = f.svc.snapshot_captures.get(&stream).unwrap();
        std::fs::write(f.svc.layout.project_dir.join("seed.txt"), "seed").unwrap();
        capture.enqueue_startup_diff().await.unwrap();
        capture
            .request_snapshot(oxplow_domain::snapshot::SnapshotTrigger::Startup)
            .await
            .unwrap();
        f
    }

    /// A turn that edited logs a changed checkpoint counting its writing
    /// calls; one that only read changes nothing and counts none.
    #[tokio::test]
    async fn a_turn_end_logs_what_changed_and_what_could_have() {
        let f = with_baseline().await;
        let edited = turn(
            &f,
            Some(("made.txt", "by the agent")),
            &["read", "edit", "shell"],
        )
        .await;
        assert!(edited.changed);
        assert_eq!(edited.writing_tools, 2);
        assert_eq!(edited.reason, CheckpointReason::TurnEnd);
        assert_eq!(edited.thread, f.thread.to_string());

        let asked = turn(&f, None, &["read", "fetch"]).await;
        assert!(!asked.changed);
        assert_eq!(asked.writing_tools, 0);
    }

    /// However many calls the turn made.
    #[tokio::test]
    async fn a_long_turns_writing_calls_all_count() {
        let f = with_baseline().await;
        let logged = turn(&f, None, &[["read"; 500], ["edit"; 500]].concat()).await;
        assert_eq!(logged.writing_tools, 500);
    }

    /// A call counts as writing by its kind, whatever its harness calls
    /// it; of the MCP calls, oxplow's own `run_command`.
    #[test]
    fn writing_calls_are_read_by_kind() {
        for (kind, tool) in [
            ("edit", "apply_patch"),
            ("shell", "Bash"),
            ("subagent", "Task"),
            ("mcp", "mcp__oxplow__run_command"),
        ] {
            assert!(can_write(kind, tool), "{kind} {tool}");
        }
        for (kind, tool) in [
            ("read", "Read"),
            ("search", "Grep"),
            ("fetch", "WebFetch"),
            ("mcp", "mcp__oxplow__oxplow_query_sql"),
            ("other", "TodoWrite"),
            ("nonsense", "Edit"),
        ] {
            assert!(!can_write(kind, tool), "{kind} {tool}");
        }
    }
}
