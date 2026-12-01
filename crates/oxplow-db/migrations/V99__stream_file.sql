-- Each stream's current tree, whole: `stream_file` replaces
-- `file_snapshot_latest` (V97). A row per (stream, path) has two parts:
--
--   * the snapshot part: the log's latest row of the path (a take, a
--     capture, a tombstone), kept by the log's own triggers, as before;
--   * the HEAD part: the object HEAD has at the path, written by the stream
--     head reconciler for a worktree stream (whose log is sparse: it holds
--     only what changed in that worktree). NULL where HEAD has no file.
--
-- The snapshot part, when there is one, is the file; else the HEAD part.
-- So HEAD never overrides what the worktree recorded, and the log stays as
-- sparse as it was. `present` and `current_hash` say what the stream has.

-- A git object's content hash (the xxh3 of its bytes, as `content_hash`
-- everywhere): hashed once per object, whichever stream asks.
CREATE TABLE git_blob_hash (
    oid TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX git_blob_hash_by_content ON git_blob_hash(content_hash);

-- What earlier hashing put on git rows seeds the object map.
INSERT OR IGNORE INTO git_blob_hash (oid, content_hash)
SELECT blob_hash, content_hash FROM file_snapshot
 WHERE storage = 'git' AND blob_hash IS NOT NULL AND content_hash IS NOT NULL;

CREATE TABLE stream_file (
    stream_id INTEGER NOT NULL REFERENCES streams(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    -- The path's last segment.
    name TEXT NOT NULL,
    -- The snapshot part: the log's latest row (`file_snapshot_id`), NULL
    -- when the stream recorded nothing at the path. `content_hash` falls
    -- back to an `oxplow` row's address (its content hash) and to a git
    -- row's object's hash when known.
    file_snapshot_id INTEGER,
    snapshot_id INTEGER,
    storage TEXT,
    blob_hash TEXT,
    content_hash TEXT,
    size_bytes INTEGER,
    mtime_ms INTEGER,
    -- The HEAD part: HEAD's object at the path and its content hash.
    head_oid TEXT,
    head_content_hash TEXT,
    present INTEGER NOT NULL GENERATED ALWAYS AS (
        CASE WHEN file_snapshot_id IS NOT NULL THEN storage <> 'deleted'
             ELSE head_oid IS NOT NULL END) STORED,
    current_hash TEXT GENERATED ALWAYS AS (
        CASE WHEN file_snapshot_id IS NOT NULL
             THEN CASE WHEN storage <> 'deleted' THEN content_hash END
             ELSE head_content_hash END) STORED,
    PRIMARY KEY (stream_id, path)
) WITHOUT ROWID;
CREATE INDEX stream_file_by_name ON stream_file(stream_id, name);
CREATE INDEX stream_file_by_version ON stream_file(path, current_hash);
-- A HEAD file whose object isn't hashed yet, found when it is.
CREATE INDEX stream_file_unhashed_head ON stream_file(head_oid) WHERE head_content_hash IS NULL;

-- The commit a stream's HEAD part is from.
CREATE TABLE stream_file_head (
    stream_id INTEGER PRIMARY KEY REFERENCES streams(id) ON DELETE CASCADE,
    commit_oid TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT INTO stream_file (stream_id, path, name, file_snapshot_id, snapshot_id, storage,
                         blob_hash, content_hash, size_bytes, mtime_ms)
SELECT l.stream_id, l.path, l.name, l.file_snapshot_id, l.snapshot_id, l.storage,
       l.blob_hash,
       coalesce(l.content_hash,
                CASE WHEN l.storage = 'git'
                     THEN (SELECT g.content_hash FROM git_blob_hash g WHERE g.oid = l.blob_hash) END),
       l.size_bytes, l.mtime_ms
  FROM file_snapshot_latest l
 WHERE EXISTS (SELECT 1 FROM streams s WHERE s.id = l.stream_id);

DROP TRIGGER file_snapshot_latest_ai;
DROP TRIGGER file_snapshot_latest_au;
DROP TRIGGER file_snapshot_latest_ad;
DROP TABLE file_snapshot_latest;

-- A newer row of the path becomes the snapshot part (ids only grow).
CREATE TRIGGER stream_file_ai AFTER INSERT ON file_snapshot BEGIN
    INSERT INTO stream_file (stream_id, path, name, file_snapshot_id, snapshot_id, storage,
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
    WHERE excluded.file_snapshot_id >= coalesce(stream_file.file_snapshot_id, 0);
END;

-- A change to the latest row (a git row's content hash filled in) reaches
-- it. Only the projected columns: a take's own updates of its rows' change
-- times rewrite nothing here. The log's `path`, `stream_id` and `id` are
-- never updated.
CREATE TRIGGER stream_file_au
AFTER UPDATE OF storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id ON file_snapshot
BEGIN
    UPDATE stream_file SET
        snapshot_id = new.snapshot_id, storage = new.storage, blob_hash = new.blob_hash,
        content_hash = coalesce(new.content_hash,
                                CASE WHEN new.storage = 'oxplow' THEN new.blob_hash
                                     WHEN new.storage = 'git'
                                     THEN (SELECT g.content_hash FROM git_blob_hash g WHERE g.oid = new.blob_hash) END),
        size_bytes = new.size_bytes, mtime_ms = new.mtime_ms
    WHERE stream_file.stream_id = new.stream_id
      AND stream_file.path = new.path
      AND stream_file.file_snapshot_id = new.id;
END;

-- The latest row gone (a cascade): the path's row before it, or no
-- snapshot part; a row with neither part goes.
CREATE TRIGGER stream_file_ad AFTER DELETE ON file_snapshot BEGIN
    UPDATE stream_file SET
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
    DELETE FROM stream_file
     WHERE stream_id = old.stream_id AND path = old.path
       AND file_snapshot_id IS NULL AND head_oid IS NULL;
END;
