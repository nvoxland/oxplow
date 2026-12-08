# Architecture guidance: a comprehension + steering surface, not an IDE

## Goal

Oxplow is **explicitly not an IDE.** The agent does the typing, so the
app's center of gravity is **understanding the big picture and steering
the agent** — planning, reviewing, navigating, and comprehending the
system — not being an editing surface. The UI is a **web / Linear-style
shape** (rail HUD + pages; see `.context/pages-and-tabs.md`), optimized
for navigation and comprehension rather than keystroke-level code entry.

Code editing and viewing still exist and matter: **in the end the code
is the reality.** We keep Monaco + LSP (intellisense, go-to-def,
diagnostics) for drilling down and making manual changes when you need
to. But that editor is a **drill-down detail view, not the primary
surface** — it is reached *from* the comprehension/steering surface, it
does not define the app the way it defines an IDE.

Data collection, analysis, metrics and dimensions are central to this
goal. Built-in sources and developer/agent-authored collectors feed a
shared semantic layer. Datasets connect different sources; pages and
conversation describe what is happening and let the person drill down
to evidence and code. The product should make it practical to work at
that descriptive level rather than repeatedly reconstruct understanding
from individual files.

Agents make personal tools cheap to build. Extensions should let a
developer customize that understanding and connect data and functionality,
then share useful work with a team and eventually more broadly. Core
owns identity, provenance, permissions, approval, execution, lifecycle,
state and diagnostics; extensions supply their unique business value.
This is a design rule, not a claim that every shared service is complete.

Extension safety cannot rely on marketplace review or assume an agent's
own output is trusted. Use host-enforced, declared access and scoped
services, with useful controlled escape paths. See
[foundation-roadmap.md](./foundation-roadmap.md) for the unification work
and [extensions.md](./extensions.md) for today's contracts.

We still borrow **workflow concepts** and small building blocks from VS
Code (Monaco, codicons, decorations, the URI/model patterns) — we just
don't organize the product around an editor.

This note is the default guidance for future implementation decisions
unless a later design explicitly replaces it.

## No agent automation

