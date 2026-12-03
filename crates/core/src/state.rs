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
use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::history::{NavEventKind, NavHistory};
use crate::layout::{LayoutConfig, StageLayout, compute_stage_layout};
use crate::locus::{FocusRegion, Locus, LocusId};
use crate::panel::{
    ChildRef, PanelAction, PanelContext, PanelId, PanelKey, PanelRef, PanelView, PanelWidth,
};
use crate::ui::{NavTarget, Tone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OverlayMode {
    None,
    Launcher,
    History,
    ContextInspector,
    Help,
}

/// Action attached to a global error or actionable global notification in the footer bar.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GlobalAlertAction {
    OpenEffects { focus_effect_id: Option<u64> },
    OpenPanel(NavTarget),
}

/// Global error or actionable global notification shown on the right of the single footer bar.
/// Purely informational outcomes (sent email, saved note, copied text, etc.) NEVER create alerts—
/// they live permanently in the dedicated Effects system panel (`system.effects`).
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GlobalAlert {
    pub id: u64,
    pub message: String,
    pub tone: Tone,
    pub action_label: String,
    pub action: GlobalAlertAction,
    pub related_effect_id: Option<u64>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FooterSnapshot {
    pub focused_actions: Vec<PanelAction>,
    pub has_preview: bool,
    pub preview_actions: Vec<PanelAction>,
    pub global_alerts: Vec<GlobalAlert>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExistingMatch {
    pub panel_id: PanelId,
    pub locus_id: LocusId,
    pub locus_index: usize,
    pub hierarchy_id: HierarchyId,
    pub in_sidebar: bool,
    pub descendant_count: usize,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LauncherItem {
    pub template: LaunchTemplate,
    pub existing: Option<ExistingMatch>,
}

/// Target for zoom-out Overview drag-and-drop and structural panel moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DropDestination {
    /// Move panel (+ children, losing parent) into this Locus's right 1/3 Sidebar.
    LocusSidebar(LocusId),
    /// Move panel (+ children, losing parent) to become this Locus's Main hierarchy
    /// (shelving the prior Main hierarchy into its Sidebar).
    LocusMain(LocusId),
    /// Extract panel (+ children, losing parent) into a brand-new Locus.
    NewLocus,
}

/// Active macOS Cmd+Tab-style `Ctrl+Tab` MRU Locus switcher state.
/// Held open while `Ctrl` remains pressed; commits on `Ctrl` release or click.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LocusSwitcherState {
    pub order: Vec<LocusId>,
    pub selected: usize,
}

/// Summary card data for rendering a Locus inside the `Ctrl+Tab` switcher or Overview title overlay.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LocusSummary {
    pub id: LocusId,
    pub index: usize,
    pub main_title: String,
    pub main_panel_units: Vec<(u8, bool)>,
    pub sidebar_count: usize,
    pub sidebar_open: bool,
    pub is_active: bool,
}

/// Where a panel lives: `(locus_idx, sidebar_idx_or_none_for_main, panel_idx)`.
pub type PanelLocation = (usize, Option<usize>, usize);

pub struct ShellState {
    pub store: DemoStore,
    pub panels: HashMap<PanelId, PanelInstance>,
    pub loci: Vec<Locus>,
    pub active_locus: usize,
    /// Most-Recently-Used Locus ordering (`locus_mru[0]` is always the active Locus).
    pub locus_mru: Vec<LocusId>,
    /// Active `Ctrl+Tab` switcher HUD (kept open while `Ctrl` is held).
    pub locus_switcher: Option<LocusSwitcherState>,
    pub history: NavHistory,
    /// Zoom-out Overview mode (rendered via smooth spring zoom, NOT a popup modal).
    pub overview_open: bool,
    pub overlay: OverlayMode,
    pub launcher_query: String,
    pub launcher_selected: usize,
    /// Global errors & actionable global notifications ONLY (never text toasts!).
    pub global_alerts: Vec<GlobalAlert>,
    pub effects: EffectLog,
    next_panel_id: u64,
    next_hierarchy_id: u64,
    next_locus_id: u64,
    next_alert_id: u64,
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
            locus_mru: Vec::new(),
            locus_switcher: None,
            history: NavHistory::new(),
            overview_open: false,
            overlay: OverlayMode::None,
            launcher_query: String::new(),
            launcher_selected: 0,
            global_alerts: Vec::new(),
            effects: EffectLog::default(),
            next_panel_id: 1,
            next_hierarchy_id: 1,
            next_locus_id: 1,
            next_alert_id: 1,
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
        s.locus_mru = s.loci.iter().map(|l| l.id).collect();

