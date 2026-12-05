//! Serialized JSON snapshot DTOs consumed by Android Kotlin (`kotlinx.serialization`).

use std::collections::BTreeMap;

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoredListScrollDto {
    pub offset_y_dp: f32,
    pub first_item_index: usize,
    pub first_item_offset_dp: f32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoredPanelScrollDto {
    pub body_y_dp: f32,
    pub at_bottom: Option<bool>,
    pub lists: BTreeMap<String, RestoredListScrollDto>,
    pub content_ready: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub revision: u64,
    pub active_locus: usize,
    pub locus_mru: Vec<u64>,
    pub overview_open: bool,
    pub overlay: String,
    pub launcher_query: String,
    pub launcher_selected: usize,
    pub launcher_items: Vec<LauncherItemDto>,
    pub loci: Vec<LocusDto>,
    pub panels: BTreeMap<String, PanelViewDto>,
    pub focused_panel_id: Option<u64>,
    pub preview_panel_id: Option<u64>,
    pub fullscreen_panel_id: Option<u64>,
    pub footer: FooterSnapshotDto,
    pub focused_context: Option<PanelContextDto>,
    pub history: Vec<NavEntryDto>,
    pub history_count: usize,
    pub history_cursor: usize,
    pub can_nav_back: bool,
    pub can_nav_forward: bool,
    pub effects_total: usize,
    pub effects_failed: usize,
    pub pending_effects: Vec<EffectDto>,
    pub mail_wake_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_timer_delay_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub restored_scrolls: BTreeMap<String, RestoredPanelScrollDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocusDto {
    pub id: u64,
    pub index: usize,
    pub main_title: String,
    pub main_panel_ids: Vec<u64>,
    pub main_focused_index: usize,
    pub main_preview_index: Option<usize>,
    pub sidebar_open: bool,
    pub sidebar_count: usize,
    pub focus_in_sidebar: bool,
    pub sidebar_info: Option<SidebarViewInfoDto>,
    pub camera_x_dp: Option<f32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarTabDto {
    pub id: u64,
    pub index: usize,
    pub label: String,
    pub depth: usize,
    pub is_active: bool,
    pub active_panel_id: u64,
    pub depth_index: usize,
    pub left_parent_title: Option<String>,
    pub right_child_title: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarViewInfoDto {
    pub active_panel: u64,
    pub active_hierarchy_id: u64,
    pub is_focused: bool,
    pub left_parent_id: Option<u64>,
    pub left_parent_title: Option<String>,
    pub right_child_id: Option<u64>,
    pub right_child_title: Option<String>,
    pub depth_index: usize,
    pub depth_len: usize,
    pub tabs: Vec<SidebarTabDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelViewDto {
    pub id: u64,
    pub kind: String,
    pub arg: String,
    pub kind_label: String,
    pub eyebrow: String,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub supports_local_undo: bool,
    pub is_editable: bool,
    pub custom_panel_generation: u64,
    pub bricks: Vec<BrickDto>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BrickDto {
    Header {
        eyebrow: Option<String>,
        title: String,
        stats: Vec<InlineStatDto>,
    },
    ListView {
        model: ListViewModelDto,
    },
    Meta {
        entries: Vec<MetaEntryDto>,
    },
    Text {
        blocks: Vec<TextBlockDto>,
    },
    Feed {
        entries: Vec<FeedEntryDto>,
    },
    Editor {
        label: String,
        content: String,
        placeholder: String,
        status: String,
        #[serde(rename = "canUndo")]
        can_undo: bool,
        #[serde(rename = "canRedo")]
        can_redo: bool,
        presentation: String,
        syntax: String,
        #[serde(rename = "styleSpans")]
        style_spans: Vec<SourceStyleSpanDto>,
        #[serde(rename = "readOnly")]
        read_only: bool,
        error: Option<String>,
        #[serde(rename = "restoredSelectionStart")]
        restored_selection_start: Option<usize>,
        #[serde(rename = "restoredSelectionEnd")]
        restored_selection_end: Option<usize>,
        #[serde(rename = "restoredSelectionEpoch")]
        restored_selection_epoch: u64,
    },
    RichDocument {
        doc: RichDocDto,
    },
    Form {
        fields: Vec<FormFieldDto>,
    },
    Conversation {
        conversation: ConversationViewDto,
    },
    Composer {
        composer: ComposerViewDto,
    },
    Custom {
        node: CustomUiNodeDto,
    },
    Terminal {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(rename = "desktopSupported")]
        desktop_supported: bool,
    },
    TimeGrid {
        model: TimeGridModelDto,
    },
    MonthGrid {
        model: MonthGridModelDto,
    },
    TimeTracks {
        model: TimeTracksModelDto,
    },
    PathBar {
        model: PathBarModelDto,
    },
    FileViewer {
        model: FileViewerModelDto,
    },
    PanelApprovals {
        cards: Vec<PanelApprovalCardDto>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStyleSpanDto {
    pub start: usize,
    pub end: usize,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathCrumbDto {
    pub label: String,
    pub path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathCompletionItemDto {
    pub label: String,
    pub detail: String,
    pub value: String,
    pub is_dir: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PathBarModeDto {
    Breadcrumbs,
    #[serde(rename_all = "camelCase")]
    GoTo {
        input: String,
        completions: Vec<PathCompletionItemDto>,
        selected: usize,
    },
    #[serde(rename_all = "camelCase")]
    NewDir {
        input: String,
    },
    #[serde(rename_all = "camelCase")]
    Rename {
        input: String,
        select_all_once: bool,
    },
    #[serde(rename_all = "camelCase")]
    ConfirmDelete {
        paths: Vec<String>,
        summary: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathBarModelDto {
    pub panel_id: u64,
    pub crumbs: Vec<PathCrumbDto>,
    pub sort_label: Option<String>,
    pub hidden_shown: bool,
    pub mode: PathBarModeDto,
    pub status_message: Option<String>,
    pub status_is_error: bool,
    pub permission_required: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfPageDimDto {
    pub width_pt: u32,
    pub height_pt: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveEntryRowDto {
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FileViewerContentDto {
    #[serde(rename_all = "camelCase")]
    Loading { label: String },
    #[serde(rename_all = "camelCase")]
    Error { message: String },
    #[serde(rename_all = "camelCase")]
    Empty { message: String },
    #[serde(rename_all = "camelCase")]
    Text {
        content: String,
        monospace: bool,
        truncated_at: Option<u64>,
        total_bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    Image {
        local_path: String,
        pixel_width: u32,
        pixel_height: u32,
        fit_mode: String,
        zoom_percent: u16,
    },
    #[serde(rename_all = "camelCase")]
    Pdf {
        doc_id: u64,
        local_path: String,
        page_count: usize,
        pages: Vec<PdfPageDimDto>,
        fit_mode: String,
        zoom_percent: u16,
        current_page: usize,
        scroll_request_seq: u64,
        copy_progress: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Media {
        media_id: u64,
        local_path: String,
        is_video: bool,
        aspect_w: Option<u32>,
        aspect_h: Option<u32>,
        playing: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Archive {
        format_label: String,
        total_entries: usize,
        truncated: bool,
        entries: Vec<ArchiveEntryRowDto>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileViewerModelDto {
    pub panel_id: u64,
    pub source_path: String,
    pub is_attachment: bool,
    pub content: FileViewerContentDto,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomStyleDto {
    pub surface: String,
    pub ink: String,
    pub tone: String,
    pub font_size: String,
    pub font_weight: String,
    pub mono: bool,
    pub truncate: bool,
    pub gap_px: u8,
    pub pad_x_px: u8,
    pub pad_y_px: u8,
    pub border: bool,
    pub radius_px: u8,
    pub flex_weight: Option<u8>,
    pub fill_width: bool,
    pub align: String,
    pub justify: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomBarItemDto {
    pub label: String,
    pub value: i64,
    pub detail: Option<String>,
    pub tone: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomTabItemDto {
    pub id: String,
    pub label: String,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CustomNodeKindDto {
    Column,
    Row,
    Wrap,
    #[serde(rename_all = "camelCase")]
    Card {
        on_click: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    Scroll {
        max_height_px: Option<u16>,
    },
    Divider,
    #[serde(rename_all = "camelCase")]
    Spacer {
        size_px: u16,
    },
    #[serde(rename_all = "camelCase")]
    Text {
        text: String,
        selectable: bool,
    },
    #[serde(rename_all = "camelCase")]
    Metric {
        label: String,
        value: String,
        detail: Option<String>,
        tone: String,
    },
    #[serde(rename_all = "camelCase")]
    Badge {
        label: String,
        tone: String,
    },
    #[serde(rename_all = "camelCase")]
    Progress {
        value_permille: u16,
        label: Option<String>,
        tone: String,
    },
    #[serde(rename_all = "camelCase")]
    BarChart {
        items: Vec<CustomBarItemDto>,
        max_value: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    Sparkline {
        values: Vec<i64>,
        label: Option<String>,
        tone: String,
    },
    #[serde(rename_all = "camelCase")]
    Spinner {
        label: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Button {
        label: String,
        tone: String,
        disabled: bool,
        on_click: u64,
    },
    #[serde(rename_all = "camelCase")]
    Toggle {
        label: String,
        checked: bool,
        disabled: bool,
        on_change: u64,
    },
    #[serde(rename_all = "camelCase")]
    Tabs {
        items: Vec<CustomTabItemDto>,
        active_id: String,
        on_select: u64,
    },
    #[serde(rename_all = "camelCase")]
    Input {
        input_id: String,
        value: String,
        placeholder: String,
        multiline: bool,
        on_change: Option<u64>,
        on_submit: Option<u64>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomUiNodeDto {
    pub id: Option<String>,
    pub kind: CustomNodeKindDto,
    pub style: CustomStyleDto,
    pub children: Vec<CustomUiNodeDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPillRefDto {
    pub kind: String,
    pub arg: String,
    pub title: String,
    pub kind_label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenContextPillDto {
    pub kind: String,
    pub arg: String,
    pub title: String,
    pub about: String,
    pub rendered_markdown: String,
    pub sql_queries: Vec<SqlQueryDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelPickerOptionDto {
    pub panel_id: u64,
    pub kind: String,
    pub arg: String,
    pub title: String,
    pub kind_label: String,
    pub location_label: String,
    pub already_attached: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallFieldDto {
    pub key: String,
    pub value: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallCardViewDto {
    pub call_id: String,
    pub run_id: String,
    pub action_name: String,
    pub summary_label: String,
    pub input_fields: Vec<ToolCallFieldDto>,
    pub input_json: String,
    pub output_preview: Option<String>,
    pub status: String,
    pub writes: bool,
    pub expanded: bool,
    pub allow_enabled: bool,
    pub remote_decision_note: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelApprovalCardDto {
    pub chat_id: String,
    pub run_id: String,
    pub call_id: String,
    pub action_name: String,
    pub summary_label: String,
    pub origin_label: String,
    pub prompt_preview: String,
    pub input_fields: Vec<ToolCallFieldDto>,
    pub input_json: String,
    pub allow_enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTurnViewDto {
    pub id: String,
    pub is_user: bool,
    pub text: String,
    pub rich_body: Option<RichDocDto>,
    pub contexts: Vec<FrozenContextPillDto>,
    pub thinking: Option<String>,
    pub thinking_expanded: bool,
    pub server_searches: Vec<String>,
    pub calls: Vec<ToolCallCardViewDto>,
    pub usage_label: Option<String>,
    pub stop_reason_label: Option<String>,
    pub created_label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStreamTailDto {
    pub run_id: String,
    pub thinking: String,
    pub text: String,
    pub server_searches: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationViewDto {
    pub chat_id: Option<String>,
    pub turns: Vec<ConversationTurnViewDto>,
    pub stream_tail: Option<AgentStreamTailDto>,
    pub stream_rich_body: Option<RichDocDto>,
    pub error_banner: Option<String>,
    pub api_key_missing: bool,
    pub empty_hint: String,
    pub active_run_is_remote: bool,
    pub active_origin_device_name: Option<String>,
    pub sync_excluded: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerViewDto {
    pub text: String,
    pub placeholder: String,
    pub pills: Vec<ContextPillRefDto>,
    pub model_id: String,
    pub model_label: String,
    pub model_options: Vec<SelectOptionDto>,
    pub model_locked: bool,
    pub picker_open: bool,
    pub picker_query: String,
    pub picker_selected: usize,
    pub picker_options: Vec<PanelPickerOptionDto>,
    pub busy: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineStatDto {
    pub label: String,
    pub value: String,
    pub tone: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavTargetDto {
    pub kind: String,
    pub arg: String,
    pub label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaEntryDto {
    pub key: String,
    pub value: String,
    pub link: Option<NavTargetDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextBlockDto {
    pub kind: String,
    pub language: Option<String>,
    pub caption: Option<String>,
    pub tone: Option<String>,
    pub content: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentChipDto {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub downloaded: bool,
    pub local_path: Option<String>,
    pub removable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOptionDto {
    pub value: String,
    pub label: String,
    pub detail: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FormFieldDto {
    #[serde(rename_all = "camelCase")]
    Select {
        id: String,
        label: String,
        selected_value: String,
        options: Vec<SelectOptionDto>,
    },
    #[serde(rename_all = "camelCase")]
    TextLine {
        id: String,
        label: String,
        value: String,
        placeholder: String,
        secret: bool,
        read_only: bool,
        suggestions: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    AttachmentList {
        id: String,
        label: String,
        items: Vec<AttachmentChipDto>,
        can_add: bool,
    },
    #[serde(rename_all = "camelCase")]
    Toggle {
        id: String,
        label: String,
        checked: bool,
        detail: Option<String>,
        read_only: bool,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarSegmentDto {
    pub value: u16,
    pub color: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarChartColumnDto {
    pub label: String,
    pub segments: Vec<BarSegmentDto>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum InlineSpanDto {
    #[serde(rename_all = "camelCase")]
    Text {
        text: String,
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        code: bool,
        color: Option<u32>,
        link: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    InlineImage {
        hash: String,
        source_url: Option<String>,
        local_path: Option<String>,
        alt: String,
        width: u16,
        height: u16,
        link: Option<String>,
        failed: bool,
    },
    #[serde(rename_all = "camelCase")]
    Swatch { color: u32 },
    #[serde(rename_all = "camelCase")]
    Badge {
        text: String,
        bg: u32,
        color: Option<u32>,
    },
    LineBreak,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DocBlockDto {
    #[serde(rename_all = "camelCase")]
    Paragraph {
        align: String,
        truncate: bool,
        spans: Vec<InlineSpanDto>,
    },
    #[serde(rename_all = "camelCase")]
    Heading {
        level: u8,
        align: String,
        spans: Vec<InlineSpanDto>,
    },
    #[serde(rename_all = "camelCase")]
    Quote {
        toggle_id: String,
        collapsed_label: Option<String>,
        expanded: bool,
        blocks: Vec<DocBlockDto>,
    },
    #[serde(rename_all = "camelCase")]
    List {
        ordered: bool,
        items: Vec<Vec<DocBlockDto>>,
    },
    #[serde(rename_all = "camelCase")]
    CodeBlock {
        text: String,
    },
    Rule,
    #[serde(rename_all = "camelCase")]
    Image {
        hash: String,
        source_url: Option<String>,
        local_path: Option<String>,
        alt: String,
        width: Option<u16>,
        height: Option<u16>,
        link: Option<String>,
        align: String,
        is_avatar: bool,
        failed: bool,
    },
    #[serde(rename_all = "camelCase")]
    Table {
        headers: Vec<Vec<InlineSpanDto>>,
        rows: Vec<Vec<Vec<InlineSpanDto>>>,
        col_aligns: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Card {
        bg: Option<u32>,
        fg: Option<u32>,
        border: Option<u32>,
        padding_px: u8,
        radius_px: u8,
        max_width_px: Option<u16>,
        align: String,
        blocks: Vec<DocBlockDto>,
    },
    #[serde(rename_all = "camelCase")]
    Columns {
        cols: Vec<Vec<DocBlockDto>>,
    },
    #[serde(rename_all = "camelCase")]
    ButtonLink {
        label: String,
        href: String,
        bg: Option<u32>,
        fg: Option<u32>,
        align: String,
        full_width: bool,
    },
    #[serde(rename_all = "camelCase")]
    Media {
        media_id: String,
        kind: String,
        src_url: String,
        mime_type: Option<String>,
        poster_hash: Option<String>,
        poster_url: Option<String>,
        poster_local_path: Option<String>,
        width: Option<u16>,
        height: Option<u16>,
        autoplay: bool,
        muted: bool,
        looping: bool,
        fallback_label: String,
    },
    #[serde(rename_all = "camelCase")]
    BarChart {
        bars: Vec<BarChartColumnDto>,
        max_height_px: u16,
    },
    #[serde(rename_all = "camelCase")]
    SegmentedBar {
        segments: Vec<BarSegmentDto>,
        height_px: u8,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RichDocDto {
    pub mode: String,
    pub fallback_note: Option<String>,
    pub blocks: Vec<DocBlockDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedEntryDto {
    pub id: String,
    pub author: String,
    pub role: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub emphasized: bool,
    pub rich_body: Option<RichDocDto>,
    pub collapsed: bool,
    pub preview_snippet: String,
    pub recipients_summary: Option<String>,
    pub attachments: Vec<AttachmentChipDto>,
    pub is_draft: bool,
    pub draft_status: Option<String>,
    pub draft_target: Option<NavTargetDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutocompleteDto {
    pub display: String,
    pub detail: String,
    pub insert_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedRowDto {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge_label: Option<String>,
    pub badge_tone: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub checked: Option<bool>,
    pub cells: Vec<String>,
    pub cell_nulls: Vec<bool>,
    pub has_target: bool,
    pub is_cursor: bool,
    pub is_marked: bool,
    pub is_retained: bool,
    pub section_header: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeGridDayColDto {
    pub date: String,
    pub weekday_short: String,
    pub day_num: String,
    pub is_today: bool,
    pub is_weekend: bool,
    pub is_selected: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeGridAllDayItemDto {
    pub event_id: String,
    pub title: String,
    pub calendar_label: String,
    pub start_col: u8,
    pub span_cols: u8,
    pub row_slot: u8,
    pub is_selected: bool,
    pub needs_reply: bool,
    pub declined: bool,
    pub read_only: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeGridBlockDto {
    pub event_id: String,
    pub title: String,
    pub time_label: String,
    pub calendar_label: String,
    pub video_provider: Option<String>,
    pub col: u8,
    pub start_min: u16,
    pub end_min: u16,
    pub lane: u8,
    pub lane_count: u8,
    pub is_selected: bool,
    pub is_primary_cal: bool,
    pub is_transparent: bool,
    pub needs_reply: bool,
    pub declined: bool,
    pub read_only: bool,
    pub can_drag: bool,
    pub is_recurring: bool,
    pub is_draft: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeGridModelDto {
    pub days: Vec<TimeGridDayColDto>,
    pub all_day_items: Vec<TimeGridAllDayItemDto>,
    pub all_day_overflow: u16,
    pub all_day_expanded: bool,
    pub blocks: Vec<TimeGridBlockDto>,
    pub now_col: Option<u8>,
    pub now_min: Option<u16>,
    pub display_zone: String,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub day_count_label: String,
    pub status_line: String,
    pub loading: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthEventChipDto {
    pub event_id: String,
    pub title: String,
    pub time_prefix: String,
    pub is_selected: bool,
    pub is_primary_cal: bool,
    pub needs_reply: bool,
    pub declined: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthDayCellDto {
    pub date: String,
    pub day_num: u8,
    pub in_month: bool,
    pub is_today: bool,
    pub is_weekend: bool,
    pub is_selected: bool,
    pub events: Vec<MonthEventChipDto>,
    pub overflow_count: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthGridModelDto {
    pub year: i32,
    pub month: u32,
    pub month_label: String,
    pub cells: Vec<MonthDayCellDto>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub status_line: String,
    pub loading: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackBusyBlockDto {
    pub start_min: u16,
    pub end_min: u16,
    pub title: String,
    pub time_label: String,
    pub location: String,
    pub calendar_label: String,
    pub is_private: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityTrackDto {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub coverage: String,
    pub optional: bool,
    pub busy: Vec<TrackBusyBlockDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedTimeSlotDto {
    pub start_min: u16,
    pub end_min: u16,
    pub label: String,
    pub all_checked: bool,
    pub is_selected: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeTracksModelDto {
    pub date: String,
    pub window_start_min: u16,
    pub window_end_min: u16,
    pub selected_start_min: u16,
    pub duration_mins: u16,
    pub display_zone: String,
    pub coverage_summary: String,
    pub overlap_warnings: Vec<String>,
    pub stale: bool,
    pub loading: bool,
    pub tracks: Vec<AvailabilityTrackDto>,
    pub suggestions: Vec<SuggestedTimeSlotDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListViewModelDto {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
    pub column_weights: Vec<u16>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub autocomplete: Vec<AutocompleteDto>,
    pub autocomplete_selected: usize,
    pub total_count: usize,
    pub matched_count: usize,
    pub marked_count: usize,
    pub rows: Vec<ProjectedRowDto>,
    pub hidden_marked: Vec<ProjectedRowDto>,
    pub available_tags: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelActionDto {
    pub id: String,
    pub label: String,
    pub tone: String,
    pub enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalAlertDto {
    pub id: u64,
    pub message: String,
    pub tone: String,
    pub action_label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FooterSnapshotDto {
    pub focused_actions: Vec<PanelActionDto>,
    pub has_preview: bool,
    pub preview_actions: Vec<PanelActionDto>,
    pub global_alerts: Vec<GlobalAlertDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistingMatchDto {
    pub panel_id: u64,
    pub locus_id: u64,
    pub locus_index: usize,
    pub in_sidebar: bool,
    pub descendant_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherItemDto {
    pub kind: String,
    pub arg: String,
    pub title: String,
    pub kind_label: String,
    pub subtitle: String,
    pub existing: Option<ExistingMatchDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryDto {
    pub name: String,
    pub sql: String,
    pub rows_returned: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelContextDto {
    pub panel_id: u64,
    pub source_label: String,
    pub is_frozen: bool,
    pub can_jump_to_panel: bool,
    pub identity: String,
    pub kind_label: String,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub parent_title: Option<String>,
    pub child_title: Option<String>,
    pub child_is_preview: bool,
    pub sql_queries: Vec<SqlQueryDto>,
    pub markdown: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavEntryDto {
    pub seq: u64,
    pub kind_label: String,
    pub locus_index: usize,
    pub panel_id: u64,
    pub title: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectDto {
    pub kind: String,
    pub label: String,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
}
