# Extensions: Activation, candidates and repair

Health, disable and repair, and how a catalog snapshot is prepared and activated (commands, vocabulary, runtime adapters, ingress). Part of the extensions docs; the terms and the index of docs are in [extensions.md](./extensions.md).

## Turning on by itself

An extension may say when it belongs in a project with a top-level
`enabled_when:` (a lifecycle key beside `requires:`, not a contribution;
`extension/extensions/enabled_when.rs`, diagnostic
`manifest.invalid_enabled_when`):

```yaml
enabled_when: always              # on unless a settings level turns it off
enabled_when:
  platform: [macos]               # the machine's OS: macos | linux | windows
  files: ['**/*.rs']              # the project has a file matching one of these globs
```

Keys combine with AND, list items with OR; a map names at least one key.

An extension that no settings level switches (`ExtensionSettings::is_switched`:
an explicit `oxplow.extensions.<name>.enabled`, true or false, at local,
project or global) and whose condition holds is turned on by writing its
switch `true` at the **local** level (per machine), all of a pass's in one
logged change (`settings_commands::write_logged`, actor System: a
`config.changed` event, no undo); those that run from a source and have no
deployment are deployed together (`deploy_together`, one activation), as
Enable does. One write and one deploy, because each changes what the
extension catalog's load is keyed by: one apiece loaded and checked every
extension again per extension turned on. One whose name isn't valid is
logged and left out; the others turn on. A switch set either way is the person's and is never overridden,
so turning one off sticks (unsetting it lets detection decide again). Removing one whose source stays and declares `enabled_when` writes that off switch at the local level (`auto_enable::declares_enabled_when`), so the next start doesn't turn it on again; the deploy asks again when a person turns it back on.
`extension/auto_enable.rs` runs:

- at the start of `ExtensionActivation::initialize`, before the first
  activation, so before the first watch and sweep. Files come from git's HEAD
  and the primary stream's `recorded_file` tree from the last session (no full
  status: it is on the boot path).
- on each `snapshot.taken` (pump consumer `extension.auto_enable`, in
  `CORE_CONSUMERS`; V102 starts its checkpoint at the log's head, so an
  upgrade doesn't read old takes as new): the take's files still present in
  the stream's tree against the `files:` globs of extensions still off and
  unswitched; it then requests an activation.

Evidence is the project's own files: a path any shipped extension marks
`build-output` (`node_modules`, `.venv`, `target/`), on or off, is a tool's
output and turns nothing on. Globs match regardless of case. Switches are
per project, so a worktree stream's first `.go` file turns the Go pack on for
the whole project. `oxplow-dev` reads a project without starting it through
`auto_enable::on_or_turning_on` (task commands, the deploy list) and
`turning_on_at_start` (`extension status`, which also switches every other
shipped extension off in its throwaway).

For a `files:` condition, an Alerts notice tells the person (nudge
kind `oxplow/extension-turned-on`, audience person, on the project's first
thread): "Turned on [name](oxplow:oxplow/extension?name=name): why. Turn it off
on its page if this project doesn't want it." Alerts offers **Turn off**
(`oxplow.extension.disable`) on it. One whose deploy didn't go through (its
source has errors, or asks for permissions) keeps its switch and is told
whatever its condition: "Switched on …: why. It isn't running: <error>." It is
`undeployed` until a person deploys it; no later pass tries again.

Fixture throwaways (the SDK) write an explicit switch for every bundled
extension, so detection never changes what a fixture runs.

## Health, disable and repair (P7.C1–C3)

Every contribution that runs — an external provider instance, a collector, an effect
(P8.D11, kind `effect`, V150) — shares one failure policy
(`contribution_health.rs`, the `contribution_health` table read as
`v_contribution_health`), keyed by the namespace the contribution is named
in (a row's extension is `v_contribution`'s for its `uri`; Enable takes
`{ namespace, kind, contribution }`):

