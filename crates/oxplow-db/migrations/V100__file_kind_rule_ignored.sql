-- Whether a file kind's files are out of every filter: an extension's
-- `file_kinds:` entry with `ignored: true` (the folders a language's tools
-- write). Rows are restated with each published generation, so the default
-- holds only until the next.
ALTER TABLE file_kind_rule_decl ADD COLUMN ignored INTEGER NOT NULL DEFAULT 0;
