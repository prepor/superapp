# Superapp v2 — Principles, Invariants & Low-Level Engineering Rules

> **Target audience**: AI coding agents first, human engineers second.
> **Scope of this doc**: Architectural principles, product invariants, and low-level technical laws across the shared Rust core, macOS desktop shell, and Android Galaxy Fold 8 shell. Per-file responsibilities belong in each source file's top-of-file doc comment (`//!` in Rust, file KDoc in Kotlin) — keep file headers concise and accurate whenever code moves.

---

## 1. Repository, Target & Dependency Laws

1. **Orphan `v2` From Scratch**: All v2 work lives on branch `v2` (preserving v1 untouched on `main`). Never merge `main` into `v2` or copy v1 code. Never stage, commit, or delete untracked `.claude/`.
2. **Pure Core, Zero Default Dependencies**: `superapp-core` (`crates/core`) owns 100% of domain state (`ShellState`), layout math, 6-brick UI IR, `ListView` filtering/marking, springs, nav history, and isolated side effects. It MUST compile with zero external crates by default (desktop depends on it with no features). `serde` is strictly an optional feature enabled only by `crates/android-jni`.
3. **Exactly Two Native Targets — No Generic Bloat**:
   - **macOS Desktop**: Rust + minimally patched vendored `gpui 0.2.2` (`third_party/gpui`, patched via `[patch.crates-io]`) on Metal.
   - **Android — Samsung Galaxy Fold 8 ONLY**: Rust JNI (`libsuperapp_android.so`, `arm64-v8a` only) + Jetpack Compose Foundation/UI + `androidx.window`. Do **not** design for generic phones/tablets or add breakpoints outside Fold 8's two postures (`Cover 1×4u` and `Inner 2×4u`).
4. **No Material3 on Android**: Compose UI uses Foundation/UI primitives + a lightweight `BasicText` wrapper. Do not introduce `material3` (breaks offline dependency cache and injects unwanted chrome/ripple bloat).
5. **Fast Dev Dependencies Always**: `[profile.dev.package."*"] opt-level = 3` is mandatory in the workspace `Cargo.toml` so GPUI/Taffy/CoreText/Metal run at 120 FPS even in debug builds.

---

## 2. Visual Identity & Chrome Laws

1. **True Monochrome Light Only**: Dark mode is intentionally omitted. 95%+ of pixels are pure neutral white, grays, and black. Exact shared tokens:
   - Surfaces: `Canvas #F2F2F2`, `Surface #FFFFFF`, `SurfacePreview #FAFAFA`, `InsetBg #F4F4F4`, `CursorBg #EBEBEB`, `HoverBg #F7F7F7`, `FooterBg #FAFAFA`, `TagBg #EEEEEE`.
   - Ink: `Ink #111111`, `InkSecondary #555555`, `InkMuted #8A8A8A`, `InkInverse #FFFFFF`.
   - Hairlines: `Border #DCDCDC`, `BorderSubtle #EAEAEA`, `BorderFocused #111111`, `BorderPreview #C4C4C4`.
2. **Surgical Color Accents Only**:
   - **Vermilion (`#D9381E`)**: destructive actions, Overview close-drop confirmation, filter syntax errors, urgent global alerts.
   - **Signal Blue (`#1A56DB`)**: tiny unread indicator dot ONLY.
   - Nowhere else may chromatic color appear.
3. **Zero Top Bar, Zero Per-Panel Titlebars**:
   - macOS runs borderless non-native fullscreen over the display's visible frame (zero OS titlebar, zero native Spaces fullscreen transition).
   - Android runs edge-to-edge under transparent system bars with zero app bar.
   - Panels establish identity strictly through oversized light display typography (`Header` brick title + optional inline stats). **Do NOT render category/eyebrow labels (`DATA`, `MAIL`, `NOTES`, etc.) inside panels** on either macOS or Android.
   - On **macOS**, the system Menu Bar (always visible above the borderless visible-frame window) displays the active hierarchy's root panel app name and the focused panel name (updated lazily via `cx.set_menus` only when changed). On **Android**, nothing extra is shown there.
   - **Never duplicate panel titles** in the bottom bar or below panels.
