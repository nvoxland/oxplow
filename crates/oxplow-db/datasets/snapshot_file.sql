SELECT f.id, f.snapshot_id, f.stream_id, f.path, f.storage, f.size_bytes, f.content_hash, f.captured_at,
       f.first_changed_at, f.last_changed_at,
       CAST(CASE
         WHEN f.storage = 'deleted' THEN
           CASE WHEN f.b_storage IS NULL OR f.b_storage = 'deleted' THEN NULL ELSE 'deleted' END
         WHEN f.b_storage IS NULL OR f.b_storage = 'deleted' THEN 'added'
         WHEN COALESCE(f.content_hash,
                CASE f.storage
                  WHEN 'oxplow' THEN f.blob_hash
                  WHEN 'git' THEN 'git:' || f.blob_hash
                  WHEN 'oversize' THEN 'oversize:' || f.size_bytes || ':' || COALESCE(f.mtime_ms, 0)
                END)
              = COALESCE(f.b_content_hash,
                CASE f.b_storage
                  WHEN 'oxplow' THEN f.b_blob_hash
                  WHEN 'git' THEN 'git:' || f.b_blob_hash
                  WHEN 'oversize' THEN 'oversize:' || f.b_size_bytes || ':' || COALESCE(f.b_mtime_ms, 0)
                END) THEN NULL
         ELSE 'modified'
       END AS TEXT) AS kind
  -- Each row with what it replaced: the stream's row before it, else (a
  -- worktree's first row of a file that came from HEAD) the HEAD file it
  -- kept (`prior_*`, set only on a path's first row).
  FROM (SELECT f.*,
               coalesce(p.storage, f.prior_storage) AS b_storage,
               coalesce(p.blob_hash, f.prior_blob_hash) AS b_blob_hash,
               coalesce(p.content_hash, f.prior_content_hash) AS b_content_hash,
               p.size_bytes AS b_size_bytes, p.mtime_ms AS b_mtime_ms
          FROM source('file_snapshot') f
          LEFT JOIN source('file_snapshot') p
            ON p.id = (SELECT q.id FROM source('file_snapshot') q
                        WHERE q.stream_id = f.stream_id AND q.path = f.path AND q.id < f.id
                        ORDER BY q.id DESC LIMIT 1)) f
