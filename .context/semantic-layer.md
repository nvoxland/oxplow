# Semantic layer

This doc covers the layer that **all oxplow data** flows through: the
sources that produce data, the dimensions that slice it, the metrics that
aggregate it, and the read-only SQL contract (`v_*`) that views, extensions
and agents query.

> **Status: partly built.**
> - **Current:** the `v_*` read contract for core data, plus `oxplow_query_sql` and
>   the catalog as datasets (`v_dataset`, `v_field`, `v_dataset_lineage`, `v_dataset_test`), and the **fact substrate**
>   (`measure`, `dimension`, `metric_spec`, `metric_capture`, `fact`, cube),
>   documented in [metrics.md](./metrics.md).
> - **Current:** extension `exec` sources that bring external
>   entities in (see "User and extension sources").
> - **Current:** the agent-activity views, stored
>   change analysis (`v_change*`), and extension-declared measures,
> metrics and fact collectors (see extensions.md).
> - **Current:** git, LSP-diagnostic and test-run views
>   (`v_commit*`, `v_branch`, `v_diagnostic`, `v_test_run`, `v_test_case`);
>   spine dimensions and time buckets on fact metrics; entity metrics and
> entity (expression/join) dimensions (see "Entity metrics" in
>   metrics.md).
> - **Current:** starlark/jq derived sources and `sync: upsert`
>   with tombstones.
> - **Current:** the exec-source `network` allowlist, enforced
>   on macOS.
> - **Current:** Settings → Data: every entity with its owner and
>   row count, and the source rows. `v_data_entity` (a live dataset) lists
>   datasets and unsynced entities without counting; a row's count is read by
>   pinning its `name`, so a dataset too big to count within the 5 s timeout
> costs only its own cell.
> - **Current (P4):** every published view is a **dataset**
>   (core files and extensions' `datasets:`, compiled with lineage,
>   contracts, versions and tests; the registry `v_dataset`, `v_field`, `v_dataset_lineage`, `v_dataset_test` are the
>   catalog); the read contract is **enforced** by the authorizer;
>   metrics read in SQL through `metric_grid()` / `MEASURE()` and
>   `metric_findings()`; results carry their `reads` and `freshness`, and
>   views re-run when a dataset they read changed; the code datasets
>   `v_function` / `v_file_metric` over `v_tree_fact`; `v_change_fact` is
>   `v_tree_fact` as of an analysed change's head, for its changed files.
>
> When a piece ships, move it from "target" to "current" here, in the same
> commit.

## Why

Oxplow's UI grew one bespoke page per question: metrics, dashboards,
change analysis, usage. Each page has its own IPC calls and its own opinion
of what matters. The direction ([architecture.md](./architecture.md) →
"Skeleton + semantic layer") is to stop hand-building answers and instead:

- ship **the data** as a stable, queryable layer;
- ship **common sources** of that data;
- let users and their agents build the **pages** they actually want
  ([extensions.md](./extensions.md)).

A page can only be as good as the data it can reach. So **nothing may be
reachable only through a bespoke IPC**. If core has it, the semantic layer
exposes it.

## The three pluggable parts

### 1. Collectors produce data

A **collector** (the target design called it a *source*) records one of:

- **entities**: typed rows with a key and relations (a task, a commit, an
  LSP diagnostic, a GitHub PR);
