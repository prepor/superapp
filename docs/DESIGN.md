# Superapp v2 — Agent-First Architecture & Design Reference

> **Audience**: Written **for future AI agents first** (and human engineers second). Read this document end-to-end before modifying `crates/core`, `crates/desktop`, `third_party/gpui`, `crates/android-jni`, or `android/`. Every invariant, architectural boundary, build command, and hard-won gotcha in this repo is documented here so you never have to rediscover them.

---

## 1. Mission, Scope & Hard Constraints

Superapp v2 is a personal power-user operating environment built from scratch on git branch **`v2`** (preserving v1 untouched on `main`). It shares a **single pure-Rust core** (`crates/core`) across exactly **two native targets**:

1. **macOS Desktop** (`crates/desktop` + minimally patched vendored `third_party/gpui` `0.2.2`, Metal GPU, 120 FPS ProMotion).
2. **Android — Samsung Galaxy Fold 8 ONLY** (`crates/android-jni` + `android/`, native Kotlin + Jetpack Compose + `androidx.window:1.5.0`, `arm64-v8a` only).
   - **Do NOT add generic phone/tablet layouts, Material3, or non-Fold breakpoints.** Android UX is designed exclusively for Galaxy Fold 8's two postures: **Cover (`1 × 4u`)** and **Inner (`2 × 4u`)**.

### Workspace & Git Rules
- Active branch is **`v2`** (orphan branch). Never merge `main` into `v2` or import v1 code.
- Untracked `.claude/` exists in the workspace root — **never stage, commit, or delete `.claude/`**.
- `crates/core` has **zero default dependencies** (desktop builds `superapp-core` with zero crates!). `serde` is strictly an **optional feature** enabled only by `crates/android-jni`. Keep `crates/core` completely platform- and UI-framework-agnostic.

---

## 2. Non-Negotiable Visual Identity & UX Invariants

Violating any of these breaks the core product identity:

1. **True Monochrome Light Only** — Dark mode is intentionally omitted. Exact palette tokens (`crates/desktop/src/theme.rs` & `android/.../Theme.kt`):
   - Canvas: `#F2F2F2` · Panel Surface: `#FFFFFF` · Preview Surface: `#FAFAFA` · Inset: `#F4F4F4` · Cursor: `#EBEBEB` · Hover: `#F7F7F7`
   - Ink: `#111111` · Ink Secondary: `#555555` · Ink Muted: `#8A8A8A` · Ink Inverse: `#FFFFFF`
   - Border: `#DCDCDC` · Border Subtle: `#EAEAEA` · Border Focused: `#111111` · Border Preview: `#C4C4C4`
   - Footer Bg: `#FAFAFA` · Tag Bg: `#EEEEEE`
2. **Surgical Color Accents ONLY**:
   - **Vermilion (`#D9381E`)**: destructive actions, close-drop confirmation, filter syntax errors, urgent global alerts.
   - **Signal Blue (`#1A56DB`)**: tiny unread indicator dot ONLY.
3. **Zero Top Bar, Zero Per-Panel Titlebars**:
   - macOS runs borderless non-native fullscreen covering the display's visible frame with zero OS chrome.
   - Android runs edge-to-edge under system status/nav bars with zero app bar.
   - Panels breathe directly into oversized Windows Phone-inspired light display typography (`Header` brick).
   - **Never duplicate the focused panel title** in the bottom bar or below panels (panel chain indicator uses monochrome dots only).
4. **Single Persistent Bar (Bottom Action Bar ONLY)**:
   - Left side: panel actions (`Focused`, and on Desktop / Fold Inner `Focused › Preview`).
   - Right side: strictly reserved for **global errors / actionable global alerts** (NEVER ephemeral text toasts!), plus compact navigation/system triggers (`?` on Desktop; Sidebar dots, `1/N` Locus pill, `+` on Fold 8).
