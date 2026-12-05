//! Safe read-only SQLite query engine for Agents (`sql.query`) and Panel Context snapshots.
//!
//! Enforces:
//! - `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`
//! - Single SQL statement only (no stacked queries)
//! - `Statement::readonly()` verification + explicit block of `PRAGMA`/`ATTACH`/`DETACH`
//! - Hard wall-clock timeout via `InterruptHandle` watchdog (default 2s)
//! - Bounded row count (default 200 rows) and bounded JSON byte payload (default 64 KiB)

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sync_meta::hex_encode;

/// Guarded agent tables whose soft-deleted rows must NEVER be exposed to `sql.query`.
const GUARDED_AGENT_TABLES: &[&str] = &[
    "agent_chats",
    "agent_runs",
    "agent_turns",
    "agent_calls",
    "agent_turn_contexts",
];

/// Guarded notes table whose permanently-deleted tombstones (`deleted_ms IS NOT NULL`)
/// must NEVER be exposed to `sql.query`.
const GUARDED_NOTES_TABLES: &[&str] = &["notes"];

/// Internal / FTS / sync tables unconditionally blocked from `sql.query` (`docs/SYNC_SPEC.md` §6.3).
const UNCONDITIONALLY_DENIED_TABLES: &[&str] = &[
    "agent_turns_fts",
    "agent_turns_fts_map",
    "agent_turns_fts_data",
    "agent_turns_fts_idx",
    "agent_turns_fts_content",
    "agent_turns_fts_docsize",
    "agent_turns_fts_config",
    "agent_chat_local_state",
    "agent_chat_sync_scope",
    "agent_panel_origins",
    "notes_local_state",
    "notes_fts_map",
    "notes_fts",
    "notes_fts_data",
    "notes_fts_idx",
    "notes_fts_content",
    "notes_fts_docsize",
    "notes_fts_config",
    "sync_self",
    "sync_col_hlc",
    "sync_outbox",
    "sync_local_receipts",
    "sync_staging",
    "sync_pending_cells",
    "sync_deferred_ops",
    "sync_quarantine",
    "sync_local_dead_letter",
    "sync_rebase_buffer",
    "rss_articles_fts",
    "rss_articles_fts_map",
    "rss_articles_fts_data",
    "rss_articles_fts_idx",
    "rss_articles_fts_content",
    "rss_articles_fts_docsize",
    "rss_articles_fts_config",
    "rss_local_prefs",
];

const GUARD_VIEW_PREFIX: &str = "__sa_ro_";

pub(crate) fn is_unconditionally_denied_table(table_name: &str) -> bool {
    UNCONDITIONALLY_DENIED_TABLES
        .iter()
        .any(|&denied| table_name.eq_ignore_ascii_case(denied))
}

#[derive(Clone, Debug)]
pub(crate) struct AgentPrivacyGuard {
    inner_views: Vec<String>,
}

impl AgentPrivacyGuard {
    fn is_authorized_inner_view(&self, accessor: Option<&str>) -> bool {
        let Some(acc) = accessor else {
            return false;
        };
        self.inner_views.iter().any(|v| v == acc)
    }
}

#[derive(Clone, Debug)]
pub struct ReadOnlyQueryOpts {
    pub max_rows: usize,
    pub max_bytes: usize,
    pub timeout_ms: u64,
}

impl Default for ReadOnlyQueryOpts {
    fn default() -> Self {
        Self {
            max_rows: 200,
            max_bytes: 64 * 1024,
            timeout_ms: 2_000,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SqlQueryOutput {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub rows_returned: usize,
    pub truncated: bool,
    pub truncation_note: Option<String>,
}

/// Output of [`execute_readonly_sql_with_deps`] carrying the exact lowercased `main` tables
/// touched by the query (captured via SQLite's C-level authorizer during `prepare()`).
#[derive(Clone, Debug)]
pub struct SqlQueryWithDeps {
    pub output: SqlQueryOutput,
    pub tables_read: BTreeSet<String>,
}

/// Runs a single strictly read-only SQLite statement against `db_path` on a fresh dedicated
/// read-only connection with per-query CSPRNG `TEMP VIEW` soft-delete guards and strict authorizer.
pub fn execute_readonly_sql(
    db_path: &Path,
    sql: &str,
    params: &[Value],
    opts: &ReadOnlyQueryOpts,
) -> Result<SqlQueryOutput, String> {
    Ok(execute_readonly_sql_with_deps(db_path, sql, params, opts)?.output)
}

/// Runs a single strictly read-only SQLite statement and also returns the exact set of `main`
/// tables read (including underlying tables behind guarded privacy views, CTEs, subqueries, and
/// FTS virtual tables) for reactive SQL invalidation.
pub fn execute_readonly_sql_with_deps(
    db_path: &Path,
    sql: &str,
    params: &[Value],
    opts: &ReadOnlyQueryOpts,
) -> Result<SqlQueryWithDeps, String> {
    let trimmed = validate_single_readonly_sql(sql)?;
    let (conn, guard) = open_guarded_ro(db_path)
        .map_err(|e| format!("failed to open database read-only: {e}"))?;
    let mut tables_read = BTreeSet::new();
    let output = execute_readonly_on_conn_inner(
        &conn,
        trimmed,
        params,
        opts,
        guard.as_ref(),
        Some(&mut tables_read),
    )?;
    Ok(SqlQueryWithDeps {
        output,
        tables_read,
    })
}

/// Reads SQLite's per-connection `PRAGMA main.data_version` counter, which increments whenever
/// any *other* connection commits a write to `superapp.db` (including WAL commits).
pub fn read_data_version(conn: &Connection) -> Result<i64, String> {
    conn.query_row("PRAGMA main.data_version", [], |r| r.get::<_, i64>(0))
        .map_err(|e| format!("PRAGMA main.data_version failed: {e}"))
}

/// Runs a single strictly read-only SQLite statement on an existing connection.
/// Enforces BOTH a pre-prepare positive statement allowlist AND SQLite's C-level authorizer
/// (`AuthAction::Select | Read | Function | Recursive` only), strict privacy denial rules,
/// and `SQLITE_LIMIT_LENGTH`.
pub fn execute_readonly_on_conn(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[Value],
    opts: &ReadOnlyQueryOpts,
) -> Result<SqlQueryOutput, String> {
    let trimmed = validate_single_readonly_sql(sql)?;
    let _ = crate::explorer::register_explorer_functions(conn);
    execute_readonly_on_conn_inner(conn, trimmed, params, opts, None, None)
}

pub(crate) fn open_guarded_ro(
    db_path: &Path,
) -> Result<(Connection, Option<AgentPrivacyGuard>), String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA busy_timeout = 3000;")
        .map_err(|e| e.to_string())?;
    let _ = crate::explorer::register_explorer_functions(&conn);

    let guard_agents = agent_chats_has_deleted_ms(&conn);
    let guard_notes = notes_has_deleted_ms(&conn);
    let guard = if guard_agents || guard_notes {
        Some(install_privacy_views(&conn, guard_agents, guard_notes)?)
    } else {
        None
    };

    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| e.to_string())?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 4 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    conn.set_limit(Limit::SQLITE_LIMIT_COLUMN, 64)
        .map_err(|e| e.to_string())?;
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65_536)
        .map_err(|e| e.to_string())?;

