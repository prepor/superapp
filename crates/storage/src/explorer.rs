//! Live SQL Explorer snapshot loader and automated declarative schema parity verifier.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use rusqlite::Connection;
use superapp_core::AppRegistry;
use superapp_core::apps::SqlTableData;

use crate::{StorageResult, open_ro};

const EXPLORER_ROW_LIMIT: usize = 50;
const EXPLORER_CELL_MAX_CHARS: usize = 160;

/// Loads live table metadata, declarative docs, DDL, row counts, and up to 50 preview rows per
/// visible table from unified `superapp.db` to power the `SQL Explorer` app (`sql.tables` /
/// `sql.query` / `sql.row`).
pub fn load_sql_explorer_snapshot(
    db_path: &Path,
    registry: &AppRegistry,
) -> StorageResult<Vec<SqlTableData>> {
    let conn = open_ro(db_path)?;
    load_sql_explorer_from_conn(&conn, registry)
}

pub fn load_sql_explorer_from_conn(
    conn: &Connection,
    registry: &AppRegistry,
) -> StorageResult<Vec<SqlTableData>> {
    let mut stmt = conn.prepare(
        "SELECT name, COALESCE(sql, '') FROM sqlite_master
         WHERE type = 'table'
           AND name NOT LIKE 'sqlite_%'
         ORDER BY name ASC",
    )?;
    let live_tables: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::new();
    for (name, live_sql) in live_tables {
        if is_fts_shadow_table(&name) {
            continue;
        }
        let doc = registry.table(&name);
        if doc.is_some_and(|d| d.hidden_from_agent) {
            continue;
        }
        let is_virtual = live_sql
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("CREATE VIRTUAL TABLE");
        let cols = table_column_names(conn, &name)?;
        if cols.is_empty() {
            continue;
        }
        let row_count: usize = if is_virtual {
            0
        } else {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM \"{}\"", escape_ident(&name)),
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        };

        // Clip heavy text/HTML/JSON columns in SQL to keep explorer snapshots sub-millisecond.
        let select_cols: Vec<String> = cols
            .iter()
            .map(|c| {
                let esc = escape_ident(c);
                if matches!(
                    c.as_str(),
                    "body_html_raw"
                        | "body_plain"
                        | "reader_doc_json"
                        | "original_doc_json"
                        | "content_json"
                        | "quoted_json"
                        | "rendered_markdown"
                        | "output_json"
                        | "input_json"
                ) {
                    format!("SUBSTR(COALESCE(\"{esc}\", ''), 1, 160)")
                } else {
                    format!("\"{esc}\"")
                }
            })
            .collect();

        let query = format!(
            "SELECT {} FROM \"{}\" LIMIT {}",
            select_cols.join(", "),
            escape_ident(&name),
            EXPLORER_ROW_LIMIT
        );
        let mut rows = Vec::new();
        if !is_virtual
            && let Ok(mut qstmt) = conn.prepare(&query)
            && let Ok(mut iter) = qstmt.query([])
        {
            while let Ok(Some(r)) = iter.next() {
                let mut cells = Vec::with_capacity(cols.len());
                for i in 0..cols.len() {
                    let text = format_cell_value(r.get_ref_unwrap(i));
                    cells.push(text);
                }
                rows.push(cells);
            }
        }

        let description = doc
            .map(|d| d.summary.to_string())
            .unwrap_or_else(|| "SQLite table in superapp.db".into());
        let app_tag = doc.map(|d| d.app_id).unwrap_or("sqlite");
        let schema_sql = if let Some(d) = doc {
            let mut doc_block = String::new();
            doc_block.push_str(&format!("-- App: {} | {}\n", d.app_id, d.summary));
            if !d.write_policy.is_empty() {
                doc_block.push_str(&format!("-- Write policy: {}\n", d.write_policy));
            }
            if !d.read_notes.is_empty() {
                doc_block.push_str(&format!("-- Read notes: {}\n", d.read_notes));
            }
            doc_block.push_str(&live_sql);
            doc_block
        } else {
            live_sql
        };

        out.push(SqlTableData {
            name,
            description,
            row_count,
            size_label: app_tag.to_string(),
            schema_sql,
            columns: cols,
            rows,
        });
    }

    Ok(out)
}

