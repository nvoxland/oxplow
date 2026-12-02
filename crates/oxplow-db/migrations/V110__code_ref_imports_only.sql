-- Relations are imports alone: implements and extends were found by name,
-- which a language server answers exactly on request. Their rows and the
-- bare name they were found by go.
DELETE FROM code_ref WHERE kind <> 'import';
ALTER TABLE code_ref DROP COLUMN candidate_name;
