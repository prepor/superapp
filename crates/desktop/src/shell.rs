//! Main Superapp v2 GPUI Desktop Shell.
//!
//! Renders:
//! 1. Integrated top bar with Windows Phone Pivot-style Locus switcher, linear
//!    chain breadcrumb, and shell controls.
//! 2. Horizontally scrollable stage with 12-unit responsive panels (4u..=12u)
//!    that always keep the focused panel (and preview panel, when open) 100% visible.
//! 3. Optional right 1/3 Sidebar listing all hierarchies in the active Locus.
//! 4. Unified Shared Footer hosting Focused Panel actions, Preview Panel actions,
//!    Global Records, and Live Notifications.
//! 5. Overlays (Overview DnD, Launcher, Context Inspector, Navigational History).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    ScrollWheelEvent, SharedString, Window, div, prelude::*, px,
};
use superapp_core::{
    DropDestination, OverlayMode, PanelAction, PanelId, ShellState, Tone,
};

use crate::list_widget::ListWidgetEvent;
use crate::overlays::{
    OverlayAction, render_context_inspector, render_history_overlay, render_launcher,
    render_overview,
};
use crate::render_ui::{BlockEvent, render_document};
use crate::selectable::{SharedSelection, TextSelectionState};
use crate::theme::{FONT_MONO, FONT_SANS, Theme};

pub struct SuperappShell {
    state: ShellState,
    focus_handle: FocusHandle,
    selection: SharedSelection,
    /// When Some(panel_id), plain typing goes directly into that panel's editor.
    editing_panel: Option<PanelId>,
    last_viewport_width: f32,
}

