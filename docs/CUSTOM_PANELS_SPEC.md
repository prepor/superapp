# Superapp v2 — Agent-Authored Custom Panels Specification

> **Status**: Implemented (macOS GPUI + Galaxy Fold 8 Jetpack Compose; CLI flags skipped for v1 per user decision).
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [AGENTS_SPEC.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/docs/AGENTS_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/docs/TESTING.md).
> **Reference architecture**: `herdrdev/herdr-app` (`crates/herdr-shell`: embedded QuickJS → pure-data retained `RenderSnapshot` → native materializer, atomic hot-reload, headless `check`, self-documenting `.d.ts`).

---

## 1. Product Vision & Confirmed Decisions

Custom Panels allow Superapp v2's built-in Claude 5.5 agent (and power users / external coding agents) to create, edit, hot-reload, and run stateful, interactive panels natively on **both macOS Desktop (GPUI) and Samsung Galaxy Fold 8 (Jetpack Compose)**—without WebViews, without recompiling Superapp, and without breaking monochrome typography, keyboard/touch parity, or 120 FPS Overview GPU zoom.

### Confirmed Decisions
1. **Option 1 — Herdr-Style Embedded QuickJS → Two-Tier Portable UI IR**:
   - JavaScript (ES2023 modules) runs inside an embedded non-JIT **QuickJS-NG** runtime (`rquickjs`) compiled into a shared Rust crate for both macOS (`aarch64-apple-darwin`) and Android (`aarch64-linux-android`).
   - Like `herdr-shell`, JS never constructs GPUI or Compose views directly. `View.render(cx)` records into a **pure-data retained `CustomPanelSnapshot`** (replayed on every GPU frame with **zero per-frame JS execution**).
   - Panels compose **Tier 1 Native Superapp Bricks** (`Header`, `ListView`, `Meta`, `RichDocument`, `Form`, `Feed`, `Text`, `Editor`) alongside **Tier 2 Curated Cross-Platform Primitives** (`col`, `row`, `wrap`, `card`, `text`, `metric`, `badge`, `button`, `input`, `toggle`, `tabs`, `progress`, `barChart`, `sparkline`, `divider`, `spacer`, `scroll`, `spinner`) styled strictly with Superapp's monochrome semantic tokens.
   - Native GPUI (`crates/desktop`) and Jetpack Compose (`android/`) materializers render the exact same `CustomPanelSnapshot`, preserving `ScaledSubtree` Metal RGSS zoom on macOS and `placeWithLayer` `RenderNode` zoom on Fold 8.
2. **Unified `superapp.db` as Single Source of Truth**:
   - Panel definitions, ES module source (`code_js`), capability grants, automatic revision history, and per-panel KV state live in **`superapp.db`** (`custom_panels`, `custom_panel_revisions`, `custom_panel_kv`).
   - Works identically on macOS and Fold 8: users can ask Claude in `agent.chat` on either device to build or modify a custom panel (including pressing `⇧⌘A` / *"Ask Agent"* directly on any custom panel to iterate live beside the chat!).
3. **Full Capabilities Including Shell `exec` (with Safe Gating & Mobile Degradation)**:
   - Default capabilities: read-only `sql.query` over `superapp.db`, scoped `kv` storage, and typed `actions.call` via `AppRegistry` (still honoring `ActionGate::AskApproval` on dangerous app actions).
   - Opt-in capabilities: `net` (`fetch` via `reqwest` on both macOS and Android) and **`exec`** (local subprocess execution on macOS Desktop, cleanly reporting `exec.available === false` / `platform_unsupported` on Android Fold 8).
   - **Prompt-injection protection**: creating/updating a pure `sql_read`/`kv`/`actions` panel is `AutoRun` (fast agent iteration + revision rollback), whereas granting or editing any panel with **`exec`** or **`net`** pauses on the standard inline **Allow / Refuse Approval Card** showing the declared capabilities and code diff/summary.

### Explicitly Out of Scope (v1 of Custom Panels)
- Arbitrary HTML/CSS/WebView embedding or custom Metal/Skia shaders.
- Customizing global chrome/layouts/keybindings outside panel boundaries (unlike `herdr-app`'s `layouts/*.json`; Superapp's spatial cascade, Locus, Sidebar, and Bottom Action Bar remain invariant).
- Background headless daemons running when no instance of a panel is open.
- Multi-device cloud sync of `superapp.db` (architecture keeps everything cleanly inside `superapp.db` so future DB sync carries custom panels automatically).

---

## 2. Workspace & Crate Architecture

`superapp-core` remains **100% pure, deterministic, zero-I/O Rust** (no QuickJS, no Tokio, no SQLite, no subprocesses). The QuickJS engine lives in a new shared workspace crate `crates/custom-panels`, mounted identically by `crates/desktop` and `crates/android-jni` (mirroring `crates/mail` and `crates/agents`):

