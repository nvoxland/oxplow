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