5. **No Checkboxes in Lists**: Multi-selection uses a crisp `3px`/`3dp` solid `#111111` left ink rail inside row padding (zero text shift).
6. **All Prose Is Selectable by Default**: `Text`, `Feed`, `Meta`, and `Header` content supports native text selection & copy (`Cmd+C` / Android `SelectionContainer`).
7. **Hard 60 FPS Performance Budget (`≤ 16.67ms` frame budget, 120Hz headroom)**:
   - Animations must NEVER trigger per-frame data rebuilds, text reflow, or full-tree Compose recomposition.
   - Overview zoom MUST be **continuous live-panel GPU scaling** — ZERO blur effects, ZERO modal crossfades, ZERO static placeholders.

---

## 3. Repository & Module Map

```
                         ┌──────────────────────────────────────────┐
                         │        crates/core (pure Rust)           │
                         │ ShellState · 6 Bricks · ListView Engine  │
                         │  Locus · Hierarchy · Spring · Effects    │
                         └──────────────┬──────────────┬────────────┘
                                        │              │ (feature = "serde")
                         ┌──────────────▼───────┐  ┌───▼────────────────────┐
                         │    crates/desktop    │  │   crates/android-jni   │
                         │  GPUI 0.2.2 + Metal  │  │ libsuperapp_android.so │
                         │  (third_party/gpui)  │  │  JSON snapshot/command │
                         └──────────────────────┘  └───────────┬────────────┘
                                                               │ JNI
                                                   ┌───────────▼────────────┐
                                                   │   android/ (Compose)   │
                                                   │  Galaxy Fold 8 ONLY    │
                                                   │  Cover 1×4u / In 2×4u  │
                                                   └────────────────────────┘
```

### Shared Rust Core (`crates/core/src/`)
| File | Responsibility |
|---|---|
| `lib.rs` | Crate root re-exports (no external deps unless `--features serde`). |
| `ui.rs` | The 6 composable UI bricks (`UiBrick`: `Header`, `ListView`, `Meta`, `Text`, `Feed`, `Editor`), `PanelView`, `FooterSnapshot`, `PanelAction`, `ActionTone`. |
| `listview.rs` | Universal `ListView` engine: inline query parser (`@tag`, `@tag:val`, `@not:tag`, quoted values, diagnostics), `@` autocomplete, anchor-based multi-select (`marks`), hidden-marks band, stable cursor, post-mutation row retention. |
| `panel.rs` | `PanelInstance`, `PanelKey`, `PanelContext`, local panel undo/redo stacks, brick projection (`render_view`). |
| `hierarchy.rs` | Linear panel chain (`Parent → Child → Grandchild`, max 1 child per panel), focus/preview indices, subtree detach/close (`close_panel` returns `(detached_ids, survives)`). |
| `locus.rs` | Anonymous numbered spatial workspace (`LocusId`): one `main: Hierarchy` + `sidebar: Vec<Hierarchy>` with `active_sidebar`, `sidebar_open`, `focus_region`. |
| `layout.rs` | Desktop 12-unit horizontal strip solver (`4..=12` units, camera clamping) + `FoldPosture` (`CoverSingle4u` / `InnerDual4u`) & `compute_fold_stage_layout`. |
| `state.rs` | Central `ShellState` state machine: panel open/preview/focus/close, `relocate_panel`, `cleanup_locus_after_detach`, `locus_mru` (`Ctrl+Tab` / recent switch), Overview, Launcher, Filter focus/blur (`blur_all_list_filters`, `blur_list_filter`), Global Alerts, Nav History, seeded demo stores. |
| `apps.rs` | Seeded personal apps & stores built purely from the 6 bricks: Mail (Inbox/Threads/Drafts), Files, Contacts, Notes (live Editor + backlinks), Roadmap/Checklist, SQL Tables/Queries, Agents, Effects Log (`system.effects`). |
| `effects.rs` | Isolated side-effect ledger (`EffectLog`, `EffectRecord`, `EffectKind`: `CopyToClipboard`, `SendMail`, `SaveNote`, `ArchiveThreads`, `DeleteFiles`, retry/inspect). |
| `history.rs` | Dedicated Navigational History (`NavHistory`, `NavEventKind`), independent from local panel undo. |
| `spring.rs` | Critically damped deterministic `Spring` + `Clock`/`FakeClock` for unit & headless tests. |
| `headless.rs` | Headless E2E verification suite (runs without a window via `superapp-desktop --headless` or `cargo test`). |

