//! Serializable local workspace layout & per-panel state snapshot/restore.
//!
//! Captures the full structured spatial workspace (`loci`, `main` & `sidebar` hierarchies,
//! focus/preview indices, `sidebar_open`, `active_sidebar`, `focus_region`, `camera_x`,
//! `active_locus`, `locus_mru`, `fullscreen_panel`, per-panel widths, domain UI state, and
//! host-captured scroll/cursor positions) into a deterministic versioned [`WorkspaceSnapshot`]
//! that both macOS GPUI and Android Fold 8 persist locally in `superapp.db`.
//!
//! Security & hygiene invariants:
//! - NEVER persists secrets, API keys, auth tokens, OAuth setup forms, or Sync secret handles.
//! - Skips ephemeral/transient panels (`MailAccountSetup`, `CalendarAvailability`,
//!   `EffectDetail`, `RssAddFeed`, `RssImport`, transient `CustomPanel`, file-picker
//!   `FilesDir`/`FilesCard`).
//! - Restores open `terminal.session` panels on desktop as fresh shells in their last known `cwd`
//!   (and drops them cleanly on Android where `terminal_supported == false`).
//! - Sanitizes corrupt/out-of-bounds/non-finite/duplicate snapshots defensively, falling back
//!   to [`ShellState::fresh_start`] if no valid panels survive.

use std::collections::{HashMap, HashSet};

use crate::agent_model::ContextPillRef;
use crate::apps::terminal::{parse_terminal_arg, percent_encode_cwd};
use crate::apps::{DraftRestoreState, PanelInstance, PanelState, SqlTableLayout, SqlTablesSort};
use crate::calendar_model::CalendarDraftRecord;
use crate::effects::EffectLog;
use crate::files_model::{FileCardAttachmentMeta, FileSort, ViewerFitMode};
use crate::hierarchy::Hierarchy;
use crate::history::NavEventKind;
use crate::listview::ListState;
use crate::locus::{FocusRegion, Locus, LocusId};
use crate::mail_model::{DraftLifecycle, MailDraftRecord};
use crate::notes_model::NoteViewMode;
use crate::panel::{LocalUndoStack, PanelId, PanelKey, PanelWidth};
use crate::state::ShellState;

pub const WORKSPACE_SNAPSHOT_VERSION: u32 = 1;

const MAX_SAVED_LOCI: usize = 64;
const MAX_SAVED_SIDEBAR_HIERARCHIES: usize = 32;
const MAX_SAVED_PANELS: usize = 256;

/// Complete serializable snapshot of a local device's workspace layout and panel states.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WorkspaceSnapshot {
    pub version: u32,
    pub loci: Vec<SavedLocus>,
    pub active_locus: usize,
    /// MRU ordering expressed as 0-based indices into `loci` (deduped).
    pub locus_mru_indices: Vec<usize>,
    /// Optional solo-maximized panel referenced by its saved `SavedPanel::id`.
    pub fullscreen_panel_id: Option<u64>,
    pub panels: Vec<SavedPanel>,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedLocus {
    pub main: SavedHierarchy,
    pub sidebar: Vec<SavedHierarchy>,
    pub active_sidebar: usize,
    pub sidebar_open: bool,
    pub focus_region: FocusRegion,
    pub camera_x: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedHierarchy {
    pub panel_ids: Vec<u64>,
    pub focused_index: usize,
    pub preview_active: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedPanel {
    pub id: u64,
    pub key: PanelKey,
    pub max_width: u8,
    pub state: SavedPanelState,
    pub scroll: SavedPanelScroll,
}

/// Platform-neutral per-panel scroll offsets (always non-negative logical px/dp).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedPanelScroll {
    /// Positive vertical scroll offset from top (`0.0` = top).
    pub body_y: f32,
    /// Positive horizontal scroll offset from left (`0.0` = left; zoomed images / PDFs).
    pub body_x: f32,
    /// Chat/transcript bottom-pin state (`agent.session`, `tg.chat`):
    /// - `Some(true)`: pinned to bottom (auto-scroll to bottom on hydrate).
    /// - `Some(false)`: scrolled up (restore exact `body_y` instead of bottom auto-scroll).
    pub at_bottom: Option<bool>,
    /// Per-`ListView` scroll positions (`(list_id, scroll)` sorted by `list_id`).
    pub lists: Vec<(String, SavedListScroll)>,
}

impl SavedPanelScroll {
    pub fn is_default(&self) -> bool {
        self.body_y <= 0.0
            && self.body_x <= 0.0
            && self.at_bottom.is_none()
            && self.lists.iter().all(|(_, ls)| ls.is_default())
    }

    pub fn sanitized(&self) -> Self {
        let mut lists: Vec<(String, SavedListScroll)> = self
            .lists
            .iter()
            .filter_map(|(k, v)| {
                let s = v.sanitized();
                (!s.is_default()).then_some((k.clone(), s))
            })
            .collect();
        lists.sort_by(|a, b| a.0.cmp(&b.0));
        lists.dedup_by(|a, b| a.0 == b.0);
        Self {
            body_y: sanitize_nonneg_f32(self.body_y),
            body_x: sanitize_nonneg_f32(self.body_x),
            at_bottom: self.at_bottom,
            lists,
        }
    }
}

/// Per-`ListView` scroll offset carrying both logical pixel offset (Desktop `UniformListScrollHandle`)
/// and `(first_item_index, first_item_offset)` (Android `LazyListState`).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedListScroll {
    pub offset_y: f32,
    pub first_item_index: usize,
    pub first_item_offset: f32,
}

impl SavedListScroll {
    pub fn is_default(&self) -> bool {
        self.offset_y <= 0.0 && self.first_item_index == 0 && self.first_item_offset <= 0.0
    }

    pub fn sanitized(&self) -> Self {
        Self {
            offset_y: sanitize_nonneg_f32(self.offset_y),
            first_item_index: self.first_item_index,
            first_item_offset: sanitize_nonneg_f32(self.first_item_offset),
        }
    }
}

/// Persisted `ListState` query, cursor, and directional advance state (never persists transient
/// `filter_focused` or multi-select `marks`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SavedListState {
    pub filter_text: String,
    pub cursor_key: Option<String>,
    pub cursor_index: usize,
    pub last_move_dir: i8,
}

impl SavedListState {
    pub fn from_list_state(ls: &ListState) -> Self {
        Self {
            filter_text: ls.filter_text.clone(),
            cursor_key: ls.cursor_key.clone(),
            cursor_index: ls.cursor_index,
            last_move_dir: if ls.last_move_dir < 0 { -1 } else { 1 },
        }
    }

    pub fn apply_to(&self, ls: &mut ListState) {
        ls.filter_text = self.filter_text.clone();
        ls.filter_focused = false;
        ls.autocomplete_selected = 0;
        ls.cursor_key = self.cursor_key.clone();
        ls.cursor_index = self.cursor_index;
        ls.last_move_dir = if self.last_move_dir < 0 { -1 } else { 1 };
        ls.retained_key = None;
        ls.clear_marks();
    }
}

/// Domain-specific per-panel UI state captured alongside `PanelKey` and `SavedPanelScroll`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SavedPanelState {
    /// Panels whose complete identity lives in `PanelKey` (or secret-bearing forms reset on boot).
    KeyOnly,
    List {
        list: SavedListState,
    },
    MailThread {
        expanded_msgs: Vec<(String, bool)>,
        expanded_quotes: Vec<String>,
    },
    MailDraft {
        draft_id: String,
        quote_expanded: bool,
    },
    CalendarGrid {
        anchor_date: String,
        explicit_days: Option<u8>,
        selected_event_id: Option<String>,
        filter_text: String,
        all_day_expanded: bool,
    },
    CalendarMonth {
        year: i32,
        month: u32,
        selected_date: String,
        selected_event_id: Option<String>,
        filter_text: String,
    },
    CalendarDraft {
        draft_id: String,
    },
    SqlTables {
        list: SavedListState,
        show_internal: bool,
        sort: SqlTablesSort,
    },
    SqlQueryView {
        list: SavedListState,
        show_schema: bool,
        schema_user_toggled: bool,
        layout: SqlTableLayout,
        col_offset: usize,
        page_offset: usize,
        order_by: Option<String>,
        order_desc: bool,
    },
    SqlRowInspector {
        show_empty: bool,
        show_docs: bool,
    },
    AgentConversation {
        draft_input: String,
        model: String,
        pills: Vec<ContextPillRef>,
        expanded_thinking: Vec<String>,
        expanded_calls: Vec<String>,
    },
    CustomPanel {
        list_states: Vec<(String, SavedListState)>,
        active_list_id: Option<String>,
    },
    NotesEditor {
        mode: NoteViewMode,
        cursor: Option<(usize, usize)>,
    },
    Terminal {
        cwd: Option<String>,
    },
    RssArticles {
        is_root_queue: bool,
        list: SavedListState,
    },
    FilesDir {
        list: SavedListState,
        sort: FileSort,
        show_hidden: bool,
        is_preview_child: bool,
    },
    FilesCard {
        attachment: Option<FileCardAttachmentMeta>,
        raw_markdown: bool,
        fit_mode: ViewerFitMode,
        current_page: usize,
        position_ms: u64,
    },
}

/// Host-layer runtime measurements supplied when exporting a [`WorkspaceSnapshot`].
#[derive(Clone, Debug, Default)]
pub struct HostWorkspaceCapture {
    /// Captured per-panel scroll state (body + lists + chat `at_bottom`).
    pub panel_scrolls: HashMap<PanelId, SavedPanelScroll>,
    /// Optional per-locus horizontal camera override (e.g., Android Fold Inner `ScrollState` in dp).
    pub locus_camera_x: HashMap<LocusId, f32>,
    /// Optional live terminal CWDs queried from `TerminalManager` (`PanelId -> cwd`).
    pub terminal_cwds: HashMap<PanelId, String>,
    /// Optional live editor cursor/selection (`PanelId -> (anchor_byte, head_byte)`).
    pub editor_cursors: HashMap<PanelId, (usize, usize)>,
}