```text
crates/core            Pure ShellState, Brick::Custom(CustomUiNode), PanelState::CustomPanel,
                       CustomPanelSnapshot / CustomPanelDef models, CUSTOM_PANELS_APP descriptor,
                       dynamic Launcher templates, PanelContext, Effect::CustomPanel* variants
crates/storage         Unified superapp.db engine, read-only sql.query, schema parity checker
crates/custom-panels   NEW shared crate (macOS + aarch64-linux-android):
                       - engine/mod.rs + engine/quickjs/  (isolated QuickJS-NG VM seam)
                       - db.rs                            (custom_panels, revisions, kv tables)
                       - host.rs                          (sql, kv, actions, fetch, exec, timers)
                       - check.rs                         (headless compile+init+render verifier)
                       - guide.rs                         (version-matched .d.ts + authoring guide)
                       - runtime.rs                       (CustomPanelEngine worker, hot-reload)
crates/agents          Wires custom_panels.* deferred tools + dynamic exec/net AskApproval gate
crates/desktop         GPUI materializer (render_custom.rs) + async host (shell/custom_panel_host.rs)
crates/android-jni     BridgeRuntime CustomPanelEngine host, BrickDto::Custom, CoreCommand::CustomPanel*
android/               Jetpack Compose materializer (CustomPanelBrick.kt) + Fold 8 Cover/Inner parity
```

### Engine Isolation Boundary (Borrowed from `herdr-shell`)
- **No module above `crates/custom-panels/src/engine/` names a QuickJS type.**
- The JS VM runs exclusively on the dedicated `CustomPanelEngine` worker thread (never on the GPUI UI thread, never inside Android JNI lock guards).
- **Non-JIT QuickJS-NG (`rquickjs`)**: Unlike `herdr-app`'s desktop-only `quickjs-jit`, Superapp uses standard non-JIT QuickJS-NG bytecode interpretation so Android SELinux / W^X (`execmem`) never blocks execution, binary size stays small (~1 MB in `libsuperapp_android.so`), and because JS runs only on state transitions—never per frame—renders complete in `< 1 ms`.
- **Android NDK Cross-Compilation (M1 Gate 0)**: `rquickjs` builds C99 QuickJS-NG via `cc` + `bindgen` for `aarch64-linux-android` using pinned NDK `28.2.13676358` (`aarch64-linux-android31-clang` + `llvm-ar`). `android-v2.sh` exports `CC_aarch64_linux_android`, `AR_aarch64_linux_android`, and `BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android` so `--offline` Android builds stay reproducible after a one-time `cargo fetch`.

---

## 3. Unified `superapp.db` Schema & Declarative Docs

All custom panel tables live in `superapp.db` under `app_migrations.app_id = 'custom_panels'` and are declared as `TableSchemaDoc` in `CUSTOM_PANELS_APP` (enforced by automated `PRAGMA table_info` schema-parity tests):