Oxplow steers the agent; it never *drives* it. The agent does its own
typing and makes its own tool calls — **the only source of agent
terminal input is human keystrokes / paste via the UI.** oxplow must
never programmatically generate, inject, or auto-respond with agent
terminal input (automating the agent CLI would risk violating its
license/ToS). Steering happens through hook responses the agent's own
harness injects, not by oxplow synthesizing input. This is a hard
invariant, guarded by tests — the mechanics and the human-input
transport (`terminal_input`, frames on the daemon's socket) live in
[agent-model.md](./agent-model.md#no-synthesized-agent-terminal-input-no-automation).

### Scoped exceptions

Two features send model input. Neither breaks the rule's principle,
which is that oxplow steers and never drives a doing-agent.

- **AI functions** (built; [ai-providers.md](./ai-providers.md)): oxplow
  calls a model over its API to classify, score or summarize data for the
  semantic layer — the `ai_*` collector builtins, recorded computations
  (`AiCompute`). That is oxplow's own computation. It never prompts the
  agent doing the work and never touches an agent terminal.
- **Chat agents** (built): an agent spoken to over the Agent Client
  Protocol, or a Codex thread, receives a prompt **only** when a human presses Enter in the
  thread's prompt box. oxplow's context (session context, advisories,
  post-tool nudges) rides **only** on that human prompt, as a
  visible block. Two source-scan tests pin this: the
  Rust `agent_observer/guard_tests.rs` (the prompt type is built only on the human
  submit path) and the TS `no-agent-input-automation.test.ts` (only the
  prompt box calls `chatPrompt`). See [agent-model.md](./agent-model.md) →
  "Chat sessions".

## A repo's config never runs a program without a deployed permission

A cloned or pulled repo is **untrusted** (decided 2026-09-27). Its
committed config can name programs:

- `exec` collectors and report parsers in `.oxplow/extensions/*/extension.yaml`
  (the project's own are in `.oxplow/extensions/oxplow-custom/`, admitted like any
  extension's);
- providers (`entry` or an MCP `command`) in a non-bundled extension;
- advisories in a non-bundled extension: SQL whose results go into the
  agent's context. Bundled extensions' aren't gated.

The consent is the deploy that admitted `process`: a repo's config alone
never runs a program. The extension must declare `process.run`
(and the `network` hosts, `secrets`, `ai`, `agent`, … its contents need),
the loader refuses contents that need an undeclared permission, and a
person approved the deploy that added it. Nothing runs on a teammate's
machine until that person deploys it there.

- **What the declaration covers.** `Permissions`, in the manifest:
  `sql`, `commands`, `files`, `ai`, `network`, `process`, `secrets`,
  `agent` ([extensions-permissions.md](./extensions-permissions.md) "Permissions"). A contribution
  that needs more than it declares is a load error naming what to add.
  A narrower request asks nothing new.
- **What runs is what was deployed.** A deployment is immutable
  (`<state>/runtime/extensions/<name>/<hash>/`), so a program, its args and
  every file it reads are the ones a person approved; a source edit
  changes nothing that runs until it is deployed. There is no approvals
  store and no hash per program ([providers.md](./providers.md)
  "What runs is its deployment").
- **Who approves.** A deploy, rollback or enable that adds a permission
  asks: a person confirms inline; an agent's call becomes a proposal it
  can't confirm. One that adds nothing goes live at once. Keep This never
  asks: it fails when the source gained a permission. Approval lives in
  the deployment row (`v_extension_deployment.permissions`), on the
  person's machine, so a repo can't commit an approval and each teammate
  approves for themselves.
- **What it grants, and what isn't held.** The permissions grant the
  contribution's request (`oxplow_domain::grant`, derived by `grants.rs`
  from what it declares) — never more. Every run decides what it does
  against it and records the decisions ([extensions-permissions.md](./extensions-permissions.md)
  "Grants"). Where oxplow can't hold a grant here — a program's files,
  network egress off macOS — the decision is `unenforced`, and the deploy
  prompt and a review say so.
- **Not gated:** pure in-process Starlark/jq transforms without privileged
  host access, and the user's own global-scope config. Everything else
  runs under its extension's permissions: model-calling collectors,
  effects, declared AI providers and components
  that invoke commands. Every script runs in its own worker process,
  killed and reaped past its time budget or memory cap, or when its run
  is cancelled ([collection.md](./collection.md) "Containing scripts").

A new way for config to start a program must go through the same gate.

## Local state never lives in the checkout

What a commit or a branch switch can write, a repo controls. So every
machine-local file (the database with the deployment approvals, local
settings, deployed extensions, extension stores, logs, snapshots, oxwiki
pages, harness runtimes) lives outside the checkout, in one folder per
checkout under the home: `<OXPLOW_HOME>/projects/<local id>/`, written
`<state>/` in these docs (`oxplow_config::local_state`; decided
2026-12-06). The checkout keeps only what the team shares:
`.oxplow/project.yaml`, `.oxplow/.gitignore`, extension sources, and
snapshot marker files (they must sit in the watched tree and are trusted
for nothing). An extension's own files (oxwiki's pages) are in
`<state>/extension-files/`, the `local` folder root.

- **Every path comes from `Layout`** (`oxplow_config::layout`). Production
  builds it with `oxplow_app::boot::local_state_move`: `open_in` (the
  daemon and `oxplow-dev`, which may move files, call it through
  `oxplow_host::db::open_project`: it brings `host.db` up to date first,
  so the leave to move is there whichever process opens first), `layout` / `layout_in` (the host
  and the shell: they move and write nothing; the host's project list
  makes a checkout's state folder when it adds the project), or
  `layout_for_reading` (the SDK's checks and a standalone extension
  catalog, which write a cache of the shipped extensions: before a daemon
  moved into the state folder they get a stand-in folder,
  `<OXPLOW_HOME>/unopened/<local id>/`, so nothing is made where the move
  goes). Only tests and
  the SDK's throwaway projects keep state in the checkout
  (`Layout::in_checkout`), pinned by the source guard
  `local_state_is_in_the_checkout_only_where_pinned`.
- **The move.** The first `open` of a checkout moves an older oxplow's
  local files from `.oxplow/` into `<state>/`, once (a marker records the
  last step done; a move cut short resumes), and only for a checkout an
  older oxplow on this machine opened in this home. That is the leave to
  move, `<OXPLOW_HOME>/projects/adopt-from-checkout.json`: the host writes
  it before it records `host.db` migration 3, with every path the home
  knew (each `project` row, and every path in `recent-projects.json` and
  `session.json`), there now or not, as written and canonical where it is
  there. A checkout is on it when its canonical path matches, so a path
  not mounted at the upgrade moves when it appears. The move removes the
  checkout's entry when done. Any other checkout (a fresh clone) moves
  nothing. At the same upgrade a listed folder an older oxplow made, with
  `.oxplow/` and no `project.yaml`, gets one (`init_project`), so it
  stays a project. Step 1 moves oxplow's own files (`LOCAL_ITEMS`; the
  database's `local.sqlite`, `-wal` and `-shm` as one unit: none move
  when `<state>/local.sqlite` is there); step 2 moves every other folder
  directly in `.oxplow/` (an extension's own, such as `oxwiki`) into
  `<state>/extension-files/<name>/`. Neither touches what stays shared
  (`extensions`, and the names `KEPT_DIRS` lists). It takes only what git
  doesn't track, names compared without case (the repository is found
  from the checkout; no repository tracks nothing); a file a commit put
  there is the repo's, never the person's state. It moves nothing when
  `.oxplow` is a link or git tracks `.oxplow` itself. A repository whose
  index can't be read refuses the open and spends nothing (no marker, the
  entry kept). It holds the checkout's own `instance.lock` while it
  moves, and refuses while another oxplow holds it. A link is copied as a
  link, never followed. A file already in `<state>/` is kept and the
  checkout's copy stays, a stray; only a copy across volumes that it
  marked whole lets it delete an original it finds again.