/// Host-layer pending scroll & cursor targets returned alongside the restored [`ShellState`].
#[derive(Clone, Debug, Default)]
pub struct RestoredHostState {
    pub panel_scrolls: HashMap<PanelId, SavedPanelScroll>,
    pub editor_cursors: HashMap<PanelId, (usize, usize)>,
}

/// Flags telling [`ShellState::is_panel_content_ready`] which background engines are mounted on
/// the current host so deferred scroll restoration waits for async hydration (yet never stalls
/// when an engine is disabled in tests or failed to start).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveEnginesExpected {
    pub mail: bool,
    pub notes: bool,
    pub calendar: bool,
    pub rss: bool,
    pub agents: bool,
    pub custom_panels: bool,
    pub files: bool,
    pub sql: bool,
}

fn sanitize_nonneg_f32(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

fn sorted_string_set(set: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.iter().cloned().collect();
    v.sort();
    v
}

fn is_transient_or_secret_kind(kind: &str) -> bool {
    kind.is_empty()
        || matches!(
            kind,
            "mail.account_setup"
                | "accounts.setup"
                | "calendar.availability"
                | "system.effect_detail"
                | "rss.add_feed"
                | "rss.import"
        )
        || crate::custom_panel_model::is_transient_custom_panel_kind(kind)
}

fn capture_panel(
    panel: &PanelInstance,
    state: &ShellState,
    host: &HostWorkspaceCapture,
) -> Option<SavedPanel> {
    let mut key = panel.key.clone();
    let saved_state = match &panel.state {
        PanelState::MailInbox { list, .. } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::MailThread {
            expanded_msgs,
            expanded_quotes,
            ..
        } => {
            let mut msgs: Vec<(String, bool)> =
                expanded_msgs.iter().map(|(k, &v)| (k.clone(), v)).collect();
            msgs.sort_by(|a, b| a.0.cmp(&b.0));
            SavedPanelState::MailThread {
                expanded_msgs: msgs,
                expanded_quotes: sorted_string_set(expanded_quotes),
            }
        }
        PanelState::MailDraft {
            draft,
            sent,
            quote_expanded,
            restore_state,
            ..
        } => {
            if *sent
                || draft.lifecycle == DraftLifecycle::Sent
                || draft.id.is_empty()
                || *restore_state == DraftRestoreState::Missing
            {
                return None;
            }
            if state.store.mail_live_mode
                && *restore_state == DraftRestoreState::Ready
                && !state.store.mail.drafts.iter().any(|d| d.id == draft.id)
            {
                // Skip brand-new untouched compose tabs that were never persisted to SQLite so
                // they don't reopen as "Draft unavailable" on the next launch.
                return None;
            }
            key.arg = format!("draft:{}", draft.id);
            SavedPanelState::MailDraft {
                draft_id: draft.id.clone(),
                quote_expanded: *quote_expanded,
            }
        }
        PanelState::MailAccounts { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::AccountDetail { .. } => SavedPanelState::KeyOnly,
        PanelState::MailAccountSetup { .. } => return None,
        PanelState::CalendarGrid {
            anchor_date,
            explicit_days,
            selected_event_id,
            filter_text,
            all_day_expanded,
            ..
        } => SavedPanelState::CalendarGrid {
            anchor_date: anchor_date.clone(),
            explicit_days: *explicit_days,
            selected_event_id: selected_event_id.clone(),
            filter_text: filter_text.clone(),
            all_day_expanded: *all_day_expanded,
        },
        PanelState::CalendarAgenda { list, .. } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::CalendarMonth {
            year,
            month,
            selected_date,
            selected_event_id,
            filter_text,
            ..
        } => SavedPanelState::CalendarMonth {
            year: *year,
            month: *month,
            selected_date: selected_date.clone(),
            selected_event_id: selected_event_id.clone(),
            filter_text: filter_text.clone(),
        },
        PanelState::CalendarEvent { .. } => SavedPanelState::KeyOnly,
        PanelState::CalendarDraft {
            draft,
            restore_state,
            ..
        } => {
            if draft.id.is_empty() || *restore_state == DraftRestoreState::Missing {
                return None;
            }
            if state.store.calendar.live_mode
                && *restore_state == DraftRestoreState::Ready
                && !state.store.calendar.drafts.iter().any(|d| d.id == draft.id)
            {
                return None;
            }
            key.arg = format!("draft:{}", draft.id);
            SavedPanelState::CalendarDraft {
                draft_id: draft.id.clone(),
            }
        }
        PanelState::CalendarAvailability { .. } => return None,
        PanelState::CalendarSources { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::SqlTables {
            list,
            show_internal,
            sort,
        } => SavedPanelState::SqlTables {
            list: SavedListState::from_list_state(list),
            show_internal: *show_internal,
            sort: *sort,
        },
        PanelState::SqlQueryView {
            list,
            show_schema,
            schema_user_toggled,
            layout,
            col_offset,
            page_offset,
            order_by,
            order_desc,
            ..
        } => SavedPanelState::SqlQueryView {
            list: SavedListState::from_list_state(list),
            show_schema: *show_schema,
            schema_user_toggled: *schema_user_toggled,
            layout: *layout,
            col_offset: *col_offset,
            page_offset: *page_offset,
            order_by: order_by.clone(),
            order_desc: *order_desc,
        },
        PanelState::SqlRowInspector {
            show_empty,
            show_docs,
            ..
        } => SavedPanelState::SqlRowInspector {
            show_empty: *show_empty,
            show_docs: *show_docs,
        },
        PanelState::AgentSessions { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::AgentConversation {
            draft_input,
            model,
            pills,
            expanded_thinking,
            expanded_calls,
            ..
        } => SavedPanelState::AgentConversation {
            draft_input: draft_input.current().clone(),
            model: model.clone(),
            pills: pills.clone(),
            expanded_thinking: sorted_string_set(expanded_thinking),
            expanded_calls: sorted_string_set(expanded_calls),
        },
        // Never persist `api_key_input`!
        PanelState::AgentSettings { .. } => SavedPanelState::KeyOnly,
        PanelState::EffectsLog { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::EffectDetail { .. } => return None,
        PanelState::NavHistoryLog { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::CustomPanelList { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::CustomPanelDetail { .. } => SavedPanelState::KeyOnly,
        PanelState::CustomPanel {
            transient,
            list_states,
            active_list_id,
            ..
        } => {
            if *transient {
                return None;
            }
            let mut lists: Vec<(String, SavedListState)> = list_states
                .iter()
                .map(|(lid, ls)| (lid.clone(), SavedListState::from_list_state(ls)))
                .collect();
            lists.sort_by(|a, b| a.0.cmp(&b.0));
            SavedPanelState::CustomPanel {
                list_states: lists,
                active_list_id: active_list_id.clone(),
            }
        }
        // Never persist secret handles or confirmation prompts!
        PanelState::SystemSync { .. } => SavedPanelState::KeyOnly,
        PanelState::NotesList { list, .. } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::NotesEditor {
            mode,
            last_restored_cursor,
            ..
        } => SavedPanelState::NotesEditor {
            mode: *mode,
            cursor: host
                .editor_cursors
                .get(&panel.id)
                .copied()
                .or(*last_restored_cursor),
        },
        PanelState::Terminal {
            session_id, cwd, ..
        } => {
            if !state.store.terminal_supported {
                return None;
            }
            let live_cwd = host
                .terminal_cwds
                .get(&panel.id)
                .cloned()
                .or_else(|| {
                    state
                        .store
                        .terminals
                        .get(session_id)
                        .map(|m| m.cwd.clone())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| cwd.clone())
                .filter(|s| !s.is_empty());
            key.arg = match &live_cwd {
                Some(dir) => format!("new|{}", percent_encode_cwd(dir)),
                None => "new".into(),
            };
            SavedPanelState::Terminal { cwd: live_cwd }
        }
        PanelState::RssArticles {
            is_root_queue,
            list,
        } => SavedPanelState::RssArticles {
            is_root_queue: *is_root_queue,
            list: SavedListState::from_list_state(list),
        },
        PanelState::RssArticle { .. } => SavedPanelState::KeyOnly,
        PanelState::RssFeeds { list } => SavedPanelState::List {
            list: SavedListState::from_list_state(list),
        },
        PanelState::RssAddFeed { .. } | PanelState::RssImport { .. } => return None,
        PanelState::FilesDir {
            list,
            sort,
            show_hidden,
            pick_errand,
            is_preview_child,
            ..
        } => {
            if pick_errand.is_some() {
                return None;
            }
            SavedPanelState::FilesDir {
                list: SavedListState::from_list_state(list),
                sort: *sort,
                show_hidden: *show_hidden,
                is_preview_child: *is_preview_child,
            }
        }
        PanelState::FilesCard {
            attachment,
            raw_markdown,
            fit_mode,
            current_page,
            pick_errand,
            position_ms,
            ..
        } => {
            if pick_errand.is_some() {
                return None;
            }
            SavedPanelState::FilesCard {
                attachment: attachment.clone(),
                raw_markdown: *raw_markdown,
                fit_mode: *fit_mode,
                current_page: *current_page,
                position_ms: *position_ms,
            }
        }
    };

    let scroll = host
        .panel_scrolls
        .get(&panel.id)
        .map(SavedPanelScroll::sanitized)
        .unwrap_or_default();

    Some(SavedPanel {
        id: panel.id.0,
        key,
        max_width: panel.max_width.units(),
        state: saved_state,
        scroll,
    })
}

fn filter_hierarchy(
    h: &Hierarchy,
    kept_ids: &HashSet<u64>,
) -> Option<SavedHierarchy> {
    // Keep panels in chain order; remap `focused_index` to the surviving panel at or before it.
    let mut panel_ids = Vec::with_capacity(h.panels.len());
    let mut new_focused = 0usize;
    let mut focused_kept = false;
    let mut preview_kept = false;
    let orig_preview = h.preview_index();
    for (idx, pid) in h.panels.iter().enumerate() {
        if kept_ids.contains(&pid.0) {
            if idx == h.focused_index {
                new_focused = panel_ids.len();
                focused_kept = true;
            } else if !focused_kept && idx < h.focused_index {
                new_focused = panel_ids.len();
            }
            if orig_preview == Some(idx) {
                preview_kept = true;
            }
            panel_ids.push(pid.0);
        }
    }
    if panel_ids.is_empty() {
        return None;
    }
    let focused_index = new_focused.min(panel_ids.len() - 1);
    let preview_active =
        focused_kept && preview_kept && focused_index + 1 < panel_ids.len();
    Some(SavedHierarchy {
        panel_ids,
        focused_index,
        preview_active,
    })
}

impl ShellState {
    /// Exports a clean, sanitized, deterministic [`WorkspaceSnapshot`] of the current workspace
    /// suitable for local persistence in `superapp.db`.
    pub fn export_workspace_snapshot(&self, host: &HostWorkspaceCapture) -> WorkspaceSnapshot {
        let mut saved_panels: Vec<SavedPanel> = Vec::new();
        let mut kept_ids: HashSet<u64> = HashSet::new();

        // Collect in locus/hierarchy traversal order for deterministic JSON diffs.
        for locus in &self.loci {
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    if kept_ids.contains(&pid.0) || saved_panels.len() >= MAX_SAVED_PANELS {
                        continue;
                    }
                    if let Some(panel) = self.panels.get(&pid)
                        && let Some(sp) = capture_panel(panel, self, host)
                    {
                        kept_ids.insert(sp.id);
                        saved_panels.push(sp);
                    }
                }
            }
        }

        let mut loci = Vec::new();
        let mut old_locus_to_new_idx: HashMap<LocusId, usize> = HashMap::new();
        let mut active_locus = 0usize;

        for (l_idx, locus) in self.loci.iter().enumerate() {
            if loci.len() >= MAX_SAVED_LOCI {
                break;
            }
            let main = filter_hierarchy(&locus.main, &kept_ids).unwrap_or(SavedHierarchy {
                panel_ids: Vec::new(),
                focused_index: 0,
                preview_active: false,
            });
            let mut sidebar = Vec::new();
            let mut new_active_sb = 0usize;
            for (s_idx, sh) in locus.sidebar.iter().enumerate() {
                if sidebar.len() >= MAX_SAVED_SIDEBAR_HIERARCHIES {
                    break;
                }
                if let Some(filtered) = filter_hierarchy(sh, &kept_ids) {
                    if s_idx == locus.active_sidebar {
                        new_active_sb = sidebar.len();
                    }
                    sidebar.push(filtered);
                }
            }
            if main.panel_ids.is_empty() && sidebar.is_empty() {
                continue;
            }
            let new_idx = loci.len();
            if l_idx == self.active_locus {
                active_locus = new_idx;
            }
            old_locus_to_new_idx.insert(locus.id, new_idx);

            let (sidebar_open, focus_region) = if main.panel_ids.is_empty() {
                (true, FocusRegion::Sidebar)
            } else if sidebar.is_empty() {
                (false, FocusRegion::Main)
            } else {
                (
                    locus.sidebar_open,
                    if locus.sidebar_open {
                        locus.focus_region
                    } else {
                        FocusRegion::Main
                    },
                )
            };

            let camera_x = sanitize_nonneg_f32(
                host.locus_camera_x
                    .get(&locus.id)
                    .copied()
                    .unwrap_or(locus.camera_x),
            );
            let active_sidebar = if sidebar.is_empty() {
                0
            } else {
                new_active_sb.min(sidebar.len() - 1)
            };
            loci.push(SavedLocus {
                main,
                sidebar,
                active_sidebar,
                sidebar_open,
                focus_region,
                camera_x,
            });
        }

        // Prune any panels that weren't referenced by a surviving locus (e.g. if locus cap hit).
        let referenced: HashSet<u64> = loci
            .iter()
            .flat_map(|l| {
                l.main
                    .panel_ids
                    .iter()
                    .chain(l.sidebar.iter().flat_map(|s| s.panel_ids.iter()))
                    .copied()
            })
            .collect();
        saved_panels.retain(|p| referenced.contains(&p.id));

        let mut locus_mru_indices = Vec::with_capacity(loci.len());
        let mut seen_mru = HashSet::new();
        if active_locus < loci.len() && seen_mru.insert(active_locus) {
            locus_mru_indices.push(active_locus);
        }
        for lid in &self.locus_mru {
            if let Some(&idx) = old_locus_to_new_idx.get(lid)
                && seen_mru.insert(idx)
            {
                locus_mru_indices.push(idx);
            }
        }
        for idx in 0..loci.len() {
            if seen_mru.insert(idx) {
                locus_mru_indices.push(idx);
            }
        }

        let fullscreen_panel_id = self
            .active_fullscreen_panel()
            .map(|pid| pid.0)
            .filter(|id| referenced.contains(id));

        let clamped_active = active_locus.min(loci.len().saturating_sub(1));
        WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            loci,
            active_locus: clamped_active,
            locus_mru_indices,
            fullscreen_panel_id,
            panels: saved_panels,
        }
    }

    /// Reconstructs a live [`ShellState`] from a persisted [`WorkspaceSnapshot`] alongside the
    /// host-layer pending scroll & editor cursor targets.
    ///
    /// Falls back cleanly to [`ShellState::fresh_start`] if the snapshot version is unsupported
    /// or no valid panels survive sanitization.
    pub fn from_workspace_snapshot(
        snapshot: WorkspaceSnapshot,
        terminal_supported: bool,
        mobile_compact_slots: bool,
    ) -> (Self, RestoredHostState) {
        if snapshot.version != WORKSPACE_SNAPSHOT_VERSION || snapshot.loci.is_empty() {
            return (
                Self::fresh_start(terminal_supported, mobile_compact_slots),
                RestoredHostState::default(),
            );
        }

        let mut s = Self::new_blank_for_restore(terminal_supported, mobile_compact_slots);
        let mut host_out = RestoredHostState::default();

        let saved_by_id: HashMap<u64, &SavedPanel> =
            snapshot.panels.iter().map(|p| (p.id, p)).collect();
        let mut old_to_new_pid: HashMap<u64, PanelId> = HashMap::new();
        let mut used_saved_ids: HashSet<u64> = HashSet::new();

        // Helper closure to restore one hierarchy cleanly without duplicating any saved panel ID.
        let mut build_hierarchy = |state: &mut ShellState,
                                   sh: &SavedHierarchy|
         -> Option<Hierarchy> {
            let mut panel_ids = Vec::new();
            let mut new_focused = 0usize;
            let mut focused_kept = false;
            let mut preview_kept = false;
            let orig_preview = (sh.preview_active && sh.focused_index + 1 < sh.panel_ids.len())
                .then_some(sh.focused_index + 1);

            for (idx, &old_id) in sh.panel_ids.iter().enumerate() {
                if state.panels.len() >= MAX_SAVED_PANELS {
                    break;
                }
                if !used_saved_ids.insert(old_id) {
                    continue;
                }
                let Some(sp) = saved_by_id.get(&old_id).copied() else {
                    continue;
                };
                if is_transient_or_secret_kind(&sp.key.kind) {
                    continue;
                }
                if sp.key.kind == "terminal.session" && !terminal_supported {
                    continue;
                }

                let mut key = sp.key.clone();
                if key.kind == "terminal.session" {
                    let cwd = match &sp.state {
                        SavedPanelState::Terminal { cwd } => cwd.clone(),
                        _ => parse_terminal_arg(&key.arg).1,
                    };
                    key.arg = match cwd.filter(|c| !c.is_empty()) {
                        Some(dir) => format!("new|{}", percent_encode_cwd(&dir)),
                        None => "new".into(),
                    };
                }

                let new_pid = state.spawn_panel(key);
                old_to_new_pid.insert(old_id, new_pid);

                if let Some(inst) = state.panels.get_mut(&new_pid) {
                    inst.max_width = PanelWidth::new(sp.max_width);
                    apply_saved_panel_state(
                        new_pid,
                        inst,
                        &sp.state,
                        &sp.scroll,
                        &mut host_out.editor_cursors,
                    );
                }

                let scroll = sp.scroll.sanitized();
                if !scroll.is_default() {
                    host_out.panel_scrolls.insert(new_pid, scroll);
                }

                if idx == sh.focused_index {
                    new_focused = panel_ids.len();
                    focused_kept = true;
                } else if !focused_kept && idx < sh.focused_index {
                    new_focused = panel_ids.len();
                }
                if orig_preview == Some(idx) {
                    preview_kept = true;
                }
                panel_ids.push(new_pid);
            }

            if panel_ids.is_empty() {
                return None;
            }
            let hid = state.alloc_hierarchy_id();
            let focused_index = new_focused.min(panel_ids.len() - 1);
            let preview_active =
                focused_kept && preview_kept && focused_index + 1 < panel_ids.len();
            Some(Hierarchy {
                id: hid,
                panels: panel_ids,
                focused_index,
                preview_active,
            })
        };

        let mut old_locus_idx_to_new: HashMap<usize, usize> = HashMap::new();
        let mut active_locus = 0usize;

        for (old_l_idx, sl) in snapshot.loci.iter().enumerate() {
            if s.loci.len() >= MAX_SAVED_LOCI {
                break;
            }
            let main_opt = build_hierarchy(&mut s, &sl.main);
            let mut sidebar = Vec::new();
            let mut new_active_sb = 0usize;
            for (old_s_idx, ssh) in sl.sidebar.iter().enumerate() {
                if sidebar.len() >= MAX_SAVED_SIDEBAR_HIERARCHIES {
                    break;
                }
                if let Some(h) = build_hierarchy(&mut s, ssh) {
                    if old_s_idx == sl.active_sidebar {
                        new_active_sb = sidebar.len();
                    }
                    sidebar.push(h);
                }
            }
            if main_opt.is_none() && sidebar.is_empty() {
                continue;
            }

            let main = main_opt.unwrap_or_else(|| Hierarchy {
                id: s.alloc_hierarchy_id(),
                panels: Vec::new(),
                focused_index: 0,
                preview_active: false,
            });
            let (sidebar_open, focus_region) = if main.is_empty() {
                (true, FocusRegion::Sidebar)
            } else if sidebar.is_empty() {
                (false, FocusRegion::Main)
            } else {
                (
                    sl.sidebar_open,
                    if sl.sidebar_open {
                        sl.focus_region
                    } else {
                        FocusRegion::Main
                    },
                )
            };

            let lid = s.alloc_locus_id();
            let active_sidebar = if sidebar.is_empty() {
                0
            } else {
                new_active_sb.min(sidebar.len() - 1)
            };
            let locus = Locus {
                id: lid,
                main,
                sidebar,
                active_sidebar,
                sidebar_open,
                focus_region,
                camera_x: sanitize_nonneg_f32(sl.camera_x),
            };
            let new_l_idx = s.loci.len();
            if old_l_idx == snapshot.active_locus {
                active_locus = new_l_idx;
            }
            old_locus_idx_to_new.insert(old_l_idx, new_l_idx);
            s.loci.push(locus);
        }

        if s.loci.is_empty() {
            return (
                Self::fresh_start(terminal_supported, mobile_compact_slots),
                RestoredHostState::default(),
            );
        }

        s.active_locus = active_locus.min(s.loci.len() - 1);

        // Rebuild MRU list with active locus first.
        let mut mru = Vec::with_capacity(s.loci.len());
        let mut seen = HashSet::new();
        let active_lid = s.loci[s.active_locus].id;
        seen.insert(active_lid);
        mru.push(active_lid);
        for &old_idx in &snapshot.locus_mru_indices {
            if let Some(&new_idx) = old_locus_idx_to_new.get(&old_idx) {
                let lid = s.loci[new_idx].id;
                if seen.insert(lid) {
                    mru.push(lid);
                }
            }
        }
        for locus in &s.loci {
            if seen.insert(locus.id) {
                mru.push(locus.id);
            }
        }
        s.locus_mru = mru;

        // Restore Fullscreen only if the panel still resides in the active locus.
        if let Some(old_fs) = snapshot.fullscreen_panel_id
            && let Some(&new_fs) = old_to_new_pid.get(&old_fs)
            && s.loci[s.active_locus].find_panel(new_fs).is_some()
        {
            s.fullscreen_panel = Some(new_fs);
        }

        s.restored_from_snapshot = true;
        s.needs_initial_mail_preview = false;
        // Clear any startup effects emitted by `spawn_panel` before engines attach (engines
        // explicitly sync open panels when they boot).
        s.effects = EffectLog::default();
        s.record_current_nav(NavEventKind::Boot);
        (s, host_out)
    }

    /// Returns `true` when `panel_id`'s domain content has finished initial async hydration so
    /// deferred scroll restoration can apply cleanly against real hydrated content height rather
    /// than a zero-height loading placeholder.
    pub fn is_panel_content_ready(
        &self,
        panel_id: PanelId,
        expected: &LiveEnginesExpected,
    ) -> bool {
        let Some(panel) = self.panels.get(&panel_id) else {
            return true;
        };
        match &panel.state {
            PanelState::MailInbox { .. }
            | PanelState::MailAccounts { .. }
            | PanelState::AccountDetail { .. } => !expected.mail || self.store.mail_live_mode,
            PanelState::MailThread { thread_id, .. } => {
                if !expected.mail {
                    return true;
                }
                if !self.store.mail_live_mode {
                    return false;
                }
                self.store
                    .mail
                    .threads
                    .iter()
                    .find(|t| t.id == *thread_id)
                    .is_none_or(|t| t.messages_loaded)
            }
            PanelState::MailDraft { restore_state, .. } => {
                !expected.mail
                    || (self.store.mail_live_mode && *restore_state != DraftRestoreState::Loading)
            }
            PanelState::CalendarDraft { restore_state, .. } => {
                !expected.calendar
                    || (self.store.calendar.live_mode
                        && *restore_state != DraftRestoreState::Loading)
            }
            PanelState::CalendarGrid { .. }
            | PanelState::CalendarAgenda { .. }
            | PanelState::CalendarMonth { .. }
            | PanelState::CalendarEvent { .. }
            | PanelState::CalendarSources { .. } => {
                !expected.calendar || self.store.calendar.live_mode
            }
            PanelState::NotesList { .. } => {
                if !expected.notes {
                    return true;
                }
                if !self.store.notes_live_mode || !self.store.notes_hydrated {
                    return false;
                }
                match self.store.notes_search_desired.get(&panel_id.0) {
                    Some((scope, q, _)) => self
                        .store
                        .notes_search_results
                        .get(&panel_id.0)
                        .is_some_and(|(rs, rq, _)| rs == scope && rq == q),
                    None => true,
                }
            }
            PanelState::NotesEditor { loaded, .. } => {
                !expected.notes || (self.store.notes_live_mode && *loaded)
            }
            PanelState::AgentSessions { .. } => !expected.agents || self.store.agents_live_mode,
            PanelState::AgentConversation { session_id, .. } => {
                if !expected.agents {
                    return true;
                }
                if !self.store.agents_live_mode {
                    return false;
                }
                match crate::apps::agents::parse_chat_id(session_id) {
                    None => true,
                    Some(cid) => {
                        !self.store.agents.chats.iter().any(|c| c.id == cid)
                            || self
                                .store
                                .agents
                                .chat_details
                                .iter()
                                .any(|d| d.summary.id == cid)
                    }
                }
            }
            PanelState::RssArticles { .. } | PanelState::RssFeeds { .. } => {
                !expected.rss || (self.store.rss_live_mode && self.store.rss.db_rev > 0)
            }
            PanelState::RssArticle {
                article_id,
                unavailable,
            } => {
                !expected.rss
                    || (self.store.rss_live_mode
                        && (*unavailable || self.store.rss_article_cache.contains_key(article_id)))
            }
            PanelState::FilesDir { dir_path, .. } => {
                !expected.files
                    || (self.store.files.live_mode
                        && self
                            .store
                            .files
                            .dirs
                            .get(dir_path)
                            .is_some_and(|d| !d.loading))
            }
            PanelState::FilesCard { path, .. } => {
                !expected.files
                    || (self.store.files.live_mode && self.store.files.cards.contains_key(path))
            }
            PanelState::SqlTables { .. } => !expected.sql || self.store.sql_live_mode,
            PanelState::SqlQueryView { .. } => {
                if !expected.sql {
                    return true;
                }
                if !self.store.sql_live_mode {
                    return false;
                }
                self.store
                    .sql_panel_desired
                    .get(&panel_id.0)
                    .is_none_or(|d| d.satisfied_locally)
                    || self.store.sql_panel_pages.contains_key(&panel_id.0)
            }
            PanelState::SqlRowInspector {
                table_name,
                locator,
                ..
            } => {
                if !expected.sql {
                    return true;
                }
                if !self.store.sql_live_mode {
                    return false;
                }
                locator.as_ref().is_none_or(|loc| {
                    self.store
                        .sql_row_details
                        .contains_key(&(table_name.clone(), loc.encode_key()))
                })
            }
            PanelState::CustomPanel { .. } => {
                !expected.custom_panels || self.store.custom_snapshots.contains_key(&panel_id.0)
            }
            _ => true,
        }
    }
}

fn apply_saved_panel_state(
    new_pid: PanelId,
    inst: &mut PanelInstance,
    saved: &SavedPanelState,
    scroll: &SavedPanelScroll,
    editor_cursors: &mut HashMap<PanelId, (usize, usize)>,
) {
    match (&mut inst.state, saved) {
        (PanelState::MailInbox { list, .. }, SavedPanelState::List { list: sl })
        | (PanelState::MailAccounts { list }, SavedPanelState::List { list: sl })
        | (PanelState::CalendarAgenda { list, .. }, SavedPanelState::List { list: sl })
        | (PanelState::CalendarSources { list }, SavedPanelState::List { list: sl })
        | (PanelState::AgentSessions { list }, SavedPanelState::List { list: sl })
        | (PanelState::EffectsLog { list }, SavedPanelState::List { list: sl })
        | (PanelState::NavHistoryLog { list }, SavedPanelState::List { list: sl })
        | (PanelState::CustomPanelList { list }, SavedPanelState::List { list: sl })
        | (PanelState::NotesList { list, .. }, SavedPanelState::List { list: sl })
        | (PanelState::RssFeeds { list }, SavedPanelState::List { list: sl }) => {
            sl.apply_to(list);
        }
        (
            PanelState::MailThread {
                expanded_msgs,
                expanded_quotes,
                ..
            },
            SavedPanelState::MailThread {
                expanded_msgs: em,
                expanded_quotes: eq,
            },
        ) => {
            expanded_msgs.clear();
            for (k, v) in em {
                expanded_msgs.insert(k.clone(), *v);
            }
            *expanded_quotes = eq.iter().cloned().collect();
        }
        (
            PanelState::MailDraft {
                draft,
                body,
                quote_expanded,
                dirty,
                sent,
                undo_requested,
                restore_state,
            },
            SavedPanelState::MailDraft {
                draft_id,
                quote_expanded: qe,
            },
        ) => {
            // Wipe any demo stub fields produced by `spawn_panel` on a blank pre-hydration store
            // and lock editing/autosave until live `MailHydration` loads the canonical DB draft.
            let id = if draft_id.is_empty() {
                draft.id.clone()
            } else {
                draft_id.clone()
            };
            **draft = MailDraftRecord {
                id: id.clone(),
                lifecycle: DraftLifecycle::Editing,
                ..MailDraftRecord::default()
            };
            *body = LocalUndoStack::new(String::new());
            if !id.is_empty() {
                inst.key.arg = format!("draft:{id}");
            }
            *quote_expanded = *qe;
            *dirty = false;
            *sent = false;
            *undo_requested = false;
            *restore_state = DraftRestoreState::Loading;
        }
        (
            PanelState::CalendarGrid {
                anchor_date,
                explicit_days,
                selected_event_id,
                filter_text,
                filter_focused,
                all_day_expanded,
            },
            SavedPanelState::CalendarGrid {
                anchor_date: ad,
                explicit_days: ed,
                selected_event_id: seid,
                filter_text: ft,
                all_day_expanded: ade,
            },
        ) => {
            if crate::calendar_model::CivilDate::parse(ad).is_some() {
                *anchor_date = ad.clone();
            }
            *explicit_days = ed.map(|d| d.clamp(1, 7));
            *selected_event_id = seid.clone();
            *filter_text = ft.clone();
            *filter_focused = false;
            *all_day_expanded = *ade;
        }
        (
            PanelState::CalendarMonth {
                year,
                month,
                selected_date,
                selected_event_id,
                filter_text,
                filter_focused,
            },
            SavedPanelState::CalendarMonth {
                year: y,
                month: m,
                selected_date: sd,
                selected_event_id: seid,
                filter_text: ft,
            },
        ) => {
            if (1970..=2100).contains(y) && (1..=12).contains(m) {
                *year = *y;
                *month = *m;
            }
            if crate::calendar_model::CivilDate::parse(sd).is_some() {
                *selected_date = sd.clone();
            }
            *selected_event_id = seid.clone();
            *filter_text = ft.clone();
            *filter_focused = false;
        }
        (
            PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                validation_error,
                restore_state,
            },
            SavedPanelState::CalendarDraft { draft_id },
        ) => {
            // Wipe any demo/default fields and lock editing/saving until live `CalendarHydration`
            // loads the authoritative draft row (or transitions to `Missing`).
            let id = if draft_id.is_empty() {
                draft.id.clone()
            } else {
                draft_id.clone()
            };
            **draft = CalendarDraftRecord::blank_placeholder(id.clone());
            *notes = LocalUndoStack::new(String::new());
            if !id.is_empty() {
                inst.key.arg = format!("draft:{id}");
            }
            *dirty = false;
            *validation_error = None;
            *restore_state = DraftRestoreState::Loading;
        }
        (
            PanelState::SqlTables {
                list,
                show_internal,
                sort,
            },
            SavedPanelState::SqlTables {
                list: sl,
                show_internal: si,
                sort: s,
            },
        ) => {
            sl.apply_to(list);
            *show_internal = *si;
            *sort = *s;
        }
        (
            PanelState::SqlQueryView {
                list,
                show_schema,
                schema_user_toggled,
                layout,
                col_offset,
                page_offset,
                order_by,
                order_desc,
                ..
            },
            SavedPanelState::SqlQueryView {
                list: sl,
                show_schema: ss,
                schema_user_toggled: sut,
                layout: ly,
                col_offset: co,
                page_offset: po,
                order_by: ob,
                order_desc: od,
            },
        ) => {
            sl.apply_to(list);
            *show_schema = *ss;
            *schema_user_toggled = *sut;
            *layout = *ly;
            *col_offset = *co;
            *page_offset = *po;
            *order_by = ob.clone();
            *order_desc = *od;
        }
        (
            PanelState::SqlRowInspector {
                show_empty,
                show_docs,
                ..
            },
            SavedPanelState::SqlRowInspector {
                show_empty: se,
                show_docs: sd,
            },
        ) => {
            *show_empty = *se;
            *show_docs = *sd;
        }
        (
            PanelState::AgentConversation {
                draft_input,
                model,
                pills: dst_pills,
                picker_open,
                expanded_thinking,
                expanded_calls,
                ..
            },
            SavedPanelState::AgentConversation {
                draft_input: di,
                model: m,
                pills,
                expanded_thinking: et,
                expanded_calls: ec,
            },
        ) => {
            *draft_input = LocalUndoStack::new(di.clone());
            if !m.is_empty() {
                *model = m.clone();
            }
            *dst_pills = pills.clone();
            *picker_open = false;
            *expanded_thinking = et.iter().cloned().collect();
            *expanded_calls = ec.iter().cloned().collect();
        }
        (
            PanelState::CustomPanel {
                list_states,
                active_list_id,
                ..
            },
            SavedPanelState::CustomPanel {
                list_states: sls,
                active_list_id: alid,
            },
        ) => {
            list_states.clear();
            for (lid, sl) in sls {
                let mut ls = ListState::new(lid.clone(), "Filter");
                sl.apply_to(&mut ls);
                list_states.insert(lid.clone(), ls);
            }
            *active_list_id = alid.clone();
        }
        (
            PanelState::NotesEditor {
                mode,
                loaded,
                dirty,
                last_restored_cursor,
                restored_cursor_epoch,
                ..
            },
            SavedPanelState::NotesEditor {
                mode: m,
                cursor,
            },
        ) => {
            *mode = *m;
            *loaded = false;
            *dirty = false;
            *last_restored_cursor = *cursor;
            if let Some(c) = *cursor {
                *restored_cursor_epoch = restored_cursor_epoch.saturating_add(1).max(1);
                editor_cursors.insert(new_pid, c);
            }
        }
        (
            PanelState::RssArticles {
                is_root_queue,
                list,
            },
            SavedPanelState::RssArticles {
                is_root_queue: irq,
                list: sl,
            },
        ) => {
            *is_root_queue = *irq;
            sl.apply_to(list);
        }
        (
            PanelState::FilesDir {
                list,
                sort,
                show_hidden,
                is_preview_child,
                ..
            },
            SavedPanelState::FilesDir {
                list: sl,
                sort: s,
                show_hidden: sh,
                is_preview_child: ipc,
            },
        ) => {
            sl.apply_to(list);
            *sort = *s;
            *show_hidden = *sh;
            *is_preview_child = *ipc;
        }
        (
            PanelState::FilesCard {
                attachment,
                raw_markdown,
                fit_mode,
                current_page,
                pdf_scroll_seq,
                playing,
                position_ms,
                ..
            },
            SavedPanelState::FilesCard {
                attachment: att,
                raw_markdown: rm,
                fit_mode: fm,
                current_page: cp,
                position_ms: pos,
            },
        ) => {
            *attachment = att.clone();
            *raw_markdown = *rm;
            *fit_mode = *fm;
            *current_page = *cp;
            // Only emit a page-jump scroll seq when there is no pixel-level body_y restore
            // (e.g., page-indexed Android PDF viewer or zero-offset page jump).
            if *cp > 0 && scroll.body_y <= 0.0 {
                *pdf_scroll_seq = 1;
            }
            *playing = false;
            *position_ms = *pos;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail_model::{MailAccount, MailFolder, MailHydration, MailProviderKind, MailThreadRecord};
    use crate::rss_model::RssHydration;
    use crate::ui::NavTarget;

    fn sample_live_mail_hydration(with_thread: bool) -> MailHydration {
        let mut h = MailHydration::default();
        if with_thread {
            h.accounts.push(MailAccount {
                id: "acc-1".into(),
                provider: MailProviderKind::Fastmail,
                email: "user@example.com".into(),
                display_name: "User".into(),
                last_synced_label: "just now".into(),
                syncing: false,
                last_error: None,
                aliases: Vec::new(),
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
            });
            h.threads.push(MailThreadRecord {
                id: "live-thr-1".into(),
                account_id: "acc-1".into(),
                account_label: "User".into(),
                remote_thread_id: "rt-1".into(),
                subject: "Welcome to live inbox".into(),
                snippet: "Real email".into(),
                from_name: "Alice".into(),
                from_email: "alice@example.com".into(),
                folder: MailFolder::Inbox,
                unread: true,
                starred: false,
                has_attachments: false,
                has_draft: false,
                last_message_at: 1000,
                time_label: "10:00".into(),
                message_count: 1,
                messages_loaded: true,
                messages: Vec::new(),
            });
        }
        h
    }

    #[test]
    fn fresh_start_opens_single_mail_inbox_and_hydrates_initial_preview() {
        let mut state = ShellState::fresh_start(true, false);
        assert_eq!(state.loci.len(), 1);
        assert!(state.loci[0].sidebar.is_empty());
        assert_eq!(state.loci[0].main.panels.len(), 1);
        assert!(state.store.threads.is_empty(), "fresh_start must have zero demo threads");
        assert!(state.store.agent_sessions.is_empty(), "fresh_start must have zero demo chats");

        let inbox_pid = state.loci[0].main.panels[0];
        assert_eq!(state.panels[&inbox_pid].key, PanelKey::new("mail.inbox", "primary"));

        // First live hydration with threads -> opens first live thread as Preview.
        state.apply_mail_hydration(sample_live_mail_hydration(true));
        assert_eq!(state.loci[0].main.panels.len(), 2);
        let prev_pid = state.loci[0].main.preview_panel().expect("preview should open");
        assert_eq!(state.panels[&prev_pid].key, PanelKey::new("mail.thread", "live-thr-1"));

        // First live hydration with zero accounts -> opens `mail.accounts` as Preview.
        let mut state_no_acc = ShellState::fresh_start(true, false);
        state_no_acc.apply_mail_hydration(sample_live_mail_hydration(false));
        let acc_prev = state_no_acc.loci[0].main.preview_panel().expect("accounts preview");
        assert_eq!(state_no_acc.panels[&acc_prev].key, PanelKey::new("mail.accounts", "all"));

        // If user already launched another locus before first mail hydration, do NOT hijack.
        let mut state_modified = ShellState::fresh_start(true, false);
        state_modified.launch_into_new_locus(PanelKey::new("notes.list", "active"));
        state_modified.apply_mail_hydration(sample_live_mail_hydration(true));
        assert_eq!(state_modified.loci[0].main.panels.len(), 1);
    }

    #[test]
    fn export_and_restore_preserves_multilocus_layout_panel_state_scrolls_and_hydration_guards() {
        let mut s = ShellState::fresh_start(true, false);
        let inbox_pid = s.focused_panel_id().unwrap();
        s.panels.get_mut(&inbox_pid).unwrap().max_width = PanelWidth::new(6);
        if let PanelState::MailInbox { list, .. } = &mut s.panels.get_mut(&inbox_pid).unwrap().state
        {
            list.filter_text = "@unread invoice".into();
            list.cursor_key = Some("live-thr-1".into());
            list.cursor_index = 4;
            list.last_move_dir = -1;
        }
        s.open_child_from(
            inbox_pid,
            NavTarget::new("mail.thread", "live-thr-1", "Thread"),
            true,
        );
        let thr_pid = s.loci[0].main.preview_panel().unwrap();
        if let PanelState::MailThread {
            expanded_msgs,
            expanded_quotes,
            ..
        } = &mut s.panels.get_mut(&thr_pid).unwrap().state
        {
            expanded_msgs.insert("m1".into(), false);
            expanded_msgs.insert("m2".into(), true);
            expanded_quotes.insert("m2:q0".into());
        }
        s.loci[0].camera_x = 185.5;

        // Sidebar tab 1: Notes editor (Read mode) + tab 2: Agent chat (draft + thinking + scrolled up)
        s.launch_into_sidebar(PanelKey::new("notes.editor", "note-42"), false);
        let note_pid = s.loci[0].sidebar[0].panels[0];
        if let PanelState::NotesEditor { mode, .. } = &mut s.panels.get_mut(&note_pid).unwrap().state
        {
            *mode = NoteViewMode::Read;
        }
        s.launch_into_sidebar(PanelKey::new("agent.session", "chat:uuid-99"), true);
        let chat_pid = s.loci[0].sidebar[1].panels[0];
        if let PanelState::AgentConversation {
            draft_input,
            model,
            expanded_thinking,
            expanded_calls,
            ..
        } = &mut s.panels.get_mut(&chat_pid).unwrap().state
        {
            draft_input.commit("Follow up on budget".into());
            *model = "claude-opus".into();
            expanded_thinking.insert("turn-1".into());
            expanded_calls.insert("call-7".into());
        }
        s.loci[0].sidebar_open = true;
        s.loci[0].focus_region = FocusRegion::Sidebar;

        // Locus 2: Terminal + FilesDir + FilesCard (playing=true -> must restore playing=false!)
        s.launch_into_new_locus(PanelKey::new("terminal.session", "new"));
        let term_pid = s.focused_panel_id().unwrap();
        s.open_child_from(
            term_pid,
            NavTarget::new("files.dir", "~/Downloads", "Downloads"),
            false,
        );
        let fdir_pid = s.focused_panel_id().unwrap();
        if let PanelState::FilesDir {
            sort, show_hidden, ..
        } = &mut s.panels.get_mut(&fdir_pid).unwrap().state
        {
            *sort = FileSort::SizeDesc;
            *show_hidden = true;
        }
        s.open_child_from(
            fdir_pid,
            NavTarget::new("files.card", "~/Downloads/spec.pdf", "spec.pdf"),
            false,
        );
        let fcard_pid = s.focused_panel_id().unwrap();
        if let PanelState::FilesCard {
            raw_markdown,
            fit_mode,
            current_page,
            playing,
            position_ms,
            ..
        } = &mut s.panels.get_mut(&fcard_pid).unwrap().state
        {
            *raw_markdown = true;
            *fit_mode = ViewerFitMode::FitPage;
            *current_page = 5;
            *playing = true;
            *position_ms = 42_000;
        }

        // Locus 3: RSS custom filter + SQL query
        s.launch_into_new_locus(PanelKey::new("rss.articles", "all"));
        let rss_pid = s.focused_panel_id().unwrap();
        if let PanelState::RssArticles { list, .. } = &mut s.panels.get_mut(&rss_pid).unwrap().state
        {
            list.filter_text = "@feed:rust".into();
        }
        s.open_child_from(rss_pid, NavTarget::new("sql.query", "notes", "notes"), false);
        let sql_pid = s.focused_panel_id().unwrap();
        if let PanelState::SqlQueryView {
            layout,
            col_offset,
            page_offset,
            order_by,
            order_desc,
            ..
        } = &mut s.panels.get_mut(&sql_pid).unwrap().state
        {
            *layout = SqlTableLayout::Grid;
            *col_offset = 2;
            *page_offset = 100;
            *order_by = Some("updated_ms".into());
            *order_desc = true;
        }

        // Switch back to Locus 0 (MRU becomes [L0, L2, L1]) and toggle Fullscreen on chat_pid
        s.switch_locus_index(0);
        s.toggle_fullscreen();
        assert_eq!(s.active_fullscreen_panel(), Some(chat_pid));

        let mut host = HostWorkspaceCapture::default();
        host.panel_scrolls.insert(
            inbox_pid,
            SavedPanelScroll {
                body_y: 0.0,
                body_x: 0.0,
                at_bottom: None,
                lists: vec![(
                    "primary".into(),
                    SavedListScroll {
                        offset_y: 312.5,
                        first_item_index: 7,
                        first_item_offset: 14.0,
                    },
                )],
            },
        );
        host.panel_scrolls.insert(
            thr_pid,
            SavedPanelScroll {
                body_y: 640.0,
                ..Default::default()
            },
        );
        host.panel_scrolls.insert(
            chat_pid,
            SavedPanelScroll {
                body_y: 220.0,
                at_bottom: Some(false),
                ..Default::default()
            },
        );
        host.terminal_cwds.insert(term_pid, "/tmp/work dir".into());
        host.editor_cursors.insert(note_pid, (12, 28));

        let snap = s.export_workspace_snapshot(&host);
        let (mut restored, rhost) = ShellState::from_workspace_snapshot(snap.clone(), true, false);

        assert_eq!(restored.loci.len(), 3);
        assert_eq!(restored.active_locus, 0);
        assert_eq!(restored.loci[0].camera_x, 185.5);
        assert!(restored.loci[0].sidebar_open);
        assert_eq!(restored.loci[0].focus_region, FocusRegion::Sidebar);
        assert_eq!(restored.loci[0].active_sidebar, 1);
        assert_eq!(restored.loci[0].main.preview_index(), Some(1));
        assert!(restored.active_fullscreen_panel().is_some());

        // Check MRU ordering preserved: [L0, L2, L1]
        assert_eq!(
            restored.locus_mru,
            vec![restored.loci[0].id, restored.loci[2].id, restored.loci[1].id]
        );

        let r_inbox = restored.loci[0].main.panels[0];
        assert_eq!(restored.panels[&r_inbox].max_width, PanelWidth::new(6));
        match &restored.panels[&r_inbox].state {
            PanelState::MailInbox { list, .. } => {
                assert_eq!(list.filter_text, "@unread invoice");
                assert_eq!(list.cursor_key.as_deref(), Some("live-thr-1"));
                assert_eq!(list.cursor_index, 4);
                assert_eq!(list.last_move_dir, -1);
            }
            other => panic!("unexpected inbox state: {other:?}"),
        }
        assert_eq!(rhost.panel_scrolls[&r_inbox].lists[0].1.offset_y, 312.5);
        assert_eq!(rhost.panel_scrolls[&r_inbox].lists[0].1.first_item_index, 7);

        let r_note = restored.loci[0].sidebar[0].panels[0];
        assert_eq!(rhost.editor_cursors.get(&r_note), Some(&(12, 28)));
        match &restored.panels[&r_note].state {
            PanelState::NotesEditor {
                mode,
                last_restored_cursor,
                ..
            } => {
                assert_eq!(*mode, NoteViewMode::Read);
                assert_eq!(*last_restored_cursor, Some((12, 28)));
            }
            other => panic!("unexpected note state: {other:?}"),
        }

        // Terminal reopened with live CWD encoded cleanly; FilesCard restored paused!
        let r_term = restored.loci[1].main.panels[0];
        match &restored.panels[&r_term].state {
            PanelState::Terminal { cwd, .. } => assert_eq!(cwd.as_deref(), Some("/tmp/work dir")),
            other => panic!("unexpected terminal state: {other:?}"),
        }
        let r_fcard = restored.loci[1].main.panels[2];
        match &restored.panels[&r_fcard].state {
            PanelState::FilesCard {
                raw_markdown,
                fit_mode,
                current_page,
                playing,
                position_ms,
                ..
            } => {
                assert!(*raw_markdown);
                assert_eq!(*fit_mode, ViewerFitMode::FitPage);
                assert_eq!(*current_page, 5);
                assert!(!*playing, "restored media must NEVER autoplay on startup");
                assert_eq!(*position_ms, 42_000);
            }
            other => panic!("unexpected files card: {other:?}"),
        }

        // Restored RSS panel keeps its custom filter even after first live hydration!
        let r_rss = restored.loci[2].main.panels[0];
        restored.apply_rss_hydration(RssHydration {
            persisted_filter: "@unseen".into(),
            db_rev: 1,
            ..Default::default()
        });
        match &restored.panels[&r_rss].state {
            PanelState::RssArticles { list, .. } => assert_eq!(list.filter_text, "@feed:rust"),
            other => panic!("unexpected rss state: {other:?}"),
        }

        // On Android (`terminal_supported == false`), Terminal panel is dropped cleanly while sibling FilesDir survives!
        let (android_restored, _) = ShellState::from_workspace_snapshot(snap, false, true);
        assert!(
            android_restored
                .panels
                .values()
                .all(|p| p.key.kind != "terminal.session"),
            "Android restore must omit terminal.session panels"
        );
        assert_eq!(android_restored.loci[1].main.panels.len(), 2);
    }

    #[test]
    fn transient_and_secret_panels_are_never_persisted_and_corrupt_snapshots_sanitize() {
        let mut s = ShellState::fresh_start(true, false);
        let inbox_pid = s.focused_panel_id().unwrap();

        // Mount secret-bearing & transient panels
        s.open_child_from(
            inbox_pid,
            NavTarget::new("mail.account_setup", "fastmail", "Add Fastmail"),
            false,
        );
        let setup_pid = s.focused_panel_id().unwrap();
        if let PanelState::MailAccountSetup {
            token_or_client_id,
            client_secret,
            ..
        } = &mut s.panels.get_mut(&setup_pid).unwrap().state
        {
            *token_or_client_id = "fm-super-secret-token".into();
            *client_secret = "google-secret-value".into();
        }

        s.launch_into_sidebar(PanelKey::new("agent.settings", "anthropic"), true);
        let ag_set_pid = s.loci[0].sidebar[0].panels[0];
        if let PanelState::AgentSettings { api_key_input, .. } =
            &mut s.panels.get_mut(&ag_set_pid).unwrap().state
        {
            *api_key_input = "sk-ant-secret-key-999".into();
        }
        s.launch_into_sidebar(PanelKey::new("rss.add_feed", "new"), false);
        s.launch_into_sidebar(PanelKey::new("rss.import", "opml"), false);

        let snap = s.export_workspace_snapshot(&HostWorkspaceCapture::default());
        assert_eq!(snap.loci.len(), 1);
        assert_eq!(snap.loci[0].main.panel_ids.len(), 1, "MailAccountSetup must be skipped");
        assert_eq!(
            snap.loci[0].sidebar.len(),
            1,
            "rss.add_feed and rss.import must be skipped"
        );

        let (restored, _) = ShellState::from_workspace_snapshot(snap, true, false);
        let r_ag = restored.loci[0].sidebar[0].panels[0];
        match &restored.panels[&r_ag].state {
            PanelState::AgentSettings { api_key_input, .. } => {
                assert!(api_key_input.is_empty(), "API key must NEVER be persisted");
            }
            other => panic!("expected AgentSettings, got {other:?}"),
        }

        // Corrupt / adversarial snapshots sanitize cleanly without panics.
        let corrupt = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            active_locus: 99,
            locus_mru_indices: vec![99, 0, 0, 1],
            fullscreen_panel_id: Some(2),
            loci: vec![
                SavedLocus {
                    main: SavedHierarchy {
                        panel_ids: vec![1, 1, 999], // dup + missing id
                        focused_index: 50,
                        preview_active: true,
                    },
                    sidebar: Vec::new(),
                    active_sidebar: 12,
                    sidebar_open: true,
                    focus_region: FocusRegion::Sidebar,
                    camera_x: f32::NAN,
                },
                SavedLocus {
                    main: SavedHierarchy {
                        panel_ids: vec![1, 2], // panel 1 duplicated across loci; panel 2 is rss.add_feed!
                        focused_index: 0,
                        preview_active: false,
                    },
                    sidebar: Vec::new(),
                    active_sidebar: 0,
                    sidebar_open: false,
                    focus_region: FocusRegion::Main,
                    camera_x: -50.0,
                },
            ],
            panels: vec![
                SavedPanel {
                    id: 1,
                    key: PanelKey::new("mail.inbox", "primary"),
                    max_width: 99,
                    state: SavedPanelState::KeyOnly,
                    scroll: SavedPanelScroll {
                        body_y: f32::INFINITY,
                        body_x: -10.0,
                        at_bottom: None,
                        lists: Vec::new(),
                    },
                },
                SavedPanel {
                    id: 2,
                    key: PanelKey::new("rss.add_feed", "new"),
                    max_width: 5,
                    state: SavedPanelState::KeyOnly,
                    scroll: SavedPanelScroll::default(),
                },
            ],
        };
        let (clean, clean_host) = ShellState::from_workspace_snapshot(corrupt, true, false);
        assert_eq!(clean.loci.len(), 1);
        assert_eq!(clean.active_locus, 0);
        assert_eq!(clean.loci[0].camera_x, 0.0);
        assert!(!clean.loci[0].sidebar_open);
        assert_eq!(clean.loci[0].focus_region, FocusRegion::Main);
        assert_eq!(clean.active_fullscreen_panel(), None);
        assert!(clean_host.panel_scrolls.is_empty());
        assert_eq!(
            clean.panels[&clean.loci[0].main.panels[0]].max_width,
            PanelWidth::new(12)
        );
    }

    #[test]
    fn restored_mail_and_calendar_drafts_are_blank_readonly_until_hydrated_and_handle_missing() {
        use crate::calendar_model::{CalendarDraftForm, CalendarDraftLifecycle, CalendarHydration};
        use crate::effects::Effect;
        use crate::mail_model::MailDraftRecord;

        // Build a snapshot containing two MailDraft panels (one existing, one deleted/missing)
        // and two CalendarDraft panels (one existing, one missing).
        let snap = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            active_locus: 0,
            locus_mru_indices: vec![0],
            fullscreen_panel_id: None,
            loci: vec![
                SavedLocus {
                    main: SavedHierarchy {
                        panel_ids: vec![1, 2],
                        focused_index: 0,
                        preview_active: false,
                    },
                    sidebar: Vec::new(),
                    active_sidebar: 0,
                    sidebar_open: false,
                    focus_region: FocusRegion::Main,
                    camera_x: 0.0,
                },
                SavedLocus {
                    main: SavedHierarchy {
                        panel_ids: vec![3, 4],
                        focused_index: 0,
                        preview_active: false,
                    },
                    sidebar: Vec::new(),
                    active_sidebar: 0,
                    sidebar_open: false,
                    focus_region: FocusRegion::Main,
                    camera_x: 0.0,
                },
            ],
            panels: vec![
                SavedPanel {
                    id: 1,
                    key: PanelKey::new("mail.draft", "draft:real-draft-1"),
                    max_width: 6,
                    state: SavedPanelState::MailDraft {
                        draft_id: "real-draft-1".into(),
                        quote_expanded: true,
                    },
                    scroll: SavedPanelScroll::default(),
                },
                SavedPanel {
                    id: 2,
                    key: PanelKey::new("mail.draft", "draft:deleted-draft-2"),
                    max_width: 6,
                    state: SavedPanelState::MailDraft {
                        draft_id: "deleted-draft-2".into(),
                        quote_expanded: false,
                    },
                    scroll: SavedPanelScroll::default(),
                },
                SavedPanel {
                    id: 3,
                    key: PanelKey::new("calendar.draft", "draft:cal-real-1"),
                    max_width: 5,
                    state: SavedPanelState::CalendarDraft {
                        draft_id: "cal-real-1".into(),
                    },
                    scroll: SavedPanelScroll::default(),
                },
                SavedPanel {
                    id: 4,
                    key: PanelKey::new("calendar.draft", "draft:cal-deleted-2"),
                    max_width: 5,
                    state: SavedPanelState::CalendarDraft {
                        draft_id: "cal-deleted-2".into(),
                    },
                    scroll: SavedPanelScroll::default(),
                },
            ],
        };

        let (mut state, _) = ShellState::from_workspace_snapshot(snap, true, false);
        let p_mail_real = state.loci[0].main.panels[0];
        let p_mail_missing = state.loci[0].main.panels[1];
        let p_cal_real = state.loci[1].main.panels[0];
        let p_cal_missing = state.loci[1].main.panels[1];

        // 1. Before hydration: ZERO demo data, read-only, edits & actions blocked!
        match &state.panels[&p_mail_real].state {
            PanelState::MailDraft {
                draft,
                body,
                dirty,
                restore_state,
                ..
            } => {
                assert_eq!(*restore_state, DraftRestoreState::Loading);
                assert_eq!(draft.id, "real-draft-1");
                assert!(draft.account_id.is_empty(), "must NOT contain demo account_id");
                assert!(draft.to.is_empty(), "must NOT contain elena@atelier.studio");
                assert!(draft.subject.is_empty(), "must NOT contain demo subject");
                assert!(body.current().is_empty(), "must NOT contain demo body");
                assert!(!*dirty);
            }
            other => panic!("expected MailDraft, got {other:?}"),
        }
        assert!(!state.panels[&p_mail_real].is_editable());
        assert!(!state.panels[&p_cal_real].is_editable());

        // Attempt to edit both drafts BEFORE hydration -> must be rejected completely!
        assert!(!state.set_panel_form_field(p_mail_real, "to", "attacker@evil.test".into()));
        assert!(!state.set_panel_form_field(p_mail_real, "subject", "Clobbered".into()));
        assert!(!state.edit_panel_text(p_mail_real, "Pre-hydration keystroke".into()));
        state.run_panel_action(p_mail_real, "draft.send");
        state.run_panel_action(p_mail_real, "draft.append_bullet");
        assert!(!state.set_panel_form_field(p_cal_real, "title", "Clobbered Event".into()));
        assert!(!state.edit_panel_text(p_cal_real, "Pre-hydration notes".into()));
        state.run_panel_action(p_cal_real, "cal_draft.save");
        assert!(state.effects.records().is_empty(), "no mail/cal effects before hydration");
        assert_eq!(state.enqueue_dirty_draft_autosaves(), 0);
        assert_eq!(state.enqueue_dirty_calendar_draft_saves(), 0);

        // 2. Live MailHydration arrives with `real-draft-1` only (not `deleted-draft-2`).
        let mut mh = sample_live_mail_hydration(true);
        mh.drafts.push(MailDraftRecord {
            id: "real-draft-1".into(),
            account_id: "acc-1".into(),
            alias_id: "alias-1".into(),
            from_address: "user@example.com".into(),
            from_name: "User".into(),
            to: "partner@company.com".into(),
            subject: "Canonical Contract".into(),
            body_plain: "Authoritative saved body text.".into(),
            lifecycle: DraftLifecycle::SavedServer,
            ..MailDraftRecord::default()
        });
        state.apply_mail_hydration(mh);

        // Real draft is hydrated with canonical content & becomes editable; zero clobbering autosaves!
        assert_eq!(state.enqueue_dirty_draft_autosaves(), 0);
        assert!(state.panels[&p_mail_real].is_editable());
        match &state.panels[&p_mail_real].state {
            PanelState::MailDraft {
                draft,
                body,
                dirty,
                restore_state,
                ..
            } => {
                assert_eq!(*restore_state, DraftRestoreState::Ready);
                assert_eq!(draft.account_id, "acc-1");
                assert_eq!(draft.to, "partner@company.com");
                assert_eq!(draft.subject, "Canonical Contract");
                assert_eq!(body.current(), "Authoritative saved body text.");
                assert!(!*dirty);
            }
            other => panic!("expected MailDraft, got {other:?}"),
        }

        // Missing mail draft transitions to Missing, stays blank & read-only, never autosaves!
        assert!(!state.panels[&p_mail_missing].is_editable());
        match &state.panels[&p_mail_missing].state {
            PanelState::MailDraft {
                draft,
                restore_state,
                ..
            } => {
                assert_eq!(*restore_state, DraftRestoreState::Missing);
                assert!(draft.account_id.is_empty());
                assert!(draft.to.is_empty());
            }
            other => panic!("expected MailDraft, got {other:?}"),
        }
        assert!(!state.edit_panel_text(p_mail_missing, "cannot edit missing".into()));
        assert_eq!(state.enqueue_dirty_draft_autosaves(), 0);

        // User edits hydrated real draft -> autosave now saves canonical account + updated text!
        assert!(state.edit_panel_text(p_mail_real, "Authoritative + edit".into()));
        assert_eq!(state.enqueue_dirty_draft_autosaves(), 1);
        let saved_eff = state
            .effects
            .records()
            .iter()
            .rev()
            .find_map(|e| match &e.effect {
                Effect::MailSaveDraft { draft } => Some(draft),
                _ => None,
            })
            .expect("MailSaveDraft emitted for edited real draft");
        assert_eq!(saved_eff.id, "real-draft-1");
        assert_eq!(saved_eff.account_id, "acc-1");
        assert_eq!(saved_eff.to, "partner@company.com");
        assert_eq!(saved_eff.body_plain, "Authoritative + edit");

        // Close missing mail draft via Close action -> closes panel cleanly with zero discard effects!
        let before_effs = state.effects.records().len();
        state.run_panel_action(p_mail_missing, "draft.close_missing");
        assert!(!state.panels.contains_key(&p_mail_missing));
        assert_eq!(state.effects.records().len(), before_effs);

        // 3. Live CalendarHydration arrives with `cal-real-1` only.
        let mut ch = CalendarHydration {
            live_mode: true,
            ..CalendarHydration::default()
        };
        let mut cal_rec = CalendarDraftRecord::blank_placeholder("cal-real-1".into());
        cal_rec.revision = 3;
        cal_rec.lifecycle = CalendarDraftLifecycle::Draft;
        cal_rec.form = CalendarDraftForm {
            title: "Board Review".into(),
            source_id: "src-1".into(),
            notes: "Bring Q4 numbers".into(),
            ..CalendarDraftForm::default()
        };
        ch.drafts.push(cal_rec);
        state.apply_calendar_hydration(ch);

        assert!(state.panels[&p_cal_real].is_editable());
        assert!(!state.panels[&p_cal_missing].is_editable());
        match &state.panels[&p_cal_missing].state {
            PanelState::CalendarDraft { restore_state, .. } => {
                assert_eq!(*restore_state, DraftRestoreState::Missing);
            }
            other => panic!("expected CalendarDraft, got {other:?}"),
        }
        match &state.panels[&p_cal_real].state {
            PanelState::CalendarDraft {
                draft,
                notes,
                restore_state,
                ..
            } => {
                assert_eq!(*restore_state, DraftRestoreState::Ready);
                assert_eq!(draft.form.title, "Board Review");
                assert_eq!(notes.current(), "Bring Q4 numbers");
            }
            other => panic!("expected CalendarDraft, got {other:?}"),
        }
        assert!(!state.set_panel_form_field(p_cal_missing, "title", "nope".into()));
        assert_eq!(state.enqueue_dirty_calendar_draft_saves(), 0);
        // Exporting while `p_cal_missing` is Missing must drop it (and drop untouched local-only drafts)!
        let exp = state.export_workspace_snapshot(&HostWorkspaceCapture::default());
        assert!(
            !exp.panels.iter().any(|p| p.key.arg == "draft:cal-deleted-2"),
            "Missing CalendarDraft must be dropped on export"
        );
        state.run_panel_action(p_cal_missing, "cal_draft.close_missing");
        assert!(!state.panels.contains_key(&p_cal_missing));
    }

    #[test]
    fn notes_list_and_notes_cursor_readiness_wait_for_real_hydration() {
        use crate::notes_model::{NoteRecord, NotesHydration};
        use crate::ui::Brick;

        let snap = WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            active_locus: 0,
            locus_mru_indices: vec![0],
            fullscreen_panel_id: None,
            loci: vec![SavedLocus {
                main: SavedHierarchy {
                    panel_ids: vec![1, 2],
                    focused_index: 0,
                    preview_active: false,
                },
                sidebar: Vec::new(),
                active_sidebar: 0,
                sidebar_open: false,
                focus_region: FocusRegion::Main,
                camera_x: 0.0,
            }],
            panels: vec![
                SavedPanel {
                    id: 1,
                    key: PanelKey::new("notes.list", "active"),
                    max_width: 5,
                    state: SavedPanelState::KeyOnly,
                    scroll: SavedPanelScroll::default(),
                },
                SavedPanel {
                    id: 2,
                    key: PanelKey::new("notes.editor", "note-99"),
                    max_width: 6,
                    state: SavedPanelState::NotesEditor {
                        mode: NoteViewMode::Source,
                        cursor: Some((6, 11)),
                    },
                    scroll: SavedPanelScroll::default(),
                },
            ],
        };

        let (mut state, _) = ShellState::from_workspace_snapshot(snap, false, true);
        let p_nlist = state.loci[0].main.panels[0];
        let p_ned = state.loci[0].main.panels[1];
        let expected = LiveEnginesExpected {
            notes: true,
            ..Default::default()
        };

        // 1. Entering Notes live mode installs empty NotesHydration -> unfiltered NotesList MUST NOT be ready yet!
        state.enter_notes_live_mode();
        assert!(
            !state.is_panel_content_ready(p_nlist, &expected),
            "unfiltered NotesList must stay unready until apply_notes_hydration arrives"
        );

        // NotesEditor while `loaded == false` MUST NOT emit restored_selection/epoch (prevents premature consumption on Android!).
        let loading_view = state.panel_view(p_ned).unwrap();
        let loading_editor = loading_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Editor {
                    restored_selection,
                    restored_selection_epoch,
                    ..
                } => Some((*restored_selection, *restored_selection_epoch)),
                _ => None,
            })
            .expect("loading NotesEditor emits Brick::Editor");
        assert_eq!(loading_editor, (None, 0));

        // Real NotesHydration arrives -> NotesList becomes ready, AND NotesEditor now emits saved cursor + epoch!
        let mut nh = NotesHydration::default();
        let body_str = "Hello world restored cursor".to_string();
        let rec = NoteRecord {
            id: "note-99".into(),
            title: "Spec".into(),
            body: body_str.clone(),
            excerpt: "Hello world".into(),
            revision: crate::notes_model::compute_note_revision("note-99", &body_str),
            created_ms: 1000,
            updated_ms: 1000,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "10:00".into(),
        };
        nh.active_notes.push(rec.summary());
        nh.loaded_notes.insert("note-99".into(), rec.clone());
        state.apply_notes_hydration(nh);
        state.apply_notes_loaded("note-99", Some(rec), false, None, None);
        assert!(state.is_panel_content_ready(p_nlist, &expected));

        let loaded_view = state.panel_view(p_ned).unwrap();
        let loaded_editor = loaded_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Editor {
                    restored_selection,
                    restored_selection_epoch,
                    ..
                } => Some((*restored_selection, *restored_selection_epoch)),
                _ => None,
            })
            .expect("loaded NotesEditor emits Brick::Editor");
        assert_eq!(loaded_editor, (Some((6, 11)), 1));
    }
}

