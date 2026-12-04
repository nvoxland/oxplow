-- A rule is its kind, glob and `beside` file: two rules with one glob and
-- different `beside` files (a `target` folder beside `deps.edn`, another
-- beside `project.clj`) are two rules, not one.
CREATE TABLE file_kind_rule_decl_new (
    kind TEXT NOT NULL,
    glob TEXT NOT NULL,
    beside TEXT,
    label TEXT,
    extension TEXT NOT NULL
);
INSERT INTO file_kind_rule_decl_new (kind, glob, beside, label, extension)
    SELECT kind, glob, beside, label, extension FROM file_kind_rule_decl;
DROP TABLE file_kind_rule_decl;
ALTER TABLE file_kind_rule_decl_new RENAME TO file_kind_rule_decl;
CREATE UNIQUE INDEX file_kind_rule_decl_rule
    ON file_kind_rule_decl (kind, glob, COALESCE(beside, ''), extension);
