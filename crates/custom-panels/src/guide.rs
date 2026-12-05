//! Version-matched authoring guide & TypeScript `.d.ts` declarations returned on demand by
//! `custom_panels.guide` (zero static system-prompt bloat).

pub fn render_authoring_guide() -> String {
    r#"# Superapp v2 — Custom Panels Authoring Guide

Custom panels are ES2023 JavaScript modules executed inside an embedded non-JIT QuickJS-NG runtime on **both macOS Desktop (GPUI) and Samsung Galaxy Fold 8 (Jetpack Compose)**:
- **Transient panels** (`custom_panels.open_transient`, kind `custom.transient.<slug>`): live in-memory interactive views for one-off analysis, charts, or comparisons. Never saved to `custom_panels` in `superapp.db` or the Launcher catalog (`kv` is session-local in-memory).
- **Persistent panels** (`custom_panels.create`, kind `custom.<slug>`): saved in unified `superapp.db` (`custom_panels`, `custom_panel_revisions`, `custom_panel_kv`) and surfaced in Custom Panels & `⌘K` Launcher.

There is NO DOM, NO HTML/CSS, and NO WebView. Your `render(cx)` method returns a pure-data tree of **Tier-1 native Superapp Bricks** and **Tier-2 curated monochrome primitives**. Rust freezes it into an immutable snapshot and renders natively at 60/120 FPS (including Overview GPU zoom).

## Hard Rules (Read Before Writing Code)
1. **Default export**: `export default class MyPanel extends View { init(props, cx) {} render(cx) { return [...]; } }`
2. **Never keep `cx` across turns**: every callback receives a fresh `cx` (`onClick: (cx) => ...`, `cx.spawn(async (cx) => ...)`, `cx.timer.every(ms, (cx) => ...)`).
3. **Never animate with JS timers**: use `spinner({ label })` for loading states. Repeating timers enforce a `>= 500ms` minimum interval (max 8 active timers/instance).
4. **Always check `checking()` in `init()`** before starting background `exec`/`fetch` side effects so `custom_panels.check` runs fast and cleanly.
5. **Design for BOTH Desktop (`4u..12u`) and Fold 8 (`4u` Cover / `2×4u` Inner)**:
   - Read `viewport()` (`{ platform, posture, widthUnits, compact }`).
   - Stack multi-column cards vertically when `viewport().compact` is `true`!
   - `row([...])` spans full panel width and splits `card`/`metric` children equally by default (or proportionally via `flexWeight` / `flex: 1..12`). Use `truncate: true` on long unbreakable values (like email addresses/IDs) inside tight side-by-side rows.
   - Never rely on desktop-only hover or raw pixel widths; use `flexWeight` and `wrap(...)`.
6. **True Monochrome Light Only**: use semantic tokens (`surface`: `transparent|surface|inset|cursor`; `ink`: `default|secondary|muted|inverse`; `tone`: `neutral|strong|signal|alert`). Reserve `alert` (Vermilion) for errors/destructive actions and `signal` (Blue) for unread/attention markers.
7. **Capabilities**:
   - Default (auto-run): `["sql_read", "kv", "actions"]`.
   - Opt-in (triggers user approval card on create/update/rollback/open_transient):
     - `"net"` (`fetch`)
     - `"exec"` (macOS desktop subprocesses; on Android Fold 8 `exec.available === false` — always render a clean fallback!)
     - `"ai"` (`ai.ask` with `tools: "none" | "read"` — Claude inference + read-only agent tools)
     - `"ai_actions"` (`ai.ask` with `tools: "none" | "read" | "full"` — full agent capabilities; `AskApproval` tools surface a native Allow/Refuse card on the panel, and automatic/reactive AI calls elevate ALL mutating tools to approval).
8. **Prefer Reactive SQL over polling timers**:
   - Use `cx.sql.live(sql, params?)` in `init()` or `cx.sql.use(sql, params?)` inside `render(cx)` for live auto-updating UI (zero polling, re-renders only when query results change).
   - Use `cx.sql.watch(sql, params?, (cx, next, prev) => ...)` to react imperatively when `superapp.db` rows change.
9. **Verify before finishing**: `custom_panels.open_transient`, `custom_panels.create`, and `custom_panels.update` run `custom_panels.check` automatically and reject syntax/render errors immediately.
10. **Panel Links in Replies, `richDoc()`, & `ai.ask()`**: Link to any panel with `[Label](superapp://panel/<kind>/<arg>)` (or `[Label](superapp://panel/<kind>)` when `arg` is empty, e.g. `[Inbox Dashboard](superapp://panel/custom.inbox-dashboard)` or `[Transient View](superapp://panel/custom.transient.<slug>)`). Inside `ai.ask(prompt)`, any `superapp://panel/...` links in `prompt` are automatically resolved into live panel context snapshots (for both open and closed panels)!

---

## TypeScript API (`superapp` & `superapp/ui`)

```ts
declare module "superapp" {
  export interface Viewport {
    platform: "macos" | "android";
    posture: "desktop" | "fold_cover" | "fold_inner";
    widthUnits: number; // 4..=12
    compact: boolean;   // true on 4u Fold Cover / Fold Inner / Sidebar
  }

  export interface SqlResult {
    columns: string[];
    rows: Array<Record<string, unknown>>;
    rowsReturned: number;
    truncated: boolean;
  }

  export const sql: {
    /** Read-only SQLite query against superapp.db (2s timeout, max 200 rows / 64 KiB). Requires `sql_read`. */
    query(sql: string, params?: unknown[]): SqlResult;
    /** Inspect declarative TableSchemaDoc for tables. Requires `sql_read`. */
    schema(tables?: string[]): string;
  };

  export const kv: {
    /** Durable JSON KV scoped strictly to this panel's slug (`custom_panel_kv`). Requires `kv`. */
    get<T = unknown>(key: string): T | null;
    set(key: string, value: unknown): void;
    delete(key: string): boolean;
    keys(): string[];
  };

  export const actions: {
    /** Invoke an AutoRun AppRegistry action (e.g. `mail.archive`, `mail.create_draft`, `panels.open`). AskApproval actions are rejected. Requires `actions`. */
    call(name: string, input?: Record<string, unknown>): Promise<Record<string, unknown>>;
  };

  export const panel: {
    openChild(kind: string, arg?: string, label?: string): void;
    preview(kind: string, arg?: string, label?: string): void;
    openInSidebar(kind: string, arg?: string, label?: string): void;
    openInNewLocus(kind: string, arg?: string, label?: string): void;
    closeSelf(): void;
  };

  export function viewport(): Viewport;
  export function checking(): boolean;

  export interface ExecOptions {
    cwd?: string;
    env?: Record<string, string>;
    stdin?: string;
    timeoutMs?: number; // default 15000, max 120000
  }
  export interface ExecResult {
    code: number;
    stdout: string;
    stderr: string;
    timedOut: boolean;
  }
  /** Local argv subprocess execution (NO shell expansion unless calling ["/bin/sh","-c",...]). Requires `exec`. macOS desktop only (`exec.available === false` on Android). */
  export const exec: ((program: string, args?: string[], opts?: ExecOptions) => Promise<ExecResult>) & {
    readonly available: boolean;
  };

  export interface FetchOptions {
    method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD";
    headers?: Record<string, string>;
    body?: string;
    timeoutMs?: number; // default 15000, max 60000
  }
  export interface FetchResponse {
    status: number;
    ok: boolean;
    headers: Record<string, string>;
    body: string;
    json(): unknown;
  }
  /** Async HTTP fetch via Rust reqwest (works on macOS + Fold 8, max 2 MiB response). Requires `net`. */
  export function fetch(url: string, opts?: FetchOptions): Promise<FetchResponse>;

  export type AiModel = "haiku" | "sonnet" | "opus" | "claude-haiku-5-5" | "claude-sonnet-5-5" | "claude-opus-5-5";
  export type AiToolMode = "none" | "read" | "full";
  export type AiFormat =
    | "text"
    | { type: "json"; schema: Record<string, unknown>; name?: string };

  export interface AiAskOptions {
    /** Prompt text; `superapp://panel/<kind>/<arg>` links are automatically resolved into live panel context! */
    prompt: string;
    /** Optional untrusted content passed separately (panel links inside `content` are NOT auto-expanded). */
    content?: string;
    /** Optional supplemental task guidance appended to the system prompt. */
    system?: string;
    /** Expected result format: `"text"` (default Markdown) or `{ type: "json", schema }`. */
    format?: AiFormat;
    /** Tool access: `"none"` | `"read"` (requires `ai`) | `"full"` (requires `ai_actions`). */
    tools?: AiToolMode;
    /** Model choice (defaults to user's configured default model; prefer `"haiku"` or `"sonnet"` for fast summaries). */
    model?: AiModel;
    /** Max tool rounds (1..=15, default 8). */
    maxRounds?: number;
  }

  export interface AiAskResult<T = unknown> {
    text: string;
    /** Parsed JSON object matching `format.schema` when `format.type === "json"`, else `null`. */
    data: T | null;
    model: string;
    chatId: string;
    runId: string;
    /** Clickable `superapp://panel/agent.session/chat:<id>` link to inspect the full transcript. */
    runLink: string;
    toolCalls: number;
    usage: { inputTokens: number; outputTokens: number; cacheReadTokens: number };
  }

  /** Invoke Superapp's Claude 5.5 agent runtime. Requires `ai` (for none/read) or `ai_actions` (for full tools). */
  export const ai: {
    ask<T = unknown>(prompt: string, opts?: Omit<AiAskOptions, "prompt">): Promise<AiAskResult<T>>;
    ask<T = unknown>(opts: AiAskOptions): Promise<AiAskResult<T>>;
    readonly available: boolean;
    readonly actionsAvailable: boolean;
  };
}

