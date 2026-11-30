---
description: Set up oxplow collection — wire EVERY test stack in the project to emit standard-format coverage + test reports and declare them as report collectors in the project's own extension (.oxplow/extensions/oxplow-custom/extension.yaml) and the test commands in .oxplow/project.yaml.
---

Set up oxplow's **collection** so it can track which tests ran (the
individual tests, as a tree) and the diff coverage on each request's
changed lines. See the `oxplow-collection` skill for the standing
rules. Then:

## 0. Inventory EVERY test stack in the repo

A repo often has more than one — e.g. a Rust workspace **and** a
JS/TS frontend, or a backend + a separate e2e suite. Find them all
(look for `Cargo.toml`, `package.json`, `pyproject.toml`/`pytest.ini`,
`go.mod`, `pom.xml`/`build.gradle`, etc.). You will wire **each** one
to emit reports and declare **each** report as a report collector in
the project's own extension (`.oxplow/extensions/oxplow-custom/extension.yaml`, shared and committed; deploy it with `oxplow.extension.deploy { name: "oxplow-custom" }` when it is right) —
oxplow reads every collector a run's kind
triggers and keeps what that run wrote, so every stack lights up.

## 1. Make each stack emit a coverage report

For every stack, make a coverage report a **default of its normal test
run**, at a stable repo-relative path in a standard format oxplow
parses with a bundled parser: `cobertura` (XML), `lcov` (`.info`), or
`jacoco` (XML) — named `entry: oxplow:<name>`.

- **Rust** — `cargo-llvm-cov` with `--lcov --output-path target/coverage/lcov.info`. Parser `oxplow:lcov`.
- **Python (pytest)** — `--cov --cov-report=xml:coverage.xml` in `addopts`. Parser `oxplow:cobertura`.
- **JS/TS (jest / vitest / bun)** — enable the `cobertura`/`lcov` coverage reporter to a fixed path.
- **Java / Kotlin** — JaCoCo plugin + XML report goal in `pom.xml`/`build.gradle`. Parser `oxplow:jacoco`.

## 2. Make each stack emit a JUnit report

To show the **individual tests** (as a tree), make each stack's test
run also emit **JUnit XML** at a stable path:

- **Python (pytest)** — `--junit-xml=target/test-report.xml` in `addopts`.
- **JS/TS** — jest: `jest-junit` reporter; vitest: `--reporter=junit --outputFile`; bun: `--reporter=junit --reporter-outfile=…`.
- **Go** — `go-junit-report > target/test-report.xml`.
- **Rust** — the stock test runner can't emit JUnit; use **cargo-nextest** with `[profile.<name>.junit] path = "junit.xml"` in `.config/nextest.toml` (lands at `target/nextest/<profile>/junit.xml`).

Keep the tool's natural `classname` — oxplow builds the tree by
splitting `classname`+`name` on `::` / `.`.

Make the **smallest** change that makes each report automatic, and
leave the diffs for the user to review — these are committed files.

## 3. Record the test commands, and declare every report

The commands are registered settings. Set each value with
`oxplow.config.set { key, value, level: "project" }`; in
`.oxplow/project.yaml`, the same project overrides are flat namespaced
keys:

```yaml
oxplow.testing.command: "<command that runs the tests and writes the reports>"
oxplow.testing.fastCommand: "<the same without coverage, taking a filter>"   # optional
# Extra command substrings that count as a test (or analysis) run, on
# top of the built-in defaults (pytest, jest, go test, …):
oxplow.testing.runPatterns: [make check]
oxplow.testing.analysisPatterns: [make lint]
# Globs naming test files beyond the built-in conventions (spec/, it/ …):
# oxplow.testing.testPaths: ["spec/**"]
# Injected into every agent prompt:
oxplow.testing.agentHint: "Run tests with <command>."
```

Each report is read by a **report collector** under `collectors:` in
`.oxplow/extensions/oxplow-custom/extension.yaml` — one per report, across
**all** stacks. `project.yaml` no longer takes `collectors:`. Create the
file with this header when it is missing (keep any other blocks it
already has):

```yaml
manifest: 2
name: oxplow-custom
description: This repository's own collectors, measures and metrics.
intent:
  purpose: >-
    Measure what this repository cares about: its test, coverage and
    analysis reports, and any metrics of its own.
collectors:
  # Python (pytest)
  - { id: tests.py_coverage, records: coverage, entry: "oxplow:cobertura", report: { path: coverage.xml }, on: { run: test } }
  - { id: tests.py_junit, records: tests, entry: "oxplow:junit", report: { path: target/test-report.xml }, on: { run: test } }
  # Frontend (jest)
  - { id: tests.web_coverage, records: coverage, entry: "oxplow:cobertura", report: { path: web/coverage/cobertura-coverage.xml }, on: { run: test } }
  - { id: tests.web_junit, records: tests, entry: "oxplow:junit", report: { path: web/junit.xml }, on: { run: test } }
```

`report.path` is project-relative. `records` is what the report holds: `tests` (JUnit), `coverage` or
`analysis` (linter findings). `entry: "oxplow:<parser>"` names a bundled
parser: `junit`, `lcov`, `cobertura`, `jacoco`, `clippy`, `eslint`.
`on: { run: test }` reads the report after each test run oxplow
sees, when that run wrote it (an analyzer's report: `on_run: analysis`);
without a trigger it runs only by hand (`oxplow.collector.sync { collector: "oxplow_custom/<id>" }`). So a frontend
run uses the frontend reports, a Python run the Python reports, JUnit
merging into the per-test tree and coverage into diff coverage. You
never parse or report any of these numbers yourself — oxplow does, so
they stay trustworthy (`observed`, not `asserted`).

Each run is recorded as the collector's (Settings → Data shows the last
one). A collector whose report fails to parse three times in a row is
turned off until a person turns it back on.

## 4. (Advanced) A stack whose report oxplow can't parse

If a stack only emits a format no bundled parser reads, don't fall back
to asserting numbers — give its report collector its **own parser**: a
script that maps the report into oxplow's coverage/test/analysis shape,
run in-process (no recompile):

```yaml
# in .oxplow/extensions/oxplow-custom/extension.yaml
# A parser of its own reads the report file and can keep its text, so the
# extension says it reads files (the person approves it).
permissions: [files.read]
collectors:
  - id: tests.clover
    records: coverage
    runtime: jaq                        # jaq (jq) | starlark | exec
    entry: collectors/clover.jq         # the script file, relative to .oxplow/extensions/oxplow-custom/
    report: { path: target/clover.xml, format: xml }   # host pre-parse: text | json | xml | lcov | lines
    on: { run: test }
```

The script goes in its own file under
`.oxplow/extensions/oxplow-custom/collectors/` (`entry` is relative to the
extension folder; `report.path` stays project-relative), not inline in
the yaml. Prefer `jaq` (jq) — the host pre-parses the report
(`format`) so the script just reshapes JSON. Use `starlark` for logic jq
can't express, or `exec` (`entry` is the executable; the raw report on
stdin, JSON on stdout) as a last resort: a program needs the extension to
declare `permissions: [process.run]`, which a person approves when it
is deployed.
