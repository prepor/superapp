//! Live SQL Explorer snapshot loader, paginated/filtered table page loader,
//! unclipped single-row inspector loader, disk-size (`dbstat`) analyzer, and
//! automated declarative schema parity verifier.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use superapp_core::apps::{
    SqlColumnInfo, SqlExplorerSnapshot, SqlForeignKeyInfo, SqlIndexInfo, SqlRowDetail,
    SqlRowFieldDetail, SqlRowLocator, SqlScalar, SqlTableData, SqlTablePageData, SqlTriggerInfo,
    SqlValueType,
};
use superapp_core::{AppRegistry, SyncTablePolicy};

use crate::query::{is_unconditionally_denied_table, open_guarded_ro};
use crate::{StorageError, StorageResult};

pub const EXPLORER_PAGE_SIZE: usize = 100;
const EXPLORER_CELL_MAX_CHARS: usize = 200;
const EXPLORER_DETAIL_CELL_MAX_CHARS: usize = 32_768;
const EXPLORER_QUERY_TIMEOUT_MS: u64 = 1_500;
const EXPLORER_SNAPSHOT_DBSTAT_TIMEOUT_MS: u64 = 2_000;

#[derive(Clone, Debug)]
pub struct SqlPageRequest {
    pub panel_id: Option<u64>,
    pub request_id: u64,
    pub table_name: String,
    pub offset: usize,
    pub limit: usize,
    pub order_by: Option<String>,
    pub order_desc: bool,
    pub filter_text: String,
    /// Optional cooperative cancellation token checked in SQLite's `progress_handler` so
    /// superseded scans abort immediately instead of burning CPU until the 1.5s deadline.
    pub cancel: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Debug)]
pub struct SqlRowDetailRequest {
    pub table_name: String,
    pub row_key: String,
    pub request_id: u64,
    pub locator: SqlRowLocator,
}

/// Loads live table metadata, complete declarative + PRAGMA schema docs (columns, PKs in ordinal
/// order, composite FKs, explicit & implicit indexes, triggers, formatted DDL, parity notes,
/// read notes, write policy), `dbstat` storage sizes, row counts, and the first page of preview
/// rows per table from unified `superapp.db` to power the `SQL Explorer` app.
pub fn load_sql_explorer_snapshot(
    db_path: &Path,
    registry: &AppRegistry,
) -> StorageResult<SqlExplorerSnapshot> {
    let (conn, _guard) = open_guarded_ro(db_path).map_err(StorageError::Message)?;
    load_sql_explorer_from_conn(&conn, registry)
}

