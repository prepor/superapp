//! Pure platform- and UI-agnostic domain models for Agent-Authored Custom Panels:
//! - Panel definitions, capabilities (`sql_read`, `kv`, `actions`, `net`, `exec`), revisions
//! - Two-tier portable UI IR: Tier-1 native Superapp Bricks + Tier-2 curated monochrome primitives
//! - Immutable `CustomPanelSnapshot` emitted by the embedded QuickJS-NG runtime (replayed at
//!   60/120 FPS with zero per-frame JS execution on both macOS GPUI and Android Fold 8 Compose).

use std::collections::HashMap;

use crate::listview::FilterTagDef;
use crate::panel::SqlQuery;
use crate::ui::{FeedEntry, InlineStat, MetaEntry, NavTarget, RichDoc, TextRunBlock, Tone};

/// Explicit capability declared by a custom panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomPanelCapability {
    /// Read-only `sql.query` / `sql.schema` over unified `superapp.db`.
    SqlRead,
    /// Scoped read/write to `custom_panel_kv` for this panel's own `slug`.
    Kv,
    /// Invoke registered `AppRegistry` actions (`AskApproval` actions still require approval).
    Actions,
    /// Async outbound HTTP via `fetch(url, opts)` (both macOS and Android Fold 8).
    Net,
    /// Local argv subprocess execution via `exec(program, args, opts)` (macOS desktop only).
    Exec,
    /// Invoke Anthropic Claude AI (`ai.ask`) with pure inference or read-only agent tools.
    Ai,
    /// Invoke Anthropic Claude AI (`ai.ask`) with full agent tools (subject to approval gates).
    AiActions,
}

impl CustomPanelCapability {
    pub const DEFAULT_SET: &'static [CustomPanelCapability] = &[
        CustomPanelCapability::SqlRead,
        CustomPanelCapability::Kv,
        CustomPanelCapability::Actions,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SqlRead => "sql_read",
            Self::Kv => "kv",
            Self::Actions => "actions",
            Self::Net => "net",
            Self::Exec => "exec",
            Self::Ai => "ai",
            Self::AiActions => "ai_actions",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sql_read" | "sql" => Some(Self::SqlRead),
            "kv" => Some(Self::Kv),
            "actions" => Some(Self::Actions),
            "net" | "fetch" => Some(Self::Net),
            "exec" | "shell" => Some(Self::Exec),
            "ai" => Some(Self::Ai),
            "ai_actions" => Some(Self::AiActions),
            _ => None,
        }
    }

    /// Capabilities that allow network egress, host command execution, or paid/agentic AI calls
    /// ALWAYS trigger the inline Allow / Refuse approval card when created, updated, or restored.
    pub fn requires_approval(self) -> bool {
        matches!(self, Self::Net | Self::Exec | Self::Ai | Self::AiActions)
    }

    pub fn is_desktop_only(self) -> bool {
        matches!(self, Self::Exec)
    }
}

/// Validates a custom panel slug (`^[a-z0-9][a-z0-9_-]{0,47}$`).
pub fn validate_custom_panel_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 48 {
        return Err("slug must be 1..=48 characters".into());
    }
    let bytes = slug.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err("slug must start with a lowercase letter or digit".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err("slug may contain only lowercase ASCII letters, digits, '_' and '-'".into());
    }
    if matches!(slug, "panels" | "panel_detail" | "transient") {
        return Err(format!("slug '{slug}' is reserved for built-in Custom Panels views"));
    }
    Ok(())
}

/// Prefix for in-memory ephemeral (transient) custom panels that are NOT persisted to `superapp.db`.
pub const TRANSIENT_CUSTOM_PANEL_PREFIX: &str = "custom.transient.";

/// Returns `true` when `kind` refers to an ephemeral in-memory transient custom panel
/// (`custom.transient.<slug>`).
pub fn is_transient_custom_panel_kind(kind: &str) -> bool {
    transient_custom_panel_slug_from_kind(kind).is_some()
}

