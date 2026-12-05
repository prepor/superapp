//! Keyboard, modifier, mouse-move, and trackpad/wheel gesture handling for `SuperappShell`.
//!
//! Guarantees zero macOS `NSBeep`s by stopping propagation on every handled keystroke
//! while passing through genuine OS-level `Cmd+*` shortcuts (`Cmd+Tab`, `Cmd+H`, `Cmd+M`).

use std::time::{Duration, Instant};

use gpui::{
    Context, KeyDownEvent, ModifiersChangedEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    ScrollDelta, ScrollStrategy, ScrollWheelEvent, TouchPhase, Window, point, px,
};
use superapp_core::OverlayMode;
use superapp_terminal::{VtKey, VtMods};

use crate::overview::compute_overview_grid;
use crate::text_input::{TextKeyInput, apply_macos_text_key};

use super::{SWITCHER_HUD_DELAY_MS, SuperappShell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyOutcome {
    /// Pass through to macOS (genuine OS shortcuts like `Cmd+Tab`, `Cmd+H`, `Cmd+M`).
    Ignored,
    /// Handled without mutating panel contents (keeps warm `PanelView` cache intact).
    HandledUiOnly,
    /// Handled with panel/workspace state mutation (invalidates `PanelView` cache).
    Handled,
}

fn text_key_input<'a>(
    ks: &'a gpui::Keystroke,
    multiline: bool,
    clipboard_text: Option<&'a str>,
) -> TextKeyInput<'a> {
    text_key_input_with_tab(ks, multiline, false, clipboard_text)
}

fn text_key_input_with_tab<'a>(
    ks: &'a gpui::Keystroke,
    multiline: bool,
    tab_inserts_literal: bool,
    clipboard_text: Option<&'a str>,
) -> TextKeyInput<'a> {
    TextKeyInput {
        key: ks.key.as_str(),
        key_char: ks.key_char.as_deref(),
        cmd: ks.modifiers.platform,
        ctrl: ks.modifiers.control,
        alt: ks.modifiers.alt,
        shift: ks.modifiers.shift,
        multiline,
        tab_inserts_literal,
        clipboard_text,
    }
}