pub fn load_sql_explorer_from_conn(
    conn: &Connection,
    registry: &AppRegistry,
) -> StorageResult<SqlExplorerSnapshot> {
    register_explorer_functions(conn)?;

    let (db_total_bytes, db_freelist_bytes) = query_db_page_sizes(conn);
    let table_list_map = query_table_list(conn);
    let (dbstat_map, dbstat_available) = query_dbstat_sizes(conn);

    // Build table_name -> index names map (including autoindexes) for exact per-table index bytes.
    let mut table_index_names: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT tbl_name, name FROM sqlite_master WHERE type = 'index'",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        for (tbl, idx) in rows.flatten() {
            table_index_names.entry(tbl).or_default().push(idx);
        }
    }

    let mut stmt = conn.prepare(
        "SELECT name, COALESCE(sql, '') FROM main.sqlite_master
         WHERE type = 'table'
           AND name NOT LIKE 'sqlite_%'
         ORDER BY name ASC",
    )?;
    let live_tables: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    // Identify shadow tables accurately via `PRAGMA table_list` (`type == 'shadow'`), with
    // conservative fallback if `table_list` is unavailable.
    let mut shadow_tables: Vec<String> = Vec::new();
    let mut virtual_tables: Vec<String> = Vec::new();
    for (name, live_sql) in &live_tables {
        let info = table_list_map.get(name);
        let is_shadow = info
            .map(|i| i.kind == "shadow")
            .unwrap_or_else(|| is_fallback_shadow_table(name));
        let is_virtual = info
            .map(|i| i.kind == "virtual")
            .unwrap_or_else(|| {
                live_sql
                    .trim_start()
                    .to_ascii_uppercase()
                    .starts_with("CREATE VIRTUAL TABLE")
            });
        if is_shadow {
            shadow_tables.push(name.clone());
        } else if is_virtual {
            virtual_tables.push(name.clone());
        }
    }

    // Attribute each shadow table to its longest matching virtual table prefix `"{vtab}_"`.
    let mut vtab_shadows: HashMap<String, Vec<String>> = HashMap::new();
    for sh in &shadow_tables {
        let owner = virtual_tables
            .iter()
            .filter(|vt| sh.starts_with(&format!("{vt}_")))
            .max_by_key(|vt| vt.len());
        if let Some(vt) = owner {
            vtab_shadows.entry(vt.clone()).or_default().push(sh.clone());
        }
    }

    let mut out = Vec::new();
    for (name, live_sql) in live_tables {
        let tl_info = table_list_map.get(&name);
        let is_shadow = tl_info
            .map(|i| i.kind == "shadow")
            .unwrap_or_else(|| is_fallback_shadow_table(&name));
        if is_shadow || is_unconditionally_denied_table(&name) {
            continue;
        }

        let doc = registry.table(&name);
        let is_internal = doc.is_some_and(|d| d.hidden_from_agent);
        let is_virtual = tl_info
            .map(|i| i.kind == "virtual")
            .unwrap_or_else(|| {
                live_sql
                    .trim_start()
                    .to_ascii_uppercase()
                    .starts_with("CREATE VIRTUAL TABLE")
            });
        let without_rowid = tl_info.is_some_and(|i| i.without_rowid);
        let is_strict = tl_info.is_some_and(|i| i.strict);

        let live_cols = table_pragma_xcolumns(conn, &name)?;
        if live_cols.is_empty() {
            continue;
        }
        let rowid_alias = if without_rowid {
            None
        } else {
            detect_unshadowed_rowid_alias(conn, &name, &live_cols)
        };
        let has_rowid = rowid_alias.is_some();

        let (foreign_keys, fk_by_col) = table_foreign_keys(conn, &name);
        let indexes = table_indexes(conn, &name, &dbstat_map);
        let triggers = table_triggers(conn, &name);

        let pk_count = live_cols.iter().filter(|c| c.pk_ordinal > 0).count();

        let column_docs: Vec<SqlColumnInfo> = live_cols
            .iter()
            .map(|c| {
                let cdoc = doc.and_then(|d| d.columns.iter().find(|dc| dc.name == c.name));
                let sql_type = if !c.sql_type.is_empty() {
                    c.sql_type.clone()
                } else if let Some(cd) = cdoc {
                    cd.sql_type.to_string()
                } else {
                    "TEXT".into()
                };
                // Truthful SQLite nullability: ordinary non-STRICT TEXT/composite PKs allow NULL
                // unless explicitly NOT NULL, STRICT, or single-column INTEGER PRIMARY KEY.
                let is_implicit_not_null_pk = c.pk_ordinal > 0
                    && (is_strict
                        || (pk_count == 1
                            && c.pk_ordinal == 1
                            && sql_type.eq_ignore_ascii_case("INTEGER")
                            && !without_rowid));
                let nullable = if is_virtual {
                    cdoc.map(|cd| cd.nullable).unwrap_or(true)
                } else {
                    !c.notnull && !is_implicit_not_null_pk
                };
                let fks_for_col = fk_by_col.get(&c.name).cloned().unwrap_or_default();
                let first_fk = fks_for_col.first().cloned();
                SqlColumnInfo {
                    name: c.name.clone(),
                    sql_type,
                    notnull_raw: c.notnull,
                    nullable,
                    pk_ordinal: c.pk_ordinal,
                    primary_key: c.pk_ordinal > 0,
                    hidden: c.hidden,
                    default_value: c.default_value.clone(),
                    foreign_key: first_fk,
                    foreign_keys: fks_for_col,
                    description: cdoc.map(|cd| cd.description.to_string()).unwrap_or_default(),
                }
            })
            .collect();

        let columns: Vec<String> = live_cols.iter().map(|c| c.name.clone()).collect();
        let default_order = pick_default_order_column(&live_cols, is_virtual);
        let default_desc = default_order.is_some();

        let page = fetch_table_page_internal(
            conn,
            &name,
            &live_cols,
            is_virtual,
            without_rowid,
            rowid_alias,
            &SqlPageRequest {
                panel_id: None,
                request_id: 0,
                table_name: name.clone(),
                offset: 0,
                limit: EXPLORER_PAGE_SIZE,
                order_by: default_order.clone(),
                order_desc: default_desc,
                filter_text: String::new(),
                cancel: None,
            },
        );

        let app_desc = doc.and_then(|d| registry.app(d.app_id));
        let app_id = doc.map(|d| d.app_id.to_string()).unwrap_or_default();
        let app_name = app_desc
            .map(|a| a.display_name.to_string())
            .unwrap_or_else(|| {
                if app_id.is_empty() {
                    "SQLite".into()
                } else {
                    app_id.clone()
                }
            });
        let app_overview = app_desc
            .map(|a| a.agent_overview.to_string())
            .unwrap_or_default();
        let app_actions: Vec<String> = app_desc
            .map(|a| {
                a.actions
                    .iter()
                    .map(|ac| {
                        if ac.summary.is_empty() {
                            ac.name.to_string()
                        } else {
                            format!("{} — {}", ac.name, ac.summary)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let app_panel_kinds: Vec<String> = app_desc
            .map(|a| {
                a.panel_kinds
                    .iter()
                    .map(|pk| {
                        if pk.subtitle.is_empty() {
                            pk.kind.to_string()
                        } else {
                            format!("{} — {}", pk.kind, pk.subtitle)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let summary = doc
            .map(|d| d.summary.to_string())
            .unwrap_or_else(|| format!("Live SQLite table `{name}` ({} columns).", columns.len()));
        let description = doc
            .map(|d| d.description.to_string())
            .unwrap_or_else(|| summary.clone());
        let read_notes = doc.map(|d| d.read_notes.to_string()).unwrap_or_default();
        let write_policy = doc
            .map(|d| d.write_policy.to_string())
            .unwrap_or_else(|| {
                "Read-only via SQL Explorer; mutate through app actions.".into()
            });

        let canonical_ddl = doc
            .map(|d| format_ddl(d.ddl))
            .unwrap_or_default();
        let raw_ddl = if !live_sql.trim().is_empty() {
            live_sql.as_str()
        } else {
            doc.map(|d| d.ddl).unwrap_or("")
        };
        let schema_sql = format_ddl(raw_ddl);

        let schema_parity_notes = compute_table_parity_notes(&name, &live_cols, doc);

        // Compute storage bytes from `dbstat`.
        let (table_bytes, index_bytes, payload_bytes, page_count, shadow_table_count) =
            if is_virtual {
                let shadows = vtab_shadows.get(&name).map(Vec::as_slice).unwrap_or(&[]);
                let mut t_bytes = 0u64;
                let mut p_bytes = 0u64;
                let mut pages = 0u64;
                let mut found_any = false;
                for sh in shadows {
                    if let Some(st) = dbstat_map.get(sh) {
                        found_any = true;
                        t_bytes = t_bytes.saturating_add(st.pgsize);
                        p_bytes = p_bytes.saturating_add(st.payload);
                        pages = pages.saturating_add(st.pages);
                    }
                }
                if found_any {
                    (Some(t_bytes), Some(0), Some(p_bytes), Some(pages), shadows.len())
                } else {
                    (None, None, None, None, shadows.len())
                }
            } else {
                let t_stat = dbstat_map.get(&name);
                let idx_names = table_index_names.get(&name).map(Vec::as_slice).unwrap_or(&[]);
                let mut i_bytes = 0u64;
                let mut i_pages = 0u64;
                let mut any_idx_stat = false;
                for idx_name in idx_names {
                    if let Some(st) = dbstat_map.get(idx_name) {
                        any_idx_stat = true;
                        i_bytes = i_bytes.saturating_add(st.pgsize);
                        i_pages = i_pages.saturating_add(st.pages);
                    }
                }
                match t_stat {
                    Some(st) => (
                        Some(st.pgsize),
                        Some(i_bytes),
                        Some(st.payload),
                        Some(st.pages.saturating_add(i_pages)),
                        0,
                    ),
                    None if any_idx_stat => (None, Some(i_bytes), None, Some(i_pages), 0),
                    None => (None, None, None, None, 0),
                }
            };

        let size_label = if !app_id.is_empty() {
            app_id.clone()
        } else {
            "sqlite".into()
        };

        out.push(SqlTableData {
            name,
            app_id,
            app_name,
            app_overview,
            app_actions,
            app_panel_kinds,
            row_count: page.total_row_count,
            filtered_row_count: None,
            size_label,
            table_bytes,
            index_bytes,
            payload_bytes,
            page_count,
            shadow_table_count,
            summary,
            description,
            read_notes,
            write_policy,
            is_virtual,
            is_internal,
            is_strict,
            without_rowid,
            has_rowid,
            rowid_alias: rowid_alias.map(str::to_string),
            schema_sql,
            canonical_ddl,
            schema_parity_notes,
            column_docs,
            foreign_keys,
            indexes,
            triggers,
            columns,
            rows: page.rows,
            row_nulls: page.row_nulls,
            row_locators: page.row_locators,
            row_offset: page.row_offset,
            page_size: page.page_size,
            order_by: page.order_by,
            order_desc: page.order_desc,
            active_filter: page.active_filter,
            live_sql: page.live_sql,
            row_pk_values: page.row_pk_values,
            row_search_extras: page.row_search_extras,
            load_error: page.error,
        });
    }

    Ok(SqlExplorerSnapshot {
        tables: out,
        db_total_bytes,
        db_freelist_bytes,
        dbstat_available,
    })
}

/// Fetches a single paginated, optionally sorted & live-filtered page of rows for one table
/// from unified `superapp.db` (strictly read-only, parameterized, bounded by an absolute
/// per-request `progress_handler` deadline).
pub fn load_sql_table_page(
    db_path: &Path,
    req: &SqlPageRequest,
) -> StorageResult<Option<SqlTablePageData>> {
    let (conn, _guard) = open_guarded_ro(db_path).map_err(StorageError::Message)?;
    load_sql_table_page_from_conn(&conn, req)
}

pub fn load_sql_table_page_from_conn(
    conn: &Connection,
    req: &SqlPageRequest,
) -> StorageResult<Option<SqlTablePageData>> {
    register_explorer_functions(conn)?;
    let Some(meta) = validate_live_table(conn, &req.table_name)? else {
        return Ok(Some(error_page(
            req,
            req.order_by.clone(),
            req.filter_text.trim().to_string(),
            format!("Table `{}` no longer exists in SQLite.", req.table_name),
        )));
    };
    Ok(Some(fetch_table_page_internal(
        conn,
        &req.table_name,
        &meta.cols,
        meta.is_virtual,
        meta.without_rowid,
        meta.rowid_alias,
        req,
    )))
}

/// Fetches one unclipped single-row record on demand for the `sql.row` inspector (strictly
/// read-only, index-backed via typed PK or unshadowed `rowid`, with full filter/order parity on
/// offset fallback, always returning a terminal success or error record).
pub fn load_sql_row_detail(
    db_path: &Path,
    req: &SqlRowDetailRequest,
) -> StorageResult<Option<SqlRowDetail>> {
    let (conn, _guard) = open_guarded_ro(db_path).map_err(StorageError::Message)?;
    load_sql_row_detail_from_conn(&conn, req)
}

fn error_row_detail(req: &SqlRowDetailRequest, msg: impl Into<String>) -> SqlRowDetail {
    SqlRowDetail {
        table_name: req.table_name.clone(),
        row_key: req.row_key.clone(),
        request_id: req.request_id,
        locator: Some(req.locator.clone()),
        fields: Vec::new(),
        provenance_sql: None,
        error: Some(msg.into()),
    }
}

pub fn load_sql_row_detail_from_conn(
    conn: &Connection,
    req: &SqlRowDetailRequest,
) -> StorageResult<Option<SqlRowDetail>> {
    register_explorer_functions(conn)?;
    let Some(meta) = validate_live_table(conn, &req.table_name)? else {
        return Ok(Some(error_row_detail(
            req,
            format!("Table `{}` no longer exists in SQLite.", req.table_name),
        )));
    };

    let deadline = Instant::now() + Duration::from_millis(EXPLORER_QUERY_TIMEOUT_MS);
    let _guard = DeadlineGuard::install(conn, deadline, None);

    let q_table = quote_ident(&req.table_name);
    // Project each column as (bounded_value, typeof, char_or_blob_len, raw_text_utf8_bytes) so
    // huge multi-MiB blobs/HTML never trip SQLITE_TOOBIG AND embedded NUL bytes inside TEXT are
    // reliably detected (`raw_text_utf8_bytes > value.len()`) rather than silently truncated!
    let mut select_parts = Vec::with_capacity(meta.cols.len() * 4);
    for col in &meta.cols {
        let q_col = quote_ident(&col.name);
        let cap_plus_one = EXPLORER_DETAIL_CELL_MAX_CHARS + 1;
        select_parts.push(format!(
            "CASE WHEN typeof({q_col}) = 'text' THEN SUBSTR({q_col}, 1, {cap_plus_one}) WHEN typeof({q_col}) = 'blob' THEN NULL ELSE {q_col} END"
        ));
        select_parts.push(format!("typeof({q_col})"));
        select_parts.push(format!(
            "CASE WHEN typeof({q_col}) IN ('text', 'blob') THEN LENGTH({q_col}) ELSE 0 END"
        ));
        select_parts.push(format!(
            "CASE WHEN typeof({q_col}) = 'text' THEN LENGTH(CAST({q_col} AS BLOB)) ELSE 0 END"
        ));
    }
    let select_list = select_parts.join(", ");

    let (sql, bind_values, provenance_sql): (String, Vec<Value>, String) = match &req.locator {
        SqlRowLocator::RowId(rowid) => {
            let Some(alias) = meta.rowid_alias else {
                return Ok(Some(error_row_detail(
                    req,
                    "Table does not expose an unshadowed rowid.",
                )));
            };
            (
                format!("SELECT {select_list} FROM {q_table} WHERE {alias} = ?1 LIMIT 1"),
                vec![Value::Integer(*rowid)],
                format!("SELECT * FROM {q_table} WHERE {alias} = {rowid} LIMIT 1;"),
            )
        }
        SqlRowLocator::Pk(pairs) => {
            if pairs.is_empty() {
                return Ok(Some(error_row_detail(req, "Invalid empty primary key locator.")));
            }
            let mut clauses = Vec::with_capacity(pairs.len());
            let mut disp_clauses = Vec::with_capacity(pairs.len());
            let mut binds = Vec::new();
            for (col_name, scalar) in pairs {
                if !meta.cols.iter().any(|c| c.name == *col_name) {
                    return Ok(Some(error_row_detail(
                        req,
                        format!("Primary key column `{col_name}` no longer exists."),
                    )));
                }
                let q_col = quote_ident(col_name);
                match scalar_to_sqlite_value(scalar) {
                    Some(val) => {
                        binds.push(val);
                        clauses.push(format!("{q_col} = ?{}", binds.len()));
                        disp_clauses.push(format!("{q_col} = {}", scalar.sql_literal()));
                    }
                    None => {
                        clauses.push(format!("{q_col} IS NULL"));
                        disp_clauses.push(format!("{q_col} IS NULL"));
                    }
                }
            }
            (
                format!(
                    "SELECT {select_list} FROM {q_table} WHERE {} LIMIT 1",
                    clauses.join(" AND ")
                ),
                binds,
                format!(
                    "SELECT * FROM {q_table} WHERE {} LIMIT 1;",
                    disp_clauses.join(" AND ")
                ),
            )
        }
        SqlRowLocator::Offset {
            row_offset,
            order_by,
            order_desc,
            filter_text,
        } => {
            let valid_order = order_by
                .as_deref()
                .filter(|c| meta.cols.iter().any(|lc| lc.name == *c))
                .map(str::to_string)
                .or_else(|| pick_default_order_column(&meta.cols, meta.is_virtual));
            let built_filter = build_filter_where(filter_text, &meta.cols);
            let order_clause = build_order_clause(
                valid_order.as_deref(),
                *order_desc,
                &meta.cols,
                meta.rowid_alias,
                meta.is_virtual,
            );
            let mut binds: Vec<Value> = built_filter
                .bind_params
                .into_iter()
                .map(Value::Text)
                .collect();
            binds.push(Value::Integer(*row_offset as i64));
            let offset_param = binds.len();
            let prov = format!(
                "SELECT * FROM {q_table}{}{} LIMIT 1 OFFSET {row_offset};",
                built_filter.display_where_sql, order_clause
            );
            (
                format!(
                    "SELECT {select_list} FROM {q_table}{}{} LIMIT 1 OFFSET ?{offset_param}",
                    built_filter.where_sql, order_clause
                ),
                binds,
                prov,
            )
        }
    };

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(e) => return Ok(Some(error_row_detail(req, format_query_error(&e)))),
    };

    let mut rows = match stmt.query(rusqlite::params_from_iter(bind_values.iter())) {
        Ok(r) => r,
        Err(e) => return Ok(Some(error_row_detail(req, format_query_error(&e)))),
    };

    let row = match rows.next() {
        Ok(Some(r)) => r,
        Ok(None) => {
            return Ok(Some(error_row_detail(
                req,
                "Row no longer exists (deleted or primary key changed).",
            )));
        }
        Err(e) => return Ok(Some(error_row_detail(req, format_query_error(&e)))),
    };

    let mut fields = Vec::with_capacity(meta.cols.len());
    for (idx, col) in meta.cols.iter().enumerate() {
        let base = idx * 4;
        let val_ref = row.get_ref_unwrap(base);
        let typeof_str = row
            .get::<_, String>(base + 1)
            .unwrap_or_else(|_| "null".into());
        let raw_len = row.get::<_, i64>(base + 2).unwrap_or(0).max(0) as usize;
        let raw_blob_bytes = row.get::<_, i64>(base + 3).unwrap_or(0).max(0) as usize;
        let sql_type = SqlValueType::from_sqlite_typeof(&typeof_str);

        let (value, is_null, is_blob, total_chars, truncated) = match sql_type {
            SqlValueType::Null => ("NULL".to_string(), true, false, 0, false),
            SqlValueType::Blob => (
                format!("<blob {raw_len} bytes>"),
                false,
                true,
                raw_len,
                raw_len > 0,
            ),
            SqlValueType::Integer => {
                let s = match val_ref {
                    ValueRef::Integer(n) => n.to_string(),
                    _ => format_raw_value_ref(val_ref),
                };
                let len = s.chars().count();
                (s, false, false, len, false)
            }
            SqlValueType::Real => {
                let s = match val_ref {
                    ValueRef::Real(f) => format_exact_real(f),
                    _ => format_raw_value_ref(val_ref),
                };
                let len = s.chars().count();
                (s, false, false, len, false)
            }
            SqlValueType::Text => {
                let s = match val_ref {
                    ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
                    _ => format_raw_value_ref(val_ref),
                };
                let char_count = s.chars().count();
                let exact_total = raw_len.max(char_count);
                let has_embedded_nul = raw_blob_bytes > s.len();
                if exact_total > EXPLORER_DETAIL_CELL_MAX_CHARS {
                    let clipped: String = s.chars().take(EXPLORER_DETAIL_CELL_MAX_CHARS).collect();
                    (clipped, false, false, exact_total.max(raw_blob_bytes), true)
                } else if has_embedded_nul {
                    // SQLite's SUBSTR/LENGTH stop at embedded NUL; surface truncation explicitly!
                    (s, false, false, raw_blob_bytes, true)
                } else {
                    (s, false, false, exact_total, false)
                }
            }
        };

        fields.push(SqlRowFieldDetail {
            name: col.name.clone(),
            value,
            sql_type,
            is_null,
            is_blob,
            total_chars,
            truncated,
        });
    }

    Ok(Some(SqlRowDetail {
        table_name: req.table_name.clone(),
        row_key: req.row_key.clone(),
        request_id: req.request_id,
        locator: Some(req.locator.clone()),
        fields,
        provenance_sql: Some(provenance_sql),
        error: None,
    }))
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

    let tl_map = query_table_list(conn);
    let mut live_tables: BTreeSet<String> = BTreeSet::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    ) && let Ok(iter) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for name in iter.flatten() {
            let is_shadow = tl_map
                .get(&name)
                .map(|i| i.kind == "shadow")
                .unwrap_or_else(|| is_fallback_shadow_table(&name));
            if !is_shadow {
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
        match table_column_infos(conn, tbl.name) {
            Ok(live_infos) => {
                let live_set: BTreeSet<String> =
                    live_infos.iter().map(|c| c.name.clone()).collect();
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
                verify_sync_policy_invariants(tbl.name, tbl.sync, &live_infos, &mut errors);
            }
            Err(e) => errors.push(format!("failed PRAGMA table_info({}): {e}", tbl.name)),
        }
    }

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

// =============================================================================
// Internal SQLite Introspection, Storage Size, Pagination, Live Search, DDL
// =============================================================================

struct TableColInfo {
    name: String,
    sql_type: String,
    notnull: bool,
    has_default: bool,
    pk: i64,
}

fn table_column_infos(conn: &Connection, table: &str) -> StorageResult<Vec<TableColInfo>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", quote_ident(table)))?;
    let cols = stmt
        .query_map([], |r| {
            let dflt: Option<rusqlite::types::Value> = r.get(4)?;
            Ok(TableColInfo {
                name: r.get(1)?,
                sql_type: r.get(2)?,
                notnull: r.get::<_, i64>(3)? != 0,
                has_default: dflt.is_some(),
                pk: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cols)
}

fn verify_sync_policy_invariants(
    table_name: &str,
    policy: SyncTablePolicy,
    live_infos: &[TableColInfo],
    errors: &mut Vec<String>,
) {
    let (pk_col, listed_cols, required_cols, soft_delete_col): (
        &str,
        &[&str],
        &[&str],
        Option<&str>,
    ) = match policy {
        SyncTablePolicy::LocalOnly => return,
        SyncTablePolicy::AppendOnly { pk, columns } => (pk, columns, &[], None),
        SyncTablePolicy::LwwColumns {
            pk,
            columns,
            required_for_insert,
            soft_delete_col,
        } => (pk, columns, required_for_insert, soft_delete_col),
    };

    // 1. Single TEXT primary key matching declared `pk`.
    let pks: Vec<&TableColInfo> = live_infos.iter().filter(|c| c.pk > 0).collect();
    if pks.len() != 1 {
        errors.push(format!(
            "synced table '{table_name}' must have a single TEXT PRIMARY KEY (found {} PK columns)",
            pks.len()
        ));
    } else {
        let live_pk = pks[0];
        if live_pk.name != pk_col {
            errors.push(format!(
                "synced table '{table_name}' declares sync pk '{pk_col}' but SQLite PK is '{}'",
                live_pk.name
            ));
        }
        if !live_pk.sql_type.eq_ignore_ascii_case("TEXT") {
            errors.push(format!(
                "synced table '{table_name}' PK '{}' must be TEXT (found '{}')",
                live_pk.name, live_pk.sql_type
            ));
        }
    }

    // 2. Every listed sync column (and required_for_insert / soft_delete_col) exists in SQLite.
    let live_names: BTreeSet<&str> = live_infos.iter().map(|c| c.name.as_str()).collect();
    for &col in listed_cols {
        if !live_names.contains(col) {
            errors.push(format!(
                "synced table '{table_name}' sync policy column '{col}' does not exist in SQLite"
            ));
        }
    }
    for &col in required_cols {
        if !live_names.contains(col) {
            errors.push(format!(
                "synced table '{table_name}' required_for_insert column '{col}' does not exist in SQLite"
            ));
        }
    }
    if let Some(del) = soft_delete_col
        && !live_names.contains(del)
    {
        errors.push(format!(
            "synced table '{table_name}' soft_delete_col '{del}' does not exist in SQLite"
        ));
    }

    // 3. Every non-PK column must accept NULL or define an explicit SQL DEFAULT.
    for col in live_infos {
        if col.pk == 0 && col.notnull && !col.has_default {
            errors.push(format!(
                "synced table '{table_name}' non-PK column '{}' is NOT NULL without a DEFAULT (required for forward-compatible partial sync)",
                col.name
            ));
        }
    }
}

struct LiveTableMeta {
    cols: Vec<LivePragmaCol>,
    is_virtual: bool,
    without_rowid: bool,
    rowid_alias: Option<&'static str>,
}

struct LivePragmaCol {
    name: String,
    sql_type: String,
    notnull: bool,
    default_value: Option<String>,
    pk_ordinal: u32,
    hidden: u8,
}

struct TableListEntry {
    kind: String,
    without_rowid: bool,
    strict: bool,
}

struct DbStatEntry {
    pgsize: u64,
    payload: u64,
    pages: u64,
}

/// Zero-allocation ASCII case-insensitive substring check used on the fast path of `superapp_contains`.
fn contains_ascii_ci(hay: &[u8], needle_ascii: &[u8]) -> bool {
    let nlen = needle_ascii.len();
    if nlen == 0 {
        return true;
    }
    if hay.len() < nlen {
        return false;
    }
    let first = needle_ascii[0].to_ascii_lowercase();
    let last_start = hay.len() - nlen;
    let mut i = 0;
    while i <= last_start {
        if hay[i].to_ascii_lowercase() == first
            && hay[i..i + nlen].eq_ignore_ascii_case(needle_ascii)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Registers the deterministic Unicode case-folding substring scalar `superapp_contains(haystack, needle)`
/// with a zero-allocation ASCII fast path (only when both haystack and needle are pure ASCII)
/// and full Unicode `to_lowercase()` parity otherwise.
pub(crate) fn register_explorer_functions(conn: &Connection) -> StorageResult<()> {
    conn.create_scalar_function(
        "superapp_contains",
        2,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            let hay_val = ctx.get_raw(0);
            if matches!(hay_val, ValueRef::Null) {
                return Ok(0i64);
            }
            let needle_val = ctx.get_raw(1);
            // Zero-allocation fast path strictly when BOTH haystack and needle are pure ASCII,
            // guaranteeing exact parity with Rust `str::to_lowercase()` for Unicode characters
            // that fold to ASCII (such as U+212A KELVIN SIGN `K` -> `k` or U+0130 `İ` -> `i̇`).
            if let (ValueRef::Text(hay_b), ValueRef::Text(needle_b)) = (hay_val, needle_val) {
                if needle_b.is_empty() {
                    return Ok(1i64);
                }
                if hay_b.is_ascii() && needle_b.is_ascii() {
                    return Ok(if contains_ascii_ci(hay_b, needle_b) { 1i64 } else { 0i64 });
                }
            }

            let needle = match needle_val {
                ValueRef::Null => return Ok(0i64),
                ValueRef::Text(b) => String::from_utf8_lossy(b).to_lowercase(),
                ValueRef::Integer(n) => n.to_string(),
                ValueRef::Real(f) => format_exact_real(f).to_lowercase(),
                ValueRef::Blob(_) => return Ok(0i64),
            };
            if needle.is_empty() {
                return Ok(1i64);
            }
            let hay = match hay_val {
                ValueRef::Null => return Ok(0i64),
                ValueRef::Text(b) => String::from_utf8_lossy(b).to_lowercase(),
                ValueRef::Integer(n) => n.to_string(),
                ValueRef::Real(f) => format_exact_real(f).to_lowercase(),
                ValueRef::Blob(b) => format!("<blob {}b>", b.len()),
            };
            Ok(if hay.contains(&needle) { 1i64 } else { 0i64 })
        },
    )?;
    Ok(())
}

fn query_db_page_sizes(conn: &Connection) -> (Option<u64>, Option<u64>) {
    let page_size: Option<u64> = conn
        .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
        .ok()
        .and_then(|n| u64::try_from(n).ok());
    let page_count: Option<u64> = conn
        .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))
        .ok()
        .and_then(|n| u64::try_from(n).ok());
    let freelist_count: Option<u64> = conn
        .query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))
        .ok()
        .and_then(|n| u64::try_from(n).ok());
    let total = page_size.zip(page_count).map(|(ps, pc)| ps.saturating_mul(pc));
    let free = page_size
        .zip(freelist_count)
        .map(|(ps, fc)| ps.saturating_mul(fc));
    (total, free)
}

fn query_dbstat_sizes(conn: &Connection) -> (HashMap<String, DbStatEntry>, bool) {
    let mut map = HashMap::new();
    let deadline = Instant::now() + Duration::from_millis(EXPLORER_SNAPSHOT_DBSTAT_TIMEOUT_MS);
    let _guard = DeadlineGuard::install(conn, deadline, None);

    // Aggregate mode requires BOTH hidden arguments: `dbstat('main', 1)` (arg 1 = schema, arg 2 = aggregate=1).
    let agg_sql = "SELECT name, pgsize, payload, pageno FROM dbstat('main', 1)";
    if let Ok(mut stmt) = conn.prepare(agg_sql)
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
    {
        let mut ok_all = true;
        for item in rows {
            match item {
                Ok((name, pgsize, payload, pages)) => {
                    map.insert(
                        name,
                        DbStatEntry {
                            pgsize: pgsize.max(0) as u64,
                            payload: payload.max(0) as u64,
                            pages: pages.max(0) as u64,
                        },
                    );
                }
                Err(_) => {
                    ok_all = false;
                    break;
                }
            }
        }
        if ok_all && !map.is_empty() {
            return (map, true);
        }
        map.clear();
    }

    if Instant::now() >= deadline {
        return (map, false);
    }

    // Fallback to standard per-page `dbstat` aggregation (discarding partial data on timeout/error).
    let fallback_sql =
        "SELECT name, SUM(pgsize), SUM(payload), COUNT(*) FROM dbstat('main') GROUP BY name";
    if let Ok(mut stmt) = conn.prepare(fallback_sql)
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
    {
        let mut ok_all = true;
        for item in rows {
            match item {
                Ok((name, pgsize, payload, pages)) => {
                    map.insert(
                        name,
                        DbStatEntry {
                            pgsize: pgsize.max(0) as u64,
                            payload: payload.max(0) as u64,
                            pages: pages.max(0) as u64,
                        },
                    );
                }
                Err(_) => {
                    ok_all = false;
                    break;
                }
            }
        }
        if ok_all {
            return (map, true);
        }
        map.clear();
    }
    (map, false)
}

fn query_table_list(conn: &Connection) -> HashMap<String, TableListEntry> {
    let mut map = HashMap::new();
    let Ok(mut stmt) = conn.prepare("PRAGMA table_list") else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?, // schema
            r.get::<_, String>(1)?, // name
            r.get::<_, String>(2)?, // type
            r.get::<_, i64>(4)?,    // wr (WITHOUT ROWID)
            r.get::<_, i64>(5)?,    // strict
        ))
    }) else {
        return map;
    };
    for (schema, name, kind, wr, strict) in rows.flatten() {
        if schema == "main" {
            map.insert(
                name,
                TableListEntry {
                    kind,
                    without_rowid: wr != 0,
                    strict: strict != 0,
                },
            );
        }
    }
    map
}

/// Picks an unshadowed SQLite implicit rowid alias (`_rowid_`, `rowid`, `oid`) verified against
/// the table's actual column names AND a live prepare probe, returning `None` if all are shadowed
/// or unsupported.
fn detect_unshadowed_rowid_alias(
    conn: &Connection,
    table_name: &str,
    cols: &[LivePragmaCol],
) -> Option<&'static str> {
    let q_tbl = quote_ident(table_name);
    for alias in ["_rowid_", "rowid", "oid"] {
        if cols.iter().any(|c| c.name.eq_ignore_ascii_case(alias)) {
            continue;
        }
        let sql = format!("SELECT {alias} FROM {q_tbl} LIMIT 0");
        if conn.prepare(&sql).is_ok() {
            return Some(alias);
        }
    }
    None
}

fn validate_live_table(conn: &Connection, table_name: &str) -> StorageResult<Option<LiveTableMeta>> {
    if table_name.is_empty()
        || table_name.starts_with("sqlite_")
        || is_unconditionally_denied_table(table_name)
    {
        return Ok(None);
    }
    let tl_map = query_table_list(conn);
    if let Some(info) = tl_map.get(table_name)
        && info.kind == "shadow"
    {
        return Ok(None);
    }
    let mut stmt = conn.prepare(
        "SELECT COALESCE(sql, '') FROM sqlite_master WHERE type = 'table' AND name = ?1",
    )?;
    let mut rows = stmt.query([table_name])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let live_sql: String = row.get(0)?;
    let tl_info = tl_map.get(table_name);
    let is_virtual = tl_info
        .map(|i| i.kind == "virtual")
        .unwrap_or_else(|| {
            live_sql
                .trim_start()
                .to_ascii_uppercase()
                .starts_with("CREATE VIRTUAL TABLE")
        });
    let without_rowid = tl_info.is_some_and(|i| i.without_rowid);
    let cols = table_pragma_xcolumns(conn, table_name)?;
    if cols.is_empty() {
        return Ok(None);
    }
    let rowid_alias = if without_rowid {
        None
    } else {
        detect_unshadowed_rowid_alias(conn, table_name, &cols)
    };
    Ok(Some(LiveTableMeta {
        cols,
        is_virtual,
        without_rowid,
        rowid_alias,
    }))
}

fn table_pragma_xcolumns(conn: &Connection, table_name: &str) -> StorageResult<Vec<LivePragmaCol>> {
    // Use `PRAGMA table_xinfo` so normal (0) and generated virtual/stored (2/3) columns are
    // captured accurately, while omitting synthetic virtual-table control columns (hidden == 1,
    // such as FTS5's magic MATCH table column and `rank`).
    let pragma = format!("PRAGMA table_xinfo({})", quote_ident(table_name));
    let mut stmt = conn.prepare(&pragma)?;
    let cols: Vec<LivePragmaCol> = stmt
        .query_map([], |r| {
            Ok(LivePragmaCol {
                name: r.get::<_, String>(1)?,
                sql_type: r.get::<_, String>(2)?,
                notnull: r.get::<_, i64>(3)? != 0,
                default_value: r.get::<_, Option<String>>(4)?,
                pk_ordinal: r.get::<_, i64>(5)?.max(0) as u32,
                hidden: r.get::<_, i64>(6)?.clamp(0, 255) as u8,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|c| c.hidden != 1)
        .collect();
    Ok(cols)
}

fn table_foreign_keys(
    conn: &Connection,
    table_name: &str,
) -> (Vec<SqlForeignKeyInfo>, HashMap<String, Vec<String>>) {
    struct FkPart {
        seq: i64,
        target: String,
        from: String,
        to: String,
        on_update: String,
        on_delete: String,
        match_clause: String,
    }
    let mut by_id: BTreeMap<i64, Vec<FkPart>> = BTreeMap::new();
    let pragma = format!("PRAGMA foreign_key_list({})", quote_ident(table_name));
    if let Ok(mut stmt) = conn.prepare(&pragma)
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                FkPart {
                    seq: r.get::<_, i64>(1)?,
                    target: r.get::<_, String>(2)?,
                    from: r.get::<_, String>(3)?,
                    to: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    on_update: r.get::<_, String>(5)?,
                    on_delete: r.get::<_, String>(6)?,
                    match_clause: r.get::<_, String>(7)?,
                },
            ))
        })
    {
        for (id, part) in rows.flatten() {
            by_id.entry(id).or_default().push(part);
        }
    }

    let mut fks = Vec::new();
    let mut by_col: HashMap<String, Vec<String>> = HashMap::new();
    for (id, mut parts) in by_id {
        parts.sort_by_key(|p| p.seq);
        let target_table = parts[0].target.clone();
        let on_update = parts[0].on_update.clone();
        let on_delete = parts[0].on_delete.clone();
        let match_clause = parts[0].match_clause.clone();
        let from_columns: Vec<String> = parts.iter().map(|p| p.from.clone()).collect();
        let to_columns: Vec<String> = parts
            .iter()
            .filter(|p| !p.to.is_empty())
            .map(|p| p.to.clone())
            .collect();

        let fk = SqlForeignKeyInfo {
            id,
            from_columns: from_columns.clone(),
            target_table: target_table.clone(),
            to_columns: to_columns.clone(),
            on_update: on_update.clone(),
            on_delete: on_delete.clone(),
            match_clause: match_clause.clone(),
        };

        for (i, from_col) in from_columns.iter().enumerate() {
            let mut label = if let Some(to_col) = to_columns.get(i) {
                format!("{target_table}({to_col})")
            } else {
                target_table.clone()
            };
            if from_columns.len() > 1 {
                label.push_str(&format!(" [composite fk#{id}]"));
            }
            if !on_delete.is_empty() && !on_delete.eq_ignore_ascii_case("NO ACTION") {
                label.push_str(&format!(" ON DELETE {on_delete}"));
            }
            if !on_update.is_empty() && !on_update.eq_ignore_ascii_case("NO ACTION") {
                label.push_str(&format!(" ON UPDATE {on_update}"));
            }
            if !match_clause.is_empty() && !match_clause.eq_ignore_ascii_case("NONE") {
                label.push_str(&format!(" MATCH {match_clause}"));
            }
            by_col.entry(from_col.clone()).or_default().push(label);
        }

        fks.push(fk);
    }

    (fks, by_col)
}

fn table_indexes(
    conn: &Connection,
    table_name: &str,
    dbstat_map: &HashMap<String, DbStatEntry>,
) -> Vec<SqlIndexInfo> {
    let mut sql_by_name: HashMap<String, String> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT name, COALESCE(sql, '') FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1",
    ) && let Ok(rows) = stmt.query_map([table_name], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        for (name, sql) in rows.flatten() {
            sql_by_name.insert(name, sql);
        }
    }

    let mut out = Vec::new();
    let pragma = format!("PRAGMA index_list({})", quote_ident(table_name));
    if let Ok(mut stmt) = conn.prepare(&pragma)
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?, // name
                r.get::<_, i64>(2)? != 0, // unique
                r.get::<_, String>(3)?, // origin: c, u, pk
                r.get::<_, i64>(4)? != 0, // partial
            ))
        })
    {
        for (name, unique, origin, partial) in rows.flatten() {
            let mut cols = Vec::new();
            let xpragma = format!("PRAGMA index_xinfo({})", quote_ident(&name));
            if let Ok(mut xstmt) = conn.prepare(&xpragma)
                && let Ok(xrows) = xstmt.query_map([], |r| {
                    Ok((
                        r.get::<_, Option<String>>(2)?, // col name (NULL for rowid/expr)
                        r.get::<_, i64>(3)? != 0,       // desc
                        r.get::<_, i64>(5)? != 0,       // key (1=key col, 0=aux col)
                    ))
                })
            {
                for (cname, desc, is_key) in xrows.flatten() {
                    if !is_key {
                        continue;
                    }
                    let label = cname.unwrap_or_else(|| "<expr>".into());
                    if desc {
                        cols.push(format!("{label} DESC"));
                    } else {
                        cols.push(label);
                    }
                }
            }

            let raw_sql = sql_by_name.get(&name).map(String::as_str).unwrap_or("");
            let sql = if !raw_sql.trim().is_empty() {
                format!("{};", raw_sql.trim().trim_end_matches(';'))
            } else {
                let kind = match origin.as_str() {
                    "pk" => "PRIMARY KEY autoindex",
                    "u" => "UNIQUE autoindex",
                    _ => "autoindex",
                };
                format!("-- {kind} on {}({})", table_name, cols.join(", "))
            };
            let size_bytes = dbstat_map.get(&name).map(|s| s.pgsize);
            out.push(SqlIndexInfo {
                name,
                sql,
                unique,
                partial,
                origin,
                columns: cols,
                size_bytes,
            });
        }
    }

    // Sort explicit indexes first, then UNIQUE/PK autoindexes, alphabetically within each group.
    out.sort_by(|a, b| {
        let rank = |o: &str| match o {
            "c" => 0u8,
            "u" => 1u8,
            "pk" => 2u8,
            _ => 3u8,
        };
        rank(&a.origin)
            .cmp(&rank(&b.origin))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn table_triggers(conn: &Connection, table_name: &str) -> Vec<SqlTriggerInfo> {
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT name, COALESCE(sql, '') FROM sqlite_master
         WHERE type = 'trigger' AND tbl_name = ?1
         ORDER BY name ASC",
    ) && let Ok(rows) = stmt.query_map([table_name], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        for (name, sql) in rows.flatten() {
            out.push(SqlTriggerInfo {
                name,
                sql: format_ddl(&sql),
            });
        }
    }
    out
}

fn compute_table_parity_notes(
    table_name: &str,
    live_cols: &[LivePragmaCol],
    doc: Option<&superapp_core::TableSchemaDoc>,
) -> Vec<String> {
    let Some(doc) = doc else {
        return vec![format!(
            "Table `{table_name}` is live in SQLite but has no declarative TableSchemaDoc in AppRegistry."
        )];
    };
    let mut notes = Vec::new();
    let live_visible: BTreeSet<&str> = live_cols
        .iter()
        .filter(|c| c.hidden == 0)
        .map(|c| c.name.as_str())
        .collect();
    let doc_cols: BTreeSet<&str> = doc.columns.iter().map(|c| c.name).collect();
    for extra in live_visible.difference(&doc_cols) {
        notes.push(format!(
            "Live column `{extra}` is not documented in TableSchemaDoc."
        ));
    }
    for stale in doc_cols.difference(&live_visible) {
        notes.push(format!(
            "Declared column `{stale}` is missing from live SQLite schema."
        ));
    }
    notes
}

fn pick_default_order_column(cols: &[LivePragmaCol], is_virtual: bool) -> Option<String> {
    if is_virtual {
        return None;
    }
    const PREFERRED: &[&str] = &[
        "updated_at",
        "updated_ms",
        "date_ms",
        "last_message_at",
        "created_at",
        "created_ms",
        "started_ms",
        "started_at",
        "applied_at",
        "last_synced_at",
    ];
    for pref in PREFERRED {
        if cols.iter().any(|c| c.name == *pref) {
            return Some((*pref).to_string());
        }
    }
    let mut pks: Vec<&LivePragmaCol> = cols.iter().filter(|c| c.pk_ordinal > 0).collect();
    pks.sort_by_key(|c| c.pk_ordinal);
    pks.first().map(|c| c.name.clone())
}

fn pk_columns_ordered(cols: &[LivePragmaCol]) -> Vec<&LivePragmaCol> {
    let mut pks: Vec<&LivePragmaCol> = cols.iter().filter(|c| c.pk_ordinal > 0).collect();
    pks.sort_by_key(|c| c.pk_ordinal);
    pks
}

fn build_order_clause(
    order_by: Option<&str>,
    order_desc: bool,
    cols: &[LivePragmaCol],
    rowid_alias: Option<&'static str>,
    is_virtual: bool,
) -> String {
    let dir = if order_desc { "DESC" } else { "ASC" };
    let pks = pk_columns_ordered(cols);
    let mut parts: Vec<String> = Vec::new();

    if let Some(col) = order_by {
        parts.push(format!("{} {dir}", quote_ident(col)));
        // Deterministic tiebreaker so ties on timestamps never duplicate or skip rows across pages!
        let sole_pk = pks.len() == 1 && pks[0].name == col;
        if !sole_pk {
            if !pks.is_empty() {
                for pk in &pks {
                    if pk.name != col {
                        parts.push(format!("{} {dir}", quote_ident(&pk.name)));
                    }
                }
            } else if let Some(alias) = rowid_alias {
                parts.push(format!("{alias} {dir}"));
            }
        }
    } else if is_virtual && let Some(alias) = rowid_alias {
        parts.push(format!("{alias} {dir}"));
    } else if !pks.is_empty() {
        for pk in &pks {
            parts.push(format!("{} {dir}", quote_ident(&pk.name)));
        }
    } else if let Some(alias) = rowid_alias {
        parts.push(format!("{alias} {dir}"));
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", parts.join(", "))
    }
}

fn fetch_table_page_internal(
    conn: &Connection,
    table_name: &str,
    live_cols: &[LivePragmaCol],
    is_virtual: bool,
    without_rowid: bool,
    rowid_alias: Option<&'static str>,
    req: &SqlPageRequest,
) -> SqlTablePageData {
    let deadline = Instant::now() + Duration::from_millis(EXPLORER_QUERY_TIMEOUT_MS);
    let _guard = DeadlineGuard::install(conn, deadline, req.cancel.clone());

    let q_table = quote_ident(table_name);
    let limit = req.limit.clamp(1, 500);
    let trimmed_filter = req.filter_text.trim().to_string();

    // Validate requested `order_by` against actual table columns (allowlist).
    let valid_order_by = req
        .order_by
        .as_deref()
        .filter(|c| live_cols.iter().any(|lc| lc.name == *c))
        .map(str::to_string)
        .or_else(|| pick_default_order_column(live_cols, is_virtual));

    let pks = pk_columns_ordered(live_cols);
    let order_clause = build_order_clause(
        valid_order_by.as_deref(),
        req.order_desc,
        live_cols,
        rowid_alias,
        is_virtual,
    );

    let built_filter = build_filter_where(&trimmed_filter, live_cols);

    // 1. Total row count (never silently swallow timeout/error!).
    let total_row_count = match conn.query_row(
        &format!("SELECT COUNT(*) FROM {q_table}"),
        [],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(n) => n.max(0) as usize,
        Err(e) => {
            return error_page(req, valid_order_by, trimmed_filter, format_query_error(&e));
        }
    };

    if Instant::now() >= deadline {
        return error_page(
            req,
            valid_order_by,
            trimmed_filter,
            "Query timed out (>1.5s) — narrow your filter or target a specific @column.".into(),
        );
    }

    // 2. Filtered row count (only when filter is non-empty).
    let matched_row_count = if built_filter.where_sql.is_empty() {
        total_row_count
    } else {
        let count_sql = format!("SELECT COUNT(*) FROM {q_table}{}", built_filter.where_sql);
        match conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(built_filter.bind_params.iter()),
            |r| r.get::<_, i64>(0),
        ) {
            Ok(n) => n.max(0) as usize,
            Err(e) => {
                return error_page(req, valid_order_by, trimmed_filter, format_query_error(&e));
            }
        }
    };

    if Instant::now() >= deadline {
        return error_page(
            req,
            valid_order_by,
            trimmed_filter,
            "Query timed out (>1.5s) — narrow your filter or target a specific @column.".into(),
        );
    }

    // Clamp offset to valid page boundary when filtered result shrinks.
    let effective_offset = if matched_row_count == 0 {
        0
    } else if req.offset >= matched_row_count {
        ((matched_row_count - 1) / limit) * limit
    } else {
        req.offset
    };

    // 3. Projection: clip massive text columns in SQL for preview display while keeping PK columns
    //    (and trailing `_rowid_` when available) completely unclipped & typed for exact locators!
    let pk_names: BTreeSet<&str> = pks.iter().map(|c| c.name.as_str()).collect();
    let mut select_exprs: Vec<String> = live_cols
        .iter()
        .map(|c| {
            let q = quote_ident(&c.name);
            if !pk_names.contains(c.name.as_str()) && is_heavy_text_column(&c.name) {
                format!(
                    "CASE WHEN typeof({q}) = 'text' AND LENGTH({q}) > 240 THEN SUBSTR({q}, 1, 240) || '…' ELSE {q} END"
                )
            } else {
                q
            }
        })
        .collect();

    if let Some(alias) = rowid_alias {
        select_exprs.push(alias.into());
    }

    let select_sql = format!(
        "SELECT {} FROM {q_table}{}{} LIMIT {limit} OFFSET {effective_offset}",
        select_exprs.join(", "),
        built_filter.where_sql,
        order_clause
    );

    // Accurate human-readable provenance SQL (portable standard SQL with explicit note if live Unicode folding applied).
    let display_cols = live_cols
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let unicode_note = if built_filter.used_unicode_folding {
        " /* Unicode case-folding applied live */"
    } else {
        ""
    };
    let live_sql = format!(
        "SELECT {display_cols} FROM {q_table}{}{}{} LIMIT {limit} OFFSET {effective_offset};",
        built_filter.display_where_sql, unicode_note, order_clause
    );

    let pk_col_indices: Vec<(String, usize)> = pks
        .iter()
        .filter_map(|pk| {
            live_cols
                .iter()
                .position(|c| c.name == pk.name)
                .map(|idx| (pk.name.clone(), idx))
        })
        .collect();

    let mut rows = Vec::new();
    let mut row_nulls = Vec::new();
    let mut row_locators = Vec::new();
    let mut row_pk_values = Vec::new();
    let mut row_search_extras = Vec::new();

    let mut stmt = match conn.prepare(&select_sql) {
        Ok(s) => s,
        Err(e) => {
            return error_page(req, valid_order_by, trimmed_filter, format_query_error(&e));
        }
    };
    let mut iter = match stmt.query(rusqlite::params_from_iter(built_filter.bind_params.iter())) {
        Ok(r) => r,
        Err(e) => {
            return error_page(req, valid_order_by, trimmed_filter, format_query_error(&e));
        }
    };

    let mut row_idx = 0usize;
    loop {
        match iter.next() {
            Ok(Some(row)) => {
                let mut vals = Vec::with_capacity(live_cols.len());
                let mut nulls = Vec::with_capacity(live_cols.len());
                for idx in 0..live_cols.len() {
                    let vref = row.get_ref_unwrap(idx);
                    nulls.push(matches!(vref, ValueRef::Null));
                    vals.push(format_cell_value(vref));
                }

                // Extract stable typed locator for this exact row!
                let rowid_opt = if rowid_alias.is_some() {
                    row.get::<_, i64>(live_cols.len()).ok()
                } else {
                    None
                };

                let locator = if !pk_col_indices.is_empty() {
                    let mut pairs = Vec::with_capacity(pk_col_indices.len());
                    let mut any_null = false;
                    for (cname, cidx) in &pk_col_indices {
                        let sc = value_ref_to_scalar(row.get_ref_unwrap(*cidx));
                        if matches!(sc, SqlScalar::Null) {
                            any_null = true;
                        }
                        pairs.push((cname.clone(), sc));
                    }
                    if any_null && !without_rowid && let Some(rid) = rowid_opt {
                        SqlRowLocator::RowId(rid)
                    } else {
                        SqlRowLocator::Pk(pairs)
                    }
                } else if let Some(rid) = rowid_opt {
                    SqlRowLocator::RowId(rid)
                } else {
                    SqlRowLocator::Offset {
                        row_offset: effective_offset.saturating_add(row_idx),
                        order_by: valid_order_by.clone(),
                        order_desc: req.order_desc,
                        filter_text: trimmed_filter.clone(),
                    }
                };

                let legacy_pk_str = if pk_col_indices.len() == 1 {
                    let (_, cidx) = &pk_col_indices[0];
                    format_raw_pk(row.get_ref_unwrap(*cidx))
                } else {
                    None
                };

                rows.push(vals);
                row_nulls.push(nulls);
                row_locators.push(locator);
                row_pk_values.push(legacy_pk_str);
                row_search_extras.push(built_filter.plain_terms_lower.clone());
                row_idx += 1;
            }
            Ok(None) => break,
            Err(e) => {
                return error_page(req, valid_order_by, trimmed_filter, format_query_error(&e));
            }
        }
    }

    SqlTablePageData {
        panel_id: req.panel_id,
        request_id: req.request_id,
        table_name: table_name.to_string(),
        total_row_count,
        matched_row_count,
        row_offset: effective_offset,
        page_size: limit,
        order_by: valid_order_by,
        order_desc: req.order_desc,
        active_filter: trimmed_filter,
        live_sql,
        rows,
        row_nulls,
        row_locators,
        row_pk_values,
        row_search_extras,
        error: None,
    }
}

