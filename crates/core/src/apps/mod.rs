//! Domain applications built from Superapp v2's semantic Universal UI bricks:
//! Mail, Agents, SQL Explorer, and System introspection (`effects`, `history`).
//!
//! Every collection reuses the single universal `ListView`.
//! All side effects are returned as pure `Effect` values for isolated testability.

pub(crate) mod agents;
pub(crate) mod calendar;
mod catalog;
pub(crate) mod custom_panels;
pub(crate) mod files;
pub(crate) mod mail;
pub(crate) mod notes;
pub(crate) mod rss;
mod sql;
mod store;
mod system;
pub(crate) mod terminal;

pub use catalog::{
    LaunchTemplate, launch_catalog, launch_catalog_for_search, launch_catalog_non_threads,
};
pub use sql::{SqlTableLayout, SqlTablesSort};
pub use store::{
    AgentSessionData, DemoStore, MailMessage, MailThreadData, SqlColumnInfo, SqlDesiredQuery,
    SqlExplorerSnapshot, SqlForeignKeyInfo, SqlIndexInfo, SqlRowDetail, SqlRowFieldDetail,
    SqlRowLocator, SqlScalar, SqlTableData, SqlTablePageData, SqlTriggerInfo, SqlValueType,
    format_bytes, parse_sql_row_panel_arg,
};

use std::collections::{HashMap, HashSet};

use crate::agent_model::ContextPillRef;
use crate::calendar_model::{CalendarDraftRecord, RecurrenceScope};
use crate::effects::{Effect, EffectLog};
use crate::files_model::{
    FileCardAttachmentMeta, FileSort, PathBarMode, PickerErrand, ViewerFitMode,
};
use crate::history::NavHistory;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::mail_model::{MailDraftRecord, MailFolder, MailProviderKind};
use crate::notes_model::{
    DocumentUndoStack, NoteSaveStatus, NoteViewMode, NotesScope, SourceStyleSpan,
};
use crate::panel::{LocalUndoStack, PanelAction, PanelId, PanelKey, PanelView, PanelWidth};
use crate::sync_model::SyncSecretHandle;
use crate::ui::{AttachmentChip, Brick, NavTarget, UiDocument};

/// Optimistic local draft state for a Tier-2 custom panel `Input` with a bounded FIFO of
/// pending `onChange` values so delayed JS echoes never overwrite newer user keystrokes while
/// explicit JS resets/transforms still take effect cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomInputDraft {
    pub generation: u64,
    pub value: String,
    pub base: String,
    pub pending_echoes: std::collections::VecDeque<String>,
}

/// Lifecycle state for a persisted `MailDraft` / `CalendarDraft` panel restored from
/// `workspace_state` before its live domain engine hydrates canonical draft records from SQLite.
///
/// Prevents restored draft panels from displaying demo stubs, accepting edits before hydration,
/// or overwriting canonical DB drafts with placeholder fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DraftRestoreState {
    #[default]
    Ready,
    Loading,
    Missing,
}

#[derive(Clone, Debug)]
pub enum PanelState {
    MailInbox {
        folder: MailFolder,
        list: ListState,
    },
    MailThread {
        thread_id: String,
        expanded_msgs: HashMap<String, bool>,
        expanded_quotes: HashSet<String>,
    },
    MailDraft {
        draft: Box<MailDraftRecord>,
        body: LocalUndoStack<String>,
        sent: bool,
        dirty: bool,
        quote_expanded: bool,
        undo_requested: bool,
        restore_state: DraftRestoreState,
    },
    MailAccounts {
        list: ListState,
    },
    AccountDetail {
        account_id: String,
        confirm_disconnect: bool,
    },
    MailAccountSetup {
        provider: MailProviderKind,
        token_or_client_id: String,
        client_secret: String,
        display_name: String,
        enable_mail: bool,
        enable_calendar: bool,
        reconnect_account_id: Option<String>,
        submitted: bool,
    },
    CalendarGrid {
        anchor_date: String,
        explicit_days: Option<u8>,
        selected_event_id: Option<String>,
        filter_text: String,
        filter_focused: bool,
        all_day_expanded: bool,
    },
    CalendarAgenda {
        day_scope: Option<String>,
        list: ListState,
    },
    CalendarMonth {
        year: i32,
        month: u32,
        selected_date: String,
        selected_event_id: Option<String>,
        filter_text: String,
        filter_focused: bool,
    },
    CalendarEvent {
        event_id: String,
        confirm_delete: bool,
        delete_scope: RecurrenceScope,
        delete_notify: bool,
    },
    CalendarDraft {
        draft: Box<CalendarDraftRecord>,
        notes: LocalUndoStack<String>,
        dirty: bool,
        validation_error: Option<String>,
        restore_state: DraftRestoreState,
    },
    CalendarAvailability {
        draft_id: String,
        request_id: Option<String>,
        date: String,
        window_start_min: u16,
        window_end_min: u16,
        duration_mins: u16,
        zone: String,
        selected_start_min: u16,
    },
    CalendarSources {
        list: ListState,
    },
    SqlTables {
        list: ListState,
        show_internal: bool,
        sort: SqlTablesSort,
    },
    SqlQueryView {
        table_name: String,
        list: ListState,
        show_schema: bool,
        schema_user_toggled: bool,
        layout: SqlTableLayout,
        col_offset: usize,
        page_offset: usize,
        order_by: Option<String>,
        order_desc: bool,
    },
    SqlRowInspector {
        table_name: String,
        locator: Option<SqlRowLocator>,
        legacy_row_index: Option<usize>,
        show_empty: bool,
        show_docs: bool,
    },
    AgentSessions { list: ListState },
    AgentConversation {
        session_id: String,
        draft_input: LocalUndoStack<String>,
        model: String,
        pills: Vec<ContextPillRef>,
        picker_open: bool,
        picker_query: String,
        picker_selected: usize,
        expanded_thinking: HashSet<String>,
        expanded_calls: HashSet<String>,
    },
    AgentSettings {
        api_key_input: String,
        default_model: String,
        submitted: bool,
    },
    EffectsLog { list: ListState },
    EffectDetail { effect_id: u64 },
    NavHistoryLog { list: ListState },
    CustomPanelList { list: ListState },
    CustomPanelDetail { slug: String },
    CustomPanel {
        slug: String,
        transient: bool,
        arg: String,
        list_states: HashMap<String, ListState>,
        active_list_id: Option<String>,
        input_drafts: HashMap<String, CustomInputDraft>,
    },
    /// E2EE Device Sync control panel (`system.sync`).
    /// Security invariant: NEVER stores plaintext `pairing_token` or `relay_access_token`;
    /// holds ONLY opaque `SyncSecretHandle`s referencing host-local `Zeroizing` slots!
    SystemSync {
        device_name_input: String,
        relay_url_input: String,
        relay_token_handle: Option<SyncSecretHandle>,
        relay_token_len: usize,
        pairing_token_handle: Option<SyncSecretHandle>,
        pairing_token_len: usize,
        submitted: bool,
        confirm_rotate: bool,
        confirm_disconnect: bool,
    },
    NotesList {
        scope: NotesScope,
        list: ListState,
        confirm_perm_delete_keys: Vec<String>,
        confirm_empty_trash_keys: Vec<String>,
    },
    NotesEditor {
        note_id: String,
        loaded: bool,
        base_revision: Option<String>,
        mode: NoteViewMode,
        undo: DocumentUndoStack,
        dirty: bool,
        save_seq: u64,
        acked_seq: u64,
        save_status: NoteSaveStatus,
        trashed: bool,
        permanently_deleted: bool,
        not_found_transient: bool,
        conflict_remote: Option<(String, String)>,
        confirm_perm_delete_rev: Option<String>,
        cached_spans_text: String,
        cached_spans: Vec<SourceStyleSpan>,
        last_restored_cursor: Option<(usize, usize)>,
        restored_cursor_epoch: u64,
    },
    /// Local ephemeral PTY terminal panel (`terminal.session`).
    Terminal {
        session_id: String,
        cwd: Option<String>,
        find_open: bool,
        find_query: String,
        find_focused: bool,
        demo_lines: Vec<String>,
        demo_exited: bool,
    },
    // --- RSS Reader Panels ---
    RssArticles {
        is_root_queue: bool,
        list: ListState,
    },
    RssArticle {
        article_id: String,
        unavailable: bool,
    },
    RssFeeds {
        list: ListState,
    },
    RssAddFeed {
        url_input: String,
        status: String,
        error: String,
        submitted: bool,
        choices: Vec<crate::rss_model::RssDiscoveredFeed>,
        choices_list: ListState,
    },
    RssImport {
        input: String,
        status: String,
        error: String,
        submitted: bool,
    },
    /// Directory browser panel (`files.dir`).
    FilesDir {
        dir_path: String,
        list: ListState,
        sort: FileSort,
        show_hidden: bool,
        path_bar: PathBarMode,
        status_message: Option<String>,
        status_is_error: bool,
        pick_asker_id: Option<u64>,
        pick_errand: Option<PickerErrand>,
        request_seq: u64,
        path_bar_seq: u64,
        loaded_rev: u64,
        is_preview_child: bool,
    },
    /// Universal file inspector & viewer panel (`files.card` — disk files, picker preview, mail attachments).
    FilesCard {
        path: String,
        attachment: Option<FileCardAttachmentMeta>,
        raw_markdown: bool,
        fit_mode: ViewerFitMode,
        current_page: usize,
        pdf_scroll_seq: u64,
        path_bar: PathBarMode,
        status_message: Option<String>,
        status_is_error: bool,
        pick_asker_id: Option<u64>,
        pick_errand: Option<PickerErrand>,
        playing: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        aspect_ratio: Option<(u32, u32)>,
        media_error: Option<String>,
        copy_progress: Option<String>,
        request_seq: u64,
        loaded_rev: u64,
    },
}

#[derive(Clone, Debug)]
pub struct PanelInstance {
    pub id: PanelId,
    pub key: PanelKey,
    pub max_width: PanelWidth,
    pub state: PanelState,
}

#[derive(Clone, Debug)]
pub struct ActionOutcome {
    pub effect_action: ActionEffect,
    pub emitted: Vec<Effect>,
}

impl ActionOutcome {
    pub fn none() -> Self {
        Self {
            effect_action: ActionEffect::None,
            emitted: Vec::new(),
        }
    }

    pub fn with_effect(mut self, effect: Effect) -> Self {
        self.emitted.push(effect);
        self
    }

    pub fn open_child(target: NavTarget, preview: bool) -> Self {
        Self {
            effect_action: ActionEffect::OpenChild { target, preview },
            emitted: Vec::new(),
        }
    }

    pub fn advance_preview(next_target: Option<NavTarget>) -> Self {
        Self {
            effect_action: ActionEffect::AdvancePreview(next_target),
            emitted: Vec::new(),
        }
    }