- **Counting.** A failed run or call counts. A successful one starts the
  count over. A collector or effect's store applies its health update in
  the transaction that finishes its run. Providers update health through
  their own call path. A refusal, denial or cancellation leaves the failure
  count alone. So does a failure of oxplow's own: when the script worker
  can't start (`CollectError::NoWorker`, a sidecar missing mid-rebuild) the
  script never ran, so the run that called it (`run_context::script_ran`)
  is marked `RunContext::failed_in_oxplow`, recorded `failed` with its
  error, and its store counts nothing against the contribution.
- **Disabling.** The third failure in a row disables it on this machine
  and logs `contribution.disabled@2` in that same transaction. A
  provider instance stops. A disabled collector doesn't run: the
  scheduler, the `collector.triggers` consumer and the snapshot sweep skip
  it, and `oxplow.collector.sync` refuses it with its reason (`Invalid` at
  `/id`). A disabled effect stops reacting (`effect.triggers` skips it).
  For an effect only a `failed` reaction counts — an interrupted one
  included, a lost race to another delivery not; `skipped` and `proposed`
  never do, and a reaction whose commands ran starts the count over. Nothing cascades: a page over its view still runs.
- **Repairing.** Core detects and reports (the health row,
  `contribution.disabled@2`, the Extensions page), with or without a task
  store. Filing the repair task is **oxtask's** effect `oxtask/repair-disabled`
  (`extensions/oxtask/effects/repair_disabled.star`, on `contribution.disabled`,
  `needs: [sql.read]`; nothing for one a person turned off): it composes `oxtask.task.create`, titled `Repair
  <namespace> <contribution>: <reason>`. It is a store's effect because
  bundled names no store's command and an effect can't run an action point.
  Its body is what failed (the reason), where it is declared (`v_contribution`
  file:line), its recent failures (a collector's failed syncs, an effect's
  failed reactions, else the last error) and what to do. It carries no
  declaration YAML, `intent.purpose`, `extension check` output or `engine:`
  line — none is readable through `sql.read`; the task says to run `oxplow
  extension check`/`test`. A later disable while the task is open comments on
  it (`oxtask.task.comment`); once it is done or canceled the next disable
  files a new one. **The open task is found by its link**: it is created with
  `links: [{ to: <contribution URI>, type: about }]`, and the open one is the
  not-done oxtask task in `v_oxplow_task` with a `v_oxplow_task_link`
  `about` the contribution's URI. The title is for people and never matched.
  Bundled's dataset `v_oxplow_contribution_repair` is that same open task (the
  contribution-health table keeps no `repair_item`), and bundled's part
  `oxplow/contribution-repair`, mounted in the health page's `repair` slot,
  shows it with **Repair with the Agent**. With oxtask off nothing files and
  the part is empty. It is an effect like `verify-unchecked`, so **repair tasks
  appear once oxtask is enabled** and its effect approved; disabling the effect
  stops new ones. It runs as an anchorless effect (the event has no thread),
  so the thread gate doesn't apply. oxplow never sends the task to an agent.
- **The events** are `contribution.disabled@2 { contribution, reason, by }` (`by`: `oxplow`
  or `person`) and
  `contribution.enabled@1 { contribution }`, `contribution` the URI
  (`collector:triage/todos`, `effect:…`, `provider:…`).
- **Enabling.** `oxplow.contribution.enable { extension, kind,
  contribution }`. It names the kind — a provider and a
  collector may share an id; there must be a failed one of that kind (or
  a provider instance the registry knows).
- **Turning one off by hand.** `oxplow.contribution.disable { namespace, kind,
  contribution }` (a collector, an effect or a **language**; a provider
  instance is turned off in Settings; person only, undoable: its inverse is
  `enable`) writes the same `disabled` health row an automatic disable does,
  with the reason "turned off by <who>". A language turned off leaves the
  language set at the next activation (`language_set::of_without`; the
  command asks for one), its files parse no more, and `v_language.enabled`
  says 0 while its extension is on. A disabled language holds no id,
  alias or file extension in the conflict check
  (`language_set::conflicts`), so an extension held for claiming one runs
  at the next activation.
