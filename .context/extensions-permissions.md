# Extensions: Permissions, run context, services and grants

Permissions and approval, the run context, services, grants and host-owned secret references. Part of the extensions docs; the terms and the index of docs are in [extensions.md](./extensions.md).

## Permissions

An extension declares what it may reach beyond the **baseline** in its
manifest's `permissions:` (`oxplow_domain::permissions::Permissions`); a
person approves it when the extension is deployed. The baseline needs no
declaration: pages, panels, slots, decorators, replacements; its
own datasets; a collector's `input:` query (declared and reviewable); its
own commands and the effects, jobs and commands whose scripts compose them;
components that query their own datasets; Starlark and jaq collectors that
don't ask a model; `state.read`, `config.read`, `jobs.read`.

```yaml
# A list, in a script's `needs:` grammar (a scope id, or `<scope>:<qualifier>`);
# absent or [] = baseline only. `oxplow_domain::permissions::PERMISSION_IDS`.
permissions:
  - sql.read                     # ad-hoc read-only SQL (a script's `needs: [sql.read]`)
  - commands:oxtask.task.*  # commands outside its own namespace (`*` one segment, `**` the rest)
  - files.read                   # or files.write (includes read): `needs: [tree.read]`
  - ai.compute                   # models, with the person's key
  - network:api.github.com       # hosts its programs reach (`network:*.example.com` covers the names under it)
  - process.run                  # runs programs: providers, `runtime: exec` collectors
  - secrets:GITHUB_TOKEN         # secrets it reads, by name
  - agent.write                # advisories and skills: text that reaches the agent
```

A map is refused as serde's type error (no retired-key hints: the skill
teaches the current shape). Inside oxplow
the declaration is still the typed `Permissions`; only its spelling is
the list — and what a deployment stores (`v_extension.permissions`,
`v_extension_deployment.permissions`, V117 rewrote the stored maps).