### macOS Desktop (`crates/desktop/src/` & `third_party/gpui/`)
| File | Responsibility |
|---|---|
| `main.rs` | CLI flags (`--headless`, `--bench-overview`, `SUPERAPP_PERF=1`), borderless fullscreen window creation. |
| `macos.rs` | AppKit interop: `NSBorderlessWindowMask` frame sizing, **restoring `firstResponder` to `GPUIView`**, `is_control_key_currently_pressed()`, app icon, silencing unhandled key beeps. |
| `shell.rs` | `SuperappShell` root GPUI view: keyboard/trackpad dispatch, `Ctrl+Tab` MRU switcher + `flagsChanged` commit, continuous Overview zoom + DnD, phase-locked right-to-left Sidebar slide, revision-keyed `PanelView`/`FooterSnapshot` caches, frame perf telemetry. |
| `overview.rs` | 2D aspect-ratio-preserving multi-column Overview grid geometry (`compute_overview_grid`). |
| `scaled.rs` | `ScaledSubtree` GPUI element wrapping `Window::paint_scaled_layer` for isotropic GPU zoom without text reflow. |
| `render_ui.rs` | Renders the 6 `UiBrick`s (`Header`, `Meta`, `Text`, `Feed`, `Editor`) + delegates `ListView` to `list_widget.rs`. |
| `list_widget.rs` | Monochrome `ListView` renderer (no checkboxes, `3px` left mark rail, hidden-marks band, inline `/` filter + `@` autocomplete). |
| `overlays.rs` | Launcher (`Cmd+K`), `Ctrl+Tab` MRU Switcher strip, Context Inspector (`Cmd+Shift+I`), Nav History (`Cmd+Y`), Help (`?` / `Cmd+/`). |
| `selectable.rs` | Default-selectable text & pointer drag selection across prose bricks. |
| `theme.rs` | Monochrome light tokens & elevation shadows. |
| `third_party/gpui/` | Vendored `gpui 0.2.2` patched via `[patch.crates-io]` with **ONLY two targeted additions**: (1) `Window::paint_scaled_layer` + 4-tap RGSS Metal fragment shader (`shaders.metal`) for crisp 120 FPS zoom, (2) `acceptsFirstResponder` + `GPUIWindow::flagsChanged:` forwarding + dedup invalidation in `src/platform/mac/window.rs` so single `Ctrl+Tab` works reliably on borderless windows. |

