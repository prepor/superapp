# superapp v2

A keyboard-first, touch-ready personal operating environment built on six composable UI bricks, true monochrome typography, a shared pure-Rust engine, native [GPUI](https://gpui.rs/) on macOS, and Jetpack Compose on Samsung Galaxy Fold 8.

Read the full specification in [docs/DESIGN.md](docs/DESIGN.md).

## Running & Verifying

```sh
# Run full verification gate (adds scripts/zig-wrapper + mise Zig 0.15.2 for libghostty-vt on macOS)
./scripts/verify.sh --fast

# Launch borderless macOS desktop app (auto-signed via .cargo/config.toml so Keychain never re-prompts)
PATH="$PWD/scripts/zig-wrapper:$PATH" cargo run -p superapp-desktop

# Or build & launch release desktop app directly
./scripts/run-desktop.sh

# Run full headless E2E verification suite (no window required)
cargo run -p superapp-desktop -- --headless

# Benchmark live Overview zoom & Sidebar slide FPS (target: >= 60 FPS / <= 16.67ms)
cargo run --release -p superapp-desktop -- --bench-overview
cargo run --release -p superapp-desktop -- --bench-sidebar

# Run Rust unit tests & strict lints
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Build, test, or deploy Android APK for Samsung Galaxy Fold 8
./android-v2.sh build
./android-v2.sh test
./android-v2.sh run
```

## Workspace Layout

- `assets/` — Custom monochrome Superapp v2 app icon (`icon.svg`, `icon_512.png`, `icon_1024.png`, `icon.icns`).
- `docs/DESIGN.md` — First-principles v2 specification, invariants, and low-level engineering laws.
- `crates/core/` — Pure framework-agnostic domain model: six-brick UI IR, reusable `ListView` + `@tag` query engine, `Locus` + live Sidebar, 12-unit layout math, exact critically damped `Spring`, `EffectLog` + `FakeClock`, `NavHistory`, `PanelContext`, and `HeadlessSession` E2E runner.
- `crates/terminal/` — Desktop-only (macOS) Ghostty VT (`libghostty-vt = "=0.2.1"`, built via `mise.toml` `zig = "0.15.2"` + `scripts/zig-wrapper`) + `portable-pty` terminal engine with light monochrome ANSI palette, mouse reporting, OSC 8/plain links, bounded Find, and process-group reaping (strictly excluded from Android builds).
- `crates/desktop/` — Native macOS GPUI prototype: borderless non-native fullscreen, Dock icon installer, true monochrome renderer, selectable text, live right 1/3 sidebar, smooth GPU-scaled Overview with DnD, `Ctrl+Tab` MRU switcher, and shared footer.
- `crates/android-jni/` — Panic-safe Rust JNI bridge (`libsuperapp_android.so`) exposing typed JSON commands and deduplicated `AppSnapshot`s to Android.
- `android/` — Galaxy Fold 8 Jetpack Compose shell (Cover `1×4u` & Inner `2×4u` hinge-straddling stages, live GPU Overview zoom + DnD, vertical dots-rail Sidebar, MRU switcher, zero `material3`) plus JVM unit tests.
- `third_party/gpui/` — Patched GPUI `0.2.2` with Metal `ScaledSubtree` RGSS zoom and borderless `flagsChanged:` forwarding.
