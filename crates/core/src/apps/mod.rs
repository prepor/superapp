//! Prototype domain applications built from Superapp v2's semantic Universal UI bricks.
//!
//! Every collection (Mail, Files, Contacts, Notes, Backlinks, Roadmap, Milestones,
//! SQL Tables, SQL Query Results, Agents, Effects) reuses the single universal `ListView`.
//! All side effects are returned as pure `Effect` values for isolated testability.

mod agents;
mod catalog;
mod contacts;
mod files;
mod mail;
mod notes;
mod sql;
mod store;
mod system;
mod tasks;

pub use catalog::{LaunchTemplate, launch_catalog};
pub use store::{
    AgentSessionData, ContactData, DemoStore, FileEntryData, MailMessage, MailThreadData,
    MilestoneData, NoteMeta, SqlTableData, TaskEntry,
};

use crate::effects::{Effect, EffectLog};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelId, PanelKey, PanelView, PanelWidth};
use crate::ui::{Brick, NavTarget, UiDocument};

#[derive(Clone, Debug)]
pub enum PanelState {
    MailInbox { list: ListState },
    MailThread { thread_id: String },
    MailDraft {
        to: String,
        subject: String,
        body: LocalUndoStack<String>,
        sent: bool,
    },
    FilesDir { dir_path: String, list: ListState },
    FileCard { file_path: String },
    ContactsList { list: ListState },
    ContactCard { contact_id: String },
    NotesIndex { list: ListState },
    NoteEditor {
        note_id: String,
        title: String,
        body: LocalUndoStack<String>,
        saved_body: String,
    },
    NoteBacklinks { note_id: String, list: ListState },
    RoadmapIndex { list: ListState },
    MilestoneDetail {
        milestone_id: String,
        list: ListState,
        tasks: LocalUndoStack<Vec<TaskEntry>>,
    },
    SqlTables { list: ListState },
    SqlQueryView { table_name: String, list: ListState },
    SqlRowInspector { table_name: String, row_index: usize },
    AgentSessions { list: ListState },
    AgentConversation { session_id: String },
    EffectsLog { list: ListState },
    EffectDetail { effect_id: u64 },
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
    RetryEffect(u64),
    RetryAllFailedEffects,
    SimulateSyncError,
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
    }
}

