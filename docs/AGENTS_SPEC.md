# Superapp v2 — Agents App & Extensible App Architecture Specification

> **Status**: Draft awaiting approval before M1 implementation.
> **Companion docs**: [DESIGN.md](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md) (monochrome light, Preview, Sidebar, Overview, 60/120 FPS, Fold 8 parity), [MAIL_SPEC.md](file:///Users/andrey.rudenko/code/superapp/docs/MAIL_SPEC.md), [TESTING.md](file:///Users/andrey.rudenko/code/superapp/docs/TESTING.md).

---

## 1. Product Vision & Confirmed Decisions

The Agents app brings an interactive AI assistant directly into Superapp v2 — carrying forward Superapp v1's core principles (*simple chat beside your work, SQLite as the read substrate, typed app actions rather than bespoke read tools, inspectable panel context*) while upgrading context pills, tool discovery, and v2's app extension architecture.

### Confirmed Decisions
1. **Simple, Fast Chat Surface**:
   - `agent.sessions` (filterable `ListView` of conversations with live Preview) + `agent.chat` (transcript above, pill strip + multiline composer + model selector below) + `agent.settings` (API key & default model).
2. **Upgraded Panel Context Pills (Better Than v1)**:
   - Visual monochrome pill chips in both the composer (with `×`) and sent user turns.
   - **Live reference in composer → frozen inspectable snapshot on send**: before sending, the pill points to the live panel; at send time, its metadata, SQL query rows, and recent effects are captured and persisted with the turn.
   - **Direct context inspection**: clicking/tapping any pill (in the composer or any past turn) opens a clean **Context Inspector** showing the exact rendered context (live preview before send; exact frozen text sent to Claude after send) plus a **Go to Panel** jump button.
   - **3 seamless attachment flows**:
     - **`⇧⌘A`** ("Ask about this panel") on any panel (plus Fold 8 header action) opens a chat with that panel's pill attached.
     - **Copy (`⌘I`) → Paste (`⌘V`)** into any existing chat composer recognizes the machine-readable `superapp-panel:` header line and automatically converts the paste into the exact same inspectable pill (ordinary text pastes remain plain text).
     - **Add Panel (`⌘P` / `+ Context`)** inline picker over all open panels across all Loci (keyboard + touch friendly).
3. **Read via SQLite — No Bespoke Read Tools**:
   - Primary read tool is read-only `sql_query` over a **single unified `superapp.db`** (auto-migrating existing `mail.db` losslessly on first launch).
   - Apps define their SQLite schema **declaratively** (tables, columns, types, constraints, human/agent docs per table & column) — automatically driving migrations, generating `sql_schema` documentation for agents, and powering a **live SQL Explorer** (`sql.tables` / `sql.query` / `sql.row`).
   - No `sql_write`: all mutations flow through typed app/shell actions so app invariants and external sync stay intact.
   - Exception for binary non-SQL content: `mail.read_attachment` downloads/reads cached mail attachments (PDFs via Anthropic native `document` blocks, images via `image` blocks, UTF-8/UTF-16 text with 64 KiB pagination).
4. **Anti-Context-Pollution Progressive Tool Discovery (Anthropic Native)**:
   - Uses Anthropic's native **`defer_loading: true`** + **`tool_search_tool_regex_20251119`** (`anthropic-beta: advanced-tool-use-2025-11-20`), keeping only core tools (`tool_search_tool_regex`, `sql_query`, `sql_schema`) loaded up front, paired with a compact 1-line action index + table directory in the cached system prompt so Claude discovers the exact right tool on try 1 and invokes it as a native typed tool in the same turn.
   - Keeps an automatic 4-tool fallback (`sql_query`, `sql_schema`, `actions_describe`, `actions_call`) over the exact same typed `AppActionSpec` registry for any model that does not support server-side `tool_search` / `tool_reference` — zero duplicate app definitions.
5. **Approval Gate (`AutoRun` vs `AskApproval`)**:
   - Since Superapp v2 intentionally omits global cross-app undo:
     - **Auto-run**: read-only tools (`sql_query`, `sql_schema`, `panels.list`, `panels.context`, `mail.read_attachment`), workspace layout actions (`panels.open`, `panels.close`, `panels.focus`, `panels.move_to_sidebar`), and reversible app mutations (`mail.archive`, `mail.move_to_inbox`, `mail.trash`, `mail.spam`, `mail.set_read`, `mail.create_draft`, `mail.update_draft`, `mail.discard_draft`).
     - **Inline Allow / Refuse Approval Card**: external or irreversible actions (`mail.send_draft`, `mail.permanent_delete`, and any future app action marked `ActionGate::AskApproval`). The agent run pauses with the full inspected arguments visible until the user allows or refuses.
6. **Anthropic API Only (For Now) & Model Selector**:
   - Direct Anthropic Messages API (`/v1/messages`, SSE streaming, prompt caching via `cache_control: { type: "ephemeral" }`, always-on adaptive thinking controlled via `output_config.effort`, preserving cryptographic `thinking` signatures across multi-turn tool loops, and never sending legacy sampling params like `temperature`/`top_p`/`top_k` or manual `budget_tokens` which Claude 5.5 rejects).
   - Model selector in composer: **Opus 5.5** (`claude-opus-5-5`, default), **Sonnet 5.5** (`claude-sonnet-5-5`), **Haiku 5.5** (`claude-haiku-5-5`).
   - API key stored in **macOS Keychain** (`dev.superapp.v2.agent`) / **Android EncryptedSharedPreferences** via `agent.settings`, with `ANTHROPIC_API_KEY` env var fallback on desktop. Secrets are **never** written to SQLite.
7. **Clean App Extension Interface**:
   - Introduces a first-class declarative `AppModule` / `AppRegistry` architecture so apps extend Superapp cleanly (panels, launcher roots, declarative SQLite schema + docs, agent actions + JSON Schemas + approval gates, panel context hooks) without scattering glue across shell files.
8. **Desktop + Android Fold 8 Parity**:
   - Shared pure Rust core + shared storage/agent crates; identical capabilities across macOS GPUI and Galaxy Fold 8 Compose.

### Explicitly Out of Scope (v1 of Agents)
- Non-Anthropic providers (OpenAI, Gemini, Cloudflare AI Gateway, local LLMs) — the `LlmProvider` trait leaves clean room to add them later.
- Raw `sql_write`.
- Scheduled / background autonomous agent runs without a user prompt.
- Voice input, arbitrary clipboard screenshot paste into composer (architecture leaves room for `ContextPill::Image` / `ContextPill::File` later).
- Custom agent profiles / personas.

---

## 2. Clean App Extension Interface & Workspace Architecture

### Crate Layout
`superapp-core` remains **100% pure, deterministic, zero-I/O Rust** (only optional `serde`). Storage, Mail, and Agents live in clean workspace crates shared identically by macOS desktop and Android JNI:

```text
crates/core          Pure ShellState, AppRegistry & declarative AppModule/Schema/Action contracts,
                     Universal UI bricks, ListView, PanelContext, Effects, headless tests
crates/storage       Unified SQLite (`superapp.db`) engine: declarative migration runner,
                     lossless `mail.db` -> `superapp.db` migration, read-only agent `sql_query`
                     executor, live `sql_schema` & SQL Explorer query provider
crates/mail          Mail engine (`AppModule` impl for Mail: declarative mail schema + docs,
                     mail agent actions, JMAP/Gmail sync, HTML->RichDoc, attachment reader)
crates/agents        Agents engine (`AppModule` impl for Agents: agent SQLite tables, Anthropic
                     Messages SSE client, tool_search + Haiku fallback adapter, run worker loop,
                     context snapshot renderer, Keychain/Keystore API key provider)
crates/desktop       macOS GPUI 0.2.2 + Metal host (mounts Storage + Mail + Agents + Core)
crates/android-jni   Fold 8 JNI bridge (mounts identical Storage + Mail + Agents + Core)
android/             Fold 8 Jetpack Compose UI (full chat, pills, inspector, approvals, settings)
```

### Declarative App Extension Contract (`crates/core/src/registry.rs`)

Every domain app (Shell/System, Mail, Agents, and future apps like Notes, Calendar, Files, Tasks) exposes a single self-contained **declarative manifest** collected into `AppRegistry` at boot (duplicate panel kinds, table names, or action names fail fast with a clear error):

```rust
/// Declarative documentation & DDL for one SQLite table owned by an app.
pub struct TableSchemaDoc {
    pub name: &'static str,           // e.g. "threads", "agent_chats"
    pub app_id: &'static str,         // e.g. "mail", "agents"
    pub summary: &'static str,        // 1-line summary placed in agent system prompt index
    pub description: &'static str,    // Detailed semantics, joins, invariants (returned by sql_schema)
    pub columns: &'static [ColumnDoc],
    pub ddl: &'static str,            // Canonical CREATE TABLE / INDEX / FTS5 SQL
    pub read_notes: &'static str,     // e.g. "Join messages.thread_id = threads.id; date_ms is Unix ms"
    pub write_policy: &'static str,   // e.g. "Never mutate directly; use mail.archive / mail.trash"
    pub hidden_from_agent: bool,      // True for internal FTS shadow tables / sync cursors if noisy
}

pub struct ColumnDoc {
    pub name: &'static str,
    pub sql_type: &'static str,       // "TEXT", "INTEGER", "REAL", "BLOB"
    pub nullable: bool,
    pub description: &'static str,    // Exact values/enums/units, e.g. "inbox|archive|sent|spam|trash"
}

/// Approval policy for an agent-callable action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionGate {
    /// Runs immediately without pausing (read-only, layout, or reversible mutations).
    AutoRun,
    /// Pauses the agent run on an inline Allow / Refuse approval card showing full arguments.
    AskApproval,
}

/// Execution lane for an agent action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionLane {
    /// Synchronous state mutation/query on `ShellState` (panels, optimistic core actions -> Effects).
    CoreShell,
    /// Asynchronous background engine operation (e.g. `sql_query`, `mail.read_attachment`).
    BackgroundWorker,
}

/// One typed action an app exposes to agents.
pub struct AppActionSpec {
    pub name: &'static str,           // Canonical dotted name, e.g. "mail.archive", "panels.open"
    pub app_id: &'static str,         // Owning app id ("shell", "mail", "agents")
    pub summary: &'static str,        // Concise 1-line description for the cached prompt index
    pub description: &'static str,    // Full instructions & edge cases (loaded on demand)
    pub input_schema_json: &'static str, // Strict JSON Schema (`additionalProperties: false`)
    pub gate: ActionGate,
    pub lane: ActionLane,
    pub writes: bool,                 // Visual styling & audit distinction (read vs write)
    pub always_loaded: bool,          // True ONLY for core tools (`sql.query`, `sql.schema`)
}

/// Clean extension descriptor every app provides to Superapp.
pub struct AppDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub agent_overview: &'static str, // 2-4 concise sentences about this app's domain model
    pub panel_kinds: &'static [PanelKindSpec],
    pub tables: &'static [TableSchemaDoc],
    pub actions: &'static [AppActionSpec],
}
```

### How Declarative Schemas Stay Single-Source-of-Truth
1. Each app (starting with `mail` and `agents`) defines its tables via `TableSchemaDoc` in Rust (`crates/mail/src/schema.rs`, `crates/agents/src/schema.rs`).
2. A **schema parity unit test** runs every app's real SQLite migrations on an in-memory database, queries `PRAGMA table_info(table)` + `sqlite_master`, and **asserts that every real non-internal table and every column matches its `TableSchemaDoc` declaration**! If a developer adds or renames a column in a migration without documenting it in `TableSchemaDoc`, `cargo test` fails immediately.
3. Both **`sql_schema` (for agents)** and **SQL Explorer (`sql.tables` / `sql.query` / `sql.row`)** read directly from the unified `AppRegistry` + live `superapp.db` — zero drift between database schema, agent documentation, and UI!

### Clean Panel Extension Hook
To keep `superapp-core` fast and statically typed while removing ad-hoc glue:
- `AppRegistry` owns lookup of:
  - Launcher root templates (`PanelKindSpec`)
  - Declarative `TableSchemaDoc` catalog (for prompt index, `sql_schema`, and SQL Explorer)
  - Declarative `AppActionSpec` catalog + JSON Schema validator (for Anthropic tool registration, prompt index, approval gating, and dispatch)
  - Panel action execution dispatch (`dispatch_agent_action(state, name, input) -> AgentActionResult`)
- Existing prototype panels (`files`, `contacts`, `notes`, `tasks`) continue working untouched while `mail`, `agents`, `sql`, and `system` run cleanly on the real unified substrate.

---

## 3. Unified `superapp.db` & Automatic Migration

### Database Path & Concurrency
- **Desktop**: `~/Library/Application Support/dev.superapp.v2/superapp.db`
- **Android**: `<filesDir>/superapp.db`
- SQLite **WAL mode**, `foreign_keys = ON`, `busy_timeout = 5000`.
- **Single-writer / multi-reader**: app engines share the same WAL file; agent `sql_query` executes on a **dedicated read-only connection** opened with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` + `sqlite3_progress_handler` (2-second query timeout) + hard caps (**200 rows max**, **64 KiB JSON output max**, truncation notice with guidance to add `WHERE`/`LIMIT`).
- **Per-app schema versioning**: a lightweight `app_migrations(app_id TEXT PRIMARY KEY, version INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL)` table lets each app evolve its own migration ladder independently inside `superapp.db` (replacing the single global `PRAGMA user_version` bottleneck!).

### Lossless Automatic `mail.db` → `superapp.db` Migration
On first startup when `superapp.db` does not exist yet and legacy `mail.db` exists:
1. Copy `mail.db` (via SQLite online backup API `rusqlite::backup::Backup` from `mail.db` → `superapp.db.tmp` so WAL frames are checkpointed cleanly!).
2. Record `('mail', <existing user_version>)` in `app_migrations` inside `superapp.db.tmp`, run any pending Mail/Agents migrations.
3. Atomically rename `superapp.db.tmp` → `superapp.db` and rename `mail.db` → `mail.db.migrated.bak` (preserving an intact backup on disk).
4. Existing accounts, threads, messages, FTS5 index, drafts, attachments, and cached image metadata survive with **zero re-sync and zero data loss**.

### Agents Tables in `superapp.db`

All tables are prefixed `agent_` and declared via `TableSchemaDoc`:

| Table | Purpose | Key Columns |
|---|---|---|
| `agent_chats` | Conversations | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `title TEXT`, `model TEXT` (default `claude-opus-5-5`), `created_ms INTEGER`, `updated_ms INTEGER` |
| `agent_runs` | One assistant round (request → tool loop → stop) | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `chat_id INTEGER`, `model TEXT`, `status TEXT` (`pending`\|`streaming`\|`waiting_tools`\|`waiting_approval`\|`done`\|`failed`\|`stopped`), `stop_reason TEXT`, `error TEXT`, `input_tokens INTEGER`, `cache_read_tokens INTEGER`, `cache_create_tokens INTEGER`, `output_tokens INTEGER`, `started_ms INTEGER`, `ended_ms INTEGER` |
| `agent_turns` | Messages in Anthropic-compatible structured form | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `chat_id INTEGER`, `run_id INTEGER`, `seq INTEGER`, `role TEXT` (`user`\|`assistant`\|`tool_results`), `text_preview TEXT` (plain searchable summary for FTS/list), `content_json TEXT` (verbatim Anthropic content blocks: `text`, `thinking` + `signature`, `server_tool_use`, `tool_search_tool_result`, `tool_use`, `tool_result`), `created_ms INTEGER` |
| `agent_calls` | Client-executed tool calls inside a run | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `run_id INTEGER`, `turn_id INTEGER`, `tool_use_id TEXT`, `action_name TEXT` (canonical dotted name, e.g. `mail.archive`), `wire_name TEXT`, `input_json TEXT`, `gate TEXT` (`auto`\|`ask`), `status TEXT` (`pending`\|`awaiting_approval`\|`running`\|`done`\|`failed`\|`refused`\|`cancelled`), `summary_label TEXT`, `output_json TEXT`, `media_refs_json TEXT` (local cached paths for PDF/image blocks — never raw base64 in SQLite!), `created_ms INTEGER`, `ended_ms INTEGER` |
| `agent_turn_contexts` | Frozen panel context snapshots attached to a user turn | `id INTEGER PRIMARY KEY AUTOINCREMENT`, `turn_id INTEGER`, `panel_kind TEXT`, `panel_arg TEXT`, `panel_title TEXT`, `about TEXT`, `rendered_markdown TEXT`, `sql_queries_json TEXT`, `created_ms INTEGER` |
| `agent_turns_fts` | FTS5 virtual table over `agent_chats.title` and `agent_turns.text_preview` | Instant full-text search in `agent.sessions` `ListView` |

- **Crash Recovery Sweep**: on every startup, any `agent_runs` row stuck in `streaming` or `running` is marked `failed` (`error = 'Interrupted when app closed'`) so no paid API call is silently re-sent; `waiting_approval` stays resumable so the user can still inspect and Allow/Refuse!
- **Media Hygiene (v1 Principle)**: raw PDF/image bytes are **never** stored as base64 in `agent_turns`. `agent_calls.media_refs_json` stores local cache file paths; at Anthropic request build time, images (resized to <= 1600px long edge) and PDFs (<= 20 MiB) are encoded into native `image` / `document` content blocks within a per-request media budget (up to 6 media items / 15 MiB per request, newest rounds first; evicted earlier items degrade cleanly to a text note telling Claude it can re-read via `mail.read_attachment`).

---

## 4. Panel Context Pills (Upgraded Over v1)

### Machine-Readable Copy Format (`⌘I`)
`PanelContext::to_markdown()` in [panel.rs](file:///Users/andrey.rudenko/code/superapp/crates/core/src/panel.rs) is upgraded to begin with a single unambiguous header line:

```markdown
superapp-panel: mail.thread "fm:ceo@prepor.ru:t:AyCjfDQ4uiPJ"

# Panel Context: One last email about the sale.
...
```

- Format: `superapp-panel: <kind> <json-string-arg>` (JSON string escaping handles spaces, quotes, paths, colons safely).
- `parse_panel_context_header(clipboard_text) -> Option<PanelKey>` checks **only the first line** on an explicit **paste** event in the chat composer.
- Pasting that clipboard text into any `agent.chat` composer **strips the markdown dump and inserts a context pill** for that panel instead! Pasting into any external app (Slack, terminal, editor) still gives the full readable Markdown context. Typing normal text is never hijacked.

### Live Reference vs Frozen Snapshot
1. **In Composer (Live Reference)**:
   - Stores `ContextPillDraft { key: PanelKey, title: String, kind_label: String }`.
   - Clicking **`×`** removes the pill from the composer.
   - Clicking the **pill body** opens the **Context Inspector** overlay/sheet showing the **live rendered context** (current panel metadata, SQL queries, live row preview from `superapp.db`, recent write effects) + a **`Go to Panel`** button (focuses the panel if open, or opens it in a sibling panel/locus if closed).
2. **On Send (Frozen Snapshot)**:
   - Before sending to Anthropic, the background worker renders each attached pill against the live panel metadata + `superapp.db` into bounded structured context:
     ```xml
     <panel id="mail.thread(fm:ceo@prepor.ru:t:AyCjfDQ4uiPJ)" title="One last email about the sale." locus="1">
     About: Email conversation from Peak Design (1 message, 1 unsent draft)
     ## SQL Queries
     ### load_thread (1 row)
     ```sql
     SELECT id, from_name, from_email, date_ms, is_draft, body_plain FROM messages WHERE thread_id = '...' ORDER BY date_ms ASC;
     ```
     | id | from_name | from_email | is_draft | body_plain |
     ...
     ## Recent Effects
     - Update flags · 1 thread(s) — applied
     </panel>
     ```
   - Bounded to **50 rows/query**, **200 chars/table cell** (with full-text columns like `body_plain` rendered as complete blocks up to **16 KiB**), and **32 KiB total per pill** with an explicit truncation marker telling Claude it can query more via `sql_query`.
   - Stored verbatim in `agent_turn_contexts` linked to the `user` turn.
   - **In Sent Turns**: each user turn renders its attached pills cleanly above the user's message text. Clicking any pill opens the **Context Inspector** showing the **exact frozen snapshot** Claude actually saw (plus a **`Go to Panel`** button and **`Copy Markdown`** button)!

### How Users Attach Panel Context
1. **`⇧⌘A`** on any focused panel (Desktop shortcut + macOS menu *"Ask About This Panel"*; Fold 8 header action **"Ask Agent"**):
   - Opens `agent.chat(new)` as a child/sidebar panel (or new chat) with that panel's pill already attached in the composer and composer input focused!
   - If the focused panel is a `ListView` with an active Preview panel, **`⇧⌘A`** attaches the focused panel (and if focused directly on a thread/detail panel, attaches that detail panel).
2. **`⌘I` then `⌘V`**:
   - Copy context of ANY panel anywhere in Superapp (`⌘I`, or Fold 8 header **"Copy Context"**), switch to any existing chat, press `⌘V` (or paste) → automatically turns into an inspectable pill! (Deduplicated if the same `PanelKey` is already in the composer.)
3. **`⌘P` / `+ Context`** inside the chat composer:
   - Opens an inline autocomplete picker listing all currently open panels across all Loci (by title + kind + Locus index, excluding the current chat itself) so users can attach multiple panels in seconds on both desktop and Fold 8 touch!

---

## 5. Anthropic Native Tool Discovery & System Prompt Architecture

### Wire Strategy: Native `defer_loading` + `tool_search` (with Automatic Fallback)

1. **Tool Name Bijection**:
   - Anthropic requires tool names matching `^[a-zA-Z0-9_-]{1,128}$` (no dots).
   - Canonical names use clean dot namespaces (`sql.query`, `panels.open`, `mail.archive`).
   - Wire adapter maps `.` ↔ `__` reversibly (`sql.query` ↔ `sql__query`, `mail.archive` ↔ `mail__archive`). All UI cards, SQLite logs, and system prompt index entries use the clean canonical dotted name.
2. **Native Deferred Tool Search (`supports_tool_search = true`: Opus 5.5, Sonnet 5.5, and any supporting model)**:
   - Request header includes `anthropic-beta: advanced-tool-use-2025-11-20`.
   - `tools[]` array:
     - **Non-deferred core tools (always in context)**:
       1. `{"type": "tool_search_tool_regex_20251119", "name": "tool_search_tool_regex"}`
       2. `sql__query` (read-only SQLite query tool)
       3. `sql__schema` (declarative table/column doc & DDL lookup tool)
     - **Deferred action tools (`"defer_loading": true`)**:
       - Every Shell & App action from `AppRegistry` (`panels__list`, `panels__context`, `panels__open`, `panels__close`, `panels__focus`, `panels__move_to_sidebar`, `system__effects_recent`, `mail__archive`, `mail__move_to_inbox`, `mail__trash`, `mail__spam`, `mail__permanent_delete`, `mail__set_read`, `mail__create_draft`, `mail__update_draft`, `mail__discard_draft`, `mail__send_draft`, `mail__read_attachment`).
   - Because the cached system prompt includes a **compact 1-line index** of every action name + purpose, Claude never guesses blindly — it passes an exact regex like `^mail__(archive|create_draft)$` to `tool_search_tool_regex`, Anthropic expands those schemas server-side as `tool_reference` blocks, and Claude emits a native schema-guided `tool_use` call in the **very same API turn**!
   - `server_tool_use` (`srvtoolu_...`) and `tool_search_tool_result` blocks are saved verbatim in `agent_turns.content_json` and replayed intact — never executed client-side.
3. **Automatic 4-Tool Fallback (for models without server-side `tool_search` support, e.g. if Haiku rejects `tool_reference`)**:
   - Omits the beta header and `defer_loading`.
   - Sends exactly **4 non-deferred tools**: `sql__query`, `sql__schema`, `actions__describe` (takes `names: string[]`, returns full descriptions + JSON Schemas + gate status), and `actions__call` (takes `name: string`, `input: object`, validates against the action's JSON Schema in Rust, and executes through the exact same gate/dispatch pipeline!).
   - Switching models mid-conversation translates previous turns cleanly (stripping incompatible `server_tool_use` / `tool_search_tool_result` or opaque thinking signatures from another model lineage while preserving all visible messages and tool results!).

### Stable Cache-Friendly System Prompt Structure
The system prompt is strictly static per app build (zero live timestamps, zero open-panel counts, zero volatile IDs) and marked with `cache_control: { type: "ephemeral" }` so every multi-tool round hits Anthropic prompt caching:

1. **Identity & Core Rules**: You are the assistant inside Superapp v2 — one person's workspace over a unified local SQLite database (`superapp.db`). Read data with `sql__query` after checking `sql__schema` whenever column names or meanings aren't already in context. Never invent table/column names. Always act through app/shell actions (never direct SQL writes). Reversible actions run immediately; irreversible/external actions wait for user approval (`refused by user` if declined). Never send email text the user hasn't reviewed — create a draft first so it opens beside the chat, and only call `mail.send_draft` when explicitly asked.
2. **Declarative App & Table Index** (auto-generated from `AppRegistry`):
   - Per app: 2-line domain overview + 1 line per table (`table_name — summary`), pointing to `sql__schema(tables=[...])` for complete column types, enum values, joins, and write policies.
3. **Compact Action Index** (auto-generated from `AppRegistry`):
   - Grouped by app, 1 line per action: `- mail.archive — Move thread(s) to Archive`, `- mail.send_draft [asks approval] — Send an existing draft (with 10s undo window)`, etc.
4. **Style**: Reply in the user's language, refer to items by human title/sender/subject rather than raw database IDs, be concise (this is a panel beside work, not a wall of text), and clearly state what actions were taken.

### Initial Built-in Tool & Action Catalog

#### Core Always-Loaded Tools
| Canonical Name | Gate | Input | Behavior |
|---|---|---|---|
| `sql.query` | `AutoRun` | `{ sql: string, params?: any[] }` | Executes one read-only SQLite statement (`PRAGMA query_only = ON`, 2s timeout, max 200 rows, max 64 KiB JSON). Rejects writes/PRAGMAs/ATTACH. |
| `sql.schema` | `AutoRun` | `{ app?: string, tables?: string[] }` | Returns declarative `TableSchemaDoc` (table description, every column's type/nullability/docs, join notes, write policy, and exact DDL) from `AppRegistry` + live `sqlite_master` verification. |

#### Shell / Workspace Actions (`app_id = "shell"`)
| Canonical Name | Gate | Input | Behavior |
|---|---|---|---|
| `panels.list` | `AutoRun` | `{}` | Lists all Loci, Main hierarchies, Sidebar hierarchies, open panels (`panel_id`, `key`, `title`, `focused`, `is_preview`, `zone`, `locus_index`). |
| `panels.context` | `AutoRun` | `{ panel_id?: integer, kind?: string, arg?: string }` | Renders live `<panel>` context (metadata + SQL rows + recent effects) for any open panel without requiring user paste. |
| `panels.open` | `AutoRun` | `{ kind: string, arg?: string, placement?: "preview"\|"child"\|"sidebar"\|"new_locus", focus?: boolean }` | Opens any registered panel (e.g. `mail.thread`, `mail.inbox`, `mail.draft`, `sql.query`, `system.effects`) cleanly via `ShellState` navigation rules. |
| `panels.close` | `AutoRun` | `{ panel_id: integer }` | Closes a panel (and its downstream children) via `ShellState::close_panel`. Refuses to close the currently running agent chat panel itself. |
| `panels.focus` | `AutoRun` | `{ panel_id: integer }` | Focuses an open panel (switching Locus / opening Sidebar if needed). |
| `panels.move_to_sidebar` | `AutoRun` | `{ panel_id: integer, open_sidebar?: boolean }` | Moves an existing panel (+ its downstream children) into the current Locus's right `1/3` Sidebar via `ShellState` relocation rules. |
| `system.effects_recent` | `AutoRun` | `{ limit?: integer, failed_only?: boolean }` | Reads recent isolated side effects from `EffectLog` (status, summary, error) so the agent can diagnose sync/send failures. |

#### Mail Actions (`app_id = "mail"`)
All Mail actions invoke the exact same core/engine code paths as user buttons/shortcuts:

| Canonical Name | Gate | Input | Behavior |
|---|---|---|---|
| `mail.archive` | `AutoRun` | `{ thread_ids: string[] }` | Moves thread(s) to Archive (optimistic + `Effect::MailMoveFolder`). |
| `mail.move_to_inbox` | `AutoRun` | `{ thread_ids: string[] }` | Moves thread(s) back to Inbox. |
| `mail.trash` | `AutoRun` | `{ thread_ids: string[] }` | Moves thread(s) to Trash (reversible!). |
| `mail.spam` | `AutoRun` | `{ thread_ids: string[] }` | Moves thread(s) to Spam. |
| `mail.set_read` | `AutoRun` | `{ thread_ids: string[], unread: boolean }` | Marks thread(s) read or unread (`Effect::MailSetFlags`). |
| `mail.create_draft` | `AutoRun` | `{ account_id?: string, to?: string, cc?: string, subject?: string, body: string, reply_to_message_id?: string, reply_all?: boolean, forward_message_id?: string, open_panel?: boolean }` | Creates a new draft or rich reply/forward draft (preserving HTML quote & inline parts when replying/forwarding!), syncs to server Drafts, and opens `mail.draft` beside the chat (default `open_panel: true`) so the user can review/edit it. Returns `{ draft_id, panel_id }`. |
| `mail.update_draft` | `AutoRun` | `{ draft_id: string, to?: string, cc?: string, subject?: string, body?: string }` | Updates an unsent draft (refuses if already queued/sent) and refreshes any open `mail.draft` panel. |
| `mail.discard_draft` | `AutoRun` | `{ draft_id: string }` | Discards an unsent draft locally and on JMAP/Gmail (`Effect::MailDiscardDraft`). |
| `mail.read_attachment` | `AutoRun` | `{ message_id: string, attachment_id: string, offset?: integer }` | Downloads (if not cached) and reads a mail attachment: UTF-8/UTF-16 text files return paginated text (64 KiB chunks + `next_offset`); PNG/JPEG/WebP/GIF return metadata + native Anthropic `image` block; PDFs (<= 20 MiB) return metadata + native Anthropic `document` block so Claude reads text, tables, and scanned pages directly. |
| `mail.send_draft` | **`AskApproval`** | `{ draft_id: string }` | **Waits for user Allow/Refuse** showing From, To, Cc, Subject, body preview, and attachment count. On Allow, queues send through Mail's normal 10s undo-send `Effect::MailQueueSend`. |
| `mail.permanent_delete` | **`AskApproval`** | `{ thread_ids: string[] }` | **Waits for user Allow/Refuse** showing thread subjects/senders. On Allow, emits `Effect::MailPermanentDelete`. |

---

## 6. Anthropic Messages API, Streaming & Credentials

### Models
| Display Name | Model ID | Default | Tool Discovery | Thinking & Effort | Vision + PDF |
|---|---|---|---|---|---|
| **Opus 5.5** | `claude-opus-5-5` | **Yes** | Native `tool_search_tool_regex` (`defer_loading`) | Adaptive (`output_config.effort: "medium"`) | Yes |
| **Sonnet 5.5** | `claude-sonnet-5-5` | No | Native `tool_search_tool_regex` (`defer_loading`) | Adaptive (`output_config.effort: "medium"`) | Yes |
| **Haiku 5.5** | `claude-haiku-5-5` | No | Native `tool_search` (auto-fallback to 4-tool adapter if unsupported) | Adaptive (`output_config.effort: "low"`) | Yes |

- **Claude 5.5 API constraints**: never send deprecated sampling params (`temperature`, `top_p`, `top_k`) or legacy manual thinking budgets (`thinking: { type: "enabled", budget_tokens }`) — both return `400 Bad Request` on Claude 5.5. Use `output_config: { effort }` only.
- Model choice is persisted per chat in `agent_chats.model` (plus user-configurable default in `agent.settings`).
- Selector is disabled while a run is actively streaming/executing so all rounds in a single turn stay coherent; switching between turns is supported cleanly.

### Request & Streaming Loop
1. User sends message (with optional attached context pills) → core emits `Effect::AgentSendMessage` (creating `agent_chat` if `new`, persisting `agent_turn` + `agent_run(status='pending')`, rendering & freezing pills into `agent_turn_contexts`).
2. Background `AgentEngine` worker (Tokio task per active run, cancellable via `CancellationToken` on **Stop**):
   - Builds `POST https://api.anthropic.com/v1/messages` (`stream: true`, `max_tokens: 16384`, `anthropic-version: 2023-06-01`, `cache_control: { type: "ephemeral" }` on system prompt & last history turn breakpoint).
   - Streams SSE chunks using `reqwest::Response::chunk()` (zero new crate dependencies!):
     - `thinking_delta` + `signature_delta` → live thinking preview + verbatim signature retention.
     - `text_delta` → live streaming tail pushed to UI (`AgentEvent::StreamDelta`, throttled at ~30–60Hz so GPU stays 120 FPS).
     - `server_tool_use` + `tool_search_tool_result` → recorded verbatim on assistant turn; subtle muted UI chip (`Searched actions: mail.*`) so the user sees what happened without noise.
     - `tool_use` + `input_json_delta` → buffered per `content_block` index until `content_block_stop`, then persisted into `agent_calls`.
     - `message_delta` (`stop_reason`, `usage`) → records exact `input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`.
3. **Tool Execution & Gate Resolution**:
   - After `stop_reason == "tool_use"`, `agent_calls` execute strictly in order:
     - Schema-validated in Rust before execution (invalid args return actionable error string to Claude without failing the run).
     - `BackgroundWorker` + `AutoRun` (`sql.query`, `sql.schema`, `mail.read_attachment`): executed immediately on worker thread.
     - `CoreShell` + `AutoRun` (`panels.*`, `mail.archive`, `mail.create_draft`, etc.): sent via `AgentEvent::ExecuteCoreAction` to `ShellState` on UI thread, which runs the exact core action, flushes effects, and sends result back to worker.
     - `AskApproval` (`mail.send_draft`, `mail.permanent_delete`): sets call status to `awaiting_approval` and run status to `waiting_approval`, wakes UI, and **pauses the entire call sequence** (later calls wait in `pending` since order matters).
       - User clicks **Allow** → executes call, continues remaining calls, resumes Anthropic loop.
       - User clicks **Refuse** → records `"Refused by user"` as `tool_result` (`is_error: true`), continues loop so Claude acknowledges cleanly.
   - Once all calls in the turn resolve, worker writes `tool_results` turn (plus any media blocks from `mail.read_attachment`) and loops back to step 2 until `stop_reason` is `end_turn`, `max_tokens` (UI offers **Continue**), `refusal`, error (UI offers **Retry**), or user **Stop** (cancels in-flight stream cleanly and settles any open `tool_use` with `"Cancelled: stopped by user"` so the chat remains valid for follow-up!).
4. **Max loop safety**: bounded at 20 tool rounds per user send (with clear note and **Continue** button if reached).

### Credentials
- **Desktop**: macOS Keychain service `dev.superapp.v2.agent`, account `anthropic_api_key` (via `security-framework`, same pattern as `crates/mail/src/credentials.rs`), falling back to `ANTHROPIC_API_KEY` env var if Keychain entry is absent.
- **Android**: `EncryptedSharedPreferences` / Android Keystore via `MailPlatformBridge` (generalized to `PlatformSecretsBridge`).
- Clear inline prompt in `agent.chat` linking directly to `agent.settings` if no API key is configured yet.

---

## 7. Universal Semantic UI & Panel UX (Desktop + Galaxy Fold 8)

Strictly adheres to [DESIGN.md](file:///Users/andrey.rudenko/code/superapp/docs/DESIGN.md): **true monochrome light only**, **zero eyebrows**, **zero top bar**, **selectable prose**, **single persistent Bottom Action Bar**, surgical **Vermilion (`#D9381E`)** strictly for destructive approval buttons, refusals, and errors.

### New Reusable Semantic Bricks (Minimal & Cross-App)
We extend `Brick` cleanly with two focused, reusable bricks (mirrored identically in desktop GPUI and Android Compose via `crates/android-jni` DTOs):
1. **`Brick::Conversation(ConversationView)`**:
   - Renders chronological turns:
     - **User turn**: subtle light monochrome inset block (`#F5F5F5`) with **clickable context pills** row above the user's selectable text.
     - **Assistant turn**: clean full-width selectable Markdown/RichDoc prose (reusing our existing `RichDoc` renderer for headings, lists, links, tables, and monospace code blocks!), optional collapsible muted **Thinking** line, compact collapsible **Tool Call Cards** (`1px #E0E0E0` hairline card with canonical action label, collapsible args + result), inline **Approval Card** (bold action title + key-value argument summary + **Allow** / **Refuse** buttons), streaming live tail, and subtle usage footer (`2.4k in (2.1k cached) · 310 out`).
2. **`Brick::Composer(ComposerView)`**:
   - Pinned at the bottom of the panel (above the Bottom Action Bar, and above the Android soft keyboard):
     - **Context Pill Strip** (when ≥ 1 pill attached, or when `+ Context` inline picker is open): clickable pills with title + subtle kind badge + `×` remove button. Clicking any pill opens the **Context Inspector**.
     - **Multiline Text Input**: native macOS Cocoa text editing (`Enter` sends, `Shift+Enter` newline, `⌘V` auto-detects `superapp-panel:` paste → pill!).
     - **Compact Bottom Row**: inline **Model Selector** (`Opus 5.5 ▾` / `Sonnet 5.5` / `Haiku 5.5`) + **`+ Context`** button (`⌘P`).

### Panels & Shortcuts
- **`agent.sessions`** (`4u` default):
  - `ListView` of chats sorted by `updated_ms DESC`, showing title, last turn preview, model badge, and status pill (`waiting` in ink / `failed` in vermilion).
  - Filter tags: `@waiting`, `@failed`, `@model:`, plus FTS5 search across chat titles & turn text.
  - Actions: `Open (⏎)`, `New Chat (c)`, `Filter (/)`, `Delete (⌫)` (and batch delete on multi-select), `Settings (⇧S)`.
- **`agent.chat`** (`6u` default — leaves room beside a `5u` Mail/Notes panel!):
  - Actions in Bottom Action Bar (contextual, zero clutter):
    - When idle with text: `Send (⏎)`
    - When streaming/running: `Stop (⌘.)` (Tone::Alert)
    - When waiting on approval: `Allow` (Tone::Strong) + `Refuse (⌘⌫)` (Tone::Alert)
    - When failed/stopped: `Retry (r)`
    - When cut by `max_tokens`: `Continue`
    - Always available: `Add Context (⌘P)`, `Settings`
- **`agent.settings`** (`5u` default):
  - Uses existing `Brick::Form`: Anthropic API Key (masked input, shows whether env fallback is active), Default Model selector, `Save & Verify` action (verifies key with a lightweight `/v1/models` check), `Clear Key` action.
- **Global Shortcut**: **`⇧⌘A`** ("Ask About This Panel") — works from any panel on Desktop; mirrored as **"Ask Agent"** in the Fold 8 panel header menu alongside **"Copy Context"**.
- **Pill Context Inspector Overlay**: reuses and extends [context.rs](file:///Users/andrey.rudenko/code/superapp/crates/desktop/src/overlays/context.rs) (and Android `ContextInspectorSheet`) so clicking any pill shows the exact live or frozen `<panel>` context (structured identity/about/SQL queries/rendered markdown) with **`Go to Panel`** and **`Copy Markdown`** actions!

---

## 8. Testing & Verification Plan

Following [TESTING.md](file:///Users/andrey.rudenko/code/superapp/docs/TESTING.md):
1. **Layer 1 (`superapp-core` + `superapp-storage` unit tests)**:
   - `AppRegistry` duplicate detection, compact prompt index generation, `TableSchemaDoc` ↔ real SQLite `PRAGMA table_info` schema parity enforcement!
   - `superapp-panel:` header round-trip & safe paste parsing (normal text never misclassified).
   - Declarative JSON Schema validator for action inputs.
   - `sql_query` read-only enforcement (blocks `INSERT`/`UPDATE`/`DELETE`/`DROP`/`ATTACH`/`PRAGMA`), 200-row / 64 KiB caps, timeout guard.
   - Lossless `mail.db` → `superapp.db` migration test (verifying accounts, threads, messages, FTS5, drafts, attachments survive 100%).
2. **Layer 2 (`superapp-agents` integration tests with local Mock Anthropic SSE Server)**:
   - Full SSE streaming of `thinking` + `signature` + `text` + `server_tool_use` + `tool_search_tool_result` + `tool_use` + `usage`.
   - Multi-round loop: Claude searches tools via `tool_search_tool_regex`, runs `sql_query`, creates a Mail draft (`AutoRun`), requests `mail.send_draft` (`AskApproval` → pauses → Allow executes / Refuse returns `"Refused by user"` and Claude responds cleanly).
   - Haiku automatic fallback (`actions_describe` → `actions_call`) + mid-chat model switch transcript sanitization.
   - `mail.read_attachment` returning text pagination, resized image block, and native PDF `document` block.
   - Crash recovery sweep (`streaming` → `failed: interrupted`, `waiting_approval` preserved) + Stop mid-stream cleanly settling open `tool_use`.
3. **Layer 3 (GPUI `VisualTestContext` + Android Kotlin strict JVM tests)**:
   - Desktop E2E: `⇧⌘A` from Mail thread opens chat with live pill; `⌘I` + `⌘V` into existing chat creates pill; clicking pill opens Context Inspector with exact frozen snapshot + `Go to Panel`; model selector switch; Allow/Refuse approval card interaction; zero scroll/keystroke leaks while typing in composer.
   - Android: `SuperappContractTest` DTO round-trips + updated golden snapshots + `allWarningsAsErrors = true`.
4. **Layer 4 (`./scripts/verify.sh --full`)**:
   - All 19+ gates passing with zero warnings and zero test-harness leakage into release binaries.

---

## 9. Implementation Milestones

- **M1 — Unified `superapp.db` & Clean App Extension Interface**:
  - Create `crates/storage` + `crates/core/src/registry.rs` (`AppDescriptor`, `TableSchemaDoc`, `ColumnDoc`, `AppActionSpec`, `AppRegistry`).
  - Declarative schema docs for Mail (`crates/mail/src/schema.rs`) + lossless `mail.db` → `superapp.db` migration + schema parity test.
  - Upgrade `SQL Explorer` (`sql.tables`, `sql.query`, `sql.row`) to read real `superapp.db` tables and declarative docs.
- **M2 — `crates/agents` Engine & Anthropic Native Tool Loop**:
  - `agent_*` tables + declarative docs + FTS5 + crash sweep.
  - Anthropic Messages API SSE client (`Opus 5.5`, `Sonnet 5.5`, `Haiku 5.5` with `tool_search_tool_regex` + `output_config.effort` + prompt caching + automatic 4-tool fallback).
  - Read-only `sql.query` & `sql.schema`, Shell actions (`panels.*`, `system.effects_recent`), Mail actions (`mail.archive`..`mail.send_draft`, `mail.read_attachment`).
  - Mock Anthropic SSE integration suite passing end-to-end.
- **M3 — `superapp-core` Chat Panels, Context Pills & Approval State Machine**:
  - `Brick::Conversation` & `Brick::Composer`, `agent.sessions`, `agent.chat`, `agent.settings`.
  - `superapp-panel:` copy/paste detection, `⇧⌘A` launch-with-context, `⌘P` panel picker, live → frozen context snapshot pipeline, pill Context Inspector state, Keychain/Keystore credential effects.
- **M4 — Desktop GPUI UI & E2E Tests**:
  - Render `Conversation`, `Composer`, clickable inspectable context pills, collapsible thinking/tool cards, Allow/Refuse approval cards, model selector, `⇧⌘A` & `⌘V` paste wiring, Help overlay updates, and GPUI `VisualTestContext` tests.
- **M5 — Android Galaxy Fold 8 Parity & Full Verification**:
  - `crates/android-jni` bridge + DTOs + golden snapshots, Jetpack Compose chat/pills/inspector/approvals/settings UI, Android Keystore API key storage, header **"Ask Agent"** / **"Copy Context"** actions, and full `./scripts/verify.sh --full`.
