#!/usr/bin/env bash
# Build (release by default, pass --debug for debug), sign with stable macOS identity so
# Keychain never re-prompts across rebuilds, and launch Superapp Desktop.
#
# Usage:
#   ./scripts/run-desktop.sh
#   ./scripts/run-desktop.sh --debug

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$ROOT_DIR/scripts/zig-wrapper:$HOME/.cargo/bin:$PATH"

PROFILE="release"
if [ "${1:-}" = "--debug" ]; then
  PROFILE="debug"
  shift
fi

if [ "$PROFILE" = "release" ]; then
  cargo +stable build --release -p superapp-desktop --offline --locked
  BIN="./target/release/superapp-desktop"
else
  cargo +stable build -p superapp-desktop --offline --locked
  BIN="./target/debug/superapp-desktop"
fi

./scripts/sign-macos.sh --if-needed "$BIN"
pkill -x superapp-desktop 2>/dev/null || true
exec "$BIN" "$@"
