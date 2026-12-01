-- Each stream's base: its HEAD commit's tree, stored as a small difference
-- from a shared reference tree, so worktrees of one repository don't each
-- store their whole tree. A stream's current tree (`v_tree_file`) is its
-- own snapshot rows over its base.

-- A git object's content hash (the xxh3 of its bytes, as `content_hash`
-- everywhere): hashed once per object, whichever stream asks.
CREATE TABLE git_blob_hash (
    oid TEXT PRIMARY KEY,
    content_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX git_blob_hash_by_content ON git_blob_hash(content_hash);

-- A reference tree: one commit's files, flattened, stored once.
CREATE TABLE tree_ref (
    id INTEGER PRIMARY KEY,
    commit_oid TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL
);
CREATE TABLE tree_ref_file (
    tree INTEGER NOT NULL REFERENCES tree_ref(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    name TEXT NOT NULL,
    oid TEXT NOT NULL,
    PRIMARY KEY (tree, path)
) WITHOUT ROWID;
CREATE INDEX tree_ref_file_by_name ON tree_ref_file(tree, name);
CREATE INDEX tree_ref_file_by_object ON tree_ref_file(path, oid);

-- A stream's HEAD commit, the reference it is a difference from, and the
-- difference: a file HEAD has otherwise (`oid`), or hasn't (NULL).
CREATE TABLE stream_base (
    stream_id INTEGER PRIMARY KEY REFERENCES streams(id) ON DELETE CASCADE,
    commit_oid TEXT NOT NULL,
    tree INTEGER NOT NULL REFERENCES tree_ref(id),
    updated_at TEXT NOT NULL
);
CREATE TABLE stream_base_file (
    stream_id INTEGER NOT NULL REFERENCES streams(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    name TEXT NOT NULL,
    oid TEXT,
    PRIMARY KEY (stream_id, path)
) WITHOUT ROWID;
CREATE INDEX stream_base_file_by_name ON stream_base_file(stream_id, name);
CREATE INDEX stream_base_file_by_object ON stream_base_file(path, oid);

-- What earlier hashing put on git rows seeds the object map.
INSERT OR IGNORE INTO git_blob_hash (oid, content_hash)
SELECT blob_hash, content_hash FROM file_snapshot
 WHERE storage = 'git' AND blob_hash IS NOT NULL AND content_hash IS NOT NULL;
