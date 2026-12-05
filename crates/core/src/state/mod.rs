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
mod calendar_ops;
mod custom_panel_ops;
mod files_ops;
mod fuzzy;
mod history_ops;
mod launcher;
mod listview_ops;
mod mail_ops;
mod mru;
mod navigation;
mod notes_ops;
mod relocate;
mod rss_ops;
mod sync_ops;
mod terminal_ops;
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
    /// Non-destructive solo maximize mode: when `Some(pid)`, that panel occupies 100% of the
    /// stage (hiding sibling/preview panels and sidebar) while preserving its original `max_width`,
    /// sidebar state, preview, and camera offset for lossless restoration on exit.
    pub fullscreen_panel: Option<PanelId>,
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
    pub(super) next_terminal_session_id: u64,
    /// Last-known live CWD of recently closed terminals (`session_id -> cwd`), used when
    /// reopening a closed terminal from Navigational History (`Cmd+[` / `Cmd+Y`).
    pub(super) closed_terminal_cwds: HashMap<String, String>,
    /// Thread explicitly marked Unread by the user — suppresses immediate auto-read
    /// until the user navigates to a different thread.
    pub(super) manual_unread_thread: Option<String>,
    /// Logical-clock auto-read dwell & draft autosave debounce state (shared by Desktop & Android).
    pub(super) has_user_interacted: bool,
    pub(super) pending_auto_read: Option<(String, u64)>,
    pub(super) last_draft_edit_ms: Option<u64>,
    pub(super) logical_now_ms: u64,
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
    pub(super) pending_approval_calls: HashMap<String, bool>,
    /// Panel approval `call_id`s whose `GlobalAlert` banner was explicitly dismissed (`×`) by the
    /// user so subsequent focus/overview transitions do not re-pop the dismissed banner.
    pub(super) dismissed_panel_approval_alerts: HashSet<String>,
    /// Last watched directory set emitted via `Effect::FilesWatchDirs` to avoid duplicate watches.
    pub(super) last_watched_file_dirs: Vec<String>,
    /// Tracks originating panel (`(message_id, attachment_id) -> origin PanelId`) for async
    /// Mail attachment downloads so late `AttachmentReady` events never hijack unrelated focus.
    pub(super) pending_attachment_panels: HashMap<(String, String), PanelId>,
    /// True on Galaxy Fold 8 mobile clients where panels render in fixed `4u` slots (Cover 4u / Inner 2×4u).
    pub mobile_compact_slots: bool,
    /// RSS article explicitly marked Unread by the user (`U`) — suppresses immediate auto-read until navigation.
    pub(super) manual_unread_rss_article: Option<String>,
    /// Logical-clock 650ms smart preview dwell for unread RSS articles.
    pub(super) pending_rss_auto_read: Option<(String, u64)>,
    /// `(alert_id, deadline_ms)` pairs for 10-second RSS Unsubscribe / OPML Import Undo alerts.
    pub(super) rss_undo_deadlines: Vec<(u64, u64)>,
    /// Most recent logical clock timestamp observed by `note_user_interaction` / `tick_auto_read`.
    pub(super) last_clock_ms: u64,
    /// Pending `Y` (`rss.article.toggle_media`) request for host media coordinator (macOS / Android).
    pub(super) pending_media_toggle_panel: Option<PanelId>,
    /// True only when booted via [`ShellState::fresh_start`] (no saved layout on disk) so the
    /// first live `MailHydration` opens the first live inbox thread (or `mail.accounts`) as Preview
    /// if the user has not already altered the workspace.
    pub(crate) needs_initial_mail_preview: bool,
    /// True when booted via [`ShellState::from_workspace_snapshot`] so startup hydrations (e.g.
    /// RSS persisted filter) preserve restored per-panel state rather than overwriting it.
    pub(crate) restored_from_snapshot: bool,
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
            fullscreen_panel: None,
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
            next_terminal_session_id: 1,
            closed_terminal_cwds: HashMap::new(),
            manual_unread_thread: None,
            has_user_interacted: false,
            pending_auto_read: None,
            last_draft_edit_ms: None,
            logical_now_ms: 0,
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
            dismissed_panel_approval_alerts: HashSet::new(),
            last_watched_file_dirs: Vec::new(),
            pending_attachment_panels: HashMap::new(),
            mobile_compact_slots: false,
            manual_unread_rss_article: None,
            pending_rss_auto_read: None,
            rss_undo_deadlines: Vec::new(),
            last_clock_ms: 0,
            pending_media_toggle_panel: None,
            needs_initial_mail_preview: false,
            restored_from_snapshot: false,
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
        let p_sync = s.spawn_panel(PanelKey::new("system.sync", "overview"));
        let h_sync = Hierarchy::new(s.alloc_hierarchy_id(), p_sync);

        let mut l_system = Locus::new(s.alloc_locus_id(), h_system);
        l_system.push_sidebar_hierarchy(h_agent_settings, true);
        l_system.push_sidebar_hierarchy(h_sync, false);

        s.loci = vec![l_mail, l_data, l_system];
        s.active_locus = 0;
        s.locus_mru = s.loci.iter().map(|l| l.id).collect();

        s.record_current_nav(NavEventKind::Boot);
        s
    }

    /// Clean blank `ShellState` constructor used internally by [`ShellState::fresh_start`] and
    /// [`ShellState::from_workspace_snapshot`].
    pub(crate) fn new_blank_for_restore(
        terminal_supported: bool,
        mobile_compact_slots: bool,
    ) -> Self {
        let mut store = DemoStore::empty_for_live();
        store.terminal_supported = terminal_supported;
        Self {
            store,
            panels: HashMap::new(),
            loci: Vec::new(),
            active_locus: 0,
            locus_mru: Vec::new(),
            locus_switcher: None,
            history: NavHistory::new(),
            overview_open: false,
            fullscreen_panel: None,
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
            next_terminal_session_id: 1,
            closed_terminal_cwds: HashMap::new(),
            manual_unread_thread: None,
            has_user_interacted: false,
            pending_auto_read: None,
            last_draft_edit_ms: None,
            logical_now_ms: 0,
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
            dismissed_panel_approval_alerts: HashSet::new(),
            last_watched_file_dirs: Vec::new(),
            pending_attachment_panels: HashMap::new(),
            mobile_compact_slots,
            manual_unread_rss_article: None,
            pending_rss_auto_read: None,
            rss_undo_deadlines: Vec::new(),
            last_clock_ms: 0,
            pending_media_toggle_panel: None,
            needs_initial_mail_preview: false,
            restored_from_snapshot: false,
        }
    }

    /// Clean minimal workspace for a brand-new production launch when no saved workspace layout
    /// exists yet: a single Locus containing `mail.inbox` (`primary`), which automatically opens
    /// the first live Inbox thread (or `mail.accounts` when no accounts are connected) as Preview
    /// once `MailEngine` finishes its initial hydration.
    pub fn fresh_start(terminal_supported: bool, mobile_compact_slots: bool) -> Self {
        let mut s = Self::new_blank_for_restore(terminal_supported, mobile_compact_slots);
        let p_inbox = s.spawn_panel(PanelKey::new("mail.inbox", "primary"));
        let h_inbox = Hierarchy::new(s.alloc_hierarchy_id(), p_inbox);
        let l_mail = Locus::new(s.alloc_locus_id(), h_inbox);
        let lid = l_mail.id;
        s.loci = vec![l_mail];
        s.active_locus = 0;
        s.locus_mru = vec![lid];
        s.needs_initial_mail_preview = true;
        s.record_current_nav(NavEventKind::Boot);
        s
    }

    pub(crate) fn alloc_panel_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id += 1;
        id
    }

    pub(crate) fn alloc_hierarchy_id(&mut self) -> HierarchyId {
        let id = HierarchyId(self.next_hierarchy_id);
        self.next_hierarchy_id += 1;
        id
    }

    pub(crate) fn alloc_locus_id(&mut self) -> LocusId {
        let id = LocusId(self.next_locus_id);
        self.next_locus_id += 1;
        id
    }

    pub fn spawn_panel(&mut self, mut key: PanelKey) -> PanelId {
        let id = self.alloc_panel_id();
        if key.kind == "terminal.session" {
            let (parsed_id, cwd) = crate::apps::terminal::parse_terminal_arg(&key.arg);
            let already_mounted = parsed_id != "new"
                && self.panels.values().any(|p| {
                    matches!(
                        &p.state,
                        crate::apps::PanelState::Terminal { session_id, .. }
                            if session_id == &parsed_id
                    )
                });
            if parsed_id == "new" || already_mounted {
                let session_id = loop {
                    let seq = self.next_terminal_session_id;
                    self.next_terminal_session_id =
                        self.next_terminal_session_id.wrapping_add(1).max(1);
                    let candidate = format!("term-{seq}");
                    let in_use = self.panels.values().any(|p| {
                        matches!(
                            &p.state,
                            crate::apps::PanelState::Terminal { session_id, .. }
                                if session_id == &candidate
                        )
                    });
                    if !in_use {
                        break candidate;
                    }
                };
                key.arg = match cwd {
                    Some(dir) => format!(
                        "{session_id}|{}",
                        crate::apps::terminal::percent_encode_cwd(&dir)
                    ),
                    None => session_id,
                };
            }
        }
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
        let (rss_load_article, rss_query_filter) = if self.store.rss_live_mode {
            match &inst.state {
                crate::apps::PanelState::RssArticle { article_id, .. } => {
                    (Some(article_id.clone()), None)
                }
                crate::apps::PanelState::RssArticles { list, .. } => {
                    (None, Some(list.filter_text.clone()))
                }
                _ => (None, None),
            }
        } else {
            (None, None)
        };
        self.panels.insert(id, inst);
        self.sync_new_note_editor_from_peer(id);
        if let Some(draft_id) = draft_to_restore {
            self.effects
                .push(Effect::MailEnsureDraftAttachments { draft_id });
        }
        if let Some(article_id) = rss_load_article {
            self.effects
                .push_ephemeral(Effect::RssLoadArticle { article_id });
        }
        if let Some(filter) = rss_query_filter {
            self.effects.push_ephemeral(Effect::RssQueryArticles {
                filter,
                persist_filter: false,
            });
        }
        id
    }

    /// Pops any pending `rss.article.toggle_media` (`Y`) panel target for the host media coordinator.
    pub fn take_pending_media_toggle(&mut self) -> Option<PanelId> {
        self.pending_media_toggle_panel.take()
    }

    pub fn is_restored_from_snapshot(&self) -> bool {
        self.restored_from_snapshot
    }

    pub fn is_fresh_start_pending_preview(&self) -> bool {
        self.needs_initial_mail_preview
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
        if let Some(alert) = self.global_alerts.iter().find(|a| a.id == alert_id)
            && let GlobalAlertAction::FocusPanelOrOpen { call_id, .. } = &alert.action
        {
            self.dismissed_panel_approval_alerts.insert(call_id.clone());
        }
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
            GlobalAlertAction::RestoreTrashedNotes { note_ids } => {
                self.restore_trashed_notes_from_alert(note_ids);
            }
            GlobalAlertAction::UndoRssUnsubscribe { feed_ids } => {
                self.rss_undo_deadlines.retain(|&(id, _)| id != alert_id);
                self.effects.push(Effect::RssSetFeedsSubscribed {
                    feed_ids,
                    subscribed: true,
                });
            }
            GlobalAlertAction::UndoRssOpmlImport { feed_ids } => {
                self.rss_undo_deadlines.retain(|&(id, _)| id != alert_id);
                self.effects.push(Effect::RssSetFeedsSubscribed {
                    feed_ids,
                    subscribed: false,
                });
            }
            GlobalAlertAction::CancelFilesRun { run_id } => {
                self.effects.push(Effect::FilesCancelRun { run_id });
            }
            GlobalAlertAction::FocusPanelOrOpen {
                panel_id, target, ..
            } => {
                self.overlay = OverlayMode::None;
                self.inspected_context = None;
                self.overview_open = false;
                self.fullscreen_panel = None;
                let pid = PanelId(panel_id);
                if self.panels.contains_key(&pid) {
                    self.focus_panel(pid);
                } else {
                    self.launch_into_sidebar(PanelKey::new(target.kind, target.arg), true);
                }
                self.reconcile_panel_approval_alerts();
            }
        }
    }

    /// Opens (or focuses) the dedicated `Effects` system panel, optionally opening
    /// a specific `EffectDetail` child inside it.
    pub fn open_effects_panel(&mut self, focus_effect_id: Option<u64>, in_sidebar: bool) {
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
        self.overview_open = false;
        self.fullscreen_panel = None;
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

    /// Centralized active-Locus setter that pauses any active Files media playback
    /// whenever the user transitions to a different Locus.
    pub(super) fn set_active_locus(&mut self, idx: usize) {
        let clamped = idx.min(self.loci.len().saturating_sub(1));
        if clamped != self.active_locus {
            self.pause_all_files_media(None);
            self.active_locus = clamped;
            self.reconcile_panel_approval_alerts();
        }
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

    /// Returns the active fullscreen panel ID if Fullscreen mode is active and that panel is
    /// still the currently focused panel of the active Locus.
    pub fn active_fullscreen_panel(&self) -> Option<PanelId> {
        let pid = self.fullscreen_panel?;
        if self.focused_panel_id() == Some(pid) && self.panels.contains_key(&pid) {
            Some(pid)
        } else {
            None
        }
    }

    pub fn is_fullscreen(&self) -> bool {
        self.active_fullscreen_panel().is_some()
    }

    /// Reconciles hydration/image requests for all visible panels in the active Locus
    /// whenever visibility changes (e.g., exiting Fullscreen via any path, closing Overview, or
    /// promoting/focusing a previously hidden Mail preview).
    pub fn reconcile_visible_panels_hydration(&mut self) {
        if self.overview_open {
            return;
        }
        let visible: Vec<PanelId> = if let Some(fs_pid) = self.active_fullscreen_panel() {
            vec![fs_pid]
        } else {
            let locus = self.current_locus();
            let mut ids: Vec<PanelId> = locus.main.panels.clone();
            if locus.sidebar_open
                && let Some(sb_pid) = locus
                    .active_sidebar_hierarchy()
                    .and_then(|h| h.focused_panel())
                && !ids.contains(&sb_pid)
            {
                ids.push(sb_pid);
            }
            ids
        };
        for pid in visible {
            match self.panels.get(&pid).map(|p| &p.state) {
                Some(crate::apps::PanelState::MailThread { thread_id, .. }) => {
                    let tid = thread_id.clone();
                    self.request_thread_load_if_needed(&tid);
                    self.ensure_thread_images_requested(&tid);
                }
                Some(crate::apps::PanelState::SqlRowInspector { .. }) => {
                    self.request_sql_row_detail_for_panel(pid);
                }
                Some(crate::apps::PanelState::NotesEditor {
                    note_id,
                    loaded: false,
                    ..
                }) => {
                    let nid = note_id.clone();
                    self.request_note_load_if_needed(&nid);
                }
                _ => {}
            }
        }
        self.sync_files_panels();
    }

    /// Toggles non-destructive Fullscreen mode on the currently focused panel.
    /// Returns `true` if Fullscreen is now active, `false` if exited.
    pub fn toggle_fullscreen(&mut self) -> bool {
        if self.active_fullscreen_panel().is_some() {
            self.fullscreen_panel = None;
            self.reconcile_visible_panels_hydration();
            return false;
        }
        self.fullscreen_panel = None;
        if let Some(pid) = self.focused_panel_id()
            && self.panels.contains_key(&pid)
        {
            self.overview_open = false;
            self.overlay = OverlayMode::None;
            self.inspected_context = None;
            self.fullscreen_panel = Some(pid);
            self.pause_hidden_files_media();
            return true;
        }
        false
    }

    /// Explicitly enters Fullscreen on `Some(pid)` (focusing it first) or exits on `None`.
    pub fn set_fullscreen(&mut self, panel_id: Option<PanelId>) {
        match panel_id {
            None => {
                self.exit_fullscreen();
            }
            Some(pid) => {
                if self.locate_panel(pid).is_some() && self.panels.contains_key(&pid) {
                    if self.focused_panel_id() != Some(pid) {
                        self.focus_panel(pid);
                    }
                    self.overview_open = false;
                    self.overlay = OverlayMode::None;
                    self.inspected_context = None;
                    self.fullscreen_panel = Some(pid);
                    self.pause_hidden_files_media();
                }
            }
        }
    }

    /// Exits Fullscreen mode if active, restoring the original layout without mutating `max_width`,
    /// sidebar state, preview, or camera position. Returns `true` if Fullscreen was active.
    pub fn exit_fullscreen(&mut self) -> bool {
        let was_active = self.fullscreen_panel.take().is_some();
        if was_active {
            self.reconcile_visible_panels_hydration();
        }
        was_active
    }

    /// Preview panel only exists in the Main Stage (hidden in Sidebar and Fullscreen mode).
    pub fn preview_panel_id(&self) -> Option<PanelId> {
        if self.is_focus_in_sidebar() || self.is_fullscreen() {
            None
        } else {
            self.main_hierarchy().preview_panel()
        }
    }

    /// Closes any active overlay and clears any pill-specific Context Inspector override.
    pub fn close_overlay(&mut self) {
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
        self.reconcile_panel_approval_alerts();
    }

    /// Toggles the focused panel's Context Inspector (`⇧⌘I`), clearing any previous pill override.
    pub fn toggle_focused_context_inspector(&mut self) {
        if self.overlay == OverlayMode::ContextInspector && self.inspected_context.is_none() {
            self.overlay = OverlayMode::None;
        } else {
            self.inspected_context = None;
            self.overlay = OverlayMode::ContextInspector;
        }
        self.reconcile_panel_approval_alerts();
    }

    /// Effective render width (in 12-unit stage space) for `panel_id`, accounting for Fullscreen
    /// mode (`12u` desktop / `8u` Fold Inner), Galaxy Fold fixed `4u` slots, the right `1/3` (`4u`)
    /// Sidebar, and compressed focused+preview pairs.
    pub fn effective_panel_width_units(&self, panel_id: PanelId) -> u8 {
        if self.active_fullscreen_panel() == Some(panel_id) {
            return if self.mobile_compact_slots { 8 } else { 12 };
        }
        if self.mobile_compact_slots {
            return 4;
        }
        let declared = self
            .panels
            .get(&panel_id)
            .map(|p| p.max_width.units())
            .unwrap_or(6);
        let Some((l_idx, side, p_idx)) = self.locate_panel(panel_id) else {
            return declared;
        };
        if side.is_some() {
            return declared.min(4);
        }
        let locus = &self.loci[l_idx];
        let mut eff = if locus.sidebar_open {
            // Right 1/3 sidebar leaves 2/3 stage width, scaling each panel by ~2/3.
            ((declared as u16 * 2).div_ceil(3) as u8).max(4)
        } else {
            declared
        };
        // If this panel is part of an overflowing focused+preview pair (>12u total), reflect its share.
        if let Some(prev_idx) = locus.main.preview_index()
            && (p_idx == locus.main.focused_index || p_idx == prev_idx)
        {
            let focus_w = locus
                .main
                .panels
                .get(locus.main.focused_index)
                .and_then(|id| self.panels.get(id))
                .map(|p| p.max_width.units())
                .unwrap_or(6) as u16;
            let prev_w = locus
                .main
                .panels
                .get(prev_idx)
                .and_then(|id| self.panels.get(id))
                .map(|p| p.max_width.units())
                .unwrap_or(6) as u16;
            let pair_sum = focus_w + prev_w;
            if pair_sum > 12 {
                let scaled = ((eff as u16 * 12) / pair_sum) as u8;
                eff = scaled.clamp(4, eff);
            }
        }
        eff
    }

    pub fn panel_view(&self, id: PanelId) -> Option<PanelView> {
        let eff_w = self.effective_panel_width_units(id);
        self.panels.get(&id).map(|p| {
            let mut view = p.render_view_with_width(&self.store, &self.effects, &self.history, eff_w);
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
            k if k.starts_with("notes.") => "Notes".into(),
            k if k.starts_with("rss.") => "RSS".into(),
            k if k.starts_with("files.") => "Files".into(),
            k if k.starts_with("sql.") => "Data".into(),
            k if k.starts_with("agent.") => "Agents".into(),
            k if k.starts_with("system.") => "System".into(),
            k if k.starts_with("terminal.") => "Terminal".into(),
            k if k.starts_with("custom.") => self
                .panel_view(id)
                .map(|v| v.kind_label)
                .unwrap_or_else(|| "Custom".into()),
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

    /// Replaces `store.sql_tables` with live metadata, DB sizes, & default page 0 from unified
    /// `superapp.db`, preserving every open SQL panel's active page/sort/filter query cleanly.
    pub fn apply_sql_explorer_snapshot(&mut self, snapshot: crate::apps::SqlExplorerSnapshot) {
        if snapshot.tables.is_empty() {
            return;
        }
        self.store.sql_live_mode = true;
        self.store.sql_db_total_bytes = snapshot.db_total_bytes;
        self.store.sql_db_freelist_bytes = snapshot.db_freelist_bytes;
        self.store.sql_dbstat_available = snapshot.dbstat_available;
        self.store.sql_tables = snapshot.tables;

        // Drop per-panel page caches for missing tables, and drop row details for CLOSED inspectors
        // so reopening a row after DB changes always fetches fresh data while open inspectors stay
        // rendered smoothly until their forced refresh lands!
        let live_names: HashSet<String> = self
            .store
            .sql_tables
            .iter()
            .map(|t| t.name.clone())
            .collect();
        self.store
            .sql_panel_pages
            .retain(|_, p| live_names.contains(&p.table_name));
        let open_row_keys: HashSet<(String, String)> = self
            .panels
            .values()
            .filter_map(|p| match &p.state {
                crate::apps::PanelState::SqlRowInspector {
                    table_name,
                    locator: Some(loc),
                    ..
                } if live_names.contains(table_name) => {
                    Some((table_name.clone(), loc.encode_key()))
                }
                _ => None,
            })
            .collect();
        self.store
            .sql_row_details
            .retain(|k, _| open_row_keys.contains(k));
        self.store
            .sql_row_desired
            .retain(|k, _| open_row_keys.contains(k));

        let fallback_table = self
            .store
            .sql_tables
            .iter()
            .find(|t| t.name == "threads")
            .or_else(|| self.store.sql_tables.iter().find(|t| !t.is_internal))
            .or_else(|| self.store.sql_tables.first())
            .map(|t| {
                (
                    t.name.clone(),
                    t.columns.clone(),
                    t.order_by.clone(),
                    t.order_desc,
                    t.row_locators.first().cloned(),
                )
            });

        struct PendingPageRefresh {
            pid: u64,
            table_name: String,
            offset: usize,
            limit: usize,
            order_by: Option<String>,
            order_desc: bool,
            filter_text: String,
        }
        let mut pages_to_refresh: Vec<PendingPageRefresh> = Vec::new();
        let mut default_panels_to_reset: Vec<(u64, String, usize, Option<String>, bool)> =
            Vec::new();
        let mut rows_to_hydrate: Vec<(String, crate::apps::SqlRowLocator)> = Vec::new();

        for (&pid, panel) in &mut self.panels {
            match &mut panel.state {
                crate::apps::PanelState::SqlQueryView {
                    table_name,
                    list,
                    show_schema,
                    schema_user_toggled,
                    col_offset,
                    page_offset,
                    order_by,
                    order_desc,
                    ..
                } => {
                    if let Some(tbl) = self
                        .store
                        .sql_tables
                        .iter()
                        .find(|t| t.name == *table_name)
                    {
                        list.columns = tbl.columns.clone();
                        *col_offset = (*col_offset).min(tbl.columns.len().saturating_sub(1));
                        // Auto-open Schema Docs ONLY when the table genuinely loaded with 0 rows
                        // (never mask a default-page timeout/error as an empty table!).
                        if !*schema_user_toggled
                            && tbl.load_error.is_none()
                            && tbl.row_count == 0
                            && tbl.rows.is_empty()
                        {
                            *show_schema = true;
                        }
                        if order_by.is_none() {
                            *order_by = tbl.order_by.clone();
                            *order_desc = tbl.order_desc;
                        }
                        // Preserve active user filter/page/sort by re-issuing that exact query;
                        // for panels currently at default page 0, drop any stale cached page so
                        // they immediately render the fresh snapshot rows!
                        let filter_trimmed = list.filter_text.trim().to_string();
                        let non_default_query = !filter_trimmed.is_empty()
                            || *page_offset > 0
                            || *order_by != tbl.order_by
                            || *order_desc != tbl.order_desc;
                        if non_default_query {
                            pages_to_refresh.push(PendingPageRefresh {
                                pid: pid.0,
                                table_name: table_name.clone(),
                                offset: *page_offset,
                                limit: tbl.page_size.max(100),
                                order_by: order_by.clone(),
                                order_desc: *order_desc,
                                filter_text: filter_trimmed,
                            });
                        } else {
                            default_panels_to_reset.push((
                                pid.0,
                                table_name.clone(),
                                tbl.page_size.max(100),
                                tbl.order_by.clone(),
                                tbl.order_desc,
                            ));
                        }
                    } else if *table_name == "mail_threads"
                        && let Some((ref name, ref cols, ref ob, od, _)) = fallback_table
                    {
                        *table_name = name.clone();
                        list.columns = cols.clone();
                        *col_offset = 0;
                        *page_offset = 0;
                        *order_by = ob.clone();
                        *order_desc = od;
                        panel.key = PanelKey::new("sql.query", name.clone());
                    }
                }
                crate::apps::PanelState::SqlRowInspector {
                    table_name,
                    locator,
                    legacy_row_index,
                    ..
                } => {
                    if *table_name == "mail_threads"
                        && !self.store.sql_tables.iter().any(|t| t.name == *table_name)
                        && let Some((ref name, _, _, _, ref first_loc)) = fallback_table
                    {
                        *table_name = name.clone();
                        *locator = first_loc.clone();
                        *legacy_row_index = if first_loc.is_none() { Some(0) } else { None };
                        panel.key = if let Some(loc) = first_loc {
                            PanelKey::new("sql.row", loc.panel_arg(name))
                        } else {
                            PanelKey::new("sql.row", format!("{name}:0"))
                        };
                    }
                    if let Some(loc) = locator.clone() {
                        rows_to_hydrate.push((table_name.clone(), loc));
                    } else if let Some(idx) = *legacy_row_index
                        && let Some(tbl) = self.store.sql_tables.iter().find(|t| t.name == *table_name)
                        && idx < tbl.rows.len()
                    {
                        let loc = tbl.default_row_locator(idx);
                        *locator = Some(loc.clone());
                        *legacy_row_index = None;
                        rows_to_hydrate.push((table_name.clone(), loc));
                    }
                }
                _ => {}
            }
        }

        for (pid, tname, limit, ob, od) in default_panels_to_reset {
            self.store.sql_panel_pages.remove(&pid);
            let req_id = self.store.next_sql_request_id();
            self.store.sql_panel_desired.insert(
                pid,
                crate::apps::SqlDesiredQuery {
                    request_id: req_id,
                    satisfied_locally: true,
                    table_name: tname,
                    offset: 0,
                    limit,
                    order_by: ob,
                    order_desc: od,
                    filter_text: String::new(),
                },
            );
        }
        for req in pages_to_refresh {
            let req_id = self.store.next_sql_request_id();
            self.store.sql_panel_desired.insert(
                req.pid,
                crate::apps::SqlDesiredQuery {
                    request_id: req_id,
                    satisfied_locally: false,
                    table_name: req.table_name.clone(),
                    offset: req.offset,
                    limit: req.limit,
                    order_by: req.order_by.clone(),
                    order_desc: req.order_desc,
                    filter_text: req.filter_text.clone(),
                },
            );
            self.effects.push_ephemeral(Effect::SqlLoadTablePage {
                panel_id: Some(req.pid),
                request_id: req_id,
                table_name: req.table_name,
                offset: req.offset,
                limit: req.limit,
                order_by: req.order_by,
                order_desc: req.order_desc,
                filter_text: req.filter_text,
            });
        }
        for (tbl, loc) in rows_to_hydrate {
            self.request_sql_row_detail_force(&tbl, &loc);
        }
    }

    /// Applies an asynchronously fetched page/sort/search result strictly to its owning panel,
    /// rejecting stale/superseded responses and never clobbering sibling panels or open inspectors.
    pub fn apply_sql_table_page(&mut self, page: crate::apps::SqlTablePageData) {
        if !self.store.sql_tables.iter().any(|t| t.name == page.table_name) {
            return;
        }
        let Some(pid_raw) = page.panel_id else {
            return;
        };
        let pid = PanelId(pid_raw);
        if !self.panels.contains_key(&pid) {
            return;
        }
        // Reject stale responses whose request_id no longer matches the panel's desired query!
        if let Some(desired) = self.store.sql_panel_desired.get(&pid_raw)
            && (desired.request_id != page.request_id || desired.table_name != page.table_name)
        {
            return;
        }

        // Update total row count metadata on the table if the query succeeded cleanly.
        if page.error.is_none()
            && let Some(tbl) = self
                .store
                .sql_tables
                .iter_mut()
                .find(|t| t.name == page.table_name)
        {
            tbl.row_count = page.total_row_count;
        }

        if let Some(panel) = self.panels.get_mut(&pid)
            && let crate::apps::PanelState::SqlQueryView {
                table_name,
                page_offset,
                order_by,
                order_desc,
                ..
            } = &mut panel.state
            && *table_name == page.table_name
        {
            *page_offset = page.row_offset;
            *order_by = page.order_by.clone();
            *order_desc = page.order_desc;
        }

        self.store.sql_panel_pages.insert(pid_raw, page);
    }

    /// Caches a freshly hydrated unclipped single-row record for `sql.row` inspection, rejecting
    /// stale out-of-order responses and late completions from inspectors invalidated by a snapshot.
    pub fn apply_sql_row_detail(&mut self, detail: crate::apps::SqlRowDetail) {
        let map_key = (detail.table_name.clone(), detail.row_key.clone());
        if detail.request_id > 0
            && self.store.sql_row_desired.get(&map_key).copied() != Some(detail.request_id)
        {
            return;
        }
        if self.store.sql_row_details.len() >= 64 {
            // Preserve records actively referenced by open `SqlRowInspector` panels during eviction!
            let active_keys: HashSet<(String, String)> = self
                .panels
                .values()
                .filter_map(|p| match &p.state {
                    crate::apps::PanelState::SqlRowInspector {
                        table_name,
                        locator: Some(loc),
                        ..
                    } => Some((table_name.clone(), loc.encode_key())),
                    _ => None,
                })
                .collect();
            self.store
                .sql_row_details
                .retain(|k, _| active_keys.contains(k));
        }
        self.store.sql_row_details.insert(map_key, detail);
    }

    /// Emits an ephemeral `Effect::SqlLoadRowDetail` when a live `sql.row` record isn't cached
    /// cleanly (retries previously errored details on explicit re-focus/re-open).
    pub fn request_sql_row_detail_if_needed(
        &mut self,
        table_name: &str,
        locator: &crate::apps::SqlRowLocator,
    ) {
        if !self.store.sql_live_mode {
            return;
        }
        let row_key = locator.encode_key();
        if let Some(existing) = self
            .store
            .sql_row_details
            .get(&(table_name.to_string(), row_key))
            && existing.error.is_none()
        {
            return;
        }
        self.request_sql_row_detail_force(table_name, locator);
    }

    fn request_sql_row_detail_force(
        &mut self,
        table_name: &str,
        locator: &crate::apps::SqlRowLocator,
    ) {
        if !self.store.sql_live_mode {
            return;
        }
        if !self.store.sql_tables.iter().any(|t| t.name == table_name) {
            return;
        }
        let row_key = locator.encode_key();
        let req_id = self.store.next_sql_request_id();
        self.store
            .sql_row_desired
            .insert((table_name.to_string(), row_key.clone()), req_id);
        self.effects.push_ephemeral(Effect::SqlLoadRowDetail {
            table_name: table_name.to_string(),
            row_key,
            request_id: req_id,
            locator: locator.clone(),
        });
    }

    /// Resolves the stable `SqlRowLocator` for an open `SqlRowInspector` panel and requests hydration.
    pub(super) fn request_sql_row_detail_for_panel(&mut self, panel_id: PanelId) {
        if !self.store.sql_live_mode {
            return;
        }
        let resolved = match self.panels.get(&panel_id).map(|p| &p.state) {
            Some(crate::apps::PanelState::SqlRowInspector {
                table_name,
                locator: Some(loc),
                ..
            }) => Some((table_name.clone(), loc.clone())),
            Some(crate::apps::PanelState::SqlRowInspector {
                table_name,
                locator: None,
                legacy_row_index: Some(idx),
                ..
            }) => self
                .store
                .sql_tables
                .iter()
                .find(|t| t.name == *table_name)
                .filter(|t| *idx < t.rows.len())
                .map(|t| (table_name.clone(), t.default_row_locator(*idx))),
            _ => None,
        };
        if let Some((tname, loc)) = resolved {
            self.request_sql_row_detail_if_needed(&tname, &loc);
        }
    }

    /// Emits an ephemeral per-panel `Effect::SqlLoadTablePage` whenever the user changes or clears
    /// the filter on ANY live SQL table (including small wide tables like `drafts` whose text cells
    /// are preview-clipped at 200 chars), always bumping `request_id` to reject stale in-flight hits.
    pub fn request_sql_live_filter_if_needed(&mut self, panel_id: PanelId) {
        if !self.store.sql_live_mode {
            return;
        }
        let (tname, filter_trimmed, ob, od) = match self.panels.get(&panel_id) {
            Some(panel) => match &panel.state {
                crate::apps::PanelState::SqlQueryView {
                    table_name,
                    list,
                    order_by,
                    order_desc,
                    ..
                } => (
                    table_name.clone(),
                    list.filter_text.trim().to_string(),
                    order_by.clone(),
                    *order_desc,
                ),
                _ => return,
            },
            None => return,
        };

        let Some(tbl) = self.store.sql_tables.iter().find(|t| t.name == tname) else {
            return;
        };
        let page_size = tbl.page_size.max(100);
        let effective_ob = ob.or_else(|| tbl.order_by.clone());
        let matches_default_sort =
            effective_ob == tbl.order_by && od == tbl.order_desc;

        // Avoid redundant query if the desired state already matches this exact filter/sort/offset 0.
        if let Some(prev_desired) = self.store.sql_panel_desired.get(&panel_id.0)
            && prev_desired.table_name == tname
            && prev_desired.filter_text == filter_trimmed
            && prev_desired.offset == 0
            && prev_desired.order_by == effective_ob
            && prev_desired.order_desc == od
        {
            return;
        }

        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let crate::apps::PanelState::SqlQueryView { page_offset, .. } = &mut panel.state
        {
            *page_offset = 0;
        }

        // Always bump `request_id` so ANY older in-flight response (including one pending before
        // clearing back to `""`!) is deterministically rejected on arrival!
        let req_id = self.store.next_sql_request_id();
        if filter_trimmed.is_empty() && matches_default_sort {
            // Instant local restore to default unfiltered page 0 in `store.sql_tables`!
            // `satisfied_locally: true` keeps `Loading…` off while `request_id` still blocks stale responses.
            self.store.sql_panel_pages.remove(&panel_id.0);
            self.store.sql_panel_desired.insert(
                panel_id.0,
                crate::apps::SqlDesiredQuery {
                    request_id: req_id,
                    satisfied_locally: true,
                    table_name: tname,
                    offset: 0,
                    limit: page_size,
                    order_by: effective_ob,
                    order_desc: od,
                    filter_text: String::new(),
                },
            );
            return;
        }

        self.store.sql_panel_desired.insert(
            panel_id.0,
            crate::apps::SqlDesiredQuery {
                request_id: req_id,
                satisfied_locally: false,
                table_name: tname.clone(),
                offset: 0,
                limit: page_size,
                order_by: effective_ob.clone(),
                order_desc: od,
                filter_text: filter_trimmed.clone(),
            },
        );
        self.effects.push_ephemeral(Effect::SqlLoadTablePage {
            panel_id: Some(panel_id.0),
            request_id: req_id,
            table_name: tname,
            offset: 0,
            limit: page_size,
            order_by: effective_ob,
            order_desc: od,
            filter_text: filter_trimmed,
        });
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
        assert_eq!(top_title(&mut state, "account").as_deref(), Some("Accounts"));
        assert_eq!(top_title(&mut state, "gmail").as_deref(), Some("Accounts"));
        assert_eq!(top_title(&mut state, "calendar").as_deref(), Some("Calendar"));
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
            Some("Accounts")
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
        assert_eq!(top_title(&mut state, "gamil").as_deref(), Some("Accounts"));
        assert_eq!(top_title(&mut state, "zzzzqqqq"), None);

        // Prototype panels must be completely absent from Launcher results.
        assert!(
            !state
                .launcher_results()
                .iter()
                .any(|item| matches!(
                    item.template.key.kind.as_str(),
                    "contacts.list" | "contacts.card" | "notes.index" | "notes.doc" | "tasks.roadmap" | "tasks.milestone"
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

    #[test]
    fn fullscreen_preserves_original_geometry_and_exits_on_child_open_option_a() {
        let mut state = ShellState::demo();
        let inbox = state.focused_panel_id().unwrap();
        let orig_width = state.panels.get(&inbox).unwrap().max_width;
        assert!(state.preview_panel_id().is_some());
        state.set_sidebar_open(true);
        assert!(state.current_locus().sidebar_open);

        // Enter fullscreen: panel occupies 12u (desktop), preview hidden, original max_width untouched.
        assert!(state.toggle_fullscreen());
        assert_eq!(state.active_fullscreen_panel(), Some(inbox));
        assert_eq!(state.effective_panel_width_units(inbox), 12);
        assert_eq!(state.preview_panel_id(), None);
        assert!(!state.footer_snapshot().has_preview);
        assert_eq!(state.panels.get(&inbox).unwrap().max_width, orig_width);

        // width.widen / width.narrow are ignored while fullscreen so original width is never mutated.
        state.run_panel_action(inbox, "width.widen");
        assert_eq!(state.panels.get(&inbox).unwrap().max_width, orig_width);

        // Mobile Fold Inner expands to 8u while fullscreen, then returns to 4u on exit.
        state.mobile_compact_slots = true;
        assert_eq!(state.effective_panel_width_units(inbox), 8);
        state.mobile_compact_slots = false;

        // Moving cursor in ListView updates hidden preview (`as_preview = true`) WITHOUT exiting fullscreen!
        state.move_focused_selection(1, false);
        assert_eq!(state.active_fullscreen_panel(), Some(inbox));

        // Exiting fullscreen restores exact max_width, sidebar state, and synced preview.
        assert!(state.exit_fullscreen());
        assert!(!state.is_fullscreen());
        assert_eq!(state.panels.get(&inbox).unwrap().max_width, orig_width);
        assert!(state.current_locus().sidebar_open);
        assert!(state.preview_panel_id().is_some());

        // Option A: opening a child panel (`Enter` / non-preview open_child_from) exits fullscreen!
        assert!(state.toggle_fullscreen());
        assert_eq!(state.active_fullscreen_panel(), Some(inbox));
        state.trigger_primary_open();
        assert!(!state.is_fullscreen());
        assert_ne!(state.focused_panel_id(), Some(inbox));
        assert_eq!(state.panels.get(&inbox).unwrap().max_width, orig_width);

        // Switching locus, opening overview, toggling sidebar, or closing panel all exit fullscreen.
        let child = state.focused_panel_id().unwrap();
        assert!(state.toggle_fullscreen());
        state.toggle_overview();
        assert!(!state.is_fullscreen());
        state.toggle_overview();

        assert!(state.toggle_fullscreen());
        state.switch_locus_index(1);
        assert!(!state.is_fullscreen());

        state.switch_locus_index(0);
        assert_eq!(state.focused_panel_id(), Some(child));
        assert!(state.toggle_fullscreen());
        state.close_panel(child);
        assert!(!state.is_fullscreen());
    }

    #[test]
    fn fullscreen_mail_list_never_marks_hidden_preview_unread_threads_read() {
        let mut state = ShellState::demo();
        state.store.mail_live_mode = true;
        state.store.mail.threads = vec![
            crate::mail_model::MailThreadRecord {
                id: "t-1".into(),
                account_id: "a1".into(),
                account_label: "Work".into(),
                remote_thread_id: "rt-1".into(),
                folder: crate::mail_model::MailFolder::Inbox,
                subject: "First Unread".into(),
                from_name: "Alice".into(),
                from_email: "alice@example.com".into(),
                snippet: "Snippet 1".into(),
                time_label: "10:00".into(),
                last_message_at: 200,
                unread: true,
                starred: false,
                has_draft: false,
                has_attachments: false,
                message_count: 1,
                messages_loaded: true,
                messages: vec![],
            },
            crate::mail_model::MailThreadRecord {
                id: "t-2".into(),
                account_id: "a1".into(),
                account_label: "Work".into(),
                remote_thread_id: "rt-2".into(),
                folder: crate::mail_model::MailFolder::Inbox,
                subject: "Second Unread".into(),
                from_name: "Bob".into(),
                from_email: "bob@example.com".into(),
                snippet: "Snippet 2".into(),
                time_label: "09:00".into(),
                last_message_at: 100,
                unread: true,
                starred: false,
                has_draft: false,
                has_attachments: false,
                message_count: 1,
                messages_loaded: true,
                messages: vec![],
            },
        ];

        let inbox = state.focused_panel_id().unwrap();
        assert!(state.toggle_fullscreen());
        state.effects.drain_pending();

        // Moving cursor down while fullscreen must NOT mark hidden preview t-2 read or emit MailSetFlags.
        state.move_focused_selection(1, false);
        assert!(state.is_fullscreen());
        assert!(
            state.store.mail.threads.iter().find(|t| t.id == "t-2").unwrap().unread,
            "hidden preview thread must remain unread when moving cursor in Fullscreen"
        );
        assert!(
            !state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailSetFlags { .. })),
            "must emit zero MailSetFlags effects while fullscreen"
        );

        // Plain preview click (`open_focused = false`) while fullscreen must also NOT mark t-1 read.
        state.click_listview_row(inbox, "t-1", false, false, false);
        assert!(state.is_fullscreen());
        assert!(
            state.store.mail.threads.iter().find(|t| t.id == "t-1").unwrap().unread,
            "plain preview click in Fullscreen must not mark hidden thread read"
        );
        assert!(
            !state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailSetFlags { .. }))
        );

        // Explicitly opening (`open_focused = true`) exits Fullscreen and marks the opened thread read!
        state.click_listview_row(inbox, "t-1", false, false, true);
        assert!(!state.is_fullscreen());
        assert!(
            !state.store.mail.threads.iter().find(|t| t.id == "t-1").unwrap().unread,
            "explicitly opening thread must exit Fullscreen and mark it read"
        );

        // Deferred load for `messages_loaded == false`: suppressed during fullscreen + background
        // hydration, then immediately requested as soon as Fullscreen exits!
        state.focus_panel(inbox);
        state.store.mail.threads.iter_mut().find(|t| t.id == "t-2").unwrap().messages_loaded = false;
        assert!(state.toggle_fullscreen());
        state.effects.drain_pending();
        state.move_focused_selection(1, false);
        assert!(
            !state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailLoadThread { .. })),
            "hidden preview in Fullscreen must defer MailLoadThread"
        );
        // Background hydration while fullscreen must also skip hidden preview threads.
        state.ensure_visible_mail_threads_images_requested();
        assert!(
            !state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailLoadThread { .. })),
            "hydration while fullscreen must not load hidden preview thread"
        );
        // Exiting Fullscreen reconciles the now-visible preview and emits MailLoadThread("t-2")!
        assert!(state.exit_fullscreen());
        assert!(
            state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailLoadThread { thread_id } if thread_id == "t-2")),
            "exiting Fullscreen must immediately load the restored visible preview thread"
        );

        // Right-arrow (`focus_right`) promotion out of Fullscreen also loads the promoted focused thread!
        state.pending_thread_loads.clear();
        state.focus_panel(inbox);
        state.store.mail.threads.iter_mut().find(|t| t.id == "t-2").unwrap().messages_loaded = false;
        assert!(state.toggle_fullscreen());
        state.effects.drain_pending();
        state.focus_right();
        assert!(!state.is_fullscreen());
        assert!(
            state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailLoadThread { thread_id } if thread_id == "t-2")),
            "focus_right promoting a deferred thread out of Fullscreen must request MailLoadThread"
        );

        // Overview round-trip (`toggle_overview` open -> close) also reconciles the restored preview!
        state.pending_thread_loads.clear();
        state.focus_panel(inbox);
        state.store.mail.threads.iter_mut().find(|t| t.id == "t-2").unwrap().messages_loaded = false;
        assert!(state.toggle_fullscreen());
        state.effects.drain_pending();
        state.toggle_overview(); // enters overview (clears fullscreen)
        state.effects.drain_pending();
        state.toggle_overview(); // exits overview (restores preview)
        assert!(
            state
                .effects
                .drain_pending()
                .iter()
                .any(|e| matches!(e, Effect::MailLoadThread { thread_id } if thread_id == "t-2")),
            "Overview round-trip after Fullscreen must reconcile the restored visible preview thread"
        );
    }

    #[test]
    fn late_closed_inspector_row_detail_is_rejected_after_snapshot_invalidation() {
        let mut state = ShellState::demo();
        state.store.sql_live_mode = true;
        let loc = crate::apps::SqlRowLocator::RowId(1);
        let row_key = loc.encode_key();

        // Open an inspector, capture its dispatched request_id, then close it and refresh snapshot.
        let pid = state.launch_into_new_locus_id(PanelKey::new(
            "sql.row",
            loc.panel_arg("mail_threads"),
        ));
        let req_id = state
            .store
            .sql_row_desired
            .get(&("mail_threads".to_string(), row_key.clone()))
            .copied()
            .expect("expected tracked sql_row_desired request_id");
        state.close_panel(pid);
        state.apply_sql_explorer_snapshot(crate::apps::SqlExplorerSnapshot {
            tables: state.store.sql_tables.clone(),
            db_total_bytes: None,
            db_freelist_bytes: None,
            dbstat_available: false,
        });
        assert!(
            !state
                .store
                .sql_row_desired
                .contains_key(&("mail_threads".to_string(), row_key.clone()))
        );

        // Late completion for the closed/invalidated request must be dropped, NOT repopulate cache.
        state.apply_sql_row_detail(crate::apps::SqlRowDetail {
            table_name: "mail_threads".into(),
            row_key: row_key.clone(),
            request_id: req_id,
            locator: Some(loc),
            fields: vec![],
            provenance_sql: None,
            error: None,
        });
        assert!(
            !state
                .store
                .sql_row_details
                .contains_key(&("mail_threads".to_string(), row_key)),
            "late response for closed invalidated inspector must not repopulate cache"
        );
    }

    #[test]
    fn move_focused_panel_to_sidebar_preserves_panel_and_filter_focus() {
        // 1. Focused child panel in non-empty Main (`[SqlTables, SqlQuery, SqlRow]` with `SqlQuery` focused)
        let mut state = ShellState::demo();
        state.switch_locus_index(1);
        let tables_pid = state.current_locus().main.panels[0];
        let query_pid = state.focused_panel_id().unwrap();
        assert_ne!(query_pid, tables_pid);
        assert!(state.focus_list_filter(query_pid));
        assert!(state.is_focused_filter_active());

        assert!(state.move_panel_to_current_sidebar(query_pid));
        assert_eq!(state.current_locus().main.panels, vec![tables_pid]);
        assert!(state.current_locus().sidebar_open);
        assert!(state.is_focus_in_sidebar());
        assert_eq!(state.focused_panel_id(), Some(query_pid));
        assert!(state.is_focused_filter_active());
        assert!(state.panels[&query_pid].is_filter_focused());
        assert_eq!(
            state
                .sidebar_view_info()
                .map(|sb| (sb.active_panel, sb.is_focused)),
            Some((query_pid, true))
        );
        assert_global_invariants(&state);

        // 2. Re-sending the already-focused sidebar root (no-op) also preserves panel & filter focus
        assert!(state.move_panel_to_current_sidebar(query_pid));
        assert!(state.is_focus_in_sidebar());
        assert_eq!(state.focused_panel_id(), Some(query_pid));
        assert!(state.is_focused_filter_active());

        // 3. Focused root panel alone in Main keeps panel & filter focus when moved to Sidebar
        let mut state2 = ShellState::demo();
        let inbox_pid = state2.focused_panel_id().unwrap();
        assert!(state2.focus_list_filter(inbox_pid));
        assert!(state2.move_panel_to_current_sidebar(inbox_pid));
        assert!(state2.current_locus().main.is_empty());
        assert!(state2.is_focus_in_sidebar());
        assert_eq!(state2.focused_panel_id(), Some(inbox_pid));
        assert!(state2.is_focused_filter_active());
        assert_global_invariants(&state2);

        // 4. Moving an unfocused panel from another Locus into current Sidebar does NOT steal focus
        let mut state3 = ShellState::demo();
        let l1_inbox = state3.focused_panel_id().unwrap();
        let l2_query = state3.loci[1].main.panels[1];
        state3.launcher_move_existing_to_sidebar(l2_query);
        assert!(!state3.is_focus_in_sidebar());
        assert_eq!(state3.focused_panel_id(), Some(l1_inbox));
        assert!(state3.current_locus().sidebar_open);
        assert_global_invariants(&state3);

        // 5. Moving an unfocused panel into an ALREADY-FOCUSED Sidebar does NOT steal Sidebar focus
        //    or blur the focused Sidebar panel's filter (Launcher / agent tool / Overview DnD).
        let mut state4 = ShellState::demo();
        state4.switch_locus_index(1);
        let l2_tables = state4.current_locus().main.panels[0];
        let l2_query_pid = state4.focused_panel_id().unwrap();
        assert!(state4.focus_list_filter(l2_query_pid));
        assert!(state4.move_panel_to_current_sidebar(l2_query_pid));
        assert!(state4.is_focus_in_sidebar());
        assert_eq!(state4.focused_panel_id(), Some(l2_query_pid));
        assert!(state4.is_focused_filter_active());

        // Move unfocused Main panel into the same Sidebar -> must park without stealing focus
        assert!(state4.move_panel_to_current_sidebar(l2_tables));
        assert!(state4.is_focus_in_sidebar());
        assert_eq!(state4.focused_panel_id(), Some(l2_query_pid));
        assert!(state4.is_focused_filter_active());

        // Identity no-op on an inactive Sidebar root while another Sidebar panel is focused
        assert!(state4.move_panel_to_current_sidebar(l2_tables));
        assert_eq!(state4.focused_panel_id(), Some(l2_query_pid));
        assert!(state4.is_focused_filter_active());

        // Identity no-op on an existing Sidebar root while Main is focused must NOT steal Main focus
        let mut state5 = ShellState::demo();
        let main_inbox = state5.focused_panel_id().unwrap();
        let existing_sb_root = state5.loci[0].sidebar[0].root().unwrap();
        state5.launcher_move_existing_to_sidebar(existing_sb_root);
        assert!(!state5.is_focus_in_sidebar());
        assert_eq!(state5.focused_panel_id(), Some(main_inbox));
        assert!(state5.current_locus().sidebar_open);
        assert_global_invariants(&state5);

        // 6. Cross-locus relocation of the focused panel into another Locus's Sidebar keeps focus on it
        let mut state6 = ShellState::demo();
        let l1_id = state6.loci[0].id;
        state6.switch_locus_index(1);
        let focused_q = state6.focused_panel_id().unwrap();
        assert!(state6.focus_list_filter(focused_q));
        assert!(state6.relocate_panel(focused_q, DropDestination::LocusSidebar(l1_id)));
        assert_eq!(state6.current_locus().id, l1_id);
        assert!(state6.is_focus_in_sidebar());
        assert_eq!(state6.focused_panel_id(), Some(focused_q));
        assert!(state6.is_focused_filter_active());
        assert_global_invariants(&state6);

        // 7. Fullscreen Inbox + unloaded hidden mail-thread preview -> moving preview to Sidebar
        //    exits Fullscreen, keeps focus on Inbox, and reconciles hydration (emits MailLoadThread).
        let mut state7 = ShellState::demo();
        state7.store.mail_live_mode = true;
        let mut t1 = crate::mail_model::MailThreadRecord {
            id: "thr-live-1".into(),
            account_id: "acc-1".into(),
            account_label: "Fastmail".into(),
            remote_thread_id: "rm-1".into(),
            folder: crate::mail_model::MailFolder::Inbox,
            subject: "Loaded Thread".into(),
            from_name: "Alice".into(),
            from_email: "alice@example.com".into(),
            snippet: "first".into(),
            last_message_at: 2_000,
            time_label: "10:00".into(),
            unread: false,
            starred: false,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: true,
            messages: vec![],
        };
        let mut t2 = t1.clone();
        t2.id = "thr-live-unloaded".into();
        t2.remote_thread_id = "rm-2".into();
        t2.subject = "Unloaded Hidden Preview".into();
        t2.last_message_at = 1_000;
        t2.messages_loaded = false;
        t1.messages_loaded = true;
        state7.store.mail.threads = vec![t1, t2];
        let inbox7 = state7.loci[0].main.panels[0];
        state7.focus_panel(inbox7);
        assert!(state7.toggle_fullscreen());
        state7.move_focused_selection(1, false);
        let preview_pid = state7.loci[0].main.panels[1];
        let _ = state7.effects.drain_pending();
        assert!(state7.move_panel_to_current_sidebar(preview_pid));
        assert!(!state7.is_fullscreen());
        assert_eq!(state7.focused_panel_id(), Some(inbox7));
        assert!(
            state7.effects.peek_pending().iter().any(|e| matches!(
                e,
                Effect::MailLoadThread { thread_id } if thread_id == "thr-live-unloaded"
            )),
            "moving hidden unloaded preview from Fullscreen to Sidebar must hydrate it via MailLoadThread"
        );
        assert_global_invariants(&state7);
    }
}
