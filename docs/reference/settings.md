# Settings

Settings groups registered core and extension preferences by category. Each
category uses forms for its values and shows their origins. Operational pages
for agents, providers and extensions manage their running resources. The agent can change them through the
same commands as the app.

## Levels and storage

A setting resolves from the first level that provides a value:

1. **Local** — `local.yaml` in the project's local-state folder under oxplow's home (never in the project), for this person and project.
2. **Project** — `.oxplow/project.yaml`, shared with the team.
3. **Global** — `global.yaml` in oxplow's user configuration directory.
4. The registered default.

Every setting supports every level. Objects and arrays are complete values;
levels do not merge their contents. Removing an override restores inheritance.
The global directory is `~/Library/Application Support/net.voxland.oxplow/` on macOS,
`%APPDATA%/net.voxland.oxplow/` on Windows, or `~/.config/net.voxland.oxplow/` on Linux;
`OXPLOW_HOME` overrides it.

Files contain flat maps of fully qualified keys:

```yaml
# .oxplow/project.yaml
oxplow.snapshots.retentionDays: 14
oxplow.testing.command: make test-report
oxtask.tasks.workflow: person_files
```

Use `oxplow.config.get { key }` for the effective value, or add
`level: local`, `project` or `global` to inspect one override. Set with
`oxplow.config.set { key, value, level }`; remove with
`oxplow.config.unset { key, level }`. Writes require an explicit level and
validate the setting's schema. `oxplow.config.list_keys` lists definitions.
For several ordinary settings at one level, `oxplow.config.update { level, set,
unset }` validates the whole batch and replaces the YAML file once. Secret
settings are changed individually, and nothing reads one back: `get` says whether
it is set and shows its last characters.

Capability choices use scalar keys such as `oxplow.activeProviders.snapshots`.
Clearing a local choice restores the project or global choice for that capability.
Settings shows project overrides even when local values take precedence.


## Secrets

Secret settings (API keys, tokens) use these same levels and commands. Their
values are never in a settings file. Oxplow keeps them encrypted in
`secrets.sqlite`, in its configuration directory, and shows only whether one is
set, where it comes from and its last characters. Committing `project.yaml`
shares no secret: one set at the project level is for this project on this
machine.

One key encrypts them all. Oxplow looks for it in this order:

1. `OXPLOW_SECRETS_KEY_FILE`: the path of a file that holds the key.
2. `OXPLOW_SECRETS_KEY`: the key itself.
3. The system keychain (macOS Keychain, Windows Credential Manager, Linux Secret
   Service). Oxplow makes a key and keeps it there when you save your first
   secret, so on a desktop there is nothing to set up.

On a server without a keychain, make a key file and give its path to the oxplow
process:

```sh
(umask 077 && openssl rand -hex 32 > ~/.oxplow-secrets-key)
export OXPLOW_SECRETS_KEY_FILE=~/.oxplow-secrets-key
```

The key is 64 hexadecimal characters. A password is refused. The agents and
programs that oxplow starts do not get these two variables.

Oxplow 0.10 and older kept each secret as its own keychain item. This version moves
them into the file when it starts. macOS can ask you to allow that. An older oxplow
does not find secrets that were moved.

Keep the key, or a copy of it, in a safe place. Without it the secrets can't be
read: oxplow says so and does not start a second key. If the key is gone, remove
`secrets.sqlite` and set the secrets again. The same file with the same key gives the
global secrets on another computer too; one set at the local or project level belongs
to that project on that computer, so set it again there.

The encryption protects the file: a backup, a copy or a synced folder shows no
secret. It does not protect them from a program that runs as you and can read the
key.

Old nested project configuration, `personal.yaml`, `ai.yaml` and
`instances.yaml` are not read or migrated. Use the registered keys in the new
files when converting an existing project.

## Project state

The database, snapshots, local settings (`local.yaml`), extension runtime
state, installed language servers and oxwiki pages live in the project's
local-state folder under oxplow's home, not in the project. They are separate
from settings. The project keeps only what the team shares: `.oxplow/project.yaml`
(commit it), `.oxplow/.gitignore` and extension sources. Do not ignore all of
`.oxplow/`: oxplow's own `.gitignore` keeps `project.yaml` visible and ignores
the rest until you share an extension.

## Settings worth knowing

### Writer thread

Per-stream. Exactly one thread is the writer. Other threads are
read-only. Right-click a thread in the navigator → **Make writer**.
Switching kicks any in-flight write attempt on the old writer
back through the hook (which fails it cleanly).

### Stream and thread custom prompts

