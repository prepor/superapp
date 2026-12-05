//! Declarative App Extension Interface (`AppDescriptor`, `TableSchemaDoc`, `AppActionSpec`,
//! `AppRegistry`) shared across `superapp-core`, `superapp-storage`, `superapp-mail`,
//! `superapp-agents`, Desktop, and Android.
//!
//! Each domain app registers one static [`AppDescriptor`] describing:
//! - its panel kinds / launcher roots,
//! - its SQLite tables, columns, DDL, join notes, and write policy (single source of truth
//!   verified by automated `PRAGMA table_info` schema-parity tests),
//! - its agent-callable actions (compact 1-line summary for prompt index, full description +
//!   strict JSON Schema loaded on demand via Anthropic `tool_search` or Haiku fallback, and
//!   [`ActionGate`] approval policy).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Declarative documentation for a single SQLite column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnDoc {
    pub name: &'static str,
    pub sql_type: &'static str,
    pub nullable: bool,
    pub description: &'static str,
}

/// Declarative multi-device replication policy for one SQLite table in unified `superapp.db`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncTablePolicy {
    /// Device-local only (Mail provider caches, FTS5 indexes, internal bookkeeping).
    LocalOnly,
    /// Immutable row written once; inserted via `INSERT ... ON CONFLICT(pk) DO NOTHING`.
    /// Deferred unknown columns added in newer schema versions fill via targeted `UPDATE`.
    AppendOnly {
        pk: &'static str,
        columns: &'static [&'static str],
    },
    /// Mutable row; each listed column merges independently by `(hlc, writer_origin)` LWW.
    LwwColumns {
        pk: &'static str,
        columns: &'static [&'static str],
        /// Structural columns required before an initial INSERT can materialize a new row.
        required_for_insert: &'static [&'static str],
        /// Optional soft-delete timestamp column (e.g. `Some("deleted_ms")`).
        soft_delete_col: Option<&'static str>,
    },
}

/// Declarative documentation & DDL for a single SQLite table owned by an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableSchemaDoc {
    pub name: &'static str,
    pub app_id: &'static str,
    /// 1-line summary included in the cached agent system-prompt index.
    pub summary: &'static str,
    /// Detailed domain semantics returned on demand by `sql.schema`.
    pub description: &'static str,
    pub columns: &'static [ColumnDoc],
    /// Canonical `CREATE TABLE` / `CREATE VIRTUAL TABLE` / `CREATE INDEX` DDL.
    pub ddl: &'static str,
    /// Practical querying & join notes for agents.
    pub read_notes: &'static str,
    /// Explains how mutations must happen (e.g. which typed app action to invoke).
    pub write_policy: &'static str,
    /// True for internal bookkeeping tables (`db_rev`, `app_migrations`, `external_body_parts`, internal `sync_*`).
    pub hidden_from_agent: bool,
    /// Declarative multi-device replication policy verified by `verify_schema_parity`.
    pub sync: SyncTablePolicy,
}

/// Approval policy for an agent-callable action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ActionGate {
    /// Executes immediately (read-only queries, layout operations, or reversible mutations).
    AutoRun,
    /// Pauses the agent run on an inline Allow / Refuse card displaying full arguments.
    AskApproval,
}

/// Execution lane for an agent action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionLane {
    /// Executed synchronously against `ShellState` on the UI/core thread.
    CoreShell,
    /// Executed asynchronously on the background worker (`sql.query`, `sql.schema`, attachments).
    BackgroundWorker,
}

/// Declarative contract for one action an app exposes to agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppActionSpec {
    /// Stable canonical dotted name (`mail.archive`, `panels.open`, `sql.query`).
    pub name: &'static str,
    pub app_id: &'static str,
    /// Ultra-concise 1-line summary placed in the cached agent prompt index.
    pub summary: &'static str,
    /// Detailed usage guidance and edge cases (loaded on demand by Anthropic `tool_search` or
    /// `actions.describe`).
    pub description: &'static str,
    /// Strict JSON Schema (`additionalProperties: false`) for input validation and tool wiring.
    pub input_schema_json: &'static str,
    pub gate: ActionGate,
    pub lane: ActionLane,
    /// Distinguishes read vs write for card presentation and auditing.
    pub writes: bool,
    /// True only for core always-loaded tools (`sql.query`, `sql.schema`). All other actions
    /// use `defer_loading: true` on Opus/Sonnet or `actions.describe`/`actions.call` on Haiku.
    pub always_loaded: bool,
}

/// Declarative launcher / panel kind registration for an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelKindSpec {
    pub kind: &'static str,
    pub default_arg: &'static str,
    pub title: &'static str,
    pub kind_label: &'static str,
    pub subtitle: &'static str,
    pub default_width_units: u8,
    pub launcher_visible: bool,
}

/// Self-contained extension descriptor implemented by every domain app.
#[derive(Clone, Copy, Debug)]
pub struct AppDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    /// 2–4 concise sentences explaining this app's domain model to agents.
    pub agent_overview: &'static str,
    pub panel_kinds: &'static [PanelKindSpec],
    pub tables: &'static [TableSchemaDoc],
    pub actions: &'static [AppActionSpec],
}

/// Converts canonical dotted action names (`mail.archive`) to Anthropic-safe wire names
/// (`mail__archive`, matching `^[a-zA-Z0-9_-]{1,128}$`).
pub fn canonical_to_wire_name(canonical: &str) -> String {
    canonical.replace('.', "__")
}

/// Reverses [`canonical_to_wire_name`] back to canonical dotted form (`mail__archive` -> `mail.archive`).
pub fn wire_to_canonical_name(wire: &str) -> String {
    wire.replace("__", ".")
}

/// Central registry collecting all registered [`AppDescriptor`]s with fail-fast collision checks.
#[derive(Debug, Default)]
pub struct AppRegistry {
    apps: Vec<&'static AppDescriptor>,
    app_by_id: HashMap<&'static str, usize>,
    table_by_name: HashMap<&'static str, &'static TableSchemaDoc>,
    action_by_name: HashMap<&'static str, &'static AppActionSpec>,
    action_by_wire: HashMap<String, &'static AppActionSpec>,
}

impl AppRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, desc: &'static AppDescriptor) -> Result<(), String> {
        if desc.id.trim().is_empty() {
            return Err("AppDescriptor.id cannot be empty".into());
        }
        if self.app_by_id.contains_key(desc.id) {
            return Err(format!("duplicate app id registered: '{}'", desc.id));
        }
        for tbl in desc.tables {
            if tbl.app_id != desc.id {
                return Err(format!(
                    "table '{}' declares app_id '{}' inside app '{}'",
                    tbl.name, tbl.app_id, desc.id
                ));
            }
            if let Some(existing) = self.table_by_name.get(tbl.name) {
                return Err(format!(
                    "duplicate table '{}' registered by '{}' and '{}'",
                    tbl.name, existing.app_id, desc.id
                ));
            }
        }
        for act in desc.actions {
            if act.app_id != desc.id {
                return Err(format!(
                    "action '{}' declares app_id '{}' inside app '{}'",
                    act.name, act.app_id, desc.id
                ));
            }
            if let Some(existing) = self.action_by_name.get(act.name) {
                return Err(format!(
                    "duplicate action '{}' registered by '{}' and '{}'",
                    act.name, existing.app_id, desc.id
                ));
            }
            let wire = canonical_to_wire_name(act.name);
            if !is_valid_anthropic_tool_name(&wire) {
                return Err(format!(
                    "action '{}' produced invalid Anthropic wire name '{}'",
                    act.name, wire
                ));
            }
            if let Some(existing) = self.action_by_wire.get(&wire) {
                return Err(format!(
                    "wire name collision '{}' between '{}' and '{}'",
                    wire, existing.name, act.name
                ));
            }
        }

        let idx = self.apps.len();
        self.apps.push(desc);
        self.app_by_id.insert(desc.id, idx);
        for tbl in desc.tables {
            self.table_by_name.insert(tbl.name, tbl);
        }
        for act in desc.actions {
            self.action_by_name.insert(act.name, act);
            self.action_by_wire
                .insert(canonical_to_wire_name(act.name), act);
        }
        Ok(())
    }

    pub fn apps(&self) -> &[&'static AppDescriptor] {
        &self.apps
    }

    pub fn app(&self, id: &str) -> Option<&'static AppDescriptor> {
        self.app_by_id.get(id).map(|&idx| self.apps[idx])
    }

    pub fn all_tables(&self) -> Vec<&'static TableSchemaDoc> {
        let mut out = Vec::new();
        for app in &self.apps {
            out.extend(app.tables.iter());
        }
        out
    }

    pub fn visible_tables(&self) -> Vec<&'static TableSchemaDoc> {
        self.all_tables()
            .into_iter()
            .filter(|t| !t.hidden_from_agent)
            .collect()
    }

    pub fn table(&self, name: &str) -> Option<&'static TableSchemaDoc> {
        self.table_by_name.get(name).copied()
    }

    pub fn actions(&self) -> Vec<&'static AppActionSpec> {
        let mut out = Vec::new();
        for app in &self.apps {
            out.extend(app.actions.iter());
        }
        out
    }

    pub fn action(&self, canonical_name: &str) -> Option<&'static AppActionSpec> {
        self.action_by_name.get(canonical_name).copied()
    }

    pub fn action_by_wire_name(&self, wire_name: &str) -> Option<&'static AppActionSpec> {
        self.action_by_wire
            .get(wire_name)
            .copied()
            .or_else(|| self.action(wire_name))
    }

    pub fn panel_kinds(&self) -> Vec<&'static PanelKindSpec> {
        let mut out = Vec::new();
        for app in &self.apps {
            out.extend(app.panel_kinds.iter());
        }
        out
    }

    /// Compact, cache-stable table index included in the agent system prompt (no full DDL dump).
    pub fn render_prompt_schema_index(&self) -> String {
        let mut out = String::new();
        for app in &self.apps {
            let vis: Vec<_> = app
                .tables
                .iter()
                .filter(|t| !t.hidden_from_agent)
                .collect();
            if vis.is_empty() && app.agent_overview.is_empty() {
                continue;
            }
            out.push_str(&format!("### {} (`{}`)\n", app.display_name, app.id));
            if !app.agent_overview.is_empty() {
                out.push_str(app.agent_overview);
                out.push('\n');
            }
            for tbl in vis {
                out.push_str(&format!("- `{}` — {}\n", tbl.name, tbl.summary));
            }
            out.push('\n');
        }
        out
    }

    /// Compact, cache-stable 1-line-per-action index included in the agent system prompt so
    /// Claude knows every exact action name before invoking `tool_search_tool_regex` (or
    /// `actions.describe` on Haiku fallback).
    pub fn render_prompt_action_index(&self) -> String {
        let mut out = String::new();
        for app in &self.apps {
            let deferred: Vec<_> = app.actions.iter().filter(|a| !a.always_loaded).collect();
            if deferred.is_empty() {
                continue;
            }
            out.push_str(&format!("### {} actions\n", app.display_name));
            for act in deferred {
                let wire = canonical_to_wire_name(act.name);
                let gate_tag = match act.gate {
                    ActionGate::AutoRun => "",
                    ActionGate::AskApproval => " [asks approval]",
                };
                out.push_str(&format!(
                    "- `{}` (tool `{}`){} — {}\n",
                    act.name, wire, gate_tag, act.summary
                ));
            }
            out.push('\n');
        }
        out
    }

    /// Detailed declarative schema documentation returned on demand by `sql.schema`.
    pub fn describe_schema(&self, app_filter: Option<&str>, table_filter: Option<&[String]>) -> String {
        let want_tables: Option<HashSet<String>> = table_filter
            .filter(|t| !t.is_empty())
            .map(|list| list.iter().map(|s| s.to_ascii_lowercase()).collect());
        let app_filter_lc = app_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let mut out = String::new();
        let mut matched = 0usize;

        for app in &self.apps {
            if let Some(ref want_app) = app_filter_lc
                && app.id != want_app
            {
                continue;
            }
            let tables: Vec<_> = app
                .tables
                .iter()
                .filter(|t| {
                    if let Some(ref wt) = want_tables {
                        wt.contains(&t.name.to_ascii_lowercase())
                    } else {
                        !t.hidden_from_agent
                    }
                })
                .collect();
            if tables.is_empty() {
                continue;
            }
            out.push_str(&format!("# App: {} (`{}`)\n{}\n\n", app.display_name, app.id, app.agent_overview));
            for tbl in tables {
                matched += 1;
                out.push_str(&format!("## Table `{}`\n{}\n\n", tbl.name, tbl.description));
                if !tbl.columns.is_empty() {
                    out.push_str("### Columns\n");
                    for col in tbl.columns {
                        let null_s = if col.nullable { "NULL" } else { "NOT NULL" };
                        out.push_str(&format!(
                            "- `{}` ({}, {}): {}\n",
                            col.name, col.sql_type, null_s, col.description
                        ));
                    }
                    out.push('\n');
                }
                if !tbl.read_notes.is_empty() {
                    out.push_str(&format!("**Read notes:** {}\n", tbl.read_notes));
                }
                if !tbl.write_policy.is_empty() {
                    out.push_str(&format!("**Write policy:** {}\n", tbl.write_policy));
                }
                if !tbl.ddl.is_empty() {
                    out.push_str(&format!("\n```sql\n{}\n```\n\n", tbl.ddl.trim()));
                }
            }
        }

        if matched == 0 {
            let available: Vec<&str> = self.visible_tables().iter().map(|t| t.name).collect();
            format!(
                "No matching tables found. Available tables: {}",
                available.join(", ")
            )
        } else {
            out
        }
    }

    /// Detailed action schemas returned by `actions.describe` (Haiku fallback).
    pub fn describe_actions(&self, names: &[String]) -> String {
        let mut out = String::new();
        for raw in names {
            let trimmed = raw.trim();
            if let Some(act) = self.action(trimmed).or_else(|| self.action_by_wire_name(trimmed)) {
                let gate = match act.gate {
                    ActionGate::AutoRun => "auto_run",
                    ActionGate::AskApproval => "asks_approval",
                };
                out.push_str(&format!(
                    "## `{}` (app: `{}`, gate: `{}`)\n{}\n\nInput schema:\n```json\n{}\n```\n\n",
                    act.name, act.app_id, gate, act.description, act.input_schema_json
                ));
            } else {
                out.push_str(&format!("## `{trimmed}`\nUnknown action name.\n\n"));
            }
        }
        if out.is_empty() {
            "No action names specified. Check the action index in your system prompt.".into()
        } else {
            out
        }
    }
}

fn is_valid_anthropic_tool_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Process-wide built-in [`AppRegistry`] for Superapp v2 (Shell, Sync, Mail, Agents, SQL Explorer).
pub fn default_registry() -> &'static AppRegistry {
    static REG: OnceLock<AppRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = AppRegistry::new();
        for desc in [
            &SHELL_APP,
            &SYNC_APP,
            &ACCOUNTS_APP,
            &MAIL_APP,
            &NOTES_APP,
            &CALENDAR_APP,
            &RSS_APP,
            &FILES_APP,
            &AGENTS_APP,
            &SQL_APP,
            &CUSTOM_PANELS_APP,
            &TERMINAL_APP,
        ] {
            reg.register(desc)
                .expect("built-in AppDescriptor registration must never collide");
        }
        reg
    })
}

// =============================================================================
// 1. Shell & Workspace App Descriptor
// =============================================================================

pub static SHELL_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "app_migrations",
        app_id: "shell",
        summary: "Per-app SQLite schema migration versions",
        description: "Internal migration tracking table storing the current schema version per app_id.",
        columns: &[
            ColumnDoc {
                name: "app_id",
                sql_type: "TEXT",
                nullable: false,
                description: "Primary key identifying the app ('mail', 'agents', etc.).",
            },
            ColumnDoc {
                name: "version",
                sql_type: "INTEGER",
                nullable: false,
                description: "Current applied schema migration version.",
            },
            ColumnDoc {
                name: "updated_at_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix timestamp in milliseconds of the last migration.",
            },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS app_migrations (\n    app_id TEXT PRIMARY KEY,\n    version INTEGER NOT NULL,\n    updated_at_ms INTEGER NOT NULL\n);",
        read_notes: "Internal bookkeeping table.",
        write_policy: "Managed automatically by superapp-storage at startup.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "workspace_state",
        app_id: "shell",
        summary: "Device-local saved panel layout, focus, and scroll positions",
        description: "Single-row local workspace session snapshot (loci, panel hierarchies, widths, focus/preview, sidebar state, fullscreen, per-panel UI state, and scroll offsets) restored on app start.",
        columns: &[
            ColumnDoc {
                name: "id",
                sql_type: "INTEGER",
                nullable: false,
                description: "Singleton primary key (always 1).",
            },
            ColumnDoc {
                name: "version",
                sql_type: "INTEGER",
                nullable: false,
                description: "WorkspaceSnapshot schema version.",
            },
            ColumnDoc {
                name: "payload_json",
                sql_type: "TEXT",
                nullable: false,
                description: "Serialized WorkspaceSnapshot JSON.",
            },
            ColumnDoc {
                name: "updated_at_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix timestamp in milliseconds of the last save.",
            },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS workspace_state (\n    id INTEGER PRIMARY KEY CHECK (id = 1),\n    version INTEGER NOT NULL,\n    payload_json TEXT NOT NULL,\n    updated_at_ms INTEGER NOT NULL\n);",
        read_notes: "Device-local workspace layout snapshot; never synced across devices.",
        write_policy: "Managed automatically by superapp-storage on exit and backgrounding.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static SHELL_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "sql.query",
        app_id: "shell",
        summary: "Execute a read-only SQLite query against superapp.db",
        description: "Runs one read-only SQLite SELECT/WITH/EXPLAIN statement against unified superapp.db (PRAGMA query_only = ON, 2s timeout, max 200 rows, max 64 KiB JSON). Always check sql.schema when unsure of column names, enum values, or joins. Use positional `?` parameters via `params` when filtering by user strings.",
        input_schema_json: r#"{"type":"object","properties":{"sql":{"type":"string","description":"Read-only SQL SELECT or WITH query."},"params":{"type":"array","items":{"type":["string","number","boolean","null"]},"description":"Optional positional bind parameters matching `?` placeholders."}},"required":["sql"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: true,
    },
    AppActionSpec {
        name: "sql.schema",
        app_id: "shell",
        summary: "Inspect declarative table/column docs, joins, and DDL for superapp.db",
        description: "Returns detailed declarative documentation (every column's type, nullability, enum values, join notes, write policy, and CREATE TABLE DDL) for the requested app(s) or table(s). Omit both filters to inspect all agent-visible tables.",
        input_schema_json: r#"{"type":"object","properties":{"app":{"type":"string","description":"Optional app id filter (e.g. 'mail', 'agents')."},"tables":{"type":"array","items":{"type":"string"},"description":"Optional list of exact table names (e.g. ['threads', 'messages'])."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: true,
    },
    AppActionSpec {
        name: "panels.list",
        app_id: "shell",
        summary: "List all open panels across every Locus (Main and Sidebar)",
        description: "Returns every open panel across all Loci with panel_id, key (kind + arg), title, zone ('main' or 'sidebar'), locus_index, focused flag, and is_preview flag.",
        input_schema_json: r#"{"type":"object","properties":{},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "panels.context",
        app_id: "shell",
        summary: "Inspect live context (metadata, SQL queries, rows, actions) of an open panel",
        description: "Renders the live context of any open panel identified by `panel_id` or (`kind` + `arg`), including its backing SQL query previews and available actions, without requiring the user to copy/paste it.",
        input_schema_json: r#"{"type":"object","properties":{"panel_id":{"type":"integer","description":"Numeric PanelId from panels.list."},"kind":{"type":"string","description":"Panel kind if looking up by key (e.g. 'mail.thread')."},"arg":{"type":"string","description":"Panel argument paired with kind."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "panels.open",
        app_id: "shell",
        summary: "Open any panel as child, preview, sidebar panel, or new Locus",
        description: "Opens a panel identified by `kind` and `arg` (e.g. kind='mail.thread', arg='<thread_id>'; kind='mail.inbox', arg='inbox'|'archive'|'sent'|'drafts'|'spam'|'trash'; kind='mail.draft', arg='draft:<id>'; kind='sql.query', arg='threads'; kind='system.effects', arg='all'). `placement` defaults to 'child' (beside the current chat without replacing it).",
        input_schema_json: r#"{"type":"object","properties":{"kind":{"type":"string","description":"Panel kind (e.g. 'mail.thread', 'mail.inbox', 'mail.draft', 'sql.tables', 'sql.query', 'system.effects')."},"arg":{"type":"string","description":"Panel argument (e.g. thread_id, folder name, table name). Defaults to empty string."},"placement":{"type":"string","enum":["child","preview","sidebar","new_locus"],"description":"Where to place the panel. Defaults to 'child'."},"focus":{"type":"boolean","description":"Whether to move keyboard focus to the opened panel (defaults to false so the chat stays focused)."}},"required":["kind"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "panels.close",
        app_id: "shell",
        summary: "Close an open panel (and its downstream child chain)",
        description: "Closes the panel identified by `panel_id` via ShellState::close_panel. Refuses to close the currently active agent chat panel itself.",
        input_schema_json: r#"{"type":"object","properties":{"panel_id":{"type":"integer","description":"Numeric PanelId from panels.list."}},"required":["panel_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "panels.focus",
        app_id: "shell",
        summary: "Focus an already-open panel (switching Locus or opening Sidebar if needed)",
        description: "Switches active Locus / opens Sidebar as necessary and focuses the specified `panel_id`.",
        input_schema_json: r#"{"type":"object","properties":{"panel_id":{"type":"integer","description":"Numeric PanelId from panels.list."}},"required":["panel_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "panels.move_to_sidebar",
        app_id: "shell",
        summary: "Move an existing panel (+ its children) into the current Locus's right Sidebar",
        description: "Relocates the panel identified by `panel_id` (carrying its downstream children and severing its parent link) into the active Locus's right 1/3 Sidebar.",
        input_schema_json: r#"{"type":"object","properties":{"panel_id":{"type":"integer","description":"Numeric PanelId from panels.list."},"open_sidebar":{"type":"boolean","description":"Whether to ensure the Sidebar is visibly open (defaults to true)."}},"required":["panel_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "system.effects_recent",
        app_id: "shell",
        summary: "Inspect recent isolated side effects (syncs, sends, failures)",
        description: "Returns recent EffectLog entries (id, kind, status, summary, detail, error) so you can diagnose failed syncs, sends, or actions.",
        input_schema_json: r#"{"type":"object","properties":{"limit":{"type":"integer","description":"Maximum entries to return (1..=100, default 20)."},"failed_only":{"type":"boolean","description":"If true, return only failed effects."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: false,
        always_loaded: false,
    },
];

pub static SHELL_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "system.effects",
        default_arg: "all",
        title: "Effects",
        kind_label: "System",
        subtitle: "Isolated side-effect log · @mail @note @files @clipboard @failed",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "system.history",
        default_arg: "all",
        title: "Navigation History",
        kind_label: "System",
        subtitle: "Timeline of opened, closed, and focused panels · @current @past @locus:",
        default_width_units: 5,
        launcher_visible: true,
    },
];

