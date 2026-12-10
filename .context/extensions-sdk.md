# Extensions: The SDK and answerability

The SDK behind `oxplow extension new|check|test` and the answerability check. Part of the extensions docs; the terms and the index of docs are in [extensions.md](./extensions.md).

## The SDK

Throwaway fixture forks copy the shared host's filesystem under the same
per-host boundary as fixture-model provider/role writes. Those settings writes
use atomic sibling temp files; copying the live directory without that boundary
can enumerate a `.global.yaml.tmp-*` file after it has been renamed, causing
intermittent bootstrap ENOENT failures in unrelated parallel fixtures. Keep
copy failures contextual (operation and source path), rather than skipping
missing files or retrying a broken fixture boot.

`crates/oxplow-sdk` (P1.14; target §10.5) is the one
implementation behind three doors: the `oxplow extension new|check|test`
CLI, the agent's `oxplow_validate_extension`, and `extension.write_page`. Every
door gives an author the same report, so an agent editing from a terminal
and one calling MCP read identical `file:line: what — fix` lines.

### `extension grammar build`

`oxplow extension grammar build <name|path> [--language <id>]`
(`crates/oxplow-sdk/src/grammar.rs`) compiles a language's tree-sitter
grammar to the WebAssembly file its manifest names: each language of the
extension with `grammar: { wasm: grammars/<x>.wasm, source: { repository, rev,
path? } }` (`--language` picks one; a named language that lacks either half
says which). It is the author's tool, run by hand; oxplow never fetches or
compiles a grammar, and only `build` reads `source`.

- **Fetch**: a shallow clone (`git init`, `remote add`, `fetch --depth 1
  origin <rev>`, checkout) cached at `<cache>/grammars/<repository
  hash>/<rev>`; `<cache>` is `$OXPLOW_CACHE_DIR`, else
  `$XDG_CACHE_HOME/oxplow`, else `~/.cache/oxplow`.