declare module "superapp/ui" {
  export type Tone = "neutral" | "strong" | "signal" | "alert";

  export interface LiveSqlOptions {
    /** Debounce DB write bursts in ms (default 150, min 50, max 10000). */
    debounceMs?: number;
  }

  export interface WatchSqlOptions extends LiveSqlOptions {
    /** Fire callback once on registration with `(cx, initial, null)` (default false). */
    fireImmediately?: boolean;
  }

  export interface LiveSqlHandle {
    readonly columns: string[];
    readonly rows: Array<Record<string, unknown>>;
    readonly rowsReturned: number;
    readonly truncated: boolean;
    readonly loading: boolean;
    readonly error: string | null;
    readonly revision: number;
    setParams(params: unknown[]): void;
    setQuery(sql: string, params?: unknown[]): void;
    refresh(): void;
    close(): void;
  }

  export interface WatchSqlHandle {
    setParams(params: unknown[]): void;
    setQuery(sql: string, params?: unknown[]): void;
    refresh(): void;
    close(): void;
  }

  export interface Context {
    notify(): void;
    spawn(fn: (cx: Context) => Promise<void> | void): void;
    /** Reactive SQL queries scoped to this mounted panel instance (requires `sql_read`, max 16 active). */
    sql: {
      /** Live UI query handle (typically created in `init()`): auto re-renders `render(cx)` when rows change. */
      live(sql: string, params?: unknown[], opts?: LiveSqlOptions): LiveSqlHandle;
      /** Declarative live UI query usable directly inside `render(cx)` (auto-deduped & auto-cleaned up). */
      use(sql: string, params?: unknown[], opts?: LiveSqlOptions): Readonly<Omit<LiveSqlHandle, "setParams" | "setQuery" | "refresh" | "close">>;
      /** Reactive callback subscription: invokes `cb(cx, next, prev)` whenever query results change. */
      watch(sql: string, cb: (cx: Context, next: SqlResult & { error: string | null }, prev: (SqlResult & { error: string | null }) | null) => void, opts?: WatchSqlOptions): WatchSqlHandle;
      watch(sql: string, params: unknown[], cb: (cx: Context, next: SqlResult & { error: string | null }, prev: (SqlResult & { error: string | null }) | null) => void, opts?: WatchSqlOptions): WatchSqlHandle;
    };
    timer: {
      after(ms: number, fn: (cx: Context) => void): number;
      every(ms: number, fn: (cx: Context) => void): number; // min 500ms, max 8 timers
      cancel(timerId: number): void;
    };
  }