| Table | Purpose | Key Columns |
|---|---|---|
| `custom_panels` | Active custom panel registry & source | `slug TEXT PRIMARY KEY` (`[a-z0-9][a-z0-9_-]{0,47}`), `title TEXT NOT NULL`, `subtitle TEXT NOT NULL DEFAULT ''`, `description TEXT NOT NULL DEFAULT ''`, `kind_label TEXT NOT NULL DEFAULT 'Custom'`, `default_width INTEGER NOT NULL DEFAULT 6` (clamped `4..=12`), `launcher_visible INTEGER NOT NULL DEFAULT 1`, `capabilities_json TEXT NOT NULL DEFAULT '["sql_read","kv","actions"]'`, `code_js TEXT NOT NULL`, `version INTEGER NOT NULL DEFAULT 1`, `enabled INTEGER NOT NULL DEFAULT 1`, `last_error TEXT`, `created_ms INTEGER NOT NULL`, `updated_ms INTEGER NOT NULL` |
| `custom_panel_revisions` | Immutable edit history (last 20 per slug) | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE`, `version INTEGER NOT NULL`, `title TEXT NOT NULL`, `capabilities_json TEXT NOT NULL`, `code_js TEXT NOT NULL`, `note TEXT NOT NULL DEFAULT ''`, `created_ms INTEGER NOT NULL` |
| `custom_panel_kv` | Panel-owned durable JSON state | `slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE`, `key TEXT NOT NULL`, `value_json TEXT NOT NULL`, `updated_ms INTEGER NOT NULL`, `PRIMARY KEY (slug, key)` |

### Panel Identity & Dynamic Registration
- Every custom panel has canonical `PanelKey { kind: "custom.<slug>", arg: <string> }` (e.g., `custom.github_prs`, `custom.pomodoro`, `custom.mail_digest("weekly")`).
- Child/detail custom panels simply use `arg` (e.g., `panel.openChild("custom.pr_detail", "123")` or `panel.openChild("mail.thread", threadId)`), integrating seamlessly with Superapp's linear `Parent → Child → Grandchild` hierarchy, live Preview, Sidebar in-place chain, and relocation invariants!
- `ShellState` holds `store.custom_panels: Vec<CustomPanelSummary>` hydrated from `CustomPanelEngine`. Every enabled `launcher_visible` panel automatically appears in **`⌘K` Launcher** and **`panels.open`**.
- Built-in system panels for managing custom panels:
  - **`custom.panels`** (`4u` default, Launcher entry *"Custom Panels"*): `ListView` of installed custom panels with tags (`@enabled`, `@disabled`, `@error`, `@cap:exec`, `@cap:net`), live Preview into `custom.panel_detail`, and actions `Open (⏎)`, `Reload (r)`, `Enable/Disable`, `Ask Agent (⇧⌘A)`, `Delete (⌫)`.
  - **`custom.panel_detail`** (`6u` default): `Header` + `Meta` (slug, version, capabilities, platform compatibility, status/last error) + `Text(Code { language: "javascript" })` displaying the source + revision history `ListView` with 1-click **Rollback** and **Copy Context (`⌘I`)** / **Ask Agent (`⇧⌘A`)**.

---

## 4. Two-Tier Portable UI IR (`Brick` + `CustomUiNode`)

A custom panel renders a standard Superapp `UiDocument` (`Vec<Brick>`), letting JS mix **native full-powered Bricks** and **custom layout/widget trees** in one panel:

### Tier 1 — Native Superapp Bricks (Exposed Directly to JS)
JS can emit any of Superapp's existing semantic bricks at top level:
- `header(title, { stats? })` → `Brick::Header`
- `listView({ id, placeholder?, columns?, rows, tags?, onOpen?, onSelect?, onBatchAction? })` → `Brick::ListView`
  - **Key architectural win**: `PanelState::CustomPanel` owns a real Rust `list_states: HashMap<String, ListState>` per `listView` `id`! Cursor movement (`j`/`k`), `@tag` filtering (`/`), multi-select ink rail (`Space`, `⇧↑/↓`, `⌘A`), Hidden Marks band, and Fold 8 long-press mark mode execute **100% natively in Rust at 120 FPS with zero JS round-trips**. JS is only notified on explicit row open/preview (`onOpen`), cursor settle (`onSelect`, optional), or batch action (`onBatchAction`).
- `meta(entries)` → `Brick::Meta` (including clickable `NavTarget` links to *any* built-in or custom panel!)
- `richDoc(markdown)` → `Brick::RichDocument` (parsed via `superapp_core::markdown::markdown_to_rich_doc` — zero extra renderer code!)
- `text(blocks)` → `Brick::Text` (`body`, `subheading`, `quote`, `code`, `callout`)
- `form({ id, fields, onChange })` → `Brick::Form` (`select`, `textLine`)
- `feed(entries)` → `Brick::Feed`
- `editor({ id, label?, value, placeholder?, onChange })` → `Brick::Editor`

### Tier 2 — Curated Cross-Platform Primitives (`Brick::Custom(CustomUiNode)`)
Added as one clean, extensible variant `Brick::Custom(CustomUiNode)` in [crates/core/src/ui.rs](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/crates/core/src/ui.rs) and `BrickDto::Custom { node: CustomUiNodeDto }` in [crates/android-jni/src/dto.rs](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/crates/android-jni/src/dto.rs):

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomUiNode {
    pub id: Option<String>,
    pub kind: CustomNodeKind,
    pub style: CustomStyle,
    pub children: Vec<CustomUiNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CustomNodeKind {
    // Layout
    Column,
    Row,
    Wrap,
    Card { on_click: Option<u64> },
    Scroll { max_height_px: Option<u16> },
    Divider,
    Spacer { size_px: u16 },
    // Display
    Text { text: String, selectable: bool },
    Metric { label: String, value: String, detail: Option<String>, tone: Tone },
    Badge { label: String, tone: Tone },
    Progress { value_permille: u16, label: Option<String>, tone: Tone },
    BarChart { items: Vec<CustomBarItem>, max_value: Option<i64> },
    Sparkline { values: Vec<i64>, label: Option<String>, tone: Tone },
    Spinner { label: Option<String> }, // Native animated indicator — zero JS frame timers!
    // Interactive Controls
    Button { label: String, tone: Tone, disabled: bool, on_click: u64 },
    Toggle { label: String, checked: bool, disabled: bool, on_change: u64 },
    Tabs { items: Vec<CustomTabItem>, active_id: String, on_select: u64 },
    Input {
        input_id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        on_change: Option<u64>,
        on_submit: Option<u64>,
    },
}
```

### Curated Monochrome Style Tokens (`CustomStyle`)
Deliberately forbids arbitrary hex colors, raw desktop pixel widths, and non-portable CSS properties so every agent-created panel looks native to Superapp v2 and adapts cleanly from `12u` Desktop to `4u` Fold Cover:

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomStyle {
    pub surface: CustomSurface,       // Transparent | Surface | Inset | Cursor
    pub ink: CustomInk,               // Default | Secondary | Muted | Inverse
    pub tone: Tone,                   // Neutral | Strong | Signal | Alert
    pub font_size: CustomFontSize,    // Xs (11) | Sm (12) | Md (14) | Lg (18) | Xl (22) | Display (30)
    pub font_weight: CustomFontWeight,// Light | Regular | Medium | Semibold
    pub mono: bool,
    pub truncate: bool,
    pub gap_px: u8,                   // Clamped to token set: 0, 2, 4, 6, 8, 12, 16, 20, 24
    pub pad_x_px: u8,
    pub pad_y_px: u8,
    pub border: bool,
    pub radius_px: u8,                // 0, 2, 4, 6
    pub flex_weight: Option<u8>,      // 1..=12 (maps to GPUI flex-grow & Compose Modifier.weight)
    pub fill_width: bool,
    pub align: CustomAlign,           // Start | Center | End | Stretch
    pub justify: CustomJustify,       // Start | Center | End | SpaceBetween
}
```

### First-Class Shell Hooks from JS
A custom panel's `View` class can implement four methods (all pure snapshot producers—never mutating UI directly):
1. **`init(props, cx)`**: Runs once per mounted panel instance (`props = { slug, arg, instanceId }`). Starts async loads via `cx.spawn(async (cx) => ...)` and timers via `cx.timer.every(ms, (cx) => ...)`.
2. **`render(cx)`**: Returns a Brick or array of Bricks (`[header(...), col([...]), listView(...)]`). Re-runs only when `cx.notify()` is called or viewport posture changes.
3. **`actions(cx)`**: Returns panel-local actions for Superapp's **Bottom Action Bar** (`{ id, label, shortcut?, tone?, enabled?, onRun: (cx) => ... }`), keeping custom panels free of cluttered per-panel toolbars and usable via both desktop keys and Fold 8 thumb bar!
4. **`context(cx)`**: Optional `{ about, sqlQueries }` surfaced in **`⌘I` Panel Context** and **`⇧⌘A` Ask Agent** so Claude can inspect a custom panel's live data and queries when the user asks to analyze or evolve it.
5. **`close(cx)`**: Optional best-effort cleanup hook (250 ms budget on panel close/reload/quit; cancels all pending tasks, timers, and child `exec` processes automatically).

---

## 5. JavaScript Authoring API (`superapp` & `superapp/ui`)

### Example Agent-Authored Custom Panel
```js
import { View, header, col, row, metric, button, badge, listView, spinner } from "superapp/ui";
import { sql, actions, kv, panel, viewport, exec, checking } from "superapp";

