# IPC and stores: end-to-end pattern


What this doc covers: the layered flow you follow whenever a feature
needs persistence + IPC + UI, with knowledge pages as a worked example.
For the actual data shapes, see [data-model.md](./data-model.md).

## The 7-layer flow

**First: is it a command?** Every write a person, agent or page can
invoke is a command on the bus ([commands.md](./commands.md)): the
handler is layer 3 below, and the bus adds validation, policy,
confirmation, audit, undo and the `command.executed` event, so the
RPC/MCP layers become thin callers of `CommandBus::run`. A write that
must log a domain event appends it with `append_tx` in the same
transaction as the state change ([data-model.md](./data-model.md)
"event_log"); a commit that logged one wakes the pump (the change loop
in `datasets_changed.rs` sees `event_log` among its tables), and the
in-memory `EventBus` is only the renderer's channel (see "Event bus"). A new write path that bypasses the bus
needs a reason recorded here — the table below.

**What stays off the bus, and why** (P8.A; anything not here is a
command):

| Write | Why it isn't a command |
|---|---|
| select a thread, switch stream (each the caller device's own), report the tabs a window shows (`report_tabs`, live facts only) | UI selection pointers, not project facts |
| page visits (each tagged with the device it was opened on), usage recording, forgetting a page | implicit navigation telemetry, not an intent: a command run record per tab switch would flood `command_run`. Their views re-read `v_page_visit` / `v_usage_event` on `DatasetsChanged` (P8.A10) |
| background-task progress | in memory and transient |
| hook ingest, chat prompt / cancel / permission answers, terminal input | agent-session activity, born as `agent.*` events ([data-model.md](./data-model.md) "event_log"); oxplow never synthesizes agent input |
| terminal / chat session open and close, LSP restart and requests | process control and protocol passthrough: an agent session's *process*. Its slot — opening, renaming, closing an `agent_session` — is a command (`oxplow.agent_session.*`), and closing it stops the process |
| the left-nav panel layout (`set_panel_layout`, the caller device's own) | a UI layout pointer, like the selection pointers |
| a device's tabs of a thread (`save_tab_session`, `forget_tab_session`) | the window's own layout, like the panel layout: written on every tab change, so a command run record each time would flood `command_run` |
| the tabs an agent opened for a device that was away (`list_queued_tabs`, `forget_queued_tabs`) | the window taking its own waiting tabs when it connects: it reads the device's queue, opens each one with its own `tabs.write`, and drops the rows once its tabs are stored |
| a device's page memory and app preferences, and a component's memory (`set_ui_preference`) | the person's UI memory, like the panel layout: a pointer, not an intent (`v_ui_preference` and `v_component_memory` read it) |
| workspace file write / create / rename / delete, applying an LSP edit | the person's own hands on their worktree, like their terminal; snapshots record it |
| a change's analysis (`oxplow_ensure_change`) | a derived cache, recomputed from the VCS on demand like a materialized dataset — not an intent |
| a model call's record (`ai_call`, `ai_result`) | the computation as it happened (`AiCompute`), like a test run's capture — the run that asked for it is what's audited |

**Contribution runs.** The kind's store owns the shared run row and its
detail. Use that store so the two rows begin or finish in the same
transaction. Within oxplow-db, the kind stores use
`contribution_run_store::begin_tx`, `finish_tx`, and `record_tx`.
For a run without a kind ledger, such as an implementation run, use
`contribution_run_store::record_unlogged_tx`.

**Guards** (`crates/oxplow-app/src/source_guards.rs`). The thin
callers — oxplow-rpc, oxplow-mcp, oxplow-control-plane, oxplow-daemon,
oxplow-tauri-ipc and the desktop shell (`apps/desktop/src-tauri`) —
are **denied every database write by type**: each has a
generated `clippy.toml` whose `disallowed-methods` lists every public
function of oxplow-db that writes (the store traits' methods by their
trait, `Database::transaction` / `rehearse` included) and every
`SecretStore` call, and CI's clippy runs with `-D
warnings`. Since the compiler resolves the call, an alias, a store
built in place, a trait path or a turbofish is the same call, and
clippy itself warns on a listed path that no longer resolves.
`source_guards/db_writes.rs` builds the list from oxplow-db's syntax
trees: a function writes when its body runs `execute`,
`execute_batch`, `commit`, `transaction`, `rehearse` or an immediate `transaction_with_behavior`, or calls one
of oxplow-db's functions that writes (to a fixpoint); a trait method
writes when an implementation does. So a write is told by what it
does, not its name (`get_or_create` writes), and `Database::read` —
always rolled back — is a read. A read's own session state (its temp
tables and views and `query_only`, the `SESSION_ONLY` types) isn't a
write. `thin_caller_clippy_configs_are_current` regenerates the files
under `OXPLOW_BLESS=1` (after any store change);
`the_write_classifier_tells_writes_from_reads` pins the edge cases. A
write in this table is lifted where it is made, with
`#[expect(clippy::disallowed_methods, reason = "off the bus: <its
row>")]` — `expect`, so it fails once the call no longer writes — and
`thin_caller_off_bus_writes_say_why` fails on any other lifting in a
thin caller's production code (tests seed through stores under an
`allow`). The stores keep their async write methods for the services
and tests that own them. Also:
`ui_events_have_their_pinned_sources` pins which file may
push each UI event (its `EMITTERS` table), and
`every_ui_event_has_an_emitter` fails on a variant with none (a listener
no one wakes). What's left there is a signal no dataset carries —
the config swap, agent status, an orphaned stream
(`StreamOrphaned`), background tasks, the LSP server list, a snapshot take, VCS refs, the
workspace, a provider sign-in finishing (`CredentialChanged`: the token
is in the keychain, which no dataset reads); every other view re-reads a dataset on `DatasetsChanged`
(P8.A2–A10).

**Private extension state.** `extension_state_store` is a host persistence
primitive, with both CAS write entry points denied to thin callers. Its opaque
payloads have no SQL dataset or direct store RPC surface. Host services must derive
namespace identity from RunContext and enforce grants. `StateHost` now does this
for its synchronous read and write adapters, including current contribution
identity and live authority checks around each operation. Its write takes an
already-audited TxCtx, with a publication savepoint and no outer commit; storage
errors must propagate to abort the caller's transaction. `state.read/snapshot`
is registered as a native command operation and its read result is not audited.
`state.write/compare_exchange` is registered too, returns only a stamp, and omits
private input from audit, including composed calls; private proposals are refused
before durable storage. The store itself grants no authority.

**Shared settings.** Core and extension definitions use the same registry and
`SettingsStore` backend ([settings.md](./settings.md)). Generic get/set/unset
commands validate registered keys; writes specify local, project or global.
Ordinary overrides are flat YAML maps and objects/arrays resolve atomically,
without layer merging. Secret definitions use the same APIs but route values to
secure storage, with project identity at local/project levels. Inventories omit
secret bytes, and audit/event/undo payloads never retain them. AI/provider
settings and collector credentials use this backend too; specialized UI commands
are adapters over it, not independent files or keychain account formats.

`ConfigurationHost` derives the current owning contribution and checks its
declared/live authority around extension script reads. `config.read` takes
`{key, level?}`. It exposes no arbitrary owner selector,
layer revisions, `inspect`, CAS writes or schema migration. Public SQL and
contribution conditions omit secret settings before secure lookup. Historical
`extension_config` tables may remain in applied schemas; runtime configuration
has no reader, writer or carry-forward migration through that store.

Opaque provider secret references are operational identities rather than stored
secret setting values. Their separate commands keep machine keychain bytes out
of references and records; the shipped remote MCP HTTP transport resolves them
after the extension's `secrets` declaration and live owner checks. Rotation and
revocation change a synchronous authority revision and schedule cancellation-safe
consumer cleanup. References remain scoped to the primary project and owning
extension, including for globally configured instances.

**Durable extension jobs.** Job store enqueue, transition and append-only
observation writes (sync and async) are denied to thin callers. The helpers
require an existing transaction and propagate savepoint rollback failures;
logical conflict/rejection must never leave attempt mutations if caught. Private
request/result/evidence JSON has no SQL datasets or direct RPC. Queued/recovery
pages carry bounded metadata only, history pages stop at row/payload budgets,
and original-owner observations never grant publication. The dispatcher rechecks
live grants and runs workers/cancellation waits outside transactions.
`enqueue_with_context` now persists validated, bounded actor/anchor/cause provenance
atomically with intent in a private immutable sidecar. Duplicate scheduling compares
provenance and preserves the original origin; legacy missing context is refused,
never backfilled. This persisted context remains attribution, not live authority.
An immutable host operation registry pins exact owner/generation/operation and
replay policy; work carries a host-derived job/attempt identity and an
attempt-independent idempotency key. Public enqueue/cancel/snapshot native
operations, a callable owned-result reader, completion events and bounded boot
scheduling are integrated for typed AI jobs. Runtime validation remains pending.

**Candidate dataset publication.** Both `Database::replace_extension_datasets`
and `datasets::replace_extensions` are denied to thin callers. The latter is a
transaction helper with an inner savepoint, not an IPC write surface. A host
generation coordinator owns strict candidate rejection and the larger DB /
in-memory activation boundary; the legacy background compiler remains partial.

**Database generation candidate.** The app's PreparedExtensionDatabase helper
accepts a caller-owned Transaction and applies datasets, vocabulary and enabled
contribution descriptors inside a single surrounding savepoint. Its capability
variant includes planned capability rows and switch events, with vocabulary
recognition from the planned choice. Any structured rejection restores the whole
candidate; rollback/storage failures propagate and require outer abort. Preparing
copies one catalog snapshot and writes nothing. The helper returns vocabulary
metadata, makes no outer commit, and does not swap the running handle. It is
an activation building block, with no RPC surface or worker execution. The boot
coordinator joins its activation to commands, capability/native/provider maps,
metric declarations and component bundles under owned reader/writer guards.
Complete reader coverage and failure-injection validation remain unfinished.

**Then: is it a read of data a dataset can publish?** Reads are SQL
(P4): a new read of project data is a **dataset** (a `datasets/<name>.sql`
file with its `datasets.yaml` entry — [semantic-layer.md](./semantic-layer.md)
"Datasets") that the UI (`query_sql`) and agents (`oxplow_query_sql`) query, not a
bespoke IPC/MCP read. The result says what it read (`reads`), and the
view refreshes through `useRerunOnChange` when `DatasetsChanged` names a
dataset it read — no per-feature event to add. A bespoke read stays for
what SQL can't answer (a git or LSP call, a file on disk, an entity an
extension declared but hasn't synced) is a live dataset when the SQL layer can read it (`v_data_entity`: its row count is counted only for the one name the query pins, since one slow count would fail the whole list).

A new operation that the UI invokes and that mutates persistent state
touches roughly seven files. They sit in this order:

1. **Migration** — a new `crates/oxplow-db/migrations/V<next>__<name>.sql`
   after `V1__baseline.sql` (see data-model.md). Migrations are
   append-only; never edit a prior one. refinery runs each in a
   transaction and records it in `refinery_schema_history`.

2. **Store class** — `crates/oxplow-db/src/<thing>_store.rs`. Wraps a
   `Database` handle (`Database::open(...)`). Exposes typed read/write
   methods on the relevant `*Store` trait from `oxplow-domain`,
   validates inputs (kinds, statuses, length limits) before writing.
   Cross-store reactions go through the event log (a domain event
   appended in the write's transaction, read by pump consumers) or an
   asset over the tables; the `EventBus` only tells the renderer (see
   "Event bus").

3. **Runtime method** — `crates/oxplow-app/src/lib.rs`. Adds a method to
   `Services` that resolves stream/thread as needed and delegates
   to the store. Where cross-store atomicity matters, the runtime owns
   that orchestration.

4. **IPC contract** — `crates/oxplow-tauri-ipc/src/commands/`. Add the method
   signature to the `OxplowApi` interface. This is the source of truth for
   what's exposed to the renderer.

5. **Command core + table row** — two things, not three.

   Write the **core** in `crates/oxplow-rpc/src/commands/<area>.rs`:
   `pub async fn name(svc: &Services, args…) -> Result<T, IpcError>`.
   This is the command; its doc comment is the command's documentation.

   Add one **row** to the command table (`oxplow_command_table!` in
   `crates/oxplow-rpc/src/lib.rs`), in the `gen` section:

   ```rust
   list_streams => $crate::commands::streams::list_streams {} -> ::std::vec::Vec<::oxplow_domain::Stream>,
   ```

   The row names the core, its arguments (name + type, camelCased on the
   wire by serde), and its return type. Paths must be **absolute**
   (`$crate::`, `::oxplow_domain::`) because the table expands in two
   crates with different imports. The declared return type is
   type-checked against the core, so it cannot drift.

   That one row generates both surfaces: the `dispatch` arm that serves
   the command over `POST /ipc/:name`, and — via `tauri_adapters!` in
   `oxplow-tauri-ipc`'s `commands::generated` — the `#[tauri::command]`
   whose only job is to give `tauri-specta` something to derive the TS
   binding from. The standard generator takes `&Services`. Terminal
   launch and restart also need the plugin endpoints, so their dispatch
   rows go in the `req` section and their adapters supply `RpcContext`.
   A command that needs the caller (who asked: the device and the page
   load) goes in `req` too; its core takes `&RpcRequest { ctx, caller }`.

   `cargo test -p oxplow-tauri-ipc` (`export_ts_bindings`) regenerates
   `apps/desktop/src/tauri-bridge/generated/bindings.ts`; CI fails on a
   non-empty diff after regen, so check that file in.

   **The registry is what actually serves the command**: every project
   window talks to an `oxplow-daemon` over `POST /ipc/:name`, local ones
   included, so a command missing from the table is unreachable from any
   window. `IpcError` (and every `From<…> for IpcError` impl) lives in
   `oxplow-rpc::error` — `oxplow-tauri-ipc::error` is a re-export.
   `oxplow-rpc` must stay free of `tauri` deps so the headless daemon
   builds without a webview toolchain.

   **The exception is the shell surface.** Commands that need the OS
   shell itself (`AppHandle`/window/clipboard/menu, project lifecycle)
   have no core and no table row — they are hand-written adapters in
   `commands/{launch,menu,webview}.rs`, listed in
   `SHELL_ONLY_COMMANDS`, and registered in `specta_builder()` by hand.
   See "Exception: the shell surface" below.

6. **UI api wrapper** — `apps/desktop/src/api.ts`. Thin wrapper around
   the typed `commands.name(...)` import from the generated bindings.

   **Transport switch**: the generated bindings import `invoke` from
   `apps/desktop/src/tauri-bridge/transport.ts` (the export test
   rewrites the import line post-export), and all event subscriptions
   import `listen` from the same module. It routes **per command**:
   shell commands (the ones step 5 says stay Tauri-only — they're
   listed in `oxplow_tauri_ipc::SHELL_ONLY_COMMANDS` and generated into
   `tauri-bridge/generated/shellCommands.ts`) go to `@tauri-apps/api`;
   everything else goes to this window's daemon as `POST
   <base>/ipc/<name>`, with events off the multiplexed `/events`
   WebSocket. The daemon base is per window — see
   [remote-daemon.md](./remote-daemon.md). Never import
   `@tauri-apps/api/core` or `/event` directly from UI code.

   **If you add a shell-surface command, add it to
   `SHELL_ONLY_COMMANDS`.** Otherwise the transport sends it to the
   daemon, which 404s — and the surface-parity test will tell you so.

The component then calls the api wrapper and (if the data is reactive)
subscribes to the relevant `*.changed` event to refetch.

## A read on both front doors

A read both the person and the agent make is one operation. The
surface-parity manifest (`crates/oxplow-surface-parity`) says how for
every `Both` row:

- **`via_bus`** — the IPC adapter runs the agent's bus command as the
  person (`commands::bus::read_as_person`), so the bus validates and
  answers for both. `tests/parity.rs` checks the adapter's source names
  the command. `search` and `vcs_blame` are these.
- **`both_shaped`** — the person's call has another shape (an open run a
  window holds, the explorer's `raw` switch) and both call the one service; the row says what differs.

An IPC read with no UI caller is deleted, not kept beside the agent's:
`validate_extension`, `vcs_log`, `vcs_branches` and `ensure_change` are the
agent's commands only. Two bodies for one read drift — the deleted
`validate_extension` dry-ran a check's SQL on the project's database,
which `oxplow_sdk::check` says a check never does.

## Worked example: knowledge pages

Reads of a persisted feature are datasets (P6): a knowledge page is a row of
a shared model, published as `v_oxplow_knowledge_page` (and `_read`, `_touch`,
`_ref`), the desktop reads them with `querySql` (`knowledge.ts`), and writes
are the store's own commands through the bus.
A new feature follows that shape: a dataset for what the UI and agents
read, a command for each write — no typed read RPC.

**Arbitrary JSON across IPC is `oxplow_domain::Json`** (P5.A1). specta
exports `serde_json::Value` as its Rust enum shape (`{ Bool: … } |
{ Number: … }`), which isn't what goes over the wire and doesn't
typecheck. Use `Json` as an argument type, or `#[specta(type =
crate::Json)]` on a `Value` field; it exports as TS `unknown`, and the
caller narrows it. (The LSP RPCs still pass JSON strings from before;
C5 moves them.)

## Interactive and background database work

The database has one write lock and a pool of 8 connections. A request a
person waits on (every `/ipc` call the UI makes) runs inside
`oxplow_db::interactive`; its write transactions go ahead of background
writers (the event pump, startup sweeps, scans, anything spawned), which
yield to them for up to 1.5 s, and background work can't take the last two
connection slots. Every write a request makes counts, through whichever
API (`transaction`, `call`, `call_mut`): waiting for the write lock is
SQLite's busy handler (`busy_handler` in `database.rs`, installed on every
connection, its call's state kept in a thread-local), and a request's call
is counted as an interactive writer from the first time it has to wait.
Background work waits its turn for up to 30 s (a person's request: 5 s), so
yielding never turns into `Busy`. `slow database write` in the daemon log names a transaction (file
and line) that waited or held the lock past 250 ms. Measurement:
[performance.md](./performance.md) "A switch during startup waited on the
write lock".

## Event bus

**The bus is the renderer's channel and nothing else** (P7.B6,
`ui_push.rs`). It carries `DatasetsChanged` (a dataset's tables committed,
`datasets_changed.rs`), what the `ui.push` pump consumer derives from the
event log (`snapshot.taken` / `vcs.head.moved` → `SnapshotTaken`), and the
UI-only signals with no durable fact behind them (a toast, a stream
orphaned, an agent's status, `ConfigChanged` for the Settings view).
**A reader re-reads what an event touches, not on any event.** A
Settings list (Extensions, Data, Capabilities, Integrations) loads each
part on its own trigger: the catalog or config change
(`extensionsChanged`) for extensions and their checks, entities and
collectors; `useRerunOnChange` over the datasets the part read (such as
`v_collector` for the collector list); and a dataset's
row count when that dataset's own `DatasetsChanged` names it
(each loader re-runs on its own reads). A collector run (frequent) therefore re-lists the collectors and nothing else.
The daemon still re-reads `project.yaml` on each extension-catalog call;
serving it from the loaded copy is open.

**Backend work never listens to it**: it runs on the event pump (a
consumer of the log), an asset (tables → recompute), the VCS watcher's
ref moves (`RefMoves`) or the extension catalog's change signal. Only
the `/events` forwarder subscribes (`EventBus::subscribe_ui`); the
source-tree test `source_guards::the_bus_has_one_listener` fails on any
other production caller. A new derived UI event goes in `ui.push` from
the event that records the fact, not as an `emit` beside the write —
and first ask whether the view can re-read a dataset instead
(`useRerunOnChange` on `DatasetsChanged`). Who may emit each variant is
pinned (`source_guards::ui_events_have_their_pinned_sources`).

`crates/oxplow-app/src/events.rs` defines the typed `OxplowEvent` discriminated
union. To add an event:

1. Add a variant to the `OxplowEvent` enum. The wire format uses
   `#[serde(tag = "kind", rename_all = "camelCase")]`, so a Rust
   variant `FooChanged { stream_id }` lands on the wire as
   `{ kind: "fooChanged", streamId }`.
