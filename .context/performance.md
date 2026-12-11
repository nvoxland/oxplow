# Performance: how to profile, what's already fixed, what isn't worth doing

What this doc covers: how to get a *trustworthy* CPU profile of the metric
path, the shape it has today, and the things measurement has already ruled
out. The point is that re-deriving any of this is expensive and the traps
below fail **silently** — a wrong profile looks exactly like a right one.

Detailed capture-by-capture numbers live on the `metric-path-db-contention`
knowledge page. That page is an oxwiki page, kept on one machine only — so
anything that must survive a fresh clone belongs here, not there.

## The harness: `cube_equivalence`

`crates/oxplow-app/examples/cube_equivalence.rs` runs the whole metric path
against a **real database copy**: every catalogued spec fact-served (the
oracle), then a full cube build, then the same reads again — and asserts the
two agree exactly.

That makes it both the profiling harness *and* the correctness gate: any
metric-path optimization must leave all series identical to the fact oracle.
Use it for both. Every optimization below was verified this way.

**It does not cover the request-delta reads.** `cube_equivalence` walks specs and
the cube; the request metric deltas (the request analysis) are a different read path with
its own queries, and the biggest single hotspot ever measured here lived in it
(below) while the harness reported a clean profile. A green
`cube_equivalence` is necessary, not sufficient — profile the live app too.

```sh
sqlite3 <state>/local.sqlite "VACUUM INTO '/tmp/cube-eq.sqlite'"
# The example asserts a PRE-BUILD cube. A copy is already at the current
# migration version, so opening it runs no migrations and clears nothing —
# clear the cube tables by hand or the assert fires:
sqlite3 /tmp/cube-eq.sqlite \
  "DELETE FROM metric_cube; DELETE FROM metric_cube_state; DELETE FROM metric_live_fact;"
CARGO_PROFILE_RELEASE_DEBUG=true CARGO_PROFILE_RELEASE_STRIP=none \
  cargo build -p oxplow-app --example cube_equivalence --release
samply record -r 200 --save-only --no-open --unstable-presymbolicate \
  -o /tmp/prof.json.gz -- ./target/release/examples/cube_equivalence /tmp/cube-eq.sqlite .
```

**It is deliberately sequential** — `build_all` loops measures one at a time
and the example loops specs one at a time. So it measures per-call cost well
and **cannot reproduce concurrency effects at all**. Any claim about pool
contention or lock waiting needs a different harness that fires many
concurrent reads (the renderer's tile fan-out is the real-world shape).

The old recipe of launching the Tauri app under samply and Cmd-Q'ing it still
works, but it can't run while another instance holds `<state>/instance.lock`,
and **attach mode freezes the app** — always launch, never attach.

## Two traps that silently produce a wrong profile

**1. Rank by `threadCPUDelta`, not sample count.** samply samples parked
threads too. By raw sample count a metric-path profile reads as ~90%
`__psynch_cvwait` — that is threads *sleeping*, not CPU. Weighting by
`samples.threadCPUDelta` (µs) gives a completely different and correct
ranking. A historical "43% mutex contention" figure on the knowledge page is
suspect for exactly this reason.

**2. `--unstable-presymbolicate` is not optional.** Without it the saved
profile has raw addresses and `nativeSymbols` is empty; you get a top frame
of `0x450c`. The flag writes a `.syms.json` sidecar to resolve against.

## The shape today

After the rounds, **there is no dominant hotspot left.**

| | |
|---|---|
| SQLite VDBE + `pread`/`pwrite` + `memmove` | ~69% |
| `row_to_fact_row` (the other ~25 columns materializing `String`s) | ~6.9% |
| `dim_value` | 4.1% |
| `tree_state_series::apply` / `fold_series` | ~3.6% each |

Already fixed — **do not re-optimize these**:

- `producers_for_measure` was **46% of backend CPU**; memoized
  and now absent from the profile entirely.
- `dim_value` 11.5% → 4.1%.
- `string_to_ts` 2.5% → off the board.
- `representative_facts_by_slice` was **38% of backend CPU** in a live capture;
  most calls no longer run it at all (below).

## Live-request evidence (2026-10-16)

A request that runs for days holds thousands of token reports (`otel-tokens`
writes one per live agent about every 30 s; two long-running spans of work
here held 13,459 and 9,437 captures and 315,686 facts). The
`request_analysis` asset recomputes every live request when the cube moves,
and each report moved it, so each report meant reading the request's whole
history: `sample` put the daemon at 50–120% of a core with no turn in
flight, in the read of the span's captures and their facts
(`row_to_capture`, `fact_row_mapper`).

What a recompute reads:

- **The captures as groups**: per producer and trigger, the count and the
  newest id. A spec's memo key holds the groups of the producers it reads,
  so a capture of any other producer (all of an agent's work is stamped with
  its turn) leaves it as it was and reads no rows.
- **A `sum` spec folds** (`SumFold`): the total, the fact count and the
  newest point of the reports covered so far, with how many there were. A new
  report is read alone and added; the fold starts over if a covered capture
  is gone (the count before the old newest id no longer matches) or the spec
  or the request's window changed.
- **Observations and coverage read only the run captures**, not every
  report.

Measured (release, 13,000 token reports of two facts each): reading the
captures and facts again **57.6 ms** (what each recompute did before, per
span, with twice the facts on the live database); a whole recompute after
one more report **6.7 ms**. A test pins that one report reads one capture
and two facts and that the fold equals a read from scratch, and another that
a capture nothing reads costs no reads.

## oxplow-bundled's co-change pairs (P7.B5, 2026-10-02)

The plan moved co-change out of core only if its SQL could be
materialized in under 2 s on this repo's commit index. Measured with
sqlite3 on this repo's real history (`git log --all --since=400.days`:
2,351 commits, 19,336 file rows — the dev database here predates the
commit index, so the rows were loaded from git): `co_change_pair`'s
SELECT runs in **0.14 s** (18,392 pair rows, both ways round). It's
refilled on a clock (`materialize: { every: 1h }`), and a refill writes only
the rows that differ (`SqlDatasetMaterializer::refill`: the table reached
85,000 rows, and writing them all held the write lock for 0.4-1.2 s each
time in a debug build); a
change's surprises (`change_co_change`) are a live view over it, the
last-touch lookup using `idx_git_commit_file_path`.

## oxplow-bundled's deviation model (P7.C5, 2026-10-02)

`v_oxplow_deviation` (an extension dataset with a recursive CTE over
every request file's directory prefixes) computes all requests at once.
Measured on its predecessor (the same query per span of work): **0.21 s** over this repo's 658 spans / 5,484 span files (sqlite3 on
the live database, the same SQL over the physical tables). It stays a
live view; `materialize: on_change` would recompute on every task edit
for a read that's cheap enough as is. Revisit when a What Deviated slot
read shows up in a profile.

## A change's facts (measured 2026-11-28)

A change's Review page timed out (5 s) on this repo for every request
change: `v_oxplow_review_signal_shown` for a 13-file change took 11.7 s on
a copy of the database (release build). Measured per source, three were
slow: `findings` 7.8 s, `v_change_fact` 1.6 s, `scope` 1.5 s; the rest
were milliseconds.

`v_change_fact` picks each (change, path, producer)'s winning capture with
a correlated lookup over three arms (delta, full, asserted). Two things
made it slow:
- **The lookup ran five times a row.** It returned a packed sort key
  (`captured_at|id|storage`) that three expressions then read (`IS NOT
  NULL`, the tombstone test, the id). SQLite flattens the subquery into its
  readers and repeats the lookup at each use. Returning the capture id
  (NULL for a tombstone) leaves two uses.
- **Two arms started from the producer.** Correlated with the outer row,
  the planner drove the delta arm from every delta capture of the producer
  (1,336 here) and the asserted arm from every capture, instead of from the
  path's few snapshot rows and facts. `CROSS JOIN` fixes the order, and the
  asserted arm reads the path's facts by measure (`idx_fact_measure_path`).

| Change | Before | After |
|---|---|---|
| 1047 (13 files) | 1.65 s | 0.23 s |
| 1035 (55 files) | 6.7 s | 1.0 s |

Same rows in both. `review_plan_tests` guards both causes in the plan
(no lookup copied more than twice; no arm walking a producer's captures).

The arms each took 1 to 3 ms run alone with literal values; only the
correlated plan showed the walk. Read the plan of the view as it is read.

`findings`' analyzer arm was the larger cost. It joined a change to its
request's latest static-analysis observation on `o.seq = (SELECT max(seq) …)`
alone, but `request_observation`'s key starts with `request_id`, so the plan
scanned every observation once per changed hunk: 6.4 s for the 13-file
change, 57 s for the 55-file one. Reading the latest `seq` first and the
observation by `(request_id, seq)`: 22 ms and 86 ms, the same rows (checked
with findings written into a copy of the database). `review_plan_tests`
refuses the scan.

The whole review read (`v_oxplow_review_signal_shown` for one change) on the
live database after both: 1.3 s for 13 files, 1.7 s for 55 (it timed out at
5 s before). Nothing in the chain is stored: its depth (62 view references)
cost nothing; two plans did. `scope` still reads `v_oxplow_deviation` whole
(about 0.4 s a read).

## The task stack stays live (measured 2026-11-28)

Every task dataset (the ready queue, `thread_tasks`, `commit_task`, the
badges) reads `v_oxplow_task`, which rebuilds each task from the model tables.
Single reads on this repo's 2,022 tasks, through `oxplow_query_sql` (its
`v_tool_call.duration_ms`, about 7 ms of it the call itself):

| Read | Time |
|---|---|
| `v_oxplow_task` | 18 ms |
| `v_oxplow_thread_tasks` | 144 ms |
| `v_oxplow_commit_task` | 127 ms |
| `v_oxtask_ready_queue`, before | 272 ms |
| `v_oxtask_ready_queue`, after | 107 ms |