    Ok((conn, guard))
}

fn agent_chats_has_deleted_ms(conn: &Connection) -> bool {
    table_has_column(conn, "agent_chats", "deleted_ms")
}

fn notes_has_deleted_ms(conn: &Connection) -> bool {
    table_has_column(conn, "notes", "deleted_ms")
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA main.table_info('{table}')");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    let Ok(iter) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    iter.flatten()
        .any(|col| col.eq_ignore_ascii_case(column))
}

fn main_table_exists(conn: &Connection, table_name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM main.sqlite_master WHERE type = 'table' AND name = ?1",
        [table_name],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn install_privacy_views(
    conn: &Connection,
    guard_agents: bool,
    guard_notes: bool,
) -> Result<AgentPrivacyGuard, String> {
    let mut nonce_bytes = [0u8; 16];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| format!("CSPRNG failure creating sql.query guard nonce: {e}"))?;
    let prefix = format!("{GUARD_VIEW_PREFIX}{}_", hex_encode(&nonce_bytes));
    let mut inner_views = Vec::with_capacity(GUARDED_AGENT_TABLES.len() + GUARDED_NOTES_TABLES.len());

    let mut view_specs: Vec<(&str, &str)> = Vec::new();
    if guard_agents {
        view_specs.extend_from_slice(&[
            (
                "agent_chats",
                "SELECT * FROM main.agent_chats WHERE deleted_ms IS NULL",
            ),
            (
                "agent_runs",
                "SELECT r.* FROM main.agent_runs r WHERE EXISTS (SELECT 1 FROM main.agent_chats c WHERE c.id = r.chat_id AND c.deleted_ms IS NULL)",
            ),
            (
                "agent_turns",
                "SELECT t.* FROM main.agent_turns t WHERE EXISTS (SELECT 1 FROM main.agent_chats c WHERE c.id = t.chat_id AND c.deleted_ms IS NULL)",
            ),
            (
                "agent_calls",
                "SELECT cl.* FROM main.agent_calls cl WHERE EXISTS (SELECT 1 FROM main.agent_runs r JOIN main.agent_chats c ON c.id = r.chat_id WHERE r.id = cl.run_id AND c.deleted_ms IS NULL)",
            ),
            (
                "agent_turn_contexts",
                "SELECT ctx.* FROM main.agent_turn_contexts ctx WHERE EXISTS (SELECT 1 FROM main.agent_turns t JOIN main.agent_chats c ON c.id = t.chat_id WHERE t.id = ctx.turn_id AND c.deleted_ms IS NULL)",
            ),
        ]);
    }
    if guard_notes {
        view_specs.push((
            "notes",
            "SELECT * FROM main.notes WHERE deleted_ms IS NULL",
        ));
    }

    for (tbl, query_body) in view_specs {
        if !main_table_exists(conn, tbl) {
            continue;
        }
        let inner_name = format!("{prefix}{tbl}");
        let create_inner = format!("CREATE TEMP VIEW \"{inner_name}\" AS {query_body};");
        let create_public =
            format!("CREATE TEMP VIEW \"{tbl}\" AS SELECT * FROM temp.\"{inner_name}\";");
        conn.execute_batch(&create_inner)
            .map_err(|e| format!("failed to install inner guard view for {tbl}: {e}"))?;
        conn.execute_batch(&create_public)
            .map_err(|e| format!("failed to install public guard view for {tbl}: {e}"))?;
        inner_views.push(inner_name);
    }

    Ok(AgentPrivacyGuard { inner_views })
}