### Android Galaxy Fold 8 (`crates/android-jni/` & `android/`)
| File | Responsibility |
|---|---|
| `crates/android-jni/src/lib.rs` | Builds `libsuperapp_android.so` (`arm64-v8a`, ~1.5 MB release). Holds global `Mutex<BridgeRuntime>` (`ShellState`), exposes `CoreBridge.nativeInit()` and `CoreBridge.nativeDispatch(cmdJson)` returning JSON `AppSnapshot` (including all active-Locus sidebar hierarchy panels for live vertical paging) + drained `CopyToClipboard` text. |
| `android/.../CoreBridge.kt` | JNI bindings, `@Serializable` DTOs (`AppSnapshot`, `LocusDto`, `PanelViewDto`, `BrickDto`, `FooterDto`), and `CoreStore` (`MutableState<AppSnapshot>`) + clipboard bridge. |
| `android/.../FoldPosture.kt` | `androidx.window:window:1.5.0` `WindowInfoTracker.windowLayoutInfo` collector -> `FoldGeometry` (`CoverSingle4u` vs `InnerDual4u`, `hingeWidthDp`, `isTableTop`). Threshold: Inner when `widthDp >= 600.dp` or `FoldingFeature` is present. |
| `android/.../MainActivity.kt` | Edge-to-edge host, predictive `BackHandler` priority chain, `overviewT` spring (`DampingRatioNoBouncy`, `stiffness = 380f`), wires `UnifiedContinuousWorkspace`, `MruQuickSwitcherSheet`, `OverlayHost`, `BottomActionBar`. |
| `android/.../WorkspaceStage.kt` | `LocusLiveStage`: `CoverLocusStage` (`HorizontalPager` + full-width right-to-left Sidebar sheet), `InnerLocusStage` (`2 × 4u` straddling hinge + native 1:1 `Modifier.horizontalScroll` + right-to-left Sidebar push), `LiveSidebarContent` (live `VerticalPager(userScrollEnabled = false)` driven 1:1 exclusively by the flush right-edge `28dp` vertical dots rail + slim depth bar), `MainChainDots` (live 120Hz scroll-tracked & spring-animated monochrome dots). |
| `android/.../OverviewAndSwitcher.kt` | `UnifiedContinuousWorkspace`: single-frame unified pixel-locked GPU zoom-out/zoom-in Overview, `OverviewLocusTitlePill`, 1-tap tile `×` close, direct 120Hz hold-and-drag (`detectDragGesturesAfterLongPress`, `12dp` activation slop, Main / right-edge `sb` / `+ New Locus` / bottom Vermilion `× Close` drop zones), and `MruQuickSwitcherSheet`. |
| `android/.../Bricks.kt` | `PanelCard` (with whisper-quiet top-right `×` close button aligned with eyebrow) + all 6 bricks (`HeaderBrick`, `ListViewBrick` with `FocusRequester` + soft keyboard + IME Search + filter tags + long-press mark rail, `MetaBrick`, `TextBrick`, `FeedBrick`, `EditorBrick`). Fast miniature path when `interactive = false` (`rows.take(5)`, `entries.take(3)`). |
| `android/.../BottomActionBar.kt` | Single-row `56dp` thumb bar: left scrollable action pills (filtering out desktop-only `list.open`, `width.narrow`, `width.widen`), right thumb cluster (Global Alerts badge, Sidebar dots pill, `1/N` Overview pill with `0ms` tap / long-press MRU / swipe-up recent ping-pong / swipe left-right sibling Loci, `+` Launcher / long-press System & Help). |
| `android/.../Overlays.kt` | Touch sheets: `LauncherSheet`, `SystemHelpSheet`, `ContextInspectorSheet`, `NavHistorySheet`. |
| `android/.../Theme.kt` | Monochrome light color/dimen tokens + lightweight `Text` wrapper over `BasicText` (**zero Material3 dependency**). |
| `android-v2.sh` | One-command offline Rust cross-compile + Gradle debug APK assemble + optional `adb install` & launch. |

---

## 4. Core Domain Mechanics & Behavioral Contracts

### The Six Composable Bricks
1. **`Header`**: Oversized light display title + tracked uppercase eyebrow + optional inline stat summary. Never add a separate titlebar above it.
2. **`ListView`**: One shared engine (`crates/core/src/listview.rs`) for every list, table, checklist, and query result:
   - Inline query syntax: plain substring across columns, `@tag`, `@tag:value`, `@not:tag`, `@tag:"quoted value"`, live `@` autocomplete, non-blocking syntax diagnostics.
   - Multi-selection without checkboxes: `3px`/`3dp` solid `#111111` left rail inside padding.
   - Desktop shortcuts: `Space` (toggle mark), `Shift+↑/↓` or `Shift+j/k` (anchor range), `Cmd+A` (mark/unmark all matching), `Esc`/`Cmd+Shift+A` (clear marks), `Cmd+Click`/`Shift+Click`.
   - Android touch: long-press row enters mark mode & toggles mark; subsequent taps toggle additional rows while `markedCount > 0`; `Clear` chip clears marks.
   - **Hidden Marks Band**: Marked rows filtered out by the active query remain selected in a compact band above visible rows and participate in batch actions.
   - **Filter Blur Invariant**: Tapping another panel, clearing filter, or blurring must call `blur_list_filter(panel_id)` / `blur_all_list_filters()` — NEVER rely on `blur_focused_list_filter()` after focus has already shifted to another panel!