4. **Single Persistent Bar (Bottom Action Bar Only)**:
   - Left side: panel actions (`Focused` on Cover; `Focused › Preview` on Desktop and Fold Inner when Sidebar is closed).
   - On touch mobile, **omit redundant desktop-only actions** (`list.open` / `Open` duplicates tapping a row; `width.narrow` / `width.widen` are superseded by the fixed `4u` / `2×4u` Fold grid).
   - Right side: strictly reserved for **global errors and actionable global alerts** (requiring user action — **never ephemeral text toasts**!) plus compact system/workspace controls (`?` on Desktop; Sidebar dots toggle, `1/N` Locus pill, `+` on Fold 8).
5. **No Checkboxes in Lists**: Multi-selection is rendered as a crisp `3px`/`3dp` solid `#111111` left ink rail inside row padding with zero horizontal text shift.
6. **Default-Selectable Prose**: Text in `Text`, `Feed`, `Meta`, and `Header` bricks is selectable and copyable by default on both platforms (`SelectableText` + `Cmd+C` on macOS, `SelectionContainer` on Android).

---

## 3. Universal UI Language: The 6 Bricks & `ListView` Rules

Every application (Mail, Files, Contacts, Notes, Backlinks, Roadmap, Checklists, SQL Tables/Queries, Agents, Effects Log) MUST be expressed strictly by composing these **6 bricks**:
1. **`Header`**: Oversized light display heading + tracked uppercase eyebrow + optional inline stats.
2. **`ListView`**: The single universal engine & renderer for every list, table, checklist, and query result.
3. **`Meta`**: Structured key/value rows with optional navigable child links.
4. **`Text`**: Selectable prose blocks (`Body`, `Subheading`, `Quote`, `Code/SQL`, `Callout`).
5. **`Feed`**: Chronological attributed entries (threads, agent transcripts, logs).
6. **`Editor`**: Live editable surface with **panel-local undo/redo ONLY**.

### `ListView` Behavioral Invariants
- **Inline Search & Tag Query Grammar**: Free-text substring match across columns plus `@tag`, `@tag:value`, `@not:tag`, `@tag:"quoted value"`, live `@` autocomplete, and non-blocking inline syntax diagnostics.
- **Hidden Marks Band**: Marked rows filtered out by the active query remain selected, appear in a compact `"MARKED · HIDDEN BY FILTER"` band above visible rows, and still participate in batch actions.
- **Stable Cursor & Post-Mutation Retention**: Cursor tracks by stable row key; rows that stop matching the active filter right after an in-place mutation stay gently retained until the cursor moves.
- **Directional Post-Archive / Removal Advance**: `ListState` tracks `last_move_dir` (`+1` down / `-1` up across keyboard steps and pointer clicks). Archiving or deleting from either the list (`inbox.batch_archive`, `files.batch_delete`) or a Preview/focused child panel (`thread.archive`) advances the list cursor and live Preview/child panel in `last_move_dir` (falling back to the opposite edge if at bounds, or closing the child if the list empties). Works identically on macOS and Android.
- **Live Preview vs Focus**:
  - Desktop: walking rows or single-clicking in Main updates Preview without stealing focus; `Enter` or double-click promotes focus. Multi-select via `Space` (mark & unmark), `Shift+↑/↓` or `Shift+j/k` (anchor range), `Cmd+A` (toggle all matching), `Esc` / `Cmd+Shift+A` (clear), `Cmd+Click` / `Shift+Click`.
  - Fold 8: Cover tap opens directly (`open_focused = true`); Inner tap opens Preview on the right `4u` slot (tapping the already-previewed row focuses it). Long-press any row enters mark mode; subsequent taps toggle marks while `markedCount > 0`.
- **Filter Focus/Blur & IME Lifecycle Rule**:
  - Every panel tracks its own `filter_focused` flag. Blurring a specific filter MUST call `blur_list_filter(panel_id)` (never `blur_focused_list_filter()`, which checks the *newly* focused panel after focus moved!).
  - Navigating away, focusing another panel, or clearing the filter MUST clear `filter_focused` and hide tag autocomplete immediately (`blur_all_list_filters()` / `clear_list_filter` clears both text and focus).
  - Tapping the `Filter` action pill on Android MUST focus the input via `FocusRequester`, open the soft keyboard (`LocalSoftwareKeyboardController.show()`), scroll the panel to top (`scrollTo(0)`), and support `ImeAction.Search`.

---

## 4. Spatial Model Laws: Locus, Main Hierarchy & Live Right Sidebar

