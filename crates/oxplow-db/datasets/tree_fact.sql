-- The current facts of every `per-path` measure, per stream: the same
-- incremental-tree fold the metric engine reads (`latest_tree_facts`; an
-- equivalence test holds them together). A code gauge's capture restates
-- only the paths in its snapshot, so the tree is, per (stream, producer,
-- path), the facts from the latest capture that restated that path — a
-- delta capture its snapshot's rows, a full one the tree reconstructed as
-- of its snapshot, an asserted one the paths it emitted. A deleted file's
-- tombstone drops it; a removed function goes with its file's rescan.
-- "The facts from" a capture are the ones it holds for the path: its own
-- rows, or through its hold (`fact_path_hold`, V43) at the lines it saw.
WITH rel AS (
  SELECT DISTINCT c2.producer AS producer
    FROM source('fact') f2
    JOIN source('metric_capture') c2 ON c2.id = f2.capture_id
    JOIN source('measure') m2 ON m2.id = f2.measure_id
   WHERE m2.capture_scope = 'per-path'
),
-- Each (stream, producer)'s latest full capture, picked once: a full capture
-- restates the whole tree, so only the latest one counts. (A check per row
-- of the anchored tree walked every capture of the producer each time.)
latest_full AS (
  SELECT id, stream_id, producer, captured_at, snapshot_id FROM (
    SELECT c.id, c.stream_id, c.producer, c.captured_at, c.snapshot_id,
           ROW_NUMBER() OVER (
             PARTITION BY c.stream_id, c.producer
             ORDER BY c.captured_at DESC, c.id DESC
           ) AS rn
      FROM source('metric_capture') c
     WHERE c.scan_kind = 'full' AND c.status = 'done'
       AND c.producer IN (SELECT producer FROM rel)
  ) WHERE rn = 1
),
-- The tree each of those restates: per capture, each path's latest row as of
-- its snapshot that still counted (`yielded_after`), else, in a worktree,
-- HEAD's file then (`head_file_log`; HEAD having no file reads as deleted):
-- `tree_at`'s tree, which the engine's `anchored_tree_sql` spells too.
anchor_tree AS (
  SELECT capture_id, stream_id, producer, captured_at, path, storage FROM (
    SELECT t.*, ROW_NUMBER() OVER (
             PARTITION BY t.capture_id, t.path
             ORDER BY t.src DESC, t.ord DESC, t.seq DESC
           ) AS rn
      FROM (
        SELECT a.id AS capture_id, a.stream_id AS stream_id, a.producer AS producer,
               a.captured_at AS captured_at, fs.path AS path, fs.storage AS storage,
               1 AS src, fs.snapshot_id AS ord, fs.id AS seq
          FROM latest_full a
          JOIN source('file_snapshot') fs
            ON fs.stream_id = a.stream_id
           AND fs.snapshot_id IS NOT NULL
           AND fs.snapshot_id <= a.snapshot_id
         WHERE fs.yielded_after IS NULL OR fs.yielded_after >= a.snapshot_id
        UNION ALL
        SELECT a.id, a.stream_id, a.producer, a.captured_at, h.path,
               CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END,
               0, h.after_snapshot, h.id
          FROM latest_full a
          JOIN source('head_file_log') h
            ON h.stream_id = a.stream_id AND h.after_snapshot < a.snapshot_id
      ) t
  ) WHERE rn = 1
),
restated AS (
  SELECT c.id AS capture_id, c.stream_id AS stream_id,
         c.producer AS producer, c.captured_at AS captured_at,
         fs.path AS path, fs.storage AS storage
    FROM source('metric_capture') c
    JOIN source('file_snapshot') fs
      ON fs.snapshot_id = c.snapshot_id
     AND fs.stream_id = c.stream_id
   WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
     AND c.scan_kind = 'delta'
     AND c.producer IN (SELECT producer FROM rel)
     -- A path the scan was not given is not restated: its last good facts
     -- stay, rather than reading as scanned clean.
     AND NOT EXISTS (SELECT 1 FROM source('metric_capture_exclusion') x
                      WHERE x.capture_id = c.id AND x.path = fs.path)
  UNION
  -- ...and in a worktree what HEAD changed at that snapshot: entries since
  -- the stream's snapshot before it, each path at its latest, unless a row
  -- of the stream's own log still counts there (the engine's
  -- `HEAD_CHANGED_AT_CAPTURE`).
  SELECT c.id, c.stream_id, c.producer, c.captured_at, h.path,
         CASE WHEN h.oid IS NULL THEN 'deleted' ELSE 'git' END
    FROM source('metric_capture') c
    JOIN source('head_file_log') h
      ON h.stream_id = c.stream_id
     AND h.after_snapshot < c.snapshot_id
     AND h.after_snapshot >= coalesce(
           (SELECT s.id FROM source('snapshot') s
             WHERE s.id < c.snapshot_id AND s.stream_id = c.stream_id
             ORDER BY s.id DESC LIMIT 1), 0)
     AND h.id = (SELECT h2.id FROM source('head_file_log') h2
                  WHERE h2.stream_id = h.stream_id AND h2.path = h.path
                    AND h2.after_snapshot < c.snapshot_id
                  ORDER BY h2.after_snapshot DESC, h2.id DESC LIMIT 1)
     AND NOT EXISTS (SELECT 1 FROM source('file_snapshot') f
                      WHERE f.stream_id = h.stream_id AND f.path = h.path
                        AND f.snapshot_id IS NOT NULL AND f.snapshot_id <= c.snapshot_id
                        AND (f.yielded_after IS NULL OR f.yielded_after >= c.snapshot_id))
   WHERE c.snapshot_id IS NOT NULL AND c.status = 'done'
     AND c.scan_kind = 'delta'
     AND c.producer IN (SELECT producer FROM rel)
     AND NOT EXISTS (SELECT 1 FROM source('metric_capture_exclusion') x
                      WHERE x.capture_id = c.id AND x.path = h.path)
  UNION
  SELECT t.capture_id, t.stream_id, t.producer, t.captured_at, t.path, t.storage
    FROM anchor_tree t
   WHERE NOT EXISTS (SELECT 1 FROM source('metric_capture_exclusion') x
                      WHERE x.capture_id = t.capture_id AND x.path = t.path)
  UNION
  SELECT c.id, c.stream_id, c.producer, c.captured_at, fp.path, 'oxplow'
    FROM source('metric_capture') c
    JOIN source('fact') f ON f.capture_id = c.id
    JOIN source('fact_path') fp ON fp.id = f.path_id
   WHERE c.scan_kind = 'asserted'
     AND c.status = 'done'
     AND c.producer IN (SELECT producer FROM rel)
),
ranked AS (
  SELECT capture_id, path, storage,
         ROW_NUMBER() OVER (
           PARTITION BY stream_id, producer, path
           ORDER BY captured_at DESC, capture_id DESC
         ) AS rn
    FROM restated
),
winners AS (
  SELECT s.capture_id, fp.id AS path_id, fp.path AS path
    FROM ranked s JOIN source('fact_path') fp ON fp.path = s.path
   WHERE s.rn = 1 AND s.storage <> 'deleted'
)
SELECT f.id, c.id AS capture_id, m.key AS measure_key, f.value, f.numerator,
       f.denominator, subj.kind AS subject_kind, subj.uri AS subject, w.path, f.line,
       f.severity, f.rule, f.detail, d.json AS dims_json,
       c.stream_id, c.thread_id, c.turn_id, c.captured_at, c.branch
  FROM winners w
  -- By measure, path and capture (`idx_fact_measure_path`): the capture's
  -- facts of this one path. By capture alone, a full capture's every fact was
  -- read again for each path it won.
  CROSS JOIN source('measure') m
  CROSS JOIN source('fact') f INDEXED BY idx_fact_measure_path
                      ON f.measure_id = m.id AND f.path_id = w.path_id
                     AND f.capture_id = w.capture_id
  CROSS JOIN source('metric_capture') c ON c.id = f.capture_id
  LEFT JOIN source('fact_subject') subj ON subj.id = f.subject_id
  LEFT JOIN source('fact_dims') d ON d.id = f.dims_id
 WHERE m.capture_scope = 'per-path'
   AND NOT EXISTS (SELECT 1 FROM source('fact_path_hold') y
                    WHERE y.capture_id = c.id AND y.measure_id = f.measure_id
                      AND y.path_id = f.path_id)
