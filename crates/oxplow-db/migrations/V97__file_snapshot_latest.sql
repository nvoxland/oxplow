-- The snapshot log's latest row per (stream, path): each stream's current
-- tree, tombstones included, without reading the log's history. A
-- projection of `file_snapshot`, never a second truth: the log's own
-- triggers keep it, so every writer (a take, a capture, a content hash
-- filled in later, a cascade) reaches it. `name` is the path's last
-- segment; `content_hash` falls back to an `oxplow` row's address, which is
-- its content hash.
CREATE TABLE file_snapshot_latest (
    stream_id INTEGER NOT NULL,
    path TEXT NOT NULL,
    name TEXT NOT NULL,
    storage TEXT NOT NULL,
    blob_hash TEXT,
    content_hash TEXT,
    size_bytes INTEGER NOT NULL,
    mtime_ms INTEGER,
    snapshot_id INTEGER,
    file_snapshot_id INTEGER NOT NULL,
    PRIMARY KEY (stream_id, path)
) WITHOUT ROWID;
CREATE INDEX idx_file_snapshot_latest_name ON file_snapshot_latest(stream_id, name);
CREATE INDEX idx_file_snapshot_latest_content ON file_snapshot_latest(path, content_hash);

INSERT INTO file_snapshot_latest (stream_id, path, name, storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id, file_snapshot_id)
SELECT f.stream_id, f.path,
       substr(f.path, length(rtrim(f.path, replace(f.path, '/', ''))) + 1),
       f.storage, f.blob_hash,
       coalesce(f.content_hash, CASE WHEN f.storage = 'oxplow' THEN f.blob_hash END),
       f.size_bytes, f.mtime_ms, f.snapshot_id, f.id
FROM file_snapshot f
JOIN (SELECT stream_id, path, max(id) AS id FROM file_snapshot GROUP BY stream_id, path) m
  ON m.id = f.id;

-- A newer row of the path replaces the latest (ids only grow).
CREATE TRIGGER file_snapshot_latest_ai AFTER INSERT ON file_snapshot BEGIN
    INSERT INTO file_snapshot_latest (stream_id, path, name, storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id, file_snapshot_id)
    VALUES (new.stream_id, new.path,
            substr(new.path, length(rtrim(new.path, replace(new.path, '/', ''))) + 1),
            new.storage, new.blob_hash,
            coalesce(new.content_hash, CASE WHEN new.storage = 'oxplow' THEN new.blob_hash END),
            new.size_bytes, new.mtime_ms, new.snapshot_id, new.id)
    ON CONFLICT (stream_id, path) DO UPDATE SET
        storage = excluded.storage, blob_hash = excluded.blob_hash,
        content_hash = excluded.content_hash, size_bytes = excluded.size_bytes,
        mtime_ms = excluded.mtime_ms, snapshot_id = excluded.snapshot_id,
        file_snapshot_id = excluded.file_snapshot_id
    WHERE excluded.file_snapshot_id >= file_snapshot_latest.file_snapshot_id;
END;

-- A change to the latest row (a git row's content hash filled in) reaches it.
-- Only the projected columns: a take's own updates of its rows' change
-- times and git ids rewrite nothing here. The log's `path`, `stream_id` and
-- `id` are never updated (a row is a fact about one path's capture).
CREATE TRIGGER file_snapshot_latest_au
AFTER UPDATE OF storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id ON file_snapshot
BEGIN
    UPDATE file_snapshot_latest SET
        storage = new.storage, blob_hash = new.blob_hash,
        content_hash = coalesce(new.content_hash, CASE WHEN new.storage = 'oxplow' THEN new.blob_hash END),
        size_bytes = new.size_bytes, mtime_ms = new.mtime_ms, snapshot_id = new.snapshot_id
    WHERE file_snapshot_latest.file_snapshot_id = new.id
      AND file_snapshot_latest.stream_id = new.stream_id
      AND file_snapshot_latest.path = new.path;
END;

-- The latest row gone (a cascade): the path's row before it, or nothing.
CREATE TRIGGER file_snapshot_latest_ad AFTER DELETE ON file_snapshot BEGIN
    DELETE FROM file_snapshot_latest
    WHERE stream_id = old.stream_id AND path = old.path AND file_snapshot_id = old.id;
    INSERT OR IGNORE INTO file_snapshot_latest (stream_id, path, name, storage, blob_hash, content_hash, size_bytes, mtime_ms, snapshot_id, file_snapshot_id)
    SELECT f.stream_id, f.path,
           substr(f.path, length(rtrim(f.path, replace(f.path, '/', ''))) + 1),
           f.storage, f.blob_hash,
           coalesce(f.content_hash, CASE WHEN f.storage = 'oxplow' THEN f.blob_hash END),
           f.size_bytes, f.mtime_ms, f.snapshot_id, f.id
    FROM file_snapshot f
    WHERE f.stream_id = old.stream_id AND f.path = old.path
    ORDER BY f.id DESC LIMIT 1;
END;