1. **Anonymous Numbered Loci**: A Locus never has a user-assigned name — it is recognized spatially by its live panels and index (`1/N`).
2. **Strict Linear Main Hierarchy**: Each Locus holds one linear chain (`Parent → Child → Grandchild`) where every panel has **at most 1 parent and at most 1 child**. Opening a child from a middle panel truncates prior downstream children.
3. **Viewport Geometry**:
   - **Desktop**: 12-unit horizontal strip; panels declare preferred width in `4..=12` units (`4` = 1/3 minimum). Opening the right `1/3` Sidebar (`4/12`) smoothly pushes Main into the remaining `2/3` (`phase-locked` right-to-left slide).
   - **Fold 8 Cover (`1 × 4u`)**: Single full-width minimal `4u` slot (`HorizontalPager` across Main chain); opening Sidebar slides a full-width sheet right-to-left and auto-focuses Sidebar.
   - **Fold 8 Inner (`2 × 4u`)**: Two equal `4u` slots straddling the physical fold hinge (`4u Focused | 4u Preview` when Sidebar closed; right-to-left spring push into `4u Main | 4u Sidebar` when Sidebar opens). Posture threshold: Inner when `widthDp >= 600.dp` or `FoldingFeature` is present.
4. **Non-Fighting Horizontal Scroll Law**:
   - Manual horizontal pan (two-finger trackpad / `Shift+Wheel` on Desktop; native `Modifier.horizontalScroll` on Fold Inner) MUST pan freely at 1:1 with inertia, **never steal focus**, and **never snap back**.
   - Camera glides programmatically **only** when focus, preview, sidebar state, or panel count changes — and only the minimum delta needed to keep Focused (+ Preview when visible) 100% on screen.
5. **Dots-Only Live Chain Indicator (`MainChainDots`)**:
   - Shown below Main panels whenever Main overflows its viewport (Cover: `panels > 1`; Inner: `panels > 2` or `sidebarOpen && panels > 1`). **Dots only — never render text titles alongside dots.**
   - Must stay 100% in sync with live scrolling and animate continuously at 120Hz:
     - Cover: tracks `pagerState.currentPage + pagerState.currentPageOffsetFraction` 1:1 (`6dp ↔ 18dp`, `BorderPreview ↔ Ink`).
     - Inner: computes exact per-panel viewport overlap from `mainScrollState.value / stridePx` and live span `2f - sidebarProgress` (visible columns morph `6dp ↔ 14dp` 1:1 while scrolling; focused column spring-animates to `17dp` solid `Ink`, or a subtle dark `7dp` dot when scrolled off-screen).
6. **Live Right Sidebar Hierarchy Runner**:
   - Holds `Vec<Hierarchy>` with **strictly one hierarchy active at a time**, rendered live.
   - Children inside a Sidebar hierarchy open **in-place** (never horizontally scrollable), displaying a slim depth bar (`‹ parent` · depth dots · `child ›`) when depth > 1.
   - When closed and non-empty, a quiet monochrome right-edge handle (`‹` + dots) hugs the right edge and opens the Sidebar on tap/click.
   - **Switching Sidebar hierarchies**:
     - Desktop: `Cmd+Alt+↑/↓`, `Cmd+Alt+1..9`, or click vertical dots.
     - Fold 8: tap dots OR **scroll vertically strictly along the flush right-edge `28dp` vertical dots rail**. The Sidebar card itself uses `VerticalPager(userScrollEnabled = false)` so inner panel vertical scrolling has zero gesture conflict; dragging on the right-edge rail drives `pagerState.dispatchRawDelta(-delta)` at 120Hz with live morphing vertical dots (`6dp ↔ 20dp`), boundary haptic detents, and velocity-aware snap (`±450 px/s`).

---

## 5. Overview, Switching, Structural Moves, Closing & History Laws

1. **Continuous Live-Panel GPU Overview (Zero Blur, Zero Crossfade, Zero Modal Sheets)**:
   - Opening Overview (`Cmd+O` / `Cmd+0` on Desktop; `1/N` tap on Fold 8) zooms **the exact same mounted live panels** smoothly in place into a multi-column aspect-ratio grid with sibling Loci and a `+ New Locus` tile gliding in around the active Locus.
   - Clicking/tapping any Locus zooms straight back into that exact Locus without teardown.
