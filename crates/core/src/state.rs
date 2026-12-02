//! Top-level Superapp v2 Shell State.
//!
//! Coordinates:
//! - Loci (Main linear hierarchy + right 1/3 Sidebar list of live linear hierarchies)
//! - Sidebar in-place child opening, left/right indicators, and hierarchy switcher
//! - Non-fighting horizontal scroll + focus/preview visibility guarantees
//! - Smooth zoom-out Overview state + Drag-and-Drop relocation
//! - Shared Footer (Focused Actions + Preview Actions + Global Records + Notifications)
//! - Isolated Effects log (zero direct OS side effects in core!)
//! - Dedicated Navigational History & Panel-Local Undo dispatch

use std::collections::HashMap;

use crate::apps::{ActionEffect, DemoStore, LaunchTemplate, PanelInstance, launch_catalog};
use crate::effects::{Effect, EffectLog};
use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::history::{NavEventKind, NavHistory};
use crate::layout::{LayoutConfig, StageLayout, compute_stage_layout};
use crate::locus::{FocusRegion, Locus, LocusId};
use crate::panel::{
    ChildRef, PanelAction, PanelContext, PanelId, PanelKey, PanelRef, PanelView, PanelWidth,
};
use crate::ui::{NavTarget, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    None,
    Launcher,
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
    pub focused_in_sidebar: bool,
    pub focused_actions: Vec<PanelAction>,
    pub preview_title: Option<String>,
    pub preview_actions: Vec<PanelAction>,
    pub global_records: Vec<GlobalRecord>,
    pub notification: Option<Notification>,
}

#[derive(Clone, Debug)]
pub struct SidebarHierarchyTab {
    pub id: HierarchyId,
    pub index: usize,
    pub label: String,
    pub depth: usize,
    pub is_active: bool,
}

/// Complete state needed to render the live right 1/3 Sidebar:
/// the active panel itself, left/right parent-child indicators, and hierarchy switcher.
#[derive(Clone, Debug)]
pub struct SidebarViewInfo {
    pub active_panel: PanelId,
    pub active_hierarchy_id: HierarchyId,
    pub is_focused: bool,
    pub left_parent: Option<(PanelId, String)>,
    pub right_child: Option<(PanelId, String)>,
    pub depth_index: usize,
    pub depth_len: usize,
    pub tabs: Vec<SidebarHierarchyTab>,
}

#[derive(Clone, Debug)]
pub struct ExistingMatch {
    pub panel_id: PanelId,
    pub locus_id: LocusId,
    pub locus_index: usize,
    pub hierarchy_id: HierarchyId,
    pub in_sidebar: bool,
    pub descendant_count: usize,
}

#[derive(Clone, Debug)]
pub struct LauncherItem {
    pub template: LaunchTemplate,
    pub existing: Option<ExistingMatch>,
}

/// Target for zoom-out Overview drag-and-drop and structural panel moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropDestination {
    /// Move panel (+ children, losing parent) into this Locus's right 1/3 Sidebar.
    LocusSidebar(LocusId),
    /// Move panel (+ children, losing parent) to become this Locus's Main hierarchy
    /// (shelving the prior Main hierarchy into its Sidebar).
    LocusMain(LocusId),
    /// Extract panel (+ children, losing parent) into a brand-new Locus.
    NewLocus,
}

/// Where a panel lives: `(locus_idx, sidebar_idx_or_none_for_main, panel_idx)`.
pub type PanelLocation = (usize, Option<usize>, usize);