/// Extracts `<slug>` from a transient custom panel kind `custom.transient.<slug>`.
pub fn transient_custom_panel_slug_from_kind(kind: &str) -> Option<&str> {
    let rest = kind.strip_prefix(TRANSIENT_CUSTOM_PANEL_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    Some(rest)
}

/// Canonical panel kind string (`custom.transient.<slug>`) for a transient custom panel.
pub fn transient_custom_panel_kind(slug: &str) -> String {
    format!("{TRANSIENT_CUSTOM_PANEL_PREFIX}{slug}")
}

/// Extracts `<slug>` from canonical persistent custom panel kind `custom.<slug>` (excluding
/// reserved built-in manager kinds `custom.panels`, `custom.panel_detail`, and `custom.transient.*`).
pub fn custom_panel_slug_from_kind(kind: &str) -> Option<&str> {
    if kind.starts_with(TRANSIENT_CUSTOM_PANEL_PREFIX) {
        return None;
    }
    let rest = kind.strip_prefix("custom.")?;
    if rest.is_empty() || matches!(rest, "panels" | "panel_detail" | "transient") {
        return None;
    }
    Some(rest)
}

/// Canonical panel kind string (`custom.<slug>`) for a custom panel.
pub fn custom_panel_kind(slug: &str) -> String {
    format!("custom.{slug}")
}

/// Returns true if any capability in the slice requires explicit user approval (`net` or `exec`).
pub fn capabilities_require_approval(caps: &[CustomPanelCapability]) -> bool {
    caps.iter().any(|c| c.requires_approval())
}

/// Summary row for one custom panel stored in `superapp.db`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelSummary {
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub kind_label: String,
    pub default_width: u8,
    pub launcher_visible: bool,
    pub capabilities: Vec<CustomPanelCapability>,
    pub version: i64,
    pub enabled: bool,
    pub last_error: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// Immutable historical revision of a custom panel (`custom_panel_revisions`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelRevision {
    pub id: i64,
    pub slug: String,
    pub version: i64,
    pub title: String,
    pub capabilities: Vec<CustomPanelCapability>,
    pub code_js: String,
    pub note: String,
    pub created_ms: i64,
}

/// Full hydrated detail for one custom panel (inspected in `custom.panel_detail`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelDetail {
    pub summary: CustomPanelSummary,
    pub code_js: String,
    pub revisions: Vec<CustomPanelRevision>,
}

/// Current host viewport context exposed to custom panel JS via `viewport()`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomViewport {
    /// `"macos"` or `"android"`
    pub platform: String,
    /// `"desktop"`, `"fold_cover"`, or `"fold_inner"`
    pub posture: String,
    /// Allocated panel width in 12-unit space (`4..=12`).
    pub width_units: u8,
    /// True when rendered in a narrow `4u` slot (Fold Cover, Fold Inner half, or right Sidebar).
    pub compact: bool,
}

impl Default for CustomViewport {
    fn default() -> Self {
        Self {
            platform: "macos".into(),
            posture: "desktop".into(),
            width_units: 6,
            compact: false,
        }
    }
}

/// Lightweight in-memory metadata for an ephemeral transient custom panel (never persisted to SQLite).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransientCustomPanelMeta {
    pub slug: String,
    pub title: String,
    pub kind_label: String,
    pub default_width: u8,
    pub capabilities: Vec<CustomPanelCapability>,
}

/// Full in-memory specification for an ephemeral transient custom panel registered in `CustomPanelEngine`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransientCustomPanelSpec {
    pub slug: String,
    pub title: String,
    pub kind_label: String,
    pub default_width: u8,
    pub capabilities: Vec<CustomPanelCapability>,
    pub code_js: String,
}

impl TransientCustomPanelSpec {
    pub fn to_meta(&self) -> TransientCustomPanelMeta {
        TransientCustomPanelMeta {
            slug: self.slug.clone(),
            title: self.title.clone(),
            kind_label: self.kind_label.clone(),
            default_width: self.default_width,
            capabilities: self.capabilities.clone(),
        }
    }
}

/// Mount descriptor synchronized from `ShellState` -> `CustomPanelEngine`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelMountSpec {
    pub panel_id: u64,
    pub slug: String,
    pub transient: bool,
    pub arg: String,
    pub viewport: CustomViewport,
}

// =============================================================================
// Panel-Initiated AI Request / Outcome Models (shared across core, custom-panels, agents, hosts)
// =============================================================================

/// Tool access level requested by a custom panel's `ai.ask(...)` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomPanelAiToolMode {
    /// Pure LLM inference — zero tools exposed to the model.
    None,
    /// Read-only workspace tools only (still honoring `AskApproval` on sensitive `files.read`/`files.list`).
    ReadOnly,
    /// Full agent tools (excluding blocked recursive `custom_panels.*` mutations; non-user-gesture
    /// calls automatically elevate all mutating tools to `AskApproval`).
    Full,
}

/// Expected output format for a custom panel's `ai.ask(...)` call.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum CustomPanelAiFormat {
    /// Human-readable text / Markdown.
    Text,
    /// Structured JSON validated against `schema_json`.
    Json {
        #[cfg_attr(feature = "serde", serde(default))]
        name: Option<String>,
        schema_json: String,
    },
}