    pub fn item_removed(key: impl Into<String>) -> Self {
        Self {
            effect_action: ActionEffect::ItemRemoved { key: key.into() },
            emitted: Vec::new(),
        }
    }

    pub fn item_mutated(key: impl Into<String>) -> Self {
        Self {
            effect_action: ActionEffect::ItemMutated { key: key.into() },
            emitted: Vec::new(),
        }
    }

    pub fn close_self() -> Self {
        Self {
            effect_action: ActionEffect::CloseSelf,
            emitted: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ActionEffect {
    None,
    OpenChild { target: NavTarget, preview: bool },
    /// List panel archived/deleted row(s): advance any open child preview to `Option<NavTarget>`.
    AdvancePreview(Option<NavTarget>),
    /// Child panel archived/deleted its own item: advance parent list & preview/focused child in `last_move_dir`.
    ItemRemoved { key: String },
    /// Child panel mutated its item in-place (e.g. read/star): gently retain row in filtered parent list.
    ItemMutated { key: String },
    CloseSelf,
    RetryEffect(u64),
    RetryAllFailedEffects,
    SimulateSyncError,
    JumpHistory(usize),
    NavBack,
    NavForward,
}

pub(crate) fn sql_escape(s: &str) -> String {
    s.replace('\'', "''")
}

pub(crate) fn dedup_preserve_order(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&item)) {
            out.push(item);
        }
    }
    out
}

