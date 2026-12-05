//! Data Explorer panels: SQL tables directory (`sql.tables`) with DB storage sizes & sort modes,
//! adaptive per-panel table view with complete schema docs + smart Records/Windowed-Grid data
//! views (`sql.query`), and typed unclipped row inspector (`sql.row`).

use std::collections::BTreeSet;

use serde_json::{Map, Number, Value};

use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Align, Brick, DocBlock, DocMode, InlineSpan, InlineStat, MetaEntry, NavTarget, RichDoc,
    TextKind, TextRunBlock, Tone, UiDocument,
};

use super::store::{
    SqlColumnInfo, SqlDesiredQuery, SqlRowDetail, SqlRowFieldDetail, SqlRowLocator, SqlTableData,
    SqlValueType, format_bytes, parse_sql_row_panel_arg,
};
use super::{ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

/// Tables with more columns than this automatically open in high-signal `Cards` (Records) view
/// instead of squishing 15–26 columns horizontally, while remaining 1 keystroke (`v`) away from
/// the pinned-key windowed `Grid` view.
pub const WIDE_TABLE_COL_THRESHOLD: usize = 6;

const DEFAULT_PAGE_SIZE: usize = 100;
const LARGE_TABLE_BYTES_THRESHOLD: u64 = 1024 * 1024; // 1 MB

/// Sort mode for the `sql.tables` directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SqlTablesSort {
    #[default]
    Name,
    SizeDesc,
    RowsDesc,
}

impl SqlTablesSort {
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::SizeDesc,
            Self::SizeDesc => Self::RowsDesc,
            Self::RowsDesc => Self::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Sort: Name",
            Self::SizeDesc => "Sort: Size ↓",
            Self::RowsDesc => "Sort: Rows ↓",
        }
    }
}

/// Row presentation mode for `sql.query`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SqlTableLayout {
    /// Cards for wide tables (`> 6` columns like `drafts`, `messages`, `accounts`, `threads`),
    /// Grid for compact tables (`<= 6` columns).
    #[default]
    Auto,
    /// High-density 2-line record summary cards showing highest-signal populated fields.
    Cards,
    /// Multi-column tabular grid with sticky primary key and `[` / `]` column windowing.
    Grid,
}

impl SqlTableLayout {
    pub fn resolve(self, col_count: usize) -> SqlTableLayout {
        match self {
            SqlTableLayout::Auto => {
                if col_count > WIDE_TABLE_COL_THRESHOLD {
                    SqlTableLayout::Cards
                } else {
                    SqlTableLayout::Grid
                }
            }
            other => other,
        }
    }
}

/// Number of readable tabular columns that fit cleanly inside an effective `PanelWidth` (`4..=12`u).
pub fn grid_column_capacity(width_units: u8) -> usize {
    match width_units {
        0..=5 => 3,
        6..=7 => 5,
        8..=9 => 6,
        _ => 8,
    }
}

/// Proportional column width weight in hundredths (`100` = `1.0x`), computed in shared core so
/// Desktop GPUI and Android Jetpack Compose share identical tabular layout with zero hardcoded
/// SQL column names in generic UI renderers.
pub fn grid_column_weight_x100(col_name: &str) -> u16 {
    let lower = col_name.to_ascii_lowercase();
    if lower == "id" || lower == "seq" || lower == "locus" {
        95
    } else if matches!(
        lower.as_str(),
        "subject"
            | "title"
            | "summary"
            | "summary_label"
            | "snippet"
            | "body_plain"
            | "body_html_raw"
            | "last_error"
            | "error"
            | "description"
            | "text_preview"
            | "quoted_json"
            | "attachments_json"
            | "content_text"
            | "rendered_markdown"
            | "target"
    ) || lower.ends_with("_json")
    {
        220
    } else if matches!(
        lower.as_str(),
        "from_email"
            | "from_address"
            | "from_name"
            | "sender"
            | "to_addrs"
            | "cc_addrs"
            | "email"
            | "display_name"
            | "filename"
            | "action_name"
    ) {
        150
    } else if lower.ends_with("_at")
        || lower.ends_with("_ms")
        || lower == "time"
        || lower == "updated"
    {
        115
    } else if matches!(
        lower.as_str(),
        "unread"
            | "starred"
            | "has_draft"
            | "is_draft"
            | "is_default"
            | "include_quoted"
            | "attempts"
            | "status"
            | "lifecycle"
            | "folder"
            | "mode"
            | "role"
            | "provider"
    ) {
        85
    } else if lower.ends_with("_id") {
        105
    } else {
        120
    }
}

/// Computes the exact column indices visible in Grid mode for `(total_cols, width_units, col_offset)`.
/// When `total_cols` exceeds `grid_column_capacity(width_units)`, column `0` (primary key / id)
/// stays pinned at slot 0 while the remaining slots slide cleanly across `1..total_cols`.
pub fn visible_grid_columns(
    total_cols: usize,
    width_units: u8,
    col_offset: usize,
) -> (Vec<usize>, usize, usize) {
    if total_cols == 0 {
        return (Vec::new(), 0, 0);
    }
    let cap = grid_column_capacity(width_units);
    if total_cols <= cap {
        return ((0..total_cols).collect(), 0, 0);
    }
    let sliding_slots = cap.saturating_sub(1).max(1);
    let sliding_pool = total_cols.saturating_sub(1);
    let max_offset = sliding_pool.saturating_sub(sliding_slots);
    let clamped = col_offset.min(max_offset);
    let mut out = Vec::with_capacity(cap);
    out.push(0);
    let start = 1 + clamped;
    let end = (start + sliding_slots).min(total_cols);
    for idx in start..end {
        out.push(idx);
    }
    (out, clamped, max_offset)
}

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "sql.tables" => (
            PanelWidth::new(4),
            PanelState::SqlTables {
                list: ListState::new(
                    "sql-tables",
                    "Filter tables (@app: @large @wide @empty @virtual)",
                ),
                show_internal: false,
                sort: SqlTablesSort::Name,
            },
        ),
        "sql.query" => {
            let tbl = store.sql_tables.iter().find(|t| t.name == key.arg);
            let cols = tbl.map(|t| t.columns.clone()).unwrap_or_default();
            // Empty tables (e.g. `drafts` with 0 unsent drafts) immediately present their full
            // Schema Docs so the panel is useful on first click — unless the initial query failed
            // (`load_error.is_some()`), in which case stay on Rows so the Alert callout is immediately visible.
            let start_on_schema =
                tbl.is_some_and(|t| t.row_count == 0 && t.rows.is_empty() && t.load_error.is_none());
            let order_by = tbl.and_then(|t| t.order_by.clone());
            let order_desc = tbl.is_some_and(|t| t.order_desc);
            (
                PanelWidth::new(7),
                PanelState::SqlQueryView {
                    table_name: key.arg.clone(),
                    list: ListState::new(
                        format!("sql-{}", key.arg),
                        "Filter rows (text or @col:value)",
                    )
                    .with_columns(cols),
                    show_schema: start_on_schema,
                    schema_user_toggled: false,
                    layout: SqlTableLayout::Auto,
                    col_offset: 0,
                    // Every new panel starts cleanly at page 0 (never inheriting another panel's page!).
                    page_offset: 0,
                    order_by,
                    order_desc,
                },
            )
        }
        _ => {
            let (table_name, locator, legacy_row_index) = parse_sql_row_panel_arg(&key.arg);
            (
                PanelWidth::new(5),
                PanelState::SqlRowInspector {
                    table_name,
                    locator,
                    legacy_row_index,
                    show_empty: false,
                    show_docs: false,
                },
            )
        }
    }
}

/// Borrowed view of the active page for a specific `sql.query` panel (falls back to the table's
/// default unfiltered page 0 when the panel hasn't issued a custom query yet).
struct ActivePage<'a> {
    rows: &'a [Vec<String>],
    row_nulls: &'a [Vec<bool>],
    row_locators: &'a [SqlRowLocator],
    row_search_extras: &'a [String],
    total_row_count: usize,
    filtered_row_count: Option<usize>,
    row_offset: usize,
    page_size: usize,
    order_by: Option<&'a str>,
    order_desc: bool,
    active_filter: &'a str,
    live_sql: &'a str,
    error: Option<&'a str>,
    is_loading: bool,
}

impl<'a> ActivePage<'a> {
    fn locator_at(&self, tbl: &SqlTableData, idx: usize) -> SqlRowLocator {
        if let Some(loc) = self.row_locators.get(idx) {
            return loc.clone();
        }
        tbl.default_row_locator(idx)
    }

    fn is_cell_null(&self, row_idx: usize, col_idx: usize, display_val: &str) -> bool {
        if let Some(mask) = self.row_nulls.get(row_idx)
            && let Some(&flag) = mask.get(col_idx)
        {
            return flag;
        }
        display_val == "NULL"
    }
}

fn resolve_active_page<'a>(
    panel_id: u64,
    tbl: &'a SqlTableData,
    store: &'a DemoStore,
) -> ActivePage<'a> {
    let desired = store.sql_panel_desired.get(&panel_id);
    if let Some(page) = store.sql_panel_pages.get(&panel_id)
        && page.table_name == tbl.name
    {
        let is_loading = desired.is_some_and(|d| {
            d.table_name == tbl.name && d.request_id != page.request_id
        });
        return ActivePage {
            rows: &page.rows,
            row_nulls: &page.row_nulls,
            row_locators: &page.row_locators,
            row_search_extras: &page.row_search_extras,
            total_row_count: if page.error.is_some() {
                tbl.row_count
            } else {
                page.total_row_count
            },
            filtered_row_count: if page.active_filter.is_empty() {
                None
            } else {
                Some(page.matched_row_count)
            },
            row_offset: page.row_offset,
            page_size: page.page_size.max(DEFAULT_PAGE_SIZE),
            order_by: page.order_by.as_deref(),
            order_desc: page.order_desc,
            active_filter: &page.active_filter,
            live_sql: &page.live_sql,
            error: page.error.as_deref(),
            is_loading,
        };
    }

    let is_loading = desired.is_some_and(|d| {
        d.table_name == tbl.name && !d.satisfied_locally && d.request_id > 0
    });
    ActivePage {
        rows: &tbl.rows,
        row_nulls: &tbl.row_nulls,
        row_locators: &tbl.row_locators,
        row_search_extras: &tbl.row_search_extras,
        total_row_count: tbl.row_count,
        filtered_row_count: tbl.filtered_row_count,
        row_offset: tbl.row_offset,
        page_size: tbl.page_size.max(DEFAULT_PAGE_SIZE),
        order_by: tbl.order_by.as_deref(),
        order_desc: tbl.order_desc,
        active_filter: &tbl.active_filter,
        live_sql: &tbl.live_sql,
        error: tbl.load_error.as_deref(),
        is_loading,
    }
}

pub(super) fn row_panel_title(
    table_name: &str,
    locator: Option<&SqlRowLocator>,
    legacy_row_index: Option<usize>,
    store: &DemoStore,
) -> String {
    let Some(tbl) = store.sql_tables.iter().find(|t| t.name == table_name) else {
        return "Row not found".into();
    };
    if let Some(loc) = locator {
        return format!("{} · {}", table_name, clip_chars(&loc.display_label(), 22));
    }
    if let Some(idx) = legacy_row_index {
        if tbl.rows.get(idx).is_some() {
            return format!(
                "{} #{}",
                table_name,
                tbl.row_offset.saturating_add(idx).saturating_add(1)
            );
        }
        return "Row not found".into();
    }
    "Row not found".into()
}

pub(super) fn tables_list_source(
    show_internal: bool,
    sort: SqlTablesSort,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let mut apps: BTreeSet<String> = BTreeSet::new();
    let mut visible_tables: Vec<&SqlTableData> = store
        .sql_tables
        .iter()
        .filter(|t| show_internal || !t.is_internal)
        .collect();

    visible_tables.sort_by(|a, b| match sort {
        SqlTablesSort::Name => a.name.cmp(&b.name),
        SqlTablesSort::SizeDesc => b
            .total_bytes()
            .unwrap_or(0)
            .cmp(&a.total_bytes().unwrap_or(0))
            .then_with(|| b.row_count.cmp(&a.row_count))
            .then_with(|| a.name.cmp(&b.name)),
        SqlTablesSort::RowsDesc => b
            .row_count
            .cmp(&a.row_count)
            .then_with(|| b.total_bytes().unwrap_or(0).cmp(&a.total_bytes().unwrap_or(0)))
            .then_with(|| a.name.cmp(&b.name)),
    });

    let mut rows = Vec::with_capacity(visible_tables.len());
    for t in visible_tables {
        let app_tag = if !t.app_id.is_empty() {
            t.app_id.as_str()
        } else if !t.size_label.is_empty() {
            t.size_label.as_str()
        } else {
            "sqlite"
        };
        apps.insert(app_tag.to_string());

        let is_wide = t.columns.len() > WIDE_TABLE_COL_THRESHOLD;
        let total_bytes = t.total_bytes();
        let is_large = total_bytes.is_some_and(|b| b >= LARGE_TABLE_BYTES_THRESHOLD);

        let summary_text = if !t.summary.is_empty() {
            t.summary.as_str()
        } else {
            t.description.as_str()
        };

        let row_label = if t.load_error.is_some() {
            "? rows".to_string()
        } else {
            format!("{} rows", format_count(t.row_count))
        };
        let mut meta_parts = vec![
            app_tag.to_string(),
            format!("{} cols", t.columns.len()),
            row_label,
        ];
        if t.is_internal {
            meta_parts.push("internal".into());
        }
        let meta = meta_parts.join(" · ");

        let badge_label = match (t.is_virtual, total_bytes) {
            (true, Some(b)) => format!("FTS5 · {}", format_bytes(b)),
            (true, None) if t.row_count > 0 => format!("FTS5 · {}", format_count(t.row_count)),
            (true, None) => "FTS5".into(),
            (false, Some(b)) => format_bytes(b),
            (false, None) => format!("{} rows", format_count(t.row_count)),
        };

        // Include every column name & doc in `search_blob` so typing `lifecycle` or `quoted_json`
        // inside `sql.tables` immediately locates `drafts`!
        let mut blob = String::with_capacity(256);
        blob.push_str(&t.name);
        blob.push(' ');
        blob.push_str(app_tag);
        blob.push(' ');
        blob.push_str(&t.app_name);
        blob.push(' ');
        blob.push_str(&t.summary);
        blob.push(' ');
        blob.push_str(&t.description);
        blob.push(' ');
        blob.push_str(&t.read_notes);
        blob.push(' ');
        blob.push_str(&t.write_policy);
        for c in &t.columns {
            blob.push(' ');
            blob.push_str(c);
        }
        for cd in &t.column_docs {
            if !cd.description.is_empty() {
                blob.push(' ');
                blob.push_str(&cd.description);
            }
        }
        blob.push(' ');
        blob.push_str(&t.schema_sql);

        let mut row = ListRow::new(&t.name, &t.name)
            .subtitle(summary_text)
            .meta(meta)
            .badge(badge_label, Tone::Neutral)
            .target(NavTarget::new(
                "sql.query",
                &t.name,
                format!("SELECT * FROM {}", t.name),
            ))
            .search_blob(blob)
            .with_field_tag("app", app_tag)
            .with_bool_tag("large", is_large)
            .with_bool_tag("wide", is_wide)
            .with_bool_tag("empty", t.row_count == 0)
            .with_bool_tag("virtual", t.is_virtual)
            .with_bool_tag("internal", t.is_internal);
        for c in &t.columns {
            row = row.with_field_tag("col", c);
        }
        rows.push(row);
    }

    let mut tags = vec![
        FilterTagDef::valued("app", "Owning app namespace", apps.into_iter().collect()),
        FilterTagDef::boolean("large", "Tables consuming ≥ 1 MB on disk"),
        FilterTagDef::boolean("wide", "Wide tables (> 6 columns)"),
        FilterTagDef::boolean("empty", "Tables with 0 rows"),
        FilterTagDef::boolean("virtual", "FTS5 virtual tables"),
    ];
    if show_internal {
        tags.push(FilterTagDef::boolean("internal", "Internal bookkeeping tables"));
    }
    (rows, tags)
}

