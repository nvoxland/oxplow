-- Subagents of an agent session, from the events that bracket them and the
-- tool calls that name them. A subagent is not a session: it has no process
-- oxplow knows, only who made a call (`v_tool_call.subagent_id`). Claude
-- Code brackets one with `agent.subagent.started` / `.finished`; Codex and
-- opencode children appear only in their tool calls, so they are `unknown`.
-- One pass over the subagent events and one over the calls that name a
-- subagent, each grouped by (session, subagent); never a subquery per
-- subagent (its id is inside the event's payload, and no index has a call's
-- subagent): that took thousands of subagents past `query_sql`'s 5 s.
WITH merged AS (
  -- Each event row and each call row once, then one grouping merges them: a
  -- subagent named by events, by calls or by both is one row, and neither
  -- source is read twice.
  SELECT agent_session_id, id,
         min(started_at) AS started_at, min(start_seq) AS start_seq,
         min(finish_seq) AS finish_seq, min(kind_seq) AS kind_seq,
         coalesce(sum(calls), 0) AS calls, max(last_call_at) AS last_call_at,
         min(first_call) AS first_call, min(kind_call) AS kind_call
    FROM (
      SELECT agent_session_id, id,
             CASE WHEN id IS NOT NULL AND type = 'agent.subagent.started' THEN at END AS started_at,
             CASE WHEN id IS NOT NULL AND type = 'agent.subagent.started' THEN seq END AS start_seq,
             CASE WHEN id IS NOT NULL AND type = 'agent.subagent.finished' THEN seq END AS finish_seq,
             CASE WHEN id IS NOT NULL AND kind IS NOT NULL THEN seq END AS kind_seq,
             NULL AS calls, NULL AS last_call_at, NULL AS first_call, NULL AS kind_call
        FROM (SELECT agent_session_id, json_extract(payload, '$.subagent.id') AS id, type, at, seq,
                     json_extract(payload, '$.subagent.kind') AS kind
                FROM source('event_log')
               WHERE type IN ('agent.subagent.started', 'agent.subagent.finished')
                 AND agent_session_id IS NOT NULL)
      UNION ALL
      SELECT agent_session_id, subagent_id, NULL, NULL, NULL, NULL,
             1, at, id, CASE WHEN subagent_kind IS NOT NULL THEN id END
        FROM source('agent_tool_call')
       WHERE subagent_id IS NOT NULL AND agent_session_id IS NOT NULL
    )
   GROUP BY agent_session_id, id
), joined AS (
  SELECT f.agent_session_id, f.id, f.started_at,
         fin.at AS finished_at, fin.id AS finished_event_id,
         coalesce(json_extract(k.payload, '$.subagent.kind'), kc.subagent_kind) AS kind,
         f.calls, f.last_call_at,
         coalesce(st.turn_id, fc.turn_id) AS turn_id
    FROM merged f
    LEFT JOIN source('event_log') st ON st.seq = f.start_seq
    LEFT JOIN source('event_log') fin ON fin.seq = f.finish_seq
    LEFT JOIN source('event_log') k ON k.seq = f.kind_seq
    LEFT JOIN source('agent_tool_call') fc ON fc.id = f.first_call
    LEFT JOIN source('agent_tool_call') kc ON kc.id = f.kind_call
)
SELECT CAST(j.id AS TEXT) AS id, CAST(j.kind AS TEXT) AS kind, j.agent_session_id, s.thread_id,
       j.turn_id,
       CAST(j.started_at AS TEXT) AS started_at, j.finished_at,
       j.calls,
       -- The newest of its start, its calls and its finish.
       CAST(max(coalesce(j.started_at, ''), coalesce(j.last_call_at, ''), coalesce(j.finished_at, ''))
            AS TEXT) AS last_activity_at,
       CAST(CASE WHEN j.finished_at IS NOT NULL THEN 'finished'
                 WHEN j.started_at IS NOT NULL THEN 'running'
                 ELSE 'unknown' END AS TEXT) AS state,
       j.finished_event_id,
       CAST(uri('oxplow/agent_session', 'id', 'ses' || j.agent_session_id) AS TEXT) AS session_uri,
       CAST(uri('oxplow/subagent', 'session', 'ses' || j.agent_session_id, 'agent', j.id) AS TEXT) AS uri
FROM joined j
JOIN source('agent_session') s ON s.id = j.agent_session_id
