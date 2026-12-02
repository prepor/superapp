//! Main Superapp v2 Desktop Shell (GPUI).
//!
//! - True neutral monochrome (no dark mode, surgical accents only)
//! - Borderless non-native fullscreen with minimal Windows Phone Pivot Locus bar
//! - ZERO redundant top panel headers inside panels; crisp fixed panel borders
//! - True horizontal trackpad scrolling in Main Stage (non-snapping!)
//! - Live right 1/3 Sidebar: renders active sidebar panel in-place, children open
//!   in the same sidebar, left/right indicators + hierarchy switcher
//! - Smooth spring zoom-out Overview canvas with direct drag-and-drop
//! - Perfectly vertically aligned Shared Footer (Focused + Preview + Records + Notifications)

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    ScrollWheelEvent, SharedString, Window, div, prelude::*, px,
};
use superapp_core::{Effect, OverlayMode, PanelAction, PanelId, ShellState, Spring, Tone};

use crate::list_widget::ListWidgetEvent;
use crate::overlays::{
    OverlayAction, render_context_inspector, render_history_overlay, render_launcher,
};
use crate::overview::{OverviewEvent, render_zoom_overview};
use crate::render_ui::{BlockEvent, render_document};
use crate::selectable::{SharedSelection, TextSelectionState};
use crate::theme::{FONT_MONO, FONT_SANS, Theme};

pub struct SuperappShell {
    state: ShellState,
    focus_handle: FocusHandle,
    selection: SharedSelection,
    editing_panel: Option<PanelId>,
    last_viewport_width: f32,
    overview_spring: Spring,
    camera_spring: Spring,
    last_frame_at: Instant,
}