- **In the app (C3).** the Extensions page shows one health line per
  contribution under its extension (`contributionHealth.ts`, live over
  `v_contribution_health`): `OK` with its average time, a missed schedule and
  undelivered events; `Failing (N in a row): <error>`; or `Disabled:
  <reason>` with **Enable Again** (`oxplow.contribution.enable` through
  `personCommands`) and, while its repair task is open, **Repair with
  the Agent** (bundled's part) — one line in the agent's input, `Repair the
  extension described in [oxplow uri <repair task>] — read it first.`, never
  sent (the repair brief is the task's body; `no-agent-input-automation.test.ts`
  pins the button as its only caller). Settings → Data → **Undelivered events**
  (the `alerts-deliveries` page, mounted in `oxplow/settings-data.sections`) lists the pending dead letters with Retry and Discard; the
  rail's Alerts shows "N events couldn't be delivered" while any wait.
  **Enable All Disabled** (a page action, atop the Extensions list and Data → Collectors)
  runs `oxplow.contribution.enable_all { extension? }` as the person: every
  failure-disabled contribution, or one extension's (one a person turned off
  stays off), each enabled as the single command does (one `contribution.enabled@1` apiece; an `External`
  command like it, so, like it, not undoable).
- **For agents.** `questions/extensions.yaml` and the extension skill's
  "Health and repair" section: read `v_contribution_health`,
  `v_collector_run` and `v_event_dead_letter`, read the repair item
  first, fix, check, test, `oxplow.collector.sync` — and run
  `oxplow.contribution.enable` (or `enable_all`) once the fix holds.

## Command candidate activation

Extension commands now stage as one enabled-source batch from a CatalogSnapshot.
Enabled non-required declarations with load errors reject the candidate, even
when their loader retained some valid commands. Building handlers does not
activate or execute them. Registry preparation validates all namespaces, IDs and
shortcuts; activation checks the original registry allocation identity and the
current catalog fingerprint. Any intervening registration/removal/replacement
requires restaging. Reconciliation yields and retries activation races up to
three times; persistent contention records diagnostics.

Rejected candidates retain previous command handlers for the remaining owners.
Disabled or removed sources are withdrawn independently, and captured command
RunContexts recheck that their owner is still enabled before execution. The
standalone command boundary remains separately usable; boot activates its
candidate with dataset views, vocabulary, providers and UI metadata through the
generation coordinator. Runtime lookup uses the active catalog rather than
promoting current filesystem declarations. State hosts still enforce their
namespace and revision checks.

## Database generation candidates

`VocabularyService::prepare` freezes enabled vocabulary declarations and the
host task recognizer from a CatalogSnapshot without writing or swapping.
Enabled load errors reject preparation. `PreparedVocabulary::replace_tx` uses
a savepoint and rejects the complete set on any event/ref/subscription or
recognizer diagnostic, restoring event contracts, retention and resource rows.
A changed recorded event schema and a shared wikilink prefix are candidate
errors; a candidate never activates a partial result.