- **facts**: atomic measurements on the fact substrate (a function's
  complexity, a test case's outcome, a token count); or
- **records**: a test, coverage or analysis report it parses (the
  project's report collectors).

Extensions (oxplow's own code metrics are oxplow-foundation's) and the project
declare collectors in the same format. A collector runs on its `on`: `manual`
(the default), `{ every: <dur> }`, `[<event types>]` (with `where`,
`settle`, `at_most`, `idle`, `force` beside it on the entry) or, for a
report collector, `{ run: test | analysis }`. An effect's `on`/`where` are
the same grammar, read by one parser and one matcher
(`collectors::parse_trigger`, `Trigger::fires`); the old nested
`trigger:` key is an unknown field like any other. Its runtime is `exec`, `starlark`, `jaq` or
`read` (`crates/oxplow-config/src/collectors.rs`; "Collectors" below).

### 2. Dimensions slice data

A **dimension** is a SQL expression or a join over an entity. Examples:
`task.priority`, `file → package`, `file → owner via CODEOWNERS`,
`pr.author`, `issue.cycle`. A dimension can be declared in any
extension (the project's own included) or the person's global files. It applies to every metric whose entity has
the columns it needs. So an extension can add a dimension over data that a
different source owns.

Fact dimensions are keys in `fact.dims_json` (plus the capture-spine
dims), resolved in `metric_engine.rs::dim_value_cached`. **Entity
dimensions** (current) are `dimensions:` entries with `entity`,
`expr` and an optional `join`. They slice entity metrics over the same view.
Today a dimension applies to metrics over its own view only, not to every
entity that has the columns.

### 3. Metrics aggregate data

A **metric** is an aggregation over an entity **or** a fact set, sliced by
dimensions:

- `count(v_oxplow_task) where state = 'done'`
- `median(v_github_pr.merged_at - opened_at)`
- `avg(fact oxplow.coverage)`

Current: a `metrics:` entry with `entity` (plus `where`, `time`,
`value`, `aggregation`) aggregates a view. `time` makes it an event metric,
computed live. Without `time` it is a state metric, captured as facts. Both
kinds go through the same `metric_spec` catalog and read paths (Metrics
page, Metric Detail, dashboards, MCP). Mechanics: "Entity metrics" in
metrics.md.

## Shipped sources (core)

What core publishes, by where it comes from. Each row names its datasets
(`v_<name>`); `v_dataset` lists them all.

| Source | Datasets | Facts |
|---|---|---|
| work | `stream`, `thread`, `request`, `context_read` (tasks are the task model's datasets, `.context/tasks.md`) | cycle time, lifecycle |
| collectors | `collector` (declaration, standing and last run), `collector_run` (run history), `collector_checkpoint` (last successful output and latest finished run), `collector_state` / `collector_credential` (live network and credential standing) | — |
| knowledge | the knowledge pages are bundled's `knowledge_page` (`v_oxplow_knowledge_page`) | freshness |
| git | `commit`, `commit_file`, `commit_task`, `branch`, and change analysis (`change`, `change_file`, `change_function`, `change_import`, `change_duplicate`, `change_test_file`) | churn |
| snapshots | `snapshot`, `snapshot_op` | — |
| lsp | `diagnostic` | diagnostic counts by severity |
| tests & coverage | `test_run`, `test_case` | coverage, pass/fail |
| code metrics | `function`, `file_metric` over `tree_fact` (the current tree of every per-path measure — the engine's fold) | complexity, length, params, TODOs, doc coverage |
| agent | `agent_turn`, `tool_call`, `token_usage`, `agent_nudge`, and agent events (hooks, sessions) as `v_event` `agent.*` | tokens |
| ai | `ai_call` | tokens, latency |
| usage | `page_visit` | — |
| ui | `op_error` (operations that failed in front of the person, from `ui.op_failed` events) | — |
| metrics | `measure`, `dimension`, `metric_spec`, `metric_catalog`, `capture`, `fact`, `request_metric_delta`; series through `metric_grid()`, offenders through `metric_findings()` | — |
| the log and the registry | `event`, `event_content`, `event_checkpoint`, `event_dead_letter`; `dataset`, `field`, `dataset_lineage`, `dataset_test` | — |

Live-only for now — read over LSP or git when asked, not stored, so no
dataset: blame lines, and LSP references. A collector that
stores them would add their datasets. Context reads and
struggle signals (the bundled review policy's `v_oxplow_struggle`, over `v_tool_call`) are what a person reviewing agent work needs most —
**exceptions**, not trends and totals.

## Datasets (P4.2)

**Vocabulary.** The declaration nouns follow standard BI (and Apache
Ossie) terms: a published view is declared as a **dataset** (manifest key
`datasets:`, `DatasetDecl`, registry view `v_dataset`) and its columns
as **fields** (`fields:`, `DatasetField`, `v_field`). The older names stay
where they name machinery, not the declaration: the compiler module
(`datasets.rs`), the registry tables (`dataset`, `dataset_input`,
`dataset_contract`, `dataset_test`), `v_dataset_lineage` / `v_dataset_test`,
the SQL folder (`datasets/<name>.sql`, core's `datasets.yaml`), and the
contribution kind's URI (`oxplow:oxplow/dataset?dataset=<namespace>/<name>`). An
old spelling (`models:`, a dataset's `columns:`, a `models/` folder) is an
unknown field or an unread folder, like any other; oxplow keeps no table of
retired keys.

**Relationships.** A dataset may declare `relationships: [{ from:
<field>, to: <dataset>.<field> }]`: its field `from` holds values of
another dataset's field. `from` must be one of its fields and `to` must
have both parts — errors at the declaration's `file:line`
(`check_relationships`). The target is resolved once every dataset of
the pass has published, the way a `ref()` names one (own, then core;
`<namespace>/<name>` for another extension's): a target naming no dataset, or
no field of it, is the extension's error (the dataset still publishes,
without that relationship; for core it fails the compile). The resolved
ones are stored as `dataset.relationships_json` (V120) and published as
`v_dataset.relationships`, a JSON array of `{from, to, to_view,
to_field}`, NULL when none. They are not part of the contract and change
nothing about how queries or entity dimensions join yet; the `catalog`
tool shows them when one dataset is named. (The `relationships` *test*,
`{ relationships: { column, to, field } }`, is separate: it checks the
rows.)

Every connection registers three scalar functions for URIs
(`oxplow-db/src/sql_functions.rs`): `uri(resource, key1, value1, …)` builds
a canonical URI — the params sorted and escaped, a NULL value left out —
so a dataset or page links to another page
(`uri('oxplow/page', 'page', 'oxplow/job-run-output', 'uri', uri)`)
or builds a record's URI (`uri('oxplow/request', 'id', json_extract(e.payload, '$.request'))`) without
concatenating a prefix; `uri_param(uri, key)` reads one param back (NULL when
the URI lacks it or isn't one) and `uri_resource(uri)` its resource
(`oxplow/task`). **`first_sentence(markdown)`** is a description's
opening for a card or a list row: past headings and the list and quote marks
that lead its line, to the first `.`, `!` or `?` that ends a sentence outside
a code span or a link, its inline markdown kept so a `markdown` column (or a
component's `renderMarkdown`) draws it (bundled's `task-rows` query reads an
item's this way). **`glob_match(glob, path)`** is 1 when the repo-relative
`path` matches `glob`, else 0 (NULL for a NULL argument; a glob that doesn't
parse is an error): `globset` with `literal_separator`, the dialect
`testing.testPaths` use, so `**/tests/**` crosses folders and `*.rs` does
not match `src/a.rs` (SQLite's own `GLOB` has no `**`, so it can't). The
compiled glob is kept per statement. With it, `v_file_kind_rule` (V55
`file_kind_rule_decl`: `kind`, `glob`, `label`, `extension`) says what kind of
file a path is: one row per glob of every enabled extension's `file_kinds:`
(restated with each activated generation) and of the project's
`oxplow.files.kinds` (extension `project-settings`, restated when the
setting changes and at boot):
`SELECT DISTINCT kind FROM v_file_kind_rule WHERE glob_match(glob, :path)`.
`v_language` (V56 `language_decl`: `id`, `title`, `extension`, `enabled`, `analyzable`,
`extensions`, `aliases`, `lsp_ids`, `lsp_package`, `facets`) lists every language every
loaded extension declares, on or off, restated with each generation
(`.context/language-support.md` "`v_language` and the pack suggestion").
Other URIs are selected from their owning dataset's
`uri` column (`.context/resources.md` "Using URIs").

**`read_measure(key)`** returns `key` and records that the query reads the
facts of that measure (`Reads.measures`, with `Reads.measure_scoped` naming
`v_fact` and `v_capture` when read). A page loader that filters `v_fact` on
`measure_key = read_measure(…)` is invalidated only when facts land for that
measure (the capture listener's `MetricSamplesChanged`, which also covers
unknown landings by re-running everything), not on every change to the fact
tables. Use it for every read of `v_fact` and `v_capture` in the query. A
literal key counts even if SQLite never evaluates the call. A prune that
deletes facts announces no measure, so a run scoped this way shows them
gone at its next re-run.

A dataset, and each of its fields, may carry an `ai_context:` block
(`oxplow_domain::AiContext`: `instructions`, `synonyms`, `examples`, all
optional, unknown keys refused): guidance for an agent reading the catalog,
borrowed from Apache Ossie. It is not part of any contract. `DatasetField`'s
equality ignores it, the contract recorded in `dataset_contract` and the golden
leave it out, so editing it never needs a version bump. It is stored as
`dataset.ai_context_json` and, for the columns, one object keyed by column name
in `dataset.column_ai_context_json`. `v_dataset.ai_context` and
`v_field.ai_context` publish it (JSON text, NULL when absent), and the
`catalog` tool returns both. Metrics and dimensions carry the same block
(`metric_spec.ai_context_json`, `dimension.ai_context_json`).

Extension datasets and pages may use `import_ref('binding')` for a dataset declared
in the extension's explicit public `imports`. The host resolves the canonical
target and exact native version before exposing the contribution; an unavailable
optional binding withholds the referring dataset/page. `datasets::import_references`
uses the shared SQL tokenizer, preserving comments, literals and quoted names.
Dataset calls become ordinary `ref('<namespace>/<dataset>')` before compilation, so
lineage and dataset contract enforcement stay in the existing compiler. Pages
receive the quoted public view name. Authoring and impact overlays resolve a
fresh candidate catalog before compiling all enabled dataset definitions and
entity stubs. They use that snapshot throughout the overlay and report candidate
and declared transitive-consumer compilation failures. This does not publish
datasets or pin a production runtime generation. Imports never grant SQL access. See
[extensions.md](./extensions.md) for visibility and dependency propagation.

A published view is a **dataset**: one `SELECT` in a file, reading only
through `ref('<dataset>')` and `source('<table>')`, compiled to a view at
every open (`crates/oxplow-db/src/datasets.rs`, called from
`migrate_and_compile` after the migrations). Core datasets live in
`crates/oxplow-db/datasets/`: `<name>.sql` plus an entry under `datasets:` in `datasets.yaml`
(`name`, `version`, `description`, `fields` — the contract, with each
field's SQLite type and doc — optional `relationships`, and `tests`).
Core's top-level `field_groups:` declares reusable lists of fields. A
dataset's `groups: [contribution_run]` prepends the group's fields and docs
to its own `fields:`. The SQL still names each column in that order. A
field cannot appear twice, and a change to a group changes the pinned
contract of every dataset that uses it.

The build script embeds every file there, and view `v_<name>` publishes
it. The compiler, per owner, in one transaction:

- resolves `ref()` / `source()` with the tokenizer — an unknown dataset or
  table, or a non-literal argument, is an error at `file:line:col`;
- is **per dataset**: one that fails to resolve, compile or check is
  reported on its own (`file:line:col`, first), and only the datasets
  that `ref()` it fail with "reads `x`, which didn't compile"; every other
  dataset still compiles, in a check. (A publish still replaces the whole
  candidate or none — `replace_extensions` rolls back on any error — so
  the check, which sees the candidate's models through stand-ins, is where
  the one real error shows.)
- orders the datasets so each is created after what it reads (a cycle is an
  error naming each dataset and where it wrote its first `ref()`);
- drops the owner's previous views and creates the new ones;
- marks **file-derived** datasets: one that refs an entity a file-reading
  collector writes, or a dataset that does, gets `dataset.file_origin`
  (its owner), and `dataset.shared` when its owner exports it (both shown
  in `v_dataset`); a `ref()` to another extension's unshared one fails
  ([extensions-permissions.md](./extensions-permissions.md) "Rows from repo
  files");
- checks **lineage**: everything the authorizer reports the view reading
  directly (`ReadSession::direct_inputs`) must be a declared `ref()` or
  `source()` — reading a table without `source()` fails. A dataset may
  read datasets that read datasets, to any depth, and may be a top-level
  `UNION` / `UNION ALL` over `ref()`s and `source()`s: what an inner view
  reads is its own, never the dataset's, and each arm is checked as the
  statement's own SQL. A check compiles datasets to **temp views**, which
  the authorizer reports as `temp.<view>`; `ReadSession` records those
  under the view's name (only a temp *table* keeps `temp.`), else a nested
  view looked like an undeclared read (a check failed where the publish
  passed). The converse
  isn't checked: each declared input is a call in the SQL, substituted
  into it, so it's read by construction (and SQLite can't always say so —
  a dataset made only of CTEs reports its reads under the CTEs' names, P7.B5);
- checks the **contract**: the view's `PRAGMA table_info` must equal the
  declared columns, and `dataset_contract` holds what each `(view, version)`
  promised — a changed contract at the same version fails naming the
  column ("bump its version"). A column's **doc is part of the contract**:
  rewording one is a bump too, else every database that recorded the
  version refuses to open. Every core dataset was reset to v1 with the
  migration squash: existing databases had their
  `dataset_contract` rows cleared, and the golden below started over.
  Because that check needs a database that recorded
  the version, the core datasets' contracts are also **pinned in a golden**,
  `crates/oxplow-db/fixtures/dataset_contracts.json` (`{ name: { version:
  columns } }`, every version published): `every_core_dataset_contract_is_
  pinned_at_its_version` fails in CI on a change at a pinned version, and
  `OXPLOW_BLESS=1` pins a new one (earlier versions stay; it never
  rewrites a pinned version, so a bless leaves such a change red). The
  same test also compares the working golden with `HEAD`'s
  (`rewritten_pins`): a pinned version that was edited or dropped in the
  file, by hand or by a bless, is refused naming the dataset ("bump
  `version` in datasets.yaml"), even when datasets.yaml was edited to
  match. Only a new version may be added. Startup (`check_contract`),
  `contract_drift` and `rewritten_pins` compare through one function,
  `Contract::change_to`, so the test never accepts what startup refuses. A sweeping
  rename never edits the golden: a published version's docs stay as they
  were, and the datasets whose docs the rename rewords take a bump;
- records `dataset` (view, name, owner, version, description, compiled
  SQL), `dataset_input` (`ref` | `source`) — V105.

**Who owns a view** is the registry's answer (P4.9, V109): `dataset.kind`
is `sql` (compiled from a dataset file at every open — `drop_all` drops
only these) or `entity` (an extension's synced entity, created by
`collector_store::write_entity` when its collector runs and kept across
opens). An entity view is registered with its extension as owner and its
`ext__<namespace>__<entity>` table as a `source` input, so lineage and
subscriptions see it. `write_entity` replaces a view only when the
registry says it is that extension's entity — core's or another
extension's is refused naming the owner — and recreates a missing view
without dropping its table. `drop_extension` drops the extension's views
by the registry. V109 registered the entity views synced before it.

**Extension datasets** (P4.9, `crates/oxplow-app/src/extension/extension_datasets.rs`).
An extension declares `datasets:` in `extension.yaml` — each entry the same
`DatasetDecl` as `datasets.yaml` (name, version, description, fields,
relationships, key, tests) — with its SQL in `datasets/<name>.sql` (`datasets::join_sources`;
a declaration without its file, or a file without its declaration, is an
extension error). Each publishes `v_<namespace>_<name>`, named by its
manifest's `namespace:`, not its name (dashes as underscores — the entity
views' formula; extensions-manifest.md "Global names come from the
namespace"). Inside one:
- `ref('x')` is its namespace's dataset or entity `x` (its own, or a
  sibling's in `oxplow`), else the core dataset `x`;
  `ref('<namespace>/<name>')` is another namespace's, explicitly;
- `source()` reads only its namespace's `ext__<namespace>__*` tables —
  oxplow's data comes through `ref()`.

**Open datasets** (`open: true` / `adds_to:`). An extension's dataset may say
`open: true`: other extensions' datasets then add rows to it with `adds_to:
<namespace>/<name>`, and its view is its own rows `UNION ALL` each
contributor's (`datasets::wire_open_datasets`, `union_contributors`). One
extension owns a list that many fill: oxplow-bundled's `review_signal` (the
change review's signals) is the first.
- **The union is plain columns**, each arm selecting the open dataset's
  fields by name, so a `WHERE change_id = ?` on it reaches each arm's
  indexes. (A wrapper that typed the columns, `CAST` or `+col`, made every
  read scan every contributor for every change.)
- **Its fields are untyped** (`type: ""`), and its contract is checked by
  name: a compound SELECT types each column from its arms, BLOB where they
  differ. A dataset that reads an open one declares the types `check`
  reports, and a page that filters it binds integers
  (`CAST(:change_id AS INTEGER)`: a BLOB column doesn't convert a text
  param).
- **What it may not declare** (`open_problems`): a `key:`, `tests:` or
  `materialize: { incremental }` (they would check other extensions' rows
  and blame the owner), typed fields, or an `adds_to:` of its own.
- **A contributor** gives some or all of the open dataset's fields, by name
  (one it lacks is NULL in the union, so the owner can add a field without
  breaking anyone); a field the open dataset lacks is its error. It still
  publishes as its own view.
- **Errors are the contributor's, never the owner's**, and it joins nothing:
  a field the list lacks; a target that isn't open; a target in a namespace
  of the pass that declares no such dataset (a typo); a contributor that
  reads, directly or through its other datasets, the list it adds to (a
  cycle). One that fails to compile is left out and the open dataset still
  publishes. An `adds_to:` in a namespace no enabled extension has (the
  owner is off) joins nothing and is no error, so a contributor needs no
  `requires:`. An activation still holds the contributor's extension for
  its own errors, as for any dataset error.
- The open dataset reads each contributor (`dataset_input`), so it
  publishes after them and a materialized one recomputes when theirs move.
- An owner that wants to post-process every row (a severity override from
  its settings) does it in a second dataset over the open one, never in the
  open one's SQL (the union is built around it).

A check (`datasets::check_extensions`, P7.C6) runs the same pass with temp
views, standing an empty view in for each declared entity that hasn't
synced, and hands back what it created for the check's other queries to
read (`SqlQuery::temp_views`) — see extensions-sdk.md "The SDK".

`datasets::compile_extensions` compiles every enabled extension's datasets in
one pass after the core ones — in `Database::transaction`, which takes the
write lock up front and retries `Busy` (run on a raw connection,
the boot pass read first and failed with "database is locked" when
another boot writer committed meanwhile, and a fresh project never got
its extensions' datasets until an extension changed): the last pass's extension views go, the
rest publish in dependency order, each in a savepoint — a dataset that
fails (resolution, lineage, contract, a name that belongs to core or an
entity), and every dataset reading it, is left out and reported for its
extension; a cycle is reported for each dataset in it. Only the primary
worktree's extensions compile (views are project-wide, like source
data). `ExtensionDatasetsService` runs a pass at boot and after a
deployment change, a config change, or a registry change (a
source syncing a new entity); its fingerprint — the enabled extensions'
dataset sources plus the registered entity views — makes a pass over the
same inputs, including the one its own registry writes set off, a no-op.
**Candidate dataset replacement.** `datasets::replace_extensions` supplies a
stricter transaction helper: compile the entire candidate inside its own
savepoint, then retain it only when every extension's diagnostic list is empty.
Any compilation or declared dataset-test diagnostic returns
`TxError::Aborted<ExtensionDatasetErrors>` and rolls back candidate views, registry
rows, contracts, dataset-test records, materialization changes and orphan cleanup.
Storage errors roll back too and stay typed. It does not commit the caller's
transaction; a coordinator must propagate rejection to roll back its other DB
registrations. `Database::replace_extension_datasets` wraps this in the normal
retried write transaction. Rejection never retries; only storage contention does.
An empty successful set removes all extension SQL datasets while core/entity
datasets remain governed by their existing rules.

`PreparedExtensionDatabase` in oxplow-app now captures the dataset set and
vocabulary from one CatalogSnapshot. Its transaction helper wraps strict dataset
and vocabulary replacements in an outer savepoint, so a vocabulary diagnostic
also restores successfully compiled datasets, contracts and materialized data.
It also restates enabled contribution descriptors. With prepared capabilities,
capability rows and switch events join that same savepoint and vocabulary uses
the planned task-tracker recognizer. Mismatched catalog identities are rejected.
It makes no outer commit or runtime swap. The returned vocabulary can be exposed
only after committed, coordinated generation activation.

This API does not change the existing partial-load background compiler: it
continues to use `compile_extension_datasets`. The full generation coordinator
still needs to prepare all registries, decide diagnostic compatibility and
intentional disable/removal policy, publish together and pin compatible reads.
No rollback or concurrency tests were added or run in this slice.

**Versions** (core and extensions alike): a changed contract at the same
version is refused, so a breaking change bumps `version` — and may keep
the old one published under `deprecated: [{ version, file, until }]`.
The kept version compiles from its own SQL file (beside the dataset's) as
`<view>_v<version>`, held to the contract that version published
(`dataset_contract`), until `until` (`YYYY-MM-DD`). Past its date, or
for a version that never published, it isn't kept: an extension hears
why in its errors; core just drops it (a date can't fail boot).

After publishing, each extension dataset's declared tests run
(`run_tests`, results in `dataset_test` / `v_dataset_test`; a relationship's
`to` resolves like a `ref()`); a failing or erroring test is reported for
its extension, and the view stays published. The errors are the
extension's health: `list_extensions` (IPC) merges them into
`errors`; nothing fails boot. `drop_all` removes the
extension datasets' registry rows with their views, so between an open and
the first pass the registry lists none.

Declared tests (`not_null`, `unique`, `accepted_values`,
`relationships`, `sql` returning failing rows) run through
`datasets::run_tests` and record `dataset_test` (`passed` / `failed` /
`error`). A core dataset's failing test is recorded, never a boot failure: a
data problem in someone's database mustn't make it unopenable
(`every_core_dataset_passes_its_tests_on_an_empty_database` keeps the
declarations honest). **Built (P4.2):** all 49 core views are
datasets (`the_core_datasets_reproduce_the_views_the_migrations_made` proves
each one's columns and types equal the migration view it replaced),
`v_dataset`, `v_field`, `v_dataset_lineage`, `v_dataset_test` are datasets over the registry, and `CATALOG` /
`SemanticLayer::describe_schema` are gone. Views are dropped before the
migrations and compiled after them at every writable open; a read-only
open (`oxplow extension check`) uses what the last open compiled.

### Materialized datasets (P7.B2)

A dataset may declare **`materialize: on_change`** (`DatasetDecl.materialize`;
core's `datasets.yaml` and an extension's `datasets:` alike). It compiles and
is checked exactly like any other — its SELECT against lineage and
contract, `dataset_input` recording what it reads — and then publishes as a
view over its own table, **`m_<view>`** (`datasets::materialized_table`),
which has the contract's columns and declared types (not STRICT, so a
computed, untyped column stays untyped, as the view reports it). The
table keeps its rows across opens (they are the last recompute's); a
changed contract recreates it empty for the first recompute to fill.
`dataset.materialize` (V131) records the policy. A dataset never
`source()`s an `m_*` table — its own or another's ("a dataset may not read
itself"); it reads a materialized dataset through `ref()`. A query's own
SQL can't read one either: the read contract refuses it, naming the
dataset over it. `extension check` (the read-only `Pass::Check`) creates the
temp view only, never the table; a table no published dataset reads goes
after the extensions' pass (`drop_orphaned_tables`).

**Recomputing** is the asset runner's ("Assets"): `Assets::sync_datasets`
keeps one `SqlDatasetMaterializer` per materialized dataset — its inputs are
its `dataset_input` followed through live datasets down to tables (and to a
materialized input's own table) — re-run when the registry (`dataset`,
`dataset_input`) changes. One whose SELECT, contract or input tables
changed is re-registered, so its first recompute fills it: a contract
(its columns and its key) can change under an unchanged SELECT (an
input's column changed type, a key was added), a clocked one included,
and the compiler then recreates the table empty. A recompute refills the table, whole,
after its inputs have been quiet for the coalesce window
(or three windows after the first change when they never go quiet), and
is recorded in `asset_state`. The SELECT runs in a read transaction,
outside the write lock, into a temp table with the table's columns, and
is compared with what the table holds as a multiset. Only a different
answer takes the write lock, to `DELETE` and insert the rows read (the
slow-write log names it `refill <view>`; an append, `append <view>`):
an answer that didn't move touches nothing, so its readers hear nothing.
That is what lets a small dataset over a busy input be stored instead of
live: bundled's `finished_cleared` reads the event log, which every agent
event writes, and as a live view it re-ran the Work panel on each one.
**Lineage for subscriptions** routes through the table: a materialized
dataset changes when `m_<view>` is refilled, not when its inputs move, so
`DatasetsChanged` names it and its readers once per recompute. Its
watermark is therefore when it was computed; `v_dataset` adds
`materialize`; when it was computed is `v_asset` (`asset` = the view).
`v_dataset` reads no table the assets write (v2 dropped `computed_at`,
`events_to` and `mode`), so a page that reads it does not re-run on every
recompute of anything.
**Keys** (P8.B1). A dataset may declare `key: [col, …]` — the columns
whose values name one row. Each must be a declared column, named once
(else an error at the declaration's `file:line`). The key is part of the
**contract**: `dataset_contract.key_json` (V141; every version recorded
before it promised none), the golden pins `{ columns, key }` per version,
and adding, dropping or reordering a key at a published version is a
change that needs a bump (`its key became [..]`). A key implies a test,
`key(<cols>)`, run before the declared ones: its columns are never null
and no two rows share them. A keyed materialized dataset's `m_<view>`
takes the key as its `PRIMARY KEY` (a changed key recreates the table
for the next recompute). `v_field` shows each field's
`key_part` (its 1-based place in the key).

**On a clock** (P8.B2). `materialize: { every: 1h }` (the collectors'
duration grammar: minutes `15m` or hours `2h`; anything else is an error
at the declaration's `file:line`) stores the dataset like `on_change` but
recomputes it on that clock, ignoring its inputs' changes — for SQL whose
answer moves with time (`'now'`, "the last 180 days") rather than with a
write. The runner wakes at the persisted `asset_state.computed_at +
every` (at once when it never ran or is overdue), so a restart doesn't
rebuild a fresh one; a contract change recreates the table and drops its
`asset_state` row, so the next recompute is its first build. Each
recompute records the asset's `definition` (a dataset's SELECT and its
table's contract, hashed — `Materializer::definition`, V151), and a record
of another definition doesn't hold the clock: an edited SELECT rebuilds at
once rather than serving the old SQL's rows until the clock comes round.
The contract is in it because a recompute records itself in a write after
its fill: one that ends after the compiler recreated its table would
otherwise leave the new, empty table a record that holds its clock.
What a recompute records and what the clock waits on are one clock,
`Assets`' `Now` (`Timestamp::now`; tests pass one that follows tokio's
paused clock with `with_now`, so the `every:` tests run hours of virtual
time instead of sleeping). `dataset.materialize` records `every 1h` (V142 rebuilt `dataset` for the
wider CHECK); oxplow-bundled's `co_change_pair` is
`every: 1h`.

**Incremental** (P8.B4). `materialize: { incremental: <column> }` keeps
a dataset by appending the rows past its watermark — the highest value of
`<column>` its table holds — instead of refilling it:
`INSERT INTO m_<view> SELECT * FROM (<sql>) WHERE <column> > :watermark`.
It's for append-only inputs, and the compiler holds it to that, each
refusal at `file:line` and pointing at `on_change`: **`<column>` is its
key** (`key: [<column>]`, the table's primary key) — one declared
INTEGER, unique per row, like a row id or a seq. A watermark two rows
shared would let the second slip under `>` unseen, since nothing reaches
the primary key to catch it; a unique one can't. Its
SQL is a filter and projection over **inner joins** of append-only
inputs: it may not group, de-duplicate, window, cap or combine sets
(`GROUP BY`, `DISTINCT`, `OVER`, `LIMIT`, `UNION` / `INTERSECT` /
`EXCEPT`, an aggregate call — `json_group_*` included), outer-join
(`LEFT` / `RIGHT` / `FULL JOIN`), use a subquery (`EXISTS`, `IN (SELECT
…)`, a scalar one, a CTE — any `SELECT` after the first), or read the
clock or randomness (a date function, `CURRENT_*`, `'now'`, `random()`).
An outer join or a subquery makes a row already appended depend on rows
that land later on another input, which no append re-emits and nothing
at run time notices. At run time it refills whole instead when it must:
- an input was **rewritten** — an UPDATE or DELETE, not only inserts
  (`Changed.rewrote`, P8.B3; an event payload expiring is an UPDATE);
- it's the **first build** since it registered (an open, a changed
  SELECT or contract — which also recreates the table);
The flag is sticky until a recompute succeeds. An append that **hits
the primary key** isn't a reason to refill: with the watermark the key,
only SQL that emits one key twice can hit it, and a refill of the same
SQL fails the same way — it's a failure.

**A failed recompute is visible**. Any recompute that fails —
a keyed dataset's SELECT emitting one key twice, a query error — leaves
the last good rows in place, keeps its retry flag, and is recorded in
`asset_failure` (V152) until a recompute succeeds: `v_asset` (v3) shows
its `failed_at` and `error`. (A materialized dataset's `key()` test reads
its table, which by construction holds each key once — so a duplicate
key shows as the asset's failure, not a failed test.) `extension test`'s
incremental check reports an append that fails on its fixture. A row that appears
*below* the watermark is the case nothing at run time can see; `extension
test` checks each incremental dataset against a full refill (P8.B5).
`asset_state` (V143) records each recompute's `mode` (`full` /
`incremental`), the `watermark` it reached and the `row_count`;
`v_asset` (v3) and `v_dataset` (`mode`) show them.

## Metrics in SQL (P4.5)

A query reads metrics as columns of a grid:

```sql
SELECT bucket, "oxplow.language", MEASURE('oxplow.coverage.abs_pct')
FROM metric_grid('day', 'oxplow.language')
```

(The dimension's column is named by its key; a conformed key has a dot,
so the query quotes it.)

- `metric_grid('<day|week|month>'[, '<dimension>'])` — exactly one per
  query; its rows are `bucket` (the bucket's start date, `YYYY-MM-DD`),
  the dimension column when given, and one column per `MEASURE('<metric
  key>')` the query names (keys in `v_metric_spec`, dimensions in
  `v_dimension`).
- **The engine stays the one authority** on what a metric means: each
  `MEASURE` is `MetricEngine::series_for_spec_read` for that spec, bucketed
  and grouped — its aggregation, temporal fold, filter, scale and the cube
  all apply, so a week of a complete measure is its last capture, not a
  SQL sum. SQL then filters, joins and aggregates the grid like any table.
- **How** (`crates/oxplow-app/src/metric_grid.rs`, in the SQL gateway):
  the tokenizer finds the calls; every series is read **before** any
  connection is taken (the engine holds its own pool permits — it runs on
  the one-connection in-memory database); the points become
  `SqlQuery.temp` — `temp."metric_grid_1"` — created and filled on the
  query's connection before the authorizer and `query_only` go on and
  dropped after, on every path; `metric_grid(…)` and each `MEASURE(…)` are
  rewritten to the table and its `"measure:<key>"` columns. The result's
  `reads.measures` lists the measures behind it (what a subscription
  watches, P4.6). `check` resolves the metrics and compiles against an
  empty grid.
- The series are scoped to `SqlQuery.stream` — a page passes its
  `:stream_id`.
- **`metric_findings('<key>'[, <capture id>])`** (P4.8,
  `crates/oxplow-app/src/metric_findings.rs`) is the same mechanism for the
  located items behind a metric: a table of `subject_kind, subject,
  path, line, value, severity, rule, message, branch, captured_at`, one row
  per fact the metric's filter keeps. Without a capture it is the metric's
  **current** state (`MetricEngine::current_facts`: the tree fold for a
  per-path measure, the latest capture per stream and producer for a
  complete one — a fixed item disappears — every fact for an additive
  one); with one, exactly that recording's. `severity` is the fact's own,
  else the value against the metric's `warn_at` / `fail_at` in its
  `direction`. It becomes `temp."metric_findings_1"`; a query may use it
  beside a `metric_grid()` (the gateway plans each over the SQL the other
  rewrote). A formula or entity metric has no findings (an error names
  it). Replaces `v_fact` for "what's wrong now", which a raw fact table
  can't say: an old fact of a since-fixed item is still a fact.
- `metric_grid('capture'[, dim])` keeps **one row per capture**: `bucket`
  is the capture's time and a `capture_id` column joins `v_capture` for its
  branch, provenance and git version — what the metric pages read for
  their recordings (P4.7).
- Errors name the `MEASURE`: an unknown key, a dimension the metric can't
  be grouped by, a formula metric (refused, not empty), and a gateway with
  no engine.
- `grid_rows_equal_the_engine_series` holds the grid to the engine's
  series for every metric, by bucket and by dimension.

## Live datasets

A few published datasets hold state that has **no change hook** to restate it
from: whether a key is in the keychain (`v_ai_provider.key_set`,
`v_ai_role.key_set`), `global.yaml` and `project.yaml` (a person edits them by
hand), which language servers run and whose binary is on disk
(`v_lsp_server`), and a machine's collector standing and credentials
(`v_collector_state`, `v_collector_credential`; per machine, outside the
repo), every setting's effective value (`v_config_value`), the files of a filesystem (`v_file`: the stream's worktree by default), the harnesses' saved conversations
(`v_agent_conversation`: files the harness writes outside oxplow), the
host's paired devices and this computer's standing with it (`v_host_device`,
`v_host_settings`: read from the host as its owner, following `HostChanged`), the
registered agent harnesses (`v_agent_harness`: which `agents:` enables, and the settings each declares), the
repository's working copies (`v_vcs_workspace`; one whose folder is gone
is left out, and each that no stream uses carries its head commit's subject
and time and how many files it has changed: a `log` of one and a `status`,
as of the read), its remotes (`v_vcs_remote`:
`git remote -v`'s fetch URLs, what a forge link is built from; refreshed
on `VcsRefsChanged` and `ConfigChanged`) and how far two revisions
have parted and the commits between them (`v_branch_divergence`,
`v_commit_between`: a graph walk over refs a fetch can move, narrowed to
the pair the query pins — one side pinned, the other ranges over every
branch; neither, every local branch against the default) and every
metric's series (`v_metric_point`: the engine computes it, one row per
capture, narrowed to the `metric` and `dimension` the query pins). A restated table (as `v_extension`, `v_page`, `v_page_answer` and `v_page_param` are, in the
extension-generation transaction) would be wrong between the change and the
next restatement, and nothing says when that is. So these are **live
datasets** (`crates/oxplow-app/src/live_datasets.rs`, `LiveDatasets::NAMES`): the
rows are read when a query names the dataset.

- **How** (the `metric_grid()` mechanism, in the SQL gateway): before it
  takes a connection, `SqlGateway::materialize` finds each live dataset the SQL
  names (`v_<name>`, bare or quoted), reads its rows from the registry the app
  bound (`LiveSources`: the AI service, the LSP session manager, the
  collector listing, the config, the worktree's file list, the stream
  store, the harness registry and the VCS), and hands them to the query as a temp table
  `live_<name>` with a temp view `v_<name>` over it. The temp view shadows
  the core view of the same name for that query alone, and both are dropped
  with it.
- **The core dataset is an empty typed stub** (`SELECT CAST(NULL AS TEXT) AS …
  WHERE 0`): it carries the contract (columns, docs, version, `v_dataset`) and
  gives a `check` something to compile against. A gateway with nothing bound
  to read the sources (a bare `SqlGateway::new`) **refuses** a run naming one
  rather than answer empty, and a test pins that no core dataset is built on a
  live one (it would read the stub).
- **Stream-scoped:** a query runs for a stream (`SqlQuery::stream`, which a
  page sets from its `stream_id` param). A dataset of a worktree —
  `v_file` on the local filesystem, `v_agent_conversation` — reads that stream's, and the
  primary checkout's when the query names none; its rows carry the
  `stream_id` they list. `LiveDatasets::materialize` takes the stream.
- **Narrowed by the query:** a dataset can name the columns it reads
  narrowed by (`live_datasets::pushdown`). When the query certainly keeps only
  rows with `<column> = <value>` (`sql_tokens::equality_filters`: one plain
  `SELECT` reading the dataset once as its only source, the condition a
  top-level `AND` term, a literal or a parameter — an `OR`, `BETWEEN`,
  `CASE`, join, compound, top-level `WITH` or second read of the dataset gives
  none; a dataset read once inside a parenthesised `SELECT`, a CTE body or
  a subquery, is narrowed by that `SELECT`'s own conditions),
  the read gets the value and returns only those rows; anything else reads
  them all, which is always correct. So a page that joins a narrowed
  dataset pins it in a subquery's own `WHERE`, never in the join's `ON`:
  `LEFT JOIN (SELECT ahead, behind FROM v_branch_divergence WHERE base =
  :base AND head = :branch) d ON …` compares one pair; `LEFT JOIN
  v_branch_divergence d ON d.base = :base AND d.head = :branch` compares
  every branch with every other, ~30× slower (branch-status, 2026-11-11). A
  per-row value (`head = s.branch`) is a column, not a value: it narrows
  nothing. `v_file` narrows by
  `filesystem`, `rev` and `parent`: `filesystem` and `rev` pick what is
  listed (a filesystem's own revision vocabulary; an empty `rev` is its
  default), `WHERE parent = :path` is one `read_dir`, not a walk. It lists
  through the filesystem registry's `list`
  (`.context/filesystems.md`), so a folder's rows are the walk's rows for it
  (an ignored folder, or one under one, has none). No `filesystem`
  condition lists `oxplow:local` only. A one-level listing fills each
  file's `size` and `modified_at` with a `stat` (at most 1000 files, 16 at
  a time); the whole tree leaves them NULL, so Quick Open and the link
  index stay one walk. `uri` is built with the URI builders.
- **Made on demand (stored datasets).** The stored-dataset twin of
  "narrowed by the query" (`on_demand.rs`): a dataset names the columns
  that, all pinned by a query's certain `<column> = <value>` conditions
  (`sql_tokens::text_filters`, the same rule; a value may be parts joined
  by `||`, each a literal or a parameter — `Operand::Concat`, how a range
  change's `target` is named from its two sides — and is certain only
  when every part is a text), ask for one thing; the
  gateway has that thing stored before the query runs, when a run (not a
  check) asks for it. `v_commit` and `v_commit_file` by `sha` (the full
  id): `commit_indexer::ensure_commit` runs the workspace's scan first, so
  a commit not yet reached is new history, indexed and logged
  (`vcs.commit.indexed`); one still missing is past
  the horizon, stored and linked but not logged; one git doesn't know
  reads no rows. `v_change` by `kind` and `target`
  (`change_analysis::request`): the row is created now and its analysis
  started in the background when the row is `pending` or its head moved,
  so the query reads the change at once and what reads `v_change_*` reads
  again when the analysis commits. A page names what it shows this way
  (a commit document's `query:`), and so does an agent's `query_sql`. A
  failure to make it is logged; the query reads what is stored. A gateway
  with nothing bound (a check) makes nothing.
- **Cheap, and current:** a read walks in-memory registries, a config file,
  the keychain, the stream store, a worktree's files (`v_file`, unless the query names a folder, walks
  them on every query) or each harness's conversation index;
  it holds no lock while the query runs. Nothing is cached, so a result is
  as current as the query. A live read has no watermark, so a result's
  `freshness` doesn't mention it.
- **Changed, as any dataset is:** `live_datasets::follows` says what changes
  each one — the events about the state it reads (`ConfigChanged`,
  `WorkspaceChanged`, `VcsRefsChanged`, `LspServersChanged`,
  `CredentialChanged`, `ExtensionsChanged`) and the
  datasets it reads through (`v_agent_conversation` follows `v_agent_session`
  and `v_agent_turn`; `v_vcs_workspace` follows `v_stream`;
  `v_branch_divergence` and `v_commit_between` follow `v_branch`, the
  branches an unpinned side ranges over). The bus, as
  it posts such an event, posts the `DatasetsChanged` naming the live datasets
  that follow it (`datasets_changed::announced_after`, so every emitter is
  covered and no backend code listens to the bus) and tells the open page
  runs the same datasets (`EventBus::reach_open_runs`, set once as the
  services are built — the change loop sees only tables, so without it a
  keychain write never re-ran the page showing it). The change loop adds
  the live datasets that read through the datasets a commit changed
  (`live_datasets_reading`). A page over a live dataset then re-runs like one
  over a table: its `reads.datasets` names it.
- **Never a secret:** the keychain is asked whether an entry exists
  (`key_set`, `is_set`), never for its value; a test stores a key and a
  credential and proves neither reaches any column.
- **Adding one:** a stub `datasets/<name>.sql` and its `datasets.yaml` entry (with
  column docs), the name, columns and what it `follows` in `live_datasets.rs`,
  a read in `LiveSources`, and an answerability question. Declare an integer column
  `INT` (what SQLite infers for a `CAST`). If the state does have a change
  hook, restate it in a table instead.

## Subscriptions (P4.6)

What a query read is what it subscribes to.

- **Tables:** every pooled connection gets a preupdate, a commit and a
  rollback hook at init (`crates/oxplow-db/src/changes.rs`). The preupdate
  hook — not the plain update hook — also fires for WITHOUT ROWID tables,
  and while it is set SQLite skips the truncate shortcut, so a bare
  `DELETE FROM t` reports. A table joins the committed set only when its
  transaction commits (a rollback forgets it); temp tables never do. After
  each `Database::call` / `call_mut` / `transaction` / `read` the committed
  set is published — after the commit, so a subscriber that reads on
  hearing it sees the change: `Database::subscribe_changes()`. What's
  published is a `Changed { tables, rewrote }` (P8.B3): `rewrote` names
  the tables the commits updated or deleted rows in — not only inserted
  into — which is what tells an incremental dataset that appending isn't
  enough.
- **Datasets:** `crates/oxplow-app/src/datasets_changed.rs` follows
  `dataset_input` from those tables to every dataset that reads them, directly
  or through other datasets (reloading the lineage when `dataset_input`
  itself changes, and treating a lagged channel as "everything changed" —
  every table touched, the registry included: one `react` for both, so a
  missed batch that held a `dataset`, `dataset_input` or `resource` write
  still re-registers the materialized datasets and the searchable resources'
  indexes),
  stamps each one's in-memory watermark (`DatasetWatermarks`, derivable, so
  not persisted) and emits `OxplowEvent::DatasetsChanged { datasets }`.
- **Results:** `SqlQueryResult.freshness` is the watermark of each dataset
  the query read that changed since the app started.
- **Metric samples:** the same loop announces
  `MetricSamplesChanged { stream_id, measures }` when a commit touches
  `metric_capture` or `fact` (`CaptureListener`: the measures of the facts
  that landed since it last read, per stream; a capture with no facts
  names the measures its producer has recorded, or is not announced when
  it never recorded one). It is the event's one emitter (P7.B1).
  A `metric_grid()` query's `reads.measures` pairs with it: facts land on
  every OTLP burst, and the measure scope keeps a metric tile quiet unless
  its own measures moved.
- **Assets:** the same loop tells the asset runner which tables changed
  (see "Assets").
- **Pages** run on the daemon as open runs (`crates/oxplow-app/src/pages/open_runs.rs`):
  the change loop signals them as it tells the assets, a worker coalesces
  signals for 100 ms and re-runs each open run one of whose loaders read a
  changed dataset or measure (an empty list is "unknown", so everything
  re-runs; a command loader's reads are its declared `reads`), and the
  window fetches what changed. A change announced while a run was in flight
  is remembered and re-runs it once the run's `reads` match it — a write made
  while the window loaded would otherwise never show.
- **Other UI hosts** (the rail's alerts, the explorer) keep their last run's
  `reads` and re-run through `useRerunOnChange` when `datasetsChanged` names a
  dataset they read, `metricSamplesChanged` names one of its measures, or
  `extensionsChanged` says the extension catalog changed (the daemon relays
  the catalog's own signal: a change to the live deployments or the
  `extensions` key; a file path is not the signal). Hosts that list what
  extensions contribute (`extensionsStore`, the launcher, what pages
  answer) reload on it, on `configChanged`, and on a daemon reconnect (a
  change while it was unreachable sent nothing). A burst of commits
  coalesces into one re-run (100 ms). A change heard while a run is in
  flight is remembered as what changed (`MissedChanges`: each dataset's and
  measure's latest time), never as the events: every host hears every
  event, and a list of a boot's burst, copied per event, once spun the
  window's thread for most of an hour.

## Assets (P7.B1)

Derived data whose inputs are **tables** is an asset
(`crates/oxplow-app/src/assets.rs`): a `Materializer` names its asset and
input tables and recomputes it; `Services.assets` (an `Assets` runner) is
told by the change loop which tables each commit touched, marks the
materializers reading them dirty, and recomputes each once its inputs have
been quiet for `COALESCE` (1 s) — a sweep's burst of writes is one
recompute — or `MAX_WAIT_FACTOR` (3) windows after the first change, so
an input written all the time can't starve it. Each recompute is recorded in `asset_state` (V130) and read as
**`v_asset`** (`asset`, `computed_at`, `events_to` — the log's highest
seq as it began — `snapshot_id`, `elapsed_ms`): an asset's freshness and
provenance. A registered asset builds once at registration (its
backfill); a failed recompute is logged and the next change retries.

**A restart rebuilds only what changed.** Which tables a commit touched is
known in memory, so without more every asset would rebuild at boot to be
safe. Instead each table an asset reads or writes (`outputs()`, a
materialized dataset's own table) carries triggers that bump its row in
`table_generation` inside the writing transaction, whatever path wrote
it (`oxplow-db/src/table_generations.rs`, V11). A recompute records
what it was built from in `asset_state.built_from`: this build of the
program (the executable's identity), its `definition()`, its inputs'
generations as it began and its outputs' as it ended. At registration an
asset whose stored `built_from` still matches skips its first build. A
table without the triggers (dropped and recreated, never tracked) is
unknown, so it never matches; nor does a new binary.

An input may name **another asset** instead of a table: the asset then
recomputes after that one does — each recompute the other finishes marks
it dirty — and never while that one is pending (recomputes asked for but
not yet done); its first build waits for the other's. `request_analysis`
reads `metric_cube` this way rather than `metric_capture` and `fact`, so
its series reads are cube-served: racing the cube's backfill at startup,
every one missed and folded a measure's whole history (gigabytes).

Derived data whose inputs include the world **outside** the tables (a
working tree, the VCS tree, a program, an external provider) is ingestion
instead — a collector or a pump consumer, at-least-once and checkpointed.

A **snapshot blob named by a table row** counts as a table input:
content-addressed, it never changes under its name, so a recompute after the
row lands reads what any later one would. `request_analysis`'s diff coverage
reads the blobs of the request's start snapshot and of the snapshot a
coverage capture is pinned to. A blob can only go away (collected), and the
asset then says so on its next recompute — the diff gives no row — rather
than reading something else. A working tree is never such an input.

The metric cube is the first asset (inputs `metric_capture`, `fact`; read
by `request_analysis`): see
[metrics.md](./metrics.md). What a burst costs it is in
[performance.md](./performance.md).

## The `v_*` contract (current)

Every shipped entity is exposed as a stable **read-only SQL view**. They
are the **versioned contract**: pages, extensions and agents read these,
never the physical tables, which stay internal and free to change.

**Shipped today** — each a core dataset, `crates/oxplow-db/datasets/<name>.sql`
(see "Datasets"); the version history in the parentheses is the migrations
that made them before P4.2. `v_dataset`, `v_field`, `v_dataset_lineage`
and `v_dataset_test` are the catalog of all of them:

| View | What it is |
|---|---|
| `v_stream` | streams (worktrees) |
| `v_thread` | threads within a stream |
| `v_oxplow_knowledge_touch` | which threads wrote which knowledge pages, and when each last did (`page`, `thread_id`, `last_seen_at`; bundled's dataset over its `knowledge_touch_record` model; the rail's Finished section) |
| `v_oxplow_knowledge_page` / `_read` / `_ref` | every store's knowledge pages (`uri, store, id, kind, title, url, author, excerpt, body, body_size, outbound_uris, stale_ref_count, read_count, agent_read_count, last_read_at, updated_at`), their reads (agents' from `record.read`, people's opens) and the pins each page holds (`v_ref_pin` of the pages): bundled's datasets over the shared knowledge model |
| `v_oxplow_task` | every store's tasks, bundled's dataset over the model `oxplow/task_record` (`uri`, `native_id`, `provider`, `title`, `body`, `state` (the bucket), `stage` and `stage_title` (the store's own stage, as it declares it), `parent_uri`, `assignee`, `rank`, `native` JSON, `created_at`, `updated_at`, `closed_at`), excluding deleted; oxtask tasks are `oxplow:oxplow/task?id=tsk<n>&provider=oxtask` |
| `v_snapshot` | worktree snapshots, with `tree_hash` (whole-tree identity, V96) |
| `v_snapshot_file` | every captured version of a file (`file_snapshot`): its snapshot, stream, path, storage class, size and `content_hash`. A snapshot records only what changed since the stream's previous one, so a file's history is its rows, and `kind` (v2) says what the snapshot did to the path: `added`, `modified`, `deleted`, or NULL when the row changed nothing (P11), and `first_changed_at` / `last_changed_at` (v3) say when the file watcher first and last reported the file changed since the previous take, NULL when the take found the change itself (the startup sweep, a file with no watcher event) |
| `v_snapshot_op` | the snapshot operation log: one row per take (a new snapshot or an unchanged tree) with `parent_snapshot_id`, `trigger`, thread / turn anchors, `elapsed_ms`, `budget_ms`, `over_budget` (V97) |
| `v_measure` | fact-type catalog |
| `v_capture` | the scan/run that produced facts |
| `v_fact` | atomic measurements, joined to `measure_key` and capture context |
| `v_oxplow_task_comment` | comments on tasks (bundled's dataset over the model's `comments` child) |
| `v_oxplow_task_link` | typed links between tasks (bundled's dataset over the model's `links` child) |
| `v_agent_turn` | human prompt → agent answer, per thread (V74); what a turn changed is `v_turn_file` |
| `v_token_usage` | model tokens per thread / request / model, with each turn's prompt (V74, `prompt` V82) |
| `v_page_visit` | pages the human opened, and for how long (V74) |
| `v_event` | the event log: every activity and state change, oldest first by `seq`, with anchors, subject URIs and payload (V94; see [DATA_DATASET_X.md](./DATA_DATASET_X.md) "event_log"); `payload_expired_at` since V102) |
| `v_contribution_run` | One row per recorded contribution run. Its `uri` is an `oxplow/contribution_run` resource. Holds identity, actor kind and id, cause, timing, outcome, cost, scopes and permission decisions. `parent_run_id` links to a recorded parent. `thread_id`, `turn_id` and `session_id` link to their datasets. Live rows have NULL `finished_at`, `outcome` and cost. Finished rows have a 90-day window by default. Successful commands with recorded input stay, and refused commands age out after 30 days. |
| `v_command_run` | One row per recorded command run, including reads and unchanged calls. Joins command detail to the shared run. `id` is the integer detail ID. `device_id` is the device a person asked from (NULL when no caller). `changed` says whether the run succeeded and recorded its input, and `undone` says whether its inverse completed. The run's URI opens Run details. |
| `v_job_run` | One row per job with `id`, `job`, `uri`, `intent_key`, `contract_version`, `operation`, `state`, `attempt`, `cancellation_requested` and `queued_at`. Shared run fields describe its current attempt, including `run_id`, `outcome` and measured `ai_calls`. `rounds`, `tool_calls`, `input_tokens` and `output_tokens` follow the attempt's live output. Before the first claim, `extension` and `version` come from the job. [Jobs](./extensions-jobs.md) |
| `v_job_run_output` | what a job produced as it ran, in order (`job_id`, `attempt`, `seq`): `kind` (`text`, `tool_call`, `tool_result`, `usage`), `at`, `text` (a text row's), `data` (the row as JSON). Written as it streams, so a page over it follows a job live |
| `v_job_run_observation` | what a job's worker said after its attempt was fenced (a lease recovered, a permission removed, a declaration changed): one row per late result (`id`, `job_id`, `attempt`, `fence`, `at`, `outcome`, `evidence`). Evidence only; it never changes the job |
| `v_op_error` | (stored, `materialize: on_change`, as is `v_op_error_output`: both read the event log, which every agent event writes, so a live view re-ran the Alerts page on each one) operations that failed in front of the person in the app, one row per `ui.op_failed@3` event (`oxplow.ui.report_error`): `event_id`, `at`, `stream_id`, `thread`, `label`, `command`, `message`, `exit_code`, `signal`, `duration_ms`, `output_size`, `command_run_id` (the person's failed run's `v_command_run.id`) and `proposal_id` (an approval's proposal), and the person's marks `seen` / `dismissed` (v2: `ui.op_error.seen` / `ui.op_error.dismissed` events, from `oxplow.op_error.*`; the Alerts page lists those not dismissed). The stderr / stdout are the event's `output` body (`oxplow_read` `event:<id>#output`). Kept 30 days, the output 14; an expired event keeps its row with its details NULL and `payload_expired_at` set |
| `v_op_error_output` | what each failed operation printed: `event_id`, `stream_id`, `stderr`, `stdout`, `truncated` — its `ui.op_failed` event's `output` body, read in SQL from `event_content`'s bytes (stored as JSON text). The one event body published to SQL: it is what the person saw on screen. Tool input and output and prompts stay behind `read_event_content` (`v_event_content` lists them without bytes). A failure with nothing captured, or whose body retention removed, has no row |
| `v_event_content` | large event bodies (tool input/output, prompts) by content hash, without the bytes (V102) |
| `v_event_dead_letter` | events a consumer failed on, parked with the error; `pending` ones need `oxplow.delivery.retry` / `oxplow.delivery.discard` (V94) |
| `v_event_checkpoint` | how far each event consumer has read (V94) |
| `v_agent_job` | background jobs an agent started (a background shell or subagent), from first sight to report: the turn it was started in and how that is known (`start_basis`), the turn its report came in, the harness's status and summary; `state` `running`, `reported` or `lost` (its session ended first). Written by the hook ingest (V7) |
| `v_request` | requests (a prompt and every turn it caused): who started it and when, its turns, threads, tool calls, tokens and running jobs, and its live `state` (`running`, `waiting_on_work`, `waiting_on_person`, `finished`); read through `agent_turn.request_id`, nothing stored but identity |
| `v_turn_file` | the files that changed during each turn, joined by time with its stream's snapshot line (the watcher's change times; with none, a capture while the turn ran or in its own end take), stored as takes are logged (`turn_file`), each with `claim` (`named` / `reported` by a call of the turn) and `confidence` (`claimed`, `shared`, `sole`) |
| `v_turn_activity` | per turn, from the events anchored to it and its tool calls: `compactions`, `deliveries` (every prompt delivered in it), `person_prompts` (those a person typed), and where its time went once it ended — `tool_ms` (the union of its calls' intervals), `waits` / `wait_ms` (its waits on the person), `other_ms` (the rest, the union of both taken out, so nothing counts twice; mostly the model's time); kept apart from `v_agent_turn`, which many pages read whole. The session transcript shows the split per turn |
| `v_tool_call` | every agent tool call, from its request to its finish (`state`: `running`, `finished`, `denied`, `abandoned`; `started_at`, `ended_at`, `duration_ms`, `call_id`; v5): the `tool_call.project` pump consumer's projection of `agent.tool.requested` / `agent.tool.finished` / `agent.turn.ended` (one row per call; the call as its harness mapped it, `oxplow-app/src/tool_calls.rs`; paths worktree-relative; a shell call's `ok` is NULL when its harness reports no exit code). `tool` is the harness's own name, `kind` oxplow's (V42; v3) (V77; `turn_id`, `event_id` since V102) |
| `v_context_read` | reads (`kind = 'read'`) of `.context/*.md` (V77) |
| `v_ai_call` | oxplow's own model calls: role, provider, model, caller, tokens, latency, ok/error, a recorded computation's `input_hash`, and its `uri` (`ai_call:<id>`, whose bodies `oxplow_read` gives) (V78, V118; see [ai-providers.md](./ai-providers.md)) |
| `v_ai_result` | recorded AI computations (`classify` / `score` / `summarize` / `extract`), keyed by input hash, model and prompt version, with the output, tokens and the computing call (V118; [ai-providers.md](./ai-providers.md) "Recorded computations") |
| `v_metric_spec` | metric definitions: aggregation, direction, target / warn / fail (enabled lives in project.yaml) (V80) |
| `v_agent_nudge` | guidance oxplow sent the agent mid-request (V80; `turn_id`, `delivered_at` since V102) |
| `v_code_quality_scan`, `v_code_quality_finding` | code-quality scans and their findings (duplicate blocks, with the peer in `extra_json`) (V80) |
| `v_dashboard`, `v_dashboard_item` | user dashboards and their tiles (V80) |
| `v_terminal` | a stream's terminals: shells in its worktree, with the `uri` their PTY is keyed by (V106) |
| `v_request_metric_delta`, `v_request_observation` | per request and stream, how each metric moved over the request's window (`crossing`) and the test runs, diff coverage and analysis its turns made, stored by the `request_analysis` asset (collection.md "A request's analysis"); `seq` runs oldest first, so the highest is the latest: every reader takes `ORDER BY seq DESC` as newest. Diff coverage is the request's start snapshot against the snapshot of the run's capture (collection.md) |
| `v_change`, `v_change_file` (a `working` change's files say `staged` and `untracked`, restated by `change_reactor::watch_working_files` at boot and whenever the stream's refs or index move), `v_change_function`, `v_change_import`, `v_change_hunk`, `v_change_duplicate` | stored change analysis (see "Change analysis" below) (V81) |
| `v_commit`, `v_commit_file`, `v_commit_task`, `v_branch`, `v_tag` | history, branches and tags (V85, V113). The commit indexer (`commit_indexer.rs`, run at boot and on each ref move, `RefMoves`) stores the commits reachable from **every stream's** head — new history whole, up to a 5000-commit horizon (`IndexDepth`), and any older commit a query names by `sha` ("Made on demand") — through the VCS capability (`Vcs::log`/`revision`, `.context/vcs.md`) — with their files (first-parent diff) as it projects them into `page_ref`; `v_commit.parents` (JSON, v2) lets a stream's history be a recursive read from its branch's head. `v_commit_task` reads the indexer's task mention edges and the task → commit links (declared impacts, the requests that worked on the task and made the commit), for every store's tasks. `refresh_refs` restates `v_branch` (`is_default`, v2) and `v_tag` from `Vcs::branches`/`tags` and maps each local branch to the stream checked out on it. The desktop's history panel, dashboard lists, branch picker and new-stream form read these datasets (`apps/desktop/src/vcsHistory.ts`) |
| `v_test_case_stat` | each test's summary per stream, branch and producer (V139): last status and duration, runs, failures, flips, last failed / passed, max and mean duration — updated with every run, the home of per-test history since a run writes change-only per-case facts |
| `v_test_run`, `v_test_case` | test runs (V87), views only. A run IS its `metric_capture` (producer `tests`, or `test-run` for a run that measured nothing), and both views read its verbatim `test-detail` payload in `detail_json`: counts from the payload, cases by `json_each` over `suites[].cases[]`. Cases come from the payload, not the `oxplow.test_case` facts, because those are skipped while every tests metric is disabled. `turn_id` is the capture's own: the turn of the tool call that ran it, which puts the run in that turn's request. A run that only reported counts (`oxplow.test.record_run`) has no cases |
| `v_diagnostic` | what the language servers have published, right now (V86). `lsp_diagnostics.rs` subscribes to the LSP session broadcast and replaces a file's rows per `(stream, language, path)` on each `textDocument/publishDiagnostics` (paths repo-relative, positions 1-based, a URI outside the worktree dropped). Live state: the table is cleared at boot and a server's rows when it restarts, crashes or stops. Only files a server has published appear (usually the open ones, not the whole repo). A view re-runs on `DatasetsChanged` when rows commit; at most every 500 ms per stream, from the first change (so a server that publishes continuously can't starve it), `code.diagnostics.changed@2` is logged per changed file (P5.C5) |
| `v_symbol` / `v_symbol_capture` | the definitions oxplow's own tree-sitter extraction finds in each stream's files, in every supported language, no language server needed (V62) — the current tree, restated per changed file at each snapshot by the `symbols.collect` pump consumer (`uri` `oxplow:oxplow/symbol?path=<path>&symbol=<id>`, no revision, unique per stream; `kind` from one vocabulary; `container` `::`-joined; `signature` the parameter types in overloading languages; the name's `line`/`col` and the whole symbol's `start_*`..`end_*`), and what each snapshot's collection covered (`files_collected`, `files_failed`: content unreadable at the snapshot). Details: language-support.md "Symbols" |

**Column docs live with the dataset, not here.** `datasets.yaml` documents
every column, and the registry is the catalog: `v_dataset` +
`v_field`, read through `oxplow_query_sql` (extension entities too —
their contract is their declared columns). The compile at
open fails if a view's columns and its declared ones disagree, in name,
type or order. So changing a view means:

1. editing its `<name>.sql` and its `datasets.yaml` entry — and, when the
   columns change, bumping its `version` (a changed contract at the same
   version is refused);
2. noting the change here if it breaks readers (removed or renamed
   columns).

An extension entity `<entity>` owned by extension `<ext>` is exposed as
`v_<namespace>_<entity>` (see "User and extension sources").

### Querying (current)

- `query_sql(sql, params?, limit?)` over IPC (`querySql` in `api.ts`) and
  MCP. **Every query goes through the SQL gateway** (P4.1):
  `Services.sql`, `crates/oxplow-app/src/sql_gateway.rs` — MCP and IPC
  `oxplow_query_sql`, pages, advisories, entity metrics, extension checks
  (`oxplow_validate_extension`, `oxplow extension check`) and source inputs alike.
  It takes one `SqlQuery { sql, params (positional | named), limit,
  timeout }`; `check(sql)` prepares without running. Mechanics
  (`SemanticLayer` in `crates/oxplow-db/src/semantic_layer.rs`):
  - First gate: the tokenizer (`crates/oxplow-db/src/sql_tokens.rs`, the
    one tokenizer: strings, quoted identifiers, comments, parameters,
    calls) — exactly one `SELECT` or `WITH`, a trailing `;` aside.
  - Real gate: `Statement::readonly()` rejects anything that writes
    (including `WITH … DELETE`).
  - **The authorizer enforces the read contract** (P4.3; it only
    recorded in P4.1). The query's own SQL — a CTE body included — may
    read datasets (views) and `temp.*` tables; a stored table is refused as
    "`thread` is a physical table, not a published dataset; read
    v_thread",
    naming the datasets whose `source()` it is (from `dataset_input`), and
    never with SQLite's "no such table" (which `explain_unsynced` reads as
    an unsynced source). A table that doesn't exist at all names the
    published dataset it most likely meant ("no such table: v_threads; did
    you mean `v_thread`?", edit distance, read once the session's authorizer is
    off). An unknown column names the columns of each published
    dataset the query names, and the nearest one ("no such column: titel …;
    did you mean `title`? v_thread has: …"), so an agent's next query is
    right without a discovery query (agents spent about one call in six
    guessing columns). `count(*)` over a view is allowed (SQLite reports
    its base table at top level after the view's own reads). **A read's
    accessor is the view *or CTE* it happened in** — SQLite names a CTE,
    not the view around it — so the session takes the statement's own
    CTE names (`sql_tokens::cte_names`): a read in one of them is the
    statement's and is checked; a read in any other view or CTE is a
    view's (a dataset built on CTEs, like `tree_fact`, reads fine). A
    statement CTE sharing a name with a view's CTE refuses more, never
    less. Lineage and `reads` use the same rule (P4.11). Anything but
    a read, select, function or recursion is refused, save the
    `query_only` pragma the session itself runs. `SqlQuery::raw` switches
    to recording only: the person's explorer, through IPC `query_sql
    { raw: true }` — the MCP tool has no such switch — and `oxplow.page.keep`
    checks a spec's query through the enforced path (`check_query_on`, as
    `oxplow.page.show` does), so a raw query can't become a page. A dataset's compile reads its sources in record mode. Installed before `prepare` in a `ReadSession`
    that, when dropped — on every path, a panic included — clears it and
    `PRAGMA query_only`, so the pooled connection comes back writable. The
    result's `reads` is `{ datasets, tables }`: every view read, directly or
    through another view (a `count(*)` over a view reports only its base
    table, with the view as accessor, so view accessors count too), and
    every stored table the query's own SQL read — not one a view read, and
    not a table-valued function such as `json_each`. A CTE's name can be an
    accessor, so a CTE body counts as the query's own SQL.
  - **Parameters bind by the statement's own list:** a positional count
    must match; every `:name` the statement uses must be given (a name it
    doesn't use is ignored, so a host passes one fixed set).
  - Executes under `PRAGMA query_only = ON`. A test proves the pooled
    connection stays writable after a failure at each stage.
  - A 5 s interrupt timer (`InterruptHandle`) stops runaway queries.
  - The row cap defaults to 500 and can be raised to at most 10 000.
  - A single value (a string or blob) is at most 64 MB while the query
    runs (`MAX_VALUE_BYTES`, SQLite's length limit, restored when the
    session ends), so `hex(zeroblob(…))` can't build hundreds of MB. The
    temp database's schema tables (`temp.sqlite_master`) are refused like
    `sqlite_master`.
  - Reading the live datasets a query names (git, the file tree) happens
    before the query runs and ends with an error after 30 s
    (`LIVE_READ_DEADLINE`). `metric_grid()` and `metric_findings()` are
    computed before it too, with no deadline: they run through the
    gateway again, and a wrapper there breaks the compiler's `Send` proof.
    Making a stored dataset on demand (`OnDemand::ensure`: a commit indexed,
    a change analysed) has no deadline either.
  - A run bounded to some datasets (`dataset_policy`) has its policy asked
    before the gateway reads a live dataset or makes a stored one on demand
    (`v_commit` by sha, `v_change`), so a dataset it isn't granted costs
    nothing: no commit indexed, no analysis started.
  - An accessor counts as inside a view only when it is a view or a CTE
    some stored view defines (`view_cte_names`); any other, a CTE the
    statement spelled so the tokenizer missed (a string name, `WITH 'x'
    AS (…)`), is the statement's own and its table reads are refused.
  - Whose rows a query may read: a query with a `reader` (a page's
    extension, an advisory's, an agent context's, a script's) is refused
    another extension's unshared file-derived dataset. A page has no
    dataset bounds (`dataset_policy`): those come from a run's declared
    scopes (`grants::bound_query`), and a page is not a scoped run.
    `truncated: true` means more rows existed. Every host that hands
    rows on says what happened past the cap — see "Completeness and
    coverage" below.
  - Caller mistakes (bad SQL, writes, timeouts) are `Invalid` errors: the
    IPC `INVALID` code, and MCP `invalid_params`.
  - `reads.tables` is empty except in a raw read. Every bundled page,
    advisory, source input and built-in entity metric reads only views —
    audit tests (`bundled_queries_read_only_published_views`,
    `builtin_entity_metrics_read_only_views`) keep it so. A missing column
    is a reason to extend a dataset, not to reach around it.
- Values are `SqlCell`: an untagged `null | boolean | number | string`,
  so the TS binding is a plain scalar union. Blobs come back as
  `"<blob N bytes>"`.
- The catalog is SQL: `v_dataset` (name, owner, kind, description) and
  `v_field` (each column's SQL type and doc). The MCP
  `describe_schema` tool and its IPC twin are gone.
- Pages never call models or run collectors on render; they read what
  collectors already produced.
- Everything an extension adds (entities, relations, dimensions, metrics)
  appears in the same datasets (`v_dataset`, `v_dimension`, `v_metric_spec`) and
  the same `oxplow_query_sql` as core data. Agents never need
  an extension-specific tool. Full agent surface:
  [extensions-commands.md](./extensions-commands.md) → "Agents: the MCP surface".

### Completeness and coverage

A query finishing says two things it doesn't establish on its own: that
the rows are all the rows, and that the data behind them was collected.
The result keeps the two apart.

- **Rows: complete, bounded on purpose, or an error.** `truncated` is
  the gateway's flag. A host that returns rows alone never drops it:
  `sql.read` without `page` fails past 1000 rows; with `page: { limit,
  offset }` (limit 1–1000) it answers `{ rows, more, next_offset?,
  warning? }` — `more` says whether rows follow, `next_offset` where the
  next page starts, and `warning` is set when the SQL has no `ORDER BY`
  (pages of an unordered query can overlap or skip). A collector's
  `input` fails past 10 000 rows (`collectors::MAX_INPUT_ROWS`) unless it
  declares `input: { sql, limit }`; then the script gets `limit` rows
  and `input.complete` saying whether they were all of them
  (`collector_runner::input_rows_for_run`). The page view says
  "Showing the first N rows" above a truncated result
  (`apps/desktop/src/page/completeness.ts`, `ResultCompleteness`); a
  compact strip shows nothing. Exactly the cap is allowed; SQL
  aggregation sees every matching row before the cap, and an authored
  `LIMIT` is the query's own subset.
- **Coverage: what fed each dataset read, observed.** `coverage` has one
  entry per collector that declares an entity whose view the query read
  (`collection_coverage::Feeds`, restated on every catalog change):
  `{ dataset, source: "collector:<namespace>/<id>", status, at, error }`, the
  status read at query time from the latest run via `collector_checkpoint`
  and from `contribution_health`. The status is `never` before the first run,
  `failed` after a run that ended in error or was denied,
  `disabled` according to its health, `stale` when its schedule's
  `next_due_at` passed, or `current`.
  Core's own datasets carry no entry: core keeps them current. Nothing is
  inferred from timestamps alone. The page view lists each entry that
  isn't `current` with its last run and error.
- **Generation: what the catalog was.** `generation` is the extension
  catalog's fingerprint (`ExtensionCatalog::generation`) when the query
  ran — an opaque string that changes when any extension does.
- MCP and RPC `query_sql` and page runs return the whole result (over MCP
  also as structured content, typed by the tool's output schema); the
  row-only script reads carry the row guarantees but not coverage.
- `freshness` is separate: dataset changes observed since startup.
- What an agent should do with all of this when it reports numbers is the
  `oxplow-extension` skill's `reading-data` reference (aggregate before
  the cap, metric folds over naive sums, unavailable vs empty, scope), whose
  example queries `reading_data_tests` runs over a seeded project.

## Collectors (P7.B3)

A **collector** brings data in: a program (`exec`), a sandboxed script
(`starlark` / `jaq`) or a provider's read (`read`). It writes
**entities** (rows a dataset can `ref()`), **facts** (measurements on
declared measures) or **records** (a test / coverage / analysis report it
parses — an own extension's report collectors), one of the three. One declaration, `oxplow_config::collectors`
(`CollectorSpec`, `parse_collectors`), serves `extension.yaml` (v1
`sources:` is migrated to it, each `schedule:` becoming an `on:`),
parsed with a `Declarer { extension, namespace, own }`; `.oxplow/project.yaml`
has no `collectors:` (it is refused). The real, tested example
is `examples/extensions/github/` (PRs from the GitHub API via `gh` or
`GITHUB_TOKEN`); the user guide is `docs/guide/pages.md`.

```yaml
collectors:
  - id: prs                    # dotted ids are fine: repo.scan_clone
    doc: The repo's recent pull requests.
    runtime: exec              # or starlark / jaq (derived, below) / read
    entry: sync.sh             # relative, inside the extension folder
    on: { every: 15m }    # or manual; { on: [<event type>], where?: {field: value} }
    env: [GITHUB_REPOSITORY]   # host env vars passed through; nothing else is
    credentials: [GITHUB_TOKEN] # keychain secrets, set in Settings → Data
    entities:
      - name: pr               # view: v_<namespace>_<entity> = v_github_pr
        doc: One pull request.
        key: number
        columns:               # ordered; `type` or `{type, doc}`
          number: int          # text | int | real | bool | time
          title: { type: text, doc: PR title }
        relations:             # documented joins (not executed)
          - { to: v_oxplow_task, on: "v_github_pr.title LIKE '%' || v_oxplow_task.native_id || '%'" }
```

The entry prints `{"entities": {"<name>": [ {col: value, …}, … ]}}`,
and may add `"events": [{ "type", "payload", "subject"? }]` — its
extension's own declared event types, logged with the run (P9.D2;
[extensions-events.md](./extensions-events.md) "Event types").

**Entity vs fact collectors.**

- An **entity collector** (`entities:`) writes rows published as
  `v_<namespace>_<entity>`; `collector_runner` runs it. It may be `exec`
  (needs `process.run`), `starlark` / `jaq` (derived, below; a Starlark one may call
  `ai_*` with `ai.compute`, and read the tree when it declares `tree.read`)
  or `read`.
- A **fact collector** (`facts: [<measure>, …]`) is what a *gauge* was
  until P7.B3. It runs in the fact engine (`MetricsService`,
  [metrics.md](./metrics.md)): its Starlark gets the snapshot tree
  (`files()` / `source_files()` / `ast_query()`, `tree.read`) and, when
  it declares them, the semantic layer and a dataset (`ai.compute`); its input is `{report?, rows?, event?}` (`report: { path,
  format }` parsed — text | json | xml | lcov | lines; the `input:`
  query's rows; the trigger event); it returns `{"facts": [{measure,
  value, subject?, path?, line?, rule?, num?, den?, dims?}], "capture"?:
  {at?, replaces?}}` and nothing else (`collected_of`; `capture` places the
  run's capture and names whose earlier captures it replaces — metrics.md
  "Placed, replacing captures"). A fact on a measure not in `facts:` or not defined is
  dropped. Each run records one metric capture (or a failed one) with its
  run, checkpoint update and `collector.synced@2` event with its `facts` count.
  Snapshot runs keep the delta / full-baseline machinery (pending-baseline
  queue, `scan_kind`, fingerprint, dominated-capture prune).
- A **report collector** (`records: tests | coverage | analysis`,) is any enabled extension's when it reads with a bundled parser or a sandboxed script, and the
  own extension's (`Extension::is_own`; the project's, in
  `.oxplow/extensions/oxplow-custom/`) when it runs a program (`exec`): it parses one `report:` file with a bundled
  parser (`entry: "oxplow:<junit|lcov|cobertura|jacoco|clippy|eslint>"`)
  or its own jaq / Starlark / exec script (paths relative to the extension
  folder; `report.path` relative to the project root), on `on: { run: test |
  analysis }` — when the `collection` reactor detects that kind of run and
  the run wrote the report — or by hand (`oxplow.collector.sync`, which records
  in a thread). The collection service runs it and merges its output into
  the run. Its run history records elapsed wall time and leaves CPU time,
  peak memory and AI call count NULL. Its extension's permissions apply
  (`process.run` for an exec script). [Collection](./collection.md)

**Owners.** Each collector is named by `<namespace>/<id>`. In collector
history and checkpoints, `owner` is that namespace. The shared run's
`extension` names the declaring package. The project's own extension in
`.oxplow/extensions/oxplow-custom/` uses `project` by convention.

- **The project's own extension** declares its collectors in its
  `extension.yaml`, scripts under `collectors/` (relative to the extension
  folder).
- **An extension's fact collector is sandboxed** (starlark or jaq). Only a
  non-bundled extension (the project's own) may declare an `exec` fact collector or
  report collectors, and those need the extension to declare `process.run` like any
  exec collector (the loader refuses it otherwise), approved when the
  extension is deployed.
- **A fact collector gets no `env` / `credentials` / `network`**, and
  `report` is for fact collectors only.

**No `gauges:`.** The retired producer block is a key neither file has:
`extension.yaml` rejects it like any unknown key. There is no migrator.

**Running.** `on:` collectors, entity and fact alike, run from the
`collector.triggers` consumer (below). For a fact collector:
`snapshot.taken` runs a delta collector only when the take recorded
files (not `unchanged`, `file_count > 0`) and a whole-tree one on every
take — an unchanged take after a ref move has a new revision to restate; any other type over the stream's latest snapshot.
`every:` collectors run from the scheduler as the system through
`oxplow.collector.sync`. **`oxplow.collector.sync { collector }` is the one manual run
for every collector** — it replaced `source.sync` and `metric.run`; for a
fact collector it returns `facts`. (`oxplow.metric.rebuild` still runs the
whole-tree baseline.)

**Parse rules.** `entry` for exec/starlark/jaq; `provider: { instance,
collector }` (and nothing a script needs) for `read`, whose records land
in the capability's dataset and which `oxplow.provider.sync` runs; `env`,
`credentials`, `network` only on an exec entity collector; `input` only on
starlark/jaq; exactly one of `entities` / `facts`; `report` only with
`facts`; a fact collector isn't `exec` unless its extension is own;
`records:` with an `exec` runtime only on an own extension (`report.path` may be `{ setting, default }`); `after` and `where` only with `on:`,
whose types must be registered (`v_event_type`); `oxplow.` ids are
oxplow's own.

**An entity collector's run** (`collector_runner::run_collector`) commits
its rows, shared run, detail, checkpoint and `collector.synced@2` event in
**one transaction**. It records a failure while keeping the last good
counts and cursor. The event's subject is
`oxplow:oxplow/collector?collector=<namespace>/<id>`. Its `trigger` is
`manual` (`oxplow.collector.sync` by an actor), `every` (the scheduler
running as the system) or `on`.

- `v_collector_run` exposes one row per run, with the shared run fields,
  the collector's `owner`, `id`, `uri` and per-run `row_counts_json`.
  `latest = 1` identifies the run named by the checkpoint. Older runs
  whose individual counts were never recorded have NULL counts.
- `v_collector_checkpoint` holds one row per collector that has run.
  It exposes the latest finished `last_run_id`, the highest processed
  `last_event_id`, the last successful `cursor_json` and the last
  successful `row_counts_json`.
- `v_collector` joins the declaration to the checkpoint and looks up the
  shared run by its primary key for `last_run_at`, `last_outcome` and
  `error`. Its row counts come from the checkpoint.

Collector history ages out after `CONTRIBUTION_RUN_DAYS`. A checkpoint's
latest finished run stays available for standing queries.

**Health (P7.C2).** Collectors share the contribution failure policy
([extensions-activation.md](./extensions-activation.md) "Health, disable and repair"): three
failed runs in a row disable one (`contribution_health`, key owner / id, kind
`collector`); then nothing runs it until a person's `oxplow.contribution.enable`, and
a page over its view warns that its rows aren't refreshing.

**`on:` triggers** (`collector_triggers.rs`, the `collector.triggers`
async pump consumer). When an event an enabled collector's `on:` names is
logged — and each `where` field of its payload equals its value — the
consumer runs that collector for it (`collector_runner::run_for_event`),
serially, as the system. `where` values are YAML text compared by kind
(`payload_matches`): a string exactly, a boolean as `true`/`false`, a
number by value (`file_count: 1` matches `1.0`); **a field the payload
lacks never matches**, so `where: { trigger: git_refs }` skips every event
type without a `trigger` field:

- **Input.** The `input` SQL binds the event's anchors by name
  (`:stream_id`, `:snapshot_id`, `:thread_id`, `:turn_id`,
  integers, and the event itself — `:event_id` its id, `:event_seq` its
  seq; NULL when absent), and the script gets the event envelope as
  `input.event` ([extensions-events.md](./extensions-events.md) "The event envelope").
- **Once per event.** `collector_checkpoint.last_event_id` tracks the
  highest processed event seq. `collector.synced@2` is caused by the event with a
  per-event dedupe key. They commit with what the run wrote — an entity
  collector's rows, or a fact collector's capture and facts
  (`RunLog::record_with`) — so a redelivered event writes nothing,
  and no run lands without its record.
- **Failure.** A failing collector is recorded and announced like any run
  and doesn't dead-letter the event: one broken collector never holds up
  the rest. An exec collector whose extension doesn't declare `process.run`
  doesn't load, so it never runs.
- **Order.** A collector's `after:` names effects, collectors or core
  consumers (extensions-events.md "Ordering"); collectors of one event run level
  by level. An event waits on the core consumers named by the collectors
  **it triggers** (`after_for(event_type)`); a target nothing declares is a
  load error: an event waits
  for `change.analyze` when a collector it triggers names it, while a
  `snapshot.taken` event doesn't. `on: [collector.synced]` is
  refused at parse.

**Derived collectors** (`runtime: starlark` or `jaq`) compute
entities from data already in the semantic layer:

```yaml
  - id: hot
    runtime: starlark          # def transform(input): return {"entities": {...}}
    entry: sources/hot.star
    input: "SELECT uri, title FROM v_oxplow_task WHERE json_extract(native, '$.priority') = 'high'"
    entities: [...]
```

- **Input.** `input` is read-only SQL through the SQL gateway.
  More than 10k rows fails the run rather than deriving from a partial
  set. The script gets `{"rows": [{col: value, …}]}` and returns the exec
  shape.
- **Sandbox.** It runs in a script worker with no files, network, env or
  secrets. Its ways out are oxplow's own services, each one it declares
  (extensions-permissions.md "Services"): the captured tree (`tree.read`), the
  semantic layer (`sql.read`), its own private state (`state.read`, served by
  StateSource outside SQL), and the `ai_*` builtins (`ai_classify` /
  `ai_score` / `ai_summarize` / `ai_extract`, implied when its script
  names one), recorded computations on the project's AI roles as caller
  `collector:<namespace>/<id>`, whose wait is left out of the budget
  ([ai-providers.md](./ai-providers.md) "`ai_*` functions for sources").
  A model call spends the person's key — on an `every:` trigger, every few
  minutes, run as nobody — so a Starlark script that names an `ai_*`
  builtin (`oxplow_script::ai::calls_ai`: any identifier, so an alias
  counts; Starlark reaches a global only by name) needs `ai.compute`
  in its extension's manifest, approved when the extension is deployed: the
  loader refuses the extension without it, and the run's `ai.compute`
  decision is denied (`RunCollectorError::Denied`, recorded as the run's
  `error`) when the extension lacks it. Only a permitted script is
  handed a dataset at all (the services router builds no dataset for any
  other run, extensions-permissions.md "Services").
  Any other derived collector needs **no permission**: the scheduler runs
  it on its `every:` trigger.
- **Refused at parse:** `env` / `credentials` on a derived collector,
  `input` on an exec collector, and an `input` that names one of the
  collector's own views (a collector can't feed on itself). Reading other extensions' views
  is fine.
- **Scripts** are read with `extensions::read_extension_file`, so bundled
  extensions can ship them.

**Incremental sync** (`sync: upsert`; default `replace`):

- **What a run writes.** The output may add
  `"deleted": {"<name>": [key, …]}`. Each mentioned entity's rows are
  inserted or replaced by key and its tombstoned keys deleted, in the one
  transaction (`collector_store::write_rows_tx` with `EntityWrite::Upsert`).
- **Unmentioned entities** are left alone. A `replace` collector empties
  them instead.
- **Refused:** `deleted` from a `replace` collector.
- **Schema changes.** A changed column set still rebuilds the table, so
  the first run after one holds only that run's rows.
- **Row counts** are the entity's totals after the write.

**Code map.**

| Piece | Where |
|---|---|
| Parse/validate declarations (`CollectorSpec`, `Trigger`) | `crates/oxplow-config/src/collectors.rs` |
| Fact collectors: `FactCollector`, `fact_collectors()`, `run_collector_by_key`, `run_snapshot_collectors` / `run_event_collectors` | `crates/oxplow-app/src/metrics_service.rs` |
| Script services (`runtime::Hosts`, `TreeHost`), `facts_of`, `parse_report` | `crates/oxplow-script/src/lib.rs`, `runtime.rs` |
| Exec, coercion, `run_collector` / `run_for_event`, `CollectorRunner` + the `oxplow.collector.sync` command, scheduler | `crates/oxplow-app/src/collector_runner.rs` |
| The `collector.triggers` consumer (`on:` / `where` / `after`) | `crates/oxplow-app/src/collector_triggers.rs` |
| Entity tables and views, run details and checkpoints | `crates/oxplow-db/src/collector_store.rs` |
| Settings → Data read dataset (`data_entities`) | `crates/oxplow-app/src/semantic_catalog.rs` |
| `v_collector` (standing) / `v_collector_credential`; setting a credential is `run_command oxplow.collector.set_credential`, running is `run_command oxplow.collector.sync` | `crates/oxplow-app/src/collector_runner.rs` |
| MCP `oxplow_preview_collector`; an agent syncs with `run_command oxplow.collector.sync`; standing and credentials read `v_collector_state` / `v_collector_credential` (the `oxplow.collector.sync` command as the agent) | `crates/oxplow-mcp/src/lib.rs` |
| UI: Settings → Data (entities + counts, collector rows, Sync Now, effects, Backfill) | the foundation's `data-*` pages (`extensions/oxplow-foundation/pages/`) |
| UI: credentials per extension | the foundation's `extensions-credentials` page (`extensions/oxplow-foundation/pages/`) |
| `v_data_entity` (live: datasets + unsynced entities; `row_count` for the pinned one), `v_effect_backfill` (live: what a backfill would react to), `v_replacement` (live: each replaceable component with its candidates and the chosen one), `v_command` (live: the command registry `list_commands` reads — uri, id, declaring extension, summary, scope, access, whether a person confirms it, undoable, UI label and group), `v_skill` / `v_slot` / `v_custom_component` (live: the catalog's skills and slash commands with their frontmatter description, page mounts with host, slot and page, custom components with a sentence; each under its `v_contribution.uri`, so they join), `v_provider_instance` / `v_provider_credential` / `v_provider_collector` (live: the provider instances, their credentials' presence and sign-in state, their collectors' reads) | `crates/oxplow-app/src/live_datasets.rs` |

What a contribution is, in a sentence: `v_contribution.description` carries it for a
collector (its `doc:`), a resource, a dimension, an implementation and a custom
component (their `description:`, NULL when absent: none is made up), the same text as
`v_collector`, `v_resource`, `v_dimension`, `v_capability_provider` and
`v_custom_component`; a measure's is on `v_measure`; the other kinds have their own datasets (`v_command`,
`v_skill`, `v_slot`, `v_custom_component`, `v_metric_spec`, `v_measure`).

**Decisions (2026-09-27).**

- **Storage is a re-syncable cache in the main DB,** not the attached
  per-extension DB the first design sketched. Each entity is a table
  `ext__<namespace>__<entity>` (dashes → underscores) plus its
  `v_<namespace>_<entity>` view.
  - Oxplow does all the writing from the declared schema, and no
    extension SQL runs on writes, so isolation buys little.
  - One pool and plain views keep `oxplow_query_sql` simple.
  - Every run writes all of a collector's entities in **one transaction**,
    so a failed run changes nothing.
  - A changed column set rebuilds the table.
  - The store refuses to replace a view it doesn't own: a core view, or
    one from another extension. Extension `work` plus entity `item` can't
    shadow `v_oxplow_task`.
  - `drop_extension` removes an extension's tables, views and state.
- **Permission.** An exec collector runs code, so its extension must
  declare `process.run` (and the `network` hosts and `secrets` it
  uses); the loader refuses it otherwise.
  - A person approved it when the extension was deployed, and a deployment
    is immutable, so the script that runs is the script that was approved
    (see [architecture.md](./architecture.md) → "A repo's config never runs
    a program without a deployed permission").
  - A teammate who pulls the repo deploys the extension themselves, and a
    changed script needs a new deploy.
  - Running is the `oxplow.collector.sync { collector }` command — from the
    UI, a page action, the scheduler or an agent alike. It never approves
    anything: a deploy that adds a permission asks a person, and an
    agent's becomes a proposal.
- **Environment.** The entry gets `PATH`, `HOME`, its declared `env`
  names, its declared `credentials`, `OXPLOW_EXTENSION_DIR` and
  `OXPLOW_COLLECTOR_ID`. Its stdin is `{ "event": … }` (the event
  envelope) when an event triggered it, `{}` otherwise, written on its
  own thread and closed, so a program that never reads it can't block.
  It runs with a 120 s timeout and a 64 MB stdout cap, and both output
  pipes are drained so it can't deadlock.
- **Network** (`net_sandbox.rs`). `network: [api.github.com,
  "*.githubusercontent.com"]` lists the hosts an exec collector may reach:
  - **Pattern syntax.** Lowercase names; `*.` means subdomains only, not
    the bare domain.
  - **Part of the permission.** The hosts must sit under the extension's
    `network:<host>`; widening the list needs the permission, so a
    deploy that adds a host asks.
  - **macOS enforcement** (`net_sandbox::enforced()`: `/usr/bin/sandbox-exec`
    exists). The entry runs as
    `sandbox-exec -p PROFILE <entry>`, where PROFILE is `(allow default)`
    minus outbound network, except unix sockets (the resolver) and
    `localhost:*`.
  - **The proxy.** A per-run `EgressProxy` (tokio, `127.0.0.1:<random>`)
    handles `CONNECT host:port` and absolute-form `http://` requests. It
    forwards only declared hosts, rewrites the request line to origin
    form, and answers anything else `403`. The entry gets
    `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`, in both cases, pointing at
    it. Direct connections fail in the sandbox, so the proxy is the only
    way out. No `network` means no egress.
  - **Gaps.** Other localhost ports stay reachable. Tools that ignore
    proxy variables simply can't connect. Other OSes run unsandboxed, and
    the listing's `network_enforced` is false, so the deploy prompt says
    "not enforced on this OS". Linux would need unshare/seccomp or a
    network namespace.
  - **Verified** (2026-09-27, macOS 27): `gh api` and `curl` in the GitHub
    example sync through the proxy. The macOS-gated test
    `a_sandboxed_source_reaches_only_its_declared_hosts` pins
    declared → 200, undeclared → 403, and direct → blocked.
  - **Derived collectors** can't declare `network`.
- **Credentials.** `credentials: [NAME]` declares secrets the entry gets
  as env vars. Values live in the OS keychain (`Services.secrets`, shared
  with AI provider keys) under account
  `source:<project key>:<extension>:<NAME>` (the project key is a
  hash of the canonical project path, shared by its worktrees). So neither
  another extension nor a same-named extension in another repo can read
  one by declaring the same name. Credentials set before (no
  project in the account) aren't read; set them again.
  - Anyone sets them, as the command `oxplow.collector.set_credential`
    (`value` is `writeOnly`: no record, event or result carries it; only
    names some collector of that extension declares).
    Listings carry `credentials: [{name, set}]`, never values.
  - An unset credential is simply not passed; the script decides (the
    GitHub example falls back to `gh`). A keychain error fails the run.
  - A name can't be in both `env` and `credentials`, or be `PATH`, `HOME`
    or `OXPLOW_*`.
  - A secret reaches the script only if its extension declares the name
    in `secrets:<name>` and the person has set the value.
  - `collector_runner::Collectors` bundles root, store, the
    database and event schemas, secrets and the gateway — the context
    every list/run/set call takes (`Collectors::of(svc, root)`).
- **Where it runs.** Collectors run from the **primary** stream's worktree,
  and their data is project-global, like dashboards.
- **Errors.**
  - `RunCollectorError` distinguishes `NotFound`, `Denied` (its extension
    lacks a permission; nothing ran), `Disabled`, `Failed` (it ran; recorded with its
    event, keeping the last good row counts) and `Storage`.
  - A page reading an uncollected entity gets "reads `v_x`, which hasn't
    been collected yet. Run collector `ext/id`…" in place of SQLite's
    bare "no such table".
- **Scheduling.** A background loop (`spawn_scheduler`, started from boot
  on `Services::spawn_every`, so `Services::shutdown` stops it)
  calls `run_due_collectors` once a minute: every collector with
  an `every:` trigger that's due (`due_collectors`, which is pure and
  tested) runs as the `oxplow.collector.sync` command with `Actor::System` — so
  a scheduled run is audited and logs `command.executed` like one from
  the UI (tested: `the_scheduler_runs_collector_sync_through_the_bus`).
  A disabled collector never runs unattended: the command refuses it.
- **Schema.** A synced entity is a dataset its extension owns: its
  description is its doc plus the joins it documents (`relations`), and
  its contract is its declared columns with their docs, refreshed when the
  declaration changes (`register_entity`). Settings → Data also lists a
  declared entity that hasn't synced (`kind: declared`, no count).

## Change analysis

A **change** is one diff: a `commit` (vs its first parent), an
agent `turn` (by time on its stream's snapshot line: the last take at or
before it began → where it ended, `end_take`: the latest of its own
`turn_end` take, which can land just after it closed, and the last take
at or before its end — never another writer's later take; what the turn
changed, even across a snapshot taken mid-turn; a turn still running is
`NotFound`; target `{"kind":"turn","turnId":"trn12"}`), a `request` on
one stream (its turns there: the take before the first began → where the
last ended, or → the working tree while one runs; limited to the files
its turns changed, `v_turn_file` claimed or sole; target
`{"kind":"request","requestId":"req4","streamId":"str1"}`, the stream of
its first turn when none; keyed by request id per stream; kept current by
`change.analyze` while it's live: a turn of it running there, or one
ended since the stream's previous take, V19 widened the kind CHECK), a stream's `working` tree (vs HEAD) or a `range`: any two
revisions, each spelled as a `rev` is (`working`, `snap:<id>`,
`git:<rev>`), keyed `<base>..<head>` by the sides as resolved (a git side
by its full sha, so `git:HEAD` and the sha share a row), the base empty
for the whole tree at the head (`..snap:5`); target `{"kind":"range",
"base":"snap:3","head":"working","streamId":"str1"}` (the primary stream
when none). A range is the whole diff (no own-files limit), analyzed as a
commit is; one headed at the working tree moves with the stream and is
kept current with the `working` change (below). V101 rebuilt `change` to
widen its kind CHECK, emptying the cache first (rows are recomputed on
demand); `V105__change_range` widened it again, keeping the rows.
`crates/oxplow-app/src/change_analysis.rs`
analyzes it and stores the rows behind `v_change*`; pages (the
oxplow-bundled change cards) only read them.

- **Getting one.** A query that names it, `SELECT id FROM v_change WHERE kind = 'commit' AND target = :sha` (or `kind = 'working' AND target = ''`, the query's stream; or `kind = 'range' AND target = :start || '..' || :end`, the two sides as params — a `start` left NULL would make the whole value NULL, so a page defaults it to `''`), creates it and starts its analysis ("Made on demand" above): how a declared page gets its `change_id`. `ensure_change(target)` (IPC and MCP; not hinted read-only, since it stores the analysis) returns
  the `v_change` row, computing first if needed. It diffs its two
  revisions (`v_change.base_revision` → `head_revision`) through `Trees`
  (shared with the `diff` IPC, `.context/vcs.md`), reads at most 200
  changed files' contents (`analysis_order`: the files an enabled language
  parses first — not `generated` or `vendored` files, nor the `lockfile`
  kind's — then the rest, each by path; `v_change.analyzed_files` of
  `changed_files` says how many it read, and the Review's About rail shows
  "N of M files analysed"), runs `code_analysis::analyze_files`
  (tree-sitter metrics per side, churn, import deltas), and builds rows:
  - files: status, +/−, `is_test` (the
    the enabled extensions' `test_conventions:` plus the project's `testing.testPaths`
    globs — `change_analysis::TestPaths`, read when the analysis runs, so
    a change in config applies to the next analysis and earlier stored
    changes keep what they were computed with; a function in such a file is
    a test function). The "look
    here first" score left core (P7.B5, V137 dropped its columns,
    `v_change_file` v2): oxplow-bundled's dataset `change_interest`
    (`v_oxplow_change_interest { change_id, path, interest,
    reasons }`) computes it in SQL over `change_file` and
    `change_function` — `(1 + log2(1+lines)) × (1 + 0.6·Σcomplexity↑) ×
    (1 + 0.4·Σparams↑) × (1 + (longest new fn − 60)/40)` — using SQLite's
    math functions (`LIBSQLITE3_FLAGS = -DSQLITE_ENABLE_MATH_FUNCTIONS`
    in `.cargo/config.toml`; every database open probes them and refuses
    a build without);
  - functions: added / deleted / modified (signature and/or body), deltas,
    churn and churn share; unchanged ones aren't stored;
  - imports: added/removed, the module as written (V43 dropped the
    zone columns);
  - co-change left core (P7.B5, V138 dropped `change_co_change`):
    oxplow-bundled's `co_change_pair` (materialized over the commit
    index: pairs sharing ≥ 3 commits of ≤ 50 files in 180 days) and
    `change_co_change` (a change's files dormant 90+ days, or whose top
    three co-changers are all absent) compute it in SQL;
  - test files (`v_change_test_file`, V83): for each changed file that is
    a test file or has tests on either side (Rust's inline `mod tests`
    counts), test functions plus assertion calls and skip markers
    before and after (`TestConventions::count`, the enabled extensions'
    `test_conventions:`, a heuristic across languages; the file's language's own comments don't count, so commenting an
    assertion out lowers the count).
  - hunks (`v_change_hunk`, V54): one row per contiguous changed range of
    each analysed file (the same at most 200 files as functions; an added
    or deleted file is one hunk). `head_start`/`head_end` and
    `base_start`/`base_end` are 1-indexed and inclusive. A pure deletion
    has no head range: `head_after` is the head line it sits after (0 =
    before line 1). A pure insertion has no base range. Join a line-anchored
    row (fact, finding, coverage line) to it to keep what is on changed
    lines. Replaced with the rest of the change's results.
- **Duplicates** come later: a background whole-tree scan scoped to the
  changed files (`duplication_scan::DuplicationRecorder`) stores
  `v_change_duplicate` — only while the analysis it belongs to is still
  the change's latest (`change.events_to` unchanged). The same scan is
  recorded as a code-quality scan (`v_code_quality_scan` /
  `v_code_quality_finding`). It writes **no** `oxplow.duplicate_lines`
  facts: only a full-tree scan may restate that metric — the
  oxplow-foundation's collector's, on every ref move (P7.B5,
  [code-quality.md](./code-quality.md)).
  Finished turns scan their end snapshot: `Trees` reads any
  revision (P5.B2).
- **Caching.** A change is keyed by (stream, kind, target) — commit shas are
  resolved to full ids, so `HEAD` and a short sha share one row. Commits
  and finished turns are computed once. `oxplow_ensure_change` reads a working tree's
  or a live request's stored analysis, computing it the first time.
- **Two stages.** Stage one is the file list alone:
  `refresh_files(target)` diffs through `Trees` and stores `change_file`
  (status, +/−, `is_test`) — no file is parsed — stamping
  `v_change.files_at` / `files_events_to`, and for a working tree git's
  `in_progress` operation and `conflicted` count (`v_change` v2, migration
  V2). Stage two is everything else (functions, imports, tests,
  duplicates), stamped `computed_at` / `events_to`. Both write the file
  rows; a list that saw older events than the stored one is dropped
  (`change_store::write_files`). Readers of the file list (the
  Git panel) read stage one; readers of the deep rows compare
  `events_to` with `files_events_to` to know whether it's caught up.
- **Keeping it current (P7.B4).** The `change.analyze` async pump consumer
  (`change_reactor.rs`) recomputes them as the stream moves: on a
  `snapshot.taken` that recorded files (not `unchanged`) or a
  `vcs.head.moved`, it first runs stage one for the stream's `working`
  change, its `range` changes headed at the working tree
  (`SqliteChangeStore::list_working_ranges`; a range between two fixed
  revisions is immutable, computed once like a commit's) and the live
  requests' on the stream — so the lists are always
  current. `watch_working_files` restates the same working-headed lists
  on a ref or index move, and on an edit on disk: the stream's file
  watcher (250 ms debounce) calls `ref_moves.paths_moved`, and the relist looks
  at those paths alone (`git-integration.md` "The working-files list"), so an edit
  made outside oxplow shows in `v_change_file` (and the rail's
  Git panel) without waiting for a snapshot take. Moves queued
  during a relist are folded into one relist per stream. The deep analysis is
  **paced** (`change_reactor::deep_pacing`, the same mechanism as
  collectors' — metrics.md "Pacing"): a take records core's job in
  `pending_run` (`owner` `core`, `id` `change/working/<stream>`,
  `change/request/<stream>/<request>` or `change/range/<stream>/<base>..<head>`) and `crate::pacing` runs `refresh_change`
  once 20 s pass with no further take, at most every 2 minutes; a HEAD move
  or an `agent.turn.ended` (the moment someone looks at a turn's work)
  analyzes at once and clears the job. Each analysis records
  `change.elapsed_ms`; its duplicate scan is timed in
  `v_code_quality_scan` (scope `change <id>`). A
  burst analyzes once: an event a newer qualifying one for the same
  stream supersedes is skipped. A change already being computed
  defers the event (`Busy`, retried); a failure is a dead letter naming
  the stream. Each analysis stamps `change.snapshot_id` (what it was
  computed against) and `events_to` (the log's highest seq as it began;
  `v_change` v3). Results are announced by their commit (`DatasetsChanged`
  on `v_change*`): `useChange` re-ensures when `v_change` changes, so
  asking for a change whose revisions are already stored writes nothing
  (`get_or_create` only reads it) — a write there would announce
  `v_change` and every open change page would re-ask forever. The
  in-memory `ChangeStale` / `ChangeAnalyzed` / `CodeQualityScanned` and the
  invalidation loop are gone. Concurrent requests for the same change
  return it `running`.

Deleted / skipped tests and removed assertions are `v_change_function`
(deleted `is_test` rows) plus `v_change_test_file`, read by the
oxplow-bundled Tests Weakened page. Missing co-change is oxplow-bundled's
`v_oxplow_change_co_change`.

**Still target:** network enforcement off macOS; AI-role columns.
(Extension-declared metrics and dimensions, fact and entity, are current:
see extensions.md.)

## Relation to other docs

- [metrics.md](./metrics.md): the fact substrate this generalizes. Still
  authoritative for facts, captures, the cube and fact collectors.
- [extensions.md](./extensions.md): how pages and extensions consume this
  layer.
- [ai-providers.md](./ai-providers.md): the AI functions sources and pages
  can use.
- [collection.md](./collection.md): test-run and coverage ingest, which
  becomes the tests & coverage source.

## How the authorizer is set

Every connection has one SQLite authorizer, set as it opens
(`oxplow-db/src/authorizer.rs`: the pools' setup, and `datasets::compile`
for a connection opened by hand), because rusqlite (from 0.41) sets one only
through `&mut Connection`, which code inside a transaction (a `Transaction`
lends `&Connection`) can't give. A scope that authorizes what it prepares
sets that connection's **policy** for as long as it lasts
(`authorizer::Policy::set`, a guard): `ReadSession` (the read contract,
lineage checks) and the extension store (its own SQL: no `ATTACH`, no
transaction control; a read: reads only). The authorizer runs on the thread
that prepares, so a policy is kept per thread and per connection (each knows
its id, `oxplow_connection_id()`): another connection prepared on the same
thread meanwhile is never governed by it. With no policy set, it allows
everything.

## Authority on host SQL reads

Host-only `SqlQuery.dataset_policy` checks the datasets SQLite reports during
preparation before stepping the statement. It also traverses `dataset_input`
`ref` lineage so materialization cannot hide dependencies. A failed policy
restores the connection's authorizer and query-only state. Scope calls and
collector `input` use the same policy through `RunContext`; core reads have
no extension authority. Exact `sql.read:<view>` needs are additive; bare
`sql.read` keeps the existing whole-layer meaning. Computed metric table
functions refuse bounded authority until their precomputation has a matching
policy. No extension receives a policy callback or a database connection.

Private extension state does not pass through SQL datasets or query overlays.
Script hosts can obtain a separate StateSource from the gateway's host-owned
project resources, then read a namespace derived from their RunContext. Bare
gateways have no state source. This does not change `run` or oxplow_query_sql's
semantic read contract.

## Generation reader boundary

`SqlGateway::with_activation` gives the gateway and all of its clones the
project's activation boundary, including metric gateways constructed before
boot (a gateway built alone has its own, never activated). The first
activation is the required-bundled baseline staged at boot. `run`, `check`, `recent_events` and `view_names`
hold a reader pin through their complete operation; nested metric materialization
inherits the task-local pin rather than reacquiring the fair lock. Results report
the pinned generation, not a later filesystem fingerprint. Candidate dataset
validation stays outside the active reader scope, and a gateway whose boundary has
not activated a generation serves the current load. Other synchronous metadata and native/background entrypoints
still need an audit for complete reader coverage.

Entity collector completion requests coordinated reactivation only when the
registered entity schema differs from the signature captured with the active
generation (view, version, SQL, columns and key). Ordinary data changes keep the
active runtime and provider processes. Until a generation is activated,
dataset consumers compile against the current fingerprint.

## Shared models (contract, being built)

A **shared model** is an entity table one extension declares (`models:`)
and other extensions fill through the `model.write` service, never SQL.
Its view `v_<ns>_<model>` holds every store's rows with implicit `store`,
`uri`, `fields` and `written_at` columns; `v_<ns>_<model>_field` is its
fields in long form; `v_model_field_decl` lists the declared fields.
Dimensions and metrics over it work as over any entity. A `markdown:`
column's refs, and `uri` / `uris` columns, become `page_ref` edges; pins
make `v_ref_pin` staleness generic. The whole contract:
[models.md](./models.md).