fn error_page(
    req: &SqlPageRequest,
    order_by: Option<String>,
    active_filter: String,
    err: String,
) -> SqlTablePageData {
    SqlTablePageData {
        panel_id: req.panel_id,
        request_id: req.request_id,
        table_name: req.table_name.clone(),
        total_row_count: 0,
        matched_row_count: 0,
        row_offset: req.offset,
        page_size: req.limit.clamp(1, 500),
        order_by,
        order_desc: req.order_desc,
        active_filter,
        live_sql: String::new(),
        rows: Vec::new(),
        row_nulls: Vec::new(),
        row_locators: Vec::new(),
        row_pk_values: Vec::new(),
        row_search_extras: Vec::new(),
        error: Some(err),
    }
}

fn format_query_error(err: &rusqlite::Error) -> String {
    match err {
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            "Query timed out (>1.5s) — narrow your filter or target a specific @column.".into()
        }
        other => format!("SQLite error: {other}"),
    }
}

struct BuiltFilter {
    where_sql: String,
    display_where_sql: String,
    bind_params: Vec<String>,
    plain_terms_lower: String,
    used_unicode_folding: bool,
}

/// Massive raw HTML / serialized AST blobs skipped during unscoped plain-text scans so filtering
/// 5,000+ `messages` stays fast (<100ms), while still 100% searchable via explicit `@col:value`.
fn is_plain_search_excluded_col(name: &str) -> bool {
    matches!(
        name,
        "body_html_raw"
            | "reader_doc_json"
            | "original_doc_json"
            | "media_refs_json"
            | "folder_map_json"
            | "contexts_json"
            | "sql_queries_json"
            | "approval_meta_json"
            | "content_json"
    )
}