/// Validated `ai.ask(...)` request emitted by a custom panel instance.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelAiRequest {
    pub prompt: String,
    /// Optional untrusted data block passed separately (panel links inside `content` are never expanded).
    pub content: Option<String>,
    /// Optional supplemental task instruction appended to the system prompt.
    pub system: Option<String>,
    pub format: CustomPanelAiFormat,
    pub tools: CustomPanelAiToolMode,
    /// Optional model shorthand (`"haiku" | "sonnet" | "opus"`) or full Anthropic model ID.
    pub model: Option<String>,
    /// Maximum agent tool rounds (`1..=15`).
    pub max_rounds: u8,
}

/// Token usage stats returned from a panel-initiated AI run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelAiUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
}

/// Terminal outcome delivered back to `CustomPanelEngine` when a panel AI run completes or fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelAiOutcome {
    pub ok: bool,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub text: String,
    /// Canonical JSON string parsed into `result.data` on the JS side when `format` is `Json`.
    pub data_json: Option<String>,
    pub model: String,
    pub chat_id: String,
    pub run_id: String,
    pub run_link: String,
    pub tool_calls: usize,
    pub usage: CustomPanelAiUsage,
}

impl CustomPanelAiOutcome {
    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error_code: Some(code.into()),
            error_message: Some(message.into()),
            text: String::new(),
            data_json: None,
            model: String::new(),
            chat_id: String::new(),
            run_id: String::new(),
            run_link: String::new(),
            tool_calls: 0,
            usage: CustomPanelAiUsage::default(),
        }
    }
}