UNION ALL
SELECT f.id, c.id AS capture_id, m.key AS measure_key, f.value, f.numerator,
       f.denominator, subj.kind AS subject_kind, subj.uri AS subject, w.path,
       -- CAST keeps the column INTEGER across the UNION.
       CAST(coalesce((SELECT fl.line FROM source('fact_line') fl
                       WHERE fl.fact_id = f.id AND fl.capture_id <= ph.capture_id
                       ORDER BY fl.capture_id DESC LIMIT 1), f.line) AS INTEGER) AS line,
       f.severity, f.rule, f.detail, d.json AS dims_json,
       c.stream_id, c.thread_id, c.turn_id, c.captured_at, c.branch
  FROM winners w
  CROSS JOIN source('fact_path_hold') ph ON ph.capture_id = w.capture_id AND ph.path_id = w.path_id
  CROSS JOIN source('metric_capture') c ON c.id = ph.capture_id
  CROSS JOIN source('fact') f INDEXED BY idx_fact_measure_path ON f.measure_id = ph.measure_id AND f.path_id = ph.path_id
                      AND f.capture_id >= ph.from_capture_id AND f.capture_id <= ph.capture_id
                      AND (f.last_capture_id IS NULL OR f.last_capture_id >= ph.capture_id)
  CROSS JOIN source('metric_capture') fc ON fc.id = f.capture_id
                                  AND fc.stream_id = c.stream_id AND fc.producer = c.producer
                                  AND fc.status = 'done'
  JOIN source('measure') m ON m.id = f.measure_id
  LEFT JOIN source('fact_subject') subj ON subj.id = f.subject_id
  LEFT JOIN source('fact_dims') d ON d.id = f.dims_id
 WHERE m.capture_scope = 'per-path'