2. Re-run `cargo test -p oxplow-tauri-ipc` to regenerate the TS
   bindings. `OxplowEvent` is exported through the specta builder, and
   `OxplowEventKind` in `apps/desktop/src/tauri-bridge/index.ts` is
   derived from the generated union (`OxplowEvent["kind"]`) — there is
   no hand-maintained kind list anymore. CI's bindings-drift guard
   fails the PR if you forget the regen.
3. Publish from the relevant service or command by calling
   `state.events.emit(OxplowEvent::FooChanged { … })`, and pin the
   emitting file in `source_guards::EMITTERS`. The Tauri shell
   forwards every emit to the renderer via
   `app_handle.emit(event_channels::OXPLOW, ...)`.
4. Consume in the UI via
   `subscribeOxplowEvents((e) => { if (e.kind === "fooChanged") … })`.

**Camelcase trap (defused):** the wire shape is camelCase
(`event.kind`, `event.streamId`, …). A subscriber that filtered on
`event.type === "foo.changed"` silently never fired — the agent-status
dot bug came from exactly this mismatch. `subscribeOxplowEvents` hands
its listener the generated `OxplowEvent` union (P11), so a
filter on a field or kind the union doesn't have fails typecheck. There
are no hand-written IPC types any more: `api-types.ts` is gone
— a renderer type for what crosses the wire is the generated one, and a
renderer-side view over it lives beside what builds it (the branch
pickers' `BranchRef` / `GroupedGitRefs` / `RefOption` in
`vcsHistory.ts`).
The native menu is built as the generated
`MenuGroupSnapshot`, with no casts at the boundary; a list the daemon
always sends but the bindings mark optional (a `serde(default)` field)
is defaulted at one reader (`generatedPaths`).

