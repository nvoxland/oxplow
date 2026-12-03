-- A dataset whose rows came from repo files (an entity a file-reading
-- collector writes, or a dataset over one) names the extension whose
-- `files.read` read them; `shared` marks one its owner exports. Another
-- extension reads a file-derived dataset only when it is shared.
ALTER TABLE dataset ADD COLUMN file_origin TEXT;
ALTER TABLE dataset ADD COLUMN shared INTEGER NOT NULL DEFAULT 0 CHECK (shared IN (0, 1));