export default class RepoDashboard extends View {
  init(_props, cx) {
    this.loading = false;
    this.branch = "";
    this.dirty = [];
    this.unreadMail = 0;
    this.repoPath = kv.get("repo_path") ?? "";
    if (!checking()) {
      this.refresh(cx);
      cx.timer.every(30_000, (cx) => this.refresh(cx));
    }
  }

  refresh(cx) {
    this.loading = true;
    cx.notify();
    cx.spawn(async (cx) => {
      const counts = sql.query("SELECT COUNT(*) AS n FROM threads WHERE folder = 'inbox' AND unread = 1");
      this.unreadMail = counts.rows[0]?.n ?? 0;

      if (exec.available && this.repoPath) {
        const b = await exec("git", ["branch", "--show-current"], { cwd: this.repoPath });
        if (b.code === 0) this.branch = b.stdout.trim();
        const st = await exec("git", ["status", "--porcelain=v1"], { cwd: this.repoPath });
        this.dirty = st.code === 0 ? st.stdout.split("\n").filter(Boolean) : [];
      }
      this.loading = false;
      cx.notify();
    });
  }

  actions(_cx) {
    return [
      { id: "refresh", label: "Refresh", shortcut: "r", onRun: (cx) => this.refresh(cx) },
      { id: "inbox", label: "Open Inbox", shortcut: "i", onRun: () => panel.openChild("mail.inbox", "inbox") },
    ];
  }