impl SuperappShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        Self {
            state: ShellState::demo(),
            focus_handle,
            selection: Rc::new(RefCell::new(TextSelectionState::default())),
            editing_panel: None,
            last_viewport_width: 1440.0,
        }
    }

    fn copy_selected_text(&mut self, cx: &mut Context<Self>) -> bool {
        let selected = self.selection.borrow().selected_text.clone();
        if selected.is_empty() {
            return false;
        }
        let len = selected.chars().count();
        cx.write_to_clipboard(ClipboardItem::new_string(selected));
        self.state.push_notification(
            format!("Copied {} characters to clipboard", len),
            Tone::Positive,
        );
        true
    }

    fn copy_focused_context(&mut self, cx: &mut Context<Self>) {
        if let Some(ctx) = self.state.focused_context() {
            let md = ctx.to_markdown();
            cx.write_to_clipboard(ClipboardItem::new_string(md));
            self.state.push_notification(
                format!("Copied Panel Context for \"{}\" (Markdown)", ctx.title),
                Tone::Positive,
            );
        }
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
                    self.state.sync_camera(self.last_viewport_width);
                }
                ListWidgetEvent::ClearFilter { panel_id } => {
                    self.state.list_filter_clear(panel_id);
                }
                ListWidgetEvent::InsertTag { panel_id, tag } => {
                    self.editing_panel = None;
                    self.state.list_filter_insert_tag(panel_id, &tag);
                    self.state.sync_camera(self.last_viewport_width);
                }
                ListWidgetEvent::AcceptAutocomplete { panel_id, index } => {
                    self.state.list_autocomplete_accept(panel_id, Some(index));
                }
                ListWidgetEvent::ClickRow {
                    panel_id,
                    row_key,
                    shift_range,
                    open_focused,
                } => {
                    self.editing_panel = None;
                    self.state.blur_focused_list_filter();
                    self.state
                        .click_listview_row(panel_id, &row_key, shift_range, open_focused);
                    self.state.sync_camera(self.last_viewport_width);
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
            BlockEvent::ClickRow {
                panel_id,
                row_index,
                open_focused,
            } => {
                self.editing_panel = None;
                self.state.click_list_row(panel_id, row_index, open_focused);
                self.state.sync_camera(self.last_viewport_width);
            }
            BlockEvent::OpenLink { panel_id, target } => {
                self.editing_panel = None;
                self.state.focus_panel(panel_id);
                self.state.open_child_from(panel_id, target, false);
                self.state.sync_camera(self.last_viewport_width);
            }
            BlockEvent::FocusEditor { panel_id } => {
                self.state.focus_panel(panel_id);
                self.editing_panel = Some(panel_id);
                self.state.sync_camera(self.last_viewport_width);
            }
        }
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
            OverlayAction::ActivateLocusHierarchy {
                locus_id,
                hierarchy_id,
                focus_panel,
            } => {
                self.state.switch_locus_by_id(locus_id);
                self.state.activate_sidebar_hierarchy(hierarchy_id);
                if let Some(pid) = focus_panel {
                    self.state.focus_panel(pid);
                }
                self.state.overlay = OverlayMode::None;
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::DropPanel { panel_id, dest } => {
                self.state.relocate_panel(panel_id, dest);
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::LaunchNewLocus(key) => {
                self.state.launch_into_new_locus(key);
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::LaunchSidebar { key, activate } => {
                self.state.launch_into_sidebar(key, activate);
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::SwitchExisting(pid) => {
                self.state.switch_to_existing_panel(pid);
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::MoveExistingToSidebar(pid) => {
                self.state.launcher_move_existing_to_sidebar(pid);
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::ExtractExistingToLocus(pid) => {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
                self.state.extract_panel_to_new_locus(pid);
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::CopyContextMarkdown => {
                self.copy_focused_context(cx);
            }
            OverlayAction::JumpHistory(idx) => {
                self.state.nav_jump_to(idx);
                self.editing_panel = None;
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::HistoryBack => {
                self.state.nav_back();
                self.state.sync_camera(self.last_viewport_width);
            }
            OverlayAction::HistoryForward => {
                self.state.nav_forward();
                self.state.sync_camera(self.last_viewport_width);
            }
        }
        cx.notify();
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay != OverlayMode::None {
            return;
        }
        let delta = event.delta.pixel_delta(px(28.0));
        let dx: f32 = delta.x.into();
        let dy: f32 = delta.y.into();
        // Horizontal two-finger trackpad scroll or Shift+wheel pans the linear stage.
        let pan = if dx.abs() > 0.5 {
            -dx
        } else if event.modifiers.shift && dy.abs() > 0.5 {
            -dy
        } else {
            0.0
        };
        if pan.abs() > 0.5 {
            self.state.scroll_stage_by(pan, self.last_viewport_width);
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

        // Global Cmd shortcuts work regardless of mode.
        if cmd {
            match key {
                "q" => {
                    cx.quit();
                    return;
                }
                "k" => {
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
                    self.state.overlay = if self.state.overlay == OverlayMode::Overview {
                        OverlayMode::None
                    } else {
                        OverlayMode::Overview
                    };
                    self.editing_panel = None;
                    cx.notify();
                    return;
                }
                "y" => {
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
                        self.state.overlay = if self.state.overlay == OverlayMode::ContextInspector {
                            OverlayMode::None
                        } else {
                            OverlayMode::ContextInspector
                        };
                    } else {
                        self.copy_focused_context(cx);
                    }
                    cx.notify();
                    return;
                }
                "\\" | "b" => {
                    self.state.toggle_sidebar();
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                "t" if shift => {
                    self.state.dark_mode = !self.state.dark_mode;
                    self.state.push_notification(
                        if self.state.dark_mode {
                            "Switched to Dark Monochrome theme"
                        } else {
                            "Switched to Light Monochrome theme"
                        },
                        Tone::Neutral,
                    );
                    cx.notify();
                    return;
                }
                "c" => {
                    if self.copy_selected_text(cx) {
                        cx.notify();
                        return;
                    }
                }
                "a" => {
                    if self.state.overlay == OverlayMode::None
                        && !self.state.is_focused_filter_active()
                        && self.editing_panel.is_none()
                        && self.state.mark_all_in_focused_list()
                    {
                        cx.notify();
                        return;
                    }
                }
                // Panel-local Undo / Redo (NO cross-app undo!)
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
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                "]" => {
                    self.editing_panel = None;
                    self.state.nav_forward();
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                // Structural panel moves (with child chain, losing parent link)
                "s" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.move_panel_to_current_sidebar(pid);
                        self.state.sync_camera(self.last_viewport_width);
                        cx.notify();
                    }
                    return;
                }
                "e" if shift => {
                    if let Some(pid) = self.state.focused_panel_id() {
                        self.editing_panel = None;
                        self.state.extract_panel_to_new_locus(pid);
                        self.state.sync_camera(self.last_viewport_width);
                        cx.notify();
                    }
                    return;
                }
                "s" => {
                    // Save inside Note Editor
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "note.save");
                        cx.notify();
                    }
                    return;
                }
                "w" => {
                    self.editing_panel = None;
                    self.state.close_focused_panel();
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                "left" => {
                    self.editing_panel = None;
                    self.state.focus_left();
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                "right" => {
                    self.editing_panel = None;
                    self.state.focus_right();
                    self.state.sync_camera(self.last_viewport_width);
                    cx.notify();
                    return;
                }
                "enter" if self.state.overlay == OverlayMode::None => {
                    if let Some(fid) = self.state.focused_panel_id() {
                        self.state.run_panel_action(fid, "draft.send");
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
                        self.editing_panel = None;
                        self.state.overlay = OverlayMode::None;
                        self.state.switch_locus_index(n - 1);
                        self.state.sync_camera(self.last_viewport_width);
                        cx.notify();
                        return;
                    }
                }
                _ => {}
            }
        }

        // Escape dismisses overlays, leaves filter input, exits editor typing, clears marks, or clears text selection.
        if key == "escape" {
            if self.state.overlay != OverlayMode::None {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
            } else if self.state.blur_focused_list_filter() {
                // Returned from ListView filter back to row navigation
            } else if self.editing_panel.is_some() {
                self.editing_panel = None;
                self.state.push_notification("Exited typing mode — keyboard navigation active", Tone::Neutral);
            } else if self.state.clear_marks_in_focused_list() {
                // Cleared multi-selection marks
            } else {
                self.selection.borrow_mut().clear();
            }
            cx.notify();
            return;
        }

        // Launcher overlay keyboard handling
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
                            self.state
                                .launch_into_sidebar(item.template.key.clone(), false);
                        } else {
                            self.state
                                .launch_into_sidebar(item.template.key.clone(), true);
                        }
                        self.state.sync_camera(self.last_viewport_width);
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

        // Ignore stage keys while another modal overlay is open.
        if self.state.overlay != OverlayMode::None {
            return;
        }

        // Reusable ListView filter input mode (`/` focuses; `@` triggers autocomplete)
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
                        // No autocomplete open -> leave filter and move into list rows!
                        self.state.blur_focused_list_filter();
                        self.state.move_focused_selection(0, false);
                        self.state.sync_camera(self.last_viewport_width);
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

        // Direct text editing when focused panel is in active editor typing mode.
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

        // Keyboard-first stage navigation & panel verbs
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
                self.state.sync_camera(self.last_viewport_width);
            }
            "up" | "k" => {
                self.state.move_focused_selection(-1, shift);
                self.state.sync_camera(self.last_viewport_width);
            }
            "left" | "h" if !shift => {
                self.state.focus_left();
                self.state.sync_camera(self.last_viewport_width);
            }
            "right" | "l" if !shift => {
                self.state.focus_right();
                self.state.sync_camera(self.last_viewport_width);
            }
            "space" => {
                self.state.trigger_space_action();
                self.state.sync_camera(self.last_viewport_width);
            }
            "enter" => {
                // If focused panel is editable and has no preview to promote, enter typing mode!
                if let Some(fid) = self.state.focused_panel_id()
                    && self.state.preview_panel_id().is_none()
                    && self.state.panels.get(&fid).is_some_and(|p| p.is_editable())
                {
                    self.editing_panel = Some(fid);
                    self.state.push_notification("Typing mode active — Esc to return to navigation", Tone::Primary);
                } else {
                    self.state.trigger_primary_open();
                    self.state.sync_camera(self.last_viewport_width);
                }
            }
            "-" | "_" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.narrow");
                    self.state.sync_camera(self.last_viewport_width);
                }
            }
            "=" | "+" => {
                if let Some(fid) = self.state.focused_panel_id() {
                    self.state.run_panel_action(fid, "width.widen");
                    self.state.sync_camera(self.last_viewport_width);
                }
            }
            _ => {
                if !cmd
                    && !ks.modifiers.control
                    && self.state.run_focused_shortcut(key, shift)
                {
                    self.state.sync_camera(self.last_viewport_width);
                }
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Top Chrome Bar (Windows Phone Pivot Locus Switcher + Shell Controls)
    // -------------------------------------------------------------------------

    fn render_top_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active_locus_idx = self.state.active_locus;
        let sidebar_open = self.state.current_locus().sidebar_open;
        let can_back = self.state.history.can_back();
        let can_fwd = self.state.history.can_forward();

        // Linear breadcrumb for current active hierarchy
        let breadcrumb: Vec<(String, bool, bool)> = self
            .state
            .active_hierarchy()
            .map(|h| {
                h.panels
                    .iter()
                    .enumerate()
                    .map(|(i, &pid)| {
                        (
                            self.state.panel_title(pid),
                            i == h.focused_index,
                            h.preview_index() == Some(i),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        div()
            .h(px(46.0))
            .flex_none()
            .bg(theme.chrome_bg)
            .border_b_1()
            .border_color(theme.border)
            .pl(px(82.0)) // macOS traffic lights clearance
            .pr(px(14.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            // Left: Windows Phone Pivot-style Locus Strip + Overview button
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(18.0))
                    .children(self.state.loci.iter().enumerate().map(|(idx, locus)| {
                        let is_active = idx == active_locus_idx;
                        let accent = theme.tone_fg(locus.accent);
                        div()
                            .id(SharedString::from(format!("locus-tab-{}", locus.id.0)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .py(px(4.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.switch_locus_index(idx);
                                this.state.sync_camera(this.last_viewport_width);
                                cx.notify();
                            }))
                            .when(is_active, |this| {
                                this.child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(accent),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(16.5))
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
                                    .hover(|s| s.text_color(theme.ink))
                                    .child(locus.name.to_lowercase()),
                            )
                    }))
                    .child(
                        div()
                            .id("top-overview-btn")
                            .px(px(9.0))
                            .py(px(3.5))
                            .rounded_full()
                            .bg(if self.state.overlay == OverlayMode::Overview {
                                theme.accent_primary_soft
                            } else {
                                theme.inset_bg
                            })
                            .border_1()
                            .border_color(if self.state.overlay == OverlayMode::Overview {
                                theme.accent_primary
                            } else {
                                theme.border
                            })
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.card_hover_bg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.state.overlay = OverlayMode::Overview;
                                cx.notify();
                            }))
                            .child("Overview ⌘O"),
                    ),
            )
            // Center: Active linear chain breadcrumb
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
                            .when(i > 0, |this| {
                                this.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child("›"),
                                )
                            })
                            .child(
                                div()
                                    .max_w(px(160.0))
                                    .truncate()
                                    .text_size(px(11.5))
                                    .font_weight(if is_f {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_f {
                                        theme.ink
                                    } else if is_p {
                                        theme.accent_preview
                                    } else {
                                        theme.ink_muted
                                    })
                                    .child(if is_p {
                                        format!("{} [preview]", title)
                                    } else {
                                        title
                                    }),
                            )
                    })),
            )
            // Right: Nav History, Context, Launch, Theme, Sidebar
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_none()
                    .child(chrome_btn(
                        "top-back",
                        "←",
                        false,
                        can_back,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.nav_back();
                            this.state.sync_camera(this.last_viewport_width);
                            cx.notify();
                        }),
                    ))
                    .child(chrome_btn(
                        "top-fwd",
                        "→",
                        false,
                        can_fwd,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.nav_forward();
                            this.state.sync_camera(this.last_viewport_width);
                            cx.notify();
                        }),
                    ))
                    .child(chrome_btn(
                        "top-ctx",
                        "Context ⌘I",
                        self.state.overlay == OverlayMode::ContextInspector,
                        true,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.overlay = OverlayMode::ContextInspector;
                            cx.notify();
                        }),
                    ))
                    .child(chrome_btn(
                        "top-launch",
                        "Launch ⌘K",
                        self.state.overlay == OverlayMode::Launcher,
                        true,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.launcher_selected = 0;
                            this.state.overlay = OverlayMode::Launcher;
                            cx.notify();
                        }),
                    ))
                    .child(chrome_btn(
                        "top-theme",
                        if theme.dark { "☀" } else { "☾" },
                        false,
                        true,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.dark_mode = !this.state.dark_mode;
                            cx.notify();
                        }),
                    ))
                    .child(chrome_btn(
                        "top-sidebar",
                        if sidebar_open { "Sidebar ⌘\\ ●" } else { "Sidebar ⌘\\" },
                        sidebar_open,
                        true,
                        theme,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus_handle);
                            this.state.toggle_sidebar();
                            this.state.sync_camera(this.last_viewport_width);
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Main Linear Hierarchy Stage (12-unit responsive + horizontal scroll)
    // -------------------------------------------------------------------------

    fn render_stage(
        &self,
        viewport_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = self.state.compute_layout(viewport_width);
        let Some(hierarchy) = self.state.active_hierarchy() else {
            return div().flex_1().into_any_element();
        };
        let panel_count = hierarchy.panels.len();

        let entity = cx.entity().clone();
        let stage_panels: Vec<AnyElement> = layout
            .placements
            .iter()
            .filter_map(|placement| {
                let panel_id = hierarchy.panels.get(placement.index).copied()?;
                let view = self.state.panel_view(panel_id)?;
                let is_focused = placement.is_focused;
                let is_preview = placement.is_preview;
                let left_px = placement.x - layout.camera_x;
                let width_px = placement.width;
                let requested_units = placement.requested_units;

                let has_parent = placement.index > 0;
                let has_child = placement.index + 1 < panel_count;

                let panel_bg = if is_focused {
                    theme.panel_focused_bg
                } else if is_preview {
                    theme.panel_preview_bg
                } else {
                    theme.panel_bg
                };

                let top_bar_color = if is_focused {
                    theme.accent_primary
                } else if is_preview {
                    theme.accent_preview
                } else {
                    gpui::transparent_black()
                };

                let status_label = if is_focused {
                    format!("FOCUSED · {}/12U", requested_units)
                } else if is_preview {
                    format!("PREVIEW · {}/12U", requested_units)
                } else if has_child {
                    format!("PARENT · {}/12U", requested_units)
                } else {
                    format!("CHILD · {}/12U", requested_units)
                };

                let entity_for_blocks = entity.clone();
                let has_preview_child = hierarchy.preview_index() == Some(placement.index + 1);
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

                Some(
                    div()
                        .id(SharedString::from(format!("stage-panel-{}", panel_id.0)))
                        .absolute()
                        .top(px(14.0))
                        .bottom(px(14.0))
                        .left(px(left_px))
                        .w(px(width_px))
                        .rounded(px(14.0))
                        .bg(panel_bg)
                        .border_1()
                        .border_color(if is_focused {
                            theme.accent_primary.opacity(0.42)
                        } else if is_preview {
                            theme.accent_preview.opacity(0.45)
                        } else {
                            theme.border
                        })
                        .shadow(theme.panel_shadow(is_focused || is_preview))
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
                                    this.state.sync_camera(this.last_viewport_width);
                                    cx.notify();
                                }
                            }),
                        )
                        // Subtle 2.5px semantic top accent stripe (Cobalt=Focused, Amber=Preview)
                        .child(
                            div()
                                .h(px(2.5))
                                .w_full()
                                .flex_none()
                                .bg(top_bar_color),
                        )
                        // Quiet structural header strip (no heavy box, no action buttons)
                        .child(
                            div()
                                .h(px(34.0))
                                .flex_none()
                                .px(px(18.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(
                                            div()
                                                .w(px(6.5))
                                                .h(px(6.5))
                                                .rounded_full()
                                                .bg(if is_focused {
                                                    theme.accent_primary
                                                } else if is_preview {
                                                    theme.accent_preview
                                                } else {
                                                    theme.border_strong
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if is_focused {
                                                    theme.accent_primary
                                                } else if is_preview {
                                                    theme.accent_preview
                                                } else {
                                                    theme.ink_muted
                                                })
                                                .child(status_label),
                                        )
                                        .when(has_parent, |this| {
                                            this.child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .text_color(theme.ink_muted)
                                                    .child("← linked"),
                                            )
                                        })
                                        .when(view.supports_local_undo, |this| {
                                            this.child(
                                                div()
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded_full()
                                                    .bg(theme.accent_positive_soft)
                                                    .text_size(px(9.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.accent_positive)
                                                    .child("LOCAL ⌘Z"),
                                            )
                                        }),
                                )
                                // Compact panel lifecycle & structural controls
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(panel_micro_btn(
                                            format!("p-narrow-{}", panel_id.0),
                                            "−",
                                            theme,
                                            cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.state.run_panel_action(panel_id, "width.narrow");
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(panel_micro_btn(
                                            format!("p-widen-{}", panel_id.0),
                                            "+",
                                            theme,
                                            cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.state.run_panel_action(panel_id, "width.widen");
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(panel_micro_btn(
                                            format!("p-shelf-{}", panel_id.0),
                                            "→ Shelf",
                                            theme,
                                            cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.editing_panel = None;
                                                this.state.move_panel_to_current_sidebar(panel_id);
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(panel_micro_btn(
                                            format!("p-extract-{}", panel_id.0),
                                            "↗ Locus",
                                            theme,
                                            cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.editing_panel = None;
                                                this.state.extract_panel_to_new_locus(panel_id);
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(panel_micro_btn(
                                            format!("p-close-{}", panel_id.0),
                                            "×",
                                            theme,
                                            cx.listener(move |this, _, window, cx| {
                                                window.focus(&this.focus_handle);
                                                this.editing_panel = None;
                                                this.state.close_panel(panel_id);
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        )
                        // Vertically scrollable Universal UI Language body
                        .child(
                            div()
                                .id(SharedString::from(format!("panel-body-{}", panel_id.0)))
                                .flex_1()
                                .overflow_y_scroll()
                                .px(px(22.0))
                                .py(px(18.0))
                                .flex()
                                .flex_col()
                                .gap(px(14.0))
                                .children(doc_elements),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        // Scrollbar hint indicator at bottom of stage when horizontal scroll is active
        let show_scroll_track = layout.max_scroll > 2.0;
        let thumb_ratio = (layout.stage_width / layout.content_width.max(1.0)).clamp(0.12, 1.0);
        let progress = if layout.max_scroll > 0.0 {
            (layout.camera_x / layout.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let track_w = (layout.stage_width - 36.0).max(80.0);
        let thumb_w = (track_w * thumb_ratio).max(36.0);
        let thumb_x = (track_w - thumb_w) * progress;

        div()
            .id("main-stage")
            .relative()
            .w(px(layout.stage_width))
            .h_full()
            .bg(theme.canvas)
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .children(stage_panels)
            .when(show_scroll_track, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(4.0))
                        .left(px(18.0))
                        .w(px(track_w))
                        .h(px(3.5))
                        .rounded_full()
                        .bg(theme.border_subtle)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(thumb_x))
                                .w(px(thumb_w))
                                .h(px(3.5))
                                .rounded_full()
                                .bg(theme.border_strong),
                        ),
                )
            })
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Right 1/3 Sidebar (List of Hierarchies in Active Locus)
    // -------------------------------------------------------------------------

    fn render_sidebar(
        &self,
        sidebar_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locus = self.state.current_locus();
        let active_h_idx = locus.active_hierarchy;

        div()
            .w(px(sidebar_width))
            .h_full()
            .flex_none()
            .bg(theme.sidebar_bg)
            .border_l_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .overflow_hidden()
            // Metro typographic sidebar header
            .child(
                div()
                    .px(px(22.0))
                    .pt(px(18.0))
                    .pb(px(14.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_row()
                    .items_end()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.accent_primary)
                                    .child(format!("{} · RIGHT 1/3 SHELF", locus.name.to_uppercase())),
                            )
                            .child(
                                div()
                                    .text_size(px(26.0))
                                    .font_weight(FontWeight::LIGHT)
                                    .text_color(theme.ink)
                                    .child("hierarchies"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .child(format!("{} total · 1 active", locus.hierarchies.len())),
                    ),
            )
            // List of hierarchies
            .child(
                div()
                    .id("sidebar-hierarchies")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .children(locus.hierarchies.iter().enumerate().map(|(idx, h)| {
                        let is_active = idx == active_h_idx;
                        let h_id = h.id;
                        let root_id = h.root();
                        let root_title = self.state.panel_title(root_id);
                        let chain_titles: Vec<String> = h
                            .panels
                            .iter()
                            .map(|&pid| self.state.panel_title(pid))
                            .collect();

                        div()
                            .id(SharedString::from(format!("sb-chain-{}", h_id.0)))
                            .rounded(px(12.0))
                            .bg(if is_active {
                                theme.panel_focused_bg
                            } else {
                                theme.card_bg
                            })
                            .border_1()
                            .border_color(if is_active {
                                theme.accent_primary
                            } else {
                                theme.border
                            })
                            .p(px(14.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.card_hover_bg))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.editing_panel = None;
                                this.state.activate_sidebar_hierarchy(h_id);
                                this.state.sync_camera(this.last_viewport_width);
                                cx.notify();
                            }))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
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
                                            .gap(px(7.0))
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .w(px(7.0))
                                                    .h(px(7.0))
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(if is_active {
                                                        theme.accent_primary
                                                    } else {
                                                        theme.border_strong
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(14.0))
                                                    .font_weight(if is_active {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(theme.ink)
                                                    .child(root_title),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .px(px(7.0))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(if is_active {
                                                theme.accent_primary_soft
                                            } else {
                                                theme.inset_bg
                                            })
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if is_active {
                                                theme.accent_primary
                                            } else {
                                                theme.ink_muted
                                            })
                                            .child(if is_active {
                                                "ACTIVE".into()
                                            } else {
                                                format!("{} panels", h.len())
                                            }),
                                    ),
                            )
                            // Linear chain preview chips
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(5.0))
                                    .children(chain_titles.into_iter().enumerate().map(|(ci, t)| {
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .when(ci > 0, |this| {
                                                this.child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .text_color(theme.ink_muted)
                                                        .child("→"),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.5))
                                                    .rounded(px(6.0))
                                                    .bg(theme.inset_bg)
                                                    .max_w(px(130.0))
                                                    .truncate()
                                                    .text_size(px(11.0))
                                                    .text_color(theme.ink_secondary)
                                                    .child(t),
                                            )
                                    })),
                            )
                            // Quick extract action
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .pt(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(theme.ink_muted)
                                            .child(if is_active {
                                                "Shown on main stage"
                                            } else {
                                                "Click to switch active chain"
                                            }),
                                    )
                                    .child(panel_micro_btn(
                                        format!("sb-ext-{}", h_id.0),
                                        "↗ New Locus",
                                        theme,
                                        cx.listener(move |this, _, window, cx| {
                                            window.focus(&this.focus_handle);
                                            this.state.relocate_panel(
                                                root_id,
                                                DropDestination::NewLocus,
                                            );
                                            this.state.sync_camera(this.last_viewport_width);
                                            cx.notify();
                                        }),
                                    )),
                            )
                    })),
            )
            // Sidebar footer shortcut
            .child(
                div()
                    .p(px(14.0))
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("sb-add-panel")
                            .flex_1()
                            .py(px(8.0))
                            .rounded(px(9.0))
                            .bg(theme.card_bg)
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.ink)
                            .text_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.card_hover_bg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.state.launcher_selected = 0;
                                this.state.overlay = OverlayMode::Launcher;
                                cx.notify();
                            }))
                            .child("+ Launch into Sidebar (⌘K)"),
                    )
                    .child(
                        div()
                            .id("sb-open-overview")
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(9.0))
                            .bg(theme.inset_bg)
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .text_color(theme.ink_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.card_hover_bg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus_handle);
                                this.state.overlay = OverlayMode::Overview;
                                cx.notify();
                            }))
                            .child("DnD ⌘O"),
                    ),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Shared Footer (Focused Actions + Preview Actions + Global Records + Notifications)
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
            // Upper Band: Focused Panel Actions + Preview Panel Actions
            .child(
                div()
                    .min_h(px(44.0))
                    .px(px(18.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    // Focused Panel Verbs
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .mr(px(4.0))
                                    .child(
                                        div()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(theme.accent_primary),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(130.0))
                                            .truncate()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.accent_primary)
                                            .child(footer.focused_title.to_uppercase()),
                                    ),
                            )
                            .children(footer.focused_actions.iter().enumerate().map(|(i, act)| {
                                render_footer_action_chip(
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
                                                this.state.sync_camera(this.last_viewport_width);
                                                cx.notify();
                                            }
                                        })
                                    },
                                )
                            }))
                            .when(footer.focused_actions.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme.ink_muted)
                                        .child("No panel verbs"),
                                )
                            }),
                    )
                    // Preview Panel Verbs (distinct Amber section when Preview is open)
                    .when_some(footer.preview_title.clone(), |this, ptitle| {
                        this.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .pl(px(12.0))
                                .border_l_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .mr(px(4.0))
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(theme.accent_preview),
                                        )
                                        .child(
                                            div()
                                                .max_w(px(140.0))
                                                .truncate()
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.accent_preview)
                                                .child(format!("PREVIEW · {}", ptitle.to_uppercase())),
                                        ),
                                )
                                .children(footer.preview_actions.iter().enumerate().map(|(i, act)| {
                                    render_footer_action_chip(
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
                                                    this.state.sync_camera(this.last_viewport_width);
                                                    cx.notify();
                                                }
                                            })
                                        },
                                    )
                                })),
                        )
                    }),
            )
            // Lower Band: Global Records + Live Notification
            .child(
                div()
                    .h(px(34.0))
                    .px(px(18.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    // Global Records
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(14.0))
                            .children(footer.global_records.into_iter().enumerate().map(|(i, rec)| {
                                div()
                                    .id(SharedString::from(format!("grec-{}", i)))
                                    .flex()
                                    .flex_row()
                                    .items_baseline()
                                    .gap(px(5.0))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        match i {
                                            0 => this.state.overlay = OverlayMode::Overview,
                                            1 => {
                                                this.state.toggle_sidebar();
                                                this.state.sync_camera(this.last_viewport_width);
                                            }
                                            3 => this.state.overlay = OverlayMode::History,
                                            _ => {}
                                        }
                                        cx.notify();
                                    }))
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
                                            .text_color(if rec.tone == Tone::Neutral {
                                                theme.ink_secondary
                                            } else {
                                                theme.tone_fg(rec.tone)
                                            })
                                            .child(rec.value),
                                    )
                            })),
                    )
                    // Notifications
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .when_some(footer.notification, |this, notif| {
                                let fg = if notif.tone == Tone::Neutral {
                                    theme.ink_secondary
                                } else {
                                    theme.tone_fg(notif.tone)
                                };
                                this.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.0))
                                        .px(px(10.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(theme.tone_soft_bg(notif.tone))
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(fg),
                                        )
                                        .child(
                                            div()
                                                .max_w(px(460.0))
                                                .truncate()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(notif.message),
                                        ),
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
        let viewport_width: f32 = window.viewport_size().width.into();
        if viewport_width > 100.0 && (viewport_width - self.last_viewport_width).abs() > 1.0 {
            self.last_viewport_width = viewport_width;
            self.state.sync_camera(viewport_width);
        }

        let theme = Theme::for_mode(self.state.dark_mode);
        let layout = self.state.compute_layout(self.last_viewport_width);
        let sidebar_open = self.state.current_locus().sidebar_open;

        let entity = cx.entity().clone();
        let overlay_el: Option<AnyElement> = match self.state.overlay {
            OverlayMode::None => None,
            OverlayMode::Overview => Some(render_overview(&self.state, &theme, move |act, w, cx| {
                entity.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
            })),
            OverlayMode::Launcher => Some(render_launcher(&self.state, &theme, move |act, w, cx| {
                entity.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
            })),
            OverlayMode::ContextInspector => Some(render_context_inspector(
                &self.state,
                &theme,
                &self.selection,
                move |act, w, cx| {
                    entity.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
                },
            )),
            OverlayMode::History => {
                Some(render_history_overlay(&self.state, &theme, move |act, w, cx| {
                    entity.update(cx, |shell, cx| shell.handle_overlay_action(act, w, cx));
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
            // Top bar
            .child(self.render_top_bar(&theme, cx))
            // Middle workspace row: Main horizontal stage + optional right 1/3 Sidebar
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_stage(self.last_viewport_width, &theme, cx))
                    .when(sidebar_open && layout.sidebar_width > 0.0, |this| {
                        this.child(self.render_sidebar(layout.sidebar_width, &theme, cx))
                    }),
            )
            // Unified Shared Footer
            .child(self.render_footer(&theme, cx))
            // Active Overlay (Overview DnD / Launcher / Context / History)
            .when_some(overlay_el, |this, el| this.child(el))
    }
}

fn chrome_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .bg(if active {
            theme.accent_primary_soft
        } else {
            gpui::transparent_black()
        })
        .border_1()
        .border_color(if active {
            theme.accent_primary.opacity(0.45)
        } else {
            theme.border_subtle
        })
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if !enabled {
            theme.ink_muted.opacity(0.45)
        } else if active {
            theme.accent_primary
        } else {
            theme.ink_secondary
        })
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(|s| s.bg(theme.card_hover_bg))
                .on_click(on_click)
        })
        .child(label)
        .into_any_element()
}