pub struct ShellState {
    pub store: DemoStore,
    pub panels: HashMap<PanelId, PanelInstance>,
    pub loci: Vec<Locus>,
    pub active_locus: usize,
    pub history: NavHistory,
    /// Zoom-out Overview mode (rendered via smooth spring zoom, NOT a popup modal).
    pub overview_open: bool,
    pub overlay: OverlayMode,
    pub launcher_query: String,
    pub launcher_selected: usize,
    pub notifications: Vec<Notification>,
    pub effects: EffectLog,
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
    pub fn demo() -> Self {
        let mut s = Self {
            store: DemoStore::seeded(),
            panels: HashMap::new(),
            loci: Vec::new(),
            active_locus: 0,
            history: NavHistory::new(),
            overview_open: false,
            overlay: OverlayMode::None,
            launcher_query: String::new(),
            launcher_selected: 0,
            notifications: Vec::new(),
            effects: EffectLog::default(),
            next_panel_id: 1,
            next_hierarchy_id: 1,
            next_locus_id: 1,
            next_notif_id: 1,
        };

        // --- Locus 1: comms ---
        // Main: Inbox (5u) -> Thread (6u, preview)
        // Sidebar: [Contacts -> Elena (shows left/right indicator!), Draft]
        let p_inbox = s.spawn_panel(PanelKey::new("mail.inbox", "primary"));
        let p_thr1 = s.spawn_panel(PanelKey::new("mail.thread", "thr-101"));
        let mut h_inbox = Hierarchy::new(s.alloc_hierarchy_id(), p_inbox);
        h_inbox.open_child(p_inbox, p_thr1, true);

        let p_contacts = s.spawn_panel(PanelKey::new("contacts.list", "all"));
        let p_elena = s.spawn_panel(PanelKey::new("contacts.card", "ct-elena"));
        let mut h_contacts = Hierarchy::new(s.alloc_hierarchy_id(), p_contacts);
        h_contacts.open_child(p_contacts, p_elena, false); // Focused on Elena so left indicator shows Contacts!

        let p_draft = s.spawn_panel(PanelKey::new("mail.draft", "thr-101"));
        let h_draft = Hierarchy::new(s.alloc_hierarchy_id(), p_draft);

        let mut l_comms = Locus::new(s.alloc_locus_id(), h_inbox);
        l_comms.push_sidebar_hierarchy(h_contacts, true);
        l_comms.push_sidebar_hierarchy(h_draft, false);
        l_comms.sidebar_open = false;

        // --- Locus 2 ---
        // Main: Notes Index (4u) -> Manifesto Editor (7u) -> Backlinks (4u, preview) [3 panels -> horizontal scroll!]
        // Sidebar: [Roadmap -> Milestone]
        let p_notes = s.spawn_panel(PanelKey::new("notes.index", "all"));
        let p_manifesto = s.spawn_panel(PanelKey::new("notes.doc", "note-manifesto"));
        let p_backlinks = s.spawn_panel(PanelKey::new("notes.backlinks", "note-manifesto"));
        let mut h_notes = Hierarchy::new(s.alloc_hierarchy_id(), p_notes);
        h_notes.open_child(p_notes, p_manifesto, false);
        h_notes.open_child(p_manifesto, p_backlinks, true);

        let p_roadmap = s.spawn_panel(PanelKey::new("tasks.roadmap", "v2"));
        let p_ms = s.spawn_panel(PanelKey::new("tasks.milestone", "ms-proto"));
        let mut h_roadmap = Hierarchy::new(s.alloc_hierarchy_id(), p_roadmap);
        h_roadmap.open_child(p_roadmap, p_ms, false);

        let mut l_notes = Locus::new(s.alloc_locus_id(), h_notes);
        l_notes.push_sidebar_hierarchy(h_roadmap, true);

        // --- Locus 3 ---
        // Main: Files (/superapp) (5u) -> crates/ (5u, preview)
        // Sidebar: [SQL Tables -> mail_threads, Agents -> Layout Audit]
        let p_files = s.spawn_panel(PanelKey::new("files.dir", "/superapp"));
        let p_crates = s.spawn_panel(PanelKey::new("files.dir", "/superapp/crates"));
        let mut h_files = Hierarchy::new(s.alloc_hierarchy_id(), p_files);
        h_files.open_child(p_files, p_crates, true);

        let p_tables = s.spawn_panel(PanelKey::new("sql.tables", "local"));
        let p_query = s.spawn_panel(PanelKey::new("sql.query", "mail_threads"));
        let mut h_sql = Hierarchy::new(s.alloc_hierarchy_id(), p_tables);
        h_sql.open_child(p_tables, p_query, false);

        let p_agents = s.spawn_panel(PanelKey::new("agent.sessions", "all"));
        let p_ag1 = s.spawn_panel(PanelKey::new("agent.session", "ag-layout"));
        let mut h_agents = Hierarchy::new(s.alloc_hierarchy_id(), p_agents);
        h_agents.open_child(p_agents, p_ag1, false);

        let mut l_data = Locus::new(s.alloc_locus_id(), h_files);
        l_data.push_sidebar_hierarchy(h_sql, true);
        l_data.push_sidebar_hierarchy(h_agents, false);

        s.loci = vec![l_comms, l_notes, l_data];
        s.active_locus = 0;

        s.record_current_nav(NavEventKind::Boot);
        s.push_notification(
            "⌘K launch · ⌘O overview · ⌘\\ sidebar · / filter · Space mark",
            Tone::Neutral,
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
        if self.notifications.len() > 24 {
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

    pub fn main_hierarchy(&self) -> &Hierarchy {
        &self.current_locus().main
    }

    pub fn focused_hierarchy(&self) -> &Hierarchy {
        self.current_locus().focused_hierarchy()
    }

    pub fn is_focus_in_sidebar(&self) -> bool {
        let l = self.current_locus();
        l.focus_region == FocusRegion::Sidebar && l.sidebar_open && !l.sidebar.is_empty()
    }

    pub fn focused_panel_id(&self) -> Option<PanelId> {
        self.focused_hierarchy().focused_panel()
    }

    /// Preview panel only exists in the Main Stage (sidebar displays 1 panel at a time).
    pub fn preview_panel_id(&self) -> Option<PanelId> {
        if self.is_focus_in_sidebar() {
            None
        } else {
            self.main_hierarchy().preview_panel()
        }
    }

    pub fn panel_view(&self, id: PanelId) -> Option<PanelView> {
        self.panels.get(&id).map(|p| p.render_view(&self.store))
    }

    pub fn panel_title(&self, id: PanelId) -> String {
        self.panel_view(id)
            .map(|v| v.title)
            .unwrap_or_else(|| format!("Panel #{}", id.0))
    }

    /// Information needed to render the live right 1/3 Sidebar for any Locus.
    pub fn sidebar_view_info_for_locus(
        &self,
        locus_idx: usize,
        force_open: bool,
    ) -> Option<SidebarViewInfo> {
        let locus = self.loci.get(locus_idx)?;
        if (!locus.sidebar_open && !force_open) || locus.sidebar.is_empty() {
            return None;
        }
        let h = locus.active_sidebar_hierarchy()?;
        let active_panel = h.focused_panel()?;
        let left_parent = h
            .parent_of(active_panel)
            .map(|pid| (pid, self.panel_title(pid)));
        let right_child = h
            .child_of(active_panel)
            .map(|(cid, _)| (cid, self.panel_title(cid)));

        let tabs = locus
            .sidebar
            .iter()
            .enumerate()
            .map(|(idx, sh)| SidebarHierarchyTab {
                id: sh.id,
                index: idx,
                label: self.panel_title(sh.root()),
                depth: sh.len(),
                is_active: idx == locus.active_sidebar,
            })
            .collect();

        Some(SidebarViewInfo {
            active_panel,
            active_hierarchy_id: h.id,
            is_focused: locus_idx == self.active_locus
                && locus.focus_region == FocusRegion::Sidebar,
            left_parent,
            right_child,
            depth_index: h.focused_index,
            depth_len: h.len(),
            tabs,
        })
    }

    /// Information needed to render the live right 1/3 Sidebar of the active Locus.
    pub fn sidebar_view_info(&self) -> Option<SidebarViewInfo> {
        self.sidebar_view_info_for_locus(self.active_locus, false)
    }

    pub fn compute_layout_for_locus(
        &self,
        locus_idx: usize,
        viewport_width: f32,
        force_sidebar_open: Option<bool>,
        ensure_focus_visible: bool,
    ) -> StageLayout {
        let locus = &self.loci[locus_idx];
        let h = &locus.main;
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
            force_sidebar_open.unwrap_or(locus.sidebar_open),
            &widths,
            h.focused_index,
            h.preview_index(),
            locus.camera_x,
            ensure_focus_visible,
            LayoutConfig::default(),
        )
    }

    pub fn compute_layout(&self, viewport_width: f32, ensure_focus_visible: bool) -> StageLayout {
        self.compute_layout_for_locus(self.active_locus, viewport_width, None, ensure_focus_visible)
    }

    /// Snaps / updates `camera_x` minimally so the focused Main panel (and preview)
    /// are 100% visible on screen. Called ONLY on focus/open/resize/sidebar-toggle.
    pub fn ensure_focus_visible(&mut self, viewport_width: f32) -> f32 {
        let layout = self.compute_layout(viewport_width, true);
        self.current_locus_mut().camera_x = layout.camera_x;
        layout.camera_x
    }

    /// Manual horizontal scroll in Main area — pans freely across `0..=max_scroll`.
    pub fn scroll_stage_by(&mut self, delta_x: f32, viewport_width: f32) -> f32 {
        let layout = self.compute_layout(viewport_width, false);
        let next = (self.current_locus().camera_x + delta_x).clamp(0.0, layout.max_scroll);
        self.current_locus_mut().camera_x = next;
        next
    }

    fn record_current_nav(&mut self, kind: NavEventKind) {
        let locus_idx = self.active_locus;
        let locus = &self.loci[locus_idx];
        let locus_id = locus.id;
        let h = locus.focused_hierarchy();
        if let Some(pid) = h.focused_panel()
            && let Some(view) = self.panel_view(pid)
        {
            self.history.record(
                kind,
                locus_id,
                locus_idx,
                h.id,
                pid,
                view.key,
                view.title,
            );
        }
    }

    // -------------------------------------------------------------------------
    // Navigation, Sidebar In-Place Hierarchy & Focus
    // -------------------------------------------------------------------------

    pub fn switch_locus_index(&mut self, index: usize) {
        if index < self.loci.len() && index != self.active_locus {
            self.active_locus = index;
            self.record_current_nav(NavEventKind::SwitchedLocus);
            self.push_notification(
                format!("Locus {}/{}", index + 1, self.loci.len()),
                Tone::Neutral,
            );
        }
    }

    pub fn switch_locus_by_id(&mut self, id: LocusId) {
        if let Some(idx) = self.loci.iter().position(|l| l.id == id) {
            self.switch_locus_index(idx);
        }
    }

    pub fn toggle_overview(&mut self) {
        self.overview_open = !self.overview_open;
        if self.overview_open {
            self.overlay = OverlayMode::None;
        }
    }

    pub fn toggle_sidebar(&mut self) {
        let open = {
            let l = self.current_locus_mut();
            l.sidebar_open = !l.sidebar_open;
            if !l.sidebar_open {
                l.focus_region = FocusRegion::Main;
            }
            l.sidebar_open
        };
        self.push_notification(
            if open {
                "Sidebar opened"
            } else {
                "Sidebar closed"
            },
            Tone::Neutral,
        );
    }

    pub fn toggle_sidebar_focus(&mut self) {
        let l = self.current_locus_mut();
        if !l.sidebar_open || l.sidebar.is_empty() {
            l.focus_region = FocusRegion::Main;
            return;
        }
        l.focus_region = match l.focus_region {
            FocusRegion::Main => FocusRegion::Sidebar,
            FocusRegion::Sidebar => FocusRegion::Main,
        };
        self.record_current_nav(NavEventKind::FocusedPanel);
    }

    pub fn focus_sidebar(&mut self) {
        let can = self.current_locus().sidebar_open && !self.current_locus().sidebar.is_empty();
        if can {
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn activate_sidebar_hierarchy_id(&mut self, id: HierarchyId) {
        let activated = {
            let l = self.current_locus_mut();
            l.sidebar_open = true;
            if l.activate_sidebar_id(id) {
                l.focus_region = FocusRegion::Sidebar;
                true
            } else {
                false
            }
        };
        if activated {
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    pub fn activate_sidebar_index(&mut self, idx: usize) {
        let activated = {
            let l = self.current_locus_mut();
            l.sidebar_open = true;
            if l.activate_sidebar_index(idx) {
                l.focus_region = FocusRegion::Sidebar;
                true
            } else {
                false
            }
        };
        if activated {
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    pub fn cycle_sidebar_hierarchy(&mut self, delta: isize) {
        if self.current_locus_mut().cycle_sidebar_hierarchy(delta) {
            self.current_locus_mut().sidebar_open = true;
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.record_current_nav(NavEventKind::SwitchedHierarchy);
        }
    }

    pub fn focus_panel(&mut self, panel_id: PanelId) {
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };
        self.active_locus = l_idx;
        let locus = &mut self.loci[l_idx];
        match side {
            None => {
                locus.focus_region = FocusRegion::Main;
                locus.main.focus_panel(panel_id);
            }
            Some(s_idx) => {
                locus.sidebar_open = true;
                locus.active_sidebar = s_idx;
                locus.focus_region = FocusRegion::Sidebar;
                locus.sidebar[s_idx].focus_panel(panel_id);
            }
        }
        self.record_current_nav(NavEventKind::FocusedPanel);
    }

    pub fn focus_left(&mut self) {
        if self.is_focus_in_sidebar() {
            let stepped = self
                .current_locus_mut()
                .active_sidebar_hierarchy_mut()
                .and_then(|h| h.focus_left())
                .is_some();
            if stepped {
                self.record_current_nav(NavEventKind::FocusedPanel);
            } else {
                // At leftmost root of sidebar -> cross back into Main Stage!
                self.current_locus_mut().focus_region = FocusRegion::Main;
                self.record_current_nav(NavEventKind::FocusedPanel);
            }
            return;
        }
        if self.current_locus_mut().main.focus_left().is_some() {
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn focus_right(&mut self) {
        if self.is_focus_in_sidebar() {
            if self
                .current_locus_mut()
                .active_sidebar_hierarchy_mut()
                .and_then(|h| h.focus_right())
                .is_some()
            {
                self.record_current_nav(NavEventKind::FocusedPanel);
            }
            return;
        }

        let was_preview = self.main_hierarchy().preview_active;
        if self.current_locus_mut().main.focus_right().is_some() {
            self.record_current_nav(if was_preview {
                NavEventKind::PromotedPreview
            } else {
                NavEventKind::FocusedPanel
            });
        } else if self.current_locus().sidebar_open && !self.current_locus().sidebar.is_empty() {
            // Past rightmost panel of Main -> enter Sidebar!
            self.current_locus_mut().focus_region = FocusRegion::Sidebar;
            self.record_current_nav(NavEventKind::FocusedPanel);
        }
    }

    pub fn promote_preview(&mut self) -> bool {
        if self.is_focus_in_sidebar() {
            return false;
        }
        if self.current_locus_mut().main.promote_preview().is_some() {
            self.record_current_nav(NavEventKind::PromotedPreview);
            return true;
        }
        false
    }

    /// Opens a child panel from `parent_id`.
    /// - If `parent_id` lives in **Main**, opens beside it (either Preview or Focused).
    /// - If `parent_id` lives in **Sidebar**, opens RIGHT INSIDE THE SAME SIDEBAR
    ///   (moving focus immediately into the child since Sidebar shows 1 panel at a time!).
    pub fn open_child_from(&mut self, parent_id: PanelId, target: NavTarget, as_preview: bool) {
        let Some((l_idx, side, _)) = self.locate_panel(parent_id) else {
            return;
        };
        let in_sidebar = side.is_some();
        // Sidebar displays 1 panel at a time -> opening a child inside Sidebar always navigates in-place!
        let effective_preview = if in_sidebar { false } else { as_preview };

        // Avoid respawning if identical child is already immediately linked.
        let existing_match = {
            let h = match side {
                None => &self.loci[l_idx].main,
                Some(s_idx) => &self.loci[l_idx].sidebar[s_idx],
            };
            h.child_of(parent_id).and_then(|(cid, is_prev)| {
                let inst = self.panels.get(&cid)?;
                (inst.key.kind == target.kind && inst.key.arg == target.arg)
                    .then_some((cid, is_prev))
            })
        };

        if let Some((cid, is_prev)) = existing_match {
            if !effective_preview && is_prev {
                self.promote_preview();
            } else if !effective_preview {
                self.focus_panel(cid);
            }
            return;
        }

        let child_id = self.spawn_panel(PanelKey::new(target.kind, target.arg));
        let replaced = match side {
            None => self.loci[l_idx].main.open_child(parent_id, child_id, effective_preview),
            Some(s_idx) => {
                self.loci[l_idx].active_sidebar = s_idx;
                self.loci[l_idx].focus_region = FocusRegion::Sidebar;
                self.loci[l_idx].sidebar[s_idx].open_child(parent_id, child_id, false)
            }
        };

        for dead in replaced {
            self.panels.remove(&dead);
        }

        if effective_preview {
            let locus = &self.loci[l_idx];
            if let Some(view) = self.panel_view(child_id) {
                self.history.record(
                    NavEventKind::PreviewedPanel,
                    locus.id,
                    l_idx,
                    locus.main.id,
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
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };
        let closed_title = self.panel_title(panel_id);

        match side {
            Some(s_idx) => {
                let (detached, survives) = match self.loci[l_idx].sidebar[s_idx].close_panel(panel_id) {
                    Some(pair) => pair,
                    None => return,
                };
                for id in detached {
                    self.panels.remove(&id);
                }
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                    if self.loci[l_idx].sidebar.is_empty() {
                        self.loci[l_idx].sidebar_open = false;
                        self.loci[l_idx].focus_region = FocusRegion::Main;
                    }
                }
            }
            None => {
                let (detached, survives) = match self.loci[l_idx].main.close_panel(panel_id) {
                    Some(pair) => pair,
                    None => return,
                };
                for id in detached {
                    self.panels.remove(&id);
                }
                if !survives {
                    // Promote first sidebar hierarchy if one exists, else switch Locus or respawn root.
                    if !self.loci[l_idx].sidebar.is_empty() {
                        let promoted = self.loci[l_idx].sidebar.remove(0);
                        self.loci[l_idx].main = promoted;
                        if self.loci[l_idx].active_sidebar >= self.loci[l_idx].sidebar.len() {
                            self.loci[l_idx].active_sidebar = self.loci[l_idx].sidebar.len().saturating_sub(1);
                        }
                        if self.loci[l_idx].sidebar.is_empty() {
                            self.loci[l_idx].sidebar_open = false;
                            self.loci[l_idx].focus_region = FocusRegion::Main;
                        }
                    } else if self.loci.len() > 1 {
                        self.loci.remove(l_idx);
                        self.active_locus = self.active_locus.min(self.loci.len() - 1);
                    } else {
                        let root = self.spawn_panel(PanelKey::new("mail.inbox", "primary"));
                        let hid = self.alloc_hierarchy_id();
                        self.loci[l_idx].main = Hierarchy::new(hid, root);
                    }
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
    // Reusable ListView & Actions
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

    pub fn move_focused_selection(&mut self, delta: isize, extend_marks: bool) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            self.panels
                .get_mut(&pid)
                .and_then(|p| p.move_selection(delta, extend_marks, store))
        };
        // In Main stage, walking a list automatically previews the selected item!
        // In Sidebar (1 panel at a time), walking moves cursor without replacing the list;
        // pressing Enter or clicking opens the child in-place inside the sidebar.
        if !in_sidebar && let Some(target) = target {
            self.open_child_from(pid, target, true);
        }
    }

    pub fn click_listview_row(
        &mut self,
        panel_id: PanelId,
        row_key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        open_focused: bool,
    ) {
        self.focus_panel(panel_id);
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            self.panels
                .get_mut(&panel_id)
                .and_then(|p| p.select_list_key(row_key, shift_range, cmd_toggle, store))
        };
        if cmd_toggle || shift_range {
            return;
        }
        if let Some(target) = target {
            if in_sidebar {
                // Inside sidebar: clicking a row opens child directly in the same sidebar!
                self.open_child_from(panel_id, target, false);
            } else {
                self.open_child_from(panel_id, target, !open_focused);
            }
        } else if open_focused {
            // Checkable task list: double click toggles task
            self.run_panel_action(panel_id, "milestone.toggle_task");
        }
    }

    pub fn toggle_listview_mark_key(&mut self, panel_id: PanelId, row_key: &str) {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            let added = ls.toggle_mark_key(row_key);
            let total = ls.marked_count();
            self.push_notification(
                if added {
                    format!("Marked ({})", total)
                } else {
                    format!("Unmarked ({})", total)
                },
                Tone::Neutral,
            );
        }
    }

    /// Spacebar: toggles mark on cursor row (marks if unmarked, UNMARKS if already marked!).
    pub fn trigger_space_action(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        if let Some((rows, tags)) = self.panels.get(&pid).and_then(|p| p.list_source(&self.store))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
            && let Some((_, added)) = ls.toggle_mark_cursor(&rows, &tags)
        {
            let total = ls.marked_count();
            self.push_notification(
                if added {
                    format!("Marked ({})", total)
                } else if total > 0 {
                    format!("Unmarked ({} left)", total)
                } else {
                    "Cleared marks".into()
                },
                Tone::Neutral,
            );
        }
    }

    /// `Cmd+A` in a ListView: toggles mark-all / deselect-all on matching rows!
    pub fn toggle_mark_all_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        if let Some((rows, tags)) = self.panels.get(&pid).and_then(|p| p.list_source(&self.store))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            let (all_on, count) = ls.toggle_mark_all_matching(&rows, &tags);
            self.push_notification(
                if all_on {
                    format!("Marked all ({})", count)
                } else {
                    "Deselected all".into()
                },
                Tone::Neutral,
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
        } else {
            // Checkable task list: Enter toggles completion
            self.run_panel_action(pid, "milestone.toggle_task");
        }
    }

    pub fn run_panel_action(&mut self, panel_id: PanelId, action_id: &str) {
        let outcome = if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.execute_action(action_id, &mut self.store)
        } else {
            return;
        };

        for eff in outcome.emitted {
            self.effects.push(eff);
        }

        match outcome.effect_action {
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
    // Local Panel Undo / Redo & Isolated Clipboard Effects
    // -------------------------------------------------------------------------

    pub fn dispatch_local_undo(&mut self) {
        let Some(fid) = self.focused_panel_id() else {
            return;
        };
        match self.panels.get_mut(&fid).map(|p| p.local_undo()) {
            Some(Ok(msg)) => self.push_notification(msg, Tone::Neutral),
            Some(Err(msg)) => self.push_notification(msg, Tone::Alert),
            None => {}
        }
    }

    pub fn dispatch_local_redo(&mut self) {
        let Some(fid) = self.focused_panel_id() else {
            return;
        };
        match self.panels.get_mut(&fid).map(|p| p.local_redo()) {
            Some(Ok(msg)) => self.push_notification(msg, Tone::Neutral),
            Some(Err(msg)) => self.push_notification(msg, Tone::Alert),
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

    pub fn copy_focused_context_effect(&mut self) {
        if let Some(ctx) = self.focused_context() {
            let md = ctx.to_markdown();
            self.effects.push(Effect::CopyToClipboard {
                label: format!("Context: {}", ctx.title),
                text: md,
            });
            self.push_notification(format!("Copied Context: {}", ctx.title), Tone::Neutral);
        }
    }

    pub fn emit_copy_text(&mut self, text: String) {
        let len = text.chars().count();
        self.effects.push(Effect::CopyToClipboard {
            label: format!("{} chars", len),
            text,
        });
        self.push_notification(format!("Copied {} chars", len), Tone::Neutral);
    }

    // -------------------------------------------------------------------------
    // Structural Moves (Sidebar, Main, New Locus, Overview DnD)
    // -------------------------------------------------------------------------

    pub fn locate_panel(&self, panel_id: PanelId) -> Option<PanelLocation> {
        for (l_idx, locus) in self.loci.iter().enumerate() {
            if let Some((side, p_idx)) = locus.find_panel(panel_id) {
                return Some((l_idx, side, p_idx));
            }
        }
        None
    }

    fn detach_panel_subtree(&mut self, panel_id: PanelId) -> Option<Vec<PanelId>> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        match side {
            Some(s_idx) => {
                let (chain, survives) = self.loci[l_idx].sidebar[s_idx].detach_subtree(panel_id)?;
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                }
                Some(chain)
            }
            None => {
                let (chain, survives) = self.loci[l_idx].main.detach_subtree(panel_id)?;
                if !survives {
                    if !self.loci[l_idx].sidebar.is_empty() {
                        let promoted = self.loci[l_idx].sidebar.remove(0);
                        self.loci[l_idx].main = promoted;
                        if self.loci[l_idx].active_sidebar >= self.loci[l_idx].sidebar.len() {
                            self.loci[l_idx].active_sidebar = self.loci[l_idx].sidebar.len().saturating_sub(1);
                        }
                    } else if self.loci.len() > 1 {
                        self.loci.remove(l_idx);
                        if self.active_locus >= self.loci.len() {
                            self.active_locus = self.loci.len() - 1;
                        } else if l_idx < self.active_locus {
                            self.active_locus -= 1;
                        }
                    } else {
                        let root = self.spawn_panel(PanelKey::new("mail.inbox", "primary"));
                        let hid = self.alloc_hierarchy_id();
                        self.loci[l_idx].main = Hierarchy::new(hid, root);
                    }
                }
                Some(chain)
            }
        }
    }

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
            format!(" (+{})", child_count)
        } else {
            String::new()
        };

        match dest {
            DropDestination::LocusSidebar(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    self.loci[l_idx].push_sidebar_hierarchy(new_hierarchy, true);
                    self.loci[l_idx].sidebar_open = true;
                    self.record_current_nav(NavEventKind::MovedToSidebar);
                    self.push_notification(
                        format!("Moved \"{}\"{} to Locus {} sidebar", title, suffix, l_idx + 1),
                        Tone::Neutral,
                    );
                    true
                } else {
                    false
                }
            }
            DropDestination::LocusMain(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    let old_main = std::mem::replace(&mut self.loci[l_idx].main, new_hierarchy);
                    self.loci[l_idx].push_sidebar_hierarchy(old_main, false);
                    self.loci[l_idx].focus_region = FocusRegion::Main;
                    self.active_locus = l_idx;
                    self.record_current_nav(NavEventKind::SwitchedHierarchy);
                    self.push_notification(
                        format!("Moved \"{}\"{} to Locus {}", title, suffix, l_idx + 1),
                        Tone::Neutral,
                    );
                    true
                } else {
                    false
                }
            }
            DropDestination::NewLocus => {
                let lid = self.alloc_locus_id();
                let locus = Locus::new(lid, new_hierarchy);
                self.loci.push(locus);
                self.active_locus = self.loci.len() - 1;
                self.record_current_nav(NavEventKind::ExtractedToLocus);
                self.push_notification(
                    format!("Extracted \"{}\"{} to Locus {}", title, suffix, self.loci.len()),
                    Tone::Neutral,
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
                let existing = self.find_existing_by_key(&template.key);
                LauncherItem { template, existing }
            })
            .collect()
    }

    fn find_existing_by_key(&self, key: &PanelKey) -> Option<ExistingMatch> {
        for (l_idx, locus) in self.loci.iter().enumerate() {
            for (is_main, h) in locus.all_hierarchies() {
                for (p_idx, &pid) in h.panels.iter().enumerate() {
                    if let Some(inst) = self.panels.get(&pid)
                        && inst.key == *key
                    {
                        return Some(ExistingMatch {
                            panel_id: pid,
                            locus_id: locus.id,
                            locus_index: l_idx,
                            hierarchy_id: h.id,
                            in_sidebar: !is_main,
                            descendant_count: h.panels.len().saturating_sub(p_idx + 1),
                        });
                    }
                }
            }
        }
        None
    }

    pub fn launch_into_sidebar(&mut self, key: PanelKey, focus_sidebar: bool) {
        let pid = self.spawn_panel(key);
        let title = self.panel_title(pid);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        locus.push_sidebar_hierarchy(h, true);
        locus.sidebar_open = true;
        if focus_sidebar {
            locus.focus_region = FocusRegion::Sidebar;
        }
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::OpenedPanel);
        self.push_notification(format!("Opened \"{}\" in sidebar", title), Tone::Neutral);
    }

    pub fn launch_into_new_locus(&mut self, key: PanelKey) {
        let pid = self.spawn_panel(key);
        let title = self.panel_title(pid);
        let h_id = self.alloc_hierarchy_id();
        let l_id = self.alloc_locus_id();
        let locus = Locus::new(l_id, Hierarchy::new(h_id, pid));
        self.loci.push(locus);
        self.active_locus = self.loci.len() - 1;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::ExtractedToLocus);
        self.push_notification(format!("Opened \"{}\" in Locus {}", title, self.loci.len()), Tone::Neutral);
    }

    pub fn switch_to_existing_panel(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        let title = self.panel_title(panel_id);
        self.focus_panel(panel_id);
        self.push_notification(format!("Switched to \"{}\"", title), Tone::Neutral);
    }

    pub fn launcher_move_existing_to_sidebar(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.move_panel_to_current_sidebar(panel_id);
    }

    // -------------------------------------------------------------------------
    // Dedicated Navigational History
    // -------------------------------------------------------------------------

    pub fn nav_back(&mut self) {
        if let Some(entry) = self.history.back() {
            self.restore_nav_entry(entry);
        } else {
            self.push_notification("Start of nav history", Tone::Neutral);
        }
    }

    pub fn nav_forward(&mut self) {
        if let Some(entry) = self.history.forward() {
            self.restore_nav_entry(entry);
        } else {
            self.push_notification("Latest nav history", Tone::Neutral);
        }
    }

    pub fn nav_jump_to(&mut self, index: usize) {
        if let Some(entry) = self.history.jump_to(index) {
            self.overlay = OverlayMode::None;
            self.restore_nav_entry(entry);
        }
    }

    fn restore_nav_entry(&mut self, entry: crate::history::NavEntry) {
        if self.locate_panel(entry.panel_id).is_some() {
            self.focus_panel(entry.panel_id);
            self.push_notification(format!("History → {}", entry.title), Tone::Neutral);
            return;
        }
        if let Some(l_idx) = self.loci.iter().position(|l| l.id == entry.locus_id) {
            self.active_locus = l_idx;
        }
        let pid = self.spawn_panel(entry.panel_key);
        let hid = self.alloc_hierarchy_id();
        self.current_locus_mut()
            .push_sidebar_hierarchy(Hierarchy::new(hid, pid), true);
        self.current_locus_mut().sidebar_open = true;
        self.current_locus_mut().focus_region = FocusRegion::Sidebar;
        self.push_notification(format!("Reopened \"{}\"", entry.title), Tone::Neutral);
    }

    // -------------------------------------------------------------------------
    // Context & Shared Footer
    // -------------------------------------------------------------------------

    pub fn build_panel_context(&self, panel_id: PanelId) -> Option<PanelContext> {
        let view = self.panel_view(panel_id)?;
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        let h = match side {
            None => &self.loci[l_idx].main,
            Some(s_idx) => &self.loci[l_idx].sidebar[s_idx],
        };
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
        let global_records = vec![
            GlobalRecord {
                label: "LOCUS".into(),
                value: format!("{}/{}", self.active_locus + 1, self.loci.len()),
                tone: Tone::Strong,
            },
            GlobalRecord {
                label: "SIDEBAR".into(),
                value: if locus.sidebar_open {
                    format!("{}/{}", locus.active_sidebar + 1, locus.sidebar.len().max(1))
                } else {
                    format!("{} closed", locus.sidebar.len())
                },
                tone: Tone::Neutral,
            },
            GlobalRecord {
                label: "UNREAD".into(),
                value: unread.to_string(),
                tone: if unread > 0 { Tone::Signal } else { Tone::Neutral },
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
            focused_in_sidebar: self.is_focus_in_sidebar(),
            focused_actions: focused_view.map(|v| v.actions).unwrap_or_default(),
            preview_title: preview_view.as_ref().map(|v| v.title.clone()),
            preview_actions: preview_view.map(|v| v.actions).unwrap_or_default(),
            global_records,
            notification: self.latest_notification().cloned(),
        }
    }
}