pub(super) fn query_list_source(
    panel_id: u64,
    table_name: &str,
    filter_text: &str,
    layout: SqlTableLayout,
    effective_width_units: u8,
    col_offset: usize,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let Some(tbl) = store.sql_tables.iter().find(|t| t.name == table_name) else {
        return (Vec::new(), Vec::new());
    };
    let page = resolve_active_page(panel_id, tbl, store);
    let resolved = layout.resolve(tbl.columns.len());
    let (visible_cols, _, _) =
        visible_grid_columns(tbl.columns.len(), effective_width_units, col_offset);
    let err_col_idx = tbl
        .columns
        .iter()
        .position(|c| matches!(c.as_str(), "last_error" | "error"));

    // Trust server-side SQLite results whenever live mode has applied this exact filter cleanly!
    // This ensures `@col:val` past 200-char cell clipping, formatted REALs, BLOBs, and Unicode
    // matches returned by SQLite are NEVER dropped by client-side preview re-filtering.
    let filter_trimmed = filter_text.trim();
    let authoritative_server_match = store.sql_live_mode
        && !page.is_loading
        && page.error.is_none()
        && !filter_trimmed.is_empty()
        && page.active_filter.trim() == filter_trimmed;

    // Gather up to 6 distinct non-empty sample values per column for live `@col:` autocomplete!
    let mut col_samples: Vec<BTreeSet<String>> = vec![BTreeSet::new(); tbl.columns.len()];
    for (ri, cells) in page.rows.iter().take(100).enumerate() {
        for (ci, val) in cells.iter().enumerate() {
            if let Some(set) = col_samples.get_mut(ci)
                && set.len() < 6
                && !page.is_cell_null(ri, ci, val)
            {
                let cleaned = strip_json_quotes(val).trim();
                if !cleaned.is_empty() && cleaned.chars().count() <= 40 {
                    set.insert(cleaned.to_string());
                }
            }
        }
    }

    let rows = page
        .rows
        .iter()
        .enumerate()
        .map(|(i, cells)| {
            let abs_num = page.row_offset.saturating_add(i).saturating_add(1);
            let loc = page.locator_at(tbl, i);
            let row_key = loc.encode_key();
            let target = NavTarget::new(
                "sql.row",
                loc.panel_arg(&tbl.name),
                format!("{} · {}", tbl.name, clip_chars(&loc.display_label(), 22)),
            );

            let mut blob = cells.join(" ");
            if let Some(extra) = page.row_search_extras.get(i)
                && !extra.is_empty()
            {
                blob.push(' ');
                blob.push_str(extra);
            }

            let mut row = match resolved {
                SqlTableLayout::Cards => {
                    build_record_card_row(tbl, &page, i, abs_num, &row_key, cells, target, blob)
                }
                SqlTableLayout::Grid | SqlTableLayout::Auto => {
                    let sliced_cells: Vec<String> = visible_cols
                        .iter()
                        .map(|&ci| cells.get(ci).cloned().unwrap_or_default())
                        .collect();
                    let sliced_nulls: Vec<bool> = visible_cols
                        .iter()
                        .map(|&ci| {
                            let val = cells.get(ci).map(String::as_str).unwrap_or("");
                            page.is_cell_null(i, ci, val)
                        })
                        .collect();
                    let title = cells.first().cloned().unwrap_or_default();
                    ListRow::new(row_key, title)
                        .cells(sliced_cells)
                        .cell_nulls(sliced_nulls)
                        .target(target)
                        .search_blob(blob)
                }
            };

            if authoritative_server_match {
                row = row.server_matched(true);
            }
            if store.sql_live_mode {
                row = row.server_ordered(true);
            }

            if let Some(eci) = err_col_idx {
                let has_err = cells.get(eci).is_some_and(|v| {
                    !page.is_cell_null(i, eci, v) && !is_effectively_empty(v)
                });
                row = row.with_bool_tag("has_error", has_err);
            }
            for (ci, col_name) in tbl.columns.iter().enumerate() {
                if let Some(val) = cells.get(ci) {
                    if page.is_cell_null(i, ci, val) {
                        row = row.with_field_tag(col_name, "NULL");
                    } else {
                        row = row.with_field_tag(col_name, val);
                    }
                }
            }
            row
        })
        .collect();

    let mut tags = Vec::with_capacity(tbl.columns.len() + 1);
    if err_col_idx.is_some() {
        tags.push(FilterTagDef::boolean(
            "has_error",
            "Rows with a non-empty error",
        ));
    }
    let mut col_order: Vec<usize> = (0..tbl.columns.len()).collect();
    col_order.sort_by_key(|&ci| {
        let name = tbl.columns[ci].as_str();
        let rank = match name {
            "subject" | "title" | "filename" | "summary_label" | "action_name" | "op_type" => 0,
            "lifecycle" | "status" | "folder" | "role" | "provider" => 1,
            "to_addrs" | "to_json" | "from_address" | "from_email" | "from_name" | "email" => 2,
            "last_error" | "error" => 3,
            "body_plain" | "snippet" | "text_preview" | "model" => 4,
            "id" | "thread_id" | "account_id" | "chat_id" => 5,
            _ => 10,
        };
        (rank, ci)
    });
    for ci in col_order {
        let col_name = &tbl.columns[ci];
        let doc = tbl.column_docs.get(ci);
        let desc = match doc {
            Some(d) if !d.description.is_empty() => format!("{} · {}", d.sql_type, d.description),
            Some(d) if !d.sql_type.is_empty() => d.sql_type.clone(),
            _ => format!("Column `{col_name}`"),
        };
        let suggestions: Vec<String> = col_samples
            .get(ci)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        tags.push(FilterTagDef::valued(col_name, desc, suggestions));
    }

    (rows, tags)
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
    effective_width_units: u8,
) -> ActionOutcome {
    let panel_id = panel.id.0;
    match &mut panel.state {
        PanelState::SqlTables {
            show_internal,
            sort,
            ..
        } => {
            match action_id {
                "sql.toggle_internal" => {
                    *show_internal = !*show_internal;
                }
                "sql.tables.cycle_sort" => {
                    *sort = sort.next();
                }
                _ => {}
            }
            ActionOutcome::none()
        }
        PanelState::SqlQueryView {
            table_name,
            list,
            show_schema,
            schema_user_toggled,
            layout,
            col_offset,
            page_offset,
            order_by,
            order_desc,
        } => {
            let tbl_idx = store.sql_tables.iter().position(|t| t.name == *table_name);
            match action_id {
                "sql.toggle_schema" => {
                    *show_schema = !*show_schema;
                    *schema_user_toggled = true;
                    if *show_schema {
                        list.blur_filter();
                    }
                    ActionOutcome::none()
                }
                "sql.copy_schema" => {
                    if let Some(ti) = tbl_idx {
                        let t = &store.sql_tables[ti];
                        let md = format_table_schema_markdown(t, store.sql_db_total_bytes);
                        return ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                            label: format!("Schema: {}", t.name),
                            text: md,
                        });
                    }
                    ActionOutcome::none()
                }
                "sql.toggle_layout" => {
                    let col_count = tbl_idx
                        .map(|ti| store.sql_tables[ti].columns.len())
                        .unwrap_or(0);
                    let current = layout.resolve(col_count);
                    *layout = match current {
                        SqlTableLayout::Cards => SqlTableLayout::Grid,
                        SqlTableLayout::Grid | SqlTableLayout::Auto => SqlTableLayout::Cards,
                    };
                    *col_offset = 0;
                    ActionOutcome::none()
                }
                "sql.cols_next" => {
                    if let Some(ti) = tbl_idx {
                        let col_len = store.sql_tables[ti].columns.len();
                        let cap = grid_column_capacity(effective_width_units);
                        let step = cap.saturating_sub(1).max(1);
                        let (_, _, max_off) =
                            visible_grid_columns(col_len, effective_width_units, *col_offset);
                        *col_offset = col_offset.saturating_add(step).min(max_off);
                    }
                    ActionOutcome::none()
                }
                "sql.cols_prev" => {
                    let cap = grid_column_capacity(effective_width_units);
                    let step = cap.saturating_sub(1).max(1);
                    *col_offset = col_offset.saturating_sub(step);
                    ActionOutcome::none()
                }
                "sql.page_next" => {
                    if let Some(ti) = tbl_idx {
                        let (tname, limit, effective_total, default_ob) = {
                            let t = &store.sql_tables[ti];
                            let active = resolve_active_page(panel_id, t, store);
                            (
                                t.name.clone(),
                                active.page_size.max(DEFAULT_PAGE_SIZE),
                                active.filtered_row_count.unwrap_or(active.total_row_count),
                                t.order_by.clone(),
                            )
                        };
                        // Advance from the panel's OWN `page_offset` so repeated `n` presses step cleanly.
                        let next_off = page_offset.saturating_add(limit);
                        if next_off < effective_total {
                            *page_offset = next_off;
                            list.cursor_key = None;
                            list.cursor_index = 0;
                            if store.sql_live_mode {
                                let eff_ob = order_by.clone().or(default_ob);
                                let filter = list.filter_text.trim().to_string();
                                let req_id = store.next_sql_request_id();
                                store.sql_panel_desired.insert(
                                    panel_id,
                                    SqlDesiredQuery {
                                        request_id: req_id,
                                        satisfied_locally: false,
                                        table_name: tname.clone(),
                                        offset: next_off,
                                        limit,
                                        order_by: eff_ob.clone(),
                                        order_desc: *order_desc,
                                        filter_text: filter.clone(),
                                    },
                                );
                                return ActionOutcome::none().with_effect(Effect::SqlLoadTablePage {
                                    panel_id: Some(panel_id),
                                    request_id: req_id,
                                    table_name: tname,
                                    offset: next_off,
                                    limit,
                                    order_by: eff_ob,
                                    order_desc: *order_desc,
                                    filter_text: filter,
                                });
                            }
                        }
                    }
                    ActionOutcome::none()
                }
                "sql.page_prev" => {
                    if let Some(ti) = tbl_idx {
                        let (tname, limit, default_ob) = {
                            let t = &store.sql_tables[ti];
                            let active = resolve_active_page(panel_id, t, store);
                            (
                                t.name.clone(),
                                active.page_size.max(DEFAULT_PAGE_SIZE),
                                t.order_by.clone(),
                            )
                        };
                        if *page_offset > 0 {
                            let prev_off = page_offset.saturating_sub(limit);
                            *page_offset = prev_off;
                            list.cursor_key = None;
                            list.cursor_index = 0;
                            if store.sql_live_mode {
                                let eff_ob = order_by.clone().or(default_ob);
                                let filter = list.filter_text.trim().to_string();
                                let req_id = store.next_sql_request_id();
                                store.sql_panel_desired.insert(
                                    panel_id,
                                    SqlDesiredQuery {
                                        request_id: req_id,
                                        satisfied_locally: false,
                                        table_name: tname.clone(),
                                        offset: prev_off,
                                        limit,
                                        order_by: eff_ob.clone(),
                                        order_desc: *order_desc,
                                        filter_text: filter.clone(),
                                    },
                                );
                                return ActionOutcome::none().with_effect(Effect::SqlLoadTablePage {
                                    panel_id: Some(panel_id),
                                    request_id: req_id,
                                    table_name: tname,
                                    offset: prev_off,
                                    limit,
                                    order_by: eff_ob,
                                    order_desc: *order_desc,
                                    filter_text: filter,
                                });
                            }
                        }
                    }
                    ActionOutcome::none()
                }
                "sql.toggle_sort" | "sql.cycle_sort_col" => {
                    if let Some(ti) = tbl_idx {
                        let (tname, limit, cols, default_ob) = {
                            let t = &store.sql_tables[ti];
                            (
                                t.name.clone(),
                                t.page_size.max(DEFAULT_PAGE_SIZE),
                                t.columns.clone(),
                                t.order_by.clone(),
                            )
                        };
                        let (next_col, next_desc) = if action_id == "sql.cycle_sort_col" {
                            let candidates = sortable_column_candidates(&cols, default_ob.as_deref());
                            if candidates.is_empty() {
                                return ActionOutcome::none();
                            }
                            let cur_name = order_by
                                .as_deref()
                                .or(default_ob.as_deref())
                                .unwrap_or("");
                            let cur_pos = candidates.iter().position(|c| c == cur_name);
                            let next_idx = cur_pos.map(|p| (p + 1) % candidates.len()).unwrap_or(0);
                            (Some(candidates[next_idx].clone()), *order_desc)
                        } else {
                            let col = order_by
                                .clone()
                                .or(default_ob)
                                .or_else(|| cols.first().cloned());
                            (col, !*order_desc)
                        };

                        if let Some(col) = next_col {
                            *order_by = Some(col.clone());
                            *order_desc = next_desc;
                            *page_offset = 0;
                            list.cursor_key = None;
                            list.cursor_index = 0;
                            if store.sql_live_mode {
                                let filter = list.filter_text.trim().to_string();
                                let req_id = store.next_sql_request_id();
                                store.sql_panel_desired.insert(
                                    panel_id,
                                    SqlDesiredQuery {
                                        request_id: req_id,
                                        satisfied_locally: false,
                                        table_name: tname.clone(),
                                        offset: 0,
                                        limit,
                                        order_by: Some(col.clone()),
                                        order_desc: next_desc,
                                        filter_text: filter.clone(),
                                    },
                                );
                                return ActionOutcome::none().with_effect(Effect::SqlLoadTablePage {
                                    panel_id: Some(panel_id),
                                    request_id: req_id,
                                    table_name: tname,
                                    offset: 0,
                                    limit,
                                    order_by: Some(col),
                                    order_desc: next_desc,
                                    filter_text: filter,
                                });
                            }
                            // Demo/offline fallback: sort per-panel page cleanly without mutating sibling panels!
                            let mut page = store
                                .sql_panel_pages
                                .get(&panel_id)
                                .cloned()
                                .unwrap_or_else(|| {
                                    let t = &store.sql_tables[ti];
                                    super::store::SqlTablePageData {
                                        panel_id: Some(panel_id),
                                        request_id: 0,
                                        table_name: t.name.clone(),
                                        total_row_count: t.row_count,
                                        matched_row_count: t.row_count,
                                        row_offset: 0,
                                        page_size: limit,
                                        order_by: t.order_by.clone(),
                                        order_desc: t.order_desc,
                                        active_filter: String::new(),
                                        live_sql: t.live_sql.clone(),
                                        rows: t.rows.clone(),
                                        row_nulls: t.row_nulls.clone(),
                                        row_locators: if t.row_locators.is_empty() {
                                            (0..t.rows.len())
                                                .map(|i| t.default_row_locator(i))
                                                .collect()
                                        } else {
                                            t.row_locators.clone()
                                        },
                                        row_pk_values: t.row_pk_values.clone(),
                                        row_search_extras: t.row_search_extras.clone(),
                                        error: None,
                                    }
                                });
                            if let Some(ci) = cols.iter().position(|c| c == &col) {
                                struct SortRowEntry {
                                    row: Vec<String>,
                                    nulls: Vec<bool>,
                                    loc: SqlRowLocator,
                                    pk: Option<String>,
                                    extra: String,
                                }
                                let mut combined: Vec<SortRowEntry> = page
                                    .rows
                                    .drain(..)
                                    .enumerate()
                                    .map(|(i, row)| SortRowEntry {
                                        row,
                                        nulls: page.row_nulls.get(i).cloned().unwrap_or_default(),
                                        loc: page.row_locators.get(i).cloned().unwrap_or_default(),
                                        pk: page.row_pk_values.get(i).cloned().flatten(),
                                        extra: page
                                            .row_search_extras
                                            .get(i)
                                            .cloned()
                                            .unwrap_or_default(),
                                    })
                                    .collect();
                                combined.sort_by(|a, b| {
                                    let va = a.row.get(ci).map(String::as_str).unwrap_or("");
                                    let vb = b.row.get(ci).map(String::as_str).unwrap_or("");
                                    let cmp = match (va.parse::<i64>(), vb.parse::<i64>()) {
                                        (Ok(ia), Ok(ib)) => ia.cmp(&ib),
                                        _ => va.cmp(vb),
                                    };
                                    if next_desc { cmp.reverse() } else { cmp }
                                });
                                page.row_nulls.clear();
                                page.row_locators.clear();
                                page.row_pk_values.clear();
                                page.row_search_extras.clear();
                                for entry in combined {
                                    page.rows.push(entry.row);
                                    page.row_nulls.push(entry.nulls);
                                    page.row_locators.push(entry.loc);
                                    page.row_pk_values.push(entry.pk);
                                    page.row_search_extras.push(entry.extra);
                                }
                                page.order_by = Some(col);
                                page.order_desc = next_desc;
                                store.sql_panel_pages.insert(panel_id, page);
                            }
                        }
                    }
                    ActionOutcome::none()
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::SqlRowInspector {
            table_name,
            locator,
            legacy_row_index,
            show_empty,
            show_docs,
        } => match action_id {
            "sql.row.toggle_empty" => {
                *show_empty = !*show_empty;
                ActionOutcome::none()
            }
            "sql.row.toggle_docs" => {
                *show_docs = !*show_docs;
                ActionOutcome::none()
            }
            "sql.row.copy_json" => {
                if let Some(tbl) = store.sql_tables.iter().find(|t| t.name == *table_name)
                    && let Some(resolved) =
                        resolve_inspector_row(tbl, locator.as_ref(), *legacy_row_index, store)
                {
                    let json = build_row_json(
                        tbl,
                        resolved.preview_row,
                        resolved.preview_nulls,
                        resolved.detail,
                    );
                    return ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                        label: format!("Row: {} · {}", tbl.name, resolved.title_label),
                        text: json,
                    });
                }
                ActionOutcome::none()
            }
            _ => ActionOutcome::none(),
        },
        _ => ActionOutcome::none(),
    }
}

