# Collection — request-scoped observations

What this doc covers: oxplow's **collection** subsystem — structured,
provenance-tagged facts attached to a request (which tests ran, diff
coverage on the request's changed lines, and static-analysis findings from
linters/analyzers). The same plumbing is meant to grow to perf deltas,
structure maps, etc.

## Why it exists

Everything else oxplow knows is either **computed by oxplow** (snapshots,
blame, code-quality scans) or **free text the agent wrote** (knowledge pages). Test
results, coverage, and static-analysis findings are neither: they're
*structured* but language/framework/tool-specific, so oxplow can't compute
them generically. The bet is to split at the **standard-format seam** — the
agent does the language-specific part (configure the tool to emit a standard
report), oxplow does the generic part (parse it, attribute it, store it).

## Provenance is the spine

Every observation records whether oxplow **observed** it directly or the
agent **asserted** it. Developers reject self-reported agent numbers, so the
UI must never let an `asserted` figure pass for a measured one. Concretely:
oxplow parses coverage reports itself (→ `observed`); the agent never types
coverage numbers. See [data-model.md](./data-model.md)'s observation
section for the column.

> **Storage.** The **metric substrate** ([metrics.md](./metrics.md)) is the
> sole store for coverage/test/analysis facts. The hook ride-along records into
> `metric_sample` + `metric_finding` (the rich detail — test suite/case tree,
> coverage per-file uncovered lines, analysis payload — lives in verbatim
> `*-detail` findings). The `request_analysis` asset computes each request's
> observation rows from there and stores them (`request_observation`, read as
> `v_request_observation`); the panel and an agent (`oxplow_query_sql` over
> `v_request_observation`) read those stored rows — the evidence is computed
> once. Everything below about the **report collectors**, the
> **hybrid ingestion** seam, and the **nudges** does not depend on where the
> rows are kept. (A *report-less* run — analyzer/tests ran but produced
> no parseable report — leaves no "ran-record" row; the report-less
> nudge is what surfaces it.)

## Components

- **Request-review rows** are computed from the metric substrate
  (the `request_analysis` asset), not a dedicated table. The
  observation wire type (`kind` ∈ `test-run`/`diff-coverage`/
  `static-analysis`, `metric_value`, `payload_json`, freshness pin) is the
  read/IPC shape only — see [metrics.md](./metrics.md) for the substrate.
- **Report collectors** — reading a report is a **collector**:
  a `collectors:` entry in the project's own extension
  (`.oxplow/extensions/oxplow-custom/extension.yaml`; never `.oxplow/project.yaml`,
  which refuses `collectors:`) with `records: tests |
  coverage | analysis`, the `report: { path }` it reads (relative to the
  project root, the checkout), a parser in
  `entry`, and `on: { run: test | analysis }` (or none: by hand).
  One declaration, runtime, permissions and run log for "read a report file",
  shared with every other collector (`.context/semantic-layer.md`
  "Collectors"). Validation (`crates/oxplow-config/src/collectors.rs`,
  `validate_report_collector`): any enabled extension may declare one that reads with a bundled
  parser or a sandboxed `jaq` / `starlark` script; an `exec` one (a program) stays an own
  extension's (`Extension::is_own()`, `Declarer.own`), refused in any other;
  `report.path` is a string, or `{ setting: /reports/clippy, default: target/clippy.json }`
  naming a string setting of the extension's own `configuration:` (a JSON pointer, checked at load): the
  path is its effective value (defaults < project < personal) when it has one, else the
  default, read at run time and still inside the checkout
  (`CollectionService::report_path`). When two collectors of one run resolve to the same
  path only one reads it: the extension `oxplow-custom` first, then the checkout's other extensions,
  then the rest, by name within each; the others are skipped and logged, not errors
  (`winning_collectors`). Provenance tags are unchanged (`exec:<ids>` only for exec);
  no `input`, `env`, `credentials`, `network`, `after` or `sync`; the
  trigger is `on_run` or `manual`, and an `on_run` matches what it records
  — `tests` / `coverage` on `test`, `analysis` on `analysis` (each
  run's leg reads only its kinds, so another pairing would be parsed and
  dropped); a `records:` collector writes no facts or entities. Example:

  ```yaml
  collectors:
    - { id: tests.rust_coverage, records: coverage, entry: "oxplow:lcov", report: { path: target/coverage/lcov.info }, on: { run: test } }
    - { id: lint.clippy, records: analysis, runtime: jaq, entry: clippy.jq, report: { path: target/clippy.json, format: lines }, on: { run: analysis } }
  ```
  **Listed in Settings → Data → Collectors** beside the extensions' (owner
  `project`, the project's own extension, as `v_collector_state` lists every
  extension's): each with its trigger ("after a test run"), last run in
  `v_collector`, why failures turned it off with **Enable Again**, and **Sync
  Now** (`oxplow.collector.sync { collector: "oxplow_custom/<id>" }`). A report collector with a
  bundled parser needs no permission (the loader doesn't look for an
  `oxplow:` entry file). An own extension's `exec` program needs
  `process.run` (the loader refuses it otherwise) and runs from
  the extension's deployment; its own jaq/starlark parser needs `files.read`
  (it reads a project file and can keep its text, so the approval says so,
  whichever extension declares it).
- **One reader per report.** When several report collectors resolve to the
  same path (normalised: `./x.json` is `x.json`), the project's own
  extension reads it, then the checkout's other extensions, then the rest,
  the first by extension name (then collector id) within each; the others
  are skipped and logged (`winning_collectors`). A disabled collector claims
  no path: its read says it is disabled and the next one reads the report.
  Every collector is readable as `v_collector` (trigger, `enabled`, `state`
  `disabled`/`failing`/`never_run`/`ok`, `last_outcome`, last run time and
  error). It joins the collector's checkpoint to its last finished
  `contribution_run` and reads its health from `contribution_health`.
  The collector's data page lists its recent runs from `v_collector_run`.
  `CollectionService` reads report collectors from the extension
  catalog (`with_extensions`, `report_collectors(root)`,
  `is_report_collector(owner, id)`).