fn execute_readonly_on_conn_inner(
    conn: &rusqlite::Connection,
    trimmed: &str,
    params: &[Value],
    opts: &ReadOnlyQueryOpts,
    guard: Option<&AgentPrivacyGuard>,
    tables_out: Option<&mut BTreeSet<String>>,
) -> Result<SqlQueryOutput, String> {
    let require_agent_guard = agent_chats_has_deleted_ms(conn);
    let require_notes_guard = notes_has_deleted_ms(conn);
    let owned_guard = guard.cloned();
    let recorded_tables: Option<Arc<Mutex<BTreeSet<String>>>> =
        tables_out.as_ref().map(|_| Arc::new(Mutex::new(BTreeSet::new())));
    let recorded_tables_auth = recorded_tables.clone();

    let record_read_table = move |db_name: Option<&str>, table_name: &str| {
        let Some(ref bag) = recorded_tables_auth else {
            return;
        };
        let is_temp = db_name.is_some_and(|db| db.eq_ignore_ascii_case("temp"));
        if is_temp {
            return;
        }
        let lower = table_name.to_ascii_lowercase();
        if lower.starts_with(GUARD_VIEW_PREFIX) || lower.starts_with("sqlite_") {
            return;
        }
        if let Ok(mut set) = bag.lock() {
            const FTS_BASE_PAIRS: &[(&str, &str)] = &[
                ("messages_fts", "messages"),
                ("notes_fts", "notes"),
                ("calendar_events_fts", "calendar_events"),
                ("rss_articles_fts", "rss_articles"),
                ("agent_turns_fts", "agent_turns"),
            ];
            let mut mapped_fts = false;
            for &(fts, base) in FTS_BASE_PAIRS {
                if lower == fts
                    || lower
                        .strip_prefix(fts)
                        .is_some_and(|rest| rest.starts_with('_'))
                {
                    set.insert(fts.into());
                    set.insert(base.into());
                    mapped_fts = true;
                    break;
                }
            }
            if !mapped_fts {
                set.insert(lower);
            }
        }
    };

    // Defense-in-depth: cap per-value allocation (4 MiB) + max result columns (64) so worst-case
    // single-row memory stays strictly bounded even against `40 x randomblob(16MB)` attacks, cap
    // SQL text length (64 KiB), AND install a strict SQLite C-level authorizer BEFORE `prepare()`.
    let prev_len_limit = conn
        .set_limit(Limit::SQLITE_LIMIT_LENGTH, 4 * 1024 * 1024)
        .ok();
    let prev_col_limit = conn.set_limit(Limit::SQLITE_LIMIT_COLUMN, 64).ok();
    let prev_sql_limit = conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65_536).ok();
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Read { table_name, .. } => {
            // 1. Block temp schema introspection so per-connection CSPRNG view names cannot leak.
            if table_name.eq_ignore_ascii_case("sqlite_temp_master")
                || table_name.eq_ignore_ascii_case("sqlite_temp_schema")
            {
                return Authorization::Deny;
            }
            if ctx.database_name.is_some_and(|db| db.eq_ignore_ascii_case("temp"))
                && (table_name.eq_ignore_ascii_case("sqlite_master")
                    || table_name.eq_ignore_ascii_case("sqlite_schema"))
            {
                return Authorization::Deny;
            }

            // 2. Unconditionally deny raw agent FTS5 + shadow tables, local state/scope, and
            //    all internal sync_* bookkeeping tables.
            if UNCONDITIONALLY_DENIED_TABLES
                .iter()
                .any(|&denied| table_name.eq_ignore_ascii_case(denied))
            {
                return Authorization::Deny;
            }

            // 3. Guard inner `__sa_ro_<nonce>_*` views in `temp`: only accessible via their
            //    matching public shadow views (never directly!).
            if table_name.to_ascii_lowercase().starts_with(GUARD_VIEW_PREFIX) {
                let allowed_public = ctx.accessor.is_some_and(|acc| {
                    GUARDED_AGENT_TABLES
                        .iter()
                        .chain(GUARDED_NOTES_TABLES.iter())
                        .any(|&pub_view| {
                            acc.eq_ignore_ascii_case(pub_view)
                                && table_name
                                    .to_ascii_lowercase()
                                    .ends_with(&format!("_{}", pub_view.to_ascii_lowercase()))
                        })
                });
                return if allowed_public {
                    Authorization::Allow
                } else {
                    Authorization::Deny
                };
            }

            // 4. Enforce strict allowlist on `main.agent_*` and `main.notes` whenever soft-delete
            //    tombstones exist: allow ONLY when `ctx.accessor` equals one of THIS connection's
            //    exact CSPRNG inner views (blocks `main.notes`, `WITH leak AS (...)`, etc.).
            let is_guarded_agent_tbl = GUARDED_AGENT_TABLES
                .iter()
                .any(|&t| table_name.eq_ignore_ascii_case(t));
            let is_guarded_notes_tbl = GUARDED_NOTES_TABLES
                .iter()
                .any(|&t| table_name.eq_ignore_ascii_case(t));
            let is_temp_db = ctx
                .database_name
                .is_some_and(|db| db.eq_ignore_ascii_case("temp"));
            if !is_temp_db
                && ((require_agent_guard && is_guarded_agent_tbl)
                    || (require_notes_guard && is_guarded_notes_tbl))
            {
                if let Some(ref g) = owned_guard
                    && g.is_authorized_inner_view(ctx.accessor)
                {
                    record_read_table(ctx.database_name, table_name);
                    return Authorization::Allow;
                }
                return Authorization::Deny;
            }

            record_read_table(ctx.database_name, table_name);
            Authorization::Allow
        }
        AuthAction::Function { function_name } => {
            if function_name.eq_ignore_ascii_case("load_extension") {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }
        // FTS5 internally prepares `PRAGMA main.data_version` on first structure read on a fresh
        // connection. Top-level PRAGMAs are strictly blocked by `validate_single_readonly_sql`,
        // so permitting ONLY read-only `data_version` enables `messages_fts MATCH ?` safely.
        AuthAction::Pragma {
            pragma_name,
            pragma_value: None,
        } if pragma_name.eq_ignore_ascii_case("data_version") => Authorization::Allow,
        _ => Authorization::Deny,
    }))
    .map_err(|e| format!("failed to install SQLite read-only authorizer: {e}"))?;

    struct AuthGuard<'a> {
        conn: &'a rusqlite::Connection,
        prev_len_limit: Option<i32>,
        prev_col_limit: Option<i32>,
        prev_sql_limit: Option<i32>,
    }
    impl Drop for AuthGuard<'_> {
        fn drop(&mut self) {
            let _ = self
                .conn
                .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            if let Some(prev) = self.prev_len_limit {
                let _ = self.conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, prev);
            }
            if let Some(prev) = self.prev_col_limit {
                let _ = self.conn.set_limit(Limit::SQLITE_LIMIT_COLUMN, prev);
            }
            if let Some(prev) = self.prev_sql_limit {
                let _ = self.conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, prev);
            }
        }
    }
    let _auth_guard = AuthGuard {
        conn,
        prev_len_limit,
        prev_col_limit,
        prev_sql_limit,
    };

    let stmt_res = conn.prepare(trimmed);
    let mut stmt = stmt_res.map_err(|e| format!("SQL syntax/prepare error: {e}"))?;
    if !stmt.readonly() {
        return Err(
            "Only read-only SQL queries (SELECT / WITH / EXPLAIN QUERY PLAN) are allowed. Use typed app actions for mutations."
                .into(),
        );
    }

    let columns: Vec<String> = stmt
        .column_names()
        .into_iter()
        .map(|s| s.to_string())
        .collect();

    let sql_params: Vec<rusqlite::types::Value> = params
        .iter()
        .map(json_to_sql_value)
        .collect::<Result<Vec<_>, _>>()?;

    // Arm interrupt watchdog so accidental runaway recursive CTEs or cross-joins cannot hang.
    let done = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let watchdog = if opts.timeout_ms > 0 {
        let handle = conn.get_interrupt_handle();
        let done_c = Arc::clone(&done);
        let timed_out_c = Arc::clone(&timed_out);
        let timeout = Duration::from_millis(opts.timeout_ms);
        Some(std::thread::spawn(move || {
            let step = Duration::from_millis(20);
            let mut waited = Duration::ZERO;
            while waited < timeout {
                if done_c.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(step.min(timeout - waited));
                waited += step;
            }
            if !done_c.load(Ordering::Acquire) {
                timed_out_c.store(true, Ordering::Release);
                handle.interrupt();
            }
        }))
    } else {
        None
    };

    let exec_result = (|| -> Result<SqlQueryOutput, String> {
        let mut rows_iter = stmt
            .query(rusqlite::params_from_iter(sql_params.iter()))
            .map_err(|e| format!("SQL execution error: {e}"))?;

        let mut rows: Vec<Vec<Value>> = Vec::new();
        // Account for the exact JSON envelope (`columns`, `rows`, `rows_returned`, `truncated`,
        // `truncation_note`) using real serialized byte lengths (including JSON escape expansion!).
        let col_json_overhead: usize = columns
            .iter()
            .map(|c| exact_json_bytes(&Value::String(c.clone())) + 2)
            .sum();
        let envelope_bytes = col_json_overhead + 196;
        let mut total_bytes = envelope_bytes;
        let mut truncated = false;
        let mut truncation_note = None;

        while let Some(row) = rows_iter
            .next()
            .map_err(|e| format!("SQL row read error: {e}"))?
        {
            if rows.len() >= opts.max_rows {
                truncated = true;
                truncation_note = Some(format!(
                    "Truncated at {} rows. Add a tighter WHERE clause or LIMIT/OFFSET.",
                    opts.max_rows
                ));
                break;
            }
            let remaining_budget = opts.max_bytes.saturating_sub(total_bytes);
            // Fixed overhead per row object in `query_output_to_json`: `{` + `"col":` per column + `},`
            let row_key_overhead = col_json_overhead + 4;
            if remaining_budget <= row_key_overhead {
                truncated = true;
                truncation_note = Some(format!(
                    "Truncated at {} KiB payload limit after {} rows. Select fewer/shorter columns or narrow LIMIT.",
                    opts.max_bytes / 1024,
                    rows.len()
                ));
                break;
            }

            let avail_for_vals = remaining_budget - row_key_overhead;
            let per_cell_cap = (avail_for_vals / columns.len().max(1)).max(16);
            let mut vals = Vec::with_capacity(columns.len());
            let mut row_bytes = row_key_overhead;
            let mut row_cell_clipped = false;
            for i in 0..columns.len() {
                let mut v = sql_ref_to_json(row.get_ref_unwrap(i));
                if let Value::String(ref s) = v
                    && exact_json_bytes(&v) > per_cell_cap
                {
                    let clipped = clip_string_for_json_budget(s, per_cell_cap);
                    v = Value::String(clipped);
                    row_cell_clipped = true;
                }
                row_bytes += exact_json_bytes(&v) + 1;
                vals.push(v);
            }

            // If row still exceeds remaining budget (e.g. non-string cells or tight budget),
            // do ONE tight re-clip pass on string cells if this is row 0; otherwise stop cleanly.
            if total_bytes + row_bytes > opts.max_bytes && rows.is_empty() {
                let non_string_bytes: usize = vals
                    .iter()
                    .filter(|v| !matches!(v, Value::String(_)))
                    .map(|v| exact_json_bytes(v) + 1)
                    .sum();
                let str_count = vals
                    .iter()
                    .filter(|v| matches!(v, Value::String(_)))
                    .count();
                if str_count > 0 && row_key_overhead + non_string_bytes < remaining_budget {
                    let tight_cap =
                        (remaining_budget - row_key_overhead - non_string_bytes) / str_count;
                    if tight_cap >= 4 {
                        row_bytes = row_key_overhead;
                        for v in &mut vals {
                            if let Value::String(s) = v
                                && exact_json_bytes(&Value::String(s.clone())) > tight_cap
                            {
                                *s = clip_string_for_json_budget(s, tight_cap.saturating_sub(1));
                                row_cell_clipped = true;
                            }
                            row_bytes += exact_json_bytes(v) + 1;
                        }
                    }
                }
            }

            if total_bytes + row_bytes > opts.max_bytes {
                truncated = true;
                truncation_note = Some(format!(
                    "Truncated at {} KiB payload limit after {} rows. Select fewer/shorter columns (avoid body_html_raw) or narrow LIMIT.",
                    opts.max_bytes / 1024,
                    rows.len()
                ));
                break;
            }
            if row_cell_clipped {
                truncated = true;
                if truncation_note.is_none() {
                    truncation_note = Some(format!(
                        "Oversized cell(s) truncated to stay within {} KiB payload limit.",
                        opts.max_bytes / 1024
                    ));
                }
            }
            total_bytes += row_bytes;
            rows.push(vals);
        }

        let rows_returned = rows.len();
        Ok(SqlQueryOutput {
            columns,
            rows,
            rows_returned,
            truncated,
            truncation_note,
        })
    })();

    done.store(true, Ordering::Release);
    if let Some(t) = watchdog {
        let _ = t.join();
    }

    if timed_out.load(Ordering::Acquire) {
        return Err(format!(
            "SQL query timed out after {}ms. Narrow your WHERE filter or add LIMIT.",
            opts.timeout_ms
        ));
    }
    if let (Some(out_set), Some(bag)) = (tables_out, recorded_tables)
        && let Ok(guard_set) = bag.lock()
    {
        out_set.extend(guard_set.iter().cloned());
    }
    exec_result
}