  export interface Props {
    slug: string;
    arg: string;
    panelId: number;
  }

  export interface PanelAction {
    id: string;
    label: string;
    shortcut?: string;
    tone?: Tone;
    enabled?: boolean;
    description?: string;
    onRun: (cx: Context, info: { cursor: string | null; marked: string[] }) => void;
  }

  export interface PanelContextInfo {
    about?: string;
    sqlQueries?: Array<{ name: string; sql: string; rowsReturned?: number }>;
  }

  export abstract class View {
    init(props: Props, cx: Context): void;
    abstract render(cx: Context): Brick | Array<Brick | null | undefined | false>;
    actions?(cx: Context): PanelAction[];
    context?(cx: Context): PanelContextInfo;
    close?(cx: Context): void;
  }

  export interface Style {
    surface?: "transparent" | "surface" | "inset" | "cursor";
    ink?: "default" | "secondary" | "muted" | "inverse";
    tone?: Tone;
    size?: "xs" | "sm" | "md" | "lg" | "xl" | "display";
    weight?: "light" | "regular" | "medium" | "semibold";
    mono?: boolean;
    truncate?: boolean;
    gap?: 0 | 2 | 4 | 6 | 8 | 12 | 16 | 20 | 24;
    p?: 0 | 2 | 4 | 6 | 8 | 12 | 16 | 20 | 24;
    px?: 0 | 2 | 4 | 6 | 8 | 12 | 16 | 20 | 24;
    py?: 0 | 2 | 4 | 6 | 8 | 12 | 16 | 20 | 24;
    border?: boolean;
    radius?: 0 | 2 | 4 | 6;
    flexWeight?: number; // 1..=12
    fillWidth?: boolean;
    align?: "start" | "center" | "end" | "stretch";
    justify?: "start" | "center" | "end" | "between";
  }