**Event channel names** live in one registry:
`oxplow_app::event_channels` (`crates/oxplow-app/src/events.rs`) on
the Rust side — consumed by the Tauri shell's emit bridges and the
daemon's `/events` frame keys — mirrored by
`apps/desktop/src/tauri-bridge/channels.ts` (`EVENT_CHANNELS`) on the
renderer side. The surface-parity test
(`event_channels_match_typescript`) fails if the two diverge; update
both together when adding a channel.

## Git dashboard / cross-worktree IPC

The Git Dashboard is a foundation page over the datasets ([vcs.md](./vcs.md)); the cross-worktree IPCs left are:

- `vcsPush(streamId, { remote, branch })` / `vcsPull(streamId, { remote,
  branch })` — the `oxplow.vcs.push` / `oxplow.vcs.pull` commands aimed at a remote
  branch (a refspec push of HEAD; fetch + merge), each run inside a
  `BackgroundTaskStore` row.
- `listSiblingWorktrees(streamId)` — every git worktree of this repo
  except the one backing `streamId`. Used by the dashboard's
  worktrees card. Distinct from `listAdoptableWorktrees`, which
  returns only worktrees NOT yet tracked as oxplow streams (used by
  the new-stream adoption flow).

The cross-worktree merge actions are the `oxplow.vcs.merge` command (`vcsMerge`)
and `oxplow.vcs.merge_out`, the same operation run in the stream that receives
the branch. See [git-integration.md](./git-integration.md) "Merging into
another stream's branch".