/// Renders a [`SqlQueryOutput`] as a compact Markdown table (bounded cell width + optional
/// full-text columns rendered cleanly above the table) for `<panel>` context snapshots.
pub fn format_query_markdown_table(
    output: &SqlQueryOutput,
    full_text_columns: &[&str],
    max_cell_chars: usize,
    max_total_bytes: usize,
) -> String {
    let mut out = String::new();
    if output.columns.is_empty() {
        return "_No columns._\n".into();
    }
    if output.rows.is_empty() {
        return "_0 rows._\n".into();
    }

    // 1. Optional full-text columns (e.g. `body_plain`) rendered cleanly outside the narrow table.
    let ft_indices: Vec<(usize, &str)> = output
        .columns
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| {
            full_text_columns
                .iter()
                .find(|&&wanted| wanted.eq_ignore_ascii_case(col))
                .map(|&wanted| (idx, wanted))
        })
        .collect();

    if !ft_indices.is_empty() {
        let per_col_budget = (max_total_bytes / 2).clamp(2048, 16 * 1024);
        for (r_idx, row) in output.rows.iter().enumerate() {
            for &(c_idx, cname) in &ft_indices {
                if let Some(Value::String(text)) = row.get(c_idx) {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let clipped = clip_utf8_bytes(trimmed, per_col_budget);
                    let header = format!("#### Row {} `{}`\n{}\n\n", r_idx + 1, cname, clipped);
                    if out.len() + header.len() <= max_total_bytes {
                        out.push_str(&header);
                    }
                }
            }
        }
    }

    // 2. Markdown table header.
    let mut tbl = String::new();
    tbl.push('|');
    for col in &output.columns {
        tbl.push(' ');
        tbl.push_str(&escape_md_cell(col, 64));
        tbl.push_str(" |");
    }
    tbl.push('\n');
    tbl.push('|');
    for _ in &output.columns {
        tbl.push_str(" --- |");
    }
    tbl.push('\n');

    let mut shown_rows = 0usize;
    for row in &output.rows {
        let mut line = String::from("|");
        for val in row {
            let s = value_to_display_string(val);
            line.push(' ');
            line.push_str(&escape_md_cell(&s, max_cell_chars));
            line.push_str(" |");
        }
        line.push('\n');
        if out.len() + tbl.len() + line.len() > max_total_bytes {
            break;
        }
        tbl.push_str(&line);
        shown_rows += 1;
    }

    out.push_str(&tbl);
    if shown_rows < output.rows.len() {
        out.push_str(&format!(
            "_Showing {shown_rows} of {} rows (size cap reached; use `sql.query` for more)._\n",
            output.rows.len()
        ));
    } else if let Some(ref note) = output.truncation_note {
        out.push_str(&format!("_{note}_\n"));
    }
    out
}