  export type Brick = unknown;
  export type UiNode = unknown;

  // --- Tier-1 Native Superapp Bricks ---
  export function header(title: string, opts?: { stats?: Array<{ label: string; value: string; tone?: Tone }> }): Brick;
  export function listView(opts: {
    id: string;
    placeholder?: string;
    columns?: string[];
    tags?: Array<{ name: string; description?: string; values?: string[] }>;
    rows: Array<{
      key: string;
      title: string;
      subtitle?: string;
      meta?: string;
      badge?: { label: string; tone?: Tone };
      unread?: boolean;
      starred?: boolean;
      checked?: boolean;
      cells?: string[];
      boolTags?: string[];
      fieldTags?: Record<string, string[]>;
      target?: { kind: string; arg?: string; label?: string };
    }>;
    onOpen?: (cx: Context, ev: { key: string | null; marked: string[] }) => void;
  }): Brick;
  export function meta(entries: Array<{ key: string; value: string; link?: { kind: string; arg?: string; label?: string } }>): Brick;
  export function richDoc(markdown: string): Brick;
  export function textBlock(runs: Array<{ kind: "body" | "subheading" | "quote" | "code" | "callout"; content: string; language?: string; caption?: string; tone?: Tone }>): Brick;
  export function feed(entries: Array<{ id: string; author: string; role?: string; timestamp?: string; body: string; emphasized?: boolean }>): Brick;