fn panel_micro_btn(
    id: String,
    label: &'static str,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.ink_muted)
        .cursor_pointer()
        .hover(|s| s.bg(theme.card_hover_bg).text_color(theme.ink))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

fn render_footer_action_chip(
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

    let bg = if !act.enabled {
        gpui::transparent_black()
    } else if act.tone != Tone::Neutral {
        theme.tone_soft_bg(act.tone)
    } else {
        theme.inset_bg
    };

    let fg = if !act.enabled {
        theme.ink_muted.opacity(0.5)
    } else if act.tone != Tone::Neutral {
        theme.tone_fg(act.tone)
    } else {
        theme.ink
    };

    let border = if !act.enabled {
        theme.border_subtle
    } else if act.tone != Tone::Neutral {
        theme.tone_fg(act.tone).opacity(0.28)
    } else {
        theme.border
    };

    div()
        .id(SharedString::from(id))
        .px(px(9.0))
        .py(px(4.5))
        .rounded(px(8.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .when(act.enabled, |this| {
            this.cursor_pointer()
                .hover(|s| s.opacity(0.84))
                .on_click(on_click)
        })
        .when_some(key_hint.cloned(), |this, sc| {
            this.child(
                div()
                    .px(px(4.5))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(theme.keycap_bg)
                    .border_1()
                    .border_color(theme.keycap_border)
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
                    .text_color(theme.ink_secondary)
                    .child(sc),
            )
        })
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(act.label.clone()),
        )
        .into_any_element()
}
