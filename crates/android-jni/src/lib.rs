//! Android JNI bridge over the shared pure-Rust `superapp-core` + `superapp-mail` engines.
//!
//! Exposes a panic-safe, poison-recoverable JSON snapshot/command boundary
//! (`dev.superapp.v2.CoreBridge`) backed by a single persistent `ShellState`
//! and background `MailEngine` (Fastmail JMAP + Gmail REST API v1 + SQLite FTS5)
//! with credentials stored strictly in Android Keystore via JNI callback.

pub mod command;
pub mod dispatch;
pub mod dto;
pub mod snapshot;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use jni::JNIEnv;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jbyteArray, jint, jlong, jstring};
use superapp_accounts::GoogleTokenManager;
use superapp_agents::{
    AgentEngine, AgentEngineConfig, AgentEvent, CallbackAgentCredentialStore,
    migrate_agents_schema_at_startup,
};
use superapp_calendar::{CalendarEngine, CalendarEvent};
use superapp_core::{
    AttachmentChip, CustomPanelMountSpec, Effect, FileCardAttachmentMeta, GlobalAlertAction,
    HostWorkspaceCapture, LiveEnginesExpected, LocusId, PanelId, PanelState, RestoredHostState,
    SavedListScroll, SavedPanelScroll, ShellState, Tone, WorkspaceSnapshot, display_basename,
    fmt_file_size,
};
use superapp_custom_panels::{CustomPanelConfig, CustomPanelEngine, CustomPanelEvent};
use superapp_files::{FilesEngine, FilesEvent};
use superapp_mail::{CallbackCredentialStore, MailEngine, MailEngineConfig, MailEvent};
use superapp_notes::{NotesEngine, NotesEvent};
use superapp_rss::{RssEngine, RssEngineConfig, RssEvent};
use superapp_sync::{
    CallbackSyncCredentialStore, GetSecretResult, HttpWsTransport, SyncCommand, SyncEngine,
    SyncEngineConfig, SyncEvent, SyncJoinMode, SyncSecretVault, hash_install_fingerprint,
};
use zeroize::Zeroizing;

pub use command::{CoreCommand, LaunchDestination, OverlayTarget, RelocateDestination};
pub use dispatch::apply_command;
pub use dto::*;
pub use snapshot::{build_snapshot, build_snapshot_with_timer};

static GLOBAL_MAIL_WAKE_SEQ: LazyLock<Arc<AtomicU64>> =
    LazyLock::new(|| Arc::new(AtomicU64::new(0)));

fn refresh_mail_fts(
    state: &mut ShellState,
    engine: Option<&Arc<MailEngine>>,
    panel_id: PanelId,
) {
    if !state.store.mail_live_mode {
        return;
    }
    let Some(PanelState::MailInbox { list, .. }) = state.panels.get(&panel_id).map(|p| &p.state)
    else {
        return;
    };
    let free_text: String = list
        .filter_text
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ");
    if free_text.is_empty() {
        state.set_mail_fts_matches(None);
    } else if let Some(engine) = engine {
        let hits = engine.search_fts_blocking(free_text);
        state.set_mail_fts_matches(Some(hits));
    }
}

fn refresh_calendar_fts(
    state: &mut ShellState,
    engine: Option<&Arc<CalendarEngine>>,
    panel_id: PanelId,
) {
    if !state.store.calendar.live_mode {
        return;
    }
    let filter_text = match state.panels.get(&panel_id).map(|p| &p.state) {
        Some(PanelState::CalendarGrid { filter_text, .. }) => filter_text.clone(),
        Some(PanelState::CalendarMonth { filter_text, .. }) => filter_text.clone(),
        Some(PanelState::CalendarAgenda { list, .. }) => list.filter_text.clone(),
        _ => return,
    };
    let free_text: String = filter_text
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ");
    if free_text.is_empty() {
        state.set_calendar_fts_matches(None);
    } else if let Some(engine) = engine {
        let hits = engine.search_events_fts(&free_text);
        state.set_calendar_fts_matches(Some(hits.into_iter().collect()));
    }
}

type PendingSqlPagesMap = HashMap<u64, (u64, superapp_core::SqlTablePageData)>;
type PendingSqlRowsMap = HashMap<(String, String), (u64, superapp_core::SqlRowDetail)>;
type LatestSqlRowReqMap = HashMap<(String, String), u64>;
type SqlPageCancelMap = HashMap<u64, Arc<AtomicBool>>;

pub struct BridgeRuntime {
    pub state: ShellState,
    pub revision: u64,
    pub(crate) host_effects: Vec<EffectDto>,
    pub(crate) engine: Option<Arc<MailEngine>>,
    pub(crate) notes_engine: Option<Arc<NotesEngine>>,
    pub(crate) notes_events: Arc<Mutex<Vec<NotesEvent>>>,
    pub(crate) calendar_engine: Option<Arc<CalendarEngine>>,
    pub(crate) rss_engine: Option<Arc<RssEngine>>,
    pub(crate) agent_engine: Option<Arc<AgentEngine>>,
    pub(crate) custom_panel_engine: Option<Arc<CustomPanelEngine>>,
    pub(crate) files_engine: Option<Arc<FilesEngine>>,
    pub(crate) sync_engine: Option<Arc<SyncEngine>>,
    pub(crate) sync_events: Arc<Mutex<Vec<SyncEvent>>>,
    pub(crate) sync_secret_vault: Arc<SyncSecretVault>,
    pub(crate) android_creds_bridge: Option<(Arc<jni::JavaVM>, Arc<GlobalRef>)>,
    pub(crate) last_open_agent_chats: Vec<String>,
    pub(crate) last_open_notes: Vec<String>,
    pub(crate) last_open_rss_filters: Vec<String>,
    pub(crate) last_open_rss_articles: Vec<String>,
    pub(crate) last_custom_panel_mounts: Vec<CustomPanelMountSpec>,
    pub(crate) viewport_posture: String,
    pub(crate) wake_seq: Arc<AtomicU64>,
    pub(crate) last_drained_wake_seq: u64,
    pub(crate) clock_base: Instant,
    pub(crate) window_active: bool,
    pub(crate) pending_sql_tables: Arc<Mutex<Option<superapp_core::SqlExplorerSnapshot>>>,
    pub(crate) sql_refresh_in_flight: Arc<AtomicBool>,
    pub(crate) pending_sql_pages: Arc<Mutex<PendingSqlPagesMap>>,
    pub(crate) sql_page_cancels: Mutex<SqlPageCancelMap>,
    pub(crate) pending_sql_rows: Arc<Mutex<PendingSqlRowsMap>>,
    /// Persistent per-row latest dispatched `request_id` (survives `pending_sql_rows.drain()` so
    /// slower older worker threads NEVER overwrite newer already-drained completions!).
    pub(crate) latest_sql_row_reqs: Arc<Mutex<LatestSqlRowReqMap>>,
    pub(crate) pending_live_preview: Arc<Mutex<Option<(u64, superapp_core::PanelKey, String)>>>,
    pub(crate) inspect_preview_gen: u64,
    pub(crate) workspace_state_db: Option<PathBuf>,
    /// True when initial workspace load failed with a real SQLite/IO error so neither startup nor
    /// `nativeInitMail` re-enables saves that would clobber the user's persisted layout.
    pub(crate) workspace_save_disabled: bool,
    /// Unconsumed pending restored scroll positions (cold start or Activity recreation only).
    /// Never repopulated by normal `onPause` saves.
    pub(crate) restored_scrolls: HashMap<PanelId, SavedPanelScroll>,
    /// Latest persisted scroll positions kept in RAM solely to re-seed a brand-new
    /// `PanelScrollStore` if Android recreates `MainActivity` while this process stays alive.
    pub(crate) last_saved_scrolls: HashMap<PanelId, SavedPanelScroll>,
    pub(crate) restored_editor_cursors: HashMap<PanelId, (usize, usize)>,
    pub(crate) last_saved_editor_cursors: HashMap<PanelId, (usize, usize)>,
    /// Restored Fold Inner horizontal camera_x (dp) keyed by `LocusId`, paired with the locus
    /// `(focused_index, preview_index, main_panel_count)` at restore time so navigating on Cover
    /// before unfolding invalidates stale camera offsets cleanly.
    pub(crate) restored_camera_x: HashMap<LocusId, (f32, usize, Option<usize>, usize)>,
    pub(crate) last_saved_camera_x: HashMap<LocusId, f32>,
    pub(crate) expect_live_engines: bool,
    #[cfg(feature = "test-harness")]
    pub(crate) test_clock_ms: Option<u64>,
}

impl BridgeRuntime {
    pub fn fresh(revision: u64) -> Self {
        Self::fresh_with_wake(revision, Arc::new(AtomicU64::new(0)))
    }

    pub(crate) fn fresh_with_wake(revision: u64, wake_seq: Arc<AtomicU64>) -> Self {
        let mut state = ShellState::demo();
        state.mobile_compact_slots = true;
        state.set_terminal_supported(false);
        Self {
            state,
            revision,
            host_effects: Vec::new(),
            engine: None,
            notes_engine: None,
            notes_events: Arc::new(Mutex::new(Vec::new())),
            calendar_engine: None,
            rss_engine: None,
            agent_engine: None,
            custom_panel_engine: None,
            files_engine: None,
            sync_engine: None,
            sync_events: Arc::new(Mutex::new(Vec::new())),
            sync_secret_vault: Arc::new(SyncSecretVault::new()),
            android_creds_bridge: None,
            last_open_agent_chats: Vec::new(),
            last_open_notes: Vec::new(),
            last_open_rss_filters: Vec::new(),
            last_open_rss_articles: Vec::new(),
            last_custom_panel_mounts: Vec::new(),
            viewport_posture: "fold_inner".into(),
            wake_seq,
            last_drained_wake_seq: 0,
            clock_base: Instant::now(),
            window_active: true,
            pending_sql_tables: Arc::new(Mutex::new(None)),
            sql_refresh_in_flight: Arc::new(AtomicBool::new(false)),
            pending_sql_pages: Arc::new(Mutex::new(HashMap::new())),
            sql_page_cancels: Mutex::new(HashMap::new()),
            pending_sql_rows: Arc::new(Mutex::new(HashMap::new())),
            latest_sql_row_reqs: Arc::new(Mutex::new(HashMap::new())),
            pending_live_preview: Arc::new(Mutex::new(None)),
            inspect_preview_gen: 0,
            workspace_state_db: None,
            workspace_save_disabled: false,
            restored_scrolls: HashMap::new(),
            last_saved_scrolls: HashMap::new(),
            restored_editor_cursors: HashMap::new(),
            last_saved_editor_cursors: HashMap::new(),
            restored_camera_x: HashMap::new(),
            last_saved_camera_x: HashMap::new(),
            expect_live_engines: false,
            #[cfg(feature = "test-harness")]
            test_clock_ms: None,
        }
    }

    /// Initializes production Android runtime from `data_dir/superapp.db`, restoring the saved
    /// workspace layout & scroll positions if present or starting with a clean 1-Locus fresh start.
    ///
    /// Uses `load_workspace_snapshot_fast` (no legacy migration, short busy timeout) so calling
    /// from `CoreStore.init` on the Android main thread never risks ANR. On real SQLite/IO load
    /// errors, disables workspace saving for this session so the user's persisted layout is never
    /// clobbered by a 1-Locus fallback.
    pub fn fresh_for_android_dir(
        data_dir: PathBuf,
        revision: u64,
        wake_seq: Arc<AtomicU64>,
    ) -> Self {
        let db_path = superapp_storage::unified_db_path(&data_dir);
        let (state, restored_host, ws_db, save_disabled) =
            match superapp_storage::load_workspace_snapshot_fast(&db_path) {
                Ok(Some(snap)) => {
                    let (st, host) = ShellState::from_workspace_snapshot(snap, false, true);
                    (st, host, Some(db_path), false)
                }
                Ok(None) => (
                    ShellState::fresh_start(false, true),
                    RestoredHostState::default(),
                    Some(db_path),
                    false,
                ),
                Err(err) => {
                    eprintln!(
                        "[superapp-android] failed to load workspace_state (disabling saves for this session): {err}"
                    );
                    (
                        ShellState::fresh_start(false, true),
                        RestoredHostState::default(),
                        None,
                        true,
                    )
                }
            };
        let mut rt = Self::fresh_with_wake(revision, wake_seq);
        rt.state = state;
        rt.workspace_state_db = ws_db;
        rt.workspace_save_disabled = save_disabled;
        rt.restored_scrolls = restored_host.panel_scrolls;
        rt.restored_editor_cursors = restored_host.editor_cursors;
        if rt.state.is_restored_from_snapshot() {
            rt.seed_restored_cameras_from_state();
        }
        rt.expect_live_engines = true;
        rt
    }

    pub(crate) fn seed_restored_cameras_from_state(&mut self) {
        self.restored_camera_x.clear();
        for locus in &self.state.loci {
            if locus.camera_x.is_finite() && locus.camera_x >= 0.0 {
                self.restored_camera_x.insert(
                    locus.id,
                    (
                        locus.camera_x,
                        locus.main.focused_index,
                        locus.main.preview_index(),
                        locus.main.panels.len(),
                    ),
                );
                self.last_saved_camera_x.insert(locus.id, locus.camera_x);
            }
        }
    }

    /// Re-seeds pending restore maps when Android recreates `MainActivity` (creating a fresh
    /// empty `PanelScrollStore`) while the Rust `RUNTIME` singleton survived in process RAM.
    pub(crate) fn promote_last_saved_for_activity_recreation(&mut self) {
        for (&pid, saved) in &self.last_saved_scrolls {
            if !self.state.panels.contains_key(&pid) || saved.is_default() {
                continue;
            }
            let entry = self.restored_scrolls.entry(pid).or_default();
            let has_pending_body =
                entry.body_y > 0.5 || entry.body_x > 0.5 || entry.at_bottom.is_some();
            if !has_pending_body {
                entry.body_y = saved.body_y;
                entry.body_x = saved.body_x;
                entry.at_bottom = saved.at_bottom;
            }
            for (lid, ls) in &saved.lists {
                if !ls.is_default() && !entry.lists.iter().any(|(k, _)| k == lid) {
                    entry.lists.push((lid.clone(), ls.clone()));
                }
            }
        }
        for (&pid, &cur) in &self.last_saved_editor_cursors {
            if self.state.panels.contains_key(&pid) {
                self.restored_editor_cursors.entry(pid).or_insert(cur);
            }
        }
        for locus in &self.state.loci {
            if let Some(&cam_dp) = self.last_saved_camera_x.get(&locus.id)
                && cam_dp.is_finite()
                && cam_dp >= 0.0
            {
                // Always overwrite any stale boot-time camera entry with the latest persisted
                // manual pan position so Activity recreation restores where the user actually was.
                self.restored_camera_x.insert(
                    locus.id,
                    (
                        cam_dp,
                        locus.main.focused_index,
                        locus.main.preview_index(),
                        locus.main.panels.len(),
                    ),
                );
            }
        }
    }

    pub(crate) fn expected_live_engines(&self) -> LiveEnginesExpected {
        if self.expect_live_engines {
            LiveEnginesExpected {
                mail: true,
                notes: true,
                calendar: true,
                rss: true,
                agents: true,
                custom_panels: true,
                files: true,
                sql: true,
            }
        } else {
            LiveEnginesExpected {
                mail: self.engine.is_some(),
                notes: self.notes_engine.is_some(),
                calendar: self.calendar_engine.is_some(),
                rss: self.rss_engine.is_some(),
                agents: self.agent_engine.is_some(),
                custom_panels: self.custom_panel_engine.is_some(),
                files: self.files_engine.is_some(),
                sql: self.engine.is_some()
                    || self.agent_engine.is_some()
                    || self.rss_engine.is_some(),
            }
        }
    }

    pub(crate) fn consume_restored_scroll(
        &mut self,
        panel_id: PanelId,
        body: bool,
        list_id: Option<&str>,
    ) {
        let Some(entry) = self.restored_scrolls.get_mut(&panel_id) else {
            return;
        };
        if body {
            entry.body_y = 0.0;
            entry.body_x = 0.0;
            entry.at_bottom = None;
        }
        if let Some(lid) = list_id {
            entry.lists.retain(|(k, _)| k != lid);
        }
        if entry.is_default() {
            self.restored_scrolls.remove(&panel_id);
        }
    }