/// Converts a [`SqlQueryOutput`] into a compact JSON value suitable for returning to Claude.
pub fn query_output_to_json(output: &SqlQueryOutput) -> Value {
    let row_objs: Vec<Value> = output
        .rows
        .iter()
        .map(|vals| {
            let mut m = Map::with_capacity(output.columns.len());
            for (c, v) in output.columns.iter().zip(vals.iter()) {
                m.insert(c.clone(), v.clone());
            }
            Value::Object(m)
        })
        .collect();
    let mut root = Map::new();
    root.insert("columns".into(), Value::from(output.columns.clone()));
    root.insert("rows".into(), Value::Array(row_objs));
    root.insert("rows_returned".into(), Value::from(output.rows_returned));
    root.insert("truncated".into(), Value::from(output.truncated));
    if let Some(ref note) = output.truncation_note {
        root.insert("truncation_note".into(), Value::from(note.clone()));
    }
    Value::Object(root)
}

fn validate_single_readonly_sql(raw: &str) -> Result<&str, String> {
    if raw.contains('\0') {
        return Err("SQL query cannot contain NUL bytes.".into());
    }
    if raw.to_ascii_lowercase().contains(GUARD_VIEW_PREFIX) {
        return Err("SQL query references reserved internal view prefix.".into());
    }
    // Strip Unicode whitespace AND UTF-8 BOM (`\u{FEFF}`) before inspecting or preparing.
    let trimmed = strip_leading_ws_and_bom(raw).trim_end();
    if trimmed.is_empty() {
        return Err("SQL query cannot be empty".into());
    }
    let without_trailing_semi = trimmed.trim_end_matches(';').trim_end();
    if without_trailing_semi.is_empty() {
        return Err("SQL query cannot be empty".into());
    }
    if contains_unquoted_semicolon(without_trailing_semi) {
        return Err("Only a single SQL statement is allowed per sql.query call.".into());
    }

    // Strict positive allowlist (NEVER a denylist!): only SELECT, WITH, VALUES, or EXPLAIN QUERY PLAN <SELECT|WITH|VALUES>.
    let (kw1, rest1) = next_sql_keyword(without_trailing_semi);
    let upper1 = kw1.to_ascii_uppercase();
    match upper1.as_str() {
        "SELECT" | "WITH" | "VALUES" => Ok(without_trailing_semi),
        "EXPLAIN" => {
            let (kw2, rest2) = next_sql_keyword(rest1);
            let (kw3, rest3) = next_sql_keyword(rest2);
            if kw2.eq_ignore_ascii_case("QUERY") && kw3.eq_ignore_ascii_case("PLAN") {
                let (kw4, _) = next_sql_keyword(rest3);
                if matches!(
                    kw4.to_ascii_uppercase().as_str(),
                    "SELECT" | "WITH" | "VALUES"
                ) {
                    return Ok(without_trailing_semi);
                }
            }
            Err("Only `EXPLAIN QUERY PLAN SELECT/WITH/VALUES` is allowed in sql.query.".into())
        }
        other => Err(format!(
            "Disallowed SQL statement '{other}'. sql.query is strictly read-only (SELECT / WITH / VALUES / EXPLAIN QUERY PLAN)."
        )),
    }
}

fn strip_leading_ws_and_bom(mut s: &str) -> &str {
    loop {
        let next = s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        if next.len() == s.len() {
            return s;
        }
        s = next;
    }
}

/// Scans past leading whitespace, BOMs (`\u{FEFF}`), and SQL comments (`-- ...` / `/* ... */`)
/// and returns `(first_keyword, remaining_slice)`.
fn next_sql_keyword(mut sql: &str) -> (&str, &str) {
    loop {
        sql = strip_leading_ws_and_bom(sql);
        if let Some(rest) = sql.strip_prefix("--") {
            sql = match rest.find('\n') {
                Some(pos) => &rest[pos + 1..],
                None => "",
            };
            continue;
        }
        if let Some(rest) = sql.strip_prefix("/*") {
            sql = match rest.find("*/") {
                Some(pos) => &rest[pos + 2..],
                None => "",
            };
            continue;
        }
        break;
    }
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    (&sql[..i], &sql[i..])
}

fn contains_unquoted_semicolon(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b';' {
            return true;
        }
        i += 1;
    }
    false
}

fn json_to_sql_value(v: &Value) -> Result<rusqlite::types::Value, String> {
    match v {
        Value::Null => Ok(rusqlite::types::Value::Null),
        Value::Bool(b) => Ok(rusqlite::types::Value::Integer(if *b { 1 } else { 0 })),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(rusqlite::types::Value::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Ok(rusqlite::types::Value::Real(f))
            } else {
                Err(format!("unsupported numeric SQL parameter: {n}"))
            }
        }
        Value::String(s) => Ok(rusqlite::types::Value::Text(s.clone())),
        other => Err(format!(
            "SQL parameter must be string, number, boolean, or null; got {other}"
        )),
    }
}

fn sql_ref_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::String(format!("<blob {} bytes>", bytes.len())),
    }
}