`PreparedExtensionDatabase` captures datasets, vocabulary and enabled contribution
descriptors from the same snapshot, and every entity the enabled collectors
declare: its transaction first creates each entity that has no view yet, empty
(`collector_store::ensure_entities_tx`; one that exists keeps its rows — they
are the collector's), so a dataset over an entity compiles before the collector
first runs. Without it an extension whose dataset reads its own collector's
entity is held back forever, its collector never active to fill the entity
(`the_documented_examples_activate`: the github example). Its transaction helper calls strict dataset
and vocabulary replacement and contribution restatement inside a surrounding
savepoint: any diagnostic or storage failure restores the whole candidate.
`prepare_with_capabilities` also includes prepared capability rows and switch
events, rejecting mismatched catalog identities. Vocabulary then uses the
candidate's planned recognizers rather than the old live selection.
It returns a vocabulary for activation only after the outer transaction commits.
Storage or rollback errors require the caller to abort; logical diagnostics stay
separate from retryable contention. This helper executes no external work.

The boot activation coordinator now uses these APIs with command, provider,
capability, adapter, collection-feed and component-bundle candidates. The old
capability, command, provider, dataset and vocabulary boot writers have been
retired from this path; config/entity-triggered dataset work is routed through the
coordinator. CapabilityRegistry holds core, declarations and external-instance metadata
under one lock. Each read resolves selection, features, hidden command namespaces,
recognition and database rows from one captured state. Candidate preparation
copies that state, replaces declarations without registering adapters, and derives
all candidate selections/rows from it. Activation checks an allocation identity
and the supplied host config's resolved choices/provenance before a single swap;
intervening mutations, another registry or changed choices require restaging.
Candidate activation fences config and catalog identity. Capability reads use
the active catalog's immediate disable/removal overlay and the config choices
captured with the last committed capability candidate; staging remains based on
the frozen candidate state. External instance metadata is captured; process and
adapter lifetimes are staged by the separate provider/runtime-adapter owners.

Provider resolution captures config/provider choice with project/global credential
scope in one merged mapping, and uses one catalog declaration snapshot per
generation. A disabled bundled owner cannot be shadowed by a project namesake.
These checks preserve owner/scope identity during preparation; they do not
coordinate provider process/adaptor activation with the other registries.

**Capability candidates.** `PreparedCapabilities`
(`crates/oxplow-app/src/capabilities.rs`) freezes candidate declarations,
resolved choices, features, task recognition and the
`v_capability_provider` rows from one catalog plus the registry's captured
state; each snapshot, selection, recognizer and row computation uses that
one captured implementation list, so feature resolution never rereads a
newer registry halfway through, and the selection and fallback rules are
the registry's own. Preparation starts no adapters or providers. Its
transaction helper restates the capability rows and switch events, rolling
back on failure. Activation checks the original allocation identity and
the supplied config's resolved choices and provenance; a changed registry
or config requires restaging. A prepared candidate conveys no authority.
`PreparedExtensionDatabase` can include those rows and switch events with
the datasets, vocabulary and contribution descriptors in one savepoint
(`prepare_with_capabilities`, above).

## Prepared native runtime adapters

`PreparedRuntimeAdapters` captures one CatalogSnapshot and constructs declared
harness, snapshot and model-provider
maps without changing running registries. It rejects enabled load errors and
strict AI factory failures before any map activation. Script/gate objects
are constructed but no process, handshake, network call or paid probe runs.
External adapters/processes remain the provider lifecycle owner's work.

Each adapter subsystem exposes prepare/activate only (no separate register
helper); partial factory skipping, where it applies, is logged.
The boot coordinator activates the prepared aggregate under the shared activation
fence, with compatible SQL and command readers. Capability and command
reservations are held across the commit and map swaps. A required-bundled core
baseline is active before strict full activation: baseline failure prevents the
daemon from serving; full-candidate rejection retains the baseline or last good
generation.

**One broken extension doesn't hold back the rest.** Before staging,
`CatalogSnapshot::admitted` builds the candidate from the raw load with each
enabled extension that can't load (its own errors, a blocked contract, or a
required import whose owner is out) replaced by its version in the active
generation, or left out when it has none; everything else activates together
as one coherent generation. A held candidate's generation id is `<source generation>+held(<names>)@<active source generation>`: it doesn't nest the active generation's own id, so activating again with the same extension held keeps the id (a new id marks every open component frame stale). A deployment that gave way to the shipped copy returns to the live set when the activation then fails. Required bundled extensions are never replaced:
their errors still reject the candidate. The held extensions and why are the
activation's `problems` (the Extensions page), so the reason is visible
while the last working version keeps running. `problems` (`VocabularyErrors`)
holds diagnostics by extension (extensions-sdk.md "Diagnostics"): an
extension's own load errors as they are, a problem found while staging
(`activation.*`, `component.bundle_*`, …) made here; a refusal's text
renders each under its extension's source folder
(`vocabulary_reactor::render_problems`). A held extension's declarations
are its last working ones; its scripts are read from disk as they are now.
A failure later in staging that names one extension — a dataset whose SQL
doesn't compile (checked inside the activation transaction, which rolls
back), a provider or capability that can't stage — holds that extension the
same way (`extension_catalog::Failed`) and the candidate is staged again; if
its last working version fails too, it is left out. A failure that names no
held-able extension (the host) rejects the candidate. A command namespace
collision names only the source refused and the one it collided with
(`commands::NamespaceRefusal`). A language that claims a name, file extension or
LSP id an earlier extension's language holds is a `language.conflict` error of
the later extension (`language_set::conflicts`, checked as the candidate is
admitted, with the languages turned off on this machine holding nothing),
which names the earlier and holds it. The active catalog is separate from raw
candidate loads; its `source_generation` preserves the raw fingerprint. Runtime catalog reads use
the committed snapshot and apply immediate explicit-disable and missing-folder
revocation without loading edited declarations.