fn sortable_column_candidates(cols: &[String], default_ob: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(d) = default_ob
        && cols.iter().any(|c| c == d)
    {
        out.push(d.to_string());
    }
    const PRIORITY: &[&str] = &[
        "updated_at",
        "updated_ms",
        "date_ms",
        "last_message_at",
        "created_at",
        "created_ms",
        "started_ms",
        "id",
        "subject",
        "title",
        "lifecycle",
        "status",
        "size_bytes",
        "from_email",
        "sender",
    ];
    for p in PRIORITY {
        if cols.iter().any(|c| c == p) && !out.iter().any(|x| x == p) {
            out.push((*p).to_string());
        }
    }
    for c in cols {
        if !out.iter().any(|x| x == c) {
            out.push(c.clone());
        }
    }
    out
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
    effective_width_units: u8,
) -> PanelView {
    match &panel.state {
        PanelState::SqlTables {
            list,
            show_internal,
            sort,
        } => {
            let (rows, tags) = tables_list_source(*show_internal, *sort, store);
            let vm = list.project(&rows, &tags);
            let internal_count = store.sql_tables.iter().filter(|t| t.is_internal).count();
            let total_rows: usize = store
                .sql_tables
                .iter()
                .filter(|t| *show_internal || !t.is_internal)
                .filter(|t| !t.is_virtual)
                .map(|t| t.row_count)
                .sum();

            let mut stats = vec![InlineStat {
                label: "tables".into(),
                value: rows.len().to_string(),
                tone: Tone::Neutral,
            }];
            if let Some(db_bytes) = store.sql_db_total_bytes {
                stats.push(InlineStat {
                    label: "db".into(),
                    value: format_bytes(db_bytes),
                    tone: Tone::Strong,
                });
            }
            if store.sql_live_mode && !store.sql_dbstat_available {
                stats.push(InlineStat {
                    label: "sizes".into(),
                    value: "n/a".into(),
                    tone: Tone::Neutral,
                });
            }
            if let Some(free_bytes) = store.sql_db_freelist_bytes
                && free_bytes >= 64 * 1024
            {
                stats.push(InlineStat {
                    label: "free".into(),
                    value: format_bytes(free_bytes),
                    tone: Tone::Neutral,
                });
            }
            if total_rows > 0 {
                stats.push(InlineStat {
                    label: "rows".into(),
                    value: format_count(total_rows),
                    tone: Tone::Neutral,
                });
            }

            let mut actions = vec![
                PanelAction::new("list.open", "Open")
                    .shortcut("⏎")
                    .tone(Tone::Strong),
                PanelAction::new("sql.tables.cycle_sort", sort.label()).shortcut("s"),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
            ];
            if internal_count > 0 {
                actions.push(
                    PanelAction::new(
                        "sql.toggle_internal",
                        if *show_internal {
                            "Hide Internal".into()
                        } else {
                            format!("Internal ({internal_count})")
                        },
                    )
                    .shortcut("i"),
                );
            }

            let db_about = store
                .sql_db_total_bytes
                .map(|b| format!(", {} on disk", format_bytes(b)))
                .unwrap_or_default();

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "SQL Tables".into(),
                eyebrow: "SQL".into(),
                title: "tables".into(),
                about: format!(
                    "Local SQLite tables ({} visible, {} total rows{db_about})",
                    rows.len(),
                    format_count(total_rows)
                ),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("SQLITE".into()),
                        title: "tables".into(),
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "sqlite_master".into(),
                    sql: "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name ASC;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::SqlQueryView {
            table_name,
            list,
            show_schema,
            layout,
            col_offset,
            order_by,
            order_desc,
            ..
        } => {
            let Some(tbl) = store.sql_tables.iter().find(|t| t.name == *table_name) else {
                return empty_panel_view(panel, "Table not found");
            };
            if *show_schema {
                return render_table_schema_view(panel, tbl, store);
            }
            render_table_data_view(
                panel,
                tbl,
                list,
                *layout,
                effective_width_units,
                *col_offset,
                order_by.as_deref(),
                *order_desc,
                store,
            )
        }
        PanelState::SqlRowInspector {
            table_name,
            locator,
            legacy_row_index,
            show_empty,
            show_docs,
        } => {
            let Some(tbl) = store.sql_tables.iter().find(|t| t.name == *table_name) else {
                return empty_panel_view(panel, "Row not found");
            };
            render_row_inspector_view(
                panel,
                tbl,
                locator.as_ref(),
                *legacy_row_index,
                *show_empty,
                *show_docs,
                store,
            )
        }
        _ => empty_panel_view(panel, "SQL panel"),
    }
}

// =============================================================================
// Table Panel: Data View (Smart Records Cards & Windowed Column Grid)
// =============================================================================

#[allow(clippy::too_many_arguments)]
fn render_table_data_view(
    panel: &PanelInstance,
    tbl: &SqlTableData,
    list: &ListState,
    layout: SqlTableLayout,
    effective_width_units: u8,
    col_offset: usize,
    panel_order_by: Option<&str>,
    panel_order_desc: bool,
    store: &DemoStore,
) -> PanelView {
    let page = resolve_active_page(panel.id.0, tbl, store);
    let resolved = layout.resolve(tbl.columns.len());
    let (rows, tags) = query_list_source(
        panel.id.0,
        &tbl.name,
        &list.filter_text,
        layout,
        effective_width_units,
        col_offset,
        store,
    );
    let mut vm = list.project(&rows, &tags);

    let (visible_cols, clamped_col_off, max_col_off) =
        visible_grid_columns(tbl.columns.len(), effective_width_units, col_offset);
    match resolved {
        SqlTableLayout::Cards => {
            vm.columns.clear();
            vm.column_weights.clear();
        }
        SqlTableLayout::Grid | SqlTableLayout::Auto => {
            vm.columns = visible_cols
                .iter()
                .filter_map(|&ci| tbl.columns.get(ci).cloned())
                .collect();
            vm.column_weights = vm
                .columns
                .iter()
                .map(|c| grid_column_weight_x100(c))
                .collect();
        }
    }

    let page_size = page.page_size.max(DEFAULT_PAGE_SIZE);
    let effective_total = page.filtered_row_count.unwrap_or(page.total_row_count);
    let is_paginated = effective_total > page_size;
    let has_prev_page = page.row_offset > 0;
    let has_next_page = page.row_offset.saturating_add(page.rows.len()) < effective_total;

    let rows_stat = if page.error.is_some() {
        InlineStat {
            label: "query".into(),
            value: "error".into(),
            tone: Tone::Alert,
        }
    } else if let Some(filtered) = page.filtered_row_count {
        if page.rows.is_empty() {
            InlineStat {
                label: format!("of {} rows", format_count(page.total_row_count)),
                value: "0 matches".into(),
                tone: Tone::Neutral,
            }
        } else if filtered > page.rows.len() {
            let start = page.row_offset + 1;
            let end = page.row_offset + page.rows.len();
            InlineStat {
                label: format!("of {} matches", format_count(filtered)),
                value: format!("{start}–{end}"),
                tone: Tone::Neutral,
            }
        } else {
            InlineStat {
                label: format!("matches (of {})", format_count(page.total_row_count)),
                value: format_count(filtered),
                tone: Tone::Neutral,
            }
        }
    } else if page.total_row_count > page.rows.len() && !page.rows.is_empty() {
        let start = page.row_offset + 1;
        let end = page.row_offset + page.rows.len();
        InlineStat {
            label: format!("of {} rows", format_count(page.total_row_count)),
            value: format!("{start}–{end}"),
            tone: Tone::Neutral,
        }
    } else {
        InlineStat {
            label: if tbl.is_virtual {
                "FTS5 rows".into()
            } else {
                "rows".into()
            },
            value: format_count(page.total_row_count),
            tone: Tone::Neutral,
        }
    };

    let cols_stat = if resolved == SqlTableLayout::Grid && visible_cols.len() < tbl.columns.len() {
        let window_label = if clamped_col_off == 0 {
            format!("1–{}/{}", visible_cols.len(), tbl.columns.len())
        } else {
            let first_slide = 2 + clamped_col_off;
            let last_slide = first_slide + visible_cols.len().saturating_sub(2);
            format!("1 + {first_slide}–{last_slide}/{}", tbl.columns.len())
        };
        InlineStat {
            label: "cols".into(),
            value: window_label,
            tone: Tone::Strong,
        }
    } else {
        InlineStat {
            label: "cols".into(),
            value: tbl.columns.len().to_string(),
            tone: Tone::Neutral,
        }
    };

    let mut stats = vec![rows_stat, cols_stat];
    if let Some(bytes) = tbl.total_bytes() {
        stats.push(InlineStat {
            label: "size".into(),
            value: format_bytes(bytes),
            tone: Tone::Neutral,
        });
    }
    if !tbl.app_name.is_empty() {
        stats.push(InlineStat {
            label: String::new(),
            value: tbl.app_name.clone(),
            tone: Tone::Neutral,
        });
    }
    let active_order_by = panel_order_by.or(page.order_by);
    let active_order_desc = if panel_order_by.is_some() {
        panel_order_desc
    } else {
        page.order_desc
    };
    if let Some(ob) = active_order_by {
        stats.push(InlineStat {
            label: String::new(),
            value: format!("{} {}", if active_order_desc { "↓" } else { "↑" }, ob),
            tone: Tone::Neutral,
        });
    }
    if page.is_loading {
        stats.push(InlineStat {
            label: String::new(),
            value: "Loading…".into(),
            tone: Tone::Strong,
        });
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: Some("SQL TABLE".into()),
        title: tbl.name.clone(),
        stats,
    }];
    if let Some(err) = page.error {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Alert),
            content: err.to_string(),
        }]));
    } else {
        let lead_summary = if !tbl.summary.is_empty() {
            tbl.summary.as_str()
        } else {
            tbl.description.as_str()
        };
        if !lead_summary.is_empty() {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Body,
                content: lead_summary.to_string(),
            }]));
        }
    }
    bricks.push(Brick::ListView(vm));

    let query_sql = if !page.live_sql.is_empty() {
        page.live_sql.to_string()
    } else {
        format!(
            "SELECT * FROM \"{}\" LIMIT {};",
            tbl.name.replace('"', "\"\""),
            page_size
        )
    };

    let mut actions = vec![
        PanelAction::new("list.open", "Inspect")
            .shortcut("⏎")
            .tone(Tone::Strong)
            .enabled(!rows.is_empty()),
        PanelAction::new("sql.toggle_schema", "Schema")
            .shortcut("d")
            .preview_shortcut("⇧D")
            .tone(if rows.is_empty() {
                Tone::Strong
            } else {
                Tone::Neutral
            }),
        PanelAction::new(
            "sql.toggle_layout",
            if resolved == SqlTableLayout::Cards {
                "Grid"
            } else {
                "Cards"
            },
        )
        .shortcut("v")
        .preview_shortcut("⇧V"),
    ];

    if resolved == SqlTableLayout::Grid && visible_cols.len() < tbl.columns.len() {
        actions.push(
            PanelAction::new("sql.cols_prev", "‹ Cols")
                .shortcut("[")
                .enabled(clamped_col_off > 0),
        );
        actions.push(
            PanelAction::new("sql.cols_next", "Cols ›")
                .shortcut("]")
                .enabled(clamped_col_off < max_col_off),
        );
    }

    if is_paginated {
        actions.push(
            PanelAction::new("sql.page_prev", "‹ Page")
                .shortcut("p")
                .enabled(has_prev_page),
        );
        actions.push(
            PanelAction::new("sql.page_next", "Page ›")
                .shortcut("n")
                .enabled(has_next_page),
        );
    }

    if !tbl.is_virtual && !tbl.columns.is_empty() {
        actions.push(
            PanelAction::new(
                "sql.toggle_sort",
                if active_order_desc {
                    "Sort ↓"
                } else {
                    "Sort ↑"
                },
            )
            .shortcut("s"),
        );
        if tbl.columns.len() > 1 {
            actions.push(PanelAction::new("sql.cycle_sort_col", "Order").shortcut("o"));
        }
    }

    actions.push(PanelAction::new("list.filter", "Filter").shortcut("/"));

    let size_about = tbl
        .total_bytes()
        .map(|b| format!(", {}", format_bytes(b)))
        .unwrap_or_default();
    let lead_summary = if !tbl.summary.is_empty() {
        tbl.summary.as_str()
    } else {
        tbl.description.as_str()
    };

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "SQL Table".into(),
        eyebrow: "TABLE".into(),
        title: tbl.name.clone(),
        about: format!(
            "{} ({} rows, {} cols{size_about}) — {}",
            tbl.name,
            format_count(page.total_row_count),
            tbl.columns.len(),
            lead_summary
        ),
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions,
        sql_queries: vec![SqlQuery {
            name: format!("query_{}", tbl.name),
            sql: query_sql,
            rows_returned: page.rows.len(),
        }],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