3. **`Meta`**: Key/value metadata rows with optional navigable child links.
4. **`Text`**: Selectable prose blocks (`Body`, `Subheading`, `Quote`, `Code/SQL`, `Callout`).
5. **`Feed`**: Chronological attributed entries (email threads, agent transcripts, activity logs).
6. **`Editor`**: Live editable document with **panel-local undo/redo ONLY** (`Cmd+Z` / `Cmd+Shift+Z`). Cross-app undo does not exist.

### Locus, Main Linear Hierarchy & Live Right Sidebar
- A **Locus** is anonymous and numbered (`1/N`, never user-named).
- **Main Stage** holds **one linear hierarchy** (`Parent → Child → Grandchild`). Opening a child from a middle panel replaces downstream children; each panel has at most 1 parent and 1 child.
- **Right Sidebar** holds `Vec<Hierarchy>` with **one active hierarchy rendered live** (`4/12` width on Desktop, `4u` on Fold 8):
  - Children inside the Sidebar open **in-place** (depth bar `‹ parent` · depth dots · `child ›`), never horizontally scrolling.
  - Vertical monochrome dots flush on the right edge switch between Sidebar hierarchies (`Cmd+Alt+↑/↓`, `Cmd+Alt+1..9` on Desktop; tap OR drag vertically along the `28dp` right-edge dots rail on Fold 8 to 1:1 vertically scroll live Sidebar hierarchies without conflicting with inner panel scrolling).
  - When closed and non-empty, a quiet right-edge handle (`‹` + dots) hugs the right edge and opens the Sidebar on click/tap.
  - On Fold 8 Cover (`1 × 4u`), opening Sidebar slides a full-width sheet right-to-left and auto-focuses Sidebar. On Fold 8 Inner (`2 × 4u`), Sidebar pushes Main right-to-left into `4u Main | 4u Sidebar`.

### Panel Closing & Cleanup Rules
- `ShellState::close_panel(panel_id)` detaches `panel_id` **and its downstream children** in that hierarchy:
  - If the panel was in Main and Main empties while Sidebar is non-empty -> Sidebar auto-opens and takes focus (`cleanup_locus_after_detach`).
  - If the entire Locus becomes empty and `loci.len() > 1` -> the Locus is removed cleanly and `active_locus` + `locus_mru` are adjusted.
  - If it was the last Locus -> root `mail.inbox` respawns so the workspace is never empty.
  - Every close records `NavEventKind::ClosedPanel` in `NavHistory`.
