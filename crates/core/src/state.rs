//! Top-level Superapp v2 Shell State.
//!
//! Coordinates Loci, linear Hierarchies, Sidebar shelf, Preview, Shared Footer
//! actions, Notifications, Global Records, Launcher (including move-existing-to-sidebar),
//! Overview drag-and-drop operations, Panel Context provenance, Local Undo dispatch,
//! and Dedicated Navigational History.

use std::collections::HashMap;

use crate::apps::{ActionEffect, DemoStore, LaunchTemplate, PanelInstance, launch_catalog};
use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::history::{NavEventKind, NavHistory};
use crate::layout::{LayoutConfig, StageLayout, compute_stage_layout};
use crate::locus::{Locus, LocusId};
use crate::panel::{
    ChildRef, PanelAction, PanelContext, PanelId, PanelKey, PanelRef, PanelView, PanelWidth,
};
use crate::ui::{NavTarget, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    None,
    Launcher,
    Overview,
    History,
    ContextInspector,
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u64,
    pub message: String,
    pub tone: Tone,
}

#[derive(Clone, Debug)]
pub struct GlobalRecord {
    pub label: String,
    pub value: String,
    pub tone: Tone,
}

#[derive(Clone, Debug)]
pub struct FooterSnapshot {
    pub focused_title: String,
    pub focused_actions: Vec<PanelAction>,
    pub preview_title: Option<String>,
    pub preview_actions: Vec<PanelAction>,
    pub global_records: Vec<GlobalRecord>,
    pub notification: Option<Notification>,
}

/// Information about an existing open panel matched in the Launcher.
#[derive(Clone, Debug)]
pub struct ExistingMatch {
    pub panel_id: PanelId,
    pub locus_id: LocusId,
    pub locus_name: String,
    pub hierarchy_id: HierarchyId,
    pub is_in_current_locus: bool,
    pub is_active_hierarchy: bool,
    pub descendant_count: usize,
}

#[derive(Clone, Debug)]
pub struct LauncherItem {
    pub template: LaunchTemplate,
    pub existing: Option<ExistingMatch>,
}

/// Target for Overview drag-and-drop operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropDestination {
    /// Move panel (+ child chain) into this Locus's sidebar as a new hierarchy.
    LocusSidebar(LocusId),
    /// Move panel (+ child chain) into this Locus and activate it immediately.
    LocusActive(LocusId),
    /// Extract panel (+ child chain) into a brand-new Locus.
    NewLocus,
}

pub struct ShellState {
    pub store: DemoStore,
    pub panels: HashMap<PanelId, PanelInstance>,
    pub loci: Vec<Locus>,
    pub active_locus: usize,
    pub history: NavHistory,
    pub overlay: OverlayMode,
    pub launcher_query: String,
    pub launcher_selected: usize,
    pub notifications: Vec<Notification>,
    pub dark_mode: bool,
    next_panel_id: u64,
    next_hierarchy_id: u64,
    next_locus_id: u64,
    next_notif_id: u64,
}

impl Default for ShellState {
    fn default() -> Self {
        Self::demo()
    }
}

