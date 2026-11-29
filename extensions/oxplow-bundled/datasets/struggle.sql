-- Where the agent had trouble in a request, by this review policy's
-- thresholds: a file edited `struggle.repeatedEdits` or more times, or
-- `struggle.failedCommands` or more failed shell commands, across the
-- request's turns.
-- Each arm spells its own join of a request's calls, so neither reads the other's.
SELECT t.request_id, c.thread_id, c.agent_session_id, 'repeated_edits' AS kind, c.path AS subject, count(*) AS count
FROM ref('tool_call') c JOIN ref('agent_turn') t ON t.id = c.turn_id
WHERE t.request_id IS NOT NULL AND c.kind = 'edit' AND c.path IS NOT NULL
GROUP BY t.request_id, c.thread_id, c.agent_session_id, c.path
HAVING count(*) >= config('/struggle/repeatedEdits')
UNION ALL
SELECT t.request_id, c.thread_id, c.agent_session_id, 'failed_commands' AS kind, 'shell' AS subject, count(*) AS count
FROM ref('tool_call') c JOIN ref('agent_turn') t ON t.id = c.turn_id
WHERE t.request_id IS NOT NULL AND c.kind = 'shell' AND c.ok = 0
GROUP BY t.request_id, c.thread_id, c.agent_session_id
HAVING count(*) >= config('/struggle/failedCommands')
