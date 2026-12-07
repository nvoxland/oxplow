#!/bin/sh
# Build oxplow from source, deploy its extensions, and run it: the whole
# dev loop after a core change, in one command (`bun run run:dev`).
#
#   bun run run:dev                 # this checkout, as the project
#   bun run run:dev ~/src/other     # another project
#   bun run run:dev --no-deploy     # build and run; deploy nothing
#   bun run run:dev --device-port 7401   # other devices' port, over the setting
#
# 1. Refuses while oxplow holds the project (the lock in its checkout,
#    `.oxplow/instance.lock`, which the daemon holds), or a
#    headless host runs for this home, before the build: the deploy needs
#    oxplow quit, and so does a clean start.
# 2. `bun run build:dev` — stages the sidecars, builds the frontend and
#    the shell (`DEV.md` "Run from source").
# 3. `oxplow-dev extension deploy` — deploys every extension that is on
#    and whose source changed, oxplow-foundation first. Boot deploys
#    nothing by itself, so a core change that foundation's source changed
#    with needs this before oxplow starts. Nothing changed: each already
#    runs, and it says so.
# 4. Copies the shell and its sidecars to `target/dev-run/` and runs
#    `target/dev-run/oxplow <project>` from there, in the foreground, with
#    this shell's environment (`OXPLOW_HOME` and the rest pass through).
#    The running app starts a script worker (and a daemon) from beside
#    itself: from `target/debug/` every `cargo build` or `cargo test` would
#    swap them under it, or leave them missing mid-link.
#
# An extension change alone needs none of this: deploy it in the running
# app (`oxplow.extension.deploy`, or Settings → Extensions).
set -e
repo="$(cd "$(dirname "$0")/.." && pwd)"

deploy=1
project=""
app_flags=""
while [ $# -gt 0 ]; do
  arg="$1"
  shift
  case "$arg" in
    --no-deploy) deploy=0 ;;
    --device-port)
      [ $# -gt 0 ] || { echo "run-dev: --device-port needs a port" >&2; exit 2; }
      app_flags="--device-port $1"
      shift
      ;;
    -h | --help)
      sed -n '2,/^set -e/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "run-dev: unknown option $arg (see --help)" >&2
      exit 2
      ;;
    *) project="$arg" ;;
  esac
done
project="$(cd "${project:-$repo}" && pwd)"

lock="$project/.oxplow/instance.lock"
if [ -e "$lock" ] && holder="$(lsof -t "$lock" 2>/dev/null)" && [ -n "$holder" ]; then
  echo "run-dev: oxplow is running on $project (pid $(echo $holder)); quit it first." >&2
  exit 1
fi

# A headless host on this home (`oxplow host serve`) keeps the app's own host
# from starting: say so before the build.
home="${OXPLOW_HOME:-$HOME/Library/Application Support/net.voxland.oxplow}"
if [ -f "$home/host.json" ] && grep -q '"for_app": false' "$home/host.json" 2>/dev/null; then
  pid="$(sed -n 's/.*"pid": *\([0-9]*\).*/\1/p' "$home/host.json")"
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    echo "run-dev: a headless host (pid $pid) runs for $home; stop it (oxplow-host stop) or set another OXPLOW_HOME." >&2
    exit 1
  fi
fi

cd "$repo"
echo "run-dev: building" >&2
bun run build:dev

if [ "$deploy" = 1 ]; then
  echo "run-dev: deploying extensions" >&2
  cargo run -q -p oxplow-dev -- --project "$project" extension deploy
fi

run="$repo/target/dev-run"
mkdir -p "$run"
for name in oxplow oxplow-daemon oxplow-script-worker oxplow-host; do
  # A clone where the filesystem has them (APFS), a copy elsewhere; in
  # place by rename, so a half-written file is never there.
  cp -c "$repo/target/debug/$name" "$run/.$name.new" 2>/dev/null ||
    cp "$repo/target/debug/$name" "$run/.$name.new"
  mv -f "$run/.$name.new" "$run/$name"
done

echo "run-dev: starting oxplow on $project" >&2
# shellcheck disable=SC2086 # the flags are words
exec "$run/oxplow" $app_flags "$project"
