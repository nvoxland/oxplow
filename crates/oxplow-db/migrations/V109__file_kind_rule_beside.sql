-- A file-kind rule may name a file that must sit beside what its glob
-- names (`beside: Cargo.toml` on `**/target/**`: only a `target` folder
-- whose parent holds a `Cargo.toml`). NULL: the glob alone decides.
ALTER TABLE file_kind_rule_decl ADD COLUMN beside TEXT;
