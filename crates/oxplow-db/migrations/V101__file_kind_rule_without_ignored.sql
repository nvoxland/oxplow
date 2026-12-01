-- A file kind's behaviour follows from its kind: `generated` files are not
-- tracked. The per-rule `ignored` flag (V100) goes.
ALTER TABLE file_kind_rule_decl DROP COLUMN ignored;