// =============================================================================
// Table Panel: Complete Declarative & Live Schema Documentation View
// =============================================================================

fn format_table_size_breakdown(tbl: &SqlTableData, db_total_bytes: Option<u64>) -> Option<String> {
    let total = tbl.total_bytes()?;
    let mut details = Vec::new();

    if tbl.is_virtual {
        if tbl.shadow_table_count > 0 {
            details.push(format!("across {} shadow tables", tbl.shadow_table_count));
        }
    } else {
        let tb = tbl.table_bytes.unwrap_or(0);
        let ib = tbl.index_bytes.unwrap_or(0);
        if ib > 0 {
            details.push(format!(
                "table {} + {} indexes {}",
                format_bytes(tb),
                tbl.indexes.len(),
                format_bytes(ib)
            ));
        } else {
            details.push(format!("table {}", format_bytes(tb)));
        }
    }

    if tbl.row_count > 0
        && let Some(tb) = tbl.table_bytes
        && tb > 0
    {
        let avg = tb / (tbl.row_count as u64);
        details.push(format!("~{}/row", format_bytes(avg)));
    }

    if let Some(db_tot) = db_total_bytes
        && db_tot > 0
    {
        let pct = (total as f64 / db_tot as f64) * 100.0;
        details.push(format!("{:.1}% of {} DB", pct, format_bytes(db_tot)));
    }

    if details.is_empty() {
        Some(format_bytes(total))
    } else {
        Some(format!("{} ({})", format_bytes(total), details.join(" · ")))
    }
}

fn render_table_schema_view(
    panel: &PanelInstance,
    tbl: &SqlTableData,
    store: &DemoStore,
) -> PanelView {
    let mut stats = vec![
        InlineStat {
            label: if tbl.is_virtual {
                "FTS5 rows".into()
            } else {
                "rows".into()
            },
            value: if tbl.load_error.is_some() {
                "?".into()
            } else {
                format_count(tbl.row_count)
            },
            tone: if tbl.load_error.is_some() {
                Tone::Alert
            } else {
                Tone::Neutral
            },
        },
        InlineStat {
            label: "columns".into(),
            value: tbl.columns.len().to_string(),
            tone: Tone::Neutral,
        },
    ];
    if let Some(bytes) = tbl.total_bytes() {
        stats.push(InlineStat {
            label: "size".into(),
            value: format_bytes(bytes),
            tone: Tone::Strong,
        });
    }
    if !tbl.indexes.is_empty() {
        stats.push(InlineStat {
            label: "indexes".into(),
            value: tbl.indexes.len().to_string(),
            tone: Tone::Neutral,
        });
    }
    if !tbl.triggers.is_empty() {
        stats.push(InlineStat {
            label: "triggers".into(),
            value: tbl.triggers.len().to_string(),
            tone: Tone::Neutral,
        });
    }
    if !tbl.app_name.is_empty() {
        stats.push(InlineStat {
            label: tbl.app_id.clone(),
            value: tbl.app_name.clone(),
            tone: Tone::Neutral,
        });
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: Some("SCHEMA".into()),
        title: tbl.name.clone(),
        stats,
    }];
    if let Some(err) = &tbl.load_error {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Alert),
            content: format!("Initial table query failed: {err}"),
        }]));
    }

    // 1. Summary & Detailed Description
    let mut overview_runs = Vec::new();
    if !tbl.summary.is_empty() {
        overview_runs.push(TextRunBlock {
            kind: TextKind::Subheading,
            content: tbl.summary.clone(),
        });
    }
    if !tbl.description.is_empty() && tbl.description != tbl.summary {
        overview_runs.push(TextRunBlock {
            kind: TextKind::Body,
            content: tbl.description.clone(),
        });
    }
    if !overview_runs.is_empty() {
        bricks.push(Brick::Text(overview_runs));
    }

    // 2. Structured Table Metadata (App, Storage, DB Size, PK in ordinal order, Full FKs, Order, Overview)
    let mut meta_entries = Vec::new();
    let app_val = if !tbl.app_name.is_empty() && !tbl.app_id.is_empty() {
        format!("{} ({})", tbl.app_name, tbl.app_id)
    } else if !tbl.app_id.is_empty() {
        tbl.app_id.clone()
    } else {
        "sqlite".into()
    };
    meta_entries.push(MetaEntry {
        key: "APP".into(),
        value: app_val,
        link: None,
    });

    let mut storage_parts = Vec::new();
    if tbl.is_virtual {
        storage_parts.push("FTS5 Virtual Table");
    } else if tbl.is_internal {
        storage_parts.push("Internal SQLite Table (hidden from agent prompt)");
    } else {
        storage_parts.push("SQLite Table");
    }
    if tbl.without_rowid {
        storage_parts.push("WITHOUT ROWID");
    }
    if tbl.is_strict {
        storage_parts.push("STRICT");
    }
    meta_entries.push(MetaEntry {
        key: "STORAGE".into(),
        value: storage_parts.join(" · "),
        link: None,
    });

    if let Some(size_desc) = format_table_size_breakdown(tbl, store.sql_db_total_bytes) {
        meta_entries.push(MetaEntry {
            key: "DB SIZE".into(),
            value: size_desc,
            link: None,
        });
    }

    let pk_cols: Vec<&str> = tbl
        .pk_columns_ordered()
        .into_iter()
        .map(|c| c.name.as_str())
        .collect();
    if !pk_cols.is_empty() {
        meta_entries.push(MetaEntry {
            key: "PRIMARY KEY".into(),
            value: if pk_cols.len() == 1 {
                pk_cols[0].to_string()
            } else {
                format!("({})", pk_cols.join(", "))
            },
            link: None,
        });
    }

    let fk_summaries: Vec<String> = if !tbl.foreign_keys.is_empty() {
        tbl.foreign_keys
            .iter()
            .map(super::store::SqlForeignKeyInfo::format_summary)
            .collect()
    } else {
        tbl.column_docs
            .iter()
            .flat_map(|c| {
                if !c.foreign_keys.is_empty() {
                    c.foreign_keys
                        .iter()
                        .map(|fk| format!("{} → {fk}", c.name))
                        .collect::<Vec<_>>()
                } else {
                    c.foreign_key
                        .iter()
                        .map(|fk| format!("{} → {fk}", c.name))
                        .collect::<Vec<_>>()
                }
            })
            .collect()
    };
    if !fk_summaries.is_empty() {
        meta_entries.push(MetaEntry {
            key: "FOREIGN KEYS".into(),
            value: fk_summaries.join(" · "),
            link: None,
        });
    }

    if let Some(ref ob) = tbl.order_by {
        meta_entries.push(MetaEntry {
            key: "DEFAULT ORDER".into(),
            value: format!("{} {}", ob, if tbl.order_desc { "DESC" } else { "ASC" }),
            link: None,
        });
    }
    if !tbl.app_overview.is_empty() {
        meta_entries.push(MetaEntry {
            key: "APP OVERVIEW".into(),
            value: tbl.app_overview.clone(),
            link: None,
        });
    }
    if !tbl.app_panel_kinds.is_empty() {
        meta_entries.push(MetaEntry {
            key: "APP PANELS".into(),
            value: tbl.app_panel_kinds.join(" · "),
            link: None,
        });
    }
    if !tbl.app_actions.is_empty() {
        meta_entries.push(MetaEntry {
            key: "APP ACTIONS".into(),
            value: tbl.app_actions.join(" · "),
            link: None,
        });
    }
    bricks.push(Brick::Meta(meta_entries));

    // 3. Schema Parity Diagnostics (if any drift between live SQLite and TableSchemaDoc)
    if !tbl.schema_parity_notes.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Alert),
            content: format!("Schema parity: {}", tbl.schema_parity_notes.join(" · ")),
        }]));
    }

    // 4. Read Notes & Write Policy
    let mut notes_runs = Vec::new();
    if !tbl.read_notes.is_empty() {
        notes_runs.push(TextRunBlock {
            kind: TextKind::Subheading,
            content: "Read notes".into(),
        });
        notes_runs.push(TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: tbl.read_notes.clone(),
        });
    }
    if !tbl.write_policy.is_empty() {
        notes_runs.push(TextRunBlock {
            kind: TextKind::Subheading,
            content: "Write policy".into(),
        });
        notes_runs.push(TextRunBlock {
            kind: TextKind::Callout(Tone::Strong),
            content: tbl.write_policy.clone(),
        });
    }
    if !notes_runs.is_empty() {
        bricks.push(Brick::Text(notes_runs));
    }

    // 5. Complete Column Reference (every column's name, type, truthful nullability, PK ordinal, default, FKs, description)
    let resolved_cols: Vec<SqlColumnInfo> = if !tbl.column_docs.is_empty() {
        tbl.column_docs.clone()
    } else {
        tbl.columns
            .iter()
            .map(|c| SqlColumnInfo {
                name: c.clone(),
                sql_type: "TEXT".into(),
                nullable: true,
                ..Default::default()
            })
            .collect()
    };
    let composite_pk = tbl.pk_columns_ordered().len() > 1;
    if !resolved_cols.is_empty() {
        let mut doc_blocks = vec![DocBlock::Heading {
            level: 3,
            align: Align::Left,
            spans: vec![InlineSpan::plain(format!("Columns ({})", resolved_cols.len()))],
        }];
        for (idx, col) in resolved_cols.iter().enumerate() {
            let mut spans = vec![
                InlineSpan::Text {
                    text: col.name.clone(),
                    bold: true,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: true,
                    color: None,
                    link: None,
                },
                InlineSpan::plain("  "),
                InlineSpan::Text {
                    text: format_column_constraints(col, composite_pk),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: true,
                    color: Some(0x525252),
                    link: None,
                },
            ];
            if !col.description.is_empty() {
                spans.push(InlineSpan::LineBreak);
                spans.extend(parse_backtick_spans(&col.description));
            }
            doc_blocks.push(DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans,
            });
            if idx + 1 < resolved_cols.len() {
                doc_blocks.push(DocBlock::Rule);
            }
        }
        bricks.push(Brick::RichDocument(RichDoc {
            mode: DocMode::Reader,
            fallback_note: None,
            blocks: doc_blocks,
        }));
    }

    // 6. Indexes (explicit + UNIQUE + PK autoindexes with per-index disk sizes)
    if !tbl.indexes.is_empty() {
        let idx_sql = tbl
            .indexes
            .iter()
            .map(|ix| {
                let mut tags = Vec::new();
                if ix.unique {
                    tags.push("UNIQUE".to_string());
                }
                if ix.partial {
                    tags.push("PARTIAL".to_string());
                }
                if let Some(b) = ix.size_bytes {
                    tags.push(format_bytes(b));
                }
                let s = ix.sql.trim();
                let base = if s.ends_with(';') || s.starts_with("--") {
                    s.to_string()
                } else {
                    format!("{s};")
                };
                if tags.is_empty() {
                    base
                } else if base.starts_with("--") {
                    format!("{base}  [{}]", tags.join(" · "))
                } else {
                    format!("{base}  -- {}", tags.join(" · "))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let idx_total_caption = tbl
            .index_bytes
            .filter(|&b| b > 0)
            .map(|b| format!("INDEXES ({} · {})", tbl.indexes.len(), format_bytes(b)))
            .unwrap_or_else(|| format!("INDEXES ({})", tbl.indexes.len()));
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Code {
                language: "SQL".into(),
                caption: Some(idx_total_caption),
            },
            content: idx_sql,
        }]));
    }

    // 7. Triggers
    if !tbl.triggers.is_empty() {
        let trg_sql = tbl
            .triggers
            .iter()
            .map(|tr| format!("-- {}\n{}", tr.name, tr.sql.trim()))
            .collect::<Vec<_>>()
            .join("\n\n");
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Code {
                language: "SQL".into(),
                caption: Some(format!("TRIGGERS ({})", tbl.triggers.len())),
            },
            content: trg_sql,
        }]));
    }

    // 8. Formatted Live DDL (plus declarative DDL when it differs materially)
    if !tbl.schema_sql.trim().is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Code {
                language: "SQL".into(),
                caption: Some("DDL (LIVE SQLITE)".into()),
            },
            content: tbl.schema_sql.clone(),
        }]));
    }
    if !tbl.canonical_ddl.trim().is_empty()
        && normalize_ddl_ws(&tbl.canonical_ddl) != normalize_ddl_ws(&tbl.schema_sql)
    {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Code {
                language: "SQL".into(),
                caption: Some("CANONICAL DDL (APP REGISTRY)".into()),
            },
            content: tbl.canonical_ddl.clone(),
        }]));
    }

    let query_sql = format!(
        "SELECT type, name, sql FROM sqlite_master WHERE tbl_name = '{}' ORDER BY type DESC, name ASC;",
        sql_escape(&tbl.name)
    );

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "SQL Schema".into(),
        eyebrow: "SCHEMA".into(),
        title: tbl.name.clone(),
        about: format!(
            "Schema documentation for '{}' ({} columns, {} rows{})",
            tbl.name,
            tbl.columns.len(),
            format_count(tbl.row_count),
            tbl.total_bytes()
                .map(|b| format!(", {}", format_bytes(b)))
                .unwrap_or_default()
        ),
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions: vec![
            PanelAction::new(
                "sql.toggle_schema",
                format!("Rows ({})", format_count(tbl.row_count)),
            )
            .shortcut("d")
            .preview_shortcut("⇧D")
            .tone(Tone::Strong),
            PanelAction::new("sql.copy_schema", "Copy Schema")
                .shortcut("c")
                .preview_shortcut("⇧C"),
        ],
        sql_queries: vec![SqlQuery {
            name: format!("schema_{}", tbl.name),
            sql: query_sql,
            rows_returned: tbl.columns.len(),
        }],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

