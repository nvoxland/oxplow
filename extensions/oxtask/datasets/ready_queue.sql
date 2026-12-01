-- What to pick up next, one definition for the next-task page and the
-- agent's task state. Ready means `todo` with no open blocker. Per thread
-- (`thread_id`): its assigned ready items in its queue's order; when the
-- first is an epic (an item with children among them), it and its ready
-- descendants as one unit, else every ready one that isn't an epic. The
-- pool (`thread_id` NULL): ready items assigned to nobody that aren't
-- epics, by priority.
WITH items AS (
  SELECT t.id AS thread_id, w.uri, w.title, w.native_id, w.parent_uri, w.rank, w.created_at,
         -- An open blocker set read once per statement (an uncorrelated
         -- NOT IN): a NOT EXISTS per item reran the link view for each.
         w.state = 'todo' AND w.uri NOT IN (
           SELECT l.to_uri FROM ref('oxplow/task_link') l JOIN ref('oxplow/task') b ON b.uri = l.from_uri
           WHERE l.link_type = 'blocks' AND l.to_uri IS NOT NULL AND b.state NOT IN ('done', 'canceled')) AS ready,
         EXISTS (SELECT 1 FROM ref('oxplow/task') c WHERE c.parent_uri = w.uri AND c.assignee = w.assignee) AS is_epic
  FROM ref('oxplow/task') w JOIN ref('thread') t ON t.uri = w.assignee),
-- Each item carries its thread's head: the first ready one, and whether it is an epic.
queue AS (
  SELECT *,
         first_value(CASE WHEN ready THEN uri END) OVER w AS head_uri,
         first_value(CASE WHEN ready THEN is_epic END) OVER w AS head_epic
  FROM items
  WINDOW w AS (PARTITION BY thread_id ORDER BY ready DESC, rank IS NULL, rank, created_at)),
-- Every item under `root`, in the thread the item is assigned to.
below(thread_id, uri, root) AS (
  SELECT t.id, c.uri, c.parent_uri FROM ref('oxplow/task') c JOIN ref('thread') t ON t.uri = c.assignee
  WHERE c.parent_uri IS NOT NULL
  UNION SELECT t.id, c.uri, b.root FROM ref('oxplow/task') c JOIN ref('thread') t ON t.uri = c.assignee
        JOIN below b ON b.thread_id = t.id AND c.parent_uri = b.uri),
mine AS (
  SELECT r.thread_id, r.uri, r.title, r.native_id,
         CASE WHEN r.uri = r.head_uri AND r.is_epic THEN 'epic'
              WHEN b.uri IS NOT NULL THEN 'child'
              ELSE 'ready' END AS role,
         r.rank, r.created_at
  FROM queue r LEFT JOIN below b ON b.thread_id = r.thread_id AND b.uri = r.uri AND b.root = r.head_uri
  WHERE r.ready
    AND CASE WHEN r.head_epic THEN r.uri = r.head_uri OR b.uri IS NOT NULL
             ELSE NOT r.is_epic END),
pool AS (
  SELECT p.uri, p.title, p.native_id, p.rank, p.created_at,
         CASE json_extract(CASE WHEN json_valid(p.native) THEN p.native END, '$.priority')
           WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'low' THEN 3 ELSE 2 END AS urgency
  FROM ref('oxplow/task') p
  WHERE p.assignee IS NULL AND p.state = 'todo'
    AND p.uri NOT IN (
      SELECT l.to_uri FROM ref('oxplow/task_link') l JOIN ref('oxplow/task') b ON b.uri = l.from_uri
      WHERE l.link_type = 'blocks' AND l.to_uri IS NOT NULL AND b.state NOT IN ('done', 'canceled'))
    AND p.uri NOT IN (SELECT parent_uri FROM ref('oxplow/task') WHERE parent_uri IS NOT NULL))
SELECT thread_id, uri, title, native_id, CAST(role AS TEXT) AS role,
       CAST(row_number() OVER (PARTITION BY thread_id ORDER BY role = 'child', rank IS NULL, rank, created_at) AS INTEGER) AS ord
FROM mine
UNION ALL
SELECT NULL, uri, title, native_id, CAST('pool' AS TEXT),
       CAST(row_number() OVER (ORDER BY urgency, rank IS NULL, rank, created_at) AS INTEGER)
FROM pool
