# LSP subsystem

One shared, backend-owned LSP path. There is intentionally **no**
renderer-side language-server process management: the old raw
JSON-RPC bridge (`lsp_clients.rs`) was deleted because it never ran
the `initialize` handshake (servers rejected everything) and it
spawned a second server process per language. Don't reintroduce it.

## Ownership: `LspSessionManager` (`crates/oxplow-app/src/lsp_sessions.rs`)

One `LspProxy` (`crates/oxplow-lsp/src/proxy.rs` — spawn + JSON-RPC
framing/correlation only) per `(stream_id, language)`, spawned lazily
on first use and shared by the editor RPCs and the MCP tools. The
manager owns:

- **initialize** with real client capabilities (`client_capabilities()`
  — sync/diagnostics/hover/definition/references/completion/rename/
  codeAction/documentSymbol). Keep it in step with what the Monaco
  providers actually implement. `snippetSupport` is `true`: the
  completion mapping (`lsp-monaco-mapping.ts`) sets Monaco's
  `InsertAsSnippet` rule on items with `insertTextFormat: 2` — the two
  snippet syntaxes are the same TextMate dialect. The server's
  capabilities are stored on the session (`list_servers` exposes
  `completion_trigger_characters` from them).
- **Event pump** per session: server *notifications* re-emit as
  `LspSessionEvent::ServerNotification` on a manager broadcast
  (`subscribe()`); server→client *requests* are auto-answered
  (`workspace/configuration` → nulls, everything else → `null`) via
  `LspProxy::respond`. Without those answers rust-analyzer/gopls
  stall their own pipelines — this must stay in lockstep with the
  declared capabilities.
- **`workspace/applyEdit` is honored**, not auto-answered: the pump
  forwards it as `LspSessionEvent::ApplyEditRequest` (token + label +
  edit), the renderer applies it and answers via the
  `respond_lsp_apply_edit` RPC, and `respond_apply_edit` relays the
  verdict to the server. A timeout fallback (`APPLY_EDIT_TIMEOUT`,
  15s; immediate when the broadcast has no subscribers — headless
  MCP-only runs) answers `{applied:false}` so the server never stalls;
  late renderer answers are no-ops.
- **Document mirror**: `notify_session` intercepts
  `didOpen`/`didChange`/`didClose` (full-text sync) so a crashed or
  restarted server is respawned with every open buffer replayed as
  `didOpen`. Crash detection: pump sees `Closed`, removes the session
  (generation-checked so intentional restarts don't double-report) and
  emits `SessionStatus crashed`; the next request respawns.
  The server starts first, then the mirror is updated, then the call is
  forwarded: a spawn replays the mirror as it was, so a file is never
  opened twice and versions only rise. A change or close for a file the
  server was never sent is dropped; an open of a file already open goes
  out as a full-text change.
- **One start per key, backoff.** A per-`(stream, language)` lock is held
  while a server starts: a second caller finds the first's server, and
  `drop_for_stream` / `shutdown_all` wait for a start in flight, so none
  outlives its stream. A server that dies at start or soon after is retried
  at once the first time, then after 1 s, 2 s, 4 s … (cap 60 s); `ensure`
  returns `BackingOff` meanwhile. A server up for 60 s starts the count
  afresh, and a person's restart skips it. `restart` kills a server that
  ignores `shutdown`/`exit` after 1 s. A request fails when the server's pipe
  closes or after 60 s; `initialize` gets 30 s, then the start fails and
  backs off. Ending a stream's servers (any archive or delete of a stream, through `StreamService::on_ended` →
  `drop_for_stream`; the daemon's exit → `shutdown_all`) kills a server still starting too, and
  never waits for a start. An open of a file already open is a change one
  version above the server's.
- **Ending servers**: a stream's delete (`drop_for_stream`) and the
  daemon's exit (`shutdown_all`, from `Services::shutdown`, whose
  `process::exit` runs no destructors) remove the sessions and **kill**
  each server (`LspProxy::kill`): a request in flight holds the proxy, so
  dropping the session alone would leave it running. A server runs in its
  own process group and the kill signals the group (Unix), so what a
  wrapper started (a shell, `npx`) dies with it; a request waiting then
  fails at once, even while a child keeps the output open. No orderly LSP
  `shutdown`; the session is removed first, so the pump reports no crash.
