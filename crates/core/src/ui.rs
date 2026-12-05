//! Minimal Universal Semantic UI Language for Superapp v2 — Composable UI Bricks.
//!
//! Applications compose a small, semantic set of reusable bricks (extensible
//! whenever a genuine general-purpose need arises). Current core bricks:
//! 1. `Header`       — Windows Phone light display heading + optional inline stats
//! 2. `ListView`     — The universal collection brick (lists, tables, checklists, search, marks, preview)
//! 3. `Meta`         — Structured key/value attributes with optional navigable child links
//! 4. `Text`         — Unified selectable text brick (prose, subheadings, quotes, code/SQL, callouts)
//! 5. `Feed`         — Chronological attributed entries (messages, transcripts, activity)
//! 6. `Editor`       — Live editable surface backed by panel-local Cmd+Z / Cmd+Shift+Z undo
//! 7. `RichDocument` — Native structured document (Reader / Original rich HTML, Markdown, RSS)
//! 8. `Form`         — Structured editable fields (select pickers, text lines, attachments)

use crate::agent_model::{
    AgentCallStatus, AgentStreamTail, ContextPillRef, FrozenContextPill, PanelPickerOption,
};
use crate::calendar_model::{MonthGridModel, TimeGridModel, TimeTracksModel};
use crate::custom_panel_model::CustomUiNode;
use crate::files_model::{FileViewerModel, PathBarModel};
use crate::listview::ListViewModel;
use crate::notes_model::{EditorPresentation, EditorSyntax, SourceStyleSpan};
use crate::registry::ActionGate;
use crate::terminal_model::TerminalBrickModel;

/// Semantic priority tone. True monochrome is used everywhere by default;
/// `Alert` and `Signal` are reserved strictly for genuinely important markers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Tone {
    /// Pure neutral monochrome (default for 95%+ of the UI).
    #[default]
    Neutral,
    /// Emphasized monochrome ink (stronger contrast, still monochrome).
    Strong,
    /// Subtle signal accent (reserved ONLY for unread / live-attention dot).
    Signal,
    /// Surgical Vermilion accent (reserved ONLY for errors, destructive verbs, urgent alerts).
    Alert,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NavTarget {
    pub kind: String,
    pub arg: String,
    pub label: String,
}

impl NavTarget {
    pub fn new(kind: impl Into<String>, arg: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            arg: arg.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InlineStat {
    pub label: String,
    pub value: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MetaEntry {
    pub key: String,
    pub value: String,
    pub link: Option<NavTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TextKind {
    Body,
    Subheading,
    Quote,
    Code {
        language: String,
        caption: Option<String>,
    },
    Callout(Tone),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TextRunBlock {
    pub kind: TextKind,
    pub content: String,
}

/// Native document presentation mode (always renders rich native styling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DocMode {
    Reader,
    #[default]
    Original,
}

/// Horizontal text/block alignment for rich documents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Inline run inside a `RichDoc` paragraph, heading, list item, or table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InlineSpan {
    Text {
        text: String,
        #[cfg_attr(feature = "serde", serde(default))]
        bold: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        italic: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        underline: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        strike: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        code: bool,
        /// Optional `0xRRGGBB` ink color (`None` in Reader mode; WCAG >= 3.0:1 clamped in Original mode).
        #[cfg_attr(feature = "serde", serde(default))]
        color: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        link: Option<String>,
    },
    InlineImage {
        hash: String,
        #[cfg_attr(feature = "serde", serde(default))]
        source_url: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        local_path: Option<String>,
        alt: String,
        width: u16,
        height: u16,
        #[cfg_attr(feature = "serde", serde(default))]
        link: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        failed: bool,
    },
    /// Compact graphical color swatch chip (e.g. chart legend or project color key).
    Swatch {
        color: u32,
    },
    /// Inline pill/badge text with painted background (e.g. `↑ 144%`, `Ongoing`, `Escalating`).
    Badge {
        text: String,
        bg: u32,
        color: Option<u32>,
    },
    LineBreak,
}

impl InlineSpan {
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            color: None,
            link: None,
        }
    }
}

/// Media modality for inline `DocBlock::Media` playback (RSS, Files, Telegram).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MediaKind {
    Video,
    Audio,
}

/// Single colored segment in a `DocBlock::BarChart` column or `DocBlock::SegmentedBar`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BarSegment {
    /// Relative height (vertical `BarChart`) or relative weight/tenths-of-percent (`SegmentedBar`).
    pub value: u16,
    /// `0xRRGGBB` fill color.
    pub color: u32,
}

/// Single vertical column inside a `DocBlock::BarChart`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BarChartColumn {
    pub label: String,
    pub segments: Vec<BarSegment>,
}

