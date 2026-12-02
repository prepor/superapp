# Superapp v2 — Design Specification

## 1. Vision: A Minimal Universal UI Language

Superapp v2 is a personal power-user operating environment built around a **universal UI language**—as few reusable UI bricks as possible, combined to express every application cleanly.

### The Six Composable UI Bricks
1. **`Header`**: Windows Phone-inspired oversized light display heading + tracked eyebrow + optional inline stat summary. Panels breathe directly into typography with no redundant per-panel titlebars or control strips.
2. **`ListView`**: The fundamental reusable collection brick powering Mail, Files, Contacts, Notes, Backlinks, Roadmaps, Checklists, SQL Tables, and SQL Query Results.
3. **`Meta`**: Structured key/value attributes with optional navigable child links.
4. **`Text`**: Unified default-selectable text brick (`Body`, `Subheading`, `Quote`, `Code/SQL`, `Callout`).
5. **`Feed`**: Chronological attributed entries (email threads, agent transcripts, activity logs) with selectable prose.
6. **`Editor`**: Live editable surface backed by panel-local `Cmd+Z` / `Cmd+Shift+Z` undo/redo.

---

## 2. Fundamental Building Block: The Reusable `ListView`

One engine (`superapp_core::listview`) and one renderer (`list_widget`) serve every list, table, and checklist:
- **Search & `@tag` Filtering**: Press `/` to search inline across all columns. Supports `@tag`, `@tag:value`, `@not:tag`, quoted values, inline `@` autocomplete, and non-blocking error diagnostics.
- **Multi-Selection Without Checkboxes**: Power-user lists omit checkbox clutter. Marked rows wear a crisp `3px` solid monochrome ink rail inside left padding (no text shift).
  - `Space`: toggle mark on cursor row (mark & unmark)
  - `Shift+↑/↓` (`Shift+j/k`): anchor-based range selection (reversing direction shrinks and deselects)
  - `Cmd+A`: toggle mark-all / deselect-all on matching rows
  - `Esc` / `Cmd+Shift+A`: clear all marks
  - `Cmd+Click` / `Shift+Click`: pointer mark & range-mark
  - **Hidden Marks Band**: Marked rows hidden by the active filter remain selected in a dedicated band above visible rows and still participate in footer batch actions.
- **Live Preview & Stable Cursor**: Walking rows or single-clicking in Main automatically updates Preview without moving focus; `Enter` or double-click promotes focus. Rows that stop matching a filter after a mutation stay gently retained in place until cursor moves.

---

## 3. Locus, Main Linear Hierarchy, and Live Right 1/3 Sidebar

A **Locus** is an anonymous, numbered spatial workspace (Loci have no user-assigned names—they are recognized directly by their live panels and index `1/N`) with two clear zones:
1. **Main Stage (Horizontally Scrollable)**:
   - Displays a single linear hierarchy of panels (`Parent → Child → Grandchild ...`, each panel having at most one parent and at most one child).
   - Panels define max width in `4..=12` units (`12` = full screen, `4` = 1/3 minimum).
   - Manual two-finger horizontal trackpad scroll (or `Shift+Wheel`) pans freely without snapping back; focus hops glide smoothly so the focused panel (and preview panel, when open) stay 100% visible on screen.
