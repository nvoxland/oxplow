-- Files each request changed outside the area its tasks name. A file
-- is in the area when a task's title or body names it, or names one of
-- its directories at least two levels deep (`src/ui`). A request whose
-- tasks name no area has no deviations. A request's files are its turns'
-- files that a call of the turn claimed or that no other turn ran beside.
WITH RECURSIVE
-- The area comes first: only the requests whose tasks name one can have a
-- deviation, so only their files are read. Each is built once per statement
-- (`MATERIALIZED`) so the lookups below use an index, not a rescan.
area AS MATERIALIZED (
  SELECT q.request_id, group_concat(w.title || ' ' || coalesce(w.body, ''), ' ') AS text
  FROM (SELECT DISTINCT request_id, task FROM ref('request_link')) q
  JOIN ref('task') w ON w.uri = q.task
  GROUP BY q.request_id
),
-- The files of the requests whose tasks name an area (the same requests
-- `area` has a row for, spelled without reading it a second time).
files AS MATERIALIZED (
  SELECT DISTINCT t.request_id, f.path
  FROM ref('turn_file') f JOIN ref('agent_turn') t ON t.id = f.turn_id
  WHERE f.confidence IN ('claimed', 'sole')
    AND t.request_id IN (
      SELECT q.request_id FROM ref('request_link') q JOIN ref('task') w ON w.uri = q.task)
),
-- Every directory prefix of every file (`a/`, `a/b/`, …).
dirs(request_id, path, prefix, rest) AS (
  SELECT request_id, path, '', path FROM files
  UNION ALL
  SELECT request_id, path, prefix || substr(rest, 1, instr(rest, '/')), substr(rest, instr(rest, '/') + 1)
  FROM dirs WHERE instr(rest, '/') > 0
),
-- A file is in the area when its path, or a directory of it two levels
-- deep or more, is named: read from the file's own prefixes.
scored AS MATERIALIZED (
  SELECT d.request_id, d.path,
         max(instr(a.text, d.path) > 0
             OR (length(d.prefix) - length(replace(d.prefix, '/', '')) >= 2
                 AND instr(a.text, rtrim(d.prefix, '/')) > 0)) AS in_area
  FROM dirs d JOIN area a ON a.request_id = d.request_id
  GROUP BY d.request_id, d.path
)
SELECT request_id, path
FROM (SELECT request_id, path, in_area, max(in_area) OVER (PARTITION BY request_id) AS any_in_area FROM scored)
WHERE in_area = 0 AND any_in_area = 1
