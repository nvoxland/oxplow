-- A worktree's log is sparse: a file it never changed has no row, only its
-- recorded tree's HEAD part. So the first row of such a file (an edit, a
-- delete) said nothing of what it replaced: a first edit read as `added`, a
-- delete of a HEAD file as nothing, in `v_snapshot_file` and in diffs between
-- snapshots. That row now keeps what it replaced, HEAD's file, captured when
-- it is written (the recorded tree's HEAD part at that moment), so history
-- never needs the HEAD of the time to be read again.
ALTER TABLE file_snapshot ADD COLUMN prior_storage TEXT;
ALTER TABLE file_snapshot ADD COLUMN prior_blob_hash TEXT;
ALTER TABLE file_snapshot ADD COLUMN prior_content_hash TEXT;

DROP TRIGGER recorded_file_ai;
-- A newer row of the path becomes the snapshot part (ids only grow).
CREATE TRIGGER recorded_file_ai AFTER INSERT ON file_snapshot BEGIN
    -- A first row of a path whose file came from HEAD (no row of the stream
    -- before it) says what it replaced: HEAD's file, for its kind and the
    -- "before" side of a diff.
    UPDATE file_snapshot SET
        (prior_storage, prior_blob_hash, prior_content_hash) =
        (SELECT 'git', r.head_oid, r.head_content_hash
           FROM recorded_file r
          WHERE r.stream_id = new.stream_id AND r.path = new.path
            AND r.file_snapshot_id IS NULL AND r.head_oid IS NOT NULL)
    WHERE id = new.id
      AND EXISTS (SELECT 1 FROM recorded_file r
                   WHERE r.stream_id = new.stream_id AND r.path = new.path
                     AND r.file_snapshot_id IS NULL AND r.head_oid IS NOT NULL);
    INSERT INTO recorded_file (stream_id, path, name, file_snapshot_id, snapshot_id, storage,
                             blob_hash, content_hash, size_bytes, mtime_ms)
    VALUES (new.stream_id, new.path,
            substr(new.path, length(rtrim(new.path, replace(new.path, '/', ''))) + 1),
            new.id, new.snapshot_id, new.storage, new.blob_hash,
            coalesce(new.content_hash,
                     CASE WHEN new.storage = 'oxplow' THEN new.blob_hash
                          WHEN new.storage = 'git'
                          THEN (SELECT g.content_hash FROM git_blob_hash g WHERE g.oid = new.blob_hash) END),
            new.size_bytes, new.mtime_ms)
    ON CONFLICT (stream_id, path) DO UPDATE SET
        file_snapshot_id = excluded.file_snapshot_id, snapshot_id = excluded.snapshot_id,
        storage = excluded.storage, blob_hash = excluded.blob_hash,
        content_hash = excluded.content_hash, size_bytes = excluded.size_bytes,
        mtime_ms = excluded.mtime_ms
    WHERE excluded.file_snapshot_id >= coalesce(recorded_file.file_snapshot_id, 0);
END;