/// Semantic native block inside a `RichDoc` (rendered directly by GPUI Metal & Compose, zero WebView).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DocBlock {
    Paragraph {
        #[cfg_attr(feature = "serde", serde(default))]
        align: Align,
        truncate: bool,
        spans: Vec<InlineSpan>,
    },
    Heading {
        level: u8,
        #[cfg_attr(feature = "serde", serde(default))]
        align: Align,
        spans: Vec<InlineSpan>,
    },
    Quote {
        toggle_id: String,
        #[cfg_attr(feature = "serde", serde(default))]
        collapsed_label: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        expanded: bool,
        blocks: Vec<DocBlock>,
    },
    List {
        ordered: bool,
        items: Vec<Vec<DocBlock>>,
    },
    CodeBlock {
        text: String,
    },
    Rule,
    Image {
        hash: String,
        #[cfg_attr(feature = "serde", serde(default))]
        source_url: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        local_path: Option<String>,
        alt: String,
        #[cfg_attr(feature = "serde", serde(default))]
        width: Option<u16>,
        #[cfg_attr(feature = "serde", serde(default))]
        height: Option<u16>,
        #[cfg_attr(feature = "serde", serde(default))]
        link: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        align: Align,
        #[cfg_attr(feature = "serde", serde(default))]
        is_avatar: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        failed: bool,
    },
    Table {
        headers: Vec<Vec<InlineSpan>>,
        rows: Vec<Vec<Vec<InlineSpan>>>,
        col_aligns: Vec<Align>,
    },
    /// Styled container box (Omamail `<omamail-box>` equivalent, zero WebView).
    Card {
        #[cfg_attr(feature = "serde", serde(default))]
        bg: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        fg: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        border: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        padding_px: u8,
        #[cfg_attr(feature = "serde", serde(default))]
        radius_px: u8,
        #[cfg_attr(feature = "serde", serde(default))]
        max_width_px: Option<u16>,
        #[cfg_attr(feature = "serde", serde(default))]
        align: Align,
        blocks: Vec<DocBlock>,
    },
    /// Multi-column horizontal layout row (stacks cleanly on narrow `4u` panels).
    Columns {
        cols: Vec<Vec<DocBlock>>,
    },
    /// CTA link button with contrast-safe sender fill or clean monochrome outline pill.
    ButtonLink {
        label: String,
        href: String,
        #[cfg_attr(feature = "serde", serde(default))]
        bg: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        fg: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        align: Align,
        #[cfg_attr(feature = "serde", serde(default))]
        full_width: bool,
    },
    /// Inline streaming `<video>` or `<audio>` block rendered inside native GPU layers (Overview-safe).
    Media {
        /// Stable per-block identifier (`sha256(src_url)[..16]` + index) for playback coordination.
        media_id: String,
        kind: MediaKind,
        /// Validated public `http://` or `https://` media stream URL.
        src_url: String,
        /// Optional declared MIME type (e.g. `video/mp4`, `audio/mpeg`).
        #[cfg_attr(feature = "serde", serde(default))]
        mime_type: Option<String>,
        /// Optional poster image hash (for shared image cache lookup).
        #[cfg_attr(feature = "serde", serde(default))]
        poster_hash: Option<String>,
        /// Optional resolved public poster URL.
        #[cfg_attr(feature = "serde", serde(default))]
        poster_url: Option<String>,
        /// Locally cached poster path populated once downloaded.
        #[cfg_attr(feature = "serde", serde(default))]
        poster_local_path: Option<String>,
        /// Optional HTML-declared or natural pixel width hint.
        #[cfg_attr(feature = "serde", serde(default))]
        width: Option<u16>,
        /// Optional HTML-declared or natural pixel height hint.
        #[cfg_attr(feature = "serde", serde(default))]
        height: Option<u16>,
        #[cfg_attr(feature = "serde", serde(default))]
        autoplay: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        muted: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        looping: bool,
        /// Fallback label if platform cannot decode or stream fails (degrades to clickable link).
        #[cfg_attr(feature = "serde", serde(default))]
        fallback_label: String,
    },
    /// Native vertical bar chart extracted from HTML table bar graphs (single or stacked series).
    BarChart {
        bars: Vec<BarChartColumn>,
        max_height_px: u16,
    },
    /// Native horizontal proportional stacked bar (breakdown / progress / quota bar).
    SegmentedBar {
        segments: Vec<BarSegment>,
        height_px: u8,
    },
}

/// Complete native rich document rendered by GPUI and Jetpack Compose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RichDoc {
    #[cfg_attr(feature = "serde", serde(default))]
    pub mode: DocMode,
    #[cfg_attr(feature = "serde", serde(default))]
    pub fallback_note: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub blocks: Vec<DocBlock>,
}