fn normalize_ddl_ws(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

// =============================================================================
// Row Inspector Panel (`sql.row`): Stable Locator, Unclipped Typed Fields, JSON
// =============================================================================

struct ResolvedInspectorRow<'a> {
    locator: SqlRowLocator,
    title_label: String,
    detail: Option<&'a SqlRowDetail>,
    preview_row: Option<&'a [String]>,
    preview_nulls: Option<&'a [bool]>,
}

fn resolve_inspector_row<'a>(
    tbl: &'a SqlTableData,
    locator: Option<&SqlRowLocator>,
    legacy_row_index: Option<usize>,
    store: &'a DemoStore,
) -> Option<ResolvedInspectorRow<'a>> {
    if let Some(loc) = locator {
        let key = loc.encode_key();
        let detail = store.sql_row_details.get(&(tbl.name.clone(), key));
        let (preview_row, preview_nulls) = find_preview_row_for_locator(tbl, loc, store);
        if detail.is_some() || preview_row.is_some() || store.sql_live_mode {
            return Some(ResolvedInspectorRow {
                locator: loc.clone(),
                title_label: loc.display_label(),
                detail,
                preview_row,
                preview_nulls,
            });
        }
        return None;
    }

    let idx = legacy_row_index?;
    let row = tbl.rows.get(idx)?;
    let loc = tbl.default_row_locator(idx);
    let key = loc.encode_key();
    let detail = store.sql_row_details.get(&(tbl.name.clone(), key));
    let nulls = tbl.row_nulls.get(idx).map(Vec::as_slice);
    let abs_num = tbl.row_offset.saturating_add(idx).saturating_add(1);
    Some(ResolvedInspectorRow {
        locator: loc,
        title_label: format!("#{abs_num}"),
        detail,
        preview_row: Some(row.as_slice()),
        preview_nulls: nulls,
    })
}

fn find_preview_row_for_locator<'a>(
    tbl: &'a SqlTableData,
    loc: &SqlRowLocator,
    store: &'a DemoStore,
) -> (Option<&'a [String]>, Option<&'a [bool]>) {
    // Check per-panel active pages first, then the table's default preview page.
    for page in store.sql_panel_pages.values() {
        if page.table_name == tbl.name
            && let Some(pos) = page.row_locators.iter().position(|l| l == loc)
        {
            return (
                page.rows.get(pos).map(Vec::as_slice),
                page.row_nulls.get(pos).map(Vec::as_slice),
            );
        }
    }
    if let Some(pos) = tbl.row_locators.iter().position(|l| l == loc) {
        return (
            tbl.rows.get(pos).map(Vec::as_slice),
            tbl.row_nulls.get(pos).map(Vec::as_slice),
        );
    }
    // Backwards compatibility for hand-crafted test tables without `row_locators`.
    for idx in 0..tbl.rows.len() {
        if &tbl.default_row_locator(idx) == loc {
            return (
                tbl.rows.get(idx).map(Vec::as_slice),
                tbl.row_nulls.get(idx).map(Vec::as_slice),
            );
        }
    }
    (None, None)
}

fn render_row_inspector_view(
    panel: &PanelInstance,
    tbl: &SqlTableData,
    locator: Option<&SqlRowLocator>,
    legacy_row_index: Option<usize>,
    show_empty: bool,
    show_docs: bool,
    store: &DemoStore,
) -> PanelView {
    let Some(resolved) = resolve_inspector_row(tbl, locator, legacy_row_index, store) else {
        return empty_panel_view(panel, "Row not found");
    };

    let row_sql: Option<String> = resolved
        .detail
        .and_then(|d| d.provenance_sql.clone())
        .or_else(|| {
            format_locator_provenance_sql(&tbl.name, tbl.rowid_alias.as_deref(), &resolved.locator)
        });

    // Handle explicit error from row detail fetch (never expose an executable fallback SQL query
    // for a missing/errored row so Panel Context replay cannot return a wrong record).
    if let Some(det) = resolved.detail
        && let Some(ref err) = det.error
    {
        return PanelView {
            id: panel.id,
            key: panel.key.clone(),
            kind_label: "Row".into(),
            eyebrow: "ROW".into(),
            title: format!("{} · {}", tbl.name, clip_chars(&resolved.title_label, 22)),
            about: format!("Error loading record {} from {}", resolved.title_label, tbl.name),
            max_width: panel.max_width,
            document: UiDocument::new(vec![
                Brick::Header {
                    eyebrow: Some(tbl.name.to_uppercase()),
                    title: clip_chars(&resolved.title_label, 32),
                    stats: vec![InlineStat {
                        label: "status".into(),
                        value: "error".into(),
                        tone: Tone::Alert,
                    }],
                },
                Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.clone(),
                }]),
            ]),
            actions: Vec::new(),
            sql_queries: Vec::new(),
            supports_local_undo: false,
            is_editable: false,
            custom_panel_generation: 0,
        };
    }

    // Handle live record still hydrating with no local preview row (e.g. parent table paged away!).
    let is_hydrated = resolved.detail.is_some();
    if !is_hydrated && resolved.preview_row.is_none() {
        return PanelView {
            id: panel.id,
            key: panel.key.clone(),
            kind_label: "Row".into(),
            eyebrow: "ROW".into(),
            title: format!("{} · {}", tbl.name, clip_chars(&resolved.title_label, 22)),
            about: format!("Loading record {} from {}", resolved.title_label, tbl.name),
            max_width: panel.max_width,
            document: UiDocument::new(vec![
                Brick::Header {
                    eyebrow: Some(tbl.name.to_uppercase()),
                    title: clip_chars(&resolved.title_label, 32),
                    stats: vec![InlineStat {
                        label: "status".into(),
                        value: "Loading…".into(),
                        tone: Tone::Strong,
                    }],
                },
                Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: "Loading full unclipped record from SQLite…".into(),
                }]),
            ]),
            actions: Vec::new(),
            sql_queries: row_sql
                .into_iter()
                .map(|sql| SqlQuery {
                    name: "inspect_row".into(),
                    sql,
                    rows_returned: 0,
                })
                .collect(),
            supports_local_undo: false,
            is_editable: false,
            custom_panel_generation: 0,
        };
    }

    struct RowField<'a> {
        name: &'a str,
        value: String,
        is_null: bool,
        is_blob: bool,
        total_chars: usize,
        truncated: bool,
        is_preview_only: bool,
        doc: Option<&'a SqlColumnInfo>,
    }

    let preview_row = resolved.preview_row.unwrap_or(&[]);
    let preview_nulls = resolved.preview_nulls.unwrap_or(&[]);

    let fields: Vec<RowField<'_>> = tbl
        .columns
        .iter()
        .enumerate()
        .map(|(ci, col)| {
            let doc = tbl.column_docs.get(ci);
            if let Some(d) = resolved.detail.and_then(|det| det.fields.get(ci)) {
                RowField {
                    name: col.as_str(),
                    value: d.value.clone(),
                    is_null: d.is_null,
                    is_blob: d.is_blob,
                    total_chars: d.total_chars,
                    truncated: d.truncated,
                    is_preview_only: false,
                    doc,
                }
            } else {
                let raw = preview_row.get(ci).cloned().unwrap_or_default();
                let is_null = preview_nulls
                    .get(ci)
                    .copied()
                    .unwrap_or_else(|| raw == "NULL");
                let total_chars = raw.chars().count();
                RowField {
                    name: col.as_str(),
                    value: raw,
                    is_null,
                    is_blob: false,
                    total_chars,
                    truncated: false,
                    is_preview_only: store.sql_live_mode,
                    doc,
                }
            }
        })
        .collect();

    let total_cols = fields.len();
    let populated_count = fields
        .iter()
        .filter(|f| !f.is_null && !is_effectively_empty(&f.value))
        .count();
    let empty_names: Vec<&str> = fields
        .iter()
        .filter(|f| f.is_null || is_effectively_empty(&f.value))
        .map(|f| f.name)
        .collect();
    let empty_count = empty_names.len();
    let has_any_docs = tbl
        .column_docs
        .iter()
        .any(|c| !c.description.is_empty() || !c.sql_type.is_empty());
    let composite_pk = tbl.pk_columns_ordered().len() > 1;

    let mut stats = vec![InlineStat {
        label: "populated".into(),
        value: format!("{populated_count}/{total_cols}"),
        tone: Tone::Neutral,
    }];
    if !is_hydrated && store.sql_live_mode {
        stats.push(InlineStat {
            label: "detail".into(),
            value: "Loading…".into(),
            tone: Tone::Strong,
        });
    } else if let Some(pk_col) = tbl.primary_key_column()
        && let Some(pk_field) = fields.iter().find(|f| f.name == pk_col && !f.is_null)
    {
        stats.push(InlineStat {
            label: pk_col.into(),
            value: clip_chars(&pk_field.value, 28),
            tone: Tone::Strong,
        });
    }
    if !tbl.app_name.is_empty() {
        stats.push(InlineStat {
            label: String::new(),
            value: tbl.app_name.clone(),
            tone: Tone::Neutral,
        });
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: Some(tbl.name.to_uppercase()),
        title: clip_chars(&resolved.title_label, 36),
        stats,
    }];

    if !is_hydrated && store.sql_live_mode {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: "Showing clipped preview while full unclipped record loads from SQLite…"
                .into(),
        }]));
    }

    if show_docs {
        let mut blocks = Vec::new();
        let mut emitted_any = false;
        for f in &fields {
            let is_empty = f.is_null || is_effectively_empty(&f.value);
            if is_empty && !show_empty {
                continue;
            }
            if emitted_any {
                blocks.push(DocBlock::Rule);
            }
            emitted_any = true;
            let mut hdr_spans = vec![InlineSpan::Text {
                text: f.name.to_string(),
                bold: true,
                italic: false,
                underline: false,
                strike: false,
                code: true,
                color: None,
                link: None,
            }];
            if let Some(d) = f.doc {
                hdr_spans.push(InlineSpan::plain("  "));
                hdr_spans.push(InlineSpan::Text {
                    text: format_column_constraints(d, composite_pk),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: true,
                    color: Some(0x525252),
                    link: None,
                });
            }
            if let Some(d) = f.doc
                && !d.description.is_empty()
            {
                hdr_spans.push(InlineSpan::LineBreak);
                hdr_spans.push(InlineSpan::Text {
                    text: d.description.clone(),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: false,
                    color: Some(0x525252),
                    link: None,
                });
            }
            blocks.push(DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans: hdr_spans,
            });
            let (pretty, _) = format_rich_field_value(f.name, &f.value, f.is_null);
            if !is_empty && is_long_or_rich_field(f.name, &f.value) {
                blocks.push(DocBlock::CodeBlock { text: pretty });
            } else {
                let display = format_scalar_field_value(f.name, &f.value, f.is_null);
                blocks.push(DocBlock::Paragraph {
                    align: Align::Left,
                    truncate: false,
                    spans: vec![InlineSpan::Text {
                        text: display,
                        bold: false,
                        italic: false,
                        underline: false,
                        strike: false,
                        code: f.is_null || f.is_blob,
                        color: if is_empty { Some(0x8A8A8A) } else { None },
                        link: None,
                    }],
                });
            }
        }
        if !blocks.is_empty() {
            bricks.push(Brick::RichDocument(RichDoc {
                mode: DocMode::Reader,
                fallback_note: None,
                blocks,
            }));
        }
    } else {
        let mut scalar_entries = Vec::new();
        let mut rich_blocks = Vec::new();

        for f in &fields {
            let is_empty = f.is_null || is_effectively_empty(&f.value);
            if is_empty {
                if show_empty {
                    scalar_entries.push(MetaEntry {
                        key: f.name.to_uppercase(),
                        value: if f.is_null {
                            "NULL".into()
                        } else if f.value.is_empty() {
                            "(empty)".into()
                        } else {
                            f.value.clone()
                        },
                        link: None,
                    });
                }
                continue;
            }
            if is_long_or_rich_field(f.name, &f.value) {
                let (pretty, lang) = format_rich_field_value(f.name, &f.value, false);
                let len_note = if f.is_preview_only {
                    "preview (loading full…)".into()
                } else if f.truncated {
                    format!(
                        "{} (showing first {})",
                        format_char_len(f.total_chars),
                        format_char_len(f.value.chars().count())
                    )
                } else {
                    format_char_len(f.total_chars)
                };
                let caption = format!("{} · {}", f.name.to_uppercase(), len_note);
                rich_blocks.push(TextRunBlock {
                    kind: TextKind::Code {
                        language: lang.into(),
                        caption: Some(caption),
                    },
                    content: pretty,
                });
            } else {
                scalar_entries.push(MetaEntry {
                    key: f.name.to_uppercase(),
                    value: format_scalar_field_value(f.name, &f.value, false),
                    link: None,
                });
            }
        }

        if !scalar_entries.is_empty() {
            bricks.push(Brick::Meta(scalar_entries));
        }
        if !rich_blocks.is_empty() {
            bricks.push(Brick::Text(rich_blocks));
        }
    }

    if !show_empty && !empty_names.is_empty() {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(Tone::Neutral),
            content: format!(
                "{} empty / NULL columns: {}",
                empty_count,
                empty_names.join(", ")
            ),
        }]));
    }

    let copy_label = if !is_hydrated && store.sql_live_mode {
        "Copy Preview JSON"
    } else {
        "Copy JSON"
    };
    let mut actions = vec![
        PanelAction::new("sql.row.copy_json", copy_label)
            .shortcut("c")
            .preview_shortcut("⇧C")
            .tone(Tone::Strong),
    ];
    if empty_count > 0 {
        actions.push(
            PanelAction::new(
                "sql.row.toggle_empty",
                if show_empty {
                    "Hide Empty".into()
                } else {
                    format!("Empty ({empty_count})")
                },
            )
            .shortcut("e")
            .preview_shortcut("⇧E"),
        );
    }
    if has_any_docs {
        actions.push(
            PanelAction::new(
                "sql.row.toggle_docs",
                if show_docs { "Hide Docs" } else { "Field Docs" },
            )
            .shortcut("i")
            .preview_shortcut("⇧I"),
        );
    }

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Row".into(),
        eyebrow: "ROW".into(),
        title: format!("{} · {}", tbl.name, clip_chars(&resolved.title_label, 22)),
        about: format!(
            "Record {} from {} ({}/{} populated)",
            resolved.title_label, tbl.name, populated_count, total_cols
        ),
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions,
        sql_queries: row_sql
            .into_iter()
            .map(|sql| SqlQuery {
                name: "inspect_row".into(),
                sql,
                rows_returned: 1,
            })
            .collect(),
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