- **Config resolution**: the setting `oxplow.lsp.servers` (`.oxplow/project.yaml`, settings.md) first, then the
  Mason-installed registry (`InstalledServers`, carries package
  name/version). `NoConfig { language, suggestion }` errors are
  self-describing — they embed the Mason package the language's
  declaration suggests (`lsp: { package }` in its pack,
  `LspSessionManager::no_config`) and both fix paths (the
  `oxplow.lsp.install_server` command / yaml entry). The desktop's
  `apps/desktop/src/lspSuggestions.ts` reads the same suggestion from
  `v_language.lsp_package` (by the language's id, alias or LSP id), and
  Settings → Extensions' suggested servers list reads it there too: no
  hand-made mirror is left.

> **LSP id ↔ language.** The session `language` here is a free string
> (`languageId`). The bridge to the declared languages
> (`.context/language-support.md`) is `Languages::by_lsp_id(id)`: a
> language's declared `lsp_ids` (`typescriptreact` is TSX's), then its id
> and aliases. A language with no grammar (Lua, YAML: their packs
> `oxplow-lua`, `oxplow-yaml` declare them) has no analysis. Use it whenever an LSP buffer needs tree-sitter
> analysis — don't re-derive the mapping.

## Installer (`crates/oxplow-app/src/lsp_installer.rs`)

Wraps `crates/oxplow-lsp-installer/` (mason-org/mason-registry;
github-release sources only). Installs land in `<state>/lsp/<name>/`,
manifest at `<state>/lsp/installed.json` replays into the session
manager on boot. The manifest is written beside and renamed over; an install extracts to a staging folder and swaps in on success; a package name must be one folder name. `remove()` reverses install (dir + manifest +
registrations). Install/remove emit `OxplowEvent::LspServersChanged`.

## Surface

- **RPCs** (`crates/oxplow-rpc/src/commands/lsp.rs`): `lsp_request`,
  `lsp_notify` (LSP payloads cross as **JSON strings** — specta emits a
  broken `Value` reference into bindings.ts otherwise), `list_lsp_servers`,
  `list_installed_lsp_packages`, `respond_lsp_apply_edit`. Installing,
  removing and restarting a server are the `oxplow.lsp.install_server` /
  `oxplow.lsp.remove_server` / `oxplow.lsp.restart_server` commands (`commands/lsp.rs`,
  P8.A9: `External`, `Confirm::Always` — a person's call; each pushes
  `LspServersChanged`).
- **Events**: `lsp:event` carries `LspSessionEvent` (camelCase, tagged
  `kind`). Forwarded by the Tauri shell (`spawn_lsp_event_bridge`) and
  the daemon's `/events` WS (`lsp` frame). The renderer demux lives in
  `apps/desktop/src/lsp.ts` (`handleLspSessionEvent`), keyed by
  `(streamId, language)`.
- **Renderer**: `LspClient` facade + `lsp-servers-store.ts`
  (`hasLspServer` gating) + `lsp-document-sync.ts` (didChange versions
  + debounce). Workspace edits apply through
  `lsp-workspace-edit.ts`: open Monaco models via `pushEditOperations`
  (lands in the draft, undo intact), non-open files via
  `readFile`/`writeWorkspaceFile` read-modify-write (lands on disk);
  file create/rename/delete ops are still skipped + surfaced.
  `registerLspApplyEditHandler` in `lsp.ts` routes server-initiated
  applyEdits to the stream's LSP mirror (`editor/lspMirror.ts`, one per
  stream with open files; unclaimed requests answer `applied:false`). Editor wiring details:
  `.context/editor-and-monaco.md`.
- **Persisted diagnostics**: `lsp_diagnostics.rs` (spawned at boot)
  subscribes to the session broadcast and stores every
  `publishDiagnostics` in `lsp_diagnostic`, read as `v_diagnostic`
  (see `.context/semantic-layer.md`). Cleared at boot and per server on
  crash/stop (a restart says `Stopped` for the old server before the new
  one starts, so the clear never takes what the new one reports); a view of `v_diagnostic` re-runs on
  `DatasetsChanged`. Debounced per stream, it logs **`code.diagnostics.changed@2 { stream, path, counts }`** once
  per changed file with its counts after the burst (a crash logs the
  files it cleared, at zero, and so does the boot clear, `clear_at_boot`;) — the durable record, on the event log.