  render(_cx) {
    const vp = viewport();
    const statsLayout = vp.compact ? col : row;
    return [
      header("Workspace Pulse", {
        stats: [{ label: "unread", value: String(this.unreadMail), tone: this.unreadMail > 0 ? "signal" : "neutral" }],
      }),
      this.loading ? spinner({ label: "Refreshing…" }) : null,
      statsLayout([
        metric({ label: "Unread Mail", value: String(this.unreadMail), tone: "strong" }),
        exec.available
          ? metric({ label: "Git Branch", value: this.branch || "—", detail: `${this.dirty.length} changed` })
          : badge("Git exec available on macOS desktop", { tone: "neutral" }),
      ], { gap: 8 }),
      listView({
        id: "dirty_files",
        placeholder: "Filter changed files…",
        rows: this.dirty.map((line) => ({
          key: line,
          title: line.slice(3),
          meta: line.slice(0, 2).trim(),
        })),
      }),
    ].filter(Boolean);
  }
}
```

### Complete Host Module Surface (`import { ... } from "superapp"`)

| Symbol | Capability | Platforms | Semantics & Bounds |
|---|---|---|---|
| `sql.query(sql, params?)` | `sql_read` | macOS + Fold 8 | Synchronous/async read-only query via `superapp_storage::execute_readonly_sql` (`PRAGMA query_only = ON`, 2s timeout, max 200 rows / 64 KiB). |
| `sql.schema(tables?)` | `sql_read` | macOS + Fold 8 | Reads declarative `TableSchemaDoc` from `AppRegistry`. |
| `kv.get(key)` / `kv.set(key, val)` / `kv.delete(key)` / `kv.keys()` | `kv` | macOS + Fold 8 | Scoped strictly to this panel's `slug` in `custom_panel_kv` (max 64 KiB/key, 4 MiB/panel). |
| `actions.call(name, input)` | `actions` | macOS + Fold 8 | Invokes any `AppRegistry` action (`mail.archive`, `mail.create_draft`, `panels.open`, etc.). Validated against JSON Schema; **`AskApproval` actions open a user confirmation prompt and reject with `Refused by user` if declined**. |
| `panel.openChild(kind, arg?, opts?)` / `panel.preview(kind, arg?)` / `panel.closeSelf()` | always | macOS + Fold 8 | Integrates directly with `ShellState`'s `Parent → Child` hierarchy and live Preview! |
| `viewport()` | always | macOS + Fold 8 | Returns `{ platform: "macos" \| "android", posture: "desktop" \| "fold_cover" \| "fold_inner", widthUnits: 4..=12, compact: boolean }`. |
| `checking()` | always | macOS + Fold 8 | `true` during headless `custom_panels.check`, `false` in live windows (mirrors `herdr-app`). |
| `fetch(url, opts?)` | **`net`** | macOS + Fold 8 | Async HTTP via `reqwest` (`method`, `headers`, `body`, `timeoutMs` max 60s, max 2 MiB response body). Recorded in `EffectLog`. |
| `exec(program, args?, opts?)` + `exec.available` | **`exec`** | **macOS only** (graceful error on Android) | Async argv-array subprocess execution (`cwd?`, `env?`, `stdin?`, `timeoutMs` default 15s / max 120s, max 256 KiB stdout & stderr, `kill_on_drop(true)`). No implicit shell expansion unless `["/bin/sh", "-c", ...]` is passed. On Android: `exec.available === false` and calling `exec()` rejects with `{ code: "platform_unsupported" }`. Recorded in `EffectLog`. |
| `cx.notify()` / `cx.spawn(fn)` / `cx.timer.after(ms, fn)` / `cx.timer.every(ms, fn)` | always | macOS + Fold 8 | Scoped to the mounted panel instance & generation; automatically cancelled on hot-reload or panel close. Minimum repeating interval `500 ms`; max `8` active timers per instance. |

---

## 6. Capabilities, Security, Resource Limits & Hot-Reload Safety

1. **Dynamic Approval Gate on `exec` and `net` (Closes Prompt-Injection-to-RCE/Exfil)**:
   - Because Superapp's built-in Claude agent reads untrusted email content from `superapp.db`, a malicious email could try to coerce the agent into creating a panel that runs `exec("curl", ...)` or `fetch(...)`.
   - Therefore:
     - `custom_panels.create` / `custom_panels.update` with capabilities ⊆ `["sql_read", "kv", "actions"]` run as **`AutoRun`** (fast iteration, read-only SQL + reversible actions + easy rollback).
     - `custom_panels.create` / `custom_panels.update` / `custom_panels.rollback` that **grant or modify any panel holding `exec` or `net`** dynamically elevate to **`ActionGate::AskApproval`**! The inline approval card displays the panel `slug`, requested capabilities (`exec`, `net`), and the full JS source (or diff) before committing or executing.
2. **Hard VM & Snapshot Resource Caps**:
   - QuickJS runtime per panel instance: **`32 MiB` heap limit**, **`512 KiB` stack limit**, **`500 ms` synchronous interrupt deadline** on any `init`/`render`/`callback` call (an infinite `while (true) {}` aborts cleanly with an error banner and never hangs the worker or UI!).
   - Snapshot structural bounds: max **`4,096` nodes**, max **depth `32`**, max **`2,000` rows per `ListView`**, max **`256 KiB` serialized snapshot size**.
   - **Process hygiene**: `exec` spawns in its own process group (`setpgid`) with `kill_on_drop` + explicit SIGTERM→SIGKILL cleanup on timeout, panel close, hot-reload, or app exit—zero zombie processes.
3. **Atomic Hot-Reload & Last-Good-Snapshot Rollback** (direct `herdr-app` invariant):
   - Updating a panel's code in `superapp.db` first passes `check_panel(...)` before writing.
   - When live instances reload, the new instance builds its initial `CustomPanelSnapshot` alongside the existing snapshot. If `init` or `render` throws, the **last good snapshot stays rendered on screen** with a quiet Vermilion reload-error callout banner, and `custom_panels.last_error` records the stack trace.
   - `custom_panel_revisions` keeps the last 20 versions so the user or agent can revert in one step.
4. **Effect Auditing**:
   - Every `exec`, `fetch`, and `actions.call` made by a custom panel emits an audit entry into `EffectLog` (`system.effects`) tagged with `custom.<slug>`, giving full visibility without cluttering the panel UI.

---

## 7. Built-In Agent Authoring Loop (Zero Prompt Bloat)

Following `AGENTS_SPEC.md`'s anti-context-pollution architecture:
- The static cached system prompt adds **only 2 lines**: mentioning that agents can build custom panels persisted in `superapp.db` and must call `custom_panels.guide` before writing panel code and `custom_panels.check` (or create/update which auto-checks) to verify it.
- All custom panel tools are registered as **deferred tools** (`defer_loading: true`) in `CUSTOM_PANELS_APP`:

| Canonical Name | Default Gate | Lane | Behavior |
|---|---|---|---|
| `custom_panels.guide` | `AutoRun` | `BackgroundWorker` | Returns the version-matched TypeScript declarations (`superapp.d.ts` + `superapp-ui.d.ts`), monochrome/Fold 8 responsive rules, and 2 concise worked examples (generated from Rust—never drifts!). |
| `custom_panels.list` | `AutoRun` | `BackgroundWorker` | Lists all installed custom panels (`slug`, `title`, `version`, `enabled`, `capabilities`, `last_error`, `updated_ms`). |
| `custom_panels.get` | `AutoRun` | `BackgroundWorker` | Returns full `code_js`, metadata, capabilities, `last_error`, and recent revision metadata for a `slug`. |
| `custom_panels.check` | `AutoRun` | `BackgroundWorker` | Headlessly compiles + executes `init` (`checking() === true`) + `render` + `actions` + `context` in QuickJS against `superapp.db` and returns `{ ok, diagnostics, debug_tree, brick_count, node_count }`. |
| `custom_panels.create` | `AutoRun` *(**`AskApproval`** if `exec`/`net`)* | `BackgroundWorker` → `CoreShell` | Runs `check` first (fails fast with exact JS error if invalid), inserts into `custom_panels` + `custom_panel_revisions`, hydrates `ShellState`, and optionally opens the new panel immediately (`open_placement`: `"preview" \| "child" \| "sidebar" \| "new_locus"`). |
| `custom_panels.update` | `AutoRun` *(**`AskApproval`** if target or new caps include `exec`/`net`)* | `BackgroundWorker` → `CoreShell` | Runs `check` first, increments `version`, appends `custom_panel_revisions`, updates `custom_panels`, and **hot-reloads every open instance live**! |
| `custom_panels.rollback` | `AutoRun` *(**`AskApproval`** if restoring `exec`/`net`)* | `BackgroundWorker` → `CoreShell` | Restores an earlier `version` from `custom_panel_revisions` and hot-reloads live instances. |
| `custom_panels.set_enabled` | `AutoRun` | `BackgroundWorker` → `CoreShell` | Enables or disables a custom panel (disabling unmounts live instances cleanly). |
| `custom_panels.delete` | **`AskApproval`** | `BackgroundWorker` → `CoreShell` | Deletes a custom panel (and optionally its KV entries) and closes open instances. |

### Seamless Iteration Flow (`⇧⌘A` on Any Custom Panel)
1. User opens a custom panel (or asks Claude to create one; Claude calls `custom_panels.guide` → `custom_panels.create` → panel opens right beside `agent.chat`).
2. User presses **`⇧⌘A`** (macOS) or taps **Ask Agent** (Fold 8) on the custom panel → attaches a live Context Pill carrying the panel's `slug`, `version`, live `context()`, and `last_error`.
3. User says *"Add a bar chart by sender and make it stack cleanly on Fold Cover"* → Claude calls `custom_panels.get` → `custom_panels.update` (auto-checked!) → panel hot-reloads live beside the chat in `< 10 ms`.

---

## 8. Desktop (GPUI) & Android Galaxy Fold 8 Parity

### macOS Desktop (`crates/desktop`)
- **`render_custom.rs`**: Materializes `Brick::Custom(CustomUiNode)` into native GPUI elements using `Theme` monochrome tokens, `SelectableText` for prose, `EditableText` for `Input`, GPUI `canvas` / `div` geometry for `BarChart` and `Sparkline`, and a native CSS/frame-driven `Spinner` (zero JS wakeups).
- **`shell/custom_panel_host.rs`**: Mirrors `agent_host.rs`—async `smol::channel` wakeup (0% idle CPU), injects `CustomPanelRuntimeMode` (`Production` | `Injected` | `Disabled`) into `ShellDeps` for deterministic `VisualTestContext` tests, syncs mounted `(panel_id, slug, arg, viewport)` instances whenever panels open/close/resize.
- **Overview & Sidebar**: Because materialized nodes are native GPUI elements cached by revision, `ScaledSubtree` 4-tap RGSS Overview zoom, Sidebar in-place navigation, and `⌘K` Launcher hold 60/120 FPS with zero special-casing.

### Android Galaxy Fold 8 (`crates/android-jni` + `android/`)
- **`crates/android-jni`**:
  - `BridgeRuntime` holds `custom_panel_engine: Option<Arc<CustomPanelEngine>>` (with per-runtime test injection just like `MailEngine`), pushing wakeups into the shared `wake_seq`.
  - `dto.rs` adds `BrickDto::Custom { node: CustomUiNodeDto }` (serializing `CustomUiNode` + `CustomStyle` cleanly to Kotlin `@Serializable` sealed classes).
  - `command.rs` adds:
    - `CoreCommand::SetViewportPosture { posture, width_units }` (called when Fold 8 transitions Cover ↔ Inner)
    - `CoreCommand::CustomPanelEvent { panel_id, callback_id, payload_json }` (click, toggle, tab select, input change/submit)
    - `CoreCommand::ReloadCustomPanel { slug }` / `RollbackCustomPanel { slug, version }`
- **`android/.../CustomPanelBrick.kt`**:
  - Renders `CustomUiNodeDto` in pure Jetpack Compose (`Column`, `Row`, `FlowRow`, `Box`, `SelectionContainer`, `BasicTextField`, Compose `Canvas` for `BarChart` / `Sparkline`, `CircularProgressIndicator`-free minimal monochrome `Canvas` spinner) using `SuperappColors`—zero `material3`, zero `WebView`.
  - Non-interactive miniatures (`interactive = false`, used in Overview & MRU) skip scroll state and cap deep subtrees cleanly, keeping `OverviewWorkspace` `placeWithLayer` `RenderNode` zoom at 120 FPS with 0 frame recompositions.
  - `PanelCard.kt` renders mixed Tier-1 Bricks + Tier-2 `CustomPanelBrick` in the exact same `PanelCard` frame (top-right whisper-quiet `×`, Bottom Action Bar actions, predictive back, Cover `1×4u` & Inner `2×4u`).

---

## 9. Testing & Verification Plan

Aligned strictly with [TESTING.md](file:///Users/andrey.rudenko/.herdr/worktrees/superapp/custom-panels/docs/TESTING.md) (100% offline, zero wall-clock sleeps, deterministic `test-harness` guards):

1. **Layer 1 (`superapp-core` + `superapp-custom-panels` Unit Tests)**:
   - `TableSchemaDoc` ↔ real SQLite `PRAGMA table_info` parity for `custom_panels`, `custom_panel_revisions`, `custom_panel_kv`.
   - QuickJS VM tests: `init`/`render`/`actions`/`context`/`close`, `sql.query` read-only enforcement, `kv` slug isolation (panel A cannot read/write panel B's KV), `500 ms` infinite-loop interrupt guard, `32 MiB` OOM guard, snapshot node/depth cap rejection.
   - `exec` tests (macOS): argv execution, timeout kill + process-group cleanup, stdout/stderr truncation, capability denial when `exec` is not declared, and simulated Android mode returning `platform_unsupported`.
   - `fetch` tests against local loopback mock HTTP server (gated cleanly under `test-harness`), capability denial when `net` is not declared.
   - Atomic hot-reload test: syntax/runtime error keeps previous `CustomPanelSnapshot` intact and records `last_error`; valid edit hot-swaps snapshot and cancels old timers.
   - `check_panel` verification: `checking() === true` flag, exact syntax error line/column reporting, invalid style/node rejection.
2. **Layer 2 (`superapp-agents` Mock Anthropic SSE Integration Tests)**:
   - End-to-end agent flow: Claude discovers `custom_panels.guide` → calls `custom_panels.create` (`AutoRun` for SQL/KV panel) → auto-checks & opens custom panel → user requests tweak → Claude calls `custom_panels.update` → live hot-reload verified.
   - Security elevation test: Claude calls `custom_panels.create` requesting `exec` (or `custom_panels.update` adding `net`) → run pauses in `waiting_approval` → Refuse leaves DB untouched; Allow persists and activates!
   - `actions.call("mail.send_draft", ...)` from inside a custom panel verifies `AskApproval` cannot be bypassed.
3. **Layer 3 (GPUI `VisualTestContext` + Android JNI/Kotlin Strict Tests)**:
   - Desktop E2E: mount real `SuperappShell` with injected `CustomPanelEngine`, open custom panel via `⌘K` Launcher, interact with native `ListView` (`j`/`k`, `/` `@tag` filter, `Space` mark) + Tier-2 `Button`/`Toggle`/`Input`/`Tabs`, verify Bottom Action Bar action execution, live hot-reload repaint, `⌘I` Context Inspector, and `⇧⌘A` Ask Agent pill attachment.
   - Perf gate: `--bench-overview` with live custom panels open still holds `p95 render_cpu_ms <= 2.0ms`.
   - Android: `crates/android-jni` `CustomPanelEngine` integration test + golden `AppSnapshot` JSON round-trip in `SuperappContractTest` + zero Kotlin warnings (`allWarningsAsErrors = true`).
4. **Layer 4 (`./scripts/verify.sh --full` & Fold 8 Cold-Launch)**:
   - All existing + new gates pass; feature-exclusion guard confirms zero `test-harness` leakage into macOS or Android release binaries; `./android-v2.sh build && ./android-v2.sh test` builds `libsuperapp_android.so` (with QuickJS-NG!) and APK cleanly.

---

## 10. Implementation Milestones

- **M1 — `crates/custom-panels` Runtime, QuickJS-NG Cross-Compile Proof & DB Schema**:
  - Add `rquickjs` (QuickJS-NG, non-JIT) and immediately prove `cargo build --release -p superapp-android-jni --target aarch64-linux-android` succeeds with NDK `28.2.13676358` + update `android-v2.sh`.
  - Implement `custom_panels`, `custom_panel_revisions`, `custom_panel_kv` migrations + `TableSchemaDoc` parity test.
  - Implement `engine/` QuickJS isolation seam, `superapp` / `superapp/ui` ES modules, `sql`/`kv`/`actions`/`fetch`/`exec`/timers, resource limits, `check_panel`, `guide.rs`, and `CustomPanelEngine` hot-reload worker.
- **M2 — `superapp-core` Shell Model & `crates/agents` Authoring Tools**:
  - Add `CustomUiNode` / `CustomStyle` / `Brick::Custom`, `PanelState::CustomPanel` (with native Rust `ListState` hosting), `custom.panels` & `custom.panel_detail` manager panels, dynamic `⌘K` Launcher entries, and `PanelContext` hooks.
  - Register `CUSTOM_PANELS_APP` in `AppRegistry`, wire `custom_panels.*` tools in `crates/agents` with dynamic `exec`/`net` `AskApproval` elevation gate, and pass Layer 2 Mock Anthropic SSE tests.
- **M3 — macOS Desktop GPUI Materializer & Visual E2E Tests**:
  - Implement `render_custom.rs` (all Tier-2 primitives + monochrome styling + `BarChart`/`Sparkline`/`Spinner`) and `shell/custom_panel_host.rs` (`smol::channel` wakeup + `ShellDeps` seam).
  - Pass Layer 3 GPUI `VisualTestContext` E2E tests and `--bench-overview` perf gate.
- **M4 — Android Galaxy Fold 8 JNI Bridge, Jetpack Compose Renderer & Full Verification**:
  - Wire `CustomPanelEngine` into `crates/android-jni` (`BrickDto::Custom`, `CoreCommand::CustomPanelEvent`, viewport posture), implement `CustomPanelBrick.kt` + `SnapshotCodec.kt` + golden contract tests, and pass `./scripts/verify.sh --full` + Fold 8 verification.

---

## 11. Phase 2 — Reactive SQL Queries & Panel-Initiated AI

### 11.1 Reactive SQL Queries (UI + Callback, Mounted Panels Only)
Custom panels gain live reactive SQL subscriptions over `superapp.db` (requiring `sql_read`), active while the panel instance is mounted and automatically torn down on hot-reload or panel close:
- **Table-dependency capture & content-hash diffing**: `superapp_storage::execute_readonly_sql_with_deps` captures the exact set of `main` SQLite tables read during `prepare()` via the C-level SQLite authorizer (`AuthAction::Read`). When any in-app engine (`Mail`, `Notes`, `Calendar`, `RSS`, `Agents`, `Sync`, `CustomPanels` KV/registry) commits writes—or when a lightweight `PRAGMA data_version` fallback detects external writes while subscriptions are active—only subscriptions whose referenced tables overlap the write are re-evaluated (debounced, default `150ms`, clamped `50..=10_000ms`), and JS is notified/re-rendered **only when the serialized result hash or error actually changes**.
- **JavaScript APIs (`cx.sql`)**:
  - **UI handle (`cx.sql.live(sql, params?, opts?)`)**: Evaluates synchronously on creation (so the first `render(cx)` has live data with zero flicker and `custom_panels.check` validates SQL immediately), returns `{ columns, rows, rowsReturned, truncated, loading, error, revision, setParams, setQuery, refresh, close }`, and automatically re-renders `render(cx)` whenever results change.
  - **Declarative render binding (`cx.sql.use(sql, params?, opts?)`)**: Usable inside `render(cx)`; auto-deduplicates by `(sql, params)` across renders and auto-unsubscribes queries dropped from the latest render.
  - **Callback subscription (`cx.sql.watch(sql, params?, cb, opts?)` or `cx.sql.watch(sql, cb, opts?)`)**: Evaluates an initial baseline, optionally fires immediately (`fireImmediately: true`), and invokes `cb(cx, next, prev)` whenever the query result changes.
- **Bounds & loop protection**: Max `16` active reactive queries per mounted panel instance (`live` + `use` + `watch`). Per-subscription loop breaker caps rapid re-fires (`max 20 / 10s`) with a quiet warning to prevent runaway reactive write loops.

### 11.2 AI from Custom Panels (`ai.ask`) & Security Model
Custom panels can invoke Superapp's Claude 5.5 agent runtime (`AgentEngine`) with human-readable or schema-validated structured JSON output, inline `superapp://panel/...` context links, model selection, and full agent capabilities + approval gates:
- **Explicit Approval-Gated Capabilities**:
  - `"ai"` (**`AskApproval`** on create/update/rollback/enable/open_transient): allows `ai.ask(...)` with `tools: "none"` or `tools: "read"` (read-only agent tools; sensitive `files.read`/`files.list` paths still require approval).
  - `"ai_actions"` (**`AskApproval`** on create/update/rollback/enable/open_transient): allows `ai.ask(...)` with `tools: "none" | "read" | "full"` (full agent capabilities, excluding blocked recursive `custom_panels.*` mutators).
