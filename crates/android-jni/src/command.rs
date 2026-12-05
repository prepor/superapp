//! Strongly typed JSON command contract sent from Android Kotlin UI into `superapp-core`.

use std::collections::HashMap;

use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostListScrollInput {
    #[serde(default)]
    pub offset_y_dp: f32,
    #[serde(default)]
    pub first_item_index: usize,
    #[serde(default)]
    pub first_item_offset_dp: f32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPanelScrollInput {
    #[serde(default)]
    pub body_y_dp: f32,
    #[serde(default)]
    pub body_measured: bool,
    #[serde(default)]
    pub at_bottom: Option<bool>,
    #[serde(default)]
    pub lists: HashMap<String, HostListScrollInput>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum RelocateDestination {
    LocusMain,
    LocusSidebar,
    NewLocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum LaunchDestination {
    Main,
    Sidebar,
    NewLocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum OverlayTarget {
    None,
    Launcher,
    History,
    ContextInspector,
    Help,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CoreCommand {
    #[serde(rename_all = "camelCase")]
    TapListRow {
        panel_id: u64,
        row_key: String,
        open_focused: bool,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    ToggleListMark {
        panel_id: u64,
        row_key: String,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    SetListFilter {
        panel_id: u64,
        text: String,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    FocusListFilter {
        panel_id: u64,
        focused: bool,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    ClearListFilter {
        panel_id: u64,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    InsertListTag {
        panel_id: u64,
        tag: String,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    ApplyAutocomplete {
        panel_id: u64,
        index: usize,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    ClearListMarks {
        panel_id: u64,
        #[serde(default)]
        list_id: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    RunPanelAction {
        panel_id: u64,
        action_id: String,
    },
    #[serde(rename_all = "camelCase")]
    OpenNavTarget {
        panel_id: u64,
        kind: String,
        arg: String,
        label: String,
        as_preview: bool,
    },
    #[serde(rename_all = "camelCase")]
    FocusPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    FocusMainIndex {
        index: usize,
    },
    FocusMainRegion,
    FocusSidebarRegion,
    ToggleSidebar,
    #[serde(rename_all = "camelCase")]
    SetSidebarOpen {
        open: bool,
        #[serde(default)]
        focus: bool,
    },
    #[serde(rename_all = "camelCase")]
    SelectSidebarHierarchy {
        index: usize,
    },
    SidebarBack,
    SidebarForward,
    #[serde(rename_all = "camelCase")]
    FocusSidebarDepth {
        index: usize,
    },
    MoveFocusedToSidebar,
    MoveSidebarToMain,
    ExtractFocusedToNewLocus,
    #[serde(rename_all = "camelCase")]
    ClosePanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    RelocatePanel {
        panel_id: u64,
        destination: RelocateDestination,
        target_locus_id: Option<u64>,
    },
    ToggleOverview,
    #[serde(rename_all = "camelCase")]
    SetOverviewOpen {
        open: bool,
    },
    ToggleFullscreen,
    #[serde(rename_all = "camelCase")]
    TogglePanelFullscreen {
        panel_id: u64,
    },
    ExitFullscreen,
    #[serde(rename_all = "camelCase")]
    SwitchLocusIndex {
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    SwitchLocusById {
        locus_id: u64,
    },
    SwitchToRecentLocus,
    #[serde(rename_all = "camelCase")]
    StepActiveLocus {
        forward: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetOverlay {
        mode: OverlayTarget,
    },
    #[serde(rename_all = "camelCase")]
    SetLauncherQuery {
        query: String,
    },
    #[serde(rename_all = "camelCase")]
    LaunchTemplate {
        kind: String,
        arg: String,
        destination: LaunchDestination,
        #[serde(default = "default_true")]
        focus_sidebar: bool,
    },
    #[serde(rename_all = "camelCase")]
    SwitchExistingPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    MoveExistingToSidebar {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    ExtractExistingToNewLocus {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    EditFocusedText {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    EditPanelText {
        panel_id: u64,
        text: String,
        #[serde(default)]
        selection_start: Option<usize>,
        #[serde(default)]
        selection_end: Option<usize>,
        #[serde(default)]
        before_selection_start: Option<usize>,
        #[serde(default)]
        before_selection_end: Option<usize>,
    },
    LocalUndo,
    LocalRedo,
    #[serde(rename_all = "camelCase")]
    LocalUndoPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    LocalRedoPanel {
        panel_id: u64,
    },
    CopyFocusedContext,
    #[serde(rename_all = "camelCase")]
    CopyPanelContext {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    CopyText {
        text: String,
    },
    NavBack,
    NavForward,
    #[serde(rename_all = "camelCase")]
    NavJumpTo {
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    TriggerGlobalAlert {
        alert_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    DismissGlobalAlert {
        alert_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    OpenEffects {
        in_sidebar: bool,
    },
    SimulateSyncError,
    // --- Mail, Form & RichDocument commands ---
    #[serde(rename_all = "camelCase")]
    SetFormField {
        panel_id: u64,
        field_id: String,
        value: String,
    },
    #[serde(rename_all = "camelCase")]
    SelectFormOption {
        panel_id: u64,
        field_id: String,
        value: String,
    },
    #[serde(rename_all = "camelCase")]
    RemoveDraftAttachment {
        panel_id: u64,
        attachment_id: String,
    },
    #[serde(rename_all = "camelCase")]
    AddDraftAttachment {
        panel_id: u64,
        draft_id: String,
        filename: String,
        mime_type: String,
        size_bytes: u64,
        local_path: String,
    },
    #[serde(rename_all = "camelCase")]
    ToggleFeedEntry {
        panel_id: u64,
        message_id: String,
    },
    #[serde(rename_all = "camelCase")]
    ToggleRichQuote {
        panel_id: u64,
        quote_key: String,
    },
    #[serde(rename_all = "camelCase")]
    OpenExternalUrl {
        url: String,
        #[serde(default)]
        panel_id: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    ClickAttachment {
        panel_id: u64,
        message_id: String,
        attachment_id: String,
    },
    #[serde(rename_all = "camelCase")]
    OpenMailtoUri {
        uri: String,
    },
    #[serde(rename_all = "camelCase")]
    CompleteGmailOAuth {
        code: String,
        state: String,
    },
    PollMailEvents,
    #[serde(rename_all = "camelCase")]
    SetWindowActive {
        active: bool,
    },
    #[serde(rename_all = "camelCase")]
    Tick {
        #[serde(default)]
        now_ms: Option<u64>,
        #[serde(default = "default_true")]
        window_active: bool,
    },
    // --- Agents, Context Pills & Inspector commands ---
    StartAgentChatWithFocusedPanel,
    #[serde(rename_all = "camelCase")]
    StartAgentChatWithPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    PastePanelContext {
        panel_id: u64,
        text: String,
        #[serde(default = "default_true")]
        append_if_not_context: bool,
    },
    #[serde(rename_all = "camelCase")]
    RemoveComposerPill {
        panel_id: u64,
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    ToggleComposerPicker {
        panel_id: u64,
        #[serde(default)]
        open: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    SetComposerPickerQuery {
        panel_id: u64,
        query: String,
    },
    #[serde(rename_all = "camelCase")]
    ConfirmComposerPicker {
        panel_id: u64,
        #[serde(default)]
        index: Option<usize>,
    },
    #[serde(rename_all = "camelCase")]
    SelectAgentModel {
        panel_id: u64,
        model_id: String,
    },
    #[serde(rename_all = "camelCase")]
    SendAgentComposer {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    ToggleAgentThinking {
        panel_id: u64,
        turn_id: String,
    },
    #[serde(rename_all = "camelCase")]
    ToggleAgentCall {
        panel_id: u64,
        call_id: String,
    },
    #[serde(rename_all = "camelCase")]
    ResolveAgentApproval {
        chat_id: String,
        run_id: String,
        call_id: String,
        allow: bool,
    },
    #[serde(rename_all = "camelCase")]
    InspectLivePill {
        kind: String,
        arg: String,
    },
    #[serde(rename_all = "camelCase")]
    InspectFrozenPill {
        kind: String,
        arg: String,
        title: String,
        about: String,
        rendered_markdown: String,
    },
    JumpToInspectedPanel,
    CopyInspectedContext,
    // --- Agent-Authored Custom Panels commands ---
    #[serde(rename_all = "camelCase")]
    CustomPanelEvent {
        panel_id: u64,
        #[serde(default)]
        generation: u64,
        callback_id: u64,
        payload_json: String,
    },
    #[serde(rename_all = "camelCase")]
    SetCustomPanelInput {
        panel_id: u64,
        #[serde(default)]
        generation: u64,
        input_id: String,
        value: String,
        #[serde(default)]
        on_change: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    SubmitCustomPanelInput {
        panel_id: u64,
        #[serde(default)]
        generation: u64,
        input_id: String,
    },
    #[serde(rename_all = "camelCase")]
    SetViewportPosture {
        posture: String,
    },
    // --- Calendar & Shared Accounts commands ---
    #[serde(rename_all = "camelCase")]
    ToggleFormField {
        panel_id: u64,
        field_id: String,
    },
    #[serde(rename_all = "camelCase")]
    CalendarSelectEvent {
        panel_id: u64,
        event_id: String,
        #[serde(default)]
        promote: bool,
    },
    #[serde(rename_all = "camelCase")]
    CalendarSelectDate {
        panel_id: u64,
        date: String,
        #[serde(default)]
        open_agenda: bool,
    },
    #[serde(rename_all = "camelCase")]
    CalendarStepCursor {
        panel_id: u64,
        delta: isize,
    },
    #[serde(rename_all = "camelCase")]
    CalendarGridDragCreate {
        panel_id: u64,
        date: String,
        start_min: u16,
        end_min: u16,
    },
    #[serde(rename_all = "camelCase")]
    CalendarGridDragReschedule {
        panel_id: u64,
        event_id: String,
        new_date: String,
        new_start_min: u16,
        new_end_min: u16,
    },
    #[serde(rename_all = "camelCase")]
    CalendarSetFilter {
        panel_id: u64,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    CalendarTracksSelectSlot {
        panel_id: u64,
        start_min: u16,
    },
    // --- Files Browser & Universal File Viewer commands ---
    #[serde(rename_all = "camelCase")]
    FilesNavigateCrumb {
        panel_id: u64,
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    FilesSetPathBarInput {
        panel_id: u64,
        input: String,
    },
    #[serde(rename_all = "camelCase")]
    FilesStepPathCompletion {
        panel_id: u64,
        delta: isize,
    },
    #[serde(rename_all = "camelCase")]
    FilesAcceptPathCompletion {
        panel_id: u64,
        #[serde(default)]
        index: Option<usize>,
    },
    #[serde(rename_all = "camelCase")]
    FilesSubmitPathBar {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    FilesCancelPathBar {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    FilesSetPdfPage {
        panel_id: u64,
        page: usize,
    },
    #[serde(rename_all = "camelCase")]
    FilesSyncPdfVisiblePage {
        panel_id: u64,
        page: usize,
    },
    #[serde(rename_all = "camelCase")]
    FilesPauseMediaOffscreen {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    FilesSeekMedia {
        panel_id: u64,
        position_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    FilesMediaProgress {
        panel_id: u64,
        playing: bool,
        position_ms: u64,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        aspect_w: Option<u32>,
        #[serde(default)]
        aspect_h: Option<u32>,
        #[serde(default)]
        error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    FilesStoragePermissionChanged {
        granted: bool,
    },
    #[serde(rename_all = "camelCase")]
    FilesDropPaths {
        panel_id: u64,
        paths: Vec<String>,
    },
    /// Persists the current Android workspace layout, per-panel UI state, and measured scroll
    /// offsets to local `superapp.db` (`workspace_state`), merging with unconsumed restored
    /// scrolls for unvisited panels.
    #[serde(rename_all = "camelCase")]
    SaveWorkspaceState {
        #[serde(default)]
        panel_scrolls: HashMap<String, HostPanelScrollInput>,
        #[serde(default)]
        locus_camera_dp: HashMap<String, f32>,
        #[serde(default)]
        editor_cursors: HashMap<String, (usize, usize)>,
    },
    /// Marks a panel's restored body or list scroll offset as consumed once Jetpack Compose
    /// has applied it (or the user interacted with that panel).
    #[serde(rename_all = "camelCase")]
    ConsumeRestoredScroll {
        panel_id: u64,
        #[serde(default)]
        body: bool,
        #[serde(default)]
        list_id: Option<String>,
    },
}

fn default_true() -> bool {
    true
}