/// Returns exact executable provenance SQL for locators whose semantics are fully represented
/// without storage filter compilation. Filtered `Offset` locators return `None` until hydrated
/// with storage's exact `detail.provenance_sql` so Panel Context replay never executes an
/// unfiltered fallback query.
fn format_locator_provenance_sql(
    table_name: &str,
    rowid_alias: Option<&str>,
    loc: &SqlRowLocator,
) -> Option<String> {
    let q_tbl = format!("\"{}\"", table_name.replace('"', "\"\""));
    match loc {
        SqlRowLocator::RowId(id) => {
            let alias = rowid_alias.unwrap_or("rowid");
            Some(format!("SELECT * FROM {q_tbl} WHERE {alias} = {id} LIMIT 1;"))
        }
        SqlRowLocator::Pk(pairs) => {
            let conds: Vec<String> = pairs
                .iter()
                .map(|(col, val)| {
                    let q_col = format!("\"{}\"", col.replace('"', "\"\""));
                    if matches!(val, super::store::SqlScalar::Null) {
                        format!("{q_col} IS NULL")
                    } else {
                        format!("{q_col} = {}", val.sql_literal())
                    }
                })
                .collect();
            Some(format!(
                "SELECT * FROM {q_tbl} WHERE {} LIMIT 1;",
                conds.join(" AND ")
            ))
        }
        SqlRowLocator::Offset {
            row_offset,
            order_by,
            order_desc,
            filter_text,
        } => {
            if !filter_text.trim().is_empty() {
                return None;
            }
            let dir = if *order_desc { "DESC" } else { "ASC" };
            let ord = order_by
                .as_deref()
                .map(|c| format!(" ORDER BY \"{}\" {dir}", c.replace('"', "\"\"")))
                .unwrap_or_default();
            Some(format!("SELECT * FROM {q_tbl}{ord} LIMIT 1 OFFSET {row_offset};"))
        }
    }
}

// =============================================================================
// Smart Record Card Builder (Adaptive Wide-Table Summary Rows)
// =============================================================================

#[allow(clippy::too_many_arguments)]
fn build_record_card_row(
    tbl: &SqlTableData,
    page: &ActivePage<'_>,
    row_index: usize,
    abs_num: usize,
    row_key: &str,
    cells: &[String],
    target: NavTarget,
    search_blob: String,
) -> ListRow {
    const TITLE_PRIORITY: &[&str] = &[
        "subject",
        "title",
        "filename",
        "summary_label",
        "email",
        "display_name",
        "action_name",
        "op_type",
        "panel_title",
        "from_name",
        "from_email",
        "name",
        "text_preview",
        "body_plain",
    ];
    const STATUS_PRIORITY: &[&str] = &[
        "lifecycle",
        "status",
        "folder",
        "role",
        "provider",
        "gate",
        "mode",
    ];
    const SUBTITLE_PRIORITY: &[&str] = &[
        "last_error",
        "error",
        "to_addrs",
        "to_json",
        "from_email",
        "from_address",
        "from_name",
        "cc_addrs",
        "action_name",
        "model",
        "snippet",
        "body_plain",
        "text_preview",
        "mime_type",
        "size_bytes",
        "stop_reason",
        "input_tokens",
        "output_tokens",
        "attempts",
        "unread",
        "has_draft",
        "is_draft",
        "thread_id",
        "account_id",
        "id",
    ];

    let is_empty_cell = |ci: usize, val: &str| {
        page.is_cell_null(row_index, ci, val) || is_effectively_empty(val)
    };

    let mut used_cols: Vec<usize> = Vec::new();

    // 1. Pick highest-signal non-empty Title column
    let mut title_col_idx: Option<usize> = None;
    for &wanted in TITLE_PRIORITY {
        if let Some(ci) = tbl.columns.iter().position(|c| c == wanted)
            && cells.get(ci).is_some_and(|v| !is_empty_cell(ci, v))
        {
            title_col_idx = Some(ci);
            break;
        }
    }
    let title = if let Some(ti) = title_col_idx {
        used_cols.push(ti);
        strip_json_quotes(cells.get(ti).map(String::as_str).unwrap_or("")).to_string()
    } else if let Some(first) = cells.first() {
        used_cols.push(0);
        if is_empty_cell(0, first) {
            format!("row #{abs_num}")
        } else {
            first.clone()
        }
    } else {
        format!("row #{abs_num}")
    };

    // 2. Pick Badge (error status in Alert tone, else lifecycle/status/folder enum, else populated count)
    let err_idx = tbl
        .columns
        .iter()
        .position(|c| matches!(c.as_str(), "last_error" | "error"));
    let has_error = err_idx
        .and_then(|ei| cells.get(ei).map(|v| (ei, v)))
        .is_some_and(|(ei, v)| !is_empty_cell(ei, v));
    let mut status_idx: Option<usize> = None;
    for &wanted in STATUS_PRIORITY {
        if let Some(ci) = tbl.columns.iter().position(|c| c == wanted)
            && !used_cols.contains(&ci)
            && cells.get(ci).is_some_and(|v| !is_empty_cell(ci, v))
        {
            status_idx = Some(ci);
            break;
        }
    }

    let badge = if let Some(si) = status_idx {
        used_cols.push(si);
        let raw_status = strip_json_quotes(cells.get(si).map(String::as_str).unwrap_or(""));
        let lower = raw_status.to_ascii_lowercase();
        let is_alert = has_error || matches!(lower.as_str(), "failed" | "error" | "refused");
        let label = if has_error && !matches!(lower.as_str(), "failed" | "error") {
            format!("{raw_status} · err")
        } else {
            raw_status.to_string()
        };
        Some((clip_chars(&label, 22), if is_alert { Tone::Alert } else { Tone::Neutral }))
    } else if has_error {
        Some(("error".into(), Tone::Alert))
    } else {
        let populated = cells
            .iter()
            .enumerate()
            .filter(|(ci, v)| !is_empty_cell(*ci, v))
            .count();
        Some((format!("{populated}/{} cols", tbl.columns.len()), Tone::Neutral))
    };

    // 3. Pick Meta (human-formatted recency timestamp, else short PK / row #)
    let mut meta = String::new();
    for (ci, col) in tbl.columns.iter().enumerate() {
        if is_timestamp_ms_col(col)
            && let Some(val) = cells.get(ci)
            && !page.is_cell_null(row_index, ci, val)
            && let Some(fmt) = format_unix_ms_short(val)
        {
            used_cols.push(ci);
            meta = fmt;
            break;
        }
    }
    if meta.is_empty() {
        if !used_cols.contains(&0)
            && let Some(pk) = cells.first()
            && !is_empty_cell(0, pk)
        {
            meta = clip_chars(pk, 18);
        } else {
            meta = format!("#{abs_num}");
        }
    }

    // 4. Pick up to 4 highest-signal populated fields for Subtitle (`col: val · col: val`)
    let mut sub_parts: Vec<String> = Vec::with_capacity(4);
    let mut sub_used: Vec<usize> = used_cols.clone();

    for &wanted in SUBTITLE_PRIORITY {
        if sub_parts.len() >= 4 {
            break;
        }
        if let Some(ci) = tbl.columns.iter().position(|c| c == wanted)
            && !sub_used.contains(&ci)
            && let Some(val) = cells.get(ci)
            && !is_empty_cell(ci, val)
        {
            sub_used.push(ci);
            let cleaned = strip_json_quotes(val);
            sub_parts.push(format!("{wanted}: {}", clip_chars(cleaned, 44)));
        }
    }
    if sub_parts.len() < 4 {
        for (ci, col) in tbl.columns.iter().enumerate() {
            if sub_parts.len() >= 4 {
                break;
            }
            if sub_used.contains(&ci) || is_heavy_blob_col(col) {
                continue;
            }
            if let Some(val) = cells.get(ci)
                && !is_empty_cell(ci, val)
            {
                sub_used.push(ci);
                let cleaned = strip_json_quotes(val);
                sub_parts.push(format!("{col}: {}", clip_chars(cleaned, 40)));
            }
        }
    }
    let subtitle = if sub_parts.is_empty() {
        format!("row #{abs_num} ({} cols)", tbl.columns.len())
    } else {
        sub_parts.join(" · ")
    };

    let mut row = ListRow::new(row_key, title)
        .subtitle(subtitle)
        .meta(meta)
        .target(target)
        .search_blob(search_blob);
    if let Some((lbl, tone)) = badge {
        row = row.badge(lbl, tone);
    }
    row
}

// =============================================================================
// Formatting & Schema Markdown Helpers
// =============================================================================

pub fn format_table_schema_markdown(tbl: &SqlTableData, db_total_bytes: Option<u64>) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Table `{}`", tbl.name));
    if !tbl.app_name.is_empty() {
        out.push_str(&format!(" ({} / `{}`)", tbl.app_name, tbl.app_id));
    }
    out.push_str("\n\n");
    if !tbl.summary.is_empty() {
        out.push_str(&format!("**Summary:** {}\n\n", tbl.summary));
    }
    if !tbl.description.is_empty() && tbl.description != tbl.summary {
        out.push_str(&format!("{}\n\n", tbl.description));
    }
    if !tbl.app_overview.is_empty() {
        out.push_str(&format!("**App overview:** {}\n\n", tbl.app_overview));
    }
    out.push_str(&format!(
        "- **Rows:** {}\n- **Columns:** {}\n",
        format_count(tbl.row_count),
        tbl.columns.len()
    ));
    if let Some(size_desc) = format_table_size_breakdown(tbl, db_total_bytes) {
        out.push_str(&format!("- **DB Size:** {size_desc}\n"));
    }
    if tbl.is_virtual {
        out.push_str("- **Type:** FTS5 Virtual Table\n");
    }
    if tbl.without_rowid {
        out.push_str("- **Storage:** WITHOUT ROWID\n");
    }
    if tbl.is_strict {
        out.push_str("- **Typing:** STRICT\n");
    }
    let pks: Vec<&str> = tbl
        .pk_columns_ordered()
        .into_iter()
        .map(|c| c.name.as_str())
        .collect();
    if !pks.is_empty() {
        out.push_str(&format!("- **Primary Key:** `{}`\n", pks.join(", ")));
    }
    if !tbl.foreign_keys.is_empty() {
        let fks: Vec<String> = tbl
            .foreign_keys
            .iter()
            .map(super::store::SqlForeignKeyInfo::format_summary)
            .collect();
        out.push_str(&format!("- **Foreign Keys:** {}\n", fks.join("; ")));
    }
    if !tbl.app_panel_kinds.is_empty() {
        out.push_str(&format!("- **App Panels:** {}\n", tbl.app_panel_kinds.join("; ")));
    }
    if !tbl.app_actions.is_empty() {
        out.push_str(&format!("- **App Actions:** {}\n", tbl.app_actions.join("; ")));
    }
    if !tbl.schema_parity_notes.is_empty() {
        out.push_str(&format!(
            "\n**Schema parity warnings:** {}\n",
            tbl.schema_parity_notes.join("; ")
        ));
    }
    if !tbl.read_notes.is_empty() {
        out.push_str(&format!("\n**Read notes:** {}\n", tbl.read_notes));
    }
    if !tbl.write_policy.is_empty() {
        out.push_str(&format!("\n**Write policy:** {}\n", tbl.write_policy));
    }
    let composite_pk = pks.len() > 1;
    if !tbl.column_docs.is_empty() {
        out.push_str("\n## Columns\n");
        for col in &tbl.column_docs {
            let constraints = format_column_constraints(col, composite_pk);
            if col.description.is_empty() {
                out.push_str(&format!("- `{}` ({constraints})\n", col.name));
            } else {
                out.push_str(&format!(
                    "- `{}` ({constraints}): {}\n",
                    col.name, col.description
                ));
            }
        }
    }
    if !tbl.indexes.is_empty() {
        out.push_str("\n## Indexes\n```sql\n");
        for ix in &tbl.indexes {
            out.push_str(ix.sql.trim());
            if !ix.sql.trim().ends_with(';') && !ix.sql.trim().starts_with("--") {
                out.push(';');
            }
            if let Some(b) = ix.size_bytes {
                out.push_str(&format!(" -- {}", format_bytes(b)));
            }
            out.push('\n');
        }
        out.push_str("```\n");
    }
    if !tbl.triggers.is_empty() {
        out.push_str("\n## Triggers\n```sql\n");
        for tr in &tbl.triggers {
            out.push_str(&format!("-- {}\n{}\n", tr.name, tr.sql.trim()));
        }
        out.push_str("```\n");
    }
    if !tbl.schema_sql.trim().is_empty() {
        out.push_str(&format!("\n## DDL\n```sql\n{}\n```\n", tbl.schema_sql.trim()));
    }
    out
}

fn format_column_constraints(col: &SqlColumnInfo, composite_pk: bool) -> String {
    let mut parts = Vec::new();
    if !col.sql_type.is_empty() {
        parts.push(col.sql_type.clone());
    }
    if col.pk_ordinal > 0 || col.primary_key {
        if composite_pk && col.pk_ordinal > 0 {
            parts.push(format!("PK #{}", col.pk_ordinal));
        } else {
            parts.push("PK".into());
        }
    }
    parts.push(if col.nullable {
        "NULL".into()
    } else {
        "NOT NULL".into()
    });
    match col.hidden {
        1 => parts.push("HIDDEN".into()),
        2 => parts.push("GENERATED VIRTUAL".into()),
        3 => parts.push("GENERATED STORED".into()),
        _ => {}
    }
    if let Some(ref def) = col.default_value
        && !def.is_empty()
    {
        parts.push(format!("DEFAULT {def}"));
    }
    if !col.foreign_keys.is_empty() {
        for fk in &col.foreign_keys {
            parts.push(format!("FK → {fk}"));
        }
    } else if let Some(ref fk) = col.foreign_key
        && !fk.is_empty()
    {
        parts.push(format!("FK → {fk}"));
    }
    parts.join(" · ")
}

fn parse_backtick_spans(text: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut in_code = false;
    for segment in text.split('`') {
        if !segment.is_empty() {
            if in_code {
                spans.push(InlineSpan::Text {
                    text: segment.to_string(),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: true,
                    color: None,
                    link: None,
                });
            } else {
                spans.push(InlineSpan::plain(segment));
            }
        }
        in_code = !in_code;
    }
    if spans.is_empty() {
        spans.push(InlineSpan::plain(text));
    }
    spans
}

/// Serializes a row faithfully into JSON using runtime SQLite types when hydrated (never turning
/// `TEXT "00123"` into `123` or `REAL 1.5` into `"1.5"`), and explicitly annotating truncated or
/// preview-only exports so nothing is silently incomplete.
fn build_row_json(
    tbl: &SqlTableData,
    preview_row: Option<&[String]>,
    preview_nulls: Option<&[bool]>,
    detail: Option<&SqlRowDetail>,
) -> String {
    let mut map = Map::new();
    let mut truncated_fields: Vec<Value> = Vec::new();
    let preview = preview_row.unwrap_or(&[]);
    let nulls = preview_nulls.unwrap_or(&[]);

    for (ci, col) in tbl.columns.iter().enumerate() {
        let val = if let Some(f) = detail.and_then(|d| d.fields.get(ci)) {
            if f.truncated {
                truncated_fields.push(Value::String(f.name.clone()));
            }
            detail_field_to_json(f)
        } else {
            let raw = preview.get(ci).map(String::as_str).unwrap_or("");
            let is_null = nulls.get(ci).copied().unwrap_or_else(|| raw == "NULL");
            if is_null {
                Value::Null
            } else {
                Value::String(raw.to_string())
            }
        };
        map.insert(col.clone(), val);
    }

    if detail.is_none() || !truncated_fields.is_empty() {
        let mut meta = Map::new();
        if detail.is_none() {
            meta.insert("preview_only".into(), Value::Bool(true));
        }
        if !truncated_fields.is_empty() {
            meta.insert("truncated_fields".into(), Value::Array(truncated_fields));
        }
        map.insert("_export_meta".into(), Value::Object(meta));
    }

    serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| "{}".into())
}

