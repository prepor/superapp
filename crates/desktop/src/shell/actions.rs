//! Action dispatchers, effect flushing, overlay commands, and switcher commit/cancel helpers.

use gpui::{ClipboardItem, Context, Window};
use superapp_core::{Effect, OverlayMode};

use crate::list_widget::ListWidgetEvent;
use crate::overlays::OverlayAction;
use crate::render_ui::BlockEvent;

use super::SuperappShell;

impl SuperappShell {
    pub(super) fn flush_effects(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn copy_selected_text(&mut self, cx: &mut Context<Self>) -> bool {
        let selected = self.selection.borrow().selected_text.clone();
        if selected.is_empty() {
            return false;
        }
        self.state.emit_copy_text(selected);
        self.flush_effects(cx);
        true
    }

    pub(super) fn commit_switcher_now(&mut self, cx: &mut Context<Self>) {
        self.switcher_generation = self.switcher_generation.wrapping_add(1);
        self.switcher_hud_visible = false;
        self.switcher_return_to_overview = false;
        if self.state.commit_locus_switcher() {
            self.overview_spring.snap(0.0);
            self.snap_camera_to_active_locus();
            self.notify_state_changed(cx);
        } else {
            self.notify_ui_only_changed(cx);
        }
    }

    pub(super) fn cancel_switcher_now(&mut self) {
        self.switcher_generation = self.switcher_generation.wrapping_add(1);
        self.switcher_hud_visible = false;
        self.state.cancel_locus_switcher();
        if self.switcher_return_to_overview {
            self.switcher_return_to_overview = false;
            self.trigger_overview_toggle(true);
        }
    }

    pub(super) fn handle_block_event(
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

    pub(super) fn handle_overlay_action(
        &mut self,
        action: OverlayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        let mut ui_only = false;
        match action {
            OverlayAction::Close => {
                self.state.overlay = OverlayMode::None;
                self.state.launcher_query.clear();
                ui_only = true;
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
                ui_only = !self.state.blur_all_list_filters(None);
            }
            OverlayAction::OpenContextInspector => {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                self.state.overlay = OverlayMode::ContextInspector;
                ui_only = !self.state.blur_all_list_filters(None);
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
                self.switcher_return_to_overview = false;
                if self.state.commit_locus_switcher_id(lid) {
                    self.overview_spring.snap(0.0);
                    self.snap_camera_to_active_locus();
                } else {
                    ui_only = true;
                }
            }
            OverlayAction::CancelLocusSwitcher => {
                self.cancel_switcher_now();
                ui_only = true;
            }
        }
        self.flush_effects(cx);
        if ui_only {
            self.notify_ui_only_changed(cx);
        } else {
            self.notify_state_changed(cx);
        }
    }

    pub(super) fn confirm_launcher(&mut self, cmd: bool, shift: bool, alt: bool) {
        let results = self.state.launcher_results();
        let sel = self
            .state
            .launcher_selected
            .min(results.len().saturating_sub(1));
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
}
