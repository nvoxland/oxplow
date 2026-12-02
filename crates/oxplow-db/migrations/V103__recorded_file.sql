-- `stream_file` (V99) is the tree as oxplow last recorded it, which can
-- trail the disk by a take's settle time; `v_file` is the disk. The name says
-- so: `recorded_file`, and the commit its HEAD part is from,
-- `recorded_file_head`. Same columns, rows, indexes and triggers.

DROP TRIGGER stream_file_ai;
DROP TRIGGER stream_file_au;
DROP TRIGGER stream_file_ad;
DROP INDEX stream_file_by_name;
DROP INDEX stream_file_by_version;
DROP INDEX stream_file_unhashed_head;

ALTER TABLE stream_file RENAME TO recorded_file;
ALTER TABLE stream_file_head RENAME TO recorded_file_head;

CREATE INDEX recorded_file_by_name ON recorded_file(stream_id, name);
CREATE INDEX recorded_file_by_version ON recorded_file(path, current_hash);
-- A HEAD file whose object isn't hashed yet, found when it is.
CREATE INDEX recorded_file_unhashed_head ON recorded_file(head_oid) WHERE head_content_hash IS NULL;

-- A newer row of the path becomes the snapshot part (ids only grow).
CREATE TRIGGER recorded_file_ai AFTER INSERT ON file_snapshot BEGIN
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

-- A change to the latest row (a git row's content hash filled in) reaches
-- it. Only the projected columns: a take's own updates of its rows' change
-- times rewrite nothing here. The log's `path`, `stream_id` and `id` are
-- never updated.
CREATE TRIGGER recorded_file_au
AFTER UPDATE OF storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id ON file_snapshot
BEGIN
    UPDATE recorded_file SET
        snapshot_id = new.snapshot_id, storage = new.storage, blob_hash = new.blob_hash,
        content_hash = coalesce(new.content_hash,
                                CASE WHEN new.storage = 'oxplow' THEN new.blob_hash
                                     WHEN new.storage = 'git'
                                     THEN (SELECT g.content_hash FROM git_blob_hash g WHERE g.oid = new.blob_hash) END),
        size_bytes = new.size_bytes, mtime_ms = new.mtime_ms
    WHERE recorded_file.stream_id = new.stream_id
      AND recorded_file.path = new.path
      AND recorded_file.file_snapshot_id = new.id;
END;

-- The latest row gone (a cascade): the path's row before it, or no
-- snapshot part; a row with neither part goes.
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
          ORDER BY f.id DESC LIMIT 1)
    WHERE stream_id = old.stream_id AND path = old.path AND file_snapshot_id = old.id;
    DELETE FROM recorded_file
     WHERE stream_id = old.stream_id AND path = old.path
       AND file_snapshot_id IS NULL AND head_oid IS NULL;
END;
