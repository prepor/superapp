//! Main Superapp v2 Desktop Shell (GPUI).
//!
//! - No top bar (workspace runs edge-to-edge from top of display down to Shared Footer)
//! - Anonymous Loci (no names — identified spatially by their live panels & index)
//! - Zero macOS system beeps (every handled keystroke calls `cx.stop_propagation()`)
//! - TRUE continuous live-panel Overview zoom-out: ONE unified workspace renderer
//!   scales THE EXACT SAME live panels in place from 1:1 down to zoomed-out lanes,
//!   while sibling Loci glide smoothly into view from above and below.

mod actions;
mod agent_host;
mod bench;
mod calendar_host;
mod custom_panel_host;
pub mod deps;
mod files_host;
mod footer;
mod input;
mod mail_host;
mod metrics;
mod notes_host;
mod rss_host;
mod sidebar;
pub mod smoke;
mod sync_host;
mod terminal_host;
mod workspace;
mod workspace_host;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, Context, EntityInputHandler, FocusHandle, Focusable, Menu, MouseButton,
    Pixels, Point, ScrollHandle, ScrollStrategy, Subscription, Task, UTF16Selection,
    UniformListScrollHandle, Window, div, point, prelude::*, px,
};
use superapp_core::{
    Brick, FooterSnapshot, HierarchyId, LocusId, OverlayMode, PanelId, PanelView, ShellState,
    Spring,
};

use crate::macos_media::MacMediaSession;
use crate::overlays::{
    CachedLauncherRow, build_cached_launcher_rows, render_context_inspector, render_help_overlay,
    render_history_overlay, render_launcher, render_locus_switcher,
};
use crate::render_calendar::{CalendarInteractionState, SharedCalendarInteraction};
use crate::render_files::DesktopViewerCache;
use crate::render_rich::CopiedCodeBlock;
use crate::selectable::{SharedSelection, TextSelectionState};
use crate::text_input::{SharedCursor, TextCursorState};
use crate::theme::{FONT_SANS, Theme};

use self::deps::{AnimMode, OsHooks, ShellDeps};
use self::metrics::AnimMetrics;

/// Single-row Shared Footer bar height (the ONLY persistent bar in the entire app).
pub(super) const FOOTER_HEIGHT: f32 = 42.0;

/// Hold delay before revealing the `Ctrl+Tab` selector HUD (matches macOS `Cmd+Tab`:
/// a quick single `Ctrl+Tab` + release switches instantly with ZERO HUD flash!).
pub(super) const SWITCHER_HUD_DELAY_MS: u64 = 180;

/// Active drag-to-seek gesture state on a media viewer scrub rail.
#[derive(Clone, Copy, Debug)]
pub(super) struct ActiveMediaScrub {
    pub(super) panel_id: PanelId,
    pub(super) track_left_x: f32,
    pub(super) track_width: f32,
    pub(super) duration_ms: u64,
    pub(super) last_seek_ms: u64,
    pub(super) last_dispatched_at: Instant,
}

/// Active click-and-drag pan gesture state on a zoomed image viewer.
#[derive(Clone, Copy, Debug)]
pub(super) struct ActiveImagePan {
    pub(super) panel_id: PanelId,
    pub(super) start_x: f32,
    pub(super) start_y: f32,
    pub(super) origin_offset_x: f32,
    pub(super) origin_offset_y: f32,
}

/// Per-panel scroll anchor state for `Brick::Conversation` (Agents chat) bottom autoscroll.
#[derive(Clone, Debug)]
pub(super) struct AgentScrollState {
    last_content_sig: u64,
    last_layout_key: (i32, i32),
    at_bottom: bool,
    last_offset_y: f32,
    measured: bool,
    scrolled_to_bottom_last_frame: bool,
}

pub struct SuperappShell {
    pub(super) state: ShellState,
    pub(super) focus_handle: FocusHandle,
    pub(super) selection: SharedSelection,
    pub(super) editing_panel: Option<PanelId>,
    pub(super) active_form_field: Option<(PanelId, String)>,
    pub(super) active_custom_input_gen: Option<u64>,
    pub(super) editor_cursor: SharedCursor,
    pub(super) filter_cursor: SharedCursor,
    pub(super) form_cursor: SharedCursor,
    pub(super) path_bar_cursor: SharedCursor,
    pub(super) launcher_cursor: SharedCursor,
    pub(super) terminal_find_cursor: SharedCursor,
    pub(super) calendar_interaction: SharedCalendarInteraction,
    pub(super) mail_engine: Option<Arc<superapp_mail::MailEngine>>,
    pub(super) notes_engine: Option<Arc<superapp_notes::NotesEngine>>,
    pub(super) calendar_engine: Option<Arc<superapp_calendar::CalendarEngine>>,
    pub(super) rss_engine: Option<Arc<superapp_rss::RssEngine>>,
    pub(super) agent_engine: Option<Arc<superapp_agents::AgentEngine>>,
    #[cfg(target_os = "macos")]
    pub(super) secret_vault: Option<Arc<superapp_storage::SecretVault>>,
    pub(super) custom_panel_engine: Option<Arc<superapp_custom_panels::CustomPanelEngine>>,
    pub(super) sync_engine: Option<Arc<superapp_sync::SyncEngine>>,
    pub(super) files_engine: Option<Arc<superapp_files::FilesEngine>>,
    pub(super) viewer_cache: RefCell<DesktopViewerCache>,
    pub(super) active_media: Option<MacMediaSession>,
    pub(super) media_open_gen: u64,
    pub(super) opus_decode_in_flight: Option<u64>,
    pub(super) opus_decode_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub(super) pending_opus_play: Option<files_host::PendingOpusPlay>,
    pub(super) cloud_mat_in_flight: Option<u64>,
    pub(super) cloud_mat_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub(super) pending_cloud_play: Option<files_host::PendingCloudPlay>,
    pub(super) image_decode_active: bool,
    pub(super) pdf_render_active: bool,
    pub(super) pdf_render_gen: u64,
    pub(super) pdf_pointer_gen: u64,
    pub(super) pdf_copy_gen: u64,
    pub(super) pdf_copy_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub(super) last_pdf_scroll_seq: HashMap<PanelId, u64>,
    pub(super) sync_secret_vault: Arc<superapp_sync::SyncSecretVault>,
    pub(super) terminal_manager: Option<Arc<superapp_terminal::TerminalManager>>,
    pub(super) terminal_panel_map: Arc<std::sync::RwLock<HashMap<u64, String>>>,
    pub(super) terminal_views: RefCell<HashMap<PanelId, crate::render_terminal::SharedTerminalViewState>>,
    pub(super) terminal_ime_marked: Option<String>,
    pub(super) last_focused_terminal_session: Option<String>,
    pub(super) media: crate::media_player::MediaCoordinator,
    pub(super) os_hooks: Arc<dyn OsHooks>,
    pub(super) anim_mode: AnimMode,
    pub(super) clock_base: Instant,
    pub(super) window_active: bool,
    pub(super) timer_generation: u64,
    pub(super) scheduled_timer_deadline_ms: Option<u64>,
    pub(super) _core_timer_task: Option<Task<()>>,
    pub(super) _mail_host_task: Option<Task<()>>,
    pub(super) _notes_host_task: Option<Task<()>>,
    pub(super) _calendar_host_task: Option<Task<()>>,
    pub(super) _rss_host_task: Option<Task<()>>,
    pub(super) _media_tick_task: Option<Task<()>>,
    pub(super) _agent_host_task: Option<Task<()>>,
    pub(super) _custom_panel_host_task: Option<Task<()>>,
    pub(super) _sync_host_task: Option<Task<()>>,
    pub(super) _terminal_host_task: Option<Task<()>>,
    pub(super) _files_host_task: Option<Task<()>>,
    pub(super) _media_pump_task: Option<Task<()>>,
    pub(super) _paused_seek_refresh_task: Option<Task<()>>,
    pub(super) _pinch_host_task: Option<Task<()>>,
    pub(super) _pinch_commit_task: Option<Task<()>>,
    pub(super) pinch_commit_gen: u64,
    pub(super) active_media_scrub: Option<ActiveMediaScrub>,
    pub(super) active_image_pan: Option<ActiveImagePan>,
    pub(super) _clipboard_clear_task: Option<Task<()>>,
    pub(super) _sql_refresh_task: Option<Task<()>>,
    pub(super) sql_refresh_in_flight: bool,
    pub(super) sql_page_tasks: HashMap<u64, (u64, std::sync::Arc<std::sync::atomic::AtomicBool>, Task<()>)>,
    pub(super) sql_row_tasks: HashMap<(String, String), (u64, Task<()>)>,
    pub(super) sql_row_gen: u64,
    pub(super) _inspect_preview_task: Option<Task<()>>,
    pub(super) inspect_preview_gen: u64,
    pub(super) _terminal_copy_task: Option<Task<()>>,
    pub(super) terminal_copy_gen: u64,
    pub(super) copied_code_block: Option<CopiedCodeBlock>,
    pub(super) copied_code_gen: u64,
    pub(super) _copied_code_task: Option<Task<()>>,
    pub(super) pressed_copy_button: bool,
    pub(super) last_open_agent_chats: Vec<String>,
    pub(super) last_open_notes: Vec<String>,
    pub(super) saved_editor_cursors: HashMap<PanelId, TextCursorState>,
    pub(super) caret_scroll_epoch: u64,
    pub(super) caret_scrolled_epoch: Rc<Cell<u64>>,
    pub(super) last_open_rss_filters: Vec<String>,
    pub(super) last_open_rss_articles: Vec<String>,
    pub(super) last_visible_media: Rc<RefCell<std::collections::HashSet<crate::media_player::MediaKey>>>,
    pub(super) last_custom_panel_mounts: Vec<superapp_core::CustomPanelMountSpec>,
    pub(super) last_filter_focused_panel: Option<PanelId>,
    pub(super) last_path_bar_key: Option<(PanelId, u8)>,
    pub(super) text_kill_ring: String,
    pub(super) last_viewport_width: f32,
    pub(super) last_viewport_height: f32,
    pub(super) measured_footer_height: Rc<Cell<f32>>,
    pub(super) overview_spring: Spring,
    pub(super) overview_scroll_y: f32,
    pub(super) sidebar_spring: Spring,
    pub(super) sidebar_depth_spring: Spring,
    pub(super) sidebar_tab_spring: Spring,
    pub(super) camera_spring: Spring,
    /// True when a focus/camera pan was deferred (or an in-flight camera glide was paused) while
    /// a link press/drag was active so the link never slides out from under the pointer.
    pub(super) deferred_camera_pan: bool,
    pub(super) last_active_locus_id: LocusId,
    pub(super) last_sidebar_hierarchy_id: Option<HierarchyId>,
    pub(super) last_focus_context: (LocusId, Option<PanelId>, OverlayMode, bool),
    pub(super) last_frame_at: Instant,
    pub(super) was_animating: bool,
    pub(super) perf_log: bool,
    metrics: AnimMetrics,
    /// Per-state cached `PanelView`s (cleared on content state mutation; reused across animation frames).
    pub(super) view_cache: RefCell<HashMap<PanelId, Rc<PanelView>>>,
    pub(super) footer_cache: RefCell<Option<Rc<FooterSnapshot>>>,
    /// Cached Launcher results + precomputed fuzzy highlight ranges keyed by `launcher_query`
    /// (cleared whenever `state_dirty` fires; reused across hover, arrows, scroll & cursor blink).
    pub(super) launcher_cache: RefCell<Option<(String, Rc<Vec<CachedLauncherRow>>)>>,
    pub(super) state_dirty: bool,
    /// Suppresses stale row hover styling while navigating by keyboard until the pointer actually moves.
    pub(super) pointer_hover_enabled: bool,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    pub(super) help_scroll: ScrollHandle,
    pub(super) help_query: String,
    pub(super) help_cursor: SharedCursor,
    pub(super) context_scroll: ScrollHandle,
    pub(super) launcher_scroll: ScrollHandle,
    pub(super) history_scroll: ScrollHandle,
    pub(super) panel_scrolls: RefCell<HashMap<PanelId, ScrollHandle>>,
    pub(super) list_scrolls: RefCell<HashMap<(PanelId, String), UniformListScrollHandle>>,
    pub(super) agent_scroll_state: RefCell<HashMap<PanelId, AgentScrollState>>,
    pub(super) history_selected: usize,
    /// Delayed HUD reveal so a quick `Ctrl+Tab` tap switches instantly with zero popup flash.
    pub(super) switcher_hud_visible: bool,
    pub(super) switcher_generation: u64,
    pub(super) switcher_return_to_overview: bool,
    pub(super) last_menu_bar_key: Option<(String, String)>,
    /// Horizontal trackpad swipe / `Shift+Wheel` gesture state over Sidebar (steps parent <-> child once per swipe).
    pub(super) sidebar_hscroll_accum: f32,
    pub(super) sidebar_hscroll_locked: bool,
    pub(super) sidebar_hscroll_in_momentum: bool,
    pub(super) sidebar_hscroll_last_at: Instant,
    /// Two-stage cancelable quit escalation (`Cmd+Q` / `Effect::QuitApp`):
    /// - 1st failure: prompts pressing `Cmd+Q` again within 5 s to attempt local recovery journal + quit.
    /// - 2nd failure (both DB and recovery file failed, e.g. full/read-only disk): does NOT quit;
    ///   prompts pressing `Cmd+Q` again within 8 s to explicitly discard unsaved edits and quit.
    pub(super) quit_retry_stage: Option<(notes_host::QuitRetryStage, Instant)>,
    /// Set once `flush_notes_on_quit` has already cleanly flushed or written the local recovery
    /// journal so `on_app_quit` skips a redundant second shutdown wait.
    pub(super) notes_quit_completed: bool,
    pub(super) workspace_state_db: Option<std::path::PathBuf>,
    pending_scroll_restores:
        RefCell<HashMap<PanelId, workspace_host::PendingDesktopScroll>>,
    pub(super) workspace_save_scheduled: bool,
    pub(super) _workspace_save_task: Option<Task<()>>,
    pub(super) workspace_saved_on_quit: bool,
    #[cfg(feature = "test-harness")]
    pub(super) test_expected_live_engines: Option<superapp_core::LiveEnginesExpected>,
    pub(super) _window_activation_sub: Subscription,
    pub(super) _app_quit_sub: Subscription,
}

