#!/usr/bin/env bash
# Unified deterministic verification gate for Superapp v2 (see docs/TESTING.md).
#
# Usage:
#   ./scripts/verify.sh            # --fast (Layers 1 + 2 + 3 GPUI + JNI + clippy default & test-harness)
#   ./scripts/verify.sh --fast     # Layers 1 + 2 + 3 GPUI + JNI + clippy (target <15s incremental)
#   ./scripts/verify.sh --desktop  # --fast + Layer 4 debug --headless & --smoke-window
#   ./scripts/verify.sh --android  # Android JNI + Kotlin JVM tests + release arm64 .so build/copy + assembleDebug
#   ./scripts/verify.sh --full     # --fast + --android + release desktop build + release Layer 4 (--headless, --smoke-window, --bench-overview) + cargo tree & sentinel guards
#   ./scripts/verify.sh --live     # Opt-in live account smoke (requires SUPERAPP_LIVE_TEST=1)

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$ROOT_DIR/scripts/zig-wrapper:$HOME/.cargo/bin:$PATH"
CARGO="${CARGO_BIN:-cargo}"
CARGO_TOOLCHAIN="+stable"
SENTINEL="SUPERAPP_TEST_HARNESS_LINKED_DO_NOT_SHIP"

MODE="fast"
for arg in "$@"; do
  case "$arg" in
    --fast) MODE="fast" ;;
    --desktop) MODE="desktop" ;;
    --android) MODE="android" ;;
    --full) MODE="full" ;;
    --live) MODE="live" ;;
    -h|--help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown flag: $arg" >&2
      exit 2
      ;;
  esac
done

TOTAL_START="$(date +%s)"
STEP_SUMMARY=()

run_step() {
  local name="$1"
  shift
  echo ""
  echo "==> [$name]"
  local t0
  t0="$(date +%s)"
  "$@"
  local t1
  t1="$(date +%s)"
  local dt=$((t1 - t0))
  STEP_SUMMARY+=("  [PASS ${dt}s] $name")
}

# Portable bounded-timeout runner for GUI smoke/bench binaries (fails closed if a window hangs).
run_with_timeout() {
  local secs="$1"
  shift
  "$@" &
  local pid=$!
  local elapsed=0
  while kill -0 "$pid" 2>/dev/null; do
    if [ "$elapsed" -ge "$secs" ]; then
      echo "FAIL: command timed out after ${secs}s: $*" >&2
      kill -TERM "$pid" 2>/dev/null || true
      sleep 1
      kill -KILL "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      return 124
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done
  wait "$pid"
}

# Run a cargo test command and fail closed if 0 tests actually ran (catches typos in filters/names).
run_cargo_test_nonempty() {
  local label="$1"
  shift
  local tmp_log
  tmp_log="$(mktemp)"
  if ! "$CARGO" "$CARGO_TOOLCHAIN" test "$@" --offline --locked | tee "$tmp_log"; then
    rm -f "$tmp_log"
    echo "FAIL: $label" >&2
    return 1
  fi
  local passed_sum
  passed_sum="$(grep -Eo '[0-9]+ passed' "$tmp_log" | awk '{s+=$1} END {print s+0}')"
  rm -f "$tmp_log"
  if [ "$passed_sum" -le 0 ]; then
    echo "FAIL: $label ran 0 passing tests (fail-closed guard against vacuous/empty suite)" >&2
    return 1
  fi
  echo "Verified $passed_sum passing tests in $label."
}