- **The cost was a correlated subquery over a view.** The ready queue's
  blocker test was a `NOT EXISTS` per task over `v_oxplow_task_link` joined
  to `v_oxplow_task`. A view has no index, so each task's test rebuilt both:
  197 ms for the pool's 116 tasks. As an uncorrelated `uri NOT IN (SELECT
  to_uri …)` SQLite builds the set once, with an index: 12 ms. (It filters
  `to_uri IS NOT NULL`: one NULL in a `NOT IN` list makes every row fail.)
- **`v_oxplow_task` isn't stored.** `materialize: on_change` refills after
  its inputs go quiet, so a read right after a task write would see the old
  task, and agents and pages read a task as soon as they change it;
  `incremental` takes only append-only inputs. At 18 ms a read, the cost is
  in how its readers look rows up in it, which a query shape fixes.

## The cube decision at 7.1 M facts (P4.4-09-29)

Measured before `metric_grid()` (P4.5) builds on the engine: the harness on a
`VACUUM INTO` copy of the live project DB (2.4 GB, **7,097,464 facts**, 47
measures, 73 specs), cube cleared, release build. The harness now prints
per-spec times and reads the cube pass through a fresh engine, so no
in-memory state from the fact pass can pass for the cube.

| | |
|---|---|
| All 73 specs fact-served (the oracle) | **68.3 s** |
| Cube build (58,232 captures folded, one-time; then incremental) | 53.9 s |
| All 73 specs with the cube (61 cube-served, 12 declined to facts) | **1.6 s** |
| `oxplow.fn_count` | 23,938 ms → 1.3 ms |
| `oxplow.tests.duration_ms` / `.passed` / `.failed` / `.total` | 6,880–11,356 ms → 11–13 ms |
| `oxplow.coverage.abs_pct` | 827 ms → 27 ms |
| the 12 declined specs (`long_functions`, `high_complexity_fns`, `coverage.untested_files`, …) | ~same both passes (270–380 ms) |

Every series was identical to the oracle. **Decision: keep the cube** as the
engine's accelerator behind `metric_grid()`; it wins by ~44× overall and by
three to four orders of magnitude on the specs a person actually opens. The
declined specs are the next place to look, not the cube.

**The size is per-case test facts:** `oxplow.test_case` (3.16 M) and
`oxplow.test_duration` (3.06 M) are 88% of all facts — retention or
aggregation of those is its own task (see the next section for what
they cost the cube).

## Bounded series reads, re-measured (P12-10-05)

The harness on a `VACUUM INTO` copy of the live DB (2.3 GB, **5,969,753
facts**, 108,667 captures folded in 73.8 s), release build: every series
identical to the oracle, **309,164 ms fact-served → 3,411 ms with the cube**
for all 73 specs.

| | ms |
|---|---|
| a cube-served spec | 0.4–75 (most 1–30) |
| `oxplow.long_functions` (declined to facts) | 698 |
| `oxplow.high_complexity_fns` (declined) | 685 |
| `oxplow.coverage.untested_files` (declined) | 544 |

So the shape — a series loading a measure's whole history for the
renderer to filter — is gone: reads take a window, applied server-side, and
the cube's whole-history read for the largest measure (`oxplow.tokens`, 45 k
cube rows) is ~10 ms in SQLite. **Pushing the window into the cube's SQL
isn't worth doing**: it would save at most that. More than half of what's
left is three per-path *threshold counts* the cube declines; a time window
can't cut them — an in-window point still folds per-path state from before
it. They get per-capture counts built with the cube ("Threshold counts from
the cube" below).

## The cube as an asset: what a burst costs (P7.B1, 2026-10-01; corrected 2026-10-02)

`crates/oxplow-app/examples/cube_burst.rs` on a `VACUUM INTO` copy of the
live project DB (3.8 GB, ~11.3 M facts, 47 measures), release build. The
asset runner calls `build_all` once per quiet burst of commits to
`metric_capture` / `fact`:

| | |
|---|---|
| A burst with nothing new to fold | **~190 ms** (47 measures' watermark checks) |
| A burst after a test run (2,598 per-case facts) on a branch the cube holds | **~0.9 s** — `oxplow.test_case` 332 ms, `oxplow.test_duration` 145 ms |
| The same run on a branch the cube has never seen (that branch's **seed**) | **~25 s** — 15.8 s + 8.7 s for the two per-case measures |

**The first version of this table said every test run cost ~22 s. It
didn't:** the harness recorded its one capture with no branch, so it timed
a new branch's seed, not an incremental fold. A test run lands on
its branch's existing partition and folds in well under a second.

**The seed is the real cost.** A branch's first fold replays the history
visible to it into its live partition, and for the per-case test measures
that is every one of ~5 M facts. It is paid once per new branch, and again
for every branch after anything invalidates the cube (the dominated-capture
prune — no longer on a clean tree's `oxplow.duplicate_lines` restate,
or a promoted-dim flip). A per-subject seed is now one SQL query
over the visible captures (`live_seed_per_subject`: the latest capture per
`(producer, subject)`), equivalent to the replay and pinned against the
fact fold, instead of loading every fact into memory; that took the seed
from 25.3 s to 20.0 s. The query alone is 17.8 s on 5 M facts, and a
covering index `fact(measure_id, capture_id, subject, path)` only
brought it to 8.2 s for a large index — **the lever is the volume of
per-case facts**, not the fold.

**Where the facts are:** `oxplow.test_case` and `oxplow.test_duration` are
87.5% of all facts (the `fact` table is 1.9 GB, its indexes another
1.4 GB). 1,979 of the 2,044 `tests` captures are stamped to the work that made them, which the
opt-in `metricRetentionDays` keeps unconditionally — so no retention
setting reclaimed them.

**Change-only test facts ** replace the per-case window tried
first (a 7-day prune, removed: on this machine 3.9 M
`oxplow.test_case` facts sat inside a single week, ~210 runs a day, so a
window bounded history but not volume). Measured on a fresh copy (
sample usage — 2,302 runs, 5.3 M case results, 99.8% passes): 0.25% of
results changed status from the test's previous result on the branch,
2.1% moved duration more than 50% and by at least 20 ms, and 34% of runs
exactly repeated the previous run's results. Recording failures always and
passes or skips only when new, flipped or past the duration tolerance
keeps **~2.6%** of per-case results; per-test history lives in
`test_case_stat` (12,859 rows for that whole history: one per branch ×
test). A seed reads what's left.

## Zero-splice producer discovery

The request analysis asks, per measure, "which producers emit this metric's slice"
so a clean run zero-fills instead of reading blank. Answering it by scanning
every fact of the measure cost 38% of live backend CPU — 917k rows scanned to
return 277, with a temp b-tree because the slice key includes the open
`dims_json` TEXT payload, which no index covers.

**The scan is the floor, so the fix is to not scan.** Three branches now, picked
off the spec's filter (`collection.rs`, zero-splice fallback):

| filter | path | cost (917k-fact measure, warm) |
|---|---|---|
| unconstrained | memoized `producers_for_measure` | ~0 (memo hit) |
| reads only `rule`/`severity`/`dims_json` | `distinct_slice_keys` | 0.41 s |
| reads `value`, or a `package`/`branch`/`subject`/`model` dim | `representative_facts_by_slice` | 0.80 s |

The middle branch works because **every fact in a slice agrees on the slice
key**, so a predicate reading only those fields is decided by the key alone — no
representative row needed. `FactFilter::slice_key_only` gates it and
`dim_is_slice_key` classifies the dimensions; that classifier is the negative
image of the match in `dim_value_cached` and nothing but
`every_pseudo_dimension_is_classified_as_slice_key_or_not` holds the two
together. Add a pseudo-dimension there, classify it here.

Of the 25 filtered specs in this project, 22 land on the cheap branch (all the
`dim_eq` ones — `oxplow.rule` is a column and the rest are `dims_json` keys) and
3 on the expensive one (`min_value`/`max_value`).

**A write extends the slice memos instead of dropping them** (measured
2026-10-09). `distinct_slice_keys` and `representative_facts_by_slice` are
memoized per measure, but every write of the measure used to discard them,
so the next read paid the whole `GROUP BY` again — at boot and through agent
activity. Facts are append-only between prunes, so a write can only *add*
slices, and a slice's representative (its lowest-id fact) can't be displaced
by a later one. Each memo now records the highest capture id it covers; a
write keeps it, and the next read looks only at the facts of captures after
that id (`idx_fact_measure_capture` seeks the range) and merges them. A prune
still forgets everything (`invalidate_all`). A read that raced a write
declines to store its result, as before, and the memo it extended stays
valid. 200,000 facts over 400 captures and ~300 slices, a one-fact write then
both reads (`fact_store::tests::slice_read_after_write_cost`, release):

| | Median |
|---|---|
| Before (rescan after a write) | 6,552 µs |
| After (extend from the new capture) | 125 µs |

`an_extended_slice_memo_equals_a_fresh_scan` holds the extended memo to a
fresh scan after every write of a sequence.

Still on the table: a covering index on `fact(measure_id, rule, severity,
dims_json, capture_id)` takes the slice-key scan 0.41 s → 0.11 s, but costs
**146 MB against a 323 MB `fact` table** plus write amplification. Filed, not
taken — see the retention argument below.

The remaining ~69% is genuine page reads of real data, so it scales with
database size. That makes **retention the lever, not micro-optimization** —
see the compaction knobs in [metrics.md](./metrics.md).

## The pattern behind every win

All of them were the same bug in different clothes: **recomputing a value
that belongs to a coarser grain.**

- `producers_for_measure` — a property of the *measure*, recomputed per call.
- `dims_json` — a property of the *fact*, re-parsed once per dimension lookup
  (3 promoted JSON-backed dims meant 3 parses per fact).
- `captured_at` — a property of the *capture*, re-parsed per *fact* row
  (~130 facts per capture ⇒ ~130 identical parses).

When something looks hot, ask what grain the value actually belongs to before
optimizing the computation itself. The memo key is then usually obvious and
provably correct: `capture_id → captured_at` is a function, so memoizing on it
is right **regardless of row order** — ordering only affects hit rate.

## A request's metric deltas, memoized by what each spec reads

The metric engine computes one delta per metric spec for a request; the
`request_analysis` asset recomputes them whenever the metric cube moves,
which an agent's token report (an `otel-tokens` capture every 10–15 s,
stamped with its turn) does. `delta_memo`
skips a spec whose inputs didn't move, so the key (`delta_inputs`) must hold
only what the spec's delta can read: the spec, the request's span, stream and
changed files, the capture token of the producers of its source measure, and
**the request's own captures of those producers** (the run and window
families read their facts; the file family matches the request on those
producers' captures) — the coverage family instead its test-run captures. Keying
on *all* the request's captures made each token report invalidate every
spec, including the file family, which reloads the producers' whole capture
history and two whole-repo captures' facts: 10–20 s of CPU per recompute in
a debug build, back to back. A test holds it: another producer's capture
stamped to the request recomputes nothing; one of the spec's own producers
does.

## A request's analysis allocates what it reads, not the history (measured 2026-12-05)

The daemon's RSS jumped from about 400 MB to 1–3.8 GB and back within two
minutes, several times an hour. 29 of the 36 jumps over 1 GB in four days of
`daemon.*.log` self-diagnostics had a `tests`, `coverage` or `test-run`
capture in the same minute, against 2% of calm minutes: a test run makes its
request's analysis due. The memory is short-lived allocation, not a leak: a
heap read after the work holds about 150 MB live, and macOS returns freed
large regions to the system lazily ("Malloc Large (empty)" in `vmmap`), which
is the "and back" part.

`crates/oxplow-app/examples/request_analysis_memory.rs` runs the analysis of
the latest requests with a `tests` capture on a copy of the live database
(debug build, like the daemon) and counts every byte allocated;
`ALLOC_SITES=1` samples one stack per 4 MB allocated and groups them by
oxplow source line. Async frames have no names in a debug backtrace, so it
keys on the `at file:line` lines. Ten requests, before → after:

| | before | after |
|---|---|---|
| bytes allocated by `metric_deltas` | 10.2 GB | 1.16 GB |
| time per request (warm) | 1.6–2.9 s | 0.9–1.7 s |

What it found, in order of bytes:

- **`captures_for_producers` loaded every capture of a producer set**, each
  with its `detail_json`, for every File-family spec and every cube read. The
  File-family delta needs two captures: `window_captures` reads the baseline
  and current ids (with their times) newest-first, one indexed `LIMIT 1` per
  producer and edge. The cube read checks its watermark against
  `newest_captures_per_stream` and loads only the producers its kept rows
  narrow to; every caller now passes its stream to SQL instead of filtering
  every stream's captures in Rust.
- **`cube_rows_for_measure` deep-copied its cache on every hit** (all of a
  measure's rows and their strings): it returns the cached `Arc`.
- **`cube_series` parsed each row's `dims_key` JSON on every read**, twice
  for a grouped read: each distinct `dims_key` is parsed once per read (rows
  share few). Storing the parsed map on the cached rows was tried and dropped:
  the cache can hold a whole measure (`oxplow.ast_hit` has 188k rows), so it
  would keep about 100 bytes more per row resident.
- **The per-path tree totals folded the whole history into per-capture
  cells** to read two points: the File-family delta passes the span from its
  baseline to its current capture as the read's window, and `cube_series`
  folds only in-window rows (`narrowed` still comes from every row).

Then, once the daemon with these changes ran and still swung between
0.5 and 1.7 GB about once a minute, a 20 s `sample` of it (demangled) put
`captures_for_producers` first among the database reads. Three readers
still loaded whole capture lists:

- **The cube build** read every capture of a measure's producers on each
  burst (a token report every ~10 s) to keep the ones past the watermark:
  it reads `uncubed_captures` (past each stream's watermark, in SQL), and
  the whole list only to seed a new branch. `cube_burst`'s peak RSS went
  from 358 MB to 134 MB on the same copy.
- **`partial_state_facts`** and **`current_captures`** wanted the newest
  capture per stream (and per producer): `newest_captures` reads just those.
- **`cube_series`** reads the narrowed producers' captures inside its
  window (`captures_for_producers_between`), not the whole history.

Then the last whole-measure read: the cube row cache refilled a whole
measure (205k rows for `oxplow.tokens`, each with seven strings) after
every cube version move, and the version moves on every fold. A request
analysis paid about 40 MB for it. `cube_series` now asks `cube_cells` for
only the buckets it plots: the dim filter, value bounds, window and group
dim are cut in SQL, and the narrowed producers are one `DISTINCT`. The
cells are still merged in Rust, in the old row order, so a sum is
bit-identical to the rows' merge (SQLite's `SUM` adds in another order).
The cache keeps the small answers per query. `cube_rows_for_measure` stays,
uncached, for checks and tools.

## The renderer is not the problem (at idle)

Every measurement above is of the Rust side. The renderer had never been
profiled at all, so its cost was pure assumption — and the assumptions were
wrong.

Profile it with `tests-e2e/profile-renderer.mjs` (real React UI in headless
Chromium against `oxplow-daemon`; setup in `tests-e2e/README.md`). Two captures,
20–25s each, ~150–190k samples:

| state | idle/program | executing JS |
|---|---|---|
| empty project | 100.0% | **0.0%** |
| 150 tasks, WORK section expanded | 100.0% | **0.0%** |

The always-on timers cost `fetch` 0.01% and `setTimeout` 0.00%. **Do not
optimize a renderer timer because it looks expensive in source.** A 2s poll
doing a trivial thing is free; the interval is not the cost.

Caveats to state whenever quoting these: it's **Chromium, not WKWebView** (good
proxy for JS, poor one for paint/scroll/GC), and it's **idle** — interaction
cost (typing, scrolling a large diff, metric pages against real data) is still
unmeasured.

## Ruled out by measurement — don't redo these

Negative results are the easiest knowledge to lose, and every one of these was
asserted confidently (by me) *before* measuring, and was wrong.

- **Storing timestamps as epoch-ms integers is not worth doing for parse
  cost.** It was the headline proposal of the row-decode task. The per-capture
  memo already removed `string_to_ts` from the profile, so the migration would
  buy nothing while costing a rewrite of the `captured_at BETWEEN` string
  comparisons the windowed reads rely on. If it's ever done, do it for
  comparison/index reasons — not parsing.
- **A large WAL is not a read cost.** A 169MB WAL held only **226 live
  frames**; readers index live frames, not file bytes. WAL size is a
  disk-footprint artifact of the biggest write burst (the automatic checkpoint
  is PASSIVE — it restarts the log in place and reuses the space). The daily
  pass truncates it, but that is housekeeping, not speed.
- **Folding `representative_facts_by_slice`'s join-back into the `GROUP BY` is
  slower, not faster.** SQLite guarantees that with exactly one `min()`/`max()`
  aggregate, bare columns come from the extreme row — so the group can yield the
  whole representative and the `id IN (SELECT MIN(id) …)` join-back looks
  redundant. Measured: **1.43 s vs 0.78 s**. Dragging 26 columns through the
  group-by sorter costs more than 277 rowid lookups afterwards. The query keeps
  its "redundant" shape on purpose.
- **`SELECT DISTINCT producer, rule, severity, dims_json` is not a drop-in for
  `representative_facts_by_slice`.** proposed it as "semantically
  equivalent for the caller" at 4.5×. It isn't: `FactFilter::matches` also reads
  `value` and — through `dim_value` — `path`, `subject`, `subject_kind` and
  `branch`, none of which are in the slice tuple. It's a valid path only when
  the filter provably stays inside the slice key, which is what
  `slice_key_only` checks. The measured win on that guarded path is ~2×, not
  4.5×.
- **The renderer's idle timers cost nothing.** Three suspects were filed off a
  source read: the 2s daemon-recovery poll, a 1s agent watchdog, and
  `BrailleSpinner`'s 80ms interval "re-rendering the task list at 12.5 Hz". The
  first two measure at 0.01% combined. The third was wrong on inspection, not
  measurement: `BrailleSpinner` holds its own `useState`, so the interval
  re-renders a self-contained leaf `<span>` — it cannot re-render its parent.
  (It stays formally unmeasured: mounting it needs `agentStatus === "working"`,
  and no write command sets agent status.)

## A switch during startup waited on the write lock (measured 2026-10-17)

**Symptom.** For the first minutes after a restart the person couldn't
switch stream or thread; the window's priority lane didn't help.

**Method.** A copy of the live database (`sqlite3 .backup`, 1.3 GB, 206 k
`page_ref` rows) under a debug `oxplow-daemon` with the page-ref repair and
the search assets forced to rebuild, and a probe calling `switch_stream`
and `list_streams` once a second. Reads (`list_streams`,
`get_thread_state`, `query_sql`, `list_extensions`) stayed at a few ms the
whole time at 100–130% CPU. **`switch_stream` — a write — took up to 4.2 s**
(the first run, before any change) while the startup work ran.

**The wait.** A write waits for SQLite's one write lock. Its holders
during startup are the snapshot take, the page-ref repair's batches, asset
rebuilds and the event pump's consumers, each holding it for 0.3–1.2 s (a
debug build); behind them queue dozens more writers, and SQLite's busy wait
isn't a queue: a waiter wins the lock when its poll happens to land after a
release, so a switch lost to writers that arrived after it, one hold after
another. Every queued writer also held one of the pool's 8 connection
slots, so a request that needed a slot queued behind them. It isn't CPU
(reads were fast), a generation pin or an asset lock. Found with a log of
slow writes (`slow database write`, with the caller's file and line, the
time it waited for the lock and the time it held it, and the commit's
share of that; either past 250 ms).
A caller whose one line serves many things names what it wrote:
`Database::transaction_labeled(label, …)` logs `caller=file:line (label)`;
the search index's restate says `(search kind <kind>)`.

**Fix.** `Database` knows which work a person waits on:
`oxplow_db::interactive(…)` scopes a request (the daemon's `/ipc` handler
wraps every call). In that scope a write transaction is counted from the
moment it asks, and every background writer waits for the count to reach
zero before it takes the lock (at most 1.5 s, so a steady stream of
interactive writes can't starve it). Background work also takes one of
`pool − 2` slots before the gate, so two connections are always the
person's. Any write a request makes counts, whichever API it goes through
(the busy handler counts a request's call as it starts to wait for the
lock); a background writer yields, then waits up to 30 s, so it is never
refused for it. Opening the database also retries a locked file (the
instance being replaced, still winding down; this was the cause of
`a_restart_replays_an_idempotent_job_that_was_running` failing with
"database is locked" in a full run: its second `Database::open` met the
first instance's writers). `switch_stream` is interactive; it now waits at most for the one holder that has the lock
(0.5–0.7 s in the same debug repro, from 2.4–4.2 s). A background writer
that holds the lock longer than a second still delays a switch by what is
left of its hold; the repair already writes in batches
(`page_ref_backfill`), the snapshot take is one transaction by design.
Pinned by `an_interactive_write_goes_ahead_of_queued_background_writes`
(a 700 ms holder and twenty queued writers: the interactive one waited
2.9–4.0 s without the yield, under 1.3 s with it).

## The window's stall detector reports only a window that was drawing (2026-10-17)

WKWebView has no long-task observer, so `logger.ts` detects a frozen main
thread by timer drift: a tick every second, and a `main thread stalled`
WARN when one arrives a second or more late. macOS throttles a covered or
background window's timers to about one every 2 s and still reports its
document visible, so every tick of such a window looked like a ~1000 ms
stall: 7,417 WARNs on 2026-10-16, one every ~4 s for hours, each with a
`blockedMs` of 1001–1194. The detector now also asks whether the window was
drawing (`framesRanSince`: a `requestAnimationFrame` frame ran no earlier
than a tick before the previous tick); the browser runs no frame callbacks
for a window it isn't drawing, while a real block starts after frames were
running. A hidden document (`visibilitychange`) is still discounted. At
most one tick right after a window is covered can still report.

It came back (4,132 WARNs on 2026-12-05, one every ~4 s, `blockedMs`
1000–1170, mostly on an agent tab with no agent turn running): macOS also
runs a *visible* window's timers late when the app isn't frontmost, and
that window still draws. A blocked thread runs no frames, so a stall now
also needs the longest wait between frames over the gap
(`longestFrameGapMs`, logged with the WARN) to reach the threshold; a late
timer while frames kept running is not one.

## A worktree's files as a live dataset (measured 2026-10-18)

`v_file` (on the local filesystem) reads a stream's worktree on every query: the VCS
status, the filtered walk, and the rows into a temp table. On this repo
(2,321 files kept by the filter): status ~28 ms, walk ~40 ms, temp table
~2 ms — about 70 ms a query, and the walk grows with the tree. Listing one
folder (what the old `list_workspace_entries` IPC did) costs the status and one
`read_dir`, about 30 ms. So a query that names one folder (`WHERE parent =
…`) reads that folder alone (`live_datasets::pushdown`, semantic-layer.md
"Live datasets"): the status and one `read_dir`, as the IPC. The Project
panel, Quick Open's file index and the Directory page can then read the
dataset; the whole-tree walk is left to the queries that need the tree.
`v_file` fills `size` and `modified_at` only for a one-folder listing (one
`stat` per file, 16 at a time, at most 1000 files); the whole-tree walk
leaves them NULL so Quick Open and the link index pay nothing for them.

### An edit outside oxplow reaches the Uncommitted panel at once (2026-11-01)

The panel read `v_change_file`, restated only on a ref or index move or
after a snapshot take: a take waits for a quiet worktree (3 s) and then
queues behind the pump's other consumers, which measured 25-30 s on a
throwaway clone. Not reproduced in the real app here (no display);
the fix removes the wait rather than tuning it: the stream's file watcher
(250 ms debounce) now tells the working-files listener on each event, and
queued moves are listed once per stream
(`an_edit_on_disk_tells_the_working_files_listener`). Expected delay:
the debounce plus one git status of the worktree. A busy worktree (a
build writing tracked files) now relists about once per debounce window,
not per event.

### The Measure data page reads recent captures first (measured 2026-11-01)

`slow page re-run page=oxplow/measure-data loaders=facts took_ms=646..849`.
Measured on this repo's live database with the bundled SQLite (3.51;
the system `sqlite3` CLI plans differently, so do not time with it), for
`oxplow.tokens` (138,000 facts, 153,000 `v_fact` rows, 130,000 captures):

| the facts loader's query | time |
|---|---|
| `measure_key = K ORDER BY id DESC LIMIT 500` | 790-940 ms |
| the same with the page's default 30-day `captured_at >= …` | 660-690 ms |
| the same with a 4-day `captured_at` bound | 170 ms |
| `capture_id >= (a bound 9,000 captures back)` | 58-66 ms |

The plan was already right (`SEARCH ch/ph USING INDEX … (measure_id=?)`;
reordering the chain joins gave nothing). The cost is reading every fact
of the measure in range through five joins to throw all but 500 away: a
`captured_at` bound is tested after the joins, while a `capture_id` bound
is a range on `idx_fact_measure_capture`. So the loader now takes the
newest 500 from the last day's captures, then the last week's, then the
whole range, each tier skipped (a constant guard on the earlier tiers'
counts) when a narrower one held 500; newest first is by capture, then
fact id (held facts keep old ids, so a window by capture is exact only
ordered by capture). Pinned by the page's fixture (same rows); the
timings above are not asserted.

Done after: a page that reads `v_fact` re-ran when any measure's facts
landed, since reads were recorded per dataset and only `metric_grid()` reads
named measures. A loader now filters on `measure_key = read_measure(<key>)`
(a SQL function that records the key, `sql_functions.rs`): the run is
invalidated by facts landing for that measure only (`Reads.measure_scoped`;
pinned by `a_run_reading_one_measures_facts_ignores_the_facts_of_others`).
Used by measure-data (and its `measure_branches` loader) and
dimension-data; the metric
data page is not converted. The hidden-tab pause (above) removes the cost of tabs not on screen.

### The Work panel and line stop following every tool call (2026-12-02)

`v_oxplow_thread_tasks` read `v_oxplow_request_link` for its Finished arm,
whose per-request totals (turns, last ended) and join to `v_request` move
with every turn and tool call, so the dataset, the Work line and the Work
panel re-ran on each one (about 520 re-runs each in 3,000 log lines, 1.1 to
1.5 s apiece under load; the read alone is about 120 ms). The arm needs
only `task`, `basis` and the thread, which `request_task` rows carry, so it
reads those and nothing else: the list now changes when tasks do. The
panel's `now` (the thread's latest request state, which does change per
tool call) is its own `latest` loader, so a tool call re-runs `latest` and
the cheap join `work`, not the list.

### Anchored pages re-run for their own files only (2026-12-02)

An explainer with `anchors:` read `v_snapshot` and `v_symbol`, so it re-ran
on every snapshot (128 times in 3,000 log lines while an agent edited
unrelated files). It now reads `v_snapshot_file` as a keyed read at its
anchors' paths and re-runs only when a capture adds a row for one of them
(`Reads.keyed`, `FileKeys`, "Keyed reads" in extensions-page-host.md; pinned
by `a_keyed_read_re_runs_only_for_its_keys`).

### `v_dataset` no longer follows the assets (measured 2026-11-01)

`v_dataset` joined `asset_state` for `computed_at`, `events_to` and
`mode`, which every asset recompute writes, so each page reading it
(data catalog, dataset definition, Dataset data, resource data) re-ran
whenever anything recomputed: Dataset data's `about` loader every 3-5 s
while agents worked, `slow page re-run … loaders=about took_ms=281..1075`
in the daemon log. Now `v_dataset` is the registry alone (v2; the freshness
is in `v_asset`). Pinned by
`the_dataset_catalog_does_not_read_what_the_assets_write`. The view is not
slow itself: on this repo's live database `SELECT count(*) FROM v_dataset`
(165 rows, 75 KB of SQL text) takes about 30 ms in the sqlite3 CLI. The
300-1000 ms a run took was waiting: the same minutes show the 380-935 ms
search restates holding the write lock (see the next entry), and a run
queues behind it.

### A start loaded the extension catalog once per extension it turned on (measured 2026-12-09)

CI's Rust tests went from ~1200–1600 s to 4600 s (`oxplow-app` lib) and its
browser suite from 7–12 to 17–23 min; a Mac showed it too
(`indexer::tests::*` 0.8 s → 4.4 s each). A local bisect named the change
that wrote each switch `enabled_when` turns on in a write of its own: each
write changes the switches the catalog's load is keyed by, so the next
read (the settings registry of the next write) loaded every extension
again and checked its language packs, compiling their tree-sitter symbol
queries (seconds in a debug build). Every `Services::in_memory` turns the
OS packs on, so every test paid it. Now one write switches them all and
one `deploy_together` deploys those from a source
(`the_switches_a_start_writes_load_the_catalog_once`), and a compiled
symbol query is kept per language fingerprint for the process
(`a_language_built_again_reuses_its_compiled_symbol_query`). The indexer
tests are 1.3 s each again; the rest of the gap to 0.8 s was not chased.

### No commit checkpoints the WAL; the slow-write log splits out the commit (measured 2026-12-08)

With the recompute fixed, the live log still showed small writes holding
the lock without having waited for it: `hook_ingest.rs:270` (one hook's
rows) `held_ms=264..1341`, 26 times in an afternoon, and others like it.
The WAL file was 58 MB against SQLite's automatic checkpoint at 1000
pages (4 MB). That checkpoint runs inside the commit that crosses the
limit, under the write lock, and while a long read keeps it from
finishing, again on every commit after. Now every pooled connection sets
`wal_autocheckpoint = 0`, and a database `Database::open` made runs a
`PRAGMA wal_checkpoint(PASSIVE)` each second on a thread of its own
(`Checkpointer`; it stops when the last handle is dropped). PASSIVE never
waits for a reader or a writer. Pinned by
`a_commit_never_checkpoints_inside_the_write` and
`a_write_is_checkpointed_in_the_background`. The cause is inferred, not
measured: `slow database write` now also says `commit_ms`, the commit's
share of `held_ms`, so the next log says whether commits were the cost.

The file index (`indexer.rs`) wrote up to 500 files in one transaction,
each up to 512 KB of text: one hold was 1.75 s. A chunk is now also at
most 2 MB of text (`write_chunks`; a larger file goes alone).

### A stored dataset's recompute no longer holds the write lock to read (measured 2026-12-07)

After the event pump's other long holders were fixed, the daemon log still
showed `slow database write caller=crates/oxplow-app/src/assets.rs:717
held_ms=1025..1957`, with other writers waiting up to 1.5 s. The
`SqlDatasetMaterializer` ran the dataset's SELECT and the multiset compare
inside the write transaction. Now both run in a read transaction; the write
lock is taken only to replace (or append) rows that changed, and an answer
that didn't move takes none. Pinned by
`a_recompute_with_nothing_to_write_takes_no_write_lock` (a file database).
Not yet re-measured live.

### A search index restate no longer holds the write lock to read (measured 2026-11-01)

The daemon log showed `slow database write caller=crates/oxplow-app/src/kind_search.rs:105
held_ms=380..935` (the 935 ms at startup), with other writers
(`event_pump.rs`) waiting up to 1.1 s behind it. `KindSearchIndex::recompute`
read the whole feed (a kind's view, text and all) and compared it inside
one write transaction, so the lock was held for the read. Now the feed
is read and the diff worked out in a read transaction (no write lock);
the write transaction opens only when the plan has something to write,
re-plans against the stored entries (no feed read) and writes. An index
that is up to date takes no write lock. Pinned by
`a_recompute_takes_the_write_lock_only_to_write_a_change` (a file
database: the in-memory one has one connection, so every read waits).
The figures above are from the log before the change; they were not
re-measured live. Note for tests: background work shares all but two of
the pool's connections, so a *background* writer holding the lock blocks
a background read too; hold the lock as `oxplow_db::interactive`.

### Hidden tabs do not re-run (measured 2026-11-01)

`CenterTabs` keeps every tab body mounted (`display: none`), so a tab
the person left still held an open run, and the daemon re-ran it on
every change to a dataset it read. A background "Agent tokens data" tab
(`measure-data`, loader `facts`) re-ran every ~2 s at 0.8-1.3 s a run
while agents wrote token facts (`slow page re-run` in the daemon log),
and the daemon sat near 97% CPU; a hidden `dataset-data` tab did the
same. Fix: a run with no host on screen is marked stale and not
re-run; it re-runs once when its tab shows (`PageRuns::set_visible`,
pinned by `a_hidden_run_waits_for_its_tab_to_show_and_then_re_runs_once`
and the store's test in `pageRuns.test.ts`). The cost of a tab you do
not look at is now zero. A visible slow page is a separate matter (the
Measure data page, below).

### An async consumer's skipped events are one checkpoint write (measured 2026-11-01)

The daemon log after a restart held 250 `slow database write` lines in 44
seconds; 140 were `event_pump.rs` (the checkpoint write at the end of
`deliver_async`), all pure waits (`waited_ms` 390–2516, `held_ms` 0). Every
async consumer (21) reads every event and wrote its own checkpoint in its
own transaction, also for an event it has no handler for. One event was
21 write-slot requests, and at start-up each queued behind the backfills
that hold the lock (`page_ref_store`, `fact_store` rebuilds, 0.7–1.9 s a
hold). The 32 + 32 lines at `assets.rs:207` / `:821` are one `track` and one
`asset_state` write per asset at start-up, also waits (`held` 0–7 ms).

`run_slot` now moves the checkpoint over a run of events the consumer does
not handle in one write (at the end of the batch, or before a deferral); a
handled event's own checkpoint covers the skipped ones before it. Pinned
by `events_an_async_consumer_skips_move_its_checkpoint_in_one_write`
(ten skipped events: ten writes before, one after). Not changed: the
holders, and the per-asset start-up writes. Live effect is not measured: the
acceptance is under 20 slow writes from these callers in five minutes of an
active session after `run:dev`.

### Boot write holders: the dominated-capture prune (measured 2026-11-01)

After the checkpoint fix, the first minute of a boot still logged
`fact_store.rs prune_dominated_tree_captures` holding the write lock 2.8 s
with four writers queued behind it. Measured on a copy of the live database
(1.96 GB, 131k captures; bundled SQLite): the prune deleted **nothing** (0
captures doomed in every stream), the whole hold was working that out, inside
the write transaction. Its cost was the join from each stream's newest full
capture per producer (~45 of them) to that producer's captures, which had the
stream's index alone: each producer scanned all of the stream's 103k
captures (stream 1: 1.50 s, stream 2: 0.42 s). With an index on
`(stream_id, producer, captured_at)` (a migration) the same read takes
0.22 s / 0.03 s; and the read now runs on a read connection, taking the write
lock only when something is doomed (a capture stays dominated once it is, so
the ids read are still doomed when the write lands). Pinned by
`a_prune_that_finds_nothing_does_not_wait_for_the_write_lock` and
`captures_are_indexed_by_stream_and_producer`. The ~0.2 s that remains is the
per-candidate fact probes (18.5k candidates in stream 1); it holds nothing.

### Boot write holders: a finished scan's findings (measured 2026-11-01)

`finish_scan_with_findings` held the write lock 366 ms at boot: a scan files
up to 7,000 findings (the live database's largest), and each one ran a
prepared-every-time insert, then `replace_source_tx` for its file edge (two
deletes for a source that cannot have edges yet, then an insert). Measured
(debug build, in memory, 5,000 findings): 200 ms. Findings now go through a
cached statement and `page_ref_store::insert_new_sources_tx` (one cached
insert, no deletes): 84 ms. `every_finding_of_a_finished_scan_gets_its_file_edge`
pins that every finding keeps its edge.

### Boot write holders: a snapshot take (measured 2026-11-01)

`record_take` held the write lock 426 ms. Inside it, a take read the whole
tree at its parent (latest row per path over all of the stream's snapshot
rows: 46k rows for 2.7k files on this database, 134 ms for stream 1, 72 ms
for stream 2; bundled SQLite) to hash the tree it was making. The tree is now
read before the lock (`SqliteSnapshotStore::record_take`), and the write
lays the take's rows over it (`overlay`); when another take landed between
the read and the write the tree is read under the lock as before. The
remaining hold is the row inserts, the hash of the tree and the event.
`a_takes_stored_hash_is_the_hash_of_the_tree_it_stored` pins that the stored
hash equals the hash of the tree as stored for the overlaid and the stale
case, with a change, an addition and a deletion.

### The first take of a big project (2026-12-04)

A project's first snapshot is one take of every file (168k rows for
metabase's checkout), which held the write slot for minutes: every other
writer waited out its 5 s busy timeout three times, then failed with
"database is locked" (28 failures in a first open). A take over
`TAKE_BATCH_ROWS` rows now stores in batches and the tree is read outside the
slot (`a_big_take_is_stored_whole`, `a_write_gets_the_slot_between_a_big_takes_batches`).
The same first open ran five sweeps, two at once, each from `prior_rows=0`
and each reading and hashing all 840 MB: a sweep takes the sweep lock, waits
for a take that is storing rows, and starts from the stored rows overlaid with
the staged rows of earlier sweeps. Linked worktrees of the project's own
repository (156k of the 168k files) are left out by the filter
(git-integration.md).

### Boot write holders: the per-asset start-up writes (2026-11-01)

The 32 `assets.rs:207` writes were `track`: one write transaction per asset
at every start to make triggers that already exist (`CREATE TRIGGER IF NOT
EXISTS`), each queued behind the other holders (held 0 ms, waited up to
0.8 s). `track` now reads which tables lack their triggers
(`table_generations::untracked_tx`) and writes only for those: none after the
first start. The 32 `assets.rs:821` writes are the `asset_state` row an
asset records after a recompute; an asset whose inputs, definition and build
are unchanged skips both the recompute and that write (`is_current`), and the
daemon log's 32 were a rebuilt binary (`build_identity` is part of what an
asset is built from), so a dev restart after a rebuild recomputes them all.
Those writes are left as they are: each follows work that changed something.
Pinned by `only_a_table_without_its_triggers_is_untracked`. Live effect is not
measured: the acceptance is five minutes of log after `run:dev` with at most
one hold over 300 ms and no wait over 1 s.

### A search re-index reads on from its watermark (2026-11-01)

Every change to a table behind a searchable kind re-read that kind's whole
feed (every row's version, or for an unversioned kind every row's text) to
find the few rows that differ. `KindSearchIndex::recompute(full)` now reads,
for a core kind whose view has a `seq` column, only the rows past the highest
`seq` it indexed when the inputs saw inserts only; `full` (any UPDATE or
DELETE, the first build, a deploy or vocabulary change) and a fresh process
read whole. `search_turn` declares `seq` (its row
id); the others cannot say that no insert changes or removes an existing row
(see `extensions-events.md`). Pinned by
`an_insert_only_recompute_reads_only_the_new_rows`: three rows, a whole
read of 3; one more, a read of 1; nothing new, a read of 0; a whole read of
4 leaves the same entries. The saving is bounded by the kinds that qualify
and by `full` (a turn's end is an update): this is not measured on the live
database.

### Opening a folder on the Files page (measured 2026-11-01)

Expanding a folder runs the Directory page once for that folder (a lazy
branch), and every open run re-runs on a change. The daemon log showed
`slow page re-run … page=oxplow/files` at 560-900 ms, even
with `loaders=` empty. That list is the loaders whose *rows changed*, not
the ones that ran: a re-run runs every loader its changed dataset
reached and then finds equal rows. Measured on this repo (16 refs, idle
machine):

| part of one folder listing | before | after |
|---|---|---|
| `row` loader: `v_branch_divergence d WHERE d.base = v.scope AND d.head = 'HEAD'` | 444 ms (a `compute_divergence`, merge simulation included, for each of 16 refs) | 0 (read only for a branch comparison, one pair) |
| three libgit2 status scans (conflicted, staged, statuses) | 3 x 30 ms | 30 ms (`oxplow_git::worktree_status`) |
| filter rebuilt by walking every folder for `.gitignore`s | 35-100 ms | about 1 ms (at the time `WorkspaceFilter` read only the rules on the way to what it judged; it now reads no `.gitignore` but `.oxplow/.gitignore`) |

Causes: `d.base = v.scope` compares to a column, so no pair is named and
the dataset ranges over all branches (`LiveSources::branch_pairs`); the
dataset is read whatever the `CASE` later does, so it cost the same with
Show at "all files". The fix is the `range` loader, which names the one
pair (`d.base = :eff_scope`). `v_file` itself was already one `read_dir`
(pinned by a test on the page's own SQL). Rule: a live dataset is read
when the query mentions it; condition it with a param equality, not a
join or a `CASE`.

## Daemon transport: what a loopback HTTP hop costs

Measured for the daemon-backed shell epic ([[]]), from **inside the real
WKWebView** with embedded assets (the packaged path), against a local
`oxplow-daemon`. The comparison that matters is Tauri IPC vs daemon HTTP — *not*
"in-process vs network" — because today's local path is already JSON over
Tauri's IPC bridge, not a function call.

| call | Tauri IPC | daemon HTTP |
|---|---|---|
| `ping` (no work) | p50 ~0 ms, p95 1 ms | p50 4 ms, p95 5 ms |
| `GET /health` (no preflight) | — | p50 3 ms, p95 9 ms |

So **~3–4 ms per call**, and it is *not* CORS preflight: a plain GET with no
custom headers costs the same as a JSON POST, so the floor is the WKWebView
networking-process hop itself. `performance.now()` in this webview quantizes to
~1 ms, so treat these as coarse.

Two things keep that from being alarming, and one that should shape the design:

- The benchmark is **sequential**; a real page load issues its calls
  concurrently, where the per-call latency overlaps rather than sums.
- Terminal keystrokes pay it twice (input + echoed output) — ~8 ms against a
  ~100 ms human inter-keystroke interval.
- **The `/events` WebSocket is already open and does not pay the per-request
  hop.** Running RPC over that socket instead of `POST /ipc/:name` is the
  designated optimization if the HTTP floor ever bites; don't rebuild the
  transport before measuring that it does.

**CSP is load-bearing here.** With embedded assets and the shipped policy, the
webview cannot reach the daemon at all — `fetch` → `TypeError: Load failed`, the
WS constructor throws. Adding `http://127.0.0.1:* ws://127.0.0.1:*` to
`connect-src` makes both work; loopback only, no ATS wrinkle on macOS. In **dev**
the page is served by vite over http, so Tauri never applies the configured CSP
and the restriction is invisible — a dev-mode test of this proves nothing.

