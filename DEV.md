# Developing for Oxplow

## Prerequisites

- **Bun 1.4.2** and **Node 22.13.1** (frontend toolchain).
- **Rust 1.100.1** — `mise.toml` pins the version (the workspace
  `rust-version` floor matches); `rust-toolchain.toml` pins the channel
  and components. rustup installs the right version automatically.
- **Platform Tauri deps**:
  - macOS: `xcode-select --install` (Xcode CLT).
  - Linux: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
    librsvg2-dev patchelf build-essential`.
  - Windows: WebView2 (preinstalled on modern Windows; Microsoft
    redistributable otherwise) + MSVC build tools.
- **cmake** — tree-sitter's `wasm` feature builds the wasmtime C API with it
  (`brew install cmake`, `apt install cmake`, or cmake.org on Windows).
- **tree-sitter CLI** (optional, for language-pack authors): `oxplow extension
  grammar build` runs `tree-sitter generate` for a grammar repository that
  doesn't commit `src/parser.c` (`brew install tree-sitter-cli`, `cargo install
  tree-sitter-cli` or `npm i -g tree-sitter-cli`; or set `TREE_SITTER_CLI`).
- **Git** — oxplow's git features expect the workspace root to be a
  repo.

If you use [mise](https://mise.jdx.dev/), `mise install` picks up
bun/node/rust from `mise.toml`.

## Install

```
bun install --frozen-lockfile
```

This installs only the frontend deps (React, Monaco, xterm,
@tauri-apps/api). Cargo handles Rust deps lazily on first build.

## Run from source

There is one way to build and run oxplow in dev. The Vite dev server,
HMR and `tauri dev` are not used. With oxplow quit:

```
bun run run:dev            # build, deploy the extensions, run it on this checkout
```

`scripts/run-dev.sh` does the three steps below in order and stops at the
first that fails. It refuses at once while oxplow holds the project, before
it builds. `bun run run:dev <dir>` opens another project, `--no-deploy`
skips the deploy, and `--help` says the rest. The steps, when you want one
alone:

```
bun run build:dev                                # stage sidecars, build the frontend, build the shell
cargo run -q -p oxplow-dev -- extension deploy   # deploy what changed (oxplow quit)
./target/debug/oxplow .                          # run it (run:dev runs a copy)
```

`run:dev` copies the shell and its sidecars to `target/dev-run/` and runs
that copy. The running app starts each script worker from beside itself;
run from `target/debug/`, any `cargo build` or `cargo test` in the checkout
swapped the worker under it (an older or newer one), or left it missing
while it was relinked, and every collector failed until it was back.

### Sign dev builds (macOS)

The daemon reads AI keys from the macOS keychain, and the shell the device
tokens for hosts on other machines. An unsigned build is a new
app to the keychain after every rebuild, so macOS asks again (twice: once for
the item's trusted apps, once for its partition list), even after Always
Allow. A build signed with one stable identity is the same app every time.
Once per Mac:

```
sh scripts/dev-signing-identity.sh    # makes "oxplow dev" in the login keychain; asks your password to trust it
```

From then on `bun run build:dev` (so `run:dev`) signs `target/debug/oxplow-daemon`
(identifier `net.voxland.oxplow.daemon`; the AI keys) and `target/debug/oxplow`
(`net.voxland.oxplow`; the device tokens for hosts on other machines) with it
(`scripts/sign-dev.sh`), and only when one isn't signed by it already. At the next keychain prompt choose **Always Allow**;
later rebuilds don't ask. The first signing may also ask to let `codesign` use
the key: Always Allow that too. `OXPLOW_DEV_SIGNING_IDENTITY` names another
identity. Without one the build stays unsigned and works as before.

To run the daemon from source (for the remote mode in the user docs):

```
cargo build --release -p oxplow-daemon
./target/release/oxplow-daemon --project ~/src/myproject
```

To run a built oxplow on a project from a terminal, use the path above;
an installed app does it with "Install `oxplow` command line…".

To open a project, pass its directory as the **first positional arg**
(`oxplow <dir>`) or set `OXPLOW_PROJECT_DIR`. A bare launch shows the
project picker. There is no cwd fallback, and flag-style args like
`--project` are ignored. The workspace-isolation rule (see
[.context/architecture.md](./.context/architecture.md)) keeps a project
from climbing into a parent repo.

**Why the deploy step.** Boot does not deploy extensions from source.
`oxplow-dev extension deploy` deploys every enabled extension whose source
changed, foundation first, and says "already runs" for the rest. A
project that runs the copies built into oxplow has no sources for them,
so it deploys nothing there. If foundation is not running, oxplow shows a
dialog that names this command.

**Iterate.**

- **Extension change**: redeploy in the running app
  (`oxplow.extension.deploy`, or Settings → Extensions). No restart.
- **Core change (Rust or `apps/desktop/src`)**: quit oxplow and run
  `bun run run:dev`. By hand: run `bun run build:dev`,
  then quit and re-run `./target/debug/oxplow .`. If the change also
  changes foundation's source, or breaks foundation's deployment, the
  dialog says so. Quit oxplow, run the `oxplow-dev` deploy above, then
  start oxplow.
- **IPC surface change (`#[tauri::command]` signatures, request /
  response types)**: `cargo test -p oxplow-tauri-ipc` regenerates
  `apps/desktop/src/tauri-bridge/generated/bindings.ts`. Commit the
  diff in the same change. CI gates on it.

