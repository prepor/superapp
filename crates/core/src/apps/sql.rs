//! Data Explorer panels: SQL tables, tabular query results, and row inspector.

use crate::effects::EffectLog;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::{DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "sql.tables" => (
            PanelWidth::new(4),
            PanelState::SqlTables {
                list: ListState::new("sql-tables", "Filter tables"),
            },
        ),
        "sql.query" => {
            let cols = store
                .sql_tables
                .iter()
                .find(|t| t.name == key.arg)
                .map(|t| t.columns.clone())
                .unwrap_or_default();
            (
                PanelWidth::new(7),
                PanelState::SqlQueryView {
                    table_name: key.arg.clone(),
                    list: ListState::new(format!("sql-{}", key.arg), "Filter rows")
                        .with_columns(cols),
                },
            )
        }
        _ => {
            let mut parts = key.arg.splitn(2, ':');
            let table_name = parts.next().unwrap_or("mail_threads").to_string();
            let row_index = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            (
                PanelWidth::new(5),
                PanelState::SqlRowInspector {
                    table_name,
                    row_index,
                },
            )
        }
    }
}

pub(super) fn tables_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .sql_tables
        .iter()
        .map(|t| {
            ListRow::new(&t.name, &t.name)
                .subtitle(&t.description)
                .meta(&t.size_label)
                .badge(format!("{} rows", t.row_count), Tone::Neutral)
                .target(NavTarget::new(
                    "sql.query",
                    &t.name,
                    format!("SELECT * FROM {}", t.name),
                ))
                .search_blob(&t.schema_sql)
        })
        .collect();
    (rows, Vec::new())
}

pub(super) fn query_list_source(
    table_name: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let Some(tbl) = store.sql_tables.iter().find(|t| t.name == table_name) else {
        return (Vec::new(), Vec::new());
    };
    let rows = tbl
        .rows
        .iter()
        .enumerate()
        .map(|(i, cells)| {
            ListRow::new(format!("row-{}", i), cells.first().cloned().unwrap_or_default())
                .cells(cells.clone())
                .target(NavTarget::new(
                    "sql.row",
                    format!("{}:{}", tbl.name, i),
                    format!("{} #{}", tbl.name, i.saturating_add(1)),
                ))
        })
        .collect();
    (rows, Vec::new())
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
    effects: &EffectLog,
) -> PanelView {
    match &panel.state {
        PanelState::SqlTables { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "SQL Tables".into(),
                eyebrow: "SQL".into(),
                title: "tables".into(),
                about: "Local SQLite tables".into(),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("SQLITE".into()),
                        title: "tables".into(),
                        stats: vec![InlineStat {
                            label: "tables".into(),
                            value: rows.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions: vec![
                    PanelAction::new("list.open", "Query").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ],
                sql_queries: vec![SqlQuery {
                    name: "sqlite_master".into(),
                    sql: "SELECT name, sql FROM sqlite_master WHERE type = 'table';".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::SqlQueryView { table_name, list } => {
            if !store.sql_tables.iter().any(|t| t.name == *table_name) {
                return empty_panel_view(panel, "Table not found");
            }
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let esc_table = sql_escape(table_name);
            let query_sql = format!("SELECT * FROM {} LIMIT 50;", esc_table);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "SQL Query".into(),
                eyebrow: "QUERY".into(),
                title: table_name.clone(),
                about: format!("Query on '{}' ({} rows)", table_name, rows.len()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("SQL QUERY".into()),
                        title: table_name.clone(),
                        stats: vec![InlineStat {
                            label: "rows".into(),
                            value: rows.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Code {
                            language: "SQL".into(),
                            caption: None,
                        },
                        content: query_sql.clone(),
                    }]),
                    Brick::ListView(vm),
                ]),
                actions: vec![
                    PanelAction::new("list.open", "Inspect").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                    PanelAction::new("width.narrow", "Narrower").shortcut("-"),
                    PanelAction::new("width.widen", "Wider").shortcut("+"),
                ],
                sql_queries: vec![SqlQuery {
                    name: format!("query_{}", table_name),
                    sql: query_sql,
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::SqlRowInspector {
            table_name,
            row_index,
        } => {
            let Some(t) = store.sql_tables.iter().find(|t| t.name == *table_name) else {
                return empty_panel_view(panel, "Row not found");
            };
            let Some(row) = t.rows.get(*row_index) else {
                return empty_panel_view(panel, "Row not found");
            };
            let entries: Vec<MetaEntry> = t
                .columns
                .iter()
                .zip(row.iter())
                .map(|(col, val)| MetaEntry {
                    key: col.to_uppercase(),
                    value: val.clone(),
                    link: None,
                })
                .collect();
            let display_idx = row_index.saturating_add(1);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Row".into(),
                eyebrow: "ROW".into(),
                title: format!("{} #{}", table_name, display_idx),
                about: format!("Record #{} from {}", display_idx, table_name),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(table_name.to_uppercase()),
                        title: format!("row #{}", display_idx),
                        stats: Vec::new(),
                    },
                    Brick::Meta(entries),
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Code {
                            language: "SQL".into(),
                            caption: Some("SCHEMA".into()),
                        },
                        content: t.schema_sql.clone(),
                    }]),
                ]),
                actions: Vec::new(),
                sql_queries: vec![SqlQuery {
                    name: "inspect_row".into(),
                    sql: format!(
                        "SELECT * FROM {} LIMIT 1 OFFSET {};",
                        sql_escape(table_name),
                        row_index
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "SQL panel"),
    }
}