- **Code intelligence (P5.C5)**: `oxplow_domain::code_intel::CodeIntelligence`
  — `definition`, `references`, `hover`, `document_symbols`,
  `workspace_symbols`, `call_hierarchy`, `diagnostics`, `rename` — over
  typed values (`Position { stream, path, line, col }`, `Location`,
  `Symbol { name, kind, container, location }`, `Call`, `Diagnostic`,
  `WorkspaceEdit`), 1-based and workspace-relative.
  **`LspProvider`** (`crates/oxplow-app/src/code_intel.rs`,
  `Services.code_intel`) is the one place that builds `textDocument/*`
  requests and maps the LSP's variants (`Location` / `LocationLink`,
  `DocumentSymbol` trees / `SymbolInformation`, `MarkupContent` /
  `MarkedString`, 0-based positions, URIs) to them. A file's language is
  the configured server whose `extensions` cover it — an installed
  (Mason) server has none and covers its language's (`Languages::lsp_extensions`,
  read when files are matched, so a pack turned on later counts)
  (`LspSessionManager::language_for_path`); an uncovered file's error
  names the server to install (by the extension's language). Diagnostics
  are what the servers published (`lsp_diagnostic`), not a pull — and
  only a running server's: with none running for the file's language the
  answer is `CodeIntelError::NotRunning`, never `[]`, so an empty list
  always means clean. Every
  request is bounded by `MachineEnv.lsp_request_timeout` (30 s in the
  app, 2 s in tests): a server that never answers is a
  `CodeIntelError::Failed` naming the language and method, not a hung
  caller. `rename`
  returns the edits — from `documentChanges` when the server sends it,
  with its file creates / renames / deletes as `WorkspaceEdit.operations`
  in order, else from `changes` — and applies nothing itself.
  **`oxplow.code.rename { stream, uri, line, col, new_name }`**
  (`commands/code_rename.rs`, scope `files.write`, op `rename_symbol`)
  applies them: it asks the server, reads and edits every file first (an
  edit that doesn't fit changes nothing; columns are UTF-16 units, as
  the servers count them), writes them through `WorkspaceFiles`, logs
  `file.saved` per file, then does the file operations in order. Undo
  puts each file back (`oxplow.file.save`, a sequence for several); an
  edit with file operations has no undo. A
  `Symbol` carries `location` (its name: `selectionRange`, what to jump
  to) and `extent` (the whole symbol: `range`). Subscribing to diagnostics is
  the event log's `code.diagnostics.changed`.
- **MCP**: `oxplow_code_definition`, `oxplow_code_references`, `oxplow_code_hover`,
  `oxplow_code_symbols`, `oxplow_code_workspace_symbols`, `oxplow_code_call_hierarchy`
  — thin calls into `Services.code_intel`, taking
  `{ stream_id, path, line, col }` (1-based) and answering typed JSON.
  They replaced the seven `lsp_*` tools that each built raw LSP requests.
  `v_lsp_server` (a live dataset) lists the servers; installing is the
  `oxplow.lsp.install_server` command. The
  symbol tools work for **any** configured LSP language, not just the
  tree-sitter set; the call hierarchy runs `prepareCallHierarchy` then
  incoming/outgoing calls on the first item. Each MCP tool is registered
  in the surface-parity manifest (`crates/oxplow-surface-parity/src/lib.rs`).
  `workspace.symbol` and `textDocument.callHierarchy` are declared in
  `client_capabilities()`; keep the declared set + the pump's auto-answers
  in lockstep.
- **Symbols index**: not from the servers. `v_symbol` is oxplow's own
  tree-sitter extraction (language-support.md "Symbols"); the servers stay
  for the live features: definition, references, hover, call hierarchy,
  document and workspace symbols (the editor outline and the MCP `code_*`
  tools). None of them read `v_symbol`.
- **Conformance**: `code_intel_conformance::suite(provider, probe)` —
  definition and references come back as 1-based locations, a hover says
  something, document symbols name known kinds and nest through real
  containers, the call hierarchy answers, a rename proposes edits carrying
  the name, a reported diagnostic reads back and a lost (crashed) provider
  takes its reports with it and then says it isn't running. The language servers pass it over the fake
  python server, the crash being a real `die`.
- **RPC**: `lsp_request` / `lsp_notify` stay for Monaco's LSP bridge (a real
  LSP client); nothing else in the UI reads the servers yet.

## Pages (P6.E3)

The desktop reads code intelligence from the datasets, as foundation
pages (`extensions/oxplow-foundation/pages/`, declared under `pages:`):

- **Problems** (the `problems` page) —
  the stream's `v_diagnostic` rows by file (files with errors first, then
  warnings), a `severity` choice param; a problem opens its file at its
  line. It re-reads when `v_diagnostic` changes.
- **Symbols** (the `symbols` page; params
  `path` and `filter`) — the tree-sitter index, not the servers: a `tree`
  of file → container → symbol (see language-support.md "Symbols"); a
  symbol opens its file at its line.

Both pages are in the launcher under Code. References and hover stay
live (the MCP `code_*` tools and the editor) — no dataset holds them.

## Testing

The python fake-server pattern is the way to test session behavior — a
real subprocess speaking framed JSON-RPC, no mocks. The shared one is
`crates/oxplow-app/src/lsp_fake.rs` (`lsp_fake::config(language,
extensions)`): initialize, the session pokes, `die`, `publish` (it
publishes what it's sent), and fixed answers to definition, references,
hover, document/workspace symbols, the call hierarchy and rename — what
`code_intel` tests against. The daemon has a WS
test asserting `LspSessionEvent` reaches the `lsp` frame
(`emit_event_for_tests` is the injection seam).
