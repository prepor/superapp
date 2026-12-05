# Superapp v2 — Terminal App Specification

> **Status**: Implemented (macOS Desktop-only; strictly excluded from Android builds).
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/terminal/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/terminal/docs/AGENTS_SPEC.md), [CUSTOM_PANELS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/terminal/docs/CUSTOM_PANELS_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/terminal/docs/TESTING.md).
> **v1 Reference**: Audited against `main:docs/book/src/terminal.md` and `main:app/src/apps/terminal/*` (never merged; redesigned cleanly from scratch for Superapp v2's GPUI + `superapp-core` + `AppRegistry` architecture).

---

## 1. Product Vision & Confirmed Decisions

The Terminal app brings fast, native local login shells directly into Superapp v2's spatial workspace — side by side with Mail, Agents, SQL Explorer, and Custom Panels, dockable into the `4u` Sidebar, zoomable live in Overview at 60/120 FPS, and seamlessly inspectable by the built-in Claude 5.5 agent via `⌘I` / `⇧⌘A` and read-only tools.

### Confirmed Decisions
1. **Light Monochrome Surface Matching Superapp v2**:
   - Uses Superapp v2's light-only aesthetic (`#FFFFFF` focused / `#FAFAFA` unfocused background, `#111111` default ink, neutral monochrome selection & search marks) paired with a high-contrast light-tuned 16-color ANSI palette and `CSI ? 996 n` (`ColorScheme::Light`) reporting so modern TUIs (Neovim, Claude Code, fish, lazygit) adapt cleanly out of the box.
2. **Ghostty VT Engine (`libghostty-vt = "=0.2.1"`) + `portable-pty 0.9`**:
   - Reuses Ghostty's battle-tested VT state machine (statically linked via Zig `0.15.2` + Apple Silicon SDK wrapper; zero runtime Zig dependency), painted natively in GPUI / Metal.
   - Fixes v1's scrollback sizing bug (`max_scrollback` in `libghostty-vt 0.2.1` is **bytes**, not lines; v2 sets **`10 MiB`** per terminal so 4,000–10,000+ lines survive cleanly while capping memory).
3. **Interactive TUI Upgrades Beyond v1**:
   - **Mouse reporting (X10 / Normal / Button / Any + SGR / UTF-8 / urxvt / SGR-Pixels)** via `libghostty_vt::mouse::Encoder` for `vim`, `tmux`, `htop`, Claude Code, etc., with **`Shift+drag` override** to force local text selection at any time.
   - **`Cmd+Click` URLs & OSC 8 hyperlinks** (native `GridRef::hyperlink_uri` + soft-wrap-aware plain-text `https://`/`http://`/`mailto:` detector), with `PointingHand` cursor and hover underline while `Cmd` is held.
4. **Native Panel Context (`⌘I` / `⇧⌘A`) + Read-Only Agent Tools**:
   - `⌘I` / `⇧⌘I` / `⇧⌘A` include terminal session metadata (`title`, `cwd`, foreground command, dimensions, exit status) plus a bounded plain-text excerpt (active selection if present, otherwise recent viewport/scrollback tail).
   - Registers three `ActionGate::AutoRun` tools in `AppRegistry`: `terminal.list`, `terminal.read`, and `terminal.open`. No remote typing (`send_input`) or killing (`close`) from the agent.
5. **macOS Desktop-Only & Ephemeral**:
   - Completely excluded from Android builds (`libsuperapp_android.so` gains zero PTY/VT/Zig dependencies, hidden from Android Launcher, graceful monochrome "Desktop only" notice if referenced).
   - Processes and raw scrollback are strictly local and ephemeral: zero Terminal SQLite tables, zero E2EE sync, immediate process-group kill + reap on panel close or app exit. (Explicit agent `terminal.read` tool outputs and frozen `⇧⌘A` context pills are persisted inside the user's Agent conversation history like other tool outputs, with SGR-8 concealed text strictly redacted.)

### Explicitly Out of Scope (v1 of Terminal)
- Dark terminal theme / user color theme picker.
- Option-as-Meta/Alt remapping (`Option` keeps standard macOS character composition / dead keys, matching v1).
- Extended Kitty keyboard protocol (`CSI u` / `kitty_keyboard_flags` progressive enhancement).
- Inline graphics protocols (Kitty graphics, Sixel, iTerm2 inline images).
- OSC 52 clipboard read or write (untriaged remote output cannot read or overwrite the system clipboard).
- Agent write/control tools (`terminal.send_input`, `terminal.close`).
- Multiplexing or re-attaching shell sessions across Superapp restarts (restoring from Nav History starts a fresh shell).
- Local PTY or SSH terminal on Android Galaxy Fold 8.

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust**, and `crates/agents` + `crates/android-jni` remain **100% free of `libghostty-vt`, `portable-pty`, and Zig**:

```text
crates/core          Pure ShellState, PanelState::Terminal, TerminalPanelSummary,
                     Brick::Terminal(TerminalBrickModel), TERMINAL_APP descriptor,
                     PanelContextSection (reusable non-SQL context excerpt),
                     Launcher fresh-root + open-terminal entries, deterministic demo shell
crates/terminal      NEW desktop-only crate (depended on ONLY by crates/desktop):
                     - process.rs  (portable-pty spawn, bounded output queue, macOS proc_name + cwd)
                     - engine.rs   (libghostty-vt 0.2.1 state, light ANSI palette, key/mouse/paste)
                     - search.rs   (case-insensitive scrollback+screen find, TrackedGridRef anchor)
                     - links.rs    (native OSC 8 hyperlinks + soft-wrap plain-text URL detection)
                     - session.rs  (off-UI-thread TerminalManager & immutable Arc<TerminalFrame>)
crates/agents        Defines lightweight `TerminalReadBridge` trait (`Option<Arc<dyn ...>>`):
                     - macOS desktop injects `TerminalManager` adapter
                     - Android passes `None` (returns `platform_unsupported`, zero crate dep!)
crates/desktop       - render_terminal.rs (custom GPUI Metal Element + inline Find bar)
                     - shell/terminal_host.rs (syncs open panels <-> TerminalManager, shutdown reap)
                     - assets/fonts/ (Geist Mono + Noto Sans Symbols 2 + Symbols Nerd Font Mono)
                     - shell/input.rs (zero-click focus, IME EntityInputHandler, Fullscreen Esc, mouse)
crates/android-jni   Zero dependency on crates/terminal; hides terminal from Android Launcher
android/             Renders clean monochrome "Desktop only" notice if Brick::Terminal ever arrives
```

### Toolchain & Apple Silicon Zig Build Hygiene
- **`mise.toml`**: Add plain-string `zig = "0.15.2"` under `[tools]` (plain strings require zero interactive `mise trust` prompts; do not use table syntax).
- **Apple Silicon SDK Wrapper (`scripts/zig-wrapper/zig` + `scripts/zig-wrapper/macos-sdk/xcrun`)**:
  - Newer Xcode SDKs (e.g., `MacOSX26.x` / `MacOSX27.2`) expose only `arm64e-macos` in `usr/lib/libSystem.tbd`, which Zig `0.15.2` cannot link.
  - When `uname -s = Darwin && uname -m = arm64` and the active SDK lacks `arm64-macos`, the wrapper scopes `SDKROOT` and a local `xcrun` shim **only to the Zig subprocess** using an installed Command Line Tools / Xcode `MacOSX14*.sdk` or `MacOSX15*.sdk` (e.g., `/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk`).
  - Wired cleanly in `scripts/verify.sh`, `scripts/run-desktop.sh`, and documented in `README.md` (keeping Android `cargo build --release -p superapp-android-jni --target aarch64-linux-android --offline` completely unaffected).
- **Offline/Warm Builds**: Respects `libghostty-vt-sys`'s `GHOSTTY_SOURCE_DIR` and `GHOSTTY_ZIG_SYSTEM_DIR` env vars when present; first build compiles and statically links `libghostty-vt` so the resulting desktop binary needs no Zig at runtime.

---

## 3. Visual Design: Light Monochrome Surface, ANSI Palette & Fonts

### Surface & Chrome Tokens (Strict `DESIGN.md` Adherence)
- **Zero Per-Panel Titlebar / Zero Eyebrow Label**: Terminal fills its panel card edge-to-edge (with crisp `10px` inner grid padding `PAD = 10.0`), wearing Superapp v2's standard focused (`1px #181818`) / unfocused (`1px #E0E0E0`) / Fullscreen (`2px #111111`) frame.
- **Background**:
  - Focused panel: `#FFFFFF` (`Theme::panel_focused_bg`)
  - Unfocused / preview panel: `#FAFAFA` (`Theme::panel_bg`)
- **Default Foreground Ink**: `#111111` (`Theme::ink`).
- **Cursor**:
  - Focused panel: `#111111` fill (`CursorVisualStyle::Block` renders `#FFFFFF` inverted cell glyph; `Bar` renders `2px` vertical bar; `Underline` renders `2px` bottom rule).
  - Unfocused panel: `1.5px` `#8A8A8A` hollow outline for `Block` (or `#8A8A8A` stroke for `Bar`/`Underline`) so cursor position stays legible without competing with the active panel.
  - Cursor blinking is off by default (steady, zero distraction, zero idle repaints).
- **Selection & Search Highlights (Pure Neutral Monochrome)**:
  - Active text selection: `#E3E3E3` (neutral monochrome wash matching `Theme::text_selection_bg` over `#FFFFFF`).
  - Non-current search matches: `#EAEAEA` wash (`Theme::cursor_bg`).
  - Current search match: inverted `#111111` background + `#FFFFFF` foreground (immediately distinct and synchronized with active selection).
  - Hovered link (`Cmd` held): `1px` solid `#111111` underline under the exact link span + `CursorStyle::PointingHand`.
- **Find Bar (`⌘F`)**: Sits cleanly above the grid (mirroring `ListView`'s inline filter strip: `#F8F8F8` surface, `1px #E0E0E0` bottom hairline, mono input `"find in output…"`, match counter `"3 of 12"` / `"no matches"`, compact `↑` / `↓` buttons). Hidden (`0px`) when Find is closed.
- **Status Footer Strip**: Shown **only** when the shell has exited or failed to start (`24px` `#F5F5F5` strip with `1px #EBEBEB` top hairline; `#525252` text for normal exit, `#D9381E` Vermilion for spawn/I/O errors). Zero chrome while the shell is running.

### Light-Tuned 16-Color ANSI Palette
Configured via `Terminal::set_default_fg_color`, `set_default_bg_color`, `set_default_cursor_color`, and `set_default_color_palette` (preserving OSC 4 runtime overrides and full 256-color / 24-bit RGB truecolor). Every foreground ANSI index meets legible contrast against `#FFFFFF`:

| Index | ANSI Name | Normal (0–7) | Bright (8–15) | Notes |
|---|---|---|---|---|
| 0 / 8 | Black | `#111111` | `#6E7781` | Deep ink / muted slate comments |
| 1 / 9 | Red | `#C42B1C` | `#D9381E` | Errors / diffs (bright aligns with Vermilion) |
| 2 / 10 | Green | `#1A7F37` | `#116329` | Success / git additions |
| 3 / 11 | Yellow | `#9A6700` | `#7D4E00` | Warm dark ochre (never unreadable pale yellow) |
| 4 / 12 | Blue | `#0969DA` | `#1A56DB` | Paths / links (bright aligns with Signal Blue) |
| 5 / 13 | Magenta | `#8250DF` | `#6639BA` | Keywords / git refs |
| 6 / 14 | Cyan | `#1B7C83` | `#136068` | Deep teal |
| 7 / 15 | White | `#57606A` | `#424A53` | Readable mid-slate fg when apps emit `CSI 37/97 m` |

- **Light Color-Scheme Reporting**: `Terminal::on_color_scheme` answers `ColorScheme::Light` to `CSI ? 996 n` (DEC mode 2031), allowing Neovim, Claude Code, fish, and other TUIs to auto-select light themes.
- **Faint (`SGR 2`)**: Blends cell foreground toward background at `0.55` alpha (never dropping below readable contrast).

### Bundled Typography & Prompt Glyphs
- Unmodified open-source fonts bundled in `assets/fonts/` (loaded once at desktop boot via GPUI `cx.text_system().add_fonts(...)`) with accompanying license files:
  1. **Geist Mono** (`GeistMono-Variable.ttf` + `GeistMono-Italic-Variable.ttf`, OFL) — primary variable monospace face covering Regular, Bold, Italic, and Bold Italic weights.
  2. **Noto Sans Symbols 2** (`NotoSansSymbols2-Regular.ttf`, OFL) — Unicode prompt arrows (`❯`, `❮`), status marks (`✓`, `✗`), dingbats.
  3. **Symbols Nerd Font Mono** (`SymbolsNerdFontMono-Regular.ttf`, MIT) — Powerline separators (``, ``), Starship/prompt icons (``, `󰅩`).
  4. Native macOS CoreText fallback for CJK wide characters and emoji.
- Default terminal font size: `13px`, cached once per `App` via GPUI `Global`, with cell metrics measured once from `"M"` and exact cell-ratio rescaling into Ghostty's integer-cell mouse encoder so painted columns and reported TUI mouse columns match 1:1 with zero drift.

---

## 4. Panels, Launcher, Layout & Lifecycle

### Panel Identity & Multi-Instance Semantics
- Canonical key: `PanelKey { kind: "terminal.session", arg: "<session_id>" }` (where `<session_id>` is a monotonically unique local ID like `term-1`, `term-2`, …).
- Launcher template sentinel: `PanelKey { kind: "terminal.session", arg: "new" }` (or `"new:<url_encoded_cwd>"` for programmatic directory launch). Launching `"new"` **always allocates a fresh unique `<session_id>`** — never deduplicating onto an existing open terminal.
- Default panel width: **`6u`** (half desktop screen), freely resizable across **`4..=12u`** via global `⌘-` / `⌘+` and solo-maximizable via **`⇧⌘F` Fullscreen**. Works identically inside Main Stage or parked in the `4u` right Sidebar.

### Dynamic Titles & Launcher (`⌘K`)
- Panel title: **`Terminal: <label>`**, where `<label>` resolves in priority order:
  1. Non-empty OSC 0 / OSC 2 title from `Terminal::title()`, else
  2. macOS foreground process group leader name (`libc::proc_name(master.process_group_leader())`, polled every `250 ms` off the UI thread so even silent commands like `sleep` or `cargo build` update the label), else
  3. `"shell"` (or `"demo shell"` in headless/scripted mode).
- macOS Menu Bar app name: **`Terminal`**.
- **Launcher entries**:
  - **`New Terminal`** (`kind_label = "Terminal"`, subtitle `"Local login shell in PTY · desktop only"`, `fresh = true` so `existing` is always `None` even when terminals are open). Supports `⏎` (New Locus) and `⌘⏎` / `⌥⏎` (Sidebar focused / parked).
  - Every currently open `terminal.session` panel automatically appears in Launcher search (and empty-query open-panels matching) as **`Terminal: <label>`** with subtitle showing abbreviated CWD (e.g. `~/code/superapp · Locus 2`), supporting Superapp v2's standard **Switch**, **Move to Sidebar**, and **Extract to New Locus**.

### Live PTY Resizing & `ScaledSubtree` Overview Invariant
- `cols = floor((grid_w - 2 * PAD) / cell_w).clamp(2, 1000)`
- `rows = floor((grid_h - 2 * PAD - status_h) / cell_h).clamp(1, 1000)`
- Changing width (`⌘-`/`⌘+`), entering/exiting Fullscreen (`⇧⌘F`), opening/closing Sidebar (which compresses Main), moving a terminal into/out of Sidebar, or toggling the Find bar resizes Ghostty and sends `TIOCSWINSZ` (`SIGWINCH`) to the PTY **in place**, preserving the running process, scrollback, cursor, and partial input.
- **Overview Zoom Lock**: While `overview_open || overview_spring > 0.001`, panels render inside `ScaledSubtree` at their exact native 1:1 layout size — the terminal **MUST NOT** emit resizes during zoom and scales live via Metal RGSS at ≥60 FPS.

### Bottom Action Bar & Exit/Close Lifecycle
- **Panel-local actions** (Bottom Action Bar only — never duplicated inside per-panel toolbars):
  - `Find` (`⌘F`, `terminal.find`) — raises/focuses the inline Find bar.
  - `Clear` (`terminal.clear`) — clears screen and scrollback (`CSI 2 J CSI 3 J CSI H`), clears selection & Find marks.
  - `Restart Shell` (`terminal.restart`) — enabled/shown when the shell has exited or errored; spawns a new PTY in the panel's last known `cwd` (falling back to `$HOME`), keeping the same panel slot and width.
- **No bespoke width actions**: Global `⌘-`/`⌘+` and `⇧⌘F` handle sizing per `DESIGN.md`.
- **Closing & Shutdown**:
  - Superapp terminals are ephemeral, device-local panel sessions. `⌘W` (or Overview close) removes the panel and immediately sends `Close` to `TerminalManager`, which terminates all surviving process groups in the PTY's POSIX session (`SIGHUP`, 50–80 ms grace period, then `SIGKILL` escalation across shell, foreground, and job-control background groups — processes intended to outlive a terminal panel must detach into a new session via `setsid`/`launchd`) and reaps the shell on its supervisor thread — **never blocking the UI thread** and **never stalling behind a full output queue** (even during `yes`).
  - Natural shell exit also closes all master PTY descriptors, joins reader/writer threads cleanly, and escalates `SIGHUP` → `SIGKILL` to any surviving HUP-ignoring process groups left in that PTY's POSIX session so closed/exited terminals never leak orphan background processes.
  - App quit (`⌘Q` / window close) calls `TerminalManager::shutdown()`, waiting for BOTH active and already-closing workers to finish killing and reaping before process exit.
  - Reopening a previously closed `terminal.session` via Navigation History (`⌘[` / `⌘Y`) spawns a fresh shell in its saved `cwd` (empty fresh buffer).

---

## 5. Input, Keyboard, IME, Mouse & Links Contract

### Focus & Zero-Click Discipline
- Opening a terminal, closing Launcher/Overview/Context Inspector back to a terminal, or focusing an existing terminal panel (`⌘1..9`, `⌃Tab`, `⌘[`/`⌘]`, `⌘B`, click) immediately routes keyboard and IME input to the PTY with **zero extra click**.
- Focus gain/loss sends `DECSET 1004` focus events (`\x1b[I` / `\x1b[O`) via `libghostty_vt::focus::Event` whenever the child app enabled `VtMode::FOCUS_EVENT`.

### Keyboard Routing Priority Matrix
Every handled keystroke calls `cx.stop_propagation()` (zero macOS `NSBeep`):

| Priority | Condition | Keys & Behavior |
|---|---|---|
| 1 | **Global Shell / OS** | `⌘Q` (quit + reap terminals), `⌃Tab` (MRU Locus Switcher), `⌘K` (Launcher), `⌘O`/`⌘0` (Overview), `⌘W` (Close panel), `⌘-`/`⌘+` (Width), `⇧⌘F` (Fullscreen toggle), `⌘B`/`⌘\`/`⇧⌘B` (Sidebar), `⌘[`/`⌘]` (Back/Forward), `⌘Y` (History), `⌘1..9` (Switch Locus), `⌥⌘↑/↓` & `⌥⌘1..9` (Sidebar hierarchies), `⌘I`/`⇧⌘I` (Panel Context), `⇧⌘A` (Ask Agent), `⌘/` (Help), `⇧⌘L` (Effects), macOS `⌘Tab`/`⌘H`/`⌘M`. |
| 2 | **Find Bar Focused** | Typing & macOS text-editing shortcuts edit the Find query (zero bytes leak to PTY). `Enter` / `↑` = older match; `Shift+Enter` / `↓` = newer match (wrapping). `⌘F` = select all in Find input. `Esc` = close Find bar, keep match selected, return focus to grid. |
| 3 | **Terminal Grid Focused (`Cmd` chords)** | `⌘F` = open/focus Find bar (restoring & selecting last query). `⌘C` = copy selection (trimmed, soft-unwrapped via `format_selection_buf`) if non-empty. `⌘V` = paste clipboard through `libghostty_vt::paste::encode` (sanitizes unsafe controls + wraps in `\x1b[200~`…`\x1b[201~` when `VtMode::BRACKETED_PASTE` is set). `⌘A` = select all (`select_all`). |
| 4 | **Terminal Grid Focused (`Esc` in Fullscreen)** | **`Esc` ALWAYS goes to the PTY (`0x1b`)** even when the terminal panel is in **Fullscreen (`⇧⌘F`)** so Vim, Neovim, Claude Code, and `less` behave natively. Exit Fullscreen via `⇧⌘F` or clicking the `FULLSCREEN` pill in the Bottom Action Bar. |
| 5 | **Terminal Grid Focused (All Other Keys & IME)** | Plain text, macOS `Option`-composed characters, dead keys, and IME compositions arrive via GPUI `EntityInputHandler` / `KeyDown` and write UTF-8 to the PTY. All non-`⌃Tab` `Ctrl+*` chords (`Ctrl+A..Z`, `Ctrl+Space`, `Ctrl+[`, `Ctrl+]`, `Ctrl+\`, `Ctrl+-`), arrows, Home/End, PgUp/PgDn, Backspace, Delete, Insert, Tab, `Shift+Tab`, Enter, F1–F12 encode via `libghostty_vt::key::Encoder` (`set_options_from_terminal` honoring DECCKM application cursor keys, etc.). Typing/pasting clears selection and snaps viewport to bottom. |

### Mouse Reporting, Local Selection & Scrolling
- **Mouse Tracking (`term.is_mouse_tracking() && !shift`)**:
  - When a TUI enables X10 (`9`), Normal (`1000`), Button-Event (`1002`), or Any-Event (`1003`) mouse tracking, pointer press, release, drag/motion (filtered by active mode inside Ghostty), and scroll wheel (`Button::Four` / `Button::Five`) are encoded through `libghostty_vt::mouse::Encoder` (`set_options_from_terminal` + `EncoderSize` with `PAD` offsets, covering X10, UTF-8, SGR `1006`, urxvt `1015`, and SGR-Pixels `1016`) and written to the PTY.
  - Holding **`Shift`** bypasses mouse reporting so the user can always select/copy text inside `vim`, `tmux`, `htop`, or Claude Code.
- **Local Text Selection (`!term.is_mouse_tracking() || shift`)**:
  - Click-drag selects character spans (anchored with `TrackedGridRef` so live output doesn't corrupt the selection start; dragging past top/bottom edge gently scrolls scrollback).
  - Double-click selects word (`Terminal::select_word`).
  - Triple-click selects logical line (`Terminal::select_line`).
  - Clicking the grid while the Find bar is open transfers keyboard focus back to the grid without closing the Find bar.
- **Scroll Wheel / Trackpad**:
  - Vertical scroll over the terminal grid is always consumed (never leaks to stage/panel scroll):
    1. Mouse-tracking active & `!shift` → encoded wheel press to PTY.
    2. Alternate screen active & `VtMode::ALT_SCROLL` (`1007`) → Up/Down arrow keys to PTY.
    3. Otherwise → smooth pixel-remainder-accumulated scrollback (`ScrollViewport::Delta`).
  - Clearly horizontal trackpad swipes (`|dx| >= |dy| * 0.9` while not mouse-dragging) still pass through to pan the Main Stage horizontally.

### `Cmd+Click` Hyperlinks (OSC 8 + Plain-Text URLs)
- **Resolution priority** at hovered/clicked cell `(x, y)` (on viewport):
  1. **OSC 8 Hyperlink**: Fast path checks `Row::has_hyperlink()` and `Cell::has_hyperlink()`; if true, extracts exact URI via `GridRef::hyperlink_uri(&mut buf)` and highlights all contiguous cells sharing that hyperlink URI.
  2. **Plain-Text URL**: Reconstructs the logical line across soft-wrapped rows (`Row::is_wrapped()` / `Row::is_wrap_continuation()`) around row `y`, scans for `https://`, `http://`, or `mailto:` spans containing cell `x`, and strips unmatched trailing punctuation (`.`, `,`, `;`, `:`, `!`, `?`, `'`, `"`, unbalanced `)` / `]` / `}`).
- **Interaction & Safety**:
  - Holding `Cmd` while hovering a link shows `CursorStyle::PointingHand` and paints a `1px` `#111111` underline across the link's visible cells.
  - `Cmd+Click` opens the URL via `macos::open_external_url` (strictly allowing only `https://`, `http://`, `mailto:` — rejecting `file://`, `javascript:`, or arbitrary schemes from untrusted terminal output) and consumes the event (no PTY mouse click, no text selection).

### Inline Find Bar (`⌘F`)
- Matches across the entire scrollback + active screen via `Formatter::Plain` (case-insensitive length-preserving fold, non-overlapping per grid row), reusing Ghostty's `TrackedGridRef` anchor so the current match stays pinned to its cell across new output and scrollback pruning.
- Initial current match = newest match on or above the visible viewport (or first match below it).
- Current match is simultaneously set as the terminal selection (immediately copyable with `⌘C`) and scrolled to vertical center if off-screen.
- Match counter displays `"{current} of {total}"` or `"no matches"`; live PTY output marks search dirty and rescans lazily on next frame snapshot (capped so flood output doesn't starve rendering).

---

## 6. Panel Context (`⌘I` / `⇧⌘A`) & Built-In Agent Integration

### Upgraded `PanelContext` for Terminal Panels
`PanelContext` in [panel.rs](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/terminal/crates/core/src/panel.rs) gains an optional reusable `extra_sections: Vec<PanelContextSection>` (`{ heading, body_markdown }`) so non-SQL panels (Terminal today, Files/Editors tomorrow) surface live excerpts cleanly alongside `about` and `sql_queries`:

- **Metadata in `about`**:
  - Title, live CWD (from OSC 7 `Terminal::pwd()`, falling back to macOS `PROC_PIDVNODEPATHINFO` on foreground/shell PID, falling back to launch `cwd`), foreground command, grid size (`cols×rows`), and run state (`running` or `exited: ...`).
- **Bounded Excerpt Section**:
  - If the terminal currently has a non-empty text selection: `## Terminal Selection` (up to `16 KiB`, trimmed unwrapped plain text).
  - Otherwise: `## Terminal Output (tail)` — last ~120 non-empty lines ending at the bottom of the screen (up to `16 KiB`, clean `Format::Plain` text with ANSI escapes stripped, truncation note if clipped).
  - If Ghostty reports `cursor_password_input()` (hidden password prompt), appends a note that password entry is active and excludes hidden input.
- Works identically across:
  - **`⌘I`** (Copy Panel Context Markdown with `superapp-panel: terminal.session "<session_id>"` header → pasting into Agent composer creates a pill),
  - **`⇧⌘I`** (live Context Inspector overlay), and
  - **`⇧⌘A`** (Ask Agent → opens chat with the frozen terminal snapshot pill attached!).

### Declarative `TERMINAL_APP` & Agent Tools (`crates/core/src/registry.rs`)
`TERMINAL_APP` registers `0` SQLite tables (ephemeral, never synced) and `4` deferred tools:

| Action Name | Lane | Gate | Writes | Input Schema & Behavior |
|---|---|---|---|---|
| `terminal.list` | `CoreShell` | `AutoRun` | `false` | `{}` → Lists all open `terminal.session` panels (`panel_id`, `session_id`, `title`, `cwd`, `foreground_command`, `cols`, `rows`, `running`, `status`, `locus_index`, `in_sidebar`). On Android returns `{ available: false, terminals: [], reason: "Terminal is desktop-only (macOS)" }`. |
| `terminal.read` | `BackgroundWorker` (via `TerminalReadBridge`) | `AutoRun` | `false` | `{ session_id?: string, panel_id?: integer, tail_lines?: integer (default 200, max 1000), max_bytes?: integer (default 32768, max 65536), screen_only?: boolean (default false) }` → Reads clean plain-text output from the targeted open terminal without blocking the UI thread. Returns `{ session_id, title, cwd, running, status, cols, rows, total_rows, returned_rows, truncated, text }`. |
| `terminal.exec` | `BackgroundWorker` (via `TerminalReadBridge`) | `AskApproval` | `true` | `{ session_id?: string, panel_id?: integer, command: string (1..=8192 bytes), enter?: boolean (default true), wait_ms?: integer (default 5000, max 30000), tail_lines?: integer (default 200, max 1000), max_bytes?: integer (default 32768, max 65536) }` → Pauses on an inline Allow/Refuse card showing full command, target terminal, and live CWD (pinned to the resolved `session_id`), refuses exited / alternate-screen TUI / password-prompt sessions and raw control characters, injects the command into the live interactive PTY, waits asynchronously (cancellable via Stop) for foreground-job / output settlement, and returns the bounded plain-text output tail. Desktop-only (macOS). |
| `terminal.open` | `CoreShell` | `AutoRun` | `true` | `{ cwd?: string, target?: "sidebar" \| "new_locus" (default "sidebar"), focus?: boolean (default true) }` → Opens a new local login shell panel (validating `cwd` is an existing directory on desktop, falling back to `$HOME`), returning `{ panel_id, session_id, cwd }`. On Android returns structured `platform_unsupported`. |

- **Zero Android Coupling**: `crates/agents` defines the `TerminalReadBridge` trait (`read_terminal`, `inspect_terminal`, `exec_terminal`, `poll_terminal_exec`). `crates/desktop` implements it backed by `TerminalManager`; `crates/android-jni` passes `None`.
- **Prompt Index**: `TERMINAL_APP.agent_overview` adds 2 concise lines to the cached prompt index explaining that terminals are local ephemeral macOS shells inspectable via `terminal.list`/`terminal.read`, openable via `terminal.open`, and runnable via approval-gated `terminal.exec` (while never closeable by agents).

---

## 7. Performance, Concurrency & Security Invariants

1. **Off-UI-Thread VT & PTY Processing (60/120 FPS Guarantee)**:
   - Each session runs a dedicated PTY supervisor + reader + writer (with a 16-slot bounded `sync_channel` of 16 KiB chunks = 256 KiB in-flight backpressure cap).
   - VT parsing (`vt_write`), search rescanning, and frame snapshotting execute on the `TerminalManager` worker loop (processing at most 256 KiB per pass and coalescing wakeups to GPUI), publishing immutable `Arc<TerminalFrame>` snapshots.
   - GPUI paints only the visible viewport rows using batched run-length background quads + per-row `ShapedLine` caching keyed by row content/style hash (zero CoreText re-shaping on unchanged rows!).
2. **Bounded Memory**:
   - `max_scrollback = 10 * 1024 * 1024` (10 MiB bytes per terminal).
   - `terminal.read` output capped at 64 KiB; `PanelContext` excerpt capped at 16 KiB.
3. **Guaranteed Process Reaping**:
   - Dropping a session, letting its shell exit naturally, or closing Superapp closes all master descriptors, joins reader/writer threads, terminates all surviving process groups in the PTY's POSIX session (`SIGHUP` → `SIGKILL` escalation; daemons meant to outlive a panel must call `setsid`), and reaps via `wait`, regardless of whether the output queue is saturated. `TerminalManager::shutdown()` joins both active and in-flight closing sessions before exit.
4. **URL & Environment Safety**:
   - PTY environment sets `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=superapp`, `TERM_PROGRAM_VERSION=<pkg_version>` and spawns the user's default login shell (`CommandBuilder::new_default_prog()`).
   - `Cmd+Click` strictly enforces `https://`, `http://`, and `mailto:` schemes (identical to `macos::open_external_url`).
   - `terminal.open(cwd)` canonicalizes/verifies `cwd.is_dir()` before spawning (never passes untrusted shell arguments or commands!).
5. **Deterministic Headless Mode**:
   - `--headless` and unit tests use an in-process **Demo Shell** (`echo`, `clear`, `stty size`, `exit`, `^C`, backspace, OSC 2 title demo) — tests never spawn the user's real login shell unless explicitly running real-PTY unit tests in `crates/terminal`.

---

## 8. Testing & Verification Plan

1. **`crates/terminal` Unit & Real-PTY Tests**:
   - Colors (light ANSI 0..15 + 256-color + truecolor), wide CJK chars, combining graphemes, alternate screen, reflow on resize.
   - Scrollback capacity test verifying `>= 4,000` lines are retained (guards against `max_scrollback` byte-vs-line regression).
   - `CSI ? 996 n` color-scheme query returns `Light` (`\x1b[?997;2n`).
   - Key encoding (DECCKM normal vs application cursor arrows, `Ctrl+C`, `Shift+Tab`, function keys).
   - Mouse encoding (`SGR`, `X10`, press/release/drag/wheel) + `Shift` bypass selection.
   - Selection & copy across soft-wrapped lines, wide glyphs, double-click word, triple-click line, bracketed paste encoding & control sanitization.
   - Hyperlinks: OSC 8 `GridRef::hyperlink_uri` span extraction + plain-text URL detection across soft wraps + trailing punctuation stripping + unsafe scheme (`file://`, `javascript:`) rejection.
   - Find: case-insensitive scanning, wrap-around stepping, `TrackedGridRef` cell anchoring across live output and scrollback pruning, alternate screen isolation.
   - Real PTY (Unix/macOS): input/output round-trip, live `stty size` after resize, macOS `proc_name` foreground job title tracking (`bash` → `sleep` → `bash`), CWD tracking, and flooding child (`/usr/bin/yes`) fast `< 100 ms` drop + verified PID reap.
2. **`crates/core` & `--headless` E2E Suite**:
   - Launcher `"New Terminal"` fresh spawning (multiple independent terminals) + live `Terminal: <title>` switching & move-to-Sidebar.
   - Panel width (`4..=12u`), Fullscreen (`⇧⌘F`) with `Esc` routed to terminal rather than exiting Fullscreen, Sidebar docking.
   - `PanelContext` (`⌘I` / `⇧⌘A`) Markdown & frozen pill snapshot including terminal excerpt.
   - `terminal.list` / `terminal.open` CoreShell dispatch + Android `platform_unsupported` behavior & Launcher exclusion.
3. **`crates/desktop` GPUI Verification**:
   - Input & focus routing tests (zero-click typing after open/Launcher dismiss, Find bar focus isolation, `Cmd+W` closes while typing, `Cmd+Click` URL open, IME text input).
   - `--smoke-window` clean launch + `--bench-overview` confirming `>= 60 FPS` (0 dropped @ 60Hz) with a live mounted terminal panel in Overview.
4. **Android & Full Workspace Gates**:
   - Confirm `cargo tree -p superapp-android-jni` contains ZERO `superapp-terminal`, `libghostty-vt`, or `portable-pty`.
   - Full `scripts/verify.sh --full` green (clippy `-D warnings`, workspace tests, `--headless`, Android `.so` + `:app:testDebugUnitTest :app:assembleDebug --offline`).

---

## 9. Phased Implementation Milestones

- **M1 — Toolchain & `crates/terminal` Engine**:
  - Add `zig = "0.15.2"` to `mise.toml` + `scripts/zig-wrapper/` Apple Silicon SDK shim.
  - Build `crates/terminal` (`process.rs`, `engine.rs`, `search.rs`, `links.rs`, `session.rs`) with `libghostty-vt = "=0.2.1"`, `portable-pty = "0.9"`, 10 MiB scrollback, light monochrome ANSI palette, `ColorScheme::Light`, SGR/X10 mouse encoder, OSC 8 + URL detection, find engine, and full unit + real-PTY test suite.
- **M2 — Pure `superapp-core` Model, Launcher & Android Boundary**:
  - Add `PanelState::Terminal`, `Brick::Terminal`, `PanelContextSection`, `TERMINAL_APP` descriptor, Launcher fresh-root + live-session surfacing, deterministic demo shell, Android Launcher exclusion + "Desktop only" notice card, and `--headless` E2E tests.
- **M3 — macOS GPUI Renderer, Fonts, Input & `TerminalHost`**:
  - Bundle Geist Mono + Noto Sans Symbols 2 + Symbols Nerd Font Mono in `assets/fonts/` and register via `add_fonts`.
  - Implement Metal custom `Element` in `crates/desktop/src/render_terminal.rs` (`ScaledSubtree`-safe, per-row shaping cache, selection/match/link-hover/cursor rendering) + inline `⌘F` Find bar.
  - Wire `shell/terminal_host.rs` (lifecycle, coalesced repaints, live PTY resize, `⌘Q` reap) and `shell/input.rs` (zero-click focus, `EntityInputHandler` IME, Fullscreen `Esc` passthrough, SGR/X10 mouse + `Shift+drag` override, `Cmd+Click` links).
- **M4 — Agent Integration, Verification & Cross-Model Sign-Off**:
  - Wire `TerminalReadBridge` into `crates/agents` (`terminal.list`, `terminal.read`, `terminal.open`) and live `PanelContext` excerpts (`⌘I` / `⇧⌘I` / `⇧⌘A`).
  - Run `--bench-overview` with live terminal, full `scripts/verify.sh --full`, and dual cross-model review (Claude + Codex) to 0 P0/P1 findings.