Always use `bun run build:dev`, not a `cargo build` of one binary.

**The binary always embeds `dist/`.** The `custom-protocol` feature is
on by default in the shell crate. The binary serves
`frontendDist` (`apps/desktop/dist`) embedded at build time. A rebuilt
frontend re-embeds on the next `cargo build`; no `cargo clean` is
needed. So the CSP always applies: Tauri applies the `tauri.conf.json`
`security.csp` to asset-protocol responses, and every binary serves
them.

**The backend is a second binary, and the shell runs the copy staged
for it.** Every project window is backed by an `oxplow-daemon`, which
the shell runs from beside its own executable (`target/debug/oxplow-daemon`
next to `target/debug/oxplow`). Building the shell doesn't build the
daemon; it *copies* the one staged in `apps/desktop/src-tauri/binaries/`
(`externalBin`) over `target/debug/oxplow-daemon`, every time
oxplow-desktop's build script runs. So **stage before you build the
shell** (`bash apps/desktop/src-tauri/scripts/stage-sidecars.sh debug`
builds the daemon and the script worker (every script run needs it in `target/debug/`, beside the executable) and restages
the ones that changed): a bare `cargo build -p oxplow-desktop` or
`cargo build --bin oxplow` runs whatever daemon was staged last, even
right after you built a new one. The symptom is a backend older than
the code: a config field it calls unknown, a migration "missing from
the filesystem", a fixed bug still there. `bun run build:dev` stages
first.

For a **release**-profile binary, `bun run tauri:build` builds the
frontend and the Rust shell in one command. It also emits the
installer bundle (see "Build installers"); add `--no-bundle` to skip
that and just produce the runnable binary:

```
bun run tauri:build                          # frontend + binary + installers
# …or skip installers, binary only:
( cd apps/desktop && cargo tauri build --no-bundle )
./target/release/oxplow .
```

### Gotchas