fn is_editor_auto_entry_shortcut(ks: &gpui::Keystroke) -> bool {
    let key = ks.key.as_str();
    let m = &ks.modifiers;
    if m.platform && !m.control && !m.alt {
        // Never auto-enter an editor on `Cmd+Backspace` / `Cmd+Delete` — those discard a draft
        // when not actively editing text!
        return matches!(key, "a" | "v") && !m.shift;
    }
    if m.control && !m.platform && !m.alt {
        return matches!(key, "a" | "e");
    }
    false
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
            || self.state.is_fullscreen()
            || self.state.locus_switcher.is_some()
            || self.is_point_over_zoomed_viewer(event.position)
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
            self.deferred_camera_pan = false;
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
        let stage_h = (self.last_viewport_height - self.effective_footer_height()).max(200.0);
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
            || self.state.is_fullscreen()
            || self.state.locus_switcher.is_some()
            || self.is_point_over_zoomed_viewer(event.position)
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
        let stage_h = (self.last_viewport_height - self.effective_footer_height()).max(200.0);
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

    /// Dispatches standard macOS text editing shortcuts (`Cmd+A/C/X/V`, `Cmd/Opt+Arrows/Delete`,
    /// `Ctrl+A/E/B/F/P/N/H/D/K/U/W/T/O/Y`, `Shift` selection) when Launcher, Filter, or an
    /// Editor surface is active. Returns `None` for shell-owned keys so normal routing proceeds.
    fn process_active_text_input(
        &mut self,
        ks: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> Option<KeyOutcome> {
        let cmd = ks.modifiers.platform;
        let ctrl = ks.modifiers.control;
        let alt = ks.modifiers.alt;
        let shift = ks.modifiers.shift;
        let key = ks.key.as_str();

        let clipboard_owned = if cmd && !ctrl && !alt && !shift && key == "v" {
            cx.read_from_clipboard().and_then(|c| c.text())
        } else {
            None
        };

        // 1. Launcher query input (single-line)
        if self.state.overlay == OverlayMode::Launcher {
            // Cmd+Up / Cmd+Down jump Launcher selection to top/bottom (handled in global Cmd block).
            // Unmodified Home / End also jump Launcher selection when the query is empty.
            if (cmd && !ctrl && !alt && matches!(key, "up" | "down"))
                || (!cmd
                    && !ctrl
                    && !alt
                    && !shift
                    && matches!(key, "home" | "end")
                    && self.state.launcher_query.is_empty())
            {
                return None;
            }
            let outcome = {
                let mut cur = self.launcher_cursor.borrow_mut();
                apply_macos_text_key(
                    &mut self.state.launcher_query,
                    &mut cur,
                    &mut self.text_kill_ring,
                    text_key_input(ks, false, clipboard_owned.as_deref()),
                )
            };
            if !outcome.handled {
                return None;
            }
            if outcome.text_changed {
                self.state.launcher_selected = 0;
                self.launcher_scroll.set_offset(point(px(0.0), px(0.0)));
            }
            if let Some(copied) = outcome.copy_to_clipboard {
                self.state.emit_copy_text(copied);
                return Some(KeyOutcome::Handled);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }

        // 1.5 Help modal focused-by-open search input (single-line)
        if self.state.overlay == OverlayMode::Help {
            let is_help_scroll_key = (cmd && !ctrl && !alt && matches!(key, "up" | "down"))
                || (!cmd && !ctrl && !alt && matches!(key, "up" | "down" | "pageup" | "pagedown"))
                || (ctrl && !cmd && !alt && matches!(key, "d" | "u"))
                || (!cmd
                    && !ctrl
                    && !alt
                    && self.help_query.is_empty()
                    && (matches!(key, "home" | "end" | "space" | "?" | "f1")
                        || (key == "/" && shift)));
            if is_help_scroll_key {
                return None;
            }
            let outcome = {
                let mut cur = self.help_cursor.borrow_mut();
                apply_macos_text_key(
                    &mut self.help_query,
                    &mut cur,
                    &mut self.text_kill_ring,
                    text_key_input(ks, false, clipboard_owned.as_deref()),
                )
            };
            if !outcome.handled {
                return None;
            }
            if outcome.text_changed {
                self.help_scroll.set_offset(point(px(0.0), px(0.0)));
            }
            if let Some(copied) = outcome.copy_to_clipboard {
                self.state.emit_copy_text(copied);
                return Some(KeyOutcome::Handled);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }

        if self.state.overlay != OverlayMode::None || self.state.overview_open {
            return None;
        }

        // Global workspace navigation (`⌘←/→` between panels, `⌘↑/↓` sidebar hierarchies) ALWAYS
        // takes precedence even inside active text inputs (Notes editor, PathBar, Filter, Form, Composer).
        if cmd && !ctrl && !alt && !shift && matches!(key, "left" | "right" | "up" | "down") {
            return None;
        }

        // 1.8 Active Files PathBar inline prompt (`GoTo`, `NewDir`, `Rename`, `ConfirmDelete`).
        if let Some(fid) = self.state.focused_panel_id() {
            let pb_info = match self.state.panels.get(&fid).map(|p| &p.state) {
                Some(superapp_core::PanelState::FilesDir { path_bar, .. })
                | Some(superapp_core::PanelState::FilesCard { path_bar, .. }) => match path_bar {
                    superapp_core::PathBarMode::GoTo { input, .. } => Some((1u8, input.clone())),
                    superapp_core::PathBarMode::NewDir { input } => Some((2u8, input.clone())),
                    superapp_core::PathBarMode::Rename { input, .. } => Some((3u8, input.clone())),
                    superapp_core::PathBarMode::ConfirmDelete { .. } => Some((4u8, String::new())),
                    superapp_core::PathBarMode::Breadcrumbs => None,
                },
                _ => None,
            };
            if let Some((mode_tag, mut text)) = pb_info {
                if key == "escape" && !cmd && !ctrl && !alt {
                    self.state.files_cancel_path_bar(fid);
                    return Some(KeyOutcome::Handled);
                }
                if key == "enter" && !cmd && !ctrl && !alt && !shift {
                    self.state.files_submit_path_bar(fid);
                    self.animate_camera_to_focus();
                    return Some(KeyOutcome::Handled);
                }
                if mode_tag == 4 {
                    // ConfirmDelete only accepts Enter (confirm) or Escape (cancel) above.
                    return Some(KeyOutcome::HandledUiOnly);
                }
                if mode_tag == 1 {
                    if key == "tab" && !cmd && !ctrl && !alt {
                        if self.state.files_accept_path_completion(fid, None)
                            && let Some(superapp_core::PanelState::FilesDir {
                                path_bar: superapp_core::PathBarMode::GoTo { input, .. },
                                ..
                            }) = self.state.panels.get(&fid).map(|p| &p.state)
                        {
                            self.path_bar_cursor.borrow_mut().move_to_end(input);
                        }
                        return Some(KeyOutcome::Handled);
                    }
                    if (!cmd && !ctrl && !alt && key == "down")
                        || (ctrl && !cmd && !alt && key == "n")
                    {
                        self.state.files_step_path_completion(fid, 1);
                        return Some(KeyOutcome::Handled);
                    }
                    if (!cmd && !ctrl && !alt && key == "up")
                        || (ctrl && !cmd && !alt && key == "p")
                    {
                        self.state.files_step_path_completion(fid, -1);
                        return Some(KeyOutcome::Handled);
                    }
                }
                let outcome = {
                    let mut cur = self.path_bar_cursor.borrow_mut();
                    apply_macos_text_key(
                        &mut text,
                        &mut cur,
                        &mut self.text_kill_ring,
                        text_key_input(ks, false, clipboard_owned.as_deref()),
                    )
                };
                if !outcome.handled {
                    if !cmd {
                        return Some(KeyOutcome::HandledUiOnly);
                    }
                    return None;
                }
                if outcome.text_changed {
                    self.state.files_set_path_bar_input(fid, text);
                }
                if let Some(copied) = outcome.copy_to_clipboard {
                    self.state.emit_copy_text(copied);
                    return Some(KeyOutcome::Handled);
                }
                return if outcome.text_changed {
                    Some(KeyOutcome::Handled)
                } else {
                    Some(KeyOutcome::HandledUiOnly)
                };
            }
        }

        // 2. ListView filter input (single-line)
        if self.state.is_focused_filter_active()
            && let Some(fid) = self.state.focused_panel_id()
            && let Some(mut text) = self
                .state
                .panels
                .get(&fid)
                .and_then(|p| p.list_state())
                .map(|l| l.filter_text.clone())
        {
            let outcome = {
                let mut cur = self.filter_cursor.borrow_mut();
                apply_macos_text_key(
                    &mut text,
                    &mut cur,
                    &mut self.text_kill_ring,
                    text_key_input(ks, false, clipboard_owned.as_deref()),
                )
            };
            if !outcome.handled {
                return None;
            }
            if outcome.text_changed {
                self.state.set_list_filter_text(fid, text);
                self.reset_list_scroll(fid);
                self.refresh_mail_fts(fid);
                self.refresh_calendar_fts(fid);
            }
            if let Some(copied) = outcome.copy_to_clipboard {
                self.state.emit_copy_text(copied);
                return Some(KeyOutcome::Handled);
            }
            if outcome.text_changed {
                return Some(KeyOutcome::Handled);
            }
            if cmd && !ctrl && !alt && !shift && key == "c" && self.copy_selected_text(cx) {
                return Some(KeyOutcome::Handled);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }

        // 2.2 Calendar Grid / Month inline filter input (single-line)
        if let Some(fid) = self.state.focused_panel_id()
            && let Some(mut text) = self.state.panels.get(&fid).and_then(|p| match &p.state {
                superapp_core::PanelState::CalendarGrid {
                    filter_focused: true,
                    filter_text,
                    ..
                }
                | superapp_core::PanelState::CalendarMonth {
                    filter_focused: true,
                    filter_text,
                    ..
                } => Some(filter_text.clone()),
                _ => None,
            })
        {
            if matches!(key, "escape" | "enter") && !cmd && !ctrl && !alt {
                if let Some(p) = self.state.panels.get_mut(&fid) {
                    match &mut p.state {
                        superapp_core::PanelState::CalendarGrid { filter_focused, .. }
                        | superapp_core::PanelState::CalendarMonth { filter_focused, .. } => {
                            *filter_focused = false;
                        }
                        _ => {}
                    }
                }
                return Some(KeyOutcome::Handled);
            }
            let outcome = {
                let mut cur = self.filter_cursor.borrow_mut();
                apply_macos_text_key(
                    &mut text,
                    &mut cur,
                    &mut self.text_kill_ring,
                    text_key_input(ks, false, clipboard_owned.as_deref()),
                )
            };
            if !outcome.handled {
                return None;
            }
            if outcome.text_changed {
                self.state.set_calendar_filter_text(fid, text);
                self.refresh_calendar_fts(fid);
                return Some(KeyOutcome::Handled);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }

        // 2.5 Active Form TextLine input (To / Cc / Subject / Fastmail Token / Gmail Client ID)
        if let Some((fpid, field_id)) = self.active_form_field.clone()
            && Some(fpid) == self.state.focused_panel_id()
            && let Some(mut text) = self.form_field_value(fpid, &field_id)
        {
            // Tab / Shift+Tab cycles cleanly across form fields and into the draft body editor!
            if key == "tab" && !cmd && !ctrl && !alt {
                let order: &[&str] = match self.state.panels.get(&fpid).map(|p| &p.state) {
                    Some(superapp_core::PanelState::MailDraft { .. }) => &["to", "cc", "subject", "__body__"],
                    Some(superapp_core::PanelState::CalendarDraft { .. }) => &[
                        "title",
                        "start",
                        "end",
                        "zone",
                        "guests",
                        "location",
                        "reminders",
                        "recurrence",
                        "__body__",
                    ],
                    Some(superapp_core::PanelState::MailAccountSetup {
                        provider: superapp_core::MailProviderKind::Fastmail,
                        ..
                    }) => &["display_name", "token"],
                    Some(superapp_core::PanelState::MailAccountSetup {
                        provider: superapp_core::MailProviderKind::Gmail,
                        ..
                    }) => &["client_id", "client_secret"],
                    Some(superapp_core::PanelState::CalendarAvailability { .. }) => {
                        &["avail_date", "avail_window", "avail_zone"]
                    }
                    Some(superapp_core::PanelState::AgentSettings { .. }) => &["api_key"],
                    Some(superapp_core::PanelState::SystemSync { .. }) => {
                        if self.state.store.sync.configured {
                            &["device_name", "pairing_token"]
                        } else {
                            &["device_name", "relay_url", "relay_token", "pairing_token"]
                        }
                    }
                    _ => &[],
                };
                if let Some(pos) = order.iter().position(|f| *f == field_id.as_str()) {
                    // Skip conditionally hidden fields (e.g. RRULE when repeat == None) cleanly.
                    for step in 1..=order.len() {
                        let next_idx = if shift {
                            (pos + order.len() - (step % order.len())) % order.len()
                        } else {
                            (pos + step) % order.len()
                        };
                        let next_field = order[next_idx];
                        if next_field == "__body__" {
                            self.active_form_field = None;
                            self.editing_panel = Some(fpid);
                            if let Some(body) = self
                                .state
                                .panels
                                .get(&fpid)
                                .and_then(|p| p.editor_text())
                            {
                                self.editor_cursor.borrow_mut().move_to_end(body);
                            }
                            return Some(KeyOutcome::HandledUiOnly);
                        } else if let Some(val) = self.form_field_value(fpid, next_field) {
                            self.active_form_field = Some((fpid, next_field.to_string()));
                            self.form_cursor.borrow_mut().move_to_end(&val);
                            return Some(KeyOutcome::HandledUiOnly);
                        }
                    }
                    return Some(KeyOutcome::HandledUiOnly);
                }
            }

            let custom_meta = self.state.custom_panel_input_meta(fpid, &field_id);
            let is_custom_input = matches!(
                self.state.panels.get(&fpid).map(|p| &p.state),
                Some(superapp_core::PanelState::CustomPanel { .. })
            );
            let is_multiline = custom_meta.map(|(m, _, _)| m).unwrap_or(false);

            if !is_custom_input && key == "enter" && !cmd && !ctrl && !alt && !shift {
                let submit_action = match self.state.panels.get(&fpid).map(|p| &p.state) {
                    Some(superapp_core::PanelState::RssAddFeed { .. }) if field_id == "url" => {
                        Some("rss.add_feed.submit")
                    }
                    Some(superapp_core::PanelState::RssImport { .. }) if field_id == "input" => {
                        Some("rss.import.submit")
                    }
                    _ => None,
                };
                if let Some(act) = submit_action {
                    self.active_form_field = None;
                    self.state.run_panel_action(fpid, act);
                    self.animate_camera_to_focus();
                    return Some(KeyOutcome::Handled);
                }
            }

            if is_custom_input
                && key == "enter"
                && !ctrl
                && !alt
                && ((cmd && is_multiline) || (!cmd && !shift && !is_multiline))
            {
                let input_gen = self.active_custom_input_gen.unwrap_or(0);
                if self
                    .state
                    .submit_custom_panel_input(fpid, input_gen, &field_id)
                {
                    return Some(KeyOutcome::Handled);
                }
                return Some(KeyOutcome::HandledUiOnly);
            }

            let is_sync_secret = matches!(
                self.state.panels.get(&fpid).map(|p| &p.state),
                Some(superapp_core::PanelState::SystemSync { .. })
            ) && matches!(field_id.as_str(), "relay_token" | "pairing_token");
            let mut ephemeral_kill_ring = String::new();
            let outcome = {
                let mut cur = self.form_cursor.borrow_mut();
                let ring = if is_sync_secret {
                    &mut ephemeral_kill_ring
                } else {
                    &mut self.text_kill_ring
                };
                apply_macos_text_key(
                    &mut text,
                    &mut cur,
                    ring,
                    text_key_input(ks, is_multiline, clipboard_owned.as_deref()),
                )
            };
            if !outcome.handled {
                return None;
            }
            if outcome.text_changed {
                if !is_custom_input && key == "enter" && !cmd && !ctrl && !alt && !shift {
                let submit_action = match self.state.panels.get(&fpid).map(|p| &p.state) {
                    Some(superapp_core::PanelState::RssAddFeed { .. }) if field_id == "url" => {
                        Some("rss.add_feed.submit")
                    }
                    Some(superapp_core::PanelState::RssImport { .. }) if field_id == "input" => {
                        Some("rss.import.submit")
                    }
                    _ => None,
                };
                if let Some(act) = submit_action {
                    self.active_form_field = None;
                    self.state.run_panel_action(fpid, act);
                    self.animate_camera_to_focus();
                    return Some(KeyOutcome::Handled);
                }
            }

            if is_custom_input {
                    let on_change = custom_meta.and_then(|(_, oc, _)| oc);
                    let input_gen = self.active_custom_input_gen.unwrap_or(0);
                    self.state
                        .set_custom_panel_input(fpid, input_gen, &field_id, text, on_change);
                } else {
                    self.set_form_field_or_secret(fpid, &field_id, text);
                    let now_ms = self.now_ms(cx);
                    self.state.note_draft_edited(now_ms);
                }
                if let Some(updated) = self.form_field_value(fpid, &field_id) {
                    self.form_cursor.borrow_mut().clamp(&updated);
                }
            }
            if let Some(copied) = outcome.copy_to_clipboard {
                if !is_sync_secret {
                    self.state.emit_copy_text(copied);
                }
                return Some(KeyOutcome::Handled);
            }
            if outcome.text_changed {
                return Some(KeyOutcome::Handled);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }

        // 2.75 Inline `+ Context` (`⌘P`) open-panel picker inside AgentConversation
        let fid = self.state.focused_panel_id()?;
        if let Some(superapp_core::PanelState::AgentConversation {
            picker_open: true,
            picker_query,
            ..
        }) = self.state.panels.get(&fid).map(|p| &p.state)
            && !cmd
            && !ctrl
            && !alt
        {
            match key {
                "escape" => {
                    self.state.toggle_composer_picker(fid, Some(false));
                    return Some(KeyOutcome::Handled);
                }
                "up" => {
                    self.state.step_composer_picker(fid, -1);
                    return Some(KeyOutcome::Handled);
                }
                "down" => {
                    self.state.step_composer_picker(fid, 1);
                    return Some(KeyOutcome::Handled);
                }
                "enter" => {
                    if self.state.confirm_composer_picker(fid, None) {
                        self.editing_panel = Some(fid);
                    }
                    return Some(KeyOutcome::Handled);
                }
                "backspace" => {
                    let mut q = picker_query.clone();
                    q.pop();
                    self.state.set_composer_picker_query(fid, q);
                    return Some(KeyOutcome::Handled);
                }
                _ => {
                    if let Some(ch) = ks.key_char.as_deref()
                        && !ch.is_empty()
                        && !ch.chars().any(|c| c.is_control())
                    {
                        let mut q = picker_query.clone();
                        q.push_str(ch);
                        self.state.set_composer_picker_query(fid, q);
                        return Some(KeyOutcome::Handled);
                    }
                }
            }
        }

        // 3. Editable panel surface (MailDraft / AgentConversation / NotesEditor — multiline)
        let is_agent_chat = matches!(
            self.state.panels.get(&fid).map(|p| &p.state),
            Some(superapp_core::PanelState::AgentConversation { .. })
        );
        let is_notes_editor = matches!(
            self.state.panels.get(&fid).map(|p| &p.state),
            Some(superapp_core::PanelState::NotesEditor { .. })
        );
        let is_editable = self
            .state
            .panels
            .get(&fid)
            .is_some_and(|p| p.is_editable());
        if !is_editable {
            return None;
        }

        // `⌘I → ⌘V`: pasting a copied panel context (`superapp-panel: <kind> "<arg>"`) into an
        // Agent chat converts straight into an inspectable context pill!
        if is_agent_chat
            && cmd
            && !ctrl
            && !alt
            && !shift
            && key == "v"
            && let Some(ref clip) = clipboard_owned
            && self.state.try_paste_panel_context(fid, clip)
        {
            self.editing_panel = Some(fid);
            return Some(KeyOutcome::Handled);
        }

        let already_editing = self.editing_panel == Some(fid);
        if !already_editing && !is_editor_auto_entry_shortcut(ks) {
            return None;
        }

        // Plain `Enter` in AgentConversation sends the message (`Shift+Enter` falls through to insert `\n`).
        if is_agent_chat && !cmd && !ctrl && !alt && !shift && key == "enter" {
            if self.state.send_agent_composer(fid) {
                self.editor_cursor.borrow_mut().move_to_end("");
                self.scroll_focused_panel_edge(true);
            }
            return Some(KeyOutcome::Handled);
        }

        let mut text = self
            .state
            .panels
            .get(&fid)
            .and_then(|p| p.editor_text())
            .map(|s| s.to_string())?;

        if !already_editing {
            self.selection.borrow_mut().clear();
            self.editing_panel = Some(fid);
            let mut cur = self.editor_cursor.borrow_mut();
            if is_notes_editor
                && let Some(saved) = self.saved_editor_cursors.get(&fid).cloned()
            {
                *cur = saved;
                cur.clamp(&text);
            } else {
                cur.move_to_end(&text);
            }
        }

        let force_undo_break = (cmd && matches!(key, "v" | "x" | "backspace" | "delete"))
            || (alt && matches!(key, "backspace" | "delete"))
            || (ctrl && matches!(key, "k" | "u" | "w" | "y"))
            || key == "enter";

        let (before_anchor, before_head) = {
            let cur = self.editor_cursor.borrow();
            (cur.anchor, cur.head)
        };
        let outcome = {
            let mut cur = self.editor_cursor.borrow_mut();
            apply_macos_text_key(
                &mut text,
                &mut cur,
                &mut self.text_kill_ring,
                text_key_input_with_tab(ks, true, is_notes_editor, clipboard_owned.as_deref()),
            )
        };
        if !outcome.handled {
            return None;
        }
        {
            let cur = self.editor_cursor.borrow().clone();
            self.saved_editor_cursors.insert(fid, cur);
            self.caret_scroll_epoch = self.caret_scroll_epoch.wrapping_add(1);
        }
        if outcome.text_changed {
            let now_ms = self.now_ms(cx);
            if is_notes_editor {
                let (anchor, head) = {
                    let cur = self.editor_cursor.borrow();
                    (cur.anchor, cur.head)
                };
                self.state.edit_note_text_with_cursor_range(
                    fid,
                    text,
                    Some(before_anchor),
                    Some(before_head),
                    anchor,
                    head,
                    now_ms,
                    force_undo_break,
                );
            } else {
                self.state.edit_focused_text(text);
                self.state.note_draft_edited(now_ms);
            }
        }
        if let Some(copied) = outcome.copy_to_clipboard {
            self.state.emit_copy_text(copied);
            return Some(KeyOutcome::Handled);
        }
        if outcome.text_changed {
            return Some(KeyOutcome::Handled);
        }
        if cmd && !ctrl && !alt && !shift && key == "c" && self.copy_selected_text(cx) {
            return Some(KeyOutcome::Handled);
        }
        Some(KeyOutcome::HandledUiOnly)
    }

    fn try_run_cmd_backspace_action(&mut self, include_disconnect: bool) -> bool {
        let matches_action = |a: &superapp_core::PanelAction| {
            a.shortcut.as_deref() == Some("⌘⌫")
                || matches!(
                    a.id.as_str(),
                    "draft.discard"
                        | "thread.discard_draft"
                        | "cal_draft.discard"
                        | "agent.refuse_pending"
                        | "agent_settings.clear_key"
                        | "notes.trash"
                        | "notes.perm_delete"
                        | "notes.editor_trash"
                        | "notes.editor_perm_delete"
                )
                || (include_disconnect && a.id == "accounts.disconnect")
        };
        if let Some(fid) = self.state.focused_panel_id()
            && let Some(aid) = self.state.panel_view(fid).and_then(|v| {
                v.actions
                    .iter()
                    .find(|a| a.enabled && matches_action(a))
                    .map(|a| a.id.clone())
            })
        {
            self.active_form_field = None;
            self.editing_panel = None;
            self.state.run_panel_action(fid, &aid);
            self.animate_camera_to_focus();
            return true;
        }
        if !self.state.focused_has_marks()
            && let Some(prev_id) = self.state.preview_panel_id()
            && let Some(aid) = self.state.panel_view(prev_id).and_then(|v| {
                v.actions
                    .iter()
                    .find(|a| {
                        a.enabled
                            && matches!(
                                a.id.as_str(),
                                "draft.discard" | "thread.discard_draft" | "cal_draft.discard"
                            )
                    })
                    .map(|a| a.id.clone())
            })
        {
            self.active_form_field = None;
            self.editing_panel = None;
            self.state.run_panel_action(prev_id, &aid);
            self.animate_camera_to_focus();
            return true;
        }
        false
    }

    /// Processes a keystroke and returns whether it was handled (suppressing macOS `NSBeep`).
    pub(super) fn process_key_down(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> KeyOutcome {
        self.refresh_calendar_clock();
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let key = ks.key.as_str();

        // Always allow Cmd+Q, even while Ctrl+Tab switcher or an overlay is open.
        if cmd && key == "q" {
            if !self.flush_notes_on_quit() {
                return KeyOutcome::Handled;
            }
            if let Some(ref engine) = self.custom_panel_engine {
                engine.shutdown();
            }
            self.shutdown_terminals();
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
                            if shell.os_hooks.is_control_key_currently_pressed().unwrap_or(true) {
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

        // Shift+Cmd+Backspace (`⇧⌘⌫`) discards the active/previewed draft even while actively
        // typing in To/Cc/Subject/Body (plain `⌘⌫` while typing remains macOS delete-to-line-start,
        // and plain `⌘⌫` when NOT typing also discards the draft below).
        if cmd
            && shift
            && !ctrl
            && !alt
            && matches!(key, "backspace" | "delete")
            && self.state.overlay == OverlayMode::None
            && !self.state.overview_open
            && self.try_run_cmd_backspace_action(false)
        {
            return KeyOutcome::Handled;
        }

        // Terminal inline Find bar (when open and focused): owns typing, Enter/Shift+Enter, Up/Down,
        // Cmd+F (re-select query), and Esc (close bar & return focus to grid keeping selection).
        if self.state.overlay == OverlayMode::None
            && !self.state.overview_open
            && self.state.focused_terminal_find_focused()
            && let Some((fid, sid)) = self.state.focused_terminal_session()
            && let Some(outcome) = self.process_terminal_find_key(fid, &sid, ks, cx)
        {
            return outcome;
        }

        // Active native macOS text inputs (Launcher, ListView Filter, Editor) take precedence
        // for standard Cocoa / Emacs text editing shortcuts (Cmd+A/C/X/V, Cmd/Opt+Arrows/Delete,
        // Ctrl+A/E/B/F/P/N/H/D/K/U/W/T/O/Y, Shift selection) while passing shell Cmd shortcuts
        // (Cmd+Z/S/Enter/K/O/W/Y/I/1..9, Esc, OS Cmd+Tab/H/M) straight through below.
        if let Some(outcome) = self.process_active_text_input(ks, cx) {
            return outcome;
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
                        self.launcher_scroll.set_offset(point(px(0.0), px(0.0)));
                        self.state.overlay = OverlayMode::Launcher;
                        self.launcher_cursor
                            .borrow_mut()
                            .move_to_end(&self.state.launcher_query);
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
                        self.sync_history_selection_to_cursor();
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
                        self.help_query.clear();
                        false
                    } else {
                        self.open_help_overlay()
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
                "r" if shift => {
                    if let Some(fid) = self.state.focused_panel_id()
                        && let Some(p) = self.state.panels.get(&fid)
                        && p.key.kind.starts_with("rss.")
                    {
                        let act = if p.key.kind == "rss.feeds" {
                            "rss.feeds.refresh"
                        } else {
                            "rss.refresh"
                        };
                        self.state.run_panel_action(fid, act);
                        return KeyOutcome::Handled;
                    }
                }
                "i" => {
                    if let Some(ref engine) = self.notes_engine {
                        engine.flush_all();
                    }
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.refresh_terminal_context_excerpt(fid);
                    }
                    if shift {
                        self.state.overview_open = false;
                        self.overview_spring.set_target(0.0);
                        let was_default_ctx = self.state.overlay == OverlayMode::ContextInspector
                            && self.state.inspected_context.is_none();
                        Self::scroll_handle_to_top(&self.context_scroll);
                        self.state.toggle_focused_context_inspector();
                        let blurred = if was_default_ctx {
                            false
                        } else {
                            self.state.blur_all_list_filters(None)
                        };
                        return if blurred {
                            KeyOutcome::Handled
                        } else {
                            KeyOutcome::HandledUiOnly
                        };
                    }
                    if self.state.overlay == OverlayMode::ContextInspector
                        && let Some(inspected) = self.state.active_inspected_context()
                    {
                        self.state.emit_copy_text(inspected.rendered_markdown);
                    } else {
                        self.state.copy_focused_context_effect();
                    }
                    return KeyOutcome::Handled;
                }
                "p" if !shift && !alt && !ctrl => {
                    if !modal_open
                        && !self.state.overview_open
                        && let Some(fid) = self.state.focused_panel_id()
                        && self.state.toggle_composer_picker(fid, None)
                    {
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "g" if !shift && !alt && !ctrl => {
                    if !modal_open
                        && !self.state.overview_open
                        && let Some(fid) = self.state.focused_panel_id()
                        && matches!(
                            self.state.panels.get(&fid).map(|p| &p.state),
                            Some(superapp_core::PanelState::FilesDir { .. })
                        )
                    {
                        self.state.run_panel_action(fid, "files.goto");
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "." if !shift && !alt && !ctrl => {
                    if !modal_open
                        && !self.state.overview_open
                        && let Some(fid) = self.state.focused_panel_id()
                    {
                        match self.state.panels.get(&fid).map(|p| &p.state) {
                            Some(superapp_core::PanelState::AgentConversation { .. }) => {
                                self.state.run_panel_action(fid, "agent.stop");
                                return KeyOutcome::Handled;
                            }
                            Some(superapp_core::PanelState::FilesDir { .. }) => {
                                self.state.run_panel_action(fid, "files.toggle_hidden");
                                return KeyOutcome::Handled;
                            }
                            _ => {}
                        }
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "c" if shift && !alt && !ctrl => {
                    if !modal_open
                        && !self.state.overview_open
                        && let Some(fid) = self.state.focused_panel_id()
                        && self.state.panel_view(fid).is_some_and(|v| {
                            v.actions
                                .iter()
                                .any(|a| a.id == "notes.copy_markdown" && a.enabled)
                        })
                    {
                        self.state.run_panel_action(fid, "notes.copy_markdown");
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::Ignored;
                }
                "c" => {
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.focused_terminal_find_focused()
                        && let Some((_, sid)) = self.state.focused_terminal_session()
                        && let Some(sess) = self.terminal_session_for(&sid)
                    {
                        self.terminal_copy_gen = self.terminal_copy_gen.wrapping_add(1);
                        let copy_gen = self.terminal_copy_gen;
                        match sess.copy_selection_nonblocking() {
                            superapp_terminal::FastCopyResult::Ready(Some(sel))
                                if !sel.is_empty() =>
                            {
                                self._terminal_copy_task = None;
                                self.state.emit_copy_text(sel);
                                return KeyOutcome::Handled;
                            }
                            superapp_terminal::FastCopyResult::Ready(_) => {
                                self._terminal_copy_task = None;
                                return KeyOutcome::HandledUiOnly;
                            }
                            superapp_terminal::FastCopyResult::Pending(rx) => {
                                self._terminal_copy_task = Some(cx.spawn(async move |this, cx| {
                                    let res = cx
                                        .background_executor()
                                        .spawn(async move {
                                            rx.recv_timeout(std::time::Duration::from_secs(2))
                                                .ok()
                                                .and_then(|r| r.ok())
                                        })
                                        .await;
                                    if let Some(sel) = res
                                        && !sel.is_empty()
                                    {
                                        let _ = this.update(cx, |shell, cx| {
                                            if shell.terminal_copy_gen == copy_gen {
                                                shell.state.emit_copy_text(sel);
                                                shell.notify_state_changed(cx);
                                            }
                                        });
                                    }
                                }));
                                return KeyOutcome::HandledUiOnly;
                            }
                        }
                    }
                    return if self.copy_selected_text(cx) || self.copy_focused_pdf_selection() {
                        KeyOutcome::Handled
                    } else {
                        KeyOutcome::HandledUiOnly
                    };
                }
                "v" => {
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.focused_terminal_find_focused()
                        && let Some((_, sid)) = self.state.focused_terminal_session()
                        && let Some(sess) = self.terminal_session_for(&sid)
                    {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text())
                            && !clip.is_empty()
                        {
                            sess.send_text(clip, true);
                        }
                        return KeyOutcome::HandledUiOnly;
                    }
                    // Active Launcher, Filter, and Editor paste are handled above in `process_active_text_input`.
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
                        if self.state.overlay == OverlayMode::History {
                            self.sync_history_selection_to_cursor();
                        }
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
                        if self.state.overlay == OverlayMode::History {
                            self.sync_history_selection_to_cursor();
                        }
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
                "up" if !alt => {
                    if self.state.overview_open {
                        self.state.switch_locus_index(0);
                        self.snap_camera_to_active_locus();
                        self.ensure_active_locus_visible_in_overview();
                        return KeyOutcome::HandledUiOnly;
                    }
                    match self.state.overlay {
                        OverlayMode::Help => {
                            Self::scroll_handle_to_top(&self.help_scroll);
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::ContextInspector => {
                            Self::scroll_handle_to_top(&self.context_scroll);
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::History => {
                            self.history_selected = 0;
                            self.scroll_history_to_selected();
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::Launcher => {
                            self.state.launcher_selected = 0;
                            self.scroll_launcher_to_selected();
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::None => {
                            if let Some(ed) = self.editing_panel {
                                self.saved_editor_cursors
                                    .insert(ed, self.editor_cursor.borrow().clone());
                            }
                            let prev_focused = self.state.focused_panel_id();
                            self.state.cycle_sidebar_hierarchy(-1);
                            if self.state.focused_panel_id() != prev_focused {
                                self.editing_panel = None;
                                self.active_form_field = None;
                            }
                            self.animate_camera_to_focus();
                            return KeyOutcome::Handled;
                        }
                    }
                }
                "down" if !alt => {
                    if self.state.overview_open {
                        let last = self.state.loci.len().saturating_sub(1);
                        self.state.switch_locus_index(last);
                        self.snap_camera_to_active_locus();
                        self.ensure_active_locus_visible_in_overview();
                        return KeyOutcome::HandledUiOnly;
                    }
                    match self.state.overlay {
                        OverlayMode::Help => {
                            Self::scroll_handle_to_bottom(&self.help_scroll);
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::ContextInspector => {
                            Self::scroll_handle_to_bottom(&self.context_scroll);
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::History => {
                            let last = self.state.history.entries().len().saturating_sub(1);
                            self.history_selected = last;
                            self.scroll_history_to_selected();
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::Launcher => {
                            let last = self.cached_launcher_rows().len().saturating_sub(1);
                            self.state.launcher_selected = last;
                            self.scroll_launcher_to_selected();
                            return KeyOutcome::HandledUiOnly;
                        }
                        OverlayMode::None => {
                            if let Some(ed) = self.editing_panel {
                                self.saved_editor_cursors
                                    .insert(ed, self.editor_cursor.borrow().clone());
                            }
                            let prev_focused = self.state.focused_panel_id();
                            self.state.cycle_sidebar_hierarchy(1);
                            if self.state.focused_panel_id() != prev_focused {
                                self.editing_panel = None;
                                self.active_form_field = None;
                            }
                            self.animate_camera_to_focus();
                            return KeyOutcome::Handled;
                        }
                    }
                }
                "up" if alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(ed) = self.editing_panel {
                        self.saved_editor_cursors
                            .insert(ed, self.editor_cursor.borrow().clone());
                    }
                    let prev_focused = self.state.focused_panel_id();
                    self.state.cycle_sidebar_hierarchy(-1);
                    if self.state.focused_panel_id() != prev_focused {
                        self.editing_panel = None;
                        self.active_form_field = None;
                    }
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "down" if alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(ed) = self.editing_panel {
                        self.saved_editor_cursors
                            .insert(ed, self.editor_cursor.borrow().clone());
                    }
                    let prev_focused = self.state.focused_panel_id();
                    self.state.cycle_sidebar_hierarchy(1);
                    if self.state.focused_panel_id() != prev_focused {
                        self.editing_panel = None;
                        self.active_form_field = None;
                    }
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "a" => {
                    if shift && !modal_open && !self.state.overview_open {
                        if let Some(fid) = self.state.focused_panel_id()
                            && self
                                .state
                                .panel_view(fid)
                                .is_some_and(|v| v.actions.iter().any(|a| a.id == "draft.attach" && a.enabled))
                        {
                            self.state.run_panel_action(fid, "draft.attach");
                            return KeyOutcome::Handled;
                        }
                        if let Some(fid) = self.state.focused_panel_id() {
                            self.refresh_terminal_context_excerpt(fid);
                        }
                        if let Some(chat_pid) = self.state.start_agent_chat_with_focused_panel() {
                            self.active_form_field = None;
                            self.editing_panel = Some(chat_pid);
                            self.editor_cursor.borrow_mut().move_to_end("");
                            self.animate_camera_to_focus();
                            return KeyOutcome::Handled;
                        }
                        return KeyOutcome::HandledUiOnly;
                    }
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.focused_terminal_find_focused()
                        && let Some((_, sid)) = self.state.focused_terminal_session()
                        && let Some(sess) = self.terminal_session_for(&sid)
                    {
                        sess.select_all();
                        return KeyOutcome::HandledUiOnly;
                    }
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel != self.state.focused_panel_id()
                        && self.active_form_field.is_none()
                    {
                        if self.select_all_focused_pdf() {
                            return KeyOutcome::HandledUiOnly;
                        }
                        if self.state.toggle_mark_all_in_focused_list() {
                            return KeyOutcome::Handled;
                        }
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "d" => {
                    if !modal_open
                        && !self.state.overview_open
                        && !self.state.focused_terminal_find_focused()
                        && let Some((_, sid)) = self.state.focused_terminal_session()
                        && let Some(sess) = self.terminal_session_for(&sid)
                    {
                        sess.clear_selection();
                        return KeyOutcome::HandledUiOnly;
                    }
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
                    if let Some(fid) = self.state.focused_panel_id() {
                        let restored = self.state.take_note_restored_cursor(fid);
                        if let Some(text) = self
                            .state
                            .panels
                            .get(&fid)
                            .and_then(|p| p.editor_text())
                        {
                            if let Some((anchor, head)) = restored {
                                let mut cur = self.editor_cursor.borrow_mut();
                                cur.anchor = anchor;
                                cur.head = head;
                                cur.goal_col = None;
                                cur.clamp(text);
                                self.saved_editor_cursors.insert(fid, cur.clone());
                                self.caret_scroll_epoch = self.caret_scroll_epoch.wrapping_add(1);
                            } else if self.editing_panel == Some(fid) {
                                self.editor_cursor.borrow_mut().collapse_to_clamped(text);
                            }
                        }
                    }
                    return KeyOutcome::Handled;
                }
                "s" if shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(pid) = self.state.focused_panel_id() {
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
                "e" if !alt && !ctrl => {
                    if !modal_open
                        && !self.state.overview_open
                        && let Some(fid) = self.state.focused_panel_id()
                        && self.toggle_note_mode_for_panel(fid)
                    {
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::Ignored;
                }
                "s" => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(fid) = self.state.focused_panel_id() {
                        if self
                            .state
                            .panel_view(fid)
                            .is_some_and(|v| v.actions.iter().any(|a| a.id == "cal_draft.save" && a.enabled))
                        {
                            self.active_form_field = None;
                            self.editing_panel = None;
                            self.state.run_panel_action(fid, "cal_draft.save");
                        } else if self
                            .state
                            .panel_view(fid)
                            .is_some_and(|v| v.actions.iter().any(|a| a.id == "draft.save" && a.enabled))
                        {
                            self.state.run_panel_action(fid, "draft.save");
                        } else if let Some(superapp_core::PanelState::NotesEditor {
                            note_id, ..
                        }) = self.state.panels.get(&fid).map(|p| &p.state)
                        {
                            if let Some(ref engine) = self.notes_engine {
                                engine.flush_note(note_id.clone(), false);
                            }
                        } else {
                            self.state.run_panel_action(fid, "note.save");
                        }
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
                "left" if !ctrl && !alt && !shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(ed) = self.editing_panel {
                        self.saved_editor_cursors
                            .insert(ed, self.editor_cursor.borrow().clone());
                    }
                    let prev_focused = self.state.focused_panel_id();
                    self.state.focus_left();
                    if self.state.focused_panel_id() != prev_focused {
                        self.editing_panel = None;
                        self.active_form_field = None;
                    }
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "right" if !ctrl && !alt && !shift => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(ed) = self.editing_panel {
                        self.saved_editor_cursors
                            .insert(ed, self.editor_cursor.borrow().clone());
                    }
                    let prev_focused = self.state.focused_panel_id();
                    self.state.focus_right();
                    if self.state.focused_panel_id() != prev_focused {
                        self.editing_panel = None;
                        self.active_form_field = None;
                    }
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "enter" if !modal_open && !self.state.overview_open => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        let primary_cmd_enter = self.state.panel_view(fid).and_then(|v| {
                            v.actions
                                .iter()
                                .find(|a| {
                                    a.enabled
                                        && (a.shortcut.as_deref() == Some("⌘⏎")
                                            || matches!(
                                                a.id.as_str(),
                                                "draft.send"
                                                    | "cal_draft.save"
                                                    | "avail.use_time"
                                                    | "event.delete_confirm"
                                                    | "account_detail.disconnect_confirm"
                                                    | "setup.connect_fastmail"
                                                    | "setup.start_gmail_oauth"
                                                    | "agent.send"
                                                    | "agent_settings.save_verify"
                                                    | "agent.approve_pending"
                                            ))
                                })
                                .map(|a| a.id.clone())
                        });
                        if let Some(aid) = primary_cmd_enter {
                            if aid == "agent.send" {
                                self.refresh_all_terminal_context_excerpts();
                            }
                            self.active_form_field = None;
                            self.editing_panel = None;
                            self.state.run_panel_action(fid, &aid);
                            self.animate_camera_to_focus();
                        }
                    }
                    return KeyOutcome::Handled;
                }
                "f" if !shift && !ctrl && !alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some((fid, _)) = self.state.focused_terminal_session() {
                        self.open_terminal_find_bar(fid);
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "f" if shift && !ctrl && !alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    let entered = self.state.toggle_fullscreen();
                    if !entered {
                        self.restore_camera_after_fullscreen_exit();
                    }
                    return KeyOutcome::Handled;
                }
                "-" | "_" if !ctrl && !alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "width.narrow");
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "=" | "+" if !ctrl && !alt => {
                    if modal_open || self.state.overview_open {
                        return KeyOutcome::HandledUiOnly;
                    }
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "width.widen");
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "backspace" | "delete" if !modal_open && !self.state.overview_open => {
                    if self.try_run_cmd_backspace_action(true) {
                        return KeyOutcome::Handled;
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                // Let unhandled OS shortcuts (Cmd+Tab, Cmd+H, Cmd+M, Ctrl+Cmd+F, etc.) pass cleanly to macOS.
                _ => return KeyOutcome::Ignored,
            }
        }

        // Terminal grid keyboard ownership (when focused with no overlay/Overview open):
        // - Esc ALWAYS goes to PTY (including inside Fullscreen; Shift+Cmd+F exits Fullscreen!)
        // - Ctrl+* chords, arrows, Enter, Backspace, Tab, F1..F12 encode via libghostty_vt
        // - Plain text, Option characters, dead keys, and IME return Ignored so GPUI's
        //   EntityInputHandler / NSTextInputContext delivers composed UTF-8 cleanly.
        if self.state.overlay == OverlayMode::None
            && !self.state.overview_open
            && !self.state.focused_terminal_find_focused()
            && let Some((_, sid)) = self.state.focused_terminal_session()
        {
            return self.process_terminal_grid_key(&sid, ks);
        }

        // Escape
        if key == "escape" {
            if self.state.overlay == OverlayMode::Help && !self.help_query.is_empty() {
                self.help_query.clear();
                self.help_cursor.borrow_mut().move_to_end("");
                Self::scroll_handle_to_top(&self.help_scroll);
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.overlay != OverlayMode::None {
                self.state.close_overlay();
                self.state.launcher_query.clear();
                self.help_query.clear();
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.overview_open {
                self.trigger_overview_toggle(false);
                return KeyOutcome::HandledUiOnly;
            }
            if let Some(fid) = self.state.focused_panel_id()
                && self.state.files_cancel_path_bar(fid)
            {
                return KeyOutcome::Handled;
            }
            if self.state.blur_focused_list_filter() {
                return KeyOutcome::Handled;
            }
            if self.active_form_field.is_some() {
                self.active_form_field = None;
                return KeyOutcome::HandledUiOnly;
            }
            if let Some(ed_id) = self.editing_panel
                && Some(ed_id) == self.state.focused_panel_id()
            {
                if let Some(text) = self.state.panels.get(&ed_id).and_then(|p| p.editor_text()) {
                    let mut cur = self.editor_cursor.borrow_mut();
                    if cur.has_selection(text) {
                        cur.anchor = cur.head;
                        cur.goal_col = None;
                        self.saved_editor_cursors.insert(ed_id, cur.clone());
                        return KeyOutcome::HandledUiOnly;
                    }
                }
                // SPEC §5.2.3 Esc order: clear selection -> exit Fullscreen -> leave typing mode.
                if self.state.exit_fullscreen() {
                    self.restore_camera_after_fullscreen_exit();
                    return KeyOutcome::Handled;
                }
                if let Some(text) = self.state.panels.get(&ed_id).and_then(|p| p.editor_text()) {
                    let mut cur = self.editor_cursor.borrow_mut();
                    cur.clamp(text);
                    self.saved_editor_cursors.insert(ed_id, cur.clone());
                }
                self.editing_panel = None;
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.clear_marks_in_focused_list() {
                return KeyOutcome::Handled;
            }
            if self.state.exit_fullscreen() {
                self.restore_camera_after_fullscreen_exit();
                return KeyOutcome::Handled;
            }
            self.selection.borrow_mut().clear();
            if let Some(fid) = self.state.focused_panel_id() {
                self.viewer_cache.borrow_mut().pdf_selections.remove(&fid.0);
            }
            return KeyOutcome::HandledUiOnly;
        }

        // Overview 2D grid keyboard controls
        if self.state.overview_open {
            let stage_h = (self.last_viewport_height - self.effective_footer_height()).max(200.0);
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
                "pagedown" | "space" if !shift => {
                    let next = (self.state.active_locus + grid.cols * 2).min(max_idx);
                    self.state.switch_locus_index(next);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "pageup" | "space" => {
                    let prev = self.state.active_locus.saturating_sub(grid.cols * 2);
                    self.state.switch_locus_index(prev);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "home" => {
                    self.state.switch_locus_index(0);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                "end" => {
                    self.state.switch_locus_index(max_idx);
                    self.snap_camera_to_active_locus();
                    self.ensure_active_locus_visible_in_overview();
                }
                _ => {}
            }
            return KeyOutcome::HandledUiOnly;
        }

        // Launcher navigation controls (all text-input editing is handled in `process_active_text_input`)
        if self.state.overlay == OverlayMode::Launcher {
            let results = self.cached_launcher_rows();
            let last = results.len().saturating_sub(1);
            match key {
                "down" => {
                    if !results.is_empty() {
                        self.state.launcher_selected = (self.state.launcher_selected + 1).min(last);
                        self.scroll_launcher_to_selected();
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "n" if ctrl && !alt => {
                    if !results.is_empty() {
                        self.state.launcher_selected = (self.state.launcher_selected + 1).min(last);
                        self.scroll_launcher_to_selected();
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "up" => {
                    self.state.launcher_selected = self.state.launcher_selected.saturating_sub(1);
                    self.scroll_launcher_to_selected();
                    return KeyOutcome::HandledUiOnly;
                }
                "p" if ctrl && !alt => {
                    self.state.launcher_selected = self.state.launcher_selected.saturating_sub(1);
                    self.scroll_launcher_to_selected();
                    return KeyOutcome::HandledUiOnly;
                }
                "pagedown" => {
                    if !results.is_empty() {
                        self.state.launcher_selected = (self.state.launcher_selected + 6).min(last);
                        self.scroll_launcher_to_selected();
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "pageup" => {
                    self.state.launcher_selected = self.state.launcher_selected.saturating_sub(6);
                    self.scroll_launcher_to_selected();
                    return KeyOutcome::HandledUiOnly;
                }
                "home" => {
                    self.state.launcher_selected = 0;
                    self.scroll_launcher_to_selected();
                    return KeyOutcome::HandledUiOnly;
                }
                "end" => {
                    if !results.is_empty() {
                        self.state.launcher_selected = last;
                        self.scroll_launcher_to_selected();
                    }
                    return KeyOutcome::HandledUiOnly;
                }
                "enter" => {
                    self.confirm_launcher(false, shift, alt);
                    return KeyOutcome::Handled;
                }
                _ => return KeyOutcome::HandledUiOnly,
            }
        }

        if self.state.overlay != OverlayMode::None {
            if self.state.overlay == OverlayMode::History {
                let len = self.state.history.entries().len();
                let last = len.saturating_sub(1);
                match key {
                    "down" | "j" => {
                        if len > 0 {
                            self.history_selected = (self.history_selected + 1).min(last);
                            self.scroll_history_to_selected();
                        }
                    }
                    "n" if ctrl && !alt => {
                        if len > 0 {
                            self.history_selected = (self.history_selected + 1).min(last);
                            self.scroll_history_to_selected();
                        }
                    }
                    "up" | "k" => {
                        self.history_selected = self.history_selected.saturating_sub(1);
                        self.scroll_history_to_selected();
                    }
                    "p" if ctrl && !alt => {
                        self.history_selected = self.history_selected.saturating_sub(1);
                        self.scroll_history_to_selected();
                    }
                    "pagedown" => {
                        if len > 0 {
                            self.history_selected = (self.history_selected + 8).min(last);
                            self.scroll_history_to_selected();
                        }
                    }
                    "pageup" => {
                        self.history_selected = self.history_selected.saturating_sub(8);
                        self.scroll_history_to_selected();
                    }
                    "home" => {
                        self.history_selected = 0;
                        self.scroll_history_to_selected();
                    }
                    "end" => {
                        self.history_selected = last;
                        self.scroll_history_to_selected();
                    }
                    "left" => {
                        self.state.nav_back();
                        self.sync_history_selection_to_cursor();
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    "right" => {
                        self.state.nav_forward();
                        self.sync_history_selection_to_cursor();
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    "enter" if len > 0 => {
                        let sel = self.history_selected.min(last);
                        let real_idx = last - sel;
                        self.state.nav_jump_to(real_idx);
                        self.editing_panel = None;
                        self.snap_camera_to_active_locus();
                        return KeyOutcome::Handled;
                    }
                    _ => {}
                }
                return KeyOutcome::HandledUiOnly;
            }
            if self.state.overlay == OverlayMode::Help {
                match key {
                    "?" | "f1" => {
                        self.state.overlay = OverlayMode::None;
                        self.help_query.clear();
                    }
                    "/" if shift => {
                        self.state.overlay = OverlayMode::None;
                        self.help_query.clear();
                    }
                    "down" => {
                        self.scroll_help_by(48.0);
                    }
                    "up" => {
                        self.scroll_help_by(-48.0);
                    }
                    "d" if ctrl && !alt => {
                        self.scroll_help_by(240.0);
                    }
                    "u" if ctrl && !alt => {
                        self.scroll_help_by(-240.0);
                    }
                    "pagedown" => {
                        self.scroll_help_by(240.0);
                    }
                    "space" => {
                        self.scroll_help_by(if shift { -240.0 } else { 240.0 });
                    }
                    "pageup" => {
                        self.scroll_help_by(-240.0);
                    }
                    "home" => {
                        Self::scroll_handle_to_top(&self.help_scroll);
                    }
                    "end" => {
                        Self::scroll_handle_to_bottom(&self.help_scroll);
                    }
                    _ => {}
                }
            }
            if self.state.overlay == OverlayMode::ContextInspector {
                match key {
                    "down" | "j" => {
                        Self::scroll_handle_by(&self.context_scroll, 48.0);
                    }
                    "up" | "k" => {
                        Self::scroll_handle_by(&self.context_scroll, -48.0);
                    }
                    "d" if ctrl && !alt => {
                        Self::scroll_handle_by(&self.context_scroll, 260.0);
                    }
                    "u" if ctrl && !alt => {
                        Self::scroll_handle_by(&self.context_scroll, -260.0);
                    }
                    "pagedown" => {
                        Self::scroll_handle_by(&self.context_scroll, 260.0);
                    }
                    "space" => {
                        Self::scroll_handle_by(
                            &self.context_scroll,
                            if shift { -260.0 } else { 260.0 },
                        );
                    }
                    "pageup" => {
                        Self::scroll_handle_by(&self.context_scroll, -260.0);
                    }
                    "home" => {
                        Self::scroll_handle_to_top(&self.context_scroll);
                    }
                    "end" => {
                        Self::scroll_handle_to_bottom(&self.context_scroll);
                    }
                    _ => {}
                }
            }
            return KeyOutcome::HandledUiOnly;
        }

        // ListView filter navigation/autocomplete (text editing is handled in `process_active_text_input`)
        if self.state.is_focused_filter_active()
            && let Some(fid) = self.state.focused_panel_id()
        {
            match key {
                "down" => {
                    if !self.state.list_autocomplete_step(1) {
                        self.state.move_focused_selection(1, shift);
                        self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "n" if ctrl && !alt => {
                    if !self.state.list_autocomplete_step(1) {
                        self.state.move_focused_selection(1, shift);
                        self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "up" => {
                    if !self.state.list_autocomplete_step(-1) {
                        self.state.move_focused_selection(-1, shift);
                        self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "p" if ctrl && !alt => {
                    if !self.state.list_autocomplete_step(-1) {
                        self.state.move_focused_selection(-1, shift);
                        self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                "pagedown" => {
                    self.state.move_focused_selection(10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "pageup" => {
                    self.state.move_focused_selection(-10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                "tab" => {
                    if self.state.list_autocomplete_accept(fid, None)
                        && let Some(ft) = self
                            .state
                            .panels
                            .get(&fid)
                            .and_then(|p| p.list_state())
                            .map(|l| l.filter_text.as_str())
                    {
                        self.filter_cursor.borrow_mut().move_to_end(ft);
                    }
                    return KeyOutcome::Handled;
                }
                "enter" => {
                    if self.state.list_autocomplete_accept(fid, None) {
                        if let Some(ft) = self
                            .state
                            .panels
                            .get(&fid)
                            .and_then(|p| p.list_state())
                            .map(|l| l.filter_text.as_str())
                        {
                            self.filter_cursor.borrow_mut().move_to_end(ft);
                        }
                    } else {
                        self.state.blur_focused_list_filter();
                        self.state.trigger_primary_open();
                        self.animate_camera_to_focus();
                    }
                    return KeyOutcome::Handled;
                }
                _ => return KeyOutcome::HandledUiOnly,
            }
        }

        // Consume any remaining unbound non-Cmd keys while actively typing in a form field or editor.
        if self
            .active_form_field
            .as_ref()
            .is_some_and(|(pid, _)| Some(*pid) == self.state.focused_panel_id())
        {
            return KeyOutcome::HandledUiOnly;
        }
        if let Some(ed_id) = self.editing_panel
            && Some(ed_id) == self.state.focused_panel_id()
            && self
                .state
                .panels
                .get(&ed_id)
                .is_some_and(|p| p.is_editable())
        {
            return KeyOutcome::HandledUiOnly;
        }

        // Normal stage & sidebar keyboard navigation (never falls through -> ZERO macOS beep!)
        let is_list = self.focused_panel_is_list();
        let page_px =
            ((self.last_viewport_height - self.effective_footer_height() - 120.0).max(240.0)) * 0.8;
        match key {
            "?" | "f1" => {
                if self.open_help_overlay() {
                    KeyOutcome::Handled
                } else {
                    KeyOutcome::HandledUiOnly
                }
            }
            "/" if shift => {
                if self.open_help_overlay() {
                    KeyOutcome::Handled
                } else {
                    KeyOutcome::HandledUiOnly
                }
            }
            "/" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    let is_cal_spatial = self.state.panels.get(&fid).is_some_and(|p| {
                        matches!(
                            p.state,
                            superapp_core::PanelState::CalendarGrid { .. }
                                | superapp_core::PanelState::CalendarMonth { .. }
                        )
                    });
                    if is_cal_spatial {
                        if let Some(p) = self.state.panels.get_mut(&fid) {
                            match &mut p.state {
                                superapp_core::PanelState::CalendarGrid {
                                    filter_focused,
                                    filter_text,
                                    ..
                                }
                                | superapp_core::PanelState::CalendarMonth {
                                    filter_focused,
                                    filter_text,
                                    ..
                                } => {
                                    *filter_focused = true;
                                    self.filter_cursor.borrow_mut().move_to_end(filter_text);
                                }
                                _ => {}
                            }
                        }
                    } else {
                        self.state.focus_list_filter(fid);
                    }
                }
                KeyOutcome::Handled
            }
            "down" | "j" => {
                if is_list {
                    self.state.move_focused_selection(1, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else if let Some(fid) = self.state.focused_panel_id()
                    && self.state.calendar_step_cursor(fid, 1)
                {
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(72.0);
                    KeyOutcome::HandledUiOnly
                }
            }
            "up" | "k" => {
                if is_list {
                    self.state.move_focused_selection(-1, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else if let Some(fid) = self.state.focused_panel_id()
                    && self.state.calendar_step_cursor(fid, -1)
                {
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(-72.0);
                    KeyOutcome::HandledUiOnly
                }
            }
            "pagedown" => {
                if is_list {
                    self.state.move_focused_selection(10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(page_px);
                    KeyOutcome::HandledUiOnly
                }
            }
            "pageup" => {
                if is_list {
                    self.state.move_focused_selection(-10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(-page_px);
                    KeyOutcome::HandledUiOnly
                }
            }
            "d" if ctrl && !alt => {
                if is_list {
                    self.state.move_focused_selection(10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(page_px * 0.65);
                    KeyOutcome::HandledUiOnly
                }
            }
            "u" if ctrl && !alt => {
                if is_list {
                    self.state.move_focused_selection(-10, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(-page_px * 0.65);
                    KeyOutcome::HandledUiOnly
                }
            }
            "home" => {
                if is_list {
                    self.state.move_focused_selection(isize::MIN / 2, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Top);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_edge(false);
                    KeyOutcome::HandledUiOnly
                }
            }
            "end" => {
                if is_list {
                    self.state.move_focused_selection(isize::MAX / 2, shift);
                    self.scroll_focused_list_to_cursor(ScrollStrategy::Bottom);
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_edge(true);
                    KeyOutcome::HandledUiOnly
                }
            }
            "h" if !shift => {
                self.state.focus_left();
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "l" if !shift => {
                self.state.focus_right();
                self.animate_camera_to_focus();
                KeyOutcome::Handled
            }
            "space" => {
                if is_list {
                    self.state.trigger_space_action();
                    KeyOutcome::Handled
                } else if let Some(fid) = self.state.focused_panel_id()
                    && self.state.files_toggle_media_play(fid)
                {
                    KeyOutcome::Handled
                } else {
                    self.scroll_focused_panel_by(if shift { -page_px } else { page_px });
                    KeyOutcome::HandledUiOnly
                }
            }
            "enter" => {
                let is_agent_chat = self
                    .state
                    .focused_panel_id()
                    .and_then(|fid| self.state.panels.get(&fid))
                    .is_some_and(|p| {
                        matches!(p.state, superapp_core::PanelState::AgentConversation { .. })
                    });
                if let Some(fid) = self.state.focused_panel_id()
                    && (is_agent_chat || self.state.preview_panel_id().is_none())
                    && self
                        .state
                        .panels
                        .get(&fid)
                        .is_some_and(|p| p.is_editable())
                {
                    self.selection.borrow_mut().clear();
                    self.editing_panel = Some(fid);
                    if let Some(text) = self.state.panels.get(&fid).and_then(|p| p.editor_text()) {
                        let mut cur = self.editor_cursor.borrow_mut();
                        if let Some(saved) = self.saved_editor_cursors.get(&fid).cloned() {
                            *cur = saved;
                            cur.clamp(text);
                        } else {
                            cur.move_to_end(text);
                        }
                        self.caret_scroll_epoch = self.caret_scroll_epoch.wrapping_add(1);
                    }
                    KeyOutcome::HandledUiOnly
                } else {
                    self.state.trigger_primary_open();
                    self.animate_camera_to_focus();
                    KeyOutcome::Handled
                }
            }
            "backspace" | "delete" if !ctrl && !alt => {
                if self.state.run_focused_shortcut("backspace", shift) {
                    if is_list {
                        self.scroll_focused_list_to_cursor(ScrollStrategy::Center);
                    }
                    self.animate_camera_to_focus();
                    return KeyOutcome::Handled;
                }
                KeyOutcome::HandledUiOnly
            }
            _ => {
                if !ks.modifiers.control {
                    let sym = ks.key_char.as_deref().unwrap_or(key);
                    if matches!(sym, "!" | ".") && self.state.run_focused_shortcut(sym, false) {
                        if is_list {
                            self.scroll_focused_list_to_cursor(ScrollStrategy::Center);
                        }
                        self.animate_camera_to_focus();
                        return KeyOutcome::Handled;
                    }
                    let focused_before = self.state.focused_panel_id();
                    let prev_fid = focused_before;
                    let was_notes_non_editable = focused_before
                        .and_then(|fid| self.state.panels.get(&fid))
                        .is_some_and(|p| {
                            matches!(p.state, superapp_core::PanelState::NotesEditor { .. })
                                && !p.is_editable()
                        });
                    if self.state.run_focused_shortcut(key, shift) {
                        if let Some(fid) = focused_before
                            && was_notes_non_editable
                            && self.state.focused_panel_id() == Some(fid)
                            && self
                                .state
                                .panels
                                .get(&fid)
                                .is_some_and(|p| p.is_editable())
                        {
                            self.restore_note_editor_focus(fid);
                        }
                        if is_list {
                            self.scroll_focused_list_to_cursor(ScrollStrategy::Center);
                        }
                        if let Some(new_fid) = self.state.focused_panel_id()
                            && Some(new_fid) != prev_fid
                            && matches!(
                                self.state.panels.get(&new_fid).map(|p| &p.state),
                                Some(superapp_core::PanelState::CalendarDraft { draft, .. })
                                    if draft.event_id.is_none() && draft.form.title.is_empty()
                            )
                        {
                            self.active_form_field = Some((new_fid, "title".into()));
                            self.form_cursor.borrow_mut().move_to_end("");
                        }
                        self.animate_camera_to_focus();
                        return KeyOutcome::Handled;
                    }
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
        let now_ms = self.now_ms(cx);
        self.state.note_user_interaction(now_ms);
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
        Self::scroll_handle_by(&self.help_scroll, delta_y);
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
        if !event.modifiers.platform {
            let mut cleared = false;
            for vs in self.terminal_views.borrow().values() {
                if vs.borrow_mut().clear_hover() {
                    cleared = true;
                }
            }
            if cleared {
                cx.notify();
            }
        }
    }

    pub(super) fn open_terminal_find_bar(&mut self, panel_id: superapp_core::PanelId) {
        if let Some((sid, existing_query)) = self.state.terminal_open_find(panel_id) {
            self.terminal_find_cursor
                .borrow_mut()
                .select_all(&existing_query);
            if !existing_query.is_empty()
                && let Some(sess) = self.terminal_session_for(&sid)
            {
                sess.find(existing_query);
            }
        }
    }

    fn process_terminal_find_key(
        &mut self,
        panel_id: superapp_core::PanelId,
        session_id: &str,
        ks: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> Option<KeyOutcome> {
        let cmd = ks.modifiers.platform;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let key = ks.key.as_str();

        if key == "escape" && !cmd && !ctrl && !alt {
            if let Some(sid) = self.state.terminal_close_find(panel_id)
                && let Some(sess) = self.terminal_session_for(&sid)
            {
                sess.find_clear();
            }
            return Some(KeyOutcome::Handled);
        }
        if cmd && !shift && !ctrl && !alt && key == "f" {
            if let Some(q) = self.state.terminal_find_query(panel_id) {
                self.terminal_find_cursor.borrow_mut().select_all(q);
            }
            return Some(KeyOutcome::HandledUiOnly);
        }
        if !cmd && !ctrl && !alt {
            let step = match key {
                "enter" => Some(!shift),
                "up" => Some(true),
                "down" => Some(false),
                _ => None,
            };
            if let Some(older) = step {
                if let Some(sess) = self.terminal_session_for(session_id) {
                    sess.find_step(older);
                }
                return Some(KeyOutcome::HandledUiOnly);
            }
        }

        // Let printable text, dead keys, Option characters, and IME composition route through
        // GPUI's `EntityInputHandler::replace_text_in_range` for native CJK/dead-key support.
        let is_non_text_nav = matches!(
            key,
            "backspace" | "delete" | "left" | "right" | "home" | "end" | "tab" | "pageup" | "pagedown"
        );
        if !cmd && !ctrl && !is_non_text_nav {
            return Some(KeyOutcome::Ignored);
        }

        // Allow global shell Cmd shortcuts (except Cmd+A/C/X/V/Arrows/Backspace editing) to pass through.
        let mut query = self
            .state
            .terminal_find_query(panel_id)
            .unwrap_or("")
            .to_string();
        let clipboard_owned = if cmd && !ctrl && !alt && !shift && key == "v" {
            cx.read_from_clipboard().and_then(|item| item.text())
        } else {
            None
        };
        let outcome = {
            let mut cur = self.terminal_find_cursor.borrow_mut();
            apply_macos_text_key(
                &mut query,
                &mut cur,
                &mut self.text_kill_ring,
                text_key_input(ks, false, clipboard_owned.as_deref()),
            )
        };
        if !outcome.handled {
            return None;
        }
        if outcome.text_changed {
            self.state.terminal_set_find_query(panel_id, query.clone());
            if let Some(sess) = self.terminal_session_for(session_id) {
                sess.find(query);
            }
        }
        if let Some(copied) = outcome.copy_to_clipboard {
            self.state.emit_copy_text(copied);
            return Some(KeyOutcome::Handled);
        }
        Some(if outcome.text_changed {
            KeyOutcome::Handled
        } else {
            KeyOutcome::HandledUiOnly
        })
    }

    fn process_terminal_grid_key(
        &mut self,
        session_id: &str,
        ks: &gpui::Keystroke,
    ) -> KeyOutcome {
        let Some(sess) = self.terminal_session_for(session_id) else {
            return KeyOutcome::HandledUiOnly;
        };
        let mut mods = VtMods::empty();
        if ks.modifiers.shift {
            mods |= VtMods::SHIFT;
        }
        if ks.modifiers.control {
            mods |= VtMods::CTRL;
        }
        if ks.modifiers.alt {
            mods |= VtMods::ALT;
        }

        if let Some((vt_key, text)) = map_gpui_key_to_vt(ks) {
            self.terminal_ime_marked = None;
            sess.send_key(vt_key, mods, text);
            return KeyOutcome::HandledUiOnly;
        }

        // Standard C0 control chords not directly covered by letter `VtKey` variants
        // (e.g. `Ctrl+/` -> 0x1f undo in zsh/emacs, `Ctrl+@`/`Ctrl+2` -> 0x00, `Ctrl+3..8`).
        if ks.modifiers.control
            && !ks.modifiers.platform
            && let Some(ctrl_byte) = map_ctrl_punctuation_byte(ks.key.as_str())
        {
            self.terminal_ime_marked = None;
            sess.send_text(String::from(ctrl_byte as char), false);
            return KeyOutcome::HandledUiOnly;
        }

        // Plain printable keys, Shift+key, macOS Option characters, dead keys, and IME pass
        // through to GPUI's `EntityInputHandler::replace_text_in_range` (zero double-send!).
        if !ks.modifiers.platform && !ks.modifiers.control {
            return KeyOutcome::Ignored;
        }

        KeyOutcome::HandledUiOnly
    }
}

fn map_ctrl_punctuation_byte(key: &str) -> Option<u8> {
    match key {
        "@" | "2" | "space" => Some(0x00),
        "3" | "[" => Some(0x1b),
        "4" | "\\" => Some(0x1c),
        "5" | "]" => Some(0x1d),
        "6" | "^" => Some(0x1e),
        "7" | "/" | "_" | "-" => Some(0x1f),
        "8" | "?" => Some(0x7f),
        _ => None,
    }
}

fn map_gpui_key_to_vt(ks: &gpui::Keystroke) -> Option<(VtKey, Option<String>)> {
    let key = match ks.key.as_str() {
        "enter" => VtKey::Enter,
        "backspace" => VtKey::Backspace,
        "tab" => VtKey::Tab,
        "escape" => VtKey::Escape,
        "up" => VtKey::ArrowUp,
        "down" => VtKey::ArrowDown,
        "left" => VtKey::ArrowLeft,
        "right" => VtKey::ArrowRight,
        "home" => VtKey::Home,
        "end" => VtKey::End,
        "pageup" => VtKey::PageUp,
        "pagedown" => VtKey::PageDown,
        "delete" => VtKey::Delete,
        "insert" => VtKey::Insert,
        "f1" => VtKey::F1,
        "f2" => VtKey::F2,
        "f3" => VtKey::F3,
        "f4" => VtKey::F4,
        "f5" => VtKey::F5,
        "f6" => VtKey::F6,
        "f7" => VtKey::F7,
        "f8" => VtKey::F8,
        "f9" => VtKey::F9,
        "f10" => VtKey::F10,
        "f11" => VtKey::F11,
        "f12" => VtKey::F12,
        "space" if ks.modifiers.control => VtKey::Space,
        "[" if ks.modifiers.control => VtKey::BracketLeft,
        "]" if ks.modifiers.control => VtKey::BracketRight,
        "\\" if ks.modifiers.control => VtKey::Backslash,
        "-" if ks.modifiers.control => VtKey::Minus,
        k if ks.modifiers.control && k.len() == 1 => {
            let ch = k.chars().next()?.to_ascii_lowercase();
            let vt_key = match ch {
                'a' => VtKey::A,
                'b' => VtKey::B,
                'c' => VtKey::C,
                'd' => VtKey::D,
                'e' => VtKey::E,
                'f' => VtKey::F,
                'g' => VtKey::G,
                'h' => VtKey::H,
                'i' => VtKey::I,
                'j' => VtKey::J,
                'k' => VtKey::K,
                'l' => VtKey::L,
                'm' => VtKey::M,
                'n' => VtKey::N,
                'o' => VtKey::O,
                'p' => VtKey::P,
                'q' => VtKey::Q,
                'r' => VtKey::R,
                's' => VtKey::S,
                't' => VtKey::T,
                'u' => VtKey::U,
                'v' => VtKey::V,
                'w' => VtKey::W,
                'x' => VtKey::X,
                'y' => VtKey::Y,
                'z' => VtKey::Z,
                _ => return None,
            };
            return Some((vt_key, Some(ch.to_string())));
        }
        _ => return None,
    };
    Some((key, None))
}

impl SuperappShell {
    pub(super) fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_media_scrub.is_some() {
            if event.pressed_button == Some(MouseButton::Left) {
                self.update_media_scrub(f32::from(event.position.x), cx);
            } else {
                self.finish_media_scrub(Some(f32::from(event.position.x)), cx);
            }
        }
        if let Some(pan) = self.active_image_pan {
            if event.pressed_button == Some(MouseButton::Left) {
                let dx = f32::from(event.position.x) - pan.start_x;
                let dy = f32::from(event.position.y) - pan.start_y;
                let handle = self.viewer_cache.borrow().image_scroll_handle(pan.panel_id.0);
                handle.set_offset(point(
                    px(pan.origin_offset_x + dx),
                    px(pan.origin_offset_y + dy),
                ));
                cx.notify();
            } else {
                self.active_image_pan = None;
            }
        }
        if self.pressed_copy_button && event.pressed_button != Some(MouseButton::Left) {
            self.pressed_copy_button = false;
            if self.deferred_camera_pan {
                self.animate_camera_to_focus();
                cx.notify();
            }
        }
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

    pub(super) fn on_root_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_media_scrub.is_some() {
            self.finish_media_scrub(Some(f32::from(event.position.x)), cx);
        }
        self.active_image_pan = None;
        if self.pressed_copy_button {
            self.pressed_copy_button = false;
            if self.deferred_camera_pan {
                self.animate_camera_to_focus();
                cx.notify();
            }
        }
    }
}
