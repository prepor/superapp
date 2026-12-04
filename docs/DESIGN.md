# Superapp v2 — Core Concepts, Principles & Low-Level Engineering Rules

> **Target audience**: AI coding agents first, human engineers second.
> **Scope**: First-principles conceptual model, product philosophy, behavioral invariants, and low-level engineering laws across the shared Rust core, macOS desktop shell, and Android Galaxy Fold 8 shell. Per-file responsibilities belong in each source file's top-of-file doc comment (`//!` in Rust, file KDoc in Kotlin), never duplicated here.

---

## 1. Product Philosophy & Hard Scope

1. **Personal Super-App for a Power User**: Optimize ruthlessly for speed, density, and low friction. It is explicitly **acceptable for interfaces to require learning** — never clutter the screen with beginner scaffolding, duplicate titles, redundant checkboxes, or decorative chrome.
2. **Keyboard-First Desktop AND Touch-Only Mobile Parity**:
   - Every non-platform-specific behavior (domain logic, directional post-archive advance, filtering, marking, hierarchy moves, closing rules, undo, history, effects) lives in the shared pure-Rust core (`superapp-core`) and behaves **identically** on both platforms.
   - Desktop (`crates/desktop`, GPUI `0.2.2` + Metal on macOS) is keyboard-first with smooth trackpad/pointer support.
   - Android (`crates/android-jni` + `android/`, Jetpack Compose + `androidx.window`) targets **Samsung Galaxy Fold 8 ONLY** (`arm64-v8a`, Cover `1×4u` and Inner `2×4u`). Do **not** add generic phone/tablet layouts or `material3`.
3. **Orphan `v2` From Scratch**: All v2 work lives on branch `v2` (preserving v1 untouched on `main`). Never merge `main` into `v2` or import v1 code. Never stage, commit, or delete untracked `.claude/`.
4. **Platform- & UI-Agnostic Core**: `superapp-core` owns 100% of `ShellState`, layout geometry, UI IR, and isolated effects, staying completely decoupled from UI frameworks (`gpui`, Compose, AppKit, Android JNI) and direct OS side effects so desktop, Android, and headless tests share one engine. (Adding purposeful Rust dependencies to `superapp-core` is fine when genuinely useful.)
5. **Testability by Design**: Isolated side effects (`Effect` data in `EffectLog`), deterministic virtual clock & springs (`FakeClock`, `Spring`), and a headless E2E suite runnable without a GUI window.
6. **60 FPS Hard Performance Principle**: Responsiveness is a first-class invariant, never an afterthought. Every pan, scroll, Sidebar slide, and Overview zoom MUST hold **`≥ 60 FPS` (`≤ 16.67ms/frame`, 0 dropped @ 60Hz)** with comfortable headroom for 120Hz displays. `[profile.dev.package."*"] opt-level = 3` stays enabled so dev builds run at 120 FPS too.

---

## 2. Core Conceptual Model (First-Principles Definitions)

Every agent must understand these primitives and their exact structural invariants before changing any code:

### Panel
- The **independent, fundamental UI unit** of Superapp v2.
- Composes its content from the **Universal Semantic UI Language** (Section 3).
- Declares its own **maximum width in `4..=12` units** (`12` = full desktop screen; `4` = `1/3` screen minimum).
- Owns **panel-local actions** surfaced in the shared Bottom Action Bar (never crammed into per-panel toolbars) and optional **panel-local undo/redo** when editing makes sense.
- Exposes **Panel Context** (`⌘I` copy Markdown / `⇧⌘I` live inspect): identity, what the panel is about, its parent panel, its child panel, the SQL queries backing its data, and its available actions.