impl RichDoc {
    pub fn plain_text(text: &str) -> Self {
        let blocks = text
            .split("\n\n")
            .filter_map(|para| {
                let trimmed = para.trim();
                if trimmed.is_empty() {
                    return None;
                }
                let mut spans = Vec::new();
                for (i, line) in trimmed.lines().enumerate() {
                    if i > 0 {
                        spans.push(InlineSpan::LineBreak);
                    }
                    spans.push(InlineSpan::plain(line));
                }
                Some(DocBlock::Paragraph {
                    align: Align::Left,
                    truncate: false,
                    spans,
                })
            })
            .collect();
        Self {
            mode: DocMode::Original,
            fallback_note: None,
            blocks,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }
}

/// Selectable option inside `FormField::Select`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub detail: Option<String>,
}

/// Compact attachment chip used both in thread messages (`FeedEntry`) and draft forms (`FormField`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AttachmentChip {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub downloaded: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub local_path: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub removable: bool,
}

/// Structured editable field inside `Brick::Form`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FormField {
    Select {
        id: String,
        label: String,
        selected_value: String,
        options: Vec<SelectOption>,
    },
    TextLine {
        id: String,
        label: String,
        value: String,
        placeholder: String,
        #[cfg_attr(feature = "serde", serde(default))]
        secret: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        read_only: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        suggestions: Vec<String>,
    },
    AttachmentList {
        id: String,
        label: String,
        items: Vec<AttachmentChip>,
        #[cfg_attr(feature = "serde", serde(default))]
        can_add: bool,
    },
    Toggle {
        id: String,
        label: String,
        checked: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        detail: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        read_only: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FeedEntry {
    pub id: String,
    pub author: String,
    pub role: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub emphasized: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub rich_body: Option<RichDoc>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub collapsed: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub preview_snippet: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub recipients_summary: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub attachments: Vec<AttachmentChip>,
    /// True when this feed card represents an unsent draft (NOT a sent/received message).
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_draft: bool,
    /// Human-readable unsent draft status label (e.g. `"Unsent draft · saved"`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub draft_status: Option<String>,
    /// Direct navigation target to open/continue editing this draft in `mail.draft`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub draft_target: Option<NavTarget>,
}

impl FeedEntry {
    pub fn plain(
        id: impl Into<String>,
        author: impl Into<String>,
        role: Option<String>,
        timestamp: impl Into<String>,
        body: impl Into<String>,
        emphasized: bool,
    ) -> Self {
        Self {
            id: id.into(),
            author: author.into(),
            role,
            timestamp: timestamp.into(),
            body: body.into(),
            emphasized,
            rich_body: None,
            collapsed: false,
            preview_snippet: String::new(),
            recipients_summary: None,
            attachments: Vec::new(),
            is_draft: false,
            draft_status: None,
            draft_target: None,
        }
    }
}

/// Tool call card displayed inside a `ConversationView` assistant turn.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ToolCallCardView {
    pub call_id: String,
    pub run_id: String,
    pub action_name: String,
    pub summary_label: String,
    pub input_fields: Vec<(String, String)>,
    pub input_json: String,
    pub output_preview: Option<String>,
    pub gate: ActionGate,
    pub status: AgentCallStatus,
    pub writes: bool,
    pub expanded: bool,
    #[cfg_attr(feature = "serde", serde(default = "default_true_ui"))]
    pub allow_enabled: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub remote_decision_note: Option<String>,
}

#[cfg(feature = "serde")]
fn default_true_ui() -> bool {
    true
}

/// One visible turn inside a `ConversationView`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConversationTurnView {
    pub id: String,
    pub is_user: bool,
    pub text: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub rich_body: Option<RichDoc>,
    pub contexts: Vec<FrozenContextPill>,
    pub thinking: Option<String>,
    pub thinking_expanded: bool,
    pub server_searches: Vec<String>,
    pub calls: Vec<ToolCallCardView>,
    pub usage_label: Option<String>,
    pub stop_reason_label: Option<String>,
    pub created_label: String,
}

/// Semantic reusable conversation transcript brick (chat messages, inspectable context pills,
/// collapsible thinking/tool cards, inline Allow/Refuse approvals, live streaming tail).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConversationView {
    pub chat_id: Option<String>,
    pub turns: Vec<ConversationTurnView>,
    pub stream_tail: Option<AgentStreamTail>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub stream_rich_body: Option<RichDoc>,
    pub error_banner: Option<String>,
    pub api_key_missing: bool,
    pub empty_hint: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub active_run_is_remote: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub active_origin_device_name: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub sync_excluded: bool,
}