- **The backend behaves like an older build** (it calls a config field
  unknown, says a migration is missing from the filesystem, or a fix
  isn't there): the staged daemon was older than the code. Compare
  `ls -l target/debug/oxplow-daemon` with your last change, then
  restage and rebuild (`bun run build:dev`).
- **Bare-DB boot** (no streams / threads) is normal on a fresh clone.
  The desktop shell auto-creates the primary stream and seeds a
  default thread on first launch.

### Running a dev build alongside an installed one

A dev build and an installed build share the global app-config dir —
one `session.json` and one recents list — so dev opens land in the
installed app's restore set and vice versa.

`OXPLOW_HOME` redirects that dir. For the usual dev loop, keep it
**inside the checkout** so the dev state is self-contained and
disposable (`rm -rf .oxplow_home` resets it):

```bash
OXPLOW_HOME="$PWD/.oxplow_home" ./target/debug/oxplow .
```

`.oxplow_home/` is gitignored. Use `~/.oxplow-dev` instead if you want
one dev home shared across several checkouts.

**Pass an absolute path — `$PWD/.oxplow_home`, not `.oxplow_home`.** The
value is stored verbatim and re-resolved by each process that inherits
it, and those processes do not share a cwd: the shell spawns each
`oxplow-daemon` without a `current_dir` (it inherits the shell's), but
the agent PTY spawns with `cwd = <stream worktree>`. A bare relative path therefore resolves
against whichever worktree the agent is in, so the moment you have a
non-primary stream the app and its agent disagree about where the dev
home is. An exported-but-empty value is treated as unset.

The value is used **verbatim** (no `net.voxland.oxplow` suffix), and is
inherited by every window the instance spawns, so one export covers the
whole tree — the dev build keeps its own session, recents, and global
metric/measure/dimension manifests.

Each checkout's local state (database, local settings, deployments) is in
its state folder under the home (`<OXPLOW_HOME>/projects/<local id>/`), so
another home has its own copy of each project's state.
`cargo run -q -p oxplow-dev -- state path` prints a project's state folder.

One thing it does **not** move: **Tauri's `app_config_dir()`** (webview
storage, etc.) still uses the platform location.

#### Two apps and the tablet's port

Each home's app listens for other devices on its own port: `oxplow
--device-port 7401 .`, `OXPLOW_DEVICE_PORT=7401 bun run run:dev`, or the
port on the Devices page, in that order (default 7400). Two apps on one machine
that both allow other devices need two ports.

#### One oxplow per checkout, whatever the home

A running project holds two locks: `<state>/instance.lock` in its state
folder under the home, and `.oxplow/instance.lock` in the checkout.
Two builds with two homes each have their own state folder, but the
checkout's lock still lets only one of them open a checkout: the second
refuses, naming the checkout. To run both against this repo, give the
dev build its own worktree:

```bash
git worktree add ../oxplow-dev
OXPLOW_HOME="$PWD/.oxplow_home" ./target/debug/oxplow ../oxplow-dev
```

#### A note on exporting from your shell profile

Exporting `OXPLOW_HOME` from your shell profile works, but it stops
being dev-only as soon as you launch the installed build from a
terminal — a GUI launch doesn't inherit your shell env, a terminal
launch does. Putting it on the command keeps the scoping explicit.

## Run headless (a host + a browser)

The full app also runs without the Tauri shell: a headless `oxplow-host`
starts a daemon for each project a browser opens, and serves the app to
any browser that pairs with it. This is how a server (EC2, a box under the
desk) runs oxplow, and the browser suite's host specs do the same
(`tests-e2e/specs/host`). See `.context/host.md`.

```
cargo build -p oxplow-host -p oxplow-daemon && bun run --cwd apps/desktop build
./target/debug/oxplow-host project add .                 # register the project
./target/debug/oxplow-host serve --bind 127.0.0.1:7400   # runs until stopped; prints its token
```

Open `http://127.0.0.1:7400/` and choose Show a Code; in another terminal,
`./target/debug/oxplow-host pair <that code>`. Then Open the project. On a
server, `./target/debug/oxplow-host settings set allow=on
address=<private-address>` (port 7400, or `port=<port>`; it applies at once
on a running host), or `--public-bind <private-address>` on `serve` for
that run only: other devices come in over HTTPS with the host's own
certificate for that address (a browser there trusts `/host/ca.pem` once;
`tls-cert=`/`tls-key=` give one of your own), and pair from the other
machine's browser. `oxplow-host stop` ends it; `oxplow-host devices` lists
the paired browsers. An installed app runs the same with `oxplow host …`.

For the renderer alone on a daemon of your own (profiling), the Vite dev
server takes `VITE_OXPLOW_REMOTE=<base> VITE_OXPLOW_REMOTE_TOKEN=<token>
bun run --cwd apps/desktop dev`: it puts the window's context in the page
the way the shell does. A build never carries it.

Notes:

- The project dir must already contain `.oxplow/project.yaml`.
- A daemon takes the per-project instance lock, so the Mac app and a
  headless host can't run the same project at once (the host says which
  process has it).