Each stream and thread has its own settings page (open from the
context menu → Settings) with a custom prompt field appended to the
agent's system prompt at launch. Use it for stream-specific
framing ("you're on the migration branch, priority is not
breaking schema") or thread-specific framing ("research only —
never edit").

### Agents

Open **Settings → Agents** to enable or disable each registered harness and edit
its declared launch preferences. For example, `oxplow.agents.codex.enabled`
controls whether Codex is offered for new sessions, and
`oxplow.agents.codex.effort` controls its declared effort preference.

Agent choices are alphabetical. A new thread opens the session picker, which
remembers your last successful selection without starting an agent automatically.
You can disable every harness. Existing sessions keep their selected harness.

Built-in harnesses launch Claude Code, Codex, or OpenCode. Each uses its own
login; oxplow's direct AI API keys are separate. The CLI must be installed and
available on `PATH`. See [Agents](../guide/agents.md).

### Snapshot retention

Snapshot **content** is expired on a 24-hour schedule
(orphaned blobs in the project's local-state folder are GC'd at the same
time). Tune the retention window from the project's settings
page if the default doesn't fit (most users never touch this).

### Keeping snapshots

Settings → Capabilities chooses how snapshots are kept:

- **Keep every version** (the default) reads any file at any point in
  its history; the blob store grows with your edits, trimmed by the
  retention window above.
- **Track changes only** records what changed at every point and keeps
  no file contents: what changed, never what it said, and no blob store
  growth. Anything that needs a file's text from a past snapshot (diff
  coverage, the search index, code-quality scans and metrics over
  snapshots, knowledge page drift, change analysis) is skipped with a note in the
  log, and a read of such a file says the snapshot kept no contents. It
  applies from the next snapshot on; nothing already kept is deleted.
  It is offered by the bundled extension, so it appears once that is
  enabled.

### Registered core keys

Some frequently used settings and defaults (all support local, project and global overrides):

| Key | Default | What it does |
| --- | --- | --- |
| `oxplow.projectName` | the directory name | Display name for the project. |
| `oxplow.snapshots.retentionDays` | `7` | Days to keep snapshot *content*. `0` disables expiry entirely. |
| `oxplow.metrics.retentionDays` | `0` | Days to keep raw metric facts. `0` means **keep everything** — pruning is opt-in. |
| `oxplow.metrics.detailMaxPerProducer` | `100` | Keep each run's drill-in payload (`detail_json`) for only the newest N runs *per producer*. `0` disables the cap. |
| `oxplow.metrics.detailRetentionDays` | `30` | Also drop drill-in payloads older than this many days. `0` disables. |
| `oxplow.snapshots.maxFileBytes` | `5242880` (5 MiB) | Files larger than this are recorded but their bytes aren't stored. A raised limit holds from the next change; an unchanged file that now fits is stored at the next start. |
| `oxplow.scripts.maxConcurrent` | `min(4, CPU cores)` | How many script workers run at once, across collectors, effects, command scripts and the rest. A run past it waits for a slot. Minimum `1`. |
| `oxplow.scripts.memoryMb` | `512` | The memory one script worker may use, in MiB, before it is stopped. Minimum `64`. |
| `oxplow.injectSessionContext` | `true` | Whether oxplow prepends the session-context block (stream / worktree / branch / thread) to the agent's prompt. |
| `oxplow.agentPromptAppend` | *empty* | Free text appended to every agent system prompt for this project. |
| `oxplow.agents.<harness>.<option>` | declared by the harness | One independent agent preference, such as `oxplow.agents.opencode.model`. |
| `oxplow.ai.roles.<role>` | *unset* | One atomic [AI role](../guide/ai-models.md) binding: `{ provider: openrouter, model: openai/gpt-5-mini }`, with optional `restrict: [tools, sql, streaming, images]`. Each role inherits independently. Extension profile keys end in `<namespace>.<profile>`. |
| `oxplow.ai.<provider>.enabled` | `false` | Enable the one connection for a declared AI provider. |
| `oxplow.ai.<provider>.baseUrl` | empty | Override that provider's default endpoint. |
| `oxplow.ai.<provider>.apiKey` | *unset* | Secret API key, bound to the endpoint where it was saved. |
| `oxplow.lsp.servers` | *empty* | Per-project language-server pins. |
| `oxplow.iconTint` | *unset* | Hex colour composited behind this project's app icon, so concurrent windows are tellable apart. See below. |
| `oxplow.extensions.<name>.enabled` | `false` | Enable one extension. Foundation is required and always on. An extension may turn itself on (`enabled_when`) by writing its local switch; setting it either way stops that. |
| `oxplow.extensionSources` | *empty* | Where an extension's source is when it isn't `.oxplow/extensions/<name>/`: `{ <name>: <folder> }`. |