- **Worktrees share the project's state.** A checkout in a linked git
  worktree (its `.git` a file naming a folder with a `commondir`)
  resolves to the same folder in the main worktree
  (`local_state::main_checkout`), so `oxplow-dev` in a stream's worktree
  reaches the project's tracker, and a deleted worktree leaves no folder
  behind. Its layout keeps its own checkout with the project's state
  folder. A worktree's own `.oxplow/` local files never move; `oxplow-dev`
  names them in one line.
- **One oxplow per checkout.** The daemon holds `<state>/instance.lock`
  and the checkout's `.oxplow/instance.lock` (trusted for nothing), so
  two homes never open one checkout at once, and an older oxplow (which
  held the checkout's lock) is seen. A commit controls the checkout's
  lock: it is opened without following a link, anything but a regular
  file is refused with a message, and the daemon exits when it can't take
  either lock.
- **Strays.** Local files still in `.oxplow/` after the move are not read.
  At boot the daemon logs them and raises one Alerts notice naming them
  (`boot::local_state_move::report_strays`); the person deletes them.
- **`local.yaml` edits** are followed by polling its stamp in the loop that
  follows the global settings (`config_watch::follow_outside`), since the
  checkout's watch doesn't see the state folder.

- **The local id** is `prj-` and 8 hex digits of a hash of the checkout's
  canonical path; the folder's `checkout.json` records that path, and a
  folder recording another path (a hash clash) moves on to the next id.
  The host's registry names a project by this id.
- **The project id** (`oxplow.projectId` in `project.yaml`, a UUID) is
  written at the first boot and committed, so every clone and teammate
  names the project alike. It **names, never selects**: a repo can copy
  another project's id, so state is always found by path. Two clones of
  one project have two state folders.
- **A person decides who takes a folder** (`local_state::question`,
  `answer`; `resolve` stops on a question with `ResolveError::Ask`):
  - *Moved checkout*: a checkout with no folder whose project id matches
    a folder whose recorded checkout is gone (or that was unlinked) is
    asked "Take over the state of <name> from <old path>?". Taking over renames the folder to an id the new path
    takes (so it is found by path like any other), rewrites
    `checkout.json`, and writes `<state>/moved-from` with the old path;
    the daemon's next `open_in` rewrites the database's absolute paths at
    or under it (`CHECKOUT_PATH_COLUMNS`: `streams.worktree_path`,
    `terminal.dir`, `report_read.path`) and removes the file (an empty or
    relative one is ignored with a warning). A folder an
    oxplow holds open (its `instance.lock`) is refused. Starting fresh
    makes a new folder; the old one stays.
  - *Second clone*: a match whose recorded checkout still exists starts
    fresh, with no question.
  - *Same path, other project*: a folder recording another project id
    than the checkout's asks "keep its local state, or start fresh?".
    Fresh marks the old folder `unlinked` in its record (no checkout's)
    and makes a new one. A checkout naming no id yet is not another
    project.
  - *Nothing is stranded*: a folder of the checkout's project with no
    checkout (moved away, or unlinked) is offered first, even when the
    path's own folder holds another project; this way a path whose id
    changes back (a merge) gets its first folder back. Either answer
    unlinks the path's own folder, kept for its project.
  - *No default answer*: either answer can lose or give away state (a
    project id can be copied, and ids change while a team first adopts
    one: each clone mints its own until one is committed), so a question
    has no recommended answer.
  - *Who asks*: whoever opens a project for a person. The host asks at
    `POST /host/projects` and before a hold starts a daemon (409 with the
    question; [host.md](./host.md)); the Mac app's opening window shows it
    with the focus on Cancel (Enter acts on the focused button, Escape
    cancels the open). The host acts only on what the answer did: one that
    no longer stood changes no other project's row or holds. A
    process with no person (the daemon, `oxplow-dev`) never answers: it
    stops and says to open the project in oxplow.

## Skeleton + semantic layer (direction, mostly built)

> **Superseded direction (2026-09-28).** The target is now
> anchors + an event
> log + SQL datasets, with commands and the scopes they call as the act side, and
> everything pluggable through the kinds of contribution an extension declares. The section below
> describes the current code, which that epic moves away from phase by
> phase.

> **Status (recorded 2026-09).** Analytics pages no longer
> ship in core: they are pages in the bundled `oxplow-bundled`
> extension (`extensions/oxplow-bundled/`, compiled in by
> `crates/oxplow-app/src/bundled_extensions.rs`), and core works with it
> disabled. The engine they read stays in core: the fact store, metrics
> and fact collectors, the cube, collection ingest, snapshots, plus the basic
> metrics explorer and dashboards. AI providers are built
> (see [ai-providers.md](./ai-providers.md)); the semantic layer is partly
> built ([semantic-layer.md](./semantic-layer.md)). This section is the
> direction future decisions follow.

The core app is a **skeleton**: the controls you steer with, plus a data
layer everything else builds on.

- **Controls in core, instruments in extensions.** Core keeps streams,
  threads, tasks and requests, agent surfaces (terminal harnesses), comments, knowledge, diff and file drill-down, and the
  page graph (rail, launcher, tabs). Anything that **measures or
  visualizes** is an extension ([extensions.md](./extensions.md)).
- **All data goes through the [semantic layer](./semantic-layer.md).**
  Sources produce entities and facts, dimensions slice them, metrics
  aggregate them, and read-only `v_*` SQL views are the contract. Core
  ships common sources (work, knowledge, git, LSP, tests, agent sessions…);
  users and their agents add more (GitHub, CI…) and build **pages** on
  top.
- **One extension format for first- and third-party.** Oxplow's own
  analytics and review are the bundled `oxplow-bundled` extension,
  written the same way a user would write one.
- **Declarative and scripted, no in-app user code.** See
  [extensions.md](./extensions.md) for why.
- **Exceptions over trends.** Humans reviewing agent work act on
  decisions and deviations, not on totals. Shipped pages are live
  exception lists at the request boundary, not dashboards.
- **Stop investing in commodity surfaces.** Session lists, worktree per
  session and diff review now ship free with every major agent vendor's
  app. Maintain them; put new work into the semantic layer and
  verification.

## Current app shape

- Custom React shell for layout and UI state
- Monaco editor used as an editor widget, not a full workbench
- Custom backend daemon that owns:
  - streams
  - per-stream worktrees
  - agent terminals (PTYs)
  - hook events
  - stream-scoped APIs

That means the app already has a strong custom domain model. In particular, **streams** are first-class and do not naturally map 1:1 to stock VS Code assumptions.

### Primary vs worktree streams

There is exactly one **primary** stream (`kind: "primary"`). It represents the repo itself: its `worktree_path` IS the daemon's project directory, its `title` is the project basename, and its recorded branch tracks whatever HEAD is currently checked out. The primary is always listed first in the Navigator and cannot be removed.

Every other stream is a **worktree** stream (`kind: "worktree"`). At creation it gets its own `git worktree add` at `<parent_of_project>/<project_basename>-<slug>/` — a sibling of the main repo. `stream.create` starts one three ways (`oxplow-session` `create_on_branch`, `create_on_new_branch`, `adopt_worktree`): on a branch, local or remote-tracking (`origin/foo` checks out a local `foo`, made with `--track` when there is none); on a new branch from any revision the VCS resolves, refused at its field before git runs when the name is taken or the start point isn't a revision; or on a working copy already on disk. Git keeps a branch in one working copy, so a branch already checked out in a working copy no stream uses adopts that copy, and one the main working copy or a stream has out is refused at `/existing_branch`, naming where it is. The slug is fixed at creation; the project-basename prefix prevents collisions when multiple projects share a parent directory. Pre-existing worktree streams created under the legacy `<project>/.oxplow/worktrees/<slug>/` location keep their stored `worktree_path` and continue to work unchanged; only new worktrees use the sibling layout.

Both kinds can switch branches — either via the `BranchPicker` in the `TitleBar` (the `oxplow.vcs.checkout_branch` command), or by an external `git checkout` in the worktree dir. Either way the refs watch fires `VcsRefsChanged` and the `BranchReconciler` records the new branch on the stream (`.context/vcs.md`). Git's own errors (dirty tree, missing branch, already checked out elsewhere) propagate verbatim to the UI; oxplow does no pre-flight validation.

## The shell and its daemons

Oxplow is **one shell process owning every window**, with **one host**
(`oxplow-host`, the shell's child) that runs **one `oxplow-daemon` per
held project** ([host.md](./host.md)). The shell holds no project state at
all: no `Services`, no database, no watchers, no control plane. Each
project window talks to its daemon through the host over loopback HTTP/WS
(see [remote-daemon.md](./remote-daemon.md)); other devices (a tablet's
browser) reach the same host and daemons once paired. The only things the
shell serves itself are the shell surface — windowing, native menus, the
OS clipboard, external URLs, and the project lifecycle below.

This replaced process-per-window (one OS process per project, each
booting its own `Services`). That model gave every project a separate
Dock tile and no shared window menu, and it had no idea what was
actually open: "focus the window that already has this project" needed
a per-project instance lock plus a loopback focus channel, and the
session set had to be *inferred* from "recent projects whose lock is
held". The shell now simply knows — see `WindowRegistry` in
`crates/oxplow-tauri-ipc/src/windows.rs`. Local and remote also stopped
being different code paths: a local project window is a client of a host
that happens to be on 127.0.0.1, and a window on another machine's host
(the launcher's "Other computers") is the same client elsewhere.

The trade is a process hop on every command (~3–4 ms round trip,
measured — see [performance.md](./performance.md)) and a daemon boot
before a window can appear.

Boot flow (`apps/desktop/src-tauri/src/main.rs` — one path, no modes):

- `resolve_project_dir()` → first positional CLI arg, else
  `OXPLOW_PROJECT_DIR`, else `None`. (No cwd fallback — a bare launch
  must not silently adopt its start directory.) The resolved dir is
  **canonicalized** (`absolutize_project_dir`): a relative root like
  `oxplow .` would otherwise collapse to `""` in the workspace
  path-traversal guard (`resolve_workspace_path` in oxplow-git), making
  every subdirectory read false-positive as an escape and killing file
  listings.
- `Some(dir)` with an `.oxplow/project.yaml` (`oxplow_config::is_project`) → open
  it (`Startup::Project`).
- `Some(dir)` **without** one → the setup window
  (`Startup::Setup`): a "Create an Oxplow project here?" confirmation
  (`<ProjectSetup>`). Confirm → `setup_project` makes the project
  (`oxplow_app::init_project`: `.oxplow/`, its `.gitignore` and `project.yaml`) and
  opens it, replacing the setup window; decline → `close_window` closes
  the window. Nothing is recorded into recents until setup is confirmed.
  `--init` skips the question and creates the project.
- `None` → **session restore** (`Startup::Restore`): reopen every
  project the session recorded, skipping any that is no longer a project
  on disk. If nothing opened, show the launcher.

**Closing a project window releases its hold, which stops its daemon,
and therefore its agents,** unless another device (a tablet) holds the
project too. A deliberate choice: closing the window is the user saying
they're done with the project here, and a backend still churning behind
a window that no longer exists is worse than a clean stop. **Quitting
the app ends its host,** every project and every other device's
connection with it: the app is the whole of oxplow to the person. A
host that outlives the app is a headless one (`oxplow host serve`),
which the app does not use.

**A background loop is a `Services::spawn_every`.** It holds the
services weakly (only while a tick runs) and stops on
`Services::shutdown`, which the daemon's exit calls: it runs
`Services::stop` (cancels the loops, ends the assets' recomputes, stops
the job scheduler) and gives provider processes 2 s to exit. A new
periodic loop uses it rather than a bare `tokio::spawn`. **A loop that
must hold part of the services** (the change loop holds the database, an
asset's recompute too) ends on `Services::stopping()` — never on their
being dropped, which can't happen while it holds them. **No part of the
services holds another strongly in a cycle**: a part that needs one built
after it (the job tools need the command bus, which holds the job
commands) holds it weakly, as `ServicesSlot` holds the services. Either
mistake keeps every part, and the database, alive after the services are
gone: a test's throwaway oxplow (`Host`, dropped after its example, runs
`Services::stop`) leaked one per fixture until both were fixed
(`a_dropped_fork_frees_its_database`).

**Opening a project** (`ShellWindows::open_project`) is: focus the
window that already has it (or its opening window), else show the
project's **opening window** at once (`opening-<n>`, kind `opening`: its
name and "Starting…"; `OpeningWindows` keeps one per project) and, on a
thread of its own, start the app's host if it isn't running (the app's
child, `.context/host.md` "The Mac app"), register and hold the project
there, wait for its daemon to run, then create the project's window
carrying `<host>/p/<id>` and the host token in the opening window's place
(its frame) and close the opening window. The base URL is injected at
window creation and the transport reads it once, so the project's window
is a new one rather than the opening window connected later. Nothing
blocks: startup, a restore of several projects and the UI's
`open_project` / `create_project` each show their windows at once. A
start that fails is told in the opening window (it asks
`opening_failure`, so an answer that came before it asked is not lost),
with Close; closing the opening window before the daemon is ready lets
the project go (no window is built, the hold is released), and closing
the last one brings the launcher back (`on_window_closed` counts it as
its project's).

**The opening window and the setup window are one look**
(`launcher/ProjectScreen.tsx`): the app's mark, the folder's name and its
path, centred on the app surface with no card, then what the screen has
to say. The opening window (`OpeningProject`) adds a progress bar that
runs and "Starting…", after 10 s a line that the start is slow (the shell
itself gives up after `OPEN_TIMEOUT`, and then says why), and Cancel; a
failed start replaces the bar with what went wrong, and Close takes the
focus. The setup window (`ProjectSetup`) adds the question, Cancel and
Create Project (the focus). Neither window has a title bar, so the
screen's empty space drags it (`data-tauri-drag-region` on the root and
the column; the controls don't carry it). A new screen about one project
before its daemon runs uses `ProjectScreen` too.

**Creating and opening are separate doors**. `open_project`
refuses a dir with no `.oxplow/project.yaml` — it never initializes one — and the
error names File ▸ New Project…. Creating is `create_project`: it
validates the dir is *not* already a project, makes it (`init_project`), and
opens it. Creating always opens a new window and never closes the
caller's, so it can't destroy the launcher or the window the command ran
from. The two guards are the pure `resolve_open_target` /
`resolve_create_target` helpers in `commands/launch.rs`.

**Which screen a window is** comes from the shell, not a command: the
injected `window.__OXPLOW__.kind` (`project` / `launcher` / `setup`)
that `<Root>` switches on. There is no launch-mode round trip and no
loading flash — the context is set before any page script runs. A page
a host served says `hostHome` (pairing, then the projects) or `project`
with the host's origin, and pairs first when it has no token.

**No orphans.** The host holds each daemon's stdin lifeline and the app
holds the host's, so a shell that dies without unwinding (crash,
SIGKILL) takes its host and daemons with it. A daemon of another oxplow
(an older app, one started by hand) still holds its project: each daemon
publishes `<state>/daemon.json` (`{base_url, pid}`), and the host refuses
to start that project, naming the process, after waiting briefly for one
that is ending (`oxplow_app::wait_for_project_unlock`). It is never
killed or adopted.

**One instance per project** is still enforced by the lock, but now by
the *daemon*, which is the thing that would actually collide (two
`Services` on one `<state>/local.sqlite` = double watchers + a serialized
SQLite writer). A second daemon for the same project exits at once, and
the shell surfaces that as a failed open.

**Windows and the native menu.** No window is declared in
`tauri.conf.json` (`app.windows` is `[]`); every window is built at
runtime by `apps/desktop/src-tauri/src/windows.rs`, which is also the
one place their shape (size, overlay title bar, drag-drop off) is
defined. **The label is load-bearing:**

| Label | Window | Capability |
|---|---|---|
| `project-<n>` | a project | `capabilities/oxplow-windows.json` |
| `launcher` | the project picker | same |
| `setup` | "create a project here?" | same |

`is_project_label` (strictly `project-<digits>`, tighter than the
capability glob) gates the close handler's session bookkeeping — window
events are builder-level and fire for *every* window, so without it an
external-URL webview closing dropped the project from the restore set.

The native menu bar is app-global (`AppHandle::set_menu`), but menu
state is per window, so `commands/menu.rs` keeps a `MenuRegistry` of
each window's latest snapshot and installs whichever belongs to the
focused one. A push from a background window is recorded but not
installed; a focus change re-installs; focusing a window with no
snapshot (an external-URL webview) leaves the menu alone rather than
blanking it. Activations are emitted to the focused window, not
broadcast — with two projects open, Cmd-S belongs to exactly one.

**Session restore.** A global `session.json`
(`oxplow_config::SessionProjects`) holds the set of project dirs that
were open last. A bare launch reopens them; `ShellWindows::restorable`
filters the list to dirs that are still projects and de-duplicates it
(the same project twice would open one window and then fail to start a
second daemon against its own lock). If nothing opened, the launcher
comes up — so a launch can never end with no window, which is what
 was.

The set is **owned**, not inferred: the shell writes
`session.json` = its open project windows, in open order, whenever a
window opens or closes. Two rules on top:

- **Closing one window while others are open** drops that project — you
  are done with it, don't reopen it.
- **Closing the last window, or quitting the whole app**, preserves the
  set so it's what comes back. `RunEvent::ExitRequested` calls
  `begin_quit()` first, which freezes the set so Cmd-Q with three
  windows doesn't empty it one window at a time.

**Closing the last project window opens the launcher** rather than
leaving an app with no windows — the IntelliJ/Xcode rule. Closing the
*launcher* is how you quit.

That decision is made in the window-`Destroyed` handler
(`ShellWindows::should_show_launcher`), not at `ExitRequested`. Deciding
it at exit time would mean inferring "was this a last-window close or a
Cmd-Q?" from the exit code, and a wrong guess there makes the app
unquittable. Doing it on destroy means `ExitRequested` prevents nothing:
by the time it fires, either the launcher already replaced the window,
or the launcher itself is what closed.

The earlier shape — `prevent_exit()` on macOS, leaving zero windows and
a dock icon to bring them back — is the letter of the macOS convention
without its substance: the menu bar stayed on screen showing the last
project's items, all of them dead, because the focused window they
dispatch to was gone.

**Global app state** lives under the app-config dir
(`net.voxland.oxplow`, resolved by `oxplow_config::global_config_dir()`
so non-Tauri code can find it): `recent-projects.json`
(`oxplow_config::RecentProjects`) and `session.json` — see
[data-model.md](./data-model.md).

`OXPLOW_HOME` overrides that dir (used verbatim; empty = unset), so a
dev build can run alongside an installed one without sharing session,
recents, or global metric manifests. It's read once in
`global_config_dir()`, so every caller inherits it — including the
`oxplow-daemon` children, which the shell spawns without `env_clear()`.
It moves oxplow's own state only — Tauri's `app_config_dir()` path
resolver still uses the platform location. See [DEV.md](../DEV.md).

The workspace isolation rule below is enforced **per daemon**: each
daemon is started with one project dir and treats it as the workspace
root. The shell has no workspace of its own.

## Workspace isolation rule

Oxplow may write only inside (a) the daemon's start directory and its descendants, or (b) a worktree directory that an oxplow stream owns. Anywhere else is off-limits.

Specifically:

- do not look to parent directories for project data, repo state, workspace files, or configuration — even when oxplow's own worktree streams live there as siblings
- treat the daemon start directory as the workspace root, even if it lives inside some larger parent repo
- only consider Git enabled when that workspace root itself contains the repo root
- if the workspace root is not its own Git repo, oxplow should still work for file browsing/editing and agent panes, but Git features must be disabled
- when Git is disabled, alternate stream creation and other Git-dependent flows must also be disabled
- the one explicit exception: stream-creation can `git worktree add` a sibling of the project at `<parent>/<project_basename>-<slug>/`, and stream operations may read/write inside *that* directory tree (and only that). Other paths in the parent dir remain off-limits.

This rule takes priority over convenience heuristics like "find the nearest enclosing git repo."

A worktree path is reached only through a provider on its host: the
router answers a `WorktreeRoot` (host + path), and taking it as a local
path (`local_path()`) is pinned to the workspace providers and a shrinking
list of callers ([vcs.md](./vcs.md) "Around the provider").

## The main worktree is the project

The project's configuration — `.oxplow/project.yaml` — is read from the
**main worktree** (the daemon's start directory) for every stream (decided
2026-10-07). Streams don't get their own config by reading their worktree's
copy of it: a stream edits its copy like any other code, and the change
takes effect once merged into the main worktree. The extensions the app
runs are the live deployments, not the files in any checkout: an edit to an
extension's source (`.oxplow/extensions/`) changes nothing until someone
deploys it (see [extensions-deploy.md](./extensions-deploy.md) → "Sources and
deployments"). Agents' authoring tools read the source in their own
checkout before it is deployed. If per-stream config is ever needed, it gets a separate file.

## Core recommendation

Prefer a **hybrid architecture**:

1. **Keep the custom React shell** — organized around comprehension and
   steering (rail HUD + pages), not around an editor.
2. **Keep Monaco + LSP as the drill-down editor/viewer**, reached from
   the surface — not as the app's center of gravity.
3. **Reuse VS Code concepts heavily** (as workflow concepts, not as a workbench)
4. **Reuse small, standalone pieces where practical**
5. **Do not try to embed the full VS Code workbench or explorer implementation directly**

## What to reuse directly

These are the parts most worth reusing as actual building blocks:

- **Monaco editor**
  - editor models
  - URIs
  - decorations
  - diff editor
  - language features exposed through Monaco
- **Codicon-style iconography**
  - file/folder/action icons
  - status badges where useful
- **Monaco-centered editor patterns**
  - open file models by URI
  - editor/view state persistence
  - decorations for diagnostics, Git state, and selections

## What to reuse as concepts, not necessarily code

These should guide product and implementation design, but should usually be implemented in this codebase rather than imported from VS Code workbench internals:

- left sidebar / center editors / bottom panel layout
- activity-style navigation and tabs
- explorer tree behavior
- quick-open / command palette workflows
- command registry and keybinding concepts
- context-driven actions
- file decorations and status badges
- SCM-style mental model for changed files
- workspace-oriented editor model

## What not to adopt directly right now

Avoid directly adopting the full VS Code workbench stack unless there is an explicit architectural decision to pivot the app in that direction.

In particular, do **not** assume direct reuse of:

- VS Code explorer control
- SCM view implementation
- activity bar / panel container internals
- extension host model
- broad workbench service graph

These pieces are deeply tied to the larger workbench/runtime architecture and are not lightweight drop-ins.

## Why this hybrid approach fits this app

### Strengths

- Works cleanly with the existing **React shell**
- Preserves the app’s custom **stream/worktree** model
- Avoids a large workbench migration
- Gives a strong path toward:
  - file explorer
  - Git-aware file decorations
  - open/save file workflows
  - search/filter
  - command palette behavior
  - richer editor interactions
  - LSP integration layered on top of Monaco

### Tradeoff

- More behavior must be assembled intentionally rather than inherited from a full workbench
- Some features that VS Code gets “for free” from its internal architecture will need custom glue here

## Recommended architectural direction

### 1. Keep the app shell custom

The outer shell should remain app-specific and stream-aware.

The shell should continue to own:

- each device's current stream and thread selection (the daemon keeps them
  per device; the shell follows the caller's)
- the stream + thread Navigator
- left sidebar modes
- bottom panel
- daemon connection state
- stream-scoped routing of UI state

### 2. Treat streams as first-class workspace contexts

Do not force streams into a fake single-workspace model too early.

Instead:

- each stream should continue to own its own worktree path
- file browsing/editing/search should be scoped to the selected stream
- future Git/LSP/file APIs should be stream-aware from the start
- all stream/workspace resolution must stay within the daemon start directory tree and never climb upward to enclosing parent projects

### 3. Build a VS Code-like file/editor architecture on top of Monaco

Future file work should follow these principles:

- represent opened files by stable URIs
- keep Monaco models keyed by URI
- preserve editor/view state per file
- support decorations for diagnostics, Git, and selection state
- make explorer selection drive editor opening

### 4. Add app primitives explicitly

Prefer adding small, composable primitives rather than importing a giant workbench dependency.

Important primitives to add over time:

- command registry
- keybinding layer
- stream-scoped file service
- stream-scoped Git status service
- explorer tree model
- editor tab model
- quick-open / search model
- diagnostics/LSP integration

## Recommendation for future file explorer work

When implementing the file explorer:

- use a **custom React tree**
- make it stream-aware
- back it with a daemon API rooted to the stream worktree
- design it for:
  - file open actions
  - lazy loading
  - Git decorations
  - file icons
  - filtering/search
  - future context actions

The goal is a navigation/comprehension layer — a way to see and reach
code well — not the foundation of an IDE. It serves understanding and
drill-down, not an editor-centric workflow.

## Recommendation for future LSP work

Prefer:

- **Monaco + LSP bridge/client integration**
- daemon-managed workspace/file context where needed
- stream-aware workspace routing

Do not assume that adopting full VS Code workbench is required to get meaningful LSP behavior.

## Recommendation for future Git integration

Git integration should likely be custom and stream-aware:

- daemon provides per-stream Git status
- explorer shows changed/added/untracked states
- open editors can show dirty/Git decorations
- future SCM panel can use VS Code-inspired concepts without needing the stock SCM view

## Decision rule for future architecture choices

When deciding whether to adopt a VS Code-originated piece, prefer it only if it is true:

1. It is reasonably modular on its own
2. It does not drag in a large hidden workbench dependency graph
3. It does not fight the stream/worktree model
4. It saves meaningful time compared to implementing the same concept cleanly in this app

If those are not true, prefer:

- reusing the **concept**
- reusing Monaco primitives
- implementing the app-specific version locally

## Default stance

Until explicitly changed, the default architecture stance is:

> **Build a custom, stream-aware comprehension + steering surface
> (web/Linear-style), where the human plans, reviews, navigates, and
> understands agent-driven work. Keep Monaco + LSP as a drill-down
> editor/viewer for reading code and making manual changes — because in
> the end the code is the reality — but do not organize the product
> around an editor, and do not import the full VS Code workbench.
> Keep core a skeleton of controls; put every instrument in an extension
> over the semantic layer (see "Skeleton + semantic layer" above).**