- Shell-native surfaces (native menus, window chrome, Tauri dialogs)
  don't exist in a browser; everything else is the real app.

## Test

```
bun run test     # runs both Rust and TS suites
cargo test --workspace
bun run --cwd apps/desktop test
```

`cargo test --workspace` is the Rust suite. It also regenerates
`apps/desktop/src/tauri-bridge/generated/bindings.ts` via the
`oxplow-tauri-ipc` `export_ts_bindings` test — CI fails if `git diff`
of that file is non-empty after the test run.

Frontend tests still use `bun test` (run from `apps/desktop/`).

The browser suite drives the real React UI against a real daemon, over
the remote-mode transport described under "Run headless" above:

```
bunx playwright install chromium webkit   # one-time
bun run e2e                               # builds the frontend and the test daemon, then runs every spec
bunx playwright test tests-e2e/specs/work # one area
```

Each worker boots `oxplow-daemon-sim` (the daemon with its secrets in
memory) over a throwaway git project, so nothing reaches your config
or keychain. Read `tests-e2e/README.md` before writing a
spec, and `.context/working-in-this-repo.md` → "The browser suite" for
when to run it.

### Coverage

CI runs `cargo llvm-cov --workspace --summary-only` on every PR and
uploads an `lcov.info` artifact. To reproduce locally:

```
cargo install cargo-llvm-cov   # one-time
cargo llvm-cov --workspace --summary-only   # per-crate line %
cargo llvm-cov --html --workspace           # HTML report under target/llvm-cov/html
```

No coverage floor is gated yet — the goal is to keep the numbers
visible so the thinnest crates (`oxplow-mcp`, `oxplow-tauri-ipc`,
`oxplow-pty`) get backfill before regressions creep
in.

## Use a local build for everyday work

Use these steps to run a release build from this checkout on your own
projects, the same way an installed release runs. A `run:dev` build is
for working on oxplow. Do not use it for other work: it is a debug
build, and it runs on whatever project and home you start it with.

