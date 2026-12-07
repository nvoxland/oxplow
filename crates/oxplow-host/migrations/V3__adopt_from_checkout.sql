-- The upgrade that moved each checkout's local state out of its `.oxplow/`
-- into the home. No table changes: when this version is applied, the host
-- writes an adopt file into the state folder of each project listed here
-- (`HostDb::open`), the evidence that an older oxplow on this machine
-- opened that checkout, so its local files are the person's to move.
SELECT 1;