A development build runs each of oxplow's own extensions whose source the
project has (named in `oxplow.extensionSources`, or in
`.oxplow/extensions/<name>/`) from that source. A release build always runs
the copies built into it.

The old aggregate provider, role, agent and extension-list keys are unregistered.
There is no automatic migration: choose each replacement preference explicitly.

#### `oxplow.iconTint`

Several oxplow windows open at once look identical in the Dock. `oxplow.iconTint`
paints a colour behind this project's icon:

```yaml
oxplow.iconTint: "#c2410c"
```

Accepts `#rrggbb`, the `#rgb` shorthand, or either without the `#`. A value
that isn't a colour is a startup error rather than a silent no-op. Omit the key
to leave the stock icon alone.

**macOS only** — it's a no-op elsewhere. It changes the Dock icon of the
running app; it does not alter the installed `.app` on disk, so it applies
equally to a release build and a `cargo`-built one.

Extension declarations for measures, collectors, metrics and dimensions
are covered in [Metrics](../guide/metrics.md), which
also explains why you normally let the agent write them rather than
editing them by hand.

### Metric retention vs. detail compaction

These two do different things, which is why their defaults differ.

`oxplow.metrics.retentionDays` **deletes** old captures, and their facts go with
them — so a metric's history gets shorter. That's a real trade
(per-test drill-down, flakiness horizon), so it defaults to `0` = keep
everything and you opt in.

`oxplow.metrics.detailMaxPerProducer` / `oxplow.metrics.detailRetentionDays` only
**compact**: they null out a run's `detail_json` — the verbatim payload
behind the request Tests/Coverage panel — while the capture and every one
of its facts stay. No metric value, trend point, or count ever changes,
which is why compaction is on by default. All you lose is the ability to
drill into an *old* run's per-file/per-test detail.

The count cap is the one that matters on a busy repo. That payload runs
~0.5 MB per coverage run, so a project running tests dozens of times a
day accumulates hundreds of MB in weeks — faster than any age window
catches up with. The age bound is the complement: it reaches a project
that has gone quiet, which a count cap never does. Set either to `0` to
disable it; a capture is compacted if *either* bound matches.

### Generated paths

Oxplow tracks every file in your project, with three exceptions: anything
under `.git/`, oxplow's own `.oxplow/` folder (your extensions and
knowledge pages are still tracked), and files you or a language pack mark as
**generated**.

**Your `.gitignore` does not decide this.** It says what git commits, not what
oxplow tracks. A local plan file that git ignores is still tracked, so it gets
Local History and request attribution like any other file. (Git views, such as
the Git panel's working changes, still show git's view.)

To stop tracking build output, give it the `build-output` kind in
`oxplow.files.kinds`:

```yaml
# .oxplow/project.yaml
oxplow.files.kinds:
  - { kind: build-output, glob: "site/**", label: Built docs site }
```

You can also right-click a directory or file in the Directory page →
**Mark as Build Output**. It adds the rule for you (`**/<name>/**` for a
folder, `**/<name>` for a file), and **Unmark as Build Output** removes it.
A marked folder leaves the listing at once.

Oxplow already counts these as build output, with no setup: what each
language pack that is turned on declares for its tools' output
(`node_modules/`, Rust's `target/`, Python's caches and virtual
environments, and so on), your OS's clutter files (`.DS_Store`), and what
your agent harness writes as it runs.

Code a tool wrote that you commit, such as API bindings, is the `generated`
kind: oxplow tracks it and reads its symbols, but leaves it out of metrics
and code-quality findings. `generated/` folders, `*.generated.*` and
`*_generated.*` files count as generated with no setup. To
override one of these rules, disable the extension or pack that declares it.

Tracked files are the ones fs-watch, snapshot capture, the startup sweep,
code-quality scans and every snapshot list view in the UI use. A change to
the rules takes effect with no restart: what is now out is recorded as gone,
and what is back is picked up again.

If a turn changes many files you did not edit, the agent is reminded to mark
that folder generated.

### Testing (tests & coverage)

The `oxplow.testing.*` settings say how your tests run; **report collectors**
read what a run writes and attach it to each request: the individual
tests, diff coverage and analyzer findings. Point a collector at a
report file your test run already emits; after each test run oxplow
sees, it reads the reports that run wrote, so a polyglot repo lights
up per stack. Run `/oxplow:configure` to wire this up automatically.

```yaml
# .oxplow/project.yaml
oxplow.testing.command: make test-report       # surfaced to the agent
oxplow.testing.fastCommand: make test-fast     # without coverage, for iterating
oxplow.testing.runPatterns: [pytest]           # extra test-run matches
oxplow.testing.agentHint: Run tests with make test-report.
```

