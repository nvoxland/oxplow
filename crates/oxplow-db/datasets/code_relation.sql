-- Each live stream's relations: the versions its recorded tree names
-- (`recorded_file`), each target resolved against that stream's own tree
-- when read. An import is the first of its candidate files the stream has,
-- else the file its suffix names (another crate's root), `exact`; with a
-- suffix and neither, a dependency outside (`external`); with nothing to
-- look for, what collection said. Relations are imports alone: what a
-- language server knows (calls, implementations, references) it answers on
-- request.
-- Each live stream's crate root per path ending an import names
-- (`candidate_suffix`): the first file by path whose path ends so. Found once
-- per stream and suffix (a few dozen), not once per import: every import of
-- a crate (`/oxplow-db/src/lib.rs`) otherwise compared every `lib.rs` of the
-- tree (by name: without statistics SQLite would walk the key).
WITH suffix AS (
  SELECT DISTINCT candidate_suffix AS suffix FROM source('code_ref')
   WHERE candidate_suffix IS NOT NULL),
root AS (
  SELECT st.id AS stream_id, s.suffix, min(o.path) AS path
    FROM suffix s
   CROSS JOIN source('streams') st
    JOIN source('recorded_file') o INDEXED BY recorded_file_by_name
      ON o.stream_id = st.id
     AND o.name = substr(s.suffix, length(rtrim(s.suffix, replace(s.suffix, '/', ''))) + 1)
     AND o.present
     AND substr('/' || o.path, -length(s.suffix)) = s.suffix
   WHERE st.archived_at IS NULL
   GROUP BY st.id, s.suffix)
SELECT t.stream_id, t.snapshot_id, t.path, c.language, f.kind, f.from_symbol, f.target_name,
       CAST(ip.value AS TEXT) AS target_path, f.line, f.end_line,
       CAST(CASE WHEN ip.value IS NOT NULL THEN 'exact'
                 WHEN f.candidate_suffix IS NOT NULL THEN 'external'
                 WHEN f.candidates <> '[]' THEN 'unresolved'
                 ELSE f.collected_certainty END AS TEXT) AS certainty,
       f.raw
FROM source('recorded_file') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.current_hash
JOIN source('code_ref') f ON f.file = c.id
-- An import's target, once per row: its first candidate the stream has,
-- else the crate root its suffix names (`root`).
LEFT JOIN json_each(json_array(coalesce(
  (SELECT j.value FROM json_each(f.candidates) j
    WHERE EXISTS (SELECT 1 FROM source('recorded_file') o
                   WHERE o.stream_id = t.stream_id AND o.path = j.value AND o.present)
    ORDER BY j.key LIMIT 1),
  (SELECT rt.path FROM root rt WHERE rt.stream_id = t.stream_id AND rt.suffix = f.candidate_suffix)))) ip
