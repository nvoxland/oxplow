-- The edges a removed model row had, put aside while it is a tombstone:
-- nothing that reads page_ref sees them, and the row coming back (an undone
-- delete) has them again with their pins. A sweep of the tombstone drops them.
CREATE TABLE page_ref_removed (
  source_uri      TEXT NOT NULL,
  target_uri      TEXT NOT NULL,
  source_resource TEXT NOT NULL,
  target_resource TEXT NOT NULL,
  ref_type        TEXT NOT NULL,
  source_extra    TEXT,
  local_snapshot_id INTEGER,
  closest_vcs_rev TEXT,
  vcs_rev_exact   INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (source_uri, target_uri, ref_type)
);
