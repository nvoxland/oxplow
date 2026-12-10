# Extensions

An extension is a folder under `.oxplow/extensions/<name>/` with an
`extension.yaml`. Everything it adds is declared there as data:
pages, datasets, collectors, commands, effects, providers and the rest.
Each of those is a *contribution*.

The goal is personal tools that agents can help you build, with useful
customizations shareable with a team and eventually more broadly. Core
provides the shared data and action contracts; an extension adds its own
analysis, presentation, integration, or workflow.

Repository code is untrusted regardless of who authored or shared it.
Declared permissions that a person approves at deploy, immutable deployments,
command gates, and component isolation provide guardrails. A script runs in
its own worker process, which oxplow kills when the script passes its time
limit or its memory cap. External-program isolation depends on the
platform; see [collector limits](../guide/pages.md#collectors-bringing-in-outside-data).

```sh
oxplow extension new extension my-review   # scaffold one that checks clean
oxplow extension check my-review           # every problem, as file:line
oxplow extension test my-review            # run its examples on a throwaway oxplow
```

`new` takes a kind instead of `extension` to start from that kind's
starter: `page`, `collector`, `command`, `effect`, `provider`,
`component`, `advisory`, `skill` or `panel`. A provider takes `--capability` for what it
implements: `snapshots` (the default; its
example marks a one-file tree under `fixtures/tree`; the `contents`
feature adds `read_at`),
`agent_harness` (a harness that tells its subagents apart also declares
the `subagents` feature; see the provider protocol) or `knowledge` (its example writes a page). Each
scaffold checks clean and passes `test` as written; an `advisory` or
`skill` has no example `test` can run (it runs pages, collectors,
commands, effects and providers), so `test` notes that and nothing more.

## Sources, deploying and sharing

An extension has a **source** (the files you edit) and **deployments**
(the copies oxplow runs). Nothing runs a source. An edit changes nothing
until you deploy it.

- The source is `.oxplow/extensions/<name>/`, or the folder that
  `extensionSources: { <name>: <folder> }` names in `.oxplow/project.yaml`
  or your local settings. `.oxplow/.gitignore` keeps a source out of
  git, so a new extension is personal.
- `oxplow.extension.deploy { name }` (or `oxplow extension deploy <name>`)
  copies the source into the project's local-state folder under oxplow's home and
  makes it live. It returns once the extension runs. If the extension does
  not load, the deploy fails and the old deployment keeps running.
  `oxplow.extension.rollback { name, to? }` makes an earlier one live.
- A source inside the project deploys only from the main checkout (the
  one the project was opened from), uncommitted changes included. A copy in
  another worktree is a draft: check and test it there; it deploys once the
  change reaches the main checkout's branch. A source outside the project
  has one copy and deploys from anywhere.
- Oxplow deploys nothing at start: it runs the deployments recorded on this
  machine. An extension that is on but never deployed here runs nothing
  until someone deploys it.
- `oxplow.extensions.<name>.enabled` controls one extension, resolving local,
  project, global, then default. Foundation is required and always on.
  An extension with `enabled_when` whose condition holds turns itself on by
  writing its local switch, unless a level already switched it.
  `oxplow.extension.enable` and `disable` write a local boolean; `remove`
  forgets its deployment and state while retaining source files.
- `oxplow.extension.share { name }` un-ignores source, writes project true
  and clears the local override; you commit the files. `unshare` writes
  local true and clears the project override.
- To use someone else's extension, clone it into
  `.oxplow/extensions/<name>/` (or point `extensionSources` at it), list it
  and deploy it.
- `oxplow extension check` and `test` read the source, so they need no deploy.

## Editor support

The scaffolded files start with a schema line, so an editor running
yaml-language-server (VS Code's YAML extension, for one) completes
keys and flags mistakes as you type:

```yaml
# yaml-language-server: $schema=https://nvoxland.github.io/oxplow/reference/schemas/extension.schema.json
```

Add the line to files you wrote by hand. The loader is still the
authority: `oxplow extension check` catches what a schema can't, like a
page whose loader reads one declared after it.

## `extension.yaml`

```yaml
manifest: 2
name: my-review          # must equal the folder name
description: Pages for reviewing agent work
intent:
  purpose: What question it answers, or what job it does
  examples:
    - { name: blocked, input: { page: blocked } }
```

- `manifest: 2` and `intent` are required. Unknown keys are errors.
- `intent.examples` are the inputs `oxplow extension test` runs, each
  with a fixture under `fixtures/<example>.yaml` saying what to expect.
- `version: 1.2.0` (`MAJOR.MINOR.PATCH`) and `engine: ">=0.7"` (the oxplow
  it targets) are optional.
- `enabled_when` says when oxplow turns the extension on by itself: `always`,
  or a map of `platform: [macos]` (`macos`, `linux` or `windows`) and
  `files: ['**/*.rs']` (the project has a file matching a glob). Keys combine
  with AND, list items with OR. An extension you have switched on or off is
  never changed.
- The folder name is lowercase letters, digits and single dashes,
  starting with a letter.
- A metric, measure, dimension or fact collector's key is shared by every
  extension in the project: when two declare the same one, the first
  (alphabetically) keeps it and the other gets a load error naming
  both.

### Public imports and exports

Export a contribution explicitly, using its canonical URI (the resource
`oxplow/<kind>` with the kind's own name as the key param) and a positive
integer contract version:

```yaml
exports:
  - contribution: "oxplow:oxplow/dataset?dataset=review-data/items"
    version: 1
    visibility: stable
```

The consumer chooses a local binding:

```yaml
imports:
  - id: review_items
    contribution: "oxplow:oxplow/dataset?dataset=review-data/items"
    version: 1
    optional: true
import_guards:
  - contribution: "oxplow:oxplow/collector?collector=review-ui/summarize"
    imports: [review_items]
```

A dataset or page reads that binding with
`SELECT * FROM import_ref('review_items')`. SQL references infer their own
guard. An unavailable optional binding withholds the referring contribution;
independent contributions remain usable. Explicit guards can name datasets,
pages, collectors, commands, effects, advisories, skills or providers. Their
exports and dependent mounts are withheld too. Each unavailable optional
import is one warning naming why and everything it withheld:
`` optional import `items` for `oxplow:oxplow/dataset?dataset=maker/items` v1 is unavailable: maker
is disabled; withheld: `oxplow:oxplow/page?page=review-ui/items`, `oxplow:oxplow/slot?slot=review-ui/oxplow.task-detail.sections-0` ``.
Missing required imports and
dependency cycles block the extension with source-located errors.

Versions must match exactly. A dataset or event export must use its native
contract version. Package `version` and host `engine` are separate.
Visibility defaults to `private`, which other extensions cannot import.
`experimental` and `stable` exports can be imported. Import targets resolve by canonical
ID; published reference metadata is returned only after resolution.

Imports grant no SQL, network, command or other authority. Existing foreign-event
subscriptions retain their behavior. There is no general extension service-call
surface in this contract. Authoring checks and change review resolve the candidate
alongside current project dependencies. A required consumer broken by a change
is reported by `check --impact` before you deploy it. Coherent runtime generation
activation is still in progress.

### Configuration declarations

The loader validates a versioned settings declaration.

```yaml
configuration:
  version: 1
  schema:
    type: object
    properties:
      label: {type: string}
      pageSize: {type: integer, minimum: 1, maximum: 100, default: 20}
    required: [label]
    additionalProperties: false
```

`version` is a positive settings schema version. A field's `default` is its
default value; a field without one has none, and a secret field cannot have
one. Defaults can omit required object fields; resolved settings must satisfy
the whole schema. Arrays are complete replacement values, so their objects
must include required fields. Branch constraints such as `anyOf` still apply
to defaults as written.

### Changing the settings schema

When a later version of the extension changes the settings schema, bump
`version`. Oxplow does not rewrite stored settings. A stored layer (project or
personal) at the old version is refused on every read, with a schema-version
error, until one of the extension's own commands writes it again at the new
version. That write replaces both layers in one audited transaction, and the
old stamp from `inspect` must match.

Schema compilation is offline. Diagnostics contain locations and error codes,
with values omitted. Settings declarations grant no permissions.

### Secrets

A property with `x-secret: true` is a secret. Oxplow keeps its value encrypted
and reads it back to nobody: a script sees only whether it is set. The value
goes to a program that names the property in its `credentials:`, as the
environment variable of that name. A collector's and a provider's `credentials:`
take nothing else (a provider can also declare one the person signs in for).

```yaml
configuration:
  version: 1
  schema:
    type: object
    properties:
      TRACKER_TOKEN: { type: string, x-secret: true, title: Tracker token }
providers:
  - id: tracker
    credentials: [TRACKER_TOKEN]
    # …
```

A provider's connection can have its own value (Settings → Integrations); without
one it uses the extension's.

### What it can declare

<!-- kinds:begin (generated from oxplow_domain::contribution::KINDS; bless with OXPLOW_BLESS=1) -->
| Key | What it adds | More |
|---|---|---|
| `datasets` | SQL views over oxplow's datasets, published as `v_<namespace>_<name>` |  |
| `measures` | what a metric's facts measure | [Metrics](../guide/metrics.md) |
| `metrics` | a number tracked over a measure | [Metrics](../guide/metrics.md) |
| `dimensions` | a way to slice metrics | [Metrics](../guide/metrics.md) |
| `collectors` | outside data brought in as entities, or facts for metrics | below |
| `event_types` | its own namespace's event types |  |
| `resources` | kinds of thing a URI can name |  |
| `commands` | commands on oxplow's command bus | below |
| `jobs` | durable host operations scheduled by an extension |  |
| `ai_profiles` | a named model need an extension declares: bound by the person, or falling back to a built-in role |  |
| `effects` | scripts that react to logged events | below |
| `advisories` | guidance queries for the coding agent |  |
| `skills` | skills and slash commands for the coding agent |  |
| `context` | text for the coding agent's context, sent once, then when it changes |  |
| `run_patterns` | command substrings that mark a shell call as a test or static-analysis run |  |
| `file_kinds` | what kind of file a path is, by glob: CI, generated, vendored, sensitive, … |  |
| `links` | text that is a link, such as an issue key: a pattern and the URI a match opens |  |
| `test_conventions` | what makes a file, container or function a test, and what counts as an assertion or a skip |  |
| `languages` | a language oxplow can parse or suggest a server for: its grammar, analysis, symbols and server |  |
| `implementations` | an implementation of a capability: a built-in, or an AI provider | below |
| `providers` | an external program implementing a capability, such as the task tracker | [Provider protocol](provider-protocol.md) |
| `pages/*.yaml` (files, not a key) | a page: its data loaders and the view that shows them | [Pages](../guide/pages.md) |
| `panels` | a rail panel showing its pages compact |  |
| `ui.mounts` (an `at:` naming a page's slot) | a page placed at another page's slot (`at: <namespace>/<page>.<slot>`) |  |
| `ui.decorators` | labels on core refs |  |
| `ui.mounts` (an `at:` naming a core component) | a page placed in place of a core component (`at: <target>`, `v_replaceable`) |  |
| `custom_components` | sandboxed HTML components a page draws, fed its loaders |  |
<!-- kinds:end -->

### Services

A script reaches oxplow through services. Declare each one your script
uses in its `needs:`:

```yaml
collectors:
  - id: todos
    runtime: starlark
    entry: collectors/todos.star
    needs: [tree.read, sql.read]
    facts: [acme.todos]
```

<!-- services:begin (generated from oxplow_domain::service::SERVICES; bless with OXPLOW_BLESS=1) -->
| `needs` | What it gives | Builtins | In a script that composes |
|---|---|---|---|
| `jobs.read` | Read this extension's durable job status and result: scope("jobs.read", {id}). |  | yes |
| `config.read` | Read a registered setting with its provenance: scope("config.read", {key, level?}). |  | yes |
| `state.read` | Read this extension's workflow state or cache: `scope("state.read", {scope, area})` returns a snapshot or null. |  | yes |
| `store.sql` | Read SQL on this extension's own file (`storage: { sqlite: true }`): `scope("store.sql", {sql, params?})` runs one statement that changes nothing and returns `{rows}`. Writes are the command `oxplow.extension_store.write`. |  | yes |
| `files.read` | Read files in the folders `files:` declares: `scope("files.read", {path, lossy?})` returns `{body}` (with `lossy: true`, bytes that are not UTF-8 become U+FFFD and `{body, lossy}` says whether any did), `scope("files.list", {path, glob?})` returns `{files: [{path, size, modified_at}]}`. Writes are the commands `oxplow.extension_files.write` and `.delete`. |  | yes |
| `links.check` | Check the `[[…]]` links in a body the way oxplow checks the ones it writes: `scope("links.check", {body, self?})` returns `{warnings: [{target, reason}]}`, empty when every link resolves; files are looked for in the run actor's worktree, and `self` is the page's own URI, which it may link to. A store's write command refuses on a warning. |  | yes |
| `sql.read` | Read-only SQL over the published datasets (`v_*`): `scope("sql.read", {sql, params?, page?})` returns every row, or one page. | `scope` | yes |
| `tree.read` | The files of the snapshot the run is anchored to, with their syntax, metrics and duplicate blocks, and `grep_tree(pattern)` to search them; `change_diff(change_id, paths?)` gives an analysed change's hunks with their added and removed lines. | `files`, `grep_tree`, `grep_tree_many`, `source_files`, `duplicate_blocks`, `change_diff` | yes |
| `ai.compute` | Model calls on your AI provider: classify, score, summarize, extract, typed completion. Each answer is recorded, so the same question on the same text costs one call. | `ai_classify`, `ai_score`, `ai_summarize`, `ai_extract`, `ai_complete` | no |
| `ai.discover` | Declared model identities, features and limits; no credentials or paid probes. | `ai_capabilities`, `ai_models` | yes |
<!-- services:end -->

- A fact collector reads the tree without declaring it, and a
  collector whose script calls a model builtin asks a model without
  declaring it. Everything else is declared.
- An effect or command that declares `needs: [ai.discover]` can ask
  whether a model serves a role without spending anything:
  `scope("ai.discover", {"role": "review"})` answers `{role, model:
  {provider, model}, problem: null}` when one does (a bare profile id is
  your extension's; an unbound profile reports its fallback's model), or
  `{role, model: null, problem}` saying why not. Use it to skip when no
  model is bound.
- Declare `needs: [ai.discover]` to read `ai_capabilities(role = "default")`
  or `ai_models(role = "default")` in a collector. Missing metadata is unknown.
  Discovery reads no keys, makes no paid calls and works in pure previews.
- `ai_complete({"schemaVersion": 1, "messages": [...]}, role = "default")`
  sends ordered text or tool parts through the configured role. The host
  chooses the model; supplying `model` is an error. Image parts are currently
  refused. Providers may opt into `completeTyped` transport; legacy adapters
  accept only the conversation shape they can preserve. The response includes
  optional token counts and whether usage is observed, estimated or unknown.
- A script that uses a service it doesn't declare doesn't load: `check`
  says which builtin and which `needs` entry fixes it.
- A command's or an effect's script composes
  commands and may run more than once, so it never asks a model. A
  command's script reads the semantic layer but not the tree: oxplow
  composes it inside a database transaction.
- `oxplow extension check --services` lists what each script uses and
  whether it declared it. Your coding agent reads the scopes from
  `v_scope`.

### Collectors

```yaml
collectors:
  - id: prs
    runtime: starlark        # starlark | jaq | exec
    entry: collectors/prs.star
    input: "SELECT uri, title FROM v_oxplow_task"
    on: { every: 15m }  # or manual (the default), or { on: [event types] }
    entities:
      - { name: pr, key: number, columns: { number: int, title: text } }
```

`input` is read-only SQL whose rows the script gets as `input.rows`.
More than 10,000 rows fails the run rather than handing over part of
them. To take a bounded read on purpose, declare the bound:
`input: { sql: "SELECT …", limit: 500 }`; the script then gets at most
that many rows and `input.complete` saying whether they were all of
them.

A Starlark or jaq collector runs sandboxed: no files, network,
environment or credentials beyond the services it declares. Every Starlark and jaq script — collectors,
commands, effects — runs in its own worker process, which is
stopped when it runs past its time budget or its memory cap (`scripts:`
in Settings reference). It needs no permission, with one exception:
a Starlark script that calls a model (`ai_classify`, `ai_score`,
`ai_summarize`, `ai_extract`) spends your AI provider's key every run,
so the extension must declare `permissions: [ai.compute]`. The loader
refuses it otherwise.

A collector that records facts declares `facts:` (the measures it writes)
instead of `entities:`. Add `whole_tree: true` when it must read every file
on every run (a duplication scan) rather than only what the snapshot changed.

The metrics over those facts are declared under `metrics:`:

```yaml
metrics:
  - key: acme.todos
    measure: acme.todo
    expression: "COUNT(*)"
    collector: acme.todo_scan   # the collector in this extension that computes it
    default: off                # on only once the project lists it with `use:`
```

A metric is on unless the project turns it off; `default: off` makes it
opt-in. A collector that metrics name runs only while one of them is on,
so an opt-in metric costs nothing until someone wants it. Keys starting
`oxplow.` are oxplow's own.

The project's own measures, collectors and metrics are an extension too:
`.oxplow/extensions/oxplow-custom/extension.yaml`. Every extension that does not
ship with oxplow is the project's own. Only a non-bundled extension may
declare an `exec` fact collector, an `exec` report collector or `promote:`,
and it declares the permissions those need, like any extension. `.oxplow/project.yaml` takes only `use:` entries and
`enabled: false` markers for them.

### Report collectors

A report collector reads a test, coverage or analysis report that a tool
wrote. Any extension may declare one, when it reads with a parser that ships
with oxplow or with a sandboxed `jaq` or `starlark` script. Only a
non-bundled extension may use an `exec` program.

```yaml
collectors:
  - id: acme.clippy_report
    records: analysis          # tests | coverage | analysis
    entry: collectors/clippy.jq   # a script file of the extension (`runtime: jaq`), or a parser that ships with oxplow (`oxplow:junit`, `lcov`, `cobertura`, `jacoco`)
    runtime: jaq
    report: { path: { setting: /rust/clippyReport, default: target/clippy.json }, format: lines }
    on: { run: analysis }      # test | analysis, or leave out to run by hand
```

- `records` says what the report holds. `on: { run: … }` must match it:
  `tests` and `coverage` go with `test`, `analysis` with `analysis`.
- `report.path` is a path inside the project, or `{ setting, default }`: a
  string setting of the extension's own `configuration:`, so a person can
  point it elsewhere.
- It has no `input`, `env`, `credentials` or `network`, and it writes no
  facts or entities.

Each parse records a run under the declaring extension. Query
`v_collector_run` for the outcome, error and elapsed time. CPU time, peak
memory and AI call count are NULL for report parsers.

### Open datasets

A dataset may say `open: true`. Other extensions' datasets then add rows to
it with `adds_to: <namespace>/<name>`. Its view is its own rows plus every
contributor's. One extension owns the list. Many fill it.
oxplow-bundled's `review_signal` is the first: it is the change review's list
of signals.

```yaml
datasets:
  - name: review_signal_schema   # this extension's namespace is acme
    version: 1
    adds_to: oxplow/review_signal
    fields:
      - { name: change_id, type: "" }
      - { name: source, type: "" }
      - { name: signal, type: "" }
      - { name: severity, type: "" }
```

- A contributor gives some or all of the open dataset's fields, by name. A
  field it leaves out is NULL.
- An open dataset has untyped fields. It may not have a `key:`, `tests:` or
  its own `adds_to:`.
- A contributor's errors are its own. One that does not compile is left out.
  An `adds_to:` in a namespace nobody has enabled joins nothing and is not an
  error.
- Each contributor is still a view of its own.

### Languages

A language is an extension's `languages:` entry. Core names no language.
Oxplow ships a pack per language (`oxplow-rust`, `oxplow-python`, …). They
turn themselves on when the project has their files (JSON, YAML and web are on unless turned off). Anyone can write one.

```yaml
languages:
  - id: elixir                  # lowercase letters, digits and _
    title: Elixir
    extensions: [ex, exs]
    aliases: [ex]
    grammar:
      wasm: grammars/elixir.wasm
      source: { repository: "https://github.com/elixir-lang/tree-sitter-elixir", rev: <full sha> }
    analysis: languages/elixir/analysis.yaml
    symbols: languages/elixir/symbols.scm
    lsp: { package: elixir-ls }       # the language server to suggest
```

- `grammar` is a tree-sitter grammar compiled to WebAssembly. Build it with
  `oxplow extension grammar build <name>` and commit the `.wasm`.
  `source` says where it came from; only that command reads it. Leave
  `grammar` out for a language known only by its server.
- `grammar: { native: … }` is for the packs that ship with oxplow.
- `analysis` says which syntax nodes are functions, decisions and the
  rest. `symbols` is a tree-sitter query that finds definitions
  (`@definition.function` with a `@name`). Oxplow checks both against the
  grammar when it loads the extension.
- A language whose name, alias or file extension an earlier extension already
  has is refused, and its extension is held.
- `forms:` analysis was written for Clojure. A language whose `def` and `if`
  are generic calls gets no parameter count, no visibility besides
  `defn-` and `^:private`, and no doc from an attribute.
- A pack that is off still lists in `v_language`. When the project has files
  in its language, Alerts says "Turn on the X language pack".

### Test conventions

`test_conventions:` says what makes a file, a container or a function a
test, and what counts as an assertion or a skip. Foundation has the rules
for any language. A language pack adds its own.

```yaml
test_conventions:
  - id: elixir-exunit
    languages: [elixir]          # the language ids; leave out for any file
    paths: ['**/*_test.exs']     # globs
    containers: ['*Test']        # whole-name patterns: *, ? and [A-Z]
    functions: ['test']
    assertions: ['\bassert(_\w+)?\b']   # regular expressions
    skips: ['@tag\s+:skip\b']
```

A bad glob, pattern or expression is an error at its line.

### Links in text

`links:` makes text a link wherever the app shows text: in the terminal and
in markdown. Each entry has a pattern and the URI a match opens. The
pattern uses the same rules as a resource's param pattern, without `^` and
`$`, and matches only a whole word. The URI is an `https://` URL or an
oxplow URI, with `{{match}}` where the matched text goes.

```yaml
links:
  - { id: issue, pattern: "[A-Z]{2,10}-[0-9]+", uri: "https://linear.app/acme/issue/{{match}}" }
```

A click opens the link. A right-click shows the same menu as any link,
with Open In and the commands about the link. Test it with a fixture:
`when: { link_text: "fixes PROJ-12" }` and
`expect: { links: [{ text: PROJ-12, uri: "https://linear.app/acme/issue/PROJ-12" }] }`.

### File kinds and run patterns

`file_kinds:` says what a path is, by glob. `run_patterns:` says which
shell commands are a test or analysis run. A technology pack with no
language, such as a database or CI pack, needs only these two.

```yaml
file_kinds:
  - { id: pg-migration, kind: migration, label: Migration, globs: ['db/migrate/**/*.sql'] }
run_patterns:
  - { id: pg-test, kind: test, patterns: ['pg_prove'] }
```

- A file `kind` is `dependency-manifest`, `lockfile`, `test-harness`, `ci`,
  `lint-config`, `build-output`, `generated`, `vendored`, `migration`,
  `sensitive`, or any lowercase name with dashes. The change review reads
  these kinds. `build-output` is not tracked at all; `generated` (committed
  code a tool wrote) is tracked but left out of metrics.
  `v_file_kind_rule` lists the rules.
- `*` in a glob stays in a folder. `**` crosses folders.
- A run pattern `kind` is `test` or `analysis`. A pattern is a substring of
  the command, matched without case.
- `id` is optional and defaults to the `kind`. Give one when other
  extensions share your namespace.

### Commands

```yaml
commands:
  - name: review.finish             # its id is <namespace>.review.finish
    summary: Mark the task done.
    input_schema: { type: object, required: [uri], properties: { uri: { type: string } } }
    entry: handlers/finish.star     # transform(x) → { commands: [...] } | { refuse: "why" }
    needs: [sql.read]               # the scopes its script calls
    ui: { label: Finish Review, group: Review, about: oxplow/task, input: { uri: "{{uri}}" } }
```

A command with `about` is offered on every ref of that resource. Add
`about_when: <column>` to offer it only where that column of the ref's
dataset row is truthy (not null, 0, empty or false), for a command whose
operation refuses some states. In a page's ☰ it sits at the top level among
the page's own actions, sorted by label.

A command can also act on links. `about: https` makes it a command about
web links, and `about: oxplow/file` or `oxplow/dir` a command about files
or directories. `accepts: { url: <pattern> }` or `accepts: { path: <glob> }`
narrows which links. With `group: Open In`, it is in the link's right-click
**Open In** submenu wherever the app shows the link: the terminal, a
markdown link, a page row, a tab.

```yaml
  - name: pr.review
    summary: Open the pull request in the review tool.
    entry: handlers/review.star
    ui:
      label: Review Tool
      group: Open In
      about: { resource: https, accepts: { url: "^https://github[.]com/[A-Za-z0-9_-]+/[A-Za-z0-9_-]+/pull/[0-9]+$" } }
```

When a pattern is not enough, `about_if: <function>` names a function of
the command's script. It gets the link (`uri`, `kind`, and `url` or `path`)
and returns `True` where the command is offered.

`v_command_run` lists command history, including reads and refusals. Filter
on `command` and order by `started_at` and `id` for the latest runs.
`changed = 1` selects successful runs that recorded their input. The row's URI opens
the run's cost, permissions and model calls. To look up a run from a
`command.executed` event, match its `command_run_id` to `v_command_run.id`.

- A script reaches oxplow only through the scopes in `needs`. Today a
  script can call `sql.read`; naming another scope is a load error.
- `scope("sql.read", { sql, params })` returns a list of row objects.
  More than 1,000 result rows fails instead of returning a partial list;
  exactly 1,000 is allowed. Aggregate in SQL to calculate over all
  matching rows, or explicitly filter/limit the query when you want a
  subset. To walk a large result a slice at a time, ask for a page:
  `scope("sql.read", { sql, params, page: { limit: 500, offset: 0 } })`
  returns `{ rows, more, next_offset }` (`limit` at most 1,000). Give
  the query an `ORDER BY`, or pages can overlap or skip rows; without
  one the answer carries a `warning`. This rule also applies to effects
  and provider host calls. A complete result does not
  prove every source was collected.
- URIs are carried, not assembled. Every script has `uri`:
  `uri.build(resource, **params)` makes one (`uri.build("oxplow/file",
  path = f["path"])`), and `uri.parse(u)` (`{resource, params, view}`),
  `uri.param(u, name)`, `uri.id(u, resource=)`, `uri.resource(u)` and
  `uri.is_uri(v)` read one. In SQL, select a dataset's `uri` column and
  compare URIs to URIs (`WHERE uri = :uri`); build one with
  `uri('oxplow/request', 'id', json_extract(e.payload, '$.request'))` and
  read a param with `uri_param(uri, 'id')`. Don't concatenate
  `'oxplow:oxplow/request?id=' || id` or slice a URI. A field named for one
  resource (a command input `thread`, `request`, `session`, an event
  payload field) carries that resource's bare id, not a URI: a page or form
  that feeds one selects `uri_param(x.uri, 'id')` (or the dataset's integer
  `id` for a proposal), and a script builds a URI with
  `uri.build("oxplow/request", id = e)` only where it becomes a link target
  or is compared with a `uri`. A URI can outlive what it names, so store it even when
  the thing may go.
- `ui` says how a person meets it. `about` names a resource
  (`oxplow/task`, `acme/pr`) and offers the command on a URI of it, its page and rows. `input` binds `{{stream}}` and `{{thread}}` (bare ids),
  `{{uri}}` (the page's URI) or `{{uri.id}}` (its key), each as a whole string. `form` opens a
  page to gather the input instead; offered on a URI (`about`), the page
  opens with `uri=<uri>`, which a page's form prefills from with
  `defaults: { uri: "{{param.uri}}" }`. `open_after` opens a URI once it
  ran, taking `{{result.<field>}}` from its result.
- A mistake in `ui` is a load error naming the field, not a menu entry
  that never shows.

### Jobs

A job is model work that runs outside any transaction and survives a
restart. Its reply streams in as it comes, its model may call tools you
declare, and it can be cancelled mid-reply:

```yaml
jobs:
  - id: summary
    description: Summarize a review
    version: 1
    operation: ai.complete_typed
    needs: [ai.compute, sql.read]   # sql.read also gives the model query_sql
    tools: [todos.in_file]          # your commands its model may call
    max_tool_rounds: 4              # 1–16, default 4
    timeout: 120                    # seconds, 1–600, default 120
    replay: never                   # or idempotent: run again after a restart, up to 3 attempts
commands:
  - { name: summary.start, summary: Start a summary, scope: jobs.write, op: enqueue }
  - { name: summary.cancel, summary: Cancel a summary, scope: jobs.write, op: cancel }
  - { name: summary.status, summary: Read a summary, scope: jobs.read, op: snapshot }
  - name: todos.in_file
    summary: The TODO comments in one file.
    entry: commands/todos_in_file.star
    needs: [sql.read]
    input_schema: { type: object, required: [path], properties: { path: { type: string } } }
    access: read
    job: true
```

`enqueue` takes `{job, intentKey, request}`. For this operation, `request`
is `{schemaVersion: 1, role, messages, tools?}`: `role` is `default`,
`summarize`, `decide` or the id of one of your `ai_profiles`; the host
chooses the model for it, and a job that declares `tools` takes none here. The request
is private and limited to 1 MiB and 64 nesting levels. `cancel` and
`snapshot` take `{id}`. The `intentKey` is what the job is about, one job
per key: asking again with it returns the same job. Put the subject in it
(`review:req12`), and read it back as the snapshot's `intentKey` or
`v_job_run.intent_key`. The host records intent before a worker starts, and
the extension must declare `permissions: [ai.compute]` before a job can
spend an AI provider key, and a person approves that when the extension is
deployed.

- **Tools.** Each is one of your commands that says `job: true`, only reads (`access: read`) and has an `input_schema`. The
  model calls it by its name with `.` as `_` (`todos_in_file`) and sees
  its `summary` and schema. Its input is checked against the schema; a
  refusal or error is answered to the model as `{error}` and the job goes
  on. A script tool answers its script's `result`. With `sql.read` the
  model also has `query_sql`, a read-only query over the published `v_*`
  datasets. After `max_tool_rounds` rounds the job fails. A job never
  writes: write from an effect on its end.
- **Output.** What the model writes, each tool call and its answer, and
  each round's tokens are the job's output as they happen: the
  `v_job_run_output` dataset (a page over it updates live), and `text` in the
  `snapshot`. `v_job_run` lists every job and its state.
- **Its result** (`snapshot`'s `result`, once it ends): `{parts,
  finishReason, rounds, usage, aiCalls}`; a failure adds `error`; a
  cancelled job keeps what it had, with `stopped: cancelled`.
- **Cancel** stops a running job at once — its model call is dropped —
  and it ends `cancelled`. A person can stop any job run from the Job Runs page.
  Past its `timeout` a job fails. An attempt cut off by a restart is
  `interrupted`, unless the job says `replay: idempotent`: then it runs
  again, up to three attempts in all, and only its final end is
  announced. A round it had finished costs nothing the second time; its
  tools run again, so they must only read (as every tool does).

A script declaring `needs: [jobs.read]` can call
`scope("jobs.read", {"job_run": payload["job_run"]})` for its extension's result. The
`contribution.job.completed` event carries the run (`job_run`), the job
(`job`, which `where: { job: "job:<namespace>/<id>" }` matches) and
`outcome` (`succeeded`, `failed`, `cancelled` or `interrupted`), with no
request or result body; read the result through `jobs.read`. An agent or effect that
composes `enqueue` does not acquire the job's AI permission.

### AI profiles

A profile is a named model need your extension declares, so a job or
script can ask for "the model that reviews" without naming one:

```yaml
ai_profiles:
  - id: review                      # [a-z][a-z0-9_]*, unique in the extension
    description: Reviews a request's evidence.   # at most 4096 bytes
    fallback: summarize             # default (when left out) | summarize | decide
    features: [tool_calling]        # optional: text | tool_calling | streaming | image
```

Name it by its id where your extension picks a role: a job request's
`role: review`, a collector's `ai_classify(text, labels, role = "review")`
(every `ai_*` builtin takes `role=`). Another extension's profiles aren't
yours to name. The person binds `<namespace>/<id>` to a model in
Settings → AI (or a project in the `oxplow.ai.roles.<namespace>.<profile>` setting);
until they do, the `fallback` role's model serves it (`default`'s when the
profile names none, and a named one without a model falls back to `default`). `features` are what
the bound model must support: a job's typed call on a model that
reports one unsupported is refused, and Settings shows why. A profile
picks a model, nothing more — what a job's model may call is still its
`tools:`. `oxplow extension check` prints one line per profile saying
what serves it.

### Resources

A resource is a kind of thing your extension adds: pull requests, tickets,
deployments. `resources:` declares it, and every thing of it gets a URI,
`oxplow:<namespace>/<resource>?<params>` (`oxplow:github/pr?id=12`).

```yaml
resources:
  - name: pr
    label: Pull request
    params: { id: { required: true, pattern: '^\d+$' } }
    resolve: pull_request     # a dataset with `uri` and `title` columns
    searchable: pull_request  # optional: a dataset with `uri`, `title`, `body`
    icon: git-pull-request
    wikilink: { prefix: pr, param: id }   # [[pr:12]]
```

- `params` are the named values that identify one. A `pattern` is
  anchored (`^…$`) and limited to plain characters, classes, `\d`, `\w`,
  escapes and quantifiers: no groups, alternation or `.`.
- `resolve` gives each thing a title in links and backlinks. `searchable`
  puts the dataset's rows in search; a row whose `uri` isn't a URI of this
  resource is skipped.
- A URI that nothing resolves (the extension is off, or the thing is
  gone) shows as its raw text. It never errors.
- A resource has no page of its own to name. A URI opens as itself, and
  a page you declare with `for:` draws it ("Showing a resource" below).
- `about:` on a command or a prompt, and `resource:` on a decorator, take
  a resource name: `oxplow/task`, `github/pr`.

`oxplow extension check` refuses an unknown dataset, a pattern
outside that subset, an icon oxplow doesn't draw, and a resource or
wikilink prefix that another extension already uses.

#### Showing a resource

A page with `for:` (in its page file) is a **renderer**: it draws the URIs of a resource.
When a person opens `oxplow:github/pr?id=12`, oxplow picks one of the
pages that name `github/pr` in `for:`.

```yaml
# pages/pr.yaml
title: Pull request
icon: git-pull-request
for: github/pr          # a resource, or a list of them
default: true           # the page a plain open uses
accepts: { id: '^\d+$' }   # optional: only URIs whose params fit
label: "PR #{{param.id}}"  # optional: what its tab says
params: [{ name: uri }, { name: id }]   # filled from the URI
loaders:
  pr: { sql: "SELECT * FROM v_github_pr WHERE number = :id" }
view: { viz: table, from: pr }
```

- `for` names a resource of your own, one of oxplow's (`oxplow/file`),
  another extension's, or `https` / `http` to draw web pages.
- `accepts` has one entry per param of the resource. The value is
  `present`, `absent` or an anchored pattern like the ones in `params`.
  The page draws a URI only when every entry holds.
- `default: true` is for the resources your extension declares, and one
  page per resource. A page that draws another extension's resource is
  never its default: the person picks it with **View as** in the page's ☰ menu.
- `pinned: true` pins the tab the page opens in.
- `label` is what the page's tab says, if not its `title`.
  `{{param.<name>}}` is replaced with that param of the URI (of a
  route page: one of its `params`). `title` stays the page's name in the
  launcher and in **View as**.
- A page that renders may declare a `uri` param. It runs with the
  URI of the thing. A param it declares with the same name as one of the
  URI's params (`id`, `path`) gets that value, so the query can use it
  directly. Any other param must be a filter or a view param (`role: filter`, `role: view`).
- Nothing draws a URI? oxplow shows its label and params, or the raw URI
  in a muted style if the thing is gone. This is not an error.

### Replacing a core view

A page can stand in for one of these core views (`ui.mounts: [{ page,
at: <target>, version? }]`). Its page declares every prop as a `param`
and gets them instead of any host state; `version`, when given, must be
the contract's (a changed contract refuses an old declaration instead of
handing it props it doesn't know). An unbound view may be replaced by
any extension — a person picks whose shows in Settings → Integrations
(the project's `replacements: { <target>: <extension> | oxplow }`); a
bound one only by the extension of the provider whose item it shows.
The same table is the `v_replaceable` dataset.

<!-- replaceables:begin (generated from oxplow_domain::replaceable::REPLACEABLE; bless with OXPLOW_BLESS=1) -->
| Target | What it is | Bound to a provider | Version | Props | View |
|---|---|---|---|---|---|
| `task.board` | board | no | 2 | `scope`, `thread_id` | `show`, `priority`, `q` |
| `task.list` | list | no | 2 | `scope`, `thread_id` | — |
| `task.detail` | description editor | no | 1 | `uri` | — |
| `task.detail.state` | state control | yes | 1 | `uri` | — |
| `knowledge.detail.body` | page body | yes | 1 | `uri` | — |
<!-- replaceables:end -->

A view of tasks reads `v_oxplow_task` and changes items only through
the task action points (`oxplow/task.move`, `task.edit`, … and
`oxplow.tasks.assign`, `reorder`), so it works with whichever store holds
the task; a point nothing answers for an item is skipped.

### Effects

```yaml
effects:
  - id: announce-done
    summary: Note a closed thread.
    on: [thread.closed]
    where: { thread: thr3 }
    needs: [sql.read]
    entry: effects/announce.star    # transform({ event }) → { commands } | { skip: "why" }
```

An effect reacts only to events logged after it started. It starts when
the deployment that first runs it goes live. **Backfill** reaches earlier
events. A changed file needs a redeploy, which asks you only if it adds a
permission.

### Ordering

When one event reaches several effects or collectors, `after:` says
which run first:

```yaml
effects:
  - id: notify
    on: [thread.closed]
    entry: effects/notify.star
    after: [react, "collector:acme/gather", change.analyze]
```

An entry is one of:
- a bare id: this extension's own effect or collector;
- a short URI: `effect:<namespace>/<id>` or `collector:<namespace>/<id>`,
  any extension's (the short forms of `oxplow:oxplow/effect?effect=…` and
  `oxplow:oxplow/collector?collector=…`);
- one of oxplow's own steps, by name (`change.analyze`, `collection`, …), or as `consumer:<name>`.

A target nothing declares, or contributions that wait on each other, is
a load error, and the contribution doesn't run. A target in a disabled
extension is a warning: it runs without waiting. `oxplow extension
check` prints each one's place (`order effect:acme/notify → level 2,
after …`), and `v_contribution` holds it (`after`, `order_level`).

Ordering is only about one event's handling. It isn't a dependency
(`imports:` holds an extension back when a contract it reads is
missing) and it isn't causality (an event's `cause` says which event's
handling logged it).

### The event your script gets

An effect and an `on:` collector both get the same
event object. A Starlark or jaq collector gets it as `input.event`, and
an exec collector as `{"event": …}` on stdin (`{}` when nothing
triggered it):

```json
{
  "id": "0199…", "type": "thread.closed", "v": 1, "seq": 812,
  "at": "2026-10-09T14:02:11.120000Z", "source": "agent:thr3",
  "subject": ["oxplow:oxplow/thread?id=thr3"],
  "anchors": { "stream_id": "str1", "thread_id": "thr3",
               "turn_id": 41, "agent_session_id": "ses2", "snapshot_id": null },
  "payload": { "thread": "thr3" },
  "cause": null
}
```

- Every key is always there; what the event doesn't have is `null`.
- `payload` is always at `v`, the type's newest version: an event
  logged before its type gained a version is carried forward through
  the type's upcasts first.
- An example's `event:` is `{ type, v?, payload, subject?, anchors? }`
  (and optionally `id`, `seq`, `at`, `source`, `cause`). Your script
  gets it the same way: what you leave out is `null` (`source` is
  `fixture`), and an older `v` is carried forward, so a v1 fixture tests
  what your script sees of an old event. A type oxplow doesn't know, a
  newer `v`, a payload that doesn't match its schema, a malformed anchor
  (`thread_id: thr1`, `turn_id: 7`) or a key the event doesn't have
  fails the example and says which.

### AI providers

An AI provider names one of oxplow's provider kinds. Each kind is Rust
code in oxplow, built on [Rig](https://github.com/0xPlaygrounds/rig) for
all but TypeSafe. oxplow's own extension declares one of each. Your
extension can declare another under its own id, for example to point a
kind at a proxy by default.

```yaml
implementations:
  - capability: ai_provider
    id: acme                       # the `kind:` a provider in Settings → AI names
    title: Acme
    provider: openai_compatible    # the kind it is
    config: { baseUrl: "https://llm.acme.example/v1" }
```

- The kinds: `anthropic`, `openai`, `openai_compatible` (any server that
  speaks OpenAI's Chat Completions), `openrouter`, `gemini`, `mistral`,
  `groq`, `deepseek`, `xai`, `ollama`, `llamacpp` and `typesafe`.
- `baseUrl` is the URL a provider uses when the person names none in
  Settings → AI. It is the only `config` key.
- The key always comes from the person's own AI settings.
- Declaring a provider needs `ai.compute`: it points a person's key
  at its URL. A person approves it when the extension is deployed.

## Checking and testing

`oxplow extension check` loads the extension the way oxplow does and
dry-runs its datasets, commands, pages and advisories. Each finding is
one line: `file:line: what — fix`. Each of its `imports:` gets a line
saying how it resolved here: `` import `items` → oxplow:oxplow/dataset?dataset=maker/items v1:
available ``, or `unavailable (maker exports v2)` and the like, which is
when an optional import's guarded contributions are withheld. `extension
test` skips an example whose page, job, command or other target was
withheld, with a warning saying which import withheld it and why.
A fixture runs only when an intent
example names it, so `check` warns about a `fixtures/<name>.yaml` no
example lists (`model-*` and `provider-*` fixtures belong to their model
or provider), and `test` warns about a listed example with no fixture;
each names the file and the fix.
`--impact` adds what your working
tree's version changes against git `HEAD`. `--services` lists the
services each script uses.

`oxplow extension test` runs on a throwaway oxplow: the check, then
each intent example's fixture, then each declared provider's
handshake, examples and conformance suite. Its report carries the same import lines. A
command's fixture may check what the command answers, `expect: { result:
{...} }`, compared on the keys you name. A job's fixture can make the
data its tools read first: `setup: [{ command, input?, as? }]` runs
oxplow's own commands in order (as a person, or `as: agent` for the agent
of `oxplow:oxplow/thread?id=thr1`), and `rows` seeds your own entities as a page fixture
does. A fixture model's reply may say `when: "<text>"` to answer only the
request whose last message carries that text, such as a tool's result;
other replies answer in turn. `--bless` writes a provider's golden
transcript.

A page's fixture is `input: { page: <slug>, params? }`, with `given:` beside
`input` (steps run first, in order: `{ command, input?, as? }` or `{ rows: {
<entity>: [...] } }`) and `expect: { loaders: { <name>: { rows: n | $any |
[ { col: val } ], columns? } }, nodes: [{ id, kind? }], text: { contains: [...]
} }`. A form node's fixture is `input: { form: <page>, node? }`. Every page's
`answers:` entry also runs: the page must open with its params and no loader
may fail.

Your coding agent has the same checks as MCP tools
(`oxplow_validate_extension`, `oxplow_preview_collector`), and the
`oxplow-extension` skill walks it through building one.
, input?, as? }` or `{ rows: {
<entity>: [...] } }`) and `expect: { loaders: { <name>: { rows: n | $any |
[ { col: val } ], columns? } }, nodes: [{ id, kind? }], text: { contains: [...]
} }`. A form node's fixture is `input: { form: <page>, node? }`. Every page's
`answers:` entry also runs: the page must open with its params and no loader
may fail.

Your coding agent has the same checks as MCP tools
(`oxplow_validate_extension`, `oxplow_preview_collector`), and the
`oxplow-extension` skill walks it through building one.