# Fail-closed check that SENTINEL is absent from a release binary (captures strings to temp file
# so SIGPIPE under `set -o pipefail` can never mask or corrupt the exit code).
check_no_test_harness_sentinel() {
  local bin_path="$1"
  if [ ! -f "$bin_path" ]; then
    echo "FAIL: expected release artifact missing: $bin_path" >&2
    return 1
  fi
  local tmp_strings
  tmp_strings="$(mktemp)"
  if ! strings "$bin_path" > "$tmp_strings"; then
    rm -f "$tmp_strings"
    echo "FAIL: strings failed on $bin_path" >&2
    return 1
  fi
  if [ ! -s "$tmp_strings" ]; then
    rm -f "$tmp_strings"
    echo "FAIL: strings returned empty output for $bin_path" >&2
    return 1
  fi
  if grep -Fq "$SENTINEL" "$tmp_strings"; then
    rm -f "$tmp_strings"
    echo "SECURITY VIOLATION: test-harness sentinel ($SENTINEL) found inside $bin_path!" >&2
    return 1
  fi
  rm -f "$tmp_strings"
  echo "Binary sentinel check passed: $bin_path is clean."
}

run_smoke_window_binary() {
  local bin_path="$1"
  local tmp_out
  tmp_out="$(mktemp)"
  if ! run_with_timeout 25 "$bin_path" --smoke-window > "$tmp_out" 2>&1; then
    cat "$tmp_out" >&2
    rm -f "$tmp_out"
    echo "FAIL: --smoke-window exited non-zero or timed out ($bin_path)" >&2
    return 1
  fi
  cat "$tmp_out"
  if ! grep -Fq "SMOKE_WINDOW_OK:" "$tmp_out" \
    || ! grep -Fq "m_toggle=ok" "$tmp_out" \
    || ! grep -Fq "painted_images=26" "$tmp_out" \
    || ! grep -Fq "vermilion=160x120" "$tmp_out" \
    || ! grep -Fq "gpu_readback_bgra=" "$tmp_out" \
    || ! grep -Fq "tall_tile=64x4600" "$tmp_out" \
    || ! grep -Fq "tiles=24/24" "$tmp_out"; then
    rm -f "$tmp_out"
    echo "FAIL: --smoke-window output missing required real Metal image/pixel/key assertions!" >&2
    return 1
  fi
  rm -f "$tmp_out"
}

