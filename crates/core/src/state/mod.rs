//! Top-level Superapp v2 Shell State coordinator.
//!
//! Coordinates:
//! - Loci (Main linear hierarchy + right 1/3 Sidebar list of live linear hierarchies)
//! - Sidebar in-place child opening, left/right indicators, and hierarchy switcher
//! - Non-fighting horizontal scroll + focus/preview visibility guarantees
//! - Smooth zoom-out Overview state + Drag-and-Drop relocation
//! - Shared Footer (Focused Actions + Preview Actions + Global Alerts)
//! - Isolated Effects log (zero direct OS side effects in core)
//! - Dedicated Navigational History & Panel-Local Undo dispatch

mod agent_ops;
mod fuzzy;
mod history_ops;
mod launcher;
mod listview_ops;
mod mail_ops;
mod mru;
mod navigation;
mod relocate;
mod types;
mod views;

pub use fuzzy::fuzzy_match_ranges;
pub use types::{
    DropDestination, ExistingMatch, FooterSnapshot, GlobalAlert, GlobalAlertAction, LauncherItem,
    LocusSummary, LocusSwitcherState, OverlayMode, PanelLocation, SidebarHierarchyTab,
    SidebarViewInfo,
};

#[derive(Clone, Debug)]
pub(super) struct OptimisticSavedDraft {
    pub(super) saved: crate::mail_model::MailDraftRecord,
    pub(super) effect_id: u64,
    pub(super) last_hydrated: Option<crate::mail_model::MailDraftRecord>,
}

use std::collections::{HashMap, HashSet};

