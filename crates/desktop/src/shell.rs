//! Main Superapp v2 Desktop Shell (GPUI).
//!
//! - No top bar (workspace runs edge-to-edge from top of display down to Shared Footer)
//! - Anonymous Loci (no names — identified spatially by their live panels & index)
//! - Zero macOS system beeps (every handled keystroke calls `cx.stop_propagation()`)
//! - TRUE continuous live-panel Overview zoom-out: ONE unified workspace renderer
//!   scales THE EXACT SAME live panels in place from 1:1 down to zoomed-out lanes,
//!   while sibling Loci glide smoothly into view from above and below.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, Focusable, FontWeight, Hsla, KeyDownEvent,
    Menu, ModifiersChangedEvent, MouseMoveEvent, Pixels, Point, ScrollDelta, ScrollHandle,
    ScrollWheelEvent, SharedString, Subscription, TouchPhase, Window, div, point, prelude::*, px,
    rgba, size,
};
use superapp_core::{
    DropDestination, Effect, FooterSnapshot, HierarchyId, LocusId, OverlayMode, PanelAction,
    PanelId, PanelPlacement, PanelView, ShellState, Spring, StageLayout, Tone,
};

use crate::list_widget::ListWidgetEvent;
use crate::overlays::{
    OverlayAction, render_context_inspector, render_help_overlay, render_history_overlay,
    render_launcher, render_locus_switcher,
};
use crate::overview::DragPanelSubtree;
use crate::render_ui::{BlockEvent, render_document};
use crate::scaled::ScaledSubtree;
use crate::selectable::{SharedSelection, TextSelectionState};
use crate::theme::{FONT_KEYCAP, FONT_MONO, FONT_SANS, Theme};

/// Single-row Shared Footer bar height (the ONLY persistent bar in the entire app).
const FOOTER_HEIGHT: f32 = 42.0;
const FRAME_BUDGET_60HZ_MS: f32 = 16.67;

/// Hold delay before revealing the `Ctrl+Tab` selector HUD (matches macOS `Cmd+Tab`:
/// a quick single `Ctrl+Tab` + release switches instantly with ZERO HUD flash!).
const SWITCHER_HUD_DELAY_MS: u64 = 180;

#[derive(Default)]
struct AnimMetrics {
    label: &'static str,
    active: bool,
    frame_intervals_ms: Vec<f32>,
    render_cpu_ms: Vec<f32>,
    last_summary: Option<String>,
}

impl AnimMetrics {
    fn start(&mut self, label: &'static str, log_to_stderr: bool) {
        if self.active {
            self.finish(log_to_stderr);
        }
        self.label = label;
        self.active = true;
        self.frame_intervals_ms.clear();
        self.render_cpu_ms.clear();
    }

    fn record(&mut self, interval_ms: Option<f32>, render_ms: f32) {
        if !self.active {
            return;
        }
        if let Some(iv) = interval_ms {
            self.frame_intervals_ms.push(iv);
        }
        self.render_cpu_ms.push(render_ms);
    }