The collectors are declared in the project's own extension, not in
`project.yaml` (which takes no `collectors:`, `measures:`, `dimensions:`
or `metrics:` definitions, only `use:` entries and `enabled: false`
markers). Create `.oxplow/extensions/oxplow-custom/extension.yaml` with a
`manifest: 2`, `name: project` and `intent:` header when it is missing:

```yaml
# .oxplow/extensions/oxplow-custom/extension.yaml
collectors:
  - { id: tests.rust_coverage, records: coverage, entry: "oxplow:lcov", report: { path: target/coverage/lcov.info }, on: { run: test } }
  - { id: tests.rust_junit, records: tests, entry: "oxplow:junit", report: { path: target/nextest/default/junit.xml }, on: { run: test } }
  - { id: tests.desktop_junit, records: tests, entry: "oxplow:junit", report: { path: apps/desktop/test-report.xml }, on: { run: test } }
```

`records` is `tests`, `coverage` or `analysis`. The bundled parsers are
`oxplow:junit`, `oxplow:lcov`, `oxplow:cobertura` and `oxplow:jacoco`: the
formats of the test and coverage tools. A parser for a tool's own output
(clippy's, ESLint's) is its language pack's: a jaq file in the pack, named by
`runtime: jaq` and `entry:`. Coverage numbers come only from
oxplow parsing the report, never from the agent, so they stay
trustworthy. Settings → Data shows each collector's last outcome. Open
a collector's data page to see its recent runs and parse errors. Three
consecutive parse failures disable the collector until you enable it again.

#### A report format with no bundled parser

Give the collector its own parser — no recompile, no change to oxplow.
A parser is a small script that maps a report into oxplow's
coverage/test/analysis shape:

```yaml
# .oxplow/extensions/oxplow-custom/extension.yaml
collectors:
  - id: tests.clover
    records: coverage
    runtime: jaq                        # jaq (jq) | starlark | exec
    entry: collectors/clover.jq         # the script file, relative to the extension folder
    report: { path: target/clover.xml, format: xml }   # pre-parse: text | json | xml | lcov | lines
    on: { run: test }
```

The script lives in its own file (`entry`, relative to the extension folder, e.g.
`.oxplow/extensions/oxplow-custom/collectors/clover.jq`; `report.path` stays
project-relative), not inline in the yaml. The host reads it and pre-parses the report for you
(per `format`), so the script only reshapes JSON. `jaq` (jq) is the
simplest for XML/JSON; `starlark` covers logic jq can't express; `exec`
runs an external program — `entry` is the executable — (raw report on
stdin, JSON on stdout) as a last resort. jaq and starlark run in-process
and sandboxed, so their output is trusted as measured; an `exec` parser
needs the extension to declare `permissions: [process.run]`, and its
output is flagged lower-trust in the UI.

An extension's permissions are what it may reach: programs (`process`),
hosts (`network`), credentials (`secrets`), models (`ai`), and so on. You
approve them when you deploy the extension (Settings → Extensions), and a
deploy that adds a permission asks again. `process` is declared, not
confined: a program reads and writes files as you, and its network is
confined only on macOS. `v_contribution_run` shows recorded contribution
runs and their permission decisions.

Ask the agent for the details: the `oxplow-collection` skill covers host
helpers, the exact output schemas and a worked example.

### LSP servers

Installs are **explicit**, not automatic. Use the **Language
Servers** section of the Settings page, or ask the agent: it proposes
the `oxplow.lsp.install_server` command, and the install runs once you
approve it. Nothing is fetched just because
you opened a file.

Servers install into the project's local-state folder under oxplow's home
(downloads are cached separately there), and the proxy hands the right
binary to whichever stream asked. Which server serves a file is
resolved by language id, not by root markers.

You can also pin servers per project under an `oxplow.lsp.servers` block
in `.oxplow/project.yaml`. If a server you need isn't packaged, use the Mason-backed installer
(**Language servers** in Settings).

### Theme

Dark only. Oxplow is dark-only on purpose — Monaco is pinned to
`vs-dark` and the UI tokens are calibrated for it.

### Telemetry

Off. Always. There is no telemetry to configure.

## Settings the agent can change

The agent can read and change registered settings through `oxplow.config.*`.
Ask for a specific level when it matters, such as “use this just for me”
(local), “share this with the team” (project), or “use this across projects”
(global). The app's specialized settings controls use the same service.

## Resetting

Remove the project's local-state folder under oxplow's home
(`projects/<id>/`; the `checkout.json` in it names the project) to reset a
project. Wipe the user-config
directory to reset everything. Both are safe; oxplow rebuilds
what it needs on next launch (your task history goes with
the project state, though, so don't do it casually).