/// Computes exact serialized JSON byte length for a value (including `\uXXXX` escape expansion!).
fn exact_json_bytes(v: &Value) -> usize {
    serde_json::to_string(v).map(|s| s.len()).unwrap_or(4)
}

/// Clips `s` so that `serde_json::to_string(&clipped).len() <= max_json_bytes` (strict hard bound,
/// accounting for JSON quotes, multi-byte UTF-8, and 6-byte `\u00XX` control character escapes).
fn clip_string_for_json_budget(s: &str, max_json_bytes: usize) -> String {
    if max_json_bytes <= 2 {
        return String::new();
    }
    let suffix = "…(truncated)";
    let suffix_json_bytes = suffix.len(); // ASCII + single 3-byte UTF-8 char, no JSON escaping
    let content_budget = if max_json_bytes > suffix_json_bytes + 2 {
        max_json_bytes - suffix_json_bytes - 2
    } else {
        max_json_bytes - 2
    };
    let include_suffix = max_json_bytes > suffix_json_bytes + 2;

    let mut used = 0usize;
    let mut end_idx = 0usize;
    for (idx, ch) in s.char_indices() {
        let ch_json_len = match ch {
            '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6, // `\u00XX`
            c => c.len_utf8(),
        };
        if used + ch_json_len > content_budget {
            break;
        }
        used += ch_json_len;
        end_idx = idx + ch.len_utf8();
    }
    if end_idx >= s.len() {
        return s.to_string();
    }
    if include_suffix {
        format!("{}{suffix}", &s[..end_idx])
    } else {
        s[..end_idx].to_string()
    }
}