`ExtensionActivation::activate` now joins the prepared database, commands,
capabilities, native and external adapters, vocabulary, collection feeds and
component bundles under one owned reader/writer boundary. External processes
start and validate before SQL activation; the running-map reservation is acquired
before the DB permit, then held through commit and adapter swaps. Retired processes
shut down, successful startup health is recorded and initial sync is queued after
the activation transaction and reader boundary are released. Command owner metadata, command handlers, host config
and capability state are reserved on the blocking worker before commit and held
through all map swaps. Knowledge/snapshot follow policies use the candidate's captured
selection, avoiding recursive capability/config reads while those locks are held.
Precommit rejection retains the previous active snapshot. A panic after the
commit (the in-memory maps part swapped, the boundary refusing readers) is
recovered at once: the database is the truth, so the activation stages the
generation again from it and activates that, which clears `unavailable`; if
that fails too, the boundary stays unavailable and the failure is a `<host>`
problem in the Extensions page. Cancelling the async caller does not release
the worker's writer while it can still commit. Test hooks (`panic_at`) inject
the panic right after the commit or after the maps and providers are activated,
any number of times, so both points and the failed restage are pinned
(`a_panic_while_activating_is_recovered_wherever_it_lands`,
`a_panic_on_the_restage_too_leaves_the_boundary_unavailable`).
Activations serialize on one lock: a second `activate` waits and both return the
same generation, and an edit landing while a candidate is staged rejects that
activation ("catalog changed while activation was staged"); the next one
carries the edit.