- **Where closing lives (Optimized, NOT buried in a tools modal)**:
  - **Desktop**: `Cmd+W` (works in both Live Workspace and Overview).
  - **Android Live Workspace**: Whisper-quiet `×` in the empty top-right eyebrow corner of every interactive `PanelCard` (`0dp` added height; transparent at scroll top, subtle translucent surface halo once scrolled). Works in 1 tap on Focused, Preview, and Sidebar panels.
  - **Android Overview**:
    1. **1-tap frosted `×`** in the top-right corner of every Locus tile (closes that Locus's active panel; removes the Locus if it was the last panel).
    2. **Direct Hold-and-Drag any panel → bottom-center Vermilion `× Drop to Close` dock** (surgical per-panel close for Left 4u, Right 4u, or Sidebar panel, showing `(+N)` when carrying child panels).

### Continuous Live-Panel Overview & Direct Structural Moves
- **No separate overview screen, no blur, no modal relocate sheet.**
- **Desktop (`Cmd+O` / `Cmd+0`)**: `overview_spring` drives `t ∈ [0, 1]`. Each Locus is a single `locus-frame` scaled via GPU `ScaledSubtree` (4-tap RGSS Metal shader), with crisp 1:1 `title_overlay` inside the frame, direct drag-and-drop onto Main / right-edge Sidebar drop strip / `+ new locus`, and `⌘1..9` / arrow / `H/J/K/L` navigation.
- **Android Fold 8 (`1/N` tap)**:
  - `UnifiedContinuousWorkspace` mounts each Locus inside **one unified animated frame** (`Modifier.layout` sizing `(wPx, hPx) = (stageWPx * scale, stageHPx * scale)` + `placeWithLayer` for `(tx, ty)` + hardware `RenderNode` rounded clip `RoundedCornerShape(12.dp * t)` + matching `drawWithContent` 1:1 border).
  - Inside that frame, `LocusLiveStage` is wrapped in a `.layout` that passes **constant `Constraints.fixed(fullW, fullH)`** on every frame — Compose short-circuits re-measuring the entire panel subtree (`0` relayout, `0` recomposition per frame!), then scales on GPU by `(targetW / fullW, targetH / fullH)` for exact `0.00px` edge lock with the border.
  - `OverviewLocusTitlePill` (frosted translucent white `0xF2FFFFFF`, inverted mono index chip only on active Locus, soft shadow, constant `maxPillWidth = grid.tileW - 16.dp` to prevent mid-zoom ellipsis jitter) and the top-right `×` badge live inside the animated frame so they NEVER drift out of sync.
  - Holding any panel inside a tile (`detectDragGesturesAfterLongPress` + `12dp` activation slop so hold-without-moving cancels cleanly) lifts a floating card above your finger and reveals live drop zones: **Main** (left 68%), right-edge **Sidebar `sb`** strip (right 32%, works even if Sidebar is closed), **`+ New Locus`**, and bottom-center **Vermilion `× Close`**.

### Instant Recent Locus Switching (`Ctrl+Tab` / Mobile MRU)
- `ShellState::locus_mru` tracks most-recently-used `LocusId`s.
- **macOS**: Single `Ctrl+Tab` (quick tap & release) instantly switches to the previous Locus with zero modal flash. Holding `Ctrl` and tapping `Tab` opens the MRU typographic strip with live Locus preview; navigate via `Tab`/`Shift+Tab`, `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, or mouse hover, and release `Ctrl` to commit. (Note: macOS Mission Control hotkeys 79–82 intercept `Ctrl+←/→` at the OS level, which is why `` ` ``/`H`/`L`/`A`/`D`/`1`–`9` & hover exist.)
- **Android Fold 8**:
  - Tap `1/N`: opens Overview at `0ms` (**never add `onDoubleClick`** — Android adds a 300ms double-tap delay!).
  - Swipe up on right dock: instant MRU recent-Locus ping-pong (`0ms` touch twin of single `Ctrl+Tab`).
  - Swipe left/right on right dock: cycle sibling Loci.
  - Long-press `1/N`: `MruQuickSwitcherSheet` with live scaled previews.

### Android Predictive Back Priority (`MainActivity.kt`)
Back pops the innermost active state in strict order:
1. `MruQuickSwitcherSheet` -> 2. Active `Overlay` -> 3. `Overview` -> 4. Focused `ListView` filter (+ hide keyboard) -> 5. Active list `marks` -> 6. Cover open Sidebar -> 7. Cover child panel (`mainFocusedIndex > 0` -> step left) -> 8. `NavHistory` back.

---

## 5. Build, Test & Deploy Runbook (Offline-Safe)

### macOS Desktop & Shared Core
```bash
# Run all unit tests + headless E2E checks (sandbox-safe)
cargo test --workspace
cargo run -p superapp-desktop -- --headless

# Run live macOS desktop app (dev dependencies already opt-level = 3)
cargo run -p superapp-desktop
# Or full release binary:
cargo build --release -p superapp-desktop && ./target/release/superapp-desktop

# Live Overview frame-timing benchmark (verifies 60/120 FPS budget)
cargo run --release -p superapp-desktop -- --bench-overview
```