impl ShellState {
    /// Boots the prototype with 3 well-structured Loci demonstrating every v2 concept.
    pub fn demo() -> Self {
        let mut s = Self {
            store: DemoStore::seeded(),
            panels: HashMap::new(),
            loci: Vec::new(),
            active_locus: 0,
            history: NavHistory::new(),
            overlay: OverlayMode::None,
            launcher_query: String::new(),
            launcher_selected: 0,
            notifications: Vec::new(),
            dark_mode: false,
            next_panel_id: 1,
            next_hierarchy_id: 1,
            next_locus_id: 1,
            next_notif_id: 1,
        };

        // --- Locus 1: Comms (active on boot, Inbox + Preview Thread + 2 sidebar chains) ---
        let p_inbox = s.spawn_panel(PanelKey::new("mail.inbox", "primary"));
        let p_thr1 = s.spawn_panel(PanelKey::new("mail.thread", "thr-101"));
        let mut h_inbox = Hierarchy::new(s.alloc_hierarchy_id(), p_inbox);
        h_inbox.open_child(p_inbox, p_thr1, true); // Thread open in Preview!

        let p_contacts = s.spawn_panel(PanelKey::new("contacts.list", "all"));
        let p_elena = s.spawn_panel(PanelKey::new("contacts.card", "ct-elena"));
        let mut h_contacts = Hierarchy::new(s.alloc_hierarchy_id(), p_contacts);
        h_contacts.open_child(p_contacts, p_elena, false);

        let p_draft = s.spawn_panel(PanelKey::new("mail.draft", "thr-101"));
        let h_draft = Hierarchy::new(s.alloc_hierarchy_id(), p_draft);

        let mut l_comms = Locus::new(s.alloc_locus_id(), "Comms", Tone::Primary, h_inbox);
        l_comms.push_sidebar_hierarchy(h_contacts, false);
        l_comms.push_sidebar_hierarchy(h_draft, false);
        l_comms.sidebar_open = false;

        // --- Locus 2: Notes & Spec (Notes Index -> Manifesto Editor -> Backlinks + Roadmap in sidebar) ---
        let p_notes = s.spawn_panel(PanelKey::new("notes.index", "all"));
        let p_manifesto = s.spawn_panel(PanelKey::new("notes.doc", "note-manifesto"));
        let p_backlinks = s.spawn_panel(PanelKey::new("notes.backlinks", "note-manifesto"));
        let mut h_notes = Hierarchy::new(s.alloc_hierarchy_id(), p_notes);
        h_notes.open_child(p_notes, p_manifesto, false);
        h_notes.open_child(p_manifesto, p_backlinks, true); // Manifesto focused, Backlinks in preview

        let p_roadmap = s.spawn_panel(PanelKey::new("tasks.roadmap", "v2"));
        let p_ms = s.spawn_panel(PanelKey::new("tasks.milestone", "ms-proto"));
        let mut h_roadmap = Hierarchy::new(s.alloc_hierarchy_id(), p_roadmap);
        h_roadmap.open_child(p_roadmap, p_ms, false);

        let mut l_notes = Locus::new(s.alloc_locus_id(), "Notes & Spec", Tone::Positive, h_notes);
        l_notes.push_sidebar_hierarchy(h_roadmap, false);

        // --- Locus 3: Workspace & Data (Files Browser -> Crates Dir + SQL & Agents in sidebar) ---
        let p_files = s.spawn_panel(PanelKey::new("files.dir", "/superapp"));
        let p_crates = s.spawn_panel(PanelKey::new("files.dir", "/superapp/crates"));
        let mut h_files = Hierarchy::new(s.alloc_hierarchy_id(), p_files);
        h_files.open_child(p_files, p_crates, true);

        let p_tables = s.spawn_panel(PanelKey::new("sql.tables", "local"));
        let p_query = s.spawn_panel(PanelKey::new("sql.query", "mail_threads"));
        let p_row = s.spawn_panel(PanelKey::new("sql.row", "mail_threads:0"));
        let mut h_sql = Hierarchy::new(s.alloc_hierarchy_id(), p_tables);
        h_sql.open_child(p_tables, p_query, false);
        h_sql.open_child(p_query, p_row, true);

        let p_agents = s.spawn_panel(PanelKey::new("agent.sessions", "all"));
        let p_ag1 = s.spawn_panel(PanelKey::new("agent.session", "ag-layout"));
        let mut h_agents = Hierarchy::new(s.alloc_hierarchy_id(), p_agents);
        h_agents.open_child(p_agents, p_ag1, false);

        let mut l_data = Locus::new(s.alloc_locus_id(), "Files & Data", Tone::Preview, h_files);
        l_data.push_sidebar_hierarchy(h_sql, false);
        l_data.push_sidebar_hierarchy(h_agents, false);

        s.loci = vec![l_comms, l_notes, l_data];
        s.active_locus = 0;

        s.record_current_nav(NavEventKind::Boot);
        s.push_notification(
            "Superapp v2 ready · Cmd+K launch · Cmd+O overview · Cmd+\\ sidebar",
            Tone::Primary,
        );
        s
    }