fn detail_field_to_json(f: &SqlRowFieldDetail) -> Value {
    match f.sql_type {
        SqlValueType::Null => Value::Null,
        SqlValueType::Integer => f
            .value
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(f.value.clone())),
        SqlValueType::Real => f
            .value
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(f.value.clone())),
        SqlValueType::Blob => {
            let mut blob_obj = Map::new();
            blob_obj.insert("$blob".into(), Value::String(f.value.clone()));
            blob_obj.insert("bytes".into(), Value::from(f.total_chars as u64));
            Value::Object(blob_obj)
        }
        SqlValueType::Text => {
            // Only parse structured JSON columns (`*_json`) when valid & unclipped; keep arbitrary
            // TEXT columns strictly as JSON strings so `"00123"` / `"+1"` never lose string type!
            if !f.truncated && f.name.ends_with("_json") {
                let trimmed = f.value.trim();
                if (trimmed.starts_with('{') || trimmed.starts_with('['))
                    && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                {
                    return parsed;
                }
            }
            Value::String(f.value.clone())
        }
    }
}

fn is_effectively_empty(val: &str) -> bool {
    let t = val.trim();
    t.is_empty() || t == "NULL" || t == "{}" || t == "[]"
}

fn is_heavy_blob_col(name: &str) -> bool {
    matches!(
        name,
        "body_html_raw"
            | "reader_doc_json"
            | "original_doc_json"
            | "quoted_json"
            | "content_json"
            | "sql_queries_json"
            | "approval_meta_json"
            | "media_refs_json"
            | "folder_map_json"
            | "rendered_markdown"
            | "payload_json"
            | "attachments_json"
    )
}

fn is_long_or_rich_field(col: &str, value: &str) -> bool {
    value.contains('\n')
        || value.chars().count() > 110
        || col.ends_with("_json")
        || col.contains("body")
        || col.contains("markdown")
        || col.ends_with("_sql")
}

