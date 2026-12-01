-- A relation's target is resolved when it is collected, against the
-- stream's current files and type names (`symbol_collector::resolve_relations`
-- after each snapshot), not when it is read: the view is a plain read. The
-- suffix is a path ending (`/oxplow-db/src/lib.rs`), not a LIKE pattern.
ALTER TABLE code_relation RENAME COLUMN candidate_like TO candidate_suffix;
CREATE INDEX code_relation_by_stream ON code_relation (stream_id, id);
