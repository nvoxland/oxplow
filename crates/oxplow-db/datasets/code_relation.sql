-- Each live stream's relations: the versions its current tree names, each
-- target resolved against that stream's own tree when read. An import is
-- the first of its candidate files the stream has, else the file its
-- suffix names (another crate's root), `exact`; with a suffix and neither,
-- a dependency outside (`external`); with nothing to look for, what
-- collection said. An implements or extends target is the stream's trait
-- or interface (extends: also class) of its name in the same language:
-- `name` for one, `ambiguous` for several (the first by path), `external`
-- for none.
--
-- A stream's tree is three layers (`tree_file.sql`): its snapshot rows,
-- then its HEAD's difference from its reference, then the reference. A
-- lookup that depends on the row reads them itself, the first layer that
-- has the path deciding (SQLite pushes no correlated value into a view's
-- arms):
--   present(S, P): coalesce(
--     (snapshot row: not a tombstone), (difference: has an object),
--     (reference: has the path), 0)
--   hash(S, P): the same layers' content hash ('' where the layer says
--     the file is gone), equal to a version's to name it.
SELECT t.stream_id, o.snapshot_id, t.path, c.language, f.kind, f.from_symbol, f.target_name,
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
                 AND dc.content_hash = coalesce(
            (SELECT CASE WHEN o.storage = 'deleted' THEN ''
                         ELSE coalesce(o.content_hash,
                                (SELECT g.content_hash FROM source('git_blob_hash') g
                                  WHERE g.oid = o.blob_hash), '') END
               FROM source('file_snapshot_latest') o
              WHERE o.stream_id = t.stream_id AND o.path = dc.path),
            (SELECT coalesce((SELECT g.content_hash FROM source('git_blob_hash') g
                               WHERE g.oid = bd.oid), '')
               FROM source('stream_base_file') bd
              WHERE bd.stream_id = t.stream_id AND bd.path = dc.path),
            (SELECT (SELECT g.content_hash FROM source('git_blob_hash') g WHERE g.oid = r.oid)
               FROM source('stream_base') b
               JOIN source('tree_ref_file') r ON r.tree = b.tree AND r.path = dc.path
              WHERE b.stream_id = t.stream_id))
                  LIMIT 2)) = 2 THEN 'ambiguous'
         ELSE 'name'
       END AS TEXT) AS certainty,
       f.raw
FROM ref('tree_file') t
JOIN source('streams') s ON s.id = t.stream_id AND s.archived_at IS NULL
-- The snapshot that recorded the file (NULL for a file as HEAD has it).
LEFT JOIN source('file_snapshot_latest') o ON o.stream_id = t.stream_id AND o.path = t.path
JOIN source('code_file') c ON c.path = t.path AND c.content_hash = t.content_hash
JOIN source('code_ref') f ON f.file = c.id
-- An import's target, once per row: its first candidate the stream has,
-- else the crate root its suffix names (the first by path, in whichever
-- layer has it; by name: without statistics SQLite would walk the key).
LEFT JOIN json_each(json_array(CASE WHEN f.kind = 'import' THEN coalesce(
  (SELECT j.value FROM json_each(f.candidates) j
    WHERE coalesce(
              (SELECT o.storage <> 'deleted' FROM source('file_snapshot_latest') o
                WHERE o.stream_id = t.stream_id AND o.path = j.value),
              (SELECT bd.oid IS NOT NULL FROM source('stream_base_file') bd
                WHERE bd.stream_id = t.stream_id AND bd.path = j.value),
              (SELECT 1 FROM source('stream_base') b
                 JOIN source('tree_ref_file') r ON r.tree = b.tree AND r.path = j.value
                WHERE b.stream_id = t.stream_id),
              0)
    ORDER BY j.key LIMIT 1),
  nullif(min(
    coalesce((SELECT min(o.path) FROM source('file_snapshot_latest') o
                     INDEXED BY idx_file_snapshot_latest_name
               WHERE f.candidate_suffix IS NOT NULL AND o.stream_id = t.stream_id
                 AND o.name = substr(f.candidate_suffix, length(rtrim(f.candidate_suffix, replace(f.candidate_suffix, '/', ''))) + 1) AND o.storage <> 'deleted' AND substr('/' || o.path, -length(f.candidate_suffix)) = f.candidate_suffix), char(1114111)),
    coalesce((SELECT min(bd.path) FROM source('stream_base_file') bd
                     INDEXED BY stream_base_file_by_name
               WHERE f.candidate_suffix IS NOT NULL AND bd.stream_id = t.stream_id
                 AND bd.name = substr(f.candidate_suffix, length(rtrim(f.candidate_suffix, replace(f.candidate_suffix, '/', ''))) + 1) AND bd.oid IS NOT NULL AND substr('/' || bd.path, -length(f.candidate_suffix)) = f.candidate_suffix
                 AND NOT EXISTS (SELECT 1 FROM source('file_snapshot_latest') o2 WHERE o2.stream_id = t.stream_id AND o2.path = bd.path)), char(1114111)),
    coalesce((SELECT min(r.path) FROM source('stream_base') b
                JOIN source('tree_ref_file') r INDEXED BY tree_ref_file_by_name
                  ON r.tree = b.tree AND r.name = substr(f.candidate_suffix, length(rtrim(f.candidate_suffix, replace(f.candidate_suffix, '/', ''))) + 1)
               WHERE f.candidate_suffix IS NOT NULL AND b.stream_id = t.stream_id AND substr('/' || r.path, -length(f.candidate_suffix)) = f.candidate_suffix
                 AND NOT EXISTS (SELECT 1 FROM source('file_snapshot_latest') o2 WHERE o2.stream_id = t.stream_id AND o2.path = r.path) AND NOT EXISTS (SELECT 1 FROM source('stream_base_file') d2 WHERE d2.stream_id = t.stream_id AND d2.path = r.path)), char(1114111))
  ), char(1114111))) END)) ip
-- An implements or extends target, once per row: the first by path.
LEFT JOIN source('code_def') td
  ON f.kind <> 'import'
 AND td.id = (SELECT d.id FROM source('code_def') d
                JOIN source('code_file') dc ON dc.id = d.file
               WHERE d.name = f.candidate_name AND dc.language = c.language
                 AND (d.kind IN ('trait', 'interface') OR (f.kind = 'extends' AND d.kind = 'class'))
                 AND dc.content_hash = coalesce(
            (SELECT CASE WHEN o.storage = 'deleted' THEN ''
                         ELSE coalesce(o.content_hash,
                                (SELECT g.content_hash FROM source('git_blob_hash') g
                                  WHERE g.oid = o.blob_hash), '') END
               FROM source('file_snapshot_latest') o
              WHERE o.stream_id = t.stream_id AND o.path = dc.path),
            (SELECT coalesce((SELECT g.content_hash FROM source('git_blob_hash') g
                               WHERE g.oid = bd.oid), '')
               FROM source('stream_base_file') bd
              WHERE bd.stream_id = t.stream_id AND bd.path = dc.path),
            (SELECT (SELECT g.content_hash FROM source('git_blob_hash') g WHERE g.oid = r.oid)
               FROM source('stream_base') b
               JOIN source('tree_ref_file') r ON r.tree = b.tree AND r.path = dc.path
              WHERE b.stream_id = t.stream_id))
               ORDER BY dc.path, d.id LIMIT 1)
LEFT JOIN source('code_file') tc ON tc.id = td.file