use crate::apps::{DemoStore, PanelInstance};
use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::hierarchy::{Hierarchy, HierarchyId};
use crate::history::{NavEventKind, NavHistory};
use crate::locus::{Locus, LocusId};
use crate::panel::{PanelId, PanelKey, PanelView};
use crate::ui::{NavTarget, Tone};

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
    /// Custom Context Inspector override (e.g., clicking a live composer pill or a frozen sent pill).
    pub inspected_context: Option<crate::agent_model::InspectedContext>,
    pub launcher_query: String,
    pub launcher_selected: usize,
    /// Global errors & actionable global notifications ONLY (never ephemeral text toasts).
    pub global_alerts: Vec<GlobalAlert>,
    pub effects: EffectLog,
    pub(super) next_panel_id: u64,
    pub(super) next_hierarchy_id: u64,
    pub(super) next_locus_id: u64,
    pub(super) next_alert_id: u64,
    /// Thread explicitly marked Unread by the user — suppresses immediate auto-read
    /// until the user navigates to a different thread.
    pub(super) manual_unread_thread: Option<String>,
    /// Logical-clock auto-read dwell & draft autosave debounce state (shared by Desktop & Android).
    pub(super) has_user_interacted: bool,
    pub(super) pending_auto_read: Option<(String, u64)>,
    pub(super) last_draft_edit_ms: Option<u64>,
    /// Remote image URLs already requested via `Effect::MailFetchImages` in this session.
    pub(super) requested_image_urls: HashSet<String>,
    /// Threads already checked for missing inline `cid:` parts at `(thread_id, last_message_at, message_count)`.
    pub(super) requested_cid_threads: HashSet<(String, i64, u32)>,
    /// Thread IDs currently awaiting lazy message-body hydration from local SQLite.
    pub(super) pending_thread_loads: HashSet<String>,
    /// Optimistic mail status intents (`thread_id -> (desired_value, effect_id)`) kept across
    /// stale `Hydrated` / `ThreadLoaded` events until acknowledged by `EffectOutcome(ok: true)`
    /// or permanent failure.
    pub(super) optimistic_unread: HashMap<String, (bool, u64)>,
    pub(super) optimistic_folder: HashMap<String, (crate::mail_model::MailFolder, u64)>,
    pub(super) optimistic_deleted: HashMap<String, u64>,
    pub(super) optimistic_discarded_drafts: HashMap<String, (Option<String>, u64)>,
    pub(super) optimistic_saved_drafts: HashMap<String, OptimisticSavedDraft>,
    /// Optimistic UI deduplication guards preventing double-sends (`panel_id -> effect_id`)
    /// and duplicate/conflicting approval resolutions (`call_id -> allow`) before hydration lands.
    pub(super) pending_agent_sends: HashMap<PanelId, u64>,
    pub(super) pending_approval_calls: HashMap<i64, bool>,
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
            inspected_context: None,
            launcher_query: String::new(),
            launcher_selected: 0,
            global_alerts: Vec::new(),
            effects: EffectLog::default(),
            next_panel_id: 1,
            next_hierarchy_id: 1,
            next_locus_id: 1,
            next_alert_id: 1,
            manual_unread_thread: None,
            has_user_interacted: false,
            pending_auto_read: None,
            last_draft_edit_ms: None,
            requested_image_urls: HashSet::new(),
            requested_cid_threads: HashSet::new(),
            pending_thread_loads: HashSet::new(),
            optimistic_unread: HashMap::new(),
            optimistic_folder: HashMap::new(),
            optimistic_deleted: HashMap::new(),
            optimistic_discarded_drafts: HashMap::new(),
            optimistic_saved_drafts: HashMap::new(),
            pending_agent_sends: HashMap::new(),
            pending_approval_calls: HashMap::new(),
        };

        // --- Locus 1: Mail ---
        // Main: Inbox (5u) -> Thread (6u, preview)
        // Sidebar: [Agents -> Layout Audit (shows left/right indicator), Draft]
        let p_inbox = s.spawn_panel(PanelKey::new("mail.inbox", "primary"));
        let p_thr1 = s.spawn_panel(PanelKey::new("mail.thread", "thr-101"));
        let mut h_inbox = Hierarchy::new(s.alloc_hierarchy_id(), p_inbox);
        h_inbox.open_child(p_inbox, p_thr1, true);

        let p_agents = s.spawn_panel(PanelKey::new("agent.sessions", "all"));
        let p_ag1 = s.spawn_panel(PanelKey::new("agent.session", "ag-layout"));
        let mut h_agents = Hierarchy::new(s.alloc_hierarchy_id(), p_agents);
        h_agents.open_child(p_agents, p_ag1, false);

        let p_draft = s.spawn_panel(PanelKey::new("mail.draft", "thr-101"));
        let h_draft = Hierarchy::new(s.alloc_hierarchy_id(), p_draft);

        let mut l_mail = Locus::new(s.alloc_locus_id(), h_inbox);
        l_mail.push_sidebar_hierarchy(h_agents, true);
        l_mail.push_sidebar_hierarchy(h_draft, false);
        l_mail.sidebar_open = false;

        // --- Locus 2: Data / SQL Explorer ---
        // Main: SQL Tables (4u) -> mail_threads query (7u) -> row #1 (5u, preview)
        // Sidebar: [Mail Accounts]
        let p_tables = s.spawn_panel(PanelKey::new("sql.tables", "local"));
        let p_query = s.spawn_panel(PanelKey::new("sql.query", "mail_threads"));
        let p_row = s.spawn_panel(PanelKey::new("sql.row", "mail_threads:0"));
        let mut h_sql = Hierarchy::new(s.alloc_hierarchy_id(), p_tables);
        h_sql.open_child(p_tables, p_query, false);
        h_sql.open_child(p_query, p_row, true);

        let p_accounts = s.spawn_panel(PanelKey::new("mail.accounts", "all"));
        let h_accounts = Hierarchy::new(s.alloc_hierarchy_id(), p_accounts);

        let mut l_data = Locus::new(s.alloc_locus_id(), h_sql);
        l_data.push_sidebar_hierarchy(h_accounts, true);

        // --- Locus 3: System ---
        // Main: Effects (5u) -> Navigation History (5u, preview)
        // Sidebar: [Agent Settings]
        let p_effects = s.spawn_panel(PanelKey::new("system.effects", "all"));
        let p_history = s.spawn_panel(PanelKey::new("system.history", "all"));
        let mut h_system = Hierarchy::new(s.alloc_hierarchy_id(), p_effects);
        h_system.open_child(p_effects, p_history, true);

        let p_agent_settings = s.spawn_panel(PanelKey::new("agent.settings", "anthropic"));
        let h_agent_settings = Hierarchy::new(s.alloc_hierarchy_id(), p_agent_settings);

        let mut l_system = Locus::new(s.alloc_locus_id(), h_system);
        l_system.push_sidebar_hierarchy(h_agent_settings, true);

        s.loci = vec![l_mail, l_data, l_system];
        s.active_locus = 0;
        s.locus_mru = s.loci.iter().map(|l| l.id).collect();

        s.record_current_nav(NavEventKind::Boot);
        s
    }

    pub(super) fn alloc_panel_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id += 1;
        id
    }

    pub(super) fn alloc_hierarchy_id(&mut self) -> HierarchyId {
        let id = HierarchyId(self.next_hierarchy_id);
        self.next_hierarchy_id += 1;
        id
    }

    pub(super) fn alloc_locus_id(&mut self) -> LocusId {
        let id = LocusId(self.next_locus_id);
        self.next_locus_id += 1;
        id
    }

    pub fn spawn_panel(&mut self, key: PanelKey) -> PanelId {
        let id = self.alloc_panel_id();
        let inst = PanelInstance::from_key(id, key, &self.store);
        let draft_to_restore = if self.store.mail_live_mode {
            match &inst.state {
                crate::apps::PanelState::MailDraft { draft, .. }
                    if draft.forwarding_attachments_pending =>
                {
                    Some(draft.id.clone())
                }
                _ => None,
            }
        } else {
            None
        };
        self.panels.insert(id, inst);
        if let Some(draft_id) = draft_to_restore {
            self.effects
                .push(Effect::MailEnsureDraftAttachments { draft_id });
        }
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
        let normalized = sanitize_single_line(&message.into(), 120);
        self.global_alerts.push(GlobalAlert {
            id,
            message: normalized,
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
            GlobalAlertAction::CancelPendingSend { draft_id } => {
                for panel in self.panels.values_mut() {
                    if let crate::apps::PanelState::MailDraft {
                        draft,
                        undo_requested,
                        ..
                    } = &mut panel.state
                        && draft.id == draft_id
                    {
                        *undo_requested = true;
                    }
                }
                self.effects.push(Effect::MailCancelSend {
                    draft_id: draft_id.clone(),
                });
                let key = PanelKey::new("mail.draft", format!("draft:{}", draft_id));
                if let Some(existing) = self.find_existing_by_key(&key) {
                    self.focus_panel(existing.panel_id);
                } else {
                    self.launch_into_sidebar(key, true);
                }
            }
        }
    }

    /// Opens (or focuses) the dedicated `Effects` system panel, optionally opening
    /// a specific `EffectDetail` child inside it.
    pub fn open_effects_panel(&mut self, focus_effect_id: Option<u64>, in_sidebar: bool) {
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
        self.overview_open = false;
        self.blur_all_list_filters(None);
        let key = PanelKey::new("system.effects", "all");

        let effects_pid = if let Some(existing) = self.find_existing_by_key(&key) {
            self.focus_panel(existing.panel_id);
            existing.panel_id
        } else if in_sidebar {
            self.launch_into_sidebar_id(key, true)
        } else {
            self.launch_into_new_locus_id(key)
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

    #[inline]
    pub(super) fn safe_active_locus_idx(&self) -> usize {
        self.active_locus.min(self.loci.len().saturating_sub(1))
    }

    pub fn current_locus(&self) -> &Locus {
        let idx = self.safe_active_locus_idx();
        &self.loci[idx]
    }

    pub fn current_locus_mut(&mut self) -> &mut Locus {
        let idx = self.safe_active_locus_idx();
        self.active_locus = idx;
        &mut self.loci[idx]
    }

    pub(super) fn hierarchy_at(&self, l_idx: usize, side: Option<usize>) -> Option<&Hierarchy> {
        let locus = self.loci.get(l_idx)?;
        match side {
            None => Some(&locus.main),
            Some(s_idx) => locus.sidebar.get(s_idx),
        }
    }

    pub fn main_hierarchy(&self) -> &Hierarchy {
        &self.current_locus().main
    }

    pub fn focused_hierarchy(&self) -> &Hierarchy {
        self.current_locus().focused_hierarchy()
    }

    pub fn is_focus_in_sidebar(&self) -> bool {
        self.current_locus().is_focus_in_sidebar()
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

    /// Closes any active overlay and clears any pill-specific Context Inspector override.
    pub fn close_overlay(&mut self) {
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
    }

    /// Toggles the focused panel's Context Inspector (`⇧⌘I`), clearing any previous pill override.
    pub fn toggle_focused_context_inspector(&mut self) {
        if self.overlay == OverlayMode::ContextInspector && self.inspected_context.is_none() {
            self.overlay = OverlayMode::None;
        } else {
            self.inspected_context = None;
            self.overlay = OverlayMode::ContextInspector;
        }
    }

    pub fn panel_view(&self, id: PanelId) -> Option<PanelView> {
        self.panels.get(&id).map(|p| {
            let mut view = p.render_view(&self.store, &self.effects, &self.history);
            for brick in &mut view.document.bricks {
                if let crate::ui::Brick::Composer(c) = brick
                    && c.picker_open
                {
                    c.picker_options =
                        self.open_panel_picker_options(id, &c.pills, &c.picker_query);
                }
            }
            view
        })
    }

    pub fn panel_title(&self, id: PanelId) -> String {
        self.panels
            .get(&id)
            .map(|p| p.title(&self.store, &self.effects))
            .unwrap_or_else(|| format!("Panel #{}", id.0))
    }

    /// Title of the Locus's main anchor panel (for Overview overlays & `Ctrl+Tab` switcher).
    pub fn locus_main_title(&self, locus_idx: usize) -> String {
        let Some(locus) = self.loci.get(locus_idx) else {
            return String::new();
        };
        if let Some(root_pid) = locus.main.root() {
            self.panel_title(root_pid)
        } else if let Some(sb_pid) = locus
            .active_sidebar_hierarchy()
            .and_then(|h| h.root())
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
        let active_hierarchy = if locus.is_focus_in_sidebar() {
            locus.active_sidebar_hierarchy()
        } else if !locus.main.is_empty() {
            Some(&locus.main)
        } else {
            locus.active_sidebar_hierarchy()
        };

        let root_app = active_hierarchy
            .and_then(|h| h.root())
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
        self.hierarchy_at(l_idx, side)?.parent_of(panel_id)
    }

    pub fn child_panel_of(&self, panel_id: PanelId) -> Option<(PanelId, bool)> {
        let (l_idx, side, _) = self.locate_panel(panel_id)?;
        self.hierarchy_at(l_idx, side)?.child_of(panel_id)
    }

    /// Replaces `store.sql_tables` with live metadata & preview rows from unified `superapp.db`,
    /// refreshing column headers on any open `SqlQueryView` panels cleanly.
    pub fn apply_sql_explorer_snapshot(&mut self, tables: Vec<crate::apps::SqlTableData>) {
        if tables.is_empty() {
            return;
        }
        self.store.sql_tables = tables;
        let fallback_table = self
            .store
            .sql_tables
            .iter()
            .find(|t| t.name == "threads")
            .or_else(|| self.store.sql_tables.first())
            .map(|t| (t.name.clone(), t.columns.clone()));
        for panel in self.panels.values_mut() {
            match &mut panel.state {
                crate::apps::PanelState::SqlQueryView { table_name, list } => {
                    if let Some(tbl) = self
                        .store
                        .sql_tables
                        .iter()
                        .find(|t| t.name == *table_name)
                    {
                        list.columns = tbl.columns.clone();
                    } else if *table_name == "mail_threads"
                        && let Some((ref name, ref cols)) = fallback_table
                    {
                        *table_name = name.clone();
                        list.columns = cols.clone();
                        panel.key = PanelKey::new("sql.query", name.clone());
                    }
                }
                crate::apps::PanelState::SqlRowInspector {
                    table_name,
                    row_index,
                } => {
                    if *table_name == "mail_threads"
                        && !self.store.sql_tables.iter().any(|t| t.name == *table_name)
                        && let Some((ref name, _)) = fallback_table
                    {
                        *table_name = name.clone();
                        *row_index = 0;
                        panel.key = PanelKey::new("sql.row", format!("{name}:0"));
                    }
                }
                _ => {}
            }
        }
    }
}

/// Collapses all whitespace/newlines into single spaces and truncates cleanly with `…`
/// so global alerts are always crisp single-line summaries on macOS and Android.
pub(crate) fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = collapsed.chars().take(keep).collect();
    let trimmed = prefix.trim_end();
    format!("{trimmed}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn assert_global_invariants(state: &ShellState) {
        assert!(!state.loci.is_empty(), "loci must never be empty");
        assert!(state.active_locus < state.loci.len());
        assert_eq!(state.locus_mru.len(), state.loci.len());
        assert_eq!(state.locus_mru[0], state.current_locus().id);

        let mut seen = HashSet::new();
        for locus in &state.loci {
            assert!(!locus.is_completely_empty(), "empty locus survived");
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    assert!(
                        state.panels.contains_key(&pid),
                        "dangling panel id {:?}",
                        pid
                    );
                    assert!(seen.insert(pid), "duplicate panel id {:?}", pid);
                }
            }
        }
        assert_eq!(
            seen.len(),
            state.panels.len(),
            "leaked/orphaned panels detected in ShellState::panels"
        );
    }

    #[test]
    fn relocate_to_invalid_locus_leaks_zero_panels() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        let before_count = state.panels.len();
        assert!(!state.relocate_panel(inbox, DropDestination::LocusSidebar(LocusId(99_999))));
        assert!(!state.relocate_panel(inbox, DropDestination::LocusMain(LocusId(99_999))));
        assert_eq!(state.panels.len(), before_count);
        assert_global_invariants(&state);
    }

    #[test]
    fn nav_history_back_forward_survives_relocation_and_close_without_duplicates() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        state.switch_locus_index(1);
        let note_pid = state.focused_panel_id().unwrap();

        // Move note panel to Locus 1 Sidebar (changes locus_id & hierarchy_id!)
        let l1_id = state.loci[0].id;
        assert!(state.relocate_panel(note_pid, DropDestination::LocusSidebar(l1_id)));
        state.switch_locus_index(2);

        // Back -> Forward MUST NOT truncate forward history
        let cursor_before = state.history.cursor();
        state.nav_back();
        assert!(state.history.can_forward());
        assert_eq!(state.history.cursor(), cursor_before - 1);
        state.nav_forward();
        assert_eq!(state.history.cursor(), cursor_before);

        // Close inbox, then bounce back/forward over its history entry repeatedly
        state.close_panel(inbox);
        state.nav_jump_to(0);
        let panels_after_reopen = state.panels.len();
        state.nav_forward();
        state.nav_back();
        assert_eq!(
            state.panels.len(),
            panels_after_reopen,
            "revisiting closed history entry must not respawn duplicate sidebar panels"
        );
        assert_global_invariants(&state);
    }

    #[test]
    fn filter_blurs_across_focus_transitions_and_preview_survives_refocus() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        assert!(state.preview_panel_id().is_some());

        // Focusing filter on Inbox must preserve active Preview
        assert!(state.focus_list_filter(inbox));
        assert!(state.is_focused_filter_active());
        assert!(state.preview_panel_id().is_some());
        assert!(state.footer_snapshot().has_preview);

        // Moving focus to Sidebar must immediately blur Main filter
        state.set_sidebar_open(true);
        state.focus_sidebar();
        assert!(!state.panels[&inbox].is_filter_focused());

        // Refocusing filter, then toggling sidebar focus or stepping right must blur it
        assert!(state.focus_list_filter(inbox));
        state.focus_right();
        assert!(!state.panels[&inbox].is_filter_focused());

        // Stepping back left to Inbox and moving selection re-activates Preview cleanly
        state.focus_left();
        state.move_focused_selection(0, false);
        assert!(state.preview_panel_id().is_some());
        assert_global_invariants(&state);
    }

    #[test]
    fn sidebar_refuses_blank_screen_close_when_main_is_empty() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        assert!(state.move_panel_to_current_sidebar(inbox));
        assert!(state.current_locus().main.is_empty());
        assert!(state.current_locus().sidebar_open);

        // Attempting to close Sidebar while Main is empty must keep Sidebar open
        state.set_sidebar_open(false);
        assert!(state.current_locus().sidebar_open);
        assert!(state.focused_panel_id().is_some());
        assert_global_invariants(&state);
    }

    #[test]
    fn single_row_shortcut_e_archives_with_zero_marks() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        assert_eq!(state.panels[&inbox].list_state().unwrap().marked_count(), 0);
        assert!(state.run_focused_shortcut("e", false));
        assert!(state
            .effects
            .peek_pending()
            .iter()
            .any(|e| matches!(e, Effect::ArchiveThreads { thread_ids } if thread_ids.len() == 1)));
        assert_global_invariants(&state);
    }

    #[test]
    fn trigger_primary_open_does_not_promote_stale_preview_when_filter_matches_zero_rows() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        assert!(state.preview_panel_id().is_some());

        // Filter Inbox to zero matches -> Enter must NOT promote the unrelated stale preview
        state.set_list_filter_text(inbox, "zzzz-no-such-thread".into());
        state.trigger_primary_open();
        assert_eq!(state.focused_panel_id(), Some(inbox));
        assert_global_invariants(&state);
    }

    #[test]
    fn park_in_sidebar_preserves_active_sidebar_and_skips_spurious_nav_history() {
        let mut state = ShellState::demo();
        state.set_sidebar_open(true);
        state.focus_sidebar();
        let focused_sb_before = state.focused_panel_id().unwrap();
        let active_sb_idx_before = state.current_locus().active_sidebar;
        let nav_len_before = state.history.entries().len();

        // Park a new panel in Sidebar without switching focus
        state.launch_into_sidebar(PanelKey::new("mail.accounts", "all"), false);
        assert_eq!(state.focused_panel_id(), Some(focused_sb_before));
        assert_eq!(state.current_locus().active_sidebar, active_sb_idx_before);
        assert_eq!(state.history.entries().len(), nav_len_before);
        assert_global_invariants(&state);
    }

    #[test]
    fn open_child_from_preview_aligns_focus_region_and_active_locus() {
        let mut state = ShellState::demo();
        let inbox = state.loci[0].main.panels[0];
        state.set_sidebar_open(true);
        state.focus_sidebar();
        assert!(state.is_focus_in_sidebar());

        // Opening a preview from a Main panel while focus is in Sidebar aligns focus to Main
        state.open_child_from(
            inbox,
            NavTarget::new("mail.thread", "thr-102", "Thread 102"),
            true,
        );
        assert!(!state.is_focus_in_sidebar());
        assert_eq!(state.focused_panel_id(), Some(inbox));
        assert!(state.preview_panel_id().is_some());
        assert_global_invariants(&state);
    }

    #[test]
    fn gmail_setup_form_supports_client_secret_json_paste_and_redacts_secret_in_effect_payload() {
        let mut state = ShellState::demo();
        let pid = state.launch_into_sidebar_id(PanelKey::new("mail.account_setup", "gmail"), true);
        let view = state.panel_view(pid).expect("gmail setup view");
        let field_ids: Vec<&str> = view
            .document
            .bricks
            .iter()
            .filter_map(|b| match b {
                crate::Brick::Form(fields) => Some(fields),
                _ => None,
            })
            .flatten()
            .filter_map(|f| match f {
                crate::FormField::TextLine { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(field_ids, vec!["client_id", "client_secret"]);

        // Pasting Google Cloud Console's downloaded Desktop OAuth JSON fills both fields!
        let pasted = r#"{"installed":{"client_id":"12345.apps.googleusercontent.com","project_id":"demo","client_secret":"GOCSPX-super-secret-value","redirect_uris":["http://localhost"]}}"#;
        assert!(state.set_panel_form_field(pid, "client_id", pasted.into()));

        state.run_panel_action(pid, "setup.start_gmail_oauth");
        let rec = state
            .effects
            .records()
            .last()
            .expect("MailStartGmailOAuth effect recorded");
        match &rec.effect {
            Effect::MailStartGmailOAuth {
                client_id,
                client_secret,
            } => {
                assert_eq!(
                    client_id.as_deref(),
                    Some("12345.apps.googleusercontent.com")
                );
                assert_eq!(client_secret.as_deref(), Some("GOCSPX-super-secret-value"));
            }
            other => panic!("expected MailStartGmailOAuth, got {:?}", other),
        }
        let payload = rec.effect.payload_text();
        assert!(payload.contains("client_secret: [redacted]"));
        assert!(
            !payload.contains("GOCSPX-super-secret-value"),
            "client_secret must never appear in EffectLog payload_text!"
        );
    }

    #[test]
    fn global_alerts_collapse_multiline_errors_into_clean_single_line() {
        let mut state = ShellState::demo();
        let eid = state.effects.push(Effect::MailStartGmailOAuth {
            client_id: Some("cid".into()),
            client_secret: None,
        });
        let raw_err = "Google token exchange HTTP 400: {\n  \"error\": \"invalid_request\",\n  \"error_description\": \"client_secret is missing.\"\n}";
        state.apply_mail_effect_outcome(Some(eid), false, raw_err.into());

        let snap = state.footer_snapshot();
        assert_eq!(snap.global_alerts.len(), 1);
        let msg = &snap.global_alerts[0].message;
        assert!(
            !msg.contains('\n') && !msg.contains('\r'),
            "footer alert must never contain newlines: {msg:?}"
        );
        assert!(msg.ends_with('…'), "long error should truncate cleanly with ellipsis: {msg:?}");
        assert!(
            !msg.contains("  "),
            "footer alert should collapse repeated whitespace: {msg:?}"
        );
    }

    #[test]
    fn launcher_fuzzy_search_ranks_acronyms_multiword_field_priority_typos_and_open_panels() {
        let mut state = ShellState::demo();

        let top_title = |state: &mut ShellState, q: &str| -> Option<String> {
            state.launcher_query = q.into();
            state
                .launcher_results()
                .first()
                .map(|item| item.template.title.clone())
        };

        // Title matches must beat incidental subtitle matches (`@account:`, `@agent`, `@mail`).
        assert_eq!(top_title(&mut state, "account").as_deref(), Some("Mail Accounts"));
        assert_eq!(top_title(&mut state, "gmail").as_deref(), Some("Mail Accounts"));
        assert_eq!(top_title(&mut state, "agents").as_deref(), Some("Agents"));
        assert_eq!(top_title(&mut state, "effects").as_deref(), Some("Effects"));

        // Acronyms & subsequences across word boundaries.
        assert_eq!(top_title(&mut state, "ms").as_deref(), Some("Mail · Sent"));
        assert_eq!(top_title(&mut state, "md").as_deref(), Some("Mail · Drafts"));
        assert_eq!(top_title(&mut state, "nac").as_deref(), Some("New Agent Chat"));
        assert_eq!(top_title(&mut state, "ned").as_deref(), Some("New Email Draft"));
        assert_eq!(
            top_title(&mut state, "nh").as_deref(),
            Some("Navigation History")
        );
        assert_eq!(top_title(&mut state, "sqle").as_deref(), Some("SQL Explorer"));

        // Multi-word & out-of-order queries across `·` separators and fields.
        assert_eq!(
            top_title(&mut state, "mail sent").as_deref(),
            Some("Mail · Sent")
        );
        assert_eq!(
            top_title(&mut state, "sent mail").as_deref(),
            Some("Mail · Sent")
        );
        assert_eq!(
            top_title(&mut state, "agent set").as_deref(),
            Some("Agent Settings")
        );
        assert_eq!(
            top_title(&mut state, "connect gmail").as_deref(),
            Some("Mail Accounts")
        );

        // Typo tolerance (transpositions & dropped letters) without noisy false positives.
        assert_eq!(top_title(&mut state, "inobx").as_deref(), Some("Inbox"));
        assert_eq!(top_title(&mut state, "inbx").as_deref(), Some("Inbox"));
        assert_eq!(
            top_title(&mut state, "arhcive").as_deref(),
            Some("Mail · Archive")
        );
        assert_eq!(top_title(&mut state, "agets").as_deref(), Some("Agents"));
        assert_eq!(
            top_title(&mut state, "settigns").as_deref(),
            Some("Agent Settings")
        );
        assert_eq!(top_title(&mut state, "effcts").as_deref(), Some("Effects"));
        assert_eq!(top_title(&mut state, "gamil").as_deref(), Some("Mail Accounts"));
        assert_eq!(top_title(&mut state, "zzzzqqqq"), None);

        // Prototype panels must be completely absent from Launcher results.
        assert!(
            !state
                .launcher_results()
                .iter()
                .any(|item| matches!(
                    item.template.key.kind.as_str(),
                    "contacts.list" | "contacts.card" | "files.dir" | "files.card" | "notes.index" | "notes.doc" | "tasks.roadmap" | "tasks.milestone"
                ))
        );

        // Open non-catalog panels (like Connect Gmail setup) become searchable via Launcher.
        state.launch_into_sidebar(PanelKey::new("mail.account_setup", "gmail"), true);
        state.launcher_query = "connect gmail".into();
        let results = state.launcher_results();
        assert!(
            results.iter().any(|item| {
                item.template.key == PanelKey::new("mail.account_setup", "gmail")
                    && item.existing.is_some()
            }),
            "open non-catalog panels should appear in fuzzy launcher search results"
        );
    }
}
