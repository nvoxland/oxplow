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
  -- Each row with what it replaced: the HEAD file it kept when the tree
  -- read HEAD's file there as it was written (`prior_*`: a worktree's first
  -- row of a file from HEAD, or one after its path's rows yielded to HEAD),
  -- else the stream's row before it.
  FROM (SELECT f.*,
               CASE WHEN f.prior_storage IS NOT NULL THEN f.prior_storage ELSE p.storage END AS b_storage,
               CASE WHEN f.prior_storage IS NOT NULL THEN f.prior_blob_hash ELSE p.blob_hash END AS b_blob_hash,
               CASE WHEN f.prior_storage IS NOT NULL THEN f.prior_content_hash ELSE p.content_hash END AS b_content_hash,
               CASE WHEN f.prior_storage IS NULL THEN p.size_bytes END AS b_size_bytes,
               CASE WHEN f.prior_storage IS NULL THEN p.mtime_ms END AS b_mtime_ms
          FROM source('file_snapshot') f
          LEFT JOIN source('file_snapshot') p
            ON p.id = (SELECT q.id FROM source('file_snapshot') q
                        WHERE q.stream_id = f.stream_id AND q.path = f.path AND q.id < f.id
                        ORDER BY q.id DESC LIMIT 1)) f