// =============================================================================
// Tier-2 Curated Monochrome Primitives (`Brick::Custom(CustomUiNode)`)
// =============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomSurface {
    #[default]
    Transparent,
    Surface,
    Inset,
    Cursor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomInk {
    #[default]
    Default,
    Secondary,
    Muted,
    Inverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomFontSize {
    Xs,
    Sm,
    #[default]
    Md,
    Lg,
    Xl,
    Display,
}

impl CustomFontSize {
    pub fn px(self) -> f32 {
        match self {
            Self::Xs => 11.0,
            Self::Sm => 12.0,
            Self::Md => 14.0,
            Self::Lg => 18.0,
            Self::Xl => 22.0,
            Self::Display => 28.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomFontWeight {
    Light,
    #[default]
    Regular,
    Medium,
    Semibold,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomAlign {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CustomJustify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

/// Curated cross-platform monochrome style tokens shared identically by GPUI and Jetpack Compose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomStyle {
    #[cfg_attr(feature = "serde", serde(default))]
    pub surface: CustomSurface,
    #[cfg_attr(feature = "serde", serde(default))]
    pub ink: CustomInk,
    #[cfg_attr(feature = "serde", serde(default = "default_neutral_tone"))]
    pub tone: Tone,
    #[cfg_attr(feature = "serde", serde(default))]
    pub font_size: CustomFontSize,
    #[cfg_attr(feature = "serde", serde(default))]
    pub font_weight: CustomFontWeight,
    #[cfg_attr(feature = "serde", serde(default))]
    pub mono: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub truncate: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub gap_px: u8,
    #[cfg_attr(feature = "serde", serde(default))]
    pub pad_x_px: u8,
    #[cfg_attr(feature = "serde", serde(default))]
    pub pad_y_px: u8,
    #[cfg_attr(feature = "serde", serde(default))]
    pub border: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub radius_px: u8,
    #[cfg_attr(feature = "serde", serde(default))]
    pub flex_weight: Option<u8>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub fill_width: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub align: CustomAlign,
    #[cfg_attr(feature = "serde", serde(default))]
    pub justify: CustomJustify,
}

#[cfg(feature = "serde")]
fn default_neutral_tone() -> Tone {
    Tone::Neutral
}

impl CustomStyle {
    /// Clamps spacing to the curated Superapp token ladder (`0, 2, 4, 6, 8, 12, 16, 20, 24`).
    pub fn clamp_space(px: u16) -> u8 {
        match px {
            0 => 0,
            1..=2 => 2,
            3..=4 => 4,
            5..=6 => 6,
            7..=10 => 8,
            11..=14 => 12,
            15..=18 => 16,
            19..=22 => 20,
            _ => 24,
        }
    }

    /// Clamps corner radii to crisp monochrome values (`0, 2, 4, 6`).
    pub fn clamp_radius(px: u16) -> u8 {
        match px {
            0 => 0,
            1..=2 => 2,
            3..=4 => 4,
            _ => 6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomBarItem {
    pub label: String,
    pub value: i64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub detail: Option<String>,
    #[cfg_attr(feature = "serde", serde(default = "default_neutral_tone"))]
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomTabItem {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CustomNodeKind {
    // Layout
    Column,
    Row,
    Wrap,
    Card {
        on_click: Option<u64>,
    },
    Scroll {
        max_height_px: Option<u16>,
    },
    Divider,
    Spacer {
        size_px: u16,
    },
    // Display
    Text {
        text: String,
        selectable: bool,
    },
    Metric {
        label: String,
        value: String,
        detail: Option<String>,
        tone: Tone,
    },
    Badge {
        label: String,
        tone: Tone,
    },
    Progress {
        /// `0..=1000` representing `0.0%..=100.0%`.
        value_permille: u16,
        label: Option<String>,
        tone: Tone,
    },
    BarChart {
        items: Vec<CustomBarItem>,
        max_value: Option<i64>,
    },
    Sparkline {
        values: Vec<i64>,
        label: Option<String>,
        tone: Tone,
    },
    Spinner {
        label: Option<String>,
    },
    // Interactive Controls
    Button {
        label: String,
        tone: Tone,
        disabled: bool,
        on_click: u64,
    },
    Toggle {
        label: String,
        checked: bool,
        disabled: bool,
        on_change: u64,
    },
    Tabs {
        items: Vec<CustomTabItem>,
        active_id: String,
        on_select: u64,
    },
    Input {
        input_id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        on_change: Option<u64>,
        on_submit: Option<u64>,
    },
}

/// One node in a curated Tier-2 cross-platform UI tree (`Brick::Custom`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomUiNode {
    pub id: Option<String>,
    pub kind: CustomNodeKind,
    pub style: CustomStyle,
    pub children: Vec<CustomUiNode>,
}

impl CustomUiNode {
    pub fn leaf(kind: CustomNodeKind) -> Self {
        Self {
            id: None,
            kind,
            style: CustomStyle::default(),
            children: Vec::new(),
        }
    }

    pub fn container(kind: CustomNodeKind, style: CustomStyle, children: Vec<Self>) -> Self {
        Self {
            id: None,
            kind,
            style,
            children,
        }
    }

    /// Counts total nodes in this subtree (used for snapshot size guards).
    pub fn node_count(&self) -> usize {
        1 + self.children.iter().map(Self::node_count).sum::<usize>()
    }

    /// Computes maximum nesting depth of this subtree.
    pub fn max_depth(&self) -> usize {
        1 + self.children.iter().map(Self::max_depth).max().unwrap_or(0)
    }
}

// =============================================================================
// Snapshot Bricks & Full CustomPanelSnapshot
// =============================================================================

/// Row emitted by JS `listView(...)`, projected natively through `superapp-core`'s `ListState`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomListRowDef {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge: Option<(String, Tone)>,
    pub unread: bool,
    pub starred: bool,
    pub checked: Option<bool>,
    pub cells: Vec<String>,
    pub bool_tags: Vec<String>,
    pub field_tags: HashMap<String, Vec<String>>,
    pub search_blob: String,
    pub target: Option<NavTarget>,
}

/// Tier-1 `ListView` emitted by JS, backed by real Rust `ListState` inside `PanelState::CustomPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomListDef {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
    pub tags: Vec<FilterTagDef>,
    pub rows: Vec<CustomListRowDef>,
    pub on_open: Option<u64>,
    pub on_select: Option<u64>,
}

/// Brick returned by a custom panel's `render(cx)` snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CustomPanelBrick {
    Header {
        title: String,
        stats: Vec<InlineStat>,
    },
    ListView(CustomListDef),
    Meta(Vec<MetaEntry>),
    Text(Vec<TextRunBlock>),
    RichDocument(RichDoc),
    Feed(Vec<FeedEntry>),
    Custom(CustomUiNode),
}

/// Bottom Action Bar action registered by a custom panel's `actions(cx)`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelActionDef {
    pub id: String,
    pub label: String,
    pub shortcut: Option<String>,
    pub tone: Tone,
    pub enabled: bool,
    pub description: String,
    pub callback_id: u64,
}

/// Frozen, pure-data snapshot of one mounted custom panel instance.
///
/// Built by `CustomPanelEngine` on its background QuickJS worker thread and cached in `ShellState`
/// so every GPUI Metal frame and Android Compose recomposition replays it with ZERO JS cost.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelSnapshot {
    pub panel_id: u64,
    pub slug: String,
    pub arg: String,
    pub generation: u64,
    pub version: i64,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub bricks: Vec<CustomPanelBrick>,
    pub actions: Vec<CustomPanelActionDef>,
    pub sql_queries: Vec<SqlQuery>,
    /// Non-empty when initial load failed or a hot-reload failed while keeping the last good snapshot.
    pub error: Option<String>,
}

/// Authoritative catalog hydration pushed from `CustomPanelEngine` -> `ShellState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CustomPanelsHydration {
    pub panels: Vec<CustomPanelSummary>,
    pub details: Vec<CustomPanelDetail>,
}
