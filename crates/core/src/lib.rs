//! Pure platform- and UI-agnostic domain model, semantic Universal UI Language,
//! isolated effects, and headless E2E verification harness for Superapp v2.

pub mod agent_model;
pub mod apps;
pub mod calendar_model;
pub mod custom_panel_model;
pub mod effects;
pub mod files_model;
pub mod headless;
pub mod hierarchy;
pub mod history;
pub mod layout;
pub mod listview;
pub mod locus;
pub mod mail_model;
pub mod markdown;
pub mod notes_model;
pub mod panel;
pub mod registry;
pub mod rss_model;
pub mod spring;
pub mod state;
pub mod sync_model;
pub mod terminal_model;
pub mod ui;
pub mod workspace_state;

pub use agent_model::{
    AGENT_MODELS, AgentCallStatus, AgentChatDetail, AgentChatSummary, AgentHydration,
    AgentModelOption, AgentRunStatus, AgentSendPill, AgentStreamTail, AgentToolCallRecord,
    AgentTurnRecord, ContextPillRef, DEFAULT_AGENT_MODEL, FrozenContextPill, InspectedContext,
    PanelApprovalItem, PanelPickerOption, agent_model_label, agent_model_option,
    mail_draft_fingerprint,
};
pub use apps::{
    CustomInputDraft, DemoStore, DraftRestoreState, LaunchTemplate, PanelInstance, PanelState,
    SqlColumnInfo, SqlDesiredQuery, SqlExplorerSnapshot, SqlForeignKeyInfo, SqlIndexInfo,
    SqlRowDetail, SqlRowFieldDetail, SqlRowLocator, SqlScalar, SqlTableData, SqlTableLayout,
    SqlTablePageData, SqlTablesSort, SqlTriggerInfo, SqlValueType, format_bytes,
    parse_sql_row_panel_arg,
};
pub use calendar_model::{
    AvailabilityTrack, CalendarAccessRole, CalendarAttendee, CalendarAvailabilityRecord,
    CalendarDraftForm, CalendarDraftLifecycle, CalendarDraftRecord, CalendarEventRecord,
    CalendarHydration, CalendarSourceRecord, CalendarSyncStatus, CivilDate, MonthDayCell,
    MonthEventChip, MonthGridModel, RecurrenceScope, RsvpStatus, SuggestedTimeSlot, TimeGridAllDayItem,
    TimeGridBlock, TimeGridDayCol, TimeGridModel, TimeTracksModel, TrackBusyBlock, TrackCoverage,
    classify_recurrence_preset, classify_video_provider, compute_availability_suggestions,
    days_in_month, demo_calendar_hydration, extract_video_call, format_hm, month_long_name,
    month_short_name, pack_day_column_lanes, parse_hm, recurrence_for_preset,
};
pub use custom_panel_model::{
    CustomAlign, CustomBarItem, CustomFontSize, CustomFontWeight, CustomInk, CustomJustify,
    CustomListDef, CustomListRowDef, CustomNodeKind, CustomPanelActionDef, CustomPanelAiFormat,
    CustomPanelAiOutcome, CustomPanelAiRequest, CustomPanelAiToolMode, CustomPanelAiUsage,
    CustomPanelBrick, CustomPanelCapability, CustomPanelDetail, CustomPanelMountSpec,
    CustomPanelRevision, CustomPanelSnapshot, CustomPanelSummary, CustomPanelsHydration,
    CustomStyle, CustomSurface, CustomTabItem, CustomUiNode, CustomViewport,
    TRANSIENT_CUSTOM_PANEL_PREFIX, TransientCustomPanelMeta, TransientCustomPanelSpec,
    capabilities_require_approval, custom_panel_kind, custom_panel_slug_from_kind,
    is_transient_custom_panel_kind, transient_custom_panel_kind,
    transient_custom_panel_slug_from_kind, validate_custom_panel_slug,
};
pub use effects::{Clock, Effect, EffectLog, EffectRecord, EffectStatus, FakeClock};
pub use files_model::{
    ArchiveEntryRow, FileCardAttachmentMeta, FileCardData, FileEntry, FileFingerprint, FileKind,
    FileSort, FileViewerContent, FileViewerModel, FilesClipboard, FilesClipboardOp,
    FilesDirListing, FilesHydration, FilesOpKind, FilesRunOutcome, FilesRunProgress,
    FilesUndoState, GoToResolution, PathBarMode, PathBarModel, PathCompletionItem,
    PathCrumb, PdfLinkBox, PdfLinkTarget, PdfPageDim, PickerErrand, PickerTarget, ViewerFitMode,
    display_basename, display_crumbs, display_join, display_parent, fmt_file_size,
    format_unix_date_utc, is_display_root, is_markdown_name, media_kind_of_name,
    normalize_display_path, normalize_opaque_display_path, normalize_user_path_input,
    sort_file_entries, validate_entry_name,
};
pub use headless::{HeadlessSession, run_builtin_headless_suite};
pub use hierarchy::{Hierarchy, HierarchyId};
pub use history::{NavEntry, NavEventKind, NavHistory};
pub use layout::{
    FoldPosture, FoldStageLayout, LayoutConfig, PanelPlacement, StageLayout,
    compute_fold_stage_layout, compute_stage_layout,
};
pub use listview::{
    AutocompleteItem, FilterTagDef, ListRow, ListState, ListViewModel, ProjectedRow, TagKind,
    filter_mentions_tag, sanitize_single_line,
};
pub use locus::{FocusRegion, Locus, LocusId};
pub use mail_model::{
    DraftLifecycle, MailAccount, MailAlias, MailDraftRecord, MailFolder, MailHydration,
    MailInlinePart, MailMessageRecord, MailProviderKind, MailThreadRecord, MailtoPayload,
    QuotedKind, QuotedRichContent,
};
pub use markdown::{parse_inline_markdown, parse_markdown_to_rich_doc};
pub use notes_model::{
    DOCUMENT_UNDO_COALESCE_MS, DOCUMENT_UNDO_MAX_BYTES, DOCUMENT_UNDO_MAX_STEPS,
    DocumentUndoStack, EditorPresentation, EditorSyntax, MAX_NOTE_BYTES, MAX_NOTE_EXCERPT_CHARS,
    MAX_NOTE_JSON_ESCAPED_BYTES, MAX_NOTE_TITLE_CHARS, NOTE_READ_PAGE_BYTES, NOTE_SIZE_WARN_BYTES,
    NOTES_TRASH_UNDO_ALERT_MS, NoteRecord, NoteSaveStatus, NoteSummary, NoteViewMode,
    NotesHydration, NotesScope, SYNC_SPAN_PARSE_MAX_BYTES, SourceStyle, SourceStyleSpan,
    UndoSnapshot, clamp_char_boundary, clamp_style_spans, compute_note_revision,
    derive_note_excerpt, derive_note_title, format_note_time_label, json_escaped_body_len,
    markdown_source_spans, normalize_note_body, utf8_offset_to_utf16, utf8_spans_to_utf16,
    utf16_offset_to_utf8, validate_note_body,
};
pub use panel::{
    ChildRef, LocalUndoStack, MAX_EXTRACTED_PANEL_LINKS, PANEL_CONTEXT_HEADER_PREFIX, PanelAction,
    PanelContext, PanelContextSection, PanelId, PanelKey, PanelRef, PanelView, PanelWidth,
    SqlQuery, extract_superapp_panel_links, format_panel_context_header,
    parse_panel_context_header, parse_superapp_panel_link,
};
pub use registry::{
    AGENT_REACTIVE_TABLES, ActionGate, ActionLane, AppActionSpec, AppDescriptor, AppRegistry,
    CALENDAR_REACTIVE_TABLES, ColumnDoc, MAIL_REACTIVE_TABLES, NOTES_REACTIVE_TABLES,
    PanelKindSpec, RSS_REACTIVE_TABLES, SyncTablePolicy, TableSchemaDoc, canonical_to_wire_name,
    default_registry, wire_to_canonical_name,
};
pub use rss_model::{
    RssArticleDetail, RssArticleSummary, RssDiscoveredFeed, RssFeedSummary, RssHydration,
    RssImportResult,
};
pub use spring::Spring;
pub use sync_model::{
    SyncConnectionState, SyncDeviceRecord, SyncHydration, SyncJoinPreview, SyncSecretHandle,
};
pub use terminal_model::{
    TerminalBrickModel, TerminalExcerpt, TerminalMountSpec, TerminalRuntimeMeta,
    shorten_terminal_cwd,
};
pub use state::{
    DropDestination, ExistingMatch, FooterSnapshot, GlobalAlert, GlobalAlertAction, LauncherItem,
    LocusSummary, LocusSwitcherState, OverlayMode, ShellState, SidebarHierarchyTab,
    SidebarViewInfo, fuzzy_match_ranges,
};
pub use ui::{
    Align, AttachmentChip, BarChartColumn, BarSegment, Brick, ComposerView, ConversationTurnView,
    ConversationView, DocBlock, DocMode, FeedEntry, FormField, InlineSpan, InlineStat, MediaKind,
    MetaEntry, NavTarget, PanelApprovalCard, RichDoc, SelectOption, TextKind, TextRunBlock, Tone,
    ToolCallCardView, UiDocument,
};
pub use workspace_state::{
    HostWorkspaceCapture, LiveEnginesExpected, RestoredHostState, SavedHierarchy, SavedListScroll,
    SavedListState, SavedLocus, SavedPanel, SavedPanelScroll, SavedPanelState,
    WORKSPACE_SNAPSHOT_VERSION, WorkspaceSnapshot,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_headless_e2e_suite_passes_completely() {
        let report = run_builtin_headless_suite().expect("headless E2E suite failed");
        assert_eq!(report.len(), 8);
    }

    #[test]
    fn local_undo_and_navigational_history_remain_strictly_independent() {
        let mut state = ShellState::demo();
        // Open a Mail Draft in a new Locus -> focused editable panel with local undo
        state.launch_into_new_locus(PanelKey::new("mail.draft", "thr-101"));
        let fid = state.focused_panel_id().unwrap();
        let before = state.panels[&fid].editor_text().unwrap().to_string();
        state.run_panel_action(fid, "draft.append_bullet");
        state.dispatch_local_undo();
        assert_eq!(state.panels[&fid].editor_text().unwrap(), before);

        // Sending emits isolated SendMail effect
        state.run_panel_action(fid, "draft.append_bullet");
        state.run_panel_action(fid, "draft.send");
        assert!(state
            .effects
            .recorded()
            .iter()
            .any(|e| matches!(e, Effect::SendMail { .. })));

        // Nav history jumps back to Locus 1 Inbox without altering draft text
        state.nav_back();
        assert_eq!(state.active_locus, 0);
    }
}