    /// Captures and exports the current workspace snapshot purely in memory (zero SQLite I/O under
    /// the runtime lock!) and returns `(db_path, snapshot)` for serialized background persistence.
    ///
    /// Preserves unconsumed pending restored scroll offsets even if Compose reports a loading
    /// placeholder (`0` / `at_bottom = true`), and NEVER copies live measured scrolls back into
    /// `self.restored_scrolls` (preventing stale scroll jumps on resume / locus switch).
    pub(crate) fn save_workspace_state(
        &mut self,
        panel_scrolls: HashMap<String, command::HostPanelScrollInput>,
        locus_camera_dp: HashMap<String, f32>,
        editor_cursors: HashMap<String, (usize, usize)>,
    ) -> Option<(PathBuf, WorkspaceSnapshot)> {
        if let Some(ref notes) = self.notes_engine {
            notes.flush_all();
        }
        let mut flushed_drafts = false;
        if self.state.has_dirty_live_drafts() && self.state.enqueue_dirty_draft_autosaves() > 0 {
            flushed_drafts = true;
        }
        if self.state.enqueue_dirty_calendar_draft_saves() > 0 {
            flushed_drafts = true;
        }
        if flushed_drafts {
            self.forward_mail_effects();
        }

        // Apply host-measured Fold Inner horizontal camera_x (dp) to matching loci, preserving
        // previously saved offsets for loci not currently mounted on Inner screen.
        let mut cam_map: HashMap<LocusId, f32> = HashMap::new();
        for locus in &self.state.loci {
            if let Some(&prev) = self.last_saved_camera_x.get(&locus.id)
                && prev.is_finite()
                && prev >= 0.0
            {
                cam_map.insert(locus.id, prev);
            }
        }
        for (lid_str, cam_dp) in locus_camera_dp {
            if let Ok(raw_id) = lid_str.parse::<u64>()
                && cam_dp.is_finite()
                && cam_dp >= 0.0
            {
                let lid = LocusId(raw_id);
                cam_map.insert(lid, cam_dp);
                self.restored_camera_x.remove(&lid);
                if let Some(locus) = self.state.loci.iter_mut().find(|l| l.id == lid) {
                    locus.camera_x = cam_dp;
                }
            }
        }
        self.last_saved_camera_x = cam_map.clone();

        let mut parsed_scrolls: HashMap<PanelId, command::HostPanelScrollInput> = HashMap::new();
        for (pid_str, input) in panel_scrolls {
            if let Ok(raw_id) = pid_str.parse::<u64>() {
                parsed_scrolls.insert(PanelId(raw_id), input);
            }
        }
        let mut parsed_cursors: HashMap<PanelId, (usize, usize)> = HashMap::new();
        for (pid_str, cur) in editor_cursors {
            if let Ok(raw_id) = pid_str.parse::<u64>() {
                parsed_cursors.insert(PanelId(raw_id), cur);
            }
        }

        // Merge host-measured scroll positions with unconsumed pending restored offsets (and last
        // saved positions for unvisited panels) WITHOUT clobbering unconsumed loading panels or
        // polluting `self.restored_scrolls`.
        let mut merged_scrolls: HashMap<PanelId, SavedPanelScroll> = HashMap::new();
        let mut merged_cursors: HashMap<PanelId, (usize, usize)> = HashMap::new();
        let live_pids: Vec<PanelId> = self.state.panels.keys().copied().collect();
        for pid in live_pids {
            let pending = self.restored_scrolls.get(&pid);
            let prev_saved = self.last_saved_scrolls.get(&pid);
            let measured = parsed_scrolls.get(&pid);
            let mut out = SavedPanelScroll::default();

            let body_still_pending = pending
                .is_some_and(|p| p.body_y > 0.5 || p.body_x > 0.5 || p.at_bottom.is_some());
            let measured_moved_body =
                measured.is_some_and(|m| m.body_measured && m.body_y_dp > 0.5);

            if body_still_pending && !measured_moved_body {
                if let Some(p) = pending {
                    out.body_y = p.body_y;
                    out.body_x = p.body_x;
                    out.at_bottom = p.at_bottom;
                }
            } else if let Some(m) = measured
                && m.body_measured
            {
                out.body_y = if m.body_y_dp.is_finite() && m.body_y_dp > 0.0 {
                    m.body_y_dp
                } else {
                    0.0
                };
                out.body_x = pending
                    .map(|p| p.body_x)
                    .or_else(|| prev_saved.map(|s| s.body_x))
                    .unwrap_or(0.0);
                out.at_bottom = m.at_bottom;
            } else if let Some(p) = pending {
                out.body_y = p.body_y;
                out.body_x = p.body_x;
                out.at_bottom = p.at_bottom;
            } else if let Some(prev) = prev_saved {
                out.body_y = prev.body_y;
                out.body_x = prev.body_x;
                out.at_bottom = prev.at_bottom;
            }

            let mut list_map: HashMap<String, SavedListScroll> = HashMap::new();
            if let Some(prev) = prev_saved {
                for (lid, ls) in &prev.lists {
                    if !ls.is_default() {
                        list_map.insert(lid.clone(), ls.clone());
                    }
                }
            }
            if let Some(p) = pending {
                for (lid, ls) in &p.lists {
                    if !ls.is_default() {
                        list_map.insert(lid.clone(), ls.clone());
                    }
                }
            }
            if let Some(m) = measured {
                for (lid, ls) in &m.lists {
                    let s = SavedListScroll {
                        offset_y: ls.offset_y_dp,
                        first_item_index: ls.first_item_index,
                        first_item_offset: ls.first_item_offset_dp,
                    }
                    .sanitized();
                    let list_still_pending = pending.is_some_and(|p| {
                        p.lists.iter().any(|(k, pls)| k == lid && !pls.is_default())
                    });
                    // Never let an unhydrated/loading list at index 0 overwrite an unconsumed
                    // pending restored list offset.
                    if list_still_pending && s.is_default() {
                        continue;
                    }
                    if s.is_default() {
                        list_map.remove(lid);
                    } else {
                        list_map.insert(lid.clone(), s);
                    }
                }
            }
            let mut list_pairs: Vec<(String, SavedListScroll)> = list_map.into_iter().collect();
            list_pairs.sort_by(|a, b| a.0.cmp(&b.0));
            out.lists = list_pairs;

            let sanitized = out.sanitized();
            if !sanitized.is_default() {
                merged_scrolls.insert(pid, sanitized);
            }

            if let Some(&cur) = parsed_cursors
                .get(&pid)
                .or_else(|| self.restored_editor_cursors.get(&pid))
                .or_else(|| self.last_saved_editor_cursors.get(&pid))
            {
                merged_cursors.insert(pid, cur);
            }
        }

        // Prune dead panels from pending restores WITHOUT copying live measured scrolls into
        // `self.restored_scrolls`; keep `last_saved_*` solely for Activity recreation.
        self.restored_scrolls
            .retain(|pid, _| self.state.panels.contains_key(pid));
        self.restored_editor_cursors
            .retain(|pid, _| self.state.panels.contains_key(pid));
        self.last_saved_scrolls = merged_scrolls.clone();
        self.last_saved_editor_cursors = merged_cursors.clone();

        let host = HostWorkspaceCapture {
            panel_scrolls: merged_scrolls,
            locus_camera_x: cam_map,
            terminal_cwds: HashMap::new(),
            editor_cursors: merged_cursors,
        };
        if self.workspace_save_disabled {
            return None;
        }
        self.workspace_state_db
            .clone()
            .map(|db_path| (db_path, self.state.export_workspace_snapshot(&host)))
    }

    fn sql_db_path(&self) -> Option<PathBuf> {
        self.agent_engine
            .as_ref()
            .map(|e| e.db_path().to_path_buf())
            .or_else(|| self.rss_engine.as_ref().map(|e| e.db_path().to_path_buf()))
            .or_else(|| self.engine.as_ref().map(|e| e.db_path().to_path_buf()))
    }

    fn spawn_sql_explorer_refresh_async(&self, db_path: PathBuf) {
        if self
            .sql_refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let in_flight = Arc::clone(&self.sql_refresh_in_flight);
        let slot = Arc::clone(&self.pending_sql_tables);
        let wake = Arc::clone(&self.wake_seq);
        let rss_fence = self.rss_engine.clone();
        std::thread::spawn(move || {
            if let Some(rss) = rss_fence {
                rss.after_local_writes_blocking();
            }
            let res = superapp_storage::load_sql_explorer_snapshot(
                &db_path,
                superapp_core::default_registry(),
            );
            if let Ok(tables) = res {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(tables);
                wake.fetch_add(1, Ordering::Release);
            }
            in_flight.store(false, Ordering::Release);
        });
    }

    fn spawn_sql_table_page_async(&self, db_path: PathBuf, mut req: superapp_storage::SqlPageRequest) {
        let panel_key = req.panel_id.unwrap_or(0);
        let req_id = req.request_id;
        let debounce = req.offset == 0 && !req.filter_text.is_empty();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut cancels = self
                .sql_page_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = cancels.insert(panel_key, Arc::clone(&cancel)) {
                prev.store(true, Ordering::Relaxed);
            }
        }
        req.cancel = Some(Arc::clone(&cancel));
        let slots = Arc::clone(&self.pending_sql_pages);
        let wake = Arc::clone(&self.wake_seq);
        let rss_fence = self.rss_engine.clone();
        std::thread::spawn(move || {
            if debounce {
                // Cooperative 90ms debounce on rapid filter typing: bail within 15ms if superseded!
                for _ in 0..6 {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
            }
            if let Some(rss) = rss_fence {
                rss.after_local_writes_blocking();
            }
            let page = match superapp_storage::load_sql_table_page(&db_path, &req) {
                Ok(Some(p)) => p,
                Ok(None) => superapp_core::SqlTablePageData {
                    panel_id: req.panel_id,
                    request_id: req_id,
                    table_name: req.table_name.clone(),
                    row_offset: req.offset,
                    page_size: req.limit,
                    order_by: req.order_by.clone(),
                    order_desc: req.order_desc,
                    active_filter: req.filter_text.clone(),
                    error: Some("Table is no longer available.".into()),
                    ..Default::default()
                },
                Err(e) => superapp_core::SqlTablePageData {
                    panel_id: req.panel_id,
                    request_id: req_id,
                    table_name: req.table_name.clone(),
                    row_offset: req.offset,
                    page_size: req.limit,
                    order_by: req.order_by.clone(),
                    order_desc: req.order_desc,
                    active_filter: req.filter_text.clone(),
                    error: Some(format!("SQLite error: {e}")),
                    ..Default::default()
                },
            };
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            // Atomic latest-wins insertion under lock: slower older threads NEVER overwrite a newer result!
            let mut map = slots.lock().unwrap_or_else(|e| e.into_inner());
            let should_write = map
                .get(&panel_key)
                .is_none_or(|(existing_req, _)| req_id >= *existing_req);
            if should_write {
                map.insert(panel_key, (req_id, page));
                drop(map);
                wake.fetch_add(1, Ordering::Release);
            }
        });
    }