### Linear Panel Hierarchy (`Parent → Child → Grandchild`)
- Strict structural invariant: **every panel inside a hierarchy has at most ONE parent and at most ONE child**.
- Opening a child from a middle panel replaces any prior child and its downstream subtree.
- **Relocation invariant**: Moving or extracting any existing panel (to Sidebar, to another Locus's Main, or to a new Locus) **always carries its entire downstream child hierarchy** and **severs its parent link**.

### Preview
- Shows a child panel alongside its parent **without moving focus to it** (e.g., walking rows or clicking in `ListView` updates Preview live; `⏎` / double-click / tapping the already-previewed row promotes focus).
- **Visibility invariant**: The Focused panel is always 100% on screen; when Preview is open, **both Focused and Preview MUST fit 100% on screen together**.
- **Stability invariant**: Clicking/focusing a Preview panel must never cause jarring relayout of surrounding panels when they already fit.
- Preview actions sit right beside Focused actions in the shared Bottom Action Bar (`Focused › Preview`), triggered via explicit `Shift+<key>` shortcuts on desktop (never showing unshifted focused shortcuts on Preview chips).

### Locus
- Similar to a workspace, **but deliberately more restrictive and structured**.
- **Anonymous**: Loci have **no user-assigned names** — they are identified spatially by their live panels and index (`1/N`).
- Consists of exactly **two zones**:
  1. **Main Stage**: Holds **one linear panel hierarchy** in a horizontally scrollable space.
     - Desktop: 12-unit responsive strip; panels adapt cleanly when the right `1/3` Sidebar opens.
     - Fold 8 Cover (`1×4u`): full-width single minimal `4u` slot (`HorizontalPager` across the Main chain).
     - Fold 8 Inner (`2×4u`): two equal `4u` slots straddling the physical fold hinge (`4u Focused | 4u Preview` when Sidebar closed; `4u Main | 4u Sidebar` when Sidebar open). Posture switches to Inner when `widthDp >= 600.dp` or a `FoldingFeature` is present.
  2. **Optional Right Sidebar**: Always occupies the right **`1/3` (`4/12` / `4u`)** of the screen when open (full-width right-to-left sheet on Fold Cover), sliding smoothly right-to-left while phase-locked Main panels push left to adapt.

### Sidebar (Live Hierarchy Runner)
- Holds a **list of linear panel hierarchies** (`Vec<Hierarchy>`), with **strictly ONE hierarchy active at any point in time**, rendered **live** inside the Sidebar.
- **In-place child navigation (NOT a free-scrolling strip)**: Unlike Main, opening a child panel inside the Sidebar navigates **in-place** within the same Sidebar slot, showing crisp left/right chain indicators (`‹ parent`, depth dots, `child ›`) whenever panels exist to the left and/or right. On desktop, horizontal two-finger trackpad swipes / `Shift+Wheel` over the Sidebar act as a **gesture-only step** between parent ↔ child (one step per swipe with momentum-tail lock and `restrict_scroll_to_axis = true` on the vertical scroll body so horizontal swipes never nudge vertical scroll).
- **Hierarchy switcher**: Multiple Sidebar hierarchies are represented and switched via **vertical monochrome dots on the right edge**:
  - Desktop: click dots or `⌥⌘↑/↓`, `⌥⌘1..9`.
  - Fold 8: tap dots OR **1:1 vertical scroll strictly along the flush right-edge `28dp` dots rail** (`VerticalPager(userScrollEnabled = false)` on the card so scrolling inside panel content has zero gesture conflict; right rail drives `dispatchRawDelta(-delta)` at 120Hz with live morphing dots, boundary haptic detents, and velocity-aware snap).
- **Closed-Sidebar indicator**: Whenever the Sidebar is closed and holds ≥1 hierarchy, a quiet monochrome right-edge cue (`‹` + dots) hugs the right edge and opens the Sidebar on click/tap.
- **Locus survival rule**: Moving a parent panel from Main to Sidebar must **never** close the Locus. If Main empties while Sidebar is non-empty, the Locus stays open and auto-opens/focuses Sidebar.

### Launcher (`⌘K` / `+`)
- Opens any panel into either a **new Locus** or the **current Locus's Sidebar** (focused or parked without switching focus, `⌥⏎`).
- When matching an **already-existing panel**, offers both **Switch** and **Move to current Locus's Sidebar (without switching)** (plus Extract to new Locus).

### Overview (Continuous Live-Panel Zoom-Out)
- **Not a modal, not a separate view, no blur transition, no stepped reflow**: smoothly zooms **the exact same mounted live panels** in place into a multi-column **aspect-ratio-preserving** grid (each Locus tile preserves the screen's exact aspect ratio so multiple Loci fit per row), with a crisp 1:1 title overlay showing each Locus's main panel title.
- **Direct Drag-and-Drop**: Every structural operation — moving any panel (+ its children) to any Locus's Main, to any Locus's Sidebar (via a dedicated right-edge `sb` drop zone that works **even when that Locus's Sidebar is closed**), extracting to **`+ New Locus`**, or (on Fold 8) dropping onto the bottom-center **Vermilion `× Close`** dock — is performed directly by drag-and-drop with zero modal relocate dialogs.

### Recent-Locus Switcher (`⌃Tab` / Mobile MRU)
- Backed by `ShellState::locus_mru` and modeled directly on macOS `Cmd+Tab`:
  - **macOS**: Quick single `⌃Tab` + release switches **instantly** to the most recent Locus with **zero UI flash**. Holding `⌃` (or pressing a 2nd `Tab`) opens a clean **typographic main-title strip** (no useless fake icons) paired with a **live preview of the highlighted Locus below**; navigate via `Tab`/`⇧Tab`, `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, or pointer hover; release `⌃` to commit.
  - **Fold 8**: Tap `1/N` = Overview at **`0ms`** (never attach `onDoubleClick` — Android's 300ms double-tap wait ruins latency!). Swipe up on the right thumb dock = `0ms` instant recent-Locus ping-pong. Swipe left/right on right dock = step sibling Loci. Long-press `1/N` = live-preview `MruQuickSwitcherSheet`.

### Panel Closing, Local Undo, Nav History & Isolated Effects
- **Generic Panel Width & Fullscreen Mode**:
  - Any focused panel resizes globally via `⌘-` / `⌘+` (`4..=12u`, kept strictly out of per-panel action lists).
  - **Fullscreen (Solo Maximize)**: `⇧⌘F` (or the Bottom Action Bar `⤢` button on Desktop / Fold Inner) expands the focused panel non-destructively to 100% of the stage (`12u` Desktop / `8u` Fold Inner), hiding sibling/preview panels and the Sidebar without mutating the panel's saved `max_width`, Sidebar state, Preview, or camera offset. Fullscreen wears an unmistakable crisp `2px`/`2dp` solid `#111111` ink frame + `2px`/`2dp` dark footer rule + high-contrast inverted monochrome `FULLSCREEN` pill in the Bottom Action Bar (1-click/tap exit). Exiting (`⇧⌘F`, `Esc`, Android Predictive Back, or opening a child panel — Option A) restores exact pre-fullscreen geometry.
- **Direct, Optimized Closing (Never Buried in Tools/Help)**:
  - `ShellState::close_panel(panel_id)` detaches `panel_id` and its downstream children; if Main empties while Sidebar is non-empty, auto-opens/focuses Sidebar; if the Locus empties and other Loci exist, removes it; if the last Locus empties, respawns root `mail.inbox`.
  - Desktop: `⌘W` works in both live workspace and Overview.
  - Fold 8 Live Workspace: whisper-quiet `×` in the empty top-right corner of every interactive `PanelCard` (`0dp` added height, transparent at scroll top, subtle translucent halo once scrolled) — 1 tap closes Focused, Preview, or Sidebar panels.
  - Fold 8 Overview: 1-tap frosted `×` at each tile's top-right corner, PLUS hold-and-drag any specific panel onto the bottom-center Vermilion `× Close` dock.
- **Local Panel Undo ONLY**: Cross-app undo is intentionally dropped. `⌘Z` / `⇧⌘Z` dispatch strictly to the currently focused panel (Notes, Drafts, Milestones, etc.).
- **Dedicated Navigational History**: Independently records opening, closing, focusing, previewing, and switching panels/hierarchies/Loci (`⌘[` Back, `⌘]` Forward, `⌘Y` History).
- **Isolated Effects & Actionable Global Alerts**: `superapp-core` never touches OS clipboards, disks, timers, or networks directly; every side effect emits as an `Effect` into `EffectLog` (always inspectable, filterable, and retryable in the dedicated **Effects** system panel `system.effects`). Host shells drain effects to perform OS work (e.g., clipboard copy).
- **Help Modal (`?` / `⌘/` on Desktop; long-press `+` on Fold 8)**: Lists global keybindings/gestures and links directly to System Panels (`Effects`, `SQL Explorer`, `Agents`, `Panel Context`, `Navigational History`, and future system panels).

---

## 3. Universal Semantic UI Language & `ListView` Rules

Superapp v2 uses a **minimal, semantic, composable UI language** — keeping the set of UI bricks as small as possible and combining them across every application rather than inventing one-off views.

### Current Core Semantic Bricks (Extensible When Genuinely Needed)
1. **`Header`**: Oversized Windows Phone-inspired light display title + optional inline stat summary.
2. **`ListView`**: The fundamental reusable collection brick (lists, tables, checklists, backlinks, SQL results). Build it once, reuse everywhere.
3. **`Meta`**: Structured key/value attributes with optional navigable child links.
4. **`Text`**: Selectable prose blocks (`Body`, `Subheading`, `Quote`, `Code/SQL`, `Callout`).
5. **`Feed`**: Chronological attributed entries (email threads, agent transcripts, logs).
6. **`Editor`**: Live editable surface backed by panel-local undo/redo.

- **Extension Policy**: This list is **not frozen at 6**. Adding a new basic component is completely fine whenever there is a genuine, proven need — **provided** the component is **semantic, composable, and reusable** across apps rather than bespoke single-screen chrome.

### `ListView` Behavioral Rules
- **Inline Search, Relevance Ranking & `@tag` Query Grammar**: Plain substring search across columns + `@tag`, `@tag:value`, `@not:tag`, `@tag:"quoted value"`, live `@` autocomplete, and non-blocking inline error diagnostics. Whenever plain-text terms are present on client-filtered lists, matches are stably ranked by match quality (exact title → title prefix → title word boundary → title substring → exact/boundary visible field/tag/subtitle → visible substring → `search_blob` fallback), preserving natural source order within each tier (server-ordered SQL pages preserve SQL `ORDER BY`).
- **No Checkboxes**: Multi-selection wears a crisp `3px`/`3dp` solid `#111111` left ink rail inside row padding (zero horizontal shift).
  - Desktop: `Space` toggles mark (mark & unmark), `⇧↑/⇧↓` (`⇧j/⇧k`) anchor-based range mark (reversing shrinks & deselects cleanly), `⌘A` toggle mark-all/unmark-all on matching rows, `Esc`/`⇧⌘A`/`⌘D` clear marks, `⌘Click`/`⇧Click` pointer mark & range. Plain click clears prior multi-select marks and moves cursor cleanly (never leaving stale selected backgrounds).
  - Fold 8: long-press enters mark mode & toggles mark; subsequent taps toggle marks while `markedCount > 0`; `Clear` clears.
- **Hidden Marks Band**: Marked rows filtered out by the active query remain selected in a compact band above visible rows and participate in batch actions.
- **Stable Cursor & Post-Mutation Retention**: Cursor tracks by stable key; rows that stop matching the active filter right after an in-place mutation stay gently retained until the cursor moves.
- **Directional Post-Archive / Removal Advance**: `ListState` tracks `last_move_dir` (`+1` down / `-1` up across keyboard steps and clicks). Archiving or deleting from either the list (`inbox.batch_archive`, `files.batch_delete`) or a Preview/focused child panel (`thread.archive`) advances both the list cursor and the live Preview/child panel in `last_move_dir` (falling back to the opposite edge at bounds, or closing the child if empty). Works identically on macOS and Android.
- **Filter Focus/Blur & IME Lifecycle**:
  - Blurring a filter MUST call `blur_list_filter(panel_id)` (never `blur_focused_list_filter()` after focus already moved!).
  - Moving focus away or clearing a filter MUST clear `filter_focused` and hide tag autocomplete immediately.
  - On Android, tapping the `Filter` pill MUST trigger `FocusRequester.requestFocus()`, `LocalSoftwareKeyboardController.show()`, `scrollTo(0)`, and `ImeAction.Search`.

---

## 4. Visual Identity, Chrome & Navigation Laws

1. **True Monochrome Light Only** (dark mode intentionally omitted):
   - Surfaces: `Canvas #F2F2F2`, `Surface #FFFFFF`, `SurfacePreview #FAFAFA`, `InsetBg #F5F5F5`, `CursorBg #EAEAEA`, `HoverBg #F7F7F7`, `FooterBg #F8F8F8`, `TagBg #EDEDED`.
   - Ink: `Ink #111111`, `InkSecondary #525252`, `InkMuted #8A8A8A`, `InkInverse #FFFFFF`.
   - Hairlines: `Border #E0E0E0`, `BorderSubtle #EBEBEB`, `BorderFocused #181818`, `BorderPreview #BCBCBC`.
   - Selection/mark bars/cursor wash MUST remain pure neutral monochrome — never colored!
2. **Surgical Color Accents Only**:
   - **Vermilion (`#D9381E`)**: destructive actions, close-drop confirmation, filter syntax errors, urgent global alerts.
   - **Signal Blue (`#1A56DB`)**: tiny unread indicator dot ONLY.
3. **Zero Top Bar, Zero Per-Panel Titlebars, Zero Panel Eyebrow Labels**:
   - macOS runs borderless non-native fullscreen over `visibleFrame` (no window decorations, no native Spaces fullscreen); Android runs edge-to-edge under transparent system bars.
   - **Do NOT render category/eyebrow labels (`DATA`, `MAIL`, `NOTES`, etc.) inside panels** on either macOS or Android.
   - **macOS Menu Bar**: Displays the active hierarchy's root panel app name (`Mail`, `Data`, `Notes`, `Files`, `People`, `Tasks`, `Agents`, `System`, or `Overview`) and the focused panel name (lazily updated via `cx.set_menus` only when changed). On Android, nothing extra is shown there.
   - **Never duplicate panel titles** in the Bottom Action Bar or below panels.
4. **Single Persistent Bottom Action Bar**:
   - Left: panel actions (`Focused` on Cover; `Focused › Preview` on Desktop and Fold Inner when Sidebar is closed). Omit global generic actions like panel width (`⌘-` / `⌘+`) from the actions bar; on touch mobile, also omit redundant desktop-only actions (`list.open`).
   - Right: strictly **global errors and actionable global alerts** (never ephemeral text toasts!) + compact workspace/system triggers.
5. **Default-Selectable Prose & Zero Wrapping Glitches**: All prose is selectable by default (`SelectableText` + `⌘C` on macOS; `SelectionContainer` on Android). Every flex/row child holding variable text MUST set `min_w_0()` + clean truncation/wrapping so nothing overflows or clips.
6. **Non-Fighting Horizontal Scroll & Live Animated Chain Dots**:
   - Manual horizontal pan (trackpad/`Shift+Wheel` on Desktop; native `Modifier.horizontalScroll` on Fold Inner) pans 1:1 with inertia, **never steals focus**, and **never snaps back**. Camera glides programmatically only on focus/preview/sidebar/count changes.
   - Below Main panels on Fold 8, show **dots only (`MainChainDots`)** when Main overflows its viewport, continuously animated at 120Hz in exact sync with live scroll (`pagerState` fraction on Cover; `mainScrollState.value / stridePx` + `2f - sidebarProgress` overlap on Inner) and spring-animated focus changes.
7. **Zero Sound Effects**: Never trigger macOS system beeps or audio cues on actions; every handled keystroke in GPUI MUST call `cx.stop_propagation()`.
8. **Android Predictive Back Priority Chain**: Pops innermost state in strict order: `MruQuickSwitcherSheet` → `Overlay` → `Overview` → focused `ListView` filter (+ hide IME) → active list `marks` → **Fullscreen** → Cover open Sidebar → Cover child panel (`mainFocusedIndex > 0` → step left) → `NavHistory` back.

---

## 5. Low-Level Engineering Laws (GPU, Input, Layout & State)

### A. macOS / GPUI / Metal Laws
1. **True GPU Affine Zoom (`ScaledSubtree` + 4-Tap RGSS Metal Shader)**:
   - Never animate font sizes or reflow text during Overview zoom. Render panels at native 1:1 layout and wrap in `ScaledSubtree` (`Window::paint_scaled_layer` in `third_party/gpui`), scaling existing 1:1 Retina glyphs via Metal vertex `TransformationMatrix` and 4-tap Rotated Grid Super-Sampling (RGSS) in the fragment shader — zero CoreText re-shaping, zero glyph-atlas thrashing.
2. **Revision-Keyed View Caching & Viewport Culling**:
   - Cache `PanelView` and `FooterSnapshot` per state mutation; animation ticks only advance springs. Offscreen Loci/panels are culled before layout and paint.
3. **Borderless `firstResponder` & `flagsChanged:` Fix**:
   - `-[NSWindow setStyleMask:NSBorderlessWindowMask]` resets AppKit's `firstResponder` from `GPUIView` to `GPUIWindow`, silently dropping `flagsChanged:` events and breaking single `⌃Tab` release commit.
   - Always restore `makeFirstResponder:` to `GPUIView`, keep `acceptsFirstResponder` + `GPUIWindow::flagsChanged:` forwarding + modifier dedup invalidation in `third_party/gpui/src/platform/mac/window.rs`, and keep `is_control_key_currently_pressed()` + window-activation observation as failsafes.
4. **macOS Mission Control Interception (`⌃←/→`)**:
   - macOS system hotkeys 79–82 intercept `Ctrl+Left`/`Ctrl+Right` at the OS level. Keep `` ` ``/`~`, `H`/`L`, `A`/`D`, `1`–`9`, and hover-to-preview working in the `⌃Tab` switcher.
5. **macOS Modifier Glyphs & Keycap Typography**:
   - Never render modifier symbols (`⌘`, `⇧`, `⌥`, `⌃`, `⏎`) in `Menlo` (`⇧` shrinks to a `4.4px` needle, `⌘`/`⌥` float off-baseline) or `Helvetica Neue` (falls back to mismatched `LucidaGrande`).
   - Always use `".SystemUIFont"` (`FONT_SANS` / `FONT_KEYCAP` → native SF Pro), native `⏎` (`U+23CE`), canonical Apple HIG modifier order (`⌃` → `⌥` → `⇧` → `⌘`), and NEVER show unshifted focused shortcuts on Preview footer chips.

### B. Android / JNI / Jetpack Compose Laws
1. **JNI Snapshot Boundary**:
   - `CoreBridge` dispatches JSON `CoreCommand` synchronously under a single `Mutex<BridgeRuntime>` (`ShellState` + monotonic `revision`) and returns full `AppSnapshot` JSON + drained `pendingEffects`.
   - Always serialize each Locus's active Sidebar panel with `force_open = true` so slide-in and Overview previews never flash blank; for the **active Locus**, serialize the active panel of **every** Sidebar hierarchy so right-rail `VerticalPager` scrolling has live cards at 120Hz.
   - Non-interactive miniatures (`interactive = false`) truncate visible list rows (`take(5)`) and feed entries (`take(3)`) and skip scroll states.
2. **Single Unified Animated Frame for Overview (Zero Desync, Zero Frame Recomposition)**:
   - **Never** split Overview borders or title pills into a separate fixed-size `(tileW, tileH)` layer — that desynchronizes bounds, corner radii (`r * scale` vs `r`), and text overlays during zoom.
   - Render each Locus in **one unified `Box`**:
     - Outer `.layout` reads `overviewT.value` ONLY during layout/placement (zero recomposition per frame), sizes to `(wPx, hPx) = (stageWPx * scale, stageHPx * scale)`, and applies `placeWithLayer` for subpixel `translationX/Y` + hardware `RenderNode` outline clip (`RoundedCornerShape(12.dp * t)`).
     - Outer `.drawWithContent` draws `drawContent()` then draws the 1:1 border `drawRoundRect` using the exact same `rPx = 12.dp * t` and live bounds.
     - Inner live stage is wrapped in `.layout` passing **constant `Constraints.fixed(fullW, fullH)`** every frame so Compose short-circuits measuring the entire `LocusLiveStage` subtree in O(1), then GPU-scales by `(targetW / fullW, targetH / fullH)` for `0.00px` edge lock.
     - Frosted `OverviewLocusTitlePill` (`Alignment.BottomStart`, constant `widthIn(max = tileW - 16.dp)` so text never re-wraps mid-zoom) and top-right `×` badge live inside the same frame.
     - `+ New Locus` animates with the exact same live `(wPx, hPx)` and `12.dp * t` corners.
     - Defer resetting `overviewScrollPx = 0f` until `!isZoomed` (`overviewT <= 0.002f`) so scroll unwinds smoothly during zoom-in.
3. **Never Use `Modifier.requiredSize` for GPU-Scaled Miniatures**:
   - `requiredSize(stageW, stageH)` centers oversized children inside smaller parents, pushing `(0, 0)` off top-left. Use `Modifier.layout` with `Constraints.fixed(fullW, fullH)` + `placeWithLayer` (Overview) or `Modifier.wrapContentSize(Alignment.TopStart, unbounded = true).size(stageW, stageH).graphicsLayer { transformOrigin = TransformOrigin(0f, 0f) }` (MRU switcher).
4. **Overview Touch Drag-and-Drop & Z-Index Discipline**:
   - Enforce a `12dp` movement activation slop (`movedEnough`) before activating drop targets so holding on a tile and releasing without dragging cancels cleanly (never accidentally dropping a right-half Main panel into Sidebar).
   - Hit-test bottom-center `× Close` dock BEFORE tiles behind it.
   - Z-index layering: inactive tiles & `+ New Locus` = `0f`; active Locus frame = `1f`; bottom `× Close` dock = `9f`; lifted floating drag card = `10f`.
5. **Avoid Stale Closures in `LaunchedEffect(pagerState)`**:
   - Always read latest focus index / counts via `rememberUpdatedState` inside `LaunchedEffect(pagerState)` collectors, and guard programmatic `animateScrollToPage` while a right-rail vertical drag (`isRailDragging`) is active.
6. **App Icon Geometry (Spatial Cascade)**:
   - Both macOS (`assets/icon.svg`, `assets/gen_icon.swift` → `icon_1024.png`, `icon_512.png`, `icon.icns`) and Android adaptive icon (`ic_launcher_foreground.xml`, `ic_launcher_monochrome.xml`, `#F4F4F4` alabaster background) use the 3-plane **Spatial Cascade** monochrome mark + Vermilion pinpoint, strictly centered inside Android's `66/108` adaptive safe zone (`26..82 / 108`).

---

## 6. Offline Build, Deploy & Verification Rules

### Shared Core & macOS Desktop
```bash
cargo test --workspace
cargo run -p superapp-desktop -- --headless
cargo run --release -p superapp-desktop -- --bench-overview   # verify >= 60 FPS, 0 dropped @ 60Hz
```

### Android Galaxy Fold 8 (100% Offline Local Cache)
- **Pinned local versions**: JDK 21 (`/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home`), Android SDK (`compileSdk = 37`, `buildToolsVersion = "37.0.0"`, `minSdk = 31`, `targetSdk = 36`), NDK `28.2.13676358`, Gradle `9.8.1`, AGP `9.4.1`, Kotlin `2.4.21`, Compose `1.12.1`, Activity-Compose `1.13.0`, Lifecycle `2.11.0`, `androidx.window:window:1.5.0`, Coroutines & Serialization `1.11.0`.
- **Target device**: Physical Samsung Galaxy Fold 8 (`SM_F971B`, `arm64-v8a`, serial `R3GL70B5D3N`).
- **Build, test & deploy** (or `./android-v2.sh [build|test|run]`):
  1. Cross-compile Rust JNI (runs inside sandbox):
     ```bash
     CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$HOME/Library/Android/sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android31-clang \
       cargo build --release -p superapp-android-jni --target aarch64-linux-android --offline
     cp target/aarch64-linux-android/release/libsuperapp_android.so \
        android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so
     ```
  2. Assemble, test & deploy APK (requires host execution outside sandbox for `~/.gradle/native` and `adb` `tcp:5037`/USB):
     ```bash
     JAVA_HOME=/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home \
     ANDROID_HOME=$HOME/Library/Android/sdk \
     gradle -p android :app:testDebugUnitTest :app:assembleDebug --offline --no-daemon
     adb -s R3GL70B5D3N install -r android/app/build/outputs/apk/debug/app-debug.apk
     adb -s R3GL70B5D3N shell am start -W -S -n dev.superapp.v2/.MainActivity
     ```
- **Foldable Screenshot Rule**: Never use `adb exec-out screencap -p` (multi-display warning text corrupts PNG stdout). Always use `adb shell screencap -p /sdcard/shot.png && adb pull /sdcard/shot.png`.
- **Agent Sandbox Split Rule**: Keep `cargo test`, `cargo clippy`, `swift -module-cache-path /tmp/swift-mod-cache`, and Android Rust cross-compiles sandboxed; elevate ONLY Gradle, `adb`, GUI app launches, and `git add`/`git commit` (`.git/index.lock`).
- **Pre-Finish Verification Bar**:
  - Rust changes: `cargo test --workspace` + `cargo clippy --workspace --all-targets -- -D warnings` + `--headless` pass with zero workspace warnings.
  - Android changes: rebuild `.so` if Rust changed, `:app:testDebugUnitTest :app:assembleDebug --offline --no-daemon` compiles with zero Kotlin warnings (`allWarningsAsErrors = true`), cold-launch verified on `R3GL70B5D3N` when attached.