For commonly-filtered events there are scoped helpers in `apps/desktop/src/api.ts`:

- `subscribeWorkspaceEvents(streamId, fn)` — filters
  `workspace.changed` by stream.
- `subscribeGitRefsEvents(streamId, fn)` — filters `git-refs.changed`
  by stream.
- `subscribeWorkspaceContext(fn)` — wraps `workspace-context.changed`.

Add a new helper any time more than one component would write the same
filter.

The project's ordered enabled-harness list (`agents`) and a harness's
declared settings (`agentConfig.<agent>.<key>`) are written by the
commands `oxplow.agent.set_agents` / `oxplow.agent.set_setting`, not IPC
(`.context/commands.md`). `oxplow.agent_session.open` takes an optional
`harness`; it must be registered and enabled, else the project's default
runs.

**Listener count:** each UI subscriber registers via
`listen("oxplow:event", ...)` from `@tauri-apps/api/event`. Tauri 2's
event bus has no `MaxListeners` cap, so the historical
`setMaxListeners(64)` workaround is gone. Subscribers are still
long-lived per-store and grow only when we add a store; if you find
yourself adding many short-lived listeners, prefer a single fan-out
helper in `apps/desktop/src/api.ts` rather than calling `listen`
directly from each component.

## Cross-store atomicity

When an operation must update multiple tables together, do it in a
runtime method that calls each store's bulk-update API. Stores expose
narrow bulk operations (e.g. `setSortIndexes`) for this; the runtime
isn't allowed to write SQL directly.

The pattern: each store wraps its own writes in a transaction, but
across stores we accept "non-atomic but well-ordered" semantics —
emitting two events (one per store) and letting the UI converge. If you
need stricter atomicity, share a transaction by reaching into
`getStateDatabase` from the runtime and calling each store's prepared
statements inside a single `db.transaction()` block. Don't inline SQL.

## Tests

