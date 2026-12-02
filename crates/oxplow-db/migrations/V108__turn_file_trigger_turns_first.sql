-- `snapshot_op_turn_file` reads the take's turns first, then the take's
-- files for each turn (`CROSS JOIN` keeps that order). It read the files
-- first and ran the turns query once per file: a take that no turn could
-- claim still cost files × the stream's turns, and a startup take of 45k
-- deletions on a worktree held the write lock for 150 s.
DROP TRIGGER snapshot_op_turn_file;
CREATE TRIGGER snapshot_op_turn_file AFTER INSERT ON snapshot_op
BEGIN
  INSERT INTO turn_file (turn_id, path, stream_id, first_changed_at, last_changed_at, timed, shared)
  SELECT t.id, f.path, f.stream_id,
         min(coalesce(f.first_changed_at, f.captured_at)),
         max(coalesce(f.last_changed_at, f.captured_at)),
         min(f.first_changed_at IS NOT NULL),
         -- Two checks, each through an index: one running, or one that
         -- ended inside the window (it started at most a day before it).
         max(EXISTS (SELECT 1 FROM agent_turn o INDEXED BY idx_agent_turn_ended JOIN threads oth ON oth.id = o.thread_id
                      WHERE o.ended_at IS NULL AND oth.stream_id = f.stream_id AND o.id <> t.id
                        AND o.started_at <= coalesce(f.last_changed_at, f.captured_at))
             OR EXISTS (SELECT 1 FROM agent_turn o JOIN threads oth ON oth.id = o.thread_id
                         WHERE oth.stream_id = f.stream_id AND o.id <> t.id
                           AND o.started_at <= coalesce(f.last_changed_at, f.captured_at)
                           AND o.started_at >= strftime('%Y-%m-%dT%H:%M:%fZ',
                                 julianday(coalesce(f.first_changed_at, f.captured_at)) - 1.0)
                           AND o.ended_at >= coalesce(f.first_changed_at,
                                 strftime('%Y-%m-%dT%H:%M:%fZ', julianday(f.captured_at) - 60.0 / 86400))))
    FROM (SELECT t.id, t.started_at, t.ended_at FROM agent_turn t
            JOIN threads th ON th.id = t.thread_id
           WHERE th.stream_id = NEW.stream_id AND t.ended_at IS NULL
          UNION ALL
          SELECT t.id, t.started_at, t.ended_at FROM agent_turn t
            JOIN threads th ON th.id = t.thread_id
           WHERE th.stream_id = NEW.stream_id
             AND t.ended_at >= strftime('%Y-%m-%dT%H:%M:%fZ',
                   julianday(NEW.at) - 120.0 / 86400 - NEW.elapsed_ms / 86400000.0)) t
    CROSS JOIN file_snapshot f
   WHERE f.snapshot_id = NEW.snapshot_id
     AND t.started_at < f.captured_at
     AND (t.ended_at IS NULL
          OR t.ended_at >= strftime('%Y-%m-%dT%H:%M:%fZ', julianday(f.captured_at) - 60.0 / 86400))
     AND CASE WHEN f.first_changed_at IS NULL
              -- No change time: a capture while it ran, or its own end take.
              THEN t.ended_at IS NULL OR f.captured_at <= t.ended_at
                   OR (NEW.trigger = 'turn_end' AND NEW.turn_id = t.id)
              ELSE f.first_changed_at <= coalesce(t.ended_at, '9999')
                   AND f.last_changed_at >= t.started_at END
   GROUP BY t.id, f.path
  ON CONFLICT (turn_id, path) DO UPDATE SET
    first_changed_at = min(first_changed_at, excluded.first_changed_at),
    last_changed_at = max(last_changed_at, excluded.last_changed_at),
    timed = min(timed, excluded.timed),
    shared = max(shared, excluded.shared);
END;
