# Remote daemon mode

Every project backend is an `oxplow-daemon`, including local ones — a
local project window is a client talking to a daemon on 127.0.0.1 (see
[architecture.md](./architecture.md)). "Remote mode" is therefore not a
separate mechanism, just the same client pointed at a daemon on another
machine (e.g. an EC2 dev box). Single-user by design; SSH is the auth
layer. User-facing setup lives in the user docs — this note is the
developer-facing mechanics.

## What each device has of its own

One daemon serves every device of the person (the Mac app, a paired
browser, a tablet), and each request names its caller ("Who is asking").
**Shared by every device:** streams, threads, agent sessions, terminals,
tasks, bookmarks, and a custom component's memory. **Each device's own:**
the stream it shows and the thread it shows in each stream
([data-model.md](./data-model.md) "device_view_state and thread_selection"),
its tabs of each thread (`tab_session`; [pages-and-tabs.md](./pages-and-tabs.md)
"Persistence"), its preferences and page memory (`ui_preference`, "Page
state"), its left-nav panel layout (`panel_layout`) and its page visits
(`page_visit.device_id`). A device has one window per project ("One window per
device"). The daemon knows which device was used last ("Last used"), whether
a window is still there ("Liveness"), and keeps the tabs an agent opens for a
device that is away ("An agent's tab on a device"). Agents read every
device's tabs ([pages-and-tabs.md](./pages-and-tabs.md) "What agents see of
the tabs").

## Pieces

The event socket says who it is in its query, beside its token: `device`,
`connection` (one id for the page load, in memory, `uiClientId.ts`, so a
reload is a new connection and a duplicated browser tab is never the one it
came from), and the device's `name` and `kind` (see "Who is asking"). Its
page-run ownership guard drops that connection's runs on disconnect;
a replacement socket takes a new generation, so late cleanup from the old socket
cannot release new runs. An open in flight is fenced against that generation.
Logs, tab reports, the client host and the socket use the same `uiClientId.ts` identity.

- **`crates/oxplow-rpc`** — transport-neutral command cores +
  `rpc_dispatch!` registry (`dispatch_as(name, camelCase JSON args,
  ctx, caller) -> JSON`). Single source of truth for the command set;
  both hosts call it. No `tauri` deps, ever — the daemon builds
  headless.
- **`crates/oxplow-daemon`** — headless binary. `--project <dir>`
  (or `OXPLOW_PROJECT_DIR`) + `--bind 127.0.0.1:7420`. Boots
  `Services::boot` → `oxplow_app::boot::run_boot_orchestration`
  (shared with the Tauri shell — recovery, ensure_primary, all
  watchers/indexers) → control-plane spawn (hooks/MCP for the agents
  on that box). Routes: `POST /ipc/:name` (its dispatch runs detached: a connection that closes doesn't cancel a command half-way) (tauri-specta result
  envelope — built by the shared `oxplow_rpc::ipc_envelope`, the single
  Rust owner of the `{status, data|error}` shape; the Tauri path reaches
  the byte-identical shape via the TS `typedError` wrapper + the same
  `IpcError`, so the two hosts can't diverge on error mapping),
  `GET /events` (WebSocket multiplexing
  `{channel:"oxplow"|"lsp"|"terminal", payload}` with the exact
  payload shapes the Tauri bridges emit; the `lsp` frame carries
  `LspSessionEvent` from `LspSessionManager` — see `.context/lsp.md`;
  every channel is subscribed
  before the upgrade is answered, so a client that writes once its socket
  opens never misses the event its write caused),
  `GET /health`. Same per-project instance lock as the shell.
  `/ipc` and `/events` require the UI token (see "Auth" below);
  `/health` doesn't. CORS stays permissive so the frontend can run in a
  plain browser (Playwright, a served `dist/`): a page can't obtain the
  token and no cookies are involved, so it exposes nothing.
- **`crates/oxplow-daemon-sim`** — the browser suite's daemon (P11,): the same `oxplow_daemon::run_main` (arguments, boot, server),
  with its secrets in memory (`MemorySecrets`) instead of the home's encrypted ones,
  so a headless CI runner needs none and a local run writes no test key
  into the person's. They go with the process. Dev-only: nothing that ships
  depends on it (`no_test_double_is_a_production_dependency`), and the
  shipped `oxplow-daemon` always passes `SealedSecrets` —
  `run_main` and `Services::boot(layout, secrets)` take the store, no flag skips it.
  Isolate its global config (`global.yaml` and `secrets.sqlite`) with `OXPLOW_HOME`.
- **Facade guard** — `@tauri-apps/*` may only be imported under
  `apps/desktop/src/tauri-bridge/`; everywhere else funnels native
  access through a bridge module (e.g. `nativeDialog.ts` wraps the OS
  folder picker). `tauri-bridge/no-tauri-imports.test.ts` fails `bun
  test` on any violation, so a native assumption can't leak past the
  switchable transport and break the browser path silently. (The repo
  has no ESLint; this source-scan guard delivers the invariant in the
  existing test step.)
- **`apps/desktop/src/tauri-bridge/transport.ts`** — the frontend
  switch. With no daemon base it delegates to `@tauri-apps/api`; with
  one it fetches `/ipc/:name` and demuxes the `/events` WS with backoff
  reconnect. The socket is two-way for one thing: the person's terminal
  input (`sendSocketFrame`, `{"channel":"terminal","uri","message"}`),
  so keystrokes reach the PTY in the order typed; the daemon reads each
  frame (`terminal_frame`) before the next. `.context/terminal.md` "Paste
  path and input ordering".

  **Two lanes, so a stream switch is never starved.** The webview holds six
  HTTP/1.1 connections to a daemon, and `/ipc` calls share them. A refetch
  storm can fill all six, so `invoke` sends each call through one of two
  first-in first-out lanes
  (`createLanes`): **bulk** (4 in flight) and **priority** (2 in flight,
  `PRIORITY_COMMANDS`: `switch_stream`, and the window's replies to the
  daemon's calls, `register_client_host`, `answer_client_call` and
  `run_command_for_call`: the daemon waits on a reply for 15 s and then
  takes the window as gone). The two add up to six, so a full
  bulk lane leaves the priority lane its connections; what waits in one
  never delays the other. Terminal output and input ride the `/events`
  WebSocket, not `/ipc`. Pinned by `request lanes` in
  `transport.test.ts`.

  Each `/events` socket tallies what it sends by `<channel>/<kind>` (the
  payload's `type`, `kind`, single key, or a terminal's `sessionId`) and
  logs `event socket: a heavy minute` with the largest eight when a minute
  passed 1 MB: a burst names its source in the daemon log.

  **Which daemon is a per-window question**. The shell injects
  `window.__OXPLOW__ = { base, kind, projectDir }` into every window it creates
  (`src-tauri/src/windows.rs`, `initialization_script` — built through
  `serde_json` so a URL can't break out of the literal), so two project
  windows in one shell process can drive two different daemons. It is the
  **one read path** (`resolveEndpoint`): the host injects the same into
  each page it serves, the Vite dev server from `VITE_OXPLOW_REMOTE` and
  `VITE_OXPLOW_REMOTE_TOKEN` (dev server only; a build never carries
  them), and the e2e harness with `addInitScript` in the top frame only. A
  remote daemon is a host on another machine (`.context/host.md`); there is
  no manual connect and nothing in storage says where a daemon is. Read once
  at module load — switching is a window reload.

  **Are the files on this machine?** `isRemote()` is true in every
  project window (the shell injects a loopback base), so it cannot say.
  The shell names the folder of a project it opened on this machine
  (`projectDir`), so `filesAreLocal()` (`filesLocalFrom`, `transport.ts`)
  is true for a shell window with a `projectDir`, and for the launcher; a
  page a host served, or a window on another machine's host, has none. Read
  once at load. Open In ▸ Reveal and Default App show only when it is true.

  **Routing is per command.** `invokeRoute(name, base, tauriAvailable)`
  sends shell commands (windowing, native menus, clipboard, project
  lifecycle — no daemon serves them) to Tauri IPC and everything else to
  this window's daemon. The table is
  `generated/shellCommands.ts`, emitted from
  `oxplow_tauri_ipc::SHELL_ONLY_COMMANDS` by the `export_ts_bindings`
  test and asserted by the surface-parity test, so the TS side can't
  drift from the Rust definition. With **no Tauri host at all** (a
  plain browser over a tunnel) a shell command has nowhere to go: the
  transport refuses it itself (`"none"`, a `NOT_FOUND` error), with no
  request — no daemon serves one. `shellAvailable` is the one
  check for a Tauri host every bridge uses, and the app doesn't ask for
  what only a shell has (the native menu, recent projects) without one.

  **Signing in to an external provider works the same with a remote daemon** (P10):
  the service sends the browser back to a loopback port on the person's
  machine, so the shell listens there (`listen_for_oauth_redirect`,
  `await_oauth_redirect`, `answer_oauth_redirect`, `stop_oauth_redirect` —
  shell commands) and
  the renderer hands each redirect to the daemon
  (`oxplow.provider.complete_sign_in`). The core never listens for one. A plain
  browser on a daemon has no shell, so its Sign in is off with the
  reason (`.context/providers.md` → "Credentials and sign-in").

  Every channel
  `listen()` accepts is declared in `channels.ts`'s `CHANNEL_ROUTING`
  registry with a routing class (`multiplexed` = daemon WS in remote /
  Tauri bus locally; `shellLocal` = Tauri bus only). `listen()`'s
  channel arg is the `ListenChannel` union of those keys, so a new
  channel can't be subscribed without being classified (compile error),
  and `listenRoute` switches on the class. Shell-local channels (e.g.
  `menu:command`) still use the Tauri bus in remote mode, but go inert
  (`listenRoute` → `"none"`) when no Tauri host exists — i.e. the
  frontend running in a plain browser for Playwright-driven testing or
  a served `dist/`. The backoff loop keeps the registered channel
  handlers across a drop, so it auto-re-subscribes
  on reconnect. Every open of the socket — the first connect included —
  fires the `onRemoteReconnect` handlers, so consumers re-hydrate the
  snapshot they hold and catch up on events missed while the socket was
  down or not yet open (a write made while the window loaded). `triggerRemoteResync()` fires the same handlers manually (used by
  the daemon health-probe recovery path in `App.tsx`). The backoff loop
  is the WS-transport half; the in-place store recovery it drives is the
  next bullet.
- **Auto-resync on reconnect.** Recovery re-hydrates the client stores
  in place — *no* manual full-page reload. The top-level loader
  (`loadInitialAppState` in `window/useWindowStreams.ts`: streams, the caller's
  stream and its threads, workspace context), the core-store
  subscriptions (`useBackendSubscriptions`: config, agent
  statuses) all register
  `onRemoteReconnect` handlers. The daemon health probe (App.tsx, 2s
  `/ipc/ping` poll) calls `triggerRemoteResync()` on recovery, so an
  HTTP-level recovery takes the same in-place resync path (a reload would
  drop unsaved editor drafts). To make a new surface live-again after a drop,
  register an `onRemoteReconnect` re-fetch alongside its event
  subscription.
- **No connect flow of its own.** A daemon on another machine is reached
  through its host: the launcher's "Other computers"
  (`launcher/RemoteHostsSection.tsx`, `.context/host.md` "The Mac app"), or
  a browser that pairs at the host's home. `Root.tsx` renders the full app
  shell for a window without a `kind` the shell or host assigned.
- **`components/RemoteConnectionBanner.tsx`** — fixed top strip in
  remote mode: red "reconnecting…" while the WS is down, and "Oxplow was
  quit on the computer that runs it" after a host's 4002. Once it recovers, state auto-resyncs (see above), so the
  banner shows only a brief, non-blocking "Connection restored — state
  resynced" confirmation that auto-dismisses (`RESTORED_AUTO_DISMISS_MS`)
  — no reload prompt. Agents on the daemon box run through the gap.
  (A genuine version/schema skew after a backend upgrade would still
  warrant a reload prompt; there's no skew detection yet, so nothing
  surfaces one today.) **A refused token is not a drop**: an
  `/ipc` 401 marks the transport refused (`isTokenRefused`), each call
  fails `UNAUTHORIZED` with what to do, the socket is closed and never
  retried, and the banner shows `remote-banner-refused` — "this window's
  token was refused… open the project again" — sticky, since no retry
  fixes it. On a page a host served, a refused token is the device's own
  and it pairs again instead (`.context/host.md` "Pairing"). The health probe counts a refusal as the daemon
  answering, so the "Backend daemon disconnected" overlay doesn't show;
  background reads fail through `readFailed` (logged), never uncaught.

## Lifecycle, logs and stalls

- **A daemon doesn't outlive its app.** The host keeps the daemon's
  stdin open, and the app keeps its own host's stdin open; end-of-file
  means the parent is gone (quit, crashed, killed) and the child stops
  (`stop_when_app_goes`; the host's `serve --for-app`). A headless host
  (`oxplow host serve`) has no parent: its daemons stop when it does.
- **Nothing the daemon started outlives it.** A stop (a signal, the
  lifeline) runs `Services::shutdown`, then `process::exit`, which runs no
  destructors, so each kind of child is ended explicitly first:
  - in the daemon's own group (LSP servers, harness CLIs asked for their
    models or sessions): LSP servers are killed in `shutdown`, and the
    daemon's last act, when it leads its group, is SIGTERM to that group,
    itself excepted (`daemon_supervisor::end_own_group`), so they end
    however it was stopped: the supervisor and the lifeline signal the
    group, `kill <pid>` or a test harness the daemon alone. A daemon in
    someone else's group (started by hand) signals nothing;
  - in groups of their own: providers (their orderly `shutdown`), every
    terminal and agent PTY (`TerminalSessionRegistry::close_all`: the
    PTY's whole group), and, after `shutdown`, any program group a
    cancelled job still owns (`external_process::stop_all`: collectors,
    extension builds, Starlark `exec` programs). One registry serves all
    of them: `oxplow_script::process_group` (`external_process`
    re-exports it), because `oxplow-script` sits below `oxplow-app`.
- **A second app defers.** `<state>/daemon.json` names the running
  daemon. Opening a project whose daemon is alive waits a few seconds
  (one whose app just quit is on its way out), then refuses: "already
  open in another Oxplow". It never kills it — a second launch used to
  take the first app's backend down that way (`live_daemon`).
  `oxplow --version` / `--help` print and exit rather than launch.
- **Logs.** The daemon logs to its app's stderr and to
  `<state>/logs/daemon.<date>.log` (daily, a week kept, written
  synchronously): a packaged app's stderr goes nowhere. Every exit says
  why — the server stopping, SIGTERM/SIGINT/SIGHUP, the app going, a
  panic (with its thread and backtrace).
- **Stalls.** A plain OS thread watches a heartbeat the runtime bumps
  every second (`diagnostics::spawn_watchdog`). 20 s of no progress —
  every worker busy or blocked — logs a warning and, on macOS, saves every
  thread's stack (`sample`) to `<state>/logs/stall-<unix secs>.txt` (the
  newest five kept); the recovery is logged too.

## Deployment model (v1)

Daemon binds loopback only; reach it with
`ssh -L 7420:127.0.0.1:7420 <host>`. No TLS. Multi-user is explicitly
out of scope.

Logging: the daemon logs to stderr at `info,rmcp=warn` unless `RUST_LOG`
says otherwise (`run.rs::run_main`). A line that repeats per event or per
connection is a bug to fix at its source, not noise to filter: in
% of an hour's log was two such bugs.

## Auth

Loopback is not a boundary: the agents the daemon runs, the sources it
sandboxes (localhost is allowed) and any web page the person visits can
all reach 127.0.0.1. So `/ipc` and `/events` require a per-launch **UI
token**; only the person's renderer holds it.

- **Minting:** the shell's `DaemonSupervisor` mints 256 random bits per
  daemon and hands them over on **stdin** (`--token-stdin`). Never argv,
  the environment or a file: all are readable by other processes of the
  user, the daemon's own agents included.
- **Lifeline:** after the token the shell keeps that stdin open
  for as long as it lives. End-of-file means the app is gone (quit,
  crashed, SIGKILLed), and the daemon stops with its agents
  (`daemon_supervisor::stop_when_app_goes`: SIGTERM to its group when it
  leads one, else just itself). Anything starting a daemon with
  `--token-stdin` must hold stdin open; closing it stops the daemon.
- **Hand-started daemon:** it mints its own and prints `ui token: …`.
- **Presenting it:** `Authorization: Bearer <token>` on `/ipc`, and
  `?token=` on the `/events` WebSocket (browsers can't set its headers).
  The comparison is constant-time.
- **Where the renderer gets it** (`transport.ts` `resolveEndpoint`): the
  window's `window.__OXPLOW__.token`, with its base.
- **Through the host** (`.context/host.md`): a browser loads
  `<host>/p/<project>/`, whose page states `window.__OXPLOW__ = { kind:
  "project", base: "<origin>/p/<project>", host: "<origin>", project, token:
  null }`. It uses the token it got at pairing (`oxplow.hostToken`). Its
  calls (`/ipc`, `/events`, `/components`) go to the host, which checks the
  caller's token, swaps in the daemon's and forwards with the prefix
  removed, so a client never holds a daemon token.
- **Headless dev:** run a headless host (DEV.md "Run headless"), or, for
  the renderer alone, the Vite dev server with `VITE_OXPLOW_REMOTE=…
  VITE_OXPLOW_REMOTE_TOKEN=…`.

**Ungated: `/health` and custom component bundles** (P6b.D3,
`oxplow-daemon/src/components.rs`). `GET
/components/v/{version}/{*path}` serves a custom component's bundle as
its host loaded it (`load_component`): a snapshot of the
bundle's files held in `Services::component_bundles`, keyed by its
version (a hash over the bundle's files and what it may query and run), so the frame runs exactly what
was hashed. The version is a path segment, so the bundle's relative URLs
stay in it; the bare folder URL redirects to the raw path plus `/`. It
can't take the token — a frame can't carry it — and needn't: it serves
an extension's own files, never project data (the frame reaches that
only through the host's bridged RPCs). It is mounted **outside the
permissive CORS layer**, so a web page can't read a bundle with `fetch`,
and it answers only a loopback `Host` (`127.0.0.1` or `localhost`,
optional port — `component_http::loopback_host`, shared with a test's harness and the host's own `Host` check; not `[::1]`, since the page's
`frame-src` can't name an IPv6 literal and a frame there would never load):
without that, DNS rebinding (a
page whose name flips to 127.0.0.1) would read bundles same-origin; the
CSP's bundle-folder source is built from that validated `Host`, or, behind the
host, from the `Oxplow-Public-Base` it sends with the daemon's token
(`.context/host.md` "Routing"). 404 for a
foreign `Host`, a version that isn't loaded, or anything but exactly one
of the snapshot's files (a map lookup). Every 200 has `Content-Type`
from a small table (`content_type_for`), `X-Content-Type-Options:
nosniff`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer` and
a CSP that sandboxes the document itself (`sandbox allow-scripts`, so
its origin is opaque however it is loaded, not only inside the host's
iframe) and lets it load only its own files — `default-src 'none'`,
scripts, styles, images and fonts from the bundle folder's URL only —
no `'self'`, which even in a sandboxed frame matches the daemon's whole
origin (the response URL's; checked in Chromium and WebKit) and would let
a frame load another bundle's files — `connect-src 'none'`, `form-action 'none'`,
`base-uri 'none'` (`bundle_csp`); `/component-lib/` is named as a
script source (the client library) and a style source (the kit's sheet,
P11). `style-src` keeps `'unsafe-inline'` for the bundle's own inline
styles — CSS there can fetch nothing from outside, every fetching
directive being bounded to the bundle; inline scripts stay refused. The
page bounds where a frame may go with `frame-src http://127.0.0.1:*
http://localhost:*` — every loopback name the daemon
serves a bundle to, since a browser builds its frames' URLs from the base
it reached the daemon by:
the main window's CSP (`tauri.conf.json`; with no `devCsp`, Tauri
applies the same `csp` in dev) and, for a plain browser, a one-directive
meta CSP in `index.html` (P11) — the component frame's bound test
keeps the two one value.

## Dispatch context

`dispatch_as(name, args, ctx, caller)` runs a command
(`crates/oxplow-rpc/src/lib.rs`); `dispatch(name, args, ctx)` is the same
with no caller. `RpcContext { services, plugin_runtime }` is one value shared
by every request (it derefs to `Services`). The `rpc_dispatch!` registry has
these sections: `svc { … }` and `gen { … }` cores receive `&Services` (nearly
every command), and `req { … }` cores receive `&RpcRequest { ctx, caller }`,
for commands that need who asks or the agent spawn's `plugin_runtime`
(`open_terminal_session`, `restart_terminal`). `req` rows carry their
return type, as `gen` rows do; the Tauri side generates their adapters too
(`oxplow-tauri-ipc/src/commands/generated.rs`), with no caller.
Both hosts populate `plugin_runtime` from their own control plane: the Tauri
wrapper from the managed `PluginRuntimeState`, the daemon in `main.rs` from
its `ControlPlane` handle. A host that passes `plugin_runtime: None` degrades
cleanly — plain shell terminals work, agent spawn returns INVALID.

## Who is asking

A request names its caller (`oxplow_domain::Caller`): the person's **device**
(`dev-<uuid>`: the Mac app, all its windows; or a paired browser on one host
address) and the **connection** (`con-<uuid>`: one page load of one project's
app, across its socket's reconnects). The client makes both ids;
`oxplow_domain::client` checks their shape before they reach a row or a log.

- `POST /ipc/:name` carries them as the `Oxplow-Device` and
  `Oxplow-Connection` headers, both or neither (`caller_from_headers`,
  `crates/oxplow-daemon/src/lib.rs`). Neither: no caller (a script with the
  token, a test). One alone, or an id of the wrong shape: refused as INVALID
  before any command runs.
- Until a host stands in front of the daemon, the daemon trusts them: the UI
  token already says the request is the person's. With the host, the host
  sets them from the device's own token.
- A request with no caller reads per-device state as its defaults and may
  not write it, with two exceptions: a component's memory is shared by every
  device (a request with no caller may write it), and a page visit with no
  caller is recorded as every device's and read by every device
  (`page_visit.rs`).
- A person's command run keeps the device it was asked from
  (`v_command_run.device_id`): the RPC commands that run as the person pass
  the caller into the run's context (`.context/commands.md` "Run and
  record").

The frontend makes the ids. `device.ts` (`getDevice()`, once per page load)
takes the Mac app's device from the shell's injected `window.__OXPLOW__.device`
(the shell makes it once and keeps it in `device.json` in the global config
dir, `oxplow_config::this_device`, named after the Mac; every project window
gets the same one),
or, in a browser, keeps a `dev-<uuid>` in `shellStorage` (`oxplow.device`);
`uiClientId.ts` makes the `con-<uuid>`. `tauri-bridge/transport.ts` adds both
headers to every HTTP invoke, and `eventsUrl` puts the device, its name and
kind, and the connection in the event socket's query (a browser cannot set
headers on a WebSocket). The daemon checks them as it checks the headers and
refuses a socket that names them wrongly; one with neither owns no page runs.
While a socket is open its device is in `Services::client_devices`
(`crates/oxplow-app/src/client_reports/devices.rs`, memory only), with the newest
name and kind it gave; it leaves when its connection's socket closes.

### Liveness

The daemon knows a page is still there (`Liveness` in
`crates/oxplow-daemon/src/lib.rs`): every 20 s it sends each event socket a
WebSocket ping (a browser answers it without script, so a throttled hidden
page stays alive) and a `{"channel":"beat"}` frame. A socket that answers no
ping for two intervals, or whose send does not finish within one, is closed:
its page runs, tab report and client-host registration go with it. The page
keeps a watchdog fed by every frame (`createWatchdog` in `transport.ts`,
`SOCKET_SILENCE_MS`): 50 s with nothing, and the page drops the socket at
once (`dropSocket`: its handlers go, it closes in the background) and
reconnects, without waiting for the close handshake, which a dead path never
finishes. A watchdog timer that runs late says the page was paused (macOS
pauses a window in the background), not that the socket went silent: its
timer and the frames that waited run when it wakes, the timer often first.
So a late timer waits `SOCKET_RESUME_GRACE_MS` (5 s) more for those frames
and drops the socket only if none comes; without that, coming back to the
window dropped a healthy socket and showed "Connection restored". The daemon also closes a socket whose window missed a call's answer
(a normal close, not 4001; `ClientDevices::close`): the window stops hosting,
and a live page reconnects and registers again, so one slow answer does not
end its hosting. A frozen page is then away, and the tabs agents open for it
wait. The 2-second `/ipc/ping` probe still drives the
daemon-down dialog and the resync after an HTTP-level outage.

Behind the host, the daemon's pings are answered by the host's side of the
tunnel, so the host pings the page itself (`CLIENT_BEAT`, 20 s) and closes a
socket that said nothing for two beats or took no ping within one.

### Last used

While the person uses a window (a press or a key, terminal input included),
it sends `{"channel":"used"}` on its event socket, at most once a second
(`window/useReportUse.ts`, in `WindowProviders`). The daemon keeps each
device's last use in memory (`ClientDevices::used`) and answers which
connected page load was used last (`ClientDevices::last_used`; before any use
is told, the newest connection): "last used in this project", where a call
that no device asked for goes. A person's run has a device and never goes
to another one: it goes to its own page load (or the newer one of its
device), and is refused `Unavailable` when that window hosts nothing yet. An agent reads the tabs of every device, the
one used last first (`.context/pages-and-tabs.md` "What agents see of the
tabs"): the tabs are the device's stored ones, so an away device lists them
too; the window's tab report holds only live facts (the shown thread, focus,
visibility, detail, runs).

### One window per device

A device keeps one page load per project: per-device state (its stream,
its thread, its tabs) has one window to follow. The first socket of a new
connection takes over its device, in the socket upgrade's callback (a failed
upgrade replaces nothing; `client_reports::SocketLease::open`):

- the connection it replaces is told: its socket closes with code 4001
  ("replaced", `devices::REPLACED_CLOSE_CODE`), and its tab report goes at
  once;
- it stops hosting the daemon's calls (`ClientHost::unregister`: a call
  waiting on it is answered at once); its page runs go when its socket
  closes;
- the daemon keeps each device's latest page load after its socket closes,
  so a page load that dropped is still replaced by a newer one and cannot
  take the device back; a daemon restart forgets this;
- a replaced connection is refused from then on: `/ipc` answers `REPLACED`
  (`IpcError::replaced`) and a new socket closes at once with 4001. A
  replaced id never comes back.

A tab asks before it takes the project over. The tab that holds the project
answers on a `BroadcastChannel` this browser's tabs share (`window/oneTab.ts`:
one per device and daemon), with how many files have unsaved edits; a
replaced tab doesn't answer. `window/TakeOverGate.tsx` (in `Root.tsx`) draws the
app, whose first socket takes over, only once nobody answered in 200 ms or the
person chose Use it here. A tab loaded again (Use it here, the browser's reload)
asks only when the other would lose unsaved edits. This is for the person: the
daemon takes over whoever connects, so a tab too slow to answer is replaced
with no question, and the Mac app never asks.

The page stops reconnecting on either (`transport.ts`: the `replaced`
connection state, `socketCloseMeaning`, `isReplacedError`) and shows "oxplow is
open in another tab" over everything (`components/ReplacedScreen.tsx`, in
`window/WindowProviders.tsx`). Use it here loads the page again: a new
connection, which takes the device back; the screen says which unsaved edits that
drops. A reconnect of the same page load is
the same connection and replaces nothing. The Mac app is one device, with one
window per project, so it never meets this. Two browsers, two profiles or two
addresses of the host are separate devices.

## An agent's tab on a device

An agent can open a page on a device it names: `oxplow_show_page` and
`oxplow_navigate` take an optional `client`, a device id (`dev-…`, as
`oxplow_list_tabs` shows `device`) or a connected device's name. Without it,
the window used last gets the call ("Last used").

- A connected device: the call goes to its page load
  (`ClientHost::call_on`). A name that two devices share, or that no
  connected device has, is refused (`Invalid`, `/client`). A device whose
  window is not open, or does not host the scope, is refused `Unavailable`,
  and the answer says so.
- A device named by id that is not connected, or connected with a window
  that hosts nothing yet (it is loading, or missed an answer), is away: the
  tab waits (`tab_queued`, `TabQueueStore`), and the tool answers
  `{ queued: true, device }`. Names are known only while a device is
  connected, so a name never queues. Only an agent on a thread can queue: the
  tab opens in that thread. Only a device this project knows can have a tab
  wait (a row in `device_view_state`, `thread_selection` or `tab_session`, or
  a connected one): any other id is `Invalid` on `/client`. The same page
  waits once (`UNIQUE (device_id, thread_id, uri)`), at most 50 wait for a
  device (the oldest goes), and a row older than 14 days is dropped.
- The device's window reads its queue (`list_queued_tabs`) when it starts to
  host the daemon's calls, after each reconnect, and when the daemon says a
  tab was queued for it just after it connected (`OxplowEvent::TabsQueued`,
  for the window's connection). A read returns the rows that can open (a
  closed thread's or an archived stream's go, as do old ones) and keeps them.
  The window opens each tab in its thread without focus, as an agent's open
  does, waits until the thread's tabs are stored (`save_tab_session`
  answered), then calls `forget_queued_tabs { ids }` (`window/useWindowHost.ts`).
  A page load that dies before that reads the rows again; opening a page
  that is open changes nothing.

## Known v1 gaps

- **Picking a different project** = restarting the daemon with a
  different `--project` (a daemon is project-scoped: the shell owns
  windows, daemons own projects). No remote directory browser.
- External-URL tabs and the native menu/clipboard stay local to the
  shell in both modes.

## Extension readiness at boot

Shared boot orchestration returns a result. The daemon starts its control plane
and serves requests only after the required bundled extension baseline commits.
A failed baseline stops startup with a fixed diagnostic; a rejected full
extension candidate retains the repairable baseline and exposes candidate
diagnostics through the extension listing. Later failures retain the last
coherent generation.

Daemon termination signals the job scheduler before provider shutdown/process
exit; `external_process::stop_all` then stops the program groups its
cancelled jobs still own. Dropping a worker propagates cancellation; expired durable leases are
recovered on restart without claiming the remote computation stopped.
