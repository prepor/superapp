//! In-memory seeded store and domain records for Superapp v2 (Mail, Agents, SQL Explorer).

use std::collections::{HashMap, HashSet};

use crate::agent_model::AgentHydration;
use crate::calendar_model::{CalendarHydration, demo_calendar_hydration};
use crate::custom_panel_model::{
    CustomPanelSnapshot, CustomPanelsHydration, TransientCustomPanelMeta,
};
use crate::files_model::{
    FileCardData, FileEntry, FileKind, FileViewerContent, FilesDirListing, FilesHydration,
    format_unix_date_utc,
};
use crate::mail_model::MailHydration;
use crate::markdown::parse_markdown_to_rich_doc;
use crate::notes_model::{
    NoteRecord, NotesHydration, NotesScope, compute_note_revision, derive_note_excerpt,
    derive_note_title,
};
use crate::rss_model::{RssArticleDetail, RssHydration};
use crate::sync_model::SyncHydration;
use crate::ui::FeedEntry;

#[derive(Clone, Debug)]
pub struct MailMessage {
    pub id: String,
    pub sender: String,
    pub role: String,
    pub timestamp: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct MailThreadData {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_email: String,
    pub time: String,
    pub tag: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub archived: bool,
    pub messages: Vec<MailMessage>,
}

/// SQLite runtime storage class preserved across page loads, row detail, and JSON export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SqlValueType {
    #[default]
    Null,
    Integer,
    Real,
    Text,
    Blob,
}

impl SqlValueType {
    pub fn from_sqlite_typeof(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "integer" => Self::Integer,
            "real" => Self::Real,
            "text" => Self::Text,
            "blob" => Self::Blob,
            _ => Self::Null,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Integer => "integer",
            Self::Real => "real",
            Self::Text => "text",
            Self::Blob => "blob",
        }
    }
}

/// Lossless typed SQLite scalar value used for exact index-backed PK lookups and stable keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SqlScalar {
    #[default]
    Null,
    Int(i64),
    /// Exact IEEE-754 `f64::to_bits()` representation so `1.0` never collides with `INTEGER 1` or `TEXT "1"`.
    RealBits(u64),
    Text(String),
    /// Lowercase hex encoding of raw BLOB bytes for exact equality binding (`X'...'`).
    BlobHex(String),
}

impl SqlScalar {
    pub fn from_real(v: f64) -> Self {
        Self::RealBits(v.to_bits())
    }

    pub fn as_real(&self) -> Option<f64> {
        match self {
            Self::RealBits(bits) => Some(f64::from_bits(*bits)),
            _ => None,
        }
    }

    pub fn encode(&self, out: &mut String) {
        match self {
            Self::Null => out.push('n'),
            Self::Int(n) => {
                out.push('i');
                encode_len_prefixed(&n.to_string(), out);
            }
            Self::RealBits(bits) => {
                out.push('f');
                encode_len_prefixed(&format!("{bits:016x}"), out);
            }
            Self::Text(s) => {
                out.push('t');
                encode_len_prefixed(s, out);
            }
            Self::BlobHex(hex) => {
                out.push('b');
                encode_len_prefixed(hex, out);
            }
        }
    }

    pub fn decode(input: &str) -> Option<(Self, &str)> {
        if let Some(rest) = input.strip_prefix('n') {
            return Some((Self::Null, rest));
        }
        if let Some(rest) = input.strip_prefix('i') {
            let (s, tail) = decode_len_prefixed(rest)?;
            return Some((Self::Int(s.parse().ok()?), tail));
        }
        if let Some(rest) = input.strip_prefix('f') {
            let (s, tail) = decode_len_prefixed(rest)?;
            if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            return Some((Self::RealBits(u64::from_str_radix(s, 16).ok()?), tail));
        }
        if let Some(rest) = input.strip_prefix('t') {
            let (s, tail) = decode_len_prefixed(rest)?;
            return Some((Self::Text(s.to_string()), tail));
        }
        if let Some(rest) = input.strip_prefix('b') {
            let (s, tail) = decode_len_prefixed(rest)?;
            if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            return Some((Self::BlobHex(s.to_ascii_lowercase()), tail));
        }
        None
    }

    /// Formats a safe SQL literal for human-readable Panel Context provenance queries (display only).
    pub fn sql_literal(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Int(n) => n.to_string(),
            Self::RealBits(bits) => {
                let f = f64::from_bits(*bits);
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
            Self::Text(s) => format!("'{}'", s.replace('\'', "''")),
            Self::BlobHex(hex) => format!("X'{hex}'"),
        }
    }

    /// Short human-readable summary label (e.g., for inspector title / breadcrumbs).
    pub fn short_label(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Int(n) => n.to_string(),
            Self::RealBits(bits) => format!("{}", f64::from_bits(*bits)),
            Self::Text(s) => s.clone(),
            Self::BlobHex(hex) => {
                let prefix: String = hex.chars().take(12).collect();
                format!("0x{prefix}")
            }
        }
    }
}

fn encode_len_prefixed(s: &str, out: &mut String) {
    out.push_str(&s.len().to_string());
    out.push(':');
    out.push_str(s);
}

fn decode_len_prefixed(input: &str) -> Option<(&str, &str)> {
    let colon = input.find(':')?;
    let len: usize = input[..colon].parse().ok()?;
    let after = &input[colon + 1..];
    if after.len() < len || !after.is_char_boundary(len) {
        return None;
    }
    Some((&after[..len], &after[len..]))
}

/// Stable, record-oriented identity for a SQLite row across paging, sorting, and filtering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SqlRowLocator {
    /// SQLite `_rowid_` (works for all standard rowid tables AND FTS5 virtual tables!).
    RowId(i64),
    /// Exact typed primary key column(s) in PK-ordinal order (supports single, composite, WITHOUT ROWID, REAL/BLOB/NULL PKs).
    Pk(Vec<(String, SqlScalar)>),
    /// Deterministic offset fallback carrying exact query identity (for rare views/vtabs without rowid or PK).
    Offset {
        row_offset: usize,
        order_by: Option<String>,
        order_desc: bool,
        filter_text: String,
    },
}