### Android Galaxy Fold 8 (100% Local Offline Cache — Zero Network Needed)
Exact local toolchain & dependency versions currently pinned in the cache:
- **JDK 21**: `/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home`
- **Android SDK**: `/Users/andrey.rudenko/Library/Android/sdk` (`compileSdk = 37`, `buildToolsVersion = "37.0.0"`, `minSdk = 31`, `targetSdk = 36`)
- **NDK**: `28.2.13676358` (`aarch64-linux-android29-clang`)
- **Gradle**: `9.8.1` (`/Users/andrey.rudenko/.gradle/wrapper/dists/gradle-9.8.1-bin/a2l6ltp3k1vth6lwipzm5p2jp/gradle-9.8.1/bin/gradle`)
- **Plugins & Libs**: AGP `9.4.1`, Kotlin `2.4.21` (Compose compiler + serialization via `buildscript` classpath), Compose UI/Foundation/Animation `1.12.1`, Activity-Compose `1.13.0`, Lifecycle `2.11.0`, `androidx.window:window:1.5.0`, `kotlinx-coroutines-android:1.11.0`, `kotlinx-serialization-json:1.11.0`. **NO `material3`** (uncached transitive `material-ripple`).

```bash
# 1. Cross-compile Rust JNI library (works inside sandbox!)
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=/Users/andrey.rudenko/Library/Android/sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android29-clang \
  cargo build --release -p superapp-android-jni --target aarch64-linux-android --offline
cp target/aarch64-linux-android/release/libsuperapp_android.so \
   android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so

# 2. Assemble Debug APK offline (needs host access outside sandbox for ~/.gradle/native)
JAVA_HOME=/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home \
ANDROID_HOME=/Users/andrey.rudenko/Library/Android/sdk \
/Users/andrey.rudenko/.gradle/wrapper/dists/gradle-9.8.1-bin/a2l6ltp3k1vth6lwipzm5p2jp/gradle-9.8.1/bin/gradle \
  -p android :app:assembleDebug --offline --no-daemon

# 3. Install & launch on connected Galaxy Fold 8 (SM_F971B, serial R3GL70B5D3N)
adb -s R3GL70B5D3N install -r android/app/build/outputs/apk/debug/app-debug.apk
adb -s R3GL70B5D3N shell am start -W -S -n dev.superapp.v2/.MainActivity

# Or run everything via ./android-v2.sh [build|run]
```

> **Screenshot Warning on Foldables**: `adb exec-out screencap -p` prepends a multi-display warning string to stdout, corrupting the PNG header. Always capture via `adb shell screencap -p /sdcard/shot.png && adb pull /sdcard/shot.png`.

---

## 6. Hard-Won Pitfalls & Solved Bugs (Do Not Reintroduce!)

1. **macOS Borderless `firstResponder` Reset (`crates/desktop/src/macos.rs` & `third_party/gpui`)**:
   - Calling `-[NSWindow setStyleMask:NSBorderlessWindowMask]` resets `firstResponder` from `GPUIView` to `GPUIWindow`, silently dropping `flagsChanged:` events and breaking single `Ctrl+Tab` release detection. Always restore `makeFirstResponder:` to the `GPUIView` and keep `GPUIWindow::flagsChanged:` + `is_control_key_currently_pressed()` failsafe intact.