/// Parses ListView filter tokens (`plain`, `"quoted phrase"`, `@col:val`, `@not:col:val`,
/// `@has_error`, `@not:has_error`) into parameterized SQLite `WHERE` predicates using
/// `superapp_contains` (ASCII zero-alloc fast path + Unicode fallback) plus a portable display clause.
fn build_filter_where(filter_text: &str, cols: &[LivePragmaCol]) -> BuiltFilter {
    let tokens = tokenize_filter_input(filter_text);
    if tokens.is_empty() {
        return BuiltFilter {
            where_sql: String::new(),
            display_where_sql: String::new(),
            bind_params: Vec::new(),
            plain_terms_lower: String::new(),
            used_unicode_folding: false,
        };
    }

    let col_lookup: HashMap<String, String> = cols
        .iter()
        .map(|c| (c.name.to_ascii_lowercase(), c.name.clone()))
        .collect();

    // Exclude huge raw HTML / serialized AST blobs from unscoped plain-text scans while keeping
    // `body_plain`, `snippet`, `subject`, `quoted_json`, etc. searchable (and every column via `@col:`).
    let mut searchable_cols: Vec<&str> = cols
        .iter()
        .filter(|c| !is_plain_search_excluded_col(&c.name))
        .map(|c| c.name.as_str())
        .collect();
    if searchable_cols.is_empty() {
        searchable_cols = cols.iter().map(|c| c.name.as_str()).collect();
    }

    let mut clauses: Vec<String> = Vec::new();
    let mut display_clauses: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();
    let mut plain_terms: Vec<String> = Vec::new();
    let mut used_unicode_folding = false;

    for raw_tok in tokens {
        if raw_tok.is_empty() {
            continue;
        }
        if let Some(tag_body) = raw_tok.strip_prefix('@') {
            let (negated, rest) = if tag_body
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("not:"))
            {
                (true, &tag_body[4..])
            } else {
                (false, tag_body)
            };

            if rest.eq_ignore_ascii_case("has_error") {
                let err_cols: Vec<&str> = cols
                    .iter()
                    .filter(|c| {
                        let l = c.name.to_ascii_lowercase();
                        l.contains("error") || l == "lifecycle" || l == "status"
                    })
                    .map(|c| c.name.as_str())
                    .collect();
                if !err_cols.is_empty() {
                    let mut sub = Vec::new();
                    let mut disp_sub = Vec::new();
                    for ec in err_cols {
                        let q = quote_ident(ec);
                        let l = ec.to_ascii_lowercase();
                        if l.contains("error") {
                            let s = format!("({q} IS NOT NULL AND TRIM(CAST({q} AS TEXT)) != '')");
                            sub.push(s.clone());
                            disp_sub.push(s);
                        } else {
                            sub.push(format!(
                                "(superapp_contains({q}, 'failed') = 1 OR superapp_contains({q}, 'error') = 1)"
                            ));
                            disp_sub.push(format!(
                                "(LOWER(CAST({q} AS TEXT)) LIKE '%failed%' OR LOWER(CAST({q} AS TEXT)) LIKE '%error%')"
                            ));
                        }
                    }
                    let joined = format!("({})", sub.join(" OR "));
                    let disp_joined = format!("({})", disp_sub.join(" OR "));
                    clauses.push(if negated {
                        format!("NOT {joined}")
                    } else {
                        joined
                    });
                    display_clauses.push(if negated {
                        format!("NOT {disp_joined}")
                    } else {
                        disp_joined
                    });
                }
                continue;
            }

            if let Some((tag_name, tag_val)) = rest.split_once(':') {
                let val_clean = unquote_token(tag_val);
                if val_clean.is_empty() {
                    continue;
                }
                if let Some(real_col) = col_lookup.get(&tag_name.to_ascii_lowercase()) {
                    let q = quote_ident(real_col);
                    if val_clean.eq_ignore_ascii_case("null") {
                        let pred = if negated {
                            format!("{q} IS NOT NULL")
                        } else {
                            format!("{q} IS NULL")
                        };
                        clauses.push(pred.clone());
                        display_clauses.push(pred);
                    } else {
                        if !val_clean.is_ascii() {
                            used_unicode_folding = true;
                        }
                        let idx = params.len() + 1;
                        let needle_lc = val_clean.to_lowercase();
                        params.push(needle_lc.clone());
                        if negated {
                            clauses.push(format!(
                                "({q} IS NULL OR superapp_contains({q}, ?{idx}) = 0)"
                            ));
                            display_clauses.push(format!(
                                "({q} IS NULL OR superapp_contains({q}, '{}') = 0)",
                                sql_escape_string(&needle_lc)
                            ));
                        } else {
                            clauses.push(format!("superapp_contains({q}, ?{idx}) = 1"));
                            display_clauses.push(format!(
                                "superapp_contains({q}, '{}') = 1",
                                sql_escape_string(&needle_lc)
                            ));
                        }
                    }
                }
                continue;
            }
            continue;
        }

        // Plain free-text search token across non-blob columns (Unicode case-insensitive).
        let term = unquote_token(&raw_tok);
        if term.is_empty() {
            continue;
        }
        if !term.is_ascii() {
            used_unicode_folding = true;
        }
        plain_terms.push(term.to_lowercase());
        if !searchable_cols.is_empty() {
            let idx = params.len() + 1;
            let term_lc = term.to_lowercase();
            params.push(term_lc.clone());
            let ors: Vec<String> = searchable_cols
                .iter()
                .map(|c| format!("superapp_contains({}, ?{idx}) = 1", quote_ident(c)))
                .collect();
            let display_ors: Vec<String> = searchable_cols
                .iter()
                .map(|c| {
                    format!(
                        "superapp_contains({}, '{}') = 1",
                        quote_ident(c),
                        sql_escape_string(&term_lc)
                    )
                })
                .collect();
            clauses.push(format!("({})", ors.join(" OR ")));
            display_clauses.push(format!("({})", display_ors.join(" OR ")));
        }
    }

    if clauses.is_empty() {
        BuiltFilter {
            where_sql: String::new(),
            display_where_sql: String::new(),
            bind_params: Vec::new(),
            plain_terms_lower: plain_terms.join(" "),
            used_unicode_folding,
        }
    } else {
        BuiltFilter {
            where_sql: format!(" WHERE {}", clauses.join(" AND ")),
            display_where_sql: format!(" WHERE {}", display_clauses.join(" AND ")),
            bind_params: params,
            plain_terms_lower: plain_terms.join(" "),
            used_unicode_folding,
        }
    }
}