impl Default for SqlRowLocator {
    fn default() -> Self {
        Self::Offset {
            row_offset: 0,
            order_by: None,
            order_desc: true,
            filter_text: String::new(),
        }
    }
}

impl SqlRowLocator {
    /// Deterministic, collision-free string encoding used for `ListRow.key`, `PanelKey`, and row detail cache keys.
    pub fn encode_key(&self) -> String {
        let mut out = String::new();
        match self {
            Self::RowId(id) => {
                out.push_str("r:");
                out.push_str(&id.to_string());
            }
            Self::Pk(cols) => {
                out.push_str("pk:");
                out.push_str(&cols.len().to_string());
                out.push(';');
                for (col, val) in cols {
                    encode_len_prefixed(col, &mut out);
                    val.encode(&mut out);
                }
            }
            Self::Offset {
                row_offset,
                order_by,
                order_desc,
                filter_text,
            } => {
                out.push_str("off:");
                out.push_str(&row_offset.to_string());
                out.push(';');
                out.push(if *order_desc { 'd' } else { 'a' });
                encode_len_prefixed(order_by.as_deref().unwrap_or(""), &mut out);
                encode_len_prefixed(filter_text, &mut out);
            }
        }
        out
    }

    pub fn decode_key(raw: &str) -> Option<Self> {
        if let Some(rest) = raw.strip_prefix("r:") {
            return Some(Self::RowId(rest.parse().ok()?));
        }
        if let Some(rest) = raw.strip_prefix("pk:") {
            let semi = rest.find(';')?;
            let count: usize = rest[..semi].parse().ok()?;
            let mut tail = &rest[semi + 1..];
            let mut cols = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let (col, next) = decode_len_prefixed(tail)?;
                let (val, next2) = SqlScalar::decode(next)?;
                cols.push((col.to_string(), val));
                tail = next2;
            }
            if !tail.is_empty() || cols.is_empty() {
                return None;
            }
            return Some(Self::Pk(cols));
        }
        if let Some(rest) = raw.strip_prefix("off:") {
            let semi = rest.find(';')?;
            let row_offset: usize = rest[..semi].parse().ok()?;
            let tail = &rest[semi + 1..];
            let (order_desc, after_dir) = if let Some(t) = tail.strip_prefix('d') {
                (true, t)
            } else {
                (false, tail.strip_prefix('a')?)
            };
            let (ob, tail2) = decode_len_prefixed(after_dir)?;
            let (ft, tail3) = decode_len_prefixed(tail2)?;
            if !tail3.is_empty() {
                return None;
            }
            return Some(Self::Offset {
                row_offset,
                order_by: if ob.is_empty() { None } else { Some(ob.to_string()) },
                order_desc,
                filter_text: ft.to_string(),
            });
        }
        None
    }

    /// Formats the `PanelKey("sql.row", arg)` argument for this record.
    pub fn panel_arg(&self, table_name: &str) -> String {
        format!("{table_name}|{}", self.encode_key())
    }

    /// Compact human-readable identifier label for panel titles (e.g., `draft-1`, `rowid 42`, `#3`).
    pub fn display_label(&self) -> String {
        match self {
            Self::RowId(id) => format!("rowid {id}"),
            Self::Pk(cols) => cols
                .iter()
                .map(|(_, v)| v.short_label())
                .collect::<Vec<_>>()
                .join(" · "),
            Self::Offset { row_offset, .. } => format!("#{}", row_offset.saturating_add(1)),
        }
    }
}

/// Parses a `sql.row` panel argument into `(table_name, Option<SqlRowLocator>, Option<legacy_row_index>)`.
/// Supports both new stable `"{table}|{encoded_locator}"` keys and legacy `"{table}:{row_index}"` keys.
pub fn parse_sql_row_panel_arg(arg: &str) -> (String, Option<SqlRowLocator>, Option<usize>) {
    for (idx, ch) in arg.char_indices() {
        if ch == '|' {
            let suffix = &arg[idx + 1..];
            if let Some(loc) = SqlRowLocator::decode_key(suffix) {
                return (arg[..idx].to_string(), Some(loc), None);
            }
        }
    }
    if let Some((table, idx_str)) = arg.rsplit_once(':')
        && let Ok(idx) = idx_str.parse::<usize>()
    {
        return (table.to_string(), None, Some(idx));
    }
    (arg.to_string(), None, None)
}

/// Formats byte sizes concisely (`0 B`, `4 KB`, `14.2 MB`, `1.8 GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        let kb = b / KB;
        if kb >= 100.0 {
            format!("{:.0} KB", kb)
        } else {
            format!("{:.1} KB", kb)
        }
    } else if b < GB {
        let mb = b / MB;
        if mb >= 100.0 {
            format!("{:.0} MB", mb)
        } else {
            format!("{:.1} MB", mb)
        }
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Complete declarative + live SQLite metadata for one column of a table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlColumnInfo {
    pub name: String,
    pub sql_type: String,
    /// Raw SQLite `table_xinfo.notnull` flag (`true` iff explicit `NOT NULL` constraint).
    pub notnull_raw: bool,
    /// Effective nullability: `false` when `notnull_raw`, `INTEGER PRIMARY KEY`, or `STRICT` PK.
    pub nullable: bool,
    /// 1-based position inside the PRIMARY KEY (`0` if not part of PK).
    pub pk_ordinal: u32,
    pub primary_key: bool,
    /// `PRAGMA table_xinfo.hidden` (`0`=normal, `1`=hidden, `2`=virtual generated, `3`=stored generated).
    pub hidden: u8,
    pub default_value: Option<String>,
    /// First foreign key summary (convenience alias for `foreign_keys.first()`).
    pub foreign_key: Option<String>,
    /// All foreign key constraints referencing this column (never overwrites multi-FK columns).
    pub foreign_keys: Vec<String>,
    pub description: String,
}

/// Complete live SQLite foreign key constraint (supports composite FKs + ON UPDATE / ON DELETE / MATCH).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlForeignKeyInfo {
    pub id: i64,
    pub from_columns: Vec<String>,
    pub target_table: String,
    pub to_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
    pub match_clause: String,
}

