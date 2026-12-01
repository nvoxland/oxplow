-- One row per function in the current tree (per stream): its latest
-- complexity, length and parameter count from the code gauges (facts whose
-- subject is the function's symbol URI), named by the symbol
-- index (`v_symbol`) those refs come from.
SELECT t.stream_id,
       t.subject AS symbol,
       t.path,
       s.name,
       s.container,
       s.kind,
       min(t.line) AS line,
       max(json_extract(t.dims_json, '$."oxplow.language"')) AS language,
       max(CASE WHEN t.measure_key = 'oxplow.complexity' THEN t.value END) AS complexity,
       max(CASE WHEN t.measure_key = 'oxplow.fn_length' THEN t.value END) AS length,
       max(CASE WHEN t.measure_key = 'oxplow.parameter_count' THEN t.value END) AS parameters,
       max(t.captured_at) AS captured_at
  -- From each fact to its symbol by uri, in this order: the definitions of
  -- that uri, their version, and the stream's tree row naming the version
  -- (what `v_symbol` joins, for live streams). Left to itself SQLite (no
  -- statistics) reads the stream's whole tree per fact.
  FROM ref('tree_fact') t
  CROSS JOIN source('code_def') s ON s.uri = t.subject
  CROSS JOIN source('code_file') c ON c.id = s.file
  CROSS JOIN source('file_snapshot_latest') l
    ON l.stream_id = t.stream_id AND l.path = c.path AND l.content_hash = c.content_hash
  CROSS JOIN source('streams') st ON st.id = l.stream_id AND st.archived_at IS NULL
 WHERE t.subject_kind = 'oxplow/symbol'
   AND t.measure_key IN ('oxplow.complexity', 'oxplow.fn_length', 'oxplow.parameter_count')
 GROUP BY t.stream_id, t.subject
