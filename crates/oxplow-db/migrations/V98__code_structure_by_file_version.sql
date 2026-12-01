-- Code structure stored once per file version instead of once per stream.
-- A version is what parsing one file's content gives, keyed by its path
-- (a symbol's uri and an import's candidate files depend on it) and the
-- xxh3 content hash of the bytes parsed. A stream's index is its current
-- tree (`file_snapshot_latest`) joined to the versions (`v_symbol`,
-- `v_code_relation`). The old per-stream tables go; the boot backfill
-- parses each version the live trees name once.
DROP TABLE symbol;
DROP TABLE code_relation;
DROP TABLE symbol_index_state;

CREATE TABLE code_file (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    language TEXT NOT NULL,
    -- What it was parsed with: the language's fingerprint and what a pass
    -- reads. Another value is a stale version, restated by the backfill.
    language_fp TEXT NOT NULL,
    parsed_at TEXT NOT NULL,
    UNIQUE (path, content_hash)
);

CREATE TABLE code_def (
    id INTEGER PRIMARY KEY,
    file INTEGER NOT NULL REFERENCES code_file(id) ON DELETE CASCADE,
    uri TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    container TEXT,
    signature TEXT,
    line INTEGER NOT NULL,
    col INTEGER NOT NULL,
    start_line INTEGER NOT NULL,
    start_col INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    end_col INTEGER NOT NULL,
    -- A symbol id is unique in its file, so a uri is one row of a stream.
    UNIQUE (file, uri)
);
CREATE INDEX code_def_by_uri ON code_def(uri);
CREATE INDEX code_def_by_name ON code_def(name);

CREATE TABLE code_ref (
    id INTEGER PRIMARY KEY,
    file INTEGER NOT NULL REFERENCES code_file(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    from_symbol TEXT,
    target_name TEXT NOT NULL,
    line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    raw TEXT,
    -- The files an import may name (a JSON array), a path ending for one in
    -- any folder, and the bare name an implements or extends target is
    -- found by: resolved against the reading stream's tree.
    candidates TEXT NOT NULL DEFAULT '[]',
    candidate_suffix TEXT,
    candidate_name TEXT,
    -- What collection could tell alone (`external`, `unresolved`).
    collected_certainty TEXT NOT NULL
);
CREATE INDEX code_ref_by_file ON code_ref(file);