run_fast_gate() {
  run_step "Layer 1: superapp-core unit & state-machine tests" \
    run_cargo_test_nonempty "superapp-core" -p superapp-core

  run_step "Layer 1: superapp-storage unit tests (unified SQLite, read-only guard, schema validator)" \
    run_cargo_test_nonempty "superapp-storage" -p superapp-storage

  run_step "Layer 1: superapp-files unit tests (safe disk ops, hayro PDF, preview, watcher, undo)" \
    run_cargo_test_nonempty "superapp-files" -p superapp-files

  run_step "Layer 1/2: superapp-sync unit & adversarial convergence suite" \
    run_cargo_test_nonempty "superapp-sync" -p superapp-sync

  run_step "Layer 1: superapp-accounts shared Google OAuth & accounts schema tests" \
    run_cargo_test_nonempty "superapp-accounts" -p superapp-accounts --features test-harness

  run_step "Layer 1: superapp-rich-html unit tests (shared HTML sanitization, base URL & inline media)" \
    run_cargo_test_nonempty "superapp-rich-html" -p superapp-rich-html

  run_step "Layer 1: superapp-mail unit tests (HTML/SSRF/DB/MIME)" \
    run_cargo_test_nonempty "superapp-mail --lib" -p superapp-mail --lib

  run_step "Layer 1/2: superapp-notes SQLite, FTS5, SyncTx & NotesEngine suite" \
    run_cargo_test_nonempty "superapp-notes" -p superapp-notes

  run_step "Layer 1: superapp-calendar unit tests (IANA TZ/DST, HTML, SQLite schema parity)" \
    run_cargo_test_nonempty "superapp-calendar --lib" -p superapp-calendar --lib

  run_step "Layer 1/2: superapp-rss unit, DB, FTS5, OPML, discovery & sync convergence suite" \
    run_cargo_test_nonempty "superapp-rss" -p superapp-rss --features test-harness

  run_step "Layer 1/2: superapp-custom-panels QuickJS-NG runtime, DB, check & hot-reload suite" \
    run_cargo_test_nonempty "superapp-custom-panels" -p superapp-custom-panels

  run_step "Layer 1/2: superapp-agents unit & Mock Anthropic Claude 5.5 SSE E2E suite" \
    run_cargo_test_nonempty "superapp-agents" -p superapp-agents

  run_step "Layer 1/2: superapp-terminal VT engine & real-PTY suite" \
    run_cargo_test_nonempty "superapp-terminal" -p superapp-terminal

  run_step "Layer 1: superapp-android-jni unit & golden tests (production feature set)" \
    run_cargo_test_nonempty "superapp-android-jni --lib (default)" -p superapp-android-jni --lib

  run_step "Layer 1: superapp-android-jni unit tests (test-harness clock & dwell)" \
    run_cargo_test_nonempty "superapp-android-jni --lib (test-harness)" -p superapp-android-jni --lib --features test-harness

  run_step "Layer 2: superapp-mail mock JMAP/Gmail/Media integration suite" \
    run_cargo_test_nonempty "superapp-mail --test suite" -p superapp-mail --test suite --features test-harness

  run_step "Layer 2: superapp-calendar mock Google Calendar v3 integration suite" \
    run_cargo_test_nonempty "superapp-calendar --test suite" -p superapp-calendar --test suite --features test-harness

  run_step "Layer 2: superapp-android-jni live MailEngine bridge test" \
    run_cargo_test_nonempty "superapp-android-jni --test mail_bridge" -p superapp-android-jni --test mail_bridge --features test-harness

  run_step "Layer 3: superapp-desktop unit tests" \
    run_cargo_test_nonempty "superapp-desktop --lib" -p superapp-desktop --lib

  run_step "Layer 3: GPUI VisualTestContext scroll matrix & full-stack mail E2E" \
    run_cargo_test_nonempty "superapp-desktop --test suite" -p superapp-desktop --test suite --features test-harness

  run_step "Static gate: cargo clippy (production non-test-harness default)" \
    "$CARGO" "$CARGO_TOOLCHAIN" clippy -p superapp-core -p superapp-storage -p superapp-files -p superapp-sync -p superapp-accounts -p superapp-rich-html -p superapp-mail -p superapp-notes -p superapp-calendar -p superapp-rss -p superapp-custom-panels -p superapp-agents -p superapp-terminal -p superapp-desktop -p superapp-android-jni --lib --bins --offline --locked -- -D warnings

  run_step "Static gate: cargo clippy (all targets + test-harness + test-support)" \
    bash -c '
      set -euo pipefail
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-core -p superapp-storage -p superapp-files -p superapp-sync -p superapp-notes -p superapp-agents -p superapp-terminal -p mail-test-support -p calendar-test-support --all-targets --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-accounts --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-rich-html --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-rss --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-custom-panels --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-mail --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-calendar --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-desktop --all-targets --features test-harness --offline --locked -- -D warnings
      "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" clippy -p superapp-android-jni --all-targets --features test-harness --offline --locked -- -D warnings
    '
}

run_debug_desktop_gate() {
  run_step "Layer 4 (debug): build & sign superapp-desktop" \
    bash -c 'set -euo pipefail; "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" build -p superapp-desktop --offline --locked && ./scripts/sign-macos.sh ./target/debug/superapp-desktop'

  run_step "Layer 4 (debug): superapp-desktop --headless built-in suite" \
    ./target/debug/superapp-desktop --headless

  run_step "Layer 4 (debug): superapp-desktop --smoke-window (native Metal + NSEvent + pixel check)" \
    run_smoke_window_binary ./target/debug/superapp-desktop
}