pub static SHELL_APP: AppDescriptor = AppDescriptor {
    id: "shell",
    display_name: "Superapp Shell",
    agent_overview: "Workspace primitives: Loci (Main linear panel chain + right 1/3 Sidebar), Panel Context introspection, SQLite read engine, and isolated EffectLog.",
    panel_kinds: SHELL_PANELS,
    tables: SHELL_TABLES,
    actions: SHELL_ACTIONS,
};

// =============================================================================
// 1b. Shared Accounts App Descriptor (Mail + Calendar Identity & OAuth Scopes)
// =============================================================================

pub static ACCOUNTS_TABLES: &[TableSchemaDoc] = &[TableSchemaDoc {
    name: "accounts",
    app_id: "accounts",
    summary: "Shared Google (Mail + Calendar) and Fastmail (JMAP) connections with service flags",
    description: "One row per connected provider identity shared across Mail and Calendar. Credentials/tokens live strictly in OS Keychain/Keystore (secrets.vault) and never appear in SQL.",
    columns: &[
        ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key, e.g. 'fm:user@example.com' or 'gm:user@gmail.com'." },
        ColumnDoc { name: "provider", sql_type: "TEXT", nullable: false, description: "'fastmail' or 'gmail'." },
        ColumnDoc { name: "email", sql_type: "TEXT", nullable: false, description: "Primary account email address." },
        ColumnDoc { name: "display_name", sql_type: "TEXT", nullable: false, description: "User-visible account display name." },
        ColumnDoc { name: "api_url", sql_type: "TEXT", nullable: false, description: "JMAP API endpoint URL (Fastmail) or override URL." },
        ColumnDoc { name: "upload_url", sql_type: "TEXT", nullable: false, description: "JMAP blob upload URL template." },
        ColumnDoc { name: "download_url", sql_type: "TEXT", nullable: false, description: "JMAP blob download URL template." },
        ColumnDoc { name: "remote_account_id", sql_type: "TEXT", nullable: false, description: "Provider-native account identifier." },
        ColumnDoc { name: "sync_cursor", sql_type: "TEXT", nullable: false, description: "Incremental mail delta sync cursor (JMAP state or Gmail historyId)." },
        ColumnDoc { name: "folder_map_json", sql_type: "TEXT", nullable: false, description: "JSON map of logical mail folder role to provider mailbox/label ID." },
        ColumnDoc { name: "last_synced_at", sql_type: "INTEGER", nullable: false, description: "Unix timestamp in ms of last completed mail sync." },
        ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Most recent mail sync error sentence, or NULL if healthy." },
        ColumnDoc { name: "backfill_cursor", sql_type: "TEXT", nullable: false, description: "Mail history backfill pagination cursor." },
        ColumnDoc { name: "backfill_done", sql_type: "INTEGER", nullable: false, description: "1 when full mail backfill finished, 0 while still backfilling." },
        ColumnDoc { name: "remote_total", sql_type: "INTEGER", nullable: false, description: "Provider-reported total mail message/thread estimate." },
        ColumnDoc { name: "resync_gen", sql_type: "INTEGER", nullable: false, description: "Monotonic full-resync generation counter." },
        ColumnDoc { name: "resync_active", sql_type: "INTEGER", nullable: false, description: "1 while a full mail resync sweep is in progress." },
        ColumnDoc { name: "google_sub", sql_type: "TEXT", nullable: false, description: "Verified immutable Google OpenID subject ('sub') used to prevent identity overwrites on reconnect." },
        ColumnDoc { name: "granted_scopes", sql_type: "TEXT", nullable: false, description: "Space-separated Google OAuth scopes actually granted during consent." },
        ColumnDoc { name: "mail_enabled", sql_type: "INTEGER", nullable: false, description: "1 if Mail service is enabled on this connection, 0 if disabled." },
        ColumnDoc { name: "calendar_enabled", sql_type: "INTEGER", nullable: false, description: "1 if Google Calendar service is enabled on this connection, 0 if disabled." },
        ColumnDoc { name: "calendar_last_error", sql_type: "TEXT", nullable: true, description: "Most recent Calendar sync error on this connection, or NULL if healthy." },
    ],
    ddl: "CREATE TABLE IF NOT EXISTS accounts (id TEXT PRIMARY KEY, provider TEXT NOT NULL, email TEXT NOT NULL, display_name TEXT NOT NULL DEFAULT '', api_url TEXT NOT NULL DEFAULT '', upload_url TEXT NOT NULL DEFAULT '', download_url TEXT NOT NULL DEFAULT '', remote_account_id TEXT NOT NULL DEFAULT '', sync_cursor TEXT NOT NULL DEFAULT '', folder_map_json TEXT NOT NULL DEFAULT '{}', last_synced_at INTEGER NOT NULL DEFAULT 0, last_error TEXT, backfill_cursor TEXT NOT NULL DEFAULT '', backfill_done INTEGER NOT NULL DEFAULT 0, remote_total INTEGER NOT NULL DEFAULT 0, resync_gen INTEGER NOT NULL DEFAULT 0, resync_active INTEGER NOT NULL DEFAULT 0, google_sub TEXT NOT NULL DEFAULT '', granted_scopes TEXT NOT NULL DEFAULT '', mail_enabled INTEGER NOT NULL DEFAULT 1, calendar_enabled INTEGER NOT NULL DEFAULT 0, calendar_last_error TEXT);",
    read_notes: "Query public account metadata (id, email, provider, mail_enabled, calendar_enabled, granted_scopes) to select the right connection for Mail or Calendar.",
    write_policy: "Read-only via SQL. Manage connections and OAuth consent through the shared Accounts panels (`accounts.list`, `accounts.detail`, `accounts.setup`).",
    hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
}];

pub static ACCOUNTS_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "accounts.list",
        default_arg: "all",
        title: "Accounts",
        kind_label: "Accounts",
        subtitle: "Shared Google (Mail & Calendar) and Fastmail connections",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "accounts.detail",
        default_arg: "",
        title: "Account",
        kind_label: "Accounts",
        subtitle: "Per-service toggles, OAuth scopes, reconnect, disconnect",
        default_width_units: 5,
        launcher_visible: false,
    },
    PanelKindSpec {
        kind: "accounts.setup",
        default_arg: "google",
        title: "Connect Account",
        kind_label: "Accounts",
        subtitle: "Connect Google (Mail + Calendar PKCE) or Fastmail (JMAP)",
        default_width_units: 5,
        launcher_visible: false,
    },
];

pub static ACCOUNTS_APP: AppDescriptor = AppDescriptor {
    id: "accounts",
    display_name: "Accounts",
    agent_overview: "Shared provider connections for Mail and Google Calendar. `mail_enabled` / `calendar_enabled` are independent from `granted_scopes`; credentials stay strictly outside SQLite.",
    panel_kinds: ACCOUNTS_PANELS,
    tables: ACCOUNTS_TABLES,
    actions: &[],
};

// =============================================================================
// 2. Mail App Descriptor (Declarative Schema + Typed Actions)
// =============================================================================