/// Automated schema parity guard: inspects every real non-shadow table in `conn` and verifies
/// that the app's declarative [`superapp_core::TableSchemaDoc`] declarations match `PRAGMA table_info`
/// 100% (no undocumented tables, no undocumented or stale columns).
pub fn verify_schema_parity(
    conn: &Connection,
    registry: &AppRegistry,
    app_id: &str,
) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let Some(app) = registry.app(app_id) else {
        return Err(vec![format!("app '{app_id}' is not registered in AppRegistry")]);
    };

    let mut live_tables: BTreeSet<String> = BTreeSet::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    ) && let Ok(iter) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for name in iter.flatten() {
            if !is_fts_shadow_table(&name) {
                live_tables.insert(name);
            }
        }
    }

    let mut declared_map: HashMap<&str, &superapp_core::TableSchemaDoc> = HashMap::new();
    for tbl in app.tables {
        declared_map.insert(tbl.name, tbl);
        if !live_tables.contains(tbl.name) {
            errors.push(format!(
                "declared table '{}' (app '{}') is missing from live SQLite database",
                tbl.name, app_id
            ));
            continue;
        }
        match table_column_names(conn, tbl.name) {
            Ok(live_cols) => {
                let live_set: BTreeSet<String> = live_cols.into_iter().collect();
                let decl_set: BTreeSet<String> =
                    tbl.columns.iter().map(|c| c.name.to_string()).collect();
                for extra in live_set.difference(&decl_set) {
                    errors.push(format!(
                        "table '{}': live column '{}' is missing from TableSchemaDoc",
                        tbl.name, extra
                    ));
                }
                for stale in decl_set.difference(&live_set) {
                    errors.push(format!(
                        "table '{}': declared column '{}' does not exist in live SQLite schema",
                        tbl.name, stale
                    ));
                }
            }
            Err(e) => errors.push(format!("failed PRAGMA table_info({}): {e}", tbl.name)),
        }
    }

    // Also ensure every live table belonging to this app (i.e. not owned by another registered app)
    // is declared.
    for live_name in &live_tables {
        if registry.table(live_name).is_none() {
            errors.push(format!(
                "live SQLite table '{}' is not declared in ANY AppDescriptor in AppRegistry",
                live_name
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn table_column_names(conn: &Connection, table: &str) -> StorageResult<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{}\")", escape_ident(table)))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cols)
}

fn is_fts_shadow_table(name: &str) -> bool {
    const SUFFIXES: &[&str] = &["_data", "_idx", "_content", "_docsize", "_config"];
    SUFFIXES.iter().any(|suf| {
        name.strip_suffix(suf)
            .is_some_and(|base| base.ends_with("_fts"))
    })
}

fn escape_ident(s: &str) -> String {
    s.replace('"', "\"\"")
}

fn format_cell_value(v: rusqlite::types::ValueRef<'_>) -> String {
    use rusqlite::types::ValueRef;
    let raw = match v {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => format!("{f:.4}"),
        ValueRef::Text(b) => String::from_utf8_lossy(b)
            .replace(['\n', '\r', '\t'], " ")
            .trim()
            .to_string(),
        ValueRef::Blob(b) => format!("<blob {}B>", b.len()),
    };
    if raw.chars().count() <= EXPLORER_CELL_MAX_CHARS {
        raw
    } else {
        let mut s: String = raw
            .chars()
            .take(EXPLORER_CELL_MAX_CHARS.saturating_sub(1))
            .collect();
        s.push('…');
        s
    }
}
