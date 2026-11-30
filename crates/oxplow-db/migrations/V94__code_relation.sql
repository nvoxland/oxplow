-- Relations between code elements (`.context/language-support.md`
-- "Relations"): what each stream's files import (later: implement, extend,
-- call), read by the symbol collector in the same pass as `symbol` and
-- restated per file with it. A page draws a graph from these rows, never
-- from edges an agent wrote.
CREATE TABLE code_relation (
    id INTEGER PRIMARY KEY,
    stream_id INTEGER NOT NULL,
    snapshot_id INTEGER NOT NULL,
    path TEXT NOT NULL,
    language TEXT NOT NULL,
    kind TEXT NOT NULL,
    from_symbol TEXT,
    target_name TEXT NOT NULL,
    target_path TEXT,
    target_symbol TEXT,
    line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    certainty TEXT NOT NULL,
    raw TEXT
);
CREATE INDEX code_relation_by_file ON code_relation (stream_id, path);
CREATE INDEX code_relation_by_target ON code_relation (stream_id, target_path);