run_android_gate() {
  local java_home="${JAVA_HOME:-/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home}"
  local android_home="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
  local gradle_bin="${GRADLE_BIN:-}"
  if [ -z "$gradle_bin" ]; then
    gradle_bin="$(find "$HOME/.gradle/wrapper/dists" -name gradle -type f -path '*/bin/gradle' 2>/dev/null | head -n 1 || true)"
  fi
  if [ -z "$gradle_bin" ] && [ -x "$ROOT_DIR/android/gradlew" ]; then
    gradle_bin="$ROOT_DIR/android/gradlew"
  fi
  if [ -z "$gradle_bin" ]; then
    echo "FAIL: Gradle binary not found (set GRADLE_BIN)" >&2
    return 1
  fi

  run_step "Layer 1/3 Android: Kotlin strict DTO roundtrip + scroll/image math JVM tests" \
    env JAVA_HOME="$java_home" ANDROID_HOME="$android_home" \
      "$gradle_bin" -p android testDebugUnitTest --offline

  # Fail closed if Android arm64 Rust target or NDK toolchain is missing!
  if ! rustup target list --installed --toolchain stable 2>/dev/null | grep -Fq "aarch64-linux-android"; then
    echo "FAIL: rustup target aarch64-linux-android is not installed for +stable" >&2
    return 1
  fi
  local ndk_cc
  ndk_cc="$(find "$android_home/ndk" -name aarch64-linux-android31-clang 2>/dev/null | head -n 1 || true)"
  local ndk_ar
  ndk_ar="$(find "$android_home/ndk" -name llvm-ar 2>/dev/null | head -n 1 || true)"
  if [ -z "$ndk_cc" ] || [ -z "$ndk_ar" ]; then
    echo "FAIL: Android NDK clang/llvm-ar not found under $android_home/ndk" >&2
    return 1
  fi

  local ndk_toolchain
  ndk_toolchain="$(dirname "$(dirname "$ndk_cc")")"
  run_step "Android release JNI build: libsuperapp_android.so (aarch64-linux-android)" \
    env CC_aarch64_linux_android="$ndk_cc" AR_aarch64_linux_android="$ndk_ar" \
      CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk_cc" \
      LIBCLANG_PATH="$ndk_toolchain/lib" \
      BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$ndk_toolchain/sysroot -target aarch64-linux-android31" \
      "$CARGO" "$CARGO_TOOLCHAIN" build --release -p superapp-android-jni --target aarch64-linux-android --offline --locked

  run_step "Android jniLibs install & APK build: copy arm64 .so + assembleDebug" \
    bash -c '
      set -euo pipefail
      mkdir -p android/app/src/main/jniLibs/arm64-v8a
      cp target/aarch64-linux-android/release/libsuperapp_android.so android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so
      env JAVA_HOME="'"$java_home"'" ANDROID_HOME="'"$android_home"'" \
        "'"$gradle_bin"'" -p android assembleDebug --offline
    '
}