    fn alloc_panel_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id += 1;
        id
    }

    fn alloc_hierarchy_id(&mut self) -> HierarchyId {
        let id = HierarchyId(self.next_hierarchy_id);
        self.next_hierarchy_id += 1;
        id
    }

    fn alloc_locus_id(&mut self) -> LocusId {
        let id = LocusId(self.next_locus_id);
        self.next_locus_id += 1;
        id
    }

    pub fn spawn_panel(&mut self, key: PanelKey) -> PanelId {
        let id = self.alloc_panel_id();
        let inst = PanelInstance::from_key(id, key, &self.store);
        self.panels.insert(id, inst);
        id
    }

    pub fn push_notification(&mut self, message: impl Into<String>, tone: Tone) {
        let id = self.next_notif_id;
        self.next_notif_id += 1;
        self.notifications.push(Notification {
            id,
            message: message.into(),
            tone,
        });
        if self.notifications.len() > 20 {
            self.notifications.remove(0);
        }
    }

    pub fn latest_notification(&self) -> Option<&Notification> {
        self.notifications.last()
    }

    pub fn current_locus(&self) -> &Locus {
        &self.loci[self.active_locus]
    }

    pub fn current_locus_mut(&mut self) -> &mut Locus {
        &mut self.loci[self.active_locus]
    }

    pub fn active_hierarchy(&self) -> Option<&Hierarchy> {
        self.current_locus().active()
    }

    pub fn focused_panel_id(&self) -> Option<PanelId> {
        self.active_hierarchy().and_then(|h| h.focused_panel())
    }

    pub fn preview_panel_id(&self) -> Option<PanelId> {
        self.active_hierarchy().and_then(|h| h.preview_panel())
    }

    pub fn panel_view(&self, id: PanelId) -> Option<PanelView> {
        self.panels.get(&id).map(|p| p.render_view(&self.store))
    }

    pub fn panel_title(&self, id: PanelId) -> String {
        self.panel_view(id)
            .map(|v| v.title)
            .unwrap_or_else(|| format!("Panel #{}", id.0))
    }

    pub fn compute_layout(&self, viewport_width: f32) -> StageLayout {
        let locus = self.current_locus();
        let Some(h) = locus.active() else {
            return compute_stage_layout(
                viewport_width,
                locus.sidebar_open,
                &[],
                0,
                None,
                locus.camera_x,
                LayoutConfig::default(),
            );
        };
        let widths: Vec<PanelWidth> = h
            .panels
            .iter()
            .map(|id| {
                self.panels
                    .get(id)
                    .map(|p| p.max_width)
                    .unwrap_or(PanelWidth::new(5))
            })
            .collect();

        compute_stage_layout(
            viewport_width,
            locus.sidebar_open,
            &widths,
            h.focused_index,
            h.preview_index(),
            locus.camera_x,
            LayoutConfig::default(),
        )
    }

    pub fn sync_camera(&mut self, viewport_width: f32) {
        let layout = self.compute_layout(viewport_width);
        self.current_locus_mut().camera_x = layout.camera_x;
    }

    pub fn scroll_stage_by(&mut self, delta_x: f32, viewport_width: f32) {
        let layout = self.compute_layout(viewport_width);
        let next = (self.current_locus().camera_x + delta_x).clamp(0.0, layout.max_scroll);
        self.current_locus_mut().camera_x = next;
    }

    fn record_current_nav(&mut self, kind: NavEventKind) {
        let locus = self.current_locus();
        let locus_id = locus.id;
        let locus_name = locus.name.clone();
        if let Some(h) = locus.active()
            && let Some(pid) = h.focused_panel()
            && let Some(view) = self.panel_view(pid)
        {
            self.history.record(
                kind,
                locus_id,
                locus_name,
                h.id,
                pid,
                view.key,
                view.title,
            );
        }
    }

    // -------------------------------------------------------------------------
    // Navigation & Focus
    // -------------------------------------------------------------------------

    pub fn switch_locus_index(&mut self, index: usize) {
        if index < self.loci.len() && index != self.active_locus {
            self.active_locus = index;
            self.record_current_nav(NavEventKind::SwitchedLocus);
            let name = self.current_locus().name.clone();
            self.push_notification(format!("Switched to Locus \"{}\"", name), Tone::Primary);
        }
    }

    pub fn switch_locus_by_id(&mut self, id: LocusId) {
        if let Some(idx) = self.loci.iter().position(|l| l.id == id) {
            self.switch_locus_index(idx);
        }
    }

    pub fn toggle_sidebar(&mut self) {
        let open = {
            let l = self.current_locus_mut();
            l.sidebar_open = !l.sidebar_open;
            l.sidebar_open
        };
        self.push_notification(
            if open {
                "Sidebar opened (right 1/3 · panels adapted)"
            } else {
                "Sidebar closed (full 12-unit stage)"
            },
            Tone::Neutral,
        );
    }

    pub fn activate_sidebar_hierarchy(&mut self, hierarchy_id: HierarchyId) {
        if self.current_locus_mut().activate_hierarchy(hierarchy_id) {
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
            if let Some(pid) = self.focused_panel_id() {
                let title = self.panel_title(pid);
                self.push_notification(format!("Activated chain \"{}\"", title), Tone::Primary);
            }
        }
    }

    pub fn focus_panel(&mut self, panel_id: PanelId) {
        if let Some(h) = self.current_locus_mut().active_mut()
            && h.focus_panel(panel_id)
        {
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn focus_left(&mut self) {
        if let Some(h) = self.current_locus_mut().active_mut()
            && h.focus_left().is_some()
        {
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn focus_right(&mut self) {
        let was_preview = self
            .active_hierarchy()
            .map(|h| h.preview_active)
            .unwrap_or(false);
        if let Some(h) = self.current_locus_mut().active_mut()
            && h.focus_right().is_some()
        {
            self.record_current_nav(if was_preview {
                NavEventKind::PromotedPreview
            } else {
                NavEventKind::FocusedPanel
            });
        }
    }

    pub fn promote_preview(&mut self) -> bool {
        if let Some(h) = self.current_locus_mut().active_mut()
            && let Some(pid) = h.promote_preview()
        {
            self.record_current_nav(NavEventKind::PromotedPreview);
            let title = self.panel_title(pid);
            self.push_notification(format!("Focused \"{}\"", title), Tone::Primary);
            return true;
        }
        false
    }

    pub fn open_child_from(&mut self, parent_id: PanelId, target: NavTarget, as_preview: bool) {
        // Avoid respawning if the exact same child key is already open directly to the right.
        if let Some(h) = self.active_hierarchy()
            && let Some((existing_child, is_preview)) = h.child_of(parent_id)
            && let Some(inst) = self.panels.get(&existing_child)
            && inst.key.kind == target.kind
            && inst.key.arg == target.arg
        {
            if !as_preview && is_preview {
                self.promote_preview();
            } else if !as_preview {
                self.focus_panel(existing_child);
            }
            return;
        }

        let child_id = self.spawn_panel(PanelKey::new(target.kind, target.arg));
        let replaced = self
            .current_locus_mut()
            .active_mut()
            .map(|h| h.open_child(parent_id, child_id, as_preview))
            .unwrap_or_default();

        for dead in replaced {
            self.panels.remove(&dead);
        }

        if as_preview {
            let locus = self.current_locus();
            let locus_id = locus.id;
            let locus_name = locus.name.clone();
            if let Some(h) = locus.active()
                && let Some(view) = self.panel_view(child_id)
            {
                self.history.record(
                    NavEventKind::PreviewedPanel,
                    locus_id,
                    locus_name,
                    h.id,
                    child_id,
                    view.key,
                    view.title,
                );
            }
        } else {
            self.record_current_nav(NavEventKind::OpenedPanel);
        }
    }

    pub fn close_panel(&mut self, panel_id: PanelId) {
        let closed_title = self.panel_title(panel_id);
        let mut closed_ids = Vec::new();
        let mut removed_hierarchy = false;

        if let Some(h) = self.current_locus_mut().active_mut()
            && let Some((detached, survives)) = h.close_panel(panel_id)
        {
            closed_ids = detached;
            if !survives {
                removed_hierarchy = true;
            }
        }

        if closed_ids.is_empty() {
            return;
        }

        for id in closed_ids {
            self.panels.remove(&id);
        }

        if removed_hierarchy {
            let h_id = self.current_locus().active_hierarchy_id();
            if let Some(h_id) = h_id {
                self.current_locus_mut().remove_hierarchy(h_id);
            }
            // If Locus now has no hierarchies, spawn a fresh Inbox or switch Locus.
            if self.current_locus().hierarchies.is_empty() {
                if self.loci.len() > 1 {
                    self.loci.remove(self.active_locus);
                    self.active_locus = self.active_locus.min(self.loci.len() - 1);
                } else {
                    let root = self.spawn_panel(PanelKey::new("mail.inbox", "primary"));
                    let h = Hierarchy::new(self.alloc_hierarchy_id(), root);
                    self.current_locus_mut().push_sidebar_hierarchy(h, true);
                }
            }
        }

        self.record_current_nav(NavEventKind::ClosedPanel);
        self.push_notification(format!("Closed \"{}\"", closed_title), Tone::Neutral);
    }

    pub fn close_focused_panel(&mut self) {
        if let Some(pid) = self.focused_panel_id() {
            self.close_panel(pid);
        }
    }

    // -------------------------------------------------------------------------
    // Reusable ListView & Item Interaction (Search, Marks, Live Preview)
    // -------------------------------------------------------------------------

    pub fn is_focused_filter_active(&self) -> bool {
        self.focused_panel_id()
            .and_then(|pid| self.panels.get(&pid))
            .is_some_and(|p| p.is_filter_focused())
    }

    pub fn focus_list_filter(&mut self, panel_id: PanelId) -> bool {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.focus_filter();
            return true;
        }
        false
    }

    pub fn blur_focused_list_filter(&mut self) -> bool {
        if let Some(pid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&pid)
            && let Some(ls) = p.list_state_mut()
            && ls.filter_focused
        {
            ls.blur_filter();
            return true;
        }
        false
    }

    pub fn list_filter_type(&mut self, text: &str) {
        if let Some(pid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&pid)
            && let Some(ls) = p.list_state_mut()
        {
            ls.push_filter_str(text);
        }
    }

    pub fn list_filter_backspace(&mut self) {
        if let Some(pid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&pid)
            && let Some(ls) = p.list_state_mut()
        {
            ls.pop_filter_char();
        }
    }

    pub fn list_filter_clear(&mut self, panel_id: PanelId) {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.clear_filter();
        }
    }

    pub fn list_filter_insert_tag(&mut self, panel_id: PanelId, tag: &str) {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.focus_filter();
            if !ls.filter_text.is_empty() && !ls.filter_text.ends_with(' ') {
                ls.push_filter_str(" ");
            }
            ls.push_filter_str(tag);
            if !tag.ends_with(':') {
                ls.push_filter_str(" ");
            }
        }
    }

    pub fn list_autocomplete_step(&mut self, delta: isize) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        let tags = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store))
            .map(|(_, tags)| tags)
            .unwrap_or_default();
        self.panels
            .get_mut(&pid)
            .and_then(|p| p.list_state_mut())
            .is_some_and(|ls| ls.step_autocomplete(delta, &tags))
    }

    pub fn list_autocomplete_accept(&mut self, panel_id: PanelId, index: Option<usize>) -> bool {
        let tags = self
            .panels
            .get(&panel_id)
            .and_then(|p| p.list_source(&self.store))
            .map(|(_, tags)| tags)
            .unwrap_or_default();
        self.panels
            .get_mut(&panel_id)
            .and_then(|p| p.list_state_mut())
            .is_some_and(|ls| ls.accept_autocomplete(index, &tags))
    }

    /// Walks cursor up/down (with optional Shift range marking). For any ListView,
    /// walking rows automatically previews the landing item without leaving focus!
    pub fn move_focused_selection(&mut self, delta: isize, extend_marks: bool) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        let is_list = self.panels.get(&pid).is_some_and(|p| p.list_state().is_some());
        let target = {
            let store = &self.store;
            self.panels
                .get_mut(&pid)
                .and_then(|p| p.move_selection(delta, extend_marks, store))
        };
        let has_preview = self
            .active_hierarchy()
            .map(|h| h.preview_active)
            .unwrap_or(false);
        if let Some(target) = target
            && (is_list || has_preview)
        {
            self.open_child_from(pid, target, true);
        }
    }

    /// Click/tap on a reusable ListView row: selects cursor and previews (single click)
    /// or opens focused (double click); Shift+click extends multi-selection marks.
    pub fn click_listview_row(
        &mut self,
        panel_id: PanelId,
        row_key: &str,
        shift_range: bool,
        open_focused: bool,
    ) {
        self.focus_panel(panel_id);
        let target = {
            let store = &self.store;
            self.panels
                .get_mut(&panel_id)
                .and_then(|p| p.select_list_key(row_key, shift_range, store))
        };
        if let Some(target) = target {
            self.open_child_from(panel_id, target, !open_focused);
        }
    }

    /// Toggle multi-selection mark on a specific ListView row (gutter tap / checkbox click).
    pub fn toggle_listview_mark_key(&mut self, panel_id: PanelId, row_key: &str) {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            let added = ls.toggle_mark_key(row_key);
            let total = ls.marked_count();
            self.push_notification(
                if added {
                    format!("Marked item ({} selected)", total)
                } else {
                    format!("Unmarked item ({} selected)", total)
                },
                Tone::Positive,
            );
        }
    }

    /// Spacebar in a ListView toggles multi-selection mark on the cursor row.
    /// In a Checklist panel, Space toggles task completion.
    pub fn trigger_space_action(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        if let Some((rows, tags)) = self.panels.get(&pid).and_then(|p| p.list_source(&self.store)) {
            let outcome = self
                .panels
                .get_mut(&pid)
                .and_then(|p| p.list_state_mut())
                .and_then(|ls| {
                    let (_, added) = ls.toggle_mark_cursor(&rows, &tags)?;
                    Some((added, ls.marked_count()))
                });
            if let Some((added, total)) = outcome {
                self.push_notification(
                    if added {
                        format!("Marked row ({} selected · batch actions in footer)", total)
                    } else if total > 0 {
                        format!("Unmarked row ({} remaining)", total)
                    } else {
                        "Cleared last mark".into()
                    },
                    Tone::Positive,
                );
            }
            return;
        }
        // Fallback for Checklist / non-ListView panels
        self.run_panel_action(pid, "milestone.toggle_task");
    }

    pub fn mark_all_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        if let Some((rows, tags)) = self.panels.get(&pid).and_then(|p| p.list_source(&self.store))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            let count = ls.mark_all_matching(&rows, &tags);
            self.push_notification(
                format!("Marked all {} matching row(s)", count),
                Tone::Positive,
            );
            return true;
        }
        false
    }

    pub fn clear_marks_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        if let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
            && ls.has_marks()
        {
            let n = ls.clear_marks();
            self.push_notification(format!("Cleared {} mark(s)", n), Tone::Neutral);
            return true;
        }
        false
    }

    pub fn click_list_row(&mut self, panel_id: PanelId, row_index: usize, open_focused: bool) {
        self.focus_panel(panel_id);
        let target = {
            let store = &self.store;
            self.panels
                .get_mut(&panel_id)
                .and_then(|p| p.select_non_list_row(row_index, store))
        };
        if let Some(target) = target {
            self.open_child_from(panel_id, target, !open_focused);
        }
    }

    pub fn trigger_primary_open(&mut self) {
        if self.promote_preview() {
            return;
        }
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        let target = self
            .panels
            .get(&pid)
            .and_then(|p| p.current_selection_target(&self.store));
        if let Some(target) = target {
            self.open_child_from(pid, target, false);
        }
    }

    pub fn run_panel_action(&mut self, panel_id: PanelId, action_id: &str) {
        let effect = if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.execute_action(action_id, &mut self.store)
        } else {
            ActionEffect::None
        };

        match effect {
            ActionEffect::None => {}
            ActionEffect::Notify(msg, tone) => self.push_notification(msg, tone),
            ActionEffect::OpenChild { target, preview } => {
                self.open_child_from(panel_id, target, preview);
            }
            ActionEffect::CloseSelf => self.close_panel(panel_id),
        }
    }

    pub fn run_focused_shortcut(&mut self, key: &str, shift: bool) -> bool {
        if shift {
            if let Some(prev_id) = self.preview_panel_id()
                && let Some(view) = self.panel_view(prev_id)
            {
                let wanted = format!("⇧{}", key.to_uppercase());
                if let Some(act) = view
                    .actions
                    .iter()
                    .find(|a| a.enabled && a.preview_shortcut.as_deref() == Some(wanted.as_str()))
                {
                    let aid = act.id.clone();
                    self.run_panel_action(prev_id, &aid);
                    return true;
                }
            }
            return false;
        }

        if let Some(fid) = self.focused_panel_id()
            && let Some(view) = self.panel_view(fid)
            && let Some(act) = view
                .actions
                .iter()
                .find(|a| a.enabled && a.shortcut.as_deref() == Some(key))
        {
            let aid = act.id.clone();
            self.run_panel_action(fid, &aid);
            return true;
        }
        false
    }

    // -------------------------------------------------------------------------
    // Panel-Local Undo / Redo (Cmd+Z / Cmd+Shift+Z)
    // -------------------------------------------------------------------------

    pub fn dispatch_local_undo(&mut self) {
        let Some(fid) = self.focused_panel_id() else {
            return;
        };
        let res = self.panels.get_mut(&fid).map(|p| p.local_undo());
        match res {
            Some(Ok(msg)) => self.push_notification(msg, Tone::Primary),
            Some(Err(msg)) => self.push_notification(msg, Tone::Warning),
            None => {}
        }
    }

    pub fn dispatch_local_redo(&mut self) {
        let Some(fid) = self.focused_panel_id() else {
            return;
        };
        let res = self.panels.get_mut(&fid).map(|p| p.local_redo());
        match res {
            Some(Ok(msg)) => self.push_notification(msg, Tone::Primary),
            Some(Err(msg)) => self.push_notification(msg, Tone::Warning),
            None => {}
        }
    }

    pub fn edit_focused_text(&mut self, next: String) {
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            p.set_editor_text(next);
        }
    }

    // -------------------------------------------------------------------------
    // Extract & Move Operations (Sidebar, New Locus, Overview DnD)
    // -------------------------------------------------------------------------

    /// Locates a panel across all Loci and hierarchies.
    pub fn locate_panel(&self, panel_id: PanelId) -> Option<(usize, usize, usize)> {
        for (l_idx, locus) in self.loci.iter().enumerate() {
            if let Some((h_idx, p_idx)) = locus.find_panel(panel_id) {
                return Some((l_idx, h_idx, p_idx));
            }
        }
        None
    }

    /// Detaches `panel_id` along with its entire child chain from wherever it lives,
    /// severing its parent link cleanly.
    fn detach_panel_subtree(&mut self, panel_id: PanelId) -> Option<Vec<PanelId>> {
        let (l_idx, h_idx, _) = self.locate_panel(panel_id)?;
        let (chain, survives) = self.loci[l_idx].hierarchies[h_idx].detach_subtree(panel_id)?;
        if !survives {
            let h_id = self.loci[l_idx].hierarchies[h_idx].id;
            self.loci[l_idx].remove_hierarchy(h_id);
        }
        // Clean up an empty non-only Locus if we moved its very last hierarchy away.
        if self.loci[l_idx].hierarchies.is_empty() && self.loci.len() > 1 {
            self.loci.remove(l_idx);
            if self.active_locus >= self.loci.len() {
                self.active_locus = self.loci.len() - 1;
            } else if l_idx < self.active_locus {
                self.active_locus -= 1;
            }
        }
        Some(chain)
    }

    /// Moves any existing panel (+ its child hierarchy, losing its parent link) to a
    /// target Locus's sidebar, active stage, or extracts it into a brand-new Locus.
    pub fn relocate_panel(&mut self, panel_id: PanelId, dest: DropDestination) -> bool {
        let title = self.panel_title(panel_id);
        let Some(chain) = self.detach_panel_subtree(panel_id) else {
            return false;
        };
        let child_count = chain.len().saturating_sub(1);
        let new_h_id = self.alloc_hierarchy_id();
        let Some(new_hierarchy) = Hierarchy::from_chain(new_h_id, chain) else {
            return false;
        };

        let suffix = if child_count > 0 {
            format!(" (+{} child{})", child_count, if child_count == 1 { "" } else { "ren" })
        } else {
            String::new()
        };

        match dest {
            DropDestination::LocusSidebar(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    let make_active = self.loci[l_idx].hierarchies.is_empty();
                    self.loci[l_idx].push_sidebar_hierarchy(new_hierarchy, make_active);
                    self.loci[l_idx].sidebar_open = true;
                    let lname = self.loci[l_idx].name.clone();
                    self.record_current_nav(NavEventKind::MovedToSidebar);
                    self.push_notification(
                        format!("Moved \"{}\"{} to {} sidebar", title, suffix, lname),
                        Tone::Preview,
                    );
                    true
                } else {
                    false
                }
            }
            DropDestination::LocusActive(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    self.loci[l_idx].push_sidebar_hierarchy(new_hierarchy, true);
                    self.active_locus = l_idx;
                    let lname = self.loci[l_idx].name.clone();
                    self.record_current_nav(NavEventKind::SwitchedHierarchy);
                    self.push_notification(
                        format!("Activated \"{}\"{} in {}", title, suffix, lname),
                        Tone::Primary,
                    );
                    true
                } else {
                    false
                }
            }
            DropDestination::NewLocus => {
                let lid = self.alloc_locus_id();
                let tones = [Tone::Primary, Tone::Positive, Tone::Preview];
                let accent = tones[self.loci.len() % tones.len()];
                let locus_name = title.clone();
                let locus = Locus::new(lid, locus_name.clone(), accent, new_hierarchy);
                self.loci.push(locus);
                self.active_locus = self.loci.len() - 1;
                self.record_current_nav(NavEventKind::ExtractedToLocus);
                self.push_notification(
                    format!("Extracted \"{}\"{} into new Locus", locus_name, suffix),
                    Tone::Positive,
                );
                true
            }
        }
    }

    pub fn move_panel_to_current_sidebar(&mut self, panel_id: PanelId) -> bool {
        let lid = self.current_locus().id;
        self.relocate_panel(panel_id, DropDestination::LocusSidebar(lid))
    }

    pub fn extract_panel_to_new_locus(&mut self, panel_id: PanelId) -> bool {
        self.relocate_panel(panel_id, DropDestination::NewLocus)
    }

    // -------------------------------------------------------------------------
    // Launcher
    // -------------------------------------------------------------------------

    pub fn launcher_results(&self) -> Vec<LauncherItem> {
        let q = self.launcher_query.trim().to_lowercase();
        let current_locus_id = self.current_locus().id;

        launch_catalog(&self.store)
            .into_iter()
            .filter(|tpl| {
                if q.is_empty() {
                    return true;
                }
                tpl.title.to_lowercase().contains(&q)
                    || tpl.kind_label.to_lowercase().contains(&q)
                    || tpl.subtitle.to_lowercase().contains(&q)
                    || tpl.key.display().to_lowercase().contains(&q)
            })
            .map(|template| {
                let existing = self.find_existing_by_key(&template.key, current_locus_id);
                LauncherItem { template, existing }
            })
            .collect()
    }

    fn find_existing_by_key(&self, key: &PanelKey, current_locus_id: LocusId) -> Option<ExistingMatch> {
        for locus in &self.loci {
            for (h_idx, h) in locus.hierarchies.iter().enumerate() {
                for (p_idx, &pid) in h.panels.iter().enumerate() {
                    if let Some(inst) = self.panels.get(&pid)
                        && inst.key == *key
                    {
                        return Some(ExistingMatch {
                            panel_id: pid,
                            locus_id: locus.id,
                            locus_name: locus.name.clone(),
                            hierarchy_id: h.id,
                            is_in_current_locus: locus.id == current_locus_id,
                            is_active_hierarchy: h_idx == locus.active_hierarchy,
                            descendant_count: h.panels.len().saturating_sub(p_idx + 1),
                        });
                    }
                }
            }
        }
        None
    }

    /// Launches a panel into the current Locus's sidebar (optionally activating it).
    pub fn launch_into_sidebar(&mut self, key: PanelKey, activate: bool) {
        let pid = self.spawn_panel(key);
        let title = self.panel_title(pid);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        locus.push_sidebar_hierarchy(h, activate);
        locus.sidebar_open = true;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::OpenedPanel);
        self.push_notification(
            if activate {
                format!("Opened \"{}\" in current Locus", title)
            } else {
                format!("Opened \"{}\" in sidebar", title)
            },
            Tone::Primary,
        );
    }

    /// Launches a panel into a brand-new Locus.
    pub fn launch_into_new_locus(&mut self, key: PanelKey) {
        let pid = self.spawn_panel(key);
        let title = self.panel_title(pid);
        let h_id = self.alloc_hierarchy_id();
        let l_id = self.alloc_locus_id();
        let tones = [Tone::Primary, Tone::Positive, Tone::Preview];
        let accent = tones[self.loci.len() % tones.len()];
        let locus = Locus::new(l_id, title.clone(), accent, Hierarchy::new(h_id, pid));
        self.loci.push(locus);
        self.active_locus = self.loci.len() - 1;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::ExtractedToLocus);
        self.push_notification(format!("Opened \"{}\" in new Locus", title), Tone::Positive);
    }

    /// Switches directly to an already existing panel wherever it lives.
    pub fn switch_to_existing_panel(&mut self, panel_id: PanelId) {
        if let Some((l_idx, h_idx, _)) = self.locate_panel(panel_id) {
            self.active_locus = l_idx;
            self.loci[l_idx].active_hierarchy = h_idx;
            self.loci[l_idx].hierarchies[h_idx].focus_panel(panel_id);
            self.overlay = OverlayMode::None;
            self.launcher_query.clear();
            let title = self.panel_title(panel_id);
            self.record_current_nav(NavEventKind::FocusedPanel);
            self.push_notification(format!("Switched to \"{}\"", title), Tone::Primary);
        }
    }

    /// Launcher option: do NOT switch to an existing panel; move it (+ children)
    /// into the current Locus's sidebar instead.
    pub fn launcher_move_existing_to_sidebar(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.move_panel_to_current_sidebar(panel_id);
    }

    // -------------------------------------------------------------------------
    // Dedicated Navigational History (Back / Forward / Jump)
    // -------------------------------------------------------------------------

    pub fn nav_back(&mut self) {
        if let Some(entry) = self.history.back() {
            self.restore_nav_entry(entry);
        } else {
            self.push_notification("At start of navigational history", Tone::Neutral);
        }
    }

    pub fn nav_forward(&mut self) {
        if let Some(entry) = self.history.forward() {
            self.restore_nav_entry(entry);
        } else {
            self.push_notification("At latest navigational history entry", Tone::Neutral);
        }
    }

    pub fn nav_jump_to(&mut self, index: usize) {
        if let Some(entry) = self.history.jump_to(index) {
            self.overlay = OverlayMode::None;
            self.restore_nav_entry(entry);
        }
    }

    fn restore_nav_entry(&mut self, entry: crate::history::NavEntry) {
        // 1. If the exact panel instance is still alive anywhere, jump right to it.
        if let Some((l_idx, h_idx, _)) = self.locate_panel(entry.panel_id) {
            self.active_locus = l_idx;
            self.loci[l_idx].active_hierarchy = h_idx;
            self.loci[l_idx].hierarchies[h_idx].focus_panel(entry.panel_id);
            self.push_notification(
                format!("History -> {} ({})", entry.title, entry.locus_name),
                Tone::Neutral,
            );
            return;
        }
        // 2. Otherwise switch to its Locus if present and reopen by key in sidebar.
        if let Some(l_idx) = self.loci.iter().position(|l| l.id == entry.locus_id) {
            self.active_locus = l_idx;
        }
        let pid = self.spawn_panel(entry.panel_key);
        let h_id = self.alloc_hierarchy_id();
        self.current_locus_mut()
            .push_sidebar_hierarchy(Hierarchy::new(h_id, pid), true);
        self.push_notification(format!("History reopened \"{}\"", entry.title), Tone::Primary);
    }

    // -------------------------------------------------------------------------
    // Panel Context & Shared Footer Snapshot
    // -------------------------------------------------------------------------

    pub fn build_panel_context(&self, panel_id: PanelId) -> Option<PanelContext> {
        let view = self.panel_view(panel_id)?;
        let (l_idx, h_idx, _) = self.locate_panel(panel_id)?;
        let h = &self.loci[l_idx].hierarchies[h_idx];

        let parent = h.parent_of(panel_id).and_then(|pid| {
            let pv = self.panel_view(pid)?;
            Some(PanelRef {
                id: pid,
                key: pv.key,
                title: pv.title,
            })
        });
        let child = h.child_of(panel_id).and_then(|(cid, is_preview)| {
            let cv = self.panel_view(cid)?;
            Some(ChildRef {
                id: cid,
                key: cv.key,
                title: cv.title,
                is_preview,
            })
        });

        Some(PanelContext {
            panel_id,
            key: view.key,
            kind_label: view.kind_label,
            title: view.title,
            about: view.about,
            width_units: view.max_width.units(),
            parent,
            child,
            sql_queries: view.sql_queries,
            available_actions: view.actions,
        })
    }

    pub fn focused_context(&self) -> Option<PanelContext> {
        self.focused_panel_id()
            .and_then(|pid| self.build_panel_context(pid))
    }

    pub fn footer_snapshot(&self) -> FooterSnapshot {
        let focused_view = self.focused_panel_id().and_then(|id| self.panel_view(id));
        let preview_view = self.preview_panel_id().and_then(|id| self.panel_view(id));

        let unread = self
            .store
            .threads
            .iter()
            .filter(|t| !t.archived && t.unread)
            .count();

        let locus = self.current_locus();
        let chain_len = locus.active().map(|h| h.len()).unwrap_or(0);

        let global_records = vec![
            GlobalRecord {
                label: "LOCUS".into(),
                value: format!("{} ({}/{})", locus.name, self.active_locus + 1, self.loci.len()),
                tone: locus.accent,
            },
            GlobalRecord {
                label: "CHAIN".into(),
                value: format!("{} · {} in shelf", chain_len, locus.hierarchies.len()),
                tone: Tone::Neutral,
            },
            GlobalRecord {
                label: "UNREAD".into(),
                value: unread.to_string(),
                tone: if unread > 0 { Tone::Primary } else { Tone::Neutral },
            },
            GlobalRecord {
                label: "NAV".into(),
                value: format!(
                    "{}/{}",
                    self.history.cursor() + 1,
                    self.history.entries().len().max(1)
                ),
                tone: Tone::Neutral,
            },
        ];

        FooterSnapshot {
            focused_title: focused_view
                .as_ref()
                .map(|v| v.title.clone())
                .unwrap_or_else(|| "None".into()),
            focused_actions: focused_view.map(|v| v.actions).unwrap_or_default(),
            preview_title: preview_view.as_ref().map(|v| v.title.clone()),
            preview_actions: preview_view.map(|v| v.actions).unwrap_or_default(),
            global_records,
            notification: self.latest_notification().cloned(),
        }
    }
}