impl SqlForeignKeyInfo {
    pub fn format_summary(&self) -> String {
        let from = if self.from_columns.len() == 1 {
            self.from_columns[0].clone()
        } else {
            format!("({})", self.from_columns.join(", "))
        };
        let to = if self.to_columns.is_empty() {
            self.target_table.clone()
        } else if self.to_columns.len() == 1 {
            format!("{}({})", self.target_table, self.to_columns[0])
        } else {
            format!("{}({})", self.target_table, self.to_columns.join(", "))
        };
        let mut s = format!("{from} → {to}");
        if !self.on_delete.is_empty() && !self.on_delete.eq_ignore_ascii_case("NO ACTION") {
            s.push_str(&format!(" ON DELETE {}", self.on_delete));
        }
        if !self.on_update.is_empty() && !self.on_update.eq_ignore_ascii_case("NO ACTION") {
            s.push_str(&format!(" ON UPDATE {}", self.on_update));
        }
        if !self.match_clause.is_empty() && !self.match_clause.eq_ignore_ascii_case("NONE") {
            s.push_str(&format!(" MATCH {}", self.match_clause));
        }
        s
    }
}

/// Live SQLite index metadata attached to a table (including UNIQUE/PK autoindexes & disk size).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlIndexInfo {
    pub name: String,
    pub sql: String,
    pub unique: bool,
    pub partial: bool,
    /// SQLite `PRAGMA index_list` origin: `"c"` (CREATE INDEX), `"u"` (UNIQUE), `"pk"` (PRIMARY KEY).
    pub origin: String,
    pub columns: Vec<String>,
    /// Actual disk bytes consumed by this index's B-tree from `dbstat`.
    pub size_bytes: Option<u64>,
}

/// Live SQLite trigger attached to a table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlTriggerInfo {
    pub name: String,
    pub sql: String,
}

/// One unclipped field fetched on demand for `sql.row` inspection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlRowFieldDetail {
    pub name: String,
    pub value: String,
    pub sql_type: SqlValueType,
    pub is_null: bool,
    pub is_blob: bool,
    pub total_chars: usize,
    /// `true` when the raw SQLite cell exceeded the 32 KiB inspector safety cap and was truncated.
    pub truncated: bool,
}

/// Full unclipped single-row record hydrated on demand for `sql.row`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlRowDetail {
    pub table_name: String,
    pub row_key: String,
    pub request_id: u64,
    pub locator: Option<SqlRowLocator>,
    pub fields: Vec<SqlRowFieldDetail>,
    /// Exact executable read-only provenance SQL (including active filter predicates for Offset locators).
    pub provenance_sql: Option<String>,
    pub error: Option<String>,
}

/// Desired query parameters tracked per `sql.query` panel so in-flight stale responses are rejected cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlDesiredQuery {
    pub request_id: u64,
    /// `true` when this desired state is already satisfied by the table's default page 0 (e.g.
    /// after clearing a filter back to `""`) so no network/DB request is pending and the header
    /// does NOT show `"Loading…"`, while `request_id` still rejects older in-flight responses.
    pub satisfied_locally: bool,
    pub table_name: String,
    pub offset: usize,
    pub limit: usize,
    pub order_by: Option<String>,
    pub order_desc: bool,
    pub filter_text: String,
}

/// One paginated / sorted / live-filtered page of rows for a single `sql.query` panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlTablePageData {
    pub panel_id: Option<u64>,
    pub request_id: u64,
    pub table_name: String,
    pub total_row_count: usize,
    pub matched_row_count: usize,
    pub row_offset: usize,
    pub page_size: usize,
    pub order_by: Option<String>,
    pub order_desc: bool,
    pub active_filter: String,
    pub live_sql: String,
    pub rows: Vec<Vec<String>>,
    pub row_nulls: Vec<Vec<bool>>,
    pub row_locators: Vec<SqlRowLocator>,
    pub row_pk_values: Vec<Option<String>>,
    pub row_search_extras: Vec<String>,
    pub error: Option<String>,
}

/// Full live database catalog snapshot loaded by `superapp_storage::load_sql_explorer_snapshot`.
#[derive(Clone, Debug, Default)]
pub struct SqlExplorerSnapshot {
    pub tables: Vec<SqlTableData>,
    pub db_total_bytes: Option<u64>,
    pub db_freelist_bytes: Option<u64>,
    /// `false` when `dbstat` could not complete within budget (surfaces `"sizes: n/a"` honestly).
    pub dbstat_available: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SqlTableData {
    pub name: String,
    pub app_id: String,
    pub app_name: String,
    pub app_overview: String,
    pub app_actions: Vec<String>,
    pub app_panel_kinds: Vec<String>,
    pub row_count: usize,
    pub filtered_row_count: Option<usize>,
    pub size_label: String,
    /// Table B-tree bytes on disk (or sum of shadow tables for virtual/FTS5 tables) from `dbstat`.
    pub table_bytes: Option<u64>,
    /// Total bytes on disk across all indexes (explicit + autoindexes) for this table from `dbstat`.
    pub index_bytes: Option<u64>,
    /// Actual user payload bytes inside table B-tree pages from `dbstat`.
    pub payload_bytes: Option<u64>,
    /// Total B-tree pages occupied by table + indexes.
    pub page_count: Option<u64>,
    /// Number of shadow tables summed into `table_bytes` (for FTS5 / virtual tables).
    pub shadow_table_count: usize,
    pub summary: String,
    pub description: String,
    pub read_notes: String,
    pub write_policy: String,
    pub is_virtual: bool,
    pub is_internal: bool,
    pub is_strict: bool,
    pub without_rowid: bool,
    pub has_rowid: bool,
    /// Unshadowed SQLite rowid alias (`"_rowid_"`, `"rowid"`, or `"oid"`) for accurate provenance SQL.
    pub rowid_alias: Option<String>,
    pub schema_sql: String,
    /// Declarative canonical DDL from `AppRegistry` (`TableSchemaDoc.ddl`), preserved even when live DDL exists.
    pub canonical_ddl: String,
    /// Live vs declarative schema parity diagnostics (empty when 100% aligned).
    pub schema_parity_notes: Vec<String>,
    pub column_docs: Vec<SqlColumnInfo>,
    pub foreign_keys: Vec<SqlForeignKeyInfo>,
    pub indexes: Vec<SqlIndexInfo>,
    pub triggers: Vec<SqlTriggerInfo>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub row_nulls: Vec<Vec<bool>>,
    pub row_locators: Vec<SqlRowLocator>,
    pub row_offset: usize,
    pub page_size: usize,
    pub order_by: Option<String>,
    pub order_desc: bool,
    pub active_filter: String,
    pub live_sql: String,
    pub row_pk_values: Vec<Option<String>>,
    pub row_search_extras: Vec<String>,
    /// Error from the initial default page query during snapshot loading (never masked as 0 rows).
    pub load_error: Option<String>,
}

impl SqlTableData {
    /// Total disk space consumed by this table (table B-tree + all indexes, or shadow tables for virtual tables).
    pub fn total_bytes(&self) -> Option<u64> {
        match (self.table_bytes, self.index_bytes) {
            (Some(t), Some(i)) => Some(t.saturating_add(i)),
            (Some(t), None) => Some(t),
            (None, Some(i)) => Some(i),
            (None, None) => None,
        }
    }

