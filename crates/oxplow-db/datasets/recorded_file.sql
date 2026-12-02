-- A stream's recorded tree (`recorded_file`, V103): each path's snapshot part
-- (the log's latest row, unless that row became HEAD's file when HEAD moved)
-- when the stream recorded it, else its HEAD part. A tombstone is not in it,
-- nor a path HEAD dropped that is gone from disk (one still on disk keeps
-- its row until a take says what it is).
SELECT f.stream_id, f.path, f.name,
       CAST(CASE WHEN f.file_snapshot_id IS NOT NULL THEN 'snapshot' ELSE 'head' END AS TEXT) AS origin,
       CAST(CASE WHEN f.file_snapshot_id IS NOT NULL THEN f.storage ELSE 'git' END AS TEXT) AS storage,
       f.size_bytes,
       f.current_hash AS content_hash,
       CAST(CASE WHEN f.file_snapshot_id IS NULL THEN f.head_oid
                 WHEN f.storage = 'git' THEN f.blob_hash END AS TEXT) AS oid,
       f.snapshot_id, f.file_snapshot_id
  FROM source('recorded_file') f
 WHERE f.present