        s.record_current_nav(NavEventKind::Boot);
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

    pub fn push_global_alert(
        &mut self,
        message: impl Into<String>,
        tone: Tone,
        action_label: impl Into<String>,
        action: GlobalAlertAction,
        related_effect_id: Option<u64>,
    ) -> u64 {
        let id = self.next_alert_id;
        self.next_alert_id += 1;
        self.global_alerts.push(GlobalAlert {
            id,
            message: message.into(),
            tone,
            action_label: action_label.into(),
            action,
            related_effect_id,
        });
        if self.global_alerts.len() > 6 {
            self.global_alerts.remove(0);
        }
        id
    }

    pub fn dismiss_global_alert(&mut self, alert_id: u64) {
        self.global_alerts.retain(|a| a.id != alert_id);
    }

    pub fn trigger_global_alert(&mut self, alert_id: u64) {
        let Some(pos) = self.global_alerts.iter().position(|a| a.id == alert_id) else {
            return;
        };
        let alert = self.global_alerts.remove(pos);
        match alert.action {
            GlobalAlertAction::OpenEffects { focus_effect_id } => {
                self.open_effects_panel(focus_effect_id, true);
            }
            GlobalAlertAction::OpenPanel(target) => {
                self.launch_into_sidebar(PanelKey::new(target.kind, target.arg), true);
            }
        }
    }

    /// Opens (or focuses) the dedicated `Effects` system panel, optionally opening
    /// a specific `EffectDetail` child inside it.
    pub fn open_effects_panel(&mut self, focus_effect_id: Option<u64>, in_sidebar: bool) {
        self.overlay = OverlayMode::None;
        self.overview_open = false;
        let key = PanelKey::new("system.effects", "all");
        let existing_pid = self
            .panels
            .values()
            .find(|p| p.key == key)
            .map(|p| p.id);

        let effects_pid = if let Some(pid) = existing_pid {
            self.focus_panel(pid);
            pid
        } else if in_sidebar {
            self.launch_into_sidebar(key, true);
            self.focused_panel_id().unwrap()
        } else {
            self.launch_into_new_locus(key);
            self.focused_panel_id().unwrap()
        };

        if let Some(eid) = focus_effect_id {
            let target = NavTarget::new(
                "system.effect_detail",
                eid.to_string(),
                format!("Effect #{}", eid),
            );
            self.open_child_from(effects_pid, target, false);
        }
    }

    /// Emits a failed sync effect and surfaces a real actionable global error in the footer.
    pub fn simulate_sync_error(&mut self) -> u64 {
        let eid = self.effects.push_with_status(
            Effect::SyncWorkspace {
                service: "IMAP / Local Store".into(),
                detail: "Delta sync timed out after 3000ms (offline)".into(),
            },
            EffectStatus::Failed("Upstream unreachable — retry from Effects panel".into()),
        );
        self.push_global_alert(
            format!("Sync failed (#{})", eid),
            Tone::Alert,
            "Inspect",
            GlobalAlertAction::OpenEffects {
                focus_effect_id: Some(eid),
            },
            Some(eid),
        );
        eid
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
        l.sidebar_open
            && !l.sidebar.is_empty()
            && (l.focus_region == FocusRegion::Sidebar || l.main.is_empty())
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
        self.panels
            .get(&id)
            .map(|p| p.render_view(&self.store, &self.effects))
    }

    pub fn panel_title(&self, id: PanelId) -> String {
        self.panel_view(id)
            .map(|v| v.title)
            .unwrap_or_else(|| format!("Panel #{}", id.0))
    }

