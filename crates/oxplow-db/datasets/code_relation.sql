-- Each live stream's relations: the versions its recorded tree names
-- (`recorded_file`), each target resolved against that stream's own tree
-- when read. An import is the first of its candidate files the stream has,
-- else the file its suffix names (another crate's root), `exact`; with a
-- suffix and neither, a dependency outside (`external`); with nothing to
-- look for, what collection said. An implements or extends target is the
-- stream's trait or interface (extends: also class) of its name in the
-- same language: `name` for one, `ambiguous` for several (the first by
-- path), `external` for none.
SELECT t.stream_id, t.snapshot_id, t.path, c.language, f.kind, f.from_symbol, f.target_name,
       CAST(coalesce(ip.value, tc.path) AS TEXT) AS target_path,
       td.uri AS target_symbol, f.line, f.end_line,
       CAST(CASE
         WHEN f.kind = 'import' THEN
           CASE WHEN ip.value IS NOT NULL THEN 'exact'
                WHEN f.candidate_suffix IS NOT NULL THEN 'external'
                WHEN f.candidates <> '[]' THEN 'unresolved'
                ELSE f.collected_certainty END
         WHEN td.id IS NULL THEN 'external'
         WHEN (SELECT count(*) FROM (
                 SELECT 1 FROM source('code_def') d
                   JOIN source('code_file') dc ON dc.id = d.file
                  WHERE d.name = f.candidate_name AND dc.language = c.language
                    AND (d.kind IN ('trait', 'interface') OR (f.kind = 'extends' AND d.kind = 'class'))
                    AND EXISTS (SELECT 1 FROM source('recorded_file') o
                                 WHERE o.stream_id = t.stream_id AND o.path = dc.path
                                   AND o.current_hash = dc.content_hash)
                  LIMIT 2)) = 2 THEN 'ambiguous'
         ELSE 'name'
       END AS TEXT) AS certainty,
       f.raw
FROM source('recorded_file') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.current_hash
JOIN source('code_ref') f ON f.file = c.id
-- An import's target, once per row: its first candidate the stream has,
-- else the crate root its suffix names (the first by path; by name:
-- without statistics SQLite would walk the key).
LEFT JOIN json_each(json_array(CASE WHEN f.kind = 'import' THEN coalesce(
  (SELECT j.value FROM json_each(f.candidates) j
    WHERE EXISTS (SELECT 1 FROM source('recorded_file') o
                   WHERE o.stream_id = t.stream_id AND o.path = j.value AND o.present)
    ORDER BY j.key LIMIT 1),
  (SELECT min(o.path) FROM source('recorded_file') o INDEXED BY recorded_file_by_name
    WHERE f.candidate_suffix IS NOT NULL AND o.stream_id = t.stream_id
      AND o.name = substr(f.candidate_suffix, length(rtrim(f.candidate_suffix, replace(f.candidate_suffix, '/', ''))) + 1)
      AND o.present
      AND substr('/' || o.path, -length(f.candidate_suffix)) = f.candidate_suffix)) END)) ip
-- An implements or extends target, once per row: the first by path.
LEFT JOIN source('code_def') td
  ON f.kind <> 'import'
 AND td.id = (SELECT d.id FROM source('code_def') d
                JOIN source('code_file') dc ON dc.id = d.file
               WHERE d.name = f.candidate_name AND dc.language = c.language
                 AND (d.kind IN ('trait', 'interface') OR (f.kind = 'extends' AND d.kind = 'class'))
                 AND EXISTS (SELECT 1 FROM source('recorded_file') o
                              WHERE o.stream_id = t.stream_id AND o.path = dc.path
                                AND o.current_hash = dc.content_hash)
               ORDER BY dc.path, d.id LIMIT 1)
LEFT JOIN source('code_file') tc ON tc.id = td.file
