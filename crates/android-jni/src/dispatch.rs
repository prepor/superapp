//! Applies typed Android `CoreCommand` mutations onto `ShellState`.

use superapp_core::{DropDestination, LocusId, NavTarget, OverlayMode, PanelId, PanelKey, ShellState};

use crate::command::{CoreCommand, LaunchDestination, OverlayTarget, RelocateDestination};

pub fn apply_command(state: &mut ShellState, cmd: CoreCommand) {
    match cmd {
        CoreCommand::TapListRow {
            panel_id,
            row_key,
            open_focused,
        } => {
            state.click_listview_row(PanelId(panel_id), &row_key, false, false, open_focused);
        }
        CoreCommand::ToggleListMark { panel_id, row_key } => {
            state.toggle_listview_mark_key(PanelId(panel_id), &row_key);
        }
        CoreCommand::SetListFilter { panel_id, text } => {
            state.set_list_filter_text(PanelId(panel_id), text);
        }
        CoreCommand::FocusListFilter { panel_id, focused } => {
            if focused {
                state.focus_list_filter(PanelId(panel_id));
            } else {
                state.blur_list_filter(PanelId(panel_id));
            }
        }
        CoreCommand::ClearListFilter { panel_id } => {
            state.list_filter_clear(PanelId(panel_id));
        }
        CoreCommand::InsertListTag { panel_id, tag } => {
            state.list_filter_insert_tag(PanelId(panel_id), &tag);
        }
        CoreCommand::ApplyAutocomplete { panel_id, index } => {
            state.list_autocomplete_accept(PanelId(panel_id), Some(index));
        }
        CoreCommand::ClearListMarks { panel_id } => {
            state.clear_marks_in_list(PanelId(panel_id));
        }
        CoreCommand::RunPanelAction {
            panel_id,
            action_id,
        } => {
            if action_id == "list.filter" {
                state.focus_list_filter(PanelId(panel_id));
            } else {
                state.blur_all_list_filters(None);
                state.run_panel_action(PanelId(panel_id), &action_id);
            }
        }
        CoreCommand::OpenNavTarget {
            panel_id,
            kind,
            arg,
            label,
            as_preview,
        } => {
            state.open_child_from(
                PanelId(panel_id),
                NavTarget::new(kind, arg, label),
                as_preview,
            );
        }
        CoreCommand::FocusPanel { panel_id } => {
            state.focus_panel(PanelId(panel_id));
        }
        CoreCommand::FocusMainIndex { index } => {
            if let Some(&pid) = state.current_locus().main.panels.get(index) {
                state.focus_panel(pid);
            }
        }
        CoreCommand::FocusMainRegion => {
            if let Some(pid) = state.current_locus().main.focused_panel() {
                state.focus_panel(pid);
            }
        }
        CoreCommand::FocusSidebarRegion => {
            state.focus_sidebar();
        }
        CoreCommand::ToggleSidebar => {
            state.toggle_sidebar();
        }
        CoreCommand::SetSidebarOpen { open, focus } => {
            state.set_sidebar_open(open);
            if open && focus {
                state.focus_sidebar();
            }
        }
        CoreCommand::SelectSidebarHierarchy { index } => {
            state.activate_sidebar_index(index);
        }
        CoreCommand::SidebarBack => {
            if let Some(info) = state.sidebar_view_info()
                && let Some((parent_id, _)) = info.left_parent
            {
                state.focus_panel(parent_id);
            }
        }
        CoreCommand::FocusSidebarDepth { index } => {
            state.focus_sidebar_depth(index);
        }
        CoreCommand::SidebarForward => {
            if let Some(info) = state.sidebar_view_info()
                && let Some((child_id, _)) = info.right_child
            {
                state.focus_panel(child_id);
            }
        }
        CoreCommand::MoveFocusedToSidebar => {
            state.overlay = OverlayMode::None;
            if let Some(fid) = state.focused_panel_id() {
                state.move_panel_to_current_sidebar(fid);
            }
        }
        CoreCommand::MoveSidebarToMain => {
            state.overlay = OverlayMode::None;
            if let Some(pid) = state
                .current_locus()
                .active_sidebar_hierarchy()
                .and_then(|h| h.root())
            {
                state.move_panel_to_current_main(pid);
            }
        }
        CoreCommand::ExtractFocusedToNewLocus => {
            state.overlay = OverlayMode::None;
            if let Some(fid) = state.focused_panel_id() {
                state.extract_panel_to_new_locus(fid);
            }
        }
        CoreCommand::ClosePanel { panel_id } => {
            state.close_panel(PanelId(panel_id));
        }
        CoreCommand::RelocatePanel {
            panel_id,
            destination,
            target_locus_id,
        } => {
            let dest = match destination {
                RelocateDestination::LocusMain => {
                    target_locus_id.map(|id| DropDestination::LocusMain(LocusId(id)))
                }
                RelocateDestination::LocusSidebar => {
                    target_locus_id.map(|id| DropDestination::LocusSidebar(LocusId(id)))
                }
                RelocateDestination::NewLocus => Some(DropDestination::NewLocus),
            };
            if let Some(dest) = dest {
                state.relocate_panel(PanelId(panel_id), dest);
            }
        }
        CoreCommand::ToggleOverview => {
            state.toggle_overview();
        }
        CoreCommand::SetOverviewOpen { open } => {
            state.blur_all_list_filters(None);
            state.overview_open = open;
            if open {
                state.overlay = OverlayMode::None;
            }
        }
        CoreCommand::SwitchLocusIndex { index } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_locus_index(index);
        }
        CoreCommand::SwitchLocusById { locus_id } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_locus_by_id(LocusId(locus_id));
        }
        CoreCommand::SwitchToRecentLocus => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_to_recent_locus();
        }
        CoreCommand::StepActiveLocus { forward } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.step_active_locus(forward);
        }
        CoreCommand::SetOverlay { mode } => {
            state.blur_all_list_filters(None);
            let next = match mode {
                OverlayTarget::None => OverlayMode::None,
                OverlayTarget::Launcher => OverlayMode::Launcher,
                OverlayTarget::History => OverlayMode::History,
                OverlayTarget::ContextInspector => OverlayMode::ContextInspector,
                OverlayTarget::Help => OverlayMode::Help,
            };
            if next != OverlayMode::None {
                state.overview_open = false;
            } else {
                state.launcher_query.clear();
                state.launcher_selected = 0;
            }
            if next == OverlayMode::Launcher {
                state.launcher_selected = 0;
            }
            state.overlay = next;
        }
        CoreCommand::SetLauncherQuery { query } => {
            state.launcher_query = query;
            state.launcher_selected = 0;
        }
        CoreCommand::LaunchTemplate {
            kind,
            arg,
            destination,
            focus_sidebar,
        } => {
            let key = PanelKey::new(kind, arg);
            match destination {
                LaunchDestination::Main => state.launch_into_main(key),
                LaunchDestination::NewLocus => state.launch_into_new_locus(key),
                LaunchDestination::Sidebar => state.launch_into_sidebar(key, focus_sidebar),
            }
        }
        CoreCommand::SwitchExistingPanel { panel_id } => {
            state.switch_to_existing_panel(PanelId(panel_id));
        }
        CoreCommand::MoveExistingToSidebar { panel_id } => {
            state.launcher_move_existing_to_sidebar(PanelId(panel_id));
        }
        CoreCommand::ExtractExistingToNewLocus { panel_id } => {
            state.overlay = OverlayMode::None;
            state.launcher_query.clear();
            state.extract_panel_to_new_locus(PanelId(panel_id));
        }
        CoreCommand::EditFocusedText { text } => {
            state.edit_focused_text(text);
        }
        CoreCommand::EditPanelText { panel_id, text } => {
            state.edit_panel_text(PanelId(panel_id), text);
        }
        CoreCommand::LocalUndo => {
            state.dispatch_local_undo();
        }
        CoreCommand::LocalRedo => {
            state.dispatch_local_redo();
        }
        CoreCommand::LocalUndoPanel { panel_id } => {
            let pid = PanelId(panel_id);
            if state.focused_panel_id() != Some(pid) {
                state.focus_panel(pid);
            }
            state.dispatch_local_undo();
        }
        CoreCommand::LocalRedoPanel { panel_id } => {
            let pid = PanelId(panel_id);
            if state.focused_panel_id() != Some(pid) {
                state.focus_panel(pid);
            }
            state.dispatch_local_redo();
        }
        CoreCommand::CopyFocusedContext => {
            state.copy_focused_context_effect();
        }
        CoreCommand::NavBack => {
            state.overlay = OverlayMode::None;
            state.nav_back();
        }
        CoreCommand::NavForward => {
            state.overlay = OverlayMode::None;
            state.nav_forward();
        }
        CoreCommand::NavJumpTo { index } => {
            state.nav_jump_to(index);
        }
        CoreCommand::TriggerGlobalAlert { alert_id } => {
            state.trigger_global_alert(alert_id);
        }
        CoreCommand::DismissGlobalAlert { alert_id } => {
            state.dismiss_global_alert(alert_id);
        }
        CoreCommand::OpenEffects { in_sidebar } => {
            state.open_effects_panel(None, in_sidebar);
        }
        CoreCommand::SimulateSyncError => {
            state.overlay = OverlayMode::None;
            state.simulate_sync_error();
        }
    }
}