    /// Title of the Locus's main anchor panel (for Overview overlays & `Ctrl+Tab` switcher).
    pub fn locus_main_title(&self, locus_idx: usize) -> String {
        let Some(locus) = self.loci.get(locus_idx) else {
            return String::new();
        };
        if let Some(&root_pid) = locus.main.panels.first() {
            self.panel_title(root_pid)
        } else if let Some(&sb_pid) = locus
            .active_sidebar_hierarchy()
            .and_then(|h| h.panels.first())
        {
            self.panel_title(sb_pid)
        } else {
            "empty".into()
        }
    }

    /// Clean application domain name for a panel kind (used in the macOS system menu bar).
    pub fn panel_app_name(&self, id: PanelId) -> String {
        let Some(p) = self.panels.get(&id) else {
            return "Superapp".into();
        };
        match p.key.kind.as_str() {
            k if k.starts_with("mail.") => "Mail".into(),
            k if k.starts_with("files.") => "Files".into(),
            k if k.starts_with("contacts.") => "People".into(),
            k if k.starts_with("notes.") => "Notes".into(),
            k if k.starts_with("tasks.") => "Tasks".into(),
            k if k.starts_with("sql.") => "Data".into(),
            k if k.starts_with("agent.") => "Agents".into(),
            k if k.starts_with("system.") => "System".into(),
            _ => self
                .panel_view(id)
                .map(|v| v.kind_label)
                .unwrap_or_else(|| "Superapp".into()),
        }
    }

    /// Returns `(root_app_name, focused_panel_title)` for the macOS Menu Bar.
    pub fn active_menu_bar_context(&self) -> (String, String) {
        if self.overview_open {
            return (
                "Overview".into(),
                format!("Locus {}/{}", self.active_locus + 1, self.loci.len().max(1)),
            );
        }
        let locus = self.current_locus();
        let active_hierarchy = if locus.sidebar_open
            && !locus.sidebar.is_empty()
            && (locus.focus_region == FocusRegion::Sidebar || locus.main.is_empty())
        {
            locus.active_sidebar_hierarchy()
        } else if !locus.main.is_empty() {
            Some(&locus.main)
        } else {
            locus.active_sidebar_hierarchy()
        };

        let root_app = active_hierarchy
            .and_then(|h| h.panels.first().copied())
            .map(|pid| self.panel_app_name(pid))
            .unwrap_or_else(|| "Superapp".into());

        let focused_title = self
            .focused_panel_id()
            .map(|pid| self.panel_title(pid))
            .unwrap_or_default();

        (root_app, focused_title)
    }