Each store has Rust unit tests inline at the bottom of its source
file (`crates/oxplow-db/src/<thing>_store.rs`, `#[cfg(test)] mod
tests`). Tests use `Database::in_memory()` for an in-process SQLite
or a `tempfile::tempdir()` for file-backed cases. Cross-store /
Stop-hook / MCP behavior lives in `crates/oxplow-app/src/lib.rs`'s
`#[cfg(test)] mod tests` and the integration tests under
`crates/oxplow-app/tests/`. Run with `cargo test -p <crate>` or
`cargo test --workspace`.

Don't mock the DB — every store test hits a real SQLite handle.
Migrations are tested alongside `Database::open` in
`crates/oxplow-db/src/database.rs`; if you add a new migration,
add a test that runs it from a clean state and asserts the expected
schema.

## Snapshot store

`SnapshotStore` (`crates/oxplow-db/src/analytics_stores.rs`) is a hybrid: a
SQLite-indexed table (`file_snapshot`) plus an on-disk content-
addressed blob store at `<state>/snapshots/objects/xx/yyyy…`. A take
is one transaction (`record_take`: the snapshot row, its file rows, a
`snapshot_op` row and `snapshot.taken@3`), except a take of more than
`TAKE_BATCH_ROWS` (2,000) rows: that stores the snapshot, then its rows in
batches of that size (one transaction each, so other writers get the slot
between them), then the tree hash, the op and the event in the last one.
Nothing reads the snapshot before its op exists, and a failed take deletes
what it stored; a snapshot's identity is its
`tree_hash`, and the operation log records each take's parent, so there
is an ancestry chain (see data-model.md "Takes and the operation log").
Rows returned by `listSnapshotsForStream` carry their creating op's
`parent_snapshot_id` / `trigger` / `over_budget`, and exclude the
first-ever baseline (nothing to diff against). An agent
turn's end take carries its `turn_id`.
Unlike other stores it doesn't expose a `subscribe()`; the renderer
hears a take that recorded something as `SnapshotTaken`, which the
`ui.push` consumer derives from the logged `snapshot.taken@3` (and a
re-stamp from `vcs.head.moved@3`).

IPC methods (all go through `ipc-contract.ts` → `main.ts` →
`preload.ts` → `apps/desktop/src/api.ts`):

- `listSnapshots(streamId, limit?)` — snapshot rows newest-first,
  baseline excluded, each with `label`/`label_kind`.
- `listFileSnapshotsForPath(path)` (RPC `list_file_snapshots { path }`)
  — every captured row of one file, newest first.
- Restoring a captured file is the `oxplow.snapshot.restore_file { file_snapshot }`
  command (P8.A9; destructive, so a person confirms and an agent's run is
  a proposal) — it writes the row's bytes back into its stream's worktree
  (`oxplow_app::snapshot_files::SnapshotFiles`, shared with the reads). Ids are honest
  (P2.9): a `snapshot_id` is a whole capture, a `file_snapshot_id` one
  captured file row. The old `get_snapshot_summary` /
  `get_snapshot_pair_diff` RPCs had no caller and are gone; diffs go
  through the `diff` RPC (`Trees`, `.context/vcs.md`).

UI subscribe helper: `subscribeSnapshotEvents(streamId, fn)` filters
`file-snapshot.created` by stream and unpacks the payload.

## Background tasks (long-running op progress)

`BackgroundTaskStore` (`crates/oxplow-app/src/background_task.rs`) is
an in-memory store. It surfaces "what
is the runtime doing right now" rows in the bottom-bar
`BackgroundTaskIndicator` (`apps/desktop/src/components/`). No SQLite, no
migration, lost on restart. Done/failed rows linger for a 4s grace
window so the UI can flash a checkmark before evicting.

Producers call `start({ kind, label, detail?, progress? })` to register
a row, optionally `update(id, patch)` for progress ticks, then
`complete(id)` or `fail(id, message)`. `progress` is `0..1` for
determinate work or `null` for indeterminate (animated stripes in the
UI). Active producers:

- **VCS pull/push/fetch/merge/rebase/cherry-pick/revert** — the
  desktop's `runAsBackgroundTask` (`api.ts`) opens a row, runs the
  `vcs.*` / `git.*` command, and completes the row with its `OpOutcome`
  (or fails it with the refusal). Indeterminate.
- **Code-quality scans** — `runtime.runCodeQualityScan` opens a row in
  parallel with the existing `code-quality.scanned` event flow. The
  scan-status strip in CodeQualityPanel keeps its panel-local spinner;
  the bottom-bar row is the global indicator. Indeterminate.
- **LSP cold start** — `LspSessionManager` (`crates/oxplow-app/src/lsp_sessions.rs` over `crates/oxplow-lsp/src/proxy.rs`) takes
  optional `onInitializeStart` / `onInitializeEnd` hooks. The runtime
  wires them to `start`/`complete`. Indeterminate.
- **LSP install** — `crates/oxplow-app/src/lsp_installer.rs` wraps
  `crates/oxplow-lsp-installer/` (Mason-registry-backed). The
  `oxplow.lsp.install_server` command (P8.A9, `Confirm::Always`) downloads a release asset, drops it under `<state>/lsp/<name>/`,
  and registers the binary with `LspSessionManager`'s
  `InstalledServers` overlay. Manifest at `<state>/lsp/installed.json`
  replays into the session manager on boot. `oxplow.lsp.remove_server`
  reverses all of that. Both emit `LspServersChanged` on the oxplow
  event bus so the renderer refetches `list_lsp_servers`. The shared
  session surface (`lsp_request` / `lsp_notify` / `list_lsp_servers` /
  `respond_lsp_apply_edit`) is documented in
  `.context/lsp.md`.
- **Notes wiki resync** — `NotesWatcher.start` (`crates/oxplow-fs-watch/src/lib.rs`)
  takes `onScanStart` / `onScanProgress` / `onScanEnd` callbacks. The
  runtime registers a row only when `total >= 5` (smaller dirs aren't
  worth a flash). Determinate.

IPC: one method `listBackgroundTasks()` returns the snapshot, as the
generated `BackgroundTask` (snake_case: `started_at`, `ended_at`, and
the producer's result JSON-encoded as `result_json`, which
`taskResult(task)` parses — P11; there is no adapter). Renderer
subscribes via `subscribeBackgroundTaskEvents(onChange)` (filters
`background-task.changed` events) and refetches. The renderer never
writes — only the runtime starts/updates tasks. Cancellation is not
supported (v1).