`process` is declared, **not confined**: a program runs with the person's
file, network and process authority (`.context/providers.md` "External
execution authority"), and what a deploy asks says so plainly.

**The loader checks the declaration against the contents**
(`extensions::check_permissions`, at the end of `load_one`): each
contribution that needs something the manifest doesn't declare is an error
at the contribution's line, naming what to add —
``provider `github` needs `process.run`, `network:api.github.com` `` in `permissions:`.
What needs what (`needed_permissions`): a provider with an `entry` or an
MCP `command` → `process`, its `network` and its credentials' names →
`network`, `secrets` (a URL adapter runs oxplow's own adapter: only its
hosts and credentials); an `exec` collector that isn't a bundled parser →
`process`, `network`, `secrets`; any declared `needs` of `ai.compute` /
`ai.discover` → `ai`, `sql.read` → `sql: read`, `tree.read` → `files:
read` (the *declared* needs: a collector's `input:` is baseline); a
Starlark collector whose script calls an `ai_*` builtin → `ai`; an
`ai_provider` implementation → `ai`; advisories, skills and
implementations with skills → `agent`; a custom component's `commands`
outside its namespace → `commands`; a page with a `grep` loader →
`files: read`. A script's composed commands can't be
known before it runs, so they are checked when it runs. A page's
`answers:` are suggestions a person picks, not agent text, and need nothing.

**Approval is the deploy** (`extension_deploy::approved`). The approved
set is what runs: the active deployment's permissions (the running catalog
entry's; a bundled extension with no deployment of its own runs what ships,
`shipped_permissions`). A deploy, rollback or enable whose permissions add
nothing to that goes live at once — a narrower one too. One that adds a
permission changes nothing (no copy, no row, not turned on) and returns
`DeployError::NeedsApproval { adds }`, one line per added permission
(`Permissions::added_over`: "process — runs programs with your authority;
oxplow does not confine them", "network — may reach api.github.com", …).
**An extension someone turned off** (`turned_off`: on the person's disable
list, or off with a deployment still chosen; a new one no layer has heard of
isn't) always asks, even with nothing changed: `NeedsApproval { turns_on }`
says "turned off. Deploy it and turn it on", and lists everything it would run
with, since nothing of it runs now. A new version says "Deploy the new
version" and lists only what it adds; a version that adds nothing doesn't ask.
The command (`oxplow.extension.deploy`, `rollback`, `enable`) raises that
as `NeedsConfirmation` with the lines in `Preview::details`: a person
confirms inline (`CommandConfirm` lists them), an agent's call becomes a
proposal naming them (a deploy's consent check is a person's to approve), and the approval deploys it.
There is no separate approval store: each deployment row records the
permissions it was approved with (`v_extension_deployment.permissions`).
A fresh machine has nothing running, so a teammate's extension waits for
its first deploy here (Startup), which asks for what it declares.

**The Extension page** (foundation's `extension`, `for: oxplow/extension`,
the default): one extension as a document. Its About is a list of sentences
from `extension-facts` (where it comes from, what runs and whether the
source moved on, its permissions as the scope keys written (`sql.read`, each an
item `{text, hint}` whose hint says what it allows), a one-line Problems
summary with counts in words (contributions stopped after failing, failing,
permissions waiting for approval, load problems; none when nothing is wrong)
linking to Extension problems filtered to it) and a link to its
running `extension.yaml`; then its pages (each linking to the Definition of
the running file, `v_page.running_uri`), the other contributions by count,
what it may reach, its deployments (newest first, Roll Back to This) and the
slot `oxplow/extension.runs` for extensions to fill. Deploy, Roll Back,
Enable, Disable, Share with the Team, Stop Sharing and Remove are the page's
actions (the ☰ menu), each offered by a `can_*` column of its first loader;
one that adds permissions asks inline like any deploy.

**The Extensions page** (`extensions`, the launcher's System page; Settings
has no Extensions area) is one table, an extension a row, those needing
attention first: Name (a link to its Extension page; " (disabled)" after it
when it is off), Deployed (`yes` when a deployment runs, the shipped copy
included; `no` for one never deployed or read from its source), Permissions
(the scope keys, alphabetically, each with its explanation as the hover) and
Problems (`no`, else how many, in the problem color and linking to Extension
problems for that extension). Its rows come from the `extension-facts`
page's `summary` (a page with no category) — the one place that turns `v_extension`,
`v_extension_source` and `v_contribution_health` into words and counts.
It has no buttons.

**Extension problems** (`extension-problems`, System) collects everything
wrong with an extension: a contribution stopped after failing (never called
"disabled": that word is for an extension turned off) or failing, permissions
waiting for approval (`v_extension.pending`; the person approves with Deploy on
its page), and load errors. The extension is the `sections` group (its arrow opens
the Extension page) and each problem a subsection under it (titled `<kind>
<contribution>`, `Did not load cleanly`, or `Needs your approval to run` with the
waiting permissions as `format: items`), with Start Again,
Repair with the Agent and Start All Stopped. A link from a one-line summary narrows it with the view param
`#extension=<name>`. The Alerts page embeds this page as its Extensions
with problems section, and the bell counts the same three kinds of
problem (`extensionProblems.ts` `PROBLEMS_SQL`), so there is one meaning
of "an extension with a problem".

What a contribution is, in words, is read from its kind's own dataset, which
joins `v_contribution` on `uri`: `v_command` (summary, scope, confirmation),
`v_skill` (the frontmatter description), `v_slot` (a page mount: host, slot,
page) and `v_custom_component`, all live; the Extension page's contributions
use them as section bodies.

`v_extension.permissions` is the declaration as JSON (`{}`: baseline);
`v_extension.pending` is what an undeployed extension waits on a person
for (the same lines; `[]` when nothing).
The shipped extensions declare theirs like any other: `oxplow-foundation`
`{ ai: true }` (its AI providers), `oxplow-bundled` `{ sql: read, ai: true,
agent: true }`.

## The run context

Every run of extension code — and every bus run — carries one
`RunContext` (`oxplow_domain::run`; the app's constructors are
`run_context.rs`): its run id (a UUIDv7), its parent run, the
contribution it belongs to (its URI, the extension's
`version`, the catalog generation it was built against), its actor,
anchors, subject and cause, its mode, its budget, its cancel flag and
its scope trace.

- **Built by a named constructor, never assembled.** `for_effect`,
  `for_policy`, `for_dry_run` and
  `RunContext::core` fill what that run has and leave the rest `None`.
  Nested work is `child()`: a new run id with this one as parent, the
  same actor, cancel flag and generation, the budget no larger than
  what's left. A child can be another contribution's (a collector a
  person's `oxplow.collector.sync` ran) but never another actor's —
  `placed_in(stream)` only fills an agent's stream its transport left
  out.
- **Modes are explicit.** `Pure` (a composer, an effect's or policy's
  script: it may be run again, no I/O but scope reads), `Transactional`
  (a `Tx` handler), `External` (may call a program, a provider, a
  dataset). What a mode may use is the services table's (`modes`), enforced
  by `RunContext::decide_service` ("Services" below): a pure run asking a
  dataset is refused before its script runs.
- **A run is checked for authority, not for staleness.** `check_authority()`
  refuses a cancelled run or one a live guard fails (and cancels it). A
  generation going out of date is the activation's read lock (a run that pins
  a generation holds it; one that doesn't belongs to its extension's
  deployment, `run_context::live_owner`), so a run carries no "stale" outcome: it ends
  `cancelled`.
- **Who carries it:** the bus (`run_in`, `TxCtx::run`, `Invocation::run`
  — an `External` call carries the command's run), scope calls
  (`scope_calls::Calls::new(run, needs, read)`, counted on its trace;
  `.with_host(layer, runtime)` is the one way every script host —
  commands, effects, triggers, entity and fact collectors — attaches the
  gateway's state, configuration, jobs and AI services, so they can't
  diverge; the host's own `read` keeps its transaction choice),
  a composer (`Composer` gets a pure child; what it calls becomes the
  run's scopes), effects (`for_effect`: the effect actor on the event's
  thread and stream, caused by the event), entity and fact collectors (a child of the
  run that ran them, named for the collector), provider invokes (on the
  wire as `InvokeParams.context`; `host/call`s are answered only inside
  a registered run) and snapshot, filesystem and harness verbs. A page
  acting is `Actor::Page { page_id, on_behalf_of }` (source: the page's
  URI; a node's id is in `actor_id`) and a component acting is
  `Actor::Component` (source: its contribution ref); both act for the
  viewer.
- **Composed commands keep child ownership.** Routing captures each child's
  registered contribution factory with its retained handler. Nested composers,
  transactional leaves and external steps receive that child's context, not
  the parent extension's namespace or declaration. Transactional leaves narrow
  their mode; all children inherit cancellation and live guards. Native scope
  operations capture their implicit backing scope in declared authority.
  Routing and dispatch check run authority. A child command has its own run
  and detail row. Its `parent_run_id` links to the command, effect or job
  that sent it when the sender has a recorded run. Recording the child leaves
  the sender's permission checks and the handler's own authority in place.
- **Contribution runs have a shared record** (`contribution_run`,
  `v_contribution_run`). It holds identity, actor, anchors, cause, outcome,
  cost, scopes used and model call count. It excludes the contents a run
  read or wrote. Nested work of the same contribution adds to its parent's
  usage when it shares the same run accounting. A child command has its own
  usage, and the parent's cost includes its children's cost. `parent_run_id`
  is set when the parent has a recorded row.
  `oxplow.effect.retry` and `backfill` still run the effect as itself.
- **How agents use oxplow's interface.** The bundled `agent-interface` page
  (launcher, Activity) shows Oxplow MCP calls by tool and harness and completed
  agent command runs by command. The date range defaults to 30 days. The date
  and harness filters carry into both drill-downs. MCP Tool Calls links recent
  calls to the session transcript when available. Command Errors groups
  messages before the `. Expected` suffix and links to individual Run details.
  All-time Hints uses `v_hint_stat` across every thread and shows hints that
  never fired first. Its totals are independent of the page filters.
- **Failure, retry and freshness are the same everywhere it matters.** A run
  that ends `failed` counts toward the contribution's failure policy (three in
  a row disable it; `v_contribution_health`); one that ends `cancelled` — a
  person's cancel, or its extension changing or being disabled mid-run — does
  not (an effect's script is checked once more when it returns, so a disable
  during it is a `cancelled` run and a `failed` attempt that doesn't count,
  `Reacted::Stopped`). What a *refused* run is: `denied` (a caller or grant the contract
  rejects) is never retried; a *failed* effect attempt is sent again by itself
  only when it was `Unavailable`, every step it composed goes to a provider
  keeping `idempotent_writes`, and it has retries left (otherwise a person
  retries it); a job replays only if it declares `replay: idempotent` (up to
  three attempts); a collector is not retried by itself, its schedule runs it
  again. A collector whose last run failed is not `fresh` in
  `v_contribution_health` — its rows are the last good run's — and a failed
  attempt keeps its own `contribution_run` row, reachable from its data effects
  (`effect_run.run_id`, `collector_run.run_id`). Program errors redact
  credentials the run received. Finished runs have a 90-day window
  (`CONTRIBUTION_RUN_DAYS`), with separate rules for command runs
  ([commands.md](./commands.md) "Retention"). Pinned by `contribution_run_tests.rs`
  and the kind-specific retention tests in `event_retention.rs`.
- **Cancel reaches the worker.** Every script a collector, command,
  effect, policy or fact collector runs is passed its run's cancel flag;
  an exec collector's program is killed when it's set. Upcasts and report
  parsers still run
  under their own fixed budgets without one.

## Services

A script reaches oxplow through **services**, each a scope it names in
its `needs` (`oxplow_domain::service::SERVICES`, one table every reader
uses):

| Service | Builtins | Needs permission | Modes |
|---|---|---|---|
| `config.read` | `scope("config.read", {key, level?})` | no; current owner and secret ownership checked | any |
| `sql.read` | `scope("sql.read", …)` | no | any |
| `tree.read` | `files`, `grep_tree`, `grep_tree_many`, `source_files`, `duplicate_blocks`, `change_diff` (a change's changed lines, not the tree) | no | any |
| `ai.compute` | `ai_classify`, `ai_score`, `ai_summarize`, `ai_extract`, `ai_complete` | `ai` | external only |
| `ai.discover` | `ai_capabilities`, `ai_models`; `scope("ai.discover", { role })` | no | any, when the host supplies AI metadata |

Settings reads use the shared registry and backend, for both core and extension
keys. Service-backed hosts receive the daemon's global directory and secure
backend explicitly; fixture hosts therefore use their injected directory and
memory secrets. SQL/condition projections receive that same global directory
and use a non-secure reader because they omit secrets before resolution. `config.read` checks the current contribution and its declared/live scope,
then exposes core definitions plus its extension's definitions. A secret owned
by another registry owner is refused. An authorized direct read can return the
owning extension's secret; the host marks the read so audit results are redacted.
The run's events are logged all the same, so what waits for them runs, with the
value read replaced by `REDACTED` wherever it stands in one
(`oxplow_domain::secrets_read`, shared by the runs of one tree). It finds the
value as it is, 8 characters or longer, not one a script transformed: it catches
a slip, not a script that means to leak. An event whose type takes no such text
there is left out, with a warning in the log.
There are no layer snapshots, revisions, inspect or CAS operations.
Scripts write by composing the generic config set/unset/update commands with
explicit levels; there is no writable settings service. A script's compose of
those three needs no `commands:` permission (`permissions::OWN_SETTINGS_WRITES`,
checked in `commands::steps`): the command's run carries the composer
(`composed_by`), and the write refuses every key its namespace doesn't own.
The waiver is only there. A custom component's `invoke` and a script's
`inverse` still need the permission: they run as core (an undo replays as
core), where the write can't tell whose run it is, so without the permission
they could reach any setting.
SQL `config('/pointer')` and contribution conditions use a public projection
that omits secrets before secure lookup.

All settings resolve complete local, project, global, then default values.
Ordinary overrides live in flat YAML maps; secret values use the secure backend
through the same get/set/unset APIs. Collector credentials are registered secret
strings (`<namespace>.credentials.<hex UTF-8 name>`); execution still checks the
collector's named credential grant before reading a value. Collector inventory
uses redacted inspection. Opaque provider references and OAuth runtime state are
separate operational identities, as described below.

- **Who may declare what** (checked at load): a Starlark collector's
  `needs:` any service (`check_declared`; another runtime has no
  builtins, so `needs` there is an error); a composing script — a
  command's `entry:`, or an effect — reads only
  (`scope_calls::check_script_need`: it runs pure, so `ai.compute` is
  refused, naming why). A **command's** script reads the semantic layer
  (metric functions included) and not the tree: it decides what runs,
  and reading a whole tree belongs to an effect or a collector (refused
  at load, naming them). **A capability implementation's** script
  (`implementations:` with a script `entry`,
  `scope_calls::check_implementation_need`) reads what a composing script
  does, and also the **stream's worktree** (`tree.read`, bare or
  `tree.read:<path>`, giving it `files()` and the other tree builtins: the
  tree as it is on disk at the call, `providers::worktree_tree`, not a
  snapshot) and writes **its own extension's private state**
  (`scope("state.write", { scope, area, expected, schema_version, values })`,
  see [extensions-manifest.md](./extensions-manifest.md) "Private state host
  boundary"). Each is decided as any other need is: declared in the
  implementation's `needs`, within the extension's permissions
  (`tree.read` needs `files.read` in `permissions:`, checked at load as
  every `needs` is; `state.write` is baseline, as `state.read` is: the
  namespace is the extension's own), and by the run's live authority at
  each call. A command's or an effect's script is refused `state.write`;
  a command's script is still refused `tree.read`. A provider's
  `needs` stay `scope()` calls (`check_callable`: `host/call` answers
  `sql.read`).
- **`scope("ai.discover", { role })`** (callable from an effect, a command
  or any composing script that declares it) says whether a dataset serves
  `role` — a built-in, or the bare id of one of the run's extension's
  `ai_profiles`, qualified as `Role::parse_in` does — without spending:
  `{ role: "<qualified>", model: { provider, model }, problem: null }` when
  bound (an unbound profile reports its fallback's binding), or `{ role,
  dataset: null, problem: "<why>" }` when no dataset is bound or no active
  extension declares the profile; any other settings failure is an error.
  It reads settings only (`AiService::binding_for`): no key, no capability
  probe. An effect uses it to skip, with a readable reason, instead of
  failing for want of a model. `answers: { ai.discover: [...] }` stand in
  for fixtures.
- **What a kind implies:** a Starlark fact collector reads its tree
  (`CollectorSpec::service_needs` adds `tree.read`); an entity collector
  whose script names a model-calling builtin uses `ai.compute`. Discovery
  builtins require an explicit `ai.discover` declaration. A collector's
  descriptor lists declared ∪ implied.
- **What a script uses** is read from its syntax
  (`oxplow_script::uses::services_used`, which `calls_ai` is a view of),
  and **checked at load**: `services::check_uses` refuses a script that
  uses a service its needs don't name (a collector's needs include what
  its kind implies), or one its kind may not use
  (`scope_calls::check_script_need` / `check_command_need`) — a load
  error at the script, "uses `files()` without `tree.read` in its
  `needs` — fix: …". The router's refusals are the run-time backstop.
- **Discovery.** `services::of_extension` lists each script's services
  (declared / implied / undeclared, used or not, permission) —
  `CheckReport.services`, `oxplow extension check --services`; the live dataset `v_scope`
  lists every scope (id, access, host, summary) for an agent; `docs/reference/extensions.md`
  "Services" is generated from it (`the_reference_lists_every_service`,
  sharing `test_fixtures::generated_section` with the kinds table).
- **Where a person sees them.** the Extensions page shows a line per
  script under each project extension's row — "Collector triage — Read the
  captured tree · Ask a dataset (you approve it)" — worded from the service
  titles (`list_services`, one rpc over `SERVICES`; the surface-parity
  manifest has it as a UI read, with `v_scope` for the agent), a service its script uses without naming it
  in `needs` flagged "(not in its needs)". The row's lines come from the
  extension's check (`oxplow_validate_extension` → `CheckReport.services`).
  Bundled extensions show no
  line (they are not checked in the section). Row dataset:
  `serviceLines` in `extensionRowModel.ts`. `oxplow extension new
  collector` scaffolds `needs: []` under a comment naming the three
  services.
- **At run time, one router** (`crates/oxplow-app/src/services.rs`):
  every host that runs a Starlark script — entity collectors
  (`collector_runner::given`), fact collectors (`MetricsService::given`),
  commands (`compose_calls`), effects (`effect_triggers::run_script`,
  `effects::run_over`) — calls
  `services::decide` / `prepare` with the run, the script and its needs.
  For each service the script uses it refuses what the run's mode
  excludes (`RunContext::decide_service`: "a pure run can't use
  `ai.compute`"), then what `needs` doesn't name ("`files()` needs
  `tree.read` in this script's `needs`" — a run with no authority too),
  then what the authority denies — recorded on the run either way — and
  builds the rest from the caller's `Sources`: the tree (`Trees::From`
  a `TreeSource` — the fact engine's, which reads the run's anchored
  snapshot, else its stream's latest, else the primary stream's, and
  keeps the last one — or `Trees::Fixed`, a fact collector's sweep or a
  fixture) and the dataset (a `CollectorOracle` on the run, caller
  `collector:<namespace>/<id>`). A `sql.read` call is decided as it's made
  (`Calls::serve`), not twice. A caller with nothing to give (a command;
  a dry run, which is pure) says the service isn't available there. The
  worker gets the result as its host set (`Given::onto`).
- **Permission** stays the host's: a script that names a model-calling
  builtin needs the extension's `ai.compute` (the loader refuses it
  otherwise, "Permissions"), for an entity collector and a fact collector
  alike.
  Metadata-only discovery does not spend a key or require that permission;
  it still checks the declaration and live run authority. It never accesses
  credentials or probes a model. See [ai-providers.md](./ai-providers.md).
  Contained entity and fact collectors also pin their loaded script text to
  the current entry; text loaded for an older deployment cannot answer a
  subsequent service call or final result.

## Grants

A **need** is what a contribution declares; a **grant** is what its
extension may reach (its `permissions:`, approved when it was deployed —
"Permissions"); a **decision** is what a run was allowed
(`oxplow_domain::grant`, `grants.rs`).

- **The request.** `GrantRequest { scopes, program, hosts, credentials,
  env, commands }`, derived from the declaration: an exec collector's
  entry, `network`, `credentials` and `env`; a collector's services
  (`services::collector_needs`: declared ∪ implied, `ai.compute` among
  them for a model-calling script); a script's (effect, command,
  job, provider `host/call`) scopes from its `needs`.
- **The grant.** `Grant { namespace, permissions }` (`grants::grant_of`):
  the extension's command namespace and its declared permissions. There is
  no approvals store and nothing hashed per program: the deployment is
  immutable, so what runs is what was deployed, and the deployment's
  permissions are what a person approved.
- **The authority** a run carries (`RunContext::authorized`,
  `run::Authority { declared, grant, enforcement }`,
  `grants::authority(ext, declared)`). Every extension run has one: a
  collector, an effect, a job, a script command,
  a provider's `host/call`s. Core's own work has none and is allowed what
  it does (core commands); a contribution's run without one (a collector
  its extension stopped declaring before the run began) is refused
  everything (`RunContext::unbounded`). A page runs as its viewer, with one exception:
  its `grep` loader reads repo files only under its extension's
  `files.read` (`PageRunner::file_grant`, no `Authority`: the glob is fixed
  in the page, so the check is the permission alone), and another
  extension can't read that loader's rows; an inline or temp page greps as
  its viewer ([extensions-pages.md](./extensions-pages.md) "grep").
- **Rows from repo files stay their extension's (decided 2026-12-03).** A
  file grant approved for one extension must not reach another through a
  dataset. An entity a collector that reads files writes
  (`extensions::collector_reads_files`, the rule `needed_permissions` gives
  `files` by; `EntityTable.from_files`) and every dataset that refs one are
  file-derived: `dataset.file_origin` names the extension whose grant read
  them (`v_dataset.file_origin` and `.shared` show it, so an agent can see
  why a read is refused). Another extension reads one only when its owner exports it
  (`exports:` not private → `dataset.shared`, `Extension::shared_views`):
  - at compile, a `ref()` to another's unshared file-derived dataset fails
    (`datasets::file_derived_refusal`, `pass`);
  - at query time, `SqlQuery.reader` (the run's contribution's extension in
    `grants::bound_query`: collector `input:`, script `sql.read`, component
    SQL; `Page::reader` for page `sql` loaders and their dry run) may name
    no other extension's unshared file-derived dataset
    (`semantic_layer::check_file_reads`). Only the names the query spells
    (`sql_tokens::names`) are checked: SQLite reports views nested in a
    named view as reads too, with no reliable way to tell them apart, and
    what a named view reads was settled when it compiled. So an exported
    dataset covers what it reads: an owner shares a curated dataset, not
    its entity.
  - The person (MCP `oxplow_query_sql`, core and inline/temp pages) sets no
    reader and reads everything.
  - Shared models aren't marked: filling one is publishing. Neither is what
    an open dataset unions from a contributor (`adds_to:`), nor a fact
    collector's facts.
  - A deploy that newly exports a file-derived dataset
    (`Extension::shared_file_views`) asks: "shares rows it reads from repo
    files with every other extension: …". A rollback to a recorded
    deployment doesn't re-ask.
- **Decisions.** `run.decide(Need)` → `Allowed`, `Denied(why)` or
  `Unenforced(why)`, recorded on the run (`v_contribution_run.decisions`).
  `grant::decide` refuses what the contribution didn't declare ("not
  declared"), then what its extension's permissions don't allow — the
  refusal names the permission: ``needs `ai.compute` in the
  extension's manifest`` (`Grant::permits`: `sql.read` → `sql`;
  `tree.read` and paths → `files`; `ai.compute`/`ai.discover` → `ai`; a
  program, its files and env → `process`; a host → `network`; a
  credential → `secrets`; a command outside the extension's namespace →
  `commands`). Then `Enforcement { hosts }` says what this machine can't
  hold it to: a program's files always, its hosts wherever the network
  isn't confined — `Unenforced`, said rather than passed off as held.
  Decided: each scope call (`Calls::serve`); a program collector's
  `program`, `files`, each `env` name, each `host` and each `credential` —
  one not permitted is never read from the keychain; a script's services
  (`scope` `tree.read` / `ai.compute`, by the router). A denied need stops
  what asked for it. A model-calling Starlark collector or fact collector
  is refused at its `ai.compute` decision when its extension lacks `ai`
  (`RunCollectorError::Denied`, recorded as the run's `error`).
- **What the loader already refused.** Most of this is decided before
  anything runs: an extension whose contents need a permission it doesn't
  declare doesn't load ("Permissions"). The runtime decisions are for what
  only a run reveals — a script's composed commands, a path or dataset it
  reads.
- **Bounded reads.** `sql.read:v_oxplow_task` names an exact published
  dataset; use multiple needs for multiple datasets. SQLite preparation checks
  the query's datasets and transitive registered `ref` inputs, including
  materialized datasets, before evaluating rows. Bare `sql.read` preserves
  the explicit whole-layer grant. Bounded queries cannot currently use
  `metric_grid` / `metric_findings` because their host precomputation has
  no dataset authority contract; query granted published datasets instead.
  `tree.read:src/main.rs` names a captured file; `tree.read:src/` names a
  directory. Absolute paths, traversal, backslashes and globs are refused.
  The host filters its captured tree before giving it to a script; these
  needs do not grant raw filesystem access. Bare `tree.read` grants the
  whole captured tree. A collector's `input:` query is the host's, under
  its declared dataset bounds, and needs no `sql` permission.
- **External execution.** Every external program (an exec collector, a
  fact program, a report parser, an external provider, a harness or MCP
  stdio server) runs from its extension's deployment — working directory
  and `OXPLOW_EXTENSION_DIR` both — under the `process` permission, with
  the person's file, network and process authority, and a deploy that adds
  `process` says so plainly. Confining external processes is shelved (the
  owner's decision); there is no `execution:` key. What oxplow does do is
  cleanup, not confinement: on Unix each program runs in an owned process
  group, killed on completion, timeout, cancellation or when its extension
  stops being live; a process can escape its group. Pipe I/O has a
  deadline, so escaped children cannot leave host threads blocked.
  Credentials are handed to a process at spawn and are process-readable;
  contained script services never receive keychain values. Disk extension
  reads refuse special files and files larger than 16 MiB; Unix opens
  refuse a final symlink and avoid blocking on replacement FIFOs.
- **Live checks.** A run that outlives a generation holds a
  `run_context::LiveCheck` (`live_owner`: its extension still enabled, the
  same deployment, still declaring it), composed through nested runs and
  rechecked before sensitive calls and publication. A program's process
  group is killed when it fails (`external_process`); an in-process script
  runs under `run_context::watch_authority(run)`, which sets the run's
  cancel flag (the script worker polls it). Disabling or redeploying an
  extension therefore stops its running work. This cannot undo an external
  side effect already performed.
- **Collector previews.** A preview stores no rows, but receives the same
  authority as an ordinary run; it never runs a program.
- **Component authority.** Query messages carry the loaded bundle version.
  Asset and command allowlists come from that bundle; a component's
  commands outside its namespace need `commands:<pattern>` (the loader
  checks them).
- **Not yet:** OS confinement and model call-count/monetary budgets.
- **Deliberately still open:**
  - a shebang's interpreter resolves from `PATH`;
  - credentials are handed to a process at spawn: stopping it can't take
    a credential back, and a keychain deletion mid-run isn't watched;
  - network confinement is `sandbox-exec` on macOS only.

## Host-owned secret references

`oxplow-domain/src/extension_secret.rs` defines a strict version-1 identity:
`{schemaVersion:1,id:<canonical UUIDv7>}`. It contains no owner, path, keychain
account, secret bytes or authority. References may appear in state/config;
values remain in the machine keychain under the primary project and current
owning extension. Copying team configuration cannot approve use or read another
namespace. Disabled/uninstalled owners cannot save or inspect a reference;
explicit human revocation can delete a retained keychain value after uninstall.

`ExtensionSecrets` keeps the values; whoever sets one does it with a command,
`oxplow.extension.set_secret { extension, reference?, value }` (a fresh
reference when none is given) and `oxplow.extension.revoke_secret { extension,
reference }`, scope `credentials.write`. Where a secret is kept (its namespace) is recorded beside it, so a revoke after the extension is removed still finds it. A secret is a kind of value, not a
kind of actor (commands.md "Secrets"): `value` is `writeOnly`, so a person, an
agent and a page for either may set one, and no record, event, result or
dataset carries it. Presence is the live dataset `v_extension_secret` (`extension`,
`provider`, `name`, `reference` as JSON, `is_set`), read from the catalog's
provider credentials and the keychain; it follows `CredentialChanged`. Secret
bytes and keychain error details are never returned or audited. Values are
bounded to 16 KiB. Settings → Integrations lists them in the foundation's
`extensions-secrets` node (Set… / Rotate…, a form over the command whose
`value` field is masked by the schema, and Revoke). The old
`save_extension_secret`, `extension_secret_is_set` and
`revoke_extension_secret` IPCs are gone.

The first trusted consumer is a remote MCP HTTP provider using the shipped
adapter. Its bearer credential must be named `OXPLOW_MCP_BEARER` and carry
`secretRef`; references are refused for package executables, stdio servers,
OAuth credentials and other environment variable names. The fixed name avoids
process environment control variables. The reference identity, endpoint and
declaration are part of the deployment. The host checks exact current
owner and permissions before and after keychain resolution and gives bytes only to the
shipped HTTP transport; mapping scripts get no secret reader. Redirects are
disabled in that transport. References remain project-local even for globally
configured provider instances.

Processes capture a host reference revision at admission. Save/revoke invalidates
that revision synchronously, refusing further sensitive callbacks and causing
the existing process revocation watcher to stop old execution. Consumer cleanup
is detached from the settings RPC's lifetime, then requests coordinated
reconciliation. Keychain mutation failure also invalidates old consumers; it
does not claim deletion succeeded. Runtime isolation/revocation checks remain
pending.

## Store services

Part of the shared-models work ([models.md](./models.md)). Built:
`crates/oxplow-db/src/extension_store.rs` (the file),
`extension/extension_services.rs` (the services),
`commands/extension_services.rs` (the write commands),
`extensions/storage.rs` (the manifest keys).

A script is a pure composer (it runs before policy and confirmation, and
`check` dry-runs its examples), so a **service only reads**; a **write is a
command** the script composes, which the host runs after policy and
confirmation.

**An extension's own SQLite file.** `storage: { sqlite: true }` in the
manifest makes the host open `<state>/extensions-data/<extension name>.sqlite`
(created when missing; its own pool of two connections, like
`Database::attach`; never attached to the main connection) and run the
extension's migration files (`storage/migrations/V<n>__<name>.sql`, in order
of `n`, each in a transaction with its record in the file's
`_oxplow_migration` table, so each runs once; a redeploy with changed
migrations runs the new ones). A file that doesn't match the name, or
migrations without `storage:`, is a load error; so are two files with one
version (neither runs), and a recorded migration whose text changed since it
ran (its checksum is kept in `_oxplow_migration`; the change goes in a new
migration; a store from before checksums takes the text it first sees as the
record). A deploy runs the pending migrations on a copy of the store first
(`ExtensionStore::dry_run`): one that fails refuses the deploy, naming the file.

- **Read: `store.sql`** (`needs: [store.sql]`; commands, effects, collectors):
  `scope("store.sql", {"sql": "SELECT …", "params": [...]})` answers
  `{rows}`. One statement; it is prepared under an SQLite authorizer that
  allows only `SELECT`, reads and read-form `PRAGMA`s, so any write, `ATTACH`,
  `DETACH` or `VACUUM` is refused. It reaches only that extension's file
  (the owner comes from the run, never from the request).
- **Write: `oxplow.extension_store.write { batch: [{sql, params, expect_changes?}] }`**, a
  core command (scope `store.write`, an External handler: it runs outside the
  database transaction, is not undoable, and its `batch` is left out of the
  audit). The statements are one transaction on the file. It answers
  `{ changes, rows }`: `changes` the rows the statements changed (a `SELECT`
  counts none), `rows` one list per statement, in order, of that statement's
  rows as objects (column to value) — what a `RETURNING` clause gives, `[]`
  for a statement without one — so a store can mint an id inside its write
  (`INSERT … RETURNING id`). **`expect_changes: n`** on a statement says it
  must change exactly `n` rows of its own (a trigger's changes don't count):
  any other count fails the command, rolls the whole batch back and names the
  statement. A command uses it to say "no such row" (`UPDATE … WHERE id = ?`
  with `expect_changes: 1`). **`unobserved: [{ collector, reason }]`** is added
  when one of the extension's own `sqlite` observers didn't observe the write
  (disabled, or its run failed): the write landed, but the model won't show it
  until that collector runs again (`.context/models.md` "Attribution"). **A script's own `result` cannot see them**: the
  script runs once, when the bus routes the run, before any step has run, and
  nothing binds an earlier step's answer into a later step's input or into the
  script's `result` (the calls and the `inverse` are fixed at compose time). The
  rows are in the run's own result, on the write's entry in `children` (`{
  result, children: [{ name: "oxplow.extension_store.write", result: { changes,
  rows } }] }`, recorded in the command run record), which is what a caller reads; to
  return a minted id in the command's `result`, mint it in the script (a
  random or derived id, passed as a parameter), not in SQL. A mutation that
  needs a minted id in its `inverse` has the same limit: the script picks the
  id. It runs as the composing extension and refuses any other
  caller (a person, an agent, a run with no extension contribution); the
  script needs `commands:oxplow.extension_store.write` in `permissions:`. A
  collector cannot write: it only reads.

**The boundary holds in SQLite itself.** Every connection of the store's pool
sets `SQLITE_LIMIT_ATTACHED` to 0, so nothing can attach another file (the
main database included) to a pooled connection. The extension's own SQL (a
migration, a write batch) also runs under an authorizer that refuses `ATTACH`,
`DETACH` and transaction control (`BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`,
`RELEASE`): the host owns the transaction, so "one transaction" holds. The
host's own statements (the migration record, the commit) run without it.

**Declared folders (`files:`).** A folder is refused at load, and every path
is refused at run time (`check_root_path`), when any part is `.git` (compared
without case, at any depth), or, in the project, when it is in `.oxplow`
(also without case): that is oxplow's own (the shared config, the
extensions' sources). An extension's own files, which are this machine's and
never a checkout's, are in the **`local` root**: `{ root: local, path: <name>,
access: write }`, at `<state>/extension-files/<name>/` (`Layout::extension_files`;
oxwiki's pages). A `local` folder is written like a project folder and needs
no folder permission; it is the same folder from every worktree, oxplow
snapshots none of it, and a `files` trigger with `root: local` watches it
itself (`observer_triggers::follow_outside`), as for a folder outside the
project. Several extensions may declare the same `local` folder.

**Folders outside the project (`root:`).** A `files:` entry may name its
`root` (`oxplow_domain::folder_root::FolderRoot`): `project` (the default),
`local` (above), `home` (the person's home folder) or `agent:<harness id>` (that harness's own
data folder for this project, `AgentHarness::project_data_dir`: Claude Code's
is `<config dir>/projects/<project, encoded>`, where its memories are; Codex
and opencode keep none oxplow reads). `path` stays relative under every root,
so a manifest never writes an absolute path or a `..`. A `home` or `agent:`
folder is **read only** (`access: write` is a load error, and the run-time check refuses
a write): oxplow observes another tool's files, it never writes them. `.git`
stays closed in it; `.oxplow`'s rules are the project's only. A `files`
trigger with its `root` hears it (it is never snapshotted). Each one is a permission the person
approves by name: loading the extension adds `folders:<root>/<path>`
(`agent:claude/memory`) to its permissions, and a deploy that adds one asks
"files — may read agent:claude/memory outside the project". Where a root is on
this machine is `folder_roots::FolderRoots` (`Services::folder_base`); a
test's oxplow puts every outside root under a folder of its own, so it never
reads the person's home. A root with no folder here (a harness that keeps
none, no home) leaves the folder absent: `files.list` answers nothing, a read
fails, the extension is not held. Removing an extension never touches it.

The file is removed with the extension's data (`extension_deploy::remove`),
never on a disable.

**The link check.** `links.check` (`needs: [links.check]`; it needs no `permissions:` entry, as
`store.sql` needs none): `scope("links.check", {body, self?})` returns `{warnings: [{target,
reason}]}` for the `[[…]]` links in `body` that are not a recognized
reference or name something that isn't there (a file, a commit, a row a
resource's dataset does not hold), checked as core checks the links it
writes. A store's write command calls it and refuses when it warns. Files are
looked for in the run actor's worktree (the primary checkout when it has none),
`self` is the URI of the page being written, which may link to itself, and a
resource's row is looked up in its own `resolve:` dataset. A database error is
an error, never a pass. It reads the project's database and files; it spends
nothing. `files.read` also takes `lossy: true`: bytes that are not UTF-8 become
U+FFFD and `{body, lossy}` says whether any did, so a collector skips such a
file (its `problems` output names what it skipped) instead of failing on it.

**The scoped file service.** `files:` in the manifest names folders the
extension may use, relative to the project root, each `access: read | write`:

```yaml
files:
  - { path: shelf, access: write }
```

- **Read: `files.read`** (`needs: [files.read]`; needs `permissions:
  [files.read]` or `[files.write]`): `scope("files.read", {path})` answers
  `{body}` (at most 16 MiB), `scope("files.list", {path, glob?})` answers
  `{files: [{path, size, modified_at}]}`, paths relative to the project
  root, sorted.
- **Write: `oxplow.extension_files.write { path, body }` and
  `oxplow.extension_files.delete { path }`**, core commands (scope
  `files.write`, External handlers; `body` is left out of the audit). They
  run as the composing extension, only in a declared folder with `access:
  write`, and need `permissions: [files.write]` and
  `commands:oxplow.extension_files.*`. A write is whole or not at all (a
  temporary file is renamed into place).
- **Roots.** `files.read` and `files.list` take `root` (default `project`):
  the path is relative to that root, and only that root's folders hold it
  (`check_root_path`); listed paths stay relative to it.
- **Path checks** (`extension_services::check_path`): an absolute path, a
  `..`, `.` or empty part, a path outside every declared folder, or a write
  to a read-only folder is refused with the path and the declared folders
  named; a symbolic link on the way is refused. `files:` entries that are
  absolute, contain `..` or name `.git` are load errors.

oxplow's write guard does not apply to these writes (it goes with the oxwiki
carve-out). A script's `store.sql` and `files.*` reads need the service in
its `needs`; the router checks it like `state.read`.

**Not built here** (kept from the design): a tool's own SQLite file (beads'
`.beads/beads.db`) read with `files.sqlite { path, sql, params }`, read
only, when `path` is inside a `files:` folder the extension may read.