pub(crate) fn empty_panel_view(panel: &PanelInstance, title: &str) -> PanelView {
    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Empty".into(),
        eyebrow: "PANEL".into(),
        title: title.into(),
        about: title.into(),
        max_width: panel.max_width,
        document: UiDocument::default(),
        actions: Vec::new(),
        sql_queries: Vec::new(),
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

impl PanelInstance {
    pub fn from_key(id: PanelId, key: PanelKey, store: &DemoStore) -> Self {
        let (max_width, state) = match key.kind.as_str() {
            "mail.inbox"
            | "mail.thread"
            | "mail.draft"
            | "mail.accounts"
            | "mail.account_setup"
            | "accounts.list"
            | "accounts.detail"
            | "accounts.setup" => mail::from_key(&key, store),
            "notes.list" | "notes.editor" => notes::from_key(&key, store),
            "calendar.grid"
            | "calendar.agenda"
            | "calendar.month"
            | "calendar.event"
            | "calendar.draft"
            | "calendar.availability"
            | "calendar.sources" => calendar::from_key(&key, store),
            "rss.articles" | "rss.article" | "rss.feeds" | "rss.add_feed" | "rss.import" => {
                rss::from_key(&key, store)
            }
            "sql.tables" | "sql.query" | "sql.row" => sql::from_key(&key, store),
            "agent.sessions" | "agent.session" | "agent.settings" => agents::from_key(&key, store),
            "system.effects" | "system.effect_detail" | "system.history" | "system.sync" => {
                system::from_key(&key, store)
            }
            "terminal.session" => terminal::from_key(&key, store),
            "files.dir" | "files.card" => files::from_key(&key, store),
            k if k.starts_with("custom.") => custom_panels::from_key(&key, store),
            _ => (
                PanelWidth::new(5),
                PanelState::SqlQueryView {
                    table_name: key.display(),
                    list: ListState::new("unknown", "Filter"),
                    show_schema: false,
                    schema_user_toggled: false,
                    layout: SqlTableLayout::Auto,
                    col_offset: 0,
                    page_offset: 0,
                    order_by: None,
                    order_desc: false,
                },
            ),
        };

        Self {
            id,
            key,
            max_width,
            state,
        }
    }

    /// Lightweight title resolver that avoids full `ListView` projection & `UiDocument` allocation.
    pub fn title(&self, store: &DemoStore, effects: &EffectLog) -> String {
        match &self.state {
            PanelState::MailInbox { .. }
            | PanelState::MailThread { .. }
            | PanelState::MailDraft { .. }
            | PanelState::MailAccounts { .. }
            | PanelState::AccountDetail { .. }
            | PanelState::MailAccountSetup { .. } => mail::panel_title(&self.state, store),
            PanelState::NotesList { .. } | PanelState::NotesEditor { .. } => {
                notes::panel_title(&self.state, store)
            }
            PanelState::CalendarGrid { .. }
            | PanelState::CalendarAgenda { .. }
            | PanelState::CalendarMonth { .. }
            | PanelState::CalendarEvent { .. }
            | PanelState::CalendarDraft { .. }
            | PanelState::CalendarAvailability { .. }
            | PanelState::CalendarSources { .. } => calendar::panel_title(&self.state, store),
            PanelState::RssArticles { .. }
            | PanelState::RssArticle { .. }
            | PanelState::RssFeeds { .. }
            | PanelState::RssAddFeed { .. }
            | PanelState::RssImport { .. } => rss::panel_title(&self.state, store),
            PanelState::SqlTables { .. } => "tables".into(),
            PanelState::SqlQueryView { table_name, .. } => {
                if store.sql_tables.iter().any(|t| t.name == *table_name) {
                    table_name.clone()
                } else {
                    "Table not found".into()
                }
            }
            PanelState::SqlRowInspector {
                table_name,
                locator,
                legacy_row_index,
                ..
            } => sql::row_panel_title(table_name, locator.as_ref(), *legacy_row_index, store),
            PanelState::AgentSessions { .. }
            | PanelState::AgentConversation { .. }
            | PanelState::AgentSettings { .. } => agents::panel_title(&self.state, store),
            PanelState::EffectsLog { .. } => "effects".into(),
            PanelState::NavHistoryLog { .. } => "navigation history".into(),
            PanelState::SystemSync { .. } => "device sync".into(),
            PanelState::EffectDetail { effect_id } => {
                if effects.record_by_id(*effect_id).is_some() {
                    format!("effect #{}", effect_id)
                } else {
                    "Effect not found".into()
                }
            }
            PanelState::CustomPanelList { .. }
            | PanelState::CustomPanelDetail { .. }
            | PanelState::CustomPanel { .. } => custom_panels::panel_title(self, store),
            PanelState::Terminal { .. } => terminal::panel_title(&self.state, store),
            PanelState::FilesDir { .. } | PanelState::FilesCard { .. } => {
                files::panel_title(&self.state, store)
            }
        }
    }

    pub fn context_sections(&self, store: &DemoStore) -> Vec<crate::panel::PanelContextSection> {
        match &self.state {
            PanelState::Terminal { .. } => terminal::context_sections(self, store),
            _ => Vec::new(),
        }
    }

    // -------------------------------------------------------------------------
    // Unified Reusable ListView Interface (EVERY collection shares this)
    // -------------------------------------------------------------------------

    pub fn list_state(&self) -> Option<&ListState> {
        match &self.state {
            PanelState::MailInbox { list, .. }
            | PanelState::MailAccounts { list }
            | PanelState::NotesList { list, .. }
            | PanelState::CalendarAgenda { list, .. }
            | PanelState::CalendarSources { list }
            | PanelState::RssArticles { list, .. }
            | PanelState::RssFeeds { list }
            | PanelState::SqlTables { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list }
            | PanelState::NavHistoryLog { list }
            | PanelState::CustomPanelList { list }
            | PanelState::FilesDir { list, .. } => Some(list),
            PanelState::RssAddFeed {
                choices,
                choices_list,
                ..
            } if !choices.is_empty() => Some(choices_list),
            PanelState::SqlQueryView {
                list, show_schema, ..
            } if !*show_schema => Some(list),
            PanelState::CustomPanel {
                list_states,
                active_list_id,
                ..
            } => active_list_id
                .as_ref()
                .and_then(|id| list_states.get(id)),
            _ => None,
        }
    }

    pub fn list_state_mut(&mut self) -> Option<&mut ListState> {
        match &mut self.state {
            PanelState::MailInbox { list, .. }
            | PanelState::MailAccounts { list }
            | PanelState::NotesList { list, .. }
            | PanelState::CalendarAgenda { list, .. }
            | PanelState::CalendarSources { list }
            | PanelState::RssArticles { list, .. }
            | PanelState::RssFeeds { list }
            | PanelState::SqlTables { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list }
            | PanelState::NavHistoryLog { list }
            | PanelState::CustomPanelList { list }
            | PanelState::FilesDir { list, .. } => Some(list),
            PanelState::RssAddFeed {
                choices,
                choices_list,
                ..
            } if !choices.is_empty() => Some(choices_list),
            PanelState::SqlQueryView {
                list, show_schema, ..
            } if !*show_schema => Some(list),
            PanelState::CustomPanel {
                list_states,
                active_list_id,
                ..
            } => active_list_id
                .as_ref()
                .and_then(|id| list_states.get_mut(id)),
            _ => None,
        }
    }

    /// Switches the active `ListView` inside a multi-list `PanelState::CustomPanel`, blurring
    /// any previously focused filter in another list on the same panel. Returns `false` if the
    /// requested `list_id` does not exist in this custom panel (preventing misfires onto list A).
    pub fn activate_custom_list(&mut self, list_id: &str) -> bool {
        let PanelState::CustomPanel {
            list_states,
            active_list_id,
            ..
        } = &mut self.state
        else {
            return true;
        };
        if !list_states.contains_key(list_id) {
            return false;
        }
        if active_list_id.as_deref() != Some(list_id) {
            for (id, ls) in list_states.iter_mut() {
                if id != list_id && ls.filter_focused {
                    ls.blur_filter();
                }
            }
            *active_list_id = Some(list_id.to_string());
        }
        true
    }

    /// Blurs all focused `ListView` filter bars on this panel (including every list in a multi-list
    /// custom panel).
    pub fn blur_all_filters(&mut self) -> bool {
        if let PanelState::CustomPanel { list_states, .. } = &mut self.state {
            let mut blurred = false;
            for ls in list_states.values_mut() {
                if ls.filter_focused {
                    ls.blur_filter();
                    blurred = true;
                }
            }
            return blurred;
        }
        if let PanelState::CalendarGrid { filter_focused, .. }
        | PanelState::CalendarMonth { filter_focused, .. } = &mut self.state
            && *filter_focused
        {
            *filter_focused = false;
            return true;
        }
        if let Some(ls) = self.list_state_mut()
            && ls.filter_focused
        {
            ls.blur_filter();
            return true;
        }
        false
    }

    pub fn list_source(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> Option<(Vec<ListRow>, Vec<FilterTagDef>)> {
        match &self.state {
            PanelState::MailInbox { folder, list } => {
                Some(mail::inbox_list_source(*folder, &list.filter_text, store))
            }
            PanelState::MailAccounts { .. } => Some(mail::accounts_list_source(store)),
            PanelState::NotesList { scope, list, .. } => {
                Some(notes::list_source(self.id.0, *scope, &list.filter_text, store))
            }
            PanelState::CalendarAgenda { day_scope, list } => Some(calendar::agenda_list_source(
                day_scope.as_deref(),
                &list.filter_text,
                store,
            )),
            PanelState::CalendarSources { .. } => Some(calendar::sources_list_source(store)),
            PanelState::RssArticles { list, .. } => {
                Some(rss::articles_list_source(&list.filter_text, store))
            }
            PanelState::RssFeeds { .. } => Some(rss::feeds_list_source(store)),
            PanelState::RssAddFeed { choices, .. } if !choices.is_empty() => {
                Some(rss::discovery_choices_list_source(choices))
            }
            PanelState::SqlTables {
                show_internal,
                sort,
                ..
            } => Some(sql::tables_list_source(*show_internal, *sort, store)),
            PanelState::SqlQueryView {
                table_name,
                list,
                show_schema,
                layout,
                col_offset,
                ..
            } if !*show_schema => Some(sql::query_list_source(
                self.id.0,
                table_name,
                &list.filter_text,
                *layout,
                self.max_width.units(),
                *col_offset,
                store,
            )),
            PanelState::AgentSessions { list } => {
                Some(agents::sessions_list_source(store, &list.filter_text))
            }
            PanelState::EffectsLog { .. } => Some(system::effects_list_source(effects)),
            PanelState::NavHistoryLog { .. } => Some(system::history_list_source(history)),
            PanelState::CustomPanelList { .. } => Some(custom_panels::panels_list_source(store)),
            PanelState::CustomPanel { active_list_id, .. } => {
                custom_panels::custom_panel_list_source(self.id.0, active_list_id.as_deref(), store)
            }
            PanelState::FilesDir {
                dir_path,
                list,
                sort,
                show_hidden,
                pick_asker_id,
                ..
            } => Some(files::dir_list_source(
                dir_path,
                *sort,
                *show_hidden,
                &list.filter_text,
                *pick_asker_id,
                store,
            )),
            _ => None,
        }
    }

    pub fn is_filter_focused(&self) -> bool {
        if let PanelState::CalendarGrid { filter_focused, .. }
        | PanelState::CalendarMonth { filter_focused, .. } = &self.state
        {
            return *filter_focused;
        }
        self.list_state().is_some_and(|l| l.filter_focused)
    }

    pub fn is_editable(&self) -> bool {
        match &self.state {
            PanelState::MailDraft {
                sent: false,
                restore_state: DraftRestoreState::Ready,
                ..
            }
            | PanelState::AgentConversation { .. }
            | PanelState::NotesEditor {
                loaded: true,
                mode: NoteViewMode::Source,
                trashed: false,
                permanently_deleted: false,
                not_found_transient: false,
                ..
            } => true,
            PanelState::CalendarDraft {
                draft,
                restore_state,
                ..
            } => *restore_state == DraftRestoreState::Ready && !draft.is_locked(),
            PanelState::FilesDir { path_bar, .. } | PanelState::FilesCard { path_bar, .. } => {
                !matches!(path_bar, PathBarMode::Breadcrumbs)
            }
            _ => false,
        }
    }

    pub fn supports_local_undo(&self) -> bool {
        match &self.state {
            PanelState::MailDraft {
                sent: false,
                restore_state: DraftRestoreState::Ready,
                ..
            }
            | PanelState::AgentConversation { .. }
            | PanelState::NotesEditor {
                loaded: true,
                mode: NoteViewMode::Source,
                trashed: false,
                permanently_deleted: false,
                not_found_transient: false,
                ..
            }
            | PanelState::FilesDir {
                pick_asker_id: None,
                ..
            }
            | PanelState::FilesCard {
                pick_asker_id: None,
                attachment: None,
                ..
            } => true,
            PanelState::CalendarDraft {
                draft,
                restore_state,
                ..
            } => *restore_state == DraftRestoreState::Ready && !draft.is_locked(),
            _ => false,
        }
    }

    pub fn editor_text(&self) -> Option<&str> {
        match &self.state {
            PanelState::MailDraft { body, .. } => Some(body.current().as_str()),
            PanelState::CalendarDraft { notes, .. } => Some(notes.current().as_str()),
            PanelState::AgentConversation { draft_input, .. } => Some(draft_input.current().as_str()),
            PanelState::NotesEditor { undo, .. } => Some(undo.current_text()),
            _ => None,
        }
    }

    pub fn set_editor_text(&mut self, next: String) -> bool {
        match &mut self.state {
            PanelState::MailDraft {
                draft,
                body,
                sent,
                dirty,
                restore_state,
                ..
            } if !*sent && *restore_state == DraftRestoreState::Ready => {
                body.commit(next);
                draft.body_plain = body.current().clone();
                *dirty = true;
                true
            }
            PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                restore_state,
                ..
            } if *restore_state == DraftRestoreState::Ready && !draft.is_locked() => {
                notes.commit(next);
                draft.form.notes = notes.current().clone();
                *dirty = true;
                true
            }
            PanelState::AgentConversation { draft_input, .. } => {
                draft_input.commit(next);
                true
            }
            // NotesEditor edits must go through `ShellState::edit_note_text_with_cursor` so
            // monotonic save sequences, peer-panel sync, and `Effect::NotesSaveBody` never bypass.
            _ => false,
        }
    }

    pub fn set_form_field(&mut self, field_id: &str, value: String) -> bool {
        match &mut self.state {
            PanelState::MailDraft {
                draft,
                sent,
                dirty,
                restore_state,
                ..
            } if !*sent && *restore_state == DraftRestoreState::Ready => match field_id {
                "to" => {
                    draft.to = value;
                    *dirty = true;
                    true
                }
                "cc" => {
                    draft.cc = value;
                    *dirty = true;
                    true
                }
                "subject" => {
                    draft.subject = value;
                    *dirty = true;
                    true
                }
                _ => false,
            },
            PanelState::MailAccountSetup {
                provider,
                token_or_client_id,
                client_secret,
                display_name,
                submitted,
                ..
            } => match field_id {
                "token" => {
                    *token_or_client_id = value;
                    *submitted = false;
                    true
                }
                "client_id" => {
                    if *provider == MailProviderKind::Gmail
                        && let Some((parsed_id, parsed_secret)) =
                            mail::parse_google_oauth_client_json(&value)
                    {
                        *token_or_client_id = parsed_id;
                        if let Some(sec) = parsed_secret {
                            *client_secret = sec;
                        }
                    } else {
                        *token_or_client_id = value;
                    }
                    *submitted = false;
                    true
                }
                "client_secret" => {
                    *client_secret = value;
                    *submitted = false;
                    true
                }
                "display_name" => {
                    *display_name = value;
                    *submitted = false;
                    true
                }
                _ => false,
            },
            PanelState::AgentSettings {
                api_key_input,
                submitted,
                ..
            } => match field_id {
                "api_key" => {
                    *api_key_input = value;
                    *submitted = false;
                    true
                }
                _ => false,
            },
            PanelState::SystemSync {
                device_name_input,
                relay_url_input,
                submitted,
                ..
            } => match field_id {
                "device_name" => {
                    *device_name_input = value;
                    *submitted = false;
                    true
                }
                "relay_url" => {
                    *relay_url_input = value;
                    *submitted = false;
                    true
                }
                // Secret fields ("relay_token", "pairing_token") MUST go through
                // `set_sync_secret_handle` so plaintext secrets NEVER enter `PanelState`!
                _ => false,
            },
            PanelState::CalendarDraft { .. } | PanelState::CalendarAvailability { .. } => {
                calendar::set_form_field(&mut self.state, field_id, value)
            }
            PanelState::RssAddFeed {
                url_input,
                error,
                submitted,
                ..
            } => match field_id {
                "url" => {
                    *url_input = value;
                    error.clear();
                    *submitted = false;
                    true
                }
                _ => false,
            },
            PanelState::RssImport {
                input,
                error,
                submitted,
                ..
            } => match field_id {
                "input" => {
                    *input = value;
                    error.clear();
                    *submitted = false;
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn toggle_form_field(&mut self, field_id: &str) -> (bool, Option<&'static str>) {
        match &mut self.state {
            PanelState::MailAccountSetup {
                enable_mail,
                enable_calendar,
                submitted,
                ..
            } => match field_id {
                "setup_enable_mail" => {
                    *enable_mail = !*enable_mail;
                    *submitted = false;
                    (true, None)
                }
                "setup_enable_calendar" => {
                    *enable_calendar = !*enable_calendar;
                    *submitted = false;
                    (true, None)
                }
                _ => (false, None),
            },
            PanelState::AccountDetail { .. } => match field_id {
                "svc_mail" => (true, Some("account_detail.toggle_mail")),
                "svc_calendar" => (true, Some("account_detail.toggle_calendar")),
                _ => (false, None),
            },
            PanelState::CalendarEvent { .. } | PanelState::CalendarDraft { .. } => {
                (calendar::toggle_form_field(&mut self.state, field_id), None)
            }
            _ => (false, None),
        }
    }

    /// Updates an opaque secret handle & masked bullet count on `PanelState::SystemSync`.
    /// Never stores raw secret bytes inside `PanelState`.
    pub fn set_sync_secret_handle(
        &mut self,
        field_id: &str,
        handle: Option<SyncSecretHandle>,
        char_len: usize,
    ) -> bool {
        let PanelState::SystemSync {
            relay_token_handle,
            relay_token_len,
            pairing_token_handle,
            pairing_token_len,
            submitted,
            ..
        } = &mut self.state
        else {
            return false;
        };
        match field_id {
            "relay_token" => {
                *relay_token_handle = handle;
                *relay_token_len = char_len;
                *submitted = false;
                true
            }
            "pairing_token" => {
                *pairing_token_handle = handle;
                *pairing_token_len = char_len;
                *submitted = false;
                true
            }
            _ => false,
        }
    }

    pub fn select_form_option(
        &mut self,
        field_id: &str,
        value: &str,
        store: &DemoStore,
    ) -> (bool, Option<Effect>) {
        if let PanelState::AgentSettings {
            default_model,
            submitted,
            ..
        } = &mut self.state
            && field_id == "default_model"
        {
            *default_model = value.to_string();
            *submitted = false;
            return (true, None);
        }
        if matches!(
            self.state,
            PanelState::CalendarEvent { .. }
                | PanelState::CalendarDraft { .. }
                | PanelState::CalendarAvailability { .. }
        ) {
            return (
                calendar::select_form_option(&mut self.state, field_id, value),
                None,
            );
        }
        if field_id != "from" {
            return (false, None);
        }
        if let PanelState::MailDraft {
            draft,
            sent,
            dirty,
            restore_state,
            ..
        } = &mut self.state
            && !*sent
            && *restore_state == DraftRestoreState::Ready
            && let Some(alias) = store.mail.all_aliases().find(|a| a.id == value)
        {
            let mut orphan_effect = None;
            if !draft.account_id.is_empty() && draft.account_id != alias.account_id {
                let old_account_id = draft.account_id.clone();
                if let Some(old_remote_id) = draft.remote_draft_id.take()
                    && store.mail_live_mode
                {
                    orphan_effect = Some(Effect::MailDiscardDraft {
                        account_id: old_account_id,
                        draft_id: format!("switched-account-{old_remote_id}"),
                        remote_draft_id: Some(old_remote_id),
                    });
                }
                draft.remote_thread_id = None;
                draft.thread_id = None;
            }
            draft.account_id = alias.account_id.clone();
            draft.alias_id = alias.id.clone();
            draft.from_address = alias.email.clone();
            draft.from_name = alias.display_name.clone();
            *dirty = true;
            return (true, orphan_effect);
        }
        (false, None)
    }

    pub fn remove_draft_attachment(&mut self, attachment_id: &str) -> bool {
        if let PanelState::MailDraft {
            draft,
            sent,
            dirty,
            restore_state,
            ..
        } = &mut self.state
            && !*sent
            && *restore_state == DraftRestoreState::Ready
        {
            let before = draft.attachments.len();
            draft.attachments.retain(|a| a.id != attachment_id);
            if draft.attachments.len() != before {
                draft.forwarding_attachments_pending = draft
                    .attachments
                    .iter()
                    .any(|a| !a.downloaded || a.local_path.is_none());
                *dirty = true;
                return true;
            }
        }
        false
    }

    pub fn add_draft_attachment(&mut self, chip: AttachmentChip) -> bool {
        if let PanelState::MailDraft {
            draft,
            sent,
            dirty,
            restore_state,
            ..
        } = &mut self.state
            && !*sent
            && *restore_state == DraftRestoreState::Ready
        {
            draft.attachments.push(chip);
            *dirty = true;
            return true;
        }
        false
    }

    pub fn toggle_feed_entry(&mut self, message_id: &str, default_open: bool) -> bool {
        if let PanelState::MailThread { expanded_msgs, .. } = &mut self.state {
            let current = expanded_msgs
                .get(message_id)
                .copied()
                .unwrap_or(default_open);
            expanded_msgs.insert(message_id.to_string(), !current);
            return true;
        }
        false
    }

    pub fn toggle_rich_quote(&mut self, quote_key: &str) -> bool {
        match &mut self.state {
            PanelState::MailThread {
                expanded_quotes, ..
            } => {
                if !expanded_quotes.remove(quote_key) {
                    expanded_quotes.insert(quote_key.to_string());
                }
                true
            }
            PanelState::MailDraft {
                draft,
                quote_expanded,
                ..
            } if draft.quoted.kind != crate::mail_model::QuotedKind::None => {
                *quote_expanded = !*quote_expanded;
                true
            }
            _ => false,
        }
    }

    pub fn local_undo(&mut self) -> bool {
        match &mut self.state {
            PanelState::MailDraft {
                draft,
                body,
                sent,
                dirty,
                restore_state,
                ..
            } if !*sent && *restore_state == DraftRestoreState::Ready => {
                if body.undo() {
                    draft.body_plain = body.current().clone();
                    *dirty = true;
                    true
                } else {
                    false
                }
            }
            PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                restore_state,
                ..
            } if *restore_state == DraftRestoreState::Ready && !draft.is_locked() => {
                if notes.undo() {
                    draft.form.notes = notes.current().clone();
                    *dirty = true;
                    true
                } else {
                    false
                }
            }
            PanelState::AgentConversation { draft_input, .. } => draft_input.undo(),
            _ => false,
        }
    }

    pub fn local_redo(&mut self) -> bool {
        match &mut self.state {
            PanelState::MailDraft {
                draft,
                body,
                sent,
                dirty,
                restore_state,
                ..
            } if !*sent && *restore_state == DraftRestoreState::Ready => {
                if body.redo() {
                    draft.body_plain = body.current().clone();
                    *dirty = true;
                    true
                } else {
                    false
                }
            }
            PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                restore_state,
                ..
            } if *restore_state == DraftRestoreState::Ready && !draft.is_locked() => {
                if notes.redo() {
                    draft.form.notes = notes.current().clone();
                    *dirty = true;
                    true
                } else {
                    false
                }
            }
            PanelState::AgentConversation { draft_input, .. } => draft_input.redo(),
            _ => false,
        }
    }

    pub fn move_selection(
        &mut self,
        delta: isize,
        extend_marks: bool,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects, history)?;
        self.list_state_mut()?
            .step_cursor(delta, extend_marks, &rows, &tags)
    }

    pub fn select_list_key(
        &mut self,
        row_key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects, history)?;
        self.list_state_mut()?
            .select_by_key(row_key, shift_range, cmd_toggle, &rows, &tags)
    }

    pub fn current_selection_target(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects, history)?;
        self.list_state()?.cursor_target(&rows, &tags)
    }

    pub fn execute_action(
        &mut self,
        action_id: &str,
        store: &mut DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> ActionOutcome {
        let w = self.max_width.units();
        self.execute_action_with_width(action_id, store, effects, history, w)
    }

    pub fn execute_action_with_width(
        &mut self,
        action_id: &str,
        store: &mut DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
        effective_width_units: u8,
    ) -> ActionOutcome {
        match action_id {
            "width.narrow" => {
                self.max_width = PanelWidth::new(self.max_width.units().saturating_sub(2));
                return ActionOutcome::none();
            }
            "width.widen" => {
                self.max_width = PanelWidth::new(self.max_width.units().saturating_add(2));
                return ActionOutcome::none();
            }
            "list.filter" => {
                if let Some(ls) = self.list_state_mut() {
                    ls.focus_filter();
                }
                return ActionOutcome::none();
            }
            "list.mark_all" => {
                if let Some((rows, tags)) = self.list_source(store, effects, history)
                    && let Some(ls) = self.list_state_mut()
                {
                    ls.toggle_mark_all_matching(&rows, &tags);
                }
                return ActionOutcome::none();
            }
            "list.clear_marks" => {
                if let Some(ls) = self.list_state_mut() {
                    ls.clear_marks();
                }
                return ActionOutcome::none();
            }
            "list.open" => {
                if let Some(target) = self.current_selection_target(store, effects, history) {
                    return ActionOutcome::open_child(target, false);
                }
                if matches!(self.state, PanelState::CustomPanel { .. }) {
                    return custom_panels::execute_action(self, action_id, store);
                }
                return ActionOutcome::none();
            }
            "draft.undo" => {
                self.local_undo();
                return ActionOutcome::none();
            }
            "draft.redo" => {
                self.local_redo();
                return ActionOutcome::none();
            }
            _ => {}
        }

        match &self.state {
            PanelState::MailInbox { .. }
            | PanelState::MailThread { .. }
            | PanelState::MailDraft { .. }
            | PanelState::MailAccounts { .. }
            | PanelState::AccountDetail { .. }
            | PanelState::MailAccountSetup { .. } => mail::execute_action(self, action_id, store),
            PanelState::NotesList { .. } | PanelState::NotesEditor { .. } => {
                notes::execute_action(self, action_id, store)
            }
            PanelState::CalendarGrid { .. }
            | PanelState::CalendarAgenda { .. }
            | PanelState::CalendarMonth { .. }
            | PanelState::CalendarEvent { .. }
            | PanelState::CalendarDraft { .. }
            | PanelState::CalendarAvailability { .. }
            | PanelState::CalendarSources { .. } => {
                calendar::run_action(self, action_id, store, effective_width_units)
            }
            PanelState::AgentSessions { .. }
            | PanelState::AgentConversation { .. }
            | PanelState::AgentSettings { .. } => agents::execute_action(self, action_id, store),
            PanelState::EffectsLog { .. }
            | PanelState::EffectDetail { .. }
            | PanelState::NavHistoryLog { .. }
            | PanelState::SystemSync { .. } => {
                system::execute_action(self, action_id, store, effects, history)
            }
            PanelState::SqlTables { .. }
            | PanelState::SqlQueryView { .. }
            | PanelState::SqlRowInspector { .. } => {
                sql::execute_action(self, action_id, store, effective_width_units)
            }
            PanelState::CustomPanelList { .. }
            | PanelState::CustomPanelDetail { .. }
            | PanelState::CustomPanel { .. } => {
                custom_panels::execute_action(self, action_id, store)
            }
            PanelState::Terminal { .. } => terminal::execute_action(self, action_id, store),
            PanelState::RssArticles { .. }
            | PanelState::RssArticle { .. }
            | PanelState::RssFeeds { .. }
            | PanelState::RssAddFeed { .. }
            | PanelState::RssImport { .. } => rss::execute_action(self, action_id, store),
            PanelState::FilesDir { .. } | PanelState::FilesCard { .. } => {
                files::run_action(self, action_id, store)
            }
        }
    }

    pub fn render_view(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
    ) -> PanelView {
        self.render_view_with_width(store, effects, history, self.max_width.units())
    }

    pub fn render_view_with_width(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
        history: &NavHistory,
        effective_width_units: u8,
    ) -> PanelView {
        let mut view = match &self.state {
            PanelState::MailInbox { .. }
            | PanelState::MailThread { .. }
            | PanelState::MailDraft { .. }
            | PanelState::MailAccounts { .. }
            | PanelState::AccountDetail { .. }
            | PanelState::MailAccountSetup { .. } => mail::render_view(self, store),
            PanelState::NotesList { .. } | PanelState::NotesEditor { .. } => {
                notes::render_view(self, store)
            }
            PanelState::CalendarGrid { .. }
            | PanelState::CalendarAgenda { .. }
            | PanelState::CalendarMonth { .. }
            | PanelState::CalendarEvent { .. }
            | PanelState::CalendarDraft { .. }
            | PanelState::CalendarAvailability { .. }
            | PanelState::CalendarSources { .. } => {
                calendar::view(self, store, effective_width_units)
            }
            PanelState::SqlTables { .. }
            | PanelState::SqlQueryView { .. }
            | PanelState::SqlRowInspector { .. } => {
                sql::render_view(self, store, effective_width_units)
            }
            PanelState::AgentSessions { .. }
            | PanelState::AgentConversation { .. }
            | PanelState::AgentSettings { .. } => agents::render_view(self, store),
            PanelState::EffectsLog { .. }
            | PanelState::EffectDetail { .. }
            | PanelState::NavHistoryLog { .. }
            | PanelState::SystemSync { .. } => system::render_view(self, store, effects, history),
            PanelState::CustomPanelList { .. }
            | PanelState::CustomPanelDetail { .. }
            | PanelState::CustomPanel { .. } => custom_panels::render_view(self, store),
            PanelState::Terminal { .. } => terminal::render_view(self, store),
            PanelState::RssArticles { .. }
            | PanelState::RssArticle { .. }
            | PanelState::RssFeeds { .. }
            | PanelState::RssAddFeed { .. }
            | PanelState::RssImport { .. } => rss::render_view(self, store),
            PanelState::FilesDir { .. } | PanelState::FilesCard { .. } => {
                files::render(self, store)
            }
        };

        // Ensure every ListView panel exposes `Clear (N)` (`Esc`) whenever live rows are marked
        // in its active list.
        let active_list_id = self.list_state().map(|l| l.id.as_str());
        let marked = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) if active_list_id.is_none_or(|id| vm.id == id) => {
                    Some(vm.marked_count)
                }
                _ => None,
            })
            .unwrap_or(0);
        if marked > 0 && !view.actions.iter().any(|a| a.id == "list.clear_marks") {
            view.actions.push(
                PanelAction::new("list.clear_marks", format!("Clear ({})", marked)).shortcut("Esc"),
            );
        }

        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sent_mail_draft_is_strictly_immutable() {
        let mut store = DemoStore::seeded();
        let effects = EffectLog::default();
        let history = NavHistory::new();
        let mut draft = PanelInstance::from_key(
            PanelId(1),
            PanelKey::new("mail.draft", "thr-101"),
            &store,
        );
        assert!(draft.is_editable());
        assert!(draft.supports_local_undo());

        draft.execute_action("draft.append_bullet", &mut store, &effects, &history);
        let body_before_send = draft.editor_text().unwrap().to_string();

        let send1 = draft.execute_action("draft.send", &mut store, &effects, &history);
        assert_eq!(send1.emitted.len(), 1);
        assert!(!draft.is_editable());
        assert!(!draft.supports_local_undo());

        // Second send must NOT emit a duplicate effect
        let send2 = draft.execute_action("draft.send", &mut store, &effects, &history);
        assert!(send2.emitted.is_empty());

        // Append, set_editor_text, and local_undo/redo must all be rejected
        draft.execute_action("draft.append_bullet", &mut store, &effects, &history);
        assert!(!draft.set_editor_text("mutated".into()));
        assert!(!draft.local_undo());
        assert!(!draft.local_redo());
        assert_eq!(draft.editor_text().unwrap(), body_before_send);
    }

    #[test]
    fn unknown_keys_and_extreme_sql_row_indices_never_panic_or_silently_fallback() {
        let store = DemoStore::seeded();
        let effects = EffectLog::default();
        let history = NavHistory::new();

        let bad_row = PanelInstance::from_key(
            PanelId(10),
            PanelKey::new("sql.row", format!("mail_threads:{}", usize::MAX)),
            &store,
        );
        let row_view = bad_row.render_view(&store, &effects, &history);
        assert_eq!(row_view.title, "Row not found");

        let bad_query = PanelInstance::from_key(
            PanelId(11),
            PanelKey::new("sql.query", "nonexistent_table"),
            &store,
        );
        let q_view = bad_query.render_view(&store, &effects, &history);
        assert_eq!(q_view.title, "Table not found");

        let unknown = PanelInstance::from_key(
            PanelId(12),
            PanelKey::new("unknown.kind", "missing"),
            &store,
        );
        let u_view = unknown.render_view(&store, &effects, &history);
        assert_eq!(u_view.title, "Table not found");
    }

    #[test]
    fn effects_log_supports_applied_and_kind_filters() {
        let store = DemoStore::seeded();
        let mut effects = EffectLog::default();
        let history = NavHistory::new();
        effects.push(Effect::ArchiveThreads {
            thread_ids: vec!["thr-101".into()],
        });
        let mut panel = PanelInstance::from_key(
            PanelId(20),
            PanelKey::new("system.effects", "all"),
            &store,
        );
        panel
            .list_state_mut()
            .unwrap()
            .set_filter("@applied @kind:mail.archive".into());
        let view = panel.render_view(&store, &effects, &history);
        let vm = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(vm) => Some(vm),
                _ => None,
            })
            .unwrap();
        assert!(vm.filter_errors.is_empty());
        assert_eq!(vm.matched_count, 1);
    }

    #[test]
    fn nav_history_panel_filters_and_jumps_cleanly() {
        let mut state = crate::ShellState::demo();
        let initial_pid = state.focused_panel_id().unwrap();
        state.switch_locus_index(1);
        let locus2_pid = state.focused_panel_id().unwrap();
        assert_ne!(initial_pid, locus2_pid);

        // Launch Navigation History as a real System Panel (without polluting history).
        let before_len = state.history.entries().len();
        state.launch_into_new_locus(PanelKey::new("system.history", "all"));
        assert_eq!(state.history.entries().len(), before_len);
        let hist_pid = state.focused_panel_id().unwrap();

        let view = state.panel_view(hist_pid).unwrap();
        assert_eq!(view.title, "navigation history");

        // Filter to @past (entries before current) and jump via primary open (Enter).
        state.set_list_filter_text(hist_pid, "@past".into());
        state.blur_list_filter(hist_pid);
        state.trigger_primary_open();
        assert_eq!(state.focused_panel_id(), Some(initial_pid));
    }

    #[test]
    fn thread_archive_is_idempotent() {
        let mut store = DemoStore::seeded();
        let effects = EffectLog::default();
        let history = NavHistory::new();
        let mut thread = PanelInstance::from_key(
            PanelId(21),
            PanelKey::new("mail.thread", "thr-101"),
            &store,
        );
        let first = thread.execute_action("thread.archive", &mut store, &effects, &history);
        assert_eq!(first.emitted.len(), 1);
        let second = thread.execute_action("thread.archive", &mut store, &effects, &history);
        assert!(second.emitted.is_empty());
    }

    #[test]
    fn live_mail_panels_folders_reader_original_compose_and_undo_send_work() {
        use crate::mail_model::{
            DraftLifecycle, MailAccount, MailAlias, MailDraftRecord, MailFolder, MailHydration,
            MailMessageRecord, MailProviderKind, MailThreadRecord, QuotedKind, QuotedRichContent,
        };
        use crate::ui::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

        let mut state = crate::ShellState::demo();
        let reader_doc = RichDoc {
            mode: DocMode::Reader,
            fallback_note: None,
            blocks: vec![
                DocBlock::Paragraph {
                    align: Align::Left,
                    truncate: false,
                    spans: vec![InlineSpan::plain("Hello from Reader View")],
                },
                DocBlock::Quote {
                    toggle_id: "q0".into(),
                    collapsed_label: Some("On Mon, Alice wrote".into()),
                    expanded: false,
                    blocks: vec![DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::plain("Quoted reply text")],
                    }],
                },
            ],
        };
        let original_doc = RichDoc {
            mode: DocMode::Original,
            fallback_note: None,
            blocks: vec![DocBlock::Card {
                bg: Some(0x111111),
                fg: Some(0xffffff),
                border: None,
                padding_px: 12,
                radius_px: 8,
                max_width_px: None,
                align: Align::Left,
                blocks: vec![DocBlock::ButtonLink {
                    label: "Verify".into(),
                    href: "https://example.com/verify".into(),
                    bg: Some(0x1a56db),
                    fg: Some(0xffffff),
                    align: Align::Left,
                    full_width: false,
                }],
            }],
        };

        let hydration = MailHydration {
            live_mode: true,
            accounts: vec![
                MailAccount {
                    id: "fm:andrey@fastmail.com".into(),
                    provider: MailProviderKind::Fastmail,
                    email: "andrey@fastmail.com".into(),
                    display_name: "Fastmail".into(),
                    aliases: vec![
                        MailAlias {
                            id: "fm:alias:1".into(),
                            account_id: "fm:andrey@fastmail.com".into(),
                            remote_id: "id1".into(),
                            email: "andrey@fastmail.com".into(),
                            display_name: "Andrey".into(),
                            is_default: true,
                        },
                        MailAlias {
                            id: "fm:alias:2".into(),
                            account_id: "fm:andrey@fastmail.com".into(),
                            remote_id: "id2".into(),
                            email: "work@fastmail.com".into(),
                            display_name: "Andrey Work".into(),
                            is_default: false,
                        },
                    ],
                    last_synced_label: "just now".into(),
                    syncing: false,
                    last_error: None,
                    sync_phase: crate::mail_model::MailSyncPhase::Idle,
                    synced_messages: 1,
                    synced_threads: 1,
                    remote_total: Some(1),
                    backfill_done: true,
                    pending_ops: 0,
                    google_sub: String::new(),
                    granted_scopes: String::new(),
                    mail_enabled: true,
                    calendar_enabled: false,
                    calendar_last_error: None,
                },
            ],
            threads: vec![MailThreadRecord {
                id: "fm:t:1".into(),
                account_id: "fm:andrey@fastmail.com".into(),
                account_label: "Fastmail".into(),
                remote_thread_id: "t1".into(),
                folder: MailFolder::Inbox,
                subject: "Newsletter with CTA".into(),
                snippet: "Hello from Reader View".into(),
                from_name: "Alice".into(),
                from_email: "alice@example.com".into(),
                last_message_at: 2000,
                time_label: "12:30".into(),
                unread: true,
                starred: false,
                has_attachments: false,
                has_draft: false,
                message_count: 1,
                messages_loaded: true,
                messages: vec![MailMessageRecord {
                    id: "fm:m:1".into(),
                    thread_id: "fm:t:1".into(),
                    account_id: "fm:andrey@fastmail.com".into(),
                    remote_message_id: "m1".into(),
                    rfc_message_id: Some("<m1@example.com>".into()),
                    in_reply_to: None,
                    references: None,
                    from_name: "Alice".into(),
                    from_email: "alice@example.com".into(),
                    reply_to: None,
                    to: vec!["andrey@fastmail.com".into()],
                    cc: Vec::new(),
                    date_ms: 2000,
                    date_label: "12:30".into(),
                    unread: true,
                    starred: false,
                    is_draft: false,
                    body_plain: "Hello from Reader View".into(),
                    has_html: true,
                    reader_doc: Some(reader_doc),
                    original_doc: Some(original_doc),
                    attachments: Vec::new(),
                    inline_parts: Vec::new(),
                    list_unsubscribe: Some("<https://example.com/unsub>".into()),
                    list_unsubscribe_post: Some("List-Unsubscribe=One-Click".into()),
                }],
            }],
            drafts: Vec::new(),
            known_contacts: vec!["alice@example.com".into()],
            syncing: false,
        };

        state.apply_mail_hydration(hydration);
        assert!(state.store.mail_live_mode);

        // Demo preview `thr-101` should have seamlessly transitioned to live `fm:t:1` in single rich Original mode (no Reader toggle)!
        let prev_pid = state.preview_panel_id().expect("live thread preview");
        let view_orig = state.panel_view(prev_pid).unwrap();
        assert_eq!(view_orig.title, "Newsletter with CTA");
        assert!(view_orig.actions.iter().any(|a| a.id == "thread.unsubscribe"));
        assert!(view_orig.actions.iter().any(|a| a.id == "thread.open_html"));
        assert!(!view_orig.actions.iter().any(|a| a.id == "thread.toggle_view_mode"));

        // Open a rich prepared reply draft, switch From alias, queue 10s send, then Undo via Global Alert!
        let draft = MailDraftRecord {
            id: "d-rich-1".into(),
            account_id: "fm:andrey@fastmail.com".into(),
            alias_id: "fm:alias:1".into(),
            from_address: "andrey@fastmail.com".into(),
            from_name: "Andrey".into(),
            remote_draft_id: None,
            remote_thread_id: Some("t1".into()),
            thread_id: Some("fm:t:1".into()),
            in_reply_to: Some("<m1@example.com>".into()),
            references: Some("<m1@example.com>".into()),
            to: "alice@example.com".into(),
            cc: String::new(),
            subject: "Re: Newsletter with CTA".into(),
            body_plain: "Looks great!".into(),
            quoted: QuotedRichContent {
                kind: QuotedKind::Reply,
                header: "On Mon, Alice wrote:".into(),
                source_message_id: Some("fm:m:1".into()),
                plain: "> Hello".into(),
                html: Some("<div>Hello</div>".into()),
                inline_parts: Vec::new(),
                preview_doc: None,
            },
            include_quoted: true,
            attachments: Vec::new(),
            forwarding_attachments_pending: false,
            lifecycle: DraftLifecycle::Editing,
            send_after_ms: None,
            last_error: None,
        };
        state.open_prepared_draft(draft);
        let draft_pid = state.focused_panel_id().unwrap();
        assert!(state.select_panel_form_option(draft_pid, "from", "fm:alias:2"));
        state.run_panel_action(draft_pid, "draft.send");
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailQueueSend { draft, delay_secs: 10 } if draft.from_address == "work@fastmail.com"
        )));

        // Simulate 10s Undo-Send countdown Global Alert and trigger `[Undo]`
        state.apply_pending_send_tick("d-rich-1".into(), "alice@example.com".into(), 9);
        assert_eq!(state.global_alerts.len(), 1);
        assert_eq!(state.global_alerts[0].action_label, "Undo");
        let alert_id = state.global_alerts[0].id;
        state.trigger_global_alert(alert_id);
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailCancelSend { draft_id } if draft_id == "d-rich-1"
        )));

        // Simulate failed transmission: composer MUST unlock cleanly back to editable!
        let mut sending_hydration = state.store.mail.clone();
        let mut sending_draft = MailDraftRecord {
            id: "d-rich-1".into(),
            account_id: "fm:andrey@fastmail.com".into(),
            alias_id: "fm:alias:2".into(),
            from_address: "work@fastmail.com".into(),
            from_name: "Work".into(),
            remote_draft_id: Some("srv-d1".into()),
            to: "alice@example.com".into(),
            subject: "Re: Newsletter with CTA".into(),
            body_plain: "Looks great!".into(),
            lifecycle: DraftLifecycle::Sending,
            ..Default::default()
        };
        sending_hydration.drafts = vec![sending_draft.clone()];
        state.apply_mail_hydration(sending_hydration);

        let mut failed_hydration = state.store.mail.clone();
        sending_draft.lifecycle = DraftLifecycle::Failed;
        sending_draft.last_error = Some("SMTP timeout".into());
        let mut failed_draft = sending_draft;
        failed_hydration.drafts = vec![failed_draft.clone()];
        state.apply_mail_hydration(failed_hydration);
        let failed_view = state.panel_view(draft_pid).unwrap();
        assert!(failed_view.is_editable, "Failed send must unlock draft composer");

        // Forwarding attachments pending MUST block `draft.send` in core too!
        failed_draft.forwarding_attachments_pending = true;
        failed_draft.lifecycle = DraftLifecycle::Editing;
        let mut pending_att_hydration = state.store.mail.clone();
        pending_att_hydration.drafts = vec![failed_draft];
        state.apply_mail_hydration(pending_att_hydration);
        let pending_before = state.effects.peek_pending().len();
        state.run_panel_action(draft_pid, "draft.send");
        assert_eq!(
            state.effects.peek_pending().len(),
            pending_before,
            "draft.send must refuse while forwarding_attachments_pending is true"
        );

        // Full RFC 6068 mailto: URI parsing preserves cc, subject, body, and percent-decoding.
        state.open_external_url(
            "MAILTO:carol@example.com?cc=dan%40example.com&subject=Hello%20World&body=Line%201%0ALine%202".into(),
        );
        let mailto_pid = state.focused_panel_id().unwrap();
        let mailto_view = state.panel_view(mailto_pid).unwrap();
        assert_eq!(mailto_view.title, "Hello World");
    }

    #[test]
    fn mail_auto_read_manual_unread_lazy_load_image_fetch_and_sync_ui_work() {
        use crate::mail_model::{
            MailAccount, MailFolder, MailHydration, MailMessageRecord, MailProviderKind,
            MailSyncPhase, MailThreadRecord,
        };
        use crate::state::ShellState;
        use crate::ui::{Align, Brick, DocBlock, DocMode, InlineSpan, RichDoc, Tone};

        let mut state = ShellState::demo();
        let inbox_pid = state.focused_panel_id().unwrap();

        let make_summary_thread = |id: &str, subj: &str, folder: MailFolder, unread: bool, ts: i64| {
            MailThreadRecord {
                id: id.into(),
                account_id: "fm:u@fastmail.com".into(),
                account_label: "Fastmail".into(),
                remote_thread_id: id.into(),
                folder,
                subject: subj.into(),
                snippet: "Preview snippet".into(),
                from_name: "Sender".into(),
                from_email: "sender@example.com".into(),
                last_message_at: ts,
                time_label: "12:00".into(),
                unread,
                starred: false,
                has_attachments: false,
                has_draft: false,
                message_count: 1,
                messages_loaded: false,
                messages: Vec::new(),
            }
        };

        let hydration = MailHydration {
            live_mode: true,
            accounts: vec![MailAccount {
                id: "fm:u@fastmail.com".into(),
                provider: MailProviderKind::Fastmail,
                email: "u@fastmail.com".into(),
                display_name: "Fastmail".into(),
                last_synced_label: "21:48".into(),
                syncing: true,
                last_error: None,
                aliases: Vec::new(),
                sync_phase: MailSyncPhase::Backfilling,
                synced_messages: 1420,
                synced_threads: 900,
                remote_total: Some(8950),
                backfill_done: false,
                pending_ops: 0,
                google_sub: String::new(),
                granted_scopes: String::new(),
                mail_enabled: true,
                calendar_enabled: false,
                calendar_last_error: None,
            }],
            threads: vec![
                make_summary_thread("fm:t:1", "Unread One", MailFolder::Inbox, true, 3000),
                make_summary_thread("fm:t:2", "Unread Two", MailFolder::Inbox, true, 2000),
                make_summary_thread("fm:t:spam", "Spam Mail", MailFolder::Spam, true, 1000),
            ],
            drafts: Vec::new(),
            known_contacts: Vec::new(),
            syncing: true,
        };

        state.apply_mail_hydration(hydration);

        // 1) Clean sync state UI: Backfilling header stat must show exact progress + Signal tone.
        let view = state.panel_view(inbox_pid).unwrap();
        let header_stats = match &view.document.bricks[0] {
            Brick::Header { stats, .. } => stats.clone(),
            other => panic!("expected Header brick, got {other:?}"),
        };
        assert!(
            header_stats.iter().any(|s| s.value == "1,420 / 8,950"
                && s.label == "syncing 15%"
                && s.tone == Tone::Signal),
            "unexpected header stats: {header_stats:?}"
        );

        // Dynamic read/unread action label reflects unread preview thread (`Read`),
        // without duplicating single-email actions on the focused inbox list!
        let footer_init = state.footer_snapshot();
        assert!(
            footer_init
                .preview_actions
                .iter()
                .any(|a| a.id == "thread.toggle_read" && a.label == "Read")
        );

        // 2) Lazy thread load: previewed thread with messages_loaded == false emits MailLoadThread.
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailLoadThread { thread_id } if thread_id == "fm:t:1"
        )));
        state.effects.clear_pending();

        // 3) Applying loaded thread with unresolved remote images emits MailFetchImages!
        let mut loaded_t1 = state.store.mail.threads[0].clone();
        loaded_t1.messages_loaded = true;
        loaded_t1.messages = vec![MailMessageRecord {
            id: "fm:m:1".into(),
            thread_id: "fm:t:1".into(),
            account_id: "fm:u@fastmail.com".into(),
            remote_message_id: "m1".into(),
            rfc_message_id: None,
            in_reply_to: None,
            references: None,
            from_name: "Sender".into(),
            from_email: "sender@example.com".into(),
            reply_to: None,
            to: vec!["u@fastmail.com".into()],
            cc: Vec::new(),
            date_ms: 3000,
            date_label: "12:00".into(),
            unread: true,
            starred: false,
            is_draft: false,
            body_plain: "Body".into(),
            has_html: true,
            reader_doc: Some(RichDoc {
                mode: DocMode::Reader,
                fallback_note: None,
                blocks: vec![
                    DocBlock::Image {
                        hash: "h1".into(),
                        source_url: Some("https://cdn.example.com/hero.png".into()),
                        local_path: None,
                        alt: "Hero".into(),
                        width: None,
                        height: None,
                        link: None,
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    },
                    DocBlock::Table {
                        headers: Vec::new(),
                        rows: vec![vec![vec![InlineSpan::InlineImage {
                            hash: "h2".into(),
                            source_url: Some("https://cdn.example.com/cell.png".into()),
                            local_path: None,
                            alt: "Cell".into(),
                            width: 0,
                            height: 0,
                            link: None,
                            failed: false,
                        }]]],
                        col_aligns: Vec::new(),
                    },
                ],
            }),
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        }];
        state.apply_mail_thread_loaded(loaded_t1);
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailFetchImages { urls, .. }
                if urls.contains(&"https://cdn.example.com/hero.png".to_string())
                && urls.contains(&"https://cdn.example.com/cell.png".to_string())
        )));
        state.effects.clear_pending();

        // Spam thread must NOT emit MailFetchImages for privacy.
        let mut loaded_spam = state.store.mail.threads[2].clone();
        loaded_spam.messages_loaded = true;
        loaded_spam.messages = vec![MailMessageRecord {
            id: "fm:m:spam".into(),
            thread_id: "fm:t:spam".into(),
            account_id: "fm:u@fastmail.com".into(),
            remote_message_id: "mspam".into(),
            rfc_message_id: None,
            in_reply_to: None,
            references: None,
            from_name: "Spammer".into(),
            from_email: "spam@bad.example".into(),
            reply_to: None,
            to: vec!["u@fastmail.com".into()],
            cc: Vec::new(),
            date_ms: 1000,
            date_label: "11:00".into(),
            unread: true,
            starred: false,
            is_draft: false,
            body_plain: "Buy now".into(),
            has_html: true,
            reader_doc: Some(RichDoc {
                mode: DocMode::Reader,
                fallback_note: None,
                blocks: vec![DocBlock::Image {
                    hash: "hs".into(),
                    source_url: Some("https://spam.example/pixel.png".into()),
                    local_path: None,
                    alt: String::new(),
                    width: None,
                    height: None,
                    link: None,
                    align: Align::Left,
                    is_avatar: false,
                    failed: false,
                }],
            }),
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        }];
        state.apply_mail_thread_loaded(loaded_spam);
        assert!(
            !state
                .effects
                .peek_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailFetchImages { .. })),
            "Spam threads must never auto-fetch remote images"
        );

        // 4) Auto-read on click + manual unread guard!
        assert!(state.is_thread_unread("fm:t:1"));
        state.click_listview_row(inbox_pid, "fm:t:1", false, false, false);
        assert!(!state.is_thread_unread("fm:t:1"));
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailSetFlags { thread_ids, unread: Some(false), .. }
                if thread_ids == &["fm:t:1".to_string()]
        )));
        // Single-email actions (`Unread`, `Archive`, `Spam`, `Trash`) live on the Preview email panel,
        // NOT duplicated on the Inbox list when marks == 0!
        let footer0 = state.footer_snapshot();
        assert!(
            !footer0
                .focused_actions
                .iter()
                .any(|a| matches!(a.id.as_str(), "inbox.batch_read" | "inbox.batch_archive" | "inbox.batch_trash" | "inbox.batch_spam")),
            "focused inbox must not duplicate single-email actions when marks == 0"
        );
        assert!(
            footer0.has_preview
                && footer0
                    .preview_actions
                    .iter()
                    .any(|a| a.id == "thread.toggle_read" && a.label == "Unread")
        );

        // Unshifted `r` in Inbox dispatches Reply on Preview (`MailPrepareDraft`), whereas `Shift+R` syncs (`MailSync`).
        state.effects.clear_pending();
        assert!(state.run_focused_shortcut("r", true));
        assert!(
            state
                .effects
                .peek_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailSync { .. })),
            "Shift+R in Inbox must trigger Sync, not Reply"
        );
        state.effects.clear_pending();
        assert!(state.run_focused_shortcut("r", false));
        assert!(
            state.effects.peek_pending().iter().any(|e| matches!(
                e,
                Effect::MailPrepareDraft { message_id, mode }
                    if message_id == "fm:m:1" && mode == "reply"
            )),
            "unshifted `r` in Inbox must trigger Reply on the previewed email"
        );

        // User explicitly marks thread Unread via `m`: auto-read MUST NOT revert it!
        state.effects.clear_pending();
        assert!(state.run_focused_shortcut("m", false));
        assert!(state.is_thread_unread("fm:t:1"));
        assert_eq!(state.active_unread_thread_id(), None);
        assert!(!state.mark_thread_read("fm:t:1"));

        // Shift+Down (multi-select) moves cursor onto fm:t:2 WITHOUT marking it read,
        // switches Inbox to batch actions (`(2)`), and HIDES & DISABLES preview actions!
        let header_stats_before = match state
            .panel_view(inbox_pid)
            .unwrap()
            .document
            .bricks
            .first()
        {
            Some(Brick::Header { stats, .. }) => stats.clone(),
            other => panic!("expected Header brick on inbox, got {other:?}"),
        };
        state.effects.clear_pending();
        state.move_focused_selection(1, true);
        let header_stats_marked = match state
            .panel_view(inbox_pid)
            .unwrap()
            .document
            .bricks
            .first()
        {
            Some(Brick::Header { stats, .. }) => stats.clone(),
            other => panic!("expected Header brick on inbox, got {other:?}"),
        };
        assert_eq!(
            header_stats_marked, header_stats_before,
            "multiselection must not add or alter Header stats (which would wrap header layout)"
        );
        let footer_multi = state.footer_snapshot();
        assert!(
            !footer_multi.has_preview && footer_multi.preview_actions.is_empty(),
            "multiselection must hide all preview actions"
        );
        assert!(
            footer_multi
                .focused_actions
                .iter()
                .any(|a| a.id == "inbox.batch_trash" && a.shortcut.as_deref() == Some("⌫")),
            "multiselected inbox must expose batch Trash with ⌫"
        );
        assert!(
            !state.run_focused_shortcut("r", false),
            "unshifted `r` preview Reply action must be disabled during multiselection"
        );
        assert!(
            !state.run_focused_shortcut("f", false) && !state.run_focused_shortcut("f", true),
            "preview Forward action must be disabled during multiselection"
        );
        assert!(
            state.run_focused_shortcut("r", true),
            "Shift+R focused Inbox Sync must remain available during multiselection"
        );
        assert!(
            state
                .effects
                .peek_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailSync { .. })),
            "Shift+R must dispatch MailSyncAll"
        );
        state.effects.clear_pending();
        assert!(state.is_thread_unread("fm:t:2"));
        assert_eq!(state.active_unread_thread_id().as_deref(), Some("fm:t:2"));
        assert!(
            !state
                .effects
                .peek_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailSetFlags { .. })),
            "Shift+Down range selection must not auto-mark mail read"
        );

        // Clearing multiselection restores Preview actions cleanly, and plain focus marks fm:t:2 Read INSTANTLY (0ms)!
        assert!(state.clear_marks_in_focused_list());
        state.move_focused_selection(0, false);
        assert!(
            !state.is_thread_unread("fm:t:2"),
            "plain focus onto unread thread must optimistically mark read immediately"
        );
        assert!(state.effects.peek_pending().iter().any(|e| matches!(
            e,
            Effect::MailSetFlags { thread_ids, unread: Some(false), .. }
                if thread_ids == &["fm:t:2".to_string()]
        )));

        // Star actions & @starred tag are intentionally removed; key triage & reply actions are unshifted!
        let footer1 = state.footer_snapshot();
        assert!(
            !footer1
                .focused_actions
                .iter()
                .chain(footer1.preview_actions.iter())
                .any(|a| a.id.contains("star") || a.label.to_lowercase().contains("star")),
            "mail views must not expose any star actions"
        );
        assert!(
            footer1
                .focused_actions
                .iter()
                .any(|a| a.id == "inbox.sync" && a.shortcut.as_deref() == Some("⇧R"))
                && footer1
                    .focused_actions
                    .iter()
                    .any(|a| a.id == "inbox.accounts" && a.shortcut.as_deref() == Some("⇧A")),
            "focused inbox secondary actions Sync / Accounts must move to ⇧R / ⇧A"
        );
        assert!(
            footer1.preview_actions.iter().any(|a| {
                a.id == "thread.reply"
                    && a.shortcut.as_deref() == Some("r")
                    && a.preview_shortcut.as_deref() == Some("r")
            }) && footer1.preview_actions.iter().any(|a| {
                a.id == "thread.archive"
                    && a.shortcut.as_deref() == Some("e")
                    && a.preview_shortcut.as_deref() == Some("e")
            }) && footer1.preview_actions.iter().any(|a| {
                a.id == "thread.trash"
                    && a.shortcut.as_deref() == Some("⌫")
                    && a.preview_shortcut.as_deref() == Some("⌫")
            }),
            "preview mail thread Reply/Archive/Trash must use unshifted r / e / ⌫ shortcuts"
        );

        // Optimistic Trash (via Backspace shortcut) + Archive survive stale Hydrated snapshots until Ack!
        state.effects.clear_pending();
        let pre_mut_hydration = state.store.mail.clone();
        assert!(state.run_focused_shortcut("backspace", false));
        assert!(
            state
                .store
                .mail
                .threads
                .iter()
                .any(|t| t.id == "fm:t:2" && t.folder == MailFolder::Trash),
            "Backspace must optimistically move thread to Trash immediately"
        );
        let trash_eid = state
            .effects
            .drain_pending_with_ids()
            .into_iter()
            .find_map(|(eid, e)| {
                matches!(e, Effect::MailMoveFolder { folder: MailFolder::Trash, .. }).then_some(eid)
            })
            .expect("expected MailMoveFolder(Trash)");
        state.apply_mail_hydration(pre_mut_hydration.clone());
        assert!(
            state
                .store
                .mail
                .threads
                .iter()
                .any(|t| t.id == "fm:t:2" && t.folder == MailFolder::Trash),
            "stale hydration must not pull optimistically trashed thread back to Inbox before Ack"
        );
        state.apply_mail_effect_outcome(Some(trash_eid), true, String::new());

        // Restore fm:t:2 to Inbox and verify optimistic Archive also survives stale Hydrated!
        state.store.mail.threads.iter_mut().find(|t| t.id == "fm:t:2").unwrap().folder = MailFolder::Inbox;
        state.click_listview_row(inbox_pid, "fm:t:2", false, false, false);

        state.run_panel_action(inbox_pid, "inbox.batch_archive");
        assert!(
            state
                .store
                .mail
                .threads
                .iter()
                .any(|t| t.id == "fm:t:2" && t.folder == MailFolder::Archive),
            "archive must optimistically move thread to Archive immediately"
        );
        let move_eid = state
            .effects
            .drain_pending_with_ids()
            .into_iter()
            .find_map(|(eid, e)| matches!(e, Effect::MailMoveFolder { folder: MailFolder::Archive, .. }).then_some(eid))
            .expect("expected MailMoveFolder(Archive)");
        state.apply_mail_hydration(pre_mut_hydration);
        assert!(
            state
                .store
                .mail
                .threads
                .iter()
                .any(|t| t.id == "fm:t:2" && t.folder == MailFolder::Archive),
            "stale hydration must not pull optimistically archived thread back to Inbox before Ack"
        );
        state.apply_mail_effect_outcome(Some(move_eid), true, String::new());

        // Under `@unread` filter, instant focus read retains the focused row gently until cursor moves!
        state.store.mail.threads.iter_mut().find(|t| t.id == "fm:t:1").unwrap().unread = true;
        state.store.mail.threads.iter_mut().find(|t| t.id == "fm:t:2").unwrap().folder = MailFolder::Inbox;
        state.store.mail.threads.iter_mut().find(|t| t.id == "fm:t:2").unwrap().unread = true;
        state.set_list_filter_text(inbox_pid, "@unread".into());
        state.move_focused_selection(1, false);
        assert!(!state.is_thread_unread("fm:t:2"));
        let filtered_keys: Vec<String> = match &state.panel_view(inbox_pid).unwrap().document.bricks[1] {
            Brick::ListView(lv) => lv.rows.iter().map(|r| r.key.clone()).collect(),
            other => panic!("expected ListView brick, got {other:?}"),
        };
        assert!(
            filtered_keys.contains(&"fm:t:2".to_string()),
            "instant-read row under @unread filter must remain gently visible until cursor moves"
        );
        state.list_filter_clear(inbox_pid);

        // 5) Error & Idle sync state UI verification.
        let mut err_hyd = state.store.mail.clone();
        err_hyd.syncing = false;
        err_hyd.accounts[0].sync_phase = MailSyncPhase::Error;
        err_hyd.accounts[0].last_error = Some("HTTP 401".into());
        state.apply_mail_hydration(err_hyd);
        let err_stats = match &state.panel_view(inbox_pid).unwrap().document.bricks[0] {
            Brick::Header { stats, .. } => stats.clone(),
            _ => unreachable!(),
        };
        assert!(
            err_stats.iter().any(|s| s.value == "sync error"
                && s.label == "press ⇧A"
                && s.tone == Tone::Alert),
            "unexpected error stats: {err_stats:?}"
        );

        let mut idle_hyd = state.store.mail.clone();
        idle_hyd.accounts[0].sync_phase = MailSyncPhase::Idle;
        idle_hyd.accounts[0].last_error = None;
        idle_hyd.accounts[0].backfill_done = true;
        idle_hyd.accounts[0].synced_messages = 4812;
        state.apply_mail_hydration(idle_hyd);
        let idle_stats = match &state.panel_view(inbox_pid).unwrap().document.bricks[0] {
            Brick::Header { stats, .. } => stats.clone(),
            _ => unreachable!(),
        };
        assert!(
            idle_stats.iter().any(|s| s.value == "4,812"
                && s.label == "synced · 21:48"
                && s.tone == Tone::Neutral),
            "unexpected idle stats: {idle_stats:?}"
        );
    }

    #[test]
    fn thread_with_draft_keeps_inbox_clean_marks_draft_distinctly_and_switches_directly_via_d() {
        use crate::mail_model::{
            DraftLifecycle, MailAccount, MailAlias, MailHydration, MailMessageRecord,
            MailSyncPhase, MailThreadRecord, QuotedRichContent,
        };
        use crate::{ShellState, Tone};

        let mut state = ShellState::demo();
        let inbox_pid = state
            .panels
            .iter()
            .find_map(|(&id, p)| (p.key.kind == "mail.inbox").then_some(id))
            .unwrap();
        state.focus_panel(inbox_pid);

        let tid = "fm:ceo@prepor.ru:t:sale".to_string();
        let draft_id = "draft-sale-1".to_string();
        let hydration = MailHydration {
            live_mode: true,
            accounts: vec![MailAccount {
                id: "fm:ceo@prepor.ru".into(),
                provider: MailProviderKind::Fastmail,
                email: "ceo@prepor.ru".into(),
                display_name: "Fastmail".into(),
                last_synced_label: "12:00".into(),
                syncing: false,
                last_error: None,
                aliases: vec![MailAlias {
                    id: "fm:id:1".into(),
                    account_id: "fm:ceo@prepor.ru".into(),
                    remote_id: "1".into(),
                    email: "me@prepor.dev".into(),
                    display_name: "Andrey Rudenko".into(),
                    is_default: true,
                }],
                sync_phase: MailSyncPhase::Idle,
                synced_messages: 2,
                synced_threads: 1,
                remote_total: Some(2),
                backfill_done: true,
                pending_ops: 0,
                google_sub: String::new(),
                granted_scopes: String::new(),
                mail_enabled: true,
                calendar_enabled: false,
                calendar_last_error: None,
            }],
            threads: vec![MailThreadRecord {
                id: tid.clone(),
                account_id: "fm:ceo@prepor.ru".into(),
                account_label: "Fastmail".into(),
                remote_thread_id: "sale".into(),
                folder: MailFolder::Inbox,
                subject: "One last email about the sale.".into(),
                snippet: "I promise, this is it.".into(),
                from_name: "Peak Design".into(),
                from_email: "info@peakdesign.com".into(),
                last_message_at: 1000,
                time_label: "Dec 03".into(),
                unread: false,
                starred: false,
                has_attachments: false,
                has_draft: true,
                message_count: 2,
                messages_loaded: true,
                messages: vec![
                    MailMessageRecord {
                        id: "fm:ceo@prepor.ru:m:M1".into(),
                        thread_id: tid.clone(),
                        account_id: "fm:ceo@prepor.ru".into(),
                        remote_message_id: "M1".into(),
                        rfc_message_id: Some("<orig@peakdesign.com>".into()),
                        in_reply_to: None,
                        references: None,
                        from_name: "Peak Design".into(),
                        from_email: "info@peakdesign.com".into(),
                        reply_to: None,
                        to: vec!["me@prepor.dev".into()],
                        cc: Vec::new(),
                        date_ms: 1000,
                        date_label: "Dec 03".into(),
                        unread: false,
                        starred: false,
                        is_draft: false,
                        body_plain: "I promise, this is it.".into(),
                        has_html: false,
                        reader_doc: None,
                        original_doc: None,
                        attachments: Vec::new(),
                        inline_parts: Vec::new(),
                        list_unsubscribe: None,
                        list_unsubscribe_post: None,
                    },
                    MailMessageRecord {
                        id: "fm:ceo@prepor.ru:m:D1".into(),
                        thread_id: tid.clone(),
                        account_id: "fm:ceo@prepor.ru".into(),
                        remote_message_id: "D1".into(),
                        rfc_message_id: None,
                        in_reply_to: Some("<orig@peakdesign.com>".into()),
                        references: Some("<orig@peakdesign.com>".into()),
                        from_name: "Andrey Rudenko".into(),
                        from_email: "me@prepor.dev".into(),
                        reply_to: None,
                        to: vec!["info@peakdesign.com".into()],
                        cc: Vec::new(),
                        date_ms: 5000,
                        date_label: "11:06".into(),
                        unread: false,
                        starred: false,
                        is_draft: true,
                        body_plain: "asd\n\nOn Dec 03, Peak Design wrote:\n> I promise".into(),
                        has_html: false,
                        reader_doc: None,
                        original_doc: None,
                        attachments: Vec::new(),
                        inline_parts: Vec::new(),
                        list_unsubscribe: None,
                        list_unsubscribe_post: None,
                    },
                ],
            }],
            drafts: vec![MailDraftRecord {
                id: draft_id.clone(),
                account_id: "fm:ceo@prepor.ru".into(),
                alias_id: "fm:id:1".into(),
                from_address: "me@prepor.dev".into(),
                from_name: "Andrey Rudenko".into(),
                remote_draft_id: Some("D1".into()),
                remote_thread_id: Some("sale".into()),
                thread_id: Some(tid.clone()),
                in_reply_to: Some("<orig@peakdesign.com>".into()),
                references: Some("<orig@peakdesign.com>".into()),
                to: "info@peakdesign.com".into(),
                cc: String::new(),
                subject: "Re: One last email about the sale.".into(),
                body_plain: "asd".into(),
                include_quoted: true,
                quoted: QuotedRichContent::default(),
                attachments: Vec::new(),
                forwarding_attachments_pending: false,
                lifecycle: DraftLifecycle::SavedServer,
                send_after_ms: None,
                last_error: None,
            }],
            known_contacts: Vec::new(),
            syncing: false,
        };
        state.apply_mail_hydration(hydration.clone());
        state.click_listview_row(inbox_pid, &tid, false, false, false);

        // 1) Inbox row shows clean title, Peak Design sender, Alert `draft` badge, and NOT `2 · Dec 03`!
        let inbox_view = state.panel_view(inbox_pid).unwrap();
        let row = match &inbox_view.document.bricks[1] {
            Brick::ListView(lv) => lv.rows.iter().find(|r| r.key == tid).unwrap(),
            other => panic!("expected ListView, got {other:?}"),
        };
        assert_eq!(row.title, "One last email about the sale.");
        assert!(row.subtitle.starts_with("Peak Design — "));
        assert_eq!(row.badge.as_ref().map(|(l, t)| (l.as_str(), *t)), Some(("draft", Tone::Alert)));
        assert_eq!(row.meta, "Dec 03", "draft must not inflate visible message count in inbox");

        // 2) Thread view keeps real email EXPANDED, marks draft unmistakably as unsent with direct target!
        let prev_pid = state.preview_panel_id().expect("expected thread preview");
        let thr_view = state.panel_view(prev_pid).unwrap();
        assert_eq!(thr_view.title, "One last email about the sale.");
        let feed = thr_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Feed(entries) => Some(entries),
                _ => None,
            })
            .expect("expected Feed brick");
        assert_eq!(feed.len(), 2);
        assert!(
            !feed[0].is_draft && !feed[0].collapsed,
            "real received email must stay expanded when a draft is present"
        );
        assert!(feed[1].is_draft, "draft card must be flagged is_draft");
        assert_eq!(
            feed[1].draft_status.as_deref(),
            Some("Unsent draft · saved")
        );
        assert_eq!(feed[1].body, "asd", "draft card must show clean draft text without repeated quote");
        assert_eq!(
            feed[1].draft_target.as_ref().map(|t| (t.kind.as_str(), t.arg.as_str())),
            Some(("mail.draft", "draft:draft-sale-1"))
        );

        // 3) Reply (`r`) targets Peak Design's real message (M1), NOT the draft (D1)!
        state.effects.clear_pending();
        assert!(state.run_focused_shortcut("r", false));
        assert!(
            state.effects.peek_pending().iter().any(|e| matches!(
                e,
                Effect::MailPrepareDraft { message_id, mode }
                    if message_id == "fm:ceo@prepor.ru:m:M1" && mode == "reply"
            )),
            "Reply must target real received message M1, never the draft message D1"
        );

        // 4) Pressing `d` directly switches straight to editing the draft!
        assert!(
            thr_view.actions.first().is_some_and(|a| a.id == "thread.edit_draft"
                && a.shortcut.as_deref() == Some("d")
                && a.preview_shortcut.as_deref() == Some("d"))
        );
        assert!(
            thr_view.actions.iter().any(|a| a.id == "thread.discard_draft"
                && a.shortcut.as_deref() == Some("⇧⌘⌫"))
        );
        assert!(state.run_focused_shortcut("d", false));
        let draft_pid = state.focused_panel_id().unwrap();
        let focused_panel = state.panels.get(&draft_pid).unwrap();
        assert_eq!(focused_panel.key.kind, "mail.draft");
        assert_eq!(focused_panel.key.arg, "draft:draft-sale-1");

        // 5) Discarding directly from the parent thread optimistically removes the draft,
        //    closes the open draft editor panel without trailing save, and resists stale hydration!
        state.effects.clear_pending();
        state.run_panel_action(prev_pid, "thread.discard_draft:draft-sale-1");
        assert!(
            !state.panels.contains_key(&draft_pid),
            "discarding from thread must close open MailDraft panel for that draft"
        );
        assert!(state.store.mail.drafts.is_empty());
        assert!(!state.store.mail.threads[0].has_draft);
        assert_eq!(state.store.mail.threads[0].messages.len(), 1);
        assert!(
            state.effects.peek_pending().iter().any(|e| matches!(
                e,
                Effect::MailDiscardDraft { draft_id, remote_draft_id, .. }
                    if draft_id == "draft-sale-1" && remote_draft_id.as_deref() == Some("D1")
            ))
        );
        // Stale pre-delete hydration arriving before remote delete completes MUST NOT resurrect draft!
        state.apply_mail_hydration(hydration);
        assert!(state.store.mail.drafts.is_empty());
        assert!(!state.store.mail.threads[0].has_draft);
        assert_eq!(state.store.mail.threads[0].messages.len(), 1);
    }
}
