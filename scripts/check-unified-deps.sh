#!/bin/sh
# Fails when the oxplow-unified-deps crate is stale (a dependency or a
# feature changed and `cargo hakari generate` didn't run), or a crate doesn't
# depend on it. CI runs it, and `bun run lint:collect` before its long build.
set -e
cd "$(dirname "$0")/.."
if ! command -v cargo-hakari >/dev/null 2>&1; then
  echo "cargo-hakari isn't installed: the unified-deps crate isn't checked (cargo install cargo-hakari --locked)" >&2
  # CI installs it, so there a missing one is a broken check.
  [ -z "${CI:-}" ]
  exit
fi
if ! cargo hakari generate --diff || ! cargo hakari manage-deps --dry-run; then
  echo "the unified-deps crate is stale: run \`cargo hakari generate\` and \`cargo hakari manage-deps\`" >&2
  exit 1
fi
