-- The log's git rows whose object isn't hashed yet, by object: hashing an
-- object (as a HEAD moves, under that stream's HEAD lock) updates just
-- those, where it read the whole log (`SET_GIT_CONTENT_HASH`).
CREATE INDEX file_snapshot_unhashed_git ON file_snapshot(blob_hash)
 WHERE storage = 'git' AND content_hash IS NULL;