    fn finish(&mut self, log_to_stderr: bool) -> Option<String> {
        if !self.active {
            return None;
        }
        self.active = false;
        let frames = self.render_cpu_ms.len();
        if frames == 0 {
            return None;
        }
        let mut ivs = self.frame_intervals_ms.clone();
        ivs.sort_by(|a, b| a.total_cmp(b));
        let mut rcpu = self.render_cpu_ms.clone();
        rcpu.sort_by(|a, b| a.total_cmp(b));

        let avg_iv = if ivs.is_empty() {
            0.0
        } else {
            ivs.iter().sum::<f32>() / ivs.len() as f32
        };
        let p50_iv = ivs.get(ivs.len() / 2).copied().unwrap_or(0.0);
        let p95_iv = ivs
            .get(((ivs.len() as f32 * 0.95) as usize).min(ivs.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0.0);
        let max_iv = ivs.last().copied().unwrap_or(0.0);
        let avg_fps = if avg_iv > 0.01 { 1000.0 / avg_iv } else { 0.0 };
        let min_fps = if max_iv > 0.01 { 1000.0 / max_iv } else { 0.0 };
        // Primary target: 60 FPS (16.67ms budget; allow +1.5ms VSync jitter).
        let dropped_60 = ivs
            .iter()
            .filter(|&&ms| ms > FRAME_BUDGET_60HZ_MS + 1.5)
            .count();
        let dropped_120 = ivs.iter().filter(|&&ms| ms > 10.0).count();
        let avg_render = rcpu.iter().sum::<f32>() / rcpu.len() as f32;
        let max_render = rcpu.last().copied().unwrap_or(0.0);

        let summary = format!(
            "[PERF {}] frames={} avg_fps={:.1} min_fps={:.1} | frame_ms(avg={:.2} p50={:.2} p95={:.2} max={:.2}) | render_cpu_ms(avg={:.2} max={:.2}) | dropped@60Hz={} dropped@120Hz={}",
            self.label,
            frames,
            avg_fps,
            min_fps,
            avg_iv,
            p50_iv,
            p95_iv,
            max_iv,
            avg_render,
            max_render,
            dropped_60,
            dropped_120
        );
        if log_to_stderr {
            eprintln!("{}", summary);
        }
        self.last_summary = Some(summary.clone());
        Some(summary)
    }
}

pub struct SuperappShell {
    state: ShellState,
    focus_handle: FocusHandle,
    selection: SharedSelection,
    editing_panel: Option<PanelId>,
    last_viewport_width: f32,
    last_viewport_height: f32,
    overview_spring: Spring,
    sidebar_spring: Spring,
    sidebar_depth_spring: Spring,
    sidebar_tab_spring: Spring,
    camera_spring: Spring,
    last_active_locus_id: LocusId,
    last_sidebar_hierarchy_id: Option<HierarchyId>,
    last_frame_at: Instant,
    was_animating: bool,
    perf_log: bool,
    metrics: AnimMetrics,
    /// Per-state cached `PanelView`s (cleared on any state mutation; reused across animation frames).
    view_cache: RefCell<HashMap<PanelId, Rc<PanelView>>>,
    footer_cache: RefCell<Option<Rc<FooterSnapshot>>>,
    state_dirty: bool,
    /// Suppresses stale row hover styling while navigating by keyboard until the pointer actually moves.
    pointer_hover_enabled: bool,
    last_pointer_pos: Option<Point<Pixels>>,
    help_scroll: ScrollHandle,
    /// Delayed HUD reveal so a quick `Ctrl+Tab` tap switches instantly with zero popup flash.
    switcher_hud_visible: bool,
    switcher_generation: u64,
    last_menu_bar_key: Option<(String, String)>,
    /// Horizontal trackpad swipe / `Shift+Wheel` gesture state over Sidebar (steps parent <-> child once per gesture).
    sidebar_hscroll_accum: f32,
    sidebar_hscroll_locked: bool,
    sidebar_hscroll_in_momentum: bool,
    sidebar_hscroll_last_at: Instant,
    _window_activation_sub: Subscription,
}

impl SuperappShell {
    pub fn new_with_options(
        window: &mut Window,
        cx: &mut Context<Self>,
        bench_overview: bool,
        bench_sidebar: bool,
        perf_log: bool,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let mut state = ShellState::demo();
        let vw: f32 = window.viewport_size().width.into();
        let vh: f32 = window.viewport_size().height.into();
        let vw = if vw > 200.0 { vw } else { 1440.0 };
        let vh = if vh > 200.0 { vh } else { 900.0 };
        let cam = state.ensure_focus_visible(vw);
        let initial_locus_id = state.current_locus().id;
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
            cx.spawn(async move |this, cx| {
                // Warm up initial window + frame
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.trigger_overview_toggle(true);
                    cx.notify();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.trigger_overview_toggle(false);
                    cx.notify();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                // Second cycle (warm cache measurement!)
                let _ = this.update(cx, |shell, cx| {
                    shell.trigger_overview_toggle(true);
                    cx.notify();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.trigger_overview_toggle(false);
                    cx.notify();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                let _ = this.update(cx, |_shell, cx| {
                    cx.quit();
                });
            })
            .detach();
        } else if bench_sidebar {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                // Cycle 1: Locus 1 (Inbox + Thread preview)
                let _ = this.update(cx, |shell, cx| {
                    shell.state.toggle_sidebar();
                    shell.animate_camera_to_focus();
                    shell.notify_state_changed(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.state.toggle_sidebar();
                    shell.animate_camera_to_focus();
                    shell.notify_state_changed(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                // Cycle 2: Locus 2 (3 panels scrolling + adapting!)
                let _ = this.update(cx, |shell, cx| {
                    shell.state.switch_locus_index(1);
                    shell.snap_camera_to_active_locus();
                    shell.notify_state_changed(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.state.toggle_sidebar();
                    shell.animate_camera_to_focus();
                    shell.notify_state_changed(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.state.toggle_sidebar();
                    shell.animate_camera_to_focus();
                    shell.notify_state_changed(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                let _ = this.update(cx, |_shell, cx| {
                    cx.quit();
                });
            })
            .detach();
        }

        let window_activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle);
            } else if this.state.locus_switcher.is_some() {
                this.switcher_generation = this.switcher_generation.wrapping_add(1);
                this.switcher_hud_visible = false;
                this.state.cancel_locus_switcher();
                this.notify_state_changed(cx);
            }
        });

        let mut shell = Self {
            state,
            focus_handle,
            selection: Rc::new(RefCell::new(TextSelectionState::default())),
            editing_panel: None,
            last_viewport_width: vw,
            last_viewport_height: vh,
            overview_spring: Spring::critically_damped(0.0, 280.0, 0.0015),
            sidebar_spring: Spring::critically_damped(initial_sidebar, 780.0, 0.002),
            sidebar_depth_spring: Spring::critically_damped(initial_sb_depth, 760.0, 0.002),
            sidebar_tab_spring: Spring::critically_damped(initial_sb_tab, 760.0, 0.002),
            camera_spring: Spring::critically_damped(cam, 780.0, 0.4),
            last_active_locus_id: initial_locus_id,
            last_sidebar_hierarchy_id: initial_sb_hid,
            last_frame_at: Instant::now(),
            was_animating: false,
            perf_log,
            metrics: AnimMetrics::default(),
            view_cache: RefCell::new(HashMap::new()),
            footer_cache: RefCell::new(None),
            state_dirty: true,
            pointer_hover_enabled: true,
            last_pointer_pos: None,
            help_scroll: ScrollHandle::new(),
            switcher_hud_visible: false,
            switcher_generation: 0,
            last_menu_bar_key: None,
            sidebar_hscroll_accum: 0.0,
            sidebar_hscroll_locked: false,
            sidebar_hscroll_in_momentum: false,
            sidebar_hscroll_last_at: Instant::now(),
            _window_activation_sub: window_activation_sub,
        };
        shell.sync_macos_menu_bar(cx);
        shell
    }

    fn sync_macos_menu_bar(&mut self, cx: &mut Context<Self>) {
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

        let mut menus = vec![
            Menu {
                name: "Superapp".into(),
                items: vec![],
            },
            Menu {
                name: key.0.clone().into(),
                items: vec![],
            },
        ];
        if !key.1.is_empty() && !key.1.eq_ignore_ascii_case(&key.0) {
            menus.push(Menu {
                name: key.1.into(),
                items: vec![],
            });
        }
        cx.set_menus(menus);
    }

    fn invalidate_view_caches(&mut self) {
        self.state_dirty = true;
    }

    fn sync_sidebar_spring(&mut self) {
        let cur_locus = self.state.current_locus();
        let target = if cur_locus.sidebar_open { 1.0 } else { 0.0 };
        let active_tab = cur_locus.active_sidebar as f32;
        let active_hid = cur_locus.active_sidebar_hierarchy().map(|h| h.id);
        let active_depth = cur_locus
            .active_sidebar_hierarchy()
            .map(|h| h.focused_index as f32)
            .unwrap_or(0.0);

        if cur_locus.id != self.last_active_locus_id {
            // Switched to a different Locus -> snap all sidebar springs immediately (no cross-locus slide).
            self.last_active_locus_id = cur_locus.id;
            self.last_sidebar_hierarchy_id = active_hid;
            self.sidebar_spring.snap(target);
            self.sidebar_tab_spring.snap(active_tab);
            self.sidebar_depth_spring.snap(active_depth);
        } else {
            if (self.sidebar_spring.target - target).abs() > 0.001 {
                self.sidebar_spring.set_target(target);
                if !self.state.overview_open && self.overview_spring.value < 0.01 {
                    self.metrics.start(
                        if target > 0.5 {
                            "sidebar-open"
                        } else {
                            "sidebar-close"
                        },
                        self.perf_log,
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

    fn notify_state_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_sidebar_spring();
        self.sync_macos_menu_bar(cx);
        self.invalidate_view_caches();
        cx.notify();
    }

    fn cached_panel_view(&self, id: PanelId) -> Option<Rc<PanelView>> {
        if let Some(v) = self.view_cache.borrow().get(&id) {
            return Some(v.clone());
        }
        let v = Rc::new(self.state.panel_view(id)?);
        self.view_cache.borrow_mut().insert(id, v.clone());
        Some(v)
    }

    fn cached_footer_snapshot(&self) -> Rc<FooterSnapshot> {
        if let Some(f) = self.footer_cache.borrow().as_ref() {
            return f.clone();
        }
        let f = Rc::new(self.state.footer_snapshot());
        *self.footer_cache.borrow_mut() = Some(f.clone());
        f
    }

    fn trigger_overview_toggle(&mut self, open: bool) {
        self.state.overview_open = open;
        self.state.overlay = OverlayMode::None;
        self.overview_spring.set_target(if open { 1.0 } else { 0.0 });
        self.editing_panel = None;
        self.invalidate_view_caches();
        self.metrics.start(
            if open {
                "overview-zoom-out"
            } else {
                "overview-zoom-in"
            },
            self.perf_log,
        );
    }

    fn flush_effects(&mut self, cx: &mut Context<Self>) {
        for eff in self.state.effects.drain_pending() {
            match eff {
                Effect::CopyToClipboard { text, .. } => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                Effect::QuitApp => cx.quit(),
                Effect::SendMail { .. }
                | Effect::SaveNote { .. }
                | Effect::ArchiveThreads { .. }
                | Effect::DeleteFiles { .. }
                | Effect::SyncWorkspace { .. } => {}
            }
        }
    }

    fn animate_camera_to_focus(&mut self) {
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.set_target(target);
    }

    fn snap_camera_to_active_locus(&mut self) {
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.snap(target);
    }

    fn copy_selected_text(&mut self, cx: &mut Context<Self>) -> bool {
        let selected = self.selection.borrow().selected_text.clone();
        if selected.is_empty() {
            return false;
        }
        self.state.emit_copy_text(selected);
        self.flush_effects(cx);
        true
    }

    fn handle_block_event(
        &mut self,
        event: BlockEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        match event {
            BlockEvent::List(lv) => match lv {
                ListWidgetEvent::FocusFilter { panel_id } => {
                    self.editing_panel = None;
                    self.state.focus_list_filter(panel_id);
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::ClearFilter { panel_id } => {
                    self.state.list_filter_clear(panel_id);
                }
                ListWidgetEvent::InsertTag { panel_id, tag } => {
                    self.editing_panel = None;
                    self.state.list_filter_insert_tag(panel_id, &tag);
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::AcceptAutocomplete { panel_id, index } => {
                    self.state.list_autocomplete_accept(panel_id, Some(index));
                }
                ListWidgetEvent::ClickRow {
                    panel_id,
                    row_key,
                    shift_range,
                    cmd_toggle,
                    open_focused,
                } => {
                    self.editing_panel = None;
                    self.state.blur_focused_list_filter();
                    self.state.click_listview_row(
                        panel_id,
                        &row_key,
                        shift_range,
                        cmd_toggle,
                        open_focused,
                    );
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::ToggleMark { panel_id, row_key } => {
                    self.editing_panel = None;
                    self.state.toggle_listview_mark_key(panel_id, &row_key);
                }
                ListWidgetEvent::ClearMarks { panel_id } => {
                    self.state.focus_panel(panel_id);
                    self.state.clear_marks_in_focused_list();
                }
            },
            BlockEvent::OpenLink { panel_id, target } => {
                self.editing_panel = None;
                self.state.focus_panel(panel_id);
                self.state.open_child_from(panel_id, target, false);
                self.animate_camera_to_focus();
            }
            BlockEvent::FocusEditor { panel_id } => {
                self.state.focus_panel(panel_id);
                self.editing_panel = Some(panel_id);
                self.animate_camera_to_focus();
            }
        }
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    fn handle_overlay_action(
        &mut self,
        action: OverlayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        match action {
            OverlayAction::Close => {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
            }
            OverlayAction::LaunchMain(key) => {
                self.state.launch_into_main(key);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::LaunchNewLocus(key) => {
                self.state.launch_into_new_locus(key);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::LaunchSidebar { key, focus_sidebar } => {
                self.state.launch_into_sidebar(key, focus_sidebar);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverlayAction::SwitchExisting(pid) => {
                self.state.switch_to_existing_panel(pid);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::MoveExistingToSidebar(pid) => {
                self.state.launcher_move_existing_to_sidebar(pid);
                self.animate_camera_to_focus();
            }
            OverlayAction::ExtractExistingToLocus(pid) => {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
                self.state.extract_panel_to_new_locus(pid);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::CopyContextMarkdown => {
                self.state.copy_focused_context_effect();
            }
            OverlayAction::JumpHistory(idx) => {
                self.state.nav_jump_to(idx);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::HistoryBack => {
                self.state.nav_back();
                self.snap_camera_to_active_locus();
            }
            OverlayAction::HistoryForward => {
                self.state.nav_forward();
                self.snap_camera_to_active_locus();
            }
            OverlayAction::OpenEffects { in_sidebar } => {
                self.editing_panel = None;
                self.overview_spring.set_target(0.0);
                self.state.open_effects_panel(None, in_sidebar);
                self.animate_camera_to_focus();
            }
            OverlayAction::OpenHistory => {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                self.state.overlay = OverlayMode::History;
            }
            OverlayAction::OpenContextInspector => {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                self.state.overlay = OverlayMode::ContextInspector;
            }
            OverlayAction::HoverLocusSwitcher(lid) => {
                if self.pointer_hover_enabled && self.state.select_locus_switcher_id(lid) {
                    cx.notify();
                }
                return;
            }
            OverlayAction::CommitLocusSwitcher(lid) => {
                self.editing_panel = None;
                self.switcher_generation = self.switcher_generation.wrapping_add(1);
                self.switcher_hud_visible = false;
                if self.state.commit_locus_switcher_id(lid) {
                    self.overview_spring.snap(0.0);
                    self.snap_camera_to_active_locus();
                }
            }
            OverlayAction::CancelLocusSwitcher => {
                self.switcher_generation = self.switcher_generation.wrapping_add(1);
                self.switcher_hud_visible = false;
                self.state.cancel_locus_switcher();
            }
        }
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    fn on_stage_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay != OverlayMode::None || self.state.overview_open {
            return;
        }
        let delta = event.delta.pixel_delta(px(28.0));
        let dx: f32 = delta.x.into();
        let dy: f32 = delta.y.into();

        let pan = if dx.abs() > 0.5 && dx.abs() >= dy.abs() * 0.7 {
            -dx
        } else if event.modifiers.shift && dy.abs() > 0.5 {
            -dy
        } else {
            0.0
        };

        if pan.abs() > 0.5 {
            let next_cam = self.state.scroll_stage_by(pan, self.last_viewport_width);
            self.camera_spring.snap(next_cam);
            cx.notify();
        }
    }

    /// Horizontal trackpad swipe / `Shift+Wheel` gesture over Sidebar:
    /// steps in-place between parent <-> child cleanly (once per swipe, ignoring momentum tail!).
    fn on_sidebar_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay != OverlayMode::None || self.state.overview_open {
            return;
        }
        match event.touch_phase {
            TouchPhase::Started => {
                self.sidebar_hscroll_accum = 0.0;
                self.sidebar_hscroll_locked = false;
                self.sidebar_hscroll_in_momentum = false;
            }
            TouchPhase::Ended => {
                self.sidebar_hscroll_accum = 0.0;
                self.sidebar_hscroll_in_momentum = true;
                return;
            }
            TouchPhase::Moved => {}
        }

        let now = Instant::now();
        if now.duration_since(self.sidebar_hscroll_last_at).as_millis() > 280 {
            self.sidebar_hscroll_accum = 0.0;
            self.sidebar_hscroll_locked = false;
            self.sidebar_hscroll_in_momentum = false;
        }
        self.sidebar_hscroll_last_at = now;

        if self.sidebar_hscroll_in_momentum || self.sidebar_hscroll_locked {
            return;
        }

        let delta = event.delta.pixel_delta(px(28.0));
        let dx: f32 = delta.x.into();
        let dy: f32 = delta.y.into();

        // Only capture dominant horizontal gestures so vertical panel scrolling stays 100% untouched.
        let pan = if dx.abs() > 0.5 && dx.abs() >= dy.abs() * 1.15 {
            -dx
        } else if event.modifiers.shift && dy.abs() > 0.5 {
            -dy
        } else {
            return;
        };

        if (pan > 0.0 && self.sidebar_hscroll_accum < 0.0)
            || (pan < 0.0 && self.sidebar_hscroll_accum > 0.0)
        {
            self.sidebar_hscroll_accum = 0.0;
        }
        self.sidebar_hscroll_accum += pan;

        let threshold = match event.delta {
            ScrollDelta::Lines(_) => 20.0,
            ScrollDelta::Pixels(_) => 36.0,
        };
        if self.sidebar_hscroll_accum.abs() >= threshold {
            let forward = self.sidebar_hscroll_accum > 0.0;
            self.sidebar_hscroll_accum = 0.0;
            self.sidebar_hscroll_locked = true;
            if self.state.step_sidebar_depth(forward) {
                self.editing_panel = None;
                self.notify_state_changed(cx);
            }
        }
    }

    fn confirm_launcher(&mut self, cmd: bool, shift: bool, alt: bool) {
        let results = self.state.launcher_results();
        let sel = self.state.launcher_selected.min(results.len().saturating_sub(1));
        if let Some(item) = results.get(sel) {
            if let Some(ex) = &item.existing {
                if cmd {
                    self.state.launcher_move_existing_to_sidebar(ex.panel_id);
                } else if shift {
                    self.state.overlay = OverlayMode::None;
                    self.state.launcher_query.clear();
                    self.state.extract_panel_to_new_locus(ex.panel_id);
                } else {
                    self.state.switch_to_existing_panel(ex.panel_id);
                }
            } else if cmd {
                self.state.launch_into_new_locus(item.template.key.clone());
            } else if alt {
                self.state
                    .launch_into_sidebar(item.template.key.clone(), false);
            } else if self.state.current_locus().main.is_empty() {
                self.state.launch_into_main(item.template.key.clone());
            } else {
                self.state
                    .launch_into_sidebar(item.template.key.clone(), true);
            }
            self.snap_camera_to_active_locus();
        }
    }

    /// Processes a keystroke and returns `true` if handled (suppressing macOS `NSBeep`!).
    fn process_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let key = ks.key.as_str();

        // macOS Cmd+Tab-style Ctrl+Tab MRU Locus switcher:
        // - Single quick Ctrl+Tab (< 180ms) + release switches instantly with ZERO UI flash!
        // - Holding Ctrl (>= 180ms) or pressing a 2nd Tab reveals the typographic strip + live preview.
        if ctrl && !cmd && key == "tab" {
            self.editing_panel = None;
            self.overview_spring.set_target(0.0);
            let was_open = self.state.locus_switcher.is_some();
            self.state.step_locus_switcher(shift);
            if was_open {
                // Second Tab while holding Ctrl -> reveal HUD immediately!
                self.switcher_hud_visible = true;
            } else {
                // First Ctrl+Tab -> stay invisible for 180ms so quick taps never flash the HUD!
                self.switcher_hud_visible = false;
                self.switcher_generation = self.switcher_generation.wrapping_add(1);
                let token = self.switcher_generation;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(SWITCHER_HUD_DELAY_MS))
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        if shell.switcher_generation == token && shell.state.locus_switcher.is_some()
                        {
                            if crate::macos::is_control_key_currently_pressed().unwrap_or(true) {
                                shell.switcher_hud_visible = true;
                                cx.notify();
                            } else {
                                // Failsafe: Ctrl was already released -> commit immediately without HUD.
                                shell.commit_switcher_now(cx);
                            }
                        }
                    });
                })
                .detach();
            }
            return true;
        }
        if self.state.locus_switcher.is_some() {
            match key {
                "escape" => {
                    self.switcher_generation = self.switcher_generation.wrapping_add(1);
                    self.switcher_hud_visible = false;
                    self.state.cancel_locus_switcher();
                }
                "tab" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(shift);
                }
                "right" | "l" | "down" | "j" | "d" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(false);
                }
                "left" | "h" | "up" | "k" | "a" | "`" | "~" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(true);
                }
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    if let Ok(n) = key.parse::<usize>()
                        && self.state.select_locus_switcher_by_locus_index(n - 1)
                    {
                        self.switcher_hud_visible = true;
                    }
                }
                "enter" => {
                    self.switcher_generation = self.switcher_generation.wrapping_add(1);
                    self.switcher_hud_visible = false;
                    if self.state.commit_locus_switcher() {
                        self.overview_spring.snap(0.0);
                        self.snap_camera_to_active_locus();
                    }
                }
                _ => {}
            }
            return true;
        }

        // Global Cmd shortcuts
        if cmd {
            match key {
                "q" => {
                    cx.quit();
                    return true;
                }
                "k" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    self.state.overlay = if self.state.overlay == OverlayMode::Launcher {
                        OverlayMode::None
                    } else {
                        self.state.launcher_selected = 0;
                        OverlayMode::Launcher
                    };
                    self.editing_panel = None;
                    return true;
                }
                "o" | "0" => {
                    let next = !self.state.overview_open;
                    self.trigger_overview_toggle(next);
                    return true;
                }
                "y" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    self.state.overlay = if self.state.overlay == OverlayMode::History {
                        OverlayMode::None
                    } else {
                        OverlayMode::History
                    };
                    self.editing_panel = None;
                    return true;
                }
                "/" | "?" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    self.state.overlay = if self.state.overlay == OverlayMode::Help {
                        OverlayMode::None
                    } else {
                        self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                        OverlayMode::Help
                    };
                    self.editing_panel = None;
                    return true;
                }
                "l" if shift => {
                    self.editing_panel = None;
                    self.overview_spring.set_target(0.0);
                    self.state.open_effects_panel(None, true);
                    self.animate_camera_to_focus();
                    return true;
                }
                "i" => {
                    if shift {
                        self.state.overview_open = false;
                        self.overview_spring.set_target(0.0);
                        self.state.overlay = if self.state.overlay == OverlayMode::ContextInspector {
                            OverlayMode::None
                        } else {
                            OverlayMode::ContextInspector
                        };
                    } else {
                        self.state.copy_focused_context_effect();
                    }
                    return true;
                }
                "\\" | "b" => {
                    if shift {
                        self.state.toggle_sidebar_focus();
                    } else {
                        self.state.toggle_sidebar();
                        self.animate_camera_to_focus();
                    }
                    return true;
                }
                "up" if alt => {
                    self.state.cycle_sidebar_hierarchy(-1);
                    self.animate_camera_to_focus();
                    return true;
                }
                "down" if alt => {
                    self.state.cycle_sidebar_hierarchy(1);
                    self.animate_camera_to_focus();
                    return true;
                }
                "c" => {
                    return self.copy_selected_text(cx);
                }
                "a" => {
                    if self.state.overlay == OverlayMode::None
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel != self.state.focused_panel_id()
                    {
                        if shift {
                            self.state.clear_marks_in_focused_list();
                            return true;
                        } else if self.state.toggle_mark_all_in_focused_list() {
                            return true;
                        }
                    }
                    return true;
                }
                "d" => {
                    if self.state.overlay == OverlayMode::None
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel != self.state.focused_panel_id()
                    {
                        if !self.state.clear_marks_in_focused_list() {
                            self.selection.borrow_mut().clear();
                        }
                        return true;
                    }
                    return false;
                }
                "z" => {
                    if shift {
                        self.state.dispatch_local_redo();
                    } else {
                        self.state.dispatch_local_undo();
                    }
                    return true;
                }
                "[" => {
                    self.editing_panel = None;
                    self.state.nav_back();
                    self.snap_camera_to_active_locus();
                    return true;
                }
                "]" => {
                    self.editing_panel = None;
                    self.state.nav_forward();
                    self.snap_camera_to_active_locus();
                    return true;
                }
                "s" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_sidebar(pid);
                        self.animate_camera_to_focus();
                    }
                    return true;
                }
                "m" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_main(pid);
                        self.snap_camera_to_active_locus();
                    }
                    return true;
                }
                "e" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.extract_panel_to_new_locus(pid);
                        self.snap_camera_to_active_locus();
                    }
                    return true;
                }
                "s" => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "note.save");
                    }
                    return true;
                }
                "w" => {
                    self.editing_panel = None;
                    self.state.close_focused_panel();
                    self.animate_camera_to_focus();
                    return true;
                }
                "left" => {
                    self.editing_panel = None;
                    self.state.focus_left();
                    self.animate_camera_to_focus();
                    return true;
                }
                "right" => {
                    self.editing_panel = None;
                    self.state.focus_right();
                    self.animate_camera_to_focus();
                    return true;
                }
                "enter" if self.state.overlay == OverlayMode::Launcher => {
                    self.confirm_launcher(true, shift, alt);
                    return true;
                }
                "enter" if self.state.overlay == OverlayMode::None && !self.state.overview_open => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "draft.send");
                    }
                    return true;
                }
                "v" => {
                    if let Some(ed_id) = self.editing_panel
                        && Some(ed_id) == self.state.focused_panel_id()
                        && let Some(pasted) = cx.read_from_clipboard().and_then(|c| c.text())
                        && let Some(cur) = self
                            .state
                            .panels
                            .get(&ed_id)
                            .and_then(|p| p.editor_text())
                            .map(|s| s.to_string())
                    {
                        self.state.edit_focused_text(format!("{}{}", cur, pasted));
                        return true;
                    }
                    return false;
                }
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    if let Ok(n) = key.parse::<usize>() {
                        if alt {
                            self.state.activate_sidebar_index(n - 1);
                            self.animate_camera_to_focus();
                        } else {
                            self.editing_panel = None;
                            self.state.overlay = OverlayMode::None;
                            self.state.overview_open = false;
                            self.overview_spring.set_target(0.0);
                            self.state.switch_locus_index(n - 1);
                            self.snap_camera_to_active_locus();
                        }
                        return true;
                    }
                }
                // Let unhandled OS shortcuts (Cmd+Tab, Cmd+H, Cmd+M, etc.) pass cleanly to macOS.
                _ => return false,
            }
        }

        // Escape
        if key == "escape" {
            if self.state.overlay != OverlayMode::None {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
            } else if self.state.overview_open {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
            } else if self.state.blur_focused_list_filter() {
            } else if self.editing_panel.is_some()
                && self.editing_panel == self.state.focused_panel_id()
            {
                self.editing_panel = None;
            } else if self.state.clear_marks_in_focused_list() {
            } else {
                self.selection.borrow_mut().clear();
            }
            return true;
        }

        // Overview 2D grid keyboard controls
        if self.state.overview_open {
            let stage_h = (self.last_viewport_height - FOOTER_HEIGHT).max(200.0);
            let grid = compute_overview_grid(
                self.state.loci.len().max(1),
                self.last_viewport_width,
                stage_h,
            );
            let max_idx = self.state.loci.len().saturating_sub(1);
            match key {
                "enter" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                }
                "right" | "l" => {
                    let next = (self.state.active_locus + 1).min(max_idx);
                    self.state.switch_locus_index(next);
                    self.snap_camera_to_active_locus();
                }
                "left" | "h" => {
                    let prev = self.state.active_locus.saturating_sub(1);
                    self.state.switch_locus_index(prev);
                    self.snap_camera_to_active_locus();
                }
                "down" | "j" => {
                    let next = (self.state.active_locus + grid.cols).min(max_idx);
                    self.state.switch_locus_index(next);
                    self.snap_camera_to_active_locus();
                }
                "up" | "k" => {
                    let prev = self.state.active_locus.saturating_sub(grid.cols);
                    self.state.switch_locus_index(prev);
                    self.snap_camera_to_active_locus();
                }
                _ => {}
            }
            return true;
        }

        // Launcher keyboard controls
        if self.state.overlay == OverlayMode::Launcher {
            let results = self.state.launcher_results();
            match key {
                "down" => {
                    if !results.is_empty() {
                        self.state.launcher_selected =
                            (self.state.launcher_selected + 1).min(results.len() - 1);
                    }
                }
                "up" => {
                    self.state.launcher_selected = self.state.launcher_selected.saturating_sub(1);
                }
                "backspace" => {
                    self.state.launcher_query.pop();
                    self.state.launcher_selected = 0;
                }
                "enter" => {
                    self.confirm_launcher(false, shift, alt);
                }
                _ => {
                    if !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.state.launcher_query.push_str(ch);
                        self.state.launcher_selected = 0;
                    }
                }
            }
            return true;
        }

        if self.state.overlay != OverlayMode::None {
            if self.state.overlay == OverlayMode::Help {
                match key {
                    "?" | "f1" => {
                        self.state.overlay = OverlayMode::None;
                    }
                    "/" if shift => {
                        self.state.overlay = OverlayMode::None;
                    }
                    "down" | "j" => {
                        self.scroll_help_by(48.0);
                    }
                    "up" | "k" => {
                        self.scroll_help_by(-48.0);
                    }
                    "pagedown" | "space" => {
                        self.scroll_help_by(240.0);
                    }
                    "pageup" => {
                        self.scroll_help_by(-240.0);
                    }
                    "home" => {
                        self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                    }
                    "end" => {
                        let max_h = self.help_scroll.max_offset().height;
                        self.help_scroll.set_offset(point(px(0.0), -max_h));
                    }
                    _ => {}
                }
            }
            return true;
        }

        // ListView filter typing mode
        if self.state.is_focused_filter_active()
            && let Some(fid) = self.state.focused_panel_id()
        {
            match key {
                "backspace" => {
                    self.state.list_filter_backspace();
                }
                "down" => {
                    if !self.state.list_autocomplete_step(1) {
                        self.state.blur_focused_list_filter();
                        self.state.move_focused_selection(0, false);
                        self.animate_camera_to_focus();
                    }
                }
                "up" => {
                    self.state.list_autocomplete_step(-1);
                }
                "tab" => {
                    self.state.list_autocomplete_accept(fid, None);
                }
                "enter" => {
                    if !self.state.list_autocomplete_accept(fid, None) {
                        self.state.blur_focused_list_filter();
                    }
                }
                "space" => {
                    self.state.list_filter_type(" ");
                }
                _ => {
                    if !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.state.list_filter_type(ch);
                    }
                }
            }
            return true;
        }

        // Direct text editing inside Editor panels
        if let Some(ed_id) = self.editing_panel
            && Some(ed_id) == self.state.focused_panel_id()
            && self.state.panels.get(&ed_id).is_some_and(|p| p.is_editable())
            && let Some(mut text) = self
                .state
                .panels
                .get(&ed_id)
                .and_then(|p| p.editor_text())
                .map(|s| s.to_string())
        {
            match key {
                "backspace" => {
                    text.pop();
                    self.state.edit_focused_text(text);
                }
                "enter" => {
                    text.push('\n');
                    self.state.edit_focused_text(text);
                }
                "space" => {
                    text.push(' ');
                    self.state.edit_focused_text(text);
                }
                _ => {
                    if !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        text.push_str(ch);
                        self.state.edit_focused_text(text);
                    }
                }
            }
            return true;
        }

        // Normal stage & sidebar keyboard navigation (always returns true -> ZERO macOS beep!)
        match key {
            "?" | "f1" => {
                self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                self.state.overlay = OverlayMode::Help;
                self.editing_panel = None;
                true
            }
            "/" if shift => {
                self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                self.state.overlay = OverlayMode::Help;
                self.editing_panel = None;
                true
            }
            "/" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.focus_list_filter(fid);
                }
                true
            }
            "down" | "j" => {
                self.state.move_focused_selection(1, shift);
                self.animate_camera_to_focus();
                true
            }
            "up" | "k" => {
                self.state.move_focused_selection(-1, shift);
                self.animate_camera_to_focus();
                true
            }
            "left" | "h" if !shift => {
                self.state.focus_left();
                self.animate_camera_to_focus();
                true
            }
            "right" | "l" if !shift => {
                self.state.focus_right();
                self.animate_camera_to_focus();
                true
            }
            "space" => {
                self.state.trigger_space_action();
                true
            }
            "enter" => {
                if let Some(fid) = self.state.focused_panel_id()
                    && self.state.preview_panel_id().is_none()
                    && self.state.panels.get(&fid).is_some_and(|p| p.is_editable())
                {
                    self.editing_panel = Some(fid);
                } else {
                    self.state.trigger_primary_open();
                    self.animate_camera_to_focus();
                }
                true
            }
            "-" | "_" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.narrow");
                    self.animate_camera_to_focus();
                }
                true
            }
            "=" | "+" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.widen");
                    self.animate_camera_to_focus();
                }
                true
            }
            _ => {
                if !ks.modifiers.control {
                    if self.state.run_focused_shortcut(key, shift) {
                        self.animate_camera_to_focus();
                    }
                    // Consume plain keypresses inside focused shell so macOS never beeps!
                    return true;
                }
                false
            }
        }
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.process_key_down(event, cx) {
            // Suppress stale hover tint on rows left under the stationary mouse pointer.
            self.pointer_hover_enabled = false;
            // Stops AppKit from falling through to NSBeep!
            cx.stop_propagation();
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    fn scroll_help_by(&self, delta_y: f32) {
        let cur: f32 = self.help_scroll.offset().y.into();
        let max_h: f32 = self.help_scroll.max_offset().height.into();
        let next = (cur - delta_y).clamp(-max_h.max(0.0), 0.0);
        self.help_scroll.set_offset(point(px(0.0), px(next)));
    }

    fn commit_switcher_now(&mut self, cx: &mut Context<Self>) {
        self.switcher_generation = self.switcher_generation.wrapping_add(1);
        self.switcher_hud_visible = false;
        if self.state.commit_locus_switcher() {
            self.overview_spring.snap(0.0);
            self.snap_camera_to_active_locus();
        }
        self.notify_state_changed(cx);
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.locus_switcher.is_some() && !event.modifiers.control {
            self.commit_switcher_now(cx);
        }
    }

    fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moved = match self.last_pointer_pos {
            Some(prev) => {
                let dx: f32 = (event.position.x - prev.x).into();
                let dy: f32 = (event.position.y - prev.y).into();
                dx * dx + dy * dy > 4.0
            }
            None => true,
        };
        if moved {
            self.last_pointer_pos = Some(event.position);
            if !self.pointer_hover_enabled {
                self.pointer_hover_enabled = true;
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Unified Continuous Spatial Workspace (1:1 Stage <-> Smooth Live Zoom Overview)
    // -------------------------------------------------------------------------

    fn render_workspace(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let vw = self.last_viewport_width;
        let stage_h = (self.last_viewport_height - FOOTER_HEIGHT).max(200.0);
        let t = self.overview_spring.value.clamp(0.0, 1.0);
        let is_zoomed = t > 0.001;
        let overview_interactive = t > 0.25;
        let locus_count = self.state.loci.len().max(1);

        // True aspect-preserving multi-column Overview grid (ZERO reflow, ZERO stepped font scaling):
        // Every Locus keeps the EXACT original screen aspect ratio (`vw : stage_h`) at every frame
        // (`locus_w = vw * scale`, `locus_h = stage_h * scale`), allowing multiple Loci per row!
        let grid = compute_overview_grid(locus_count, vw, stage_h);
        let scale = 1.0 + (grid.target_scale - 1.0) * t;
        let locus_w = vw * scale;
        let locus_h = stage_h * scale;
        let gap_now = grid.gap * t;
        let stride_x = locus_w + gap_now;
        let stride_y = locus_h + gap_now;

        let active_col = self.state.active_locus % grid.cols;
        let active_row = self.state.active_locus / grid.cols;
        let active_target_x =
            grid.origin_x + (active_col as f32) * (grid.tile_w_full + grid.gap);
        let active_target_y =
            grid.origin_y + (active_row as f32) * (grid.tile_h_full + grid.gap);
        // Zero-jump 2D interpolation:
        // - at t = 0: active locus fills (0, 0, vw, stage_h)
        // - at t = 1: slot i sits at (origin_x + col*(tile_w+gap), origin_y + row*(tile_h+gap)),
        //   independent of active_locus -> clicking ANY Locus zooms in with 0.0px jump!
        let active_x = active_target_x * t;
        let active_y = active_target_y * t;

        let indices: Vec<usize> = if is_zoomed {
            (0..self.state.loci.len()).collect()
        } else {
            vec![self.state.active_locus]
        };

        let mut canvas = div()
            .id("unified-workspace")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(theme.canvas)
            .overflow_hidden();

        for l_idx in indices {
            let col = l_idx % grid.cols;
            let row = l_idx / grid.cols;
            let locus_x = active_x + (col as f32 - active_col as f32) * stride_x;
            let locus_y = active_y + (row as f32 - active_row as f32) * stride_y;
            // Viewport cull completely offscreen Loci during zoom animation!
            if locus_x + locus_w < -2.0
                || locus_x > vw + 2.0
                || locus_y + locus_h < -2.0
                || locus_y > stage_h + 2.0
            {
                continue;
            }
            canvas = canvas.child(self.render_locus_live(
                l_idx,
                locus_x,
                locus_y,
                locus_w,
                locus_h,
                stage_h,
                scale,
                t,
                is_zoomed,
                overview_interactive,
                theme,
                cx,
            ));
        }

        // Aspect-matched `+ new locus` drop tile as the final slot of the Overview grid
        if is_zoomed {
            let new_idx = self.state.loci.len();
            let col = new_idx % grid.cols;
            let row = new_idx / grid.cols;
            let drop_x = active_x + (col as f32 - active_col as f32) * stride_x;
            let drop_y = active_y + (row as f32 - active_row as f32) * stride_y;
            if drop_x + locus_w > -2.0
                && drop_x < vw + 2.0
                && drop_y + locus_h > -2.0
                && drop_y < stage_h + 2.0
            {
                canvas = canvas.child(
                    div()
                        .id("ov-new-locus-drop")
                        .absolute()
                        .left(px(drop_x))
                        .top(px(drop_y))
                        .w(px(locus_w))
                        .h(px(locus_h))
                        .rounded(px(12.0 * t))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border_preview)
                        .bg(theme.inset_bg)
                        .opacity(t)
                        .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                            s.bg(gpui::rgb(0xe2e2e2)).border_color(gpui::rgb(0x111111))
                        })
                        .on_drop(cx.listener(|this, drag: &DragPanelSubtree, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state
                                .relocate_panel(drag.panel_id, DropDestination::NewLocus);
                            this.snap_camera_to_active_locus();
                            this.notify_state_changed(cx);
                        }))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_muted)
                                .child("+"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_secondary)
                                .child("drop panel for new locus"),
                        ),
                );
            }
        }

        canvas.into_any_element()
    }

    /// Renders a single Locus using THE EXACT SAME 1:1 live panels, GPU-scaled smoothly
    /// by isotropic `scale` (`1.0 -> target_scale`) via `ScaledSubtree` while keeping the
    /// exact original screen aspect ratio.
    #[allow(clippy::too_many_arguments)]
    fn render_locus_live(
        &self,
        locus_idx: usize,
        locus_x: f32,
        locus_y: f32,
        locus_w: f32,
        locus_h: f32,
        stage_h: f32,
        scale: f32,
        t: f32,
        is_zoomed: bool,
        overview_mode: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let locus_id = locus.id;
        let is_active_locus = locus_idx == self.state.active_locus;

        let native_sidebar_w = (self.last_viewport_width / 3.0).round();
        let s = if is_active_locus {
            self.sidebar_spring.value.clamp(0.0, 1.0)
        } else if locus.sidebar_open {
            1.0
        } else {
            0.0
        };
        // Exact isotropic ratio of the original screen:
        // - sidebar open (`s = 1`): 2/3 Main + 1/3 live Sidebar scaled cleanly by `scale`
        // - sidebar closed (`s = 0`): 100% Main scaled cleanly by `scale` (zero clipping!)
        let sidebar_w_scaled = native_sidebar_w * s * scale;
        let stage_w_scaled = (locus_w - sidebar_w_scaled).max(80.0);

        // Smoothly move and adapt everything in Main in 1:1 lockstep with the right-to-left
        // sidebar slide (`s: 0.0 -> 1.0`), while keeping Overview zoom 100% reflow-free!
        let layout = if s <= 0.001 {
            self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(false),
                false,
            )
        } else if s >= 0.999 {
            self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(true),
                false,
            )
        } else {
            let closed = self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(false),
                false,
            );
            let open = self.state.compute_layout_for_locus(
                locus_idx,
                self.last_viewport_width,
                Some(true),
                false,
            );
            interpolate_stage_layout(&closed, &open, s)
        };

        let render_camera_x = if is_active_locus {
            self.camera_spring.value.clamp(0.0, layout.max_scroll)
        } else {
            locus.camera_x.clamp(0.0, layout.max_scroll)
        };

        let hierarchy = &locus.main;
        let focus_in_main = is_active_locus && !self.state.is_focus_in_sidebar();
        let panel_interactive = !is_zoomed && is_active_locus;
        let card_1x1_h = (stage_h - 24.0).max(120.0);
        let entity = cx.entity().clone();

        let main_panels: Vec<AnyElement> = layout
            .placements
            .iter()
            .filter_map(|placement| {
                let left_px = (placement.x - render_camera_x) * scale;
                let width_px = placement.width * scale;
                // Viewport cull horizontally offscreen panels!
                if left_px + width_px < -2.0 || left_px > stage_w_scaled + 2.0 {
                    return None;
                }
                let panel_id = hierarchy.panels.get(placement.index).copied()?;
                let view = self.cached_panel_view(panel_id)?;
                let is_focused = focus_in_main && placement.is_focused;
                let is_preview = placement.is_preview;
                let has_preview_child = hierarchy.preview_index() == Some(placement.index + 1);
                let child_count = hierarchy.panels.len().saturating_sub(placement.index + 1);

                let entity_for_blocks = entity.clone();
                let doc_elements = render_document(
                    panel_id,
                    &view.document,
                    is_focused,
                    has_preview_child,
                    self.editing_panel,
                    panel_interactive,
                    panel_interactive && self.pointer_hover_enabled,
                    theme,
                    &self.selection,
                    move |ev, window, cx| {
                        entity_for_blocks.update(cx, |shell, cx| {
                            shell.handle_block_event(ev, window, cx);
                        });
                    },
                );

                // Exact native 1:1 live panel body (NEVER reflows during zoom!)
                let body = div()
                    .id(SharedString::from(format!("pb-{}-{}", locus_idx, panel_id.0)))
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .when(panel_interactive, |d| d.overflow_y_scroll())
                    .when(!panel_interactive, |d| d.overflow_hidden())
                    .px(px(24.0))
                    .py(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .children(doc_elements);

                let card_1x1 = div()
                    .w(px(placement.width))
                    .h(px(card_1x1_h))
                    .rounded(px(12.0))
                    .bg(if is_focused || is_preview {
                        theme.panel_focused_bg
                    } else {
                        theme.panel_bg
                    })
                    .border_1()
                    .border_color(if is_focused {
                        theme.border_focused
                    } else if is_preview {
                        theme.border_preview
                    } else {
                        theme.border
                    })
                    .when(is_focused || !is_zoomed, |d| {
                        d.shadow(theme.panel_shadow(is_focused))
                    })
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(body);

                if is_zoomed {
                    // Continuous isotropic GPU-scaled wrapper (ZERO reflow, ZERO stepped font pops!)
                    let height_px = card_1x1_h * scale;
                    let mut hit = div()
                        .id(SharedString::from(format!("sp-{}-{}", locus_idx, panel_id.0)))
                        .absolute()
                        .top(px(12.0 * scale))
                        .left(px(left_px))
                        .w(px(width_px))
                        .h(px(height_px))
                        .child(ScaledSubtree::new(
                            card_1x1,
                            size(px(placement.width), px(card_1x1_h)),
                            scale,
                            scale,
                        ));

                    if overview_mode {
                        let drag = DragPanelSubtree {
                            panel_id,
                            title: view.title.clone(),
                            child_count,
                            position: Point::default(),
                        };
                        hit = hit
                            .cursor_grab()
                            .rounded(px((12.0 * scale).max(4.0)))
                            .hover(|s| s.border_1().border_color(theme.border_focused))
                            .on_drag(drag, |info, pos, _, cx| cx.new(|_| info.clone().at(pos)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.focus_panel(panel_id);
                                this.trigger_overview_toggle(false);
                                this.snap_camera_to_active_locus();
                                this.notify_state_changed(cx);
                            }));
                    }
                    Some(hit.into_any_element())
                } else {
                    Some(
                        card_1x1
                            .id(SharedString::from(format!("sp-{}-{}", locus_idx, panel_id.0)))
                            .absolute()
                            .top(px(12.0))
                            .left(px(left_px))
                            .on_scroll_wheel(cx.listener(Self::on_sidebar_scroll_wheel))
                        .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    window.focus(&this.focus_handle);
                                    if this.state.focused_panel_id() != Some(panel_id) {
                                        this.editing_panel = None;
                                        this.state.focus_panel(panel_id);
                                        this.animate_camera_to_focus();
                                        this.notify_state_changed(cx);
                                    }
                                }),
                            )
                            .into_any_element(),
                    )
                }
            })
            .collect();

        // Main stage horizontal scrollbar indicator (only at 1:1 when scrollable)
        let show_scroll_bar = !is_zoomed && is_active_locus && layout.max_scroll > 2.0;
        let thumb_ratio = (layout.stage_width / layout.content_width.max(1.0)).clamp(0.12, 1.0);
        let progress = if layout.max_scroll > 0.0 {
            (render_camera_x / layout.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let track_w = (stage_w_scaled - 32.0).max(80.0);
        let thumb_w = (track_w * thumb_ratio).max(36.0);
        let thumb_x = (track_w - thumb_w) * progress;

        let mut main_stage = div()
            .id(SharedString::from(format!("ms-{}", locus_idx)))
            .relative()
            .w(px(stage_w_scaled))
            .h_full()
            .overflow_hidden()
            .when(panel_interactive, |d| {
                d.on_scroll_wheel(cx.listener(Self::on_stage_scroll_wheel))
            })
            .when(overview_mode, |d| {
                d.drag_over::<DragPanelSubtree>(|s, _, _, _| s.bg(gpui::rgb(0xe7e7e7)))
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state
                            .relocate_panel(drag.panel_id, DropDestination::LocusMain(locus_id));
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }))
            })
            .children(main_panels)
            .when(show_scroll_bar, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(3.0))
                        .left(px(16.0))
                        .w(px(track_w))
                        .h(px(3.0))
                        .rounded_full()
                        .bg(theme.border)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(thumb_x))
                                .w(px(thumb_w))
                                .h(px(3.0))
                                .rounded_full()
                                .bg(theme.ink_secondary),
                        ),
                )
            });

        // Empty Main Stage placeholder (when main hierarchy was moved to sidebar)
        if hierarchy.is_empty() {
            if is_zoomed {
                main_stage = main_stage.child(
                    div()
                        .absolute()
                        .inset(px(12.0 * scale))
                        .rounded(px((10.0 * scale).max(4.0)))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border_preview)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child("drop panel here"),
                );
            } else if is_active_locus {
                let active_sb_root = locus
                    .active_sidebar_hierarchy()
                    .and_then(|h| h.panels.first().copied());
                main_stage = main_stage.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::LIGHT)
                                .text_color(theme.ink_muted)
                                .child("main stage empty"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ms-empty-launch-{}", locus_idx)))
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(theme.panel_focused_bg)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_size(px(11.5))
                                        .text_color(theme.ink)
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(theme.border_focused))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.state.launcher_selected = 0;
                                            this.state.overlay = OverlayMode::Launcher;
                                            this.notify_state_changed(cx);
                                        }))
                                        .child("Launch ⌘K"),
                                )
                                .when_some(active_sb_root, |row, sb_root| {
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ms-empty-promote-{}",
                                                locus_idx
                                            )))
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(theme.inset_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_size(px(11.5))
                                            .text_color(theme.ink_secondary)
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme.cursor_bg)
                                                    .border_color(theme.border_focused)
                                                    .text_color(theme.ink)
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.state.move_panel_to_current_main(sb_root);
                                                this.snap_camera_to_active_locus();
                                                this.notify_state_changed(cx);
                                            }))
                                            .child("Move Sidebar Here ⇧⌘M"),
                                    )
                                }),
                        ),
                );
            }
        }

        // Quiet right-edge indicator when the Sidebar is closed (pushed left & fades out smoothly as sidebar slides in)
        if !is_zoomed && is_active_locus && !locus.sidebar.is_empty() && s < 0.35 {
            let cue_opacity = ((0.35 - s) / 0.35).clamp(0.0, 1.0);
            let sb_count = locus.sidebar.len();
            let dot_count = sb_count.min(4);
            let tab_h = 56.0 + (dot_count as f32) * 7.0;
            let tab_top = ((stage_h - tab_h) * 0.5).max(24.0);
            main_stage = main_stage.child(
                div()
                    .id(SharedString::from(format!("sb-edge-cue-{}", locus_idx)))
                    .absolute()
                    .right_0()
                    .top(px(tab_top))
                    .w(px(20.0))
                    .h(px(tab_h))
                    .rounded_l(px(8.0))
                    .bg(theme.sidebar_bg)
                    .border_t_1()
                    .border_b_1()
                    .border_l_1()
                    .border_color(theme.border_preview)
                    .opacity(cue_opacity)
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(theme.panel_focused_bg)
                            .border_color(theme.border_focused)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.toggle_sidebar();
                        this.animate_camera_to_focus();
                        this.notify_state_changed(cx);
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .child("‹"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(3.0))
                            .children((0..dot_count).map(|di| {
                                let is_act = di == locus.active_sidebar;
                                div()
                                    .w(px(if is_act { 4.5 } else { 3.5 }))
                                    .h(px(if is_act { 4.5 } else { 3.5 }))
                                    .rounded_full()
                                    .bg(if is_act {
                                        theme.ink
                                    } else {
                                        theme.border_preview
                                    })
                            })),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(9.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink_secondary)
                            .child(format!("{}", sb_count)),
                    ),
            );
        }

        // Right-edge drop strip in Overview when a Locus's sidebar is closed (so DnD to sidebar
        // always works while preserving the Locus's exact full-width screen ratio!)
        if overview_mode && s < 0.5 {
            let sb_count = locus.sidebar.len();
            let dot_count = sb_count.min(4);
            main_stage = main_stage.child(
                div()
                    .id(SharedString::from(format!("ov-sb-drop-{}", locus_idx)))
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(42.0))
                    .bg(rgba(0xebebebd4))
                    .border_l_1()
                    .border_color(theme.border_preview)
                    .drag_over::<DragPanelSubtree>(|s, _, _, _| {
                        s.bg(gpui::rgb(0xdddddd)).border_color(gpui::rgb(0x111111))
                    })
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.relocate_panel(
                            drag.panel_id,
                            DropDestination::LocusSidebar(locus_id),
                        );
                        this.notify_state_changed(cx);
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .when(dot_count > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(3.0))
                                .children((0..dot_count).map(|di| {
                                    let is_act = di == locus.active_sidebar;
                                    div()
                                        .w(px(4.0))
                                        .h(px(if is_act { 10.0 } else { 4.0 }))
                                        .rounded_full()
                                        .bg(if is_act {
                                            theme.ink
                                        } else {
                                            theme.border_preview
                                        })
                                })),
                        )
                    })
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(8.5))
                            .text_color(theme.ink_muted)
                            .child(if sb_count > 0 {
                                format!("{}sb", sb_count)
                            } else {
                                "sb".into()
                            }),
                    ),
            );
        }

        let sidebar_el = if sidebar_w_scaled > 0.5 {
            Some(self.render_sidebar_live(
                locus_idx,
                sidebar_w_scaled,
                native_sidebar_w,
                stage_h,
                scale,
                s > 0.005,
                is_zoomed,
                overview_mode,
                theme,
                cx,
            ))
        } else {
            None
        };

        // Crisp text overlay showing the title of the Locus's main panel in Overview
        let title_overlay = if t > 0.15 {
            let main_title = self.state.locus_main_title(locus_idx);
            let panel_count = locus.main.panels.len();
            let sb_count = locus.sidebar.len();
            let badge_opacity = ((t - 0.15) / 0.35).clamp(0.0, 1.0);
            let meta = if sb_count > 0 {
                format!("{}p · {}sb", panel_count, sb_count)
            } else {
                format!("{}p", panel_count)
            };
            Some(
                div()
                    .id(SharedString::from(format!("ov-title-{}", locus_idx)))
                    .absolute()
                    .left(px(10.0))
                    .bottom(px(10.0))
                    .max_w(px((locus_w - 64.0).max(96.0)))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(rgba(0xfffffff0))
                    .border_1()
                    .border_color(if is_active_locus {
                        theme.border_focused
                    } else {
                        theme.border
                    })
                    .shadow(theme.panel_shadow(true))
                    .opacity(badge_opacity)
                    .when(overview_mode, |d| {
                        d.cursor_pointer().on_click(cx.listener(
                            move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.switch_locus_index(locus_idx);
                                this.trigger_overview_toggle(false);
                                this.snap_camera_to_active_locus();
                                this.notify_state_changed(cx);
                            },
                        ))
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(if is_active_locus {
                                theme.ink
                            } else {
                                theme.keycap_bg
                            })
                            .font_family(FONT_KEYCAP)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_active_locus {
                                theme.ink_inverse
                            } else {
                                theme.ink_secondary
                            })
                            .child(format!("⌘{}", locus_idx + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .child(main_title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(FONT_MONO)
                            .text_size(px(9.5))
                            .text_color(theme.ink_muted)
                            .child(meta),
                    ),
            )
        } else {
            None
        };

        div()
            .id(SharedString::from(format!("locus-frame-{}", locus_id.0)))
            .absolute()
            .left(px(locus_x))
            .top(px(locus_y))
            .w(px(locus_w))
            .h(px(locus_h))
            .rounded(px(12.0 * t))
            .bg(theme.canvas)
            .when(t > 0.05, |d| {
                d.border_1().border_color(if is_active_locus {
                    theme.border_focused.opacity(t)
                } else {
                    theme.border.opacity(t)
                })
            })
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(main_stage)
            .when_some(sidebar_el, |d, sb| d.child(sb))
            .when_some(title_overlay, |d, ov| d.child(ov))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_panel_card(
        &self,
        locus_idx: usize,
        pid: PanelId,
        is_focused: bool,
        interactive: bool,
        is_zoomed: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity().clone();
        let doc_elements = self
            .cached_panel_view(pid)
            .as_ref()
            .map(|view| {
                render_document(
                    pid,
                    &view.document,
                    is_focused,
                    false,
                    self.editing_panel,
                    interactive,
                    interactive && self.pointer_hover_enabled,
                    theme,
                    &self.selection,
                    move |ev, window, cx| {
                        entity.update(cx, |shell, cx| {
                            shell.handle_block_event(ev, window, cx);
                        });
                    },
                )
            })
            .unwrap_or_default();

        div()
            .id(SharedString::from(format!("sb-card-{}-{}", locus_idx, pid.0)))
            .relative()
            .flex_1()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .rounded(px(12.0))
            .bg(if is_focused {
                theme.panel_focused_bg
            } else {
                theme.panel_bg
            })
            .border_1()
            .border_color(if is_focused {
                theme.border_focused
            } else {
                theme.border
            })
            .when(is_focused || !is_zoomed, |d| {
                d.shadow(theme.panel_shadow(is_focused))
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .id(SharedString::from(format!("sb-body-{}-{}", locus_idx, pid.0)))
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .when(interactive, |d| {
                        let mut d = d.overflow_y_scroll();
                        d.style().restrict_scroll_to_axis = Some(true);
                        d
                    })
                    .when(!interactive, |d| d.overflow_hidden())
                    .px(px(22.0))
                    .py(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .children(doc_elements),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_hierarchy_col(
        &self,
        locus_idx: usize,
        h_idx: usize,
        col_w: f32,
        is_focused_region: bool,
        interactive: bool,
        is_zoomed: bool,
        depth_pos: f32,
        animate_depth: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let Some(h) = locus.sidebar.get(h_idx) else {
            return div().flex_1().into_any_element();
        };
        let depth_len = h.panels.len();
        let depth_idx = h.focused_index.min(depth_len.saturating_sub(1));
        let Some(active_pid) = h.panels.get(depth_idx).copied() else {
            return div().flex_1().into_any_element();
        };
        let left_parent = h
            .parent_of(active_pid)
            .map(|pid| (pid, self.state.panel_title(pid)));
        let right_child = h
            .child_of(active_pid)
            .map(|(cid, _)| (cid, self.state.panel_title(cid)));

        let depth_animating = animate_depth
            && depth_len > 1
            && (depth_pos - depth_idx as f32).abs() > 0.003;

        let card_viewport = if depth_animating {
            let max_d = (depth_len - 1) as isize;
            let lo = (depth_pos.floor() as isize).clamp(0, max_d) as usize;
            let hi = (depth_pos.ceil() as isize).clamp(0, max_d) as usize;
            let stride = col_w + 12.0;
            div()
                .relative()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .children((lo..=hi).map(|d_i| {
                    let pid = h.panels[d_i];
                    let x_off = (d_i as f32 - depth_pos) * stride;
                    let card_focused = is_focused_region && d_i == depth_idx;
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(x_off))
                        .w(px(col_w))
                        .flex()
                        .flex_col()
                        .child(self.render_sidebar_panel_card(
                            locus_idx,
                            pid,
                            card_focused,
                            interactive && d_i == depth_idx,
                            is_zoomed,
                            theme,
                            cx,
                        ))
                }))
                .into_any_element()
        } else {
            self.render_sidebar_panel_card(
                locus_idx,
                active_pid,
                is_focused_region,
                interactive,
                is_zoomed,
                theme,
                cx,
            )
        };

        div()
            .w_full()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .when(depth_len > 1, |col| {
                col.child(
                    div()
                        .h(px(22.0))
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_start()
                                .when_some(left_parent.clone(), |d, (pid, label)| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!("sbl-{}-{}", locus_idx, h_idx)))
                                            .max_w_full()
                                            .px(px(6.0))
                                            .h(px(20.0))
                                            .rounded(px(5.0))
                                            .bg(theme.panel_focused_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .items_center()
                                            .text_size(px(10.0))
                                            .text_color(theme.ink)
                                            .when(interactive, |b| {
                                                b.cursor_pointer()
                                                    .hover(|s| s.border_color(theme.border_focused))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            window.focus(&this.focus_handle);
                                                            this.state.focus_panel(pid);
                                                            this.notify_state_changed(cx);
                                                        },
                                                    ))
                                            })
                                            .truncate()
                                            .child(format!("‹ {}", label)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(1.0))
                                .children((0..depth_len).map(|i| {
                                    let frac = (1.0 - (i as f32 - depth_pos).abs()).clamp(0.0, 1.0);
                                    let is_cur = i == depth_idx;
                                    let dot_w = 5.0 + 8.0 * frac;
                                    let dot_col = lerp_hsla(theme.border_preview, theme.ink, frac);
                                    div()
                                        .id(SharedString::from(format!(
                                            "sb-depth-{}-{}-{}",
                                            locus_idx, h_idx, i
                                        )))
                                        .h(px(18.0))
                                        .px(px(3.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(interactive, |d| {
                                            d.cursor_pointer().on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    window.focus(&this.focus_handle);
                                                    this.editing_panel = None;
                                                    if this.state.focus_sidebar_depth(i) {
                                                        this.notify_state_changed(cx);
                                                    }
                                                },
                                            ))
                                        })
                                        .child(
                                            div()
                                                .w(px(dot_w))
                                                .h(px(5.0))
                                                .rounded_full()
                                                .bg(dot_col)
                                                .when(interactive && !is_cur, |d| {
                                                    d.hover(|s| s.bg(theme.ink_secondary))
                                                }),
                                        )
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .when_some(right_child.clone(), |d, (cid, label)| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!("sbr-{}-{}", locus_idx, h_idx)))
                                            .max_w_full()
                                            .px(px(6.0))
                                            .h(px(20.0))
                                            .rounded(px(5.0))
                                            .bg(theme.panel_focused_bg)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .items_center()
                                            .text_size(px(10.0))
                                            .text_color(theme.ink)
                                            .when(interactive, |b| {
                                                b.cursor_pointer()
                                                    .hover(|s| s.border_color(theme.border_focused))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            window.focus(&this.focus_handle);
                                                            this.state.focus_panel(cid);
                                                            this.notify_state_changed(cx);
                                                        },
                                                    ))
                                            })
                                            .truncate()
                                            .child(format!("{} ›", label)),
                                    )
                                }),
                        ),
                )
            })
            .child(card_viewport)
            .into_any_element()
    }

    /// Renders the live right 1/3 Sidebar for a Locus at native 1:1 layout,
    /// smoothly GPU-scaled via `ScaledSubtree` during Overview zoom, with
    /// spring-animated horizontal (parent <-> child) and vertical (hierarchy) glides.
    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_live(
        &self,
        locus_idx: usize,
        sidebar_col_width: f32,
        native_sidebar_w: f32,
        stage_h: f32,
        scale: f32,
        force_open: bool,
        is_zoomed: bool,
        overview_mode: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = &self.state.loci[locus_idx];
        let locus_id = locus.id;
        let is_active_locus = locus_idx == self.state.active_locus;
        let interactive = !is_zoomed && is_active_locus;
        let Some(info) = self.state.sidebar_view_info_for_locus(locus_idx, force_open) else {
            return div()
                .id(SharedString::from(format!("sb-empty-{}", locus_idx)))
                .relative()
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .bg(theme.sidebar_bg)
                .border_l_1()
                .border_color(theme.border)
                .when(overview_mode, |d| {
                    d.drag_over::<DragPanelSubtree>(|s, _, _, _| s.bg(gpui::rgb(0xdddddd)))
                        .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.relocate_panel(
                                drag.panel_id,
                                DropDestination::LocusSidebar(locus_id),
                            );
                            this.notify_state_changed(cx);
                        }))
                })
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .w(px(if is_zoomed { sidebar_col_width } else { native_sidebar_w }))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .text_color(theme.ink_muted)
                        .child("sidebar"),
                )
                .into_any_element();
        };

        let active_pid = info.active_panel;
        let is_focused = info.is_focused;
        let child_count = info.depth_len.saturating_sub(info.depth_index + 1);
        let active_title = self
            .cached_panel_view(active_pid)
            .as_ref()
            .map(|v| v.title.clone())
            .unwrap_or_else(|| self.state.panel_title(active_pid));

        let has_multi_hierarchies = info.tabs.len() > 1;
        let active_h_idx = locus
            .active_sidebar
            .min(locus.sidebar.len().saturating_sub(1));
        let tab_pos = if interactive {
            self.sidebar_tab_spring
                .value
                .clamp(0.0, locus.sidebar.len().saturating_sub(1) as f32)
        } else {
            active_h_idx as f32
        };
        let depth_pos = if interactive {
            self.sidebar_depth_spring
                .value
                .clamp(0.0, info.depth_len.saturating_sub(1) as f32)
        } else {
            info.depth_index as f32
        };

        let col_w = (native_sidebar_w
            - 12.0
            - if has_multi_hierarchies {
                4.0 + 4.0 + 18.0
            } else {
                12.0
            })
        .max(120.0);
        let col_h = (stage_h - 24.0).max(120.0);

        let tab_animating = interactive
            && locus.sidebar.len() > 1
            && (tab_pos - active_h_idx as f32).abs() > 0.003;

        let main_col_el = if tab_animating {
            let max_h = (locus.sidebar.len() - 1) as isize;
            let lo = (tab_pos.floor() as isize).clamp(0, max_h) as usize;
            let hi = (tab_pos.ceil() as isize).clamp(0, max_h) as usize;
            let v_stride = col_h + 12.0;
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .children((lo..=hi).map(|h_i| {
                    let y_off = (h_i as f32 - tab_pos) * v_stride;
                    let is_act_h = h_i == active_h_idx;
                    let h_depth = locus.sidebar[h_i].focused_index as f32;
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(y_off))
                        .h(px(col_h))
                        .child(self.render_sidebar_hierarchy_col(
                            locus_idx,
                            h_i,
                            col_w,
                            is_focused && is_act_h,
                            interactive && is_act_h,
                            is_zoomed,
                            h_depth,
                            false,
                            theme,
                            cx,
                        ))
                }))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_sidebar_hierarchy_col(
                    locus_idx,
                    active_h_idx,
                    col_w,
                    is_focused,
                    interactive,
                    is_zoomed,
                    depth_pos,
                    interactive,
                    theme,
                    cx,
                ))
                .into_any_element()
        };

        // Exact native 1:1 sidebar chrome:
        // - Left column: animated hierarchy viewport (horizontal parent<->child + vertical hierarchy glides)
        // - Right rail: smoothly morphing vertical monochrome dots to switch between sidebar hierarchies
        let sidebar_1x1 = div()
            .w(px(native_sidebar_w))
            .h(px(stage_h))
            .bg(theme.sidebar_bg)
            .pl(px(12.0))
            .pr(if has_multi_hierarchies { px(4.0) } else { px(12.0) })
            .py(px(12.0))
            .flex()
            .flex_row()
            .gap(px(4.0))
            .child(main_col_el)
            .when(has_multi_hierarchies, |row| {
                row.child(
                    div()
                        .w(px(18.0))
                        .h_full()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(2.0))
                        .children(info.tabs.iter().map(|tab| {
                            let hid = tab.id;
                            let is_act = tab.is_active;
                            let frac = (1.0 - (tab.index as f32 - tab_pos).abs()).clamp(0.0, 1.0);
                            let dot_h = 5.0 + 15.0 * frac;
                            let dot_col = lerp_hsla(theme.border_preview, theme.ink, frac);
                            div()
                                .id(SharedString::from(format!("sbt-{}-{}", locus_idx, hid.0)))
                                .w(px(18.0))
                                .py(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(interactive, |d| {
                                    d.cursor_pointer().on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.editing_panel = None;
                                            this.state.activate_sidebar_hierarchy_id(hid);
                                            this.notify_state_changed(cx);
                                        },
                                    ))
                                })
                                .child(
                                    div()
                                        .w(px(5.0))
                                        .h(px(dot_h))
                                        .rounded_full()
                                        .bg(dot_col)
                                        .when(interactive && !is_act, |d| {
                                            d.hover(|s| s.bg(theme.ink_secondary))
                                        }),
                                )
                        })),
                )
            });

        if is_zoomed {
            let scaled_sb = ScaledSubtree::new(
                sidebar_1x1,
                size(px(native_sidebar_w), px(stage_h)),
                scale,
                scale,
            );
            let mut wrapper = div()
                .id(SharedString::from(format!("rsb-{}", locus_idx)))
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .bg(theme.sidebar_bg)
                .border_l_1()
                .border_color(theme.border)
                .overflow_hidden()
                .flex()
                .items_start()
                .justify_center()
                .child(scaled_sb);

            if overview_mode {
                let drag = DragPanelSubtree {
                    panel_id: active_pid,
                    title: active_title,
                    child_count,
                    position: Point::default(),
                };
                wrapper = wrapper
                    .cursor_grab()
                    .drag_over::<DragPanelSubtree>(|s, _, _, _| s.bg(gpui::rgb(0xdddddd)))
                    .on_drop(cx.listener(move |this, drag: &DragPanelSubtree, window, cx| {
                        window.focus(&this.focus_handle);
                        this.state.relocate_panel(
                            drag.panel_id,
                            DropDestination::LocusSidebar(locus_id),
                        );
                        this.notify_state_changed(cx);
                    }))
                    .on_drag(drag, |info, pos, _, cx| cx.new(|_| info.clone().at(pos)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        this.editing_panel = None;
                        this.state.focus_panel(active_pid);
                        this.trigger_overview_toggle(false);
                        this.snap_camera_to_active_locus();
                        this.notify_state_changed(cx);
                    }));
            }
            wrapper.into_any_element()
        } else {
            // Pure right-to-left sliding drawer: outer clip grows `0 -> native_sidebar_w`
            // while inner `sidebar_1x1` stays fixed at `native_sidebar_w` anchored at `left_0()`
            // (zero internal reflow during slide!).
            div()
                .id(SharedString::from(format!("rsb-{}", locus_idx)))
                .relative()
                .w(px(sidebar_col_width))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .child(
                    sidebar_1x1
                        .absolute()
                        .left_0()
                        .top_0()
                        .border_l_1()
                        .border_color(theme.border)
                        .on_scroll_wheel(cx.listener(Self::on_sidebar_scroll_wheel))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                if !this.state.is_focus_in_sidebar() {
                                    this.editing_panel = None;
                                    this.state.focus_sidebar();
                                    this.notify_state_changed(cx);
                                }
                            }),
                        ),
                )
                .into_any_element()
        }
    }

    // -------------------------------------------------------------------------
    // Single-Row Shared Footer (Focused Actions | Preview Actions | Global Alerts)
    // -------------------------------------------------------------------------

    fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let footer = self.cached_footer_snapshot();
        let focused_id = self.state.focused_panel_id();
        let preview_id = self.state.preview_panel_id();
        let show_preview_group = footer.has_preview && !footer.preview_actions.is_empty();

        div()
            .h(px(FOOTER_HEIGHT))
            .flex_none()
            .bg(theme.footer_bg)
            .border_t_1()
            .border_color(theme.border)
            .px(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            // Left: Focused Actions + (optional) Preview Actions — zero panel title duplication!
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .children(footer.focused_actions.iter().enumerate().map(|(i, act)| {
                        render_footer_chip(
                            format!("fa-{}", i),
                            act,
                            false,
                            theme,
                            {
                                let aid = act.id.clone();
                                cx.listener(move |this, _, window, cx| {
                                    window.focus(&this.focus_handle);
                                    if let Some(pid) = focused_id {
                                        this.state.run_panel_action(pid, &aid);
                                        this.flush_effects(cx);
                                        this.animate_camera_to_focus();
                                        this.notify_state_changed(cx);
                                    }
                                })
                            },
                        )
                    }))
                    .when(show_preview_group, |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .ml(px(8.0))
                                .pl(px(12.0))
                                .border_l_1()
                                .border_color(theme.border)
                                .flex_none()
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child("›"),
                                )
                                .children(footer.preview_actions.iter().enumerate().map(
                                    |(i, act)| {
                                        render_footer_chip(
                                            format!("pa-{}", i),
                                            act,
                                            true,
                                            theme,
                                            {
                                                let aid = act.id.clone();
                                                cx.listener(move |this, _, window, cx| {
                                                    window.focus(&this.focus_handle);
                                                    if let Some(pid) = preview_id {
                                                        this.state.run_panel_action(pid, &aid);
                                                        this.flush_effects(cx);
                                                        this.animate_camera_to_focus();
                                                        this.notify_state_changed(cx);
                                                    }
                                                })
                                            },
                                        )
                                    },
                                )),
                        )
                    }),
            )
            // Right: Global Errors & Actionable Global Notifications ONLY + quiet `?` Help button
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_none()
                    .children(footer.global_alerts.iter().map(|alert| {
                        let aid = alert.id;
                        let is_err = alert.tone == Tone::Alert;
                        div()
                            .id(SharedString::from(format!("ga-{}", aid)))
                            .h(px(26.0))
                            .pl(px(9.0))
                            .pr(px(5.0))
                            .rounded(px(6.0))
                            .bg(if is_err {
                                theme.alert_soft
                            } else {
                                theme.inset_bg
                            })
                            .border_1()
                            .border_color(if is_err {
                                theme.alert.opacity(0.45)
                            } else {
                                theme.border_focused
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .when(is_err, |d| {
                                d.child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(theme.alert),
                                )
                            })
                            .child(
                                div()
                                    .max_w(px(260.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_err { theme.alert } else { theme.ink })
                                    .child(alert.message.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ga-act-{}", aid)))
                                    .h(px(18.0))
                                    .px(px(6.0))
                                    .rounded(px(4.0))
                                    .bg(if is_err { theme.alert } else { theme.ink })
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.ink_inverse)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.85))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.overview_spring.set_target(0.0);
                                        this.state.trigger_global_alert(aid);
                                        this.animate_camera_to_focus();
                                        this.notify_state_changed(cx);
                                    }))
                                    .child(alert.action_label.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ga-dis-{}", aid)))
                                    .px(px(3.0))
                                    .text_size(px(11.0))
                                    .text_color(theme.ink_muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(theme.ink))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.state.dismiss_global_alert(aid);
                                        this.notify_state_changed(cx);
                                    }))
                                    .child("×"),
                            )
                    }))
                    .child(
                        div()
                            .id("footer-help-btn")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(6.0))
                            .bg(theme.inset_bg)
                            .border_1()
                            .border_color(if self.state.overlay == OverlayMode::Help {
                                theme.border_focused
                            } else {
                                theme.border
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.cursor_bg).text_color(theme.ink))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.state.overview_open = false;
                                this.overview_spring.set_target(0.0);
                                this.state.overlay = if this.state.overlay == OverlayMode::Help {
                                    OverlayMode::None
                                } else {
                                    this.help_scroll.set_offset(point(px(0.0), px(0.0)));
                                    OverlayMode::Help
                                };
                                this.notify_state_changed(cx);
                            }))
                            .child("?"),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for SuperappShell {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SuperappShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_start = Instant::now();
        if self.state_dirty {
            self.view_cache.borrow_mut().clear();
            *self.footer_cache.borrow_mut() = None;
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

        let ov_moving = self.overview_spring.step(dt);
        let sb_moving = self.sidebar_spring.step(dt);
        let sb_depth_moving = self.sidebar_depth_spring.step(dt);
        let sb_tab_moving = self.sidebar_tab_spring.step(dt);
        let cam_moving = self.camera_spring.step(dt);
        self.was_animating =
            ov_moving || sb_moving || sb_depth_moving || sb_tab_moving || cam_moving;
        if self.was_animating {
            window.request_animation_frame();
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

        let theme = Theme::monochrome();
        let entity_ol = cx.entity().clone();
        let overlay_el: Option<AnyElement> = match self.state.overlay {
            OverlayMode::None => None,
            OverlayMode::Launcher => Some(render_launcher(&self.state, &theme, move |act, w, cx| {
                entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
            })),
            OverlayMode::ContextInspector => Some(render_context_inspector(
                &self.state,
                &theme,
                &self.selection,
                move |act, w, cx| {
                    entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                },
            )),
            OverlayMode::History => {
                Some(render_history_overlay(&self.state, &theme, move |act, w, cx| {
                    entity_ol.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                }))
            }
            OverlayMode::Help => Some(render_help_overlay(
                &self.state,
                &theme,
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
                let stage_h = (self.last_viewport_height - FOOTER_HEIGHT).max(200.0);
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
            // ZERO top bar — full continuous spatial workspace straight from y=0!
            .child(self.render_workspace(&theme, cx))
            // Unified Shared Footer
            .child(self.render_footer(&theme, cx))
            // Lightweight sheets (Launcher / Context / Nav History / Help)
            .when_some(overlay_el, |this, el| this.child(el))
            // macOS Cmd+Tab-style Ctrl+Tab MRU Locus switcher HUD
            .when_some(switcher_el, |this, el| this.child(el));

        let render_cpu_ms = render_start.elapsed().as_secs_f32() * 1000.0;
        if self.metrics.active {
            let interval_ms = if prev_animating {
                Some(raw_dt * 1000.0)
            } else {
                None
            };
            self.metrics.record(interval_ms, render_cpu_ms);
            if !ov_moving && !sb_moving {
                self.metrics.finish(self.perf_log);
            }
        }

        root
    }
}

struct OverviewGrid {
    cols: usize,
    target_scale: f32,
    tile_w_full: f32,
    tile_h_full: f32,
    gap: f32,
    origin_x: f32,
    origin_y: f32,
}

/// Computes an optimal multi-column Overview grid where every Locus tile maintains the
/// EXACT aspect ratio of the original screen (`vw : stage_h`), maximizing visible tile size.
fn compute_overview_grid(locus_count: usize, vw: f32, stage_h: f32) -> OverviewGrid {
    let total_slots = locus_count.max(1) + 1; // N loci + 1 `+ new locus` drop tile
    let pad_x = 28.0_f32;
    let pad_y = 24.0_f32;
    let gap = 20.0_f32;

    let mut best_cols = 1usize;
    let mut best_scale = 0.0_f32;
    for cols in 1..=total_slots {
        let rows = total_slots.div_ceil(cols);
        let avail_w = (vw - pad_x * 2.0 - gap * (cols.saturating_sub(1) as f32)).max(120.0);
        let avail_h = (stage_h - pad_y * 2.0 - gap * (rows.saturating_sub(1) as f32)).max(120.0);
        let sc = (avail_w / (cols as f32 * vw)).min(avail_h / (rows as f32 * stage_h));
        if sc > best_scale {
            best_scale = sc;
            best_cols = cols;
        }
    }

    let target_scale = best_scale.clamp(0.18, 0.48);
    let rows = total_slots.div_ceil(best_cols);
    let tile_w_full = vw * target_scale;
    let tile_h_full = stage_h * target_scale;
    let grid_w = best_cols as f32 * tile_w_full + (best_cols.saturating_sub(1) as f32) * gap;
    let grid_h = rows as f32 * tile_h_full + (rows.saturating_sub(1) as f32) * gap;
    let origin_x = ((vw - grid_w) * 0.5).max(pad_x);
    let origin_y = ((stage_h - grid_h) * 0.5).max(pad_y);

    OverviewGrid {
        cols: best_cols,
        target_scale,
        tile_w_full,
        tile_h_full,
        gap,
        origin_x,
        origin_y,
    }
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: a.h + (b.h - a.h) * t,
        s: a.s + (b.s - a.s) * t,
        l: a.l + (b.l - a.l) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn interpolate_stage_layout(closed: &StageLayout, open: &StageLayout, s: f32) -> StageLayout {
    let lerp = |a: f32, b: f32| a + (b - a) * s;
    let placements = closed
        .placements
        .iter()
        .zip(open.placements.iter())
        .map(|(c, o)| PanelPlacement {
            index: o.index,
            x: lerp(c.x, o.x),
            width: lerp(c.width, o.width),
            requested_units: o.requested_units,
            is_focused: o.is_focused,
            is_preview: o.is_preview,
        })
        .collect();

    StageLayout {
        viewport_width: closed.viewport_width,
        sidebar_width: lerp(closed.sidebar_width, open.sidebar_width),
        stage_width: lerp(closed.stage_width, open.stage_width),
        content_width: lerp(closed.content_width, open.content_width),
        camera_x: lerp(closed.camera_x, open.camera_x),
        max_scroll: lerp(closed.max_scroll, open.max_scroll),
        placements,
    }
}

fn render_footer_chip(
    id: String,
    act: &PanelAction,
    is_preview: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    // Preview actions ONLY display an explicit Shift-prefixed `preview_shortcut`
    // (never fall back to the focused panel's unshifted shortcut!).
    let key_hint = if is_preview {
        act.preview_shortcut.as_ref()
    } else {
        act.shortcut.as_ref()
    };

    let is_alert = act.tone == Tone::Alert;
    let is_strong = act.tone == Tone::Strong;

    let fg = if !act.enabled {
        theme.ink_muted.opacity(0.45)
    } else if is_alert {
        theme.alert
    } else if is_strong {
        theme.ink
    } else {
        theme.ink_secondary
    };

    div()
        .id(SharedString::from(id))
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(if !act.enabled {
            gpui::transparent_black()
        } else if is_alert {
            theme.alert_soft
        } else {
            theme.inset_bg
        })
        .border_1()
        .border_color(if !act.enabled {
            theme.border_subtle
        } else if is_alert {
            theme.alert.opacity(0.35)
        } else {
            theme.border
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .when(act.enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme.cursor_bg))
                .on_click(on_click)
        })
        .when_some(key_hint.cloned(), |d, sc| {
            d.child(
                div()
                    .h(px(17.0))
                    .px(px(4.5))
                    .rounded(px(3.5))
                    .bg(theme.keycap_bg)
                    .border_1()
                    .border_color(theme.keycap_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(FONT_KEYCAP)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.ink_secondary)
                    .child(sc),
            )
        })
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(if is_strong {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(act.label.clone()),
        )
        .into_any_element()
}