    /// Primary key columns in exact SQLite PK-ordinal order (`1, 2, ...`).
    pub fn pk_columns_ordered(&self) -> Vec<&SqlColumnInfo> {
        let mut pks: Vec<&SqlColumnInfo> = self
            .column_docs
            .iter()
            .filter(|c| c.pk_ordinal > 0 || c.primary_key)
            .collect();
        pks.sort_by_key(|c| if c.pk_ordinal > 0 { c.pk_ordinal } else { u32::MAX });
        pks
    }

    /// Returns the single primary key column name when the table has a single-column PK.
    pub fn primary_key_column(&self) -> Option<&str> {
        let pks = self.pk_columns_ordered();
        if pks.len() == 1 {
            Some(pks[0].name.as_str())
        } else {
            None
        }
    }

    /// Computes a stable typed `SqlRowLocator` for `row_index` within the default preview rows.
    pub fn default_row_locator(&self, row_index: usize) -> SqlRowLocator {
        if let Some(loc) = self.row_locators.get(row_index) {
            return loc.clone();
        }
        if let Some(pk_col) = self.primary_key_column()
            && let Some(Some(pk)) = self.row_pk_values.get(row_index)
        {
            return SqlRowLocator::Pk(vec![(pk_col.to_string(), SqlScalar::Text(pk.clone()))]);
        }
        SqlRowLocator::Offset {
            row_offset: self.row_offset.saturating_add(row_index),
            order_by: self.order_by.clone(),
            order_desc: self.order_desc,
            filter_text: self.active_filter.clone(),
        }
    }

    /// Computes the stable cache key for `row_index` within the default preview rows.
    pub fn row_cache_key(&self, row_index: usize) -> String {
        self.default_row_locator(row_index).encode_key()
    }
}

#[derive(Clone, Debug)]
pub struct AgentSessionData {
    pub id: String,
    pub title: String,
    pub model: String,
    pub status: String,
    pub summary: String,
    pub attached_context: String,
    pub turns: Vec<FeedEntry>,
}

#[derive(Clone, Debug)]
pub struct DemoStore {
    pub threads: Vec<MailThreadData>,
    pub mail: MailHydration,
    pub mail_live_mode: bool,
    pub mail_fts_matches: Option<Vec<String>>,
    pub calendar: CalendarHydration,
    pub calendar_fts_matches: Option<HashSet<String>>,
    pub sql_tables: Vec<SqlTableData>,
    pub sql_live_mode: bool,
    pub sql_db_total_bytes: Option<u64>,
    pub sql_db_freelist_bytes: Option<u64>,
    pub sql_dbstat_available: bool,
    /// Per-panel active page/filter/sort results (keyed by `PanelId.0`), preventing cross-panel clobbering.
    pub sql_panel_pages: HashMap<u64, SqlTablePageData>,
    /// Per-panel desired query + monotonic request token (invalidates stale in-flight responses immediately).
    pub sql_panel_desired: HashMap<u64, SqlDesiredQuery>,
    /// Cached unclipped single-row records keyed by `(table_name, encoded_locator_key)`.
    pub sql_row_details: HashMap<(String, String), SqlRowDetail>,
    /// Latest requested `request_id` per `(table_name, encoded_locator_key)` so out-of-order row
    /// completions can never overwrite newer results even after drain.
    pub sql_row_desired: HashMap<(String, String), u64>,
    pub sql_next_request_id: u64,
    pub agent_sessions: Vec<AgentSessionData>,
    pub agents: AgentHydration,
    pub agents_live_mode: bool,
    pub custom_panels: CustomPanelsHydration,
    pub transient_custom_panels: HashMap<String, TransientCustomPanelMeta>,
    pub custom_snapshots: HashMap<u64, CustomPanelSnapshot>,
    pub rss: RssHydration,
    pub rss_live_mode: bool,
    pub rss_article_cache: HashMap<String, RssArticleDetail>,
    pub sync: SyncHydration,
    pub notes: NotesHydration,
    pub notes_live_mode: bool,
    /// True once at least one authoritative `apply_notes_hydration` has landed in live mode
    /// (prevents `enter_notes_live_mode`'s initial empty `NotesHydration` from prematurely
    /// declaring unfiltered `NotesList` panels ready before async DB hydration completes).
    pub notes_hydrated: bool,
    pub notes_search_results: HashMap<u64, (NotesScope, String, Vec<String>)>,
    pub notes_search_desired: HashMap<u64, (NotesScope, String, u64)>,
    pub notes_next_seq: u64,
    /// Shared per-note monotonic save sequence counter across all open editors viewing the same note.
    pub notes_save_seqs: HashMap<String, u64>,
    /// Authoritative last-committed DB revision per `note_id` (never overwritten by optimistic typing).
    pub notes_committed_revs: HashMap<String, String>,
    pub notes_in_flight_mutations: std::collections::HashSet<u64>,
    /// True on macOS Desktop; false on Android Galaxy Fold 8 (hides Terminal from Launcher).
    pub terminal_supported: bool,
    /// Optional host home directory injected once at startup for pure `~` path formatting.
    pub home_dir: Option<String>,
    /// Live metadata hydrated from desktop `TerminalHost`, keyed by `session_id`.
    pub terminals: HashMap<String, crate::terminal_model::TerminalRuntimeMeta>,
    pub files: FilesHydration,
}

impl Default for DemoStore {
    fn default() -> Self {
        Self::seeded()
    }
}

impl DemoStore {
    pub fn next_sql_request_id(&mut self) -> u64 {
        self.sql_next_request_id = self.sql_next_request_id.wrapping_add(1).max(1);
        self.sql_next_request_id
    }