## Extension catalog cache (/ P1.13)

`extensions::load_extensions(root)` parses every bundled page file (about
forty embedded YAML documents) plus the project's on each call, and it ran
on every advisory check (each agent tool call and prompt), every
`list_extensions` (IPC) / `oxplow_read` of a page / `oxplow_run_page`, the schema listing and metric
catalog seed. Measured on the dev machine (release-less test build, 20
calls averaged):

| call | per call |
|---|---|
| `load_extensions`, bundled only | ~3.3 ms |
| `load_extensions`, bundled + one project extension with 10 pages | ~3.1 ms |
| `ExtensionCatalog::get`, same root, cache hit | ~62 µs |

The daemon's catalog (`ExtensionCatalog::for_project`) loads the live set
once per generation, from the deployments in the store; the only source it
reads is that of an extension with no deployment (its listing says what a
deploy would ask), and the cache key then holds a stat fingerprint (paths,
sizes, mtimes) of those folders, so an edit to one changes the listing. It
keeps no per-root cache. Source loads
(`load_extensions`, used by `oxplow_validate_extension` and the CLI) parse on
every call. A deploy's hash always reads the bytes it
deploys. A cache entry owns a `CatalogSnapshot`: declarations and the
generation hash. No new performance measurement was run.

## Metric visibility: ancestry in bulk (2026-10-06)