    fn spawn_sql_row_detail_async(
        &self,
        db_path: PathBuf,
        req: superapp_storage::SqlRowDetailRequest,
    ) {
        let req_id = req.request_id;
        let map_key = (req.table_name.clone(), req.row_key.clone());
        {
            let mut latest = self
                .latest_sql_row_reqs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = latest.entry(map_key.clone()).or_insert(0);
            if req_id > *entry {
                *entry = req_id;
            }
        }
        let slots = Arc::clone(&self.pending_sql_rows);
        let latest_reqs = Arc::clone(&self.latest_sql_row_reqs);
        let wake = Arc::clone(&self.wake_seq);
        let rss_fence = self.rss_engine.clone();
        std::thread::spawn(move || {
            if let Some(rss) = rss_fence {
                rss.after_local_writes_blocking();
            }
            let detail = match superapp_storage::load_sql_row_detail(&db_path, &req) {
                Ok(Some(d)) => d,
                Ok(None) => superapp_core::SqlRowDetail {
                    table_name: req.table_name.clone(),
                    row_key: req.row_key.clone(),
                    request_id: req_id,
                    locator: Some(req.locator.clone()),
                    fields: Vec::new(),
                    provenance_sql: None,
                    error: Some("Row no longer exists (deleted or primary key changed).".into()),
                },
                Err(e) => superapp_core::SqlRowDetail {
                    table_name: req.table_name.clone(),
                    row_key: req.row_key.clone(),
                    request_id: req_id,
                    locator: Some(req.locator.clone()),
                    fields: Vec::new(),
                    provenance_sql: None,
                    error: Some(format!("SQLite error: {e}")),
                },
            };
            // Check persistent latest dispatched request_id (immune to `pending_sql_rows.drain()`!).
            let current_latest = latest_reqs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&map_key)
                .copied()
                .unwrap_or(0);
            if req_id < current_latest {
                return;
            }
            let mut map = slots.lock().unwrap_or_else(|e| e.into_inner());
            let should_write = map
                .get(&map_key)
                .is_none_or(|(existing_req, _)| req_id >= *existing_req);
            if should_write {
                map.insert(map_key, (req_id, detail));
                drop(map);
                wake.fetch_add(1, Ordering::Release);
            }
        });
    }

    fn spawn_live_pill_preview_async(&mut self, key: superapp_core::PanelKey) {
        self.inspect_preview_gen = self.inspect_preview_gen.wrapping_add(1);
        let expected_gen = self.inspect_preview_gen;
        let Some(ref eng) = self.agent_engine else {
            return;
        };
        let db_path = eng.db_path().to_path_buf();
        let notes_eng = self.notes_engine.clone();
        let send_pill = self.state.capture_send_pill(&key);
        let slot = Arc::clone(&self.pending_live_preview);
        let wake = Arc::clone(&self.wake_seq);
        std::thread::spawn(move || {
            if let Some(notes) = notes_eng {
                let _ = notes.flush_blocking(std::time::Duration::from_secs(2));
            }
            let md = superapp_agents::freeze_context_pill(&db_path, &send_pill).rendered_markdown;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((expected_gen, key, md));
            wake.fetch_add(1, Ordering::Release);
        });
    }

    pub fn with_engine(
        revision: u64,
        engine: Arc<MailEngine>,
        wake_seq: Arc<AtomicU64>,
    ) -> Self {
        let mut rt = Self::fresh_with_wake(revision, wake_seq);
        rt.engine = Some(engine);
        rt
    }

    pub fn with_notes_engine(
        revision: u64,
        notes_engine: Arc<NotesEngine>,
        notes_events: Arc<Mutex<Vec<NotesEvent>>>,
        wake_seq: Arc<AtomicU64>,
    ) -> Self {
        let mut rt = Self::fresh_with_wake(revision, wake_seq);
        rt.state.enter_notes_live_mode();
        rt.notes_engine = Some(notes_engine);
        rt.notes_events = notes_events;
        rt
    }

    pub fn wake_seq(&self) -> u64 {
        self.wake_seq.load(Ordering::Acquire)
    }

    /// Deterministic virtual clock setter (available ONLY under `test-harness`).
    /// Production builds ALWAYS read the monotonic Rust `Instant` (`clock_base.elapsed()`).
    #[cfg(feature = "test-harness")]
    pub fn set_test_clock_ms(&mut self, now_ms: u64) {
        self.test_clock_ms = Some(now_ms);
    }

    pub(crate) fn current_now_ms(&self) -> u64 {
        #[cfg(feature = "test-harness")]
        if let Some(ms) = self.test_clock_ms {
            return ms;
        }
        self.clock_base.elapsed().as_millis() as u64
    }

    pub(crate) fn next_timer_delay_ms(&self, now_ms: u64) -> Option<u64> {
        let dwell_dl = if self.window_active {
            self.state.next_auto_read_deadline_ms()
        } else {
            self.state.next_rss_undo_deadline_ms()
        };
        let autosave_dl = self.state.next_draft_autosave_deadline_ms();
        let earliest = match (dwell_dl, autosave_dl) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        earliest.map(|dl| dl.saturating_sub(now_ms))
    }

    pub fn drain_mail_into_state(&mut self) -> bool {
        let now_ms = self.current_now_ms();
        let active = self.window_active;
        self.drain_mail_into_state_at(now_ms, active)
    }

    fn drain_mail_into_state_at(&mut self, now_ms: u64, window_active: bool) -> bool {
        let mut changed = false;
        // Sample `wake_seq` ONCE BEFORE draining BOTH Mail and Agent queues so any wake emitted
        // concurrently or between the two drains advances `wake_seq` past `last_drained_wake_seq`
        // (eliminating the lost-wake race on shared `wake_seq`).
        let seq_before_drain = self.wake_seq.load(Ordering::Acquire);
        let drained_any_engine = self.engine.is_some()
            || self.notes_engine.is_some()
            || self.calendar_engine.is_some()
            || self.agent_engine.is_some()
            || self.custom_panel_engine.is_some()
            || self.files_engine.is_some()
            || self.sync_engine.is_some();

        if let Some(engine) = self.engine.clone() {
            for ev in engine.drain_events() {
                match ev {
                    MailEvent::Hydrated(hydration) => {
                        let was_live = self.state.store.mail_live_mode;
                        self.state.apply_mail_hydration(hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::MAIL_REACTIVE_TABLES);
                        }
                        if !was_live {
                            let inbox_pids: Vec<PanelId> = self
                                .state
                                .panels
                                .iter()
                                .filter_map(|(&pid, p)| match &p.state {
                                    PanelState::MailInbox { list, .. }
                                        if !list.filter_text.trim().is_empty() =>
                                    {
                                        Some(pid)
                                    }
                                    _ => None,
                                })
                                .collect();
                            for pid in inbox_pids {
                                refresh_mail_fts(&mut self.state, Some(&engine), pid);
                            }
                        }
                        changed = true;
                    }
                    MailEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state.apply_mail_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                    MailEvent::PendingSendTick {
                        draft_id,
                        to,
                        remaining_secs,
                    } => {
                        self.state
                            .apply_pending_send_tick(draft_id, to, remaining_secs);
                        changed = true;
                    }
                    MailEvent::PendingSendCleared { draft_id } => {
                        self.state.clear_pending_send(&draft_id);
                        changed = true;
                    }
                    MailEvent::DraftSynced { .. } => {}
                    MailEvent::OpenBrowserPath(path) => {
                        self.host_effects.push(EffectDto {
                            kind: "openFile".into(),
                            label: "text/html".into(),
                            text: Some(path.to_string_lossy().into_owned()),
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::OpenUrl(url) => {
                        self.host_effects.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Open URL".into(),
                            text: Some(url),
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::GmailOAuthLaunch { auth_url, state } => {
                        self.host_effects.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Gmail OAuth".into(),
                            text: Some(auth_url),
                            extra: Some(state),
                        });
                        changed = true;
                    }
                    MailEvent::GmailOAuthFinished => {
                        self.host_effects.push(EffectDto {
                            kind: "oauthFinished".into(),
                            label: "Gmail OAuth".into(),
                            text: None,
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::CalendarAccountsChanged => {
                        if let Some(ref cal) = self.calendar_engine {
                            cal.notify_accounts_changed();
                        }
                        changed = true;
                    }
                    MailEvent::OpenMailto(payload) => {
                        self.state.open_mailto_draft(payload);
                        changed = true;
                    }
                    MailEvent::AttachmentReady {
                        message_id,
                        attachment_id,
                        mime_type,
                        local_path,
                    } => {
                        let fallback_name = local_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("attachment")
                            .to_string();
                        let fallback_size =
                            std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
                        let mut filename = fallback_name;
                        let mut size_bytes = fallback_size;
                        let mut resolved_mime = mime_type;
                        'find_att: for thread in &self.state.store.mail.threads {
                            for msg in &thread.messages {
                                if msg.id == message_id
                                    && let Some(att) =
                                        msg.attachments.iter().find(|a| a.id == attachment_id)
                                {
                                    if !att.filename.is_empty() {
                                        filename = att.filename.clone();
                                    }
                                    if att.size_bytes > 0 {
                                        size_bytes = att.size_bytes;
                                    }
                                    if !att.mime_type.is_empty() {
                                        resolved_mime = att.mime_type.clone();
                                    }
                                    break 'find_att;
                                }
                            }
                        }
                        let meta = FileCardAttachmentMeta {
                            filename,
                            mime_type: resolved_mime,
                            size_bytes,
                            message_id: Some(message_id.clone()),
                            draft_id: None,
                        };
                        if self
                            .state
                            .open_downloaded_attachment_if_origin_live(
                                &message_id,
                                &attachment_id,
                                local_path.to_string_lossy().into_owned(),
                                meta,
                            )
                            .is_some()
                        {
                            changed = true;
                        }
                    }
                    MailEvent::DraftCreated { draft } => {
                        self.state.open_prepared_draft(*draft);
                        changed = true;
                    }
                    MailEvent::ThreadLoaded(thread) => {
                        self.state.apply_mail_thread_loaded(*thread);
                        changed = true;
                    }
                    MailEvent::ThreadLoadFailed { thread_id } => {
                        self.state.apply_mail_thread_load_failed(&thread_id);
                        changed = true;
                    }
                }
            }
        }

        if let Some(cal_engine) = self.calendar_engine.clone() {
            self.state.update_calendar_wall_clock(cal_engine.now_ms());
            for ev in cal_engine.drain_events() {
                match ev {
                    CalendarEvent::Hydrated(hydration) => {
                        let was_live = self.state.store.calendar.live_mode;
                        self.state.apply_calendar_hydration(*hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::CALENDAR_REACTIVE_TABLES);
                        }
                        if !was_live && self.state.store.calendar.live_mode {
                            let cal_pids: Vec<PanelId> = self
                                .state
                                .panels
                                .iter()
                                .filter_map(|(&pid, p)| match &p.state {
                                    PanelState::CalendarGrid { filter_text, .. }
                                    | PanelState::CalendarMonth { filter_text, .. }
                                        if !filter_text.trim().is_empty() =>
                                    {
                                        Some(pid)
                                    }
                                    PanelState::CalendarAgenda { list, .. }
                                        if !list.filter_text.trim().is_empty() =>
                                    {
                                        Some(pid)
                                    }
                                    _ => None,
                                })
                                .collect();
                            for pid in cal_pids {
                                refresh_calendar_fts(&mut self.state, Some(&cal_engine), pid);
                            }
                        }
                        changed = true;
                    }
                    CalendarEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state
                            .apply_mail_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                    CalendarEvent::AvailabilityUpdated { .. } => {
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(&["calendar_availability"]);
                        }
                        changed = true;
                    }
                }
            }
        }

        if let Some(agent_engine) = self.agent_engine.clone() {
            for ev in agent_engine.drain_events() {
                match ev {
                    AgentEvent::Hydrated(hydration) => {
                        self.state.apply_agent_hydration(hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::AGENT_REACTIVE_TABLES);
                        }
                        changed = true;
                    }
                    AgentEvent::ChatCreated { panel_id, chat_id } => {
                        self.state
                            .apply_agent_chat_created(PanelId(panel_id), chat_id);
                        changed = true;
                    }
                    AgentEvent::StreamDelta { chat_id, tail } => {
                        if self.state.apply_agent_stream_delta(&chat_id, tail) {
                            changed = true;
                        }
                    }
                    AgentEvent::ExecuteCoreAction {
                        chat_id,
                        run_id,
                        call_id,
                        action_name,
                        input_json,
                    } => {
                        // Guard against stale queued actions from timed-out, stopped, or deleted runs.
                        if !agent_engine.is_call_live(&run_id, &call_id) {
                            continue;
                        }
                        if let Some(ref cal) = self.calendar_engine {
                            self.state.update_calendar_wall_clock(cal.now_ms());
                        }
                        // §5.6 Off-UI-Thread Draft Upsert Law: `execute_agent_core_action` embeds
                        // any mutated draft directly inside `Effect::AgentCoreActionResult.draft_to_persist`
                        // so `AgentEngine` persists it off the Android main thread strictly BEFORE
                        // resolving `core_waiters` (zero UI-thread SQLite stalls / ANRs!).
                        let _ = self.state.execute_agent_core_action(
                            &chat_id,
                            call_id,
                            &action_name,
                            &input_json,
                        );
                        changed = true;
                    }
                    AgentEvent::CustomPanelsChanged {
                        chat_id,
                        reload_slug,
                        closed_slug,
                        open_panel_input_json,
                    } => {
                        if let Some(ref slug) = closed_slug {
                            self.state.close_custom_panels_by_slug(slug);
                        }
                        if let Some(ref cp_engine) = self.custom_panel_engine {
                            cp_engine.notify_db_changed(reload_slug, closed_slug);
                        }
                        if let Some(ref open_json) = open_panel_input_json {
                            self.state.open_panel_from_agent(&chat_id, open_json);
                        }
                        self.spawn_sql_explorer_refresh_async(agent_engine.db_path().to_path_buf());
                        changed = true;
                    }
                    AgentEvent::OpenTransientCustomPanel {
                        chat_id,
                        spec,
                        open_panel_input_json,
                    } => {
                        let meta = spec.to_meta();
                        if let Some(ref cp_engine) = self.custom_panel_engine {
                            cp_engine.register_transient(spec);
                        }
                        self.state.register_transient_custom_panel(meta);
                        self.state
                            .open_panel_from_agent(&chat_id, &open_panel_input_json);
                        changed = true;
                    }
                    AgentEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state
                            .apply_agent_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                }
            }
        }

        if let Some(rss_engine) = self.rss_engine.clone() {
            for ev in rss_engine.drain_events() {
                match ev {
                    RssEvent::Hydrated(hydration) => {
                        self.state.apply_rss_hydration(hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::RSS_REACTIVE_TABLES);
                        }
                        changed = true;
                    }
                    RssEvent::ArticleLoaded { detail } => {
                        self.state.apply_rss_article_loaded(detail);
                        changed = true;
                    }
                    RssEvent::ArticleMissing { article_id } => {
                        self.state.apply_rss_article_missing(article_id);
                        changed = true;
                    }
                    RssEvent::Subscribed {
                        panel_id,
                        feed_id,
                        title,
                        ..
                    } => {
                        self.state.apply_rss_subscribed(panel_id, feed_id, title);
                        changed = true;
                    }
                    RssEvent::DiscoveryChoices {
                        panel_id,
                        candidates,
                        ..
                    } => {
                        self.state
                            .apply_rss_discovery_choices(panel_id, candidates);
                        changed = true;
                    }
                    RssEvent::SubscribeFailed { panel_id, error } => {
                        self.state.apply_rss_subscribe_failed(panel_id, error);
                        changed = true;
                    }
                    RssEvent::OpmlImported { panel_id, result } => {
                        self.state
                            .apply_rss_opml_imported(panel_id, result, now_ms);
                        changed = true;
                    }
                    RssEvent::OpmlImportFailed { panel_id, error } => {
                        self.state.apply_rss_opml_failed(panel_id, error);
                        changed = true;
                    }
                    RssEvent::EffectCompleted { effect_id, detail } => {
                        self.state
                            .apply_rss_effect_outcome(Some(effect_id), true, detail);
                        changed = true;
                    }
                    RssEvent::EffectFailed { effect_id, reason } => {
                        self.state
                            .apply_rss_effect_outcome(Some(effect_id), false, reason);
                        changed = true;
                    }
                }
            }
        }

        if let Some(cp_engine) = self.custom_panel_engine.clone() {
            for ev in cp_engine.drain_events() {
                match ev {
                    CustomPanelEvent::Hydrated(hydration) => {
                        self.state.apply_custom_panels_hydration(hydration);
                        changed = true;
                    }
                    CustomPanelEvent::Snapshot(snapshot) => {
                        self.state.apply_custom_panel_snapshot(snapshot);
                        changed = true;
                    }
                    CustomPanelEvent::Unmounted { panel_id } => {
                        self.state.apply_custom_panel_unmounted(panel_id);
                        changed = true;
                    }
                    CustomPanelEvent::PanelNav {
                        panel_id,
                        kind,
                        arg,
                        label,
                        placement,
                    } => {
                        self.state.apply_custom_panel_nav(
                            PanelId(panel_id),
                            &kind,
                            &arg,
                            &label,
                            &placement,
                        );
                        changed = true;
                    }
                    CustomPanelEvent::ExecuteCoreAction {
                        request_id,
                        panel_id,
                        action_name,
                        input_json,
                    } => {
                        if action_name.starts_with("notes.") {
                            if action_name == "notes.permanent_delete" {
                                cp_engine.dispatch_effect(
                                    None,
                                    Effect::CustomPanelCoreActionResult {
                                        request_id,
                                        ok: false,
                                        output_json: r#"{"error":"notes.permanent_delete requires user approval and cannot be called directly by a custom panel"}"#.into(),
                                    },
                                );
                            } else if let Some(notes_eng) = self.notes_engine.clone() {
                                let cp_eng = Arc::clone(&cp_engine);
                                let act = action_name.clone();
                                let raw_input = input_json.clone();
                                std::thread::spawn(move || {
                                    let outcome = notes_eng.execute_agent_tool_json_blocking(
                                        act,
                                        &raw_input,
                                        None,
                                    );
                                    if outcome.ok {
                                        cp_eng.notify_table_slice_changed(
                                            superapp_core::NOTES_REACTIVE_TABLES,
                                        );
                                    }
                                    cp_eng.dispatch_effect(
                                        None,
                                        Effect::CustomPanelCoreActionResult {
                                            request_id,
                                            ok: outcome.ok,
                                            output_json: outcome.output_json,
                                        },
                                    );
                                });
                            } else {
                                cp_engine.dispatch_effect(
                                    None,
                                    Effect::CustomPanelCoreActionResult {
                                        request_id,
                                        ok: false,
                                        output_json: r#"{"error":"Notes engine is not running"}"#
                                            .into(),
                                    },
                                );
                            }
                        } else if action_name.starts_with("rss.") {
                            let spec = superapp_core::default_registry().action(&action_name);
                            let allowed = spec
                                .is_some_and(|s| s.gate == superapp_core::ActionGate::AutoRun);
                            if !allowed {
                                let reason = if spec.is_none() {
                                    format!("Unknown action '{action_name}'")
                                } else {
                                    format!(
                                        "Action '{action_name}' requires interactive user approval and cannot be auto-run from a custom panel"
                                    )
                                };
                                cp_engine.dispatch_effect(
                                    None,
                                    Effect::CustomPanelCoreActionResult {
                                        request_id,
                                        ok: false,
                                        output_json: reason,
                                    },
                                );
                            } else if let Some(rss) = self.rss_engine.clone() {
                                let cp_eng = cp_engine.clone();
                                let act_name = action_name.clone();
                                let parsed_input =
                                    serde_json::from_str::<serde_json::Value>(&input_json)
                                        .unwrap_or_else(|_| serde_json::json!({}));
                                std::thread::spawn(move || {
                                    let (ok, output_json) = match rss
                                        .execute_agent_action_blocking(&act_name, parsed_input)
                                    {
                                        Ok(v) => (true, v.to_string()),
                                        Err(e) => (false, e),
                                    };
                                    if ok {
                                        cp_eng.notify_table_slice_changed(
                                            superapp_core::RSS_REACTIVE_TABLES,
                                        );
                                    }
                                    cp_eng.dispatch_effect(
                                        None,
                                        Effect::CustomPanelCoreActionResult {
                                            request_id,
                                            ok,
                                            output_json,
                                        },
                                    );
                                });
                            } else {
                                cp_engine.dispatch_effect(
                                    None,
                                    Effect::CustomPanelCoreActionResult {
                                        request_id,
                                        ok: false,
                                        output_json: "RSS engine is not running".into(),
                                    },
                                );
                            }
                        } else {
                            if let Some(saved_draft) = self.state.execute_custom_panel_core_action(
                                request_id,
                                PanelId(panel_id),
                                &action_name,
                                &input_json,
                            ) && let Ok(mail_db) = superapp_mail::MailDb::open(cp_engine.db_path())
                            {
                                let _ = mail_db.upsert_draft(&saved_draft);
                                cp_engine.notify_table_slice_changed(&["drafts", "threads"]);
                            }
                            changed = true;
                        }
                    }
                    CustomPanelEvent::RunAi {
                        request_id,
                        panel_id,
                        generation,
                        slug,
                        title,
                        transient,
                        from_user_gesture,
                        request,
                        ..
                    } => {
                        if let Some(agent_eng) = self.agent_engine.clone() {
                            let pills = self.state.capture_panel_ai_pills(&request.prompt);
                            let cp_eng = cp_engine.clone();
                            agent_eng.run_panel_ai(
                                superapp_agents::PanelAiRunRequest {
                                    panel_id,
                                    generation,
                                    slug,
                                    title,
                                    transient,
                                    from_user_gesture,
                                    request,
                                    pills,
                                },
                                move |outcome| {
                                    cp_eng.resolve_ai_request(request_id, outcome);
                                },
                            );
                        } else {
                            cp_engine.resolve_ai_request(
                                request_id,
                                superapp_core::CustomPanelAiOutcome::err(
                                    "engine_unavailable",
                                    "Agent engine is not running",
                                ),
                            );
                        }
                    }
                    CustomPanelEvent::CancelPanelAi {
                        panel_id,
                        generation,
                    } => {
                        if let Some(ref agent_eng) = self.agent_engine {
                            agent_eng.cancel_panel_ai(panel_id, generation);
                        }
                    }
                    CustomPanelEvent::Audit {
                        slug,
                        op,
                        detail,
                        ok,
                    } => {
                        self.state.apply_custom_panel_audit(slug, op, detail, ok);
                        changed = true;
                    }
                    CustomPanelEvent::CloseSlug { slug } => {
                        self.state.close_custom_panels_by_slug(&slug);
                        changed = true;
                    }
                    CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state
                            .apply_custom_panel_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                }
            }
        }

        // Drain queued `NotesEvent`s from `NotesEngine`!
        let notes_evs: Vec<NotesEvent> = {
            let mut q = self
                .notes_events
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        if !notes_evs.is_empty() {
            let mut need_sql_refresh = false;
            let mut need_cp_notes_notify = false;
            for ev in notes_evs {
                match ev {
                    NotesEvent::Hydrated(hyd) => {
                        self.state.apply_notes_hydration(hyd);
                        need_cp_notes_notify = true;
                    }
                    NotesEvent::Created { note } => {
                        self.state.apply_notes_created(note);
                        need_sql_refresh = true;
                        need_cp_notes_notify = true;
                    }
                    NotesEvent::NoteLoaded {
                        note_id,
                        note,
                        permanently_deleted,
                        load_error,
                        precomputed_spans,
                    } => {
                        self.state.apply_notes_loaded(
                            &note_id,
                            note,
                            permanently_deleted,
                            load_error,
                            precomputed_spans,
                        );
                    }
                    NotesEvent::Saved {
                        note_id,
                        seq,
                        title,
                        excerpt,
                        revision,
                        updated_ms,
                        time_label,
                        precomputed_spans,
                    } => {
                        self.state.apply_notes_saved(
                            &note_id,
                            seq,
                            title,
                            excerpt,
                            revision,
                            updated_ms,
                            time_label,
                            precomputed_spans,
                        );
                        need_cp_notes_notify = true;
                    }
                    NotesEvent::SaveFailed {
                        note_id,
                        seq,
                        error,
                        conflict_remote,
                    } => {
                        self.state.apply_notes_save_failed(
                            &note_id,
                            seq,
                            error,
                            conflict_remote,
                        );
                    }
                    NotesEvent::ExternalNoteUpdated {
                        note_id,
                        note,
                        permanently_deleted,
                        precomputed_spans,
                    } => {
                        self.state.apply_external_note_updated(
                            &note_id,
                            note,
                            permanently_deleted,
                            precomputed_spans,
                        );
                        need_sql_refresh = true;
                        need_cp_notes_notify = true;
                    }
                    NotesEvent::SearchResults {
                        scope,
                        query,
                        request_id,
                        matching_ids,
                    } => {
                        self.state
                            .apply_notes_search_results(scope, query, request_id, matching_ids);
                    }
                    NotesEvent::TrashUndoExpired { note_ids } => {
                        self.state.apply_notes_trash_undo_expired(&note_ids);
                    }
                    NotesEvent::EffectOutcome {
                        effect_id,
                        ok,
                        detail,
                    } => {
                        self.state
                            .apply_notes_effect_outcome(effect_id, ok, detail);
                        if ok {
                            need_sql_refresh = true;
                            need_cp_notes_notify = true;
                        }
                    }
                }
                changed = true;
            }
            if need_cp_notes_notify && let Some(ref cp) = self.custom_panel_engine {
                cp.notify_table_slice_changed(superapp_core::NOTES_REACTIVE_TABLES);
            }
            if need_sql_refresh && let Some(db_path) = self.sql_db_path() {
                self.spawn_sql_explorer_refresh_async(db_path);
            }
        }

        // Drain queued `SyncEvent`s from `SyncEngine`!
        let sync_evs: Vec<SyncEvent> = {
            let mut q = self
                .sync_events
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        if !sync_evs.is_empty() {
            let mut need_sql_refresh = false;
            for ev in sync_evs {
                match ev {
                    SyncEvent::Hydrated(hyd) => {
                        self.state.apply_sync_hydration(*hyd);
                        changed = true;
                    }
                    SyncEvent::RemoteApplied {
                        touched_tables,
                        touched_chat_ids,
                    } => {
                        if let Some(ref notes) = self.notes_engine {
                            notes.notify_external_db_change(
                                touched_tables.iter().cloned().collect(),
                            );
                        }
                        if touched_tables
                            .iter()
                            .any(|t| t == "rss_feeds" || t == "rss_seen")
                            && let Some(ref rss) = self.rss_engine
                        {
                            rss.notify_remote_sync();
                        }
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_tables_changed(Some(touched_tables.clone()));
                        }
                        if let Some(ref agent) = self.agent_engine {
                            agent.notify_external_db_change(touched_tables, touched_chat_ids);
                        }
                        need_sql_refresh = true;
                        changed = true;
                    }
                    SyncEvent::CatchupComplete { .. } => {
                        if let Some(ref agent) = self.agent_engine {
                            agent.notify_sync_catchup_complete();
                        }
                        changed = true;
                    }
                    SyncEvent::DeviceIdentityRotated { old_device_id, .. } => {
                        if let Some(ref agent) = self.agent_engine {
                            agent.notify_device_identity_rotated(old_device_id);
                        }
                        changed = true;
                    }
                    SyncEvent::JoinPreviewReady { preview, effect_id } => {
                        if let Some(eid) = effect_id {
                            self.state.effects.mark_applied(eid);
                        }
                        self.state.apply_sync_join_preview(preview);
                        changed = true;
                    }
                    SyncEvent::EffectOutcome {
                        effect_id,
                        ok,
                        detail,
                    } => {
                        self.state
                            .apply_sync_effect_outcome(Some(effect_id), ok, detail);
                        changed = true;
                    }
                }
            }
            if need_sql_refresh
                && let Some(db_path) = self
                    .agent_engine
                    .as_ref()
                    .map(|e| e.db_path().to_path_buf())
                    .or_else(|| self.engine.as_ref().map(|e| e.db_path().to_path_buf()))
            {
                self.spawn_sql_explorer_refresh_async(db_path);
            }
        }

        // Drain any completed background SQL Explorer snapshot, per-panel pages, row details, or pill preview!
        if let Some(snapshot) = self
            .pending_sql_tables
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            self.state.apply_sql_explorer_snapshot(snapshot);
            changed = true;
        }
        let completed_pages: Vec<superapp_core::SqlTablePageData> = {
            let mut map = self
                .pending_sql_pages
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, (_, page))| page).collect()
        };
        for page in completed_pages {
            self.state.apply_sql_table_page(page);
            changed = true;
        }
        let completed_rows: Vec<superapp_core::SqlRowDetail> = {
            let mut map = self
                .pending_sql_rows
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, (_, detail))| detail).collect()
        };
        for detail in completed_rows {
            self.state.apply_sql_row_detail(detail);
            changed = true;
        }
        // Prune host cancel/latest-request maps for closed panels and invalidated inspectors,
        // signalling cooperative cancel on any in-flight scan for a closed panel.
        if let Ok(mut cancels) = self.sql_page_cancels.lock() {
            cancels.retain(|pid, flag| {
                let alive = self.state.panels.contains_key(&PanelId(*pid));
                if !alive {
                    flag.store(true, Ordering::Relaxed);
                }
                alive
            });
        }
        if let Ok(mut latest) = self.latest_sql_row_reqs.lock() {
            latest.retain(|k, _| self.state.store.sql_row_desired.contains_key(k));
        }
        if let Some((preview_gen, key, md)) = self
            .pending_live_preview
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && preview_gen == self.inspect_preview_gen
            && self.state.overlay == superapp_core::OverlayMode::ContextInspector
            && self
                .state
                .inspected_context
                .as_ref()
                .is_some_and(|c| !c.is_frozen && c.key == key)
        {
            self.state.set_inspected_context_markdown(md);
            changed = true;
        }

        if let Some(files_engine) = self.files_engine.clone() {
            for ev in files_engine.drain_events() {
                match ev {
                    FilesEvent::DirLoaded {
                        panel_id,
                        request_id,
                        listing,
                    } => {
                        self.state
                            .apply_files_dir_loaded(PanelId(panel_id), request_id, listing);
                        changed = true;
                    }
                    FilesEvent::CardLoaded {
                        panel_id,
                        request_id,
                        card,
                    } => {
                        self.state
                            .apply_files_card_loaded(PanelId(panel_id), request_id, card);
                        changed = true;
                    }
                    FilesEvent::CardUnchanged {
                        panel_id,
                        request_id,
                        path,
                    } => {
                        self.state
                            .apply_files_card_unchanged(PanelId(panel_id), request_id, &path);
                        changed = true;
                    }
                    FilesEvent::GoToResolved {
                        panel_id,
                        request_id,
                        resolution,
                    } => {
                        self.state
                            .apply_files_goto_resolved(PanelId(panel_id), request_id, resolution);
                        changed = true;
                    }
                    FilesEvent::PathCompletions {
                        panel_id,
                        request_id,
                        input,
                        items,
                    } => {
                        self.state.apply_files_path_completions(
                            PanelId(panel_id),
                            request_id,
                            input,
                            items,
                        );
                        changed = true;
                    }
                    FilesEvent::RunProgress(progress) => {
                        self.state.apply_files_run_progress(progress);
                        changed = true;
                    }
                    FilesEvent::RunFinished(outcome) => {
                        self.state.apply_files_run_finished(outcome);
                        changed = true;
                    }
                    FilesEvent::UndoOutcome {
                        origin_panel_id,
                        is_redo: _,
                        summary,
                        errors,
                        renamed,
                        undo,
                    } => {
                        self.state.apply_files_undo_outcome(
                            PanelId(origin_panel_id),
                            summary,
                            errors,
                            renamed,
                            undo,
                        );
                        changed = true;
                    }
                    FilesEvent::DirsChanged {
                        display_dirs,
                        write_counter,
                    } => {
                        self.state
                            .apply_files_dirs_changed(display_dirs, write_counter);
                        changed = true;
                    }
                    FilesEvent::AgentMutated {
                        renamed,
                        trashed,
                        touched_dirs,
                        write_counter,
                    } => {
                        self.state.apply_files_agent_mutated(
                            renamed,
                            trashed,
                            touched_dirs,
                            write_counter,
                        );
                        changed = true;
                    }
                }
            }
        }

        if drained_any_engine && seq_before_drain > self.last_drained_wake_seq {
            self.last_drained_wake_seq = seq_before_drain;
        }

        if self.state.tick_draft_autosave(now_ms) > 0 {
            changed = true;
        }
        if self.state.enqueue_dirty_calendar_draft_saves() > 0 {
            changed = true;
        }
        if self.state.tick_auto_read(now_ms, window_active) {
            changed = true;
        }
        changed
    }

    fn sync_open_agent_chats(&mut self) {
        if let Some(ref eng) = self.agent_engine {
            let open = self.state.open_agent_chat_ids();
            if open != self.last_open_agent_chats {
                self.last_open_agent_chats = open.clone();
                eng.set_open_chats(open);
            }
        }
    }

    fn sync_open_rss_state(&mut self) {
        if let Some(ref eng) = self.rss_engine {
            let filters = self.state.open_rss_filters();
            let articles = self.state.open_rss_articles();
            if filters != self.last_open_rss_filters || articles != self.last_open_rss_articles {
                self.last_open_rss_filters = filters.clone();
                self.last_open_rss_articles = articles.clone();
                eng.sync_open_state(filters, articles);
            }
        }
    }

    fn sync_open_custom_panels(&mut self) {
        if let Some(ref eng) = self.custom_panel_engine {
            let mounts = self
                .state
                .open_custom_panel_mounts("android", &self.viewport_posture);
            if mounts != self.last_custom_panel_mounts {
                self.last_custom_panel_mounts = mounts.clone();
                eng.sync_mounts(mounts);
            }
        }
    }

    fn sync_open_notes(&mut self) {
        if let Some(ref eng) = self.notes_engine {
            let open = self.state.open_note_ids();
            if open != self.last_open_notes {
                self.last_open_notes = open.clone();
                eng.set_open_note_ids(open);
            }
        }
    }

    fn resolve_files_real_path(&self, display_or_real: &str) -> Result<PathBuf, String> {
        let home = self
            .files_engine
            .as_ref()
            .map(|eng| eng.disk().home_dir())
            .unwrap_or_else(superapp_files::path::default_home_dir);
        superapp_files::path::try_real_path_with_home(&home, display_or_real)
    }

    fn attach_files_paths_to_draft(
        &mut self,
        panel_id: PanelId,
        draft_id: &str,
        paths: Vec<String>,
    ) {
        static NEXT_ANDROID_FILES_ATT_ID: AtomicU64 = AtomicU64::new(1);
        const MAIL_ATTACH_MAX_BYTES: u64 = 25 * 1024 * 1024;
        let mut attached = 0usize;
        let mut skipped: Vec<String> = Vec::new();

        let stage_root = self
            .sql_db_path()
            .and_then(|p| p.parent().map(|d| d.join("staged_attachments")))
            .unwrap_or_else(|| std::env::temp_dir().join("superapp-staged-attachments"));

        for raw_path in paths {
            let real_path = match self.resolve_files_real_path(&raw_path) {
                Ok(p) => p,
                Err(err) => {
                    skipped.push(format!("{}: {err}", display_basename(&raw_path)));
                    continue;
                }
            };
            let name = real_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| display_basename(&raw_path).to_string());

            let staged: Result<(PathBuf, u64), String> =
                match superapp_files::stage_regular_file_bounded(
                    &real_path,
                    &stage_root,
                    &name,
                    MAIL_ATTACH_MAX_BYTES,
                ) {
                    Ok(v) => Ok(v),
                    Err(os_err) => {
                        // Fallback STRICTLY for the virtual in-memory `MemDisk` test backend
                        // (NEVER `RealDisk`, so FIFOs / `/dev/zero` / devices always fail closed!).
                        if let Some(ref eng) = self.files_engine
                            && eng.disk().is_virtual_mem_disk()
                            && let Ok(Some(entry)) = eng.disk().stat(&real_path)
                        {
                            if entry.is_dir {
                                Err("folders cannot be attached".into())
                            } else if entry.size_bytes > MAIL_ATTACH_MAX_BYTES {
                                Err(format!(
                                    "exceeds {} limit",
                                    fmt_file_size(MAIL_ATTACH_MAX_BYTES)
                                ))
                            } else {
                                Ok((real_path.clone(), entry.size_bytes))
                            }
                        } else {
                            Err(os_err)
                        }
                    }
                };

            let (staged_path, size_bytes) = match staged {
                Ok(v) => v,
                Err(reason) => {
                    skipped.push(format!("{name}: {reason}"));
                    continue;
                }
            };
            let mime_type = superapp_files::path::mime_of_name(&name).to_string();
            let seq = NEXT_ANDROID_FILES_ATT_ID.fetch_add(1, Ordering::Relaxed);
            let chip = AttachmentChip {
                id: format!("files-att-{seq}"),
                filename: name,
                mime_type,
                size_bytes,
                downloaded: true,
                local_path: Some(staged_path.to_string_lossy().into_owned()),
                removable: true,
            };
            if self
                .state
                .add_draft_attachment(Some(panel_id), draft_id, chip)
            {
                attached += 1;
            }
        }
        if attached > 0 {
            let now_ms = self.current_now_ms();
            self.state.note_draft_edited(now_ms);
        }
        if !skipped.is_empty() {
            self.state.push_global_alert(
                format!("Skipped attachment(s): {}", skipped.join("; ")),
                Tone::Alert,
                "Effects",
                GlobalAlertAction::OpenEffects {
                    focus_effect_id: None,
                },
                None,
            );
        }
    }

    fn forward_mail_effects(&mut self) {
        let mail_engine = self.engine.clone();
        let notes_engine = self.notes_engine.clone();
        let calendar_engine = self.calendar_engine.clone();
        let rss_engine = self.rss_engine.clone();
        let agent_engine = self.agent_engine.clone();
        let custom_panel_engine = self.custom_panel_engine.clone();
        let files_engine = self.files_engine.clone();
        let sync_engine = self.sync_engine.clone();
        if mail_engine.is_none()
            && notes_engine.is_none()
            && calendar_engine.is_none()
            && rss_engine.is_none()
            && agent_engine.is_none()
            && custom_panel_engine.is_none()
            && files_engine.is_none()
            && sync_engine.is_none()
        {
            return;
        }
        let mut remaining_host = Vec::new();
        let mut dispatched_mail_local_write = false;
        let mut dispatched_notes_local_write = false;
        let mut dispatched_rss_local_write = false;
        for (eid, eff) in self.state.effects.drain_pending_with_ids() {
            match eff {
                Effect::NotesCreate { note_id, body } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.create_note(eid, note_id, body);
                    }
                }
                Effect::NotesLoad { note_id } => {
                    if let Some(ref engine) = notes_engine {
                        engine.load_note(note_id);
                    }
                }
                Effect::NotesSaveBody {
                    note_id,
                    body,
                    seq,
                    base_revision,
                } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.save_body(note_id, body, seq, base_revision);
                    }
                }
                Effect::NotesFlush { note_id, on_close } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        match note_id {
                            Some(id) => engine.flush_note(id, on_close),
                            None => engine.flush_all(),
                        }
                    }
                }
                Effect::NotesUpdateConflict { note_id, body, seq } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.update_conflict_body(note_id, body, seq);
                    }
                }
                Effect::NotesDiscardConflict { note_id } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.discard_conflict(note_id);
                    }
                }
                Effect::NotesTrash { note_ids } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.trash_notes(eid, note_ids);
                    }
                }
                Effect::NotesRestore { note_ids } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.restore_notes(eid, note_ids);
                    }
                }
                Effect::NotesPermanentDelete { note_ids } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.permanent_delete_notes(eid, note_ids);
                    }
                }
                Effect::NotesEmptyTrash { note_ids } => {
                    dispatched_notes_local_write = true;
                    if let Some(ref engine) = notes_engine {
                        engine.empty_trash(eid, note_ids);
                    }
                }
                Effect::NotesSearch {
                    scope,
                    query,
                    request_id,
                } => {
                    if let Some(ref engine) = notes_engine {
                        engine.search(scope, query, request_id);
                    }
                }
                Effect::MailMoveFolder { .. }
                | Effect::MailSetFlags { .. }
                | Effect::MailPermanentDelete { .. }
                | Effect::MailSaveDraft { .. }
                | Effect::MailDiscardDraft { .. }
                | Effect::MailQueueSend { .. }
                | Effect::MailCancelSend { .. }
                | Effect::MailSync { .. }
                | Effect::MailUnsubscribe { .. }
                | Effect::MailDownloadAttachment { .. }
                | Effect::MailEnsureDraftAttachments { .. }
                | Effect::MailPrepareDraft { .. }
                | Effect::MailOpenOriginalHtml { .. }
                | Effect::MailFetchImages { .. }
                | Effect::MailLoadThread { .. }
                | Effect::MailAddFastmailAccount { .. }
                | Effect::MailStartGmailOAuth { .. }
                | Effect::MailDisconnectAccount { .. }
                | Effect::AccountStartGoogleOAuth { .. }
                | Effect::AccountSetServices { .. }
                | Effect::AccountDisconnect { .. } => {
                    if matches!(
                        eff,
                        Effect::MailMoveFolder { .. }
                            | Effect::MailSetFlags { .. }
                            | Effect::MailDiscardDraft { .. }
                    ) {
                        dispatched_mail_local_write = true;
                    }
                    if let Some(ref engine) = mail_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::CalendarSync { .. }
                | Effect::CalendarEnsureRange { .. }
                | Effect::CalendarSetSourceVisible { .. }
                | Effect::CalendarSaveDraft { .. }
                | Effect::CalendarConvertDraftZone { .. }
                | Effect::CalendarDiscardDraft { .. }
                | Effect::CalendarCommitDraft { .. }
                | Effect::CalendarQuickReschedule { .. }
                | Effect::CalendarDeleteEvent { .. }
                | Effect::CalendarRespond { .. }
                | Effect::CalendarRetryOp { .. }
                | Effect::CalendarDismissDraftError { .. }
                | Effect::CalendarCheckAvailability { .. } => {
                    if let Some(ref cal) = calendar_engine {
                        cal.enqueue_effect(Some(eid), eff);
                    }
                }
                Effect::AgentCoreActionResult { .. } => {
                    if let Some(engine) = agent_engine.clone() {
                        let mail_fence = dispatched_mail_local_write
                            .then(|| mail_engine.clone())
                            .flatten();
                        let notes_fence = dispatched_notes_local_write
                            .then(|| notes_engine.clone())
                            .flatten();
                        let rss_fence = dispatched_rss_local_write
                            .then(|| rss_engine.clone())
                            .flatten();
                        let finish = move |flush_res: Result<(), String>| {
                            let final_eff = match (eff, flush_res) {
                                (
                                    Effect::AgentCoreActionResult {
                                        call_id,
                                        summary_label,
                                        ..
                                    },
                                    Err(err),
                                ) => Effect::AgentCoreActionResult {
                                    call_id,
                                    ok: false,
                                    output_json: serde_json::json!({
                                        "error": format!("Pending local Notes edits failed to flush: {err}")
                                    })
                                    .to_string(),
                                    summary_label,
                                    draft_to_persist: None,
                                    calendar_draft_to_persist: None,
                                    calendar_draft_to_discard: None,
                                },
                                (other, _) => other,
                            };
                            engine.dispatch_effect(Some(eid), final_eff);
                        };
                        let run_rss = move |flush_res: Result<(), String>| {
                            if let Some(r) = rss_fence {
                                r.after_local_writes_cb(move || finish(flush_res));
                            } else {
                                finish(flush_res);
                            }
                        };
                        match (mail_fence, notes_fence) {
                            (Some(m), Some(n)) => m.after_local_writes(move || {
                                n.after_local_writes(run_rss);
                            }),
                            (Some(m), None) => m.after_local_writes(move || run_rss(Ok(()))),
                            (None, Some(n)) => n.after_local_writes(run_rss),
                            (None, None) => run_rss(Ok(())),
                        }
                    }
                }
                Effect::RssQueryArticles { .. }
                | Effect::RssLoadArticle { .. }
                | Effect::RssMarkSeen { .. }
                | Effect::RssSubscribe { .. }
                | Effect::RssSetFeedsSubscribed { .. }
                | Effect::RssImportOpml { .. }
                | Effect::RssRefresh { .. } => {
                    if matches!(
                        eff,
                        Effect::RssMarkSeen { .. }
                            | Effect::RssSetFeedsSubscribed { .. }
                            | Effect::RssSubscribe { .. }
                            | Effect::RssImportOpml { .. }
                    ) {
                        dispatched_rss_local_write = true;
                    }
                    if let Some(ref engine) = rss_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::AgentSendMessage { .. }
                | Effect::AgentStopRun { .. }
                | Effect::AgentRetryRun { .. }
                | Effect::AgentContinueRun { .. }
                | Effect::AgentContinueHere { .. }
                | Effect::AgentResolveApproval { .. }
                | Effect::AgentSetChatModel { .. }
                | Effect::AgentDeleteChats { .. }
                | Effect::AgentLoadChat { .. }
                | Effect::AgentSaveSettings { .. }
                | Effect::AgentClearApiKey => {
                    if let Some(ref engine) = agent_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    } else if matches!(
                        eff,
                        Effect::AgentSaveSettings { .. } | Effect::AgentClearApiKey
                    ) {
                        self.state.apply_agent_effect_outcome(
                            Some(eid),
                            false,
                            "Agent engine is not running".into(),
                        );
                    }
                }
                Effect::CustomPanelCoreActionResult { .. } => {
                    if let Some(engine) = custom_panel_engine.clone() {
                        let mail_fence = dispatched_mail_local_write
                            .then(|| mail_engine.clone())
                            .flatten();
                        let notes_fence = dispatched_notes_local_write
                            .then(|| notes_engine.clone())
                            .flatten();
                        let rss_fence = dispatched_rss_local_write
                            .then(|| rss_engine.clone())
                            .flatten();
                        let finish = move |flush_res: Result<(), String>| {
                            let final_eff = match (eff, flush_res) {
                                (
                                    Effect::CustomPanelCoreActionResult { request_id, .. },
                                    Err(err),
                                ) => Effect::CustomPanelCoreActionResult {
                                    request_id,
                                    ok: false,
                                    output_json: serde_json::json!({
                                        "error": format!("Pending local Notes edits failed to flush: {err}")
                                    })
                                    .to_string(),
                                },
                                (other, _) => other,
                            };
                            engine.dispatch_effect(Some(eid), final_eff);
                        };
                        let run_rss = move |flush_res: Result<(), String>| {
                            if let Some(r) = rss_fence {
                                r.after_local_writes_cb(move || finish(flush_res));
                            } else {
                                finish(flush_res);
                            }
                        };
                        match (mail_fence, notes_fence) {
                            (Some(m), Some(n)) => m.after_local_writes(move || {
                                n.after_local_writes(run_rss);
                            }),
                            (Some(m), None) => m.after_local_writes(move || run_rss(Ok(()))),
                            (None, Some(n)) => n.after_local_writes(run_rss),
                            (None, None) => run_rss(Ok(())),
                        }
                    }
                }
                Effect::CustomPanelEvent { .. }
                | Effect::CustomPanelAction { .. }
                | Effect::CustomPanelReload { .. }
                | Effect::CustomPanelSetEnabled { .. }
                | Effect::CustomPanelRollback { .. }
                | Effect::CustomPanelDelete { .. } => {
                    if let Some(ref engine) = custom_panel_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::SyncNow
                | Effect::SyncCreateAccount { .. }
                | Effect::SyncPreviewJoin { .. }
                | Effect::SyncConfirmJoin { .. }
                | Effect::SyncDisconnect
                | Effect::SyncSaveDeviceName { .. }
                | Effect::SyncCopyPairingToken
                | Effect::SyncRotateKey { .. }
                | Effect::SyncRetryQuarantined
                | Effect::SyncShareLocalChat { .. }
                | Effect::SyncImportRebaseBuffer
                | Effect::SyncDiscardRebaseBuffer => {
                    self.dispatch_sync_effect(eid, eff);
                }
                Effect::CopyToClipboard { label, text } => {
                    remaining_host.push(EffectDto {
                        kind: "copyToClipboard".into(),
                        label,
                        text: Some(text),
                        extra: None,
                    });
                }
                Effect::OpenUrl { url } => {
                    if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
                        if let Some(payload) = superapp_mail::parse_mailto_uri(&url) {
                            self.state.open_mailto_draft(payload);
                        }
                    } else {
                        remaining_host.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Open URL".into(),
                            text: Some(url),
                            extra: None,
                        });
                    }
                }
                Effect::PickAttachment { panel_id, draft_id } => {
                    remaining_host.push(EffectDto {
                        kind: "pickAttachment".into(),
                        label: panel_id.to_string(),
                        text: Some(draft_id),
                        extra: None,
                    });
                }
                Effect::SqlLoadTablePage {
                    panel_id,
                    request_id,
                    table_name,
                    offset,
                    limit,
                    order_by,
                    order_desc,
                    filter_text,
                } => {
                    if let Some(db_path) = self.sql_db_path() {
                        self.spawn_sql_table_page_async(
                            db_path,
                            superapp_storage::SqlPageRequest {
                                panel_id,
                                request_id,
                                table_name,
                                offset,
                                limit,
                                order_by,
                                order_desc,
                                filter_text,
                                cancel: None,
                            },
                        );
                    }
                }
                Effect::SqlLoadRowDetail {
                    table_name,
                    row_key,
                    request_id,
                    locator,
                } => {
                    if let Some(db_path) = self.sql_db_path() {
                        self.spawn_sql_row_detail_async(
                            db_path,
                            superapp_storage::SqlRowDetailRequest {
                                table_name,
                                row_key,
                                request_id,
                                locator,
                            },
                        );
                    }
                }
                Effect::FilesListDir {
                    panel_id,
                    request_id,
                    dir,
                } => {
                    if let Some(ref eng) = files_engine {
                        eng.list_dir_async(panel_id, request_id, dir);
                    }
                }
                Effect::FilesLoadCard {
                    panel_id,
                    request_id,
                    path,
                    attachment_meta,
                    existing_fingerprint,
                } => {
                    if let Some(ref eng) = files_engine {
                        eng.load_card_async(
                            panel_id,
                            request_id,
                            path,
                            attachment_meta,
                            existing_fingerprint,
                        );
                    }
                }
                Effect::FilesCompletePath {
                    panel_id,
                    request_id,
                    input,
                } => {
                    if let Some(ref eng) = files_engine {
                        eng.complete_path_async(panel_id, request_id, input);
                    }
                }
                Effect::FilesResolveGoTo {
                    panel_id,
                    request_id,
                    input,
                } => {
                    if let Some(ref eng) = files_engine {
                        eng.resolve_goto_async(panel_id, request_id, input);
                    }
                }
                Effect::FilesClosePdfDoc { doc_id } => {
                    if let Some(ref eng) = files_engine {
                        eng.close_pdf_doc(doc_id);
                    }
                    remaining_host.push(EffectDto {
                        kind: "filesClosePdfDoc".into(),
                        label: doc_id.to_string(),
                        text: None,
                        extra: None,
                    });
                }
                Effect::FilesRunOp {
                    origin_panel_id,
                    origin_path,
                    op,
                } => {
                    if let Some(ref eng) = files_engine {
                        eng.enqueue_op(origin_panel_id, origin_path, op);
                    }
                }
                Effect::FilesCancelRun { run_id } => {
                    if let Some(ref eng) = files_engine {
                        eng.cancel_run(run_id);
                    }
                }
                Effect::FilesUndo { origin_panel_id } => {
                    if let Some(ref eng) = files_engine {
                        eng.undo_async(origin_panel_id);
                    }
                }
                Effect::FilesRedo { origin_panel_id } => {
                    if let Some(ref eng) = files_engine {
                        eng.redo_async(origin_panel_id);
                    }
                }
                Effect::FilesWatchDirs { dirs } => {
                    if let Some(ref eng) = files_engine {
                        eng.set_watched_display_dirs(dirs);
                    }
                }
                Effect::FilesOpenOs {
                    path,
                    is_attachment,
                } => match self.resolve_files_real_path(&path) {
                    Ok(real) => {
                        let mime = superapp_files::path::mime_of_name(
                            real.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("file"),
                        );
                        remaining_host.push(EffectDto {
                            kind: "filesOpenOs".into(),
                            label: mime.to_string(),
                            text: Some(real.to_string_lossy().into_owned()),
                            extra: Some(if is_attachment { "attachment" } else { "file" }.into()),
                        });
                    }
                    Err(err) => {
                        self.state.push_global_alert(
                            format!("Cannot open path: {err}"),
                            Tone::Alert,
                            "Effects",
                            GlobalAlertAction::OpenEffects {
                                focus_effect_id: None,
                            },
                            None,
                        );
                    }
                },
                Effect::FilesRequestStoragePermission => {
                    remaining_host.push(EffectDto {
                        kind: "filesRequestStoragePermission".into(),
                        label: "Grant All files access".into(),
                        text: None,
                        extra: None,
                    });
                }
                Effect::FilesMediaControl {
                    panel_id,
                    media_id,
                    local_path,
                    playing,
                    seek_ms,
                    release,
                } => {
                    let real_str = if local_path.is_empty() {
                        String::new()
                    } else {
                        match self.resolve_files_real_path(&local_path) {
                            Ok(real) => real.to_string_lossy().into_owned(),
                            Err(err) => {
                                self.state.apply_files_media_progress(
                                    PanelId(panel_id),
                                    false,
                                    0,
                                    None,
                                    None,
                                    Some(format!("Invalid media path: {err}")),
                                );
                                continue;
                            }
                        }
                    };
                    remaining_host.push(EffectDto {
                        kind: "filesMediaControl".into(),
                        label: panel_id.to_string(),
                        text: Some(real_str.clone()),
                        extra: Some(
                            serde_json::json!({
                                "panelId": panel_id,
                                "mediaId": media_id,
                                "localPath": real_str,
                                "playing": playing,
                                "seekMs": seek_ms,
                                "release": release,
                            })
                            .to_string(),
                        ),
                    });
                }
                Effect::FilesAttachPathsToDraft {
                    panel_id,
                    draft_id,
                    paths,
                } => {
                    self.attach_files_paths_to_draft(PanelId(panel_id), &draft_id, paths);
                }
                _ => {}
            }
        }
        self.host_effects.extend(remaining_host);
    }

    fn dispatch_sync_effect(&mut self, eid: u64, eff: Effect) {
        let Some(sync_engine) = self.sync_engine.clone() else {
            self.state.apply_sync_effect_outcome(
                Some(eid),
                false,
                "Device Sync engine is not running".into(),
            );
            return;
        };
        match eff {
            Effect::SyncNow => {
                sync_engine.send(SyncCommand::SyncNow { reply: None });
            }
            Effect::SyncCreateAccount {
                relay_url,
                relay_token_handle,
                device_name,
            } => {
                let relay_access_token =
                    relay_token_handle.and_then(|h| self.sync_secret_vault.take_handle(h));
                sync_engine.send(SyncCommand::CreateAccount {
                    relay_url,
                    relay_access_token,
                    device_name: (!device_name.trim().is_empty()).then_some(device_name),
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncPreviewJoin { token_handle } => {
                let Some(token) = self.sync_secret_vault.peek_handle(token_handle) else {
                    self.state.apply_sync_effect_outcome(
                        Some(eid),
                        false,
                        "Pairing token expired — paste it again to preview".into(),
                    );
                    return;
                };
                sync_engine.send(SyncCommand::PreviewJoin {
                    pairing_token: token,
                    preview_handle: token_handle,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncConfirmJoin {
                token_handle,
                upload_local_chats,
                device_name,
            } => {
                let Some(token) = self.sync_secret_vault.take_handle(token_handle) else {
                    self.state.apply_sync_effect_outcome(
                        Some(eid),
                        false,
                        "Pairing token expired — paste and preview again".into(),
                    );
                    return;
                };
                let mode = if upload_local_chats {
                    SyncJoinMode::UploadLocalChats
                } else {
                    SyncJoinMode::DownloadOnly
                };
                sync_engine.send(SyncCommand::ConfirmJoin {
                    pairing_token: token,
                    mode,
                    device_name: (!device_name.trim().is_empty()).then_some(device_name),
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncDisconnect => {
                sync_engine.send(SyncCommand::Disconnect {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncSaveDeviceName { name } => {
                sync_engine.send(SyncCommand::SaveDeviceName {
                    name,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncCopyPairingToken => {
                // Export token and copy directly to Android's `EXTRA_IS_SENSITIVE` clipboard via
                // JNI on a background thread so plaintext NEVER enters `EffectDto` or `AppSnapshot`!
                let bridge_opt = self.android_creds_bridge.clone();
                let ev_q = Arc::clone(&self.sync_events);
                let wake = Arc::clone(&self.wake_seq);
                std::thread::spawn(move || {
                    let outcome = match sync_engine.export_pairing_token_blocking() {
                        Ok(token) => {
                            let res = match bridge_opt {
                                Some((jvm, bridge)) => {
                                    call_android_copy_sensitive(&jvm, &bridge, &token, 60_000)
                                }
                                None => Err("Android clipboard bridge unavailable".into()),
                            };
                            drop(token); // Immediately zeroize!
                            match res {
                                Ok(()) => (
                                    true,
                                    "Pairing token copied (sensitive · auto-clears in 60s)".into(),
                                ),
                                Err(e) => (false, e),
                            }
                        }
                        Err(e) => (false, e),
                    };
                    ev_q.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(SyncEvent::EffectOutcome {
                            effect_id: eid,
                            ok: outcome.0,
                            detail: outcome.1,
                        });
                    wake.fetch_add(1, Ordering::Release);
                });
            }
            Effect::SyncRotateKey {
                retire_old_account,
                rebase_clocks,
            } => {
                if rebase_clocks {
                    sync_engine.send(SyncCommand::RotateAndRebaseClocks {
                        retire_old_account,
                        effect_id: Some(eid),
                        reply: None,
                    });
                } else {
                    sync_engine.send(SyncCommand::RotateSyncKey {
                        retire_old_account,
                        effect_id: Some(eid),
                        reply: None,
                    });
                }
            }
            Effect::SyncRetryQuarantined => {
                sync_engine.send(SyncCommand::RetryQuarantined {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncShareLocalChat { chat_id } => {
                sync_engine.send(SyncCommand::ShareLocalChat {
                    chat_id,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncImportRebaseBuffer => {
                sync_engine.send(SyncCommand::ImportRebaseBuffer {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncDiscardRebaseBuffer => {
                sync_engine.send(SyncCommand::DiscardRebaseBuffer {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            _ => {}
        }
    }
}

static RUNTIME: OnceLock<Mutex<BridgeRuntime>> = OnceLock::new();
/// Serializes overlapping `nativeInitMail` calls (e.g. Activity recreation on fold/unfold)
/// WITHOUT holding `RUNTIME`, so UI dispatches never block during startup/migration AND two
/// concurrent initializers can never both start engines or run `sweep_interrupted_runs` twice.
static INIT_ENGINES_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn runtime() -> &'static Mutex<BridgeRuntime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(BridgeRuntime::fresh_with_wake(
            1,
            Arc::clone(&GLOBAL_MAIL_WAKE_SEQ),
        ))
    })
}

/// Acquires the runtime mutex, recovering cleanly from poison by resetting `ShellState`
/// and returning a diagnostic notice so a single panic can never crash-loop the process.
pub(crate) fn lock_runtime_with(
    mutex: &Mutex<BridgeRuntime>,
) -> (MutexGuard<'_, BridgeRuntime>, Option<String>) {
    match mutex.lock() {
        Ok(guard) => (guard, None),
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            let next_rev = guard.revision.wrapping_add(1).max(1);
            let prev_engine = guard.engine.clone();
            let prev_notes = guard.notes_engine.clone();
            let prev_notes_events = Arc::clone(&guard.notes_events);
            let prev_calendar = guard.calendar_engine.clone();
            let prev_rss = guard.rss_engine.clone();
            let prev_agent = guard.agent_engine.clone();
            let prev_custom = guard.custom_panel_engine.clone();
            let prev_files = guard.files_engine.clone();
            let prev_posture = guard.viewport_posture.clone();
            let prev_sync = guard.sync_engine.clone();
            let prev_sync_events = Arc::clone(&guard.sync_events);
            let prev_bridge = guard.android_creds_bridge.clone();
            let prev_wake = Arc::clone(&guard.wake_seq);
            let prev_ws_db = guard.workspace_state_db.clone();
            let prev_ws_disabled = guard.workspace_save_disabled;
            let prev_expect_live = guard.expect_live_engines;
            let mut fresh = BridgeRuntime::fresh_with_wake(next_rev, prev_wake);
            // Never reset a production persisted Android workspace to `ShellState::demo()` on
            // mutex poison (which would overwrite the user's saved layout on the next `onPause`!).
            if let Some(db_path) = prev_ws_db {
                match superapp_storage::load_workspace_snapshot_fast(&db_path) {
                    Ok(Some(snap)) => {
                        let (st, host) = ShellState::from_workspace_snapshot(snap, false, true);
                        fresh.state = st;
                        fresh.restored_scrolls = host.panel_scrolls;
                        fresh.restored_editor_cursors = host.editor_cursors;
                        fresh.seed_restored_cameras_from_state();
                        fresh.workspace_state_db = Some(db_path);
                        fresh.workspace_save_disabled = prev_ws_disabled;
                    }
                    Ok(None) => {
                        fresh.state = ShellState::fresh_start(false, true);
                        fresh.workspace_state_db = (!prev_ws_disabled).then_some(db_path);
                        fresh.workspace_save_disabled = prev_ws_disabled;
                    }
                    Err(_) => {
                        fresh.state = ShellState::fresh_start(false, true);
                        fresh.workspace_state_db = None;
                        fresh.workspace_save_disabled = true;
                    }
                }
            } else {
                fresh.workspace_state_db = None;
                fresh.workspace_save_disabled = prev_ws_disabled;
            }
            fresh.expect_live_engines = prev_expect_live;
            fresh.engine = prev_engine;
            fresh.notes_engine = prev_notes;
            fresh.notes_events = prev_notes_events;
            fresh.calendar_engine = prev_calendar;
            fresh.rss_engine = prev_rss;
            fresh.agent_engine = prev_agent;
            fresh.custom_panel_engine = prev_custom;
            fresh.files_engine = prev_files;
            fresh.viewport_posture = prev_posture;
            fresh.sync_engine = prev_sync;
            fresh.sync_events = prev_sync_events;
            fresh.android_creds_bridge = prev_bridge;
            *guard = fresh;
            mutex.clear_poison();
            (
                guard,
                Some("Recovered native runtime after internal error; workspace reset.".into()),
            )
        }
    }
}

pub(crate) fn serialize_and_clear_pending(
    rt: &mut BridgeRuntime,
    last_error: Option<String>,
) -> Result<String, String> {
    rt.state.reconcile_panel_approval_alerts();
    rt.sync_open_agent_chats();
    rt.sync_open_rss_state();
    rt.sync_open_custom_panels();
    rt.sync_open_notes();
    rt.state.sync_files_panels();
    if rt.engine.is_some()
        || rt.notes_engine.is_some()
        || rt.calendar_engine.is_some()
        || rt.rss_engine.is_some()
        || rt.agent_engine.is_some()
        || rt.custom_panel_engine.is_some()
        || rt.files_engine.is_some()
        || rt.sync_engine.is_some()
    {
        rt.forward_mail_effects();
    }
    if let Some(media_pid) = rt.state.take_pending_media_toggle() {
        rt.host_effects.push(EffectDto {
            kind: "toggleMedia".into(),
            label: media_pid.0.to_string(),
            text: None,
            extra: None,
        });
    }
    let now_ms = rt.current_now_ms();
    let timer_delay = rt.next_timer_delay_ms(now_ms);
    let mut snap = build_snapshot_with_timer(
        &rt.state,
        rt.revision,
        rt.last_drained_wake_seq,
        timer_delay,
        last_error,
    );
    rt.restored_scrolls
        .retain(|pid, _| rt.state.panels.contains_key(pid));
    rt.restored_editor_cursors
        .retain(|pid, _| rt.state.panels.contains_key(pid));
    let mut stale_camera_lids = Vec::new();
    for (idx, locus) in rt.state.loci.iter().enumerate() {
        if let Some(&(cam_dp, saved_focused, saved_preview, saved_len)) =
            rt.restored_camera_x.get(&locus.id)
        {
            if locus.main.focused_index == saved_focused
                && locus.main.preview_index() == saved_preview
                && locus.main.panels.len() == saved_len
            {
                if let Some(dto_locus) = snap.loci.get_mut(idx) {
                    dto_locus.camera_x_dp = Some(cam_dp);
                }
            } else {
                stale_camera_lids.push(locus.id);
            }
        }
    }
    for lid in stale_camera_lids {
        rt.restored_camera_x.remove(&lid);
    }
    rt.restored_camera_x
        .retain(|lid, _| rt.state.loci.iter().any(|l| l.id == *lid));
    if !rt.restored_scrolls.is_empty() {
        let expected = rt.expected_live_engines();
        for (&pid, saved) in &rt.restored_scrolls {
            if saved.is_default() {
                continue;
            }
            let lists = saved
                .lists
                .iter()
                .map(|(lid, ls)| {
                    (
                        lid.clone(),
                        RestoredListScrollDto {
                            offset_y_dp: ls.offset_y,
                            first_item_index: ls.first_item_index,
                            first_item_offset_dp: ls.first_item_offset,
                        },
                    )
                })
                .collect();
            snap.restored_scrolls.insert(
                pid.0.to_string(),
                RestoredPanelScrollDto {
                    body_y_dp: saved.body_y,
                    at_bottom: saved.at_bottom,
                    lists,
                    content_ready: rt.state.is_panel_content_ready(pid, &expected),
                },
            );
        }
    }
    if !rt.host_effects.is_empty() {
        snap.pending_effects.extend(rt.host_effects.iter().cloned());
    }
    let json = serde_json::to_string(&snap)
        .map_err(|e| format!("failed to serialize AppSnapshot: {e}"))?;
    // Clear pending effects ONLY after JSON serialization succeeds so no effect is lost.
    rt.state.effects.clear_pending();
    rt.host_effects.clear();
    Ok(json)
}

pub fn init_json() -> Result<String, String> {
    let (mut rt, recovery_err) = lock_runtime_with(runtime());
    if rt.drain_mail_into_state() {
        rt.revision = rt.revision.wrapping_add(1);
    }
    serialize_and_clear_pending(&mut rt, recovery_err)
}

/// Initializes the Android runtime against `data_dir/superapp.db`, loading the persisted
/// workspace layout & scroll positions on cold start (or a clean 1-Locus Mail Inbox on first run).
/// If `RUNTIME` is already live in this process (e.g. Activity recreation on fold/unfold), returns
/// the existing live workspace untouched.
pub fn init_workspace_json(data_dir: PathBuf) -> Result<String, String> {
    let mut created_fresh = false;
    let mutex = RUNTIME.get_or_init(|| {
        created_fresh = true;
        Mutex::new(BridgeRuntime::fresh_for_android_dir(
            data_dir.clone(),
            1,
            Arc::clone(&GLOBAL_MAIL_WAKE_SEQ),
        ))
    });
    let (mut rt, recovery_err) = lock_runtime_with(mutex);
    if !created_fresh {
        rt.promote_last_saved_for_activity_recreation();
    }
    if rt.drain_mail_into_state() {
        rt.revision = rt.revision.wrapping_add(1);
    }
    serialize_and_clear_pending(&mut rt, recovery_err)
}

/// Persists workspace layout/scrolls directly without running `serialize_and_clear_pending` (so
/// queued `host_effects` / `last_error` are NEVER dropped) and writes to SQLite off the runtime
/// mutex via the serialized background writer so Android `onPause`/`onDestroy` never ANRs.
pub fn save_workspace_state_json(cmd_json: &str, flush: bool) -> Result<bool, String> {
    let cmd = serde_json::from_str::<CoreCommand>(cmd_json)
        .map_err(|e| format!("invalid SaveWorkspaceState payload: {e}"))?;
    let CoreCommand::SaveWorkspaceState {
        panel_scrolls,
        locus_camera_dp,
        editor_cursors,
    } = cmd
    else {
        return Err("save_workspace_state_json requires SaveWorkspaceState command".into());
    };
    let job = {
        let (mut rt, _) = lock_runtime_with(runtime());
        rt.save_workspace_state(panel_scrolls, locus_camera_dp, editor_cursors)
    };
    if let Some((db_path, snap)) = job {
        let writer = superapp_storage::global_workspace_writer();
        if flush {
            Ok(writer.save_and_wait(db_path, snap, Some(Duration::from_millis(150))))
        } else {
            writer.enqueue(db_path, snap);
            Ok(true)
        }
    } else {
        Ok(false)
    }
}

pub fn dispatch_on_runtime(
    rt: &mut BridgeRuntime,
    cmd_json: &str,
    mut last_error: Option<String>,
) -> Result<String, String> {
    match serde_json::from_str::<CoreCommand>(cmd_json) {
        Ok(CoreCommand::CompleteGmailOAuth { code, state }) => {
            if let Some(engine) = rt.engine.clone() {
                engine.complete_android_gmail_oauth(code, state);
            }
            if rt.drain_mail_into_state() {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::SaveWorkspaceState {
            panel_scrolls,
            locus_camera_dp,
            editor_cursors,
        }) => {
            if let Some((db_path, snap)) =
                rt.save_workspace_state(panel_scrolls, locus_camera_dp, editor_cursors)
            {
                superapp_storage::global_workspace_writer().save_and_wait(
                    db_path,
                    snap,
                    Some(Duration::from_secs(5)),
                );
            }
        }
        Ok(CoreCommand::ConsumeRestoredScroll {
            panel_id,
            body,
            list_id,
        }) => {
            rt.consume_restored_scroll(PanelId(panel_id), body, list_id.as_deref());
            rt.revision = rt.revision.wrapping_add(1);
        }
        Ok(CoreCommand::PollMailEvents) => {
            if rt.drain_mail_into_state() {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::SetViewportPosture { posture }) => {
            let norm = if posture == "fold_cover" {
                "fold_cover"
            } else {
                "fold_inner"
            };
            if rt.viewport_posture != norm {
                rt.viewport_posture = norm.to_string();
                rt.sync_open_custom_panels();
            }
            if rt.drain_mail_into_state() {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::FilesStoragePermissionChanged { granted }) => {
            if let Some(ref eng) = rt.files_engine {
                eng.set_storage_permission_granted(granted);
            }
            rt.state.set_files_storage_permission(granted);
            rt.revision = rt.revision.wrapping_add(1);
        }
        Ok(CoreCommand::SetWindowActive { active }) => {
            let prev = rt.window_active;
            rt.window_active = active;
            let now_ms = rt.current_now_ms();
            let mut changed = active != prev;
            if !active {
                rt.state.pause_auto_read_dwell();
                // Immediately dispatch pending effects and flush dirty draft & note edits when
                // backgrounded/unfocused so a quick Home press right after creating/typing never
                // loses user edits!
                if rt.state.enqueue_dirty_draft_autosaves() > 0 {
                    changed = true;
                }
                rt.forward_mail_effects();
                if let Some(ref notes) = rt.notes_engine
                    && let Err(err) =
                        notes.flush_blocking_for_pause(std::time::Duration::from_secs(2))
                {
                    last_error = Some(format!("Notes pause flush warning: {err}"));
                }
                if rt.drain_mail_into_state_at(now_ms, false) {
                    changed = true;
                }
            } else if !prev {
                rt.state.schedule_auto_read_dwell(now_ms);
                if let Some(ref sync) = rt.sync_engine {
                    sync.kick();
                }
                if rt.drain_mail_into_state_at(now_ms, true) {
                    changed = true;
                }
            }
            if changed {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::Tick {
            now_ms,
            window_active,
        }) => {
            let prev_active = rt.window_active;
            rt.window_active = window_active;
            #[cfg(feature = "test-harness")]
            let eval_now = match now_ms {
                Some(ms) => {
                    rt.test_clock_ms = Some(ms);
                    ms
                }
                None => rt.current_now_ms(),
            };
            #[cfg(not(feature = "test-harness"))]
            let eval_now = {
                let _ = now_ms;
                rt.current_now_ms()
            };
            if !window_active {
                rt.state.pause_auto_read_dwell();
            } else if !prev_active {
                rt.state.schedule_auto_read_dwell(eval_now);
            }
            if rt.drain_mail_into_state_at(eval_now, window_active) {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(cmd) => {
            let marks_draft_dirty = matches!(
                cmd,
                CoreCommand::SetFormField { .. }
                    | CoreCommand::SelectFormOption { .. }
                    | CoreCommand::ToggleFormField { .. }
                    | CoreCommand::EditPanelText { .. }
                    | CoreCommand::EditFocusedText { .. }
                    | CoreCommand::AddDraftAttachment { .. }
                    | CoreCommand::RemoveDraftAttachment { .. }
            );
            let fts_panel_id = match &cmd {
                CoreCommand::SetListFilter { panel_id, .. }
                | CoreCommand::ClearListFilter { panel_id, .. }
                | CoreCommand::InsertListTag { panel_id, .. }
                | CoreCommand::CalendarSetFilter { panel_id, .. } => Some(PanelId(*panel_id)),
                _ => None,
            };
            let inspect_live_pill_key = match &cmd {
                CoreCommand::InspectLivePill { kind, arg } => {
                    Some(superapp_core::PanelKey::new(kind.clone(), arg.clone()))
                }
                _ => None,
            };
            let invalidates_live_preview = matches!(
                cmd,
                CoreCommand::InspectFrozenPill { .. } | CoreCommand::SetOverlay { .. }
            );
            let prev_focused = rt.state.focused_panel_id();
            let now_ms = rt.current_now_ms();
            rt.state.note_user_interaction(now_ms);
            // Intercept sensitive `system.sync` form fields (`pairing_token`, `relay_token`)
            // into process-local `Zeroizing` `SyncSecretVault` so plaintext secrets NEVER enter
            // `ShellState`, `PanelState`, or Android `AppSnapshot` JSON!
            let handled_secret_field = match &cmd {
                CoreCommand::SetFormField {
                    panel_id,
                    field_id,
                    value,
                } if matches!(
                    rt.state.panels.get(&PanelId(*panel_id)).map(|p| &p.state),
                    Some(PanelState::SystemSync { .. })
                ) && matches!(field_id.as_str(), "relay_token" | "pairing_token") =>
                {
                    let (handle, char_len) =
                        rt.sync_secret_vault
                            .set_field_secret(*panel_id, field_id, value.clone());
                    rt.state
                        .set_sync_secret_handle(PanelId(*panel_id), field_id, handle, char_len);
                    true
                }
                CoreCommand::RunPanelAction {
                    panel_id,
                    action_id,
                } if matches!(
                    action_id.as_str(),
                    "sync.cancel_join_preview" | "sync.confirm_disconnect"
                ) =>
                {
                    rt.sync_secret_vault.clear_panel(*panel_id);
                    false
                }
                CoreCommand::ClosePanel { panel_id } => {
                    rt.sync_secret_vault.clear_panel(*panel_id);
                    false
                }
                _ => false,
            };
            if let Some(ref cal) = rt.calendar_engine {
                rt.state.update_calendar_wall_clock(cal.now_ms());
            }
            if !handled_secret_field {
                dispatch::apply_command_at(&mut rt.state, cmd, now_ms);
            }
            if invalidates_live_preview {
                rt.inspect_preview_gen = rt.inspect_preview_gen.wrapping_add(1);
            }
            if let Some(key) = inspect_live_pill_key {
                rt.spawn_live_pill_preview_async(key);
            }
            if rt.state.focused_panel_id() != prev_focused
                && let Some(pid) = rt.state.focused_panel_id()
                && let Some(panel) = rt.state.panels.get(&pid)
                && (panel.key.kind == "sql.tables"
                    || (!rt.state.store.sql_live_mode && panel.key.kind == "sql.query"))
                && let Some(db_path) = rt
                    .agent_engine
                    .as_ref()
                    .map(|e| e.db_path().to_path_buf())
                    .or_else(|| rt.engine.as_ref().map(|e| e.db_path().to_path_buf()))
            {
                rt.spawn_sql_explorer_refresh_async(db_path);
            }
            if rt.window_active {
                rt.state.schedule_auto_read_dwell(now_ms);
            } else {
                rt.state.pause_auto_read_dwell();
            }
            if let Some(pid) = fts_panel_id {
                let eng = rt.engine.clone();
                refresh_mail_fts(&mut rt.state, eng.as_ref(), pid);
                let cal_eng = rt.calendar_engine.clone();
                refresh_calendar_fts(&mut rt.state, cal_eng.as_ref(), pid);
            }
            if marks_draft_dirty {
                rt.state.note_draft_edited(now_ms);
            }
            let active = rt.window_active;
            rt.drain_mail_into_state_at(now_ms, active);
            rt.revision = rt.revision.wrapping_add(1);
        }
        Err(err) => {
            let msg = format!("Invalid CoreCommand JSON: {err}");
            last_error = Some(match last_error {
                Some(prev) => format!("{prev}; {msg}"),
                None => msg,
            });
        }
    }
    serialize_and_clear_pending(rt, last_error)
}

pub fn dispatch_json(cmd_json: &str) -> Result<String, String> {
    let (mut rt, last_error) = lock_runtime_with(runtime());
    dispatch_on_runtime(&mut rt, cmd_json, last_error)
}

fn jni_throw_runtime_exception(env: &mut JNIEnv, message: &str) {
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new("java/lang/RuntimeException", message);
    }
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected native panic".into()
    }
}

fn return_jstring_or_throw(env: &mut JNIEnv, result: Result<String, String>) -> jstring {
    match result {
        Ok(json) => match env.new_string(&json) {
            Ok(s) => s.into_raw(),
            Err(err) => {
                jni_throw_runtime_exception(env, &format!("JNI new_string failed: {err}"));
                std::ptr::null_mut()
            }
        },
        Err(err) => {
            jni_throw_runtime_exception(env, &err);
            std::ptr::null_mut()
        }
    }
}

fn build_android_cred_store(
    jvm: Arc<jni::JavaVM>,
    bridge: Arc<GlobalRef>,
) -> Arc<CallbackCredentialStore> {
    let jvm_g = Arc::clone(&jvm);
    let br_g = Arc::clone(&bridge);
    let jvm_s = Arc::clone(&jvm);
    let br_s = Arc::clone(&bridge);
    let jvm_d = Arc::clone(&jvm);
    let br_d = Arc::clone(&bridge);

    Arc::new(CallbackCredentialStore::new(
        move |key: &str| {
            let mut env = jvm_g
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let res = env
                .call_method(
                    br_g.as_obj(),
                    "getSecret",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore getSecret failed: {e}")
                })?;
            let obj = res.l().map_err(|e| e.to_string())?;
            if obj.is_null() {
                return Ok(None);
            }
            let jstr = JString::from(obj);
            let s: String = env
                .get_string(&jstr)
                .map_err(|e| format!("JNI get_string failed: {e}"))?
                .into();
            Ok(Some(s))
        },
        move |key: &str, value: &str| {
            let mut env = jvm_s
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let jval = env
                .new_string(value)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_s.as_obj(),
                    "setSecret",
                    "(Ljava/lang/String;Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey), JValue::Object(&jval)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore setSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore setSecret commit() returned false".into());
            }
            Ok(())
        },
        move |key: &str| {
            let mut env = jvm_d
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_d.as_obj(),
                    "deleteSecret",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore deleteSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore deleteSecret commit() returned false".into());
            }
            Ok(())
        },
    ))
}

fn build_android_agent_cred_store(
    jvm: Arc<jni::JavaVM>,
    bridge: Arc<GlobalRef>,
    data_dir: PathBuf,
) -> Arc<dyn superapp_agents::AgentCredentialStore> {
    const AGENT_KEY_NAME: &str = "agent.anthropic.api_key";
    let jvm_g = Arc::clone(&jvm);
    let br_g = Arc::clone(&bridge);
    let jvm_s = Arc::clone(&jvm);
    let br_s = Arc::clone(&bridge);
    let jvm_d = Arc::clone(&jvm);
    let br_d = Arc::clone(&bridge);

    Arc::new(CallbackAgentCredentialStore::new(
        "Android Keystore",
        data_dir,
        move || {
            let mut env = jvm_g.attach_current_thread().ok()?;
            let jkey = env.new_string(AGENT_KEY_NAME).ok()?;
            let res = env
                .call_method(
                    br_g.as_obj(),
                    "getSecret",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|_| {
                    let _ = env.exception_clear();
                })
                .ok()?;
            let obj = res.l().ok()?;
            if obj.is_null() {
                return None;
            }
            let jstr = JString::from(obj);
            let s: String = env.get_string(&jstr).ok()?.into();
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        },
        move |value: &str| {
            let mut env = jvm_s
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(AGENT_KEY_NAME)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let jval = env
                .new_string(value.trim())
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_s.as_obj(),
                    "setSecret",
                    "(Ljava/lang/String;Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey), JValue::Object(&jval)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore setSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore setSecret commit() returned false".into());
            }
            Ok(())
        },
        move || {
            let mut env = jvm_d
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(AGENT_KEY_NAME)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_d.as_obj(),
                    "deleteSecret",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore deleteSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore deleteSecret commit() returned false".into());
            }
            Ok(())
        },
    ))
}

fn build_android_sync_cred_store(
    jvm: Arc<jni::JavaVM>,
    bridge: Arc<GlobalRef>,
) -> Arc<dyn superapp_sync::SyncCredentialStore> {
    let jvm_g = Arc::clone(&jvm);
    let br_g = Arc::clone(&bridge);
    let jvm_s = Arc::clone(&jvm);
    let br_s = Arc::clone(&bridge);
    let jvm_d = Arc::clone(&jvm);
    let br_d = Arc::clone(&bridge);

    Arc::new(CallbackSyncCredentialStore::new(
        move |key: &str| {
            let mut env = match jvm_g.attach_current_thread() {
                Ok(e) => e,
                Err(e) => return GetSecretResult::Error(format!("JNI attach failed: {e}")),
            };
            let jkey = match env.new_string(key) {
                Ok(s) => s,
                Err(e) => return GetSecretResult::Error(format!("JNI new_string failed: {e}")),
            };
            let res = match env.call_method(
                br_g.as_obj(),
                "getSecretWithStatus",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&jkey)],
            ) {
                Ok(v) => v,
                Err(e) => {
                    let _ = env.exception_clear();
                    return GetSecretResult::Error(format!(
                        "Android Keystore getSecretWithStatus failed: {e}"
                    ));
                }
            };
            let Ok(obj) = res.l() else {
                return GetSecretResult::Error("getSecretWithStatus returned non-object".into());
            };
            if obj.is_null() {
                return GetSecretResult::NotFound;
            }
            let jstr = JString::from(obj);
            let status: String = match env.get_string(&jstr) {
                Ok(s) => s.into(),
                Err(e) => return GetSecretResult::Error(format!("JNI get_string failed: {e}")),
            };
            if status == "NOT_FOUND" {
                GetSecretResult::NotFound
            } else if let Some(val) = status.strip_prefix("FOUND:") {
                GetSecretResult::Found(Zeroizing::new(val.to_string()))
            } else if let Some(reason) = status.strip_prefix("KEY_INVALIDATED:") {
                GetSecretResult::KeyInvalidated(reason.to_string())
            } else if let Some(err) = status.strip_prefix("ERROR:") {
                GetSecretResult::Error(err.to_string())
            } else {
                GetSecretResult::Error(format!("unexpected keystore status: {status}"))
            }
        },
        move |key: &str, value: &str| {
            let mut env = jvm_s
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let jval = env
                .new_string(value)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_s.as_obj(),
                    "setSecret",
                    "(Ljava/lang/String;Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey), JValue::Object(&jval)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore setSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore setSecret commit() returned false".into());
            }
            Ok(())
        },
        move |key: &str| {
            let mut env = jvm_d
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let ok = env
                .call_method(
                    br_d.as_obj(),
                    "deleteSecret",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore deleteSecret failed: {e}")
                })?
                .z()
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err("Android Keystore deleteSecret commit() returned false".into());
            }
            Ok(())
        },
    ))
}

fn call_android_string_getter(
    jvm: &jni::JavaVM,
    bridge: &GlobalRef,
    method: &str,
) -> Option<String> {
    let mut env = jvm.attach_current_thread().ok()?;
    let res = env
        .call_method(bridge.as_obj(), method, "()Ljava/lang/String;", &[])
        .map_err(|_| {
            let _ = env.exception_clear();
        })
        .ok()?;
    let obj = res.l().ok()?;
    if obj.is_null() {
        return None;
    }
    let jstr = JString::from(obj);
    let s: String = env.get_string(&jstr).ok()?.into();
    (!s.trim().is_empty()).then_some(s)
}

fn call_android_copy_sensitive(
    jvm: &jni::JavaVM,
    bridge: &GlobalRef,
    text: &str,
    clear_after_ms: i64,
) -> Result<(), String> {
    let mut env = jvm
        .attach_current_thread()
        .map_err(|e| format!("JNI attach failed: {e}"))?;
    let jtext = env
        .new_string(text)
        .map_err(|e| format!("JNI new_string failed: {e}"))?;
    let ok = env
        .call_method(
            bridge.as_obj(),
            "copySensitiveText",
            "(Ljava/lang/String;J)Z",
            &[JValue::Object(&jtext), JValue::Long(clear_after_ms)],
        )
        .map_err(|e| {
            let _ = env.exception_clear();
            format!("Android copySensitiveText failed: {e}")
        })?
        .z()
        .map_err(|e| e.to_string())?;
    if !ok {
        return Err("Android clipboard copySensitiveText failed".into());
    }
    Ok(())
}

// =============================================================================
// Panic-Safe JNI Exports (`dev.superapp.v2.CoreBridge`)
// =============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    match catch_unwind(AssertUnwindSafe(init_json)) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!("nativeInit panicked: {}", panic_payload_message(payload));
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInitWorkspace(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
) -> jstring {
    match catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let data: String = env
            .get_string(&data_dir)
            .map_err(|e| format!("bad data_dir: {e}"))?
            .into();
        init_workspace_json(PathBuf::from(data))
    })) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!(
                "nativeInitWorkspace panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInitMail(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    cache_dir: JString,
    gmail_client_id: JString,
    creds_bridge: JObject,
) -> jstring {
    match catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let data: String = env
            .get_string(&data_dir)
            .map_err(|e| format!("bad data_dir: {e}"))?
            .into();
        let cache: String = env
            .get_string(&cache_dir)
            .map_err(|e| format!("bad cache_dir: {e}"))?
            .into();
        let client_id_opt = if gmail_client_id.is_null() {
            None
        } else {
            let s: String = env
                .get_string(&gmail_client_id)
                .map_err(|e| format!("bad gmail_client_id: {e}"))?
                .into();
            (!s.trim().is_empty()).then_some(s)
        };
        let jvm = Arc::new(
            env.get_java_vm()
                .map_err(|e| format!("get_java_vm failed: {e}"))?,
        );
        let bridge_ref = Arc::new(
            env.new_global_ref(creds_bridge)
                .map_err(|e| format!("new_global_ref failed: {e}"))?,
        );
        let creds: Arc<dyn superapp_mail::CredentialStore> =
            build_android_cred_store(Arc::clone(&jvm), Arc::clone(&bridge_ref));
        let data_path = PathBuf::from(&data);
        let cache_path = PathBuf::from(&cache);
        let config =
            MailEngineConfig::android(data_path.clone(), cache_path.clone(), client_id_opt);

        // Serialize overlapping `nativeInitMail` calls on `INIT_ENGINES_LOCK` (NOT `RUNTIME`!)
        // so UI dispatches stay non-blocking while preventing duplicate engine startup / sweeps.
        let _init_guard = INIT_ENGINES_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let (
            need_mail,
            need_cal,
            need_rss,
            need_sync,
            need_agent,
            need_notes,
            need_custom,
            need_files,
            wake_seq,
            sync_events_q,
            notes_events_q,
        ) = {
            let (mut rt, _) = lock_runtime_with(runtime());
            rt.android_creds_bridge = Some((Arc::clone(&jvm), Arc::clone(&bridge_ref)));
            (
                rt.engine.is_none(),
                rt.calendar_engine.is_none(),
                rt.rss_engine.is_none(),
                rt.sync_engine.is_none(),
                rt.agent_engine.is_none(),
                rt.notes_engine.is_none(),
                rt.custom_panel_engine.is_none(),
                rt.files_engine.is_none(),
                Arc::clone(&rt.wake_seq),
                Arc::clone(&rt.sync_events),
                Arc::clone(&rt.notes_events),
            )
        };

        // 0) Start FilesEngine (pure Rust + inotify) BEFORE AgentEngine so `files.*` agent tools
        //    share the exact same `Disk` & live UI refresh handle.
        let active_files_engine: Option<Arc<FilesEngine>> = if need_files {
            let ws = Arc::clone(&wake_seq);
            let feng = FilesEngine::start_real(Arc::new(move || {
                ws.fetch_add(1, Ordering::Release);
            }));
            let trash_ok = feng.disk().trash_supported();
            let granted = feng.is_storage_permission_granted();
            let (mut rt, _) = lock_runtime_with(runtime());
            if rt.files_engine.is_none() {
                rt.files_engine = Some(Arc::clone(&feng));
                rt.state.set_files_live_mode(true, trash_ok, granted);
            }
            rt.files_engine.clone()
        } else {
            let (rt, _) = lock_runtime_with(runtime());
            rt.files_engine.clone()
        };

        // Always clear `expect_live_engines` when `nativeInitMail` exits (success OR error) so any
        // engine that failed to start cannot deadlock `content_ready` / ListView cursor-follow.
        struct ClearExpectLiveOnExit;
        impl Drop for ClearExpectLiveOnExit {
            fn drop(&mut self) {
                if let Some(mutex) = RUNTIME.get() {
                    let (mut rt, _) = lock_runtime_with(mutex);
                    rt.expect_live_engines = false;
                }
            }
        }
        let clear_expect_guard = ClearExpectLiveOnExit;

        // 1) Synchronous startup barrier: ensure unified superapp.db & lossless v2 -> v3 migration
        //    STRICTLY BEFORE starting SyncEngine or AgentEngine!
        let db_path = superapp_storage::ensure_unified_db(&data_path)
            .map_err(|e| format!("ensure_unified_db failed: {e}"))?;
        {
            let (mut rt, _) = lock_runtime_with(runtime());
            if rt.workspace_state_db.is_none() && !rt.workspace_save_disabled {
                rt.workspace_state_db = Some(db_path.clone());
            }
        }
        migrate_agents_schema_at_startup(&db_path, &data_path)
            .map_err(|e| format!("agents v3 migration failed: {e}"))?;

        if need_mail {
            let ws = Arc::clone(&wake_seq);
            let eng = Arc::new(MailEngine::start(
                config,
                Arc::clone(&creds),
                move || {
                    ws.fetch_add(1, Ordering::Release);
                },
            )?);
            // Install MailEngine immediately so an AgentEngine/SyncEngine error never discards Mail!
            let (mut rt, _) = lock_runtime_with(runtime());
            if rt.engine.is_none() {
                rt.engine = Some(eng);
            }
        }

        let active_cal_engine = if need_cal {
            let ws = Arc::clone(&wake_seq);
            let token_manager = {
                let (rt, _) = lock_runtime_with(runtime());
                rt.engine
                    .as_ref()
                    .map(|m| m.token_manager())
                    .unwrap_or_else(|| Arc::new(GoogleTokenManager::new(Arc::clone(&creds))))
            };
            match CalendarEngine::start(
                db_path.clone(),
                token_manager,
                Arc::new(move || {
                    ws.fetch_add(1, Ordering::Release);
                }),
            ) {
                Ok(ceng) => {
                    let ceng = Arc::new(ceng);
                    let (mut rt, _) = lock_runtime_with(runtime());
                    if rt.calendar_engine.is_none() {
                        rt.calendar_engine = Some(Arc::clone(&ceng));
                    }
                    rt.calendar_engine.clone()
                }
                Err(_) => None,
            }
        } else {
            let (rt, _) = lock_runtime_with(runtime());
            rt.calendar_engine.clone()
        };

        // 2) Start SyncEngine BEFORE AgentEngine so `startup_catchup_required` arms the
        //    deferred startup sweep barrier before AgentEngine inspects interrupted runs!
        let mut sync_init_err: Option<String> = None;
        // Fail-closed startup catch-up barrier: read directly from `superapp.db` BEFORE
        // `SyncEngine::start` so a Keystore/startup error on a configured/cloned DB NEVER lets
        // `AgentEngine` sweep a source device's live runs!
        let mut defer_startup_sweep =
            superapp_storage::sync_meta::db_has_configured_sync_account(&db_path);
        let mut active_sync_engine: Option<Arc<SyncEngine>> = None;
        if need_sync {
            let raw_hw = call_android_string_getter(&jvm, &bridge_ref, "getInstallFingerprint")
                .unwrap_or_default();
            let install_fp = hash_install_fingerprint(&raw_hw);
            let dev_name = call_android_string_getter(&jvm, &bridge_ref, "getDeviceDisplayName")
                .unwrap_or_else(|| "Android".into());
            let sync_creds = build_android_sync_cred_store(Arc::clone(&jvm), Arc::clone(&bridge_ref));
            let sync_cfg = SyncEngineConfig::new(db_path.clone(), dev_name, "Android", install_fp);
            let transport = Arc::new(HttpWsTransport::new());
            let ev_q = Arc::clone(&sync_events_q);
            let ws = Arc::clone(&wake_seq);
            match SyncEngine::start(
                sync_cfg,
                sync_creds,
                transport,
                Arc::new(move |ev| {
                    ev_q.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
                    ws.fetch_add(1, Ordering::Release);
                }),
            ) {
                Ok(seng) => {
                    defer_startup_sweep = seng.startup_catchup_required;
                    let seng = Arc::new(seng);
                    let (mut rt, _) = lock_runtime_with(runtime());
                    if rt.sync_engine.is_none() {
                        rt.sync_engine = Some(Arc::clone(&seng));
                    }
                    active_sync_engine = rt.sync_engine.clone();
                }
                Err(err) => {
                    sync_init_err = Some(format!("Device Sync failed to start: {err}"));
                }
            }
        } else {
            let (rt, _) = lock_runtime_with(runtime());
            active_sync_engine = rt.sync_engine.clone();
            if let Some(ref seng) = active_sync_engine {
                defer_startup_sweep = seng.startup_catchup_required;
            }
        }

        // 3) Start AgentEngine AFTER SyncEngine and wire local DB mutations -> `sync_engine.kick()`.
        let mut agent_init_err: Option<String> = None;
        if need_agent {
            let ws = Arc::clone(&wake_seq);
            let agent_creds = build_android_agent_cred_store(jvm, bridge_ref, data_path.clone());
            let mut agent_cfg = AgentEngineConfig::android(data_path.clone(), cache_path);
            agent_cfg.defer_startup_sweep = defer_startup_sweep;
            match AgentEngine::start(agent_cfg, agent_creds, Some(creds), move || {
                ws.fetch_add(1, Ordering::Release);
            }) {
                Ok(aeng) => {
                    if let Some(ref seng) = active_sync_engine {
                        let s = Arc::clone(seng);
                        aeng.set_on_db_mutated(Arc::new(move || s.kick()));
                    }
                    if let Some(ref ceng) = active_cal_engine {
                        aeng.set_calendar_engine(Arc::clone(ceng));
                    }
                    if let Some(ref feng) = active_files_engine {
                        aeng.set_files_engine(Arc::clone(feng));
                    }
                    let aeng = Arc::new(aeng);
                    let adb_path = aeng.db_path().to_path_buf();
                    let (mut rt, _) = lock_runtime_with(runtime());
                    if rt.agent_engine.is_none() {
                        rt.agent_engine = Some(aeng);
                        rt.spawn_sql_explorer_refresh_async(adb_path);
                    }
                }
                Err(err) => {
                    agent_init_err = Some(format!("Agent engine failed to start: {err}"));
                }
            }
        }
        // 4) Start NotesEngine AFTER SyncEngine & AgentEngine, wiring `set_sync_kick` and
        //    `agent_engine.set_notes_engine` so autosaves sync immediately and agents read fresh text!
        let mut notes_init_err: Option<String> = None;
        if need_notes {
            let nev_q = Arc::clone(&notes_events_q);
            let ws = Arc::clone(&wake_seq);
            match NotesEngine::start(db_path.clone(), move |ev| {
                nev_q.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
                ws.fetch_add(1, Ordering::Release);
            }) {
                Ok(neng) => {
                    if let Some(ref seng) = active_sync_engine {
                        let s = Arc::clone(seng);
                        neng.set_sync_kick(Arc::new(move || s.kick()));
                    }
                    let (mut rt, _) = lock_runtime_with(runtime());
                    rt.state.enter_notes_live_mode();
                    if let Some(ref aeng) = rt.agent_engine {
                        aeng.set_notes_engine(Arc::clone(&neng));
                    }
                    if let Some(ref ceng) = rt.custom_panel_engine {
                        let n = Arc::clone(&neng);
                        ceng.set_before_sql_hook(Arc::new(move || {
                            n.flush_blocking(std::time::Duration::from_secs(2))
                        }));
                    }
                    if rt.notes_engine.is_none() {
                        rt.notes_engine = Some(neng);
                    }
                }
                Err(err) => {
                    notes_init_err = Some(format!("Notes engine failed to start: {err}"));
                }
            }
        }
        let (started_rss, rss_start_err) = if need_rss {
            let ws = Arc::clone(&wake_seq);
            let rss_cfg = RssEngineConfig::new(data_path.clone());
            let sync_dirty = active_sync_engine.as_ref().map(|s| {
                let s_c = Arc::clone(s);
                Arc::new(move || s_c.kick()) as Arc<dyn Fn() + Send + Sync>
            });
            match RssEngine::start(
                rss_cfg,
                Arc::new(move || {
                    ws.fetch_add(1, Ordering::Release);
                }),
                sync_dirty,
            ) {
                Ok(eng) => (Some(Arc::new(eng)), None),
                Err(err) => (None, Some(format!("RSS engine failed to start: {err}"))),
            }
        } else {
            (None, None)
        };
        let (started_custom, custom_start_err) = if need_custom {
            let ws = Arc::clone(&wake_seq);
            let cp_cfg = CustomPanelConfig::android(data_path);
            match CustomPanelEngine::start(cp_cfg, move || {
                ws.fetch_add(1, Ordering::Release);
            }) {
                Ok(eng) => (Some(Arc::new(eng)), None),
                Err(err) => (
                    None,
                    Some(format!("Custom panels engine failed to start: {err}")),
                ),
            }
        } else {
            (None, None)
        };

        // Disarm drop guard right before acquiring the final lock and clear `expect_live_engines`
        // directly under the lock so we never recursively re-lock on drop.
        std::mem::forget(clear_expect_guard);
        let (mut rt, recovery_err) = lock_runtime_with(runtime());
        rt.expect_live_engines = false;
        if let Some(err) = sync_init_err {
            rt.state.apply_sync_effect_outcome(None, false, err);
        }
        if let Some(err) = agent_init_err {
            rt.state.apply_agent_effect_outcome(None, false, err);
        }
        if let Some(err) = notes_init_err {
            rt.state.apply_notes_effect_outcome(0, false, err);
        }
        if rt.rss_engine.is_none()
            && let Some(reng) = started_rss
        {
            if let Some(ref aeng) = rt.agent_engine {
                aeng.set_rss_engine(Arc::clone(&reng));
            }
            if let Some(ref ceng) = rt.custom_panel_engine {
                let rss_c = Arc::clone(&reng);
                ceng.set_before_sql_read_fence(Arc::new(move || {
                    rss_c.after_local_writes_blocking();
                }));
            }
            rt.state.enable_live_rss();
            rt.rss_engine = Some(reng);
        }
        if let Some(err) = rss_start_err {
            rt.state.apply_rss_effect_outcome(None, false, err);
        }
        if rt.custom_panel_engine.is_none()
            && let Some(ceng) = started_custom
        {
            if let Some(ref neng) = rt.notes_engine {
                let n = Arc::clone(neng);
                ceng.set_before_sql_hook(Arc::new(move || {
                    n.flush_blocking(std::time::Duration::from_secs(2))
                }));
            }
            if let Some(ref reng) = rt.rss_engine {
                let rss_c = Arc::clone(reng);
                ceng.set_before_sql_read_fence(Arc::new(move || {
                    rss_c.after_local_writes_blocking();
                }));
            }
            rt.custom_panel_engine = Some(ceng);
        }
        if let Some(err) = custom_start_err {
            rt.state.apply_custom_panel_effect_outcome(None, false, err);
        }
        if rt.drain_mail_into_state() {
            rt.revision = rt.revision.wrapping_add(1);
        }
        serialize_and_clear_pending(&mut rt, recovery_err)
    })) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!(
                "nativeInitMail panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeMailWakeSeq(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    GLOBAL_MAIL_WAKE_SEQ.load(Ordering::Acquire) as jlong
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeSaveWorkspaceState(
    mut env: JNIEnv,
    _class: JClass,
    payload_json: JString,
    flush: jboolean,
) -> jboolean {
    if payload_json.is_null() {
        return JNI_FALSE;
    }
    let payload: String = match env.get_string(&payload_json) {
        Ok(s) => s.into(),
        Err(_) => return JNI_FALSE,
    };
    let should_flush = flush != JNI_FALSE;
    match catch_unwind(AssertUnwindSafe(|| {
        save_workspace_state_json(&payload, should_flush)
    })) {
        Ok(Ok(true)) => JNI_TRUE,
        _ => JNI_FALSE,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeDispatch(
    mut env: JNIEnv,
    _class: JClass,
    command_json: JString,
) -> jstring {
    if command_json.is_null() {
        jni_throw_runtime_exception(&mut env, "nativeDispatch received null command_json");
        return std::ptr::null_mut();
    }
    let cmd: String = match env.get_string(&command_json) {
        Ok(s) => s.into(),
        Err(err) => {
            jni_throw_runtime_exception(&mut env, &format!("JNI get_string failed: {err}"));
            return std::ptr::null_mut();
        }
    };
    match catch_unwind(AssertUnwindSafe(|| dispatch_json(&cmd))) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!(
                "nativeDispatch panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

/// Validates a media URL through the shared Rust SSRF-guarded local Range proxy (DNS-pinned
/// across every redirect hop, blocking private/loopback/metadata IPs and unguardable HLS/DASH
/// playlists) and returns `"ok:<127.0.0.1 proxy URL>"` or `"err:<reason>"` for Android `MediaPlayer`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativePrepareMediaProxyUrl(
    mut env: JNIEnv,
    _class: JClass,
    raw_url: JString,
) -> jstring {
    if raw_url.is_null() {
        return return_jstring_or_throw(&mut env, Ok("err:Empty media URL".into()));
    }
    let url: String = match env.get_string(&raw_url) {
        Ok(s) => s.into(),
        Err(err) => {
            return return_jstring_or_throw(
                &mut env,
                Ok(format!("err:Invalid media URL string: {err}")),
            );
        }
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(sanitized) = superapp_rich_html::html::policy::sanitize_media_url(url.trim(), None)
        else {
            return "err:Unsupported or unsafe media URL scheme".to_string();
        };
        let proxy = match superapp_rich_html::media_proxy::GuardedMediaProxy::global() {
            Ok(p) => p,
            Err(e) => return format!("err:Media proxy unavailable: {e}"),
        };
        match proxy.prepare_stream_url_blocking(&sanitized) {
            Ok(proxy_url) => format!("ok:{proxy_url}"),
            Err(e) => format!("err:Blocked media URL: {e}"),
        }
    }))
    .unwrap_or_else(|_| "err:Media URL proxy preparation failed".to_string());
    return_jstring_or_throw(&mut env, Ok(result))
}

/// Revokes a previously prepared local media proxy URL so any in-flight upstream stream for a
/// paused/released Android `MediaPlayer` slot is cancelled immediately.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeRevokeMediaProxyUrl(
    mut env: JNIEnv,
    _class: JClass,
    proxy_url: JString,
) {
    if proxy_url.is_null() {
        return;
    }
    let Ok(url) = env.get_string(&proxy_url) else {
        return;
    };
    let url_str: String = url.into();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Ok(proxy) = superapp_rich_html::media_proxy::GuardedMediaProxy::global() {
            proxy.revoke_stream_url(&url_str);
        }
    }));
}

/// Renders one PDF page from `FilesEngine::pdf_cache()` into a compact big-endian binary buffer:
/// `[width: u32 BE][height: u32 BE][links_json_len: u32 BE][links_json UTF-8][rgba: w*h*4]`
/// so Android Compose builds a native `Bitmap` off the UI thread with ZERO Base64 in `AppSnapshot`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeRenderPdfPage(
    mut env: JNIEnv,
    _class: JClass,
    doc_id: jlong,
    page_index: jint,
    target_width_px: jint,
) -> jbyteArray {
    let result = catch_unwind(AssertUnwindSafe(|| -> Option<Vec<u8>> {
        if doc_id <= 0 || page_index < 0 || target_width_px <= 0 {
            return None;
        }
        let pdf_cache = {
            let (rt, _) = lock_runtime_with(runtime());
            rt.files_engine
                .as_ref()
                .map(|e| Arc::clone(e.pdf_cache()))?
        };
        let page = pdf_cache
            .render_page(
                doc_id as u64,
                page_index as usize,
                (target_width_px as u32).clamp(128, 2048),
            )
            .ok()?;
        let links_json = serde_json::to_vec(&page.links).unwrap_or_else(|_| b"[]".to_vec());
        let mut out = Vec::with_capacity(12 + links_json.len() + page.rgba.len());
        out.extend_from_slice(&page.width.to_be_bytes());
        out.extend_from_slice(&page.height.to_be_bytes());
        out.extend_from_slice(&(links_json.len() as u32).to_be_bytes());
        out.extend_from_slice(&links_json);
        out.extend_from_slice(&page.rgba);
        Some(out)
    }));
    match result {
        Ok(Some(bytes)) => match env.byte_array_from_slice(&bytes) {
            Ok(arr) => arr.into_raw(),
            Err(_) => std::ptr::null_mut(),
        },
        Ok(None) => std::ptr::null_mut(),
        Err(payload) => {
            let msg = format!(
                "nativeRenderPdfPage panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

/// Extracts selectable text from one PDF page (`FilesEngine::pdf_cache()`) for Android copy.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeCopyPdfPageText(
    mut env: JNIEnv,
    _class: JClass,
    doc_id: jlong,
    page_index: jint,
) -> jstring {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        if doc_id <= 0 || page_index < 0 {
            return Ok(String::new());
        }
        let pdf_cache = {
            let (rt, _) = lock_runtime_with(runtime());
            rt.files_engine
                .as_ref()
                .map(|e| Arc::clone(e.pdf_cache()))
        };
        let Some(pdf_cache) = pdf_cache else {
            return Ok(String::new());
        };
        let tp = pdf_cache
            .text_page(doc_id as u64, page_index as usize)
            .map_err(|e| format!("PDF text error: {e}"))?;
        Ok(tp.text.clone())
    }));
    match result {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!(
                "nativeCopyPdfPageText panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}