2. **macOS Mission Control Hijacks `Ctrl+←/→`**:
   - System hotkeys 79–82 eat `Ctrl+Left`/`Ctrl+Right` before any app sees them. Always keep `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, and pointer hover working inside the `Ctrl+Tab` switcher.
3. **Never Use `Modifier.requiredSize` for GPU-Scaled Miniatures in Compose**:
   - `requiredSize(stageW, stageH)` centers oversized children inside smaller parents, pushing `(0, 0)` off the top-left corner! Always use either `Modifier.layout` with `Constraints.fixed(fullW, fullH)` + `placeWithLayer` (preferred in `UnifiedContinuousWorkspace`) or `Modifier.wrapContentSize(Alignment.TopStart, unbounded = true).size(stageW, stageH).graphicsLayer { transformOrigin = TransformOrigin(0f, 0f) }`.
4. **Never Split Overview Borders/Title Overlays Into a Separate Fixed-Size Layer**:
   - Fixed `.size(tileW, tileH)` + integer `.offset` desynchronizes borders and text overlays from the live GPU-scaled tile during zoom-out/zoom-in and mismatches scaled corner radii. Keep the scaled stage, hardware rounded clip (`RoundedCornerShape(12.dp * t)`), `drawWithContent` border, title pill, and `×` badge inside **one unified animated frame**.
5. **Never Add `onDoubleClick` to the `1/N` Overview Pill**:
   - Compose's `combinedClickable(onDoubleClick = ...)` delays EVERY single tap by ~300ms waiting to disambiguate double-tap. Overview tap must fire at `0ms`; recent-Locus ping-pong lives on right-dock swipe-up.
6. **Never Intercept Inner Horizontal Drag to Mutate Focus**:
   - On Inner (`2 × 4u`) with 3+ columns, dragging right-to-left must pan smoothly via native `Modifier.horizontalScroll(mainScrollState)` WITHOUT moving focus or snapping back. Only programmatically glide `mainScrollState` inside `LaunchedEffect(mainFocusedIndex, mainPreviewIndex, sidebarOpen, panelIds.size)` when focus/layout changes.
7. **Always Sync `MainChainDots` to Live Scroll/Pager State & Avoid Stale `LaunchedEffect(pagerState)` Closures**:
   - Read live `pagerState.currentPage + pagerState.currentPageOffsetFraction` (Cover) and `mainScrollState.value / stridePx` + `2f - sidebarProgress` (Inner) so dots morph 1:1 with finger drag + spring-animate on focus changes. Use `rememberUpdatedState` inside `LaunchedEffect(pagerState)`.
8. **Avoid Accidental Drops on Long-Press Release in Overview**:
   - Never run `hitTestDropTarget` inside `onDragStart` before the finger moves; enforce a `12dp` drag activation slop (`movedEnough`) so holding on the right half of a tile and releasing without dragging cancels cleanly instead of moving the panel into the Sidebar.
9. **Filter Focus/Blur & IME Keyboard**:
   - `FocusListFilter { panel_id, focused: false }` must call `blur_list_filter(PanelId(panel_id))` (not `blur_focused_list_filter()`). Clearing a filter blurs it and hides tag suggestions. Tapping the `Filter` action pill must trigger `FocusRequester.requestFocus()`, `keyboardController.show()`, and scroll the panel to top (`scrollTo(0)`).
10. **Z-Index Ordering in `UnifiedContinuousWorkspace`**:
    - Active Locus uses `.zIndex(1f)` so it zooms cleanly over siblings. Bottom `× Close` drop dock MUST stay at `.zIndex(9f)` and the lifted floating drag card at `.zIndex(10f)`.
11. **Do Not Use `Material3` in `android/`**:
    - Offline builds rely strictly on cached Compose Foundation/UI `1.12.1` + `BasicText` wrapper in `Theme.kt`. Adding `material3` breaks offline Gradle resolution.
12. **Sandbox Boundary Notes for Agents**:
    - Rust builds/tests/cross-compiles (`cargo build --target aarch64-linux-android --offline`) run cleanly inside the sandbox.
    - Gradle (`~/.gradle/native`), `adb` (`tcp:5037` + USB), and `git add`/`git commit` (`.git/index.lock`) require host execution outside the sandbox.

---

## 7. Verification Checklist Before Finishing Any Change

- **Core / Rust changes**: `cargo test --workspace` + `cargo run -p superapp-desktop -- --headless` pass cleanly.
- **Desktop changes**: No clippy/compiler warnings; `--bench-overview` holds `≥ 60 FPS` (`0` dropped @ 60Hz); `Ctrl+Tab` single-tap & hold both verified.
- **Android Fold 8 changes**:
  - If `crates/core` or `crates/android-jni` changed: rebuild `libsuperapp_android.so` and copy into `android/app/src/main/jniLibs/arm64-v8a/`.
  - `:app:assembleDebug --offline --no-daemon` builds with **zero Kotlin warnings**.
  - Install and cold-launch on `R3GL70B5D3N` (`adb -s R3GL70B5D3N install -r ... && adb -s R3GL70B5D3N shell am start -W -S -n dev.superapp.v2/.MainActivity`).
  - Confirm visual & interaction parity on both Cover (`1 × 4u`) and Inner (`2 × 4u`).
