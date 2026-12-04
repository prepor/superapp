#!/bin/sh
# Cargo target runner for macOS (configured in `.cargo/config.toml`).
# Auto-signs `superapp-desktop` with a stable Apple Development identity before launch so
# `cargo run -p superapp-desktop` never triggers repeated macOS Keychain prompts across rebuilds.
# Test binaries (`superapp_desktop-<hash>`, etc.) skip signing and `exec` immediately.

set -eu

bin="$1"
shift

case "${bin##*/}" in
  superapp-desktop)
    script_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
    "$script_dir/sign-macos.sh" --if-needed "$bin" >&2
    ;;
esac

exec "$bin" "$@"