    /// Clean empty store for live production startup (fresh start or restored workspace) so zero
    /// demo threads, demo chats, demo notes, or demo files ever flash before live engines hydrate.
    pub fn empty_for_live() -> Self {
        Self {
            threads: Vec::new(),
            mail: MailHydration::default(),
            mail_live_mode: false,
            mail_fts_matches: None,
            calendar: CalendarHydration::default(),
            calendar_fts_matches: None,
            sql_tables: Vec::new(),
            sql_live_mode: false,
            sql_db_total_bytes: None,
            sql_db_freelist_bytes: None,
            sql_dbstat_available: false,
            sql_panel_pages: HashMap::new(),
            sql_panel_desired: HashMap::new(),
            sql_row_details: HashMap::new(),
            sql_row_desired: HashMap::new(),
            sql_next_request_id: 0,
            agent_sessions: Vec::new(),
            agents: AgentHydration::default(),
            agents_live_mode: false,
            custom_panels: CustomPanelsHydration::default(),
            transient_custom_panels: HashMap::new(),
            custom_snapshots: HashMap::new(),
            rss: RssHydration::default(),
            rss_live_mode: false,
            rss_article_cache: HashMap::new(),
            sync: SyncHydration::default(),
            notes: NotesHydration::default(),
            notes_live_mode: false,
            notes_hydrated: false,
            notes_search_results: HashMap::new(),
            notes_search_desired: HashMap::new(),
            notes_next_seq: 0,
            notes_save_seqs: HashMap::new(),
            notes_committed_revs: HashMap::new(),
            notes_in_flight_mutations: std::collections::HashSet::new(),
            terminal_supported: true,
            home_dir: None,
            terminals: HashMap::new(),
            files: FilesHydration::default(),
        }
    }