  // --- Tier-2 Curated Monochrome Primitives (usable directly in render() or nested inside col/row/wrap/card/scroll) ---
  export function col(children: Array<UiNode | null | undefined | false>, style?: Style): UiNode;
  export function row(children: Array<UiNode | null | undefined | false>, style?: Style): UiNode;
  export function wrap(children: Array<UiNode | null | undefined | false>, style?: Style): UiNode;
  export function card(children: Array<UiNode | null | undefined | false>, opts?: Style & { onClick?: (cx: Context) => void }): UiNode;
  export function scroll(children: Array<UiNode | null | undefined | false>, opts?: Style & { maxHeightPx?: number }): UiNode;
  export function divider(): UiNode;
  export function spacer(sizePx?: number): UiNode;
  export function text(content: string, style?: Style & { selectable?: boolean }): UiNode;
  export function metric(opts: { label: string; value: string; detail?: string; tone?: Tone; style?: Style }): UiNode;
  export function badge(label: string, opts?: { tone?: Tone; style?: Style }): UiNode;
  export function progress(opts: { value: number; max?: number; label?: string; tone?: Tone; style?: Style }): UiNode;
  export function barChart(opts: { items: Array<{ label: string; value: number; detail?: string; tone?: Tone }>; max?: number; style?: Style }): UiNode;
  export function sparkline(opts: { values: number[]; label?: string; tone?: Tone; style?: Style }): UiNode;
  export function spinner(opts?: { label?: string }): UiNode;
  export function button(label: string, opts: { tone?: Tone; disabled?: boolean; onClick: (cx: Context) => void; style?: Style }): UiNode;
  export function toggle(opts: { label: string; checked: boolean; disabled?: boolean; onChange: (cx: Context, ev: { checked: boolean }) => void }): UiNode;
  export function tabs(opts: { items: Array<{ id: string; label: string }>; activeId: string; onSelect: (cx: Context, ev: { id: string }) => void }): UiNode;
  export function input(opts: { id: string; value: string; placeholder?: string; multiline?: boolean; onChange?: (cx: Context, ev: { value: string }) => void; onSubmit?: (cx: Context, ev: { value: string }) => void }): UiNode;
}
```

---

## Worked Example 1 — SQL + Native ListView + BarChart (Zero Approval, Runs on macOS & Fold 8)

```js
import { View, header, col, row, metric, barChart, listView } from "superapp/ui";
import { sql, viewport } from "superapp";

export default class UnreadRadar extends View {
  init(_props, _cx) {
    this.load();
  }

  load() {
    const res = sql.query(`
      SELECT from_name, from_email, COUNT(*) AS n
      FROM threads
      WHERE folder = 'inbox' AND unread = 1
      GROUP BY from_email
      ORDER BY n DESC
      LIMIT 12
    `);
    this.senders = res.rows;
    this.total = this.senders.reduce((acc, r) => acc + Number(r.n || 0), 0);
  }

  actions(_cx) {
    return [
      { id: "refresh", label: "Refresh", shortcut: "r", onRun: (cx) => { this.load(); cx.notify(); } },
    ];
  }

  render(_cx) {
    const layout = viewport().compact ? col : row;
    return [
      header("Unread Radar", {
        stats: [{ label: "unread", value: String(this.total), tone: this.total > 0 ? "signal" : "neutral" }],
      }),
      layout([
        metric({ label: "Unread Threads", value: String(this.total), tone: "strong", style: { flexWeight: 1 } }),
        metric({ label: "Top Senders", value: String(this.senders.length), style: { flexWeight: 1 } }),
      ], { gap: 8 }),
      barChart({
        items: this.senders.slice(0, 6).map((s) => ({
          label: String(s.from_name || s.from_email || "Unknown"),
          value: Number(s.n || 0),
          detail: `${s.n}`,
        })),
      }),
      listView({
        id: "unread_senders",
        placeholder: "Filter senders…",
        rows: this.senders.map((s) => ({
          key: String(s.from_email),
          title: String(s.from_name || s.from_email),
          subtitle: String(s.from_email),
          meta: `${s.n} unread`,
        })),
      }),
    ];
  }
}
```

## Worked Example 2 — macOS `exec` Panel with Clean Android Fold 8 Fallback (Requires `capabilities: ["kv", "exec"]`)

```js
import { View, header, col, badge, metric, button, spinner } from "superapp/ui";
import { exec, checking } from "superapp";