/// Semantic reusable chat composer brick (inspectable live context pills, inline panel picker,
/// multiline input, model selector).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ComposerView {
    pub text: String,
    pub placeholder: String,
    pub pills: Vec<ContextPillRef>,
    pub model_id: String,
    pub model_label: String,
    pub model_options: Vec<SelectOption>,
    pub model_locked: bool,
    pub picker_open: bool,
    pub picker_query: String,
    pub picker_selected: usize,
    pub picker_options: Vec<PanelPickerOption>,
    pub busy: bool,
}

/// Rust-owned native Approval Card rendered directly at the top of a custom panel whenever an
/// AI call initiated by that panel pauses on an `AskApproval` tool. Strictly outside JS control.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelApprovalCard {
    pub chat_id: String,
    pub run_id: String,
    pub call_id: String,
    pub action_name: String,
    pub summary_label: String,
    /// Provenance badge (e.g. `"custom.inbox-triage · reactive trigger"` or `"custom.inbox-triage · user action"`).
    pub origin_label: String,
    /// Sanitized excerpt of the prompt that triggered this AI call.
    pub prompt_preview: String,
    pub input_fields: Vec<(String, String)>,
    pub input_json: String,
    pub allow_enabled: bool,
}

/// Semantic, composable bricks of the Superapp v2 Universal UI Language.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Brick {
    /// 1. Typography-led panel title (Windows Phone light display title + optional inline stats).
    Header {
        eyebrow: Option<String>,
        title: String,
        stats: Vec<InlineStat>,
    },
    /// 2. Universal collection brick (standard lists, multi-column tables, and checkable lists).
    ListView(ListViewModel),
    /// 3. Key-value structured metadata strip with optional child links.
    Meta(Vec<MetaEntry>),
    /// 4. Unified selectable text brick (prose, quotes, subheadings, code/SQL blocks, callouts).
    Text(Vec<TextRunBlock>),
    /// 5. Chronological message / event feed with selectable content.
    Feed(Vec<FeedEntry>),
    /// 6. Live editable text surface wired to panel-local undo/redo.
    Editor {
        label: String,
        content: String,
        placeholder: String,
        status: String,
        can_undo: bool,
        can_redo: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        presentation: EditorPresentation,
        #[cfg_attr(feature = "serde", serde(default))]
        syntax: EditorSyntax,
        #[cfg_attr(feature = "serde", serde(default))]
        style_spans: Vec<SourceStyleSpan>,
        #[cfg_attr(feature = "serde", serde(default))]
        read_only: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        error: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        restored_selection: Option<(usize, usize)>,
        #[cfg_attr(feature = "serde", serde(default))]
        restored_selection_epoch: u64,
    },
    /// 7. Native structured rich document (Reader / Original mail, Markdown, RSS).
    RichDocument(RichDoc),
    /// 8. Structured editable form fields (pickers, text lines, attachment chips).
    Form(Vec<FormField>),
    /// 9. Live chat transcript with inspectable context pills, tool cards, and approval gates.
    Conversation(ConversationView),
    /// 10. Pinned chat composer with context pills, inline panel picker, and model selector.
    Composer(ComposerView),
    /// 11. Agent-authored custom panel curated monochrome UI tree (native GPUI & Compose).
    Custom(CustomUiNode),
    /// 12. Local interactive PTY terminal surface (macOS Desktop native VT grid; Android desktop-only notice).
    Terminal(TerminalBrickModel),
    /// 13. Spatial vertical-time × horizontal-days schedule grid (Day / N-Day / Week).
    TimeGrid(TimeGridModel),
    /// 14. Spatial Monday-first 6-week calendar month grid (42 cells).
    MonthGrid(MonthGridModel),
    /// 15. Horizontal-time × vertical-participant/resource availability tracks (Find a Time).
    TimeTracks(TimeTracksModel),
    /// 16. Hierarchical path bar (breadcrumbs, inline Go To autocomplete, New Dir / Rename /
    ///     Android permanent-delete confirm, and storage-permission prompt).
    PathBar(PathBarModel),
    /// 17. Universal native file viewer (Text/Code, Image fit/zoom, PDF continuous pages + text
    ///     selection + links, Video/Audio inline player, Archive peek).
    FileViewer(FileViewerModel),
    /// 18. Native Rust-owned AI approval cards injected above a custom panel's JS tree.
    PanelApprovals(Vec<PanelApprovalCard>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UiDocument {
    pub bricks: Vec<Brick>,
}

impl UiDocument {
    pub fn new(bricks: Vec<Brick>) -> Self {
        Self { bricks }
    }
}
