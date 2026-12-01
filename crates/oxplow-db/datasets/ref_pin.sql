-- Every pinned ref of any source (a shared model's pinned markdown column,
-- `.context/models.md` "Markdown bodies") and how current it is: a file
-- is stale when the primary stream's latest snapshot of it is newer than
-- its pin (or it was captured but never pinned); a directory when any file
-- under it is.
WITH pins AS (
  SELECT pr.source_uri, pr.source_resource, pr.ref_type, pr.local_snapshot_id,
         pr.closest_vcs_rev, pr.vcs_rev_exact, uri_param(pr.target_uri, 'path') AS path,
         -- A file's snapshots by its path, a directory's by the range of paths
         -- under it (`<dir>/` up to `<dir>0`, `0` being the byte after `/`): both
         -- seek the path index, where one join with an OR read every snapshot.
         -- A scalar subquery per pin, so `pins` is read once.
         CASE pr.ref_type
           WHEN 'file_pin' THEN
             (SELECT MAX(fs.snapshot_id)
                FROM source('file_snapshot') fs
                JOIN source('streams') st ON st.id = fs.stream_id AND st.kind = 'primary'
               WHERE fs.path = uri_param(pr.target_uri, 'path'))
           ELSE
             (SELECT MAX(fs.snapshot_id)
                FROM source('file_snapshot') fs
                JOIN source('streams') st ON st.id = fs.stream_id AND st.kind = 'primary'
               WHERE fs.path >= uri_param(pr.target_uri, 'path') || '/'
                 AND fs.path < uri_param(pr.target_uri, 'path') || '0')
         END AS latest
  FROM source('page_ref') pr
  WHERE pr.ref_type IN ('file_pin', 'dir_pin')
)
SELECT CAST(p.source_uri AS TEXT) AS source,
       CAST(p.source_resource AS TEXT) AS source_resource,
       CAST(p.path AS TEXT) AS path,
       CAST(CASE p.ref_type WHEN 'dir_pin' THEN 'dir' ELSE 'file' END AS TEXT) AS kind,
       p.local_snapshot_id AS pinned_snapshot_id,
       p.closest_vcs_rev AS pinned_vcs_rev,
       CAST(p.vcs_rev_exact AS INTEGER) AS pinned_vcs_rev_exact,
       CAST(p.latest AS INTEGER) AS latest_snapshot_id,
       CAST(p.latest IS NOT NULL
            AND (p.local_snapshot_id IS NULL OR p.latest > p.local_snapshot_id)
            AS INTEGER) AS stale
FROM pins p