2. **Optional Right 1/3 Sidebar (Live Hierarchy Runner)**:
   - Always occupies the right 1/3 of the screen (`4/12` units); Main panels adapt cleanly to the remaining 2/3.
   - Holds a list of linear hierarchies with **only one sidebar hierarchy active at any point in time**.
   - Renders the active panel of that sidebar hierarchy **live inside the sidebar**.
   - **Children open in-place inside the same sidebar** (not horizontally scrollable).
   - Displays crisp **left/right chain indicators** (`‹ parent`, `child ›`, edge rails, and depth dots) whenever panels exist to the left or right, plus a **sidebar hierarchy switcher** at the top (`Cmd+Alt+↑/↓`, `Cmd+Alt+1..9`, or click).
   - When the sidebar is **closed** and holds hierarchies, a quiet monochrome **right-edge visual indicator** (`‹`, hierarchy dots, count) hugs the right edge of the workspace and opens the sidebar on click.
   - Focus crosses smoothly between Main and Sidebar (`←/→`, `Cmd+Shift+\`, or click).

---

## 4. Continuous Live-Panel Zoom-Out Overview & Structural Operations

- **True Continuous Zoom-Out (`Cmd+O` / `Cmd+0`)**: There is no separate overview view, modal, or blur transition. Pressing `Cmd+O` smoothly zooms **the exact same live panels** down in place via a critically damped spring while sibling Loci glide smoothly into the vertical stack from above and below, revealing each Locus's live Main chain, live right 1/3 Sidebar, and a `+ new locus` drop lane. Clicking any panel smoothly zooms right back in on that exact panel.
- **Direct Drag-and-Drop**: Drag any zoomed-out live panel (carrying its entire child hierarchy and severing its parent link) onto any Locus Main stage, any Locus Sidebar, or `+ new locus`.
- **Launcher (`Cmd+K`)**: Open panels in a new Locus or current Locus's sidebar. When matching an already existing panel, offers both **Switch** and **Move to Sidebar (without switching)**.
- **Direct Keyboard Moves**: `Cmd+Shift+S` moves focused panel (+ children) to current Locus's sidebar; `Cmd+Shift+E` extracts to a new Locus.

---

## 5. True Monochrome Visual Identity & Shared Footer

- **Borderless Non-Native Fullscreen, Zero Top Bar**: Covers the display's visible frame with zero OS window decorations, no top app bar, no per-panel headers, and a custom monochrome geometric app icon. Content runs edge-to-edge down to the Shared Footer.
- **True Neutral Monochrome (Light Only)**: Dark mode is intentionally omitted. Surfaces, borders, cursor wash, mark bars, and text selection use pure neutral grays and black.
- **Surgical Color Accents Only**:
  - Vermilion (`#D9381E`): destructive actions, filter syntax errors, urgent alerts.
  - Signal Blue (`#1A56DB`): tiny unread dot only.
- **Typography as Structure**: Oversized light display headings and quiet tracked eyebrows carry hierarchy (Windows Phone spirit). All text is **selectable by default** (`Cmd+C`).
- **Single-Row Action Bar (The Only Bar)**: No top bar, no second status bar, and no duplicated panel titles inside the bar. Left side renders Focused actions followed by a hairline divider (`›`) and Preview actions (`Shift+<key>`). Right side is strictly reserved for **global errors and actionable global notifications** (requiring user action, never ephemeral text toasts) plus a quiet `?` Help button.
- **Dedicated Effects System Panel (`system.effects`) & Help Modal (`?` / `Cmd+/`)**: Every emitted side effect (sent mail, saved note, archived threads, deleted files, clipboard copies, sync operations) is recorded into the isolated `EffectLog` and always inspectable/filterable/retryable in the dedicated **Effects** panel. Pressing `?` or `Cmd+/` opens the monochrome **Help** modal listing global keybindings and direct links to System Panels (`Effects`, `SQL Explorer`, `Agents`, `Panel Context`, `Navigational History`, and future system panels).

---

## 6. Panel Context, Local Undo, Nav History & Testability

- **Panel Context**: Exposes identity, subject, parent/child links, SQL provenance queries, and available actions (`Cmd+I` copies Markdown; `Cmd+Shift+I` inspects live).
- **Local Panel Undo Only**: Cross-app undo is dropped. `Cmd+Z` / `Cmd+Shift+Z` route strictly to the focused panel (Notes, Drafts, Milestones).
- **Dedicated Navigational History**: Opening, closing, focusing, and switching hierarchies/loci are recorded independently (`Cmd+[` Back, `Cmd+]` Forward, `Cmd+Y` History).
- **Testability by Design**:
  - **Isolated Effects** (`superapp_core::effects`): All OS/external side effects (`CopyToClipboard`, `SendMail`, `SaveNote`, `ArchiveThreads`, `DeleteFiles`) are emitted as data into an inspectable `EffectLog`.
  - **Deterministic Clock & Springs** (`FakeClock`, `Spring`).
  - **Headless E2E Harness** (`superapp_core::headless` and `cargo run -p superapp-desktop -- --headless`): Exercises layout invariants, ListView multi-select/deselect, live sidebar navigation, manual horizontal scroll, zoom-out Overview DnD, and isolated effects without a GUI window.

---

## 7. First-Class Performance Principle: 60 FPS Hard Budget

Responsiveness is treated as a **first-class design invariant**, not an afterthought:

- **Hard 60 FPS Target (`≤ 16.67ms` frame budget, zero dropped frames)**: Every interaction, horizontal pan, and continuous live-panel Overview zoom-out/zoom-in must hold at least **60 FPS** with zero dropped frames (`p95 < 16.67ms`), with comfortable headroom for 120Hz ProMotion displays.
- **Zero Per-Frame Data Rebuilding**: `PanelView` documents and `FooterSnapshot`s are cached per state revision and reused across animation frames; animations never re-scan stores or re-project `ListView`s.
- **True Continuous GPU Zoom (Zero Reflow, Zero Glyph-Atlas Thrashing)**: Continuous Overview zoom renders every panel at its native 1:1 layout and applies an isotropic GPU affine transform (`Window::paint_scaled_layer` / `ScaledSubtree`) directly to scene primitives, scaling existing 1:1 Retina glyphs in Metal's vertex shader (`TransformationMatrix`) with 4-tap Rotated Grid Super-Sampling (RGSS) in the fragment shader—zero text reflow, zero stepped font jumps, zero CoreText re-shaping, and zero glyph re-rasterization.
- **Viewport Culling**: Offscreen Loci and offscreen Main panels are culled before layout and paint.
- **Optimized Dependencies Always**: `[profile.dev.package."*"] opt-level = 3` keeps GPUI, Taffy, and rendering dependencies fast even during rapid dev iteration.
- **Repeatable Live Perf Benchmark**: `superapp-desktop --bench-overview` (or `SUPERAPP_PERF=1`) measures real end-to-end frame intervals, `render_cpu_ms`, `avg_fps`, `min_fps`, `p95`, and dropped frames @ 60Hz / 120Hz so performance regressions are caught immediately.