1. **Once per Mac: make the signing identity.** A release bundle is
   ad-hoc signed (`"signingIdentity": "-"`). Thus each rebuild is a new
   app to the keychain, and macOS asks again for the AI keys. Sign with
   the stable identity from "Sign dev builds" to stop this. Either way
   the bundle is signed with the hardened runtime and
   `apps/desktop/src-tauri/Entitlements.plist`: tree-sitter runs the
   language packs' wasm grammars through wasmtime, which compiles them
   at run time, and without `allow-jit` and
   `allow-unsigned-executable-memory` macOS kills the daemon the first
   time it runs that code ("oxplow-daemon exited before reporting an
   endpoint"; the crash report says "Code Signature Invalid"):

   ```
   sh scripts/dev-signing-identity.sh
   ```

2. **Build from a clean, current `main`.** The bundle embeds the
   frontend and the extensions as they are in the checkout, uncommitted
   changes included. Build from a commit you trust:

   ```
   git status                    # nothing you do not want in the build
   APPLE_SIGNING_IDENTITY="oxplow dev" CI=true bun run tauri:build:app
   ```

   `tauri:build:app` builds the `.app` only, with no DMG (you do not
   need a DMG to install). `CI=true` is necessary only if you build the
   DMG too ("The DMG step fails locally"). `APPLE_SIGNING_IDENTITY`
   replaces the ad-hoc identity in `tauri.conf.json` for this build
   only. Tauri also signs the sidecars with it. Leave it out if you did
   not do step 1.

3. **Quit the installed oxplow, then replace it:**

   ```
   rm -rf /Applications/Oxplow.app
   cp -R target/release/bundle/macos/Oxplow.app /Applications/
   ```

   A local build does not get the `com.apple.quarantine` attribute, so
   it opens with no "damaged" warning. Use "Install `oxplow` command
   line…" one time to put `oxplow` on your `PATH`.

4. **Optional: smoke-test it before you depend on it:**

   ```
   scripts/installed-smoke.sh /Applications/Oxplow.app
   ```

5. **To update,** pull, then do steps 2 and 3 again. Your projects'
   data (each project's local-state folder under the home) and the global state do not
   change when you replace the app. Each project migrates its database
   when the new build first opens it.

What is different from a dev build:

- **Extensions come from the binary.** On a project that does not have
  oxplow's extension sources, the installed app runs the foundation,
  bundled, oxtask and oxwiki copies that are built into it. Thus you get
  extension changes only when you rebuild. You do not use `oxplow-dev
  extension deploy` for these projects. A project's own extensions
  (`.oxplow/extensions/<name>`) deploy in the app as usual.
- **Global state is the platform default** (`net.voxland.oxplow`), not
  an `OXPLOW_HOME`. Keep `OXPLOW_HOME` on your dev commands only
  ("Running a dev build alongside an installed one"), so that the two
  builds do not share recents and sessions.
- **One build per project at a time.** The instance lock is in each
  project. Thus you cannot open this checkout in both the installed app
  and a dev build. Give the dev build its own worktree for that.
- **There are no auto-updates.** The updater plugin is linked, but
  nothing calls it. You rebuild to update.

## Build installers

```
bun run tauri:build
```

Runs Vite + cargo to produce platform installers in
`target/release/bundle/`:

- macOS: `.dmg` + `.app.tar.gz`
- Windows: `.msi` / `.exe`
- Linux: `.deb` + `.AppImage`

**The bundle carries three binaries.** Every project window is backed by
an `oxplow-daemon` child, so the daemon ships beside the shell as a
Tauri **sidecar** (`bundle.externalBin`), and so does the script worker.
`beforeBuildCommand` runs `src-tauri/scripts/stage-sidecars.sh`, which
builds them and copies them to `src-tauri/binaries/<name>-<target-triple>`
(gitignored). Tauri then places them next to the shell —
`Oxplow.app/Contents/MacOS/` on macOS — which is exactly where
`BundledDaemon::binary_path()` looks.

A bundle without it can't open any project, and the shell says so
("no oxplow-daemon next to the app"). Note the script path is relative
to `apps/desktop`, not `src-tauri`: that is the cwd Tauri runs
`beforeBuildCommand` in, and getting it wrong is silent until you look
inside the bundle.

**Staging is not only a packaging step.** `externalBin` makes
tauri-build validate the sidecar from `oxplow-desktop`'s *build
script*, so `cargo test`, `cargo clippy --all-targets` and even a bare
`cargo build -p oxplow-desktop` fail on a fresh clone with:

```
resource path `binaries/oxplow-daemon-<triple>` doesn't exist
```

Run it once and everything compiles:

```
bash apps/desktop/src-tauri/scripts/stage-sidecars.sh debug
```

`debug` is enough to satisfy the build script and shares the dependency
build with a debug workspace build, so it's much cheaper than the
release staging a bundle needs. `bun run
build:dev`, the test and lint runs (`scripts/test-prereqs.sh`) and CI
all do this for you; a bare `cargo` invocation does not.

It isn't only for a fresh clone either: tauri-build copies each staged
binary over `target/<profile>/<name>` whenever that build script runs,
so a staged copy older than the code puts the old daemon under the app
(see "Run from source"). The script copies only what changed, so
running it on every build costs a no-op cargo build when nothing did.

Only the **host** architecture, always — nothing passes
`--target universal-apple-darwin`, so an Apple Silicon machine
produces an arm64 bundle and nothing else. CI is arm64-only on macOS
for the same reason (`macos-latest` runners are Apple Silicon), which
is why the Homebrew cask is `arm64`-gated.

### Install your own macOS build

The version in the filename is the workspace `version` from the root
`Cargo.toml`:

```
target/release/bundle/dmg/Oxplow_<version>_aarch64.dmg
target/release/bundle/macos/Oxplow.app
```

Open the `.dmg` and drag `Oxplow.app` to `/Applications` — or skip the
disk image and copy the `.app` straight out of `bundle/macos/`. Either
way it then shows up in Launchpad and Spotlight. A `--no-bundle` build
(see "Run from source") won't: that produces a bare
`target/release/oxplow` binary, and the macOS launcher only indexes
`.app` bundles.

### The DMG step fails locally — use `CI=true`

`bun run tauri:build` on a dev machine dies at the end with `error
running bundle_dmg.sh`. DMG bundling finishes by running a Finder
AppleScript to arrange the disk-image window, and macOS TCC blocks that
Apple event unless the process running the build has been granted
Automation → Finder. Tauri swallows the real message; run
`bundle_dmg.sh` by hand and you see it:

```
execution error: Not authorized to send Apple events to Finder. (-1743)
```

The fix — no permission grant needed:

```
CI=true bun run tauri:build
```

Tauri passes `--skip-jenkins` to `bundle_dmg.sh` when it detects CI,
which skips the AppleScript entirely. The DMG is fully functional
(`Oxplow.app` + the drag-to-`Applications` symlink); it only loses the
cosmetic icon *positions* in the mounted window. This is also why CI has
always built DMGs without any Automation grant. (`TAURI_BUNDLER_DMG_IGNORE_CI`
is the inverse escape hatch — forces the AppleScript to run anyway.)

If you don't want a DMG at all, build app-only — the `.app` is already
built and signed before the DMG step, so nothing is lost:

```
bun run tauri:build:app        # == tauri build --bundles app
```

Only bother granting the permission if you want the icon layout. Note
**System Settings → Privacy & Security → Automation has no "+" button**
— it lists only apps that have already prompted, so the grant can't be
added by hand; you have to make the prompt fire. Do that from
**Terminal.app** (not an IDE, oxplow's terminal pane, or a nested build
script — TCC attributes the request to the responsible parent process,
which often can't surface the dialog):

```
tccutil reset AppleEvents      # clear the stored (likely denied) consent
osascript -e 'tell application "Finder" to get bounds of window of desktop'
```

Click *Allow*, then plain `bun run tauri:build` works. Triggering it
with that one-liner beats burning a full build to find out.

Don't switch `bundle.targets` in `tauri.conf.json` off `"all"` — CI and
the release pipeline need the `.dmg` (the Homebrew cask downloads it).

Two names live inside the bundle — the app is `Oxplow.app`
(`productName`), the executable is `Contents/MacOS/oxplow` (the cargo
bin name). So the installed app doubles as a CLI:

```
/Applications/Oxplow.app/Contents/MacOS/oxplow ~/src/some-project
```

### Signing

Bundles are ad-hoc signed (`"signingIdentity": "-"` in
`tauri.conf.json`), never Developer-ID signed or notarized. A bundle
you built locally opens without complaint. One *downloaded* from a
GitHub Release carries `com.apple.quarantine` and hits the "Oxplow.app
is damaged" wall until it's stripped:

```
xattr -d com.apple.quarantine /Applications/Oxplow.app
```

`brew install --cask oxplow` does that automatically — see
[packaging/homebrew/README.md](./packaging/homebrew/README.md).

For real signing, set Tauri's standard signing env vars; see Tauri
docs for `TAURI_PRIVATE_KEY` and the per-platform keychain
integration.

## Documentation site

User-facing docs live under `docs/` and are built with MkDocs
Material — unchanged from the pre-rewrite setup.

Prereqs: Python 3.11+ and [Poetry](https://python-poetry.org/) 2.x.

```
poetry install --with docs
poetry run mkdocs serve         # live preview at http://localhost:8000
poetry run mkdocs build --strict  # one-shot build into site/
```

## CI

`.github/workflows/ci.yml`:

1. **test** (ubuntu-latest) — `bun install`, `bun run typecheck`,
   `cargo test --workspace`, ts-bindings drift guard, `cargo fmt
   --check`, `cargo clippy -- -D warnings`.
2. **package** (matrix: ubuntu, macOS, Windows) — `bun run
   tauri:build`, uploads installer artifacts.

Cargo registry + target dir cached per OS, keyed on `Cargo.lock`.

## Codebase map

- `apps/desktop/` — Tauri 2 desktop product (frontend + shell).
- `apps/desktop/src/` — frontend TS (React/Monaco/xterm).
- `apps/desktop/src/tauri-bridge/` — typed facade over
  `@tauri-apps/api`; UI imports from here, not `@tauri-apps/api`
  directly.
- `apps/desktop/src-tauri/` — Tauri shell crate, `tauri.conf.json`,
  `capabilities/`.
- `crates/` — reusable Rust libraries:
  - `oxplow-domain` — pure types + store traits.
  - `oxplow-db` — rusqlite stores + migrations.
  - `oxplow-config` — YAML config load/validate.
  - `oxplow-fs-watch` — debounced notify wrapper.
  - `oxplow-git` — repo detection, branches, worktrees, conflict state.
  - `oxplow-session` — stream + worktree lifecycle.
  - `oxplow-runtime` — write guard + filing enforcement.
  - `oxplow-pty` — owner-task PTY manager (portable-pty).
  - `oxplow-lsp` — JSON-RPC stdio proxy.
  - `oxplow-mcp` — MCP server (rmcp).
  - `oxplow-app` — Services orchestration.
  - `oxplow-tauri-ipc` — `#[tauri::command]` adapters + tauri-specta
    TS-binding export.

Subsystem docs live under [`.context/`](./.context/). Path
references inside point at the current Rust crate layout.

## Capability schema files

`apps/desktop/src-tauri/capabilities/` references
`gen/schemas/<platform>-schema.json` so editors (VS Code,
JetBrains) autocomplete permission identifiers. Those schemas are
regenerated by `tauri-build` on every `cargo build` and are
gitignored. On a fresh clone, your IDE will report
`unresolved $schema` on the capability files until you run
`cargo build` once.

## Conventions

- **Commit messages**: subject line, blank line, bullet list. Never
  `--amend` a shipped commit.
- **Tests**: real DB (`Database::in_memory()` or tempfile-backed),
  real SQLite, no mocking.
- **Tasks as durable records**: every Edit/Write to project
  files needs a tracked task. See AGENTS.md for filing rules.

## Release

Push a `v<version>` tag matching `Cargo.toml`'s workspace version, on a commit
on main. `release.yml` waits for CI's `test` and `e2e` jobs on that commit
(`scripts/ci-passed.sh`) instead of testing again, then builds on all three
platforms, updates the Homebrew cask and publishes. If those jobs fail, re-run
them, then re-run the release's `ci-passed` job.

## Smoke-test an installed build

`scripts/installed-smoke.sh <Oxplow.app | folder holding oxplow and oxplow-daemon>`
runs a built bundle on a small Python repo that is not this checkout: `oxplow
--version`, `oxplow extension new page / check / test`, then `oxplow-daemon
--project <sample> --init` and its extension listing (foundation, bundled, oxtask and oxwiki
enabled, no errors). Release CI runs it on the macOS bundle after
`tauri build`; locally, point it at `target/debug` after `bun run build:dev`.