- **Toolchain**: wasi-sdk's `clang`, `$WASI_SDK_PATH/bin/clang` when set,
  else release `WASI_SDK_VERSION` (34, Zed's) downloaded with `curl` and
  `tar` into `<cache>/wasi-sdk/<version>` on first use (macOS, Linux and
  Windows on x86_64 and arm64). The archive must match the sha256 pinned
  for its platform (`wasi_sha256`, from the GitHub release's digests)
  before it is unpacked; a new version pins its digests with it.
- **Refused inputs**: `grammar.wasm` and `grammar.source.path` must be
  relative with no `..` (they stay in the extension and the clone), and a
  `repository` or `rev` that is empty or starts with `-` is refused (git
  would read it as an option).
- **Generate**: many grammar repositories don't commit `src/parser.c`. When
  the grammar's folder has a `grammar.js` and no `src/parser.c`, the build
  runs `tree-sitter generate --abi <N>` there (in the cache checkout) first,
  with `grammar.source.abi` (default 14; tree-sitter 0.27 reads 13 to 15). The
  CLI is an author-side requirement: `$TREE_SITTER_CLI` when set, else
  `tree-sitter` on `PATH`; it is never downloaded or run through `npx`, and
  without it the build stops saying how to install it. The step prints the
  command and `tree-sitter --version`. A committed `parser.c` is used as it
  is; a folder with neither is refused.
- **Compile**, as Zed's `compile_grammar`: `clang -fPIC -shared -Os
  -Wl,--export=tree_sitter_<name> -Wl,--max-memory=4294967296 -o <wasm> -I
  <src> <src>/parser.c [<src>/scanner.c]`; no `--target` (wasi-sdk's clang
  defaults to wasm). `<name>` is the grammar's own: `tree-sitter.json`'s first
  grammar, else `grammar.js`'s `name:`, else the language id with `-` as `_`.
  A `scanner.cc` without a `scanner.c` is refused (C++ scanners aren't
  supported). It prints each step and the size written.
- **Tests** need no network: flags, cache paths, the `source` parse, the
  scanner rule; the one end-to-end build runs with
  `OXPLOW_GRAMMAR_BUILD_E2E=1` and `WASI_SDK_PATH`.

### Diagnostics

Every problem a load, check, activation or fixture run finds is one
`oxplow_domain::diagnostic::Diagnostic { severity, code, file, line,
contribution, message, fix, mismatch }`:

- **`code`** is stable and dotted, a family then the problem
  (`manifest.name_mismatch`, `page.unknown_column`, `import.withheld`,
  `descriptor.after_cycle`, `activation.held`, `fixture.compare`,
  `answer.*`, `suite.*`); `valid_code` says the shape. The same problem has
  the same code wherever it is found.
- **`file`** is relative to the extension's own folder (`extension.yaml`,
  `pages/board.yaml`, `fixtures/decide.yaml`), never the copy that runs
  (`<state>/runtime/extensions/<name>/<hash>`), a throwaway's temp dir or
  an absolute path. `line` is the real line or none, never a stand-in `1`.
- **`contribution`** is the contribution's URI or a command's bus id, when
  it is about one; a problem of several (a cycle of `after:`) names none.
- **`fix`** is what to change, apart from the problem's words.
- **`fixture.expect_form`**: an `expect` whose form isn't one of the valid
  ones (`{ $any: true }`: `$any` is a string); its fix lists them.
- **`mismatch`** (`{ pointer, expected, actual }`) is a fixture compare
  that didn't hold; `actual` is cut (a list keeps 3 items, a text 200
  characters, each saying how much was cut) so one mismatch stays short.

A person reads `render(root)`: `<root>/<file>:<line>: <message> — fix:
<fix>`, where `root` is the folder they edit — `Extension::root()`, the
source when the extension was read from a deployed copy (`source`,
which `locate` and a deploy set), else where it was read from;
`Extension::shown(d)` is that. An extension that ships with oxplow is read from the copy built into
it (a path in the throwaway's runtime store), so a check or a test takes its
root from the checkout instead (`extensions::source_root`: its
`extensionSources` folder, `extensions/oxplow-foundation`), never the copy. `CheckReport` and `TestReport` carry the
diagnostics and their `root`: text and JUnit render the lines, `--json`
gives the objects. `v_extension.errors`/`warnings` and
`v_extension_change.errors` list each diagnostic's fields plus `shown`, its
rendered line (`extensions::listed`); the desktop renders the IPC
`Extension`'s with `renderDiagnostic` (`apps/desktop/src/diagnostics.ts`),
the same line. Two passes that find one problem compare with `same_as`
(code, file, line, contribution), never by text: an activation problem the
check already reported is not repeated.

- **`scaffold_example(root, example, name)`** (`extension new --from <example>`,
  `--list-examples`) copies one of `examples/extensions/*` into the project.
  The SDK carries them (`crates/oxplow-sdk/src/examples.rs`: compiled in by
  `build.rs` in a release build, read from the folder in a debug one, as
  `oxplow-app` does for `extensions/`). Without a `name` the copy keeps the
  example's. With one, `rename::Rename` rewrites every text file (binary
  files copy as they are): each own reference, found by the one rule
  `contribution::own_references` that `check_dependencies` shares — dataset
  views `v_<ns>_…`, `<name>/…` refs, `<ns>.…` commands, `<name>.<id>` view
  nodes, at word boundaries — plus the manifest's `name:` and an
  `extension: <name>` value. A manifest's `namespace:` stays as written.
  Words that are no reference (a `triage-summary` slug, prose) stay.
  `every_example_scaffolds_checks_and_tests_clean` keeps each one passing
  `check` and `test`; `every_example_renames_and_tests_clean` does the same
  for each renamed. A fixture must not depend on the name (a `commands:`
  list is sorted by name, so an example lists it with `contains:`).
- **`scaffold(root, kind, name, origin)`** (`extension new <kind> <name>`)
  writes `.oxplow/extensions/<name>/extension.yaml` (v2, an `intent` whose `origin` is the URI passed with `--origin` (default: the session's thread,
  `$OXPLOW_THREAD_ID`; `--purpose <text>` writes the purpose and description as quoted
  YAML instead of the TODO),
  one example) and, but for a bare extension, that example's fixture
  `fixtures/basic.yaml` — then the kind's starter (P7.C6):
  - `page` — `pages/<name>.yaml`, the viewer's open threads, with
    a Mark row action (`oxplow.thread.mark`, a `uri` column it
    binds but doesn't show) and an `answers:` entry; its example is
    `{ page: <name>, params: { stream_id: 1 } }`;
  - `query` — `queries/<name>.yaml`, a rows loader of marks as
    `value` / `label`, for a choice's `options_from`; its example is
    `{ query: <name> }` expecting a row;
  - `component` — a `custom_components:` entry (a bundle under
    `components/<name>/`) and a page whose `component` node it feeds;
    `panel` — a `panels:` entry whose `body` is a part (`parts/<name>.yaml`),
    its example `{ panel: <name> }` checking the body's rows;
  - `collector` — a Starlark collector `items` over `v_thread` declaring
    entity `item`, a dataset `open_items` over `ref('item')` and a page over
    the dataset; its example runs the collector over fixture rows;
  - `metric` — a code metric, built by `oxplow_app::metric_scaffold::
    extension_files` (the one template: `oxplow.metric.scaffold` hands the
    same files to the agent to write). `--language` (default `rust`; the
    ones with a sample: rust, typescript, javascript, python, go, c, cpp)
    and `--glob` (`*` and `**` only; default the language's files) go
    through `scaffold_with` and `MetricStarter`. It declares a per-path,
    semi-additive `<ns>.complex_functions` measure on files, the
    `<ns>.area` dimension (the top folder), a Starlark collector `<ns>.scan`
    on `snapshot.taken` (`source_files()` + `code_metrics()`: one fact per
    file with functions over `LIMIT`, carrying the worst function's line
    and `dims: {<ns>.area}`), the `sum` metric (`lower-better`, sliced by
    the area) and a Code launcher page over `metric_findings()` whose
    `path` column links `file` at the `line` column. Its example runs the
    collector over a two-folder fixture corpus and expects the facts;
  - `command` — `commands: [note]` whose `handlers/note.star` composes
    `oxplow.thread.rename`, with an example and a `ui` about
    `thread`; its intent example dry-runs it;
  - `effect` (P8.D12) — `effects: [on-done]` on `thread.closed`, whose
    `effects/on-done.star` composes `oxplow.thread.rename`; its intent example dry-runs it on a fixture
    event;
  - `job` — a typed model job with commands to enqueue, inspect and
    cancel it. Its page lists `v_job_run` by `queued_at` and reads the
    current attempt's streamed reply from `v_job_run_output`;
  - `provider` — below; `extension` — the manifest only.
  It refuses an existing folder, a bad name and an origin that isn't a URI. **What
  it writes passes `check` with no warnings and `extension test` clean**
  (a provider once a program replaces its stub) —
  `crates/oxplow-sdk/tests/it/just_works.rs` holds each kind to it, through
  to loading in a real oxplow: the page's row action names a registered
  command, the collector syncs and its dataset publishes, the command runs
  through the bus; a provider passes the kit
  with the fake behind its stub.
- **Recorded fresh-agent runs** (`crates/oxplow-sdk/fixtures/just-works/
  <kind>/`): `scripts/record-just-works.sh <kind>` gives `prompt.md` to
  `claude -p` in an empty git project — `--safe-mode`, so nothing but
  the oxplow-extension skill (appended to its system prompt) and the
  `oxplow` CLI built from the checkout — and keeps `run.json` (without
  the denied commands, which carry local paths, the session id or the
  cost — `recorded_runs_carry_no_local_paths_session_or_cost`), the
  extension it wrote (`produced/`), and `check.txt` / `test.txt`;
  `notes.md` is written by hand. `recorded_agent_runs_still_check_and_
  test_clean` replays every `produced/` against today's oxplow. Recorded
  once (it costs a real run): `collector` (2026-10-02, 64 turns, clean).
- **`contribution(kind, extension, id)`** (`crates/oxplow-sdk/src/contribution.rs`)
  is one contribution of a kind: the manifest entries it adds (per top-level
  list: `collectors`, `datasets`, `commands`, …), the permissions its
  scripts need and its files. `scaffold` builds `new <kind>` from a manifest
  header plus one (the page, collector, command, effect, component, advisory,
  agent context and skill starters; their output is what it always was), and
  **`add_contribution(root, kind, id, extension)`** (`extension add <kind>
  <id> [<extension>]`) puts one into an extension that exists: the only
  extension under `.oxplow/extensions/`, else the one named. It refuses an
  id the list already holds or a file that exists (writing nothing), writes
  the files and appends each entry with
  `oxplow_config::append_list_entry`, a text edit that keeps the manifest's
  comments and formatting and re-parses to check that only that list grew by
  that entry (a missing list is added at the end; an empty `[]` becomes a
  block list; a non-empty flow list is refused: write it as a block list).
  Permissions join the `permissions: […]` line, or are added as one. A kind
  that is a whole extension (provider, metric, policy, panel, job) is
  refused: use `new`. `add` takes ids that name a script (`sales` →
  `collectors/sales.star`, dataset `open_sales`; a command `notes.add` →
  `handlers/notes_add.star`); `tests/it/add.rs` adds each kind and checks.
- **`check(root, name, catalog, layer: Option<&SqlGateway>)`** is
  `catalog.named` (manifest shape, lifecycle, cross-refs, page shape;
  a Starlark collector's script must parse and define `transform`, an
  error at the collector's line) plus `extensions::validate_extension`'s
  dry run — **always** (P7.C6), and **never on the project's database**:
  on the throwaway oxplow — this build's schema, no data, what the
  extension declares turned on, its datasets and metrics seeded so a page
  may read `metric_grid()` / `metric_findings()` — or on the caller's own
  (`extension test`'s). What happens to be in a project's database is no
  part of a check, and a CLI older or newer than the app is never refused
  over its schema. The agent's `oxplow_validate_extension` checks the same
  way, starting a throwaway in the app. The dry run first compiles, in a rolled-back read,
  the extension's datasets beside the other enabled extensions' (P4.9 —
  resolution, lineage, and the contract, so a changed contract at a
  published version fails here before it publishes) over **empty
  stand-ins for every declared entity that hasn't synced, and for the views
  of every shared model it declares** (`datasets::EntityStub`: a typed temp
  table under the view; a model's come from `model_store::view_shapes`, so
  a failed activation that rolled the models back leaves the check's errors
  the real ones, not a "names no dataset" on every reader of a model);
  `datasets::check_extensions` returns those views (`CheckedDatasets.views`).
  Every later query of the check — command examples' reads,
  advisories, agent contexts, pages — reads through them as an **overlay**
  (`SqlGateway::with_overlay`, `SqlQuery::temp_views`: recreated on the
  query's own connection and dropped after), so a fresh collector →
  dataset → page checks clean before its first sync and a page may read
  its own unpublished dataset. The dry run of a page
  (`pages::checks::dry_run`, `extensions::viz_column_problems`) runs its
  `sql` loaders once with every param at its default (an earlier loader
  reads as a table; `command` and `page` loaders do not run, since a
  check acts as no one). A loader that fails is an error. So is a node
  that names a column its loader lacks: a role block's column
  (`chart`, `tree`, …), a column's `key`, `link`, `icon` or `tone`
  column, an action's `when:` or a `{{row.x}}` placeholder. Layout
  problems are warnings. It returns a `CheckReport { ok, errors,
  warnings, root, dry_run, extension }` (diagnostics, "Diagnostics" above);
  `render_findings` prints it as text (`error: <file:line …>` lines then a
  one-line summary) or JSON.
  `oxplow_validate_extension` also warns about a `fixtures/*.yaml` no intent
  example names (`check_fixture_pairing`; `dataset-*` / `provider-*` belong
  to a dataset or a provider); `extension test` warns about the reverse, an
  example with no fixture (a fresh scaffold has some). Each names the file
  and the fix.
- **`scaffold(…, Kind::Provider { capability }, …)`** (`extension new
  provider <name> [--capability <cap>]`, P5.D5) adds a `providers:` entry
  (id = the name with `_` for `-`, the capability). `Kind::parse("provider")`
  is `snapshots`; `Kind::provider(cap)` refuses a capability without a
  provider contract (the CLI exits 2), and `--capability` on another kind
  is a usage error. `provider.json` comes from the capability's
  `ProviderContract`: the verbs it always needs (`confirm: never`,
  `access: record`; every feature off, so no feature-gated verb), the
  events it may emit with `Vocabulary::core()`'s schemas, a collector of
  its records' entity when it streams records, and an object config
  schema. What the contract doesn't say is the SDK's starter per
  capability (`provider_starter`, `verb_input`): each verb's summary and
  input schema, the intent example and its fixture — `mark` expecting
  `{ handle: $any, … }` for a snapshots provider; `render` of `{ kind: ack }` expecting `{ body: $any }` for an agent
  harness, whose `launch` / `tool_use` / `render` inputs are the wire's
  (`{ session, endpoints, … }`, `{ body }`, `{ answer }`) and whose
  capability `data` starts as `{ env_markers: [], settings: [] }` (`ProviderStarter.data`; null for a
  contract that asks none). A capability with no starter gets its first verb with `{}` and `$any`.
  Then a stub `bin/provider` that exits 1 and `fixtures/provider-<id>.yaml`
  (`config: {}`).
- **`scaffold(…, Kind::Implementation { capability }, …)`** (`extension
  new implementation <name> [--capability <cap>]`) adds an
  `implementations:` entry whose `entry` is a script,
  `implementations/<id>.star` (extensions-commands.md "Implementations").
  `Kind::implementation(cap)` takes the capabilities a provider may
  implement (a provider contract) and refuses the rest. The verbs it always needs (each its contract's) are stubs that `fail`, so its conformance suite is red
  until they're written (`just_works.rs`
  `a_scaffolded_script_implementation_is_red_until_its_verbs_are_written`).
  `extension test` runs each script implementation's capability suite
  (`suites::script_suite`, case `implementation <id>`; providers.md "The
  conformance kit").
- **`extension_test::test_extension(root, name, bless)`** (`extension
  test <name> [--bless] [--json] [--junit <file>]`, P5.D5, from either
  binary: `oxplow extension …` and `oxplow-daemon extension …` are the one
  CLI, `oxplow_sdk::cli`) runs on **a throwaway
  oxplow** (`throwaway::Host`) that is a real one: a temp project with a
  copy of the project's `.oxplow/extensions/` and of which it turned off
  (nothing else of its config — its provider instances would start its
  programs — each source copied where the checkout keeps it, so a dev
  build runs oxplow's own extensions the checkout has from those copies,
  as it runs the checkout's (`ExtensionSettings::from_source`), with no
  "ignored" warning; the copied sources and the throwaway's
  `.oxplow/` are in `.git/info/exclude`, so they are not untracked files
  of the example's worktree), `Services::in_memory_on_machine` with its secrets in memory,
  its own global config and the environment it is given, activated by
  `ExtensionActivation::initialize` as boot does (the declared entities
  are created empty there; see extensions-activation.md "Database generation candidates"). What
  that activation held back is the report's first lines (this
  extension's an error, another's a warning). `start_runtime` then starts
  what examples need — the effect and collector triggers (each example
  delivers its event with `EventPump::settle`), the `request_analysis`
  asset (so `v_request_observation` and `v_request_metric_delta` fill
  before a read, as at boot) and the job scheduler — and binds every AI role to the **fixture model** (`oxplow_ai::fixture`,
  a host-registered kind no activation replaces): an example's `dataset: {
  replies }` is what it answers, in turn. No paid call, no provider.
  It runs `check`, then every intent example with a fixture (every
  fixture file is one: the load adds those no entry names)
  (`fixtures/<name>.yaml`: `input`, `expect`, `$any` matching anything):
  a page (`{ page, params? }` with `given:` steps, below), an event (`{ event
  }`: appended to the throwaway's log and delivered; the extension's
  effects react for real — `expect: { effects: [{ id,
  state }], commands }`, read from `v_effect_run` and `command.executed`),
  a job (`{ job, intentKey, request, cancel?, setup?, rows? }`: `setup`
  runs oxplow's own commands first, in order, each as a person or `as:
  agent` (thread 1, after `ensure_primary`), so its tools read real data;
  `rows` as a page's `given:` rows; then through the extension's
  commands over `jobs.write/enqueue` and `jobs.read/snapshot`; `cancel: true` cancels it through `jobs.write/cancel` once it
  has written — `expect: { state, result?, text?, toolCalls?, output? }`,
  `output` its rows `[{ kind, … }]` (extensions-jobs.md "Jobs"); a model reply is a string
  or `{ text?, toolCalls?: [{ name, arguments }], chunkDelayMs?, when? }`
  (`when`: answers the request whose last message carries that text);
  naming `effects`, `commands` or `pages`
  also delivers the `contribution.job.completed`
  the job logs, asked in a thread: the effects that reacted, the commands
  they ran and which of the named knowledge page URIs now exist), a component (`{ component, queries?,
  invokes? }`: `load_component`, `run_component_query`,
  `invoke_component_command` as its frame would — `expect: { queries:
  [{ rows }], invokes: [{ ok, refused? }] }`), a form (`{ form: <page>,
  node?, params? }`: the page's form node — `node`, else its first — opened
  on a run of the page with `pages::actions::page_form`, as a person opening
  it — `expect: {
  values?, fixed?, fields? }`, the values the fields start from, the
  read-only ones and the shown ones, `null` for all), and the dry runs that
  stay dry (`{ effect, event }`, `{ implementation, event }`, `{ command,
  input, answers }` — its `expect` may name `commands`, `result` and
  `inverse: { commands: [{ name, input }] }`, the undo its script returns —
  a derived or fact collector, an event type, a wikilink), and an undo
  (`{ undo: <command> }`, run for real: the undo of that command's newest
  run not yet undone, through the bus, `expect: { ok: true }` or
  `{ ok: false, refused }`; `examples/extensions/shelf-db` removes a book,
  undoes it and finds the book again).
  A `{ command, input }` with no `answers` runs for real too (`command_run`):
  a script's `finish` is called, so `expect.result` is what it returned (a
  minted id) and `expect.inverse` the run's undo; a dry run (`answers`) calls
  `transform` only — no step landed, so there is no `finish`.
  **One rule compares every `expect`** (`compare`): an object only on the
  keys it names (a key the result lacks matches only `null`, not even
  `$any`); a list every item, in order; `{ contains: [..] }` the items a
  list has, in any order, among others; `$any` any value that's there, null too;
  `{ $exact: v }` the whole value, every key; `refused: <text>` a reason
  that contains the text. **One way to say no**: a command, an invoke or a
  command example that refuses or fails is `refused: <its reason>`. Then, per declared provider, the conformance kit
  ([providers.md](./providers.md) "The conformance kit"), `questions.yaml` and incremental
  datasets. `TestReport { ok, errors, warnings, skipped, root, blessed,
  ran, generation, contributes, unsupported, left }` (diagnostics, with
  `error_lines()` and the like for the rendered lines): `contributes` is the extension's
  descriptors by public id, `unsupported` what only the app shows
  (decorators, replacements, skills; a slot mount runs in its
  host page's run, so a fixture of the host page checks it). A panel is
  run whole by a `when: { panel, thread?, stream?, device?, choices? }` fixture
  (`extension_test/panel.rs` over `oxplow_app::pages::panels::run_panel`,
  the rules the rail uses): each part checked as a page's `expect`, and the
  header's `count`, the `alert` and the toggles in force; a `params` key is
  refused, since a part's scope id is the view's; `render`
  prints it like `check`'s. Exit 0 / 1 / 2 as `check`. `check` with no
  running oxplow asks a throwaway (with no environment) for its command
  registry. `the_triage_example_reads_the_tree_the_layer_and_a_dataset`
  runs the triage example's job, event and component this way and holds
  its `contributes` equal to a real oxplow's over the same project.
- **The CLI** is `apps/desktop/src-tauri/src/extension_cli.rs`, dispatched
  by `main.rs` before Tauri boots exactly like `oxplow hook`. It takes a
  bare name (under `--root`, else the project above the cwd: the nearest
  folder holding `.oxplow/`, never the bare cwd; none found refuses and
  names `--root`) or the extension folder's path
  (the project is read off `…/.oxplow/extensions/<name>`). `check` never
  opens the project's database (`check_never_reads_the_project_database`);
  only `--impact`, a review of what a change does to the person's pages,
  reads `<state>/local.sqlite` **read-only** (`Database::open_read_only`:
  no migrations, no writes). Exit 0 clean, 1 with errors (or an SDK error such as an unknown
  extension), 2 usage.
- **`oxplow_validate_extension`** returns the `CheckReport`, not
  the bare `Extension`; the extension is inside it.

The `oxplow-extension` skill requires `check` after every edit.

## Answerability

`crates/oxplow-sdk/src/answerability.rs` checks that an agent
reading the right skill can answer the questions oxplow, or an extension,
exists for. The questions live on the **pages** that answer them: a page's
`answers: [{ question, about?, params, skill? }]` (an entry with `about`
is phrased with "this" and offered on pages for that kind of ref). Core has
no questions files: the pages carry them, including small pages with no
`category` that exist to hold a question (`collectors`,
`branch-sync`, `task-actions`, …), and a question that says "do this"
is held by a page with a whole-page action running that command. A part
and a query carry no answers: a question about what one shows goes on a
page that hosts it.

- **`answerability::check_pages`** (with `live_pages` for the live half):
  the answer's `skill` names every dataset the page's `sql` loaders read,
  every command its `command` loaders run and every command its whole-page
  actions run (no `skill`, a user extension's, skips that); the skill's text
  is `skill_full_text`, so a dataset is named by the skill or any of its
  references, as a whole word in any case (`answerability::names`:
  `v_commit_file` doesn't name `v_commit`); a dataset is a table the query
  reads (`datasets_in`: after `FROM`, `JOIN` or a comma in a `FROM` list),
  never a `v_*` word in a string, a comment or an alias. An action's
  command must exist and its input fit the command's schema. The page runs
  with the answer's params with no loader failing (`RunTarget::Spec` over
  the throwaway `Services`), and `about` names a declared resource. A
  question whose skill doesn't lead there is a finding, which is the point:
  when a capability grows, its questions say which skill must learn about
  it.
- **In tree:** `every_page_answer_reaches_what_its_skill_names` runs it over
  oxplow's own extensions (and checks the kinds a person is offered
  questions about: file, commit, request, task);
  `a_page_answer_must_be_named_by_its_skill_and_run` the mechanism.
  `oxplow extension test` runs the second half for every extension's pages
  (`ran: answers`).
- **Live** (`OXPLOW_LIVE_ANSWERABILITY=1`): `answerability::live_pages` asks
  this machine's `decide` dataset (`AiService::for_this_machine`: the global
  `global.yaml` and secrets, read only), given only the skill text and the catalog
  (every `v_dataset` view, every command an agent may run and every tool it
  is offered), what it would reach for first; it must pick the page's first
  loader's dataset or command.
- **An extension's own** `questions.yaml` (`answerability::check`) runs in `oxplow extension test`:
  `skill` is a markdown file in the extension, SQL runs on the test's
  throwaway oxplow, and a command is one on its bus — core's or the
  extension's own `commands:` — or one of its providers' `<id>.<name>`
  (schema from its declarations).

**`oxplow extension test <name> [--only <example>,…]`** (`extension_test/`;
`--only` runs the check and just the named examples, nothing else — the
quick run while iterating; the text report sums up what ran with the
examples as one count and the skipped ones as `N skipped`, the JUnit
form names each; a case is passed, failed or **skipped** (`CaseOutcome`:
an example the host withholds, `ui` steps with no app or no drawing
window — `TestReport.skipped` says why, JUnit gets `<skipped>`; with
`--require-ui` (`test_extension_with`, `test_extension_only`) those two
are errors instead, so the case fails — CI uses it), never a
pass for what didn't run; an example's `expect`
compares numbers by value, so `2.0` holds for `2`) runs on
**a throwaway oxplow** (`Host`, "The SDK" above: activated as boot
activates, its entities created empty, the fixture model answering every
model call). It never reads what runs here — no deployment, no
database — so an extension is tested before its first deploy. **Which
extensions are on is what it declares**: the required
foundation, the one tested, and what each of those `requires:` or imports
from, in turn — and a fixture's own `requires: [<ext>…]` (a fixture key,
same meaning as the manifest's) adds more, on an oxplow of that fixture's
own (an unknown name is a finding). The default extensions are not on:
oxplow's own pages run complete without them. oxtask
and knowledge (oxwiki) are foundation's (always on), so a fixture that makes
tasks or knowledge pages needs nothing extra (`requires:
[oxplow-bundled]` only for what bundled adds: its review pages and
replacements), and a provider's conformance suite, which files work,
runs on an oxplow of its own — deployed in that order,
what one requires before it (`Host::start`). Never the project's list or
one person's enabled-setting overrides, and never a
sibling it doesn't name: a fixture passes or fails the same for everyone
and in CI, and a broken neighbour is no noise in its report. One named
but neither here nor shipped isn't turned on (an import of it reports it
isn't here). Each source is
copied to where the checkout keeps it
(`extensionSources`, so oxplow's own land at `extensions/<name>/`), and
every finding names that path — the file the author edits. It never opens
the project's database. It runs `check` there
(with that registry, so `commands:` examples dry-run), then — only if `check` is clean — each
`intent.examples[*]` by its fixture `fixtures/<name>.yaml` (the event,
job and component forms are in "The SDK"). A fixture's keys are `given`
(steps run first), `when` (what it does: one key names the kind, the rest
are that kind's), `expect`, `steps`, `view` and `model` (`{ replies }`, the
fixture model's answers); any other key is an error (`FIXTURE_KEYS`), and
so is one nothing reads below them, in a `when`, an `expect`, a step, `view`,
`model` or an `observe` (`extension_test/keys.rs`, before the fixture runs): a misspelled
`params` or `loaders` would otherwise pass and check nothing.
**The kinds are one list** (`extension_test/runner.rs` `KINDS`: each kind's key, its
`when` and its `expect`): the runner's "fix:" hints and the skill's table
(`references/testing.md`, between `<!-- fixture-kinds -->` markers) are
made from it, and `the_skill_lists_every_fixture_kind_and_step_the_runner_runs`
fails when the table is stale (`OXPLOW_BLESS=1` writes it). A new kind is
a `KINDS` entry and a `dispatch` arm. The steps and what `observe:` takes
are lists too (`extension_test/keys.rs`), for the key check and the
skill's `<!-- fixture-steps -->` block. The forms:

- `when: { page: <slug | ext/slug>, params? }` with optional `given: [..]`,
  `view: { stream?, thread?, device? }` and `steps: [..]` beside `when`, and
  `expect: { loaders?: { <name>: { rows: n | $any | [ { col: val } | [ val,
  … ] ] | { contains: [..] }, columns?, truncated? } }, nodes?: [{ id, kind?,
  actions? }], text?, alert?,
  badge?, inactive?, actions? }` (`truncated: true | false` on a loader
  is its result's `truncated`, the cap a `grep` loader's `max` sets) — the page runs (`PageRunner`, as a person,
  from the `view`'s stream and thread) after the `given` steps, each `{
  command, input?, as?, confirmed?, bind? }` or `{ rows: { <entity>: [..] }
  }`, in order. Everything is compared by the one rule: a row is its
  columns by name (or its cells, where the example writes the row as a
  list), `rows: n` a count; `nodes` ids are in the
  run's tree (`<embed>/<id>` inside an embed); `alert`, `badge` and
  `inactive` are the run's own; a page's `needs:` are held to what the
  fixture's extensions turn on, as in the app. `actions`
  (the page's, or a node's viz's) list ids, or objects compared on the
  fields they name, spelled as the page YAML spells them (`one_row`, which
  oxplow derives, included) — `actions_like`. A loader that fails
  is a finding naming it. `expect.text` is `{ contains: [..] }` or the exact
  text, against `page_text`.
  - **`view.device`** (`dev-<uuid>`, also a panel's `device`) is the device
    the page is viewed from, as a window's request names its device. It
    supplies the page's `device_id` param, so a page that lists visits shows
    that device's own and the ones with no device. With no `device`, the page
    is viewed by no device: it reads every device's visits and the default
    thread of the stream, not one device's choice. A `device` that is not a
    device id is a finding.
  - **Bind and reuse.** `bind: <name>` on a step keeps its command's result;
    `$name.path` (`.key`, `[n]`) anywhere in a later step's `input`, the
    `params` or an `expect` is that value, its type kept (`$any` is never a
    name). A name nothing bound is a finding that says to bind it.
  - **Scenarios.** `steps:` runs after the first check (no top-level
    `expect`: no first run): `{ given: [..] }` changes the state, `{ expect,
    params?, bind? }` runs the page again — `params` over the example's,
    `bind: { <name>: loaders.<loader>.rows[0].<column> }` keeping a value of
    that run — and findings name the step (`steps[3]: …`).
  - **Materialized datasets are current when read.** The throwaway runs
    the change loop as boot does (`datasets_changed::spawn`), and before a
    read — a page run, a query, a command (`Host::current`) — after any
    step changed something, every asset recomputes at once, each after
    those it reads, a clocked one (`every: 1h`) too, without waiting out
    the coalesce window (`Assets::recompute_all`): a test has no clock to
    wait on. Once per read, not per step, so it costs the run nothing
    measurable.
  - **Inside embeds and mounts.** `loaders: { <embed>/<loader>: .. }`
    names a loader of the page an embed node or a slot mount runs (a
    mount's id is its page's with `/` as `.`: `beta.extra/words`), so a
    mounting extension's fixture runs the host page (`when: { page:
    host/items }`) and checks what it mounted (`loader_at`).
  - **A step acts as a person would** (`PageAt::act`): `{ press: { action,
    node?, row?: { <column>: value }, input?, confirmed? } }` presses one of
    the page's actions on an open run (`run_page_action`), `{ submit: {
    node, input, confirmed? } }` submits a form node (`submit_page_form`);
    both run for real and settle. What it gave — `{ ok: true, result }` or
    `{ ok: false, refused }` — is checked against the step's `expect`;
    without one, a no is a finding. `bind` reads it (`result.<key>`).
  - **Every kind has them** (`scenario`): a fixture that isn't a page's
    runs its `given` steps first, its `when` and `expect` read the values
    they bound, and each `{ when?, expect }` step runs the same kind
    again, its `when` keys over the fixture's. A step is `{ given }` or
    `{ when?, expect }`: one with `when`, `expect` or `bind` beside `given`
    is a `fixture.step` finding (`runner::scenario`), never a `given` that
    silently drops the check beside it. A step whose `when` names
    another kind (`kind_of`) runs that instead — an event, then a `sql`
    read of what it did — and in a page's scenario a step with a `when`
    runs it (another page, a query, a command) and the scenario goes on
    (`step_run`).
  - **`confirmed: true`** runs a command that asks a person first.
  - **What a step sets off lands before the next step.** After each
    command step the host settles (`Host::settle`): every async consumer
    hears what was logged (`EventPump::settle_all`) — the config reactors,
    registered as at boot, among them — and a generation one asked for is
    activated (`ExtensionActivation::serve_pending`, what the owner does
    after its debounce). So `oxplow.capability.choose` is in effect for
    the next run, as it would be for a person.
  - **One oxplow per example that makes data.** An example with `given`,
    `steps`, `rows` or `setup`, or one that runs a job, logs an event or
    files a component's items (`makes_data`), runs on a fork of the
    throwaway
    (`Host::fork`: its files copied but the deployment store, which is
    linked — a deployment never changes once made, and copying it per
    example was ~90% of the files a run wrote and removed (the load
    `fseventsd` shows); a step that deploys in a fork would write to the
    store all its siblings share; and its database as the deploys left
    it — `Database::copy_in_memory` of a snapshot taken before anything
    ran — so the fork boots what was deployed and nothing is built or
    deployed again; ~0.8 s, most of it that boot's activation), so no
    example sees another's data. A fork ends with its example: dropping
    a `Host` runs `Services::stop`, so its database copy and its pool's
    threads are freed (`.context/architecture.md` "A background loop";
    kept, a run of every fixture held gigabytes). Being independent, they run side by side
    (spawned tasks, `side_by_side()`: half the cores, at most four), and
    their findings join the report in the examples' order after the
    shared host's; the CLI's runtime has threads for it. The rest — `check`, the other examples, the answers — share one.
  - **Answers.** After the examples every page's `answers:` entry runs on
    that shared, clean host (`ran: answers`): the page opens with its params
    and no loader fails, else the finding names the page file and the
    question.
  - **The report's cases.** `TestReport.cases` holds a `TestCase { name, ok,
    message, duration_ms }` per thing that ran (`check`, `example <name>`,
    `answers <page>`, `provider <id>`, `policy <id>`), and
    `render(report, Format::Junit)` writes them as one `<testsuite>`.
- `when: { command, input?, as?, confirmed? }`, `expect: { ok, result?,
  commands? }` or `{ ok: false, refused }` — any command run for real
  through the bus as a person (or `as: agent`), then settled
  (`command_run`): what it answered (a script's own answer, unwrapped from
  its composite's `{ result, children }`), and `commands`, the ones that
  ran because of it — the script's steps, then what reacted (audited after
  it). The extension's own command with `answers` is still the dry run
  below, until those fixtures make their data.
- `given: [{ observe: { turn: { prompt?, during?, tools?, write?, answer?, compactions?, context? } } }]`
  (`observe` in `extension_test/observe.rs`; every kind takes `given` and `steps`) —
  what oxplow only learns from what happens around it, made through the API
  core makes it with, and a new kind is added to that `match`, red test
  first, one at a time. `turn` is one turn on the primary thread through
  `hook_ingest.ingest`: `UserPromptSubmit`, the commands made `during` it,
  one `PostToolUse` per tool (`ToolUse` as the harness maps it), the file
  written with a snapshot before and after (`SnapshotTrigger::Startup`,
  `enqueue_startup_diff`), then `Stop` with the answer
  (`last_assistant_message`). The log's projections are delivered between
  the calls and the end (the checkpoint counts the turn's writing tools
  from `v_tool_call`) and settled after it (the checkpoint, then what reacts
  to it). The other kinds: `event` (logged and delivered; effects react),
  `analysis` (an analyzer run in a turn, through
  `Collection::record_static_analysis` as a real run with a parsed report;
  the request's static-analysis observation is derived from it), `commit`
  (`SqliteGitStore::upsert_commit`), `change` (a change's files and
  functions, `SqliteChangeStore::store_results`; it never runs a deep
  analysis, and the materialized datasets over the commit index, like
  `co_change_pair`, fill on a recompute the throwaway doesn't start),
  `test_run` (a `tests` capture and its `oxplow.test_case` facts through
  `SqliteFactStore::record_facts`) and `snapshot` (one take in the
  snapshot log, `SqliteSnapshotStore::record_take`; `trigger: turn_end` makes
  it the latest turn's end take, so its files are that turn's; the runtime
  registers `symbols.collect` as boot does, so a file with a `body` reaches
  `v_symbol`), `diagnostics`
  (`SqliteDiagnosticStore::replace_file`), `symbols` (`SqliteSymbolStore::record`
  at a snapshot taken with the file), `collect` (`run_event_collectors`),
  `run` (`contribution_run_store`, read through `v_contribution_run`).
  A run can set `version`, `days_ago` for its start, `wall_ms`, `cpu_ms`,
  `peak_bytes`, `ai_calls`, `scopes` (scope names mapped to call counts)
  and `decisions` (entries with `need`, `name` when the need has one,
  `decision` and `reason` for denials and unenforced checks). For example,
  `{ need: scope, name: sql.read, decision: denied, reason: missing grant }`.
  With `live: true`, the store begins the run and leaves its outcome and
  costs NULL. `caused_by: <event type>` sets its `cause_event_id` to the
  latest logged event of that type (a collector's run for that event). Other kinds include `health` (`disable_tx`), `token_usage`, `hint`
  and `nudge` (their stores), `conversation` (a harness's saved
  conversation as `v_agent_conversation` lists it, `{ harness, id, title?,
  first_prompt?, started_at?, updated_at?, size_bytes?, parent? }`, or `{
  harness, unavailable: <why> }`: `SavedConversations`, whose stand-in a
  throwaway turns on at boot, so a fixture never reads the machine's
  conversations or runs its `codex`; a harness given nothing lists nothing),
  a `project:` given (fully qualified registered keys, written through
  `oxplow.config.set` at explicit project level; legacy nested vocabulary is refused), and a `turn` that
  also takes `thread`, `session`, `conversation` (what the hooks name and the
  session is bound to: default `fixture`, `null` for none), `prompt: null` +
  `subagent` (a hand-back), `peer` (another session's message, `prompt` its
  text), `job` (a background job's report: the id of the call that started
  it) and `pre: true` on a tool; none can set the time of a hook (a tool call
  or a turn is as old as the run), only a `run`'s `days_ago`,
  `analyze` (`change_analysis::ensure_change`: a working or commit change
  analyzed to the end, a working one's file list refreshed first
  (`refresh_files`, as the change reactor does on every move: which files
  are staged or untracked); real files come from `turn.write` and real commits from
  `oxplow.vcs.stage` / `oxplow.vcs.commit` (a step that runs an `oxplow.vcs.*` command restates the commit index after it, as the app's watcher of `.git` does on a ref move, so the commit is in `v_commit` and linked to the requests that made its files in `v_commit_request`; `observe: commit` is for a commit no real one stands for, or one at a time you set), a throwaway's forks keep their
  streams in their own folder),
  `refs` (branches, tags and stream heads, `replace_branches` /
  `replace_tags` / `replace_stream_heads`),
  `visit` (a page the person opened, `PageVisitStore::record`; `device:
  dev-<uuid>` names the device it was opened on, none records it as every
  device's),
  `facts` (findings of a declared measure through `record_facts`) and
  `retention` (`event_retention::sweep`, run `days` ahead) and
  `detail_compaction` (`compact_capture_details`, keeping each producer's
  newest `keep` captures' detail whole). A `turn` with `open: true` gets
  no `Stop`: it is still running. A step's `when: { sql }` reads the result, since a `steps` entry
  of a command, event or sql fixture takes the earlier kind in `KINDS`.
- `when: { advisory: <id>, thread? }`, `expect: { lines: [..] }` — the
  extension's advisory run for a thread (the primary one when none) as
  the app runs it on its `on:` (`advisories::for_thread`, over the
  thread's newest request), its text line by line, heading included; on an
  oxplow of its own, since it records what it said (`once_per`).
- `when: { context: <id>, thread? }`, `expect: { text: <string> | null }` —
  the extension's agent context run for a thread (the primary one when
  none) as a prompt runs it (`agent_context::extension_contexts`): its
  text uncut, `null` when it has nothing to say. A text over
  `CONTEXT_BUDGET` is a warning (`context.over_budget`): the agent gets it
  cut.
- `when: { language: <id>, path, body }`, `expect: { symbols?, functions?,
  imports? }` — one file read as a language the fixture's oxplow declares
  (`examples::language_example`): its definitions (`kind`, `id`, `name`,
  `container`, `line`), its functions' metrics (`complexity`, `length`,
  `parameter_count`, `visibility`, `has_doc`, `start_line`) and its imports
  (`module`, `kind`, `line`). A language pack's behavior is tested this way;
  an unknown or unparseable language is an error naming the pack to
  `requires:`.
- `when: { query: <slug | ext/slug>[#loader], params? }`, `expect: { rows,
  columns? }` — a query's last loader, or `<page>#<loader>`: one loader of
  any page file, run alone through `options::source_rows` as an option list
  or a form's open runs it (a page's own `options_from: '#x'` loader does
  not run with the page). A bare `query: <page>` of a page is a finding.
  Its `steps` run as a page example's: `{ given }`, or `{ when, expect }`
  (the query again with other params, or any page, part or panel;
  `query_steps`). A query has no actions, so any other step is a finding.
- `when: { sql, params? }`, `expect: { rows, columns? }` — a read-only query
  over the published datasets, run as a page loader would (an inline page of
  one `sql` loader, `sql_example`) and compared as a loader's: a dataset, a
  decorator's labels or a metric's `metric_grid` tested on its own.
- `when: { collector: <id>, rows?, event? }`, `expect: { entities: { <name>:
  n | $any } }` — a derived collector runs over `rows` (standing in for
  its `input` query, `oxplow_preview_collector(…, event, rows)`) and `event`
  (the event an `on:` collector reacts to, as the envelope), storing nothing, its
  rows typed against the declaration; a collector that calls a model
  (`ai.compute`) runs in the throwaway against the fixture
  model (`model: { replies }`, in the form the role expects, e.g. `{ answers:
  { label: { type: choice, choice } } }` for `ai_classify`); an exec or
  provider-reading collector's example is a warning, not run (it runs a
  program);
- `when: { collector: <id>, files: { <path>: <text> } }`, `expect: {
  facts: [...] }` — a **fact** collector (one with `facts:`) runs over
  `files` as its tree (`MetricsService::preview_fact_collector`, its other
  input keys — `report`, `rows`, `event` (made the envelope) — as its
  input), storing nothing;
  each fact is compared on the keys its expected fact names (it is not run as an
  entity collector);
- `when: { command, input }` — a provider's, run in its session
  (providers.md "The conformance kit");
Every example's `event:` is built by `EventView::fixture` through the
throwaway's vocabulary (core's plus the extensions' declared types,
synced at its start) — extensions-events.md "The event envelope" above: the script gets the
envelope the runtime would hand over, and a fixture that couldn't happen
is an error at it (``fixtures/x.yaml:1: example `x`: event: …``). A
review reads each fixture through that version's own declared types
(`Vocabulary::with_declared`), so a version that adds v2 carries its v1
fixtures to it.

- `when: { effect: <id>, event: { type, payload, subject? }, answers? }`,
  `expect: { commands: [names] } | { skip: <part of the reason> } | {
  reacts: false }` (P8.D12) — whether the effect reacts (`on`/`where`),
  then `effects::dry_run`: its script, its scope calls answered
  from `answers` (per scope, in call order) or for real, the
  composed calls checked against the registry; nothing runs. An
  extension command's is `when: { command: <id>, input, answers? }`,
  `expect: { commands?, result? }` (each compared on the keys it names:
  a read command's example checks what it answers) or `{ refuses }`;
  `{ skip: $any }` matches any skip (`reaction_problem`);
- `when: { event_type, v?, payload }`, `expect: { valid: true | false,
  upcast?: <payload> }` — the payload against the extension's declared
  schema (the newest version without `v`), and its upcast;
- `when: { wikilink }`, `expect: { uri: <canonical URI> | null }` — what
  `[[…]]` names with the extension's resources beside core's;
- no fixture is a warning; an `input` naming none of these is an error.

Then `questions.yaml`, each provider's conformance kit, and (P8.B5) each
`materialize: { incremental: <column> }` dataset on its fixture
`fixtures/dataset-<name>.yaml` — `before:` and `after:`, each `{ <table>:
[{ column: value }] }`: in a rehearsal (rolled back), `before` is written
and the dataset built whole into a temp table keyed like its `m_<view>`,
`after` is written, the rows past its watermark are appended, and what
it holds is compared with its SELECT's rows now
(`datasets::incremental_matches_full`). A difference is an error at the
dataset's line in `extension.yaml` ("misses n row(s) a full refill holds"
— a watermark that doesn't grow as rows arrive drops a row below it
unseen, which nothing at run time can tell); an append that hits the key
passes (the runtime refills then); no fixture is a warning.

## Fixtures for observers (contract, being built)

New fixture forms for the shared-models work ([models.md](./models.md)):

- `requires: [shelf, shelf-folder]` at a fixture's top: the examples
  that run together (the existing key).
- `given: - { files: { "<path>": "<body>" } }` writes project files
  (`"<path>": { repeat: "<text>", times: n }` writes `text` n times, a
  large file a fixture need not spell out);
  `given: - { remove_files: ["<path>"] }` removes them; `given: - {
  rename_files: [{ from, to }] }` renames (built, `extension_test/observers.rs`;
  a path is relative to the throwaway's project root, no `..`, not
  under `.git`; it is a `given` step, so it also runs inside a scenario's
  `steps: - given: [..]`). A step's `root: local | home | "agent:<harness id>"`
  puts its paths under that folder root instead (`observers::root_base`):
  the throwaway's own folder for it (`Services::folder_base`), never the
  person's home, so a fixture of a store outside the project runs anywhere.
  An observed turn's tool takes the same `root` (`tools: [{ name: Read,
  kind: read, root: local, paths: [oxwiki/a.md] }]`): its paths become
  absolute under that folder, as an agent names a file outside its worktree.
- `given: - { store_sql: { extension: <name>, sql, params? } }` (built,
  `observers::given_store_sql`) runs one statement on that extension's own
  SQLite file from outside, as a person's sqlite3 or `oxplow-dev` would: no
  command, run or event. The extension must be loaded (the fixture's, or one
  it `requires:`) with `storage: { sqlite: true }`; when its file isn't made
  yet its migrations run first, as its first use would. It proves a store
  sees a write that wasn't its own command's: the next `when: { collector,
  trigger: sqlite }` states the row (oxtask's fixture does).
- `when: { collector: <id>, trigger: start | sqlite | { files: [{ path,
  op }] } }` (built) runs a collector for real, through `run_collector`, as
  that trigger fires, and applies its output (rows, models, cursor, as a
  live run does). `expect: { ok?, result?, problems? }`: `ok` defaults to
  `true`; `result` is the run's counts (entity rows, `<model>.<op>`)
  compared on the keys named; `problems` are texts the run's problems hold:
  the failure message (with `ok: false`) or, on an ok run, the rows it
  quarantined (`CollectorRunReport.problems`, each naming the row and
  column). `problems: [..]` an ok run with none doesn't match is a finding;
  `problems: []` says it quarantined nothing. The trigger must be one the collector's `on:`
  lists and a files change must match its glob, else a finding at the
  fixture (`fixture.trigger`). Before each fixture every enabled
  extension's `on: start` collectors run once, as the app runs them at
  activation (so a store's first observed change is incremental, not a
  catch-up). Live triggers are off in a fixture, but a
  store command's own write is observed when the command runs (its
  observer collectors run before it returns); any other collector runs
  only when a step says so. Listed in the skill's table
  (`testing.md`, made from `KINDS`).
- `when: { action_point: <id>, context: {...} }` → `expect: { draws:
  none | button | menu, commands: [ids] }`.
- `when: { item_commands: "<item uri>" }` → `expect: { commands: [ids]
  }`. The item may be a web URL (`https://…`, the commands `about: https`)
  or a file or directory URI, with `accepts.url` / `accepts.path` applied.
- `when: { link_text: "<text>" }` → `expect: { links: [{ text, uri }] }`:
  the links the extension's `links:` make in the text
  (`link_rules::find_rule_links`, the matcher the desktop's mirrors).
- `when: { search: "<text>", resource?: <id> }` → `expect: { uris: [...]
  }`, through the search index (not a `LIKE`).

The generated manifest schema includes the optional `root` on a collector
file observer, matching the runtime parser (including `agent:<harness>` roots).
