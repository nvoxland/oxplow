-- The files an import may name (`oxplow_code_deps::resolve::candidates`):
-- `v_code_relation` resolves its target at read time to the first one the
-- stream's index knows, so a target added later resolves with no restate.
-- `candidates` is a JSON array of exact paths; `candidate_like` a `%suffix`
-- pattern and `candidate_name` its last path segment (what narrows it).
ALTER TABLE code_relation ADD COLUMN candidates TEXT;
ALTER TABLE code_relation ADD COLUMN candidate_like TEXT;
ALTER TABLE code_relation ADD COLUMN candidate_name TEXT;