impl SuperappShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let mut state = ShellState::demo();
        let vw: f32 = window.viewport_size().width.into();
        let vw = if vw > 200.0 { vw } else { 1440.0 };
        let cam = state.ensure_focus_visible(vw);

        Self {
            state,
            focus_handle,
            selection: Rc::new(RefCell::new(TextSelectionState::default())),
            editing_panel: None,
            last_viewport_width: vw,
            overview_spring: Spring::critically_damped(0.0, 420.0, 0.002),
            camera_spring: Spring::critically_damped(cam, 620.0, 0.4),
            last_frame_at: Instant::now(),
        }
    }

    /// Executes any isolated `Effect`s emitted by `superapp-core` against macOS.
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
                | Effect::DeleteFiles { .. } => {}
            }
        }
    }

    fn animate_camera_to_focus(&mut self) {
        let target = self.state.ensure_focus_visible(self.last_viewport_width);
        self.camera_spring.set_target(target);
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
        cx.notify();
    }

    fn handle_overview_event(
        &mut self,
        ev: OverviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        match ev {
            OverviewEvent::FocusPanel(pid) => {
                self.state.focus_panel(pid);
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverviewEvent::SwitchLocus(lid) => {
                self.state.switch_locus_by_id(lid);
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverviewEvent::DropPanel { panel_id, dest } => {
                self.state.relocate_panel(panel_id, dest);
                self.animate_camera_to_focus();
            }
        }
        self.flush_effects(cx);
        cx.notify();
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
            OverlayAction::LaunchNewLocus(key) => {
                self.state.launch_into_new_locus(key);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverlayAction::LaunchSidebar { key, focus_sidebar } => {
                self.state.launch_into_sidebar(key, focus_sidebar);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverlayAction::SwitchExisting(pid) => {
                self.state.switch_to_existing_panel(pid);
                self.editing_panel = None;
                self.animate_camera_to_focus();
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
                self.animate_camera_to_focus();
            }
            OverlayAction::CopyContextMarkdown => {
                self.state.copy_focused_context_effect();
            }
            OverlayAction::JumpHistory(idx) => {
                self.state.nav_jump_to(idx);
                self.editing_panel = None;
                self.animate_camera_to_focus();
            }
            OverlayAction::HistoryBack => {
                self.state.nav_back();
                self.animate_camera_to_focus();
            }
            OverlayAction::HistoryForward => {
                self.state.nav_forward();
                self.animate_camera_to_focus();
            }
        }
        self.flush_effects(cx);
        cx.notify();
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

        // Two-finger horizontal swipe (dominant X) OR Shift+Wheel pans the Main Stage freely!
        let pan = if dx.abs() > 0.5 && dx.abs() >= dy.abs() * 0.7 {
            -dx
        } else if event.modifiers.shift && dy.abs() > 0.5 {
            -dy
        } else {
            0.0
        };

        if pan.abs() > 0.5 {
            let next_cam = self.state.scroll_stage_by(pan, self.last_viewport_width);
            // Direct trackpad pan tracks 1:1 with zero spring fight!
            self.camera_spring.snap(next_cam);
            cx.notify();
        }
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;
        let key = ks.key.as_str();

        // Global Cmd shortcuts
        if cmd {
            match key {
                "q" => {
                    cx.quit();
                    return;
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
                    cx.notify();
                    return;
                }
                "o" | "0" => {
                    self.state.toggle_overview();
                    self.overview_spring
                        .set_target(if self.state.overview_open { 1.0 } else { 0.0 });
                    self.editing_panel = None;
                    cx.notify();
                    return;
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
                    cx.notify();
                    return;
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
                        self.flush_effects(cx);
                    }
                    cx.notify();
                    return;
                }
                "\\" | "b" => {
                    if shift {
                        self.state.toggle_sidebar_focus();
                    } else {
                        self.state.toggle_sidebar();
                        self.animate_camera_to_focus();
                    }
                    cx.notify();
                    return;
                }
                // Cycle hierarchies inside the right 1/3 Sidebar (`Cmd+Alt+Up/Down` or `Cmd+Alt+[/]`)
                "up" if alt => {
                    self.state.cycle_sidebar_hierarchy(-1);
                    cx.notify();
                    return;
                }
                "down" if alt => {
                    self.state.cycle_sidebar_hierarchy(1);
                    cx.notify();
                    return;
                }
                "c" => {
                    if self.copy_selected_text(cx) {
                        cx.notify();
                        return;
                    }
                }
                // Cmd+A toggles mark-all / deselect-all in any ListView
                "a" => {
                    if self.state.overlay == OverlayMode::None
                        && !self.state.overview_open
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel.is_none()
                    {
                        if shift {
                            self.state.clear_marks_in_focused_list();
                            cx.notify();
                            return;
                        } else if self.state.toggle_mark_all_in_focused_list() {
                            cx.notify();
                            return;
                        }
                    }
                }
                // Local Panel Undo / Redo ONLY
                "z" => {
                    if shift {
                        self.state.dispatch_local_redo();
                    } else {
                        self.state.dispatch_local_undo();
                    }
                    cx.notify();
                    return;
                }
                // Dedicated Navigational History Back / Forward
                "[" => {
                    self.editing_panel = None;
                    self.state.nav_back();
                    self.animate_camera_to_focus();
                    cx.notify();
                    return;
                }
                "]" => {
                    self.editing_panel = None;
                    self.state.nav_forward();
                    self.animate_camera_to_focus();
                    cx.notify();
                    return;
                }
                // Move focused panel (+ child chain) to Sidebar / Extract to New Locus
                "s" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_sidebar(pid);
                        self.animate_camera_to_focus();
                        cx.notify();
                    }
                    return;
                }
                "e" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.extract_panel_to_new_locus(pid);
                        self.animate_camera_to_focus();
                        cx.notify();
                    }
                    return;
                }
                "s" => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "note.save");
                        self.flush_effects(cx);
                        cx.notify();
                    }
                    return;
                }
                "w" => {
                    self.editing_panel = None;
                    self.state.close_focused_panel();
                    self.animate_camera_to_focus();
                    cx.notify();
                    return;
                }
                "left" => {
                    self.editing_panel = None;
                    self.state.focus_left();
                    self.animate_camera_to_focus();
                    cx.notify();
                    return;
                }
                "right" => {
                    self.editing_panel = None;
                    self.state.focus_right();
                    self.animate_camera_to_focus();
                    cx.notify();
                    return;
                }
                "enter" if self.state.overlay == OverlayMode::None && !self.state.overview_open => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "draft.send");
                        self.flush_effects(cx);
                        cx.notify();
                    }
                    return;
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
                        cx.notify();
                        return;
                    }
                }
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    if let Ok(n) = key.parse::<usize>() {
                        if alt {
                            self.state.activate_sidebar_index(n - 1);
                        } else {
                            self.editing_panel = None;
                            self.state.overlay = OverlayMode::None;
                            self.state.overview_open = false;
                            self.overview_spring.set_target(0.0);
                            self.state.switch_locus_index(n - 1);
                            self.animate_camera_to_focus();
                        }
                        cx.notify();
                        return;
                    }
                }
                _ => {}
            }
        }

        // Escape: close overlay -> exit zoom overview -> blur filter -> exit typing -> clear marks -> clear selection
        if key == "escape" {
            if self.state.overlay != OverlayMode::None {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
            } else if self.state.overview_open {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
            } else if self.state.blur_focused_list_filter() {
            } else if self.editing_panel.is_some() {
                self.editing_panel = None;
            } else if self.state.clear_marks_in_focused_list() {
            } else {
                self.selection.borrow_mut().clear();
            }
            cx.notify();
            return;
        }

        // Zoom-out Overview keyboard controls
        if self.state.overview_open {
            match key {
                "enter" => {
                    self.state.overview_open = false;
                    self.overview_spring.set_target(0.0);
                }
                "down" | "j" => {
                    let next = (self.state.active_locus + 1).min(self.state.loci.len().saturating_sub(1));
                    self.state.switch_locus_index(next);
                }
                "up" | "k" => {
                    let prev = self.state.active_locus.saturating_sub(1);
                    self.state.switch_locus_index(prev);
                }
                _ => {}
            }
            cx.notify();
            return;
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
                            self.state.launch_into_sidebar(item.template.key.clone(), false);
                        } else {
                            self.state.launch_into_sidebar(item.template.key.clone(), true);
                        }
                        self.animate_camera_to_focus();
                    }
                }
                _ => {
                    if !cmd
                        && !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.state.launcher_query.push_str(ch);
                        self.state.launcher_selected = 0;
                    }
                }
            }
            cx.notify();
            return;
        }

        if self.state.overlay != OverlayMode::None {
            return;
        }

        // ListView filter typing mode
        if self.state.is_focused_filter_active()
            && let Some(fid) = self.state.focused_panel_id()
        {
            match key {
                "backspace" => {
                    self.state.list_filter_backspace();
                    cx.notify();
                    return;
                }
                "down" => {
                    if !self.state.list_autocomplete_step(1) {
                        self.state.blur_focused_list_filter();
                        self.state.move_focused_selection(0, false);
                        self.animate_camera_to_focus();
                    }
                    cx.notify();
                    return;
                }
                "up" => {
                    self.state.list_autocomplete_step(-1);
                    cx.notify();
                    return;
                }
                "tab" => {
                    self.state.list_autocomplete_accept(fid, None);
                    cx.notify();
                    return;
                }
                "enter" => {
                    if !self.state.list_autocomplete_accept(fid, None) {
                        self.state.blur_focused_list_filter();
                    }
                    cx.notify();
                    return;
                }
                "space" => {
                    self.state.list_filter_type(" ");
                    cx.notify();
                    return;
                }
                _ => {
                    if !cmd
                        && !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        self.state.list_filter_type(ch);
                        cx.notify();
                        return;
                    }
                }
            }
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
                    cx.notify();
                    return;
                }
                "enter" => {
                    text.push('\n');
                    self.state.edit_focused_text(text);
                    cx.notify();
                    return;
                }
                "space" => {
                    text.push(' ');
                    self.state.edit_focused_text(text);
                    cx.notify();
                    return;
                }
                _ => {
                    if !cmd
                        && !ks.modifiers.control
                        && let Some(ch) = &ks.key_char
                        && !ch.chars().any(|c| c.is_control())
                    {
                        text.push_str(ch);
                        self.state.edit_focused_text(text);
                        cx.notify();
                        return;
                    }
                }
            }
        }

        // Power-user stage & sidebar keyboard navigation
        match key {
            "/" if !cmd && !shift => {
                if let Some(fid) = self.state.focused_panel_id()
                    && self.state.focus_list_filter(fid)
                {
                    cx.notify();
                    return;
                }
            }
            "down" | "j" => {
                self.state.move_focused_selection(1, shift);
                self.animate_camera_to_focus();
            }
            "up" | "k" => {
                self.state.move_focused_selection(-1, shift);
                self.animate_camera_to_focus();
            }
            "left" | "h" if !shift => {
                self.state.focus_left();
                self.animate_camera_to_focus();
            }
            "right" | "l" if !shift => {
                self.state.focus_right();
                self.animate_camera_to_focus();
            }
            "space" => {
                self.state.trigger_space_action();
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
            }
            "-" | "_" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.narrow");
                    self.animate_camera_to_focus();
                }
            }
            "=" | "+" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.widen");
                    self.animate_camera_to_focus();
                }
            }
            _ => {
                if !cmd
                    && !ks.modifiers.control
                    && self.state.run_focused_shortcut(key, shift)
                {
                    self.animate_camera_to_focus();
                }
            }
        }
        self.flush_effects(cx);
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Minimal Borderless Top Pivot Strip (Windows Phone typography — zero chrome clutter)
    // -------------------------------------------------------------------------

    fn render_top_pivot(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active_locus_idx = self.state.active_locus;
        let sidebar_open = self.state.current_locus().sidebar_open;

        let breadcrumb: Vec<(String, bool, bool)> = self
            .state
            .main_hierarchy()
            .panels
            .iter()
            .enumerate()
            .map(|(i, &pid)| {
                (
                    self.state.panel_title(pid),
                    !self.state.is_focus_in_sidebar() && i == self.state.main_hierarchy().focused_index,
                    self.state.main_hierarchy().preview_index() == Some(i),
                )
            })
            .collect();

        div()
            .h(px(36.0))
            .flex_none()
            .bg(theme.canvas)
            .px(px(18.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            // Left: Windows Phone Pivot Locus Names
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(18.0))
                    .children(self.state.loci.iter().enumerate().map(|(idx, locus)| {
                        let is_active = idx == active_locus_idx;
                        div()
                            .id(SharedString::from(format!("piv-{}", locus.id.0)))
                            .text_size(px(16.0))
                            .font_weight(if is_active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::LIGHT
                            })
                            .text_color(if is_active {
                                theme.ink
                            } else {
                                theme.ink_muted
                            })
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.ink))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.overview_open = false;
                                this.overview_spring.set_target(0.0);
                                this.state.switch_locus_index(idx);
                                this.animate_camera_to_focus();
                                cx.notify();
                            }))
                            .child(locus.name.clone())
                    })),
            )
            // Center: Quiet linear chain trail
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .children(breadcrumb.into_iter().enumerate().map(|(i, (title, is_f, is_p))| {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .when(i > 0, |d| {
                                d.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme.ink_muted)
                                        .child("›"),
                                )
                            })
                            .child(
                                div()
                                    .max_w(px(160.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .font_weight(if is_f {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_f {
                                        theme.ink
                                    } else {
                                        theme.ink_muted
                                    })
                                    .child(if is_p { format!("{} · preview", title) } else { title }),
                            )
                    })),
            )
            // Right: Quiet text-only mode toggles
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.0))
                    .flex_none()
                    .child(top_link(
                        "tl-ov",
                        if self.state.overview_open { "overview ●" } else { "overview" },
                        self.state.overview_open,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.toggle_overview();
                            this.overview_spring
                                .set_target(if this.state.overview_open { 1.0 } else { 0.0 });
                            cx.notify();
                        }),
                    ))
                    .child(top_link(
                        "tl-k",
                        "launch",
                        self.state.overlay == OverlayMode::Launcher,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.overview_open = false;
                            this.overview_spring.set_target(0.0);
                            this.state.launcher_selected = 0;
                            this.state.overlay = OverlayMode::Launcher;
                            cx.notify();
                        }),
                    ))
                    .child(top_link(
                        "tl-sb",
                        if sidebar_open { "sidebar ●" } else { "sidebar" },
                        sidebar_open,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.toggle_sidebar();
                            this.animate_camera_to_focus();
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Main Linear Hierarchy Stage (NO panel headers, crisp borders, smooth H-scroll!)
    // -------------------------------------------------------------------------

    fn render_stage(
        &self,
        viewport_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // NOTE: ensure_focus_visible = false so manual horizontal scrolling never snaps back!
        let layout = self.state.compute_layout(viewport_width, false);
        let hierarchy = self.state.main_hierarchy();
        let focus_in_main = !self.state.is_focus_in_sidebar();
        let render_camera_x = self.camera_spring.value.clamp(0.0, layout.max_scroll);

        let entity = cx.entity().clone();
        let stage_panels: Vec<AnyElement> = layout
            .placements
            .iter()
            .filter_map(|placement| {
                let panel_id = hierarchy.panels.get(placement.index).copied()?;
                let view = self.state.panel_view(panel_id)?;
                let is_focused = focus_in_main && placement.is_focused;
                let is_preview = placement.is_preview;
                let left_px = placement.x - render_camera_x;
                let width_px = placement.width;
                let has_preview_child = hierarchy.preview_index() == Some(placement.index + 1);

                let entity_for_blocks = entity.clone();
                let doc_elements = render_document(
                    panel_id,
                    &view.document,
                    is_focused,
                    has_preview_child,
                    self.editing_panel,
                    theme,
                    &self.selection,
                    move |ev, window, cx| {
                        entity_for_blocks.update(cx, |shell, cx| {
                            shell.handle_block_event(ev, window, cx);
                        });
                    },
                );

                // Clean, uniform rounded panel with ZERO redundant top header bar and
                // ZERO broken inner top-bar border clipping!
                Some(
                    div()
                        .id(SharedString::from(format!("sp-{}", panel_id.0)))
                        .absolute()
                        .top(px(4.0))
                        .bottom(px(12.0))
                        .left(px(left_px))
                        .w(px(width_px))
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
                        .shadow(theme.panel_shadow(is_focused))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                if this.state.focused_panel_id() != Some(panel_id) {
                                    this.editing_panel = None;
                                    this.state.focus_panel(panel_id);
                                    this.animate_camera_to_focus();
                                    cx.notify();
                                }
                            }),
                        )
                        // Vertically scrollable body straight into typography (no redundant header strip!)
                        .child(
                            div()
                                .id(SharedString::from(format!("pb-{}", panel_id.0)))
                                .flex_1()
                                .overflow_y_scroll()
                                .px(px(24.0))
                                .py(px(20.0))
                                .flex()
                                .flex_col()
                                .gap(px(14.0))
                                .children(doc_elements),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        // Subtle horizontal scroll indicator bar along bottom of main stage
        let show_scroll_bar = layout.max_scroll > 2.0;
        let thumb_ratio = (layout.stage_width / layout.content_width.max(1.0)).clamp(0.12, 1.0);
        let progress = if layout.max_scroll > 0.0 {
            (render_camera_x / layout.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let track_w = (layout.stage_width - 32.0).max(80.0);
        let thumb_w = (track_w * thumb_ratio).max(36.0);
        let thumb_x = (track_w - thumb_w) * progress;

        div()
            .id("main-stage")
            .relative()
            .w(px(layout.stage_width))
            .h_full()
            .bg(theme.canvas)
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(Self::on_stage_scroll_wheel))
            .children(stage_panels)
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
            })
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Live Right 1/3 Sidebar (In-Place Child Panel + Left/Right & Hierarchy Indicators)
    // -------------------------------------------------------------------------

    fn render_sidebar(
        &self,
        sidebar_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(info) = self.state.sidebar_view_info() else {
            return div()
                .w(px(sidebar_width))
                .h_full()
                .flex_none()
                .bg(theme.sidebar_bg)
                .border_l_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(theme.ink_muted)
                .child("Sidebar empty · ⌘K to launch")
                .into_any_element();
        };

        let active_pid = info.active_panel;
        let is_focused = info.is_focused;
        let entity = cx.entity().clone();
        let doc_elements = self
            .state
            .panel_view(active_pid)
            .map(|view| {
                render_document(
                    active_pid,
                    &view.document,
                    is_focused,
                    false,
                    self.editing_panel,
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
            .id("right-sidebar")
            .w(px(sidebar_width))
            .h_full()
            .flex_none()
            .bg(theme.sidebar_bg)
            .border_l_1()
            .border_color(theme.border)
            .px(px(12.0))
            .pt(px(4.0))
            .pb(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    if !this.state.is_focus_in_sidebar() {
                        this.editing_panel = None;
                        this.state.focus_sidebar();
                        cx.notify();
                    }
                }),
            )
            // 1. Sidebar Hierarchy Switcher (visual indicator + click/key switch between sidebar hierarchies)
            .child(
                div()
                    .h(px(26.0))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .overflow_hidden()
                            .children(info.tabs.iter().map(|tab| {
                                let hid = tab.id;
                                let is_act = tab.is_active;
                                div()
                                    .id(SharedString::from(format!("sbt-{}", hid.0)))
                                    .h(px(24.0))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .border_b_2()
                                    .border_color(if is_act {
                                        theme.ink
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.editing_panel = None;
                                        this.state.activate_sidebar_hierarchy_id(hid);
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(if is_act {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_act {
                                                theme.ink
                                            } else {
                                                theme.ink_muted
                                            })
                                            .child(tab.label.clone()),
                                    )
                                    .when(tab.depth > 1, |d| {
                                        d.child(
                                            div()
                                                .text_size(px(9.5))
                                                .font_family(FONT_MONO)
                                                .text_color(theme.ink_muted)
                                                .child(format!("{}", tab.depth)),
                                        )
                                    })
                            })),
                    )
                    // Left / Right non-scrollable chain indicators (shows when parent/child exist!)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_none()
                            .when_some(info.left_parent.clone(), |d, (pid, label)| {
                                d.child(
                                    div()
                                        .id("sb-nav-left")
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
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(theme.border_focused))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.state.focus_panel(pid);
                                            cx.notify();
                                        }))
                                        .child(format!("‹ {}", label)),
                                )
                            })
                            // Depth position dots (`• ● ◦`)
                            .when(info.depth_len > 1, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(3.5))
                                        .children((0..info.depth_len).map(|i| {
                                            div()
                                                .w(px(if i == info.depth_index { 6.0 } else { 4.5 }))
                                                .h(px(if i == info.depth_index { 6.0 } else { 4.5 }))
                                                .rounded_full()
                                                .bg(if i == info.depth_index {
                                                    theme.ink
                                                } else {
                                                    theme.border_preview
                                                })
                                        })),
                                )
                            })
                            .when_some(info.right_child.clone(), |d, (cid, label)| {
                                d.child(
                                    div()
                                        .id("sb-nav-right")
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
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(theme.border_focused))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.state.focus_panel(cid);
                                            cx.notify();
                                        }))
                                        .child(format!("{} ›", label)),
                                )
                            }),
                    ),
            )
            // 2. Live Sidebar Panel Card (renders right inside the sidebar, children open here in-place!)
            .child(
                div()
                    .relative()
                    .flex_1()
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
                    .shadow(theme.panel_shadow(is_focused))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Subtle left/right vertical edge cues whenever parent/child exist off-view
                    .when(info.left_parent.is_some(), |d| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(40.0))
                                .bottom(px(40.0))
                                .w(px(2.5))
                                .bg(theme.ink.opacity(0.28)),
                        )
                    })
                    .when(info.right_child.is_some(), |d| {
                        d.child(
                            div()
                                .absolute()
                                .right_0()
                                .top(px(40.0))
                                .bottom(px(40.0))
                                .w(px(2.5))
                                .bg(theme.ink.opacity(0.28)),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("sb-body-{}", active_pid.0)))
                            .flex_1()
                            .overflow_y_scroll()
                            .px(px(22.0))
                            .py(px(18.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .children(doc_elements),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Vertically Aligned Shared Footer (Monochrome + Surgical Accents)
    // -------------------------------------------------------------------------

    fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let footer = self.state.footer_snapshot();
        let focused_id = self.state.focused_panel_id();
        let preview_id = self.state.preview_panel_id();

        div()
            .flex_none()
            .bg(theme.footer_bg)
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            // Upper Band: Fixed-height single-row action bar with exact vertical centering
            .child(
                div()
                    .h(px(40.0))
                    .px(px(18.0))
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    // Focused Panel Verbs
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .mr(px(4.0))
                                    .max_w(px(140.0))
                                    .truncate()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.ink)
                                    .child(if footer.focused_in_sidebar {
                                        format!("SIDEBAR · {}", footer.focused_title.to_uppercase())
                                    } else {
                                        footer.focused_title.to_uppercase()
                                    }),
                            )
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
                                                cx.notify();
                                            }
                                        })
                                    },
                                )
                            })),
                    )
                    // Preview Panel Verbs (clean monochrome divider when preview is active)
                    .when_some(footer.preview_title.clone(), |this, ptitle| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .pl(px(14.0))
                                .border_l_1()
                                .border_color(theme.border)
                                .flex_none()
                                .child(
                                    div()
                                        .mr(px(4.0))
                                        .max_w(px(150.0))
                                        .truncate()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_muted)
                                        .child(format!("PREVIEW · {}", ptitle.to_uppercase())),
                                )
                                .children(footer.preview_actions.iter().enumerate().map(|(i, act)| {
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
                                                    cx.notify();
                                                }
                                            })
                                        },
                                    )
                                })),
                        )
                    }),
            )
            // Lower Band: Global Records + Live Notification (strictly `items_center`)
            .child(
                div()
                    .h(px(30.0))
                    .px(px(18.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(16.0))
                            .children(footer.global_records.into_iter().enumerate().map(|(i, rec)| {
                                div()
                                    .id(SharedString::from(format!("gr-{}", i)))
                                    .h(px(22.0))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        match i {
                                            0 => {
                                                this.state.toggle_overview();
                                                this.overview_spring.set_target(
                                                    if this.state.overview_open { 1.0 } else { 0.0 },
                                                );
                                            }
                                            1 => {
                                                this.state.toggle_sidebar();
                                                this.animate_camera_to_focus();
                                            }
                                            3 => {
                                                this.state.overview_open = false;
                                                this.overview_spring.set_target(0.0);
                                                this.state.overlay = OverlayMode::History;
                                            }
                                            _ => {}
                                        }
                                        cx.notify();
                                    }))
                                    .when(rec.tone == Tone::Signal, |d| {
                                        d.child(
                                            div()
                                                .w(px(5.5))
                                                .h(px(5.5))
                                                .rounded_full()
                                                .bg(theme.signal),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_muted)
                                            .child(rec.label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.ink_secondary)
                                            .child(rec.value),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .h(px(22.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .min_w_0()
                            .when_some(footer.notification, |this, notif| {
                                let is_alert = notif.tone == Tone::Alert;
                                this.when(is_alert, |d| {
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
                                        .max_w(px(460.0))
                                        .truncate()
                                        .text_size(px(11.0))
                                        .font_weight(if is_alert {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_alert {
                                            theme.alert
                                        } else {
                                            theme.ink_secondary
                                        })
                                        .child(notif.message),
                                )
                            }),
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
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_at).as_secs_f32();
        self.last_frame_at = now;

        // Advance smooth springs and request another frame ONLY while actively moving!
        let ov_moving = self.overview_spring.step(dt);
        let cam_moving = self.camera_spring.step(dt);
        if ov_moving || cam_moving {
            window.request_animation_frame();
        }

        let viewport_width: f32 = window.viewport_size().width.into();
        if viewport_width > 200.0 && (viewport_width - self.last_viewport_width).abs() > 1.0 {
            self.last_viewport_width = viewport_width;
            let cam = self.state.ensure_focus_visible(viewport_width);
            self.camera_spring.snap(cam);
        }

        let theme = Theme::monochrome();
        let layout = self.state.compute_layout(self.last_viewport_width, false);
        let sidebar_open = self.state.current_locus().sidebar_open;
        let zoom = self.overview_spring.value;

        let entity_ov = cx.entity().clone();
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
        };

        div()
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
            // Minimal borderless top Locus Pivot strip
            .child(self.render_top_pivot(&theme, cx))
            // Middle Workspace: either 1:1 Stage+Sidebar OR Smooth Zoom-Out Overview Canvas!
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(if zoom > 0.08 {
                        render_zoom_overview(
                            &self.state,
                            zoom,
                            self.last_viewport_width,
                            &theme,
                            move |ev, w, cx| {
                                entity_ov.update(cx, |shell, cx| {
                                    shell.handle_overview_event(ev, w, cx);
                                });
                            },
                        )
                    } else {
                        div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .overflow_hidden()
                            .child(self.render_stage(self.last_viewport_width, &theme, cx))
                            .when(sidebar_open && layout.sidebar_width > 0.0, |this| {
                                this.child(self.render_sidebar(layout.sidebar_width, &theme, cx))
                            })
                            .into_any_element()
                    }),
            )
            // Unified Shared Footer
            .child(self.render_footer(&theme, cx))
            // Lightweight sheets (Launcher / Context / Nav History)
            .when_some(overlay_el, |this, el| this.child(el))
    }
}

fn top_link(
    id: &'static str,
    label: &'static str,
    active: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .text_size(px(11.5))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { theme.ink } else { theme.ink_muted })
        .cursor_pointer()
        .hover(|s| s.text_color(theme.ink))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

fn render_footer_chip(
    id: String,
    act: &PanelAction,
    is_preview: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let key_hint = if is_preview {
        act.preview_shortcut.as_ref().or(act.shortcut.as_ref())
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
                .hover(|s| s.bg(theme.hover_bg))
                .on_click(on_click)
        })
        .when_some(key_hint.cloned(), |d, sc| {
            d.child(
                div()
                    .h(px(16.0))
                    .px(px(4.0))
                    .rounded(px(3.5))
                    .bg(theme.keycap_bg)
                    .border_1()
                    .border_color(theme.keycap_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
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