    pub fn parent_panel_of(&self, panel_id: PanelId) -> Option<PanelId> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        let h = match side {
            None => &self.loci[l_idx].main,
            Some(s_idx) => &self.loci[l_idx].sidebar[s_idx],
        };
        h.parent_of(panel_id)
    }

    pub fn child_panel_of(&self, panel_id: PanelId) -> Option<(PanelId, bool)> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        let h = match side {
            None => &self.loci[l_idx].main,
            Some(s_idx) => &self.loci[l_idx].sidebar[s_idx],
        };
        h.child_of(panel_id)
    }

    /// Structured summary for a Locus by ID (used by `Ctrl+Tab` switcher cards).
    pub fn locus_summary(&self, id: LocusId) -> Option<LocusSummary> {
        let index = self.loci.iter().position(|l| l.id == id)?;
        let locus = &self.loci[index];
        let main_panel_units = locus
            .main
            .panels
            .iter()
            .enumerate()
            .map(|(i, pid)| {
                let u = self
                    .panels
                    .get(pid)
                    .map(|p| p.max_width.units())
                    .unwrap_or(5);
                (u, i == locus.main.focused_index && !locus.main.is_empty())
            })
            .collect();
        Some(LocusSummary {
            id,
            index,
            main_title: self.locus_main_title(index),
            main_panel_units,
            sidebar_count: locus.sidebar.len(),
            sidebar_open: locus.sidebar_open,
            is_active: index == self.active_locus,
        })
    }

    /// Keeps `locus_mru` synced with existing Loci, placing the currently active Locus at index 0.
    fn touch_active_locus_mru(&mut self) {
        let live_ids: Vec<LocusId> = self.loci.iter().map(|l| l.id).collect();
        self.locus_mru.retain(|id| live_ids.contains(id));
        for &id in &live_ids {
            if !self.locus_mru.contains(&id) {
                self.locus_mru.push(id);
            }
        }
        if let Some(active_id) = self.loci.get(self.active_locus).map(|l| l.id) {
            self.locus_mru.retain(|&id| id != active_id);
            self.locus_mru.insert(0, active_id);
        }
    }

    /// `Ctrl+Tab` / `Ctrl+Shift+Tab`: opens the MRU Locus switcher (highlighting the most recent
    /// Locus) or steps selection forward/backward while `Ctrl` stays held.
    pub fn step_locus_switcher(&mut self, reverse: bool) {
        self.touch_active_locus_mru();
        if let Some(sw) = &mut self.locus_switcher {
            let len = sw.order.len().max(1);
            sw.selected = if reverse {
                (sw.selected + len - 1) % len
            } else {
                (sw.selected + 1) % len
            };
        } else {
            let order = self.locus_mru.clone();
            if order.is_empty() {
                return;
            }
            let selected = if order.len() <= 1 {
                0
            } else if reverse {
                order.len() - 1
            } else {
                1
            };
            self.overlay = OverlayMode::None;
            self.overview_open = false;
            self.locus_switcher = Some(LocusSwitcherState { order, selected });
        }
    }

    /// Commits the highlighted Locus when `Ctrl` is released (or clicked).
    pub fn commit_locus_switcher(&mut self) -> bool {
        let Some(sw) = self.locus_switcher.take() else {
            return false;
        };
        if let Some(&target_id) = sw.order.get(sw.selected) {
            self.switch_locus_by_id(target_id);
            return true;
        }
        false
    }

    /// Highlights a specific Locus inside the open `Ctrl+Tab` switcher (for hover or `1`–`9` jump).
    pub fn select_locus_switcher_id(&mut self, id: LocusId) -> bool {
        let Some(sw) = &mut self.locus_switcher else {
            return false;
        };
        if let Some(pos) = sw.order.iter().position(|&lid| lid == id)
            && sw.selected != pos
        {
            sw.selected = pos;
            return true;
        }
        false
    }

    /// Highlights the Locus at 0-based `locus_idx` (`1`–`9`) inside the open `Ctrl+Tab` switcher.
    pub fn select_locus_switcher_by_locus_index(&mut self, locus_idx: usize) -> bool {
        let Some(lid) = self.loci.get(locus_idx).map(|l| l.id) else {
            return false;
        };
        self.select_locus_switcher_id(lid)
    }

    /// Commits a specific Locus clicked directly inside the `Ctrl+Tab` switcher HUD.
    pub fn commit_locus_switcher_id(&mut self, id: LocusId) -> bool {
        if self.locus_switcher.take().is_none() {
            return false;
        }
        self.switch_locus_by_id(id);
        true
    }

    /// Cancels `Ctrl+Tab` switching (`Esc`) without changing the active Locus.
    pub fn cancel_locus_switcher(&mut self) -> bool {
        self.locus_switcher.take().is_some()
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
        self.blur_all_list_filters(None);
        if index < self.loci.len() && index != self.active_locus {
            self.active_locus = index;
            self.touch_active_locus_mru();
            self.record_current_nav(NavEventKind::SwitchedLocus);
        } else {
            self.touch_active_locus_mru();
        }
    }

    pub fn switch_locus_by_id(&mut self, id: LocusId) {
        if let Some(idx) = self.loci.iter().position(|l| l.id == id) {
            self.switch_locus_index(idx);
        }
    }

    /// Instantly toggles to the most recently used sibling Locus (`locus_mru[1]`),
    /// matching single-tap `Ctrl+Tab` / mobile bottom-bar quick switch.
    pub fn switch_to_recent_locus(&mut self) -> bool {
        self.touch_active_locus_mru();
        if let Some(&recent_id) = self.locus_mru.get(1) {
            self.switch_locus_by_id(recent_id);
            return true;
        }
        false
    }

    /// Cycles active Locus forward or backward by 1 slot (e.g., mobile bottom-bar swipe).
    pub fn step_active_locus(&mut self, forward: bool) -> bool {
        let len = self.loci.len();
        if len <= 1 {
            return false;
        }
        let next = if forward {
            (self.active_locus + 1) % len
        } else {
            (self.active_locus + len - 1) % len
        };
        self.switch_locus_index(next);
        true
    }

    pub fn toggle_overview(&mut self) {
        self.blur_all_list_filters(None);
        self.overview_open = !self.overview_open;
        if self.overview_open {
            self.overlay = OverlayMode::None;
        }
    }

    pub fn toggle_sidebar(&mut self) {
        let next = !self.current_locus().sidebar_open;
        self.set_sidebar_open(next);
    }

    pub fn set_sidebar_open(&mut self, open: bool) {
        let l = self.current_locus_mut();
        l.sidebar_open = open;
        if !l.sidebar_open {
            l.focus_region = FocusRegion::Main;
        } else if l.main.is_empty() && !l.sidebar.is_empty() {
            l.focus_region = FocusRegion::Sidebar;
        }
    }

    pub fn toggle_sidebar_focus(&mut self) {
        let l = self.current_locus_mut();
        if !l.sidebar_open || l.sidebar.is_empty() {
            l.focus_region = FocusRegion::Main;
            return;
        }
        if l.main.is_empty() {
            l.focus_region = FocusRegion::Sidebar;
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

    /// Steps horizontally through the active Sidebar hierarchy's parent <-> child chain
    /// (used by desktop trackpad horizontal swipe / `Shift+Wheel` gesture over Sidebar).
    /// Preserves Main focus if Main is currently focused; focuses the stepped panel if Sidebar is focused.
    pub fn step_sidebar_depth(&mut self, forward: bool) -> bool {
        let was_in_sidebar = self.is_focus_in_sidebar();
        let target_pid = {
            let locus = self.current_locus();
            if !locus.sidebar_open {
                return false;
            }
            let Some(h) = locus.active_sidebar_hierarchy() else {
                return false;
            };
            let Some(active_pid) = h.focused_panel() else {
                return false;
            };
            if forward {
                h.child_of(active_pid).map(|(cid, _)| cid)
            } else {
                h.parent_of(active_pid)
            }
        };

        let Some(pid) = target_pid else {
            return false;
        };

        if was_in_sidebar {
            self.focus_panel(pid);
        } else if let Some(h) = self.current_locus_mut().active_sidebar_hierarchy_mut() {
            h.focus_panel(pid);
        }
        true
    }

    /// Jumps directly to panel index `depth_idx` inside the active Sidebar hierarchy
    /// (used when clicking/tapping the top depth dots inside the Sidebar).
    pub fn focus_sidebar_depth(&mut self, depth_idx: usize) -> bool {
        let pid = self
            .current_locus()
            .active_sidebar_hierarchy()
            .and_then(|h| h.panels.get(depth_idx).copied());
        if let Some(pid) = pid {
            self.focus_panel(pid);
            true
        } else {
            false
        }
    }

    pub fn blur_all_list_filters(&mut self, except: Option<PanelId>) {
        for (&pid, panel) in &mut self.panels {
            if Some(pid) != except
                && let Some(ls) = panel.list_state_mut()
                && ls.filter_focused
            {
                ls.blur_filter();
            }
        }
    }

    pub fn blur_list_filter(&mut self, panel_id: PanelId) -> bool {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
            && ls.filter_focused
        {
            ls.blur_filter();
            return true;
        }
        false
    }

    pub fn focus_panel(&mut self, panel_id: PanelId) {
        let Some((l_idx, side, _)) = self.locate_panel(panel_id) else {
            return;
        };
        self.blur_all_list_filters(Some(panel_id));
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
        self.touch_active_locus_mru();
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
            } else if !self.current_locus().main.is_empty() {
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

        let locus_id = self.loci[l_idx].id;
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
                if !survives && !self.loci[l_idx].sidebar.is_empty() {
                    self.loci[l_idx].sidebar_open = true;
                    self.loci[l_idx].focus_region = FocusRegion::Sidebar;
                }
            }
        }
        self.cleanup_locus_after_detach(locus_id);

        self.record_current_nav(NavEventKind::ClosedPanel);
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

    pub fn set_list_filter_text(&mut self, panel_id: PanelId, text: String) {
        self.blur_all_list_filters(Some(panel_id));
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.set_filter(text);
            ls.filter_focused = true;
        }
    }

    pub fn list_filter_clear(&mut self, panel_id: PanelId) {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.clear_filter();
            ls.blur_filter();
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
            .and_then(|p| p.list_source(&self.store, &self.effects))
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
            .and_then(|p| p.list_source(&self.store, &self.effects))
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
            let effects = &self.effects;
            self.panels
                .get_mut(&pid)
                .and_then(|p| p.move_selection(delta, extend_marks, store, effects))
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
        self.blur_all_list_filters(None);
        self.focus_panel(panel_id);
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            self.panels
                .get_mut(&panel_id)
                .and_then(|p| p.select_list_key(row_key, shift_range, cmd_toggle, store, effects))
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
            ls.toggle_mark_key(row_key);
        }
    }

    /// Spacebar: toggles mark on cursor row (marks if unmarked, UNMARKS if already marked!).
    pub fn trigger_space_action(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            ls.toggle_mark_cursor(&rows, &tags);
        }
    }

    /// `Cmd+A` in a ListView: toggles mark-all / deselect-all on matching rows!
    pub fn toggle_mark_all_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            ls.toggle_mark_all_matching(&rows, &tags);
            return true;
        }
        false
    }

    pub fn clear_marks_in_list(&mut self, panel_id: PanelId) -> bool {
        if let Some(ls) = self
            .panels
            .get_mut(&panel_id)
            .and_then(|p| p.list_state_mut())
            && ls.has_marks()
        {
            ls.clear_marks();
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
            ls.clear_marks();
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
            .and_then(|p| p.current_selection_target(&self.store, &self.effects));
        if let Some(target) = target {
            self.open_child_from(pid, target, false);
        } else {
            // Checkable task list: Enter toggles completion
            self.run_panel_action(pid, "milestone.toggle_task");
        }
    }

    pub fn run_panel_action(&mut self, panel_id: PanelId, action_id: &str) {
        // Snapshot parent list rows BEFORE mutating store so child-side archive/delete actions
        // (e.g. `thread.archive`) can advance the parent list & preview in `last_move_dir`!
        let parent_id = self.parent_panel_of(panel_id);
        let parent_list_before = parent_id.and_then(|pid| {
            self.panels
                .get(&pid)
                .and_then(|p| p.list_source(&self.store, &self.effects))
        });
        let was_focused = self.focused_panel_id() == Some(panel_id);

        let outcome = if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.execute_action(action_id, &mut self.store, &self.effects)
        } else {
            return;
        };

        for eff in outcome.emitted {
            self.effects.push(eff);
        }

        match outcome.effect_action {
            ActionEffect::None | ActionEffect::Notify(_, _) => {}
            ActionEffect::OpenChild { target, preview } => {
                self.open_child_from(panel_id, target, preview);
            }
            ActionEffect::AdvancePreview(next_target) => {
                let in_main = self
                    .locate_panel(panel_id)
                    .is_some_and(|(_, side, _)| side.is_none());
                if let Some((child_id, _)) = self.child_panel_of(panel_id) {
                    if let Some(target) = next_target {
                        if in_main {
                            self.open_child_from(panel_id, target, true);
                        }
                    } else {
                        self.close_panel(child_id);
                    }
                }
            }
            ActionEffect::ItemRemoved { key } => {
                if let (Some(pid), Some((rows_before, tags))) = (parent_id, parent_list_before) {
                    let next_target = self
                        .panels
                        .get_mut(&pid)
                        .and_then(|p| p.list_state_mut())
                        .and_then(|ls| ls.advance_past_removed(&[key], &rows_before, &tags));
                    if let Some(target) = next_target {
                        self.open_child_from(pid, target, !was_focused);
                    } else {
                        self.close_panel(panel_id);
                    }
                } else {
                    self.close_panel(panel_id);
                }
            }
            ActionEffect::CloseSelf => self.close_panel(panel_id),
            ActionEffect::RetryEffect(eid) => {
                if self.effects.retry(eid).is_some() {
                    self.global_alerts
                        .retain(|a| a.related_effect_id != Some(eid));
                }
            }
            ActionEffect::RetryAllFailedEffects => {
                if self.effects.retry_all_failed() > 0 {
                    self.global_alerts
                        .retain(|a| a.related_effect_id.is_none());
                }
            }
            ActionEffect::SimulateSyncError => {
                self.simulate_sync_error();
            }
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
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            let _ = p.local_undo();
        }
    }

    pub fn dispatch_local_redo(&mut self) {
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            let _ = p.local_redo();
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
        }
    }

    pub fn emit_copy_text(&mut self, text: String) {
        let len = text.chars().count();
        self.effects.push(Effect::CopyToClipboard {
            label: format!("{} chars", len),
            text,
        });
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

    /// Detaches `panel_id` (+ descendants) from its current hierarchy WITHOUT closing any Locus.
    /// Call `cleanup_locus_after_detach` AFTER placing the detached chain at its destination.
    fn detach_panel_subtree_raw(&mut self, panel_id: PanelId) -> Option<Vec<PanelId>> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        match side {
            Some(s_idx) => {
                let (chain, survives) = self.loci[l_idx].sidebar[s_idx].detach_subtree(panel_id)?;
                if !survives {
                    let hid = self.loci[l_idx].sidebar[s_idx].id;
                    self.loci[l_idx].remove_sidebar_hierarchy(hid);
                    if self.loci[l_idx].sidebar.is_empty() {
                        self.loci[l_idx].sidebar_open = false;
                        self.loci[l_idx].focus_region = FocusRegion::Main;
                    }
                }
                Some(chain)
            }
            None => {
                let (chain, _survives) = self.loci[l_idx].main.detach_subtree(panel_id)?;
                Some(chain)
            }
        }
    }

    /// Cleans up a Locus after panels were removed from it.
    /// - NEVER closes a Locus that still has panels in either Main OR Sidebar!
    /// - If Main is empty while Sidebar still has hierarchies, keeps the Locus alive with
    ///   its Sidebar open & focused.
    /// - Only removes a Locus if BOTH Main and Sidebar are completely empty (0 panels left).
    fn cleanup_locus_after_detach(&mut self, locus_id: LocusId) {
        let Some(l_idx) = self.loci.iter().position(|l| l.id == locus_id) else {
            return;
        };
        if self.loci[l_idx].is_completely_empty() {
            if self.loci.len() > 1 {
                self.loci.remove(l_idx);
                if self.active_locus >= self.loci.len() {
                    self.active_locus = self.loci.len() - 1;
                } else if l_idx < self.active_locus {
                    self.active_locus -= 1;
                }
                self.touch_active_locus_mru();
            } else {
                let root = self.spawn_panel(PanelKey::new("mail.inbox", "primary"));
                let hid = self.alloc_hierarchy_id();
                self.loci[l_idx].main = Hierarchy::new(hid, root);
                self.loci[l_idx].focus_region = FocusRegion::Main;
            }
        } else if self.loci[l_idx].main.is_empty() && !self.loci[l_idx].sidebar.is_empty() {
            self.loci[l_idx].sidebar_open = true;
            self.loci[l_idx].focus_region = FocusRegion::Sidebar;
        }
    }

    pub fn relocate_panel(&mut self, panel_id: PanelId, dest: DropDestination) -> bool {
        let Some((src_l_idx, src_side, src_p_idx)) = self.locate_panel(panel_id) else {
            return false;
        };
        let src_locus_id = self.loci[src_l_idx].id;

        // Guard no-op relocations so we never churn IDs or remove a locus on an identity drop.
        match dest {
            DropDestination::LocusMain(tid)
                if tid == src_locus_id && src_side.is_none() && src_p_idx == 0 =>
            {
                self.loci[src_l_idx].focus_region = FocusRegion::Main;
                self.active_locus = src_l_idx;
                return true;
            }
            DropDestination::LocusSidebar(tid) if tid == src_locus_id && src_p_idx == 0 => {
                if let Some(s_idx) = src_side {
                    self.loci[src_l_idx].active_sidebar = s_idx;
                    self.loci[src_l_idx].sidebar_open = true;
                    self.loci[src_l_idx].focus_region = FocusRegion::Sidebar;
                    self.active_locus = src_l_idx;
                    return true;
                }
            }
            DropDestination::NewLocus
                if src_side.is_none()
                    && src_p_idx == 0
                    && self.loci[src_l_idx].sidebar.is_empty() =>
            {
                self.active_locus = src_l_idx;
                return true;
            }
            _ => {}
        }

        let Some(chain) = self.detach_panel_subtree_raw(panel_id) else {
            return false;
        };
        let new_h_id = self.alloc_hierarchy_id();
        let Some(new_hierarchy) = Hierarchy::from_chain(new_h_id, chain) else {
            return false;
        };

        let placed = match dest {
            DropDestination::LocusSidebar(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    self.loci[l_idx].push_sidebar_hierarchy(new_hierarchy, true);
                    self.loci[l_idx].sidebar_open = true;
                    if self.loci[l_idx].main.is_empty() {
                        self.loci[l_idx].focus_region = FocusRegion::Sidebar;
                    }
                    self.record_current_nav(NavEventKind::MovedToSidebar);
                    true
                } else {
                    false
                }
            }
            DropDestination::LocusMain(target_locus_id) => {
                if let Some(l_idx) = self.loci.iter().position(|l| l.id == target_locus_id) {
                    let old_main = std::mem::replace(&mut self.loci[l_idx].main, new_hierarchy);
                    if !old_main.is_empty() {
                        self.loci[l_idx].push_sidebar_hierarchy(old_main, false);
                    }
                    self.loci[l_idx].focus_region = FocusRegion::Main;
                    self.active_locus = l_idx;
                    self.record_current_nav(NavEventKind::SwitchedHierarchy);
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
                true
            }
        };

        if placed {
            self.cleanup_locus_after_detach(src_locus_id);
            self.touch_active_locus_mru();
        }
        placed
    }

    pub fn move_panel_to_current_sidebar(&mut self, panel_id: PanelId) -> bool {
        let lid = self.current_locus().id;
        self.relocate_panel(panel_id, DropDestination::LocusSidebar(lid))
    }

    pub fn move_panel_to_current_main(&mut self, panel_id: PanelId) -> bool {
        let lid = self.current_locus().id;
        self.relocate_panel(panel_id, DropDestination::LocusMain(lid))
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

    pub fn launch_into_main(&mut self, key: PanelKey) {
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let h = Hierarchy::new(h_id, pid);
        let locus = self.current_locus_mut();
        let old_main = std::mem::replace(&mut locus.main, h);
        if !old_main.is_empty() {
            locus.push_sidebar_hierarchy(old_main, false);
        }
        locus.focus_region = FocusRegion::Main;
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::OpenedPanel);
    }

    pub fn launch_into_sidebar(&mut self, key: PanelKey, focus_sidebar: bool) {
        let pid = self.spawn_panel(key);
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
    }

    pub fn launch_into_new_locus(&mut self, key: PanelKey) {
        let pid = self.spawn_panel(key);
        let h_id = self.alloc_hierarchy_id();
        let l_id = self.alloc_locus_id();
        let locus = Locus::new(l_id, Hierarchy::new(h_id, pid));
        self.loci.push(locus);
        self.active_locus = self.loci.len() - 1;
        self.touch_active_locus_mru();
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.record_current_nav(NavEventKind::ExtractedToLocus);
    }

    pub fn switch_to_existing_panel(&mut self, panel_id: PanelId) {
        self.overlay = OverlayMode::None;
        self.launcher_query.clear();
        self.focus_panel(panel_id);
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
        }
    }

    pub fn nav_forward(&mut self) {
        if let Some(entry) = self.history.forward() {
            self.restore_nav_entry(entry);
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
            return;
        }
        if let Some(l_idx) = self.loci.iter().position(|l| l.id == entry.locus_id) {
            self.active_locus = l_idx;
            self.touch_active_locus_mru();
        }
        let pid = self.spawn_panel(entry.panel_key);
        let hid = self.alloc_hierarchy_id();
        self.current_locus_mut()
            .push_sidebar_hierarchy(Hierarchy::new(hid, pid), true);
        self.current_locus_mut().sidebar_open = true;
        self.current_locus_mut().focus_region = FocusRegion::Sidebar;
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

        FooterSnapshot {
            focused_actions: focused_view.map(|v| v.actions).unwrap_or_default(),
            has_preview: preview_view.is_some(),
            preview_actions: preview_view.map(|v| v.actions).unwrap_or_default(),
            global_alerts: self.global_alerts.clone(),
        }
    }
}
