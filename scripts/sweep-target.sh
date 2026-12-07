#!/bin/sh
# Keep `target/` bounded. Cargo never deletes an artifact: every dependency
# change gives a crate a new hash beside the old one, so a busy worktree grew
# from ~23 GB of working set to 59 GB of mostly dead copies in a day, and
# three worktrees filled the disk. (Incremental caches were most of that; the
# dev profile no longer makes them.) cargo-sweep drops artifacts of
# toolchains no longer installed, then the oldest until `target/` is under
# the cap. The
# cap has to stay above one worktree's working set as cargo-sweep counts it, a
# full test + clippy + coverage + binary build plus the stale copies that gather
# between sweeps: 64 GiB by a day's work, measured with `cargo sweep --maxsize
# <cap> --dry-run`. Above the cap it removes the oldest first, and the oldest are the third-party
# dependencies, which are live and the slowest to build: a 30 GB cap made a run
# rebuild them every 30 minutes (470 of a full run's 1,068 s). When the disk
# runs short, `cargo clean` a worktree that isn't in use.
#
#   scripts/sweep-target.sh          # at most every 30 minutes (the test
#                                    # and lint runs call it this way)
#   scripts/sweep-target.sh --now    # now (`bun run clean:target`)
cd "$(dirname "$0")/.."
CAP=80GB
STAMP=target/.sweep-stamp
if ! command -v cargo-sweep >/dev/null 2>&1; then
  echo "sweep-target: cargo-sweep isn't installed, so target/ grows unbounded (cargo install cargo-sweep --locked)" >&2
  exit 0
fi
if [ "$1" != "--now" ] && [ -f "$STAMP" ] && [ -z "$(find "$STAMP" -mmin +30)" ]; then
  exit 0
fi
mkdir -p target
cargo sweep --installed >/dev/null 2>&1
cargo sweep --maxsize "$CAP" 2>&1 | grep -i "cleaned" >&2
touch "$STAMP"
exit 0