Every boot pegged one thread for 8–12 minutes in
`metric_visibility::resolve`: it asked git about each (absorbing commit,
base commit) pair with its own `graph_descendant_of` walk, and this
repo's captures have ~860 distinct anchors on each side — hundreds of
thousands of walks, under the oracle mutex every other metric reader
waits on. `RevisionGraph::ancestry` now answers the whole cross product
from one parents-first revwalk that ORs each commit's parents' bitsets
of anchors (`vcs/git.rs`), and `GraphOracle` asks the graph once per
resolve. Its answer is the compact `Ancestry` (an index per commit and a
bitset of its ancestors), which the oracle keeps as ONE shared copy —
rebuilt only when a resolve brings an anchor it hasn't seen — and every
`Visibility` holds by `Arc`. As a map of sha pairs it was ~1.16 M entries
(~200 MB) copied into each read. Measured on this repo, debug build:
1,079 anchors over 2,158 commits in 50 ms, 143 KB of bitsets (the pair
map took 1.2 s, mostly allocating it). Don't go back to per-pair
questions or pair maps; the cross product is not "tiny by construction",
and at 50 ms it isn't worth persisting.

## Request evidence after the cube, through the shared engine (2026-10-06)

Right after boot the daemon went from ~150 MB to 1.7–2.2 GB: the
evidence asset's first build raced the cube's backfill, so every
per-path delta missed the cube (`cube_series` serves only when the
watermark covers every capture) and folded the measure's whole history —
on a per-call `MetricEngine` whose fold memo was always empty. Evidence
now reads the cube asset as its input (it recomputes after the cube,
never while it's pending; `assets.rs`), and `CollectionService` uses the
app's one engine. A spec with `min_value`/`max_value` still can't be
cube-served; it folds once per capture token, shared.

## Deltas recompute only what moved (2026-10-06)

Token counts land as captures every ~18 s, and each one, through the cube,
recomputed every live span's delta for every spec. `CollectionService`
now memoizes each (request, spec) delta on what it's computed from: the
spec, the request's span, start/end snapshots, stream and changed files,
its own captures, and the capture token of its source measure's
producers. A token capture moves only the token specs' inputs; the rest
reuse their row. A formula spec (no source measure) always recomputes.
Together with the per-measure memo (producers, slice keys,
representatives; `.context/metrics.md`) and the cube skipping measures
with nothing new, a burst of token writes costs a few indexed lookups per
spec rather than history scans.

## Assets skip their boot rebuild (2026-10-06)

Every asset rebuilt at boot because which tables changed was known only
in memory. Tables an asset reads or writes now carry triggers bumping a
per-table generation (`table_generation`), and an asset whose recorded
`built_from` still matches skips its first build. The trigger's cost,
measured with the sqlite3 CLI: 200k single-statement inserts into a bare
two-column table took 86 ms with it against 41 ms without — about 0.2 µs
a row, proportionally less on real tables with indexes.

## The dev loop: build and test time (2026-10-01)

Measured on the 14-core dev Mac (under background load ~11, so expect
±30% run to run), for a one-line body edit in `oxplow-app`:

| Step | Before | After |
|---|---|---|
| Coverage-instrumented test build (`cargo cov`'s compile) | 16–18 s | same |
| Rust test execution (nextest, every test its own process) | 47–75 s | 22–31 s |
| Coverage report (`cargo llvm-cov report`) | ~5 s | same |
| Desktop tests (`test:junit`) / typecheck | ~15 s / <1 s | same |
| Clippy (`lint:collect`, its own target dir) | ~23 s after the run | overlapped with it |

**What the time was.** Rust test execution was throughput-bound, not
latency-bound: ~1,045 test-seconds over 14 cores. ~2,000 tests each built
a fresh database, and `Database::in_memory()` ran 128 migrations plus the
core dataset compile — **~330 ms per test**, in its own process under
nextest, so no in-process cache could help. Now it restores a migrated
template from `<temp>/oxplow-db-templates/<build+date>.sqlite`
(`database::load_migrated`: keyed by the test executable's path, size
and mtime and today's date, written once per build — migrated in memory,
then copied out with SQLite's backup API, since a migration's
journal-mode switch is refused on a file inside its transaction — and
restored with `Connection::restore`; templates older than a day are
pruned). Test-seconds fell to ~320; `oxplow-app`'s median test went
0.36 s → 0.05 s. And two `daemon_supervisor` tests took 30 s about half
the time, setting the suite's floor: a real bug — `stop` asked `getpgid`
of a daemon leader that could already be a zombie (macOS then fails it),
so the SIGKILL spared a child still holding stdout. The supervisor now
puts the daemon in its own process group itself and signals `-pid`
(`signal_group`).

**What it isn't** (measured; don't redo): the **linker** (0.8 s of a
14 s `oxplow-app` test-lib build — lld/mold won't help); **incremental
compilation** (works: a body, private-fn or pub-fn edit recompiles
`oxplow-app`'s test lib in ~5 s alone; inside the workspace build its two
units take 6–10 s each in parallel, then dependents ~6 s each — an edit
that adds public API rebuilds rpc/mcp/tauri-ipc too); coverage
instrumentation (its build costs about the same as the plain one);
**splitting `oxplow-app`** (not worth it at these numbers);
**Cranelift / `-Z threads`** (nightly only, and the coverage build needs
LLVM anyway). `cargo cov` clears old `.profraw` files at start; only
`--no-report` runs leave them behind.

**Run lint alongside tests.** `lint:collect` and `test:collect` use
different target dirs, and clippy mostly waits on one crate, so running
them together cut a close from ~174 s to ~115 s:
`(bun run lint:collect >/dev/null 2>&1 & bun run test:collect; wait)` —
still one foreground command, so collection sees both. Read
`target/clippy.json` (or rerun plain clippy) when it fails.

## What a test boot costs (2026-11-06)

A full `test:fast` on 14 cores: 1,068 s (470 s build, 598 s tests), with as much
system time as user time (3,130 s against 3,101 s). 1,132 tests of 4,422 take
3 s or more and hold 6,065 of the 7,672 test-seconds. Alone, the same tests take
under a second. So look at what every boot shares, not at the slowest tests.

**An untracked `node_modules` in a shipped extension's folder** was the largest
cost: each boot wrote its 67 MB to the test's store. It is refused now
(`extensions-deploy.md`). 13 `ref_resolver` boots:

| | with it | without |
|---|---|---|
| `-j1` | 7.9 s, sys 3.2 s | 5.5 s, sys 1.1 s |
| `-j4` | 3.0 s, sys 5.2 s | 1.8 s, sys 1.5 s |
| `-j13` | 4.0 s, sys 33.6 s | 1.1 s, sys 7.4 s |

The 140 loader tests (`extension::extensions::tests`): 42 s to 9.9 s. CI never
had the folder (it is gitignored), so CI's times don't show this.

**Line numbers read per item** were most of what remained.
`needed_permissions`, `descriptors::describe` and `decl_line` each rescanned the
manifest for each item it declares, to say where that item is written. They read
each block once now (`manifest_v2::ManifestLines`, `decl_lines`). The other
callers look up once per block, so they keep the plain scans. Measured with
`cargo run -q -p oxplow-app --example profile_boot` (a debug build, as the tests):

| | before | after |
|---|---|---|
| `load_extensions` | 265 ms | 65 ms |
| `Services::in_memory`, median | 337 ms | 134 ms |
| `Services::in_memory`, first in a process | 485 ms | 249 ms |

The first one is what a nextest test pays: it also reads and hashes the shipped
folders (about 65 ms). `shipped_hash` by itself is 4 ms, so caching it isn't worth
it. The store copy is about 27 ms.

**A crowded temp folder.** The fake language server ran `python3 -c`, which puts
the working directory on `sys.path`, and its tests run in the machine's temp
folder: with 236,000 entries there (12 s to list, most from other projects),
each `import json` listed it, and each test took 17 to 24 s against 0.2 s alone. It
runs with `-I` now, and `test:fast` gives tests a temp folder of their own
(`scripts/test-tmpdir.sh`). So look at `$TMPDIR` when a test that starts a program
is slow only in a full run.

**Other choices, measured.** `oxplow-sdk`'s tests of every example run one test
per example (`tests/every_example.rs`, made at run time): two series of 33 s each
are 19 tests in 11 s. A lock-wait test sets its wait (`Database::with_lock_wait`)
instead of outlasting the real 5 s. The target sweep's cap is above a worktree's
working set (`scripts/sweep-target.sh`), or a run rebuilds the dependencies.
`oxplow-app` at `-j14` against `-j8`: 97 s against 105 s, system time 520 s against
210 s. So `test-threads` stays at the default; on a machine doing other work, `-j8`
costs little.

**A rebuild after an edit** is short when the incremental caches are there. One
edit in `oxplow-app`, warm: its test binary 11 to 19 s, the whole workspace about
30 s, `cargo check` 3.5 s. A cold one is 200 s, so a slow rebuild usually means the
cache is gone: a merge, or a sweep (`scripts/sweep-target.sh`, which once kept too few
of them). To measure this, make a real edit on a warm tree. A first build of a kind
after a merge says nothing about an edit, and that misled this doc's author once.

**A cold CI build** compiled 25 of our crates twice, for the sidecars and again for
the app: `schemars` as a build-time dependency had different features in each, which
`cargo-hakari` left alone at `unify-target-host = "none"`. To see why a selection
rebuilds: `RUSTC_BOOTSTRAP=1 cargo build --unit-graph -Z unstable-options` lists each
unit's features and builds nothing. Linking isn't worth looking at: 0.8 s for
`oxplow-app`'s 375 MB test binary.

**Ruled out:** a test fixture without `oxplow-bundled` saves nothing (0.67 s
against 0.64 s a boot: the cost is core and foundation). Caching parsed shipped
extensions per process is unsound: `Extension.path` is that project's store
folder. Hard-linking the store copy from the checkout would make the checkout
read-only, since a deployment's files are chmodded. Hard-linking it from one shared
copy is slower: `oxplow-app`'s tests 97 s to 142 s, system time 520 s to 1,110 s, as
linking and unlinking the same files contend harder than writing small ones. A folder
symlink is refused (`extensions.rs`). Tests leave about 100 folders per run; the daily
clean of `scripts/test-tmpdir.sh` takes them, so they aren't worth chasing.

**A dropped `Database` frees its threads.** r2d2 gives each pool three
`r2d2-worker` threads, and they run the jobs already scheduled before they exit.
With an idle timeout or a lifetime set, that includes the reaper, which runs
every 30 s, so the threads lived up to 30 s after the pool was dropped. An
in-memory database is its one connection, so its pool has neither
(`Database::memory`): closing that connection would lose the data. `Services`
itself is freed when a test's runtime ends.

## Core's vocabulary is built once per process (2026-10-07)

Building a test's `Services` had crept back to ~0.3 s, and `oxplow-app`'s
median test to 0.37 s. A `sample` of repeated builds put most of it in
`VocabularyHandle::core()`: every store that validates events took its
own handle, and each one compiled every core event type's JSON schema
(`EventSchemaRegistry::core()`) again — four-plus times per `Services`,
more than loading the bundled extension. Core's vocabulary can't differ
within a process, so `VocabularyHandle::core()` now shares one
`LazyLock<Arc<Vocabulary>>` (a swap still replaces only that handle's).
`oxplow-app`'s suite went from 1,265 to 622 test-seconds (91 s → 46 s
wall, median test 0.37 s → 0.13 s) on the same loaded machine; daemon
boot gains the same.

What's left in a fixture, measured: the bundled extension's load
(`ExtensionCatalog::get`, about twice one vocabulary build) — parsed once
per `Services`, and nextest runs each test in its own process, so a
process-wide cache wouldn't help tests. Optimizing bundled SQLite
(`opt-level = 3` for `libsqlite3-sys`) changed nothing measurable
(`oxplow-db`: 9.2 s vs 9.0 s); a test process's own start is ~15 ms.

## Fact dictionaries (V38, 2026-10-08)

Facts store their subject, path and dims as ids into `fact_subject` /
`fact_path` / `fact_dims` (see [metrics.md](./metrics.md)). Measured with
`cube_equivalence` on copies of the live database (2.58 GB, 6.3 M facts),
release build, against `main` on an identical copy:

| | before | after |
|---|---|---|
| fact table + its indexes | 1.83 GB | 0.52 GB |
| whole database, vacuumed | 2.58 GB | 1.16 GB |
| fact-served reads (72 specs) | 24.8 s | 24.8 s |
| cube reads | 4.9 s | 4.9 s |
| full cube build from empty | 69 s | 77 s |

The migration itself took ~100 s on that copy. The first version resolved
the text with per-row scalar subqueries in the SELECT list: reads went
**+26%** (25.5 s → 32.2 s), because a read returns the same subjects
across many rows. Resolving ids once per read in Rust (`FactText`)
brought reads back to par; don't reintroduce per-row lookups.

## Change-only complete scans (V39, 2026-10-08)

A complete-scope capture stores only what changed since its producer's
previous scan and holds the rest (`fact_chain`, see
[metrics.md](./metrics.md)). The live history rewritten into chains,
measured with `cube_equivalence` against `main` on identical copies of
the live database (1.30 GB, 6.3 M facts), two runs each:

| | main | chains |
|---|---|---|
| fact rows | 6.27 M | 3.29 M |
| fact table + its indexes | 529 MB | ~280 MB |
| whole database, vacuumed | 1.30 GB | 0.91 GB |
| fact-served reads (72 specs) | 22.7 / 23.9 s | 24.2 / 21.3 s |
| `oxplow.duplicate_lines` fact read | 5.6 s | 5.0 s |
| full cube build from empty | 67 / 71 s | 78 / 76 s |

`v_fact` returned every row of every complete-scope measure identically
before and after the rewrite (order-free digest). The full build pays a
few seconds for the chained captures' per-fact join; incremental builds
fold only new captures.

Two planner traps on the chain join, both pinned in `fact_chain.rs` and
`fact.sql`: without CROSS JOINs the planner (no stats for an empty
`fact_chain`) drove from every fact and scanned the stream's later
captures for each — a `v_fact` digest that takes 11 s ran past ten
minutes; and with `f.capture_id BETWEEN ch.from_capture_id AND
ch.capture_id` it used only the lower bound, scanning every later fact of
the measure. Spell the bounds out as `>=` / `<=`.

## Per-path holds (V43, 2026-10-08)

A code gauge's scan holds each rescanned file's unchanged facts, a moved
function a line move (`fact_path_hold`, `fact_line`, see
[metrics.md](./metrics.md)). The live history rewritten into holds,
measured against `main` on identical copies of the live database:

| | main | holds |
|---|---|---|
| fact rows | 3.47 M | 1.17 M |
| per-path fact rows | 2.64 M | 0.34 M (+1.21 M `fact_line`, +50 k holds) |
| fact tables + their indexes | 301 MB | 132 MB |
| whole database, vacuumed | 1.09 GB | 0.78 GB |
| fact-served reads (72 specs) | 24.0 s | 24.7 s |
| full cube build from empty | 79.7 s | 79.5 s |

`v_fact`'s per-path rows (lines included), `v_tree_fact` and `v_function`
read identically before and after the rewrite, and all 72 series are
identical.

**Name the index on a held read.** Inside the whole read (three UNION ALL
branches and an ORDER BY) the planner read a hold's facts through
`idx_fact_measure_capture` — every fact of the measure in the hold's
capture range — instead of `idx_fact_measure_path`, which seeks the one
file: the per-path history read went 2 s → 21 s and the fact-served specs
24 s → 174 s, while the same join counted alone chose right. The chain
and hold joins name their index (`INDEXED BY`), in `fact_chain.rs` and
both datasets.

## Related

- [metrics.md](./metrics.md) — the metric substrate itself: the cube, its two
  counters (`epoch` fences writers, `version` invalidates the read cache), the
  event-scoping and debounce stack, and the retention/compaction knobs.
- [data-model.md](./data-model.md) — the DB pool and `spawn_blocking` cap.

## Change events reach the webview in bursts

A burst of commits is one re-read in the UI: every reader of change events
goes through `coalesce` (`apps/desktop/src/viz/rerun.ts`, 100 ms after
the last event) — `useRerunOnChange`, the record title cache
(`refTitleCache.ts`, which also re-reads once after an in-flight read
that missed a change) and `useChange`. A new reader of events adopts it
rather than re-reading per event. Writers help from their side by
committing a unit of work once (a duplicate scan stores its findings in
one transaction). **The boot page-ref repair** (`page_ref_backfill.rs`,
run once per projection-code hash and schema version — it used to be
once per build, ~59 s of a thread at every restart after a dev rebuild)
restates every task, note and finding slice: it writes them in
batches of 1000 through `SqlitePageRefStore::replace_sources`, one
transaction each, and writes only a source whose stored edges differ (a
run after a comment edit to a projection file once rewrote all 222,884
findings' edges: 42 s with the database's writes held in ~400 ms
chunks). Written one commit per row, it once sent ~250k change
events at boot (a quarter of a million piled-up findings): the events
socket lagged, the UI re-read for a minute and terminal input timed out.

## What running scripts in workers costs (measured 2026-10-09)

Every Starlark and jaq run is its own `oxplow-script-worker` process
([collection.md](./collection.md) "Containing scripts"). Measured with
`crates/oxplow-script/tests/it/worker_cost.rs` (ignored by default; `bun run
test:fast -p oxplow-script --run-ignored only --no-capture worker_cost`),
debug build, Apple silicon:

| What | Cost |
|---|---|
| A cold trivial run (spawn, run, exit), median of 20 | 34 ms wall, 2 ms worker CPU |
| The whole-workspace lcov parse (6 MB, 100k lines), bundled parser | 2.3 s |
| Shipping a 120-file / 663 KB tree to a fact collector | ~8 ms |
| Each built-in fact metric over that tree | 2–11 MB peak; 17 ms–1.3 s CPU |
| `oxplow.duplicate_lines` over that (duplicate-dense) tree | 527 MB peak, 11 s CPU |
| `oxplow.duplicate_lines` over this repo's 1159 source files (14 MB) | 67 MB peak, 17 s CPU, 23,050 facts |

**Decided: spawn per run, no warm workers.** The rule set beforehand
(script-containment plan): reuse workers only if a cold start plus tree
shipping costs over 100 ms, or over 10% of a realistic collector's run.
It's ~42 ms, and a fact collector over a real tree runs for hundreds of
milliseconds to seconds. A command script pays the ~34 ms start inside
its bus transaction; if that lock time ever shows, a warm worker for
command scripts is the lever (a worker is still killed on any overrun).

**The 512 MB default cap holds for real trees**, with one known way to
reach it: `duplicate_blocks` reports every *pair* of copies, so a block
with k copies yields k(k−1)/2 pairs and facts for both sides of each.
The generated corpus (shared blocks spliced into a fifth of its files)
needs 527 MB; this repo needs 67. A heavily copy-pasted repo can hit the
cap, and `duplicate_lines` then fails with "ran out of memory" rather
than taking the app's memory with it.

## Serving a tree on demand isn't worth it (measured 2026-10-14)

A collector that declares `tree.read` gets the snapshot's whole file map,
read once on the host (`MetricsService::build_full_file_map`, cached for
the last snapshot) and shipped to each worker as one JSON line. Whether
to serve it lazily instead (a worker asking for files as it needs them)
was measured first: `worker_cost.rs` `tree_cost` (ignored; `bun run
test:fast -p oxplow-script [--cargo-profile release] --run-ignored only
--no-capture -E 'test(/tree_cost/)'`) runs the 16 oxplow-foundation
code-metric scripts over this repo's text files, once and six times over:

| Tree | Build | Host read | Ship + parse, 16 runs | The metrics' own work |
|---|---|---|---|---|
| repo, 2,067 files / 20 MB | debug | 0.3 s | 8.2 s | 157 s wall, 148 s CPU |
| repo, 2,067 files / 20 MB | release | 0.4 s | 1.5 s | 75 s wall, 41 s CPU |
| repo ×6, 12,402 files / 122 MB | release | 0.6 s | 9.5 s | 210 s wall, 168 s CPU |

(The ×6 tree in a debug build runs past the 120 s default timeout per
script.) Shipping and parsing the tree is 2–5% of a sweep and reading it
on the host under 1%, so neither a lazy protocol nor a bigger host cache
pays for itself. **Decided: the tree stays shipped whole.** The cost is
the scripts: each of the 16 walks every file it globs and parses it
again (`ast_query`, `code_metrics`, `markers` per file per script), so
a file was parsed by tree-sitter once per script that reads its
language.

**The 75 s wall vs 41 s CPU gap was contention, not the pipeline.**
`cpu_ms` is the worker's own `getrusage`; wall time also counts every
moment the worker (or the host thread feeding it) waited for a core. The
75 s sweep was measured while other builds and test runs shared the
machine. Re-measured on an idle machine the same sweep is 28.6 s wall for
27.7 s of worker CPU (the other 3%: spawn, shipping the tree, the
facts); with 28 busy loops on the 14 cores the 120-file sweep goes from
3.1 s CPU / 3.6 s wall to 3.3 s CPU / 10.3 s wall. So output
serialization and fact transfer, the earlier suspects, cost nothing
visible; ranking the scripts' worker CPU (`tree_cost` prints the top
eight) puts the time in tree-sitter parsing: the four `code_metrics`
scripts at about 2 s each over this repo, the Rust and TypeScript
`ast_query` scripts at 1.4–4.6 s, `duplicate_lines` at 3.4–3.9 s.
(Attributed by script CPU, not with samply: the parse is inside one
builtin call per file, so a per-script ranking already names it.)

**Parse results are shared across a sweep.** Workers are one process per
run, so nothing in them can outlive a script; the host does
(`ScriptWorkers`' parse cache, `workers.rs`). `code_metrics`, `markers`
and `ast_query` ask the host for the JSON they would return under a key
of (builtin, language, whatever else the answer depends on, SHA-256 of the
content) — `CallKind::Parse` `get`, and on a miss compute and `put`. An
edited file is a new key; an unchanged one is read, not parsed, by every
later script, sweep and snapshot while the host lives. The cache holds up
to 256 MB of JSON text, dropping the oldest first. In-process runs have no
cache and compute as before. Pinned by
`a_file_is_parsed_once_across_a_sweeps_scripts` (hit and miss counts,
identical facts to a cold worker, an edit re-parses only its file).

| `tree_cost`, release, idle machine | Before | After |
|---|---|---|
| fixture, 120 files | 3,087 ms CPU | 1,401 ms CPU |
| repo, 2,068 files / 20 MB | 28.6 s wall, 27.7 s CPU | 21.6 s wall, 20.7 s CPU |
| repo ×6, 12,408 files / 123 MB | 192.8 s wall, 166.8 s CPU | 43.7 s wall, 40.6 s CPU |

What is left: the first script to read a language pays its parse, and
`ast_query` scripts with different queries over one file (the three Rust
and four TypeScript ones) each parse it again, because the shared
thing is a *result*, which depends on the query, not the syntax tree,
which can't cross a process. `code_metrics` keys on the path too (its ids
and refs contain it), so the ×6 tree's copies still parse once per path
there; `markers` and `ast_query` hit across copies. The next lever is one
parse serving several queries (the host running the queries, or a script
naming all its queries in one call); `duplicate_lines` is its own cost.
`TREE_COST_SKIP_X6=1` skips the ×6 tree for a quick run.

## Duplicate detection on clone-dense trees (measured 2026-10-09)

The detector once paired every member of a clone family with every other,
so a tree dense with duplication held n(n-1)/2 pairs per family, and the
`duplicate_lines` collector turned each into a JSON and a Starlark value
(about 512 MB on a generated dense corpus, against about 67 MB on the real
repo). Each member is now linked to one peer (`.context/code-quality.md`).

Measured on an Apple M4 Max with `crates/oxplow-code-dup/examples/dense_rss.rs`:
`detect_duplicates` over D directories of F files, every file holding the
same 13-line function, then a `serde_json` object per block as the
`duplicate_blocks` builtin builds them. Peak RSS is `/usr/bin/time -l`'s
"maximum resident set size" of a release build, before (the parent
commit, built in a scratch worktree) and after:

| Corpus | Blocks before → after | Peak RSS before → after | Time before → after |
|---|---|---|---|
| 1 × 60 files | 1,770 → 59 | 5.3 MB → 3.4 MB | 7 ms → 8 ms |
| 12 × 60 files | 258,840 → 719 | 314 MB → 5.3 MB | 297 ms → 72 ms |
| 24 × 60 files | 1,036,080 → 1,439 | 1,244 MB → 6.9 MB | 1,542 ms → 131 ms |

The worker-cost sweep's 120-file tree above is that shape: with the fix its
whole 16-metric sweep takes about 7.2 s of worker CPU (7.9 s wall), where
`oxplow.duplicate_lines` alone took 11 s and 527 MB before. (`worker_cost`
prints the sweep's total, not each metric's peak, so the per-metric figure
isn't re-measured here.)

Before, memory grew with the square of the family (the number of blocks
quadrupled when the files doubled); after, with the file count. The same
shape on the real repo's own duplication is unchanged in kind: its families
are small, so the saving there is small.

```sh
cargo build --release -p oxplow-code-dup --example dense_rss
/usr/bin/time -l target/release/examples/dense_rss 12 60
```

## Duplicate detection cache (measured 2026-10-09)

The change-scoped duplicate scan keeps each file's eligible subtrees
("records", 32 bytes each) in memory between scans, keyed by content id
(`.context/code-quality.md`), so an unchanged file is neither read nor
parsed again. The budget, `CACHE_BUDGET_BYTES` in
`crates/oxplow-code-dup/src/cache.rs`, is 32 MB (about a million records)
and is a constant, not a setting, until someone needs one.

How it was sized, with `crates/oxplow-code-dup/examples/cache_size.rs`
(release build, Apple M4 Max, `DupOptions::default()`):

| Tree | Source files | Records | Cache | Cold scan |
|---|---|---|---|---|
| this repo's `crates/` | 548 | 85,655 (156 per file) | 2.6 MB | 2.3 s |
| this repo's `apps/desktop/src` | 589 | 26,858 (46 per file) | 0.8 MB | 0.9 s |

Together about 3.4 MB for 1,137 files, so 32 MB holds roughly ten times
that, around 11,000 source files of this shape: room for a large
monorepo, and small enough to forget about. A repo that doesn't fit isn't
wrong, only slower: the least recently used files are evicted whole and
re-parsed when next scanned. A single file with more than the whole
budget's records is never kept.

A warm scan parses nothing and reads nothing: its time is the pairing
over the records. Each scan's log line (`duplicate scan`) carries
`cache_hits`, `cache_misses` and `elapsed_ms`, so a cold scan after a
restart is visible.

## Reading a big lcov (measured 2026-10-09)

The coverage report collector read a 12 MB `lcov.info` (read after every
`test:collect`) through the bundled jq program: the host split the report
into records, serialized them to JSON, ran the program in a script worker,
and deserialized its answer. Where the time went, on a generated 14.2 MB /
240,000-line report of 603 files (`tests/it/lcov_cost.rs`, Apple M4 Max; the
debug build is what developers run, and the interpreter is ~6x slower
there):

| Stage | Release | Debug |
|---|---|---|
| Split into records (native) | 17 ms | 110 ms |
| Serialize them to JSON (13.9 MB) | 7 ms | 224 ms |
| The jq program, including parsing that JSON | 626 ms (26 ms of it the input) | 4,332 ms (386 ms) |
| Coerce its answer into typed coverage | 5 ms | 24 ms |
| Whole `Collector::run` (worker included) | 733 ms | 5,484 ms |

So the cost was the program: about 100,000 `DA` entries, each split,
`tonumber?`-ed and built into an object by the interpreter. Parsing and
coercion were noise, and nothing was quadratic any more (the earlier
`reduce` fix held).

The fix is a native parser for the bundled `lcov` collector
(`helpers::lcov_coverage`): one linear pass from the text to the typed
`CoverageReport`, in process, with no JSON in between and no worker to
spawn. The jq program stays as the reference, and a test holds the two to
the same reading on a generated report and the edge cases (a repeated
`SF`, a trailing record, junk and short `DA`, the first of each summary
line).

| | Release | Debug |
|---|---|---|
| Before (jq in a worker) | 733 ms | 5,484 ms |
| After (native) | 10 ms | 64 ms |

One behaviour differs at the margins: a `DA` whose line isn't a whole
number (`2.5`, `-1`) is skipped, where the program passed it on and the
typed coercion then failed the whole report.

The XML formats cost memory instead: the element tree and its JSON copy were
about twenty times the report (a 25 MB junit, or a cobertura or jacoco of
about 40,000 lines, ran out of a worker's 512 MB, and three such failures
disable the collector). `junit`, `cobertura` and `jacoco` are native too
(`helpers::junit_tests`, `cobertura_coverage`, `jacoco_coverage`), each held
to its jq program by a test.

## Bulk fact reads leave `detail` out (measured 2026-10-09)

A `fact`'s `detail` is the one large text it can carry (an analysis finding's
message). Every history load (`facts_for_measure`, the stream and live
reads, the held-facts read) selected it and allocated a `String` for each
row that had one, though the paths that fold, filter or bucket facts never
look at it. Bulk reads now select `NULL` in its place
(`FACT_ROW_COLS_SLIM`, the same column list as `FACT_ROW_COLS` from one
macro, so the mapper's positions don't move), and the findings read, the
only reader that shows a message, asks for those of the facts it returns
by id (`SqliteFactStore::fact_details`). The chain write path keeps the
full list: it compares a held fact with a new one by `detail`.

Measured on 100,000 facts of one measure, each carrying a 230-byte message
(the worst case; most facts carry none and read the same before and
after), release build, median of five `facts_for_measure` reads
(`fact_store::tests::fact_read_cost`, ignored):

| | Median read |
|---|---|
| `detail` selected | 144 ms |
| Left out (`NULL`) | 96 ms |

A third of the read, in the case where it can matter; nothing where facts
have no message.

## Threshold counts from the cube (measured 2026-10-09)

The three specs the cube declined (`oxplow.long_functions` and
`oxplow.high_complexity_fns` `min_value` counts, `oxplow.coverage.untested_files`
a `max_value` count) folded per-path state from raw facts on the first read of
each generation — 698, 685 and 544 ms on the 6 M-fact copy. A cube bucket now
also records whether its facts pass each value bound the measure's specs use,
so these are sums over the passing buckets (`.context/metrics.md` "Value bounds
are part of the grain").

On a synthetic per-subject measure (600 captures of 3,000 functions, a tenth
re-measured each capture, release; `metric_cube::tests::threshold_read_cost`,
ignored), one `min_value` count:

| | ms |
|---|---|
| Read from the facts | 227 |
| Cube build (once; incremental after) | 994 |
| Read from the cube | 1 |

The build is the one-time fold every cube-served measure pays at write time,
and a changed bound set re-folds that measure once. Equality with the facts is
held by `threshold_specs_are_cube_served_and_equal_the_facts` (counts and a
sum, min and max bounds, a value on the bound, restated subjects crossing it
both ways) and `a_per_path_max_value_count_is_cube_served_and_equals_the_facts`.

**On real data** (`cube_equivalence` on a `VACUUM INTO` copy of the live
database, 1.37 M facts, 162,275 captures folded in 98.7 s; the live file was
never opened by the harness): **all 72 series identical to the fact oracle**,
72 specs in 27,778 ms from facts → 1,823 ms with the cube, and the three
specs are no longer among the ones the cube declines (5 remain, all
unrelated: `oxplow.coverage.branch_pct`, `repo.eval_usage`,
`repo.focused_tests`, `repo.hardcoded_secrets`, `task.open`):

| spec | From facts | From the cube |
|---|---|---|
| `oxplow.long_functions` | 1,878.9 ms | 7.8 ms |
| `oxplow.high_complexity_fns` | 1,818.7 ms | 7.9 ms |
| `oxplow.coverage.untested_files` | 579.5 ms | 29.0 ms |

## `v_agent_session_status` starts from the open sessions

It used to walk every `agent.status.changed` ever logged and, for each, the
session's events: over 5 s on a real log (2 GB), past `query_sql`'s limit.
Starting from the open sessions and taking each one's newest event takes 18 ms
on the same data. A query plan test holds it (`agent_stores`). The
`slow page loader` log line names a loader of 50 ms or more, and a page's
`spec` run through `oxplow_run_page` times a query in place.

## Shared work joins by ids (measured 2026-11-11)

The task page's Shared work section (`oxplow-bundled`'s
`shared-work-rows`) timed out (`query_sql: timed out after 5s`) on this
repo's database: 52 live requests, 130 live turns, joined to
`v_turn_file` and `v_oxplow_request_link` on their `uri` columns. Each section
alone timed out. The same query joined on `turn_id` / `request_id`
answers at once (735 shared files, 35 shared items). The rule is in
`resources.md` "Join two views by their ids".

When no id exists on one side (a `page_ref`'s `source_uri` to a turn: a
turn's key `trn3` is not its integer `id`), keep the indexed side first.
The task page's `prompted` loader joined `v_page_ref` to `v_agent_turn`
on `t.uri = r.source_uri` with `ORDER BY t.id DESC`; the plan was `SCAN t`
then a `page_ref` probe per turn (all ~4,200 turns, 80–350 ms while
agents wrote), even for a task nothing names. `FROM v_page_ref r CROSS
JOIN v_agent_turn t` makes it `SEARCH page_ref USING INDEX
idx_page_ref_target` first: no turn work when nothing names the task, one
pass over the turns per mention.

## Every page's queries, timed (measured 2026-11-11)

Each SQL loader of oxplow-foundation's and oxplow-bundled's pages, parts
and queries (268), run alone through `oxplow_query_sql` on this repo's
database, earlier loaders it reads inlined as CTEs. A batch of pages run
in parallel through `oxplow_run_page` logged 2–5 s for the metric pages;
alone they are under 50 ms, so time one query at a time. What was slow and
what changed:

| Loader | Before | After | Why |
|---|---|---|---|
| `v_subagent` (thread-sessions) | 3.5–4 s, past 5 s for a whole column | one pass | a subquery per subagent re-read the subagent events (id inside the payload) and scanned every tool call (no index by subagent); now grouped once each (`the_subagent_model_reads_events_and_calls_once`) |
| shared-work-rows, a thread | 2.0 s | 35 ms | items joined `v_oxplow_task` by uri before grouping; group first, title after |
| shared-work-rows, a 225-request task | 2–4 s | 135 ms | the task's files read from the files in; `CROSS JOIN` from its requests out |
| diff-view `row`, a turn / no subject | 1.1–1.6 s | 6–25 ms | next to the turn arm, `rq` walked every turn, each scanning every turn for its request's first; driven from the request id now |
| diff-view `row`, a 24-turn request | 2.1 s | ~0.5 s | the same, and its `turn_end` takes found from its turns |
| branch-status `status`, `marks` | ~160 ms each | 6 ms | the divergence pinned in a join's `ON`, which narrows nothing (semantic-layer.md "Narrowed by the query") |

`v_agent_conversation` (~420 ms: listing opencode's sessions runs
`opencode session list`, a process start, on every read, and its pages
re-read on every turn) keeps each harness's list until a conversation is
bound or for 30 s (`saved_conversations.rs`), and a harness's failure the
same way (a Codex list that timed out after 10 s once held every New
Session open for 10 s); no other live dataset starts a program. Left as they are: the
streams page's `apart` (~170 ms: it compares every branch with the base,
as a per-row head can't narrow it), item-requests on a 225-request task
(~250 ms, a file confidence check per file), task-rows `items` (~150 ms,
every task).

## File watching at scale (measured 2026-11-06)

`cargo run --example profile_watch --release -p oxplow-app -- --root <dir>`
(an existing tree, read-only: the steps that write are skipped) or
`-- --kept N --ignored M` (a generated tree: N kept files, 5 to a directory,
a few nested `.gitignore`s, M ignored files in `node_modules`- and
`target`-like folders at the top level and nested, one `git` commit; removed
at the end). One line per step. It also prints the load average and
`fseventsd`'s CPU and memory around the watching: macOS delivers file events
late, or not at all, while the machine is busy or `fseventsd` is, so read
every number with the load average in mind.

Machine: Apple M4 Max, 14 cores, 36 GB, macOS (Darwin 27.0.0), warm disk
cache, other sessions building and testing at the same time (load average
8–19 during these runs). Code: the watching of `crates/oxplow-fs-watch` with
`Subscription` batches, a filter that reads its rules lazily, and the bounded
latest-stat lookups. Times are one run each, in milliseconds.

| Step | oxplow repo (2.8k files) | metabase (23k files) | 500k kept, 100k ignored | 100k kept, 1M ignored |
|---|---|---|---|---|
| 1 `WorkspaceFilter::for_project` | 0.3 | 3.4 | 0.4 | 3.8 |
| 2 `note_ignore_file` + one judged path | 0.0 + 0.3 | 0.2 + 1.2 | 1.5 + 0.2 | 0.2 + 0.2 |
| 3 walk with `filter.ignore` (the startup sweep) | 16 | 493 | 5,230 | 993 |
| 4 `FsWatcher::watch_workspace` | 2.3 | 4.5 | 7.8 | 3.4 |
| 5 storm: 20,000 files under an ignored folder | skipped | skipped | 0 paths, 0 batches | 0 paths, 0 batches |
| 6 burst: 5,000 kept files, `next_batch` | skipped | skipped | 7,086 paths in 2,797 batches, last batch 6 ms after the last write | 7,197 paths in 1,721 batches, 1.5 ms |
| 6 burst, `next_batch_after(250ms)` | skipped | skipped | 5,006 paths in 2 batches, 36 ms | 5,001 paths in 2 batches, 11 ms |
| 6 rescans | – | – | 0 | 0 |
| 7 one write to its batch: min / median / max (20 writes, 500 ms apart) | skipped | skipped | 10.5 / 11.4 / 11.5 (0 missed) | 10.7 / 11.1 / 11.6 (0 missed) |
| 8 `latest_stat_per_path` (10 history rows per path) | 3.3 (2.8k rows) | 36 (23k) | 634 (505k of 5.05M stored) | 136 (105k of 1.05M) |
| 8 `latest_stat_for_paths`, 10 paths | 0.1 | 0.2 | 0.3 | 0.3 |
| 8 `latest_stat_under`, one folder of about 1,000 files | 6.9 (1,213 files) | 6.0 (931) | 6.8 (1,000) | 6.5 (1,000) |
| 9 `Trees::diff(HEAD, Working)`, cold, then warm | 85, then 77–83 (12 changed) | 3,853, then 1,783–1,888 (8 changed) | 82,090, then 73,981 and 24,909 (5,001 changed, after one edit) | 6,152, then 5,877 and 5,067 (5,001 changed) |
| Load average at start / end | 8.6 / 8.6 | 8.3 / 8.6 | 9.5 / 8.0 | 13.7 / 12.5 |
| `fseventsd` CPU, RSS before / after the watch started / at the end | 0.4% 6 MB / 0.2% 6 MB / 0.0% 6 MB | 0.0% 4 MB / 0.1% 5 MB / 0.4% 6 MB | 18.8% 6 MB / 0.1% 6 MB / 0.0% 5 MB | 44.4% 7 MB / 0.1% 7 MB / 0.8% 6 MB |

What the numbers say:

- **Watching is cheap now.** Starting a watch takes 2–8 ms at every size
  (before the change it took 7.5 s on any tree, 2–69 s on a big one: each
  `watch` restarted the FSEvents stream). `fseventsd` stays at 4–7 MB; the
  44% before the last run is its own work on the tree the harness had just
  written, and it is back to 0.1% once the watch is up.
- **An ignored folder costs nothing.** 20,000 writes under an ignored folder
  reach no subscriber, with 1,000,000 ignored files in the tree.
- **A burst is a few batches, never a lost one.** 5,000 kept files arrive as
  5,000–5,006 paths in 2 batches through `next_batch_after(250ms)` and no
  rescans. Read at once (`next_batch`) the same burst is 1,700–2,800 small
  batches: use the window for anything but the snapshot singleton.
- **One write is heard in about 11 ms** and every one of 20 was heard, so a
  fixed 300 ms wait before a snapshot is far longer than the watch needs on a
  quiet machine. Under load an earlier build of this harness saw medians of
  0.7–3.3 s and missed writes; that was the stalled event stream, not the
  code. Do not shorten any wait from this table without measuring under load.
- **The walk follows the kept file count**, not the ignored one (100k kept
  with 1M ignored: 1 s; 500k kept: 5.2 s).
- **The costs left are `Trees::diff` and a full `latest_stat_per_path`.** A
  working-files relist at 500k kept files takes 25–82 s (it lists, hashes and
  counts lines of every changed file; the burst left 5,001 changed). The
  stats read of the whole stream takes 0.6 s at 5M rows; the two bounded
  lookups take 0.3 ms for 10 paths and 6–7 ms for a folder of 1,000 files at
  every size, so a snapshot take that asks for what changed stops depending on
  history.
- Not measured: x86, Linux and Windows watchers, and a machine with nothing
  else running (the load average above was 8 or more throughout).

### The working-files relist from the status (measured 2026-11-06)

`Trees::diff(HEAD, Working)` lists, hashes and counts every file of both
trees. `Trees::diff_from_status` is given what `vcs.status` just said and looks
at those paths alone. The example times three things in a row, three times each
(cold, then warm), for the tree as the burst left it (5,001 changed files in a
generated tree), and in a generated tree again after one edit only:
`Trees::diff`, `vcs.status` alone, and `diff_from_status` (the status it was
given is not counted in its time: add the `vcs.status` row for a relist).
`from` is the head's id, as the caller passes it (`HEAD` as a name falls back to
the whole diff, which the first try of this showed).

| | metabase (8 changed, as it is) | 500k kept, 5,001 changed | 500k kept, one edit | 100k kept (1M ignored), 5,001 changed | 100k kept, one edit | Linux, 100k kept, 5,001 changed | Linux, one edit |
|---|---|---|---|---|---|---|---|
| `Trees::diff`, ms (cold, warm, warm) | 4,113, 1,785, 1,819 | 89,831, 88,631, 26,277 | 23,328, 31,851, 44,264 | 23,175, 16,806, 11,439 | 10,337, 9,893, 5,150 | 1,548, 1,216, 1,208 | 1,445, 1,350, 1,498 |
| `vcs.status` alone, ms (re-measured after the double-scan fix below; first try: 1,488, 18,677, 27,782, 6,972, 2,282, 604, 929 ms cold) | 1,054, 1,239, 1,236 | 7,076, 7,150, 7,035 | 8,315, 8,508, 8,534 | 799, 822, 744 | 700, 784, 790 | 349, 296, 260 | 283, 264, 272 |
| `diff_from_status`, ms | 21.6, 22.5, 20.3 | 24,207, 29,177, 54,315 | 4.1, 2.8, 32.5 | 14,523, 10,615, 11,335 | 1.5, 1.0, 1.4 | 1,130, 1,165, 1,297 | 1.3, 1.5, 0.8 |
| Load average at start | 9.1 | 22.7 | 22.7 | 30.0 | 30.0 | 6.1 (in the container) | 6.1 |

- **For a few edits the relist is now the status.** `diff_from_status` takes
  1–32 ms for 1–8 paths at every size, so a relist costs `vcs.status` and
  nothing else: 1.1–1.2 s on metabase, 0.7–0.8 s at 100k kept files, 7–8.5 s
  at 500k, 0.26–0.35 s on Linux at 100k (re-measured after the double-scan fix
  below; the first try, 1.5 s, 1.7–2.3 s and 15–28 s, was slowed by it and by a
  machine at load 20–40). The whole diff of the same trees took 1.8 s (metabase, warm),
  5–10 s (100k kept) and 26–44 s (500k kept) with one edit.
- **`vcs.status` is what is left**, and it follows the tree's size: `git
  status` stats every kept file. Whether the watcher's batch (the paths it told)
  could replace the status is not measured here.
- **When 5,000 files changed, `diff_from_status` is no faster than the whole
  diff** (the content of each is read either way): 10–54 s at 100k–500k kept.
- **These runs were the noisiest of the day:** the load average was 20–40 on
  the Mac for the generated trees (the 500k walk took 25 s against 5 s at load
  8–13). Read the ratios, not the seconds; the warm numbers swing by 2–3x
  inside one run. The Linux column ran in a quiet container.

### The status of only some paths (measured 2026-11-06)

`Vcs::status_of(ws, paths)` asks libgit2 for the status of the paths given
(each named literally, renames not looked for) where `vcs.status` asks for
all. The example times it for one path (an edited file) and for ten (that one
and nine clean ones spread over the tree), three times each, next to the full
`vcs.status`.

| ms, cold then warm, warm | metabase (23k files) | 100k kept (1M ignored) | 500k kept (100k ignored) | Linux, 100k kept |
|---|---|---|---|---|
| `vcs.status` alone, one edit | 1,054, 1,239, 1,236 (8 entries) | 700, 784, 790 | 8,315, 8,508, 8,534 | 283, 264, 272 |
| `status_of`, 1 path | 58, 48, 32 | 34, 34, 34 | 224, 214, 216 | 28, 29, 29 |
| `status_of`, 10 paths | 83, 38, 29 | 38, 37, 38 | 229, 228, 228 | 29, 30, 29 |
| Load average at start | 15 | 8.6 | 4.8 | 5.4 (1.7 in the container) |

- **It does not walk the tree.** Ten paths cost no more than one, and at 500k
  kept files asking about one path takes 0.2 s where the whole status takes
  8.3 s (at 100k: 34 ms against 0.7 s). Raw libgit2 on
  metabase: opening the repository and reading the index takes 18 ms; one
  literal pathspec takes 22–30 ms whether it asks for the index side, the
  working side, with or without untracked files; the whole status takes
  0.9–1.2 s.
- **What is left is a floor that follows the number of tracked files**:
  reading the index (23k files: 30 ms, 100k: 34 ms, 500k: 215 ms). Do not
  expect a status of some paths to fall below it.
- **`status` ran two scans until now.** `get_repo_conflict_state` counts the
  unmerged paths with a second `worktree_status`, and `status` called it for
  the operation in progress alone; it reads the marker files now
  (`detect_git_operation`). So the `vcs.status` rows of the table on the
  relist from the status were measured before this change and have been
  measured again (they say so). The `status_of` rows did not exist
  before the fix: its first try took 727 ms on metabase, half the status,
  for that reason.

### One edit's relist, end to end (measured 2026-11-06)

The change list's relist is `change_analysis::refresh_files` (the whole list)
or `refresh_paths` (only the paths the watch heard). The example times the
real pieces they call, without building `Services`: for the whole list
`vcs.status`, `Trees::diff_from_status` and `SqliteChangeStore::store_files`;
for the paths `change_store.find` and `list_state`, `vcs.status_of`,
`Trees::diff_paths` and `store_path_files`. It does not compute test
flags for the rows, which cost next to nothing for one file. Each is run three
times after an edit of one tracked file, on a temp database. metabase was
edited in a clone of it (`--copy-of`, `git clone --local`: the original is
never written), so it has no ignored build output; its whole relist is not the
1.1–1.2 s of the real directory (`vcs.status` alone, one edit, above).

| ms, three runs | metabase clone (23k files) | 100k kept (1M ignored) | 500k kept (100k ignored) |
|---|---|---|---|
| Whole relist | 255, 272, 457 | 710, 713, 730 | 6,608, 6,529, 6,734 |
| of which `vcs.status` | 253, 270, 455 | 709, 712, 729 | 6,604, 6,511, 6,731 |
| Relist of the paths | 19.7, 20.2, 19.7 | 35.4, 34.8, 34.5 | 214, 200, 201 |
| of which `status_of` | 18.2, 18.6, 18.3 | 34.6, 34.1, 33.8 | 214, 199, 200 |
| of which `diff_paths` | 1.3, 1.5, 1.3 | 0.6, 0.5, 0.5 | 0.5, 0.5, 0.6 |
| `find`+`list_state`, `store_path_files` | 0.1 + 0.1 | 0.0 + 0.1 | 0.0 + 0.1 |
| Load average at start | 7.2 | 12.5 | 3.0 |

- **One edit on metabase relists in 20 ms**, against 255–457 ms for the whole
  list (the target was under 100 ms). Against the real metabase directory,
  where an edit was not allowed, `status_of` alone took 29–58 ms (load 15,
  one path, the tree as it is) and `diff_from_status` 21 ms.
- **The only cost that grows is the index read in `status_of`**: 18 ms at 23k
  files, 34 ms at 100k, 200 ms at 500k. Everything else (finding the change,
  the diff of the paths, writing the rows) is under 2 ms at every size. The
  whole list is `vcs.status`, which grows with the tree: 0.25 s, 0.7 s, 6.6 s.
- **At 500k kept files the paths' relist is 33 times faster than the whole one**
  (0.2 s against 6.6 s), and 20 times at 100k.
- Not measured: `refresh_paths` itself (it needs `Services`); a relist of
  more than one file; the work after the relist (the change event, the
  page's re-read).

### On Linux (measured 2026-11-06)

Per-directory inotify watches. The same Mac, in an OrbStack Docker container
(aarch64, kernel 7.2.12, 14 CPUs, 15.7 GB), on a Linux-local volume (btrfs, not
a bind mount from macOS, which doesn't deliver inotify the same way), with
the container itself quiet (load average 0.2–2.5 inside it; the Mac's load
was not recorded). `fs.inotify.max_user_watches` was 1,048,576 unless noted.
`cargo test -p oxplow-fs-watch`: 53 of 53 pass; `stream_watch::tests::
an_edit_on_disk_tells_the_working_files_listener` passes (the real inotify
path).

| Step | 100k kept, 1M ignored | 100k kept, 10k ignored, `max_user_watches` 5,000 |
|---|---|---|
| 1 `for_project` / 2 `note_ignore_file` + judged path | 1.7 ms / 0.3 + 0.8 ms | 0.0 ms / 0.3 + 0.8 ms |
| 3 walk with `filter.ignore` | 170 ms (100,061 files, 20,121 dirs) | 178 ms |
| 4 `watch_workspace` | 397 ms | 132 ms |
| inotify watches held (`/proc/<pid>/fdinfo`) | 20,123 (for 20,121 kept directories; the other 2 are not identified) | 4,986 |
| Directories left uncovered (`FsWatcher::uncovered()`) | 0 | 61, and one warning each, with the `sysctl` advice |
| 5 storm: 20,000 files under an ignored folder | 0 paths, 0 batches | 0 paths, 0 batches |
| 6 burst, 5,000 files in a new folder, at once | 6,421 paths and 1 rescan in 2,440 batches, last batch 6.5 ms after the last write | nothing (the folder is uncovered) |
| 6 burst, `next_batch_after(250ms)` | 0 paths, 1 rescan in 1 batch, 174 ms | nothing |
| 7 one write to its batch (20 writes) | 0.2 / 0.2 / 0.4 ms, 0 missed | nothing: an uncovered folder tells no one |
| 8 `latest_stat_per_path` (1.05M rows) | 131 ms | 142 ms |
| 8 `latest_stat_for_paths`, 10 paths / `latest_stat_under`, 1,000 files | 6.0 / 6.0 ms | 6.8 / 5.9 ms |
| 9 `Trees::diff(HEAD, Working)`, cold, then warm | 1,217 ms, then 1,138 and 1,145 (5,001 changed) | 1,264 ms, then 1,090 and 1,118 |

- The kernel needs one watch per directory, and the watch held that many: 20,123
  for 20,121 kept directories (two more than the walk counted; I did not
  find out which). Ignored directories cost none (1,000,000 ignored
  files, no watch under them).
- A burst in a new folder is told as a rescan of that folder plus the files the
  watch caught before it landed, not as 5,000 paths: a consumer that reads
  `rescans` sees the whole change.
- Under the limit the watch starts and warns once for each directory it could
  not cover, and lists them (`uncovered()`); nothing is told about writes there,
  as designed. `snapshot_capture::tests::a_take_checks_what_the_watch_could_not_cover`
  passes with the limit at 5,000: a take looks at the disk in those folders and
  finds the edit.
- The limit is the machine's (`sysctl` in the Linux VM changes it for every
  container, so it was set back to 1,048,576 after the run).
- Not measured: a plain Linux host (not a VM on a Mac), ext4, other kernels,
  and `fs.inotify.max_queued_events` overflow.

## Settings read reuse

Settings registry identities exclude ordinary values and unrelated extension
content (pages, datasets, and other manifest sections). Parsed ordinary documents
are reused while their file metadata stays unchanged; provider declaration files
also invalidate registry entries. Callers fork registry metadata while sharing
compiled validators, so local additions cannot contaminate later operations.
AI caches its derived declarations by provider kinds/profile IDs and batches
value reads without a registry write lock. The Settings inventory uses one
snapshot for every column and reads each secure identity once per level.
Regression tests cover reuse, invalidation, isolation, and snapshot consistency;
these are operation-count improvements, not a measured latency claim.

## WebAssembly grammars (measured 2026-11-20)

`grammar::timing::wasm_grammar_cost` (ignored; run it with `--ignored
--nocapture` in release): Clojure's wasm grammar (92 KB) loads in ~15 ms, a
thread's first wasm parser (its `WasmStore`) costs ~4 ms, and a parse runs at
~0.20 ms/KB against ~0.11 ms/KB for native Rust: about 1.8×. So no
compiled-module cache: a grammar loads once per activation and once per
script worker that names it.

## `v_tree_fact`: the latest full capture once, facts by path

On a copy of the live database (265k captures, 2.3M facts, no statistics)
`v_tree_fact` filtered by stream ran past 150 s, and `v_function`, which reads
it, timed out under `query_sql`'s 5 s. Two things, each alone fine:

- **"Is this the latest full capture?" ran per tree row.** Inside the
  `restated` union the planner checked the `NOT EXISTS` (a later full capture
  of the producer) once per anchored path, about 214k times, each walking
  every capture of the stream and producer, delta ones included; the arm alone
  checked it once per capture. `latest_full` picks each (stream, producer)'s
  latest full capture once (a window), and `anchor_tree` starts from it, so
  only the trees that count are rebuilt and no join to the captures is needed
  (that join made SQLite build an automatic index, which the plan test
  refuses).
- **A winner's facts were read by capture.** `idx_fact_capture` read all of a
  full capture's facts (44k) again for each of its paths (1.4k): by measure,
  path and capture (`idx_fact_measure_path`, the per-path measures are six)
  reads only the path's.

| | before | after |
|---|---|---|
| `v_tree_fact`, stream 1, three measures | > 150 s | 3.7 s |
| `v_function`, stream 1 | timed out | 4 s |

The rows are identical (173,607, compared row by row). A tree shared by
several producers' latest full captures (103 captures over 20 snapshots) is
rebuilt per capture; sharing it saved about 1.4 s but needs the join above.

Since V107 `anchor_tree` also ranks a worktree's HEAD history
(`head_file_log`) under each capture's log rows, one arm per table joined to
`latest_full`, so each seeks its own index. On a later copy (3,430 HEAD files
per worktree) `v_tree_fact` for stream 1 went from 7.0 to 7.7 s and for a
worktree from 6.3 to 7.7 s, rows identical (no full capture had written facts
for HEAD files yet), timed while a test suite ran. A worktree's whole tree at
its latest snapshot (`TREE_AT`, what a take reads before its lock) is 0.28 s
for 48,736 files; the primary's 0.19 s for 10,855.

## `v_change_fact`: facts as of a change's head (V59)

`v_change_fact` folds the facts as of a change's head snapshot for its changed
files only, so a read with `WHERE change_id = ?` probes the path's own history
instead of the whole fold (`v_tree_fact` walks every capture). It starts at
(change, changed path), finds the producers that ever recorded a fact on the
path through `idx_fact_measure_path`, and per producer picks the winning
capture with one correlated probe over the path's `file_snapshot` rows and the
producer's captures at those snapshots. The probe needs
`idx_metric_capture_stream_producer_snapshot` (V59): without it each
`file_snapshot` row also read every producer's capture at that snapshot.

Measured with `v_change_fact_reads_only_the_changes_paths`
(`OXPLOW_PERF=1` for the large one; release-agnostic debug build, in memory),
reading two changed files:

| History | Without the V59 index | With it |
|---|---|---|
| 1 producer, 6 snapshots, 300 files (1,800 facts) | 1.7 ms | 1.7 ms |
| 8 producers, 60 snapshots, 50 files (480 captures, 24,000 facts) | 104 ms | 7 to 19 ms |

The plan has no scan of `metric_capture`, `file_snapshot` or `fact` (the test
asserts it). It is a plain view, not a materialised table: the cost follows
the changed paths and the path's snapshot history, not the capture count, and
a table would have to be restated when a late capture lands for an old
snapshot.

## Per-change datasets read one change (measured 2026-11-20)

SQLite pushes `WHERE change_id = ?` into a subquery it reads once, but not
into a CTE it reads twice or one marked `MATERIALIZED` (`NOT MATERIALIZED`
doesn't help): that CTE is computed for every change first. `v_change_fact`
(both UNION arms read `winners`), `v_oxplow_change_co_change`,
`…_review_signal_tests`, `…_verification`, `v_oxplow_change_interest` and
`v_oxplow_review_check` all did.

- Before (the review of the plan's commits): 1,500 changes × 10 files, 300k
  facts: 5–9 s per read of `v_oxplow_review_signal_shown WHERE change_id = ?`
  against 12 ms with the id pushed in.
- After: the same read among 1,500 changes of 10 files is 9 ms (debug build).
- What changed: each CTE is read once, or each arm of a UNION spells its own
  join, and the lookups go by an indexed key (`commit_file.path`,
  `co_change_pair.path`, `change_duplicate.change_id` — V61).
  `co_change_pair` had no index until its v2 `key: [path, other]` (the
  stored table's primary key): each file's partner lookup read all ~80k
  pairs, and a 1,447-file merge's Review brief timed out at 5 s. The plan
  guard's `BY_PATH` now refuses a scan of it. The latest
  analysed event of a change is a column (`v_change.files_analyzed_seq`, kept
  by a trigger on the log) instead of a `json_extract` scan of every
  `change.analyzed` event.
- **The rule holds everywhere now:** `cte_read_guard_tests` reads every core
  dataset, every shipped extension's datasets and every page loader with
  `oxplow_db::sql_tokens::cte_reads` (a CTE named after `FROM`/`JOIN` more than
  once, a recursive one's reads of itself aside), against a ratchet of today's
  sites (`KEPT`), each with why it stays: a new site fails, a fixed one must
  leave the list. A CTE filtered inside itself to a few rows (one person's
  tasks, one thread's sessions) stays, since reading it again is free and the
  read-once rewrite reads worse; a self-join of a CTE's rows stays too. The
  rest were rewritten (2026-11-28): the ready queue, struggle,
  `v_ref_pin`, `v_subagent`, and the page loaders, among them metrics-recorded,
  whose per-metric `metric = c.key` couldn't reach a `pts` CTE it read twice. Deviation
  stays: its CTEs are `MATERIALIZED` so each is built once and read by
  index, and the read-once rewrite took it from 0.76 s to 3.5 s. Time a
  rewrite on real data, not only its fixtures. The
  extension skill's `loaders.md` says it to authors. One such shape (a CTE in
  one `UNION ALL` arm and in `NOT EXISTS` in the other, over deep views) is also
  what SQLite 3.54.1 refuses with "no such table": next-task and Change Review's
  signals did, and read once they prepare.
- The guard is `review_plan_tests`: it reads the plan of `v_change_fact` and of
  `v_oxplow_review_signal_shown` (and each source on its own) for one change
  among 300 and refuses a `SCAN` of any per-change table. A new review source
  that reads a CTE twice fails it.
- `glob_match(glob, path)` cached only a constant glob; the review passes a
  column, so each row compiled it. It now keeps compiled globs by text (256 per
  thread).

## Code structure by file version (measured 2026-12-01)

The symbol index and code relations are stored once per file version and
read per stream through `recorded_file` (`data-model.md` "Code
structure by file version"). Measured read-only on this repository's live
rows (3 streams), replicated in memory (scripts kept locally):

- **Storage.** The 3 streams held 4,593 parsed file rows but 1,954 distinct
  `(path, content)`. At 12 streams: ~261 MB stored per stream (symbols 187
  MB with indexes, relations 75 MB) against ~34 MB by version, which grows
  with distinct code, not with worktrees.
- **Reads, at 12 and 24 streams alike** (the view SQL as shipped): one
  file 0.04 ms, by uri 0.02 ms, by name 0.3 ms, a stream's whole index
  (Hotspots) 4–5 ms, a stream's relations resolved when read 60–66 ms.
- **A stream's tree from the log** (latest row per path over 66,327
  history rows for 3,416 files) took 225 ms and grew with history; that is
  why the current-tree table (`file_snapshot_latest`, V97; `recorded_file`
  since V99) exists. Its V97 backfill took 0.17–0.48 s on the live log.
- **The crate-root lookup** walked the stream's key in path order (`min`
  and `ORDER BY path` match the key) until it named
  the name index (`recorded_file_by_name`): the live database has no `sqlite_stat1`,
  and with statistics SQLite picks the name index by itself.
- **The projection's triggers** cost a take about 2× on its row writes
  (synthetic 200k-row first sweep: 0.71 → 1.67 s; 20k-path take 0.09 →
  0.18 s). The update trigger fires only for the projected columns, so a
  take's own change-time and git-id updates don't rewrite it.
- **A worktree's whole tree** (2026-12-01, design round, synthetic rows at
  this repository's shape and at 51k files). Holding each stream's HEAD
  files as rows beside its own, against storing only how each HEAD
  differs from a shared reference tree: smaller (3.0 against 5.8 MB at 12
  streams; 47 against 89 MB at 51k files × 12) and faster (by uri 0.95
  against 4.7 ms, a rare name 0.08 against 13 ms, one function's facts
  0.017 against 40 ms at 24 streams). The layered views had plan cliffs (one
  relation read: 133 ms one way, 40.7 s another), and a per-row value
  pushed into a union view only when every arm's column types matched. So
  `recorded_file` holds both parts in one row. Resolving every relation of
  one stream at 51k files took 3–7 s in either design: the crate-root
  lookup by name.
- **Crate roots once per suffix** (2026-12-02, this repository's live rows
  grown to 51k files and 201k references in one stream, no statistics as in
  the app). Each import of a crate looked up its root by file name
  (`lib.rs`: ~500 files at 51k) and compared every one's path ending: about
  46M comparisons, 7.75 s for one stream's `v_code_relation`. The root
  depends only on the stream and the ending, a few dozen pairs: the dataset
  finds them once (`root`, the distinct endings through `code_ref_by_suffix`,
  V105) and joins. 0.71 s warm at 51k, 0.09 s at this repository's size
  (was 0.15), the same rows (an `EXCEPT` both ways on the live copy).
- **The event pump's reads are prepared once** (2026-12-03). A daemon at
  150–210% CPU with every consumer at the log head spent most of its samples
  in SQLite's parser: `read_after_tx`, `checkpoint_tx` and `set_checkpoint_tx`
  prepared their statement on every call (`query_row` and `execute` never use
  the statement cache), a few hundred times per event. They use
  `prepare_cached` now (the connection's cache holds 128). 20 000 reads of
  the log and a checkpoint each, on an empty in-memory log: 325 ms → 219 ms
  (`measure_hot_event_log_reads`, ignored; a real log's wider rows only add
  to the saved parse).
- **The event pump wakes by event type** (2026-12-03). Every `wake` notified
  every async consumer's loop; each read its checkpoint and the log, ran all
  the sync consumers' reads again (checkpoint and log, per consumer), and, if
  it only skipped, woke every other consumer, which did it all again. One
  event with 42 consumers (1 sync, 40 handling nothing): 1976 log and
  checkpoint reads. Now one routed read per wake, a catch-up only for a batch
  a consumer will handle, and a wake of dependents only: 13 reads
  (`an_event_costs_reads_in_proportion_to_who_handles_it_not_to_every_consumer`).
- **`scanned_paths_for_captures` as `UNION ALL` under `DISTINCT`** (2026-12-03,
  a copy of this repository's live database: 3.5 GB, 238k `file_snapshot`
  rows, 2.8M facts, 169k delta captures). The four arms were a compound
  `UNION`, which SQLite merges in order: to hand the first arm over sorted by
  `(capture, path)` the planner chose `idx_file_snapshot_stream_path` and
  walked a stream's whole log per capture. 500 delta captures: 284 s (4430
  rows); as `SELECT DISTINCT … FROM (… UNION ALL …)` 0.2–0.8 s, the same rows
  (an `EXCEPT` both ways over 40 delta, 1 full and 20 asserted captures: 52 956
  rows each, 35.7 s against 0.5 s). Each arm alone was already fast. A `full`
  capture's reconstructed tree was the rest of the cost, 2–3 s per capture
  (53k paths). The read wants paths only, and each path's latest row only
  chose a `storage` it never used, so the full arm lists the distinct paths
  of the rows that counted at the snapshot (plus HEAD's) with no window over
  them: 1 capture 3.5 s → 0.57 s, 5 captures 4.2 s → 0.65 s, 25 captures
  28 s → 2.6 s, the same rows (the measure test asserts it against
  `anchored_tree_sql`). Caching a tree per snapshot would save little: 761
  full captures sit on 597 snapshots. `measure_scanned_paths_on_a_copy` (ignored; `OXPLOW_PROFILE_DB`)
  repeats the numbers on a copy.

## A collector's input over test cases

`v_test_case` expands every test-detail capture's JSON (`json_each` over its
suites and cases). Joined to it, a query makes SQLite materialize the whole
view first: every case of every capture ever recorded. A correlated lookup
(`WHERE c.run_id = tr.id`) is pushed down to the one capture. The request
outcome collector's input once joined it for each run's failed cases and
timed out at 5 s (`query_sql`'s budget); it now reads them with a correlated
`json_group_array` under `json_each`. `outcome_plan_tests.rs` holds the plan.