fn tokenize_filter_input(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn unquote_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.trim_matches('"').to_string()
    }
}

fn sql_escape_string(s: &str) -> String {
    s.replace('\'', "''")
}

fn is_heavy_text_column(name: &str) -> bool {
    matches!(
        name,
        "body_plain"
            | "body_html_raw"
            | "reader_doc_json"
            | "original_doc_json"
            | "quoted_json"
            | "attachments_json"
            | "references_hdr"
            | "folder_map_json"
            | "contexts_json"
            | "input_json"
            | "output_json"
            | "thinking"
            | "content_text"
            | "snippet"
    )
}

fn is_fallback_shadow_table(name: &str) -> bool {
    name.ends_with("_fts_data")
        || name.ends_with("_fts_idx")
        || name.ends_with("_fts_content")
        || name.ends_with("_fts_docsize")
        || name.ends_with("_fts_config")
        || name.ends_with("_fts_segments")
        || name.ends_with("_fts_segdir")
        || name.ends_with("_fts_stat")
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn value_ref_to_scalar(val: ValueRef<'_>) -> SqlScalar {
    match val {
        ValueRef::Null => SqlScalar::Null,
        ValueRef::Integer(n) => SqlScalar::Int(n),
        ValueRef::Real(f) => SqlScalar::from_real(f),
        ValueRef::Text(b) => SqlScalar::Text(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => {
            let mut hex = String::with_capacity(b.len() * 2);
            for byte in b {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{byte:02x}");
            }
            SqlScalar::BlobHex(hex)
        }
    }
}

fn scalar_to_sqlite_value(sc: &SqlScalar) -> Option<Value> {
    match sc {
        SqlScalar::Null => None,
        SqlScalar::Int(n) => Some(Value::Integer(*n)),
        SqlScalar::RealBits(bits) => Some(Value::Real(f64::from_bits(*bits))),
        SqlScalar::Text(s) => Some(Value::Text(s.clone())),
        SqlScalar::BlobHex(hex) => {
            let mut bytes = Vec::with_capacity(hex.len() / 2);
            let raw = hex.as_bytes();
            let mut i = 0;
            while i + 1 < raw.len() {
                if let Ok(part) = std::str::from_utf8(&raw[i..i + 2])
                    && let Ok(b) = u8::from_str_radix(part, 16)
                {
                    bytes.push(b);
                }
                i += 2;
            }
            Some(Value::Blob(bytes))
        }
    }
}

fn format_exact_real(f: f64) -> String {
    if f.is_finite() {
        let s = format!("{f}");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            s
        } else {
            format!("{s}.0")
        }
    } else {
        "NULL".into()
    }
}

fn format_raw_pk(val: ValueRef<'_>) -> Option<String> {
    match val {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(f) => Some(format_exact_real(f)),
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

fn format_raw_value_ref(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(f) => format_exact_real(f),
        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned(),
        ValueRef::Blob(b) => format!("<blob {} bytes>", b.len()),
    }
}

fn format_cell_value(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(f) => format!("{f:.4}"),
        ValueRef::Text(b) => {
            let s = String::from_utf8_lossy(b);
            let single = s.replace(['\r', '\n', '\t'], " ");
            let trimmed = single.trim();
            let count = trimmed.chars().count();
            if count > EXPLORER_CELL_MAX_CHARS {
                let prefix: String = trimmed.chars().take(EXPLORER_CELL_MAX_CHARS - 1).collect();
                format!("{}…", prefix.trim_end())
            } else {
                trimmed.to_string()
            }
        }
        ValueRef::Blob(b) => format!("<blob {}B>", b.len()),
    }
}

/// Cleans and formats SQLite DDL (`CREATE TABLE ...`) for legible display in Schema Docs:
/// - Dedents common leading whitespace on already multi-line DDL.
/// - Splits compact single-line `CREATE TABLE foo (a TEXT, b INT)` onto clean indented lines
///   while respecting nested parentheses and string literals, and preserving spaces before
///   table options like `WITHOUT ROWID` / `STRICT`.
pub fn format_ddl(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed.trim_end_matches(';').trim();

    if normalized.contains('\n') {
        let lines: Vec<&str> = normalized.lines().collect();
        // Count only ASCII space/tab bytes so slicing is guaranteed UTF-8 char-boundary safe!
        let ascii_indent = |l: &str| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        let min_indent = lines
            .iter()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .map(|l| ascii_indent(l))
            .min()
            .unwrap_or(0);
        let mut out = String::with_capacity(normalized.len() + 2);
        for (idx, line) in lines.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            if idx == 0 {
                out.push_str(line.trim());
            } else if line.trim().is_empty() {
                // keep empty line clean
            } else {
                let strip = min_indent.min(ascii_indent(line));
                out.push_str(line[strip..].trim_end());
            }
        }
        out.push(';');
        return out;
    }

    // Preserve single-line `CREATE TRIGGER` statements verbatim without mangling nested SQL parens.
    let upper_head = normalized.trim_start().to_ascii_uppercase();
    if upper_head.starts_with("CREATE TRIGGER") || upper_head.starts_with("CREATE TEMP TRIGGER") {
        return format!("{normalized};");
    }

    let Some(open_paren) = normalized.find('(') else {
        return format!("{normalized};");
    };
    let head = normalized[..=open_paren].trim();
    let rest = &normalized[open_paren + 1..];

    let mut out = String::with_capacity(normalized.len() + 64);
    out.push_str(head);
    out.push_str("\n    ");

    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_was_close_top = false;
    let mut chars = rest.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            out.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    out.push(chars.next().unwrap());
                } else {
                    in_single = false;
                }
            }
            continue;
        }
        if in_double {
            out.push(ch);
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    out.push(chars.next().unwrap());
                } else {
                    in_double = false;
                }
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                out.push(ch);
                prev_was_close_top = false;
            }
            '"' => {
                in_double = true;
                out.push(ch);
                prev_was_close_top = false;
            }
            '(' => {
                depth += 1;
                out.push(ch);
                prev_was_close_top = false;
            }
            ')' => {
                if depth == 1 {
                    depth = 0;
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    out.push('\n');
                    out.push(')');
                    prev_was_close_top = true;
                } else {
                    depth = depth.saturating_sub(1);
                    out.push(ch);
                    prev_was_close_top = false;
                }
            }
            ',' if depth == 1 => {
                out.push(',');
                out.push_str("\n    ");
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                prev_was_close_top = false;
            }
            c if c.is_whitespace() && depth == 0 && prev_was_close_top => {
                // Preserve a single separating space before `WITHOUT ROWID` / `STRICT`.
                out.push(' ');
                while chars.peek().is_some_and(|n| n.is_whitespace()) {
                    chars.next();
                }
                prev_was_close_top = false;
            }
            c => {
                if prev_was_close_top && !c.is_whitespace() {
                    out.push(' ');
                    prev_was_close_top = false;
                }
                out.push(c);
            }
        }
    }

    let final_s = out.trim_end();
    format!("{final_s};")
}

