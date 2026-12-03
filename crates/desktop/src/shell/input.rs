//! Keyboard, modifier, mouse-move, and trackpad/wheel gesture handling for `SuperappShell`.
//!
//! Guarantees zero macOS `NSBeep`s by stopping propagation on every handled keystroke
//! while passing through genuine OS-level `Cmd+*` shortcuts (`Cmd+Tab`, `Cmd+H`, `Cmd+M`).

use std::time::{Duration, Instant};

use gpui::{
    Context, KeyDownEvent, ModifiersChangedEvent, MouseMoveEvent, ScrollDelta, ScrollWheelEvent,
    TouchPhase, Window, point, px,
};
use superapp_core::OverlayMode;

use crate::overview::compute_overview_grid;

use super::{FOOTER_HEIGHT, SWITCHER_HUD_DELAY_MS, SuperappShell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    /// Pass through to macOS (genuine OS shortcuts like `Cmd+Tab`, `Cmd+H`, `Cmd+M`).
    Ignored,
    /// Handled without mutating panel contents (keeps warm `PanelView` cache intact).
    HandledUiOnly,
    /// Handled with panel/workspace state mutation (invalidates `PanelView` cache).
    Handled,
}

fn sanitize_single_line_paste(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control() {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

impl SuperappShell {
    pub(super) fn on_stage_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay != OverlayMode::None
            || self.state.overview_open
            || self.state.locus_switcher.is_some()
        {
            return;
        }
        let delta = event.delta.pixel_delta(px(28.0));
        let dx: f32 = delta.x.into();
        let dy: f32 = delta.y.into();

        // Require clearly horizontal intent (0.9 ratio) so slightly diagonal vertical scrolling
        // never nudges the horizontal stage camera.
        let pan = if dx.abs() > 0.5 && dx.abs() >= dy.abs() * 0.9 {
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

    pub(super) fn on_overview_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.overview_open
            || self.state.overlay != OverlayMode::None
            || self.state.locus_switcher.is_some()
        {
            return;
        }
        let stage_h = (self.last_viewport_height - FOOTER_HEIGHT).max(200.0);
        let grid = compute_overview_grid(
            self.state.loci.len().max(1),
            self.last_viewport_width,
            stage_h,
        );
        let max_scroll = (grid.content_height - stage_h).max(0.0);
        if max_scroll <= 0.5 {
            if self.overview_scroll_y != 0.0 {
                self.overview_scroll_y = 0.0;
                cx.notify();
            }
            return;
        }
        let delta = event.delta.pixel_delta(px(28.0));
        let dy: f32 = delta.y.into();
        if dy.abs() > 0.25 {
            let next = (self.overview_scroll_y - dy).clamp(0.0, max_scroll);
            if (next - self.overview_scroll_y).abs() > 0.1 {
                self.overview_scroll_y = next;
                cx.notify();
            }
        }
    }

    /// Horizontal trackpad swipe / `Shift+Wheel` gesture over Sidebar:
    /// steps in-place between parent <-> child cleanly (once per trackpad swipe,
    /// ignoring momentum tail, while allowing consecutive discrete mouse wheel notches).
    pub(super) fn on_sidebar_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay != OverlayMode::None
            || self.state.overview_open
            || self.state.locus_switcher.is_some()
        {
            return;
        }
        let now = Instant::now();
        let is_discrete = matches!(event.delta, ScrollDelta::Lines(_));
        match event.touch_phase {
            TouchPhase::Started => {
                self.sidebar_hscroll_accum = 0.0;
                self.sidebar_hscroll_locked = false;
                self.sidebar_hscroll_in_momentum = false;
            }
            TouchPhase::Ended => {
                let was_horizontal =
                    self.sidebar_hscroll_locked || self.sidebar_hscroll_accum.abs() > 0.5;
                self.sidebar_hscroll_accum = 0.0;
                self.sidebar_hscroll_in_momentum = true;
                self.sidebar_hscroll_last_at = now;
                if was_horizontal {
                    cx.stop_propagation();
                }
                return;
            }
            TouchPhase::Moved => {}
        }

        if now.duration_since(self.sidebar_hscroll_last_at).as_millis() > 280 {
            self.sidebar_hscroll_accum = 0.0;
            self.sidebar_hscroll_locked = false;
            self.sidebar_hscroll_in_momentum = false;
        }
        self.sidebar_hscroll_last_at = now;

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

        // Dominant horizontal gesture over Sidebar is always consumed here (never leaks to Main).
        cx.stop_propagation();

        if !is_discrete && (self.sidebar_hscroll_in_momentum || self.sidebar_hscroll_locked) {
            return;
        }

        if (pan > 0.0 && self.sidebar_hscroll_accum < 0.0)
            || (pan < 0.0 && self.sidebar_hscroll_accum > 0.0)
        {
            self.sidebar_hscroll_accum = 0.0;
        }
        self.sidebar_hscroll_accum += pan;

        let threshold = if is_discrete { 20.0 } else { 36.0 };
        if self.sidebar_hscroll_accum.abs() >= threshold {
            let forward = self.sidebar_hscroll_accum > 0.0;
            self.sidebar_hscroll_accum = 0.0;
            if !is_discrete {
                self.sidebar_hscroll_locked = true;
            }
            if self.state.step_sidebar_depth(forward) {
                self.editing_panel = None;
                self.notify_state_changed(cx);
            }
        }
    }

    pub(super) fn ensure_active_locus_visible_in_overview(&mut self) {
        let stage_h = (self.last_viewport_height - FOOTER_HEIGHT).max(200.0);
        let grid = compute_overview_grid(
            self.state.loci.len().max(1),
            self.last_viewport_width,
            stage_h,
        );
        let max_scroll = (grid.content_height - stage_h).max(0.0);
        if max_scroll <= 0.5 {
            self.overview_scroll_y = 0.0;
            return;
        }
        let row = self.state.active_locus / grid.cols;
        let tile_top = grid.origin_y + (row as f32) * (grid.tile_h_full + grid.gap);
        let tile_bottom = tile_top + grid.tile_h_full;
        let pad = 24.0;
        if tile_top - self.overview_scroll_y < pad {
            self.overview_scroll_y = (tile_top - pad).clamp(0.0, max_scroll);
        } else if tile_bottom - self.overview_scroll_y > stage_h - pad {
            self.overview_scroll_y = (tile_bottom - stage_h + pad).clamp(0.0, max_scroll);
        }
    }

    /// Processes a keystroke and returns whether it was handled (suppressing macOS `NSBeep`).
    pub(super) fn process_key_down(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> KeyOutcome {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let key = ks.key.as_str();

        // Always allow Cmd+Q, even while Ctrl+Tab switcher or an overlay is open.
        if cmd && key == "q" {
            cx.quit();
            return KeyOutcome::HandledUiOnly;
        }

        // macOS Cmd+Tab-style Ctrl+Tab MRU Locus switcher:
        // - Single quick Ctrl+Tab (< 180ms) + release switches instantly with ZERO UI flash!
        // - Holding Ctrl (>= 180ms) or pressing a 2nd Tab reveals the typographic strip + live preview.
        if ctrl && !cmd && key == "tab" {
            self.editing_panel = None;
            let was_open = self.state.locus_switcher.is_some();
            if !was_open {
                self.switcher_return_to_overview = self.state.overview_open;
            }
            self.overview_spring.set_target(0.0);
            let blurred = self.state.step_locus_switcher(shift);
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
                        if shell.switcher_generation == token
                            && shell.state.locus_switcher.is_some()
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
            return if blurred {
                KeyOutcome::Handled
            } else {
                KeyOutcome::HandledUiOnly
            };
        }

        if self.state.locus_switcher.is_some() {
            match key {
                "escape" => {
                    self.cancel_switcher_now();
                    return KeyOutcome::HandledUiOnly;
                }
                "tab" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(shift);
                    return KeyOutcome::HandledUiOnly;
                }
                "right" | "l" | "down" | "j" | "d" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(false);
                    return KeyOutcome::HandledUiOnly;
                }
                "left" | "h" | "up" | "k" | "a" | "`" | "~" => {
                    self.switcher_hud_visible = true;
                    self.state.step_locus_switcher(true);
                    return KeyOutcome::HandledUiOnly;
                }
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    if let Ok(n) = key.parse::<usize>()
                        && self.state.select_locus_switcher_by_locus_index(n - 1)
                    {
                        self.switcher_hud_visible = true;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "enter" => {
                    self.switcher_generation = self.switcher_generation.wrapping_add(1);
                    self.switcher_hud_visible = false;
                    self.switcher_return_to_overview = false;
                    if self.state.commit_locus_switcher() {
                        self.overview_spring.snap(0.0);
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                _ => return KeyOutcome::HandledUiOnly,
            }
        }

        // Global Cmd shortcuts
        if cmd {
            let modal_open = self.state.overlay != OverlayMode::None;
            match key {
                "k" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    let blurred = if self.state.overlay == OverlayMode::Launcher {
                        self.state.overlay = OverlayMode::None;
                        self.state.launcher_query.clear();
                        false
                    } else {
                        self.state.launcher_selected = 0;
                        self.state.overlay = OverlayMode::Launcher;
                        self.state.blur_all_list_filters(None)
                    };
                    self.editing_panel = None;
                    return if blurred {
                        KeyOutcome::Handled
                    } else {
                        KeyOutcome::HandledUiOnly
                    };
                }
                "o" | "0" => {
                    let next = !self.state.overview_open;
                    self.trigger_overview_toggle(next);
                    return KeyOutcome::HandledUiOnly;
                }
                "y" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    let blurred = if self.state.overlay == OverlayMode::History {
                        self.state.overlay = OverlayMode::None;
                        false
                    } else {
                        self.state.overlay = OverlayMode::History;
                        self.state.blur_all_list_filters(None)
                    };
                    self.editing_panel = None;
                    return if blurred {
                        KeyOutcome::Handled
                    } else {
                        KeyOutcome::HandledUiOnly
                    };
                }
                "/" | "?" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    let blurred = if self.state.overlay == OverlayMode::Help {
                        self.state.overlay = OverlayMode::None;
                        false
                    } else {
                        self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                        self.state.overlay = OverlayMode::Help;
                        self.state.blur_all_list_filters(None)
                    };
                    self.editing_panel = None;
                    return if blurred {
                        KeyOutcome::Handled
                    } else {
                        KeyOutcome::HandledUiOnly
                    };
                }
                "l" if shift => {
                    self.editing_panel = None;
                    self.state.overlay = OverlayMode::None;
                    self.state.launcher_query.clear();
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                    self.state.open_effects_panel(None, true);
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "i" => {
                    if shift {
                        self.state.overview_open = false;
                        self.overview_spring.set_target(0.0);
                        let blurred = if self.state.overlay == OverlayMode::ContextInspector {
                            self.state.overlay = OverlayMode::None;
                            false
                        } else {
                            self.state.overlay = OverlayMode::ContextInspector;
                            self.state.blur_all_list_filters(None)
                        };
                        return if blurred {
                            KeyOutcome::Handled
                        } else {
                            KeyOutcome::HandledUiOnly
                        };
                    }
                    self.state.copy_focused_context_effect();
                    return KeyOutcome::Handled;
                }
                "c" => {
                    return if self.copy_selected_text(cx) {
                        KeyOutcome::Handled
                    } else {
                        KeyOutcome::HandledUiOnly
                    };
                }
                "v" => {
                    if let Some(pasted) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        if self.state.overlay == OverlayMode::Launcher {
                            let clean = sanitize_single_line_paste(&pasted);
                            if !clean.is_empty() {
                                self.state.launcher_query.push_str(&clean);
                                self.state.launcher_selected = 0;
                            }
                            return KeyOutcome::HandledUiOnly;
                        }
                        if self.state.overlay == OverlayMode::None && !self.state.overview_open {
                            if self.state.is_focused_filter_active() {
                                let clean = sanitize_single_line_paste(&pasted);
                                if !clean.is_empty() {
                                    self.state.list_filter_type(&clean);
                                    return KeyOutcome::Handled;
                                }
                            } else if let Some(ed_id) = self.editing_panel
                                && Some(ed_id) == self.state.focused_panel_id()
                                && let Some(cur) = self
                                    .state
                                    .panels
                                    .get(&ed_id)
                                    .and_then(|p| p.editor_text())
                                    .map(|s| s.to_string())
                            {
                                self.state.edit_focused_text(format!("{}{}", cur, pasted));
                                return KeyOutcome::Handled;
                            }
                        }
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "enter" if self.state.overlay == OverlayMode::Launcher => {
                    self.confirm_launcher(true, shift, alt);
                    return KeyOutcome::Handled;
                }
                "[" => {
                    if self.state.overlay == OverlayMode::None
                        || self.state.overlay == OverlayMode::History
                    {
                        self.editing_panel = None;
                        if self.state.overview_open {
                            self.state.overview_open = false;
                            self.overview_spring.set_target(0.0);
                        }
                        self.state.nav_back();
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "]" => {
                    if self.state.overlay == OverlayMode::None
                        || self.state.overlay == OverlayMode::History
                    {
                        self.editing_panel = None;
                        if self.state.overview_open {
                            self.state.overview_open = false;
                            self.overview_spring.set_target(0.0);
                        }
                        self.state.nav_forward();
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    if modal_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Ok(n) = key.parse::<usize>() {
                        if alt {
                            if !self.state.overview_open {
                                self.state.activate_sidebar_index(n - 1);
                                self.animate_camera_to_focus();
                                return KeyOutcome::Handled;
                            }
                            return KeyOutcome::HandledUiOnly;
                        }
                        self.editing_panel = None;
                        self.state.overview_open = false;
                        self.overview_spring.set_target(0.0);
                        self.state.switch_locus_index(n - 1);
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                }
                "\\" | "b" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if shift {
                        self.state.toggle_sidebar_focus();
                    } else {
                        self.state.toggle_sidebar();
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "up" if alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    self.state.cycle_sidebar_hierarchy(-1);
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "down" if alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    self.state.cycle_sidebar_hierarchy(1);
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "a" => {
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel != self.state.focused_panel_id()
                    {
                        if shift {
                            self.state.clear_marks_in_focused_list();
                            return KeyOutcome::Handled;
                        } else if self.state.toggle_mark_all_in_focused_list() {
                            return KeyOutcome::Handled;
                        }
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "d" => {
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel != self.state.focused_panel_id()
                    {
                        if !self.state.clear_marks_in_focused_list() {
                            self.selection.borrow_mut().clear();
                            return KeyOutcome::HandledUiOnly;
                        }
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "z" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if shift {
                        self.state.dispatch_local_redo();
                    } else {
                        self.state.dispatch_local_undo();
                    }
                    return KeyOutcome::Handled;
                }
                "s" if shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_sidebar(pid);
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "m" if shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_main(pid);
                        self.snap_camera_to_active_locus();
                    }
                    return KeyOutcome::Handled;
                }
                "e" if shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.extract_panel_to_new_locus(pid);
                        self.snap_camera_to_active_locus();
                    }
                    return KeyOutcome::Handled;
                }
                "s" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "note.save");
                    }
                    return KeyOutcome::Handled;
                }
                "w" => {
                    if modal_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    let prev_locus_id = self.state.current_locus().id;
                    self.editing_panel = None;
                    self.state.close_focused_panel();
                    if self.state.current_locus().id != prev_locus_id {
                        self.snap_camera_to_active_locus();
                    } else {
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "left" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    self.editing_panel = None;
                    self.state.focus_left();
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "right" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    self.editing_panel = None;
                    self.state.focus_right();
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "enter" if !modal_open && !self.state.overview_open => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "draft.send");
                    }
                    return KeyOutcome::Handled;
                }
                // Let unhandled OS shortcuts (Cmd+Tab, Cmd+H, Cmd+M, Ctrl+Cmd+F, etc.) pass cleanly to macOS.
                _ => return KeyOutcome::Ignored,
            }
        }

        // Escape
        if key == "escape" {
            if self.state.overlay != OverlayMode::None {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.overview_open {
                self.trigger_overview_toggle(false);
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.blur_focused_list_filter() {
                return KeyOutcome::Handled;
            }
            if self.editing_panel.is_some()
                && self.editing_panel == self.state.focused_panel_id()
            {
                self.editing_panel = None;
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.clear_marks_in_focused_list() {
                return KeyOutcome::Handled;
            }
            self.selection.borrow_mut().clear();
            return KeyOutcome::HandledUiOnly;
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
                    self.trigger_overview_toggle(false);
                }
                "right" | "l" => {
                    let next = (self.state.active_locus + 1).min(max_idx);
                    self.state.switch_locus_index(next);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "left" | "h" => {
                    let prev = self.state.active_locus.saturating_sub(1);
                    self.state.switch_locus_index(prev);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "down" | "j" => {
                    let next = (self.state.active_locus + grid.cols).min(max_idx);
                    self.state.switch_locus_index(next);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "up" | "k" => {
                    let prev = self.state.active_locus.saturating_sub(grid.cols);
                    self.state.switch_locus_index(prev);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                _ => {}
            }
            return KeyOutcome::HandledUiOnly;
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
                    return KeyOutcome::HandledUiOnly;
                }
                "up" => {
                    self.state.launcher_selected = self.state.launcher_selected.saturating_sub(1);
                    return KeyOutcome::HandledUiOnly;
                }
                "backspace" => {
                    self.state.launcher_query.pop();
                    self.state.launcher_selected = 0;
                    return KeyOutcome::HandledUiOnly;
                }
                "space" => {
                    self.state.launcher_query.push(' ');
                    self.state.launcher_selected = 0;
                    return KeyOutcome::HandledUiOnly;
                }
                "enter" => {
                    self.confirm_launcher(false, shift, alt);
                    return KeyOutcome::Handled;
                }
                _ => {
                    if !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.state.launcher_query.push_str(ch);
                        self.state.launcher_selected = 0;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
            }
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
            return KeyOutcome::HandledUiOnly;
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
            return KeyOutcome::Handled;
        }

        // Direct text editing inside Editor panels
        if let Some(ed_id) = self.editing_panel
            && Some(ed_id) == self.state.focused_panel_id()
            && self
                .state
                .panels
                .get(&ed_id)
                .is_some_and(|p| p.is_editable())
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
            return KeyOutcome::Handled;
        }

        // Normal stage & sidebar keyboard navigation (never falls through -> ZERO macOS beep!)
        match key {
            "?" | "f1" => {
                self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                self.state.overlay = OverlayMode::Help;
                self.editing_panel = None;
                if self.state.blur_all_list_filters(None) {
                    KeyOutcome::Handled
                } else {
                    KeyOutcome::HandledUiOnly
                }
            }
            "/" if shift => {
                self.help_scroll.set_offset(point(px(0.0), px(0.0)));
                self.state.overlay = OverlayMode::Help;
                self.editing_panel = None;
                if self.state.blur_all_list_filters(None) {
                    KeyOutcome::Handled
                } else {
                    KeyOutcome::HandledUiOnly
                }
            }
            "/" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.focus_list_filter(fid);
                }
                KeyOutcome::Handled
            }
            "down" | "j" => {
                self.state.move_focused_selection(1, shift);
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "up" | "k" => {
                self.state.move_focused_selection(-1, shift);
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "left" | "h" if !shift => {
                self.state.focus_left();
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "right" | "l" if !shift => {
                self.state.focus_right();
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "space" => {
                self.state.trigger_space_action();
                KeyOutcome::Handled
            }
            "enter" => {
                if let Some(fid) = self.state.focused_panel_id()
                    && self.state.preview_panel_id().is_none()
                    && self
                        .state
                        .panels
                        .get(&fid)
                        .is_some_and(|p| p.is_editable())
                {
                    self.editing_panel = Some(fid);
                    KeyOutcome::HandledUiOnly
                } else {
                    self.state.trigger_primary_open();
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                }
            }
            "-" | "_" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.narrow");
                    self.animate_camera_to_focus();
                }
                KeyOutcome::Handled
            }
            "=" | "+" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.widen");
                    self.animate_camera_to_focus();
                }
                KeyOutcome::Handled
            }
            _ => {
                if !ks.modifiers.control && self.state.run_focused_shortcut(key, shift) {
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                // Consume unbound non-Cmd keys (including unbound Ctrl+*) so macOS never beeps.
                KeyOutcome::HandledUiOnly
            }
        }
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.process_key_down(event, cx) {
            KeyOutcome::Ignored => {}
            KeyOutcome::HandledUiOnly => {
                self.pointer_hover_enabled = false;
                cx.stop_propagation();
                self.flush_effects(cx);
                self.notify_ui_only_changed(cx);
            }
            KeyOutcome::Handled => {
                self.pointer_hover_enabled = false;
                cx.stop_propagation();
                self.flush_effects(cx);
                self.notify_state_changed(cx);
            }
        }
    }

    pub(super) fn scroll_help_by(&self, delta_y: f32) {
        let cur: f32 = self.help_scroll.offset().y.into();
        let max_h: f32 = self.help_scroll.max_offset().height.into();
        let next = (cur - delta_y).clamp(-max_h.max(0.0), 0.0);
        self.help_scroll.set_offset(point(px(0.0), px(next)));
    }

    pub(super) fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.locus_switcher.is_some() && !event.modifiers.control {
            self.commit_switcher_now(cx);
        }
    }

    pub(super) fn on_root_mouse_move(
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
}
