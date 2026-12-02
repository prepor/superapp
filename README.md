# superapp v2

A keyboard-first, touch-ready personal operating environment built on six composable UI bricks, true monochrome typography, and native [GPUI](https://gpui.rs/).

Read the full specification in [docs/DESIGN.md](docs/DESIGN.md).

## Running

```sh
# Launch borderless desktop prototype
cargo run -p superapp-desktop

# Run full headless E2E verification suite (no window required)
cargo run -p superapp-desktop -- --headless

# Benchmark live Overview zoom FPS (target: 60 FPS / <= 16.67ms frame budget)
cargo run --release -p superapp-desktop -- --bench-overview

# Run unit tests & strict lints
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Workspace Layout

- `assets/` — Custom monochrome Superapp v2 app icon (`icon.svg`, `icon_512.png`, `icon_1024.png`, `icon.icns`).
- `docs/DESIGN.md` — Organized v2 specification.
- `crates/core/` — Pure framework-agnostic domain model: six-brick UI IR, reusable `ListView`, `Locus` + live Sidebar, 12-unit layout math, critically damped `Spring`, `EffectLog` + `FakeClock`, `NavHistory`, `PanelContext`, and `HeadlessSession` E2E runner.
- `crates/desktop/` — Native GPUI prototype: borderless non-native fullscreen, Dock icon installer, true monochrome renderer, selectable text, live right 1/3 sidebar, smooth zoom-out Overview with DnD, and shared footer.
