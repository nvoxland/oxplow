-- A worktree stream's HEAD part has a history, so its tree at a past
-- snapshot is whole: HEAD's files as they were then, under the rows of its
-- log that still counted then (the log holds only what the worktree
-- changed).
--
-- `head_file_log`: each change of a stream's HEAD part, a path and the
-- object HEAD has there (`oid` NULL: HEAD has no file there). It counts for
-- the stream's snapshots after `after_snapshot` (the newest snapshot id when
-- HEAD moved). Written with `recorded_file`'s HEAD part, in the same
-- transaction (`set_head_tree`, `clear_head_tree`).
CREATE TABLE head_file_log (
    id INTEGER PRIMARY KEY,
    stream_id INTEGER NOT NULL REFERENCES streams(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    oid TEXT,
    content_hash TEXT,
    after_snapshot INTEGER NOT NULL,
    recorded_at TEXT NOT NULL
);
CREATE INDEX head_file_log_by_path ON head_file_log(stream_id, path, after_snapshot);
-- A take asks whether HEAD moved since the tree it read.
CREATE INDEX head_file_log_by_move ON head_file_log(stream_id, after_snapshot);
-- An entry logged before its object was hashed gets the hash when it is.
CREATE INDEX head_file_log_unhashed ON head_file_log(oid)
 WHERE content_hash IS NULL AND oid IS NOT NULL;

-- `yielded_after`: a row that became HEAD's file when HEAD moved stops
-- counting for the stream's snapshots after this id; earlier ones keep it.
ALTER TABLE file_snapshot ADD COLUMN yielded_after INTEGER;
-- A take asks whether anything yielded since the tree it read.
CREATE INDEX file_snapshot_yielded ON file_snapshot(stream_id, yielded_after)
 WHERE yielded_after IS NOT NULL;

-- What the HEAD parts hold now is the only HEAD history there is: it counts
-- from the start.
INSERT INTO head_file_log (stream_id, path, oid, content_hash, after_snapshot, recorded_at)
SELECT stream_id, path, head_oid, head_content_hash, 0, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
  FROM recorded_file
 WHERE head_oid IS NOT NULL;

-- A log row gone (a take's rows dropped with its snapshot): the path's row
-- before it is the snapshot part again, unless it yielded to HEAD (then
-- HEAD's file is the tree's).
DROP TRIGGER recorded_file_ad;
CREATE TRIGGER recorded_file_ad AFTER DELETE ON file_snapshot BEGIN
    UPDATE recorded_file SET
        (file_snapshot_id, snapshot_id, storage, blob_hash, content_hash, size_bytes, mtime_ms) =
        (SELECT f.id, f.snapshot_id, f.storage, f.blob_hash,
                coalesce(f.content_hash,
                         CASE WHEN f.storage = 'oxplow' THEN f.blob_hash
                              WHEN f.storage = 'git'
                              THEN (SELECT g.content_hash FROM git_blob_hash g WHERE g.oid = f.blob_hash) END),
                f.size_bytes, f.mtime_ms
           FROM file_snapshot f
          WHERE f.stream_id = old.stream_id AND f.path = old.path
            AND f.yielded_after IS NULL
          ORDER BY f.id DESC LIMIT 1)
    WHERE stream_id = old.stream_id AND path = old.path AND file_snapshot_id = old.id;
    DELETE FROM recorded_file
     WHERE stream_id = old.stream_id AND path = old.path
       AND file_snapshot_id IS NULL AND head_oid IS NULL;
END;