**Who an activation waits for.** Every pin is listed while it's held, with
what holds it (a run's contribution or actor and run id, or the reading
future's type for a bare `read`) and since when: `ExtensionActivation::readers`.
An activation waiting on readers logs that list every 10 s, keeping its one
write future (its place in the fair lock's queue). Pinned by
`a_waiting_activation_names_the_readers_it_waits_for` and
`a_panic_after_commit_recovers_the_generation`.

`GenerationPin` is host-only and conveys no authority. RunContext can retain an
opaque pin across spawned host work; child contexts inherit it and fresh jobs do
not. Nested reader scopes reuse their pin so a waiting fair-lock writer cannot
deadlock a parent query. SQL and command entrypoints pin before query materialize
or command lookup; page/effect/event-consumer paths use the same reader scope, and
host workers carry the concrete pin in RunContext. Task-local scopes alone do not
propagate into spawned tasks. Provider host-call registration is cancellation-safe
across candidate activation. Native/background and synchronous metadata
entrypoints still need a complete audit. Metric declaration rows now join the
activation transaction; state-value recapture remains a post-activation reader. The renderer receives the metadata change signal of the activation;
a deploy, a rollback or a config change triggers candidate preparation (file changes never do). Until the first
generation is activated (boot's `initialize`, before ingress opens), no reader is
served: the generation is what activates commands, datasets, vocabulary,
providers and capabilities.

Custom component preparation hashes each bundle's files in its deployment and
keeps their names, never their bytes. Activation swaps the whole active bundle
map and adds its bundles to the process's loaded versions, which a previous
frame is still served from while its deployment is on disk. A retained frame
from a different activated generation must reload before invoking a query or
command; a bundle of another root is built from that root's files. This check
requires the owning runtime reader scope for atomicity with command or query
execution.

## Runtime ingress and entity refresh

Extension listings enter the same generation scope as commands and SQL. A failed
candidate adds owner diagnostics to the committed metadata; newly discovered
packages remain visible for repair with all runtime contributions cleared.
Clearing rejection diagnostics emits a runtime change signal. Candidate bundle
and owner catalog activation precede external-provider admission under the
writer, so callback live checks cannot mistake a just-admitted owner for the
previous generation. Callback registrations use a drop guard: cancellation
releases retained run contexts and their generation pins. Explicit stop, disable,
removal and changed credential scope deny admitted callback authority immediately.

**Reading the catalog.** Every read of the activated declarations is one of
four, and a test build checks the rule: `runtime_snapshot` (and `get`, which
wraps it) panics when no generation pin is in scope and a generation is
active, so a new unpinned reader fails the suite where it first runs.

- *Pinned* (`ExtensionActivation::read`, or the pin a `RunContext` carries):
  a reader that joins declarations to another generation-owned map —
  commands, capabilities, providers, datasets. The agent-text refresh pins for exactly this. A task-local does not
  cross into `spawn_blocking`; use `ExtensionActivation::spawn_blocking`,
  which carries the caller's pins (the command router does).
- `ExtensionCatalog::unpinned(root, reason)`: a reader whose whole answer
  comes from the one snapshot it takes (an effect or collector matched on its
  declaration, a lookup by name, a listing). The `reason` says why that is
  enough — typically that what it starts pins for itself.
- `live_snapshot(root)`: a revocation gate — is this owner still enabled and
  current now — for callbacks, job authorization and activation, a provider's
  start check, secret ownership, and the generation stamp of a new run. It
  must answer while an activation waits on readers, so it holds no pin.
- `ExtensionCatalog::staged`: the private catalog one candidate is prepared
  in (metric declarations); it is no generation a reader could straddle.

Collector scheduling and fact-collector lookup retain a reader before selecting
declarations. An event's collectors (`CollectorTriggers`) pin while they are
picked and then once per run, never across the event's whole chain: an
activation waits for the run in progress, not for every collector the event
has left (one event's chain once held a deploy 27 s), and a collector it
removes between runs is skipped (`run_for_event` looks it up again). Pinned by
`an_activation_waits_for_the_running_collector_not_the_events_rest`. A fact
collector pins less: only while its runner is built from its declaration and
while its facts are published. Its script computes unpinned, and a revocation
of its extension's authority stops it (one snapshot's code collectors once held
a disable 36 s; `an_activation_does_not_wait_for_a_fact_collectors_script`). Paced runs
(`pacing::run_due`) follow the same rule, and core's deep change analysis among
them runs unpinned (one pass once held a deploy 14 s;
`an_activation_does_not_wait_for_a_paced_collectors_script`). A carried RunContext pin can re-enter a reader on another task
without acquiring a second fair-lock reader behind a waiting writer. Entity-run
notifications compare the current entity view/version/SQL/column/key contracts
with the signature captured in the activation transaction. Data-only runs do
not restart providers; changed entity schemas request one coherent candidate.
Provider initial sync and entity-state metric recapture do not themselves emit
collector-run completion events.