- **Parsers — `oxplow-script`** (`crates/oxplow-script/`).
  A parser turns report text into a **typed output** for its kind
  (coverage = per-file `{ instrumented, covered }` line-sets; tests =
  `TestReport { suites → cases }`; analysis = `AnalysisReport { findings }`,
  each finding `{ path, line?, column?, severity, rule?, message }`). The
  typed shapes live in `oxplow-coverage`. `entry: "oxplow:<name>"` names a
  **bundled** parser: `junit`, `lcov`, `cobertura`, `jacoco` (the formats of
  the test and coverage tools; clippy's and ESLint's parsers are the Rust and
  TypeScript packs' own jaq files). **One table** holds them (`oxplow_config::collectors::
  BUNDLED_PARSERS`): each one's name, what it records, how its
  report is pre-parsed and its jq program (`oxplow-config/src/parsers/
  *.jq`). The config check and the runtime (`Collector::bundled`, which
  reads it) can't disagree. `lcov`, `junit`, `cobertura` and `jacoco` are the exceptions in *how*
  they run: the jq program is the reference, and the collector runs a native
  parser (`helpers::lcov_coverage`, `junit_tests`, `cobertura_coverage`,
  `jacoco_coverage`: in process, one linear pass) that a test holds to the program's reading. The `lcov`
  program took seconds on a 12 MB report ([performance.md](./performance.md)
  "Reading a big lcov"); the `junit` one held about twenty times its report
  (explicit tree, then JSON, then jq values), so a 25 MB report ran out of a
  worker's 512 MB cap (the two coverage ones a project of 40,000 lines). Any
  other `entry` is the extension's `jaq` / `starlark` (or, the own extension's, `exec`)
  parser (its path relative to the extension folder) (`runtime:`, `report.format` = the host pre-parse). There
  is no format registry: a collector names its parser. A parser writes
  paths as the report has them (`cargo llvm-cov` and eslint write absolute
  ones); `read_report` maps every coverage file and finding path to
  repo-relative against the checkout the report came from
  (`CollectorOutput::relative_to`, `oxplow_coverage::repo_relative`)
  and drops files outside it, so diffs and facts always name repo files. A
  coverage path that isn't from the checkout's root is the repo's file too:
  one under the nearest folder above the report (a package's lcov), else the
  one file that ends with it (`CoverageReport::placed`: JaCoCo's
  `com/acme/Foo.java`); one that several files answer stays as written.
  That checkout is the **thread's own worktree** (`WorktreeRouter`):
  a worktree stream's report paths, parser entries,
  branch and commits are read there, never in the primary
  checkout.
  The UI builds the test tree from `classname`+`name`. A test's identity
  (its `oxplow:oxplow/test` subject, what its history and flips are kept
  under) is `classname`+`name`, and a case with no classname (bun's
  top-level `test()`) takes its suite's name, the file, as class: one
  name in two files is two tests.
- **Registered testing settings** (`TestingConfig` is their typed projection):
  `oxplow.testing.command`, `oxplow.testing.fastCommand`,
  `oxplow.testing.runPatterns`, `oxplow.testing.analysisPatterns`,
  `oxplow.testing.testPaths`, `oxplow.testing.agentHint` — how the project's tests
  run, read by the detector and the agent prompt. These are flat keys in the
  shared local/project/global settings maps, resolved independently with their
  registered defaults. `testPaths` is a list of globs (`spec/**`,
  `**/it/**`; repo-relative, `*` stays within a directory) naming test
  files on top of the extensions' `test_conventions:` (foundation's language-neutral
  ones, `.test.` / `.spec.` files and `test/` and `tests/` directories, and each
  enabled language pack's own; `language-support.md` "Test conventions"): change
  analysis reads them for `is_test` on its next run (stored changes aren't
  recomputed), and a bad glob fails validation. Writes use the shared config
  APIs with an explicit level. The former nested `testing:`/`collection:` file
  blocks are not the settings format.

  **`fastCommand` ** is the coverage-free counterpart to
  `command`, for the red/green loop. It must still emit a test report, but
  skips instrumentation and should accept a filter. It exists because
  `command` in a coverage-instrumented repo is far too slow to run every
  cycle (here: ~11s for the full suite vs 0.007s for one filtered test), so
  "route every invocation through it" was unfollowable — and an unfollowable
  rule doesn't degrade gracefully, it gets dropped entirely and NONE of the
  red→green runs get recorded. A weaker rule that is followed beats a stricter
  one that isn't.

  Both commands are also treated as implicit `runPatterns` by
  `on_shell_run`, so a fast command whose script name contains no
  built-in pattern (`bun run test:fast`) is still detected as a test run
  without having to be restated. All optional. Edits hot-reload via the
  config watcher (`ConfigWatcher`, see `git-integration.md`), so
  `/oxplow:configure` takes effect without a restart.
- **`/oxplow:configure` command** + **`oxplow-collection` skill** (assets in
  `crates/oxplow-agent-text/`). `/configure` does two durable things: instruments
  the project's test tooling to emit a standard-format report at a stable
  path, records the `oxplow.testing.*` keys in
  `.oxplow/project.yaml`, and writes the report collectors into the project's
  extension (`.oxplow/extensions/oxplow-custom/extension.yaml`). The standing skill keeps
  coverage flowing after configure (run tests through the report-emitting
  commands — which, and when, is the agent's call; never type the numbers)
  so instrumentation doesn't bit-rot.

## Ingestion (hybrid)

**What counts as a run.** Core names no tool. An extension's `run_patterns:
[{ kind: test | analysis, patterns: [<substring>, …] }]` says which command
substrings mark a test or an analysis run; core matches those of every
*enabled* extension (`CollectionService::declared_patterns`; a disabled
extension's are not matched), then the project's `testing.runPatterns`,
`analysisPatterns` and its two commands. Each language pack
declares its own tools' (`rust-test`: cargo test; `ts-test`: jest, vitest; …);
oxplow-foundation keeps only `phpunit`, which no pack covers yet. The
matching itself is unchanged: per sub-command, case-insensitive substring,
read-only executables skipped, `--no-run` never a run. An empty pattern or
a `kind` other than `test` / `analysis` is a load error at the entry's line.

Two paths feed the store (see [agent-model.md](./agent-model.md) for the
hook + MCP wiring):

- **Passive** — the PostToolUse Bash hook detects a test run (the enabled
  extensions' `run_patterns:` + `testing.runPatterns` + the two commands) and/or a
  static-analysis run (the extensions' `kind: analysis` patterns + `testing.analysisPatterns`, via
  `detect_analysis_run`; a pattern only mentioned in a heredoc's body, a
  quoted text or a reading command's arguments is no run, and `bash -c "…"` is
  read as the command it runs) and records the matching observation(s) against
  the turn the tool call ran in, so its request. It then runs **every** report collector whose `on_run`
  is that kind of run and whose report the run wrote (its mtime inside the
  run's freshness window) — `read_run_reports` in `collection.rs`, each
  through `read_report`. A parse records a `contribution_run` under the
  declaring extension, a `collector_run` detail row, the collector's
  checkpoint and a `collector.synced@2` event through `RunLog`, deduped
  per detected run. It records elapsed wall time. CPU time, peak
  memory and AI call count are NULL. The third failed parse in a row
  disables the collector (`contribution_health`). Disabled collectors
  and missing reports produce no parse. An `exec` parser whose
  extension lacks `process.run` fails to load. A test run only reads `on_run: test`
  collectors, an analyzer run only `on_run: analysis` ones. What they
  parsed merges by kind (`RunReports`): JUnit reports into one
  suite/case tree embedded in the `test-run` payload (`suites`) — the
  `junit.jq` parser takes each `<testcase>` from its IMMEDIATE parent
  `<testsuite>`'s direct children (NOT a recursive descent), so a NESTED
  testsuite (bun emits file-suite → describe-suite → testcase) doesn't
  double-count a case under both levels; coverage
  reports into one coverage capture (line sets union, branch/function
  counters sum) — the request's diff coverage is derived from it (it reads both sides' snapshot bytes, so it is skipped, logged at info, when the active snapshot implementation keeps no `contents`: "Track changes only"; the metric file maps and the per-snapshot collectors skip the same way);
  analysis reports into one `static-analysis` observation (findings +
  per-severity counts). All `observed`, no agent step.
  **Attribution:** a run is the turn its causing tool call was in — the
  `agent.tool.finished` event's turn anchor — stamped as
  `metric_capture.turn_id`, so it is the turn's request's. A run outside
  any turn is still recorded, belonging to none. Nothing is declared or claimed
  ([work-tracking.md](./work-tracking.md)).
  **Detection is run-aware:** `detect_test_run`/`detect_analysis_run`
  split the command on shell operators (`&&`/`||`/`;`/`|`) and ignore
  sub-commands whose leading executable only *reads* (grep/echo/cat/sed/…), so a
  command that merely MENTIONS a pattern (`grep test:collect .oxplow/project.yaml`) is no
  longer a phantom run (and fires no report-less nudge); leading `VAR=val` env
  assignments are skipped so a `RUST_LOG=debug` prefix doesn't mask the real
  exec. The sub-command that matched is what the run records as its
  `command` (`test_run_segment`) — the whole Bash call, when it was
  more (a heredoc that edited a file, a `cd`), rides beside it as
  `shellCommand` — so the request's Test Runs show `bun test --coverage`, not
  a wall of script. **Background caveat:** the PostToolUse hook fires when the Bash call
  *returns*; a **backgrounded** `test:collect` returns at launch (before its
  reports regenerate), so nothing fresh is ingested — run it in the FOREGROUND.
  **The recording is a pump reactor, not part of the hook.**
  The ingest logs `agent.tool.finished` (for a `shell` call, its whole
  `command`, `exit_code` and `duration_ms`, the output in `event_content`;
  the duration is the run's `v_test_run.duration_ms`); the
  `collection` async consumer (`crates/oxplow-app/src/post_tool_reactors.rs`)
  runs `CollectionService::on_shell_run` with them, whatever harness ran it. A run's
  recording can outlive the hook's 5 s budget (a debug-build junit ingest +
  a multi-MB lcov parse) and always completes; a crash re-delivers the
  event. **Redelivery records nothing twice:** the test-run capture's
  `idempotency_key` is `test-run:<event id>` (coverage and analysis captures
  are keyed by the event and their report's content, so a later run that
  found the same is recorded; a coverage failure by
  `coverage-failure:<event id>`), and nudges are unique by `(cause, kind)`.
  **The turn the command ran in owns the run** — the event's turn
  anchor — so a run the reactor records after the turn closed still lands
  on it. A test, coverage or analysis run resolves its owner **once**: the
  same turn stamps its capture and pins its take. Each run capture logs
  `test.run.recorded` (subject `run:<capture>`, anchored to the tool's turn,
  caused by the tool event) and each coverage capture `test.coverage.recorded`
  in the capture's transaction (`SqliteFactStore::record_facts_logged`); the
  `oxplow.test.record_run` command and a by-hand `oxplow.collector.sync` of a report
  collector log them too, anchored
  to the thread (in the collector's transaction: they're `External`, so their
  events aren't caused by the run's `command.executed`). Collection runs
  in the background. A hook waits up to 2.5 seconds for an eligible
  agent-facing advisory's consumer to checkpoint the current tool event.
  A post-tool advisory that reads the current run declares
  `after: [collection]`; one with no `after:` reads the tool projection as
  soon as the call is projected. A nudge that lands later can be delivered
  by the next tool or prompt hook.
  **The legs are isolated and coverage retries:** the analysis,
  test-run, and coverage legs each catch their own error (one leg's transient
  failure can't kill the legs after it), and the coverage leg retries once
  after `COVERAGE_RETRY_DELAY` — right after a test run, DB contention or a
  snapshot-lookup hiccup is transient, and without the retry a single
  swallowed error meant that run's coverage never existed. When both attempts
  lose — or a FRESH report exists but fails to parse — the miss is durable: a
  facts-empty `status = failed` coverage capture carrying the error (the
  fact-collector failure convention), queryable in the substrate instead of living
  only in a tty warn.
  **Clippy needs `bun run lint:collect`:** nothing else writes
  `target/clippy.json` (plain `cargo clippy` prints human output), so the
  `oxplow.analysis.*` metrics only populate when clippy runs via the
  `lint:collect` script (JSON to the configured report path; also in
  `testing.analysisPatterns` so the `bun run` command string is detected).
  **Freshness is the router:** a run only regenerates its own stack's/tool's
  report(s), so the mtime window (`FreshWindow::of_run`: written after the
  run's own start, less a second of mtime granularity, and by a minute
  after it ended) naturally excludes the other stacks' reports — a `bun test` run
  picks up the frontend reports, a `cargo cov` run the Rust ones, a
  `cargo clippy` run the clippy findings, and all accrue within one request.
  The UI builds a tech-natural tree by splitting each case's
  `classname`+`name` on `::`/`.`. A `static-analysis` observation doubles as
  the analyzer-ran record: when an analyzer is detected but regenerated no
  parseable report, it's stored command-only (no findings, no metric), the
  same way a `test-run` records command-only when no JUnit report is fresh.
- **Active (commands)** — `oxplow.collector.sync { collector: "oxplow_custom/<id>",
  thread? }` runs a report collector by hand
  (`CollectionService::sync_report_collector`): it reads the
  report as it is now, whenever it was written, records what it parsed in
  the thread (an agent's own; a person names one) like a detected run's —
  a test run, a coverage capture or a static-analysis capture, with
  `oxplow.collector.sync oxplow_custom/<id>` as the run's command — and answers
  `{ recorded: { status, records, run } }` (`run:<capture>`, the real
  capture for every kind).
  `status` is `stored`, or why nothing landed: `no_stream`, `no_cases`
  (tests), `no_coverage` (nothing instrumented, or no coverage measure),
  `metric_off` (no enabled metric reads analysis). A failed write is an
  error, never `stored`. The run is the collector's (`on: manual`). It
  replaced `test.ingest_coverage` / `test.ingest_analysis` (P8.A8). **No
  baseline gate** for analysis: findings are *absolute* (current-file),
  so they store even when the request has no start snapshot.
  `oxplow.test.record_run` is the one `asserted` writer, for richer
  pass/fail counts the exit code alone can't give; its counts also become
  status-sliced `oxplow.test_case` facts (no case identity) so the
  `oxplow.tests.*` specs read them, and it returns the capture id. A report-less, count-less run records its
  capture under the `test-run` producer so it never reads as "found 0 tests"
  (see [metrics.md](./metrics.md)). The run capture also stamps
  **`closest_vcs_rev`/`vcs_rev_exact`** — the commit it tested,
  resolved via `file_ref_version::resolve` off the stream's latest snapshot,
  falling back to HEAD with `exact = false` when the tree is dirty (the normal
  case). This is the fold's only ancestry material and is **not backfillable**;
  see the stamping note in [metrics.md](./metrics.md).
  **A run reported any other way has its coverage read from its event**:
  the `collection.run_reports` pump consumer reacts to
  `test.run.recorded` and runs `CollectionService::on_test_run_recorded`
  — the project's `on_run: test` **coverage** collectors whose report was
  written around the run's time (`FreshWindow::around`), recorded as a
  detected run's coverage is, owned by the run's turn (the event's
  anchors; `RunOrigin::Event` over the run event, which also dedupes the
  collector's run per reported run). One routine for every way a run is
  reported: a run logged **with a cause** is one the collection reactor
  detected in a tool call and read inline — the hook's same-call
  advisories and report-less nudge depend on it — so its event reads
  nothing more; `oxplow.test.record_run` and a by-hand sync of a test-report
  collector have theirs read here. A run's own **test** report isn't
  read from the event: it *is* the run, and reading it after the run was
  recorded would split one run across two rows (`v_test_run`'s grain).

**Observe-always.** Tests, analysis, **and coverage** are recorded
**whether or not anything else is going on** — attribution is the capture's
`turn_id`, never a precondition for recording. Report freshness
is a **window around the run** (`FreshWindow::of_run`): a report counts when its
mtime is after the run **started** and at most a minute after it ended
— a report written before the run began is an earlier run's, however recent.
The start is the call's `agent.tool.requested`, which hook ingest makes the
`agent.tool.finished` event's `cause` (one tool use id); `RunCause.started`
carries its time. With no start known (no tool use id), the window reaches
10 minutes back from the run's event, and a report version (its path and
mtime, kept in `report_read` each time a report parses) that was already
read is skipped: it is an earlier run's, still on disk. It is
judged at the event's own time (`RunCause.at`), not at delivery, so a redelivery
(a crash before the checkpoint, a retried dead letter, a pump backlog) sees what
the first delivery saw; a run delivered more than 10 minutes late is recorded
but gets no nudges. A by-hand `oxplow.collector.sync` reads the report
whenever it was written. **A run's turn is the one its event was anchored
to** — for the request-relative advisories, the
static-analysis snapshot pin and the `oxplow.nudge` fact — so a late delivery
keeps the turn it ran in. **Coverage** is
request-relative (diff vs the request's start snapshot), so it can't store the diff
at record: `observe_coverage` stores the **absolute** whole-report coverage
(per-file coverage facts + the instrumented/covered line-sets in the capture's
`coverage-detail` detail envelope — `metric_capture.detail_json`), and the
request-relative diff is DERIVED with the request's analysis
("A request's analysis" below) — so a coverage run recorded *after* the
request ended still produces a diff. The diff is between two **snapshots**, never a working
tree: the request's start take and the one the coverage capture is
pinned to (`metric_capture.snapshot_id`). Recording a run's coverage takes that
snapshot (`measured_snapshot`, trigger `run_measured`; an analysis run's capture is pinned the same way): the stream's
worktree as the report is read — the code the run measured, even when the
agent edited and ran in one turn, which no other take sees (turn-end and quiet
takes never run mid-turn). A run delivered after an edit landed (a file in the
take written after the run's event time) is recorded with **no pin**, so no
diff rather than one against code it never ran. So it holds for a worktree
stream, and an edit after the run moves nothing. A path new since the start counts all its
lines as changed. The diff-coverage payload names the revisions its line numbers are of — `base` (the start take) and `measured` (the run's), as `snap:<id>` revisions, and `capture`, the run's capture id — because a request's review diff can end at a later snapshot, where a line has moved; open the file at `measured` to land on the line measured. A side whose bytes were collected (blob GC) gives **no row**,
not "every line changed"; an oversize file (no bytes kept) contributes nothing.

**Sub-agent runs.** A subagent's tool calls reach the hooks like the
parent's, anchored to the same thread, so its runs are recorded and
attributed like any other. `oxplow.test.record_run` is only for pass/fail counts
oxplow couldn't parse from a run's output.

Both paths classify by the collector's `records:` (its parser's kind), not a
format-name heuristic. Trust tier rides in `source`: in-process tiers
(jaq/Starlark) are deterministic and do no I/O → `post-tool-bash` /
`coverage-report` / `analysis-report`; an `exec` parser can do I/O, so its
output is tagged `exec:<collector ids>` (`trust`) so the UI can mark it
lower-trust. The `provenance` column stays `observed` vs `asserted`.

The `static-analysis` payload is `{ command?, analyzer?, findings:[…],
errorCount, warningCount, infoCount, noteCount }`; its `metric_value` is the
error+warning count (**lower is better**, unlike coverage where higher is
better). A request's review shows the latest run's findings in a
*Static Analysis* section of the oxplow-bundled change pages, each row opening the file at the line.
The analysis ride-along has **no nudge** — the report-less nudge is
test-specific.

**The task page never shows Coverage & tests.** Token usage is the task-level
`task-tokens` page in the `oxplow/task-detail.sections` slot. Coverage, test
runs and static analysis live only on a request's change view: diff
coverage, most-untested files, test runs, tests that failed (with
their latest status, so a red→green loop reads plainly) and analyzer
findings, all SQL over `v_request_observation`'s payloads.

## A request's analysis

What the metric engine computes over a span of work is computed over a
**window** (`collection::Window`): a stream, a start and an end (times and
points on the snapshot line), the files it changed, and its own captures
(`oxplow_db::Members`: the captures a set of turns made).
`metric_deltas(&window)` and `observations(&window)`
are the families a request's evidence has — file gauges summed over
its files between the capture before its start and the last at its end,
run and window measures over its own captures, diff coverage from its
start snapshot to the snapshot each run measured, static analysis counts.

A request's window on one stream (`request_analysis::window`): the span of
its turns there (`change_analysis::request_span`: the take before the
first began, the turn's own end take or the last take at or before the
last ended), its files (`v_turn_file`, claimed or sole), and the captures
its turns made (`metric_capture.turn_id`). It is stored per (request,
stream) — `request_analysis` with its span and a signature of what it read
(its turns' runs, their files, its end), `request_metric_delta`,
`request_observation` (V22; `v_request_metric_delta`,
`v_request_observation`) — by the `request_analysis` asset over the cube,
`turn_file`, `metric_spec` and `agent_turn`. Due: of the requests with a turn running or ended in the last day, one with none stored or whose stored signature differs from its inputs now (a run reported late, a file captured after the turn closed, its end take landing); older requests keep what they have and are analyzed when asked for. A finished request's file gauges are read at its snapshots: a scan that names its snapshot is placed by it (the baseline at or before the start take, the current at or before the end take, whose scan lands after the last turn ended).

## Missing report notices

A detected test run can complete without producing a report Oxplow reads.
When report collection is configured, a missing or unreadable report may
leave one notice per request in Alerts. The notice names the configured
report command or the collector's reader error. Report collection and
notice delivery are independent of the agent's testing decisions. A report that fails beside one that parsed is not lost: the notice names it, and a coverage report that failed leaves its `failed` capture whether or not another parsed. A report is read as UTF-8 or, by its BOM, UTF-16 (PowerShell's redirection); other bytes make it unreadable (a failed read), not missing. A script worker that can't start fails the parse as oxplow's own (`failed_in_oxplow`), which the collector's health doesn't count. A path new since a run started that holds the bytes of a path now gone is a rename: none of its lines are changed lines (found by content hash, so a rename that also edits counts as new). An lcov file in two records is both (lines unioned, counters added); clippy findings are one per code, file, line and message, so `--all-targets` doesn't count a lib's warning twice.

**What isn't a test run.** The command is split into sub-commands on
shell operators; a sub-command led by a read-only executable (`grep`,
`echo`, `cat`, …) only mentions a pattern, a heredoc's body is data (a
script fed to `python3 -`, a file written with `cat > f <<EOF`) and is
left out, a comment is skipped (its apostrophe quotes nothing), and a
`--no-run` invocation only builds. One that only names a tool runs nothing
(`only_names`: `pip install pytest`, `git add`, `which`, `pkill`), nor does a
file named after it (`jest.config.js`). A quoted text is no command unless
something runs it: a shell's `-c`, `eval`, a `"$(…)"`, or a quoted
argument of a `COMMAND_RUNNERS` program (`ssh`, `nix-shell --run`,
`watch`, …); the command's own words are looked at first (what the shell is
given left out), so a shell's name that is an argument
(`go test ./internal/sh -count=1`) hides nothing. Each of these used to
fire the nudge.

**The runner itself wrote no report.** When the run was the project's
own `command` or `fastCommand` and still no report appeared, it never got
to the tests (a compile error, a timeout, a pipe cut short); naming the
runner again adds nothing, so no nudge fires and the request's one nudge
stays for a run that needs it.

**Anti-nag:** the nudge fires at most once per request — a durable one-shot
mark (`once_mark`, `claim_once`; the next request is fresh), so a daemon restart doesn't re-arm
it. The *fired* nudge itself is persisted for review and delivery — see
Nudge persistence below.

## Commits get no nudge of their own

`on_shell_run` looks only for test and analysis runs: a `git commit` is
neither, so it returns at once (the revert/token-waste leg was removed, 2026-11-10). There is **no commit-hygiene guard**: a
post-commit "these files aren't part of this request's changed set" advisory
used to fire here.

The reasoning for removing it, worth keeping: attribution nudges earn their
keep by disentangling **concurrent** work — which changes belong to which
piece of work while several are in flight. A commit has one actor that has
already decided what to include, so there is nothing left to disentangle and
the nudge is just oxplow getting in the way. It also carried a hardcoded
`docs/` check that warned about *this* repo's `.github/workflows/docs.yml`
auto-deploy — the kind of assumption about a project's layout that a
general-purpose tool must not make.

## Nudge persistence

Advisories and missing-report notices are persisted in `agent_nudge`.
Agent-directed advisories can be delivered through a tool hook.
Missing-report notices use the person audience and appear in Alerts.
They are recorded after the durable dedup gate, so a repeated trigger
does not add another notice.


## Adding a new observation kind

1. Pick a `kind` string and a `payload_json` shape (parsed in TS / by the
   agent — opaque to Rust, so no migration to enrich it).
2. Record the run as a capture whose `detail_json` envelope carries that
   kind, with the right `provenance` and a snapshot pin, and map the envelope
   kind where the `request_analysis` asset builds observations — the asset
   then stores it with the request's other rows.
3. Surface it on the request-review UI (it reads `v_request_observation`).

Prefer `observed` over `asserted` wherever oxplow can compute or parse the
fact itself — that's the difference between an understanding surface and a
dashboard of numbers nobody trusts.

## Pluggable parsers (report collectors)

Report parsing is a **two-layer** design so a new format is a report
collector + a small script, never a Rust change (`crates/oxplow-script/`):

1. **Container parse (host-owned).** The host reads the report file(s) and, per
   the collector's declared `input`, normalizes the bytes into a generic JSON
   value via shipped helpers. Scripts never touch the filesystem — that's what
   keeps an in-process parse deterministic and `observed`-eligible.
2. **Field mapping (collector-owned).** A *collector* maps that value into its
   kind's typed output. There is **never a formless observation** — every
   collector declares a `kind` (`coverage` | `test` | `analysis`) with
   a fixed output schema. The genericity is in this uniform definition mechanism
   over typed kinds, so a future kind (perf, structure-map, …) is a new
   `CollectorKind` plus parsers that target it — not a new subsystem.
   (`analysis` was added exactly this way: a new `CollectorKind`, the
   `AnalysisReport` typed output, and clippy/eslint jaq parsers (now the packs') — no
   new store, IPC, or subsystem.) The metric substrate's author-able
   producers are not a `CollectorKind`: they are **fact collectors** (a
   `collectors:` entry with `facts:`, P7.B3 — they were a `gauge` kind
   until then), run by the fact engine through the same jaq/starlark/exec
   tiers; see [metrics.md](./metrics.md).

**Transform tiers** (trust/preference order): `jaq` (jq, pure Rust — primary,
JSON→JSON reshaping), `starlark` (general/imperative; note: standard Starlark
forbids recursion + `while`, so deep tree-walks are impractical — jaq suits XML
better), `exec` (external process, JSON stdin→stdout — the escape hatch; can do
I/O, so it's tagged lower-trust, and **loads only when its extension declares
`process.run`**, which a person approved when they deployed it on
this machine (see architecture.md → "A repo's config never runs a program
without a deployed permission").

**Containing scripts.** Every Starlark and jaq run — a report parser, an
entity or fact collector, a command or effect script,
an event upcast — runs
in its own **script worker process** (`oxplow-script-worker`, a sidecar
beside the oxplow executable; `oxplow_script::worker` and `::workers`),
never on a thread of the host. The host (`ScriptWorkers::run`, one per
process: `workers::shared()`) sends the run over NDJSON with the
**services it was given** — any of the tree, a model and the scopes
(`workers::Hosts`, `ScriptRun::with_tree` / `with_ai` / `with_scope`;
the worker's `worker::Given` flags; one `runtime::Hosts` in the
evaluator, each builtin taking its own and one whose service is missing
naming the need, `oxplow_domain::service::undeclared`) — answers its
`scope(…)` and `ai_*` calls on the calling thread (a command's transaction
stays there), and enforces a `Budget` (`oxplow_domain::run`): the time answering is left
out of its `timeout` and counted in its `ceiling`. The one call the host answers itself
is `CallKind::Parse`: the parse results `code_metrics`, `markers` and `ast_query` share across runs
(a file is parsed once per sweep, keyed by content hash; `.context/performance.md`). Past either, or when
its run's `Cancel` is set (every collector, command, effect, policy and
fact-collector script is passed its run's), the worker is **killed and reaped** (`CollectError::Timeout` /
`Cancelled`); a run whose live allocations pass its cap is ended by the
worker's counting allocator (`worker::MemoryCap`, exit code 3,
`CollectError::MemoryExceeded`); a worker whose host is gone exits on its
own (Unix: its parent changed; Windows: it waits on a handle to the
host's pid, which the host passes as `--parent-pid`, and leaves at once
without one). At most `oxplow.scripts.maxConcurrent` run at once (default `min(4,
available parallelism)`); one more waits for a slot (counted in its
ceiling). `oxplow.scripts.memoryMb` is the cap (default 512). Both are
registered settings supporting every level, applied at boot and on change
(`config_reactors::apply_script_limits`). A finished run reports its CPU
time and peak bytes (`workers::Ran`). The engines themselves
(`runtime::run_jaq`, `run_starlark_inner`) run only inside the worker;
the built-in metrics' and report parsers' unit tests call them directly.
`exec` was already a child process and keeps its own kill
(`run_exec`, below). A missing worker binary is an error
(`CollectError::WorkerDied`), never an in-process fallback;
`scripts/test-prereqs.sh` builds it before every test run.

**`exec` is the one tier whose budget actually STOPS the work**: a
child process can be killed, so `run_exec` enforces the deadline with
`try_wait` + `kill` rather than detaching. It also drains stdout and stderr on
their own threads while writing stdin from a third. Doing that in sequence —
write the whole report, *then* `wait_with_output` — deadlocks any streaming
filter the moment a pipe buffer (~64 KB) fills: the child blocks writing
stdout, so it stops reading stdin, so the parent blocks writing. Reproduced
with multiple MB through `cat`, and it had no budget to break out of it.

> ### History: budgets that only bounded the caller's wait
>
> Until the script worker, `run_sandboxed` ran a script on a thread and
> `recv_timeout`'d; Rust can't kill a thread, so an overrun was **detached and
> kept burning a core**, and a retry (the coverage ride-along has one) meant
> two on the same input — 142 threads at ~58% CPU when it was caught. A
> timeout was a diagnostic, not a limit. Workers made it a limit; the lessons
> below about *sizing* a budget still hold.
>
> **This same shape of bug has now bitten three times** — a fixed timeout sized
> for a small input silently killing whole-workspace work, and reporting it as
> nothing rather than as a failure:
> 1. tree scans (then "gauges") timed out at 5s on every full-tree scan and wrote nothing
>    (`oxplow.ts.console_calls` read 0 against 137 real calls).
> 2. the 5s *hook response* budget cancelled the coverage step after
>    the junit ingest on EVERY run, naming "a multi-MB lcov parse" as the cause.
>    Fixed by detaching the recording from the hook response…
> 3. …at which point the same multi-MB lcov parse died at the 5s
>    *sandbox* budget instead: one layer down, and **intermittent** rather than
>    total. The real parse takes ~2.8s against a 5s budget, so it failed only
>    under load — `metric_capture` showed **11 `done` (196 facts each) against 7
>    `failed`**, i.e. ~39% of runs silently lost their coverage. The lcov parser
>    was also quadratic per file (`+= [$n]` in a `reduce` copies the growing array
>    — one 4783-line file cost ~11M element copies); it's `map`-based and linear
>    now, pinned by `lcov_parser_cost_stays_linear_in_lines_per_file`.
>
> The lesson for any new budget: **size it against a whole-workspace report in a
> DEBUG build** (the interpreter runs ~6x slower there, and that's what developers
> actually run): an honest script that trips a budget now loses its run.
>
> **And a lesson about reading the evidence:** was first written up as
> "coverage never got a fact", borrowing the wording. One `GROUP BY status`
> over `metric_capture` disproved it. *Intermittent* was the stronger clue anyway
> — a marginal budget fails under load, which is exactly what a 60/40 split looks
> like, whereas "never" would have pointed somewhere else entirely. When a
> producer looks broken, **query `metric_capture` for its `status` mix before
> describing the failure**; "always" and "sometimes" have different causes.

**Container `input` kinds** — how the report is pre-parsed before the
transform (all yield a JSON value): `text` (raw string), `json`, `xml`
(explicit ordered tree `{tag, attrs, text?, children}`), `lcov` (array of
records, each key→array), `lines` (array of strings). `exec` always receives
raw content on stdin (ignores `input`).
The script worker parses it (`ToWorker::Run { parse }`), under its memory
cap: the daemon sends only the text. A parsed report is many times its
text (about 20× for junit XML), and parsed in the daemon a report of a few
hundred MB grew it past 6 GB while the worker's 512 MB cap watched.

**Starlark host builtins.** Beyond the pre-parsed `input`, a Starlark script
can call the layer-1 helpers directly as globals —
`parse_xml`/`parse_json`/`lcov_records`/`lines`/`regex_find`/`xpath` — so it can
self-parse raw text (set `input: text` and parse inside `transform`).
`md_text(value, limit = 300)` goes the other way: text someone else wrote
(an agent's answer) as one line of markdown that renders as
itself — whitespace runs one space, markdown's punctuation escaped, cut
with an ellipsis at `limit` characters — for splicing into a comment or
checklist an effect or command handler writes. These are
Starlark-only: **jaq can't call host functions**, which is why the bundled jaq
parsers pre-parse via `input` instead. (Standard Starlark forbids recursion +
`while`, so deep tree-walks are still awkward there — for XML, jaq remains the
easier fit.)

More globals back **fact collectors** (the metric substrate's author-able
producers — see [metrics.md](./metrics.md)); what a script may call is
the services it declares (extensions-permissions.md "Services": a fact collector
implies `tree.read`; an entity collector reads the tree when it declares
it):
- `ast_query(text, language, sexpr)` → a flat `[{capture, text, start_row,
  start_col, end_row, end_col}]` list. Parses `text` with the named tree-sitter
  grammar (`rust`/`typescript`/`tsx`/`javascript`/`python`/`go`/`java`/`c`/`cpp`/
  `clojure`) and runs the S-expression `sexpr`. Pure (text inline →
  deterministic → `observed`); backed by `oxplow-code-metrics` (`ast`/`parse`/
  `query`). Flat by design so no Starlark recursion is needed.
- `files(glob)` → `[{path, text}]` of the **snapshot** files matching `glob`,
  from the run's `TreeHost` (the `tree.read` service: the host ships the
  map to the worker before the run, `ScriptRun::with_tree`). Empty when no
  file matches; a run not given the tree is refused ("`files()` needs
  `tree.read` in this script's `needs`"), never answered `[]`, as are
  `source_files()` and `duplicate_blocks()`. The snapshot is
  content-addressed/immutable → determinism + `observed` trust hold. A
  fact collector's `report:` is pre-parsed by `parse_report`.
- `code_metrics(text, language, path)` → per-function `[{name, id, uri,
  container, kind, complexity, length, parameter_count, start_line, end_line, visibility, has_doc}]` via
  `oxplow-code-metrics`. `has_doc` is per-language doc detection
  (`LanguageSpec::doc`): a doc comment immediately preceding the item —
  `///`/`/**`/… by prefix, NOT a plain `//` (except Go, where any preceding
  comment is the doc) — or a Python/Clojure docstring. Backs `oxplow.doc_coverage`.
- **The language-agnostic layer** — for metrics that are the
  *same concept across languages* (TODOs, complexity, …), a metric shouldn't
  name a language. Two globals make that possible:
  - `source_files()` → `[{path, text, language}]` — every **recognized** source
    file from the host (filtered by the run's languages, `Languages::is_supported_path`),
    each tagged with its detected `language`. This is the reader: a script sweeps
    it and never writes a glob or names a language.
  - `markers(text, language)` → `[{line, kind, text}]` — TODO/FIXME/HACK/XXX/BUG
    comment markers, comment-aware via the grammar.
  Per-language knowledge (grammars, extensions, comment scanning) lives in
  `oxplow-code-metrics`; metrics are defined once on these globals (the
  `metrics/code/*.star` set in `oxplow-script`). Adding a language → no metric changes.

**Output schemas** the transform must produce:
- coverage: `{ "files": { "<path>": { "instrumented": [<line>…], "covered": [<line>…], "branchesFound"?: <n>, "branchesHit"?: <n>, "functionsFound"?: <n>, "functionsHit"?: <n> } } }` — branch/function are optional **counts** (a line holds several branches; functions are named), default 0 = "no such data for this file". lcov emits them from `BRF`/`BRH`/`FNF`/`FNH`; jacoco from the sourcefile `<counter type="BRANCH"/"METHOD">`; cobertura branch from per-line `condition-coverage="H% (a/b)"` (direct `<lines>` only, so method `<lines>` don't double-count) and function from `<method>` `line-rate`. cobertura also emits `sources` (its `<sources><source>` texts, in order; optional in the shape, default none): coverage.py and coverlet write a class's `filename` relative to one of them. `CoverageReport::relative_to` reads a relative path under the first source (relative ones under the checkout) it is a file in, and else as written: a source that holds the file but is outside the checkout (a sibling checkout, an editable install) drops it, not this project's file; a source no folder on this machine holds the file under (a container's mount, `/app`) leaves the path as the report has it.
- test: `{ "suites": [ { "name", "cases": [ { "classname", "name", "status": "passed|failed|skipped", "timeMs"?, "message"? } ] } ] }`. Once old enough for detail compaction (metrics.md, the compaction box) a run keeps its counts and only its **failed** cases, and its envelope says `"compacted": true`: an old run's passing cases are gone from `v_test_case`, its failures and `v_test_run` row stay (the request outcome reads them). `message` is a **failed** case's only: what its report said went wrong (junit: the `<failure>`/`<error>` `message` attribute, then its body, which is the assertion and where it happened), kept in the capture's `detail_json` and read as `v_test_case.message` so a flake can be diagnosed after the report file is overwritten. It is bounded: each message is cut at 4,096 bytes (`MAX_MESSAGE_BYTES`, on a character boundary, ending in `…`), and a run keeps 64 KB of them in all (`MAX_MESSAGE_BYTES_PER_RUN`): later failures keep their status and no message. The host applies the caps (`runtime::TestReport`'s conversion), so a project's own parser is bounded too
- analysis: `{ "findings": [ { "path", "line"?, "column"?, "severity": "error|warning|info|note", "rule"?, "message" } ] }`
- fact collector: `{ "facts": [ { "measure", "value", "subject"?, "path"?, "line"?, "rule"?, "severity"?, "detail"?, "num"?, "den"?, "dims"? } ] }` and nothing else — `facts_of` refuses any other output (the old `samples`/`findings` channels are gone, P7.B3). See [metrics.md](./metrics.md). Facts are the durable atomic grain of the inverted substrate: each is bound to a defined `measure` (which must be in the collector's `facts:` allow-list) and re-aggregated by a metric *spec* at read time. `num`/`den` are optional ratio components (a `ratio` spec re-derives Σnum/Σden). `severity` (`error | warning | info | note`; another word fails the run) is a lint-like fact's `severity` column, what the change review ranks a finding on a changed line by (error → high, warning → medium, info/note → info, none → medium). `rule` populates the fact's `rule` column (the `oxplow.rule` dimension — the per-language idiom collectors tag each `oxplow.ast_hit` fact with the idiom slug there). A fact on an **undefined** measure — or one outside the collector's `facts:` — is a declare-to-collect violation: the run **fails**, naming the measure, and writes nothing (it used to drop the fact behind a run reported "ok"). A measure not yet in the catalog makes the run reseed it once first, so an extension added while oxplow runs is never failed by its collector winning the race with the catalog's reseed.

The two analysis parsers of the Rust and TypeScript packs are the canonical
templates (`extensions/oxplow-rust/collectors/rust/clippy.jq`,
`extensions/oxplow-typescript/collectors/ts/eslint.jq`: the packs' own jaq
collectors, `runtime: jaq`): `clippy.jq`
(`input: lines`; `fromjson?` per line tolerates non-JSON lines, keeps
`reason=="compiler-message"`, picks the primary span, maps `level` →
severity) and `eslint.jq` (`input: json`; severity `2`→error / `1`→warning,
null `ruleId` → no rule).

### Authoring a parser

Declare a report collector with its own `entry` — no recompile. The
**script lives in its own file** (relative to the extension folder, e.g.
`collectors/clover.jq`; absolute paths and `..` are rejected), not inline in the yaml. The entry and the report `path` are
also resolved through every symlink before anything is read (`inside`): an
entry that lands outside its extension's folder (its deployment, wherever
that is) or a report that lands outside the checkout is refused, so a repo
can't point a collector at a file of the person's. Example: a Clover (XML) coverage
parser in jaq:

```yaml
# .oxplow/extensions/oxplow-custom/extension.yaml
collectors:
  - id: tests.clover
    records: coverage            # tests | coverage | analysis
    runtime: jaq                 # jaq | starlark | exec
    entry: collectors/clover.jq
    report: { path: target/clover.xml, format: xml }   # text | json | xml | lcov | lines
    on: { run: test }
```

```jq
# .oxplow/extensions/oxplow-custom/collectors/clover.jq — input value (.) → coverage output schema
{ files: reduce ([.. | select((type=="object") and (.tag=="file"))][]) as $f
    ({}; . + { ($f.attrs.path): {
        instrumented: [ $f | .. | select(.tag?=="line") | (.attrs.num|tonumber?) ],
        covered:      [ $f | .. | select((.tag?=="line") and ((.attrs.count//"0")|tonumber? // 0)>0) | (.attrs.num|tonumber?) ] } }) }
```

The host reads the script (it still does no I/O, so determinism holds). For
`starlark`, point `entry` at a `.star` file defining `def transform(input): …
return {…}` (the host appends the `json.encode(transform(...))` call; the
`json` stdlib **and** the `parse_xml`/`parse_json`/`lcov_records`/`lines`/
`regex_find`/`xpath` host builtins are available, so a Starlark parser can
self-parse raw `format: text`). For `exec`, `entry` is the program to spawn
(executable, with a shebang); it gets the raw report on stdin (so it takes no
`format`) and must print the kind's JSON to stdout.

The bundled parsers in `crates/oxplow-config/src/parsers/*.jq` are the
canonical templates; each is pinned by tests of its output over a real
report (`crates/oxplow-script/src/lib.rs`).

### Report-derived RATIO metrics (a fact collector, not the ride-along)

A tool that emits a whole-project **ratio** (not line-sets/findings) — e.g. TS
`type-coverage`'s `--json-output` (`{correctCount, totalCount, percent}`) — is a
**fact collector** with `report: { path, format }`, NOT a report collector
(`records:` reads only the `tests`/`coverage`/`analysis` kinds).
The fact engine reads the report, parses it per `format` (`parse_report`) and
hands it to the jaq/starlark script as `input.report`; the script returns a
`{facts:[{measure, value, num, den}]}` ratio fact. dogfoods this as
the `repo.scan_type_coverage` collector → `repo.type_coverage`
(`.oxplow/extensions/oxplow-custom/collectors/type_coverage.jq`, `format: text` +
`[… | try fromjson catch null][0]` so a missing report yields no facts rather
than failing the collector. **jaq gotcha:** `"" | fromjson` emits *nothing*
(no error, so `try … catch` never fires) where jq raises; a script whose
binding comes up empty produces no output and the run fails "jaq produced no
output". Gather the parse into an array and take `[0]`. Report at
`target/type-coverage.json`, regenerated by the
`type:coverage` package script). **Two TypeScripts on purpose:** `apps/desktop`
typechecks with TS 7 (the native compiler, no JS API), but `type-coverage` is
built on the JS compiler API, so it's a pinned root devDependency whose
`typescript` peer resolves to the root's `typescript@6` (the last JS release).
Don't run it via `bunx type-coverage@latest` — bunx auto-installs the newest
`typescript` as the peer and it crashes on TS 7 (`ts.SyntaxKind` undefined).
`on: [snapshot.taken]` re-reads the report each snapshot — there
is no "report written" event, so a snapshot trigger (or `oxplow.collector.sync`
by hand) is how this fact collector runs.

## Authority for external report parsers

Project `exec` parsers need their extension's `process.run`; they
run with the person's file, network and process authority, which oxplow
doesn't confine (there is no execution tier). The parser carries a
host-owned live authority guard, checked at launch, every 10 ms and before returning output. Execution
clears inherited environment, drains capped output and kills ordinary process
children on exit, cancellation or deadline (Unix owned process groups; other
platforms just run it). Contained/bundled parsers retain their existing
execution behavior. Low-level `Collector::exec` requires `with_authority`.
Project fact programs use the same controlled runtime. External
extension fact programs lack a credential/environment host and are refused
explicitly; use contained scripts or project programs.

Project parsers and fact programs execute from the extension's immutable
deployment, so the code that runs is the code a person approved when they
deployed it; a working-tree edit changes nothing until it is deployed.
`OXPLOW_PROJECT_DIR` identifies the original checkout for data access;
`OXPLOW_CODE_DIR` identifies the code root. Live guards recheck the live
owner before launch, while it runs and before output returns.