    pub fn seeded() -> Self {
        let threads = vec![
            MailThreadData {
                id: "thr-101".into(),
                subject: "v2 UI Language & Windows Phone typography".into(),
                from_name: "Elena Rostova".into(),
                from_email: "elena@atelier.studio".into(),
                time: "16:42".into(),
                tag: Some("Design".into()),
                unread: true,
                starred: true,
                archived: false,
                messages: vec![
                    MailMessage {
                        id: "m1".into(),
                        sender: "Elena Rostova".into(),
                        role: "Design Partner".into(),
                        timestamp: "Today, 15:18".into(),
                        body: "Removing actions from inside panels into a shared footer transforms the silhouette. Panels stop feeling like browser windows and start reading like architectural pages.\n\nKeep display headings oversized and light—let type carry hierarchy instead of heavy chrome.".into(),
                    },
                    MailMessage {
                        id: "m2".into(),
                        sender: "You".into(),
                        role: "Author".into(),
                        timestamp: "Today, 16:05".into(),
                        body: "Agreed. And keeping the palette strictly monochrome—reserving color strictly for real signals and destructive actions—makes everything immediately calmer.".into(),
                    },
                    MailMessage {
                        id: "m3".into(),
                        sender: "Elena Rostova".into(),
                        role: "Design Partner".into(),
                        timestamp: "Today, 16:42".into(),
                        body: "And inside the right 1/3 sidebar, children should open right inside the sidebar itself with quiet left/right indicators and a hierarchy switcher.".into(),
                    },
                ],
            },
            MailThreadData {
                id: "thr-102".into(),
                subject: "GPUI 0.2.2 Metal rendering & selectable prose".into(),
                from_name: "Marcus Chen".into(),
                from_email: "mchen@systems.dev".into(),
                time: "14:15".into(),
                tag: Some("Engine".into()),
                unread: true,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m4".into(),
                    sender: "Marcus Chen".into(),
                    role: "Systems Engineer".into(),
                    timestamp: "Today, 14:15".into(),
                    body: "GPUI's TextLayout exposes exact byte-index hit testing across wrapped lines via index_for_position(). Pairing that with StyledText highlights gives native multi-line text selection everywhere by default.".into(),
                }],
            },
            MailThreadData {
                id: "thr-103".into(),
                subject: "Linear Locus hierarchies vs freeform grids".into(),
                from_name: "Soren Lindqvist".into(),
                from_email: "soren@nordic.io".into(),
                time: "11:08".into(),
                tag: Some("Architecture".into()),
                unread: false,
                starred: true,
                archived: false,
                messages: vec![MailMessage {
                    id: "m5".into(),
                    sender: "Soren Lindqvist".into(),
                    role: "Advisor".into(),
                    timestamp: "Today, 11:08".into(),
                    body: "Enforcing at most one parent and one child per panel removes 80% of spatial bookkeeping. Any panel detaches with its child chain into the Locus sidebar or a brand-new Locus.".into(),
                }],
            },
            MailThreadData {
                id: "thr-104".into(),
                subject: "SQLite provenance queries for Panel Context".into(),
                from_name: "Nadia Okafor".into(),
                from_email: "nadia@localfirst.org".into(),
                time: "Yesterday".into(),
                tag: Some("Data".into()),
                unread: false,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m6".into(),
                    sender: "Nadia Okafor".into(),
                    role: "Database Lead".into(),
                    timestamp: "Yesterday, 19:30".into(),
                    body: "Every panel declares the SQL queries populating its rows. Cmd+I copies identity, parent/child graph, SQL queries, and available actions as Markdown.".into(),
                }],
            },
            MailThreadData {
                id: "thr-105".into(),
                subject: "Zoom-out overview ergonomics on desktop & touch".into(),
                from_name: "Hanna Berg".into(),
                from_email: "hanna@mobilecraft.co".into(),
                time: "Mon".into(),
                tag: Some("Design".into()),
                unread: true,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m7".into(),
                    sender: "Hanna Berg".into(),
                    role: "Mobile UX".into(),
                    timestamp: "Monday, 09:20".into(),
                    body: "Smooth camera zoom-out keeps spatial continuity instead of breaking context with a modal popup. Dragging a panel carries its child chain cleanly onto any Locus stage or sidebar.".into(),
                }],
            },
        ];

        let sql_tables = vec![
            SqlTableData {
                name: "mail_threads".into(),
                app_id: "mail".into(),
                app_name: "Mail".into(),
                app_overview: "Multi-account email client with local SQLite cache.".into(),
                row_count: 5,
                size_label: "mail".into(),
                table_bytes: Some(24 * 1024),
                index_bytes: Some(8 * 1024),
                payload_bytes: Some(11 * 1024),
                page_count: Some(8),
                has_rowid: true,
                summary: "Normalized email threads synced across local devices.".into(),
                description: "One row per email conversation synced locally for instant filtering and preview.".into(),
                read_notes: "Order by `updated_at DESC` for recent conversations.".into(),
                write_policy: "Read-only via SQL; use Mail actions to archive or update unread flags.".into(),
                schema_sql: "CREATE TABLE mail_threads (\n    id TEXT PRIMARY KEY,\n    sender TEXT NOT NULL,\n    subject TEXT NOT NULL,\n    status TEXT NOT NULL,\n    time TEXT NOT NULL\n);".into(),
                column_docs: vec![
                    SqlColumnInfo {
                        name: "id".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        pk_ordinal: 1,
                        primary_key: true,
                        description: "Primary key for the email thread.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "sender".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Correspondent display name.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "subject".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Canonical conversation subject line.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "status".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Read/unread and star status indicators.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "time".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Human-readable timestamp of the latest message.".into(),
                        ..Default::default()
                    },
                ],
                indexes: vec![SqlIndexInfo {
                    name: "idx_mail_threads_status".into(),
                    sql: "CREATE INDEX idx_mail_threads_status ON mail_threads(status);".into(),
                    unique: false,
                    partial: false,
                    origin: "c".into(),
                    columns: vec!["status".into()],
                    size_bytes: Some(8 * 1024),
                }],
                columns: vec!["id".into(), "sender".into(), "subject".into(), "status".into(), "time".into()],
                rows: vec![
                    vec!["thr-101".into(), "Elena Rostova".into(), "v2 UI Language & Windows Phone typography".into(), "unread · ★".into(), "16:42".into()],
                    vec!["thr-102".into(), "Marcus Chen".into(), "GPUI 0.2.2 Metal rendering & selectable prose".into(), "unread".into(), "14:15".into()],
                    vec!["thr-103".into(), "Soren Lindqvist".into(), "Linear Locus hierarchies vs freeform grids".into(), "read · ★".into(), "11:08".into()],
                    vec!["thr-104".into(), "Nadia Okafor".into(), "SQLite provenance queries for Panel Context".into(), "read".into(), "Yesterday".into()],
                    vec!["thr-105".into(), "Hanna Berg".into(), "Zoom-out overview ergonomics on desktop & touch".into(), "unread".into(), "Mon".into()],
                ],
                row_locators: ["thr-101", "thr-102", "thr-103", "thr-104", "thr-105"]
                    .into_iter()
                    .map(|id| SqlRowLocator::Pk(vec![("id".into(), SqlScalar::Text(id.into()))]))
                    .collect(),
                page_size: 100,
                live_sql: "SELECT \"id\", \"sender\", \"subject\", \"status\", \"time\" FROM \"mail_threads\" LIMIT 100 OFFSET 0;".into(),
                row_pk_values: vec![
                    Some("thr-101".into()),
                    Some("thr-102".into()),
                    Some("thr-103".into()),
                    Some("thr-104".into()),
                    Some("thr-105".into()),
                ],
                ..Default::default()
            },
            SqlTableData {
                name: "loci_state".into(),
                app_id: "shell".into(),
                app_name: "Superapp Shell".into(),
                app_overview: "Workspace primitives: Loci, Sidebar hierarchies, and Panel Context.".into(),
                row_count: 3,
                size_label: "shell".into(),
                table_bytes: Some(12 * 1024),
                index_bytes: Some(0),
                payload_bytes: Some(3 * 1024),
                page_count: Some(3),
                has_rowid: true,
                summary: "Persistent Locus main chain and sidebar hierarchies.".into(),
                description: "Tracks each open Locus's main panel chain, sidebar state, and focus region.".into(),
                read_notes: "Inspect active workspace layout across Loci.".into(),
                write_policy: "Managed by ShellState navigation commands.".into(),
                schema_sql: "CREATE TABLE loci_state (\n    locus TEXT PRIMARY KEY,\n    root TEXT NOT NULL,\n    sidebar TEXT NOT NULL,\n    focus TEXT NOT NULL,\n    layout TEXT NOT NULL\n);".into(),
                column_docs: vec![
                    SqlColumnInfo {
                        name: "locus".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        pk_ordinal: 1,
                        primary_key: true,
                        description: "1-based Locus identifier.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "root".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Root panel title of this Locus's Main hierarchy.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "sidebar".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Count of sidebar hierarchies attached to this Locus.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "focus".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Currently focused zone ('main' or 'sidebar').".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "layout".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Panel max-width unit chain in 12-unit space.".into(),
                        ..Default::default()
                    },
                ],
                columns: vec!["locus".into(), "root".into(), "sidebar".into(), "focus".into(), "layout".into()],
                rows: vec![
                    vec!["#1".into(), "inbox".into(), "2 chains".into(), "main".into(), "5u + 6u".into()],
                    vec!["#2".into(), "tables".into(), "1 chain".into(), "main".into(), "4u + 7u + 5u".into()],
                    vec!["#3".into(), "effects".into(), "1 chain".into(), "main".into(), "5u + 5u".into()],
                ],
                row_locators: ["#1", "#2", "#3"]
                    .into_iter()
                    .map(|id| SqlRowLocator::Pk(vec![("locus".into(), SqlScalar::Text(id.into()))]))
                    .collect(),
                page_size: 100,
                live_sql: "SELECT \"locus\", \"root\", \"sidebar\", \"focus\", \"layout\" FROM \"loci_state\" LIMIT 100 OFFSET 0;".into(),
                row_pk_values: vec![Some("#1".into()), Some("#2".into()), Some("#3".into())],
                ..Default::default()
            },
            SqlTableData {
                name: "effects_log".into(),
                app_id: "shell".into(),
                app_name: "Superapp Shell".into(),
                app_overview: "Workspace primitives: Loci, Sidebar hierarchies, and Panel Context.".into(),
                row_count: 3,
                size_label: "shell".into(),
                table_bytes: Some(16 * 1024),
                index_bytes: Some(4 * 1024),
                payload_bytes: Some(4 * 1024),
                page_count: Some(5),
                has_rowid: true,
                summary: "Isolated side-effect stream emitted by pure core transitions.".into(),
                description: "Auditable log of OS/network side effects emitted by pure Rust core transitions.".into(),
                read_notes: "Filter by `status` or `kind` to diagnose failed side effects.".into(),
                write_policy: "Appended automatically by ShellState effect emissions.".into(),
                schema_sql: "CREATE TABLE effects_log (\n    seq TEXT PRIMARY KEY,\n    kind TEXT NOT NULL,\n    target TEXT NOT NULL,\n    mode TEXT NOT NULL,\n    status TEXT NOT NULL\n);".into(),
                column_docs: vec![
                    SqlColumnInfo {
                        name: "seq".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        pk_ordinal: 1,
                        primary_key: true,
                        description: "Monotonic effect sequence number.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "kind".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Canonical effect type code.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "target".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Target resource affected by the operation.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "mode".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Isolation execution mode.".into(),
                        ..Default::default()
                    },
                    SqlColumnInfo {
                        name: "status".into(),
                        sql_type: "TEXT".into(),
                        notnull_raw: true,
                        nullable: false,
                        description: "Delivery status ('verified', 'applied', 'failed').".into(),
                        ..Default::default()
                    },
                ],
                columns: vec!["seq".into(), "kind".into(), "target".into(), "mode".into(), "status".into()],
                rows: vec![
                    vec!["#01".into(), "CopyToClipboard".into(), "Panel Context Markdown".into(), "isolated".into(), "verified".into()],
                    vec!["#02".into(), "MailSync".into(), "accounts".into(), "isolated".into(), "verified".into()],
                    vec!["#03".into(), "ArchiveThreads".into(), "batch(2)".into(), "isolated".into(), "verified".into()],
                ],
                row_locators: ["#01", "#02", "#03"]
                    .into_iter()
                    .map(|id| SqlRowLocator::Pk(vec![("seq".into(), SqlScalar::Text(id.into()))]))
                    .collect(),
                page_size: 100,
                live_sql: "SELECT \"seq\", \"kind\", \"target\", \"mode\", \"status\" FROM \"effects_log\" LIMIT 100 OFFSET 0;".into(),
                row_pk_values: vec![Some("#01".into()), Some("#02".into()), Some("#03".into())],
                ..Default::default()
            },
        ];

        let agent_sessions = vec![
            AgentSessionData {
                id: "ag-layout".into(),
                title: "Layout Engine Audit".into(),
                model: "Claude".into(),
                status: "Ready".into(),
                summary: "Verified 12-unit bounds, right 1/3 live sidebar, and non-snapping horizontal scroll.".into(),
                attached_context: "mail.inbox(primary) -> mail.thread(thr-101) [preview]".into(),
                turns: vec![
                    FeedEntry::plain(
                        "at1",
                        "You",
                        Some("Context: mail.inbox(primary)".into()),
                        "16:20",
                        "Verify that manual horizontal scrolling pans freely across a 3-panel chain while focus hops restore full focus + preview visibility.",
                        false,
                    ),
                    FeedEntry::plain(
                        "at2",
                        "Shell Auditor",
                        Some("Headless verifier".into()),
                        "16:21",
                        "Confirmed: manual scroll passes ensure_focus_visible=false and persists camera_x across frames; navigation commands pass ensure_focus_visible=true and keep focused + preview 100% on screen.",
                        true,
                    ),
                ],
            },
            AgentSessionData {
                id: "ag-triage".into(),
                title: "Inbox Briefing".into(),
                model: "Gemini".into(),
                status: "Idle".into(),
                summary: "Synthesizes unread threads into a compact digest.".into(),
                attached_context: "mail.thread(thr-101), mail.thread(thr-102)".into(),
                turns: vec![FeedEntry::plain(
                    "at3",
                    "Assistant",
                    Some("3 unread scanned".into()),
                    "16:45",
                    "Key items:\n1. True monochrome palette with zero redundant chrome.\n2. Live in-place sidebar navigation with left/right indicators.\n3. Smooth zoom-out overview replacing modal dialogs.",
                    true,
                )],
            },
        ];

        let seed_note = |id: &str, body: &str, updated_ms: i64, time_label: &str| -> NoteRecord {
            NoteRecord {
                id: id.into(),
                title: derive_note_title(body),
                body: body.into(),
                excerpt: derive_note_excerpt(body),
                revision: compute_note_revision(id, body),
                created_ms: updated_ms,
                updated_ms,
                trashed_ms: None,
                deleted_ms: None,
                time_label: time_label.into(),
            }
        };
        let n1 = seed_note(
            "note-demo-1",
            "# Superapp v2 Notes\n\nPlain **Markdown** source with *live styling*, `inline code`, and automatic E2EE sync.\n\n- Press `V` or `⌘E` for rendered Read mode\n- Everything saves automatically",
            1_764_888_000_000,
            "Just now",
        );
        let n2 = seed_note(
            "note-demo-2",
            "# Weekly Checklist\n\n- Review cross-model feedback\n- Test Galaxy Fold 8 Cover and Inner postures\n- Verify offline `--locked` builds",
            1_764_884_000_000,
            "1h",
        );
        let mut loaded_notes = HashMap::new();
        loaded_notes.insert(n1.id.clone(), n1.clone());
        loaded_notes.insert(n2.id.clone(), n2.clone());
        let notes = NotesHydration {
            active_notes: vec![n1.summary(), n2.summary()],
            trashed_notes: Vec::new(),
            loaded_notes,
        };
        let (rss, rss_article_cache) = super::rss::seeded_demo_rss();

        Self {
            threads,
            mail: MailHydration::default(),
            mail_live_mode: false,
            mail_fts_matches: None,
            calendar: demo_calendar_hydration(),
            calendar_fts_matches: None,
            sql_tables,
            sql_live_mode: false,
            sql_db_total_bytes: Some(64 * 1024),
            sql_db_freelist_bytes: Some(0),
            sql_dbstat_available: true,
            sql_panel_pages: HashMap::new(),
            sql_panel_desired: HashMap::new(),
            sql_row_details: HashMap::new(),
            sql_row_desired: HashMap::new(),
            sql_next_request_id: 0,
            agent_sessions,
            agents: AgentHydration::default(),
            agents_live_mode: false,
            custom_panels: CustomPanelsHydration::default(),
            transient_custom_panels: HashMap::new(),
            custom_snapshots: HashMap::new(),
            rss,
            rss_live_mode: false,
            rss_article_cache,
            sync: SyncHydration::default(),
            notes,
            notes_live_mode: false,
            notes_hydrated: true,
            notes_search_results: HashMap::new(),
            notes_search_desired: HashMap::new(),
            notes_next_seq: 0,
            notes_save_seqs: HashMap::new(),
            notes_committed_revs: HashMap::new(),
            notes_in_flight_mutations: std::collections::HashSet::new(),
            terminal_supported: true,
            home_dir: None,
            terminals: HashMap::new(),
            files: seeded_demo_files(),
        }
    }
}