2. **Direct Structural Moves (`relocate_panel`)**:
   - Moving panels in Overview is **direct drag-and-drop**, never a modal relocate dialog.
   - Dragging a panel carries its entire downstream child subtree and severs its parent link.
   - Every Locus tile exposes **Main** (left 68% on touch) and a dedicated right-edge **Sidebar (`sb`)** drop zone (right 32% on touch; right drop strip on Desktop) that works **even when that Locus's Sidebar is closed**, plus **`+ New Locus`**.
   - Identity-drop guards in `ShellState::relocate_panel` prevent ID churn or accidental Locus removal on no-op drops.
   - Touch drag-and-drop MUST enforce a `12dp` movement activation slop (`movedEnough`) before activating drop targets so long-pressing on a tile and releasing without dragging cancels cleanly (never accidentally dropping a right-half Main panel into its own Sidebar!).
3. **Direct, Optimized Panel Closing (Never Buried in Tools/Help)**:
   - `ShellState::close_panel(panel_id)` detaches `panel_id` and its downstream children, auto-opens/focuses Sidebar if Main empties while Sidebar is non-empty, deletes an emptied Locus when `loci.len() > 1`, or respawns root `mail.inbox` if the final Locus empties (`cleanup_locus_after_detach`).
   - **Desktop**: `Cmd+W` closes the focused panel in both live workspace and Overview.
   - **Fold 8 Live Workspace**: Whisper-quiet `×` tucked in the empty top-right eyebrow corner of every interactive `PanelCard` (`0dp` added height, zero titlebar; transparent at scroll top, subtle translucent surface circle once scrolled). Works in 1 tap on Focused, Preview, and Sidebar panels.
   - **Fold 8 Overview**:
     - **1-tap frosted `×`** at top-right of each Locus tile (closes that Locus's active panel, or removes the Locus if it was the last panel).
     - **Hold-and-drag any specific panel → bottom-center Vermilion `× Drop to Close` dock** (surgical per-panel close for left `4u`, right `4u`, or Sidebar panel, showing `(+N)` for descendants; hit-tested **before** tiles behind it).
4. **Instant MRU Recent-Locus Switching**:
   - `ShellState::locus_mru` orders Loci by recency.
   - **macOS**: Single `Ctrl+Tab` (quick tap & release) switches to the previous Locus instantaneously with zero modal flash. Holding `Ctrl` and tapping `Tab` opens the typographic MRU strip with live Locus preview; navigate via `Tab`/`Shift+Tab`, `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, or pointer hover; release `Ctrl` to commit.
   - **Fold 8**: Tap `1/N` = Overview at **`0ms`** (never attach `onDoubleClick` — Android adds a 300ms double-tap delay!). Swipe up on the right thumb dock = instant MRU ping-pong (`0ms` touch twin of single `Ctrl+Tab`). Swipe left/right on right dock = step adjacent Locus. Long-press `1/N` = live-preview `MruQuickSwitcherSheet`.
5. **Local Panel Undo vs Dedicated Nav History**:
   - Cross-app undo does not exist. `Cmd+Z` / `Cmd+Shift+Z` route strictly to the focused editable panel.
   - Opening, closing, focusing, and switching hierarchies/Loci record independently in `NavHistory` (`Cmd+[` / `Cmd+]` / `Cmd+Y`).
6. **Isolated Side Effects & Global Actionable Alerts**:
   - `superapp-core` never touches OS clipboards, disks, timers, or networks directly. All side effects emit as `Effect` values into `EffectLog`, inspectable/filterable/retryable in `system.effects`, and drained by the host shell to execute OS actions (e.g., clipboard copy).
   - Bottom bar global alerts appear strictly for errors or items requiring user action — never transient status toasts.
7. **Android Predictive Back Priority Chain**:
   - Back dismisses strictly in innermost-first order: `MruQuickSwitcherSheet` → `Overlay` → `Overview` → focused `ListView` filter (+ hide IME) → active list `marks` → Cover open Sidebar → Cover child panel (`mainFocusedIndex > 0` → step left) → `NavHistory` back.

---

## 6. Low-Level Engineering Laws (Performance, GPU, Input & State)

### A. Performance Budget (60 FPS Hard Floor, 120Hz Target)
- Every pan, scroll, Sidebar slide, and Overview zoom MUST stay `≤ 16.67ms/frame` (`0` dropped @ 60Hz, smooth at 120Hz).
- **Zero Per-Frame Data Rebuilds**: Desktop caches `PanelView` and `FooterSnapshot` per state revision; animation ticks only advance springs and never re-scan stores or re-project `ListView`s.
- **Viewport Culling & Miniature Fast Path**: Offscreen Loci/panels are skipped when `t == 0`. Non-interactive miniatures (`interactive = false` on Android) truncate visible list rows (`take(5)`) and feed entries (`take(3)`) and skip scroll states.

### B. macOS / GPUI / Metal Low-Level Laws
1. **True GPU Affine Zoom (`ScaledSubtree` + RGSS Metal Shader)**:
   - Never animate font sizes or reflow text during Overview zoom. Render panels at native 1:1 layout and wrap in `ScaledSubtree` (`Window::paint_scaled_layer` in `third_party/gpui`), scaling existing 1:1 Retina glyphs via Metal vertex `TransformationMatrix` and 4-tap Rotated Grid Super-Sampling (RGSS) in the fragment shader — zero CoreText re-shaping, zero glyph-atlas thrashing.
2. **Borderless `firstResponder` & `flagsChanged:` Fix**:
   - `-[NSWindow setStyleMask:NSBorderlessWindowMask]` resets AppKit's `firstResponder` from `GPUIView` to `GPUIWindow`, silently dropping `flagsChanged:` events and breaking single `Ctrl+Tab` release commit.
   - Always restore `makeFirstResponder:` to `GPUIView` after changing style mask, keep `acceptsFirstResponder` + `GPUIWindow::flagsChanged:` forwarding + modifier dedup invalidation in `third_party/gpui/src/platform/mac/window.rs`, and keep `is_control_key_currently_pressed()` + window-activation observation as failsafes.
3. **macOS Mission Control Interception (`Ctrl+←/→`)**:
   - macOS system hotkeys 79–82 eat `Ctrl+Left`/`Ctrl+Right` before reaching the app. Always keep `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, and hover-to-preview wired in the `Ctrl+Tab` switcher.
4. **Silence macOS System Beeps**: Every handled keystroke in GPUI must call `cx.stop_propagation()`.
5. **macOS Modifier Glyphs & Keycap Typography**: Never render modifier symbols (`⌘`, `⇧`, `⌥`, `⌃`, `⏎`) in `Menlo` (where `⇧` is a tiny misaligned needle and `⌘`/`⌥` shrink off-baseline) or `Helvetica Neue` (falls back to oversized `LucidaGrande`). Always use `".SystemUIFont"` (`FONT_SANS` / `FONT_KEYCAP` -> native SF Pro), native `⏎` (`U+23CE`), canonical Apple HIG modifier order (`⌃` → `⌥` → `⇧` → `⌘`), and NEVER show unshifted focused shortcuts on Preview footer chips.

### C. Android / JNI / Jetpack Compose Low-Level Laws
1. **JNI Snapshot Contract**:
   - `CoreBridge` dispatches JSON `CoreCommand` synchronously under a single `Mutex<BridgeRuntime>` (`ShellState` + monotonic `revision`) and returns the full `AppSnapshot` JSON + drained `pendingEffects`.
   - Always serialize each Locus's active Sidebar panel with `force_open = true` so slide-in and Overview previews never flash blank; for the **active Locus**, serialize the active panel of **every** Sidebar hierarchy so right-rail vertical `VerticalPager` scrolling has live cards ready at 120Hz.
2. **Single Unified Animated Frame for Overview (Zero Desync, Zero Frame Recomposition)**:
   - **Never** split Overview borders or title pills into a separate fixed-size `(tileW, tileH)` layer — doing so desynchronizes border bounds, corner radii (`r * scale` vs `r`), and title pills from the scaling stage during zoom.
   - Instead, each Locus renders as **one unified `Box`**:
     - Outer `.layout` reads `overviewT.value` ONLY during layout/placement (zero recomposition per frame!), sizes the frame to `(wPx, hPx) = (stageWPx * scale, stageHPx * scale)`, and applies `placeWithLayer` with subpixel `translationX/Y` + hardware `RenderNode` outline clip (`RoundedCornerShape(12.dp * t)`).
     - Outer `.drawWithContent` draws `drawContent()` then draws the 1:1 border `drawRoundRect` using the exact same `rPx = 12.dp * t` and live frame size.
     - Inner live stage is wrapped in `.layout` passing **constant `Constraints.fixed(fullW, fullH)`** every frame — Compose short-circuits measuring the entire `LocusLiveStage` subtree in O(1), then GPU-scales by `(targetW / fullW, targetH / fullH)` for `0.00px` edge lock.
     - Frosted `OverviewLocusTitlePill` (`Alignment.BottomStart`, constant `widthIn(max = tileW - 16.dp)` so text never re-wraps/ellipsizes mid-zoom) and top-right `×` badge live inside the same frame.
     - `+ New Locus` uses the exact same animated `(wPx, hPx)` and `12.dp * t` corner math so the entire grid scales rigidly.
     - Defer resetting `overviewScrollPx = 0f` until `!isZoomed` (`overviewT <= 0.002f`) so `- overviewScrollPx * t` smoothly unwinds scroll on zoom-in without a 1-frame jump.
3. **Never Use `Modifier.requiredSize` for GPU-Scaled Miniatures**:
   - `requiredSize(stageW, stageH)` centers oversized children inside smaller parents, pushing `(0, 0)` off top-left. Use `Modifier.layout` with `Constraints.fixed(fullW, fullH)` + `placeWithLayer` (Overview) or `Modifier.wrapContentSize(Alignment.TopStart, unbounded = true).size(stageW, stageH).graphicsLayer { transformOrigin = TransformOrigin(0f, 0f) }` (MRU switcher).
4. **Z-Index Discipline in Overview**:
   - Active Locus frame = `1f`; inactive tiles & `+ New Locus` = `0f`; bottom-center `× Close` drop dock = `9f`; lifted floating drag card = `10f`.
5. **Avoid Stale Closures in `LaunchedEffect(pagerState)`**:
   - Always read latest focus index / panel count via `rememberUpdatedState` inside `LaunchedEffect(pagerState)` collectors, and guard programmatic `animateScrollToPage` when an active rail drag (`isRailDragging`) is in progress.

---

## 7. Offline Build, Test & Verification Rules

### Shared Core & macOS Desktop
```bash
cargo test --workspace
cargo run -p superapp-desktop -- --headless
cargo run --release -p superapp-desktop -- --bench-overview   # verify >= 60 FPS, 0 dropped @ 60Hz
```

### Android Galaxy Fold 8 (100% Offline Local Cache)
- **Pinned local versions**: JDK 21 (`/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home`), Android SDK (`compileSdk = 37`, `buildToolsVersion = "37.0.0"`, `minSdk = 31`, `targetSdk = 36`), NDK `28.2.13676358`, Gradle `9.8.1`, AGP `9.4.1`, Kotlin `2.4.21`, Compose `1.12.1`, Activity-Compose `1.13.0`, Lifecycle `2.11.0`, `androidx.window:window:1.5.0`, Coroutines & Serialization `1.11.0`.
- **Target device**: Physical Samsung Galaxy Fold 8 (`SM_F971B`, `arm64-v8a`, serial `R3GL70B5D3N`).
- **Two-step offline build** (or `./android-v2.sh [build|run]`):
  1. Cross-compile Rust JNI (runs inside sandbox):
     ```bash
     CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$HOME/Library/Android/sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android29-clang \
       cargo build --release -p superapp-android-jni --target aarch64-linux-android --offline
     cp target/aarch64-linux-android/release/libsuperapp_android.so \
        android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so
     ```
  2. Assemble & deploy APK (requires host execution outside sandbox for `~/.gradle/native` and `adb` `tcp:5037`/USB):
     ```bash
     JAVA_HOME=/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home \
     ANDROID_HOME=$HOME/Library/Android/sdk \
     gradle -p android :app:assembleDebug --offline --no-daemon
     adb -s R3GL70B5D3N install -r android/app/build/outputs/apk/debug/app-debug.apk
     adb -s R3GL70B5D3N shell am start -W -S -n dev.superapp.v2/.MainActivity
     ```
- **Foldable Screenshot Rule**: Never use `adb exec-out screencap -p` (multi-display warning text corrupts PNG stdout). Always use `adb shell screencap -p /sdcard/shot.png && adb pull /sdcard/shot.png`.
- **Agent Sandbox Split Rule**: Keep `cargo test`, `cargo clippy`, and `cargo build --target aarch64-linux-android --offline` sandboxed; elevate ONLY Gradle, `adb`, and `git add`/`git commit` (`.git/index.lock`).
- **Pre-Finish Verification Bar**:
  - Rust changes: `cargo test --workspace` + `--headless` pass with zero warnings.
  - Android changes: rebuild `.so` if Rust changed, `:app:assembleDebug --offline --no-daemon` compiles with **zero Kotlin warnings**, cold-launch verified on `R3GL70B5D3N`.