`get(id)` falls back to a longer-retention **snapshot map** when the
live row has been evicted. The snapshot is captured on
`complete()`/`fail()` and retained for `SNAPSHOT_RETENTION_MS` (5 min,
LRU-capped) so the renderer's `awaitBackgroundTask` can still read the
final `result_json` / `error` even if the 4s grace window expired between
the "ended" event and the IPC re-fetch. Without this, fast git ops
that succeed silently could surface a blank op error on the Alerts page (no stderr,
no stdout, no exitCode) — `opErrorOf` (`git-op.ts`) flags a failure
whose `OpOutcome` carries neither a log nor conflicts as
`blankFailure`, which flows into `OpError` and its detail on the Alerts page.

Adding a new producer: don't widen the union — extend
`BackgroundTaskKind` and pick the most relevant existing kind, or add
one in `background-task-store.ts` plus a label entry in
`BackgroundTaskIndicator.tsx` (`KIND_LABEL`). Wire `start`/`complete`
or `fail` in the new spot; events publish automatically.

## Work panel in_progress bucket is task-only

The Work panel's in_progress bucket is driven purely by `task`
rows (`state = 'in_progress'`, assigned to the selected thread), each
with its latest request's state as its activity. There are no
synthesized turn rows, no live-prompt overlay, and no IPC for
listing open turns — `listAgentTurns`, `listOpenTurns`,
`listRecentInactiveTurns`, `archiveAgentTurn`, and
`subscribeTurnEvents` no longer exist, and there is no
`TurnChangedEvent`. If you need a "what is the agent doing right
now" signal, use the `task` rows themselves plus
`agentStatusChanged` (per agent session — it names the session; the
renderer rolls a thread's sessions up, agent-model.md "Agent status") for
the colored-dot working/waiting/idle state.

## Integers at the IPC boundary

The TypeScript exporter (specta-typescript 0.0.12) refuses a bare `i64`,
`u64` or `usize` anywhere it reaches: JSON past 2^53 loses precision. Ours
are row ids, counts, sizes and timestamps, far inside that. How each
reaches the frontend as `number`:

- **A struct field** (a row's `id`, a count): `#[specta(type =
  oxplow_domain::JsNumber)]` — `Option<oxplow_domain::JsNumber>` for an
  option, `BTreeMap<String, oxplow_domain::JsNumber>` for a map. Not `f64`:
  that exports as `number | null` (JSON's `NaN`). A new `i64` field in an
  exported type fails `export_ts_bindings` until it has one; the error
  names the field.
- **A command's argument or result** (the command table in `oxplow-rpc`):
  no attribute reaches it, so it has a type. The entity ids in `ids.rs`
  travel as `"thr1"` strings; the plain-number rows have their own
  newtypes in `row_ids.rs` (`SnapshotId`, `FileSnapshotId`, `CommandRunId`,
  `ProposalId`, `DeadLetterId`, `AiCallId`, `ByteSize`), serialized as the
  number. A limit or small count is `u32`.

## Thread and stream order

- Threads list by `sort_index`, then `created_at`; the index is the stable
  ordering key, not something a person sets (there is no drag-to-reorder
  and no reorder command).
- Streams have no order of their own: they list primary first, then by
  `created_at`.

## Generic usage tracking

`UsageStore` (`crates/oxplow-db/src/analytics_stores.rs`) records `(kind, key,
event)` rows with optional `stream_id` and a 30s coalesce window. The
runtime exposes one writer over IPC; the rows are read through `v_usage_event`:

- `recordUsage({ kind, key, event?, streamId?, threadId? })`

The bus event is `usage.recorded` with `{ kind, key, streamId, threadId }`.

Active write hookpoints (both in `apps/desktop/src/window/useWindowOpeners.ts`,
both pass `streamId` and the active `threadId` so per-stream and per-thread
queries both work):

- `editor-file` → `handleOpenFile`
- `knowledge` → `handleOpenKnowledge`

No UI reads these rows yet.

When wiring a new kind, record the visit at the moment the user
*opens* the target — not on hover or focus — because the 30s coalesce
relies on `occurred_at` being a real "user intent to read this"
signal.

## `PageVisitStore` — page navigation event log

Distinct from `UsageStore` (which is a generic kind/key tracker with
coalescing). `PageVisitStore` records a visit each time the window's active page
changes (the visit effect in `App.tsx`) as a fresh event with the full `TabRef` (kind + id + payload + label).
Append-only, no coalescing — analytics queries collapse as needed.

IPC:

- `recordPageVisit(input)` — called from the window's visit effect for every
  ref except `agent`/`new-stream`/`new-task`. The label is
  resolved from richer context first (task title) and falls back
  to `deriveDefaultLabel(ref)` from
  `apps/desktop/src/components/RailHud/history.ts`.
- `listRecentPageVisits({threadId,limit,dedupeByRef,excludeKinds})`
  — newest-first; with `dedupeByRef` collapses to one row per
  `ref_id`. Drives the rail's History section.
- `topVisitedPages({threadId,sinceT,limit,excludeKinds})` — count
  rollup with the latest payload+label per ref. Drives the rail's
  "Most visited" toggle and the Visits dashboard.
- `countPageVisitsByDay({refId,threadId,sinceT,untilT})` — daily
  bucketed counts for behavior-over-time charts.
- `forgetPage(refKind, refId)` — wipes every visit row for a page
  reference and emits `page-visit.changed`. Used when a page is
  deleted (real persistent or virtual, e.g. an op-error entry being
  dismissed/cleared) so it disappears from rail history. Generic — not
  tied to any one page kind.

Subscribe via `subscribePageVisitEvents(fn)`; bus event is
`page-visit.changed` with `{ refId, refKind, threadId }`. The same
event fires on `forget`, with `threadId: null` (the row spans threads).

## Code quality scans

`CodeQualityStore` (`crates/oxplow-db/src/analytics_stores.rs`) is
another straightforward 7-layer instance, plus a `crates/oxplow-app/src/`
module (the first user) that wraps the external CLIs. The runtime
method `runCodeQualityScan` shows the canonical pattern for "store
+ subprocess + git-diff scoping":

1. `store.startScan(...)` → `code-quality.scanned` event with
   `status: "running"` fires immediately so the UI can show a
   spinner before the subprocess settles.
2. Resolve the stream's worktree, optionally call
   `listBranchChanges(worktree, baseRef)` for `scope: "diff"` and
   pass the changed-files list into the subprocess function.
3. `runLizard` / `runJscpd` return *normalized* findings
   (`{ path, startLine, endLine, kind, metricValue, extra }`); the
   runtime never sees tool-specific shapes.
4. On success, `store.completeScan(scanId, findings)` inserts
   findings, flips status, and prunes old scans for the same
   `(stream, tool, scope)` triple — all in one transaction.
5. On `CodeQualityToolMissingError` (ENOENT), `failScan` records a
   user-friendly "tool not installed" message that the UI surfaces
   in its scan-status strip.

When adding a third CLI tool, you only touch the subprocess module
(new `runFoo` + parser) and the `CodeQualityTool` union — the
store, runtime, IPC, and UI are tool-agnostic.

## Collection observations

The collection subsystem (`.context/collection.md`) follows the same
7-layer shape with a couple of slice patterns worth calling out:

- **Stored once, read as a dataset.** The `request_analysis` asset computes
  each request's observations and stores them (`v_request_observation`); the
  panel and an agent's `oxplow_query_sql` read the dataset
  (`SqliteRequestAnalysisStore`). Mutations are the
  `oxplow.test.record_run` command and `oxplow.collector.sync` on a report collector
  (agents run them; P8.A8) since the UI never writes observations. A view of them re-runs on
  `DatasetsChanged` (P8.A2: the bespoke observations-changed event had no
  listener and is gone).
- **The engine lives in `oxplow-app`, not a store.** `CollectionService`
  (`crates/oxplow-app/src/collection.rs`) owns the orchestration
  (request resolution, coverage parse via `oxplow-coverage`, changed-line
  diff, freshness pin) and is called from both the MCP tools and the
  control-plane PostToolUse hook; the analysis store
  (`SqliteRequestAnalysisStore`) stays a thin typed read/write surface.

## Agent nudges

The persisted record of what `CollectionService` raises from the
PostToolUse hook: the missing-report notice (`report-less-run`), which goes
to the person in Alerts, and post-tool-use advisories, which go to the agent. A standard 7-layer instance backed by
`SqliteAgentNudgeStore` (`crates/oxplow-db/src/agent_nudge_store.rs`;
schema in [data-model.md](./data-model.md), migration `V33`).

- **IPC** (UI-only — the agent never reads nudges back):
  `list_nudges_for_thread(threadId)`. Per-request nudges are read through
  `v_agent_nudge`. The IPC is registered in the
  `rpc_dispatch!` registry and the surface-parity manifest as `ui()`.
  There are no write IPCs — nudges are written exclusively by the service
  inside `on_shell_run`, best-effort (a persistence error is logged,
  never fails the hook).
- **Change**: a view of `v_agent_nudge` re-runs on `DatasetsChanged` when a
  record commits (P8.A2: the bespoke `AgentNudgesChanged` had no listener
  and is gone). Persistence happens AFTER the existing one-shot dedup
  gates, so a deduped nudge is never stored.

## Multi-owner stores: the `page_ref` slice pattern

Most stores have a single writer per row. The unified
cross-page-reference graph (`page_ref` table; see
[data-model.md](./data-model.md)) is the exception: a single
one `source_uri` like a task's accumulates
rows from different owners (the item's body, link and comment slices,
restated from the task model),
each owning a slice keyed by `ref_type`.

The pattern that lets writers co-own a source without trampling
each other:

1. **Pure projections** (`crates/oxplow-db/src/page_ref_projections.rs`)
   turn each writer's domain rows into `Vec<PageRefEdge>`. Each
   helper also exposes a small list of the `ref_type`s it owns
   (`task_body_ref_types()`, `task_comment_ref_types()`,
   the `task_link:` prefix).
2. **Slice-replace** at the store
   (`SqlitePageRefStore::replace_source_for_ref_types`) takes
   `(source, ref_types, edges)` and atomically
   `DELETE`s only rows matching the source AND one of the
   ref_types, then inserts the new edges. Other slices for the
   same source survive untouched.
3. **Built-in projection** at each writer store. Each owning
   `Sqlite*Store` constructs its own `SqlitePageRefStore` over the
   same `Database` in `new()` (the field is NOT optional), and the
   relevant write methods (upsert, record_file, link create/delete)
   call the slice helper after the primary write. There is no way to
   construct a store that silently skips graph mirroring — tests get
   the projection for free, and the boot restate
   (`page_ref_backfill.rs`) is the repair path: it re-projects every
   SQLite-sourced slice, so a migration that resets `page_ref` (V92)
   or a writer's drift is undone at the next start after a migration or
   under a new build (it doesn't rerun when neither changed).
4. **Event-driven projection** where the write logs an event. A
   write of a shared-model row (a task, a knowledge page) logs the
   model's change event, and the model's edge projection restates the
   row's body, link and comment slices (`.context/models.md`) when the pump
   delivers it,
   checkpointed and dead-lettered, so a crash between commit and
   projection can't leave the graph stale. As writes gain events this
   replaces (3) for them; see [data-model.md](./data-model.md)
   "event_log" — its consumer table lists every reaction to the log
   (agent activity, collection, tokens and search run there since P3).

When a single writer owns the WHOLE source (oxwiki sync, findings
write, commit indexer), use the simpler `replace_source` instead.

To add a new source kind to the graph: add a projection helper, a
ref-type-list helper, construct the page-ref mirror inside the owning
store's `new()`, and call the slice or full replace from its write
methods.
For body-text sources that should pick up the same wikilink rules
knowledge pages and tasks use, route through
`oxplow_domain::uri::extract` rather than re-implementing the
parser.

## Exception: the shell surface

Not every command follows the 7-layer flow. The shell surface — the
commands in `crates/oxplow-tauri-ipc/src/commands/launch.rs`,
`menu.rs` and `webview.rs`, listed in
`oxplow_tauri_ipc::SHELL_ONLY_COMMANDS` — depends on **neither** a
SQLite store **nor** `AppState` (`Services`). It runs in the shell
process, which has no project state at all; these are what happens
*before* there is a backend, or what only the OS can do (windows,
native menus, the clipboard).

They read shell-managed state instead: `RecentProjectsState`
(`Arc<oxplow_config::RecentProjects>`, a global JSON file) and
`ShellWindows` (open windows + their daemons + the session set).
`open_project` starts a daemon and creates a window rather than
mutating a store.

When you add one, put it on this no-`Services` footing **and add it to
`SHELL_ONLY_COMMANDS`** — otherwise the renderer's transport routes it
to the window's daemon, which doesn't serve it. Everything else uses
the flow above.

## Search index (read dataset + indexer)

The `search` command/tool is a read over `SqliteSearchStore`
(`crates/oxplow-db/src/search_store.rs`) — one index for every kind, not a
per-domain store. It is **fed**, not written by its callers.

- **One entry, two indexes.** `search_entry` holds an entry's identity
  (resource, URI with its view, stream, version). `search_fts(title, body)`
  holds its words (BM25, porter stemming, prefix index). `search_name(name)`
  is a trigram index of what a person types for it: a file's name, a page's
  title, a command's label. Trigrams find a word *inside* a name (`View` in
  `MarkdownView.tsx`).
- **One ranking, in the backend.** `search` finds candidates in both
  indexes and ranks every candidate on one scale
  (`crates/oxplow-db/src/search_rank.rs`). The tiers are: exact name, title
  or id; the name starts with the query; each word starts a word of the
  name (camelCase humps count, and a word may run on: `openoverlay`); each
  word is inside the name (3 characters or more); each word starts a word
  of the title (a file's folders); body only (BM25). Inside a tier the
  shorter name comes first. There is no subsequence matching. Each hit
  carries its `tier`. The launcher and the agent's `oxplow_search` get the
  same order; the launcher only draws it.
- **One write contract: restate.** Every kind is restated to the entries
  it has now (`restate_kind_tx`, or `plan_restate_tx` + `apply_restate_tx`),
  and only what differs is written. A kind from a dataset
  (`v_search_<kind>`; tasks, knowledge, pages and their switch sections,
  commands, threads, …) is restated whole by its asset (`kind_search.rs`)
  when a table behind its dataset commits. A feed view may give a `name`
  column (NULL: no name, as for a command with no label, which then ranks
  only by its title and body); else the entry is named by its title. The
  name index serves every query word, so a 1–2 character query still
  finds the names it starts, prefix matches first. **Files** come from
  snapshot blobs, so the `search.index` pump consumer (`indexer.rs`)
  restates **one stream's files to its working tree** (the walk `v_file`
  lists, through the stream's filter) on each `snapshot.taken`, and once
  per stream at boot. Every file is an entry, found by its name. Its body
  comes from the stream's snapshot tree, when that holds the file (a
  worktree stream's holds only what it touched), the content policy keeps
  bytes and the file is not too large, binary or minified. Each file is
  versioned by its blob (or as name-only), so only changed files are read;
  blobs are read off the async workers, and each write chunk plans again
  in its own transaction. An archived stream is skipped.
- **Kinds.** A search keeps every kind, or `only` some (`resources`), and
  leaves out the `except` ones (`exclude_resources`): the launcher asks
  for each of its groups apart (`KindFilter`). How many hits a search can
  rank is capped by its candidates (500 by text, 1000 by name), so "all"
  results are at most about that many.
- **Scope.** Only files belong to a stream. A search for a stream returns
  that stream's files and every other entry (tasks, knowledge, threads,
  pages, commands), whatever stream it is in. Archiving a stream
  restates its files to none (`purge_stream_files`).

Nothing reaches the index on the in-memory bus. See
[resources.md](./resources.md) "Where URIs are stored" (the search index). One operation on
both doors: the IPC `search` runs the agent's `oxplow.search.find` as the
person ("A read on both front doors").

## Related

- [data-model.md](./data-model.md) — the actual schemas, including
  the `page_ref` graph and its column conventions; plus the global
  `recent-projects.json` state and each project's `<state>/instance.lock`.
- [agent-model.md](./agent-model.md) — how the agent calls into MCP
  tools that wrap these stores; the page-ref graph is read with
  `oxplow_query_sql` over `v_page_ref`.

## Component query version

`run_component_query` requires the loaded bundle `version`, alongside the page id,
parameters and stream. The renderer captures it when loading the frame
and forwards it over local/remote RPC. The host resolves the immutable bundle
and uses its asset allowlist; missing/foreign versions require a reload. New
manifest assets cannot widen an old running frame's query authority.

## Page definitions

`report_tabs` includes all page-run ids held by its window (tabs, hidden
history bodies, panels and inline markdown). Reports are sent in order through
a coalescing single-flight reporter. The daemon removes omitted runs only
after that window has reported them once: an older roster sent before a new
open's response cannot prematurely close it. A minute maintenance tick drops
runs of windows whose reports expired, with the first-report grace for new opens.
Never-acknowledged runs expire after that grace even if their window is alive
(an open reply may have been lost).
The event socket independently owns a generation-fenced window guard, releasing
its runs immediately on disconnect. Explicit `close_page` still releases one run.

`fetch_page_runs` returns a map of run IDs to `{ run, seq }`, captured together
under the run-store lock. The triggering notice is only a lower bound on a fetch's
version; clients compare the returned sequence to reject older HTTP responses.
Direct Refresh/parameter requests fence fetches at both start and completion;
interleaved replies reconcile through another versioned snapshot.

`page_spec { page }` is the window's read of the YAML it will visually edit.
It returns the page id, extension, slug, YAML and `writable`. A writable
page reads its current primary source, including undeployed edits; a
bundled page reads its running file and is read-only. Saving remains the
`oxplow.extension.write_page` command, not a filesystem RPC.

`open_page` returns `specYaml` for inline and ephemeral runs. The tab keeps
it in history; if a view's in-memory registry entry is gone after restart,
opening that view with the retained YAML uses the ordinary inline parser.
Without either a live view or retained YAML it returns an explicit error.

`oxplow.page.describe` is a read command over the page runner. Its input is
`uri` (the page's file: a file URI on `oxplow:extensions`, `oxplow:temp` or
the worktree), plus optional `text` (the worktree file as the caller has it),
`params` and `stream_id`. A running copy is the catalog's page; an older
deployment's file, a temp view and a worktree draft are parsed on their own
(a temp view through `parse_inline_page`: actions and command loaders make it
no view). A file that is no page, or invalid YAML, is a null result (zero
rows as a loader): never an error. Reading a description grants no acting
authority.

The result is the page as the runner parsed it, flat: its metadata (`file`,
`for`, `default`, `category`, `hidden`, `pinned`, `tool`, `refresh`,
`needs`, `label`, `description`, origin), `params` (each with
the value this run used), `loaders` (each with its kind and source, the
loaders it `uses`, the datasets it `reads`, and the rows it gave or its
error), `nodes` (parent, depth, page, source file, viz, loader kind and
source, `detail` — a switch's param, an embed's page, a slot's name —
`columns` as `key (Label)`, and `settings`: the rest of a viz's YAML,
its role block, `empty` and row styling),
`actions` (the page's and each viz node's, `on` saying where) and `answers`.
Foundation's `definition` page calls it once (its `definition` loader) and
expands those lists in SQL with `json_each`.