/// Zero-thread SQLite VM progress-handler deadline guard covering EVERY statement executed while
/// alive (instant Drop teardown, never leaves subsequent statements unbounded).
struct DeadlineGuard<'a> {
    conn: &'a Connection,
}

impl<'a> DeadlineGuard<'a> {
    fn install(conn: &'a Connection, deadline: Instant, cancel: Option<Arc<AtomicBool>>) -> Self {
        let _ = conn.progress_handler(
            10_000,
            Some(move || {
                cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
                    || Instant::now() >= deadline
            }),
        );
        Self { conn }
    }
}

impl Drop for DeadlineGuard<'_> {
    fn drop(&mut self) {
        let _ = self
            .conn
            .progress_handler(0, None::<fn() -> bool>);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_in_memory;
    use superapp_core::default_registry;

    #[test]
    fn explorer_extracts_full_schema_docs_sizes_fks_indexes_triggers_and_paginates_drafts() {
        let conn = open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE accounts (id TEXT PRIMARY KEY, provider TEXT NOT NULL, email TEXT NOT NULL, display_name TEXT NOT NULL DEFAULT '', api_url TEXT NOT NULL DEFAULT '', upload_url TEXT NOT NULL DEFAULT '', download_url TEXT NOT NULL DEFAULT '', remote_account_id TEXT NOT NULL DEFAULT '', sync_cursor TEXT NOT NULL DEFAULT '', folder_map_json TEXT NOT NULL DEFAULT '{}', last_synced_at INTEGER NOT NULL DEFAULT 0, last_error TEXT, backfill_cursor TEXT NOT NULL DEFAULT '', backfill_done INTEGER NOT NULL DEFAULT 0, remote_total INTEGER NOT NULL DEFAULT 0, resync_gen INTEGER NOT NULL DEFAULT 0, resync_active INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE drafts (id TEXT PRIMARY KEY, account_id TEXT NOT NULL, alias_id TEXT NOT NULL DEFAULT '', from_address TEXT NOT NULL DEFAULT '', from_name TEXT NOT NULL DEFAULT '', remote_draft_id TEXT, remote_thread_id TEXT, thread_id TEXT, in_reply_to TEXT, references_hdr TEXT, to_addrs TEXT NOT NULL DEFAULT '', cc_addrs TEXT NOT NULL DEFAULT '', subject TEXT NOT NULL DEFAULT '', body_plain TEXT NOT NULL DEFAULT '', quoted_json TEXT NOT NULL DEFAULT '{}', include_quoted INTEGER NOT NULL DEFAULT 1, attachments_json TEXT NOT NULL DEFAULT '[]', lifecycle TEXT NOT NULL DEFAULT 'editing', send_after_ms INTEGER, updated_at INTEGER NOT NULL DEFAULT 0, last_error TEXT);
             CREATE INDEX idx_drafts_updated ON drafts(updated_at DESC);
             CREATE TRIGGER trg_drafts_touch AFTER INSERT ON drafts BEGIN SELECT 1; END;
             CREATE TABLE aliases (id TEXT PRIMARY KEY, account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE ON UPDATE RESTRICT, remote_id TEXT NOT NULL DEFAULT '', email TEXT NOT NULL, display_name TEXT NOT NULL DEFAULT '', is_default INTEGER NOT NULL DEFAULT 0);
             CREATE VIRTUAL TABLE messages_fts USING fts5(message_id UNINDEXED, thread_id UNINDEXED, subject, from_name, from_email, to_text, body_plain);",
        )
        .unwrap();

        let long_body = format!("Header line\n\n{}\nTAIL_TOKEN_QUOKKA Änne", "a".repeat(500));
        conn.execute(
            "INSERT INTO drafts (id, account_id, from_address, to_addrs, subject, body_plain, quoted_json, lifecycle, updated_at, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                "draft-1",
                "fm:me@ex.com",
                "me@ex.com",
                "elena@atelier.studio",
                "Q4 Budget",
                &long_body,
                r#"{"kind":"Reply","author":"Elena"}"#,
                "\"Failed\"",
                1_796_402_538_000_i64,
                "SMTP 550"
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO drafts (id, account_id, from_address, to_addrs, subject, body_plain, lifecycle, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "draft-2",
                "fm:me@ex.com",
                "me@ex.com",
                "bob@acme.com",
                "Weekly Sync",
                "Quick notes",
                "\"Editing\"",
                1_796_402_999_000_i64,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages_fts (message_id, thread_id, subject, from_name, from_email, to_text, body_plain)
             VALUES ('m1', 't1', 'First', 'Alice', 'a@ex.com', 'b@ex.com', 'hello world'),
                    ('m2', 't2', 'Second', 'Bob', 'b@ex.com', 'a@ex.com', 'hidden needle payload')",
            [],
        )
        .unwrap();

        let snap = load_sql_explorer_from_conn(&conn, default_registry()).unwrap();
        assert!(snap.dbstat_available, "dbstat('main', 1) must succeed cleanly");
        assert!(snap.db_total_bytes.unwrap_or(0) > 0, "DB total bytes must be reported");

        let drafts = snap.tables.iter().find(|t| t.name == "drafts").unwrap();
        assert_eq!(drafts.app_id, "mail");
        assert_eq!(drafts.app_name, "Mail");
        assert_eq!(drafts.column_docs.len(), 21);
        assert!(drafts.column_docs[0].primary_key);
        assert_eq!(drafts.column_docs[0].pk_ordinal, 1);
        assert!(drafts.column_docs.iter().any(|c| c.name == "lifecycle" && c.description.contains("QueuedSend")));
        assert!(!drafts.read_notes.is_empty());
        assert!(!drafts.write_policy.is_empty());
        assert!(!drafts.canonical_ddl.is_empty());
        assert!(drafts.table_bytes.unwrap_or(0) > 0, "table_bytes from dbstat must be populated");
        assert!(drafts.total_bytes().unwrap_or(0) >= drafts.table_bytes.unwrap_or(0));
        // Explicit index + PK autoindex both reported with sizes
        assert!(drafts.indexes.iter().any(|i| i.name == "idx_drafts_updated" && i.size_bytes.is_some()));
        assert!(drafts.indexes.iter().any(|i| i.origin == "pk"));
        // Trigger captured
        assert_eq!(drafts.triggers.len(), 1);
        assert_eq!(drafts.triggers[0].name, "trg_drafts_touch");
        assert!(drafts.schema_sql.contains('\n'), "single-line DDL must be formatted multi-line");
        // Default order is updated_at DESC so draft-2 comes before draft-1
        assert_eq!(drafts.order_by.as_deref(), Some("updated_at"));
        assert!(drafts.order_desc);
        assert_eq!(drafts.rows.len(), 2);
        assert_eq!(drafts.rows[0][0], "draft-2");
        assert_eq!(drafts.rows[1][0], "draft-1");
        assert_eq!(
            drafts.row_locators[1],
            SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text("draft-1".into()))])
        );

        // Foreign key extracted with ON DELETE + ON UPDATE
        let aliases = snap.tables.iter().find(|t| t.name == "aliases").unwrap();
        let fk_col = aliases.column_docs.iter().find(|c| c.name == "account_id").unwrap();
        assert_eq!(
            fk_col.foreign_key.as_deref(),
            Some("accounts(id) ON DELETE CASCADE ON UPDATE RESTRICT")
        );
        assert_eq!(aliases.foreign_keys.len(), 1);
        assert_eq!(aliases.foreign_keys[0].on_update, "RESTRICT");

        // Internal app_migrations is flagged is_internal = true
        let mig = snap.tables.iter().find(|t| t.name == "app_migrations").unwrap();
        assert!(mig.is_internal);

        // FTS5 virtual table merges ColumnDoc types & attributes shadow table storage bytes
        let fts = snap.tables.iter().find(|t| t.name == "messages_fts").unwrap();
        assert!(fts.is_virtual);
        assert!(fts.has_rowid);
        assert!(fts.shadow_table_count >= 4);
        assert!(fts.table_bytes.unwrap_or(0) > 0, "FTS5 shadow table bytes must sum into virtual table");
        assert_eq!(fts.column_docs.len(), 7);
        assert_eq!(fts.column_docs[0].sql_type, "TEXT");

        // Filtered FTS5 page returns exact RowId locator -> detail loads the EXACT filtered row!
        let fts_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(7),
                request_id: 1,
                table_name: "messages_fts".into(),
                offset: 0,
                limit: 10,
                order_by: None,
                order_desc: true,
                filter_text: "needle".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(fts_page.matched_row_count, 1);
        assert_eq!(fts_page.rows[0][0], "m2");
        assert!(fts_page.live_sql.contains("WHERE"), "provenance SQL must include active filter");
        let fts_detail = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "messages_fts".into(),
                row_key: fts_page.row_locators[0].encode_key(),
                request_id: 1,
                locator: fts_page.row_locators[0].clone(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            fts_detail.fields.iter().find(|f| f.name == "message_id").unwrap().value,
            "m2"
        );

        // Unicode case-insensitive search finds 'Änne' via lowercase 'änne' past 200-char preview clip!
        let unicode_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(9),
                request_id: 2,
                table_name: "drafts".into(),
                offset: 0,
                limit: 10,
                order_by: Some("updated_at".into()),
                order_desc: true,
                filter_text: "@body_plain:änne".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(unicode_page.matched_row_count, 1);
        assert_eq!(unicode_page.rows[0][0], "draft-1");
        assert!(unicode_page.live_sql.contains("WHERE"));

        // Unclipped single-row detail via typed PK returns FULL body_plain with exact sql_type!
        let detail = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "drafts".into(),
                row_key: drafts.row_locators[1].encode_key(),
                request_id: 2,
                locator: drafts.row_locators[1].clone(),
            },
        )
        .unwrap()
        .unwrap();
        let body_field = detail.fields.iter().find(|f| f.name == "body_plain").unwrap();
        assert_eq!(body_field.value, long_body);
        assert_eq!(body_field.sql_type, SqlValueType::Text);
        assert!(!body_field.is_null);
        assert!(!body_field.truncated);
    }

    #[test]
    fn typed_pk_composite_without_rowid_dollar_col_and_format_ddl_edge_cases() {
        let conn = open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE comp (a TEXT NOT NULL, b INTEGER NOT NULL, \"$name\" TEXT, val REAL, PRIMARY KEY (b, a)) WITHOUT ROWID;
             INSERT INTO comp (a, b, \"$name\", val) VALUES ('alpha', 2, 'needle', 1.5), ('beta', 1, 'other', 2.0);
             CREATE TABLE real_pk (id REAL PRIMARY KEY, label TEXT);
             INSERT INTO real_pk VALUES (1.0, 'one-float');",
        )
        .unwrap();

        let snap = load_sql_explorer_from_conn(&conn, default_registry()).unwrap();
        let comp = snap.tables.iter().find(|t| t.name == "comp").unwrap();
        assert!(comp.without_rowid);
        assert!(!comp.has_rowid);
        assert!(comp.schema_sql.contains(") WITHOUT ROWID;"), "got: {}", comp.schema_sql);
        // PK ordinal order must be (b, a), NOT physical (a, b)!
        let ordered_pks: Vec<&str> = comp
            .pk_columns_ordered()
            .into_iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(ordered_pks, vec!["b", "a"]);

        // Negated filter on `$name` column must NOT corrupt `$name` into `name`!
        let page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: None,
                request_id: 1,
                table_name: "comp".into(),
                offset: 0,
                limit: 10,
                order_by: None,
                order_desc: false,
                filter_text: "@Not:$name:needle".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(page.matched_row_count, 1);
        assert_eq!(page.rows[0][0], "beta");

        // Composite WITHOUT ROWID PK lookup works cleanly!
        let detail = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "comp".into(),
                row_key: page.row_locators[0].encode_key(),
                request_id: 1,
                locator: page.row_locators[0].clone(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(detail.fields.iter().find(|f| f.name == "a").unwrap().value, "beta");
        assert_eq!(
            detail.fields.iter().find(|f| f.name == "val").unwrap().sql_type,
            SqlValueType::Real
        );

        // REAL PK 1.0 binds exact REAL and succeeds!
        let rpk = snap.tables.iter().find(|t| t.name == "real_pk").unwrap();
        let rdet = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "real_pk".into(),
                row_key: rpk.row_locators[0].encode_key(),
                request_id: 2,
                locator: rpk.row_locators[0].clone(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            rdet.fields.iter().find(|f| f.name == "label").unwrap().value,
            "one-float"
        );
    }

    #[test]
    fn round2_regressions_deleted_row_shadowed_rowid_embedded_nul_has_error_and_fast_scan() {
        let conn = open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE shadowed (rowid INTEGER, val TEXT);
             INSERT INTO shadowed VALUES (99, 'selected'), (1, 'wrong');
             CREATE TABLE nul_tbl (id TEXT PRIMARY KEY, txt TEXT);
             INSERT INTO nul_tbl VALUES ('n1', 'before' || char(0) || 'after');
             CREATE TABLE err_tbl (id TEXT PRIMARY KEY, status TEXT, last_error TEXT);
             INSERT INTO err_tbl VALUES ('e1', 'failed', NULL), ('e2', 'ok', NULL);
             CREATE TABLE messages (id TEXT PRIMARY KEY, subject TEXT, body_plain TEXT, body_html_raw TEXT, date_ms INTEGER);",
        )
        .unwrap();

        // 1. Keyless table with user column `rowid` uses unshadowed `_rowid_` consistently!
        let snap = load_sql_explorer_from_conn(&conn, default_registry()).unwrap();
        let sh = snap.tables.iter().find(|t| t.name == "shadowed").unwrap();
        assert_eq!(sh.rows.len(), 2);
        let first_val = sh.rows[0][1].clone();
        let first_det = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "shadowed".into(),
                row_key: sh.row_locators[0].encode_key(),
                request_id: 1,
                locator: sh.row_locators[0].clone(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            first_det.fields.iter().find(|f| f.name == "val").unwrap().value,
            first_val
        );

        // 2. Deleted/missing row returns terminal error detail (never hangs in Loading!).
        let missing = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "nul_tbl".into(),
                row_key: "pk:missing".into(),
                request_id: 5,
                locator: SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text("does-not-exist".into()))]),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(missing.request_id, 5);
        assert!(missing.error.as_deref().unwrap_or("").contains("no longer exists"));

        // 3. Embedded NUL in TEXT flags `truncated = true` instead of silently hiding suffix!
        let nul_det = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "nul_tbl".into(),
                row_key: "pk:n1".into(),
                request_id: 6,
                locator: SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text("n1".into()))]),
            },
        )
        .unwrap()
        .unwrap();
        let txt_f = nul_det.fields.iter().find(|f| f.name == "txt").unwrap();
        assert!(txt_f.truncated, "embedded NUL truncation must be disclosed");
        assert!(txt_f.total_chars >= 12);

        // 4. `@has_error` provenance SQL uses standard SQL, NEVER explorer-only `superapp_contains`!
        let err_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(1),
                request_id: 7,
                table_name: "err_tbl".into(),
                offset: 0,
                limit: 10,
                order_by: None,
                order_desc: true,
                filter_text: "@has_error".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(err_page.matched_row_count, 1);
        assert!(
            !err_page.live_sql.contains("superapp_contains"),
            "provenance SQL must be portable: {}",
            err_page.live_sql
        );

        // 5. 2,000-row `messages` with 20 KB `body_html_raw` scans cleanly & fast (< 300ms)!
        let big_html = "<div>".repeat(4000);
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut ins = tx
                .prepare("INSERT INTO messages (id, subject, body_plain, body_html_raw, date_ms) VALUES (?1, ?2, ?3, ?4, ?5)")
                .unwrap();
            for i in 0..2000i64 {
                let subj = if i == 1337 { "Invoice #1337" } else { "Newsletter" };
                let body = if i == 1337 { "Please see attached invoice" } else { "Regular message text" };
                ins.execute(rusqlite::params![format!("m-{i}"), subj, body, &big_html, 1_700_000_000_000i64 + i]).unwrap();
            }
        }
        tx.commit().unwrap();

        let t0 = Instant::now();
        let fast_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(2),
                request_id: 8,
                table_name: "messages".into(),
                offset: 0,
                limit: 100,
                order_by: Some("date_ms".into()),
                order_desc: true,
                filter_text: "invoice".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(fast_page.error, None);
        assert_eq!(fast_page.matched_row_count, 1);
        assert_eq!(fast_page.rows[0][0], "m-1337");
        assert!(
            elapsed < Duration::from_millis(500),
            "2,000-row messages plain-text scan took {elapsed:?} (expected <500ms)"
        );

        // 6. Cooperative cancel flag aborts immediately!
        let cancel = Arc::new(AtomicBool::new(true));
        let cancelled = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(2),
                request_id: 9,
                table_name: "messages".into(),
                offset: 0,
                limit: 100,
                order_by: Some("date_ms".into()),
                order_desc: true,
                filter_text: "invoice".into(),
                cancel: Some(cancel),
            },
        )
        .unwrap()
        .unwrap();
        assert!(cancelled.error.is_some(), "pre-cancelled query must interrupt cleanly");

        // 7. Unicode haystack with ASCII needle (U+212A KELVIN SIGN -> "kelvin") & provenance replay!
        conn.execute(
            "INSERT INTO messages (id, subject, body_plain, body_html_raw, date_ms) VALUES ('m-kelvin', '\u{212A}elvin \u{00C4}nne', 'unicode test', '', 1_700_000_999_999)",
            [],
        )
        .unwrap();
        let kelvin_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(2),
                request_id: 10,
                table_name: "messages".into(),
                offset: 0,
                limit: 100,
                order_by: Some("date_ms".into()),
                order_desc: true,
                filter_text: "@subject:kelvin".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(kelvin_page.matched_row_count, 1);
        assert_eq!(kelvin_page.rows[0][0], "m-kelvin");
        let replayed_kelvin = crate::query::execute_readonly_on_conn(
            &conn,
            &kelvin_page.live_sql,
            &[],
            &crate::query::ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(
            replayed_kelvin.rows_returned, 1,
            "Kelvin ASCII-needle provenance SQL `{}` must replay identically",
            kelvin_page.live_sql
        );

        // Filtered Offset row-detail provenance SQL must include the active WHERE filter and replay!
        let offset_loc = SqlRowLocator::Offset {
            row_offset: 0,
            order_by: Some("date_ms".into()),
            order_desc: true,
            filter_text: "@subject:kelvin".into(),
        };
        let offset_detail = load_sql_row_detail_from_conn(
            &conn,
            &SqlRowDetailRequest {
                table_name: "messages".into(),
                row_key: offset_loc.encode_key(),
                request_id: 12,
                locator: offset_loc,
            },
        )
        .unwrap()
        .unwrap();
        let prov_sql = offset_detail
            .provenance_sql
            .as_deref()
            .expect("expected executable provenance SQL on Offset row detail");
        assert!(prov_sql.contains("WHERE"));
        let replayed_offset = crate::query::execute_readonly_on_conn(
            &conn,
            prov_sql,
            &[],
            &crate::query::ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(replayed_offset.rows_returned, 1);
        assert_eq!(replayed_offset.rows[0][0], serde_json::json!("m-kelvin"));

        let unicode_page = load_sql_table_page_from_conn(
            &conn,
            &SqlPageRequest {
                panel_id: Some(2),
                request_id: 11,
                table_name: "messages".into(),
                offset: 0,
                limit: 100,
                order_by: Some("date_ms".into()),
                order_desc: true,
                filter_text: "@subject:änne".into(),
                cancel: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(unicode_page.matched_row_count, 1);
        assert_eq!(unicode_page.rows[0][0], "m-kelvin");
        let replayed = crate::query::execute_readonly_on_conn(
            &conn,
            &unicode_page.live_sql,
            &[],
            &crate::query::ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(
            replayed.rows_returned, 1,
            "provenance SQL `{}` must replay the exact Unicode match via execute_readonly_on_conn",
            unicode_page.live_sql
        );
    }

    #[test]
    fn text_pk_detail_lookup_uses_primary_key_index() {
        let conn = open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (id TEXT PRIMARY KEY, body TEXT);
             INSERT INTO messages VALUES ('m-1', 'hello');",
        )
        .unwrap();
        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT \"id\", \"body\" FROM \"messages\" WHERE \"id\" = ?1 LIMIT 1",
                ["m-1"],
                |r| r.get::<_, String>(3),
            )
            .unwrap();
        assert!(
            plan.contains("USING INDEX") || plan.contains("SEARCH"),
            "TEXT PK lookup must use index, got: {plan}"
        );
    }

    #[test]
    fn sql_explorer_hides_soft_deleted_agent_chats_and_children() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("explorer_privacy.db");
        let conn = crate::open_rw(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                deleted_ms INTEGER
             );
             CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL
             );
             CREATE TABLE agent_turns (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL,
                text_preview TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE agent_calls (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL,
                summary TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE agent_turn_contexts (
                id TEXT PRIMARY KEY,
                turn_id TEXT NOT NULL,
                label TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO agent_chats VALUES ('c-live', 'Live Chat', NULL);
             INSERT INTO agent_chats VALUES ('c-del', 'SECRET DELETED CHAT', 1700000000000);
             INSERT INTO agent_runs VALUES ('r-live', 'c-live');
             INSERT INTO agent_runs VALUES ('r-del', 'c-del');
             INSERT INTO agent_turns VALUES ('t-live', 'c-live', 'hello live');
             INSERT INTO agent_turns VALUES ('t-del', 'c-del', 'SECRET DELETED TURN');
             INSERT INTO agent_calls VALUES ('cl-live', 'r-live', 'live call');
             INSERT INTO agent_calls VALUES ('cl-del', 'r-del', 'SECRET DELETED CALL');
             INSERT INTO agent_turn_contexts VALUES ('ctx-live', 't-live', 'live ctx');
             INSERT INTO agent_turn_contexts VALUES ('ctx-del', 't-del', 'SECRET DELETED CTX');",
        )
        .unwrap();
        drop(conn);

        let snap = load_sql_explorer_snapshot(&db_path, default_registry()).unwrap();
        for tbl_name in [
            "agent_chats",
            "agent_runs",
            "agent_turns",
            "agent_calls",
            "agent_turn_contexts",
        ] {
            let tbl = snap
                .tables
                .iter()
                .find(|t| t.name == tbl_name)
                .unwrap_or_else(|| panic!("missing table {tbl_name}"));
            assert_eq!(tbl.row_count, 1, "{tbl_name} should report only live row");
            assert_eq!(tbl.rows.len(), 1, "{tbl_name} should return only live row");
            let joined = tbl.rows[0].join(" ");
            assert!(
                !joined.contains("SECRET") && !joined.contains("-del"),
                "{tbl_name} leaked deleted data: {joined}"
            );
        }
    }
}