fn seeded_demo_files() -> FilesHydration {
    let mut files = FilesHydration::default();
    let (d_recent, ymd_recent) = format_unix_date_utc(1_796_342_400);
    let (d_older, ymd_older) = format_unix_date_utc(1_793_836_800);
    let entry = |name: &str, path: &str, is_dir: bool, size: u64, secs: i64, lbl: &str, ymd: i32| {
        FileEntry {
            name: name.into(),
            path: path.into(),
            is_dir,
            is_symlink: false,
            symlink_target: None,
            broken_symlink: false,
            size_bytes: size,
            modified_secs: secs,
            modified_label: lbl.into(),
            modified_ymd: ymd,
            kind: FileKind::from_name(name, is_dir),
            hidden: name.starts_with('.'),
            read_only: false,
        }
    };
    let home_entries = vec![
        entry("Documents", "~/Documents", true, 0, 1_796_342_400, &d_recent, ymd_recent),
        entry("Downloads", "~/Downloads", true, 0, 1_796_342_400, &d_recent, ymd_recent),
        entry(".env", "~/.env", false, 34, 1_793_836_800, &d_older, ymd_older),
        entry("README.md", "~/README.md", false, 180, 1_796_342_400, &d_recent, ymd_recent),
        entry("notes.txt", "~/notes.txt", false, 96, 1_793_836_800, &d_older, ymd_older),
    ];
    let dl_entries = vec![
        entry("report.pdf", "~/Downloads/report.pdf", false, 2_450_000, 1_796_342_400, &d_recent, ymd_recent),
        entry("diagram.png", "~/Downloads/diagram.png", false, 184_000, 1_793_836_800, &d_older, ymd_older),
    ];
    files.dirs.insert(
        "~".into(),
        FilesDirListing {
            dir_path: "~".into(),
            real_path: "/Users/demo".into(),
            entries: home_entries.clone(),
            loading: false,
            error: None,
            storage_permission_required: false,
            revision: 1,
        },
    );
    files.dirs.insert(
        "~/Downloads".into(),
        FilesDirListing {
            dir_path: "~/Downloads".into(),
            real_path: "/Users/demo/Downloads".into(),
            entries: dl_entries,
            loading: false,
            error: None,
            storage_permission_required: false,
            revision: 1,
        },
    );
    files.dirs.insert(
        "~/Documents".into(),
        FilesDirListing {
            dir_path: "~/Documents".into(),
            real_path: "/Users/demo/Documents".into(),
            entries: Vec::new(),
            loading: false,
            error: None,
            storage_permission_required: false,
            revision: 1,
        },
    );
    let md_src = "# Superapp Files\n\nKeyboard-first file browser and **universal viewer**.\n\n- Press `V` to toggle raw Markdown\n";
    files.cards.insert(
        "~/README.md".into(),
        FileCardData {
            display_path: "~/README.md".into(),
            real_path: "/Users/demo/README.md".into(),
            entry: home_entries.iter().find(|e| e.name == "README.md").cloned(),
            mime_type: "text/markdown".into(),
            is_markdown: true,
            markdown_rich: Some(parse_markdown_to_rich_doc(md_src)),
            viewer: FileViewerContent::Text {
                content: md_src.into(),
                monospace: false,
                truncated_at: None,
                total_bytes: md_src.len() as u64,
            },
            revision: 1,
            fingerprint: None,
        },
    );
    files.cards.insert(
        "~/notes.txt".into(),
        FileCardData {
            display_path: "~/notes.txt".into(),
            real_path: "/Users/demo/notes.txt".into(),
            entry: home_entries.iter().find(|e| e.name == "notes.txt").cloned(),
            mime_type: "text/plain".into(),
            is_markdown: false,
            markdown_rich: None,
            viewer: FileViewerContent::Text {
                content: "Quarterly review checklist:\n1. Ship Files browser\n2. Verify 120 FPS Overview\n".into(),
                monospace: false,
                truncated_at: None,
                total_bytes: 77,
            },
            revision: 1,
            fingerprint: None,
        },
    );
    files
}
