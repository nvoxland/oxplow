-- A stream's current tree: its own snapshot rows (what its takes recorded;
-- a tombstone hides the file) over its HEAD's difference from its
-- reference over the reference itself (`stream_base`, V99). A git
-- object's content hash comes from the object map. A read for one stream
-- (`WHERE stream_id = ?`) reaches every arm; a lookup that depends on
-- another row's value does not, so code that resolves per row reads the
-- layers itself (`code_relation.sql`).
SELECT o.stream_id, o.path, o.name, CAST('snapshot' AS TEXT) AS origin, o.storage, o.size_bytes,
       CAST(coalesce(o.content_hash, g.content_hash) AS TEXT) AS content_hash,
       CASE WHEN o.storage = 'git' THEN o.blob_hash END AS oid,
       o.snapshot_id, o.file_snapshot_id
  FROM source('file_snapshot_latest') o
  LEFT JOIN source('git_blob_hash') g ON o.storage = 'git' AND g.oid = o.blob_hash
 WHERE o.storage <> 'deleted'
UNION ALL
SELECT d.stream_id, d.path, d.name, 'head', 'git', NULL, g.content_hash, d.oid, NULL, NULL
  FROM source('stream_base_file') d
  LEFT JOIN source('git_blob_hash') g ON g.oid = d.oid
 WHERE d.oid IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM source('file_snapshot_latest') o
                    WHERE o.stream_id = d.stream_id AND o.path = d.path)
UNION ALL
SELECT b.stream_id, r.path, r.name, 'head', 'git', NULL, g.content_hash, r.oid, NULL, NULL
  FROM source('stream_base') b
  JOIN source('tree_ref_file') r ON r.tree = b.tree
  LEFT JOIN source('git_blob_hash') g ON g.oid = r.oid
 WHERE NOT EXISTS (SELECT 1 FROM source('file_snapshot_latest') o
                    WHERE o.stream_id = b.stream_id AND o.path = r.path)
   AND NOT EXISTS (SELECT 1 FROM source('stream_base_file') d
                    WHERE d.stream_id = b.stream_id AND d.path = r.path)
