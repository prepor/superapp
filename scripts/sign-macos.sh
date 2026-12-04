#!/usr/bin/env bash
# Signs a macOS Superapp binary with a stable bundle identifier (`dev.superapp.v2`) and the
# user's Apple Development certificate so macOS Login Keychain ACLs match across EVERY rebuild
# (no repeated password prompts after clicking "Always Allow" once!).
#
# Usage:
#   ./scripts/sign-macos.sh target/release/superapp-desktop
#
# Override identity explicitly with SUPERAPP_CODESIGN_ID="<SHA1 or Common Name>".
# Silently no-ops (exit 0) on non-macOS or if no valid Apple Development / Developer ID cert exists.

set -euo pipefail

BIN_PATH="${1:-}"
if [ -z "$BIN_PATH" ] || [ ! -f "$BIN_PATH" ]; then
  echo "Usage: $0 <path-to-macos-binary>" >&2
  exit 2
fi

if [ "$(uname -s)" != "Darwin" ]; then
  exit 0
fi

IDENTIFIER="${SUPERAPP_BUNDLE_ID:-dev.superapp.v2}"
IDENTITY="${SUPERAPP_CODESIGN_ID:-}"

if [ -z "$IDENTITY" ]; then
  # Pick a deterministic stable code-signing certificate:
  # 1. Personal "Apple Development:" cert (excluding "Created via API" if a personal one exists)
  # 2. Any "Apple Development:" cert
  # 3. Any "Developer ID Application:" cert
  IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
  IDENTITY="$(printf '%s\n' "$IDENTITIES" \
    | grep '"Apple Development:' \
    | grep -v 'Created via API' \
    | head -n 1 \
    | awk '{print $2}' || true)"
  if [ -z "$IDENTITY" ]; then
    IDENTITY="$(printf '%s\n' "$IDENTITIES" \
      | grep -E '"(Apple Development|Developer ID Application):' \
      | head -n 1 \
      | awk '{print $2}' || true)"
  fi
fi

if [ -z "$IDENTITY" ]; then
  echo "sign-macos: no valid Apple Development / Developer ID certificate found; leaving ad-hoc signature." >&2
  exit 0
fi

codesign --force --sign "$IDENTITY" --identifier "$IDENTIFIER" "$BIN_PATH"
echo "Signed $BIN_PATH (id=$IDENTIFIER, identity=$IDENTITY)"