impl PanelInstance {
    pub fn from_key(id: PanelId, key: PanelKey, store: &DemoStore) -> Self {
        let (max_width, state) = match key.kind.as_str() {
            "mail.inbox" | "mail.thread" | "mail.draft" => mail::from_key(&key, store),
            "files.dir" | "files.card" => files::from_key(&key),
            "contacts.list" | "contacts.card" => contacts::from_key(&key),
            "notes.index" | "notes.doc" | "notes.backlinks" => notes::from_key(&key, store),
            "tasks.roadmap" | "tasks.milestone" => tasks::from_key(&key, store),
            "sql.tables" | "sql.query" | "sql.row" => sql::from_key(&key, store),
            "agent.sessions" | "agent.session" => agents::from_key(&key),
            "system.effects" | "system.effect_detail" => system::from_key(&key),
            _ => (
                PanelWidth::new(5),
                PanelState::NoteEditor {
                    note_id: "custom".into(),
                    title: key.display(),
                    body: LocalUndoStack::new(String::new()),
                    saved_body: String::new(),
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
            PanelState::MailInbox { .. } => "inbox".into(),
            PanelState::MailThread { thread_id } => store
                .threads
                .iter()
                .find(|t| t.id == *thread_id)
                .map(|t| t.subject.clone())
                .unwrap_or_else(|| "Thread not found".into()),
            PanelState::MailDraft { subject, .. } => subject.clone(),
            PanelState::FilesDir { dir_path, .. } => files::dir_title(dir_path),
            PanelState::FileCard { file_path } => store
                .files
                .iter()
                .find(|f| f.path == *file_path)
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "File not found".into()),
            PanelState::ContactsList { .. } => "contacts".into(),
            PanelState::ContactCard { contact_id } => store
                .contacts
                .iter()
                .find(|c| c.id == *contact_id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "Unknown contact".into()),
            PanelState::NotesIndex { .. } => "notes".into(),
            PanelState::NoteEditor { title, .. } => title.clone(),
            PanelState::NoteBacklinks { .. } => "backlinks".into(),
            PanelState::RoadmapIndex { .. } => "roadmap".into(),
            PanelState::MilestoneDetail { milestone_id, .. } => store
                .milestones
                .iter()
                .find(|m| m.id == *milestone_id)
                .map(|m| m.title.clone())
                .unwrap_or_else(|| "Milestone".into()),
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
                row_index,
            } => {
                let exists = store
                    .sql_tables
                    .iter()
                    .find(|t| t.name == *table_name)
                    .and_then(|t| t.rows.get(*row_index))
                    .is_some();
                if exists {
                    format!("{} #{}", table_name, row_index.saturating_add(1))
                } else {
                    "Row not found".into()
                }
            }
            PanelState::AgentSessions { .. } => "agents".into(),
            PanelState::AgentConversation { session_id } => store
                .agent_sessions
                .iter()
                .find(|s| s.id == *session_id)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "Session not found".into()),
            PanelState::EffectsLog { .. } => "effects".into(),
            PanelState::EffectDetail { effect_id } => {
                if effects.record_by_id(*effect_id).is_some() {
                    format!("effect #{}", effect_id)
                } else {
                    "Effect not found".into()
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Unified Reusable ListView Interface (EVERY collection shares this)
    // -------------------------------------------------------------------------

    pub fn list_state(&self) -> Option<&ListState> {
        match &self.state {
            PanelState::MailInbox { list }
            | PanelState::FilesDir { list, .. }
            | PanelState::ContactsList { list }
            | PanelState::NotesIndex { list }
            | PanelState::NoteBacklinks { list, .. }
            | PanelState::RoadmapIndex { list }
            | PanelState::MilestoneDetail { list, .. }
            | PanelState::SqlTables { list }
            | PanelState::SqlQueryView { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list } => Some(list),
            _ => None,
        }
    }

    pub fn list_state_mut(&mut self) -> Option<&mut ListState> {
        match &mut self.state {
            PanelState::MailInbox { list }
            | PanelState::FilesDir { list, .. }
            | PanelState::ContactsList { list }
            | PanelState::NotesIndex { list }
            | PanelState::NoteBacklinks { list, .. }
            | PanelState::RoadmapIndex { list }
            | PanelState::MilestoneDetail { list, .. }
            | PanelState::SqlTables { list }
            | PanelState::SqlQueryView { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list } => Some(list),
            _ => None,
        }
    }

    pub fn list_source(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<(Vec<ListRow>, Vec<FilterTagDef>)> {
        match &self.state {
            PanelState::MailInbox { .. } => Some(mail::inbox_list_source(store)),
            PanelState::FilesDir { dir_path, .. } => Some(files::dir_list_source(dir_path, store)),
            PanelState::ContactsList { .. } => Some(contacts::contacts_list_source(store)),
            PanelState::NotesIndex { .. } => Some(notes::notes_list_source(store)),
            PanelState::NoteBacklinks { note_id, .. } => {
                Some(notes::backlinks_list_source(note_id, store))
            }
            PanelState::RoadmapIndex { .. } => Some(tasks::roadmap_list_source(store)),
            PanelState::MilestoneDetail { tasks, .. } => {
                Some(tasks::milestone_list_source(tasks.current()))
            }
            PanelState::SqlTables { .. } => Some(sql::tables_list_source(store)),
            PanelState::SqlQueryView { table_name, .. } => {
                Some(sql::query_list_source(table_name, store))
            }
            PanelState::AgentSessions { .. } => Some(agents::sessions_list_source(store)),
            PanelState::EffectsLog { .. } => Some(system::effects_list_source(effects)),
            _ => None,
        }
    }

    pub fn is_filter_focused(&self) -> bool {
        self.list_state().is_some_and(|l| l.filter_focused)
    }

    pub fn is_editable(&self) -> bool {
        matches!(
            self.state,
            PanelState::NoteEditor { .. } | PanelState::MailDraft { sent: false, .. }
        )
    }

    pub fn supports_local_undo(&self) -> bool {
        matches!(
            self.state,
            PanelState::NoteEditor { .. }
                | PanelState::MailDraft { sent: false, .. }
                | PanelState::MilestoneDetail { .. }
        )
    }

    pub fn editor_text(&self) -> Option<&str> {
        match &self.state {
            PanelState::NoteEditor { body, .. } => Some(body.current().as_str()),
            PanelState::MailDraft { body, .. } => Some(body.current().as_str()),
            _ => None,
        }
    }

    pub fn set_editor_text(&mut self, next: String) -> bool {
        match &mut self.state {
            PanelState::NoteEditor { body, .. } => {
                body.commit(next);
                true
            }
            PanelState::MailDraft { body, sent, .. } if !*sent => {
                body.commit(next);
                true
            }
            _ => false,
        }
    }

    pub fn local_undo(&mut self) -> bool {
        match &mut self.state {
            PanelState::NoteEditor { body, .. } => body.undo(),
            PanelState::MailDraft { body, sent, .. } if !*sent => body.undo(),
            PanelState::MilestoneDetail { tasks, .. } => tasks.undo(),
            _ => false,
        }
    }

    pub fn local_redo(&mut self) -> bool {
        match &mut self.state {
            PanelState::NoteEditor { body, .. } => body.redo(),
            PanelState::MailDraft { body, sent, .. } if !*sent => body.redo(),
            PanelState::MilestoneDetail { tasks, .. } => tasks.redo(),
            _ => false,
        }
    }

    pub fn move_selection(
        &mut self,
        delta: isize,
        extend_marks: bool,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects)?;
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
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects)?;
        self.list_state_mut()?
            .select_by_key(row_key, shift_range, cmd_toggle, &rows, &tags)
    }

    pub fn current_selection_target(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<NavTarget> {
        let (rows, tags) = self.list_source(store, effects)?;
        self.list_state()?.cursor_target(&rows, &tags)
    }

    pub fn execute_action(
        &mut self,
        action_id: &str,
        store: &mut DemoStore,
        effects: &EffectLog,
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
                if let Some((rows, tags)) = self.list_source(store, effects)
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
                if let Some(target) = self.current_selection_target(store, effects) {
                    return ActionOutcome::open_child(target, false);
                }
                return ActionOutcome::none();
            }
            "draft.undo" | "note.undo" | "milestone.undo" => {
                self.local_undo();
                return ActionOutcome::none();
            }
            "draft.redo" | "note.redo" | "milestone.redo" => {
                self.local_redo();
                return ActionOutcome::none();
            }
            _ => {}
        }

        match &self.state {
            PanelState::MailInbox { .. }
            | PanelState::MailThread { .. }
            | PanelState::MailDraft { .. } => mail::execute_action(self, action_id, store, effects),
            PanelState::FilesDir { .. } | PanelState::FileCard { .. } => {
                files::execute_action(self, action_id, store, effects)
            }
            PanelState::ContactsList { .. } | PanelState::ContactCard { .. } => {
                contacts::execute_action(self, action_id, store, effects)
            }
            PanelState::NotesIndex { .. }
            | PanelState::NoteEditor { .. }
            | PanelState::NoteBacklinks { .. } => notes::execute_action(self, action_id, store),
            PanelState::RoadmapIndex { .. } | PanelState::MilestoneDetail { .. } => {
                tasks::execute_action(self, action_id, store, effects)
            }
            PanelState::AgentSessions { .. } | PanelState::AgentConversation { .. } => {
                agents::execute_action(self, action_id, store)
            }
            PanelState::EffectsLog { .. } | PanelState::EffectDetail { .. } => {
                system::execute_action(self, action_id, effects)
            }
            PanelState::SqlTables { .. }
            | PanelState::SqlQueryView { .. }
            | PanelState::SqlRowInspector { .. } => ActionOutcome::none(),
        }
    }

    pub fn render_view(&self, store: &DemoStore, effects: &EffectLog) -> PanelView {
        let mut view = match &self.state {
            PanelState::MailInbox { .. }
            | PanelState::MailThread { .. }
            | PanelState::MailDraft { .. } => mail::render_view(self, store, effects),
            PanelState::FilesDir { .. } | PanelState::FileCard { .. } => {
                files::render_view(self, store, effects)
            }
            PanelState::ContactsList { .. } | PanelState::ContactCard { .. } => {
                contacts::render_view(self, store, effects)
            }
            PanelState::NotesIndex { .. }
            | PanelState::NoteEditor { .. }
            | PanelState::NoteBacklinks { .. } => notes::render_view(self, store, effects),
            PanelState::RoadmapIndex { .. } | PanelState::MilestoneDetail { .. } => {
                tasks::render_view(self, store, effects)
            }
            PanelState::SqlTables { .. }
            | PanelState::SqlQueryView { .. }
            | PanelState::SqlRowInspector { .. } => sql::render_view(self, store, effects),
            PanelState::AgentSessions { .. } | PanelState::AgentConversation { .. } => {
                agents::render_view(self, store, effects)
            }
            PanelState::EffectsLog { .. } | PanelState::EffectDetail { .. } => {
                system::render_view(self, store, effects)
            }
        };

        // Ensure every ListView panel exposes `Clear (N)` (`Esc`) whenever live rows are marked.
        if let Some(marked) = view.document.bricks.iter().find_map(|b| match b {
            Brick::ListView(vm) => Some(vm.marked_count),
            _ => None,
        }) && marked > 0
            && !view.actions.iter().any(|a| a.id == "list.clear_marks")
        {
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
        let mut draft = PanelInstance::from_key(
            PanelId(1),
            PanelKey::new("mail.draft", "thr-101"),
            &store,
        );
        assert!(draft.is_editable());
        assert!(draft.supports_local_undo());

        draft.execute_action("draft.append_bullet", &mut store, &effects);
        let body_before_send = draft.editor_text().unwrap().to_string();

        let send1 = draft.execute_action("draft.send", &mut store, &effects);
        assert_eq!(send1.emitted.len(), 1);
        assert!(!draft.is_editable());
        assert!(!draft.supports_local_undo());

        // Second send must NOT emit a duplicate effect
        let send2 = draft.execute_action("draft.send", &mut store, &effects);
        assert!(send2.emitted.is_empty());

        // Append, set_editor_text, and local_undo/redo must all be rejected
        draft.execute_action("draft.append_bullet", &mut store, &effects);
        assert!(!draft.set_editor_text("mutated".into()));
        assert!(!draft.local_undo());
        assert!(!draft.local_redo());
        assert_eq!(draft.editor_text().unwrap(), body_before_send);
    }

    #[test]
    fn contact_compose_targets_selected_contact_email() {
        let mut store = DemoStore::seeded();
        let effects = EffectLog::default();
        let mut card = PanelInstance::from_key(
            PanelId(2),
            PanelKey::new("contacts.card", "ct-marcus"),
            &store,
        );
        let outcome = card.execute_action("contact.compose", &mut store, &effects);
        let target = match outcome.effect_action {
            ActionEffect::OpenChild { target, .. } => target,
            other => panic!("Expected OpenChild, got {:?}", other),
        };
        let draft = PanelInstance::from_key(
            PanelId(3),
            PanelKey::new(target.kind, target.arg),
            &store,
        );
        let view = draft.render_view(&store, &effects);
        assert!(view.about.contains("mchen@systems.dev"));
    }

    #[test]
    fn unknown_keys_and_extreme_sql_row_indices_never_panic_or_silently_fallback() {
        let store = DemoStore::seeded();
        let effects = EffectLog::default();

        let bad_row = PanelInstance::from_key(
            PanelId(10),
            PanelKey::new("sql.row", format!("mail_threads:{}", usize::MAX)),
            &store,
        );
        let row_view = bad_row.render_view(&store, &effects);
        assert_eq!(row_view.title, "Row not found");

        let bad_query = PanelInstance::from_key(
            PanelId(11),
            PanelKey::new("sql.query", "nonexistent_table"),
            &store,
        );
        let q_view = bad_query.render_view(&store, &effects);
        assert_eq!(q_view.title, "Table not found");

        let bad_note = PanelInstance::from_key(
            PanelId(12),
            PanelKey::new("notes.doc", "missing-note"),
            &store,
        );
        assert_eq!(bad_note.title(&store, &effects), "Untitled");

        let root_dir = PanelInstance::from_key(PanelId(13), PanelKey::new("files.dir", "/"), &store);
        assert_eq!(root_dir.title(&store, &effects), "/");

        let trail_dir =
            PanelInstance::from_key(PanelId(14), PanelKey::new("files.dir", "/superapp/"), &store);
        assert_eq!(trail_dir.title(&store, &effects), "superapp/");
    }

    #[test]
    fn effects_log_supports_applied_and_kind_filters() {
        let store = DemoStore::seeded();
        let mut effects = EffectLog::default();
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
        let view = panel.render_view(&store, &effects);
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
    fn thread_archive_is_idempotent() {
        let mut store = DemoStore::seeded();
        let effects = EffectLog::default();
        let mut thread = PanelInstance::from_key(
            PanelId(21),
            PanelKey::new("mail.thread", "thr-101"),
            &store,
        );
        let first = thread.execute_action("thread.archive", &mut store, &effects);
        assert_eq!(first.emitted.len(), 1);
        let second = thread.execute_action("thread.archive", &mut store, &effects);
        assert!(second.emitted.is_empty());
    }
}
