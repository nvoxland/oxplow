-- Each live stream's relations: the versions its tree names, each target
-- resolved against that stream's own tree when read. An import is the
-- first of its candidate files the stream has, else the file its suffix
-- names (another crate's root), `exact`; with a suffix and neither, a
-- dependency outside (`external`); with nothing to look for, what
-- collection said. An implements or extends target is the stream's trait
-- or interface (extends: also class) of its name in the same language:
-- `name` for one, `ambiguous` for several (the first by path), `external`
-- for none. Each lookup is a join condition, so it runs once per row.
SELECT t.stream_id, t.snapshot_id, t.path, c.language, f.kind, f.from_symbol, f.target_name,
       CAST(coalesce(ip.path, tc.path) AS TEXT) AS target_path,
       td.uri AS target_symbol, f.line, f.end_line,
       CAST(CASE
         WHEN f.kind = 'import' THEN
           CASE WHEN ip.path IS NOT NULL THEN 'exact'
                WHEN f.candidate_suffix IS NOT NULL THEN 'external'
                WHEN f.candidates <> '[]' THEN 'unresolved'
                ELSE f.collected_certainty END
         WHEN td.id IS NULL THEN 'external'
         WHEN (SELECT count(*) FROM (
                 SELECT 1 FROM source('code_def') d
                   JOIN source('code_file') dc ON dc.id = d.file
                   JOIN source('file_snapshot_latest') x
                     ON x.stream_id = t.stream_id AND x.path = dc.path
                    AND x.content_hash = dc.content_hash
                  WHERE d.name = f.candidate_name AND dc.language = c.language
                    AND (d.kind IN ('trait', 'interface') OR (f.kind = 'extends' AND d.kind = 'class'))
                  LIMIT 2)) = 2 THEN 'ambiguous'
         ELSE 'name'
       END AS TEXT) AS certainty,
       f.raw
FROM source('file_snapshot_latest') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.content_hash
JOIN source('code_ref') f ON f.file = c.id
LEFT JOIN source('file_snapshot_latest') ip
  ON f.kind = 'import' AND ip.stream_id = t.stream_id
 AND ip.path = coalesce(
       (SELECT j.value FROM json_each(f.candidates) j
         WHERE EXISTS (SELECT 1 FROM source('file_snapshot_latest') x
                        WHERE x.stream_id = t.stream_id AND x.path = j.value
                          AND x.storage <> 'deleted')
         ORDER BY j.key LIMIT 1),
       -- By name: without statistics SQLite would walk the stream's key.
       (SELECT min(x.path) FROM source('file_snapshot_latest') x
                INDEXED BY idx_file_snapshot_latest_name
         WHERE f.candidate_suffix IS NOT NULL AND x.stream_id = t.stream_id
           AND x.name = substr(f.candidate_suffix,
                               length(rtrim(f.candidate_suffix, replace(f.candidate_suffix, '/', ''))) + 1)
           AND x.storage <> 'deleted'
           AND substr('/' || x.path, -length(f.candidate_suffix)) = f.candidate_suffix))
LEFT JOIN source('code_def') td
  ON f.kind <> 'import'
 AND td.id = (SELECT d.id FROM source('code_def') d
                JOIN source('code_file') dc ON dc.id = d.file
                JOIN source('file_snapshot_latest') x
                  ON x.stream_id = t.stream_id AND x.path = dc.path
                 AND x.content_hash = dc.content_hash
               WHERE d.name = f.candidate_name AND dc.language = c.language
                 AND (d.kind IN ('trait', 'interface') OR (f.kind = 'extends' AND d.kind = 'class'))
               ORDER BY dc.path, d.id LIMIT 1)
LEFT JOIN source('code_file') tc ON tc.id = td.file
