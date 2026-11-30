-- Each relation, its target resolved at read time: the first candidate
-- file the stream's index knows (`exact`), else a file anywhere whose path
-- ends as the pattern says (another crate's root, a package); none at all
-- to look for is `external`.
WITH files AS MATERIALIZED (
  SELECT DISTINCT stream_id, path,
         substr(path, length(rtrim(path, replace(path, '/', ''))) + 1) AS name
  FROM source('symbol')
)
SELECT stream_id, snapshot_id, path, language, kind, from_symbol, target_name,
       CAST(resolved AS TEXT) AS target_path, target_symbol, line, end_line,
       CAST(CASE WHEN resolved IS NOT NULL THEN 'exact' ELSE certainty END AS TEXT) AS certainty,
       raw
FROM (
  SELECT r.*,
         coalesce(
           r.target_path,
           (SELECT c.value FROM json_each(r.candidates) c
             WHERE EXISTS (SELECT 1 FROM source('symbol') s
                            WHERE s.stream_id = r.stream_id AND s.path = c.value)
             ORDER BY c.key LIMIT 1),
           CASE WHEN r.candidate_like IS NOT NULL THEN
             (SELECT f.path FROM files f
               WHERE f.stream_id = r.stream_id AND f.name = r.candidate_name
                 AND f.path LIKE r.candidate_like
               ORDER BY f.path LIMIT 1) END
         ) AS resolved
  FROM source('code_relation') r
)