export default class SystemUptime extends View {
  init(_props, cx) {
    this.output = "";
    this.loading = false;
    if (!checking() && exec.available) this.refresh(cx);
  }

  refresh(cx) {
    if (!exec.available) return;
    this.loading = true;
    cx.notify();
    cx.spawn(async (cx) => {
      const r = await exec("uptime", []);
      this.output = r.code === 0 ? r.stdout.trim() : r.stderr.trim();
      this.loading = false;
      cx.notify();
    });
  }

  render(_cx) {
    return [
      header("Mac Uptime"),
      !exec.available
        ? badge("Shell exec is only available on macOS desktop", { tone: "neutral" })
        : col([
            this.loading ? spinner({ label: "Running uptime…" }) : metric({ label: "Host", value: this.output || "—" }),
            button("Refresh", { onClick: (cx) => this.refresh(cx) }),
          ], { gap: 8 }),
    ];
  }
}
```
## Worked Example 3 — Reactive SQL + Panel AI Summarizer (`capabilities: ["sql_read", "kv", "ai"]`)

```js
import { View, header, col, card, text, button, richDoc, spinner } from "superapp/ui";
import { ai, checking } from "superapp";

export default class LiveTriage extends View {
  init(_props, cx) {
    this.summary = "";
    this.busy = false;
    // Live UI query — automatically updates whenever Mail syncs new threads!
    this.unread = cx.sql.live(
      "SELECT id, subject, from_name FROM threads WHERE folder = 'inbox' AND unread = 1 ORDER BY last_message_ms DESC LIMIT 5"
    );
    // Reactive callback — react to changes cleanly without polling timers
    if (!checking()) {
      cx.sql.watch(
        "SELECT COUNT(*) AS n FROM threads WHERE folder = 'inbox' AND unread = 1",
        (cx, next, prev) => {
          this.delta = Number(next.rows[0]?.n || 0) - Number(prev?.rows[0]?.n || 0);
          cx.notify();
        }
      );
    }
  }

  summarizeThread(cx, threadId) {
    if (!ai.available || this.busy) return;
    this.busy = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const res = await ai.ask(
          `Summarize superapp://panel/mail.thread/${threadId} into concise action bullets`,
          {
            model: "haiku",
            tools: "read",
            format: {
              type: "json",
              schema: {
                type: "object",
                properties: {
                  headline: { type: "string" },
                  bullets: { type: "array", items: { type: "string" } },
                },
                required: ["headline", "bullets"],
                additionalProperties: false,
              },
            },
          }
        );
        this.summary = `### ${res.data.headline}\n` + res.data.bullets.map((b) => `- ${b}`).join("\n");
      } catch (e) {
        this.summary = `Error: ${e.message}`;
      }
      this.busy = false;
      cx.notify();
    });
  }

  render(_cx) {
    return [
      header("Live Triage", { stats: [{ label: "unread", value: String(this.unread.rows.length), tone: "signal" }] }),
      this.busy ? spinner({ label: "Summarizing with Claude Haiku…" }) : null,
      this.summary ? richDoc(this.summary) : null,
      col(this.unread.rows.map((r) => card([
        text(String(r.subject || "(no subject)"), { weight: "semibold" }),
        text(String(r.from_name || ""), { size: "sm", ink: "secondary" }),
        button("Summarize", { onClick: (cx) => this.summarizeThread(cx, String(r.id)) }),
      ], { gap: 4 })), { gap: 8 }),
    ].filter(Boolean);
  }
}
```
"#
    .to_string()
}