fn value_to_display_string(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn escape_md_cell(s: &str, max_chars: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            '|' => '/',
            other => other,
        })
        .collect();
    let trimmed = flat.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn clip_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let suffix = "…(truncated)";
    if max_bytes <= suffix.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let mut end = max_bytes - suffix.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_rw;

    #[test]
    fn readonly_sql_executes_select_blocks_writes_and_enforces_caps() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("superapp.db");
        {
            let conn = open_rw(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
                 INSERT INTO items (id, name) VALUES (1, 'alpha'), (2, 'beta'), (3, 'gamma');",
            )
            .unwrap();
        }

        // Valid parameterized SELECT succeeds.
        let out = execute_readonly_sql(
            &db,
            "SELECT id, name FROM items WHERE id >= ? ORDER BY id ASC;",
            &[Value::from(2)],
            &ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(out.columns, vec!["id", "name"]);
        assert_eq!(out.rows_returned, 2);
        assert!(!out.truncated);
        assert_eq!(out.rows[0][1], Value::String("beta".into()));

        // Row cap truncates cleanly with guidance.
        let capped = execute_readonly_sql(
            &db,
            "SELECT id, name FROM items ORDER BY id ASC",
            &[],
            &ReadOnlyQueryOpts {
                max_rows: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(capped.rows_returned, 2);
        assert!(capped.truncated);
        assert!(capped.truncation_note.is_some());

        // Writes, PRAGMAs (including BOM/comment bypasses), ATTACH, EXPLAIN PRAGMA, and stacked queries are strictly rejected.
        for bad in [
            "INSERT INTO items VALUES (9, 'bad')",
            "DELETE FROM items",
            "DROP TABLE items",
            "PRAGMA user_version = 99",
            "\u{FEFF}PRAGMA hard_heap_limit = 1",
            "\u{FEFF}PRAGMA data_version",
            "/* comment */\u{FEFF}PRAGMA query_only = OFF",
            "\u{FEFF}ATTACH DATABASE ':memory:' AS x",
            "ATTACH DATABASE '/tmp/x.db' AS x",
            "EXPLAIN PRAGMA user_version",
            "EXPLAIN SELECT * FROM items",
            "VACUUM",
            "SELECT 1; DROP TABLE items",
            "/* comment */ UPDATE items SET name = 'x'",
        ] {
            assert!(
                execute_readonly_sql(&db, bad, &[], &ReadOnlyQueryOpts::default()).is_err(),
                "expected rejection for: {bad}"
            );
        }

        // EXPLAIN QUERY PLAN SELECT is permitted and safe.
        let plan = execute_readonly_sql(
            &db,
            "EXPLAIN QUERY PLAN SELECT id, name FROM items WHERE id = ?",
            &[Value::from(1)],
            &ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert!(!plan.rows.is_empty());

        // Huge zeroblob allocation is blocked by SQLITE_LIMIT_LENGTH.
        assert!(
            execute_readonly_sql(
                &db,
                "SELECT zeroblob(50000000)",
                &[],
                &ReadOnlyQueryOpts::default(),
            )
            .is_err(),
            "expected zeroblob(50MB) to fail SQLITE_LIMIT_LENGTH"
        );

        // Single oversized row (>200 KiB cell) is clipped so row 0 cannot blow past max_bytes.
        {
            let conn = open_rw(&db).unwrap();
            let big = "x".repeat(200_000);
            conn.execute("INSERT INTO items (id, name) VALUES (99, ?1)", [&big])
                .unwrap();
        }
        let clipped = execute_readonly_sql(
            &db,
            "SELECT id, name FROM items WHERE id = 99",
            &[],
            &ReadOnlyQueryOpts {
                max_rows: 10,
                max_bytes: 8 * 1024,
                timeout_ms: 2_000,
            },
        )
        .unwrap();
        assert_eq!(clipped.rows_returned, 1);
        assert!(clipped.truncated);
        let rendered = serde_json::to_string(&query_output_to_json(&clipped)).unwrap();
        assert!(
            rendered.len() <= 8 * 1024,
            "single oversized row blew past byte cap: {} bytes",
            rendered.len()
        );

        // JSON escape expansion attack (`char(1)` expands 6x to `\u0001` in JSON): hard cap MUST hold!
        let escaped = execute_readonly_sql(
            &db,
            "SELECT replace(printf(?1, ?2), ?3, char(1)) AS x",
            &[Value::from("%60000s"), Value::from(""), Value::from(" ")],
            &ReadOnlyQueryOpts {
                max_rows: 10,
                max_bytes: 64 * 1024,
                timeout_ms: 2_000,
            },
        )
        .unwrap();
        let escaped_rendered = serde_json::to_string(&query_output_to_json(&escaped)).unwrap();
        assert!(
            escaped_rendered.len() <= 64 * 1024,
            "JSON-escaped control chars blew past 64 KiB cap: {} bytes",
            escaped_rendered.len()
        );

        // FTS5 MATCH queries MUST work cleanly through the strict C-level authorizer!
        {
            let conn = open_rw(&db).unwrap();
            conn.execute_batch(
                "CREATE VIRTUAL TABLE docs_fts USING fts5(body);
                 INSERT INTO docs_fts (body) VALUES ('Quarterly invoice 420 EUR'), ('Other email');",
            )
            .unwrap();
        }
        let fts_out = execute_readonly_sql(
            &db,
            "SELECT rowid, body FROM docs_fts WHERE docs_fts MATCH ?",
            &[Value::from("invoice")],
            &ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(fts_out.rows_returned, 1);
        assert!(fts_out.rows[0][1].as_str().unwrap().contains("420 EUR"));

        // Multi-column `40 x randomblob(16MB)` OOM attack and >64 columns are strictly rejected!
        let multi_blob_sql = format!(
            "SELECT {}",
            (0..40)
                .map(|_| "randomblob(16000000)")
                .collect::<Vec<_>>()
                .join(", ")
        );
        assert!(
            execute_readonly_sql(&db, &multi_blob_sql, &[], &ReadOnlyQueryOpts::default()).is_err(),
            "40 x randomblob(16MB) must be blocked by SQLITE_LIMIT_LENGTH"
        );
        let too_many_cols = format!(
            "SELECT {}",
            (0..65).map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
        );
        assert!(
            execute_readonly_sql(&db, &too_many_cols, &[], &ReadOnlyQueryOpts::default()).is_err(),
            ">64 result columns must be blocked by SQLITE_LIMIT_COLUMN"
        );

        // Overly long SQL (> 64 KiB) is blocked by SQLITE_LIMIT_SQL_LENGTH.
        let huge_sql = format!("SELECT '{}'", "a".repeat(70_000));
        assert!(
            execute_readonly_sql(&db, &huge_sql, &[], &ReadOnlyQueryOpts::default()).is_err(),
            "SQL > 64 KiB must be rejected by SQLITE_LIMIT_SQL_LENGTH"
        );
    }

    #[test]
    fn privacy_authorizer_blocks_soft_deleted_bypasses_fts_and_internal_sync_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("superapp.db");
        {
            let conn = open_rw(&db).unwrap();
            crate::init_sync_schema(&conn, "MacBook", "fp").unwrap();
            conn.execute_batch(
                "CREATE TABLE agent_chats (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL DEFAULT '',
                    model TEXT NOT NULL DEFAULT '',
                    created_ms INTEGER NOT NULL DEFAULT 0,
                    updated_ms INTEGER NOT NULL DEFAULT 0,
                    deleted_ms INTEGER
                 );
                 CREATE TABLE agent_runs (
                    id TEXT PRIMARY KEY,
                    chat_id TEXT NOT NULL REFERENCES agent_chats(id) ON DELETE CASCADE,
                    status TEXT NOT NULL DEFAULT 'done'
                 );
                 CREATE TABLE agent_turns (
                    id TEXT PRIMARY KEY,
                    chat_id TEXT NOT NULL REFERENCES agent_chats(id) ON DELETE CASCADE,
                    run_id TEXT,
                    text_preview TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE agent_calls (
                    id TEXT PRIMARY KEY,
                    run_id TEXT NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
                    action_name TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE agent_turn_contexts (
                    id TEXT PRIMARY KEY,
                    turn_id TEXT NOT NULL REFERENCES agent_turns(id) ON DELETE CASCADE,
                    rendered_markdown TEXT NOT NULL DEFAULT ''
                 );
                 CREATE VIRTUAL TABLE agent_turns_fts USING fts5(chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview);
                 CREATE TABLE agent_turns_fts_map (chat_id TEXT NOT NULL, turn_id TEXT NOT NULL, fts_rowid INTEGER NOT NULL, PRIMARY KEY (chat_id, turn_id)) WITHOUT ROWID;
                 CREATE TABLE agent_chat_local_state (chat_id TEXT PRIMARY KEY, thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0, fts_dirty INTEGER NOT NULL DEFAULT 0, fts_gen INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE agent_chat_sync_scope (chat_id TEXT PRIMARY KEY, sync_excluded INTEGER NOT NULL DEFAULT 0);

                 INSERT INTO agent_chats (id, title, deleted_ms) VALUES ('live-1', 'Visible Chat', NULL), ('del-1', 'Secret Deleted Chat', 1700000000000);
                 INSERT INTO agent_runs (id, chat_id, status) VALUES ('r-live', 'live-1', 'done'), ('r-del', 'del-1', 'done');
                 INSERT INTO agent_turns (id, chat_id, run_id, text_preview) VALUES ('t-live', 'live-1', 'r-live', 'hello'), ('t-del', 'del-1', 'r-del', 'topsecret deleted text');
                 INSERT INTO agent_calls (id, run_id, action_name) VALUES ('c-live', 'r-live', 'sql.query'), ('c-del', 'r-del', 'mail.send_draft');
                 INSERT INTO agent_turn_contexts (id, turn_id, rendered_markdown) VALUES ('x-live', 't-live', 'live ctx'), ('x-del', 't-del', 'secret ctx');
                 INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview) VALUES ('del-1', 't-del', 'Secret Deleted Chat', 'topsecret deleted text');
                 INSERT INTO sync_devices (device_id, name, platform) VALUES ('00000000000000000000000000000001', 'MacBook', 'macOS');
                 INSERT INTO app_prefs (key, value_json) VALUES ('agents.default_model', '\"claude-opus-5-5\"');",
            )
            .unwrap();
        }

        let opts = ReadOnlyQueryOpts::default();

        // 1. Standard unqualified queries see ONLY live rows across all 5 guarded tables!
        for (tbl, expected_id) in [
            ("agent_chats", "live-1"),
            ("agent_runs", "r-live"),
            ("agent_turns", "t-live"),
            ("agent_calls", "c-live"),
            ("agent_turn_contexts", "x-live"),
        ] {
            let out = execute_readonly_sql(&db, &format!("SELECT id FROM {tbl}"), &[], &opts)
                .unwrap_or_else(|e| panic!("expected live query on {tbl} to succeed: {e}"));
            assert_eq!(out.rows_returned, 1, "{tbl} must hide deleted rows");
            assert_eq!(out.rows[0][0], Value::String(expected_id.into()));
        }

        // 2. Public sync tables (`sync_devices`, `app_prefs`) remain readable!
        let devs = execute_readonly_sql(&db, "SELECT name FROM sync_devices", &[], &opts).unwrap();
        assert_eq!(devs.rows_returned, 1);
        let prefs = execute_readonly_sql(&db, "SELECT key FROM app_prefs", &[], &opts).unwrap();
        assert_eq!(prefs.rows_returned, 1);

        // 3. ALL known SQL privacy bypass attempts MUST be denied!
        for attack in [
            "SELECT * FROM main.agent_chats",
            "SELECT * FROM main.agent_runs",
            "SELECT * FROM main.agent_turns",
            "SELECT * FROM main.agent_calls",
            "SELECT * FROM main.agent_turn_contexts",
            "WITH leak AS (SELECT * FROM main.agent_chats) SELECT * FROM leak",
            "WITH agent_chats AS (SELECT * FROM main.agent_chats) SELECT * FROM agent_chats",
            "WITH outer_cte AS (WITH inner_cte AS (SELECT * FROM main.agent_turns) SELECT * FROM inner_cte) SELECT * FROM outer_cte",
            "WITH \"__sa_ro_00000000000000000000000000000000_agent_chats\" AS (SELECT * FROM main.agent_chats) SELECT * FROM \"__sa_ro_00000000000000000000000000000000_agent_chats\"",
            "SELECT * FROM sqlite_temp_master",
            "SELECT * FROM sqlite_temp_schema",
            "SELECT * FROM temp.sqlite_master",
            "SELECT * FROM temp.sqlite_schema",
            "SELECT title, text_preview FROM agent_turns_fts WHERE agent_turns_fts MATCH 'topsecret'",
            "SELECT * FROM agent_turns_fts_data",
            "SELECT * FROM agent_turns_fts_content",
            "SELECT * FROM agent_turns_fts_map",
            "SELECT * FROM agent_chat_local_state",
            "SELECT * FROM agent_chat_sync_scope",
            "SELECT * FROM sync_self",
            "SELECT * FROM sync_col_hlc",
            "SELECT * FROM sync_outbox",
            "SELECT * FROM sync_local_receipts",
            "SELECT * FROM sync_staging",
            "SELECT * FROM sync_pending_cells",
            "SELECT * FROM sync_deferred_ops",
            "SELECT * FROM sync_quarantine",
            "SELECT * FROM sync_local_dead_letter",
            "SELECT * FROM sync_rebase_buffer",
        ] {
            assert!(
                execute_readonly_sql(&db, attack, &[], &opts).is_err(),
                "privacy bypass MUST be denied: {attack}"
            );
        }

        // 4. Direct call to execute_readonly_on_conn on unguarded connection also denies main.agent_chats!
        let raw_ro = crate::open_ro(&db).unwrap();
        assert!(
            execute_readonly_on_conn(&raw_ro, "SELECT * FROM agent_chats", &[], &opts).is_err(),
            "unguarded execute_readonly_on_conn must refuse reading soft-deletable agent_chats"
        );
    }

    #[test]
    fn execute_readonly_sql_with_deps_tracks_joins_ctes_guarded_views_and_fts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("deps.db");
        {
            let conn = crate::open_rw(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, subject TEXT);
                 CREATE TABLE messages (id TEXT PRIMARY KEY, thread_id TEXT, body TEXT);
                 CREATE VIRTUAL TABLE messages_fts USING fts5(body);
                 CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT, deleted_ms INTEGER);
                 CREATE TABLE agent_chats (id TEXT PRIMARY KEY, title TEXT, deleted_ms INTEGER);
                 INSERT INTO threads VALUES ('t1', 'Hello');
                 INSERT INTO messages VALUES ('m1', 't1', 'Quarterly report');
                 INSERT INTO messages_fts VALUES ('Quarterly report');
                 INSERT INTO notes VALUES ('n1', 'My Note', NULL);
                 INSERT INTO agent_chats VALUES ('c1', 'Chat', NULL);",
            )
            .unwrap();
        }
        let opts = ReadOnlyQueryOpts::default();

        // 1. Join + CTE tracks both base tables.
        let r1 = execute_readonly_sql_with_deps(
            &db,
            "WITH cte AS (SELECT id, subject FROM threads) SELECT c.subject, m.body FROM cte c JOIN messages m ON m.thread_id = c.id",
            &[],
            &opts,
        )
        .unwrap();
        assert!(r1.tables_read.contains("threads"), "got {:?}", r1.tables_read);
        assert!(r1.tables_read.contains("messages"), "got {:?}", r1.tables_read);
        assert_eq!(r1.tables_read.len(), 2);

        // 2. Guarded privacy-view tables record underlying `main` table names (never temp guard view names).
        let r2 = execute_readonly_sql_with_deps(&db, "SELECT title FROM notes", &[], &opts).unwrap();
        assert!(r2.tables_read.contains("notes"), "got {:?}", r2.tables_read);
        assert!(r2.tables_read.iter().all(|t| !t.starts_with("__sa_ro_")));

        let r3 = execute_readonly_sql_with_deps(&db, "SELECT title FROM agent_chats", &[], &opts)
            .unwrap();
        assert!(r3.tables_read.contains("agent_chats"), "got {:?}", r3.tables_read);

        // 3. FTS virtual table maps to both `messages_fts` and `messages`.
        let r4 = execute_readonly_sql_with_deps(
            &db,
            "SELECT body FROM messages_fts WHERE messages_fts MATCH 'Quarterly'",
            &[],
            &opts,
        )
        .unwrap();
        assert!(r4.tables_read.contains("messages_fts"), "got {:?}", r4.tables_read);
        assert!(r4.tables_read.contains("messages"), "got {:?}", r4.tables_read);

        // 4. Constant expression query touches zero tables.
        let r5 = execute_readonly_sql_with_deps(&db, "SELECT 1 + 1 AS two", &[], &opts).unwrap();
        assert!(r5.tables_read.is_empty(), "got {:?}", r5.tables_read);

        // 5. Persistent read-only watcher sees `PRAGMA main.data_version` bump on cross-connection WAL commit.
        let watcher = crate::open_ro(&db).unwrap();
        let v0 = read_data_version(&watcher).unwrap();
        {
            let writer = crate::open_rw(&db).unwrap();
            writer
                .execute("INSERT INTO threads VALUES ('t2', 'Updated')", [])
                .unwrap();
        }
        let v1 = read_data_version(&watcher).unwrap();
        assert!(v1 > v0, "expected data_version bump: {v0} -> {v1}");
    }
}
