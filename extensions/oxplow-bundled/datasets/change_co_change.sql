-- A change's surprising files. Dormant first: in the `coChange.dormantDays`
-- days before the change no commit touched it (never touched counts as that
-- many). A commit's time is its own, a request's or a turn's its start, a
-- range's the time of its base, uncommitted work's now: the change's own
-- commits are never what touched a file.
-- Otherwise, its usual partners — its top three co-changers in
-- `co_change_pair` — are all absent from the change.
-- One select over the change's own files: the last commit touching a path
-- and its top partners are looked up by path (the commit index is indexed
-- by it, and the pair table's key starts with it), so a filter on `change_id` reads only that
-- change's files. A CTE read twice (a dormant arm and a partners arm) would
-- be computed for every change first.
SELECT i.change_id, i.path,
       CASE WHEN i.days >= config('/coChange/dormantDays') THEN 'dormant'
            ELSE 'usual-co-changers-absent' END AS reason,
       CASE WHEN i.days >= config('/coChange/dormantDays') THEN NULL
            ELSE (SELECT json_group_array(t.other ORDER BY t.together DESC, t.other)
                    FROM (SELECT p.other, p.together FROM ref('co_change_pair') p
                           WHERE p.path = i.path
                           ORDER BY p.together DESC, p.other LIMIT 3) t) END AS expected,
       CASE WHEN i.days >= config('/coChange/dormantDays') THEN i.days END AS dormant_days
FROM (
  SELECT d.change_id, d.path,
         CASE WHEN d.last_touched IS NULL THEN config('/coChange/dormantDays')
              ELSE CAST(d.made_at - d.last_touched AS INTEGER) END AS days
  FROM (
    SELECT m.change_id, m.path, m.made_at,
           (SELECT max(julianday(c.committed_at))
              FROM ref('commit_file') f JOIN ref('commit') c ON c.sha = f.sha
             WHERE f.path = m.path AND f.sha IS NOT m.own_commit
               AND julianday(c.committed_at) <= m.made_at) AS last_touched
    FROM (
      SELECT cf.change_id, cf.path,
             CASE ch.kind WHEN 'commit' THEN ch.target END AS own_commit,
             coalesce(
               CASE ch.kind
                 WHEN 'commit' THEN (SELECT julianday(c.committed_at) FROM ref('commit') c WHERE c.sha = ch.target)
                 WHEN 'request' THEN (SELECT julianday(r.started_at) FROM ref('request') r WHERE r.id = CAST(ch.target AS INTEGER))
                 WHEN 'turn' THEN (SELECT julianday(t.started_at) FROM ref('agent_turn') t WHERE t.id = CAST(ch.target AS INTEGER))
                 WHEN 'range' THEN coalesce(
                   (SELECT julianday(c.committed_at) FROM ref('commit') c WHERE ch.base_revision LIKE 'git:%' AND c.sha = substr(ch.base_revision, 5)),
                   (SELECT julianday(s.created_at) FROM ref('snapshot') s WHERE ch.base_revision LIKE 'snap:%' AND s.id = CAST(substr(ch.base_revision, 6) AS INTEGER)))
               END,
               julianday('now')) AS made_at
      FROM ref('change_file') cf JOIN ref('change') ch ON ch.id = cf.change_id
    ) m
  ) d
) i
WHERE i.days >= config('/coChange/dormantDays')
   OR (EXISTS (SELECT 1 FROM ref('co_change_pair') p WHERE p.path = i.path)
       AND NOT EXISTS (
         SELECT 1
           FROM (SELECT p.other FROM ref('co_change_pair') p
                  WHERE p.path = i.path
                  ORDER BY p.together DESC, p.other LIMIT 3) t
           JOIN ref('change_file') o ON o.change_id = i.change_id AND o.path = t.other))
