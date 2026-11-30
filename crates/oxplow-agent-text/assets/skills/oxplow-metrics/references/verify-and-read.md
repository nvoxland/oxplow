# Verifying, reading metrics in SQL, and troubleshooting

## Step 5 — verify

1. **Check and test the extension:** `$OXPLOW_BIN extension check <name>` (no
   errors, no warnings; it dry-runs the page) and `$OXPLOW_BIN extension test
   <name>` (the collector over the fixture returns the expected facts).
2. **Run the collector now:** the `oxplow.collector.sync` command,
   `{ "collector": "<extension name>/<ns>.scan" }` (`oxplow_custom/<id>`
   for a project collector) — runs it against the tree as it is now (it takes a snapshot first, so a file you
   just wrote is read) and records its facts; returns the `facts` count. `oxplow.metric.rebuild`
   (`{ "force": true }` to redo everything) runs every snapshot collector's
   whole-tree baseline.
3. **Read the metric back** with `oxplow_query_sql` and the metric function; slice it
   by your dimension:

   ```sql
   SELECT bucket, MEASURE('acme.todo_count') FROM metric_grid('day')
   SELECT bucket, "acme.area", MEASURE('acme.todo_count') FROM metric_grid('day', 'acme.area')
   ```

4. The metric appears on the **Metrics** page automatically — no UI code — and
   its page in the launcher.

If the run fails the error says why: a fact on a measure the collector doesn't
list in `facts:` or no measure defines ("declare it in `measures:`"), or a
`dims` key that isn't namespaced ("isn't namespaced: … `<namespace>.<key>`").
Files over `snapshot_max_file_bytes` and binary files are not given to
collectors; the sweep reports them as excluded files.

**Reading metrics.** Metrics are read in SQL. `metric_grid(bucket[, dim])`
is a grid of time buckets (`day`, `week`, `month`, or `capture` for one row
per recording, with a `capture_id` that joins `v_capture`); each
`MEASURE('<key>')` is a metric's series on it, computed with the metric's
own aggregation and time semantics. The optional `dim` slices it: any
dimension the facts carry, `oxplow.stream` / `oxplow.thread` /
`oxplow.request` / `oxplow.vcs_rev`, or a dimension an extension's dataset
answers (`from:` in its `dimensions:`; `oxplow.task`, from oxplow-bundled, is
one: the task a fact's request worked on, absent with bundled off).
"Tokens per task per week" is:

```sql
SELECT bucket, "oxplow.task", MEASURE('oxplow.tokens.total')
FROM metric_grid('week', 'oxplow.task')
```

**What's behind a metric** — the located items, as they stand now — is
`metric_findings('<key>')`; add a capture id for one recording's:

```sql
SELECT path, line, severity, rule, message, value
FROM metric_findings('oxplow.rust.unsafe_blocks') ORDER BY path, line
```

`severity` is the item's own (a lint's), else its value against the
metric's thresholds. The catalog and raw data are views: `v_metric_spec`
(definitions and thresholds), `v_metric_catalog` (what's available and
on), `v_measure`, `v_dimension`, `v_capture` and `v_fact` (every fact ever
recorded — history, including items since fixed). A metric's
`extension` names the extension that declares it, in `v_extension`.

For a CI-imported or agent-asserted number oxplow can't compute itself, use
the `oxplow.metric.record` command, `{ key, value, subject?, dims? }` (stored
`asserted`, lower-trust).

## Reading a metric's values: `v_metric_point`

`SELECT captured_at, value, branch FROM v_metric_point WHERE metric = 'oxplow.todos'
ORDER BY captured_at DESC LIMIT 20` is a metric's series, one row per capture, newest
first: what `MEASURE('<key>')` over `metric_grid('capture')` reads, without naming the
key in the function. `WHERE dimension = 'oxplow.language'` slices it (`group_value` is
the dimension's value; a metric that dimension cannot slice has no rows). With no
`metric` it lists every metric with a spec (each one's newest 200 captures), which is
what a list's sparkline reads (`json_group_array(value)` over a subquery ordered by
`captured_at`); pinned it lists the newest 5000. Join `v_capture` on `capture_id` for
provenance and the git version. It is read live, so pin `metric` and `dimension` with
`=` in the `SELECT` (or the one `SELECT` of a CTE) that reads it.

## Gotchas

- **Collectors record facts, metrics aggregate them.** The trio splits producer
  (`collectors:`), fact type (`measures:`) and read spec (`metrics:`). A collector script
  returns `{ "facts": [...] }` (one fact per subject), never a baked total.
- **Declare-to-collect.** A fact is dropped unless its measure is (a) declared in
  `measures:` (or a built-in) AND (b) in the collector's own `facts` list.
- **`oxplow.*` is oxplow's own** (its foundation extension's) — define new
  measures/collectors/metrics under a project/vendor namespace, in an extension.
- **`entry` is relative to the extension folder**, no leading `/`, no `..`.
- **No `gauges:` block.** It's an unknown key; write `collectors:`.
- **Scripts do no I/O** (jaq/starlark) — that's what keeps facts `observed`. Reach
  for `exec` only when you truly must shell out.
- A `use:` entry may only re-target thresholds; the measure/aggregation/filter are
  inherent to the definition.
- If a fact doesn't appear, check `outcome` and `error` in
  `v_collector_run` for the collector's namespace (`owner`) and `id`.
  Filter by `latest = 1` for the newest finished run, or re-run
  `oxplow.collector.sync` and read the return.
- `v_capture_exclusion` lists the snapshot files a capture's scan was not
  given (over the size limit, binary, unreadable): their facts stay stale
  rather than reading clean.
