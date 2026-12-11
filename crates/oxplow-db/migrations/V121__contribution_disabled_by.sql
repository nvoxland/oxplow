-- Who turned a disabled contribution off: oxplow, after it kept failing, or a
-- person. Starting every stopped one again leaves the person's alone.
ALTER TABLE contribution_health ADD COLUMN disabled_by TEXT
    CHECK (disabled_by IN ('oxplow', 'person'));
UPDATE contribution_health
   SET disabled_by = CASE WHEN reason LIKE 'turned off %' THEN 'person' ELSE 'oxplow' END
 WHERE state = 'disabled';