fn format_rich_field_value(col: &str, value: &str, is_null: bool) -> (String, &'static str) {
    if is_null {
        return ("NULL".into(), "TEXT");
    }
    let trimmed = value.trim();
    if (col.ends_with("_json") || trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
        && let Ok(pretty) = serde_json::to_string_pretty(&parsed)
    {
        return (pretty, "JSON");
    }
    let lang = if col.contains("html") {
        "HTML"
    } else if col.contains("markdown") {
        "MD"
    } else if col.ends_with("_sql") {
        "SQL"
    } else {
        "TEXT"
    };
    (value.to_string(), lang)
}

fn format_scalar_field_value(col: &str, value: &str, is_null: bool) -> String {
    if is_null {
        return "NULL".into();
    }
    if is_timestamp_ms_col(col)
        && let Some(full_ts) = format_unix_ms_full(value)
    {
        return format!("{full_ts} ({value})");
    }
    strip_json_quotes(value).to_string()
}

fn strip_json_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn is_timestamp_ms_col(name: &str) -> bool {
    matches!(
        name,
        "updated_at"
            | "updated_ms"
            | "last_message_at"
            | "date_ms"
            | "started_ms"
            | "ended_ms"
            | "created_ms"
            | "created_at"
            | "last_synced_at"
            | "send_after_ms"
            | "next_retry_at"
            | "last_accessed_at"
    )
}

fn format_unix_ms_short(raw: &str) -> Option<String> {
    let ms = raw.trim().parse::<i64>().ok()?;
    if !(946_684_800_000..=4_102_444_800_000).contains(&ms) {
        return None;
    }
    let (y, m, d, hh, mm, _) = unix_secs_to_utc(ms / 1000);
    Some(format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}"))
}

fn format_unix_ms_full(raw: &str) -> Option<String> {
    let ms = raw.trim().parse::<i64>().ok()?;
    if !(946_684_800_000..=4_102_444_800_000).contains(&ms) {
        return None;
    }
    let (y, m, d, hh, mm, ss) = unix_secs_to_utc(ms / 1000);
    Some(format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC"))
}

/// Howard Hinnant's civil-from-days UTC decomposition.
fn unix_secs_to_utc(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32, hh, mm, ss)
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    if s.len() <= 3 {
        return s;
    }
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_char_len(n: usize) -> String {
    if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} chars")
    }
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{SqlExplorerSnapshot, SqlScalar, SqlTablePageData};

    #[test]
    fn visible_grid_columns_pins_pk_and_slides_cleanly() {
        let (cols, off, max) = visible_grid_columns(5, 7, 0);
        assert_eq!(cols, vec![0, 1, 2, 3, 4]);
        assert_eq!((off, max), (0, 0));

        let (c0, o0, m0) = visible_grid_columns(21, 7, 0);
        assert_eq!(c0, vec![0, 1, 2, 3, 4]);
        assert_eq!((o0, m0), (0, 16));

        let (c1, o1, _) = visible_grid_columns(21, 7, 4);
        assert_eq!(c1, vec![0, 5, 6, 7, 8]);
        assert_eq!(o1, 4);

        let (c_end, o_end, _) = visible_grid_columns(21, 7, 99);
        assert_eq!(c_end, vec![0, 17, 18, 19, 20]);
        assert_eq!(o_end, 16);

        let (c_mob, _, m_mob) = visible_grid_columns(21, 4, 2);
        assert_eq!(c_mob, vec![0, 3, 4]);
        assert_eq!(m_mob, 18);
    }

    #[test]
    fn unix_ms_formats_expected_utc_dates() {
        assert_eq!(
            format_unix_ms_short("1704067200000").as_deref(),
            Some("2024-01-01 00:00")
        );
        assert_eq!(
            format_unix_ms_full("1704067205000").as_deref(),
            Some("2024-01-01 00:00:05 UTC")
        );
        assert_eq!(format_unix_ms_short("0"), None);
    }

    #[test]
    fn row_locator_roundtrips_all_variants_losslessly() {
        let cases = vec![
            SqlRowLocator::RowId(42),
            SqlRowLocator::Pk(vec![
                ("id".into(), SqlScalar::Text("a:b|c;d\n\"e".into())),
                ("score".into(), SqlScalar::from_real(1.5)),
                ("n".into(), SqlScalar::Int(-99)),
                ("raw".into(), SqlScalar::BlobHex("deadbeef".into())),
                ("empty".into(), SqlScalar::Null),
            ]),
            SqlRowLocator::Offset {
                row_offset: 300,
                order_by: Some("updated_at".into()),
                order_desc: true,
                filter_text: "@body_plain:\"a:b|c\"".into(),
            },
        ];
        for loc in cases {
            let encoded = loc.encode_key();
            assert_eq!(SqlRowLocator::decode_key(&encoded), Some(loc.clone()));
            let arg = loc.panel_arg("drafts");
            let (tbl, dec, legacy) = parse_sql_row_panel_arg(&arg);
            assert_eq!(tbl, "drafts");
            assert_eq!(dec, Some(loc));
            assert_eq!(legacy, None);
        }
    }

    fn make_drafts_table(rows: Vec<Vec<String>>, row_count: usize) -> SqlTableData {
        let doc = crate::default_registry().table("drafts").unwrap();
        let mail_app = crate::default_registry().app("mail").unwrap();
        let columns: Vec<String> = doc.columns.iter().map(|c| c.name.to_string()).collect();
        let column_docs: Vec<SqlColumnInfo> = doc
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| SqlColumnInfo {
                name: c.name.to_string(),
                sql_type: c.sql_type.to_string(),
                notnull_raw: !c.nullable,
                nullable: c.nullable,
                pk_ordinal: if i == 0 { 1 } else { 0 },
                primary_key: i == 0,
                hidden: 0,
                default_value: (c.name == "lifecycle").then(|| "'editing'".into()),
                foreign_key: (c.name == "account_id")
                    .then(|| "accounts(id) ON DELETE CASCADE".into()),
                foreign_keys: if c.name == "account_id" {
                    vec!["accounts(id) ON DELETE CASCADE".into()]
                } else {
                    Vec::new()
                },
                description: c.description.to_string(),
            })
            .collect();
        let row_pk_values: Vec<Option<String>> = rows.iter().map(|r| r.first().cloned()).collect();
        let row_locators: Vec<SqlRowLocator> = rows
            .iter()
            .map(|r| SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text(r[0].clone()))]))
            .collect();
        SqlTableData {
            name: doc.name.into(),
            app_id: doc.app_id.into(),
            app_name: mail_app.display_name.into(),
            app_overview: mail_app.agent_overview.into(),
            app_actions: mail_app.actions.iter().map(|a| a.name.to_string()).collect(),
            row_count,
            size_label: doc.app_id.into(),
            table_bytes: Some(256 * 1024),
            index_bytes: Some(64 * 1024),
            payload_bytes: Some(180 * 1024),
            page_count: Some(80),
            has_rowid: true,
            summary: doc.summary.into(),
            description: doc.description.into(),
            read_notes: doc.read_notes.into(),
            write_policy: doc.write_policy.into(),
            schema_sql: doc.ddl.into(),
            canonical_ddl: doc.ddl.into(),
            column_docs,
            indexes: vec![super::super::store::SqlIndexInfo {
                name: "idx_drafts_updated".into(),
                sql: "CREATE INDEX idx_drafts_updated ON drafts(updated_at DESC)".into(),
                unique: false,
                partial: false,
                origin: "c".into(),
                columns: vec!["updated_at DESC".into()],
                size_bytes: Some(64 * 1024),
            }],
            columns,
            rows,
            row_locators,
            page_size: 100,
            order_by: Some("updated_at".into()),
            order_desc: true,
            live_sql: "SELECT \"id\", \"subject\" FROM \"drafts\" ORDER BY \"updated_at\" DESC LIMIT 100 OFFSET 0;".into(),
            row_pk_values,
            ..Default::default()
        }
    }

    fn sample_draft_row(id: &str, subject: &str, lifecycle: &str, err: &str) -> Vec<String> {
        vec![
            id.into(),
            "fm:me@ex.com".into(),
            "alias-1".into(),
            "me@ex.com".into(),
            "Andrey".into(),
            "NULL".into(),
            "NULL".into(),
            "fm:me:t:1".into(),
            "NULL".into(),
            "NULL".into(),
            "elena@atelier.studio".into(),
            "".into(),
            subject.into(),
            "Thanks for sending the updated deck!".into(),
            r#"{"kind":"Reply","author":"Elena"}"#.into(),
            "1".into(),
            "[]".into(),
            lifecycle.into(),
            "NULL".into(),
            "1704067200000".into(),
            err.into(),
        ]
    }

    #[test]
    fn drafts_table_panel_provides_all_schema_docs_sizes_and_adaptive_wide_ux() {
        let mut state = crate::ShellState::demo();
        let drafts_populated = make_drafts_table(
            vec![
                sample_draft_row("draft-1", "Q4 Budget", "\"Failed\"", "SMTP 550"),
                sample_draft_row("draft-2", "Roadmap", "\"SavedServer\"", "NULL"),
            ],
            2,
        );
        let mut internal_tbl = make_drafts_table(vec![], 0);
        internal_tbl.name = "db_rev".into();
        internal_tbl.is_internal = true;
        internal_tbl.table_bytes = Some(4096);
        internal_tbl.index_bytes = Some(0);

        state.apply_sql_explorer_snapshot(SqlExplorerSnapshot {
            tables: vec![drafts_populated, internal_tbl],
            db_total_bytes: Some(1024 * 1024),
            db_freelist_bytes: Some(0),
            dbstat_available: true,
        });

        // 1. `sql.tables` shows DB size, hides internal tables by default, finds `drafts` by column
        //    name (`quoted_json`), and cycles sort order cleanly.
        state.launch_into_new_locus(PanelKey::new("sql.tables", "local"));
        let tables_pid = state.focused_panel_id().unwrap();
        let tables_view = state.panel_view(tables_pid).unwrap();
        let tables_dbg = format!("{:?}", tables_view.document);
        assert!(tables_dbg.contains("1.0 MB"), "DB total size must show in sql.tables header");
        let tables_lv = tables_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(tables_lv.rows.len(), 1);
        assert_eq!(tables_lv.rows[0].key, "drafts");
        assert_eq!(
            tables_lv.rows[0].badge,
            Some(("320 KB".into(), Tone::Neutral))
        );

        state.set_list_filter_text(tables_pid, "quoted_json".into());
        let filtered_tables = state.panel_view(tables_pid).unwrap();
        let filtered_lv = filtered_tables
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(filtered_lv.rows.len(), 1);
        state.list_filter_clear(tables_pid);
        state.run_panel_action(tables_pid, "sql.toggle_internal");
        let with_internal = state.panel_view(tables_pid).unwrap();
        let with_int_lv = with_internal
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(with_int_lv.rows.len(), 2);

        // 2. Populated 21-column `drafts` opens in smart Cards view with stable PK keys!
        state.launch_into_new_locus(PanelKey::new("sql.query", "drafts"));
        let qpid = state.focused_panel_id().unwrap();
        let qview = state.panel_view(qpid).unwrap();
        let qlv = qview
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert!(qlv.columns.is_empty());
        assert_eq!(qlv.rows[0].title, "Q4 Budget");
        assert!(
            qlv.rows[0].key.starts_with("pk:"),
            "ListRow.key must use stable typed locator, got: {}",
            qlv.rows[0].key
        );
        assert_eq!(qlv.rows[0].meta, "2024-01-01 00:00");
        assert_eq!(qlv.rows[0].badge, Some(("Failed".into(), Tone::Alert)));
        assert!(qlv.rows[0].subtitle.contains("last_error: SMTP 550"));
        assert!(qlv.available_tags.iter().any(|t| t == "@has_error"));
        assert!(qlv.available_tags.iter().any(|t| t == "@lifecycle:"));

        // 3. Switching to Grid uses core-driven `column_weights`, pins col 0, and respects Fold 4u width!
        state.run_panel_action(qpid, "sql.toggle_layout");
        let grid_view = state.panel_view(qpid).unwrap();
        let grid_lv = grid_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            grid_lv.columns,
            vec!["id", "account_id", "alias_id", "from_address", "from_name"]
        );
        assert_eq!(grid_lv.column_weights.len(), 5);

        // On mobile compact slots (Galaxy Fold 4u), Grid adapts to 3 readable columns automatically!
        state.mobile_compact_slots = true;
        let fold_view = state.panel_view(qpid).unwrap();
        let fold_lv = fold_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(fold_lv.columns, vec!["id", "account_id", "alias_id"]);
        state.mobile_compact_slots = false;

        // 4. Schema Docs shows ALL docs + DB size breakdown + app overview + copy includes everything!
        state.run_panel_action(qpid, "sql.toggle_schema");
        assert!(state.panels[&qpid].list_state().is_none());
        let schema_view = state.panel_view(qpid).unwrap();
        let rendered_debug = format!("{:?}", schema_view.document);
        assert!(rendered_debug.contains("320 KB"));
        assert!(rendered_debug.contains("31.2% of 1.0 MB DB"));
        assert!(rendered_debug.contains("One row per unsent email draft"));
        assert!(rendered_debug.contains("accounts(id) ON DELETE CASCADE"));
        assert!(rendered_debug.contains("Columns (21)"));
        assert!(rendered_debug.contains("idx_drafts_updated"));

        state.effects.drain_pending();
        state.run_panel_action(qpid, "sql.copy_schema");
        let effs = state.effects.drain_pending();
        assert!(effs.iter().any(|e| matches!(
            e,
            Effect::CopyToClipboard { text, .. }
                if text.contains("# Table `drafts`")
                    && text.contains("DB Size:")
                    && text.contains("App overview:")
                    && text.contains("`quoted_json`")
        )));
    }

    #[test]
    fn independent_panels_and_authoritative_server_filter_and_typed_copy_json_work() {
        let mut state = crate::ShellState::demo();
        let drafts = make_drafts_table(
            vec![
                sample_draft_row("draft-1", "Q4 Budget", "\"Editing\"", "NULL"),
                sample_draft_row("draft-2", "Roadmap", "\"Editing\"", "NULL"),
            ],
            2,
        );
        state.apply_sql_explorer_snapshot(SqlExplorerSnapshot {
            tables: vec![drafts],
            db_total_bytes: Some(512 * 1024),
            db_freelist_bytes: Some(0),
            dbstat_available: true,
        });

        // Open TWO independent panels for `drafts` in different loci!
        state.launch_into_new_locus(PanelKey::new("sql.query", "drafts"));
        let p1 = state.focused_panel_id().unwrap();
        state.launch_into_new_locus(PanelKey::new("sql.query", "drafts"));
        let p2 = state.focused_panel_id().unwrap();

        // Filter p1 for a needle past 200 chars (`@body_plain:TAIL_ONLY`) — emits live query even for 2-row table!
        state.effects.drain_pending();
        state.set_list_filter_text(p1, "@body_plain:TAIL_ONLY".into());
        let effs = state.effects.drain_pending();
        let (req_id, emitted_pid) = effs
            .iter()
            .find_map(|e| match e {
                Effect::SqlLoadTablePage {
                    panel_id,
                    request_id,
                    filter_text,
                    ..
                } if filter_text == "@body_plain:TAIL_ONLY" => Some((*request_id, *panel_id)),
                _ => None,
            })
            .expect("small live table must still emit live server filter query");
        assert_eq!(emitted_pid, Some(p1.0));
        // Must NOT spam the user-facing Effects Log!
        assert!(
            state.effects.records().iter().all(|r| r.kind != "sql.page.load"),
            "SQL page loads must be ephemeral and not evict Effects Log records"
        );

        // Apply server result ONLY for p1; preview cell does NOT contain TAIL_ONLY, yet p1 MUST show the row!
        let row1 = sample_draft_row("draft-1", "Q4 Budget", "\"Editing\"", "NULL");
        state.apply_sql_table_page(SqlTablePageData {
            panel_id: Some(p1.0),
            request_id: req_id,
            table_name: "drafts".into(),
            total_row_count: 2,
            matched_row_count: 1,
            row_offset: 0,
            page_size: 100,
            order_by: Some("updated_at".into()),
            order_desc: true,
            active_filter: "@body_plain:TAIL_ONLY".into(),
            live_sql: "SELECT * FROM \"drafts\" WHERE ...".into(),
            rows: vec![row1],
            row_nulls: vec![vec![false; 21]],
            row_locators: vec![SqlRowLocator::Pk(vec![(
                "id".into(),
                SqlScalar::Text("draft-1".into()),
            )])],
            row_pk_values: vec![Some("draft-1".into())],
            row_search_extras: vec![String::new()],
            error: None,
        });

        let p1_lv = state
            .panel_view(p1)
            .unwrap()
            .document
            .bricks
            .into_iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            p1_lv.rows.len(),
            1,
            "authoritative server-matched row must NOT be hidden by clipped client field_tags"
        );

        // Meanwhile p2 MUST still have BOTH unfiltered rows!
        let p2_lv = state
            .panel_view(p2)
            .unwrap()
            .document
            .bricks
            .into_iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(p2_lv.rows.len(), 2, "p2 must stay independent from p1's filter");

        // Clearing filter while an older request is in flight invalidates that stale response!
        state.set_list_filter_text(p2, "stale_query".into());
        let stale_req = state
            .effects
            .drain_pending()
            .into_iter()
            .find_map(|e| match e {
                Effect::SqlLoadTablePage { request_id, .. } => Some(request_id),
                _ => None,
            })
            .unwrap();
        state.list_filter_clear(p2);
        state.apply_sql_table_page(SqlTablePageData {
            panel_id: Some(p2.0),
            request_id: stale_req,
            table_name: "drafts".into(),
            total_row_count: 2,
            matched_row_count: 0,
            row_offset: 0,
            page_size: 100,
            order_by: Some("updated_at".into()),
            order_desc: true,
            active_filter: "stale_query".into(),
            rows: vec![],
            ..Default::default()
        });
        let p2_after_stale = state
            .panel_view(p2)
            .unwrap()
            .document
            .bricks
            .into_iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            p2_after_stale.rows.len(),
            2,
            "stale in-flight response must be rejected after clearing filter"
        );

        // Typed Copy JSON preserves TEXT "00123" as string and REAL 1.5 as JSON number!
        let loc = SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text("draft-1".into()))]);
        state.launch_into_new_locus(PanelKey::new("sql.row", loc.panel_arg("drafts")));
        let rpid = state.focused_panel_id().unwrap();
        let tbl = state.store.sql_tables[0].clone();
        let fields: Vec<SqlRowFieldDetail> = tbl
            .columns
            .iter()
            .enumerate()
            .map(|(i, name)| {
                if name == "subject" {
                    SqlRowFieldDetail {
                        name: name.clone(),
                        value: "00123".into(),
                        sql_type: SqlValueType::Text,
                        is_null: false,
                        is_blob: false,
                        total_chars: 5,
                        truncated: false,
                    }
                } else if name == "updated_at" {
                    SqlRowFieldDetail {
                        name: name.clone(),
                        value: "1704067200000".into(),
                        sql_type: SqlValueType::Integer,
                        is_null: false,
                        is_blob: false,
                        total_chars: 13,
                        truncated: false,
                    }
                } else {
                    let raw = tbl.rows[0][i].clone();
                    let is_null = raw == "NULL";
                    SqlRowFieldDetail {
                        name: name.clone(),
                        sql_type: if is_null {
                            SqlValueType::Null
                        } else {
                            SqlValueType::Text
                        },
                        is_null,
                        is_blob: false,
                        total_chars: raw.chars().count(),
                        truncated: false,
                        value: raw,
                    }
                }
            })
            .collect();
        let detail_req_id = state
            .store
            .sql_row_desired
            .get(&("drafts".into(), loc.encode_key()))
            .copied()
            .unwrap_or(0);
        state.apply_sql_row_detail(SqlRowDetail {
            table_name: "drafts".into(),
            row_key: loc.encode_key(),
            request_id: detail_req_id,
            locator: Some(loc),
            fields,
            provenance_sql: None,
            error: None,
        });
        state.effects.drain_pending();
        state.run_panel_action(rpid, "sql.row.copy_json");
        let copied = state
            .effects
            .drain_pending()
            .into_iter()
            .find_map(|e| match e {
                Effect::CopyToClipboard { text, .. } => Some(text),
                _ => None,
            })
            .unwrap();
        assert!(copied.contains("\"subject\": \"00123\""), "TEXT '00123' must stay string, got: {copied}");
        assert!(copied.contains("\"updated_at\": 1704067200000"));
        assert!(copied.contains("\"kind\": \"Reply\""));
    }

    #[test]
    fn tables_filter_ranks_exact_and_prefix_table_names_first() {
        let mut state = crate::ShellState::demo();
        let mut attachments = make_drafts_table(vec![], 10);
        attachments.name = "attachments".into();
        attachments.summary = "Email attachments linked to messages.".into();
        attachments.columns = vec!["id".into(), "message_id".into()];
        let mut drafts = make_drafts_table(vec![], 2);
        drafts.name = "drafts".into();
        drafts.summary = "Draft replies to messages.".into();
        let mut messages = make_drafts_table(vec![], 500);
        messages.name = "messages".into();
        messages.summary = "All synced messages.".into();
        let mut messages_fts = make_drafts_table(vec![], 500);
        messages_fts.name = "messages_fts".into();
        messages_fts.is_virtual = true;
        messages_fts.summary = "Full-text index over messages.".into();

        state.apply_sql_explorer_snapshot(SqlExplorerSnapshot {
            tables: vec![attachments, drafts, messages, messages_fts],
            db_total_bytes: Some(2 * 1024 * 1024),
            db_freelist_bytes: Some(0),
            dbstat_available: true,
        });

        state.launch_into_new_locus(PanelKey::new("sql.tables", "local"));
        let tpid = state.focused_panel_id().unwrap();
        state.set_list_filter_text(tpid, "messages".into());
        let lv = state
            .panel_view(tpid)
            .unwrap()
            .document
            .bricks
            .into_iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        let keys: Vec<&str> = lv.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys[0], "messages",
            "exact table name must rank #1, got: {keys:?}"
        );
        assert_eq!(
            keys[1], "messages_fts",
            "prefix table name must rank #2, got: {keys:?}"
        );
    }

    #[test]
    fn malformed_unicode_and_invalid_hex_row_locators_never_panic() {
        for bad in [
            "drafts|pk:1;2:id💥",
            "drafts|pk:1;1:bb3:zz!",
            "drafts|pk:1;1:bb3:abc",
            "drafts|off:0;💥",
            "drafts|pk:1;2:id\u{200b}x",
            "pk:1;2:id💥",
        ] {
            assert_eq!(SqlRowLocator::decode_key(bad), None);
            let (_tbl, loc, _leg) = parse_sql_row_panel_arg(bad);
            assert_eq!(loc, None, "malformed locator must decode to None: {bad}");
        }
        // BlobHex short_label never slices mid-character even if constructed directly
        let b = SqlScalar::BlobHex("💥💥💥💥💥💥".into());
        assert!(b.short_label().starts_with("0x"));
    }

    #[test]
    fn clearing_filter_clears_loading_stat_and_row_detail_rejects_late_stale_request() {
        let mut state = crate::ShellState::demo();
        let drafts = make_drafts_table(
            vec![sample_draft_row("draft-1", "Q4 Budget", "\"Editing\"", "NULL")],
            1,
        );
        state.apply_sql_explorer_snapshot(SqlExplorerSnapshot {
            tables: vec![drafts],
            db_total_bytes: Some(512 * 1024),
            db_freelist_bytes: Some(0),
            dbstat_available: true,
        });

        state.launch_into_new_locus(PanelKey::new("sql.query", "drafts"));
        let qpid = state.focused_panel_id().unwrap();
        state.set_list_filter_text(qpid, "budget".into());
        let stale_page_req = state
            .effects
            .drain_pending()
            .into_iter()
            .find_map(|e| match e {
                Effect::SqlLoadTablePage { request_id, .. } => Some(request_id),
                _ => None,
            })
            .unwrap();

        // Clear filter back to empty: must NOT leave "Loading…" in header!
        state.list_filter_clear(qpid);
        let cleared_view = state.panel_view(qpid).unwrap();
        let header_stats = cleared_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Header { stats, .. } => Some(stats),
                _ => None,
            })
            .unwrap();
        assert!(
            !header_stats.iter().any(|s| s.value == "Loading…"),
            "clearing filter back to default page must NOT stay stuck on Loading…: {header_stats:?}"
        );

        // Late response from stale_page_req must still be ignored!
        state.apply_sql_table_page(SqlTablePageData {
            panel_id: Some(qpid.0),
            request_id: stale_page_req,
            table_name: "drafts".into(),
            rows: vec![],
            ..Default::default()
        });
        assert!(!state.store.sql_panel_pages.contains_key(&qpid.0));

        // Out-of-order row detail: request A (older) arrives AFTER request B (newer) was already applied!
        let loc = SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text("draft-1".into()))]);
        state.request_sql_row_detail_if_needed("drafts", &loc);
        let req_a = state
            .effects
            .drain_pending()
            .into_iter()
            .find_map(|e| match e {
                Effect::SqlLoadRowDetail { request_id, .. } => Some(request_id),
                _ => None,
            })
            .unwrap();
        // Trigger newer request B (e.g. via snapshot refresh)
        state.apply_sql_explorer_snapshot(SqlExplorerSnapshot {
            tables: state.store.sql_tables.clone(),
            db_total_bytes: Some(512 * 1024),
            db_freelist_bytes: Some(0),
            dbstat_available: true,
        });
        let req_b = req_a + 10;
        state
            .store
            .sql_row_desired
            .insert(("drafts".into(), loc.encode_key()), req_b);
        state.apply_sql_row_detail(SqlRowDetail {
            table_name: "drafts".into(),
            row_key: loc.encode_key(),
            request_id: req_b,
            locator: Some(loc.clone()),
            fields: vec![SqlRowFieldDetail {
                name: "subject".into(),
                value: "NEW_B".into(),
                sql_type: SqlValueType::Text,
                ..Default::default()
            }],
            provenance_sql: None,
            error: None,
        });
        // Now older A arrives late (even with an error!): MUST be rejected!
        state.apply_sql_row_detail(SqlRowDetail {
            table_name: "drafts".into(),
            row_key: loc.encode_key(),
            request_id: req_a,
            locator: Some(loc.clone()),
            fields: Vec::new(),
            provenance_sql: None,
            error: Some("stale error".into()),
        });
        let cached = state
            .store
            .sql_row_details
            .get(&("drafts".into(), loc.encode_key()))
            .unwrap();
        assert_eq!(cached.error, None);
        assert_eq!(cached.fields[0].value, "NEW_B");

        // Uncached filtered Offset locator AND errored row inspector must omit executable provenance
        // SQL rather than emitting an unfiltered LIMIT 1 OFFSET fallback query!
        let filt_off = SqlRowLocator::Offset {
            row_offset: 0,
            order_by: Some("updated_at".into()),
            order_desc: true,
            filter_text: "@subject:needle".into(),
        };
        state.launch_into_new_locus(PanelKey::new(
            "sql.row",
            filt_off.panel_arg("drafts"),
        ));
        let off_pid = state.focused_panel_id().unwrap();
        let off_view = state.panel_view(off_pid).unwrap();
        assert!(
            off_view.sql_queries.is_empty(),
            "uncached filtered Offset inspector must not emit unfiltered fallback SQL: {:?}",
            off_view.sql_queries
        );
        let err_req = state
            .store
            .sql_row_desired
            .get(&("drafts".into(), filt_off.encode_key()))
            .copied()
            .unwrap();
        state.apply_sql_row_detail(SqlRowDetail {
            table_name: "drafts".into(),
            row_key: filt_off.encode_key(),
            request_id: err_req,
            locator: Some(filt_off),
            fields: Vec::new(),
            provenance_sql: None,
            error: Some("Row deleted".into()),
        });
        let err_view = state.panel_view(off_pid).unwrap();
        assert!(
            err_view.sql_queries.is_empty(),
            "errored row inspector must not emit executable SQL: {:?}",
            err_view.sql_queries
        );
    }
}
