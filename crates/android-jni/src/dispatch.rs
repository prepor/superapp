//! Applies typed Android `CoreCommand` mutations onto `ShellState`.

use std::sync::atomic::{AtomicU64, Ordering};

use superapp_core::{
    AttachmentChip, DropDestination, LocusId, NavTarget, OverlayMode, PanelId, PanelKey, ShellState,
};

use crate::command::{CoreCommand, LaunchDestination, OverlayTarget, RelocateDestination};

static NEXT_ANDROID_ATT_ID: AtomicU64 = AtomicU64::new(1);

pub fn apply_command(state: &mut ShellState, cmd: CoreCommand) {
    apply_command_at(state, cmd, 0);
}

pub fn apply_command_at(state: &mut ShellState, cmd: CoreCommand, now_ms: u64) {
    match cmd {
        CoreCommand::TapListRow {
            panel_id,
            row_key,
            open_focused,
            list_id,
            generation,
        } => {
            state.click_listview_row_in_list(
                PanelId(panel_id),
                list_id.as_deref(),
                generation.filter(|&g| g > 0),
                &row_key,
                false,
                false,
                open_focused,
            );
        }
        CoreCommand::ToggleListMark {
            panel_id,
            row_key,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
            state.toggle_listview_mark_key(PanelId(panel_id), &row_key);
        }
        CoreCommand::SetListFilter {
            panel_id,
            text,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
            state.set_list_filter_text(PanelId(panel_id), text);
        }
        CoreCommand::FocusListFilter {
            panel_id,
            focused,
            list_id,
            generation,
        } => {
            if focused {
                if let Some(lid) = list_id.as_deref()
                    && !state.activate_custom_panel_list(
                        PanelId(panel_id),
                        lid,
                        generation.filter(|&g| g > 0),
                    )
                {
                    return;
                }
                state.focus_list_filter(PanelId(panel_id));
            } else {
                state.blur_list_filter(PanelId(panel_id));
            }
        }
        CoreCommand::ClearListFilter {
            panel_id,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
            state.list_filter_clear(PanelId(panel_id));
        }
        CoreCommand::InsertListTag {
            panel_id,
            tag,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
            state.list_filter_insert_tag(PanelId(panel_id), &tag);
        }
        CoreCommand::ApplyAutocomplete {
            panel_id,
            index,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
            state.list_autocomplete_accept(PanelId(panel_id), Some(index));
        }
        CoreCommand::ClearListMarks {
            panel_id,
            list_id,
            generation,
        } => {
            if let Some(lid) = list_id.as_deref()
                && !state.activate_custom_panel_list(
                    PanelId(panel_id),
                    lid,
                    generation.filter(|&g| g > 0),
                )
            {
                return;
            }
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
            let mail_tid = (kind == "mail.thread").then(|| arg.clone());
            if let Some(ref tid) = mail_tid {
                state.note_active_thread_changed(tid);
            }
            state.open_child_from(
                PanelId(panel_id),
                NavTarget::new(kind, arg, label),
                as_preview,
            );
            if let Some(ref tid) = mail_tid {
                state.mark_thread_read(tid);
            }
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
                state.fullscreen_panel = None;
            } else {
                state.reconcile_visible_panels_hydration();
            }
        }
        CoreCommand::ToggleFullscreen => {
            state.toggle_fullscreen();
        }
        CoreCommand::TogglePanelFullscreen { panel_id } => {
            let pid = PanelId(panel_id);
            if state.active_fullscreen_panel() == Some(pid) {
                state.exit_fullscreen();
            } else {
                state.set_fullscreen(Some(pid));
            }
        }
        CoreCommand::ExitFullscreen => {
            state.exit_fullscreen();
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
                state.inspected_context = None;
            }
            if next == OverlayMode::ContextInspector {
                state.inspected_context = None;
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
        CoreCommand::EditPanelText {
            panel_id,
            text,
            selection_start,
            selection_end,
            before_selection_start,
            before_selection_end,
        } => {
            let pid = PanelId(panel_id);
            let (before_a, before_h) = {
                let prev = state
                    .panels
                    .get(&pid)
                    .and_then(|p| p.editor_text())
                    .unwrap_or("");
                (
                    before_selection_start
                        .map(|u| superapp_core::utf16_offset_to_utf8(prev, u)),
                    before_selection_end.map(|u| superapp_core::utf16_offset_to_utf8(prev, u)),
                )
            };
            let after_a = selection_start
                .map(|u| superapp_core::utf16_offset_to_utf8(&text, u))
                .unwrap_or(text.len());
            let after_h = selection_end
                .map(|u| superapp_core::utf16_offset_to_utf8(&text, u))
                .unwrap_or(after_a);
            state.edit_panel_text_with_cursor(
                pid, text, before_a, before_h, after_a, after_h, now_ms,
            );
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
        CoreCommand::CopyPanelContext { panel_id } => {
            state.copy_panel_context_effect(PanelId(panel_id));
        }
        CoreCommand::CopyText { text } => {
            state.emit_copy_text(text);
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
        CoreCommand::SetFormField {
            panel_id,
            field_id,
            value,
        } => {
            state.set_panel_form_field(PanelId(panel_id), &field_id, value);
        }
        CoreCommand::SelectFormOption {
            panel_id,
            field_id,
            value,
        } => {
            state.select_panel_form_option(PanelId(panel_id), &field_id, &value);
        }
        CoreCommand::RemoveDraftAttachment {
            panel_id,
            attachment_id,
        } => {
            state.remove_draft_attachment(PanelId(panel_id), &attachment_id);
        }
        CoreCommand::AddDraftAttachment {
            panel_id,
            draft_id,
            filename,
            mime_type,
            size_bytes,
            local_path,
        } => {
            let seq = NEXT_ANDROID_ATT_ID.fetch_add(1, Ordering::Relaxed);
            let chip = AttachmentChip {
                id: format!("android-att-{seq}"),
                filename,
                mime_type,
                size_bytes,
                downloaded: true,
                local_path: Some(local_path),
                removable: true,
            };
            state.add_draft_attachment(Some(PanelId(panel_id)), &draft_id, chip);
        }
        CoreCommand::ToggleFeedEntry {
            panel_id,
            message_id,
        } => {
            state.toggle_thread_message(PanelId(panel_id), &message_id);
        }
        CoreCommand::ToggleRichQuote {
            panel_id,
            quote_key,
        } => {
            state.toggle_thread_quote(PanelId(panel_id), &quote_key);
        }
        CoreCommand::OpenExternalUrl { url, panel_id } => {
            state.open_link_from_panel(panel_id.map(PanelId), url);
        }
        CoreCommand::ClickAttachment {
            panel_id,
            message_id,
            attachment_id,
        } => {
            state.request_attachment_download(PanelId(panel_id), &message_id, &attachment_id);
        }
        CoreCommand::OpenMailtoUri { uri } => {
            if let Some(payload) = superapp_mail::parse_mailto_uri(&uri) {
                state.open_mailto_draft(payload);
            }
        }
        CoreCommand::CompleteGmailOAuth { .. }
        | CoreCommand::PollMailEvents
        | CoreCommand::SetWindowActive { .. }
        | CoreCommand::Tick { .. } => {
            // Handled directly by `BridgeRuntime` where `MailEngine` and monotonic clock live.
        }
        CoreCommand::StartAgentChatWithFocusedPanel => {
            state.overlay = OverlayMode::None;
            state.launcher_query.clear();
            state.overview_open = false;
            state.start_agent_chat_with_focused_panel();
        }
        CoreCommand::StartAgentChatWithPanel { panel_id } => {
            let pid = PanelId(panel_id);
            if state.locate_panel(pid).is_some() && state.panels.contains_key(&pid) {
                state.overlay = OverlayMode::None;
                state.launcher_query.clear();
                state.overview_open = false;
                state.focus_panel(pid);
                state.start_agent_chat_with_focused_panel();
            }
        }
        CoreCommand::PastePanelContext {
            panel_id,
            text,
            append_if_not_context,
        } => {
            let pid = PanelId(panel_id);
            if !state.try_paste_panel_context(pid, &text) && append_if_not_context {
                let mut existing = state
                    .panels
                    .get(&pid)
                    .and_then(|p| p.editor_text())
                    .map(String::from)
                    .unwrap_or_default();
                existing.push_str(&text);
                state.edit_panel_text(pid, existing);
            }
        }
        CoreCommand::RemoveComposerPill { panel_id, index } => {
            state.remove_composer_pill(PanelId(panel_id), index);
        }
        CoreCommand::ToggleComposerPicker { panel_id, open } => {
            state.toggle_composer_picker(PanelId(panel_id), open);
        }
        CoreCommand::SetComposerPickerQuery { panel_id, query } => {
            state.set_composer_picker_query(PanelId(panel_id), query);
        }
        CoreCommand::ConfirmComposerPicker { panel_id, index } => {
            state.confirm_composer_picker(PanelId(panel_id), index);
        }
        CoreCommand::SelectAgentModel { panel_id, model_id } => {
            state.set_agent_chat_model(PanelId(panel_id), model_id);
        }
        CoreCommand::SendAgentComposer { panel_id } => {
            state.send_agent_composer(PanelId(panel_id));
        }
        CoreCommand::ToggleAgentThinking { panel_id, turn_id } => {
            state.toggle_agent_thinking(PanelId(panel_id), &turn_id);
        }
        CoreCommand::ToggleAgentCall { panel_id, call_id } => {
            state.toggle_agent_call_card(PanelId(panel_id), &call_id);
        }
        CoreCommand::ResolveAgentApproval {
            chat_id,
            run_id,
            call_id,
            allow,
        } => {
            state.resolve_agent_approval(chat_id, run_id, call_id, allow);
        }
        CoreCommand::InspectLivePill { kind, arg } => {
            state.inspect_live_pill_context(&PanelKey::new(kind, arg));
        }
        CoreCommand::InspectFrozenPill {
            kind,
            arg,
            title,
            about,
            rendered_markdown,
        } => {
            state.inspect_frozen_pill_context(superapp_core::FrozenContextPill {
                id: String::new(),
                key: PanelKey::new(kind, arg),
                title,
                about,
                rendered_markdown,
                sql_queries: Vec::new(),
            });
        }
        CoreCommand::JumpToInspectedPanel => {
            state.jump_to_inspected_panel();
        }
        CoreCommand::CopyInspectedContext => {
            if let Some(inspected) = state.active_inspected_context() {
                state.emit_copy_text(inspected.rendered_markdown);
            } else {
                state.copy_focused_context_effect();
            }
        }
        CoreCommand::CustomPanelEvent {
            panel_id,
            generation,
            callback_id,
            payload_json,
        } => {
            state.dispatch_custom_panel_event(
                PanelId(panel_id),
                generation,
                callback_id,
                payload_json,
            );
        }
        CoreCommand::SetCustomPanelInput {
            panel_id,
            generation,
            input_id,
            value,
            on_change,
        } => {
            state.set_custom_panel_input(
                PanelId(panel_id),
                generation,
                &input_id,
                value,
                on_change,
            );
        }
        CoreCommand::SubmitCustomPanelInput {
            panel_id,
            generation,
            input_id,
        } => {
            state.submit_custom_panel_input(PanelId(panel_id), generation, &input_id);
        }
        CoreCommand::SetViewportPosture { .. } => {
            // Handled directly by `BridgeRuntime` to update `CustomPanelEngine` mounts.
        }
        CoreCommand::ToggleFormField { panel_id, field_id } => {
            state.toggle_panel_form_field(PanelId(panel_id), &field_id);
        }
        CoreCommand::CalendarSelectEvent {
            panel_id,
            event_id,
            promote,
        } => {
            state.calendar_grid_select_event(PanelId(panel_id), &event_id, promote);
        }
        CoreCommand::CalendarSelectDate {
            panel_id,
            date,
            open_agenda,
        } => {
            state.calendar_month_select_date(PanelId(panel_id), &date, open_agenda);
        }
        CoreCommand::CalendarStepCursor { panel_id, delta } => {
            state.calendar_step_cursor(PanelId(panel_id), delta);
        }
        CoreCommand::CalendarGridDragCreate {
            panel_id,
            date,
            start_min,
            end_min,
        } => {
            state.calendar_grid_drag_create(PanelId(panel_id), &date, start_min, end_min);
        }
        CoreCommand::CalendarGridDragReschedule {
            panel_id,
            event_id,
            new_date,
            new_start_min,
            new_end_min,
        } => {
            state.calendar_grid_drag_reschedule(
                PanelId(panel_id),
                &event_id,
                &new_date,
                new_start_min,
                new_end_min,
            );
        }
        CoreCommand::CalendarSetFilter { panel_id, text } => {
            state.set_calendar_filter_text(PanelId(panel_id), text);
        }
        CoreCommand::CalendarTracksSelectSlot {
            panel_id,
            start_min,
        } => {
            state.calendar_tracks_select_slot(PanelId(panel_id), start_min);
        }
        CoreCommand::FilesNavigateCrumb { panel_id, path } => {
            state.files_navigate_dir(PanelId(panel_id), path);
        }
        CoreCommand::FilesSetPathBarInput { panel_id, input } => {
            state.files_set_path_bar_input(PanelId(panel_id), input);
        }
        CoreCommand::FilesStepPathCompletion { panel_id, delta } => {
            state.files_step_path_completion(PanelId(panel_id), delta);
        }
        CoreCommand::FilesAcceptPathCompletion { panel_id, index } => {
            state.files_accept_path_completion(PanelId(panel_id), index);
        }
        CoreCommand::FilesSubmitPathBar { panel_id } => {
            state.files_submit_path_bar(PanelId(panel_id));
        }
        CoreCommand::FilesCancelPathBar { panel_id } => {
            state.files_cancel_path_bar(PanelId(panel_id));
        }
        CoreCommand::FilesSetPdfPage { panel_id, page } => {
            state.files_set_pdf_page(PanelId(panel_id), page);
        }
        CoreCommand::FilesSyncPdfVisiblePage { panel_id, page } => {
            state.files_sync_pdf_visible_page(PanelId(panel_id), page);
        }
        CoreCommand::FilesPauseMediaOffscreen { panel_id } => {
            state.pause_files_media_if_panel_offscreen(PanelId(panel_id));
        }
        CoreCommand::FilesSeekMedia {
            panel_id,
            position_ms,
        } => {
            state.files_seek_media(PanelId(panel_id), position_ms);
        }
        CoreCommand::FilesMediaProgress {
            panel_id,
            playing,
            position_ms,
            duration_ms,
            aspect_w,
            aspect_h,
            error,
        } => {
            let aspect = match (aspect_w, aspect_h) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
                _ => None,
            };
            state.apply_files_media_progress(
                PanelId(panel_id),
                playing,
                position_ms,
                duration_ms,
                aspect,
                error,
            );
        }
        CoreCommand::FilesStoragePermissionChanged { granted } => {
            state.set_files_storage_permission(granted);
        }
        CoreCommand::FilesDropPaths { panel_id, paths } => {
            state.handle_external_files_dropped(PanelId(panel_id), paths);
        }
        CoreCommand::SaveWorkspaceState { .. } | CoreCommand::ConsumeRestoredScroll { .. } => {}
    }
}