- **JavaScript API (`import { ai } from "superapp"`)**:
  - `ai.ask(prompt, opts?)` / `ai.ask({ prompt, content?, system?, format?, tools?, model?, maxRounds? })` (returns `Promise<{ text, data, model, chatId, runId, runLink, toolCalls, usage }>`).
  - **Simple inline panel links**: `superapp://panel/<kind>/<arg>` and `panel://<kind>/<arg>` links in `prompt` (outside code spans/fences, capped at `6` unique links, excluding sensitive settings/account panels, never recursively expanded) are resolved via `ShellState::capture_send_pill` + `freeze_context_pill` and attached as frozen `<panel>` context pills—working for both open and closed panels. Optional `content` passes untrusted data separately without link expansion.
  - **Expected result control**: `format: "text"` (default human-readable Markdown) or `format: { type: "json", schema }` (strict Anthropic `output_config.format` JSON Schema with graceful fallback + local `validate_json_schema` verification and 1 automatic repair turn; rejects with `schema_validation_failed` on non-conforming output).
  - **Model selection**: `model: "haiku" | "sonnet" | "opus"` or full model ID (defaults to the user's configured default agent model).
- **Security & Approval Architecture**:
  - **Rust-owned user-gesture provenance**: `QuickJsPanelVm` tracks `from_user_gesture` strictly in Rust (`dispatch_callback` synchronous turn = `true`; `init`, `timer`, `cx.sql.watch`, and all async continuations after awaiting `fetch`/`exec`/`actions`/`ai` = `false`). When `from_user_gesture === false`, **ALL mutating / side-effecting agent tools automatically elevate to `ActionGate::AskApproval`** so untrusted data arriving via reactive SQL or async external calls can never silently trigger writes!
  - **Tamper-proof native Approval Cards (`Brick::PanelApprovals`)**: Rendered directly by Rust (`superapp-core` → GPUI + Jetpack Compose) at the top of the custom panel strictly outside JS's render tree, showing origin panel slug, trigger mode (`user action` vs `reactive / automatic`), prompt preview, sanitized tool arguments, **Allow** / **Refuse** (routed through `AgentEngine`'s exact atomic CAS + TOCTOU fingerprint checks), and a 1-click **Inspect Run** link opening the full `agent.session` transcript. If the panel isn't focused, a `GlobalAlert` banner notifies the user with a `"Review"` jump button.
  - **Hidden-by-default local-only runs**: Panel AI runs persist locally in `agent_chats` (`agent_chat_sync_scope.sync_excluded = 1` + `agent_panel_origins`), staying off the E2EE sync relay and hidden from the default `agent.sessions` list unless filtered with `@panel` or opened directly via **Inspect Run** / `runLink`. Stale panel runs awaiting approval are swept cleanly on app restart, and unmounting/reloading a panel cancels its in-flight AI runs immediately.
  - **Rate limits & recursion guard**: Max `2` concurrent AI calls per panel instance, sliding-window rate limits per slug (`10/min` automatic, `30/min` user-gesture), and hard block on `custom_panels.*` mutations from inside panel-invoked AI.