pub static MAIL_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "aliases",
        app_id: "mail",
        summary: "Send-as identities/aliases belonging to each mail account",
        description: "One row per allowed From identity/alias synced from Fastmail JMAP Identities or Gmail SendAs.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key for the alias." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "FK -> accounts.id." },
            ColumnDoc { name: "remote_id", sql_type: "TEXT", nullable: false, description: "Provider identity ID." },
            ColumnDoc { name: "email", sql_type: "TEXT", nullable: false, description: "Alias email address." },
            ColumnDoc { name: "display_name", sql_type: "TEXT", nullable: false, description: "Alias display name." },
            ColumnDoc { name: "is_default", sql_type: "INTEGER", nullable: false, description: "1 if default send-as identity for this account." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS aliases (id TEXT PRIMARY KEY, account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, remote_id TEXT NOT NULL DEFAULT '', email TEXT NOT NULL, display_name TEXT NOT NULL DEFAULT '', is_default INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Use to see which From addresses exist for the user.",
        write_policy: "Synced automatically from mail providers.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "threads",
        app_id: "mail",
        summary: "Email conversations grouped by thread with canonical subject, sender, folder, and unread flag",
        description: "One row per email conversation. Canonical subject and Inbox correspondent exclude unsent drafts so drafts never corrupt thread listings.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (e.g. 'fm:user@dom:t:T123'). Pass this as thread_id to mail.* actions and panels.open('mail.thread', id)." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "FK -> accounts.id." },
            ColumnDoc { name: "remote_thread_id", sql_type: "TEXT", nullable: false, description: "Provider-native thread ID." },
            ColumnDoc { name: "folder", sql_type: "TEXT", nullable: false, description: "Logical folder: 'inbox' | 'archive' | 'sent' | 'drafts' | 'spam' | 'trash'." },
            ColumnDoc { name: "subject", sql_type: "TEXT", nullable: false, description: "Canonical thread subject (without reply/draft mutation)." },
            ColumnDoc { name: "snippet", sql_type: "TEXT", nullable: false, description: "Cleaned preview text snippet from the latest non-draft message." },
            ColumnDoc { name: "from_name", sql_type: "TEXT", nullable: false, description: "Correspondent display name." },
            ColumnDoc { name: "from_email", sql_type: "TEXT", nullable: false, description: "Correspondent email address." },
            ColumnDoc { name: "last_message_at", sql_type: "INTEGER", nullable: false, description: "Unix timestamp in milliseconds of the latest non-draft message." },
            ColumnDoc { name: "unread", sql_type: "INTEGER", nullable: false, description: "1 if thread has any unread non-draft message, else 0." },
            ColumnDoc { name: "starred", sql_type: "INTEGER", nullable: false, description: "Legacy flag (0/1)." },
            ColumnDoc { name: "has_attachments", sql_type: "INTEGER", nullable: false, description: "1 if any non-draft message has non-inline attachments." },
            ColumnDoc { name: "has_draft", sql_type: "INTEGER", nullable: false, description: "1 if an unsent draft exists on this thread." },
            ColumnDoc { name: "synced_gen", sql_type: "INTEGER", nullable: false, description: "Internal resync generation marker." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, remote_thread_id TEXT NOT NULL, folder TEXT NOT NULL DEFAULT 'inbox', subject TEXT NOT NULL DEFAULT '', snippet TEXT NOT NULL DEFAULT '', from_name TEXT NOT NULL DEFAULT '', from_email TEXT NOT NULL DEFAULT '', last_message_at INTEGER NOT NULL DEFAULT 0, unread INTEGER NOT NULL DEFAULT 0, starred INTEGER NOT NULL DEFAULT 0, has_attachments INTEGER NOT NULL DEFAULT 0, has_draft INTEGER NOT NULL DEFAULT 0, synced_gen INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Order by `last_message_at DESC`. Convert Unix ms via `datetime(last_message_at/1000, 'unixepoch', 'localtime')`. Join `messages` on `messages.thread_id = threads.id` to read full email bodies.",
        write_policy: "Never mutate directly; use `mail.archive`, `mail.move_to_inbox`, `mail.trash`, `mail.spam`, `mail.set_read`, or `mail.permanent_delete`.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "messages",
        app_id: "mail",
        summary: "Individual emails inside threads (sender, recipients, date_ms, is_draft, plain body)",
        description: "One row per email message inside a thread. Always read `body_plain` before summarizing or answering about an email's contents.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (e.g. 'fm:user@dom:m:M123'). Pass to mail.create_draft(reply_to_message_id) or mail.read_attachment." },
            ColumnDoc { name: "thread_id", sql_type: "TEXT", nullable: false, description: "FK -> threads.id." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "FK -> accounts.id." },
            ColumnDoc { name: "remote_message_id", sql_type: "TEXT", nullable: false, description: "Provider-native message ID." },
            ColumnDoc { name: "rfc_message_id", sql_type: "TEXT", nullable: true, description: "RFC 5322 Message-ID header." },
            ColumnDoc { name: "in_reply_to", sql_type: "TEXT", nullable: true, description: "RFC 5322 In-Reply-To header." },
            ColumnDoc { name: "references_hdr", sql_type: "TEXT", nullable: true, description: "RFC 5322 References header." },
            ColumnDoc { name: "from_name", sql_type: "TEXT", nullable: false, description: "Sender display name." },
            ColumnDoc { name: "from_email", sql_type: "TEXT", nullable: false, description: "Sender email address." },
            ColumnDoc { name: "reply_to", sql_type: "TEXT", nullable: true, description: "Optional Reply-To header address." },
            ColumnDoc { name: "to_json", sql_type: "TEXT", nullable: false, description: "JSON array of To recipient strings." },
            ColumnDoc { name: "cc_json", sql_type: "TEXT", nullable: false, description: "JSON array of Cc recipient strings." },
            ColumnDoc { name: "date_ms", sql_type: "INTEGER", nullable: false, description: "Message timestamp in Unix milliseconds." },
            ColumnDoc { name: "is_unread", sql_type: "INTEGER", nullable: false, description: "1 if unread, 0 if read." },
            ColumnDoc { name: "is_starred", sql_type: "INTEGER", nullable: false, description: "Legacy flag (0/1)." },
            ColumnDoc { name: "is_draft", sql_type: "INTEGER", nullable: false, description: "1 if this message is an unsent server draft, 0 if real received/sent mail." },
            ColumnDoc { name: "folder", sql_type: "TEXT", nullable: false, description: "Per-message logical folder." },
            ColumnDoc { name: "subject", sql_type: "TEXT", nullable: false, description: "Message-level Subject header." },
            ColumnDoc { name: "body_plain", sql_type: "TEXT", nullable: false, description: "Readable plain-text body of the email (prefer selecting this, NOT body_html_raw/reader_doc_json)." },
            ColumnDoc { name: "body_html_raw", sql_type: "TEXT", nullable: true, description: "Raw HTML source (large; avoid selecting unless specifically needed)." },
            ColumnDoc { name: "reader_doc_json", sql_type: "TEXT", nullable: true, description: "Cached internal RichDoc JSON (avoid selecting)." },
            ColumnDoc { name: "original_doc_json", sql_type: "TEXT", nullable: true, description: "Cached internal RichDoc JSON (avoid selecting)." },
            ColumnDoc { name: "doc_version", sql_type: "INTEGER", nullable: false, description: "Internal HTML parser version." },
            ColumnDoc { name: "list_unsubscribe", sql_type: "TEXT", nullable: true, description: "RFC 2369 List-Unsubscribe header if present." },
            ColumnDoc { name: "list_unsubscribe_post", sql_type: "TEXT", nullable: true, description: "RFC 8058 List-Unsubscribe-Post header if present." },
            ColumnDoc { name: "synced_gen", sql_type: "INTEGER", nullable: false, description: "Internal resync generation marker." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS messages (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE, account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, remote_message_id TEXT NOT NULL, rfc_message_id TEXT, in_reply_to TEXT, references_hdr TEXT, from_name TEXT NOT NULL DEFAULT '', from_email TEXT NOT NULL DEFAULT '', reply_to TEXT, to_json TEXT NOT NULL DEFAULT '[]', cc_json TEXT NOT NULL DEFAULT '[]', date_ms INTEGER NOT NULL DEFAULT 0, is_unread INTEGER NOT NULL DEFAULT 0, is_starred INTEGER NOT NULL DEFAULT 0, is_draft INTEGER NOT NULL DEFAULT 0, folder TEXT NOT NULL DEFAULT '', subject TEXT NOT NULL DEFAULT '', body_plain TEXT NOT NULL DEFAULT '', body_html_raw TEXT, reader_doc_json TEXT, original_doc_json TEXT, doc_version INTEGER NOT NULL DEFAULT 0, list_unsubscribe TEXT, list_unsubscribe_post TEXT, synced_gen INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Select specific columns (`id, thread_id, from_name, from_email, to_json, date_ms, is_draft, subject, body_plain`) — never `SELECT *` because `body_html_raw`/`original_doc_json` are huge. Use `messages_fts` for keyword search.",
        write_policy: "Read-only via SQL; use `mail.*` actions for mutations.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "messages_fts",
        app_id: "mail",
        summary: "FTS5 full-text search index over email subjects, senders, recipients, and plain bodies",
        description: "SQLite FTS5 virtual table for fast keyword search across all emails.",
        columns: &[
            ColumnDoc { name: "message_id", sql_type: "TEXT", nullable: true, description: "UNINDEXED FK -> messages.id." },
            ColumnDoc { name: "thread_id", sql_type: "TEXT", nullable: true, description: "UNINDEXED FK -> threads.id." },
            ColumnDoc { name: "subject", sql_type: "TEXT", nullable: true, description: "Indexed subject text." },
            ColumnDoc { name: "from_name", sql_type: "TEXT", nullable: true, description: "Indexed sender name." },
            ColumnDoc { name: "from_email", sql_type: "TEXT", nullable: true, description: "Indexed sender email." },
            ColumnDoc { name: "to_text", sql_type: "TEXT", nullable: true, description: "Indexed recipient addresses." },
            ColumnDoc { name: "body_plain", sql_type: "TEXT", nullable: true, description: "Indexed plain-text body." },
        ],
        ddl: "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(message_id UNINDEXED, thread_id UNINDEXED, subject, from_name, from_email, to_text, body_plain);",
        read_notes: "Example: `SELECT t.id, t.subject, t.from_name, t.folder, t.last_message_at FROM messages_fts f JOIN threads t ON t.id = f.thread_id WHERE messages_fts MATCH ? ORDER BY t.last_message_at DESC LIMIT 20`.",
        write_policy: "Maintained automatically on message ingest.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "attachments",
        app_id: "mail",
        summary: "Email attachment metadata (filename, mime_type, size_bytes, local_path)",
        description: "One row per attachment or inline CID part on a message. File bytes are NOT stored in SQLite; call `mail.read_attachment(message_id, attachment_id)` to read PDFs, images, or text files.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (`attachment_id` passed to `mail.read_attachment`)." },
            ColumnDoc { name: "message_id", sql_type: "TEXT", nullable: false, description: "FK -> messages.id." },
            ColumnDoc { name: "part_id", sql_type: "TEXT", nullable: false, description: "Provider blobId or MIME part identifier." },
            ColumnDoc { name: "content_id", sql_type: "TEXT", nullable: true, description: "Content-ID for inline `cid:` images, NULL for regular file attachments." },
            ColumnDoc { name: "filename", sql_type: "TEXT", nullable: false, description: "Original attachment filename." },
            ColumnDoc { name: "mime_type", sql_type: "TEXT", nullable: false, description: "MIME type (e.g. 'application/pdf', 'image/png', 'text/csv')." },
            ColumnDoc { name: "size_bytes", sql_type: "INTEGER", nullable: false, description: "Attachment size in bytes." },
            ColumnDoc { name: "is_inline", sql_type: "INTEGER", nullable: false, description: "1 for inline embedded image, 0 for downloadable file attachment." },
            ColumnDoc { name: "local_path", sql_type: "TEXT", nullable: true, description: "Local disk path if already downloaded to cache, else NULL." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS attachments (id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE, part_id TEXT NOT NULL DEFAULT '', content_id TEXT, filename TEXT NOT NULL DEFAULT '', mime_type TEXT NOT NULL DEFAULT 'application/octet-stream', size_bytes INTEGER NOT NULL DEFAULT 0, is_inline INTEGER NOT NULL DEFAULT 0, local_path TEXT);",
        read_notes: "Filter `is_inline = 0` for user-visible file attachments. Join `messages.id = attachments.message_id`. Call `mail.read_attachment` to read file contents.",
        write_policy: "Managed automatically by mail sync and attachment download.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "drafts",
        app_id: "mail",
        summary: "Local & server-synced unsent email drafts (including reply/forward metadata)",
        description: "One row per unsent email draft or queued send.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (`draft_id` passed to `mail.update_draft`, `mail.discard_draft`, `mail.send_draft`)." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Owning account id." },
            ColumnDoc { name: "alias_id", sql_type: "TEXT", nullable: false, description: "Selected send-as alias id." },
            ColumnDoc { name: "from_address", sql_type: "TEXT", nullable: false, description: "From email address." },
            ColumnDoc { name: "from_name", sql_type: "TEXT", nullable: false, description: "From display name." },
            ColumnDoc { name: "remote_draft_id", sql_type: "TEXT", nullable: true, description: "Server draft ID once synced." },
            ColumnDoc { name: "remote_thread_id", sql_type: "TEXT", nullable: true, description: "Provider thread ID if replying." },
            ColumnDoc { name: "thread_id", sql_type: "TEXT", nullable: true, description: "Local threads.id if replying to a thread." },
            ColumnDoc { name: "in_reply_to", sql_type: "TEXT", nullable: true, description: "RFC 5322 In-Reply-To header." },
            ColumnDoc { name: "references_hdr", sql_type: "TEXT", nullable: true, description: "RFC 5322 References header." },
            ColumnDoc { name: "to_addrs", sql_type: "TEXT", nullable: false, description: "Comma-separated To recipients." },
            ColumnDoc { name: "cc_addrs", sql_type: "TEXT", nullable: false, description: "Comma-separated Cc recipients." },
            ColumnDoc { name: "subject", sql_type: "TEXT", nullable: false, description: "Draft subject line." },
            ColumnDoc { name: "body_plain", sql_type: "TEXT", nullable: false, description: "User-written draft body text." },
            ColumnDoc { name: "quoted_json", sql_type: "TEXT", nullable: false, description: "Serialized rich quote metadata (avoid selecting unless needed)." },
            ColumnDoc { name: "include_quoted", sql_type: "INTEGER", nullable: false, description: "1 to include quoted original message on send." },
            ColumnDoc { name: "attachments_json", sql_type: "TEXT", nullable: false, description: "JSON array of attached files." },
            ColumnDoc { name: "lifecycle", sql_type: "TEXT", nullable: false, description: "JSON lifecycle enum: 'Editing' | 'SyncingDraft' | 'SavedServer' | 'QueuedSend' | 'Sending' | 'Sent' | 'Failed'." },
            ColumnDoc { name: "send_after_ms", sql_type: "INTEGER", nullable: true, description: "Scheduled Unix ms for 10s undo-send window." },
            ColumnDoc { name: "updated_at", sql_type: "INTEGER", nullable: false, description: "Last edit timestamp in Unix ms." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Most recent save/send error if Failed." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS drafts (id TEXT PRIMARY KEY, account_id TEXT NOT NULL, alias_id TEXT NOT NULL DEFAULT '', from_address TEXT NOT NULL DEFAULT '', from_name TEXT NOT NULL DEFAULT '', remote_draft_id TEXT, remote_thread_id TEXT, thread_id TEXT, in_reply_to TEXT, references_hdr TEXT, to_addrs TEXT NOT NULL DEFAULT '', cc_addrs TEXT NOT NULL DEFAULT '', subject TEXT NOT NULL DEFAULT '', body_plain TEXT NOT NULL DEFAULT '', quoted_json TEXT NOT NULL DEFAULT '{}', include_quoted INTEGER NOT NULL DEFAULT 1, attachments_json TEXT NOT NULL DEFAULT '[]', lifecycle TEXT NOT NULL DEFAULT 'editing', send_after_ms INTEGER, updated_at INTEGER NOT NULL DEFAULT 0, last_error TEXT);",
        read_notes: "Query to inspect existing drafts before updating or sending.",
        write_policy: "Never mutate directly; use `mail.create_draft`, `mail.update_draft`, `mail.discard_draft`, or `mail.send_draft`.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "pending_ops",
        app_id: "mail",
        summary: "Queued offline/retrying mail mutations waiting for server sync",
        description: "Persistent retry queue for mail actions (moves, flag updates, deletes) awaiting server acknowledgement.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Primary key." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Target account id." },
            ColumnDoc { name: "op_type", sql_type: "TEXT", nullable: false, description: "Operation kind (e.g. 'move_folder', 'set_flags')." },
            ColumnDoc { name: "payload_json", sql_type: "TEXT", nullable: false, description: "Serialized operation payload." },
            ColumnDoc { name: "effect_id", sql_type: "INTEGER", nullable: true, description: "Originating EffectLog id." },
            ColumnDoc { name: "created_at", sql_type: "INTEGER", nullable: false, description: "Creation Unix ms." },
            ColumnDoc { name: "attempts", sql_type: "INTEGER", nullable: false, description: "Number of delivery attempts so far." },
            ColumnDoc { name: "next_retry_at", sql_type: "INTEGER", nullable: false, description: "Next backoff retry Unix ms." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Last failure reason." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS pending_ops (id INTEGER PRIMARY KEY AUTOINCREMENT, account_id TEXT NOT NULL, op_type TEXT NOT NULL, payload_json TEXT NOT NULL, effect_id INTEGER, created_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_retry_at INTEGER NOT NULL DEFAULT 0, last_error TEXT);",
        read_notes: "Useful for diagnosing stuck/retrying mail operations.",
        write_policy: "Managed automatically by MailEngine.",
        hidden_from_agent: false,
    sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "images",
        app_id: "mail",
        summary: "Disk cache metadata for fetched remote email images",
        description: "Internal remote image download cache metadata.",
        columns: &[
            ColumnDoc { name: "url_hash", sql_type: "TEXT", nullable: false, description: "SHA-256 hash of remote URL." },
            ColumnDoc { name: "url", sql_type: "TEXT", nullable: false, description: "Original HTTPS image URL." },
            ColumnDoc { name: "local_path", sql_type: "TEXT", nullable: true, description: "Cached local file path." },
            ColumnDoc { name: "width", sql_type: "INTEGER", nullable: false, description: "Decoded pixel width." },
            ColumnDoc { name: "height", sql_type: "INTEGER", nullable: false, description: "Decoded pixel height." },
            ColumnDoc { name: "size_bytes", sql_type: "INTEGER", nullable: false, description: "Cached file size in bytes." },
            ColumnDoc { name: "status", sql_type: "TEXT", nullable: false, description: "'pending' | 'ready' | 'failed' | 'blocked'." },
            ColumnDoc { name: "last_accessed_at", sql_type: "INTEGER", nullable: false, description: "LRU access timestamp in Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS images (url_hash TEXT PRIMARY KEY, url TEXT NOT NULL, local_path TEXT, width INTEGER NOT NULL DEFAULT 0, height INTEGER NOT NULL DEFAULT 0, size_bytes INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'pending', last_accessed_at INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal image proxy cache.",
        write_policy: "Managed automatically by MailEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "external_body_parts",
        app_id: "mail",
        summary: "Internal tracker for deferred external MIME body parts",
        description: "Internal MailEngine table tracking large external text/HTML body parts awaiting fetch.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key." },
            ColumnDoc { name: "message_id", sql_type: "TEXT", nullable: false, description: "FK -> messages.id." },
            ColumnDoc { name: "part_id", sql_type: "TEXT", nullable: false, description: "MIME part id." },
            ColumnDoc { name: "attachment_id", sql_type: "TEXT", nullable: false, description: "Provider blob/attachment id." },
            ColumnDoc { name: "mime_type", sql_type: "TEXT", nullable: false, description: "MIME type." },
            ColumnDoc { name: "content_type", sql_type: "TEXT", nullable: false, description: "Raw Content-Type header." },
            ColumnDoc { name: "size_bytes", sql_type: "INTEGER", nullable: false, description: "Part size in bytes." },
            ColumnDoc { name: "resolved", sql_type: "INTEGER", nullable: false, description: "1 once downloaded." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS external_body_parts (id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE, part_id TEXT NOT NULL DEFAULT '', attachment_id TEXT NOT NULL, mime_type TEXT NOT NULL, content_type TEXT NOT NULL DEFAULT '', size_bytes INTEGER NOT NULL DEFAULT 0, resolved INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal MailEngine bookkeeping.",
        write_policy: "Managed automatically by MailEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "db_rev",
        app_id: "mail",
        summary: "Internal monotonic write sequence for WAL hydration freshness",
        description: "Single-row sequence table incremented by SQLite triggers on every mail write.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Always 1." },
            ColumnDoc { name: "seq", sql_type: "INTEGER", nullable: false, description: "Monotonic write counter." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS db_rev (id INTEGER PRIMARY KEY CHECK (id = 1), seq INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal snapshot sequence.",
        write_policy: "Maintained automatically via SQLite triggers.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static MAIL_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "mail.archive",
        app_id: "mail",
        summary: "Move one or more email threads to Archive",
        description: "Moves the specified `thread_ids` (from `threads.id`) to Archive locally and syncs to Fastmail/Gmail.",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values to archive."}},"required":["thread_ids"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.move_to_inbox",
        app_id: "mail",
        summary: "Move one or more email threads back to Inbox",
        description: "Moves the specified `thread_ids` (from `threads.id`) into Inbox locally and syncs to Fastmail/Gmail.",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values to move to Inbox."}},"required":["thread_ids"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.trash",
        app_id: "mail",
        summary: "Move one or more email threads to Trash (reversible)",
        description: "Moves the specified `thread_ids` to Trash locally and on the server. Reversible via mail.move_to_inbox.",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values to move to Trash."}},"required":["thread_ids"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.spam",
        app_id: "mail",
        summary: "Mark one or more email threads as Spam",
        description: "Moves the specified `thread_ids` to Spam locally and on the server.",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values to mark as Spam."}},"required":["thread_ids"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.set_read",
        app_id: "mail",
        summary: "Mark one or more email threads read or unread",
        description: "Sets the unread flag on the specified `thread_ids` (`unread: false` marks read, `unread: true` marks unread).",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values."},"unread":{"type":"boolean","description":"true = mark unread, false = mark read."}},"required":["thread_ids","unread"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.create_draft",
        app_id: "mail",
        summary: "Create a new email draft (or reply/forward draft) and open it for review",
        description: "Creates an unsent email draft (fresh compose, reply/reply-all via `reply_to_message_id`, or forward via `forward_message_id`), saves it to server Drafts, and opens the `mail.draft` panel beside the chat by default so the user can review it before sending. Always create a draft first — never send unseen text.",
        input_schema_json: r#"{"type":"object","properties":{"account_id":{"type":"string","description":"Optional accounts.id (defaults to first account, or the replied message's account)."},"to":{"type":"string","description":"Comma-separated To email addresses (auto-filled when replying)."},"cc":{"type":"string","description":"Optional comma-separated Cc email addresses."},"subject":{"type":"string","description":"Subject line (auto-filled when replying/forwarding)."},"body":{"type":"string","description":"Plain-text body of the draft."},"reply_to_message_id":{"type":"string","description":"Optional messages.id to reply to (preserves threading headers & original HTML quote)."},"reply_all":{"type":"boolean","description":"When replying, include all To/Cc recipients."},"forward_message_id":{"type":"string","description":"Optional messages.id to forward (preserves original HTML & attachments)."},"open_panel":{"type":"boolean","description":"Whether to open the draft panel beside the chat (defaults to true)."}},"required":["body"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.update_draft",
        app_id: "mail",
        summary: "Edit an existing unsent draft's recipients, subject, or body",
        description: "Updates an unsent draft identified by `draft_id` (from `drafts.id`) and refreshes any open `mail.draft` panel. Refuses if the draft is already queued or sent.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string","description":"Existing drafts.id to update."},"to":{"type":"string","description":"Updated To recipients."},"cc":{"type":"string","description":"Updated Cc recipients."},"subject":{"type":"string","description":"Updated Subject line."},"body":{"type":"string","description":"Updated plain-text body."}},"required":["draft_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.discard_draft",
        app_id: "mail",
        summary: "Discard an unsent email draft locally and on the server",
        description: "Deletes the specified unsent `draft_id` locally and on Fastmail/Gmail, and closes any open draft panel editing it.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string","description":"Existing drafts.id to discard."}},"required":["draft_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.read_attachment",
        app_id: "mail",
        summary: "Read a mail attachment (PDF, image, or text file) on demand",
        description: "Downloads (if not already cached) and reads a mail attachment identified by `message_id` and `attachment_id` (find them in `attachments`). Text/CSV/JSON/XML/Markdown return paginated UTF-8 text (64 KiB chunks with `next_offset`). Images (PNG/JPEG/WebP/GIF) and PDFs (<= 20 MiB) are attached natively for you to inspect visually and read directly.",
        input_schema_json: r#"{"type":"object","properties":{"message_id":{"type":"string","description":"messages.id owning the attachment."},"attachment_id":{"type":"string","description":"attachments.id to read."},"offset":{"type":"integer","description":"Optional byte offset for paginated text files (default 0)."}},"required":["message_id","attachment_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.send_draft",
        app_id: "mail",
        summary: "Send an existing unsent email draft (requires user approval)",
        description: "Queues an existing unsent draft (`draft_id`) for delivery through Mail's normal 10-second undo-send outbox. Requires explicit user approval first. Only call after creating/reviewing a draft and when the user asked to send it.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string","description":"Existing drafts.id to send."}},"required":["draft_id"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "mail.permanent_delete",
        app_id: "mail",
        summary: "Permanently destroy email thread(s) — irreversible (requires user approval)",
        description: "Permanently deletes the specified `thread_ids` from local storage and Fastmail/Gmail. Irreversible — requires explicit user approval first. Prefer `mail.trash` unless the user specifically asked for permanent deletion.",
        input_schema_json: r#"{"type":"object","properties":{"thread_ids":{"type":"array","items":{"type":"string"},"minItems":1,"description":"One or more threads.id values to permanently destroy."}},"required":["thread_ids"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
];

pub static MAIL_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "mail.inbox",
        default_arg: "primary",
        title: "Inbox",
        kind_label: "Mail",
        subtitle: "Unified inbox · @in: @account: @unread @has:attachment @from:",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "mail.accounts",
        default_arg: "all",
        title: "Mail Accounts",
        kind_label: "Mail",
        subtitle: "Connect Gmail (OAuth2 PKCE) & Fastmail (JMAP API token)",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "mail.draft",
        default_arg: "new",
        title: "New Email Draft",
        kind_label: "Compose",
        subtitle: "Message composer with local undo",
        default_width_units: 6,
        launcher_visible: true,
    },
];

pub static MAIL_APP: AppDescriptor = AppDescriptor {
    id: "mail",
    display_name: "Mail",
    agent_overview: "Multi-account email client (Fastmail JMAP + Gmail REST). Conversations live in `threads`, individual emails in `messages`, keyword search in `messages_fts`, file metadata in `attachments`, and unsent drafts in `drafts`. Read emails via `sql.query` (selecting `body_plain`, not raw HTML) and act strictly through `mail.*` actions.",
    panel_kinds: MAIL_PANELS,
    tables: MAIL_TABLES,
    actions: MAIL_ACTIONS,
};

// =============================================================================
// 3. Agents App Descriptor (Declarative Schema + Panels)
// =============================================================================

pub static AGENTS_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "agent_chats",
        app_id: "agents",
        summary: "Agent chat conversations with title, selected Claude model, timestamps, and soft-delete tombstone",
        description: "One row per agent chat conversation (UUIDv7 primary key). Deleted chats carry non-NULL `deleted_ms` and are automatically hidden from `sql.query`.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (monotonic UUIDv7)." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Chat title (derived from first user message)." },
            ColumnDoc { name: "model", sql_type: "TEXT", nullable: false, description: "Anthropic model ID, e.g. 'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5'." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Creation Unix timestamp in ms." },
            ColumnDoc { name: "updated_ms", sql_type: "INTEGER", nullable: false, description: "Last activity Unix timestamp in ms." },
            ColumnDoc { name: "deleted_ms", sql_type: "INTEGER", nullable: true, description: "Soft-delete tombstone Unix ms, or NULL while live." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_chats (\n    id TEXT PRIMARY KEY,\n    title TEXT NOT NULL DEFAULT 'New Chat',\n    model TEXT NOT NULL DEFAULT 'claude-opus-5-5',\n    created_ms INTEGER NOT NULL DEFAULT 0,\n    updated_ms INTEGER NOT NULL DEFAULT 0,\n    deleted_ms INTEGER\n);",
        read_notes: "Order by `updated_ms DESC`. Join `agent_turns` and `agent_runs` on `chat_id = agent_chats.id`. Soft-deleted rows are filtered automatically.",
        write_policy: "Managed by AgentEngine via chat actions.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &["title", "model", "created_ms", "updated_ms", "deleted_ms"],
            required_for_insert: &["created_ms"],
            soft_delete_col: Some("deleted_ms"),
        },
    },
    TableSchemaDoc {
        name: "agent_runs",
        app_id: "agents",
        summary: "Individual assistant runs with origin device, status, stop reason, errors, token usage, and remote stop signals",
        description: "One row per assistant round triggered by a user turn or retry/continue (UUIDv7 primary key). Strictly owned by `origin_device_id`.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (UUIDv7)." },
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_chats.id." },
            ColumnDoc { name: "origin_device_id", sql_type: "TEXT", nullable: false, description: "Device ID owning execution & approvals for this run." },
            ColumnDoc { name: "model", sql_type: "TEXT", nullable: false, description: "Model ID used for this run." },
            ColumnDoc { name: "status", sql_type: "TEXT", nullable: false, description: "'pending' | 'streaming' | 'waiting_tools' | 'waiting_approval' | 'done' | 'failed' | 'stopped'." },
            ColumnDoc { name: "stop_reason", sql_type: "TEXT", nullable: true, description: "Anthropic stop_reason ('end_turn', 'max_tokens', 'tool_use', 'pause_turn', 'refusal', etc.)." },
            ColumnDoc { name: "error", sql_type: "TEXT", nullable: true, description: "Failure message if status = 'failed'." },
            ColumnDoc { name: "input_tokens", sql_type: "INTEGER", nullable: false, description: "Uncached input tokens billed." },
            ColumnDoc { name: "cache_read_tokens", sql_type: "INTEGER", nullable: false, description: "Prompt-cache read tokens." },
            ColumnDoc { name: "cache_create_tokens", sql_type: "INTEGER", nullable: false, description: "Prompt-cache creation tokens." },
            ColumnDoc { name: "output_tokens", sql_type: "INTEGER", nullable: false, description: "Output tokens generated." },
            ColumnDoc { name: "created_hlc", sql_type: "INTEGER", nullable: false, description: "Monotonic HLC ordering runs across devices." },
            ColumnDoc { name: "started_ms", sql_type: "INTEGER", nullable: false, description: "Start Unix ms." },
            ColumnDoc { name: "ended_ms", sql_type: "INTEGER", nullable: true, description: "Completion Unix ms, or NULL while live." },
            ColumnDoc { name: "cancel_requested_hlc", sql_type: "INTEGER", nullable: false, description: "Monotone remote Stop signal HLC (0 if none)." },
            ColumnDoc { name: "cancel_requested_by", sql_type: "TEXT", nullable: true, description: "Device ID that requested Stop, if any." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_runs (\n    id TEXT PRIMARY KEY,\n    chat_id TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,\n    origin_device_id TEXT NOT NULL DEFAULT '',\n    model TEXT NOT NULL DEFAULT 'claude-opus-5-5',\n    status TEXT NOT NULL DEFAULT 'pending',\n    stop_reason TEXT,\n    error TEXT,\n    input_tokens INTEGER NOT NULL DEFAULT 0,\n    cache_read_tokens INTEGER NOT NULL DEFAULT 0,\n    cache_create_tokens INTEGER NOT NULL DEFAULT 0,\n    output_tokens INTEGER NOT NULL DEFAULT 0,\n    created_hlc INTEGER NOT NULL DEFAULT 0,\n    started_ms INTEGER NOT NULL DEFAULT 0,\n    ended_ms INTEGER,\n    cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,\n    cancel_requested_by TEXT\n);",
        read_notes: "Order by `created_hlc DESC, id DESC` for latest run. Join `agent_calls.run_id = agent_runs.id`.",
        write_policy: "Managed by AgentEngine.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &[
                "chat_id",
                "origin_device_id",
                "model",
                "status",
                "stop_reason",
                "error",
                "input_tokens",
                "cache_read_tokens",
                "cache_create_tokens",
                "output_tokens",
                "created_hlc",
                "started_ms",
                "ended_ms",
                "cancel_requested_hlc",
                "cancel_requested_by",
            ],
            required_for_insert: &["chat_id"],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "agent_turns",
        app_id: "agents",
        summary: "Chat messages (user, assistant, tool_results) stored in structured Anthropic format",
        description: "One immutable row per turn in a chat transcript (UUIDv7 primary key). `text_preview` holds clean readable text; `content_json` holds verbatim Anthropic content blocks.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (UUIDv7)." },
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_chats.id." },
            ColumnDoc { name: "run_id", sql_type: "TEXT", nullable: true, description: "Optional FK -> agent_runs.id." },
            ColumnDoc { name: "seq", sql_type: "INTEGER", nullable: false, description: "Per-run strictly increasing sequence number." },
            ColumnDoc { name: "role", sql_type: "TEXT", nullable: false, description: "'user' | 'assistant' | 'tool_results'." },
            ColumnDoc { name: "stop_reason", sql_type: "TEXT", nullable: true, description: "Assistant turn stop_reason (e.g. 'pause_turn', 'tool_use', 'end_turn')." },
            ColumnDoc { name: "text_preview", sql_type: "TEXT", nullable: false, description: "Plain searchable text summary of the turn." },
            ColumnDoc { name: "content_json", sql_type: "TEXT", nullable: false, description: "JSON array of Anthropic content blocks." },
            ColumnDoc { name: "created_hlc", sql_type: "INTEGER", nullable: false, description: "Monotonic creation HLC for run-grouped ordering and thinking watermark." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Creation Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_turns (\n    id TEXT PRIMARY KEY,\n    chat_id TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,\n    run_id TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,\n    seq INTEGER NOT NULL DEFAULT 0,\n    role TEXT NOT NULL DEFAULT 'user',\n    stop_reason TEXT,\n    text_preview TEXT NOT NULL DEFAULT '',\n    content_json TEXT NOT NULL DEFAULT '[]',\n    created_hlc INTEGER NOT NULL DEFAULT 0,\n    created_ms INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Select `seq, role, text_preview, created_ms` for readable history without large raw JSON.",
        write_policy: "Managed by AgentEngine.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::AppendOnly {
            pk: "id",
            columns: &[
                "chat_id",
                "run_id",
                "seq",
                "role",
                "stop_reason",
                "text_preview",
                "content_json",
                "created_hlc",
                "created_ms",
            ],
        },
    },
    TableSchemaDoc {
        name: "agent_calls",
        app_id: "agents",
        summary: "Client-side tool calls executed or awaiting approval inside agent runs",
        description: "One row per client-side tool invocation requested by Claude (UUIDv7 primary key).",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (UUIDv7)." },
            ColumnDoc { name: "run_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_runs.id." },
            ColumnDoc { name: "turn_id", sql_type: "TEXT", nullable: true, description: "FK -> agent_turns.id (the assistant turn that requested this call)." },
            ColumnDoc { name: "tool_use_id", sql_type: "TEXT", nullable: false, description: "Anthropic tool_use block id (`toolu_...`)." },
            ColumnDoc { name: "action_name", sql_type: "TEXT", nullable: false, description: "Canonical dotted action name (e.g. 'sql.query', 'mail.archive')." },
            ColumnDoc { name: "wire_name", sql_type: "TEXT", nullable: false, description: "Anthropic wire tool name (e.g. 'sql__query', 'mail__archive')." },
            ColumnDoc { name: "input_json", sql_type: "TEXT", nullable: false, description: "JSON input arguments object." },
            ColumnDoc { name: "gate", sql_type: "TEXT", nullable: false, description: "'auto' | 'ask'." },
            ColumnDoc { name: "status", sql_type: "TEXT", nullable: false, description: "'pending' | 'awaiting_approval' | 'running' | 'done' | 'failed' | 'refused' | 'cancelled'." },
            ColumnDoc { name: "summary_label", sql_type: "TEXT", nullable: false, description: "Human-readable one-line summary rendered on the tool card." },
            ColumnDoc { name: "output_json", sql_type: "TEXT", nullable: true, description: "Tool result text/JSON returned to Claude." },
            ColumnDoc { name: "media_refs_json", sql_type: "TEXT", nullable: false, description: "JSON array of sanitized media refs (local file paths stripped on sync)." },
            ColumnDoc { name: "approval_meta_json", sql_type: "TEXT", nullable: true, description: "JSON snapshot of human-readable approval preview fields and draft content fingerprint (TOCTOU guard)." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Creation Unix ms." },
            ColumnDoc { name: "ended_ms", sql_type: "INTEGER", nullable: true, description: "Completion Unix ms." },
            ColumnDoc { name: "remote_decision", sql_type: "TEXT", nullable: true, description: "Non-origin sticky approval refusal signal ('refused' or NULL)." },
            ColumnDoc { name: "remote_decision_hlc", sql_type: "INTEGER", nullable: false, description: "Monotone HLC of remote_decision (0 if none)." },
            ColumnDoc { name: "remote_decision_by", sql_type: "TEXT", nullable: true, description: "Device ID that issued remote_decision." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_calls (\n    id TEXT PRIMARY KEY,\n    run_id TEXT NOT NULL DEFAULT '' REFERENCES agent_runs(id) ON DELETE CASCADE,\n    turn_id TEXT REFERENCES agent_turns(id) ON DELETE SET NULL,\n    tool_use_id TEXT NOT NULL DEFAULT '',\n    action_name TEXT NOT NULL DEFAULT '',\n    wire_name TEXT NOT NULL DEFAULT '',\n    input_json TEXT NOT NULL DEFAULT '{}',\n    gate TEXT NOT NULL DEFAULT 'auto',\n    status TEXT NOT NULL DEFAULT 'pending',\n    summary_label TEXT NOT NULL DEFAULT '',\n    output_json TEXT,\n    media_refs_json TEXT NOT NULL DEFAULT '[]',\n    approval_meta_json TEXT,\n    created_ms INTEGER NOT NULL DEFAULT 0,\n    ended_ms INTEGER,\n    remote_decision TEXT,\n    remote_decision_hlc INTEGER NOT NULL DEFAULT 0,\n    remote_decision_by TEXT\n);",
        read_notes: "Filter `status = 'awaiting_approval'` to find runs waiting on user approval.",
        write_policy: "Managed by AgentEngine.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &[
                "run_id",
                "turn_id",
                "tool_use_id",
                "action_name",
                "wire_name",
                "input_json",
                "gate",
                "status",
                "summary_label",
                "output_json",
                "media_refs_json",
                "approval_meta_json",
                "created_ms",
                "ended_ms",
                "remote_decision",
                "remote_decision_hlc",
                "remote_decision_by",
            ],
            required_for_insert: &["run_id"],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "agent_turn_contexts",
        app_id: "agents",
        summary: "Frozen panel context snapshots attached as pills to user chat turns",
        description: "One immutable row per panel context pill sent with a user turn (UUIDv7 primary key).",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (UUIDv7)." },
            ColumnDoc { name: "turn_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_turns.id." },
            ColumnDoc { name: "panel_kind", sql_type: "TEXT", nullable: false, description: "PanelKey.kind (e.g. 'mail.thread')." },
            ColumnDoc { name: "panel_arg", sql_type: "TEXT", nullable: false, description: "PanelKey.arg (e.g. thread id)." },
            ColumnDoc { name: "panel_title", sql_type: "TEXT", nullable: false, description: "Human title shown on the pill." },
            ColumnDoc { name: "about", sql_type: "TEXT", nullable: false, description: "Panel summary sentence at send time." },
            ColumnDoc { name: "rendered_markdown", sql_type: "TEXT", nullable: false, description: "Exact frozen `<panel>` context text sent to Claude." },
            ColumnDoc { name: "sql_queries_json", sql_type: "TEXT", nullable: false, description: "JSON array of SQL queries captured for this panel." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Capture Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_turn_contexts (\n    id TEXT PRIMARY KEY,\n    turn_id TEXT NOT NULL DEFAULT '' REFERENCES agent_turns(id) ON DELETE CASCADE,\n    panel_kind TEXT NOT NULL DEFAULT '',\n    panel_arg TEXT NOT NULL DEFAULT '',\n    panel_title TEXT NOT NULL DEFAULT '',\n    about TEXT NOT NULL DEFAULT '',\n    rendered_markdown TEXT NOT NULL DEFAULT '',\n    sql_queries_json TEXT NOT NULL DEFAULT '[]',\n    created_ms INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Join `agent_turn_contexts.turn_id = agent_turns.id`.",
        write_policy: "Managed by AgentEngine.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::AppendOnly {
            pk: "id",
            columns: &[
                "turn_id",
                "panel_kind",
                "panel_arg",
                "panel_title",
                "about",
                "rendered_markdown",
                "sql_queries_json",
                "created_ms",
            ],
        },
    },
    TableSchemaDoc {
        name: "agent_turns_fts",
        app_id: "agents",
        summary: "Internal FTS5 full-text search index over live agent chat titles and turns",
        description: "Local derived FTS5 index (hidden from agent sql.query; search live chats via `agent_chats` and `agent_turns`).",
        columns: &[
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: true, description: "UNINDEXED FK -> agent_chats.id." },
            ColumnDoc { name: "turn_id", sql_type: "TEXT", nullable: true, description: "UNINDEXED FK -> agent_turns.id ('' for chat title entry)." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: true, description: "Indexed chat title." },
            ColumnDoc { name: "text_preview", sql_type: "TEXT", nullable: true, description: "Indexed message text." },
        ],
        ddl: "CREATE VIRTUAL TABLE IF NOT EXISTS agent_turns_fts USING fts5(chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview);",
        read_notes: "Internal UI search index; blocked from sql.query.",
        write_policy: "Maintained automatically by AgentEngine / SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "agent_turns_fts_map",
        app_id: "agents",
        summary: "Internal indexed chat_id -> FTS rowid lookup map for bounded chunk deletes",
        description: "Local-only map avoiding full FTS virtual-table scans on delete/resurrection.",
        columns: &[
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "Chat UUIDv7." },
            ColumnDoc { name: "turn_id", sql_type: "TEXT", nullable: false, description: "Turn UUIDv7 ('' for title row)." },
            ColumnDoc { name: "fts_rowid", sql_type: "INTEGER", nullable: false, description: "Rowid inside agent_turns_fts." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_turns_fts_map (chat_id TEXT NOT NULL, turn_id TEXT NOT NULL, fts_rowid INTEGER NOT NULL, PRIMARY KEY (chat_id, turn_id)) WITHOUT ROWID;",
        read_notes: "Internal.",
        write_policy: "Managed automatically by AgentDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "agent_chat_local_state",
        app_id: "agents",
        summary: "Internal per-chat thinking prefix watermark and resumable FTS dirty flag",
        description: "Device-local derived state for thinking invalidation and background FTS cleanup/rebuild.",
        columns: &[
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_chats.id." },
            ColumnDoc { name: "thinking_invalid_up_to_hlc", sql_type: "INTEGER", nullable: false, description: "Turns with created_hlc <= watermark drop stale thinking blocks." },
            ColumnDoc { name: "fts_dirty", sql_type: "INTEGER", nullable: false, description: "1 when FTS cleanup/rebuild is pending." },
            ColumnDoc { name: "fts_gen", sql_type: "INTEGER", nullable: false, description: "Monotonic generation counter for resumable FTS projector." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_chat_local_state (chat_id TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE, thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0, fts_dirty INTEGER NOT NULL DEFAULT 0, fts_gen INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by AgentDb / SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "agent_chat_sync_scope",
        app_id: "agents",
        summary: "Internal per-chat Download-Only sync exclusion scope",
        description: "Marks pre-existing local chats excluded from sync during 'Join & Download Only' until explicitly shared.",
        columns: &[
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_chats.id." },
            ColumnDoc { name: "sync_excluded", sql_type: "INTEGER", nullable: false, description: "1 if local-only, 0 if replicated." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (chat_id TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE, sync_excluded INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "agent_panel_origins",
        app_id: "agents",
        summary: "Local-only provenance for AI runs initiated by custom panels (`ai.ask`)",
        description: "Links local-only agent chats started via custom panel `ai.ask()` to their originating mounted panel instance, slug, gesture provenance, and prompt excerpt for native panel approval cards.",
        columns: &[
            ColumnDoc { name: "chat_id", sql_type: "TEXT", nullable: false, description: "FK -> agent_chats.id." },
            ColumnDoc { name: "panel_id", sql_type: "INTEGER", nullable: false, description: "Originating mounted PanelId." },
            ColumnDoc { name: "panel_slug", sql_type: "TEXT", nullable: false, description: "Originating custom panel slug." },
            ColumnDoc { name: "panel_title", sql_type: "TEXT", nullable: false, description: "Human title of the originating custom panel." },
            ColumnDoc { name: "transient", sql_type: "INTEGER", nullable: false, description: "1 if originated from a transient custom panel." },
            ColumnDoc { name: "from_user_gesture", sql_type: "INTEGER", nullable: false, description: "1 if triggered by a user click/action, 0 if reactive/timer/init." },
            ColumnDoc { name: "prompt_preview", sql_type: "TEXT", nullable: false, description: "Sanitized short excerpt of the prompt sent by the panel." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Unix epoch milliseconds when initiated." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS agent_panel_origins (chat_id TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE, panel_id INTEGER NOT NULL DEFAULT 0, panel_slug TEXT NOT NULL DEFAULT '', panel_title TEXT NOT NULL DEFAULT '', transient INTEGER NOT NULL DEFAULT 0, from_user_gesture INTEGER NOT NULL DEFAULT 0, prompt_preview TEXT NOT NULL DEFAULT '', created_ms INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by AgentDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static AGENTS_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "agent.sessions",
        default_arg: "all",
        title: "Agents",
        kind_label: "Agents",
        subtitle: "Agent chats · @waiting @failed @model:",
        default_width_units: 4,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "agent.session",
        default_arg: "new",
        title: "New Agent Chat",
        kind_label: "Agent",
        subtitle: "Start a fresh Claude Opus 5.5 conversation",
        default_width_units: 6,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "agent.settings",
        default_arg: "anthropic",
        title: "Agent Settings",
        kind_label: "Agents",
        subtitle: "Anthropic API key (Keychain) & default model",
        default_width_units: 5,
        launcher_visible: true,
    },
];

pub static AGENTS_APP: AppDescriptor = AppDescriptor {
    id: "agents",
    display_name: "Agents",
    agent_overview: "Interactive Claude assistant chats stored locally in `agent_chats`, `agent_runs`, `agent_turns`, `agent_calls`, and `agent_turn_contexts`.",
    panel_kinds: AGENTS_PANELS,
    tables: AGENTS_TABLES,
    actions: &[],
};

// =============================================================================
// 4. SQL Explorer App Descriptor
// =============================================================================

pub static SQL_PANELS: &[PanelKindSpec] = &[PanelKindSpec {
    kind: "sql.tables",
    default_arg: "local",
    title: "SQL Explorer",
    kind_label: "Data",
    subtitle: "Live unified superapp.db tables, declarative docs, and rows",
    default_width_units: 4,
    launcher_visible: true,
}];

pub static SQL_APP: AppDescriptor = AppDescriptor {
    id: "sql",
    display_name: "SQL Explorer",
    agent_overview: "Live read-only explorer over every table and declarative schema in unified `superapp.db`.",
    panel_kinds: SQL_PANELS,
    tables: &[],
    actions: &[],
};

// =============================================================================
// 5. Custom Panels App Descriptor
// =============================================================================

pub static CUSTOM_PANELS_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "custom_panels",
        app_id: "custom_panels",
        summary: "Agent-authored custom panels (slug, JS source, capabilities, version, status)",
        description: "Stores every agent-authored custom panel's metadata, ES2023 JavaScript module source (`code_js`), declared capabilities (`sql_read`, `kv`, `actions`, `net`, `exec`), version, enabled flag, and latest runtime/reload error.",
        columns: &[
            ColumnDoc {
                name: "slug",
                sql_type: "TEXT",
                nullable: false,
                description: "Primary key (`^[a-z0-9][a-z0-9_-]{0,47}$`). Canonical panel kind is `custom.<slug>`.",
            },
            ColumnDoc {
                name: "title",
                sql_type: "TEXT",
                nullable: false,
                description: "Human display title shown in Launcher and panel header.",
            },
            ColumnDoc {
                name: "subtitle",
                sql_type: "TEXT",
                nullable: false,
                description: "Short Launcher subtitle describing what the panel shows.",
            },
            ColumnDoc {
                name: "description",
                sql_type: "TEXT",
                nullable: false,
                description: "Longer panel description surfaced in Panel Context and custom.panel_detail.",
            },
            ColumnDoc {
                name: "kind_label",
                sql_type: "TEXT",
                nullable: false,
                description: "Short app label shown in Launcher/menu bar (defaults to 'Custom').",
            },
            ColumnDoc {
                name: "default_width",
                sql_type: "INTEGER",
                nullable: false,
                description: "Default max width in 12-unit screen space (`4..=12`).",
            },
            ColumnDoc {
                name: "launcher_visible",
                sql_type: "INTEGER",
                nullable: false,
                description: "1 if listed in ⌘K Launcher when enabled; 0 for child-only panels.",
            },
            ColumnDoc {
                name: "capabilities_json",
                sql_type: "TEXT",
                nullable: false,
                description: "JSON array of granted capabilities: `sql_read`, `kv`, `actions`, `net`, `exec`.",
            },
            ColumnDoc {
                name: "code_js",
                sql_type: "TEXT",
                nullable: false,
                description: "ES2023 JavaScript module exporting `default class ... extends View`.",
            },
            ColumnDoc {
                name: "version",
                sql_type: "INTEGER",
                nullable: false,
                description: "Monotonic revision counter incremented on every update/rollback.",
            },
            ColumnDoc {
                name: "enabled",
                sql_type: "INTEGER",
                nullable: false,
                description: "1 if enabled, 0 if disabled.",
            },
            ColumnDoc {
                name: "last_error",
                sql_type: "TEXT",
                nullable: true,
                description: "Latest load/render error string (NULL when healthy).",
            },
            ColumnDoc {
                name: "created_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix creation timestamp in milliseconds.",
            },
            ColumnDoc {
                name: "updated_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix last-update timestamp in milliseconds.",
            },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS custom_panels (\n    slug TEXT PRIMARY KEY,\n    title TEXT NOT NULL,\n    subtitle TEXT NOT NULL DEFAULT '',\n    description TEXT NOT NULL DEFAULT '',\n    kind_label TEXT NOT NULL DEFAULT 'Custom',\n    default_width INTEGER NOT NULL DEFAULT 6,\n    launcher_visible INTEGER NOT NULL DEFAULT 1,\n    capabilities_json TEXT NOT NULL DEFAULT '[\"sql_read\",\"kv\",\"actions\"]',\n    code_js TEXT NOT NULL,\n    version INTEGER NOT NULL DEFAULT 1,\n    enabled INTEGER NOT NULL DEFAULT 1,\n    last_error TEXT,\n    created_ms INTEGER NOT NULL,\n    updated_ms INTEGER NOT NULL\n);",
        read_notes: "Query `slug, title, version, enabled, capabilities_json, last_error` for quick inventory; use `custom_panels.get` or select `code_js` for a single slug when editing.",
        write_policy: "Never mutate directly via SQL; always use `custom_panels.create`, `custom_panels.update`, `custom_panels.rollback`, `custom_panels.set_enabled`, or `custom_panels.delete`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "custom_panel_revisions",
        app_id: "custom_panels",
        summary: "Immutable version history (last 20 edits) for each custom panel",
        description: "Snapshots previous versions of `custom_panels` so broken or unwanted edits can be rolled back cleanly.",
        columns: &[
            ColumnDoc {
                name: "id",
                sql_type: "INTEGER",
                nullable: false,
                description: "Auto-incrementing revision row ID.",
            },
            ColumnDoc {
                name: "slug",
                sql_type: "TEXT",
                nullable: false,
                description: "Foreign key to `custom_panels.slug` (`ON DELETE CASCADE`).",
            },
            ColumnDoc {
                name: "version",
                sql_type: "INTEGER",
                nullable: false,
                description: "Panel version number recorded by this revision.",
            },
            ColumnDoc {
                name: "title",
                sql_type: "TEXT",
                nullable: false,
                description: "Panel title at this version.",
            },
            ColumnDoc {
                name: "capabilities_json",
                sql_type: "TEXT",
                nullable: false,
                description: "JSON array of granted capabilities at this version.",
            },
            ColumnDoc {
                name: "code_js",
                sql_type: "TEXT",
                nullable: false,
                description: "Full ES2023 JS source at this version.",
            },
            ColumnDoc {
                name: "note",
                sql_type: "TEXT",
                nullable: false,
                description: "Optional human/agent summary of what changed.",
            },
            ColumnDoc {
                name: "created_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix timestamp in milliseconds when this revision was stored.",
            },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS custom_panel_revisions (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE,\n    version INTEGER NOT NULL,\n    title TEXT NOT NULL,\n    capabilities_json TEXT NOT NULL,\n    code_js TEXT NOT NULL,\n    note TEXT NOT NULL DEFAULT '',\n    created_ms INTEGER NOT NULL\n);",
        read_notes: "Filter by `WHERE slug = ? ORDER BY version DESC`.",
        write_policy: "Managed automatically by `custom_panels.create`, `custom_panels.update`, and `custom_panels.rollback`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "custom_panel_kv",
        app_id: "custom_panels",
        summary: "Per-panel durable JSON key-value storage (`kv.get`/`kv.set`)",
        description: "Scoped durable JSON state owned by each custom panel via the `kv` host module.",
        columns: &[
            ColumnDoc {
                name: "slug",
                sql_type: "TEXT",
                nullable: false,
                description: "Owning custom panel slug (`ON DELETE CASCADE`).",
            },
            ColumnDoc {
                name: "key",
                sql_type: "TEXT",
                nullable: false,
                description: "Key name within the panel's namespace.",
            },
            ColumnDoc {
                name: "value_json",
                sql_type: "TEXT",
                nullable: false,
                description: "Serialized JSON value (capped at 64 KiB per key).",
            },
            ColumnDoc {
                name: "updated_ms",
                sql_type: "INTEGER",
                nullable: false,
                description: "Unix timestamp in milliseconds of the last write.",
            },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS custom_panel_kv (\n    slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE,\n    key TEXT NOT NULL,\n    value_json TEXT NOT NULL,\n    updated_ms INTEGER NOT NULL,\n    PRIMARY KEY (slug, key)\n);",
        read_notes: "Query `WHERE slug = ?` to inspect a custom panel's saved state.",
        write_policy: "Written by the panel itself through `kv.set`/`kv.delete`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static CUSTOM_PANELS_PANELS: &[PanelKindSpec] = &[PanelKindSpec {
    kind: "custom.panels",
    default_arg: "all",
    title: "Custom Panels",
    kind_label: "Custom",
    subtitle: "Agent-authored JS panels · @enabled @disabled @error @cap:exec @cap:net",
    default_width_units: 4,
    launcher_visible: true,
}];

pub static CUSTOM_PANELS_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "custom_panels.guide",
        app_id: "custom_panels",
        summary: "Read the exact TypeScript API (.d.ts), monochrome UI primitives, capabilities, and worked examples for custom panels",
        description: "Returns the version-matched authoring guide (`superapp` and `superapp/ui` modules, `View` lifecycle, Tier-1 Bricks + Tier-2 curated primitives, Fold 8 responsive rules, `exec`/`fetch` capability notes, and worked examples). ALWAYS call this once before writing or editing custom panel JavaScript.",
        input_schema_json: r#"{"type":"object","properties":{},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.list",
        app_id: "custom_panels",
        summary: "List all installed custom panels with slug, title, version, capabilities, enabled state, and last error",
        description: "Lists every custom panel stored in `superapp.db` (`custom_panels` table).",
        input_schema_json: r#"{"type":"object","properties":{},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.get",
        app_id: "custom_panels",
        summary: "Read a custom panel's JS source code, capabilities, last error, and revision history",
        description: "Returns the full definition, ES2023 `code_js`, declared capabilities, latest error, and recent revisions for a custom panel `slug`.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1}},"required":["slug"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.check",
        app_id: "custom_panels",
        summary: "Compile and dry-run a custom panel's init/render/actions/context headlessly in QuickJS before saving",
        description: "Compiles ES2023 `code_js` in QuickJS-NG with `checking() === true`, runs `init`, `render`, `actions`, and `context`, validates the returned Brick/CustomUiNode tree against node/depth limits, and returns structured diagnostics and debug tree without saving.",
        input_schema_json: r#"{"type":"object","properties":{"code_js":{"type":"string","minLength":1},"slug":{"type":"string"},"arg":{"type":"string"},"capabilities":{"type":"array","items":{"type":"string","enum":["sql_read","kv","actions","net","exec","ai","ai_actions"]}}},"required":["code_js"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.open_transient",
        app_id: "custom_panels",
        summary: "Validate and open an ephemeral in-memory JS panel beside chat without saving it to the Custom Panels registry (asks approval if `exec`, `net`, `ai`, or `ai_actions` requested)",
        description: "Runs `custom_panels.check` automatically and opens a live interactive JS panel strictly in memory (`custom.transient.<slug>`) without writing to `custom_panels` in `superapp.db` or adding it to the Custom Panels registry / Launcher catalog. Ideal for one-off dashboards, charts, comparisons, or temporary analysis views. Pass the same `slug` again to hot-reload it in place. Auto-runs for `sql_read`/`kv`/`actions`; pauses for explicit Allow/Refuse approval whenever `exec`, `net`, `ai`, or `ai_actions` is requested.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1,"maxLength":48,"description":"Optional lowercase slug (auto-generated from title if omitted; pass the same slug again to update an open transient panel)."},"title":{"type":"string","minLength":1},"kind_label":{"type":"string"},"default_width":{"type":"integer","minimum":4,"maximum":12},"capabilities":{"type":"array","items":{"type":"string","enum":["sql_read","kv","actions","net","exec","ai","ai_actions"]}},"code_js":{"type":"string","minLength":1},"placement":{"type":"string","enum":["preview","child","sidebar","new_locus"]},"arg":{"type":"string"}},"required":["title","code_js"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.create",
        app_id: "custom_panels",
        summary: "Validate and create a new custom panel in superapp.db (asks approval if `exec`, `net`, `ai`, or `ai_actions` requested)",
        description: "Runs `custom_panels.check` automatically before saving. Persists the new panel into `superapp.db` (`custom_panels` + revision v1) and optionally opens it immediately via `open_placement`. Auto-runs for `sql_read`/`kv`/`actions`; pauses for explicit Allow/Refuse approval whenever `exec`, `net`, `ai`, or `ai_actions` is requested.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1,"maxLength":48},"title":{"type":"string","minLength":1},"subtitle":{"type":"string"},"description":{"type":"string"},"kind_label":{"type":"string"},"default_width":{"type":"integer","minimum":4,"maximum":12},"launcher_visible":{"type":"boolean"},"capabilities":{"type":"array","items":{"type":"string","enum":["sql_read","kv","actions","net","exec","ai","ai_actions"]}},"code_js":{"type":"string","minLength":1},"note":{"type":"string"},"open_placement":{"type":"string","enum":["none","preview","child","sidebar","new_locus"]},"open_arg":{"type":"string"}},"required":["slug","title","code_js"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.update",
        app_id: "custom_panels",
        summary: "Validate, save a new revision, and hot-reload a custom panel live (asks approval if panel uses `exec`, `net`, `ai`, or `ai_actions`)",
        description: "Runs `custom_panels.check` automatically before saving. Increments `version`, records a revision in `custom_panel_revisions`, and hot-reloads every mounted instance live (retaining the last good snapshot if runtime init/render fails). Pauses for explicit Allow/Refuse approval whenever the panel currently has or requests `exec`, `net`, `ai`, or `ai_actions`.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1},"title":{"type":"string"},"subtitle":{"type":"string"},"description":{"type":"string"},"kind_label":{"type":"string"},"default_width":{"type":"integer","minimum":4,"maximum":12},"launcher_visible":{"type":"boolean"},"capabilities":{"type":"array","items":{"type":"string","enum":["sql_read","kv","actions","net","exec","ai","ai_actions"]}},"code_js":{"type":"string","minLength":1},"note":{"type":"string"}},"required":["slug"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.rollback",
        app_id: "custom_panels",
        summary: "Restore a previous revision of a custom panel and hot-reload live",
        description: "Restores `code_js`, `title`, and `capabilities` from a stored revision version in `custom_panel_revisions` as a new version and hot-reloads mounted instances. Pauses for approval if restoring `exec`, `net`, `ai`, or `ai_actions`.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1},"version":{"type":"integer","minimum":1}},"required":["slug","version"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.set_enabled",
        app_id: "custom_panels",
        summary: "Enable or disable a custom panel",
        description: "Toggles `enabled` on a custom panel in `superapp.db` (disabling unmounts running instances and hides it from Launcher).",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1},"enabled":{"type":"boolean"}},"required":["slug","enabled"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "custom_panels.delete",
        app_id: "custom_panels",
        summary: "Permanently delete a custom panel (and its revisions/KV) from superapp.db",
        description: "Deletes a custom panel, its revision history, and its `custom_panel_kv` entries from `superapp.db`, and unmounts any open instances. Always requires user approval.",
        input_schema_json: r#"{"type":"object","properties":{"slug":{"type":"string","minLength":1}},"required":["slug"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
];

pub static CUSTOM_PANELS_APP: AppDescriptor = AppDescriptor {
    id: "custom_panels",
    display_name: "Custom Panels",
    agent_overview: "Agent-authored ES2023 JavaScript panels stored in `superapp.db` (`custom_panels`, `custom_panel_revisions`, `custom_panel_kv`) and rendered natively on macOS (GPUI) and Galaxy Fold 8 (Compose). Always call `custom_panels.guide` before writing panel code.",
    panel_kinds: CUSTOM_PANELS_PANELS,
    tables: CUSTOM_PANELS_TABLES,
    actions: CUSTOM_PANELS_ACTIONS,
};

// =============================================================================
// 6. Device Sync App Descriptor (Declarative E2EE Sync Tables & System Panel)
// =============================================================================

pub static SYNC_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "sync_devices",
        app_id: "sync",
        summary: "Paired Superapp devices participating in E2EE state sync",
        description: "Replicated roster of paired devices (name, platform, last seen timestamp).",
        columns: &[
            ColumnDoc { name: "device_id", sql_type: "TEXT", nullable: false, description: "Primary key (32-char lowercase hex per-device ID)." },
            ColumnDoc { name: "name", sql_type: "TEXT", nullable: false, description: "User-editable device name (e.g. 'MacBook Pro', 'Galaxy Fold 8')." },
            ColumnDoc { name: "platform", sql_type: "TEXT", nullable: false, description: "Platform label ('macOS' | 'Android' | 'test')." },
            ColumnDoc { name: "last_seen_ms", sql_type: "INTEGER", nullable: false, description: "Last activity Unix timestamp in ms." },
            ColumnDoc { name: "hidden", sql_type: "INTEGER", nullable: false, description: "1 if hidden from device list UI, else 0." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_devices (\n    device_id TEXT PRIMARY KEY,\n    name TEXT NOT NULL DEFAULT '',\n    platform TEXT NOT NULL DEFAULT '',\n    last_seen_ms INTEGER NOT NULL DEFAULT 0,\n    hidden INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Filter `hidden = 0` for active visible paired devices.",
        write_policy: "Managed by SyncEngine via `system.sync`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "device_id",
            columns: &["name", "platform", "last_seen_ms", "hidden"],
            required_for_insert: &[],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "app_prefs",
        app_id: "sync",
        summary: "Synced non-secret application preferences (e.g. default Claude model)",
        description: "Key-value JSON preferences replicated across devices. Never stores API keys or credentials.",
        columns: &[
            ColumnDoc { name: "key", sql_type: "TEXT", nullable: false, description: "Preference key (e.g. 'agents.default_model')." },
            ColumnDoc { name: "value_json", sql_type: "TEXT", nullable: false, description: "JSON-encoded preference value." },
            ColumnDoc { name: "updated_ms", sql_type: "INTEGER", nullable: false, description: "Last update Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS app_prefs (\n    key TEXT PRIMARY KEY,\n    value_json TEXT NOT NULL DEFAULT 'null',\n    updated_ms INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Query by key (e.g. `WHERE key = 'agents.default_model'`).",
        write_policy: "Managed via app settings actions.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "key",
            columns: &["value_json", "updated_ms"],
            required_for_insert: &[],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "sync_self",
        app_id: "sync",
        summary: "Local device sync identity, cursors, and HLC state",
        description: "Internal single-row local sync configuration and cursor table.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Always 1." },
            ColumnDoc { name: "device_id", sql_type: "TEXT", nullable: false, description: "This device's 32-char hex ID." },
            ColumnDoc { name: "previous_device_ids_json", sql_type: "TEXT", nullable: false, description: "JSON array of retired local device IDs." },
            ColumnDoc { name: "install_fp", sql_type: "TEXT", nullable: false, description: "Hardware/install fingerprint hash." },
            ColumnDoc { name: "device_name", sql_type: "TEXT", nullable: false, description: "Local display name." },
            ColumnDoc { name: "sync_epoch", sql_type: "INTEGER", nullable: false, description: "Monotonic session generation." },
            ColumnDoc { name: "log_gen", sql_type: "INTEGER", nullable: false, description: "Monotonic relay log generation incremented on 409 resets." },
            ColumnDoc { name: "local_origin_seq", sql_type: "INTEGER", nullable: false, description: "Monotonic local batch sequence." },
            ColumnDoc { name: "last_hlc", sql_type: "INTEGER", nullable: false, description: "Current local HLC." },
            ColumnDoc { name: "received_server_seq", sql_type: "INTEGER", nullable: false, description: "Highest pulled relay server_seq." },
            ColumnDoc { name: "applied_server_seq", sql_type: "INTEGER", nullable: false, description: "Highest applied relay server_seq." },
            ColumnDoc { name: "last_server_batch_id", sql_type: "TEXT", nullable: false, description: "Batch ID at received_server_seq for 409 continuity checks." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Active DO account ID, or empty when unconfigured." },
            ColumnDoc { name: "last_account_id", sql_type: "TEXT", nullable: false, description: "Most recently connected DO account ID, preserved across Disconnect for same-account reconnects." },
            ColumnDoc { name: "adopted_rebase_accounts_json", sql_type: "TEXT", nullable: false, description: "JSON array of rebased account IDs whose baseline this device has already adopted." },
            ColumnDoc { name: "last_synced_hlc", sql_type: "INTEGER", nullable: false, description: "Highest local HLC confirmed pushed to the active account." },
            ColumnDoc { name: "relay_url", sql_type: "TEXT", nullable: false, description: "Configured HTTPS relay base URL." },
            ColumnDoc { name: "keycheck_sha256", sql_type: "BLOB", nullable: true, description: "Pinned SHA-256 of verified relay keycheck sentinel." },
            ColumnDoc { name: "last_sync_ms", sql_type: "INTEGER", nullable: false, description: "Last successful sync Unix ms." },
            ColumnDoc { name: "backfill_done", sql_type: "INTEGER", nullable: false, description: "1 when initial backfill finished." },
            ColumnDoc { name: "backfill_cursor", sql_type: "TEXT", nullable: false, description: "Resumable backfill table:pk cursor." },
            ColumnDoc { name: "restore_catchup_active", sql_type: "INTEGER", nullable: false, description: "1 while restored own-origin catch-up is pending sweep barrier." },
            ColumnDoc { name: "recovery_409_pending", sql_type: "INTEGER", nullable: false, description: "1 while resumable 409 presence/deduped recovery is in progress." },
            ColumnDoc { name: "pending_rebase_finalize", sql_type: "INTEGER", nullable: false, description: "1 while a Rotate & Rebase baseline push + PUT /keycheck finalization is pending." },
            ColumnDoc { name: "pending_rebase_count", sql_type: "INTEGER", nullable: false, description: "Committed baseline batch count awaiting final PUT /keycheck." },
            ColumnDoc { name: "pending_rebase_sha256", sql_type: "TEXT", nullable: false, description: "Committed baseline SHA-256 commitment awaiting final PUT /keycheck." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_self (id INTEGER PRIMARY KEY CHECK (id = 1), device_id TEXT NOT NULL, previous_device_ids_json TEXT NOT NULL DEFAULT '[]', install_fp TEXT NOT NULL DEFAULT '', device_name TEXT NOT NULL DEFAULT '', sync_epoch INTEGER NOT NULL DEFAULT 1, log_gen INTEGER NOT NULL DEFAULT 1, local_origin_seq INTEGER NOT NULL DEFAULT 0, last_hlc INTEGER NOT NULL DEFAULT 0, received_server_seq INTEGER NOT NULL DEFAULT 0, applied_server_seq INTEGER NOT NULL DEFAULT 0, last_server_batch_id TEXT NOT NULL DEFAULT '', account_id TEXT NOT NULL DEFAULT '', last_account_id TEXT NOT NULL DEFAULT '', adopted_rebase_accounts_json TEXT NOT NULL DEFAULT '[]', last_synced_hlc INTEGER NOT NULL DEFAULT 0, relay_url TEXT NOT NULL DEFAULT '', keycheck_sha256 BLOB, last_sync_ms INTEGER NOT NULL DEFAULT 0, backfill_done INTEGER NOT NULL DEFAULT 0, backfill_cursor TEXT NOT NULL DEFAULT '', restore_catchup_active INTEGER NOT NULL DEFAULT 0, recovery_409_pending INTEGER NOT NULL DEFAULT 0, pending_rebase_finalize INTEGER NOT NULL DEFAULT 0, pending_rebase_count INTEGER NOT NULL DEFAULT 0, pending_rebase_sha256 TEXT NOT NULL DEFAULT '');",
        read_notes: "Internal sync state; blocked from agent sql.query.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_col_hlc",
        app_id: "sync",
        summary: "Internal per-cell LWW HLC provenance table",
        description: "Stores winning (hlc, writer_origin) per cell for LwwColumns tables.",
        columns: &[
            ColumnDoc { name: "tbl", sql_type: "TEXT", nullable: false, description: "Table name." },
            ColumnDoc { name: "row_id", sql_type: "TEXT", nullable: false, description: "Row PK." },
            ColumnDoc { name: "col", sql_type: "TEXT", nullable: false, description: "Column name." },
            ColumnDoc { name: "hlc", sql_type: "INTEGER", nullable: false, description: "Winning HLC." },
            ColumnDoc { name: "writer_origin", sql_type: "TEXT", nullable: false, description: "Original writer device_id." },
            ColumnDoc { name: "synced", sql_type: "INTEGER", nullable: false, description: "1 iff this cell version is confirmed synced with the current account (ACKed or received from relay)." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_col_hlc (tbl TEXT NOT NULL, row_id TEXT NOT NULL, col TEXT NOT NULL, hlc INTEGER NOT NULL, writer_origin TEXT NOT NULL, synced INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (tbl, row_id, col)) WITHOUT ROWID;",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncTx/SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_outbox",
        app_id: "sync",
        summary: "Internal durable compressed sync push outbox",
        description: "Account-scoped pending batches awaiting relay ACK.",
        columns: &[
            ColumnDoc { name: "seq", sql_type: "INTEGER", nullable: false, description: "FIFO sequence." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "sync_epoch", sql_type: "INTEGER", nullable: false, description: "Session epoch." },
            ColumnDoc { name: "group_id", sql_type: "TEXT", nullable: true, description: "Optional multi-part group UUID." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Batch UUIDv7." },
            ColumnDoc { name: "origin", sql_type: "TEXT", nullable: false, description: "Origin device_id." },
            ColumnDoc { name: "origin_seq", sql_type: "INTEGER", nullable: false, description: "Per-origin monotonic seq." },
            ColumnDoc { name: "created_hlc", sql_type: "INTEGER", nullable: false, description: "Batch HLC." },
            ColumnDoc { name: "payload_compressed", sql_type: "BLOB", nullable: false, description: "Raw-deflate compressed SyncBatch JSON." },
            ColumnDoc { name: "canonical_sha256", sql_type: "BLOB", nullable: false, description: "SHA-256 of payload_compressed." },
            ColumnDoc { name: "attempts", sql_type: "INTEGER", nullable: false, description: "Retry count." },
            ColumnDoc { name: "next_retry_ms", sql_type: "INTEGER", nullable: false, description: "Next retry Unix ms." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Last push failure message." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_outbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, account_id TEXT NOT NULL, sync_epoch INTEGER NOT NULL, group_id TEXT, batch_id TEXT NOT NULL UNIQUE, origin TEXT NOT NULL, origin_seq INTEGER NOT NULL, created_hlc INTEGER NOT NULL, payload_compressed BLOB NOT NULL, canonical_sha256 BLOB NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_retry_ms INTEGER NOT NULL DEFAULT 0, last_error TEXT);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncTx/SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_local_receipts",
        app_id: "sync",
        summary: "Internal receipts proving local batch presence for restore/clone detection",
        description: "Account-scoped local batch receipts.",
        columns: &[
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Batch UUIDv7." },
            ColumnDoc { name: "origin", sql_type: "TEXT", nullable: false, description: "Origin device_id." },
            ColumnDoc { name: "origin_seq", sql_type: "INTEGER", nullable: false, description: "Origin sequence." },
            ColumnDoc { name: "canonical_sha256", sql_type: "BLOB", nullable: false, description: "SHA-256 of compressed plaintext." },
            ColumnDoc { name: "recorded_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_local_receipts (account_id TEXT NOT NULL, batch_id TEXT NOT NULL, origin TEXT NOT NULL, origin_seq INTEGER NOT NULL, canonical_sha256 BLOB NOT NULL, recorded_ms INTEGER NOT NULL, PRIMARY KEY (account_id, batch_id));",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncTx/SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_staging",
        app_id: "sync",
        summary: "Internal staging buffer for multi-part atomic sync transaction groups",
        description: "Holds multi-part batch parts until all parts arrive.",
        columns: &[
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "group_id", sql_type: "TEXT", nullable: false, description: "Group UUID." },
            ColumnDoc { name: "part_index", sql_type: "INTEGER", nullable: false, description: "0-based part index." },
            ColumnDoc { name: "part_count", sql_type: "INTEGER", nullable: false, description: "Total parts in group." },
            ColumnDoc { name: "server_seq", sql_type: "INTEGER", nullable: false, description: "Relay server_seq." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Part batch_id." },
            ColumnDoc { name: "origin", sql_type: "TEXT", nullable: false, description: "Origin device_id." },
            ColumnDoc { name: "payload_json", sql_type: "TEXT", nullable: false, description: "Decrypted SyncBatch JSON." },
            ColumnDoc { name: "received_ms", sql_type: "INTEGER", nullable: false, description: "Receipt Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_staging (account_id TEXT NOT NULL, group_id TEXT NOT NULL, part_index INTEGER NOT NULL, part_count INTEGER NOT NULL, server_seq INTEGER NOT NULL, batch_id TEXT NOT NULL, origin TEXT NOT NULL, payload_json TEXT NOT NULL, received_ms INTEGER NOT NULL, PRIMARY KEY (account_id, group_id, part_index));",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_pending_cells",
        app_id: "sync",
        summary: "Internal holding table for partial LWW cells awaiting structural insert columns",
        description: "Parks partial updates arriving before row creation.",
        columns: &[
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "tbl", sql_type: "TEXT", nullable: false, description: "Table name." },
            ColumnDoc { name: "row_id", sql_type: "TEXT", nullable: false, description: "Row PK." },
            ColumnDoc { name: "col", sql_type: "TEXT", nullable: false, description: "Column name." },
            ColumnDoc { name: "hlc", sql_type: "INTEGER", nullable: false, description: "Winning HLC." },
            ColumnDoc { name: "writer_origin", sql_type: "TEXT", nullable: false, description: "Original writer device_id." },
            ColumnDoc { name: "val_json", sql_type: "TEXT", nullable: false, description: "JSON column value." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_pending_cells (account_id TEXT NOT NULL, tbl TEXT NOT NULL, row_id TEXT NOT NULL, col TEXT NOT NULL, hlc INTEGER NOT NULL, writer_origin TEXT NOT NULL, val_json TEXT NOT NULL, PRIMARY KEY (account_id, tbl, row_id, col)) WITHOUT ROWID;",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_deferred_ops",
        app_id: "sync",
        summary: "Internal forward-compatibility queue for unknown peer tables/columns",
        description: "Preserves unknown tables/columns for automatic replay after schema upgrade.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Autoincrement PK." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "sync_epoch", sql_type: "INTEGER", nullable: false, description: "Session epoch." },
            ColumnDoc { name: "server_seq", sql_type: "INTEGER", nullable: false, description: "Relay server_seq." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Batch UUID." },
            ColumnDoc { name: "origin", sql_type: "TEXT", nullable: false, description: "Origin device_id." },
            ColumnDoc { name: "tbl", sql_type: "TEXT", nullable: false, description: "Table name." },
            ColumnDoc { name: "row_id", sql_type: "TEXT", nullable: false, description: "Row PK." },
            ColumnDoc { name: "op_kind", sql_type: "TEXT", nullable: false, description: "'unknown_table' | 'lww_col' | 'append_col_backfill'." },
            ColumnDoc { name: "op_json", sql_type: "TEXT", nullable: false, description: "Deferred op JSON payload." },
            ColumnDoc { name: "received_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_deferred_ops (id INTEGER PRIMARY KEY AUTOINCREMENT, account_id TEXT NOT NULL, sync_epoch INTEGER NOT NULL, server_seq INTEGER NOT NULL, batch_id TEXT NOT NULL, origin TEXT NOT NULL, tbl TEXT NOT NULL, row_id TEXT NOT NULL, op_kind TEXT NOT NULL, op_json TEXT NOT NULL, received_ms INTEGER NOT NULL);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_quarantine",
        app_id: "sync",
        summary: "Internal replayable quarantine for permanent remote batch failures",
        description: "Stores full ciphertext for retry after schema upgrade or manual Retry.",
        columns: &[
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "log_gen", sql_type: "INTEGER", nullable: false, description: "Relay log generation." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Batch UUID." },
            ColumnDoc { name: "server_seq", sql_type: "INTEGER", nullable: false, description: "Relay server_seq." },
            ColumnDoc { name: "origin", sql_type: "TEXT", nullable: false, description: "Origin device_id." },
            ColumnDoc { name: "ciphertext", sql_type: "BLOB", nullable: false, description: "Raw encrypted envelope bytes." },
            ColumnDoc { name: "error", sql_type: "TEXT", nullable: false, description: "Failure diagnosis." },
            ColumnDoc { name: "received_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_quarantine (account_id TEXT NOT NULL, log_gen INTEGER NOT NULL, batch_id TEXT NOT NULL, server_seq INTEGER NOT NULL, origin TEXT NOT NULL, ciphertext BLOB NOT NULL, error TEXT NOT NULL, received_ms INTEGER NOT NULL, PRIMARY KEY (account_id, log_gen, batch_id));",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_local_dead_letter",
        app_id: "sync",
        summary: "Internal local dead-letter queue for permanently rejected outbox batches",
        description: "Prevents permanent 4xx local outbox rejections from blocking FIFO push.",
        columns: &[
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Account scope." },
            ColumnDoc { name: "batch_id", sql_type: "TEXT", nullable: false, description: "Batch UUID." },
            ColumnDoc { name: "group_id", sql_type: "TEXT", nullable: true, description: "Group UUID if part of a multi-part group." },
            ColumnDoc { name: "created_hlc", sql_type: "INTEGER", nullable: false, description: "Batch HLC." },
            ColumnDoc { name: "payload_compressed", sql_type: "BLOB", nullable: false, description: "Compressed SyncBatch JSON." },
            ColumnDoc { name: "error", sql_type: "TEXT", nullable: false, description: "Relay rejection detail." },
            ColumnDoc { name: "failed_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_local_dead_letter (account_id TEXT NOT NULL, batch_id TEXT NOT NULL, group_id TEXT, created_hlc INTEGER NOT NULL, payload_compressed BLOB NOT NULL, error TEXT NOT NULL, failed_ms INTEGER NOT NULL, PRIMARY KEY (account_id, batch_id));",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "sync_rebase_buffer",
        app_id: "sync",
        summary: "Internal durable buffer preserving local unsynced edits across clock rebase",
        description: "Holds local edits preserved before adopting an authenticated rebased baseline.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Autoincrement PK." },
            ColumnDoc { name: "target_account_id", sql_type: "TEXT", nullable: false, description: "Rebased target account_id." },
            ColumnDoc { name: "payload_json", sql_type: "TEXT", nullable: false, description: "Preserved local ops JSON." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS sync_rebase_buffer (id INTEGER PRIMARY KEY AUTOINCREMENT, target_account_id TEXT NOT NULL, payload_json TEXT NOT NULL, created_ms INTEGER NOT NULL);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static SYNC_PANELS: &[PanelKindSpec] = &[PanelKindSpec {
    kind: "system.sync",
    default_arg: "status",
    title: "Device Sync",
    kind_label: "System",
    subtitle: "End-to-end encrypted multi-device state sync (Cloudflare Worker)",
    default_width_units: 5,
    launcher_visible: true,
}];

pub static SYNC_APP: AppDescriptor = AppDescriptor {
    id: "sync",
    display_name: "Device Sync",
    agent_overview: "End-to-end encrypted multi-device sync pairing roster (`sync_devices`) and synced non-secret preferences (`app_prefs`).",
    panel_kinds: SYNC_PANELS,
    tables: SYNC_TABLES,
    actions: &[],
};

// =============================================================================
// 7. Notes App Descriptor (Declarative Schema + Actions + Panels)
// =============================================================================

pub static NOTES_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "notes",
        app_id: "notes",
        summary: "Plain-Markdown personal notes (UUIDv7 PK, derived title, body <=256 KiB, revision token, Trash & tombstone timestamps)",
        description: "One row per Markdown note in `superapp.db` (UUIDv7 primary key), replicated across paired devices via per-column LWW (`LwwColumns`). Active notes have `trashed_ms IS NULL`; trashed notes have non-NULL `trashed_ms` and can be restored. Permanently deleted notes carry non-NULL `deleted_ms` (with scrubbed title/body) and are automatically hidden from `sql.query`.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Primary key (RFC 9562 UUIDv7)." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Derived automatically from first non-empty line (leading '#' stripped, <=100 chars, fallback 'Untitled')." },
            ColumnDoc { name: "body", sql_type: "TEXT", nullable: false, description: "Plain Markdown source (LF line endings, <=262144 UTF-8 bytes / 256 KiB)." },
            ColumnDoc { name: "revision", sql_type: "TEXT", nullable: false, description: "32-char lowercase hex SHA-256 prefix of `id || '\\0' || body`; pass to `notes.update` for optimistic concurrency." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Creation Unix timestamp in ms." },
            ColumnDoc { name: "updated_ms", sql_type: "INTEGER", nullable: false, description: "Last content-edit Unix timestamp in ms (preserved across trash/restore)." },
            ColumnDoc { name: "trashed_ms", sql_type: "INTEGER", nullable: true, description: "Unix ms when moved to Trash, or NULL while active." },
            ColumnDoc { name: "deleted_ms", sql_type: "INTEGER", nullable: true, description: "Permanent-delete tombstone Unix ms, or NULL while live/trashed (hidden from sql.query)." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS notes (\n    id TEXT PRIMARY KEY NOT NULL,\n    title TEXT NOT NULL DEFAULT 'Untitled',\n    body TEXT NOT NULL DEFAULT '',\n    revision TEXT NOT NULL DEFAULT '',\n    created_ms INTEGER NOT NULL DEFAULT 0,\n    updated_ms INTEGER NOT NULL DEFAULT 0,\n    trashed_ms INTEGER,\n    deleted_ms INTEGER\n);",
        read_notes: "Query active notes with `SELECT id, title, body, revision, updated_ms FROM notes WHERE trashed_ms IS NULL ORDER BY updated_ms DESC LIMIT 20`. If a long note's body is truncated by `sql.query`'s 64 KiB cap, read all pages via `notes.read(id, offset)` before calling `notes.update`. Link to notes with `[Title](superapp://panel/notes.editor/<id>)`.",
        write_policy: "Never mutate directly with SQL; use `notes.create`, `notes.update`, `notes.trash`, `notes.restore`, or `notes.permanent_delete`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &[
                "title",
                "body",
                "revision",
                "created_ms",
                "updated_ms",
                "trashed_ms",
                "deleted_ms",
            ],
            required_for_insert: &["created_ms"],
            soft_delete_col: Some("deleted_ms"),
        },
    },
    TableSchemaDoc {
        name: "notes_local_state",
        app_id: "notes",
        summary: "Device-local FTS5 dirty-tracking state for notes",
        description: "Internal local-only table flagging notes whose FTS5 index row needs incremental rebuild after sync apply.",
        columns: &[
            ColumnDoc { name: "note_id", sql_type: "TEXT", nullable: false, description: "Primary key referencing notes.id." },
            ColumnDoc { name: "fts_dirty", sql_type: "INTEGER", nullable: false, description: "1 when FTS row needs rebuild." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS notes_local_state (\n    note_id TEXT PRIMARY KEY NOT NULL,\n    fts_dirty INTEGER NOT NULL DEFAULT 1\n);",
        read_notes: "Internal; blocked from sql.query.",
        write_policy: "Managed automatically by NotesDb and SyncEngine.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "notes_fts_map",
        app_id: "notes",
        summary: "Internal integer rowid map for notes_fts",
        description: "Internal mapping between SQLite FTS5 integer rowid and UUIDv7 notes.id.",
        columns: &[
            ColumnDoc { name: "rowid_id", sql_type: "INTEGER", nullable: false, description: "Autoincrement integer rowid used by notes_fts." },
            ColumnDoc { name: "note_id", sql_type: "TEXT", nullable: false, description: "Unique UUIDv7 note id." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS notes_fts_map (\n    rowid_id INTEGER PRIMARY KEY AUTOINCREMENT,\n    note_id TEXT NOT NULL UNIQUE\n);",
        read_notes: "Internal; blocked from sql.query.",
        write_policy: "Managed automatically by NotesDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "notes_fts",
        app_id: "notes",
        summary: "Internal FTS5 full-text search index over active & trashed notes",
        description: "Internal SQLite FTS5 virtual table backing instant search in `notes.list`. Blocked from `sql.query` to preserve tombstone privacy.",
        columns: &[
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: true, description: "Indexed note title." },
            ColumnDoc { name: "body", sql_type: "TEXT", nullable: true, description: "Indexed note body." },
        ],
        ddl: "CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(title, body, tokenize = 'unicode61 remove_diacritics 2');",
        read_notes: "Internal UI search index; blocked from sql.query.",
        write_policy: "Managed automatically by NotesDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static NOTES_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "notes.create",
        app_id: "notes",
        summary: "Create a new synced Markdown note",
        description: "Creates a new DB-backed synced Markdown note (<=256 KiB UTF-8, LF-normalized). The first non-empty line automatically supplies the title. Returns `{ id, title, revision, updated_ms, panel_link }`.",
        input_schema_json: r#"{"type":"object","properties":{"body":{"type":"string","description":"Complete Markdown source (<=256 KiB UTF-8)."}},"required":["body"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "notes.read",
        app_id: "notes",
        summary: "Read a note's Markdown source and revision (64 KiB paginated)",
        description: "Reads a non-deleted note's Markdown source in 64 KiB UTF-8 pages alongside its live `revision` token. Prefer `sql.query` for discovery and normal reads; use `notes.read` when a note exceeds `sql.query`'s 64 KiB output cap. Follow `next_offset` until null and verify every page shares the same `revision` before replacing the body with `notes.update`.",
        input_schema_json: r#"{"type":"object","properties":{"id":{"type":"string","description":"UUIDv7 note id."},"offset":{"type":"integer","minimum":0,"description":"UTF-8 byte offset (default 0; use next_offset for subsequent pages)."}},"required":["id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "notes.update",
        app_id: "notes",
        summary: "Replace an active note's complete Markdown body with revision CAS",
        description: "Replaces an active (non-trashed, non-deleted) note's complete Markdown body (<=256 KiB UTF-8) only if `revision` matches the live stored note inside the write transaction. Refuses stale revisions cleanly without overwriting newer user edits. Updates derived title and timestamp, syncs across devices, and refreshes open editors live (preserving editor local undo).",
        input_schema_json: r#"{"type":"object","properties":{"id":{"type":"string","description":"UUIDv7 note id."},"body":{"type":"string","description":"Complete replacement Markdown source (<=256 KiB UTF-8); never pass only a single read page."},"revision":{"type":"string","description":"Live revision token returned by sql.query, notes.read, notes.create, or prior notes.update."}},"required":["id","body","revision"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "notes.trash",
        app_id: "notes",
        summary: "Move an active note to Trash (reversible)",
        description: "Soft-moves an active note into Trash (`trashed_ms = now`). Reversible via `notes.restore` or Trash view; synced across devices.",
        input_schema_json: r#"{"type":"object","properties":{"id":{"type":"string","description":"UUIDv7 note id."}},"required":["id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "notes.restore",
        app_id: "notes",
        summary: "Restore a trashed note back to active notes",
        description: "Restores a note currently in Trash (`trashed_ms IS NOT NULL AND deleted_ms IS NULL`) back to the active notes list.",
        input_schema_json: r#"{"type":"object","properties":{"id":{"type":"string","description":"UUIDv7 note id."}},"required":["id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "notes.permanent_delete",
        app_id: "notes",
        summary: "Permanently delete and scrub a note (irreversible; asks approval)",
        description: "Irreversibly tombstones a note (`deleted_ms = now`), scrubs its title and body across all synced devices, and purges it from search. Always pauses on an Allow/Refuse approval card with TOCTOU revision protection.",
        input_schema_json: r#"{"type":"object","properties":{"id":{"type":"string","description":"UUIDv7 note id."}},"required":["id"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
];

pub static NOTES_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "notes.list",
        default_arg: "active",
        title: "Notes",
        kind_label: "Notes",
        subtitle: "Plain-Markdown notes · @in:active @in:trash · instant FTS5 search",
        default_width_units: 4,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "notes.editor",
        default_arg: "",
        title: "Note Editor",
        kind_label: "Notes",
        subtitle: "Autosaved Markdown source editor with Read mode toggle",
        default_width_units: 6,
        launcher_visible: false,
    },
];

pub static NOTES_APP: AppDescriptor = AppDescriptor {
    id: "notes",
    display_name: "Notes",
    agent_overview: "Local-first, E2EE-synced plain-Markdown notes stored in `notes` (<=256 KiB each, title derived from first non-empty line, Trash via `trashed_ms`). Discover and read notes via `sql.query` (or `notes.read` for notes >64 KiB), mutate strictly via `notes.*` actions (passing `revision` to `notes.update`), and link to notes with `[Title](superapp://panel/notes.editor/<id>)`.",
    panel_kinds: NOTES_PANELS,
    tables: NOTES_TABLES,
    actions: NOTES_ACTIONS,
};

// =============================================================================
// 8. Terminal App Descriptor (macOS Desktop-only, Ephemeral Local PTY)
// =============================================================================

pub static TERMINAL_PANELS: &[PanelKindSpec] = &[PanelKindSpec {
    kind: "terminal.session",
    default_arg: "new",
    title: "New Terminal",
    kind_label: "Terminal",
    subtitle: "Local login shell in PTY · desktop only",
    default_width_units: 6,
    launcher_visible: true,
}];

pub static TERMINAL_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "terminal.list",
        app_id: "terminal",
        summary: "List open local terminal panels (session_id, title, cwd, status)",
        description: "Lists all currently open `terminal.session` panels across Loci with their session_id, panel_id, title, live working directory, dimensions, and running/exited status. On Android returns `available: false`.",
        input_schema_json: r#"{"type":"object","properties":{},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "terminal.read",
        app_id: "terminal",
        summary: "Read clean plain-text output tail from an open macOS terminal",
        description: "Reads bounded plain-text output (ANSI escapes stripped, soft-unwrapped) from an open terminal identified by `session_id` or `panel_id` (from `terminal.list`). Read-only; use `terminal.exec` to run commands (requires approval).",
        input_schema_json: r#"{"type":"object","properties":{"session_id":{"type":"string","description":"Terminal session_id from terminal.list (preferred)."},"panel_id":{"type":"integer","description":"Numeric PanelId from terminal.list or panels.list."},"tail_lines":{"type":"integer","minimum":1,"maximum":1000,"description":"Number of trailing lines to return (default 200, max 1000)."},"max_bytes":{"type":"integer","minimum":256,"maximum":65536,"description":"Maximum UTF-8 bytes to return (default 32768, max 65536)."},"screen_only":{"type":"boolean","description":"When true, read only the visible screen instead of scrollback + screen (default false)."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "terminal.exec",
        app_id: "terminal",
        summary: "Run a shell command in an open macOS terminal and return its output (requires user approval)",
        description: "Executes `command` directly inside an open local macOS terminal identified by `session_id` or `panel_id` (from `terminal.list` or `terminal.open`), waits up to `wait_ms` for output to settle, and returns the bounded plain-text output tail. Requires explicit user approval first. Refuses when the terminal has exited, is running a full-screen alternate-screen TUI (like nvim/btop), or is awaiting password input; open a fresh shell via `terminal.open` first if needed. Desktop-only (macOS).",
        input_schema_json: r#"{"type":"object","properties":{"session_id":{"type":"string","description":"Terminal session_id from terminal.list or terminal.open (preferred)."},"panel_id":{"type":"integer","description":"Numeric PanelId from terminal.list or panels.list."},"command":{"type":"string","minLength":1,"maxLength":8192,"description":"Shell command line to run in the terminal."},"enter":{"type":"boolean","description":"Whether to press Enter after typing command (default true)."},"wait_ms":{"type":"integer","minimum":0,"maximum":30000,"description":"Maximum milliseconds to wait for command output to settle before returning (default 5000, max 30000)."},"tail_lines":{"type":"integer","minimum":1,"maximum":1000,"description":"Number of trailing lines to return (default 200, max 1000)."},"max_bytes":{"type":"integer","minimum":256,"maximum":65536,"description":"Maximum UTF-8 bytes to return (default 32768, max 65536)."}},"required":["command"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "terminal.open",
        app_id: "terminal",
        summary: "Open a new interactive local terminal panel for the user (macOS only)",
        description: "Opens a fresh `terminal.session` panel running the user's default login shell (optionally starting in `cwd` if it is an existing directory). Placement defaults to `sidebar` (or `new_locus`). Desktop-only (macOS).",
        input_schema_json: r#"{"type":"object","properties":{"cwd":{"type":"string","description":"Optional existing directory path for the new shell (defaults to $HOME)."},"target":{"type":"string","enum":["sidebar","new_locus"],"description":"Where to place the terminal panel (default 'sidebar')."},"focus":{"type":"boolean","description":"Whether to focus the new terminal immediately (default true)."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
];

pub static TERMINAL_APP: AppDescriptor = AppDescriptor {
    id: "terminal",
    display_name: "Terminal",
    agent_overview: "Local ephemeral macOS login shells running in real PTYs (no SQLite tables, never synced, desktop-only). Use `terminal.list` and `terminal.read` to inspect open terminal output, `terminal.open` to open a new shell, and `terminal.exec` (asks user approval) to run commands inside an open terminal; agents cannot close terminals.",
    panel_kinds: TERMINAL_PANELS,
    tables: &[],
    actions: TERMINAL_ACTIONS,
};

// =============================================================================
// 9. Calendar App Descriptor (Declarative Schema + Typed Actions)
// =============================================================================

pub static CALENDAR_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "calendar_sources",
        app_id: "calendar",
        summary: "Connected Google calendars with access roles, timezones, Meet support, and visibility",
        description: "One row per remote calendar under a Calendar-enabled Google account. `visible` is a local display filter only and does NOT exclude owned calendars from FreeBusy checks.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "UUIDv7 primary key." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "FK -> accounts.id." },
            ColumnDoc { name: "remote_id", sql_type: "TEXT", nullable: false, description: "Provider calendar ID (e.g. 'primary' or group calendar email)." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Calendar display title." },
            ColumnDoc { name: "time_zone", sql_type: "TEXT", nullable: false, description: "IANA time zone (e.g. 'Europe/Berlin')." },
            ColumnDoc { name: "access_role", sql_type: "TEXT", nullable: false, description: "'owner' | 'writer' | 'reader' | 'freeBusyReader'." },
            ColumnDoc { name: "is_primary", sql_type: "INTEGER", nullable: false, description: "1 for the account's primary calendar." },
            ColumnDoc { name: "supports_meet", sql_type: "INTEGER", nullable: false, description: "1 if Google Meet conference creation is supported." },
            ColumnDoc { name: "visible", sql_type: "INTEGER", nullable: false, description: "1 if shown in Time-Grid/Agenda/Month views." },
            ColumnDoc { name: "active", sql_type: "INTEGER", nullable: false, description: "1 if still present on server." },
            ColumnDoc { name: "last_synced_at", sql_type: "INTEGER", nullable: false, description: "Unix ms timestamp of last successful sync." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Most recent sync error on this calendar, or NULL." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_sources (id TEXT PRIMARY KEY, account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, remote_id TEXT NOT NULL, title TEXT NOT NULL, time_zone TEXT NOT NULL DEFAULT 'UTC', access_role TEXT NOT NULL DEFAULT 'reader', is_primary INTEGER NOT NULL DEFAULT 0, supports_meet INTEGER NOT NULL DEFAULT 0, visible INTEGER NOT NULL DEFAULT 1, active INTEGER NOT NULL DEFAULT 1, last_synced_at INTEGER NOT NULL DEFAULT 0, last_error TEXT, UNIQUE(account_id, remote_id));",
        read_notes: "Filter `active = 1` and join `accounts` where `accounts.calendar_enabled = 1`. Writable sources have `access_role IN ('owner', 'writer')`.",
        write_policy: "Synced from Google Calendar. Use `calendar.sync` to refresh.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_events",
        app_id: "calendar",
        summary: "Cached expanded calendar event occurrences with IANA zones, attendees, RSVP, video links, and ETags",
        description: "One row per expanded event occurrence scoped to `(source_id, remote_id)`. Cross-account duplicates keep separate rows and responses. Missing dates outside `calendar_sync_state` are never evidence of free time.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Stable primary key; pass as `event_id` to calendar.* actions." },
            ColumnDoc { name: "source_id", sql_type: "TEXT", nullable: false, description: "FK -> calendar_sources.id." },
            ColumnDoc { name: "remote_id", sql_type: "TEXT", nullable: false, description: "Provider event/occurrence ID." },
            ColumnDoc { name: "ical_uid", sql_type: "TEXT", nullable: false, description: "RFC 5545 iCalUID (shared across attendee copies; NOT unique across accounts)." },
            ColumnDoc { name: "recurring_event_id", sql_type: "TEXT", nullable: true, description: "Master recurring event remote_id if this row is a series instance." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Event summary/title." },
            ColumnDoc { name: "start_ms", sql_type: "INTEGER", nullable: false, description: "Occurrence start Unix timestamp in ms." },
            ColumnDoc { name: "end_ms", sql_type: "INTEGER", nullable: false, description: "Occurrence end Unix timestamp in ms." },
            ColumnDoc { name: "start_date", sql_type: "TEXT", nullable: false, description: "Local start date YYYY-MM-DD." },
            ColumnDoc { name: "end_date", sql_type: "TEXT", nullable: false, description: "Exclusive end date YYYY-MM-DD for all-day events, or local end date for timed events." },
            ColumnDoc { name: "all_day", sql_type: "INTEGER", nullable: false, description: "1 for all-day events, 0 for timed events." },
            ColumnDoc { name: "event_tz", sql_type: "TEXT", nullable: false, description: "Event IANA time zone." },
            ColumnDoc { name: "location", sql_type: "TEXT", nullable: false, description: "Location text or meeting URL." },
            ColumnDoc { name: "description_plain", sql_type: "TEXT", nullable: false, description: "Plain-text description." },
            ColumnDoc { name: "description_html", sql_type: "TEXT", nullable: false, description: "Raw HTML description from provider." },
            ColumnDoc { name: "description_doc_json", sql_type: "TEXT", nullable: true, description: "Cached sanitized RichDoc JSON." },
            ColumnDoc { name: "doc_version", sql_type: "INTEGER", nullable: false, description: "Parser version stamp." },
            ColumnDoc { name: "organizer_email", sql_type: "TEXT", nullable: false, description: "Organizer email address." },
            ColumnDoc { name: "organizer_name", sql_type: "TEXT", nullable: false, description: "Organizer display name." },
            ColumnDoc { name: "attendees_json", sql_type: "TEXT", nullable: false, description: "JSON array of attendees with responseStatus, optional, organizer, self." },
            ColumnDoc { name: "guests_search", sql_type: "TEXT", nullable: false, description: "Denormalized attendee names/emails for search." },
            ColumnDoc { name: "self_response", sql_type: "TEXT", nullable: false, description: "'needsAction' | 'accepted' | 'tentative' | 'declined' | ''." },
            ColumnDoc { name: "status", sql_type: "TEXT", nullable: false, description: "'confirmed' | 'tentative' | 'cancelled'." },
            ColumnDoc { name: "event_type", sql_type: "TEXT", nullable: false, description: "'default' | 'outOfOffice' | 'focusTime' | 'workingLocation' | 'birthday'." },
            ColumnDoc { name: "visibility", sql_type: "TEXT", nullable: false, description: "'default' | 'public' | 'private' | 'confidential'." },
            ColumnDoc { name: "transparency", sql_type: "TEXT", nullable: false, description: "'opaque' (busy) or 'transparent' (free)." },
            ColumnDoc { name: "video_url", sql_type: "TEXT", nullable: true, description: "Detected https:// conference URL (Meet/Zoom/Teams/Jitsi/Webex/Whereby)." },
            ColumnDoc { name: "video_provider", sql_type: "TEXT", nullable: true, description: "Detected conference provider label." },
            ColumnDoc { name: "html_link", sql_type: "TEXT", nullable: true, description: "Google Calendar web URL." },
            ColumnDoc { name: "etag", sql_type: "TEXT", nullable: false, description: "Provider ETag required by calendar.update_event / calendar.delete_event." },
            ColumnDoc { name: "raw_json", sql_type: "TEXT", nullable: false, description: "Raw Google Calendar event JSON preserving unexposed fields." },
            ColumnDoc { name: "active", sql_type: "INTEGER", nullable: false, description: "1 for live occurrences inside cached window." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_events (id TEXT PRIMARY KEY, source_id TEXT NOT NULL REFERENCES calendar_sources(id) ON DELETE CASCADE, remote_id TEXT NOT NULL, ical_uid TEXT NOT NULL DEFAULT '', recurring_event_id TEXT, title TEXT NOT NULL DEFAULT '', start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL, start_date TEXT NOT NULL, end_date TEXT NOT NULL, all_day INTEGER NOT NULL DEFAULT 0, event_tz TEXT NOT NULL DEFAULT 'UTC', location TEXT NOT NULL DEFAULT '', description_plain TEXT NOT NULL DEFAULT '', description_html TEXT NOT NULL DEFAULT '', description_doc_json TEXT, doc_version INTEGER NOT NULL DEFAULT 1, organizer_email TEXT NOT NULL DEFAULT '', organizer_name TEXT NOT NULL DEFAULT '', attendees_json TEXT NOT NULL DEFAULT '[]', guests_search TEXT NOT NULL DEFAULT '', self_response TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'confirmed', event_type TEXT NOT NULL DEFAULT 'default', visibility TEXT NOT NULL DEFAULT 'default', transparency TEXT NOT NULL DEFAULT 'opaque', video_url TEXT, video_provider TEXT, html_link TEXT, etag TEXT NOT NULL DEFAULT '', raw_json TEXT NOT NULL DEFAULT '{}', active INTEGER NOT NULL DEFAULT 1, UNIQUE(source_id, remote_id));",
        read_notes: "Check `calendar_sync_state` before assuming a distant date has been fetched; call `calendar.ensure_range` if dates lie outside `[window_start_ms, window_end_ms]`. Join `calendar_sources` on `source_id`.",
        write_policy: "Never mutate directly. Use `calendar.create_draft`/`calendar.commit_draft`, `calendar.create_event`, `calendar.update_event`, `calendar.delete_event`, or `calendar.respond`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_events_fts",
        app_id: "calendar",
        summary: "FTS5 full-text search index over calendar event titles, locations, descriptions, and participants",
        description: "SQLite FTS5 index synced by triggers on `calendar_events`.",
        columns: &[
            ColumnDoc { name: "event_id", sql_type: "TEXT", nullable: false, description: "UNINDEXED FK -> calendar_events.id." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: true, description: "Indexed title." },
            ColumnDoc { name: "location", sql_type: "TEXT", nullable: true, description: "Indexed location." },
            ColumnDoc { name: "description_plain", sql_type: "TEXT", nullable: true, description: "Indexed description." },
            ColumnDoc { name: "organizer_name", sql_type: "TEXT", nullable: true, description: "Indexed organizer name." },
            ColumnDoc { name: "organizer_email", sql_type: "TEXT", nullable: true, description: "Indexed organizer email." },
            ColumnDoc { name: "guests_search", sql_type: "TEXT", nullable: true, description: "Indexed guest names & emails." },
        ],
        ddl: "CREATE VIRTUAL TABLE IF NOT EXISTS calendar_events_fts USING fts5(event_id UNINDEXED, title, location, description_plain, organizer_name, organizer_email, guests_search);",
        read_notes: "Query with `calendar_events_fts MATCH '...'` and join `calendar_events.id = calendar_events_fts.event_id`.",
        write_policy: "Maintained automatically by `CalendarDb`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_drafts",
        app_id: "calendar",
        summary: "Persistent local calendar event drafts with revision tracking and conflict state",
        description: "Local drafts never send invitations until explicitly committed via `calendar.commit_draft` or UI Save.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "UUIDv7 primary key." },
            ColumnDoc { name: "source_id", sql_type: "TEXT", nullable: false, description: "Target writable calendar_sources.id." },
            ColumnDoc { name: "event_id", sql_type: "TEXT", nullable: true, description: "Existing calendar_events.id if editing, NULL if creating." },
            ColumnDoc { name: "revision", sql_type: "INTEGER", nullable: false, description: "Monotonic local revision number required by `calendar.commit_draft`." },
            ColumnDoc { name: "form_json", sql_type: "TEXT", nullable: false, description: "Serialized CalendarDraftForm JSON." },
            ColumnDoc { name: "base_etag", sql_type: "TEXT", nullable: false, description: "ETag captured when edit draft opened." },
            ColumnDoc { name: "base_raw_json", sql_type: "TEXT", nullable: false, description: "Base event raw JSON for field preservation." },
            ColumnDoc { name: "state", sql_type: "TEXT", nullable: false, description: "'draft' | 'saving' | 'saved' | 'conflict' | 'failed'." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Last validation/conflict/API error." },
            ColumnDoc { name: "updated_at", sql_type: "INTEGER", nullable: false, description: "Unix ms last edit timestamp." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_drafts (id TEXT PRIMARY KEY, source_id TEXT NOT NULL, event_id TEXT, revision INTEGER NOT NULL DEFAULT 1, form_json TEXT NOT NULL, base_etag TEXT NOT NULL DEFAULT '', base_raw_json TEXT NOT NULL DEFAULT '{}', state TEXT NOT NULL DEFAULT 'draft', last_error TEXT, updated_at INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Inspect draft `revision` and `state` before calling `calendar.commit_draft`.",
        write_policy: "Use `calendar.create_draft`, `calendar.update_draft`, `calendar.discard_draft`, `calendar.commit_draft`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_pending_ops",
        app_id: "calendar",
        summary: "Durable outgoing Google Calendar writes with idempotent client IDs and conflict/retry state",
        description: "Queueing an operation is NOT completion; inspect `state` (`pending` | `running` | `done` | `failed` | `conflict`).",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "UUIDv7 primary key." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "FK -> accounts.id." },
            ColumnDoc { name: "source_id", sql_type: "TEXT", nullable: false, description: "Target calendar_sources.id." },
            ColumnDoc { name: "draft_id", sql_type: "TEXT", nullable: true, description: "Linked calendar_drafts.id if any." },
            ColumnDoc { name: "event_id", sql_type: "TEXT", nullable: true, description: "Linked calendar_events.id if any." },
            ColumnDoc { name: "op_kind", sql_type: "TEXT", nullable: false, description: "'create' | 'update' | 'split_following' | 'delete' | 'rsvp'." },
            ColumnDoc { name: "client_event_id", sql_type: "TEXT", nullable: false, description: "Deterministic base32hex Google event ID for idempotent create retries." },
            ColumnDoc { name: "split_event_id", sql_type: "TEXT", nullable: false, description: "Deterministic replacement series ID for partial `following` split retries." },
            ColumnDoc { name: "payload_json", sql_type: "TEXT", nullable: false, description: "Operation payload JSON." },
            ColumnDoc { name: "base_etag", sql_type: "TEXT", nullable: false, description: "Expected server ETag for If-Match." },
            ColumnDoc { name: "effect_id", sql_type: "INTEGER", nullable: true, description: "Originating EffectLog ID if any." },
            ColumnDoc { name: "state", sql_type: "TEXT", nullable: false, description: "'pending' | 'running' | 'done' | 'failed' | 'conflict'." },
            ColumnDoc { name: "uncertain", sql_type: "INTEGER", nullable: false, description: "1 if a network error happened after transmission so outcome is uncertain." },
            ColumnDoc { name: "attempts", sql_type: "INTEGER", nullable: false, description: "Delivery attempts count." },
            ColumnDoc { name: "next_retry_at", sql_type: "INTEGER", nullable: false, description: "Unix ms next automatic retry time." },
            ColumnDoc { name: "result_json", sql_type: "TEXT", nullable: false, description: "Provider response summary JSON." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Last failure or conflict message." },
            ColumnDoc { name: "updated_at", sql_type: "INTEGER", nullable: false, description: "Unix ms last update." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_pending_ops (id TEXT PRIMARY KEY, account_id TEXT NOT NULL, source_id TEXT NOT NULL, draft_id TEXT, event_id TEXT, op_kind TEXT NOT NULL, client_event_id TEXT NOT NULL DEFAULT '', split_event_id TEXT NOT NULL DEFAULT '', payload_json TEXT NOT NULL, base_etag TEXT NOT NULL DEFAULT '', effect_id INTEGER, state TEXT NOT NULL DEFAULT 'pending', uncertain INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0, next_retry_at INTEGER NOT NULL DEFAULT 0, result_json TEXT NOT NULL DEFAULT '{}', last_error TEXT, updated_at INTEGER NOT NULL DEFAULT 0);",
        read_notes: "Check `state` after `calendar.create_event`/`calendar.update_event`/`calendar.commit_draft` to verify Google accepted the write.",
        write_policy: "Managed by `CalendarEngine`; retry failed ops via `calendar.retry_op`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_sync_state",
        app_id: "calendar",
        summary: "Singleton rolling date coverage window and refresh generation status for cached events",
        description: "Tracks `[window_start_ms, window_end_ms]` fetched across active calendars. If `requested_gen > completed_gen`, background sync is still loading.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "INTEGER", nullable: false, description: "Always 1." },
            ColumnDoc { name: "window_start_ms", sql_type: "INTEGER", nullable: false, description: "Cached window start Unix ms." },
            ColumnDoc { name: "window_end_ms", sql_type: "INTEGER", nullable: false, description: "Cached window end Unix ms." },
            ColumnDoc { name: "requested_gen", sql_type: "INTEGER", nullable: false, description: "Requested sync generation." },
            ColumnDoc { name: "completed_gen", sql_type: "INTEGER", nullable: false, description: "Last completed sync generation." },
            ColumnDoc { name: "last_synced_at", sql_type: "INTEGER", nullable: false, description: "Unix ms timestamp of last full window completion." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Last top-level calendar sync error." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_sync_state (id INTEGER PRIMARY KEY CHECK(id = 1), window_start_ms INTEGER NOT NULL DEFAULT 0, window_end_ms INTEGER NOT NULL DEFAULT 0, requested_gen INTEGER NOT NULL DEFAULT 0, completed_gen INTEGER NOT NULL DEFAULT 0, last_synced_at INTEGER NOT NULL DEFAULT 0, last_error TEXT);",
        read_notes: "Always verify target dates fall within `[window_start_ms, window_end_ms]` and `completed_gen >= requested_gen`.",
        write_policy: "Managed by `CalendarEngine`; expand range via `calendar.ensure_range`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "calendar_availability",
        app_id: "calendar",
        summary: "FreeBusy query results with per-participant coverage, errors, busy blocks, and freshness",
        description: "Stores results of `calendar.check_availability` (Google FreeBusy across connected accounts). Missing/unknown availability NEVER means free; results older than 5 minutes are stale.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "UUIDv7 primary key." },
            ColumnDoc { name: "draft_id", sql_type: "TEXT", nullable: false, description: "Linked calendar_drafts.id (or empty for ad-hoc queries)." },
            ColumnDoc { name: "account_id", sql_type: "TEXT", nullable: false, description: "Primary querying accounts.id." },
            ColumnDoc { name: "request_json", sql_type: "TEXT", nullable: false, description: "Immutable queried parameters (date, window, duration, zone, guests)." },
            ColumnDoc { name: "coverage_json", sql_type: "TEXT", nullable: false, description: "Per-participant coverage (`checked`|`unknown`|`error`), busy intervals, and which account succeeded." },
            ColumnDoc { name: "slots_json", sql_type: "TEXT", nullable: false, description: "Suggested 15-min snapped open intervals." },
            ColumnDoc { name: "details_json", sql_type: "TEXT", nullable: false, description: "Optional background-loaded shared event titles/locations for busy blocks." },
            ColumnDoc { name: "state", sql_type: "TEXT", nullable: false, description: "'pending' | 'ready' | 'failed'." },
            ColumnDoc { name: "checked_at", sql_type: "INTEGER", nullable: false, description: "Unix ms when Google FreeBusy responded." },
            ColumnDoc { name: "last_error", sql_type: "TEXT", nullable: true, description: "Top-level error if query failed." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS calendar_availability (id TEXT PRIMARY KEY, draft_id TEXT NOT NULL DEFAULT '', account_id TEXT NOT NULL, request_json TEXT NOT NULL, coverage_json TEXT NOT NULL DEFAULT '[]', slots_json TEXT NOT NULL DEFAULT '[]', details_json TEXT NOT NULL DEFAULT '{}', state TEXT NOT NULL DEFAULT 'pending', checked_at INTEGER NOT NULL DEFAULT 0, last_error TEXT);",
        read_notes: "Inspect `coverage_json` and `checked_at` (5-min freshness limit) before proposing slots to the user.",
        write_policy: "Created via `calendar.check_availability`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static CALENDAR_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "calendar.grid",
        default_arg: "default",
        title: "Calendar",
        kind_label: "Calendar",
        subtitle: "Time-grid schedule (1–7 days / week) · drag to create or reschedule",
        default_width_units: 8,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "calendar.agenda",
        default_arg: "upcoming",
        title: "Calendar · Agenda",
        kind_label: "Calendar",
        subtitle: "Date-grouped upcoming timeline · @calendar: @with: @video @invited",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "calendar.month",
        default_arg: "current",
        title: "Calendar · Month",
        kind_label: "Calendar",
        subtitle: "Monday-first 6-week calendar overview",
        default_width_units: 7,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "calendar.event",
        default_arg: "",
        title: "Event",
        kind_label: "Calendar",
        subtitle: "Event details, universal video call join, attendees & RSVP",
        default_width_units: 5,
        launcher_visible: false,
    },
    PanelKindSpec {
        kind: "calendar.draft",
        default_arg: "new",
        title: "New Event",
        kind_label: "Calendar",
        subtitle: "Create or edit calendar event draft (local until saved)",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "calendar.availability",
        default_arg: "",
        title: "Find a Time",
        kind_label: "Calendar",
        subtitle: "Multi-account Google FreeBusy availability tracks",
        default_width_units: 6,
        launcher_visible: false,
    },
    PanelKindSpec {
        kind: "calendar.sources",
        default_arg: "all",
        title: "Calendars",
        kind_label: "Calendar",
        subtitle: "Connected Google calendars, access roles, visibility & sync status",
        default_width_units: 5,
        launcher_visible: true,
    },
];

pub static CALENDAR_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "calendar.sync",
        app_id: "calendar",
        summary: "Refresh Google calendars and cached events",
        description: "Triggers an immediate background Google Calendar v3 sync for one account_id or all calendar-enabled accounts.",
        input_schema_json: r#"{"type":"object","properties":{"account_id":{"type":"string"}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.ensure_range",
        app_id: "calendar",
        summary: "Expand cached event date coverage to include [start_date, end_date]",
        description: "Ensures calendar_sync_state covers start_date..end_date (YYYY-MM-DD). Returns current coverage and whether background loading is still in progress.",
        input_schema_json: r#"{"type":"object","properties":{"start_date":{"type":"string"},"end_date":{"type":"string"}},"required":["start_date","end_date"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.create_draft",
        app_id: "calendar",
        summary: "Prepare a persistent local calendar draft (does NOT notify guests)",
        description: "Creates a local draft in calendar_drafts (for a new event, editing an existing event_id, or duplicating) and opens calendar.draft. Never sends invitations until committed.",
        input_schema_json: r#"{"type":"object","properties":{"source_id":{"type":"string"},"event_id":{"type":"string"},"duplicate_from_id":{"type":"string"},"title":{"type":"string"},"start":{"type":"string"},"end":{"type":"string"},"zone":{"type":"string"},"all_day":{"type":"boolean"},"guests":{"type":"string"},"location":{"type":"string"},"notes":{"type":"string"},"meet":{"type":"boolean"},"recurrence":{"type":"string"},"scope":{"type":"string","enum":["this","all","following"]},"busy":{"type":"boolean"},"visibility":{"type":"string","enum":["default","public","private","confidential"]},"reminders":{"type":"string"},"notify":{"type":"boolean"}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.update_draft",
        app_id: "calendar",
        summary: "Revise an existing local calendar draft by draft_id + revision",
        description: "Updates fields on an existing local draft in calendar_drafts. Requires exact current revision to prevent stale overwrites.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string"},"revision":{"type":"integer"},"title":{"type":"string"},"source_id":{"type":"string"},"start":{"type":"string"},"end":{"type":"string"},"zone":{"type":"string"},"all_day":{"type":"boolean"},"guests":{"type":"string"},"location":{"type":"string"},"notes":{"type":"string"},"meet":{"type":"boolean"},"recurrence":{"type":"string"},"scope":{"type":"string","enum":["this","all","following"]},"busy":{"type":"boolean"},"visibility":{"type":"string","enum":["default","public","private","confidential"]},"reminders":{"type":"string"},"notify":{"type":"boolean"}},"required":["draft_id","revision"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.discard_draft",
        app_id: "calendar",
        summary: "Discard a local unsent calendar draft",
        description: "Deletes a local calendar_drafts row without modifying any remote Google Calendar event.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string"}},"required":["draft_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.check_availability",
        app_id: "calendar",
        summary: "Check Google FreeBusy availability across guests and owned calendars",
        description: "Queries Google FreeBusy (max 14 days, 50 calendars) across connected accounts with automatic cross-account guest fallback. Unknown/denied calendars never mean free. Opens calendar.availability when draft_id is provided.",
        input_schema_json: r#"{"type":"object","properties":{"account_id":{"type":"string"},"draft_id":{"type":"string"},"date":{"type":"string"},"window_start":{"type":"string"},"window_end":{"type":"string"},"duration_mins":{"type":"integer","minimum":15,"maximum":480},"zone":{"type":"string"},"guests":{"type":"array","items":{"type":"string"}}},"required":["account_id","date","duration_mins","zone","guests"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.apply_availability_slot",
        app_id: "calendar",
        summary: "Apply a checked FreeBusy time slot to its linked local draft",
        description: "Updates start/end on the draft linked to a fresh (<5 min) calendar_availability result. Does not commit to Google.",
        input_schema_json: r#"{"type":"object","properties":{"availability_id":{"type":"string"},"start_hm":{"type":"string"},"duration_mins":{"type":"integer","minimum":15,"maximum":480}},"required":["availability_id","start_hm","duration_mins"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::CoreShell,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.create_event",
        app_id: "calendar",
        summary: "Create an event directly on a writable Google calendar (may notify guests)",
        description: "Validates inputs, saves a local draft, and queues an idempotent Google Calendar create operation. Requires explicit writable source_id, title, start, end, IANA zone, and notify boolean. Inspect calendar_pending_ops until state is 'done' or 'failed'.",
        input_schema_json: r#"{"type":"object","properties":{"source_id":{"type":"string"},"title":{"type":"string"},"start":{"type":"string"},"end":{"type":"string"},"zone":{"type":"string"},"all_day":{"type":"boolean"},"guests":{"type":"string"},"location":{"type":"string"},"notes":{"type":"string"},"meet":{"type":"boolean"},"recurrence":{"type":"string"},"busy":{"type":"boolean"},"visibility":{"type":"string","enum":["default","public","private","confidential"]},"reminders":{"type":"string"},"notify":{"type":"boolean"}},"required":["source_id","title","start","end","zone","notify"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.commit_draft",
        app_id: "calendar",
        summary: "Save an exact reviewed local draft revision to Google Calendar",
        description: "Queues the Google Calendar create/update write for draft_id at exact revision (rejecting stale revisions). May notify guests.",
        input_schema_json: r#"{"type":"object","properties":{"draft_id":{"type":"string"},"revision":{"type":"integer"}},"required":["draft_id","revision"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.update_event",
        app_id: "calendar",
        summary: "Patch an existing Google Calendar event by event_id + etag",
        description: "Updates only specified fields via Google PATCH with If-Match etag, preserving unexposed provider fields. Requires explicit scope ('this'|'all'|'following') and notify boolean.",
        input_schema_json: r#"{"type":"object","properties":{"event_id":{"type":"string"},"etag":{"type":"string"},"scope":{"type":"string","enum":["this","all","following"]},"notify":{"type":"boolean"},"title":{"type":"string"},"start":{"type":"string"},"end":{"type":"string"},"zone":{"type":"string"},"all_day":{"type":"boolean"},"guests":{"type":"string"},"location":{"type":"string"},"notes":{"type":"string"},"meet":{"type":"boolean"},"recurrence":{"type":"string"},"busy":{"type":"boolean"},"visibility":{"type":"string","enum":["default","public","private","confidential"]},"reminders":{"type":"string"}},"required":["event_id","etag","scope","notify"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.delete_event",
        app_id: "calendar",
        summary: "Delete or cancel a Google Calendar event by event_id + etag",
        description: "Deletes an event occurrence or series with explicit scope ('this'|'all'|'following') and notify boolean. Organizer cancels; non-organizer removes own copy.",
        input_schema_json: r#"{"type":"object","properties":{"event_id":{"type":"string"},"etag":{"type":"string"},"scope":{"type":"string","enum":["this","all","following"]},"notify":{"type":"boolean"}},"required":["event_id","etag","scope","notify"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.respond",
        app_id: "calendar",
        summary: "Send an RSVP response (accepted / tentative / declined) for an event",
        description: "Updates the connected account's own attendee responseStatus on Google Calendar via PATCH while preserving all other attendees.",
        input_schema_json: r#"{"type":"object","properties":{"event_id":{"type":"string"},"response":{"type":"string","enum":["accepted","tentative","declined"]}},"required":["event_id","response"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "calendar.retry_op",
        app_id: "calendar",
        summary: "Retry a failed or uncertain calendar_pending_ops write with its original ID",
        description: "Re-queues a retryable failed/uncertain Google Calendar operation using its original idempotent client/split ID. Refuses 412 ETag conflicts.",
        input_schema_json: r#"{"type":"object","properties":{"op_id":{"type":"string"}},"required":["op_id"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
];

pub static CALENDAR_APP: AppDescriptor = AppDescriptor {
    id: "calendar",
    display_name: "Calendar",
    agent_overview: "Google Calendar v3 sources, cached event occurrences, persistent local drafts, durable pending writes, and multi-account FreeBusy availability. Read via `sql.query`; check `calendar_sync_state` before assuming distant dates are free; unknown availability never means free; all external mutations require typed `calendar.*` actions.",
    panel_kinds: CALENDAR_PANELS,
    tables: CALENDAR_TABLES,
    actions: CALENDAR_ACTIONS,
};

// =============================================================================
// 10. RSS Reader App Descriptor
// =============================================================================

pub static RSS_TABLES: &[TableSchemaDoc] = &[
    TableSchemaDoc {
        name: "rss_feeds",
        app_id: "rss",
        summary: "Subscribed RSS/Atom/JSON feeds (replicated across devices via E2EE LwwColumns)",
        description: "User feed subscriptions. `subscribed = 1` means active; `subscribed = 0` retains local cache and read marks for undo/re-subscribe. Keyed deterministically by `sha256(canonical_url)[..32]`.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Deterministic 32-char lowercase hex feed ID (`sha256(url)[..32]`)." },
            ColumnDoc { name: "url", sql_type: "TEXT", nullable: false, description: "Canonical http(s) feed URL with fragment stripped." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Initial / OPML / discovered display title." },
            ColumnDoc { name: "subscribed", sql_type: "INTEGER", nullable: false, description: "1 = active subscription, 0 = soft-unsubscribed." },
            ColumnDoc { name: "created_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms first subscribed." },
            ColumnDoc { name: "updated_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms last subscription state change." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_feeds (\n    id TEXT PRIMARY KEY NOT NULL,\n    url TEXT NOT NULL DEFAULT '' UNIQUE,\n    title TEXT NOT NULL DEFAULT '',\n    subscribed INTEGER NOT NULL DEFAULT 1,\n    created_ms INTEGER NOT NULL DEFAULT 0,\n    updated_ms INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Join `rss_feed_state s ON s.feed_id = rss_feeds.id` for display title `COALESCE(NULLIF(s.fetched_title,''), NULLIF(rss_feeds.title,''), rss_feeds.url)` and refresh errors. Filter `subscribed = 1` for active feeds.",
        write_policy: "Mutate only via `rss.subscribe`, `rss.unsubscribe`, or `rss.import_opml`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &["url", "title", "subscribed", "created_ms", "updated_ms"],
            required_for_insert: &["url", "subscribed"],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "rss_feed_state",
        app_id: "rss",
        summary: "Device-local RSS refresh bookkeeping (fetched title, last check, HTTP validators, error)",
        description: "Per-device refresh status for each feed in `rss_feeds`. Not replicated across devices.",
        columns: &[
            ColumnDoc { name: "feed_id", sql_type: "TEXT", nullable: false, description: "FK -> rss_feeds.id." },
            ColumnDoc { name: "fetched_title", sql_type: "TEXT", nullable: false, description: "Latest title returned by the publisher feed." },
            ColumnDoc { name: "checked_ms", sql_type: "INTEGER", nullable: true, description: "Last refresh completion Unix ms (NULL = never fetched)." },
            ColumnDoc { name: "error", sql_type: "TEXT", nullable: false, description: "Empty if healthy; non-empty last refresh error." },
            ColumnDoc { name: "etag", sql_type: "TEXT", nullable: false, description: "HTTP ETag validator." },
            ColumnDoc { name: "last_modified", sql_type: "TEXT", nullable: false, description: "HTTP Last-Modified validator." },
            ColumnDoc { name: "requested_seq", sql_type: "INTEGER", nullable: false, description: "Monotonic manual/wake refresh request counter." },
            ColumnDoc { name: "completed_seq", sql_type: "INTEGER", nullable: false, description: "Last completed refresh sequence." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_feed_state (\n    feed_id TEXT PRIMARY KEY NOT NULL REFERENCES rss_feeds(id),\n    fetched_title TEXT NOT NULL DEFAULT '',\n    checked_ms INTEGER,\n    error TEXT NOT NULL DEFAULT '',\n    etag TEXT NOT NULL DEFAULT '',\n    last_modified TEXT NOT NULL DEFAULT '',\n    requested_seq INTEGER NOT NULL DEFAULT 0,\n    completed_seq INTEGER NOT NULL DEFAULT -1\n);",
        read_notes: "LEFT JOIN against `rss_feeds` (`s.error <> ''` finds failed feeds).",
        write_policy: "Managed automatically by RssEngine; trigger refreshes via `rss.refresh`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "rss_articles",
        app_id: "rss",
        summary: "Device-local cached RSS/Atom/JSON articles sorted oldest-first by published_ms",
        description: "Cached feed articles retained even after publishers drop them from rolling feeds. `id` equals `rss_seen.id` (`sha256(feed_url || '\\0' || guid)`), enabling cross-device `superapp://panel/rss.article/<id>` deep links.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Deterministic 64-char hex article ID (`sha256(feed_url || '\\0' || guid)`)." },
            ColumnDoc { name: "feed_id", sql_type: "TEXT", nullable: false, description: "FK -> rss_feeds.id." },
            ColumnDoc { name: "guid", sql_type: "TEXT", nullable: false, description: "Publisher entry GUID or deterministic permalink/content fallback." },
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "Cleaned article title." },
            ColumnDoc { name: "url", sql_type: "TEXT", nullable: false, description: "Publisher permalink (preserving #fragment)." },
            ColumnDoc { name: "author", sql_type: "TEXT", nullable: false, description: "Article or feed author name(s)." },
            ColumnDoc { name: "published_ms", sql_type: "INTEGER", nullable: false, description: "Publication Unix ms (or first local fetched_ms if omitted)." },
            ColumnDoc { name: "fetched_ms", sql_type: "INTEGER", nullable: false, description: "First local retrieval Unix ms." },
            ColumnDoc { name: "snippet", sql_type: "TEXT", nullable: false, description: "Single-line plain text excerpt (<= 240 chars)." },
            ColumnDoc { name: "body_text", sql_type: "TEXT", nullable: false, description: "Extracted plain text body (use `rss.read_article` if truncated by 64 KiB sql.query cap)." },
            ColumnDoc { name: "raw_content", sql_type: "TEXT", nullable: true, description: "Original publisher body before HTML narrowing." },
            ColumnDoc { name: "content_type", sql_type: "TEXT", nullable: false, description: "MIME type of raw_content (`text/html`, `application/xhtml+xml`, or `text/plain`)." },
            ColumnDoc { name: "base_url", sql_type: "TEXT", nullable: false, description: "Effective base URL for relative link/image/media resolution." },
            ColumnDoc { name: "reader_doc_json", sql_type: "TEXT", nullable: false, description: "Cached native RichDoc JSON (Reader mode)." },
            ColumnDoc { name: "original_doc_json", sql_type: "TEXT", nullable: true, description: "Lazily cached RichDoc JSON (Original mode)." },
            ColumnDoc { name: "doc_version", sql_type: "INTEGER", nullable: false, description: "rich_html::DOC_VERSION stamp used for automatic local rebuilds." },
            ColumnDoc { name: "seen", sql_type: "INTEGER", nullable: false, description: "Local read-state projection kept in sync with `rss_seen.seen` (0 = unseen, 1 = seen)." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_articles (\n    id TEXT PRIMARY KEY NOT NULL,\n    feed_id TEXT NOT NULL REFERENCES rss_feeds(id),\n    guid TEXT NOT NULL,\n    title TEXT NOT NULL DEFAULT '',\n    url TEXT NOT NULL DEFAULT '',\n    author TEXT NOT NULL DEFAULT '',\n    published_ms INTEGER NOT NULL,\n    fetched_ms INTEGER NOT NULL,\n    snippet TEXT NOT NULL DEFAULT '',\n    body_text TEXT NOT NULL DEFAULT '',\n    raw_content TEXT,\n    content_type TEXT NOT NULL DEFAULT 'text/html',\n    base_url TEXT NOT NULL DEFAULT '',\n    reader_doc_json TEXT NOT NULL DEFAULT '',\n    original_doc_json TEXT,\n    doc_version INTEGER NOT NULL DEFAULT 0,\n    seen INTEGER NOT NULL DEFAULT 0,\n    UNIQUE(feed_id, guid)\n);",
        read_notes: "Join `rss_feeds f ON f.id = a.feed_id WHERE f.subscribed = 1`. Unseen queue sorts oldest-first: `WHERE a.seen = 0 ORDER BY a.published_ms ASC, a.id ASC`. Link to an article with `[Title](superapp://panel/rss.article/<id>)`.",
        write_policy: "Managed by RssEngine; update read state strictly via `rss.mark_seen`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "rss_seen",
        app_id: "rss",
        summary: "Replicated RSS article read marks keyed by (feed_url, guid)",
        description: "Device-synced read state facts. Rows may arrive before the article is fetched locally; ingest and sync projections keep `rss_articles.seen` aligned automatically.",
        columns: &[
            ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "Deterministic 64-char hex key (`sha256(feed_url || '\\0' || guid)`), matching `rss_articles.id`." },
            ColumnDoc { name: "feed_id", sql_type: "TEXT", nullable: false, description: "Deterministic 32-char feed ID." },
            ColumnDoc { name: "feed_url", sql_type: "TEXT", nullable: false, description: "Canonical subscription URL." },
            ColumnDoc { name: "guid", sql_type: "TEXT", nullable: false, description: "Article entry GUID." },
            ColumnDoc { name: "seen", sql_type: "INTEGER", nullable: false, description: "0 = unseen, 1 = seen." },
            ColumnDoc { name: "updated_ms", sql_type: "INTEGER", nullable: false, description: "Unix ms last updated." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_seen (\n    id TEXT PRIMARY KEY NOT NULL,\n    feed_id TEXT NOT NULL DEFAULT '',\n    feed_url TEXT NOT NULL DEFAULT '',\n    guid TEXT NOT NULL DEFAULT '',\n    seen INTEGER NOT NULL DEFAULT 0,\n    updated_ms INTEGER NOT NULL DEFAULT 0\n);",
        read_notes: "Prefer querying `rss_articles.seen` for cached articles; query `rss_seen` directly to inspect synced read marks.",
        write_policy: "Mutate strictly via `rss.mark_seen`.",
        hidden_from_agent: false,
        sync: SyncTablePolicy::LwwColumns {
            pk: "id",
            columns: &["feed_id", "feed_url", "guid", "seen", "updated_ms"],
            required_for_insert: &["feed_id", "feed_url", "guid", "seen"],
            soft_delete_col: None,
        },
    },
    TableSchemaDoc {
        name: "rss_articles_fts",
        app_id: "rss",
        summary: "Internal FTS5 full-text search index over RSS articles",
        description: "Local derived FTS5 virtual table over article title, author, feed title, and body_text.",
        columns: &[
            ColumnDoc { name: "title", sql_type: "TEXT", nullable: true, description: "Indexed article title." },
            ColumnDoc { name: "author", sql_type: "TEXT", nullable: true, description: "Indexed author." },
            ColumnDoc { name: "feed_title", sql_type: "TEXT", nullable: true, description: "Indexed feed display title." },
            ColumnDoc { name: "body_text", sql_type: "TEXT", nullable: true, description: "Indexed plain text body." },
        ],
        ddl: "CREATE VIRTUAL TABLE IF NOT EXISTS rss_articles_fts USING fts5(title, author, feed_title, body_text, tokenize = 'unicode61 remove_diacritics 2');",
        read_notes: "Internal UI search index; blocked from sql.query.",
        write_policy: "Managed automatically by RssDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "rss_articles_fts_map",
        app_id: "rss",
        summary: "Internal article_id -> FTS rowid mapping",
        description: "Maps deterministic rss_articles.id to integer rowids inside rss_articles_fts.",
        columns: &[
            ColumnDoc { name: "article_id", sql_type: "TEXT", nullable: false, description: "FK -> rss_articles.id." },
            ColumnDoc { name: "fts_rowid", sql_type: "INTEGER", nullable: false, description: "Rowid inside rss_articles_fts." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_articles_fts_map (\n    article_id TEXT PRIMARY KEY NOT NULL,\n    fts_rowid INTEGER NOT NULL\n);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by RssDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
    TableSchemaDoc {
        name: "rss_local_prefs",
        app_id: "rss",
        summary: "Device-local RSS view preferences (persisted queue filter)",
        description: "Stores device-local RSS UI state such as the reading queue's last edited filter.",
        columns: &[
            ColumnDoc { name: "key", sql_type: "TEXT", nullable: false, description: "Preference key." },
            ColumnDoc { name: "value", sql_type: "TEXT", nullable: false, description: "Preference string value." },
        ],
        ddl: "CREATE TABLE IF NOT EXISTS rss_local_prefs (\n    key TEXT PRIMARY KEY NOT NULL,\n    value TEXT NOT NULL\n);",
        read_notes: "Internal.",
        write_policy: "Managed automatically by RssDb.",
        hidden_from_agent: true,
        sync: SyncTablePolicy::LocalOnly,
    },
];

pub static RSS_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "rss.articles",
        default_arg: "",
        title: "RSS",
        kind_label: "RSS",
        subtitle: "Oldest-first reading queue (@unseen default, FTS5 search)",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "rss.feeds",
        default_arg: "",
        title: "Feeds",
        kind_label: "RSS",
        subtitle: "Subscribed RSS, Atom, and JSON feeds with unseen counts & errors",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "rss.article",
        default_arg: "",
        title: "Article",
        kind_label: "RSS",
        subtitle: "Cached RSS article reader with inline images, video & audio",
        default_width_units: 6,
        launcher_visible: false,
    },
    PanelKindSpec {
        kind: "rss.add_feed",
        default_arg: "",
        title: "Add Feed",
        kind_label: "RSS",
        subtitle: "Subscribe to a feed URL or auto-discover from a website",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "rss.import",
        default_arg: "",
        title: "Import OPML",
        kind_label: "RSS",
        subtitle: "Import subscriptions from an OPML file path or pasted XML",
        default_width_units: 5,
        launcher_visible: true,
    },
];

pub static RSS_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "rss.subscribe",
        app_id: "rss",
        summary: "Subscribe to an RSS/Atom/JSON feed URL (supports website auto-discovery)",
        description: "Validates and fetches an http(s) feed or site URL. If it is a direct feed or a site with a single alternate feed, subscribes immediately and ingests initial articles. If a site advertises multiple feeds, returns `{ status: 'choices', candidates }` so you can ask or pick one.",
        input_schema_json: r#"{"type":"object","properties":{"url":{"type":"string","description":"Feed URL or website URL to auto-discover (http:// or https://)."}},"required":["url"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "rss.unsubscribe",
        app_id: "rss",
        summary: "Soft-unsubscribe from a feed (retains local cache & read marks)",
        description: "Sets `subscribed = 0` on `rss_feeds` via SyncTx so the feed disappears from lists while keeping cached articles and read state recoverable.",
        input_schema_json: r#"{"type":"object","properties":{"feed_id":{"type":"string","description":"Deterministic 32-char feed_id from rss_feeds."}},"required":["feed_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "rss.mark_seen",
        app_id: "rss",
        summary: "Mark RSS article(s) or an entire feed as seen or unseen",
        description: "Writes read marks into `rss_seen` (replicated across devices) and projects `rss_articles.seen`. Provide either `article_ids` or `feed_id` (not empty).",
        input_schema_json: r#"{"type":"object","properties":{"article_ids":{"type":"array","items":{"type":"string"},"description":"List of rss_articles.id values to update."},"feed_id":{"type":"string","description":"Optional feed_id to mark all cached articles of that feed."},"seen":{"type":"boolean","description":"true = mark seen/read, false = mark unseen/unread."}},"required":["seen"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "rss.refresh",
        app_id: "rss",
        summary: "Queue immediate background refresh for one feed or all subscribed feeds",
        description: "Bumps `requested_seq` on `rss_feed_state` and wakes the single sequential RefreshWorker. Omit `feed_id` to refresh all subscribed feeds.",
        input_schema_json: r#"{"type":"object","properties":{"feed_id":{"type":"string","description":"Optional specific feed_id to refresh."}},"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "rss.read_article",
        app_id: "rss",
        summary: "Read a long RSS article's full plain-text body in 64 KiB pages",
        description: "Paginated UTF-8 reader over `rss_articles.body_text` for articles that exceed `sql.query`'s 64 KiB cap. Pass `offset` (byte offset) to fetch subsequent pages.",
        input_schema_json: r#"{"type":"object","properties":{"article_id":{"type":"string","description":"64-char article_id from rss_articles."},"offset":{"type":"integer","minimum":0,"description":"Optional UTF-8 byte offset into body_text (default 0)."}},"required":["article_id"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "rss.import_opml",
        app_id: "rss",
        summary: "Bulk-import RSS subscriptions from OPML XML text",
        description: "Parses an OPML 1.0/2.0 UTF-8 document (<= 2 MiB), flattens nested folders, skips invalid/duplicate URLs, subscribes new feeds via chunked SyncTx, and queues initial refreshes. Always asks approval before bulk-modifying subscriptions.",
        input_schema_json: r#"{"type":"object","properties":{"opml_xml":{"type":"string","description":"UTF-8 OPML XML document text (<= 2 MiB)."}},"required":["opml_xml"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
];

pub static RSS_APP: AppDescriptor = AppDescriptor {
    id: "rss",
    display_name: "RSS",
    agent_overview: "Oldest-first RSS, Atom, and JSON Feed reader. Subscriptions (`rss_feeds`) and read marks (`rss_seen`) replicate via E2EE sync while cached article bodies (`rss_articles`) and fetch status (`rss_feed_state`) stay local. Query unread articles with `sql.query` (`JOIN rss_feeds f ON f.id = a.feed_id WHERE f.subscribed = 1 AND a.seen = 0 ORDER BY a.published_ms ASC`), use `rss.read_article` for bodies > 64 KiB, and link articles with `[Title](superapp://panel/rss.article/<id>)`.",
    panel_kinds: RSS_PANELS,
    tables: RSS_TABLES,
    actions: RSS_ACTIONS,
};

// =============================================================================
// 11. Files Browser & Local Disk App Descriptor (`files.*`)
// =============================================================================

const FILES_PANELS: &[PanelKindSpec] = &[
    PanelKindSpec {
        kind: "files.dir",
        default_arg: "~",
        title: "Files",
        kind_label: "Files",
        subtitle: "Local filesystem browser with @dir @hidden @kind: @size> @modified>=",
        default_width_units: 5,
        launcher_visible: true,
    },
    PanelKindSpec {
        kind: "files.card",
        default_arg: "",
        title: "File",
        kind_label: "File",
        subtitle: "Universal file viewer (Text, Markdown, Images, PDF, Video, Audio, Archives)",
        default_width_units: 6,
        launcher_visible: false,
    },
];

const FILES_ACTIONS: &[AppActionSpec] = &[
    AppActionSpec {
        name: "files.list",
        app_id: "files",
        summary: "List entries in a local directory (~/… or /…; capped at 500).",
        description: "Lists a directory on the current device (directories first, then case-folded names). Paths use `~` for home or `/` for absolute paths. Returns at most 500 entries; pass `include_hidden: true` to include dot-files.",
        input_schema_json: r#"{"type":"object","properties":{"dir":{"type":"string","description":"Directory path, e.g. `~` or `~/Downloads`"},"include_hidden":{"type":"boolean","description":"Include dot-files (default false)"}},"required":["dir"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.read",
        app_id: "files",
        summary: "Read a local file (64 KiB paginated text, native image/PDF blocks, or archive listing).",
        description: "Reads a local file on the current device. Text/code files return 64 KiB UTF-8 chunks (`offset` / `next_offset` / `truncated`). PNG/JPEG/WebP/GIF images (<=20 MiB) and PDFs (<=15 MiB) attach natively as vision/document blocks; PDFs 15-64 MiB extract paginated text; ZIP/TAR archives list entries.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, e.g. `~/Downloads/report.pdf`"},"offset":{"type":"integer","minimum":0,"description":"Byte offset for paginated text reads (omit for start)"}},"required":["path"],"additionalProperties":false}"#,
        gate: ActionGate::AutoRun,
        lane: ActionLane::BackgroundWorker,
        writes: false,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.mkdir",
        app_id: "files",
        summary: "Create one new directory (single-level, refuses existing/roots).",
        description: "Creates one new directory at `path` (does not create missing intermediate parents). Refuses roots and existing paths.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"New directory path, e.g. `~/Documents/Archive`"}},"required":["path"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.rename",
        app_id: "files",
        summary: "Rename a file or directory in place (single segment, no overwrite).",
        description: "Renames `path` within its existing parent directory to `name` (single segment, no `/`, `.`, or `..`). Never overwrites another entry; supports case-only APFS renames.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"Existing file or directory path"},"name":{"type":"string","description":"New single-segment name"}},"required":["path","name"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.move",
        app_id: "files",
        summary: "Move a file or directory into another directory (never overwrites).",
        description: "Moves `path` into `dest_dir` keeping its basename. Refuses roots, moving a directory into itself, and destination collisions.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"Source file or directory path"},"dest_dir":{"type":"string","description":"Destination directory path"}},"required":["path","dest_dir"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.copy",
        app_id: "files",
        summary: "Copy a file or directory into a directory (auto-suffixes in same dir, never overwrites).",
        description: "Copies `path` into `dest_dir`. Copying into its own directory allocates a free `name copy.ext` suffix; copying elsewhere refuses existing destinations. Copies symlinks as links and refuses special files.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"Source file or directory path"},"dest_dir":{"type":"string","description":"Destination directory path"}},"required":["path","dest_dir"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.trash",
        app_id: "files",
        summary: "Move a file or directory to OS Trash on macOS (or permanently delete on Android after approval).",
        description: "Moves `path` to macOS Trash (recoverable). On Android where OS Trash does not exist, permanently deletes `path` ONLY after explicit user approval. Never accepts roots (`~` or `/`).",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"File or directory path to trash/delete"}},"required":["path"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
    AppActionSpec {
        name: "files.write",
        app_id: "files",
        summary: "Write or create a UTF-8 text file (<= 1 MiB, atomic staged replace).",
        description: "Writes UTF-8 `text` (up to 1 MiB) to `path` using atomic temp-file staging and rename. Pass `create_only: true` to refuse overwriting an existing file.",
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string","description":"Target file path, e.g. `~/notes.md`"},"text":{"type":"string","description":"Full UTF-8 file contents (max 1 MiB)"},"create_only":{"type":"boolean","description":"Fail if target file already exists (default false)"}},"required":["path","text"],"additionalProperties":false}"#,
        gate: ActionGate::AskApproval,
        lane: ActionLane::BackgroundWorker,
        writes: true,
        always_loaded: false,
    },
];

pub static FILES_APP: AppDescriptor = AppDescriptor {
    id: "files",
    display_name: "Files",
    agent_overview: "Device-local filesystem browser & universal file viewer (`files.dir`, `files.card`). Has no SQLite tables (the disk is the source of truth); use `files.list` / `files.read` to inspect files and `files.*` write actions (approval-gated) to modify them safely.",
    panel_kinds: FILES_PANELS,
    tables: &[],
    actions: FILES_ACTIONS,
};
/// Canonical SQLite table sets touched by each domain engine (single source of truth shared by
/// macOS Desktop and Android JNI reactive SQL notifications; verified against [`default_registry`]).
pub const MAIL_REACTIVE_TABLES: &[&str] = &[
    "accounts",
    "aliases",
    "threads",
    "messages",
    "messages_fts",
    "attachments",
    "drafts",
    "pending_ops",
    "images",
    "external_body_parts",
    "db_rev",
];

pub const CALENDAR_REACTIVE_TABLES: &[&str] = &[
    "accounts",
    "calendar_sources",
    "calendar_events",
    "calendar_events_fts",
    "calendar_drafts",
    "calendar_pending_ops",
    "calendar_sync_state",
    "calendar_availability",
];

pub const AGENT_REACTIVE_TABLES: &[&str] = &[
    "agent_chats",
    "agent_runs",
    "agent_turns",
    "agent_calls",
    "agent_turn_contexts",
    "agent_turns_fts",
];

pub const RSS_REACTIVE_TABLES: &[&str] = &[
    "rss_feeds",
    "rss_feed_state",
    "rss_articles",
    "rss_seen",
    "rss_articles_fts",
    "rss_local_prefs",
];

pub const NOTES_REACTIVE_TABLES: &[&str] = &["notes", "notes_fts"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_registry_registers_cleanly_and_generates_compact_indexes() {
        let reg = default_registry();
        assert!(reg.app("shell").is_some());
        assert!(reg.app("mail").is_some());
        assert!(reg.app("agents").is_some());
        assert!(reg.app("sql").is_some());

        // Wire name roundtrip holds for every action.
        for act in reg.actions() {
            let wire = canonical_to_wire_name(act.name);
            assert_eq!(wire_to_canonical_name(&wire), act.name);
            assert_eq!(reg.action_by_wire_name(&wire).map(|a| a.name), Some(act.name));
        }

        // Core tools are always_loaded; app & panel actions are deferred.
        assert!(reg.action("sql.query").unwrap().always_loaded);
        assert!(reg.action("sql.schema").unwrap().always_loaded);
        assert!(!reg.action("mail.archive").unwrap().always_loaded);
        assert!(!reg.action("panels.open").unwrap().always_loaded);

        // Approval gate policy: send & permanent_delete ask; archive & draft auto-run.
        assert_eq!(reg.action("mail.send_draft").unwrap().gate, ActionGate::AskApproval);
        assert_eq!(
            reg.action("mail.permanent_delete").unwrap().gate,
            ActionGate::AskApproval
        );
        assert_eq!(reg.action("mail.archive").unwrap().gate, ActionGate::AutoRun);
        assert_eq!(reg.action("mail.create_draft").unwrap().gate, ActionGate::AutoRun);
        let term_exec = reg.action("terminal.exec").unwrap();
        assert_eq!(term_exec.gate, ActionGate::AskApproval);
        assert_eq!(term_exec.lane, ActionLane::BackgroundWorker);
        assert!(term_exec.writes);

        let schema_idx = reg.render_prompt_schema_index();
        assert!(schema_idx.contains("`threads`"));
        assert!(schema_idx.contains("`agent_chats`"));
        assert!(!schema_idx.contains("`db_rev`"), "hidden internal tables must stay out of prompt index");

        let action_idx = reg.render_prompt_action_index();
        assert!(action_idx.contains("`mail.archive`"));
        assert!(action_idx.contains("`mail.send_draft` (tool `mail__send_draft`) [asks approval]"));
        assert!(action_idx.contains("`terminal.exec` (tool `terminal__exec`) [asks approval]"));
        assert!(!action_idx.contains("`sql.query`"), "always-loaded core tools need not repeat in deferred action index");

        let mail_doc = reg.describe_schema(Some("mail"), Some(&["threads".into()]));
        assert!(mail_doc.contains("## Table `threads`"));
        assert!(mail_doc.contains("`last_message_at`"));
        assert!(!mail_doc.contains("## Table `messages`"));
    }

    #[test]
    fn duplicate_app_or_action_registration_fails_fast() {
        let mut reg = AppRegistry::new();
        reg.register(&MAIL_APP).unwrap();
        assert!(reg.register(&MAIL_APP).is_err());
    }

    #[test]
    fn reactive_table_constants_match_registry_tables_exactly() {
        let reg = default_registry();
        let all: std::collections::HashSet<&str> = reg.all_tables().into_iter().map(|t| t.name).collect();
        for (domain, list) in [
            ("mail", MAIL_REACTIVE_TABLES),
            ("calendar", CALENDAR_REACTIVE_TABLES),
            ("agents", AGENT_REACTIVE_TABLES),
            ("rss", RSS_REACTIVE_TABLES),
            ("notes", NOTES_REACTIVE_TABLES),
        ] {
            for &tbl in list {
                assert!(
                    all.contains(tbl),
                    "{domain} reactive table constant contains unknown table '{tbl}'"
                );
            }
        }
        // Every non-hidden table in mail/calendar/rss/notes must be represented in its domain list.
        for (app_id, list) in [
            ("mail", MAIL_REACTIVE_TABLES),
            ("calendar", CALENDAR_REACTIVE_TABLES),
            ("rss", RSS_REACTIVE_TABLES),
            ("notes", NOTES_REACTIVE_TABLES),
        ] {
            let app = reg
                .apps()
                .iter()
                .find(|a| a.id == app_id)
                .unwrap_or_else(|| panic!("missing app '{app_id}'"));
            for tbl in app.tables {
                if !tbl.hidden_from_agent {
                    assert!(
                        list.contains(&tbl.name),
                        "visible {app_id} table '{}' missing from reactive table constant",
                        tbl.name
                    );
                }
            }
        }
    }
}
