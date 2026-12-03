//! Main Superapp v2 Desktop Shell (GPUI).
//!
//! - No top bar (workspace runs edge-to-edge from top of display down to Shared Footer)
//! - Anonymous Loci (no names — identified spatially by their live panels & index)
//! - Zero macOS system beeps (every handled keystroke calls `cx.stop_propagation()`)
//! - TRUE continuous live-panel Overview zoom-out: ONE unified workspace renderer
//!   scales THE EXACT SAME live panels in place from 1:1 down to zoomed-out lanes,
//!   while sibling Loci glide smoothly into view from above and below.

mod actions;
mod bench;
mod footer;
mod input;
mod metrics;
mod sidebar;
mod workspace;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, Context, FocusHandle, Focusable, Menu, Pixels, Point, ScrollHandle, Subscription,
    Window, div, prelude::*,
};
use superapp_core::{
    FooterSnapshot, HierarchyId, LocusId, OverlayMode, PanelId, PanelView, ShellState, Spring,
};

use crate::overlays::{
    render_context_inspector, render_help_overlay, render_history_overlay, render_launcher,
    render_locus_switcher,
};
use crate::selectable::{SharedSelection, TextSelectionState};
use crate::theme::{FONT_SANS, Theme};

use self::metrics::AnimMetrics;

/// Single-row Shared Footer bar height (the ONLY persistent bar in the entire app).
pub(super) const FOOTER_HEIGHT: f32 = 42.0;

/// Hold delay before revealing the `Ctrl+Tab` selector HUD (matches macOS `Cmd+Tab`:
/// a quick single `Ctrl+Tab` + release switches instantly with ZERO HUD flash!).
pub(super) const SWITCHER_HUD_DELAY_MS: u64 = 180;

pub struct SuperappShell {
    pub(super) state: ShellState,
    pub(super) focus_handle: FocusHandle,
    pub(super) selection: SharedSelection,
    pub(super) editing_panel: Option<PanelId>,
    pub(super) last_viewport_width: f32,
    pub(super) last_viewport_height: f32,
    pub(super) overview_spring: Spring,
    pub(super) overview_scroll_y: f32,
    pub(super) sidebar_spring: Spring,
    pub(super) sidebar_depth_spring: Spring,
    pub(super) sidebar_tab_spring: Spring,
    pub(super) camera_spring: Spring,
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
    pub(super) state_dirty: bool,
    /// Suppresses stale row hover styling while navigating by keyboard until the pointer actually moves.
    pub(super) pointer_hover_enabled: bool,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    pub(super) help_scroll: ScrollHandle,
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
    pub(super) _window_activation_sub: Subscription,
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

        let window_activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle);
            } else if this.state.locus_switcher.is_some() {
                this.cancel_switcher_now();
                this.notify_ui_only_changed(cx);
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
            overview_scroll_y: 0.0,
            sidebar_spring: Spring::critically_damped(initial_sidebar, 780.0, 0.002),
            sidebar_depth_spring: Spring::critically_damped(initial_sb_depth, 760.0, 0.002),
            sidebar_tab_spring: Spring::critically_damped(initial_sb_tab, 760.0, 0.002),
            camera_spring: Spring::critically_damped(cam, 780.0, 0.4),
            last_active_locus_id: initial_locus_id,
            last_sidebar_hierarchy_id: initial_sb_hid,
            last_focus_context: (
                initial_locus_id,
                initial_focused_pid,
                OverlayMode::None,
                false,
            ),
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
            switcher_return_to_overview: false,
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
    }

    pub(super) fn reconcile_focus_state(&mut self) {
        let cur_locus_id = self.state.current_locus().id;
        let cur_focused = self.state.focused_panel_id();
        let cur_overlay = self.state.overlay;
        let cur_overview = self.state.overview_open;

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
                self.editing_panel = None;
            }
        }

        let cur_ctx = (cur_locus_id, cur_focused, cur_overlay, cur_overview);
        if cur_ctx != self.last_focus_context {
            self.selection.borrow_mut().clear();
            self.last_focus_context = cur_ctx;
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

    pub(super) fn notify_state_changed(&mut self, cx: &mut Context<Self>) {
        self.reconcile_focus_state();
        self.sync_sidebar_spring();
        self.sync_macos_menu_bar(cx);
        self.invalidate_view_caches();
        cx.notify();
    }

    /// Lightweight notification for pure shell chrome transitions (Overview zoom,
    /// overlay sheets, Help scroll, Ctrl+Tab HUD) that do NOT mutate panel contents,
    /// keeping `view_cache` warm across frame-1 zoom animations.
    pub(super) fn notify_ui_only_changed(&mut self, cx: &mut Context<Self>) {
        self.reconcile_focus_state();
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
        self.state.overlay = OverlayMode::None;
        self.state.launcher_query.clear();
        self.overview_spring.set_target(if open { 1.0 } else { 0.0 });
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

    pub(super) fn animate_camera_to_focus(&mut self) {
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.set_target(target);
    }

    pub(super) fn snap_camera_to_active_locus(&mut self) {
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.snap(target);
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