run_release_security_guards() {
  run_step "Release guard: cargo tree verifies test-harness & mail-test-support excluded (desktop + Android)" \
    bash -c '
      set -euo pipefail
      check_tree() {
        local label="$1"
        shift
        local tmp_tree
        tmp_tree="$(mktemp)"
        if ! "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" tree "$@" -e features,no-dev --offline --locked > "$tmp_tree"; then
          rm -f "$tmp_tree"
          echo "FAIL: cargo tree failed for $label" >&2
          exit 1
        fi
        if [ ! -s "$tmp_tree" ]; then
          rm -f "$tmp_tree"
          echo "FAIL: cargo tree produced empty output for $label" >&2
          exit 1
        fi
        if grep -Eq "test-harness|mail-test-support|test-support" "$tmp_tree"; then
          rm -f "$tmp_tree"
          echo "SECURITY VIOLATION: $label release feature graph pulls test-harness, test-support, or mail-test-support!" >&2
          exit 1
        fi
        rm -f "$tmp_tree"
      }
      check_tree "superapp-desktop (host)" -p superapp-desktop
      check_tree "superapp-android-jni (host)" -p superapp-android-jni
      check_tree "superapp-android-jni (aarch64-linux-android)" -p superapp-android-jni --target aarch64-linux-android
      check_android_no_terminal() {
        local label="$1"
        shift
        local tmp_tree
        tmp_tree="$(mktemp)"
        if ! "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" tree "$@" -e features,no-dev --offline --locked > "$tmp_tree"; then
          rm -f "$tmp_tree"
          echo "FAIL: cargo tree failed for $label" >&2
          exit 1
        fi
        if grep -Eq "superapp-terminal|libghostty|portable-pty" "$tmp_tree"; then
          rm -f "$tmp_tree"
          echo "PLATFORM VIOLATION: $label pulls desktop-only terminal dependencies!" >&2
          exit 1
        fi
        rm -f "$tmp_tree"
      }
      check_android_no_terminal "superapp-android-jni (host)" -p superapp-android-jni
      check_android_no_terminal "superapp-android-jni (aarch64-linux-android)" -p superapp-android-jni --target aarch64-linux-android
      echo "cargo tree verified: zero test-harness / test-support / mail-test-support, and zero terminal deps on Android."
    '

  run_step "Release build: superapp-desktop --release (signed)" \
    bash -c 'set -euo pipefail; "'"$CARGO"'" "'"$CARGO_TOOLCHAIN"'" build --release -p superapp-desktop --offline --locked && ./scripts/sign-macos.sh ./target/release/superapp-desktop'

  run_step "Release Layer 4: ./target/release/superapp-desktop --headless" \
    ./target/release/superapp-desktop --headless

  run_step "Release Layer 4: ./target/release/superapp-desktop --smoke-window (native Metal + NSEvent + pixel check)" \
    run_smoke_window_binary ./target/release/superapp-desktop

  run_step "Release Layer 4: ./target/release/superapp-desktop --bench-overview (bounded 25s)" \
    run_with_timeout 25 ./target/release/superapp-desktop --bench-overview

  run_step "Release guard: test-harness sentinel strictly absent from release desktop & Android binaries" \
    bash -c '
      set -euo pipefail
      '"$(declare -f check_no_test_harness_sentinel)"'
      SENTINEL="'"$SENTINEL"'"
      check_no_test_harness_sentinel target/release/superapp-desktop
      check_no_test_harness_sentinel target/aarch64-linux-android/release/libsuperapp_android.so
      check_no_test_harness_sentinel android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so
    '
}

case "$MODE" in
  fast)
    run_fast_gate
    ;;
  desktop)
    run_fast_gate
    run_debug_desktop_gate
    ;;
  android)
    run_step "Layer 1: superapp-android-jni golden & clock tests" \
      bash -c '
        set -euo pipefail
        '"$(declare -f run_cargo_test_nonempty)"'
        CARGO="'"$CARGO"'"
        CARGO_TOOLCHAIN="'"$CARGO_TOOLCHAIN"'"
        run_cargo_test_nonempty "superapp-android-jni --lib (default)" -p superapp-android-jni --lib
        run_cargo_test_nonempty "superapp-android-jni --lib (test-harness)" -p superapp-android-jni --lib --features test-harness
      '
    run_android_gate
    ;;
  full)
    run_fast_gate
    run_android_gate
    run_release_security_guards
    ;;
  live)
    if [ "${SUPERAPP_LIVE_TEST:-0}" != "1" ]; then
      echo "Refusing to run live network tests without SUPERAPP_LIVE_TEST=1" >&2
      exit 2
    fi
    echo "Live smoke mode: checking local live mail.db health..."
    LIVE_DB="$HOME/Library/Application Support/dev.superapp.v2/mail.db"
    if [ ! -f "$LIVE_DB" ]; then
      echo "No live mail.db found at $LIVE_DB" >&2
      exit 1
    fi
    sqlite3 "$LIVE_DB" "PRAGMA user_version; SELECT id, provider, backfill_done, resync_active, remote_total, last_error, (SELECT count(*) FROM threads WHERE account_id = accounts.id) AS local_threads, (SELECT count(*) FROM messages WHERE account_id = accounts.id) AS local_messages FROM accounts;"
    ;;
esac

TOTAL_END="$(date +%s)"
echo ""
echo "========================================"
echo "SUPERAPP VERIFY ($MODE) PASSED in $((TOTAL_END - TOTAL_START))s"
printf '%s\n' "${STEP_SUMMARY[@]}"
echo "========================================"
