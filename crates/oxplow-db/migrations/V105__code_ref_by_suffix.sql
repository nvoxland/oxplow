-- The path endings imports name for a crate root (`candidate_suffix`), found
-- distinct for `v_code_relation`'s once-per-suffix crate-root lookup without
-- reading every reference.
CREATE INDEX code_ref_by_suffix ON code_ref(candidate_suffix) WHERE candidate_suffix IS NOT NULL;