impl SuperappShell {
    pub fn new_with_options(
        window: &mut Window,
        cx: &mut Context<Self>,
        bench_overview: bool,
        bench_sidebar: bool,
        perf_log: bool,
    ) -> Self {
        Self::new_with_deps(
            window,
            cx,
            ShellDeps::production(bench_overview, bench_sidebar, perf_log),
        )
    }

    pub fn new_with_deps(
        window: &mut Window,
        cx: &mut Context<Self>,
        deps: ShellDeps,
    ) -> Self {
        crate::fonts::register_terminal_fonts(cx);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let ShellDeps {
            initial_state: mut state,
            restored_host,
            workspace_state_db,
            #[cfg(feature = "test-harness")]
            test_expected_live_engines,
            mail_mode,
            notes_mode,
            calendar_mode,
            rss_mode,
            agent_mode,
            custom_panel_mode,
            sync_mode,
            terminal_mode,
            files_mode,
            os_hooks,
            anim_mode,
            bench_overview,
            bench_sidebar,
            perf_log,
        } = deps;
        let vw: f32 = window.viewport_size().width.into();
        let vh: f32 = window.viewport_size().height.into();
        let vw = if vw > 200.0 { vw } else { 1440.0 };
        let vh = if vh > 200.0 { vh } else { 900.0 };
        let cam = if state.is_restored_from_snapshot() {
            let clamped = state.compute_layout(vw, false).camera_x;
            state.current_locus_mut().camera_x = clamped;
            clamped
        } else {
            state.ensure_focus_visible(vw)
        };
        let initial_locus_id = state.current_locus().id;
        let initial_focused_pid = state.focused_panel_id();
        let initial_sidebar = if state.current_locus().sidebar_open {
            1.0
        } else {
            0.0
        };
        let initial_sb_tab = state.current_locus().active_sidebar as f32;
        let initial_sb_hid = state
            .current_locus()
            .active_sidebar_hierarchy()
            .map(|h| h.id);
        let initial_sb_depth = state
            .current_locus()
            .active_sidebar_hierarchy()
            .map(|h| h.focused_index as f32)
            .unwrap_or(0.0);

        if bench_overview {
            bench::spawn_overview_bench(cx);
        } else if bench_sidebar {
            bench::spawn_sidebar_bench(cx);
        }

        let initial_window_active = window.is_window_active();
        let clock_base = cx.background_executor().now();

        let window_activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.window_active = active;
            if active {
                window.focus(&this.focus_handle);
                let now_ms = this.now_ms(cx);
                this.state.schedule_auto_read_dwell(now_ms);
                this.reschedule_core_timers(cx);
                if let Some(ref sync) = this.sync_engine {
                    sync.kick();
                }
                // Trigger a frame repaint so viewport-visible silent autoplay loops auto-resume!
                this.notify_ui_only_changed(cx);
            } else {
                this.state.pause_auto_read_dwell();
                if let Some(ref notes) = this.notes_engine {
                    notes.flush_all();
                }
                this.reconcile_media_lifecycle(cx);
                this.reschedule_core_timers(cx);
                if this.state.locus_switcher.is_some() {
                    this.cancel_switcher_now();
                    this.notify_ui_only_changed(cx);
                }
                if this.active_media_scrub.is_some() {
                    this.finish_media_scrub(None, cx);
                }
                this.active_image_pan = None;
                if this.pressed_copy_button {
                    this.pressed_copy_button = false;
                    if this.deferred_camera_pan {
                        this.animate_camera_to_focus();
                        this.notify_ui_only_changed(cx);
                    }
                }
                this.commit_all_live_pinch_scales(cx);
                this.flush_dirty_drafts_for_save(cx);
                this.save_workspace_state_async();
            }
            // Emit DECSET 1004 focus gained/lost to active terminals immediately on Cmd+Tab.
            this.reconcile_terminal_sessions();
        });

        let app_quit_sub = cx.on_app_quit(|this, cx| {
            // `on_app_quit` runs inside macOS `applicationWillTerminate:` and cannot cancel quit;
            // use `force_flush_notes_on_quit` so any SQLite outage falls back to the atomic
            // `.notes_recovery.json` journal and zero drafts are lost on Dock/OS quit!
            this.force_flush_notes_on_quit();
            if !this.workspace_saved_on_quit {
                this.flush_dirty_drafts_for_save(cx);
                this.save_workspace_state_now();
                this.workspace_saved_on_quit = true;
            }
            let dropped = this.media.release_all();
            this.drop_media_images(dropped, cx);
            if let Some(ref engine) = this.custom_panel_engine {
                engine.shutdown();
            }
            this.shutdown_terminals();
            this.shutdown_files();
            async {}
        });

        let mut shell = Self {
            state,
            focus_handle,
            selection: Rc::new(RefCell::new(TextSelectionState::default())),
            editing_panel: None,
            active_form_field: None,
            active_custom_input_gen: None,
            editor_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            filter_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            form_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            path_bar_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            launcher_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            terminal_find_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            calendar_interaction: Rc::new(RefCell::new(CalendarInteractionState::default())),
            mail_engine: None,
            notes_engine: None,
            calendar_engine: None,
            rss_engine: None,
            agent_engine: None,
            #[cfg(target_os = "macos")]
            secret_vault: None,
            custom_panel_engine: None,
            sync_engine: None,
            files_engine: None,
            viewer_cache: RefCell::new(DesktopViewerCache::default()),
            active_media: None,
            media_open_gen: 0,
            opus_decode_in_flight: None,
            opus_decode_cancel: None,
            pending_opus_play: None,
            cloud_mat_in_flight: None,
            cloud_mat_cancel: None,
            pending_cloud_play: None,
            image_decode_active: false,
            pdf_render_active: false,
            pdf_render_gen: 0,
            pdf_pointer_gen: 0,
            pdf_copy_gen: 0,
            pdf_copy_cancel: None,
            last_pdf_scroll_seq: HashMap::new(),
            sync_secret_vault: Arc::new(superapp_sync::SyncSecretVault::new()),
            terminal_manager: None,
            terminal_panel_map: Arc::new(std::sync::RwLock::new(HashMap::new())),
            terminal_views: RefCell::new(HashMap::new()),
            terminal_ime_marked: None,
            last_focused_terminal_session: None,
            media: crate::media_player::MediaCoordinator::new(),
            os_hooks,
            anim_mode,
            clock_base,
            window_active: initial_window_active,
            timer_generation: 0,
            scheduled_timer_deadline_ms: None,
            _core_timer_task: None,
            _mail_host_task: None,
            _notes_host_task: None,
            _calendar_host_task: None,
            _rss_host_task: None,
            _media_tick_task: None,
            _agent_host_task: None,
            _custom_panel_host_task: None,
            _sync_host_task: None,
            _terminal_host_task: None,
            _files_host_task: None,
            _media_pump_task: None,
            _paused_seek_refresh_task: None,
            _pinch_host_task: None,
            _pinch_commit_task: None,
            pinch_commit_gen: 0,
            active_media_scrub: None,
            active_image_pan: None,
            _clipboard_clear_task: None,
            _sql_refresh_task: None,
            sql_refresh_in_flight: false,
            sql_page_tasks: HashMap::new(),
            sql_row_tasks: HashMap::new(),
            sql_row_gen: 0,
            _inspect_preview_task: None,
            inspect_preview_gen: 0,
            _terminal_copy_task: None,
            terminal_copy_gen: 0,
            copied_code_block: None,
            copied_code_gen: 0,
            _copied_code_task: None,
            pressed_copy_button: false,
            last_open_agent_chats: Vec::new(),
            last_open_notes: Vec::new(),
            saved_editor_cursors: HashMap::new(),
            caret_scroll_epoch: 0,
            caret_scrolled_epoch: Rc::new(Cell::new(0)),
            last_open_rss_filters: Vec::new(),
            last_open_rss_articles: Vec::new(),
            last_visible_media: Rc::new(RefCell::new(std::collections::HashSet::new())),
            last_custom_panel_mounts: Vec::new(),
            last_filter_focused_panel: None,
            last_path_bar_key: None,
            text_kill_ring: String::new(),
            last_viewport_width: vw,
            last_viewport_height: vh,
            measured_footer_height: Rc::new(Cell::new(FOOTER_HEIGHT)),
            overview_spring: Spring::critically_damped(0.0, 280.0, 0.0015),
            overview_scroll_y: 0.0,
            sidebar_spring: Spring::critically_damped(initial_sidebar, 780.0, 0.002),
            sidebar_depth_spring: Spring::critically_damped(initial_sb_depth, 760.0, 0.002),
            sidebar_tab_spring: Spring::critically_damped(initial_sb_tab, 760.0, 0.002),
            camera_spring: Spring::critically_damped(cam, 780.0, 0.4),
            deferred_camera_pan: false,
            last_active_locus_id: initial_locus_id,
            last_sidebar_hierarchy_id: initial_sb_hid,
            last_focus_context: (
                initial_locus_id,
                initial_focused_pid,
                OverlayMode::None,
                false,
            ),
            last_frame_at: clock_base,
            was_animating: false,
            perf_log,
            metrics: AnimMetrics::default(),
            view_cache: RefCell::new(HashMap::new()),
            footer_cache: RefCell::new(None),
            launcher_cache: RefCell::new(None),
            state_dirty: true,
            pointer_hover_enabled: true,
            last_pointer_pos: None,
            help_scroll: ScrollHandle::new(),
            help_query: String::new(),
            help_cursor: Rc::new(RefCell::new(TextCursorState::default())),
            context_scroll: ScrollHandle::new(),
            launcher_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
            panel_scrolls: RefCell::new(HashMap::new()),
            list_scrolls: RefCell::new(HashMap::new()),
            agent_scroll_state: RefCell::new(HashMap::new()),
            history_selected: 0,
            switcher_hud_visible: false,
            switcher_generation: 0,
            switcher_return_to_overview: false,
            last_menu_bar_key: None,
            sidebar_hscroll_accum: 0.0,
            sidebar_hscroll_locked: false,
            sidebar_hscroll_in_momentum: false,
            sidebar_hscroll_last_at: clock_base,
            quit_retry_stage: None,
            notes_quit_completed: false,
            workspace_state_db,
            pending_scroll_restores: RefCell::new(HashMap::new()),
            workspace_save_scheduled: false,
            _workspace_save_task: None,
            workspace_saved_on_quit: false,
            #[cfg(feature = "test-harness")]
            test_expected_live_engines,
            _window_activation_sub: window_activation_sub,
            _app_quit_sub: app_quit_sub,
        };
        shell.seed_restored_host_state(restored_host);
        shell.state.set_home_dir(std::env::var("HOME").ok());
        shell.sync_macos_menu_bar(cx);
        shell.init_terminal_host(terminal_mode, cx);
        let defer_startup_sweep = shell.start_sync_runtime(sync_mode, cx);
        shell.start_files_runtime(files_mode, cx);
        shell.start_pinch_gesture_listener(cx);
        shell.start_mail_runtime(mail_mode, cx);
        shell.start_calendar_runtime(calendar_mode, cx);
        shell.start_agent_runtime(agent_mode, defer_startup_sweep, cx);
        shell.start_notes_runtime(notes_mode, cx);
        shell.start_rss_runtime(rss_mode, cx);
        shell.start_custom_panel_runtime(custom_panel_mode, cx);
        shell
    }

    /// Lazily initializes ONE process-wide macOS [`superapp_storage::SecretVault`] shared across
    /// `MailEngine` and `AgentEngine` so macOS Keychain is touched at most once per app launch.
    #[cfg(target_os = "macos")]
    pub(super) fn shared_secret_vault(
        &mut self,
        data_dir: &std::path::Path,
    ) -> Arc<superapp_storage::SecretVault> {
        self.secret_vault
            .get_or_insert_with(|| {
                superapp_storage::SecretVault::macos_default(data_dir.to_path_buf())
            })
            .clone()
    }

    pub(super) fn open_help_overlay(&mut self) -> bool {
        self.help_query.clear();
        self.help_cursor.borrow_mut().move_to_end("");
        Self::scroll_handle_to_top(&self.help_scroll);
        self.state.overlay = OverlayMode::Help;
        self.editing_panel = None;
        self.state.blur_all_list_filters(None)
    }

    pub(super) fn now_ms(&self, cx: &Context<Self>) -> u64 {
        cx.background_executor()
            .now()
            .saturating_duration_since(self.clock_base)
            .as_millis() as u64
    }

    pub(super) fn reschedule_core_timers(&mut self, cx: &mut Context<Self>) {
        let next_dwell = if self.window_active {
            self.state.next_auto_read_deadline_ms()
        } else {
            self.state.next_rss_undo_deadline_ms()
        };
        let next_save = self.state.next_draft_autosave_deadline_ms();
        let earliest = match (next_dwell, next_save) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        if earliest == self.scheduled_timer_deadline_ms {
            return;
        }
        self.scheduled_timer_deadline_ms = earliest;
        self.timer_generation = self.timer_generation.wrapping_add(1);
        let Some(deadline_ms) = earliest else {
            self._core_timer_task = None;
            return;
        };

        let now_ms = self.now_ms(cx);
        let wait_ms = deadline_ms.saturating_sub(now_ms);
        let token = self.timer_generation;
        self._core_timer_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait_ms))
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.timer_generation == token {
                    shell.scheduled_timer_deadline_ms = None;
                    shell.poll_mail_runtime(cx);
                }
            });
        }));
    }

    pub(super) fn sync_macos_menu_bar(&mut self, cx: &mut Context<Self>) {
        let (root_app, raw_focused) = self.state.active_menu_bar_context();
        let focused = if raw_focused.chars().count() > 36 {
            let clipped: String = raw_focused.chars().take(35).collect();
            format!("{}…", clipped.trim_end())
        } else {
            raw_focused
        };
        let key = (root_app, focused);
        if self.last_menu_bar_key.as_ref() == Some(&key) {
            return;
        }
        self.last_menu_bar_key = Some(key.clone());

        let mut menus = vec![Menu {
            name: "Superapp".into(),
            items: vec![],
        }];
        if !key.0.is_empty() && !key.0.eq_ignore_ascii_case("Superapp") {
            menus.push(Menu {
                name: key.0.clone().into(),
                items: vec![],
            });
        }
        if !key.1.is_empty()
            && !key.1.eq_ignore_ascii_case(&key.0)
            && !key.1.eq_ignore_ascii_case("Superapp")
        {
            menus.push(Menu {
                name: key.1.into(),
                items: vec![],
            });
        }
        cx.set_menus(menus);
    }

    pub(super) fn invalidate_view_caches(&mut self) {
        self.state_dirty = true;
        *self.launcher_cache.borrow_mut() = None;
    }

    pub(super) fn cached_launcher_rows(&self) -> Rc<Vec<CachedLauncherRow>> {
        if !self.state_dirty
            && let Some((ref cached_q, ref rows)) = *self.launcher_cache.borrow()
            && *cached_q == self.state.launcher_query
        {
            return Rc::clone(rows);
        }
        let rows = Rc::new(build_cached_launcher_rows(&self.state));
        *self.launcher_cache.borrow_mut() =
            Some((self.state.launcher_query.clone(), Rc::clone(&rows)));
        rows
    }

    pub(super) fn reconcile_focus_state(&mut self, now_ms: u64) {
        let cur_locus_id = self.state.current_locus().id;
        let cur_focused = self.state.focused_panel_id();
        let cur_overlay = self.state.overlay;
        let cur_overview = self.state.overview_open;
        let prev_focused = self.last_focus_context.1;
        let prev_overlay = self.last_focus_context.2;
        let prev_overview = self.last_focus_context.3;

        if cur_overlay == OverlayMode::None
            && !cur_overview
            && cur_focused != prev_focused
            && let Some(fid) = cur_focused
        {
            match self.state.panels.get(&fid).map(|p| &p.state) {
                Some(superapp_core::PanelState::AgentConversation {
                    session_id,
                    draft_input,
                    ..
                }) if session_id == "new" => {
                    self.active_form_field = None;
                    self.editing_panel = Some(fid);
                    self.editor_cursor
                        .borrow_mut()
                        .move_to_end(draft_input.current());
                }
                Some(superapp_core::PanelState::RssAddFeed {
                    url_input, choices, ..
                }) if choices.is_empty() => {
                    self.editing_panel = None;
                    self.active_form_field = Some((fid, "url".into()));
                    self.form_cursor.borrow_mut().move_to_end(url_input);
                }
                Some(superapp_core::PanelState::RssImport { input, .. }) => {
                    self.editing_panel = None;
                    self.active_form_field = Some((fid, "input".into()));
                    self.form_cursor.borrow_mut().move_to_end(input);
                }
                _ => {}
            }
        }

        // Auto-activate and restore caret when focusing (or returning from an overlay/overview to)
        // an editable NotesEditor panel — matching v1's zero-click editor focus restoration.
        let focus_arrived = cur_focused != prev_focused
            || prev_overlay != OverlayMode::None
            || prev_overview;
        if cur_overlay == OverlayMode::None
            && !cur_overview
            && focus_arrived
            && let Some(fid) = cur_focused
            && let Some(panel) = self.state.panels.get(&fid)
            && matches!(panel.state, superapp_core::PanelState::NotesEditor { .. })
            && panel.is_editable()
        {
            if let Some(prev_ed) = self.editing_panel
                && prev_ed != fid
            {
                self.saved_editor_cursors
                    .insert(prev_ed, self.editor_cursor.borrow().clone());
            }
            self.active_form_field = None;
            self.editing_panel = Some(fid);
            if let Some(text) = panel.editor_text() {
                let mut cur = self.editor_cursor.borrow_mut();
                if let Some(saved) = self.saved_editor_cursors.get(&fid).cloned() {
                    *cur = saved;
                    cur.clamp(text);
                } else {
                    cur.move_to_end(text);
                }
            }
        }

        if let Some(ed_id) = self.editing_panel {
            let still_valid = cur_overlay == OverlayMode::None
                && !cur_overview
                && Some(ed_id) == cur_focused
                && self
                    .state
                    .panels
                    .get(&ed_id)
                    .is_some_and(|p| p.is_editable());
            if !still_valid {
                self.saved_editor_cursors
                    .insert(ed_id, self.editor_cursor.borrow().clone());
                self.editing_panel = None;
                *self.editor_cursor.borrow_mut() = TextCursorState::default();
            } else if let Some(text) = self.state.panels.get(&ed_id).and_then(|p| p.editor_text())
            {
                self.editor_cursor.borrow_mut().clamp(text);
            }
        }
        self.saved_editor_cursors
            .retain(|pid, _| self.state.panels.contains_key(pid));

        if let Some((ref fpid, _)) = self.active_form_field {
            let still_valid = cur_overlay == OverlayMode::None
                && !cur_overview
                && Some(*fpid) == cur_focused
                && self.state.panels.contains_key(fpid);
            if !still_valid {
                self.active_form_field = None;
                *self.form_cursor.borrow_mut() = TextCursorState::default();
            }
        }

        let active_filter_panel = if cur_overlay == OverlayMode::None
            && !cur_overview
            && self.state.is_focused_filter_active()
        {
            cur_focused
        } else {
            None
        };
        if active_filter_panel != self.last_filter_focused_panel {
            self.last_filter_focused_panel = active_filter_panel;
            if let Some(pid) = active_filter_panel
                && let Some(ft) = self
                    .state
                    .panels
                    .get(&pid)
                    .and_then(|p| p.list_state())
                    .map(|l| l.filter_text.as_str())
            {
                self.filter_cursor.borrow_mut().move_to_end(ft);
            } else {
                *self.filter_cursor.borrow_mut() = TextCursorState::default();
            }
        } else if let Some(pid) = active_filter_panel
            && let Some(ft) = self
                .state
                .panels
                .get(&pid)
                .and_then(|p| p.list_state())
                .map(|l| l.filter_text.as_str())
        {
            self.filter_cursor.borrow_mut().clamp(ft);
        }

        if cur_overlay == OverlayMode::Launcher {
            self.launcher_cursor
                .borrow_mut()
                .clamp(&self.state.launcher_query);
        } else {
            *self.launcher_cursor.borrow_mut() = TextCursorState::default();
        }

        // Sync inline Files PathBar text cursor (`GoTo` / `NewDir` / `Rename`).
        let active_path_bar = if cur_overlay == OverlayMode::None
            && !cur_overview
            && let Some(fid) = cur_focused
        {
            match self.state.panels.get(&fid).map(|p| &p.state) {
                Some(superapp_core::PanelState::FilesDir { path_bar, .. })
                | Some(superapp_core::PanelState::FilesCard { path_bar, .. }) => match path_bar {
                    superapp_core::PathBarMode::GoTo { input, .. } => {
                        Some((fid, 1u8, input.as_str(), false))
                    }
                    superapp_core::PathBarMode::NewDir { input } => {
                        Some((fid, 2u8, input.as_str(), false))
                    }
                    superapp_core::PathBarMode::Rename {
                        input,
                        select_all_once,
                    } => Some((fid, 3u8, input.as_str(), *select_all_once)),
                    _ => None,
                },
                _ => None,
            }
        } else {
            None
        };
        let active_pb_key = active_path_bar.map(|(pid, tag, _, _)| (pid, tag));
        if active_pb_key != self.last_path_bar_key {
            self.last_path_bar_key = active_pb_key;
            if let Some((_, tag, text, select_once)) = active_path_bar {
                let mut cur = self.path_bar_cursor.borrow_mut();
                if tag == 3 && select_once {
                    // Finder-style rename: select stem before final extension (or whole name if dotfile/none).
                    let stem_end = text
                        .rfind('.')
                        .filter(|&dot| dot > 0)
                        .unwrap_or(text.len());
                    cur.anchor = 0;
                    cur.head = stem_end;
                    cur.goal_col = None;
                    cur.dragging = false;
                } else {
                    cur.move_to_end(text);
                }
            } else {
                *self.path_bar_cursor.borrow_mut() = TextCursorState::default();
            }
        } else if let Some((_, _, text, _)) = active_path_bar {
            self.path_bar_cursor.borrow_mut().clamp(text);
        }

        let cur_ctx = (cur_locus_id, cur_focused, cur_overlay, cur_overview);
        if cur_ctx != self.last_focus_context {
            let keep_new_panel_selection = cur_overlay == OverlayMode::None
                && !cur_overview
                && cur_focused.is_some_and(|fid| {
                    let prefix = format!("p{}-", fid.0);
                    self.selection
                        .borrow()
                        .active_block
                        .as_deref()
                        .is_some_and(|b| b.starts_with(&prefix))
                });
            if !keep_new_panel_selection {
                self.selection.borrow_mut().clear();
            }
            self.last_focus_context = cur_ctx;
        }

        // Prune scroll handles and viewer caches belonging to closed panels.
        self.panel_scrolls
            .borrow_mut()
            .retain(|pid, _| self.state.panels.contains_key(pid));
        self.list_scrolls
            .borrow_mut()
            .retain(|(pid, _), _| self.state.panels.contains_key(pid));
        self.agent_scroll_state
            .borrow_mut()
            .retain(|pid, _| self.state.panels.contains_key(pid));
        self.pending_scroll_restores
            .borrow_mut()
            .retain(|pid, _| self.state.panels.contains_key(pid));
        self.prune_files_viewer_cache();

        // Track dwell auto-mark-read via core logical clock when the window is active.
        if self.window_active {
            self.state.schedule_auto_read_dwell(now_ms);
        } else {
            self.state.pause_auto_read_dwell();
        }
    }

    pub(super) fn sync_sidebar_spring(&mut self) {
        let cur_locus = self.state.current_locus();
        let target = if cur_locus.sidebar_open { 1.0 } else { 0.0 };
        let active_tab = cur_locus.active_sidebar as f32;
        let active_hid = cur_locus.active_sidebar_hierarchy().map(|h| h.id);
        let active_depth = cur_locus
            .active_sidebar_hierarchy()
            .map(|h| h.focused_index as f32)
            .unwrap_or(0.0);

        if self.anim_mode == AnimMode::Instant || cur_locus.id != self.last_active_locus_id {
            // Instant mode or switched to a different Locus -> snap all sidebar springs immediately.
            self.last_active_locus_id = cur_locus.id;
            self.last_sidebar_hierarchy_id = active_hid;
            self.sidebar_spring.snap(target);
            self.sidebar_tab_spring.snap(active_tab);
            self.sidebar_depth_spring.snap(active_depth);
        } else {
            if (self.sidebar_spring.target - target).abs() > 0.001 {
                self.sidebar_spring.set_target(target);
                if self.perf_log && !self.state.overview_open && self.overview_spring.value < 0.01 {
                    self.metrics.start(
                        if target > 0.5 {
                            "sidebar-open"
                        } else {
                            "sidebar-close"
                        },
                        true,
                    );
                }
            }
            if (self.sidebar_tab_spring.target - active_tab).abs() > 0.001 {
                self.sidebar_tab_spring.set_target(active_tab);
            }
            if active_hid != self.last_sidebar_hierarchy_id {
                // Switching vertical hierarchy -> snap horizontal depth so motion stays purely vertical.
                self.last_sidebar_hierarchy_id = active_hid;
                self.sidebar_depth_spring.snap(active_depth);
            } else if (self.sidebar_depth_spring.target - active_depth).abs() > 0.001 {
                self.sidebar_depth_spring.set_target(active_depth);
            }
        }
    }

    /// Refreshes `store.calendar.now_ms` from the live calendar wall-clock BEFORE dispatching any
    /// UI or Agent calendar action so freshness checks (e.g. 5-minute Find-a-Time staleness guard)
    /// always enforce real elapsed time even after an idle period.
    pub(super) fn refresh_calendar_clock(&mut self) {
        if let Some(ref cal) = self.calendar_engine {
            self.state.update_calendar_wall_clock(cal.now_ms());
        }
    }

    pub(super) fn notify_state_changed(&mut self, cx: &mut Context<Self>) {
        self.state.reconcile_panel_approval_alerts();
        self.refresh_calendar_clock();
        let prev_focused = self.last_focus_context.1;
        self.sync_open_agent_chats();
        self.sync_open_notes();
        self.sync_open_rss_state();
        self.sync_open_custom_panels();
        self.reconcile_terminal_sessions();
        self.state.sync_files_panels();
        self.flush_effects(cx);
        self.ensure_visible_pdf_pages_queued(cx);
        let now_ms = self.now_ms(cx);
        self.reconcile_focus_state(now_ms);
        self.drain_pending_media_toggle(cx);
        self.reconcile_media_lifecycle(cx);
        if self.last_focus_context.1 != prev_focused
            && let Some(pid) = self.last_focus_context.1
            && let Some(panel) = self.state.panels.get(&pid)
            && (panel.key.kind == "sql.tables"
                || (!self.state.store.sql_live_mode && panel.key.kind == "sql.query"))
        {
            self.refresh_sql_explorer_snapshot_async(cx);
        }
        self.reschedule_core_timers(cx);
        self.sync_sidebar_spring();
        self.sync_macos_menu_bar(cx);
        self.invalidate_view_caches();
        self.schedule_debounced_workspace_save(cx);
        cx.notify();
    }

    /// Lightweight notification for pure shell chrome transitions (Overview zoom,
    /// overlay sheets, Help scroll, Ctrl+Tab HUD) that do NOT mutate panel contents,
    /// keeping `view_cache` warm across frame-1 zoom animations.
    pub(super) fn notify_ui_only_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_calendar_clock();
        let now_ms = self.now_ms(cx);
        self.reconcile_focus_state(now_ms);
        self.reconcile_terminal_sessions();
        self.drain_pending_media_toggle(cx);
        self.reconcile_media_lifecycle(cx);
        self.reschedule_core_timers(cx);
        self.sync_sidebar_spring();
        self.sync_macos_menu_bar(cx);
        *self.footer_cache.borrow_mut() = None;
        cx.notify();
    }

    pub(super) fn cached_panel_view(&self, id: PanelId) -> Option<Rc<PanelView>> {
        if let Some(v) = self.view_cache.borrow().get(&id) {
            return Some(v.clone());
        }
        let v = Rc::new(self.state.panel_view(id)?);
        self.view_cache.borrow_mut().insert(id, v.clone());
        Some(v)
    }

    pub(super) fn cached_footer_snapshot(&self) -> Rc<FooterSnapshot> {
        if let Some(f) = self.footer_cache.borrow().as_ref() {
            return f.clone();
        }
        let f = Rc::new(self.state.footer_snapshot());
        *self.footer_cache.borrow_mut() = Some(f.clone());
        f
    }

    /// Toggles Overview mode without invalidating warm `PanelView` caches unless a focused
    /// ListView filter was blurred (which updates that panel's filter cursor state).
    pub(super) fn trigger_overview_toggle(&mut self, open: bool) {
        if open && self.state.blur_focused_list_filter() {
            self.invalidate_view_caches();
        }
        self.state.overview_open = open;
        if open {
            if self.state.fullscreen_panel.take().is_some() {
                self.invalidate_view_caches();
            }
        } else {
            self.state.reconcile_visible_panels_hydration();
        }
        self.state.overlay = OverlayMode::None;
        self.state.launcher_query.clear();
        if self.anim_mode == AnimMode::Instant {
            self.overview_spring.snap(if open { 1.0 } else { 0.0 });
        } else {
            self.overview_spring.set_target(if open { 1.0 } else { 0.0 });
        }
        self.editing_panel = None;
        *self.footer_cache.borrow_mut() = None;
        if self.perf_log {
            self.metrics.start(
                if open {
                    "overview-zoom-out"
                } else {
                    "overview-zoom-in"
                },
                true,
            );
        }
    }

    fn is_holding_camera_for_pointer_press(&self) -> bool {
        if self.pressed_copy_button {
            return true;
        }
        let sel = self.selection.borrow();
        sel.dragging && (sel.pressed_link.is_some() || self.deferred_camera_pan)
    }

    pub(super) fn animate_camera_to_focus(&mut self) {
        if self.state.is_fullscreen() {
            self.deferred_camera_pan = false;
            return;
        }
        if self.is_holding_camera_for_pointer_press() {
            self.deferred_camera_pan = true;
            return;
        }
        self.deferred_camera_pan = false;
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        if self.anim_mode == AnimMode::Instant {
            self.camera_spring.snap(target);
        } else {
            self.camera_spring.set_target(target);
        }
    }

    /// Restores the exact pre-fullscreen horizontal camera offset (clamped only to live `max_scroll`
    /// without recentering away from a user's manual pan).
    pub(super) fn restore_camera_after_fullscreen_exit(&mut self) {
        self.deferred_camera_pan = false;
        let layout = self.state.compute_layout(self.last_viewport_width, false);
        let clamped = self
            .state
            .current_locus()
            .camera_x
            .clamp(0.0, layout.max_scroll);
        self.state.current_locus_mut().camera_x = clamped;
        self.camera_spring.snap(clamped);
    }

    pub(super) fn panel_scroll_handle(&self, id: PanelId) -> ScrollHandle {
        self.panel_scrolls
            .borrow_mut()
            .entry(id)
            .or_default()
            .clone()
    }

    /// Keeps an `AgentConversation` panel anchored to the bottom whenever new transcript content
    /// arrives (or the viewport/composer resizes) while the user is already at the bottom.
    /// Immediately disengages on any upward scroll and re-engages once scrolled back to the bottom.
    pub(super) fn sync_agent_autoscroll(
        &self,
        panel_id: PanelId,
        view: &PanelView,
        handle: &ScrollHandle,
        panel_width_px: f32,
    ) {
        let Some((content_sig, is_empty)) = agent_conversation_scroll_sig(view) else {
            return;
        };
        let layout_key = (
            panel_width_px.round() as i32,
            self.last_viewport_height.round() as i32,
        );
        let cur_max_h: f32 = handle.max_offset().height.into();
        let cur_offset_y: f32 = handle.offset().y.into();
        let measured = f32::from(handle.bounds().size.height) > 0.0;
        let dist = (cur_max_h + cur_offset_y).max(0.0);

        const STAY_BOTTOM_EPS: f32 = 4.0;
        const EXACT_BOTTOM_EPS: f32 = 1.5;

        let mut map = self.agent_scroll_state.borrow_mut();
        let pending_override = self.pending_chat_at_bottom_override(panel_id);
        let restored_scrolled_up = pending_override == Some(false);
        let Some(entry) = map.get_mut(&panel_id) else {
            map.insert(
                panel_id,
                AgentScrollState {
                    last_content_sig: content_sig,
                    last_layout_key: layout_key,
                    at_bottom: if restored_scrolled_up { false } else { is_empty },
                    last_offset_y: cur_offset_y,
                    measured,
                    scrolled_to_bottom_last_frame: false,
                },
            );
            return;
        };

        // Keep a restored scrolled-up chat pinned OFF bottom across ALL loading frames (even empty
        // frames where `cur_max_h <= 0.5`) until `apply_ready_pending_scroll_restores` applies the
        // saved `body_y` after hydrated prepaint.
        if restored_scrolled_up {
            entry.measured = entry.measured || measured;
            entry.at_bottom = false;
            entry.last_content_sig = content_sig;
            entry.last_layout_key = layout_key;
            entry.last_offset_y = cur_offset_y;
            entry.scrolled_to_bottom_last_frame = false;
            return;
        }

        if !entry.measured && measured {
            entry.measured = true;
            entry.at_bottom = cur_max_h <= 0.5 || dist <= EXACT_BOTTOM_EPS;
        } else if entry.measured {
            let effective_prev_y = if entry.scrolled_to_bottom_last_frame {
                -cur_max_h
            } else {
                entry.last_offset_y
            };
            let moved_up = cur_offset_y > effective_prev_y + 0.5 && dist > 0.5;
            let moved_down = cur_offset_y < effective_prev_y - 0.5;

            if entry.at_bottom {
                if moved_up || dist > STAY_BOTTOM_EPS {
                    entry.at_bottom = false;
                }
            } else if cur_max_h <= 0.5
                || (!moved_up
                    && (dist <= EXACT_BOTTOM_EPS || (moved_down && dist <= STAY_BOTTOM_EPS)))
            {
                entry.at_bottom = true;
            }
        }

        let content_changed = content_sig != entry.last_content_sig;
        let layout_changed = layout_key != entry.last_layout_key;
        let should_scroll = entry.at_bottom && (content_changed || layout_changed);
        if should_scroll {
            handle.scroll_to_bottom();
        }

        entry.last_content_sig = content_sig;
        entry.last_layout_key = layout_key;
        entry.last_offset_y = cur_offset_y;
        entry.scrolled_to_bottom_last_frame = should_scroll;
    }

    pub(super) fn list_scroll_handle_for(
        &self,
        id: PanelId,
        list_id: &str,
    ) -> UniformListScrollHandle {
        self.list_scrolls
            .borrow_mut()
            .entry((id, list_id.to_string()))
            .or_default()
            .clone()
    }

    pub(super) fn list_scroll_handle(&self, id: PanelId) -> UniformListScrollHandle {
        let list_id = self
            .state
            .panels
            .get(&id)
            .and_then(|p| p.list_state())
            .map(|ls| ls.id.clone())
            .unwrap_or_default();
        self.list_scroll_handle_for(id, &list_id)
    }

    pub(super) fn list_scroll_handles_for_view(
        &self,
        id: PanelId,
        view: &PanelView,
    ) -> HashMap<String, UniformListScrollHandle> {
        let mut out = HashMap::new();
        for b in &view.document.bricks {
            if let Brick::ListView(vm) = b {
                out.insert(vm.id.clone(), self.list_scroll_handle_for(id, &vm.id));
            }
        }
        out
    }

    pub(super) fn focused_panel_is_list(&self) -> bool {
        let Some(fid) = self.state.focused_panel_id() else {
            return false;
        };
        if let Some(view) = self.cached_panel_view(fid) {
            return view
                .document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::ListView(_)));
        }
        self.state
            .panels
            .get(&fid)
            .is_some_and(|p| p.list_state().is_some())
    }

    pub(super) fn scroll_handle_by(handle: &ScrollHandle, delta_y: f32) {
        let cur: f32 = handle.offset().y.into();
        let max_h: f32 = handle.max_offset().height.into();
        let next = if max_h > 0.0 {
            (cur - delta_y).clamp(-max_h, 0.0)
        } else {
            // Preserve downward scroll before first layout so GPUI's prepaint clamps to `-scroll_max`.
            (cur - delta_y).min(0.0)
        };
        handle.set_offset(point(px(0.0), px(next)));
    }

    pub(super) fn scroll_handle_to_top(handle: &ScrollHandle) {
        handle.set_offset(point(px(0.0), px(0.0)));
    }

    pub(super) fn scroll_handle_to_bottom(handle: &ScrollHandle) {
        let max_h: f32 = handle.max_offset().height.into();
        let target = if max_h > 0.0 { -max_h } else { -1_000_000.0 };
        handle.set_offset(point(px(0.0), px(target)));
    }

    pub(super) fn scroll_list_to_cursor(&self, panel_id: PanelId, strategy: ScrollStrategy) {
        self.cancel_pending_scroll_restore(panel_id);
        let cursor_idx = self
            .state
            .panels
            .get(&panel_id)
            .and_then(|p| p.list_state())
            .map(|ls| ls.cursor_index)
            .unwrap_or(0);
        let handle = self.list_scroll_handle(panel_id);
        if cursor_idx == 0 {
            handle
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.0), px(0.0)));
            handle.scroll_to_item(0, ScrollStrategy::Top);
        } else {
            handle.scroll_to_item(cursor_idx, strategy);
        }
    }

    pub(super) fn scroll_focused_list_to_cursor(&self, strategy: ScrollStrategy) {
        if let Some(fid) = self.state.focused_panel_id() {
            self.scroll_list_to_cursor(fid, strategy);
        }
    }

    pub(super) fn reset_list_scroll(&self, panel_id: PanelId) {
        self.cancel_pending_scroll_restore(panel_id);
        let handle = self.list_scroll_handle(panel_id);
        handle
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    pub(super) fn scroll_focused_panel_by(&self, delta_y: f32) -> bool {
        let Some(fid) = self.state.focused_panel_id() else {
            return false;
        };
        self.cancel_pending_scroll_restore(fid);
        let handle = self.panel_scroll_handle(fid);
        Self::scroll_handle_by(&handle, delta_y);
        true
    }

    pub(super) fn scroll_focused_panel_edge(&self, to_bottom: bool) -> bool {
        let Some(fid) = self.state.focused_panel_id() else {
            return false;
        };
        self.cancel_pending_scroll_restore(fid);
        let handle = self.panel_scroll_handle(fid);
        if to_bottom {
            Self::scroll_handle_to_bottom(&handle);
        } else {
            Self::scroll_handle_to_top(&handle);
        }
        true
    }

    pub(super) fn scroll_launcher_to_selected(&self) {
        if self.state.launcher_selected == 0 {
            self.launcher_scroll.set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        } else {
            self.launcher_scroll
                .scroll_to_item(self.state.launcher_selected);
        }
    }

    pub(super) fn scroll_history_to_selected(&self) {
        if self.history_selected == 0 {
            self.history_scroll.set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        } else {
            self.history_scroll.scroll_to_item(self.history_selected);
        }
    }

    pub(super) fn sync_history_selection_to_cursor(&mut self) {
        let len = self.state.history.entries().len();
        self.history_selected = len
            .saturating_sub(1)
            .saturating_sub(self.state.history.cursor().min(len.saturating_sub(1)));
        self.scroll_history_to_selected();
    }

    pub(super) fn snap_camera_to_active_locus(&mut self) {
        self.deferred_camera_pan = false;
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.snap(target);
    }

    #[cfg(feature = "test-harness")]
    pub fn state(&self) -> &ShellState {
        &self.state
    }

    #[cfg(feature = "test-harness")]
    pub fn state_mut(&mut self) -> &mut ShellState {
        &mut self.state
    }

    #[cfg(feature = "test-harness")]
    pub fn poll_mail_runtime_now(&mut self, cx: &mut Context<Self>) {
        self.poll_mail_runtime(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn poll_agent_runtime_now(&mut self, cx: &mut Context<Self>) {
        self.poll_agent_runtime(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn poll_custom_panel_runtime_now(&mut self, cx: &mut Context<Self>) {
        self.poll_custom_panel_runtime(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn poll_terminal_metadata_now(&mut self, cx: &mut Context<Self>) {
        self.poll_terminal_metadata(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn terminal_session_for_panel(
        &self,
        panel_id: PanelId,
    ) -> Option<Arc<superapp_terminal::TerminalSession>> {
        let superapp_core::PanelState::Terminal { session_id, .. } =
            &self.state.panels.get(&panel_id)?.state
        else {
            return None;
        };
        self.terminal_session_for(session_id)
    }

    #[cfg(feature = "test-harness")]
    pub fn terminal_grid_geometry(
        &self,
        panel_id: PanelId,
    ) -> Option<(gpui::Bounds<Pixels>, (f32, f32))> {
        let views = self.terminal_views.borrow();
        let vs = views.get(&panel_id)?.borrow();
        Some((vs.last_grid_bounds?, vs.last_cell_size?))
    }

    #[cfg(feature = "test-harness")]
    pub fn poll_files_runtime_now(&mut self, cx: &mut Context<Self>) {
        self.poll_files_runtime(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn cached_pdf_pages_for_doc(&self, doc_id: u64) -> usize {
        self.viewer_cache
            .borrow()
            .pdf_pages
            .keys()
            .filter(|(d, _, _)| *d == doc_id)
            .count()
    }

    #[cfg(feature = "test-harness")]
    pub fn set_form_field_for_test(&mut self, panel_id: PanelId, field_id: &str, value: String) -> bool {
        self.set_form_field_or_secret(panel_id, field_id, value)
    }

    #[cfg(feature = "test-harness")]
    pub fn notify_state_changed_now(&mut self, cx: &mut Context<Self>) {
        self.animate_camera_to_focus();
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn inject_media_frame_for_test(
        &mut self,
        panel_id: PanelId,
        media_id: &str,
        frame: Arc<gpui::RenderImage>,
        cx: &mut Context<Self>,
    ) {
        self.media.inject_frame_for_test(panel_id, media_id, frame);
        self.notify_ui_only_changed(cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn toggle_media_for_test(
        &mut self,
        spec: crate::media_player::MediaSpec,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        self.toggle_media_playback(spec, interactive, cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn media_snapshots_for_test(
        &self,
        panel_id: PanelId,
    ) -> HashMap<String, crate::media_player::MediaViewSnapshot> {
        self.media.snapshots_for_panel(panel_id)
    }

    #[cfg(feature = "test-harness")]
    pub fn dispatch_pinch_for_test(
        &mut self,
        x: f32,
        y: f32,
        magnification: Option<f32>,
        phase: u8,
        cx: &mut Context<Self>,
    ) {
        let kind = match magnification {
            Some(m) => {
                let p = match phase {
                    0 => crate::macos::MacPinchPhase::Began,
                    1 => crate::macos::MacPinchPhase::Changed,
                    2 => crate::macos::MacPinchPhase::Ended,
                    _ => crate::macos::MacPinchPhase::Cancelled,
                };
                crate::macos::MacPinchKind::Magnify {
                    magnification: m,
                    phase: p,
                }
            }
            None => crate::macos::MacPinchKind::SmartToggle,
        };
        self.handle_pinch_events(&[crate::macos::MacPinchEvent { x, y, kind }], cx);
    }

    #[cfg(feature = "test-harness")]
    pub fn live_pinch_scale_for_test(&self, panel_id: PanelId) -> Option<f32> {
        self.viewer_cache
            .borrow()
            .live_pinch_scale
            .get(&panel_id.0)
            .copied()
    }

    #[cfg(feature = "test-harness")]
    pub fn zoom_viewport_center_for_test(&self, panel_id: PanelId) -> Option<(f32, f32)> {
        let b = *self
            .viewer_cache
            .borrow()
            .zoom_viewports
            .borrow()
            .get(&panel_id.0)?;
        let cx = f32::from(b.origin.x) + f32::from(b.size.width) * 0.5;
        let cy = f32::from(b.origin.y) + f32::from(b.size.height) * 0.5;
        Some((cx, cy))
    }

    #[cfg(feature = "test-harness")]
    pub fn is_point_over_zoomed_viewer_for_test(&self, x: f32, y: f32) -> bool {
        self.is_point_over_zoomed_viewer(point(px(x), px(y)))
    }

    #[cfg(feature = "test-harness")]
    #[allow(clippy::too_many_arguments)]
    pub fn scrub_media_drag_for_test(
        &mut self,
        panel_id: PanelId,
        track_left_x: f32,
        track_width: f32,
        duration_ms: u64,
        start_x: f32,
        drag_x: f32,
        release_x: f32,
        cx: &mut Context<Self>,
    ) -> (u64, u64) {
        let start_ratio = ((start_x - track_left_x) / track_width.max(1.0)).clamp(0.0, 1.0);
        let start_ms = (duration_ms as f64 * start_ratio as f64).round() as u64;
        self.start_media_scrub(
            panel_id,
            track_left_x,
            track_width,
            duration_ms,
            start_ms,
            cx,
        );
        self.update_media_scrub(drag_x, cx);
        let mid_pos = match self.state.panels.get(&panel_id).map(|p| &p.state) {
            Some(superapp_core::PanelState::FilesCard { position_ms, .. }) => *position_ms,
            _ => 0,
        };
        self.finish_media_scrub(Some(release_x), cx);
        let end_pos = match self.state.panels.get(&panel_id).map(|p| &p.state) {
            Some(superapp_core::PanelState::FilesCard { position_ms, .. }) => *position_ms,
            _ => 0,
        };
        (mid_pos, end_pos)
    }

    #[cfg(feature = "test-harness")]
    pub fn list_scroll_offset(&self, id: PanelId) -> (f32, f32) {
        let handle = self.list_scroll_handle(id);
        let base = &handle.0.borrow().base_handle;
        (base.offset().y.into(), base.max_offset().height.into())
    }

    #[cfg(feature = "test-harness")]
    pub fn panel_scroll_offset(&self, id: PanelId) -> (f32, f32) {
        let handle = self.panel_scroll_handle(id);
        (handle.offset().y.into(), handle.max_offset().height.into())
    }

    #[cfg(feature = "test-harness")]
    pub fn help_query(&self) -> &str {
        &self.help_query
    }

    #[cfg(feature = "test-harness")]
    pub fn help_scroll_offset(&self) -> (f32, f32) {
        (
            self.help_scroll.offset().y.into(),
            self.help_scroll.max_offset().height.into(),
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn context_scroll_offset(&self) -> (f32, f32) {
        (
            self.context_scroll.offset().y.into(),
            self.context_scroll.max_offset().height.into(),
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn history_scroll_offset(&self) -> (f32, f32) {
        (
            self.history_scroll.offset().y.into(),
            self.history_scroll.max_offset().height.into(),
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn launcher_scroll_offset(&self) -> (f32, f32) {
        (
            self.launcher_scroll.offset().y.into(),
            self.launcher_scroll.max_offset().height.into(),
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn overview_scroll_y(&self) -> f32 {
        self.overview_scroll_y
    }

    #[cfg(feature = "test-harness")]
    pub fn history_selected(&self) -> usize {
        self.history_selected
    }

    #[cfg(feature = "test-harness")]
    pub fn editing_panel(&self) -> Option<PanelId> {
        self.editing_panel
    }

    #[cfg(feature = "test-harness")]
    pub fn active_form_field(&self) -> Option<(PanelId, &str)> {
        self.active_form_field
            .as_ref()
            .map(|(pid, field)| (*pid, field.as_str()))
    }

    #[cfg(feature = "test-harness")]
    pub fn focus_form_field_for_test(&mut self, panel_id: PanelId, field_id: &str) {
        self.editing_panel = None;
        self.selection.borrow_mut().clear();
        self.state.focus_panel(panel_id);
        if let Some(val) = self.form_field_value(panel_id, field_id) {
            self.active_form_field = Some((panel_id, field_id.to_string()));
            self.form_cursor.borrow_mut().move_to_end(&val);
        }
    }
}

impl Focusable for SuperappShell {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SuperappShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "test-harness")]
        if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
            probe.begin_frame();
        }
        let render_start = Instant::now();
        // Release every evicted/replaced/closed GPU RenderImage from GPUI's Metal sprite atlas,
        // and clear previous frame's zoom viewport bounds so only currently painted panels hit-test!
        {
            let mut cache = self.viewer_cache.borrow_mut();
            cache.zoom_viewports.borrow_mut().clear();
            let to_drop = cache.drain_drop_images();
            drop(cache);
            for img in to_drop {
                let _ = window.drop_image(img);
            }
        }
        if self.state_dirty {
            self.view_cache.borrow_mut().clear();
            *self.footer_cache.borrow_mut() = None;
            *self.launcher_cache.borrow_mut() = None;
            self.state_dirty = false;
        }
        let raw_dt = render_start.duration_since(self.last_frame_at).as_secs_f32();
        self.last_frame_at = render_start;
        let prev_animating = self.was_animating;
        let dt = if prev_animating {
            raw_dt
        } else {
            1.0 / 120.0
        };

        let hold_camera = self.is_holding_camera_for_pointer_press();
        if !hold_camera && self.deferred_camera_pan {
            self.animate_camera_to_focus();
        }
        let (ov_moving, sb_moving, sb_depth_moving, sb_tab_moving, cam_moving) =
            if self.anim_mode == AnimMode::Instant {
                self.overview_spring.snap(self.overview_spring.target);
                self.sidebar_spring.snap(self.sidebar_spring.target);
                self.sidebar_depth_spring
                    .snap(self.sidebar_depth_spring.target);
                self.sidebar_tab_spring.snap(self.sidebar_tab_spring.target);
                if hold_camera {
                    if !self.camera_spring.is_settled() {
                        self.camera_spring.velocity = 0.0;
                        self.deferred_camera_pan = true;
                    }
                } else {
                    self.camera_spring.snap(self.camera_spring.target);
                }
                (false, false, false, false, false)
            } else {
                let cam_moving = if hold_camera {
                    if !self.camera_spring.is_settled() {
                        self.camera_spring.velocity = 0.0;
                        self.deferred_camera_pan = true;
                    }
                    false
                } else {
                    self.camera_spring.step(dt)
                };
                (
                    self.overview_spring.step(dt),
                    self.sidebar_spring.step(dt),
                    self.sidebar_depth_spring.step(dt),
                    self.sidebar_tab_spring.step(dt),
                    cam_moving,
                )
            };
        self.was_animating =
            ov_moving || sb_moving || sb_depth_moving || sb_tab_moving || cam_moving;
        if self.was_animating {
            window.request_animation_frame();
        }
        if self.overview_spring.value <= 0.001 && !self.state.overview_open {
            self.overview_scroll_y = 0.0;
        }

        let vp = window.viewport_size();
        let vw: f32 = vp.width.into();
        let vh: f32 = vp.height.into();
        if vw > 200.0 && (vw - self.last_viewport_width).abs() > 1.0 {
            self.last_viewport_width = vw;
            let cam = self.state.ensure_focus_visible(vw);
            self.camera_spring.snap(cam);
        }
        if vh > 200.0 && (vh - self.last_viewport_height).abs() > 1.0 {
            self.last_viewport_height = vh;
        }
        // Reconcile offscreen media visibility, PDF scroll <-> page, and visible PDF/image queues
        // using the fresh viewport width and stepped camera spring.
        self.reconcile_pdf_scroll_and_queue(cx);

        let theme = Theme::monochrome();
        cx.default_global::<crate::media_player::MediaVisibilityGlobal>()
            .visible
            .borrow_mut()
            .clear();
        let entity_ol = cx.entity().clone();
        let overlay_el: Option<AnyElement> = match self.state.overlay {
            OverlayMode::None => None,
            OverlayMode::Launcher => {
                let cached_rows = self.cached_launcher_rows();
                Some(render_launcher(
                    &self.state,
                    &cached_rows,
                    &theme,
                    &self.launcher_cursor,
                    &self.launcher_scroll,
                    move |act, w, cx| {
                        entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                    },
                ))
            }
            OverlayMode::ContextInspector => Some(render_context_inspector(
                &self.state,
                &theme,
                &self.selection,
                &self.context_scroll,
                move |act, w, cx| {
                    entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                },
            )),
            OverlayMode::History => Some(render_history_overlay(
                &self.state,
                &theme,
                self.history_selected,
                &self.history_scroll,
                move |act, w, cx| {
                    entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                },
            )),
            OverlayMode::Help => Some(render_help_overlay(
                &self.state,
                &theme,
                &self.help_query,
                &self.help_cursor,
                &self.help_scroll,
                move |act, w, cx| {
                    entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                },
            )),
        };

        let switcher_el = if self.switcher_hud_visible {
            let live_preview = self.state.locus_switcher.as_ref().and_then(|sw| {
                let target_lid = *sw.order.get(sw.selected)?;
                let target_idx = self.state.loci.iter().position(|l| l.id == target_lid)?;
                let vw = self.last_viewport_width;
                let stage_h =
                    (self.last_viewport_height - self.effective_footer_height()).max(200.0);
                let max_pw = (vw * 0.62).max(320.0);
                let max_ph = (stage_h * 0.60).max(200.0);
                let preview_scale = (max_pw / vw).min(max_ph / stage_h).clamp(0.32, 0.62);
                let pw = vw * preview_scale;
                let ph = stage_h * preview_scale;
                let preview_el = self.render_locus_live(
                    target_idx,
                    0.0,
                    0.0,
                    pw,
                    ph,
                    stage_h,
                    preview_scale,
                    0.0,
                    true,
                    false,
                    &theme,
                    cx,
                );
                Some((preview_el, pw, ph))
            });
            let entity_sw = cx.entity().clone();
            render_locus_switcher(&self.state, &theme, live_preview, move |act, w, cx| {
                entity_sw.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
            })
        } else {
            None
        };

        let entity_vis = cx.entity().clone();
        let last_vis_paint = self.last_visible_media.clone();
        let media_vis_commit = gpui::canvas(
            |_, _, _| {},
            move |_, _, _window, cx| {
                let vis_now = cx
                    .try_global::<crate::media_player::MediaVisibilityGlobal>()
                    .map(|g| g.visible.borrow().clone())
                    .unwrap_or_default();
                if *last_vis_paint.borrow() != vis_now {
                    *last_vis_paint.borrow_mut() = vis_now.clone();
                    let ent = entity_vis.clone();
                    cx.defer(move |cx| {
                        ent.update(cx, |shell, cx| {
                            shell.reconcile_media_with_visible_clips(&vis_now, cx);
                        });
                    });
                }
                if entity_vis
                    .read(cx)
                    .has_ready_measured_pending_scroll_restore()
                {
                    let ent = entity_vis.clone();
                    cx.defer(move |cx| {
                        ent.update(cx, |shell, cx| {
                            shell.apply_ready_pending_scroll_restores(cx);
                        });
                    });
                }
            },
        )
        .absolute()
        .w(px(0.0))
        .h(px(0.0));

        let root = div()
            .id("superapp-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT_SANS)
            .bg(theme.canvas)
            .text_color(theme.ink)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            // ZERO top bar — full continuous spatial workspace straight from y=0!
            .child(self.render_workspace(&theme, cx))
            // Unified Shared Footer
            .child(self.render_footer(&theme, cx))
            // Lightweight sheets (Launcher / Context / Nav History / Help)
            .when_some(overlay_el, |this, el| this.child(el))
            // macOS Cmd+Tab-style Ctrl+Tab MRU Locus switcher HUD
            .when_some(switcher_el, |this, el| this.child(el))
            // Post-prepaint viewport media visibility observer (0% idle CPU when unchanged)
            .child(media_vis_commit);

        if self.perf_log && self.metrics.active {
            let render_cpu_ms = render_start.elapsed().as_secs_f32() * 1000.0;
            let interval_ms = if prev_animating {
                Some(raw_dt * 1000.0)
            } else {
                None
            };
            self.metrics.record(interval_ms, render_cpu_ms);
            if !ov_moving && !sb_moving {
                self.metrics.finish(true);
            }
        }

        root
    }
}

impl SuperappShell {
    pub(super) fn terminal_render_ctx_for(
        &self,
        panel_id: PanelId,
        view: &PanelView,
        is_zoomed: bool,
        corner_radius: f32,
        card_is_bright: bool,
        cx: &Context<Self>,
    ) -> Option<crate::render_ui::TerminalRenderCtx> {
        let session_id = view.document.bricks.iter().find_map(|b| match b {
            Brick::Terminal(m) => Some(m.session_id.as_str()),
            _ => None,
        })?;
        let view_state = self
            .terminal_views
            .borrow_mut()
            .entry(panel_id)
            .or_insert_with(|| {
                Rc::new(RefCell::new(crate::render_terminal::TerminalViewState::default()))
            })
            .clone();
        Some(crate::render_ui::TerminalRenderCtx {
            session: self.terminal_session_for(session_id),
            view_state,
            shell_entity: cx.entity().clone(),
            focus_handle: self.focus_handle.clone(),
            ime_marked: self.terminal_ime_marked.clone(),
            find_cursor: self.terminal_find_cursor.clone(),
            is_zoomed,
            allow_ime: self.state.overlay == OverlayMode::None
                && !self.state.overview_open
                && self.state.locus_switcher.is_none(),
            is_animating: self.was_animating,
            corner_radius,
            card_is_bright,
        })
    }
}

impl EntityInputHandler for SuperappShell {
    fn text_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        self.terminal_ime_marked.clone()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .terminal_ime_marked
            .as_deref()
            .map_or(0, |s| s.encode_utf16().count());
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let marked = self.terminal_ime_marked.as_deref()?;
        if marked.is_empty() {
            None
        } else {
            Some(0..marked.encode_utf16().count())
        }
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_ime_marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_ime_marked = None;
        if text.is_empty() {
            cx.notify();
            return;
        }
        if self.state.overlay != OverlayMode::None
            || self.state.overview_open
            || self.state.locus_switcher.is_some()
        {
            return;
        }
        // Native CJK IME & macOS dead-key commits when the inline Terminal Find bar is focused.
        if self.state.focused_terminal_find_focused()
            && let Some((pid, sid)) = self.state.focused_terminal_session()
        {
            let clean = crate::text_input::sanitize_single_line_paste(text);
            if !clean.is_empty() {
                let mut query = self
                    .state
                    .terminal_find_query(pid)
                    .unwrap_or("")
                    .to_string();
                {
                    let mut cur = self.terminal_find_cursor.borrow_mut();
                    cur.clamp(&query);
                    let r = cur.selection_range(&query);
                    query.replace_range(r.clone(), &clean);
                    let new_pos = r.start + clean.len();
                    cur.anchor = new_pos;
                    cur.head = new_pos;
                    cur.goal_col = None;
                }
                self.state.terminal_set_find_query(pid, query.clone());
                if let Some(sess) = self.terminal_session_for(&sid) {
                    sess.find(query);
                }
                self.notify_state_changed(cx);
            }
            return;
        }
        if let Some((_, sid)) = self.state.focused_terminal_session()
            && let Some(sess) = self.terminal_session_for(&sid)
        {
            self.pointer_hover_enabled = false;
            sess.send_text(text.to_string(), false);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_text.is_empty() {
            self.terminal_ime_marked = None;
        } else {
            self.terminal_ime_marked = Some(new_text.to_string());
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Content fingerprint for an Agents chat panel (`Brick::Conversation` + composer geometry),
/// returning `(signature, is_empty_transcript)`. Intentionally excludes disclosure toggle flags
/// (`thinking_expanded`, `call.expanded`) so expanding a drawer never yanks the scroll viewport.
fn agent_conversation_scroll_sig(view: &PanelView) -> Option<(u64, bool)> {
    let mut has_conv = false;
    let mut is_empty = true;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for brick in &view.document.bricks {
        match brick {
            Brick::Conversation(conv) => {
                has_conv = true;
                is_empty = conv.turns.is_empty() && conv.stream_tail.is_none();
                conv.chat_id.hash(&mut h);
                conv.api_key_missing.hash(&mut h);
                conv.error_banner.hash(&mut h);
                conv.turns.len().hash(&mut h);
                for turn in &conv.turns {
                    turn.id.hash(&mut h);
                    turn.is_user.hash(&mut h);
                    turn.text.hash(&mut h);
                    turn.contexts.len().hash(&mut h);
                    turn.thinking.as_ref().map(|s| s.len()).hash(&mut h);
                    turn.server_searches.hash(&mut h);
                    turn.calls.len().hash(&mut h);
                    for c in &turn.calls {
                        c.call_id.hash(&mut h);
                        std::mem::discriminant(&c.status).hash(&mut h);
                        c.summary_label.hash(&mut h);
                        c.input_json.len().hash(&mut h);
                        c.output_preview.as_ref().map(|s| s.len()).hash(&mut h);
                    }
                    turn.usage_label.hash(&mut h);
                    turn.stop_reason_label.hash(&mut h);
                }
                if let Some(ref tail) = conv.stream_tail {
                    1u8.hash(&mut h);
                    tail.run_id.hash(&mut h);
                    tail.text.hash(&mut h);
                    tail.thinking.hash(&mut h);
                    tail.server_searches.hash(&mut h);
                } else {
                    0u8.hash(&mut h);
                }
            }
            Brick::Composer(comp) => {
                comp.text.len().hash(&mut h);
                comp.text.bytes().filter(|&b| b == b'\n').count().hash(&mut h);
                comp.pills.len().hash(&mut h);
                comp.picker_open.hash(&mut h);
                comp.picker_options.len().hash(&mut h);
            }
            _ => {}
        }
    }
    has_conv.then_some((h.finish(), is_empty))
}
