//! Action dispatchers, effect flushing, overlay commands, and switcher commit/cancel helpers.

use gpui::{ClipboardItem, Context, Window};
use superapp_core::{Effect, OverlayMode, PanelId, PanelState};

use crate::list_widget::ListWidgetEvent;
use crate::overlays::OverlayAction;
use crate::render_rich::CopiedCodeBlock;
use crate::render_ui::BlockEvent;

use super::SuperappShell;

impl SuperappShell {
    pub(super) fn form_field_value(&self, panel_id: PanelId, field_id: &str) -> Option<String> {
        match &self.state.panels.get(&panel_id)?.state {
            PanelState::MailDraft { draft, .. } => match field_id {
                "to" => Some(draft.to.clone()),
                "cc" => Some(draft.cc.clone()),
                "subject" => Some(draft.subject.clone()),
                _ => None,
            },
            PanelState::MailAccountSetup {
                token_or_client_id,
                client_secret,
                display_name,
                ..
            } => match field_id {
                "token" | "client_id" => Some(token_or_client_id.clone()),
                "client_secret" => Some(client_secret.clone()),
                "display_name" => Some(display_name.clone()),
                _ => None,
            },
            PanelState::AgentSettings { api_key_input, .. } => match field_id {
                "api_key" => Some(api_key_input.clone()),
                _ => None,
            },
            PanelState::CustomPanel { .. } => {
                Some(self.state.custom_panel_input_value(panel_id, field_id))
            }
            PanelState::SystemSync {
                device_name_input,
                relay_url_input,
                ..
            } => match field_id {
                "device_name" => Some(device_name_input.clone()),
                "relay_url" => Some(relay_url_input.clone()),
                "relay_token" | "pairing_token" => Some(
                    self.sync_secret_vault
                        .get_field_secret(panel_id.0, field_id),
                ),
                _ => None,
            },
            PanelState::CalendarDraft { draft, .. } => match field_id {
                "title" => Some(draft.form.title.clone()),
                "start" => Some(draft.form.start.clone()),
                "end" => Some(draft.form.end.clone()),
                "zone" => Some(draft.form.zone.clone()),
                "guests" => Some(draft.form.guests.clone()),
                "location" => Some(draft.form.location.clone()),
                "reminders" => Some(draft.form.reminders.clone()),
                "recurrence" => Some(draft.form.recurrence.clone()),
                _ => None,
            },
            PanelState::RssAddFeed { url_input, .. } => match field_id {
                "url" => Some(url_input.clone()),
                _ => None,
            },
            PanelState::RssImport { input, .. } => match field_id {
                "input" => Some(input.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn flush_effects(&mut self, cx: &mut Context<Self>) {
        let mut dispatched_mail_local_write = false;
        let mut dispatched_notes_local_write = false;
        let mut dispatched_rss_local_write = false;
        for (eid, eff) in self.state.effects.drain_pending_with_ids() {
            match eff {
                Effect::CopyToClipboard { text, .. } => {
                    // Any newer clipboard write anywhere in the app supersedes an earlier pending
                    // async terminal selection copy so it can never overwrite the clipboard out of order.
                    self.terminal_copy_gen = self.terminal_copy_gen.wrapping_add(1);
                    self._terminal_copy_task = None;
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                Effect::QuitApp => {
                    if !self.flush_notes_on_quit() {
                        continue;
                    }
                    self.flush_dirty_drafts_for_save(cx);
                    self.save_workspace_state_now();
                    self.workspace_saved_on_quit = true;
                    if let Some(ref engine) = self.custom_panel_engine {
                        engine.shutdown();
                    }
                    self.shutdown_files();
                    cx.quit();
                }
                Effect::OpenUrl { url } => {
                    if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
                        if let Some(payload) = superapp_mail::parse_mailto_uri(&url) {
                            self.state.open_mailto_draft(payload);
                            self.animate_camera_to_focus();
                        }
                    } else {
                        self.os_hooks.open_url(&url);
                    }
                }
                Effect::PickAttachment { panel_id, draft_id } => {
                    self.pick_attachment_async(PanelId(panel_id), draft_id, cx);
                }
                Effect::MailMoveFolder { .. }
                | Effect::MailSetFlags { .. }
                | Effect::MailPermanentDelete { .. }
                | Effect::MailSaveDraft { .. }
                | Effect::MailDiscardDraft { .. }
                | Effect::MailQueueSend { .. }
                | Effect::MailCancelSend { .. }
                | Effect::MailSync { .. }
                | Effect::MailUnsubscribe { .. }
                | Effect::MailDownloadAttachment { .. }
                | Effect::MailEnsureDraftAttachments { .. }
                | Effect::MailPrepareDraft { .. }
                | Effect::MailOpenOriginalHtml { .. }
                | Effect::MailFetchImages { .. }
                | Effect::MailLoadThread { .. }
                | Effect::MailAddFastmailAccount { .. }
                | Effect::MailStartGmailOAuth { .. }
                | Effect::MailDisconnectAccount { .. }
                | Effect::AccountStartGoogleOAuth { .. }
                | Effect::AccountSetServices { .. }
                | Effect::AccountDisconnect { .. } => {
                    if matches!(
                        eff,
                        Effect::MailMoveFolder { .. }
                            | Effect::MailSetFlags { .. }
                            | Effect::MailDiscardDraft { .. }
                    ) {
                        dispatched_mail_local_write = true;
                    }
                    if let Some(ref engine) = self.mail_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::CalendarSync { .. }
                | Effect::CalendarEnsureRange { .. }
                | Effect::CalendarSetSourceVisible { .. }
                | Effect::CalendarSaveDraft { .. }
                | Effect::CalendarConvertDraftZone { .. }
                | Effect::CalendarDiscardDraft { .. }
                | Effect::CalendarCommitDraft { .. }
                | Effect::CalendarQuickReschedule { .. }
                | Effect::CalendarDeleteEvent { .. }
                | Effect::CalendarRespond { .. }
                | Effect::CalendarRetryOp { .. }
                | Effect::CalendarDismissDraftError { .. }
                | Effect::CalendarCheckAvailability { .. } => {
                    if let Some(ref engine) = self.calendar_engine {
                        engine.enqueue_effect(Some(eid), eff);
                    }
                }
                Effect::AgentCoreActionResult { .. } => {
                    if let Some(agent_engine) = self.agent_engine.clone() {
                        let mail_fence = dispatched_mail_local_write
                            .then(|| self.mail_engine.clone())
                            .flatten();
                        let notes_fence = dispatched_notes_local_write
                            .then(|| self.notes_engine.clone())
                            .flatten();
                        let rss_fence = dispatched_rss_local_write
                            .then(|| self.rss_engine.clone())
                            .flatten();
                        let finish = move |flush_res: Result<(), String>| {
                            let final_eff = match (eff, flush_res) {
                                (
                                    Effect::AgentCoreActionResult {
                                        call_id,
                                        summary_label,
                                        ..
                                    },
                                    Err(err),
                                ) => {
                                    let escaped = err
                                        .replace('\\', "\\\\")
                                        .replace('"', "\\\"")
                                        .replace('\n', "\\n")
                                        .replace('\r', "");
                                    Effect::AgentCoreActionResult {
                                        call_id,
                                        ok: false,
                                        output_json: format!(
                                            "{{\"error\":\"Pending local Notes edits failed to flush: {escaped}\"}}"
                                        ),
                                        summary_label,
                                        draft_to_persist: None,
                                        calendar_draft_to_persist: None,
                                        calendar_draft_to_discard: None,
                                    }
                                }
                                (other, _) => other,
                            };
                            agent_engine.dispatch_effect(Some(eid), final_eff);
                        };
                        let run_rss = move |flush_res: Result<(), String>| {
                            if let Some(r) = rss_fence {
                                r.after_local_writes_cb(move || finish(flush_res));
                            } else {
                                finish(flush_res);
                            }
                        };
                        match (mail_fence, notes_fence) {
                            (Some(m), Some(n)) => m.after_local_writes(move || {
                                n.after_local_writes(run_rss);
                            }),
                            (Some(m), None) => m.after_local_writes(move || run_rss(Ok(()))),
                            (None, Some(n)) => n.after_local_writes(run_rss),
                            (None, None) => run_rss(Ok(())),
                        }
                    }
                }
                Effect::RssQueryArticles { .. }
                | Effect::RssLoadArticle { .. }
                | Effect::RssMarkSeen { .. }
                | Effect::RssSubscribe { .. }
                | Effect::RssSetFeedsSubscribed { .. }
                | Effect::RssImportOpml { .. }
                | Effect::RssRefresh { .. } => {
                    if matches!(
                        eff,
                        Effect::RssMarkSeen { .. }
                            | Effect::RssSetFeedsSubscribed { .. }
                            | Effect::RssSubscribe { .. }
                            | Effect::RssImportOpml { .. }
                    ) {
                        dispatched_rss_local_write = true;
                    }
                    if let Some(ref engine) = self.rss_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::AgentSendMessage { .. }
                | Effect::AgentStopRun { .. }
                | Effect::AgentRetryRun { .. }
                | Effect::AgentContinueRun { .. }
                | Effect::AgentContinueHere { .. }
                | Effect::AgentResolveApproval { .. }
                | Effect::AgentSetChatModel { .. }
                | Effect::AgentDeleteChats { .. }
                | Effect::AgentLoadChat { .. }
                | Effect::AgentSaveSettings { .. }
                | Effect::AgentClearApiKey => {
                    if let Some(ref engine) = self.agent_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    } else if matches!(
                        eff,
                        Effect::AgentSaveSettings { .. } | Effect::AgentClearApiKey
                    ) {
                        self.state.apply_agent_effect_outcome(
                            Some(eid),
                            false,
                            "Agent engine is not running (check superapp.db schema version)".into(),
                        );
                    }
                }
                Effect::SqlLoadTablePage {
                    panel_id,
                    request_id,
                    table_name,
                    offset,
                    limit,
                    order_by,
                    order_desc,
                    filter_text,
                } => {
                    self.load_sql_table_page_async(
                        superapp_storage::SqlPageRequest {
                            panel_id,
                            request_id,
                            table_name,
                            offset,
                            limit,
                            order_by,
                            order_desc,
                            filter_text,
                            cancel: None,
                        },
                        cx,
                    );
                }
                Effect::SqlLoadRowDetail {
                    table_name,
                    row_key,
                    request_id,
                    locator,
                } => {
                    self.load_sql_row_detail_async(
                        superapp_storage::SqlRowDetailRequest {
                            table_name,
                            row_key,
                            request_id,
                            locator,
                        },
                        cx,
                    );
                }
                Effect::CustomPanelCoreActionResult { .. } => {
                    if let Some(cp_engine) = self.custom_panel_engine.clone() {
                        let mail_fence = dispatched_mail_local_write
                            .then(|| self.mail_engine.clone())
                            .flatten();
                        let notes_fence = dispatched_notes_local_write
                            .then(|| self.notes_engine.clone())
                            .flatten();
                        let rss_fence = dispatched_rss_local_write
                            .then(|| self.rss_engine.clone())
                            .flatten();
                        let finish = move |flush_res: Result<(), String>| {
                            let final_eff = match (eff, flush_res) {
                                (
                                    Effect::CustomPanelCoreActionResult { request_id, .. },
                                    Err(err),
                                ) => {
                                    let escaped = err
                                        .replace('\\', "\\\\")
                                        .replace('"', "\\\"")
                                        .replace('\n', "\\n")
                                        .replace('\r', "");
                                    Effect::CustomPanelCoreActionResult {
                                        request_id,
                                        ok: false,
                                        output_json: format!(
                                            "{{\"error\":\"Pending local Notes edits failed to flush: {escaped}\"}}"
                                        ),
                                    }
                                }
                                (other, _) => other,
                            };
                            cp_engine.dispatch_effect(Some(eid), final_eff);
                        };
                        let run_rss = move |flush_res: Result<(), String>| {
                            if let Some(r) = rss_fence {
                                r.after_local_writes_cb(move || finish(flush_res));
                            } else {
                                finish(flush_res);
                            }
                        };
                        match (mail_fence, notes_fence) {
                            (Some(m), Some(n)) => m.after_local_writes(move || {
                                n.after_local_writes(run_rss);
                            }),
                            (Some(m), None) => m.after_local_writes(move || run_rss(Ok(()))),
                            (None, Some(n)) => n.after_local_writes(run_rss),
                            (None, None) => run_rss(Ok(())),
                        }
                    }
                }
                Effect::CustomPanelEvent { .. }
                | Effect::CustomPanelAction { .. }
                | Effect::CustomPanelReload { .. }
                | Effect::CustomPanelSetEnabled { .. }
                | Effect::CustomPanelRollback { .. }
                | Effect::CustomPanelDelete { .. } => {
                    if let Some(ref engine) = self.custom_panel_engine {
                        engine.dispatch_effect(Some(eid), eff);
                    }
                }
                Effect::SyncNow
                | Effect::SyncCreateAccount { .. }
                | Effect::SyncPreviewJoin { .. }
                | Effect::SyncConfirmJoin { .. }
                | Effect::SyncDisconnect
                | Effect::SyncSaveDeviceName { .. }
                | Effect::SyncCopyPairingToken
                | Effect::SyncRotateKey { .. }
                | Effect::SyncRetryQuarantined
                | Effect::SyncShareLocalChat { .. }
                | Effect::SyncImportRebaseBuffer
                | Effect::SyncDiscardRebaseBuffer => {
                    self.dispatch_sync_effect(eid, eff, cx);
                }
                Effect::NotesCreate { .. }
                | Effect::NotesLoad { .. }
                | Effect::NotesSaveBody { .. }
                | Effect::NotesFlush { .. }
                | Effect::NotesUpdateConflict { .. }
                | Effect::NotesDiscardConflict { .. }
                | Effect::NotesTrash { .. }
                | Effect::NotesRestore { .. }
                | Effect::NotesPermanentDelete { .. }
                | Effect::NotesEmptyTrash { .. }
                | Effect::NotesSearch { .. } => {
                    if matches!(
                        eff,
                        Effect::NotesCreate { .. }
                            | Effect::NotesSaveBody { .. }
                            | Effect::NotesUpdateConflict { .. }
                            | Effect::NotesDiscardConflict { .. }
                            | Effect::NotesTrash { .. }
                            | Effect::NotesRestore { .. }
                            | Effect::NotesPermanentDelete { .. }
                            | Effect::NotesEmptyTrash { .. }
                    ) {
                        dispatched_notes_local_write = true;
                    }
                    self.dispatch_notes_effect(eid, eff);
                }
                Effect::TerminalClear { .. }
                | Effect::TerminalRestart { .. }
                | Effect::TerminalClose { .. } => {
                    self.dispatch_terminal_effect(&eff);
                }
                Effect::FilesListDir { .. }
                | Effect::FilesLoadCard { .. }
                | Effect::FilesCompletePath { .. }
                | Effect::FilesResolveGoTo { .. }
                | Effect::FilesClosePdfDoc { .. }
                | Effect::FilesRunOp { .. }
                | Effect::FilesCancelRun { .. }
                | Effect::FilesUndo { .. }
                | Effect::FilesRedo { .. }
                | Effect::FilesOpenOs { .. }
                | Effect::FilesWatchDirs { .. }
                | Effect::FilesMediaControl { .. }
                | Effect::FilesPdfCopyText { .. }
                | Effect::FilesAttachPathsToDraft { .. }
                | Effect::FilesRequestStoragePermission => {
                    self.handle_files_effect(eff, cx);
                }
                Effect::CustomPanelAudit { .. }
                | Effect::SendMail { .. }
                | Effect::ArchiveThreads { .. }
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
        let now_ms = self.now_ms(cx);
        self.state.note_user_interaction(now_ms);
        self.refresh_calendar_clock();
        window.focus(&self.focus_handle);
        match event {
            BlockEvent::List(lv) => match lv {
                ListWidgetEvent::FocusFilter {
                    panel_id,
                    list_id,
                    generation,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.editing_panel = None;
                    self.selection.borrow_mut().clear();
                    self.state.focus_list_filter(panel_id);
                    self.last_filter_focused_panel = Some(panel_id);
                    if let Some(ft) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.list_state())
                        .map(|l| l.filter_text.as_str())
                    {
                        self.filter_cursor.borrow_mut().move_to_end(ft);
                    }
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::FocusFilterAtCaret {
                    panel_id,
                    list_id,
                    generation,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.editing_panel = None;
                    self.selection.borrow_mut().clear();
                    self.state.focus_list_filter(panel_id);
                    self.last_filter_focused_panel = Some(panel_id);
                    if let Some(ft) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.list_state())
                        .map(|l| l.filter_text.as_str())
                    {
                        self.filter_cursor.borrow_mut().clamp(ft);
                    }
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::ClearFilter {
                    panel_id,
                    list_id,
                    generation,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.state.list_filter_clear(panel_id);
                    self.filter_cursor.borrow_mut().move_to_end("");
                    self.reset_list_scroll(panel_id);
                    self.refresh_mail_fts(panel_id);
                    self.refresh_calendar_fts(panel_id);
                }
                ListWidgetEvent::InsertTag {
                    panel_id,
                    list_id,
                    generation,
                    tag,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.editing_panel = None;
                    self.selection.borrow_mut().clear();
                    self.state.list_filter_insert_tag(panel_id, &tag);
                    self.reset_list_scroll(panel_id);
                    self.refresh_mail_fts(panel_id);
                    self.refresh_calendar_fts(panel_id);
                    self.last_filter_focused_panel = Some(panel_id);
                    if let Some(ft) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.list_state())
                        .map(|l| l.filter_text.as_str())
                    {
                        self.filter_cursor.borrow_mut().move_to_end(ft);
                    }
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::AcceptAutocomplete {
                    panel_id,
                    list_id,
                    generation,
                    index,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.state.list_autocomplete_accept(panel_id, Some(index));
                    self.reset_list_scroll(panel_id);
                    if let Some(ft) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.list_state())
                        .map(|l| l.filter_text.as_str())
                    {
                        self.filter_cursor.borrow_mut().move_to_end(ft);
                    }
                }
                ListWidgetEvent::ClickRow {
                    panel_id,
                    list_id,
                    generation,
                    row_key,
                    shift_range,
                    cmd_toggle,
                    open_focused,
                } => {
                    self.editing_panel = None;
                    self.state.blur_focused_list_filter();
                    self.state.click_listview_row_in_list(
                        panel_id,
                        Some(&list_id),
                        (generation > 0).then_some(generation),
                        &row_key,
                        shift_range,
                        cmd_toggle,
                        open_focused,
                    );
                    self.animate_camera_to_focus();
                }
                ListWidgetEvent::ToggleMark {
                    panel_id,
                    list_id,
                    generation,
                    row_key,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
                    self.editing_panel = None;
                    self.state.toggle_listview_mark_key(panel_id, &row_key);
                }
                ListWidgetEvent::ClearMarks {
                    panel_id,
                    list_id,
                    generation,
                } => {
                    if !self.state.activate_custom_panel_list(
                        panel_id,
                        &list_id,
                        (generation > 0).then_some(generation),
                    ) {
                        return;
                    }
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
                self.active_form_field = None;
                self.selection.borrow_mut().clear();
                self.state.focus_panel(panel_id);
                if self
                    .state
                    .panels
                    .get(&panel_id)
                    .is_some_and(|p| p.is_editable())
                {
                    self.editing_panel = Some(panel_id);
                    if let Some(text) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.editor_text())
                    {
                        self.editor_cursor.borrow_mut().move_to_end(text);
                    }
                }
                self.animate_camera_to_focus();
            }
            BlockEvent::FocusEditorAtCaret { panel_id } => {
                self.active_form_field = None;
                self.selection.borrow_mut().clear();
                self.state.focus_panel(panel_id);
                if self
                    .state
                    .panels
                    .get(&panel_id)
                    .is_some_and(|p| p.is_editable())
                {
                    self.editing_panel = Some(panel_id);
                    if let Some(text) = self
                        .state
                        .panels
                        .get(&panel_id)
                        .and_then(|p| p.editor_text())
                    {
                        self.editor_cursor.borrow_mut().clamp(text);
                    }
                }
                self.animate_camera_to_focus();
            }
            BlockEvent::FocusFormField {
                panel_id,
                field_id,
                custom_generation,
            } => {
                self.editing_panel = None;
                self.selection.borrow_mut().clear();
                self.state.focus_panel(panel_id);
                if let Some(val) = self.form_field_value(panel_id, &field_id) {
                    self.active_form_field = Some((panel_id, field_id));
                    self.active_custom_input_gen = (custom_generation > 0).then_some(custom_generation);
                    self.form_cursor.borrow_mut().move_to_end(&val);
                }
                self.animate_camera_to_focus();
            }
            BlockEvent::FocusFormFieldAtCaret {
                panel_id,
                field_id,
                custom_generation,
            } => {
                self.editing_panel = None;
                self.selection.borrow_mut().clear();
                self.state.focus_panel(panel_id);
                if let Some(val) = self.form_field_value(panel_id, &field_id) {
                    self.active_form_field = Some((panel_id, field_id));
                    self.active_custom_input_gen = (custom_generation > 0).then_some(custom_generation);
                    self.form_cursor.borrow_mut().clamp(&val);
                }
                self.animate_camera_to_focus();
            }
            BlockEvent::SelectFormOption {
                panel_id,
                field_id,
                value,
            } => {
                self.active_form_field = None;
                self.editing_panel = None;
                if self
                    .state
                    .select_panel_form_option(panel_id, &field_id, &value)
                {
                    let now_ms = self.now_ms(cx);
                    self.state.note_draft_edited(now_ms);
                }
            }
            BlockEvent::ToggleFormField { panel_id, field_id } => {
                self.active_form_field = None;
                self.editing_panel = None;
                if self.state.toggle_panel_form_field(panel_id, &field_id) {
                    let now_ms = self.now_ms(cx);
                    self.state.note_draft_edited(now_ms);
                }
            }
            BlockEvent::AcceptFormSuggestion {
                panel_id,
                field_id,
                value,
            } => {
                let current = self.form_field_value(panel_id, &field_id).unwrap_or_default();
                let is_csv_field = matches!(field_id.as_str(), "to" | "cc" | "guests" | "reminders");
                let next = if !is_csv_field {
                    value
                } else if let Some((head, tail)) = current.rsplit_once(',') {
                    let opt = if field_id == "guests" && tail.trim_start().starts_with('?') {
                        "?"
                    } else {
                        ""
                    };
                    format!("{}, {opt}{value}, ", head.trim_end())
                } else {
                    let opt = if field_id == "guests" && current.trim_start().starts_with('?') {
                        "?"
                    } else {
                        ""
                    };
                    format!("{opt}{value}, ")
                };
                if self
                    .state
                    .set_panel_form_field(panel_id, &field_id, next.clone())
                {
                    self.form_cursor.borrow_mut().move_to_end(&next);
                    let now_ms = self.now_ms(cx);
                    self.state.note_draft_edited(now_ms);
                }
            }
            BlockEvent::RemoveDraftAttachment {
                panel_id,
                attachment_id,
            } => {
                if self
                    .state
                    .remove_draft_attachment(panel_id, &attachment_id)
                {
                    let now_ms = self.now_ms(cx);
                    self.state.note_draft_edited(now_ms);
                }
            }
            BlockEvent::ToggleFeedEntry {
                panel_id,
                message_id,
            } => {
                self.state.focus_panel(panel_id);
                self.state.toggle_thread_message(panel_id, &message_id);
            }
            BlockEvent::ToggleRichQuote {
                panel_id,
                quote_key,
            } => {
                self.state.focus_panel(panel_id);
                self.state.toggle_thread_quote(panel_id, &quote_key);
            }
            BlockEvent::OpenExternalUrl { panel_id, url } => {
                if self.state.open_link_from_panel(Some(panel_id), url) {
                    self.active_form_field = None;
                    self.editing_panel = None;
                    self.animate_camera_to_focus();
                } else if self.deferred_camera_pan {
                    self.animate_camera_to_focus();
                }
            }
            BlockEvent::ClickAttachment {
                panel_id,
                message_id,
                attachment_id,
            } => {
                self.state
                    .request_attachment_download(panel_id, &message_id, &attachment_id);
            }
            BlockEvent::TriggerPanelAction {
                panel_id,
                action_id,
            } => {
                if action_id == "notes.toggle_mode" {
                    self.toggle_note_mode_for_panel(panel_id);
                    self.animate_camera_to_focus();
                    return;
                }
                if matches!(
                    action_id.as_str(),
                    "draft.discard" | "cal_draft.discard" | "cal_draft.save"
                ) || action_id.starts_with("thread.discard_draft")
                {
                    self.active_form_field = None;
                    self.editing_panel = None;
                }
                if matches!(
                    action_id.as_str(),
                    "sync.cancel_join_preview" | "sync.confirm_disconnect"
                ) {
                    self.sync_secret_vault.clear_panel(panel_id.0);
                }
                if action_id == "terminal.find" {
                    self.open_terminal_find_bar(panel_id);
                } else {
                    self.state.run_panel_action(panel_id, &action_id);
                    if action_id == "cal.new_event"
                        && let Some(draft_pid) = self.state.focused_panel_id()
                        && matches!(
                            self.state.panels.get(&draft_pid).map(|p| &p.state),
                            Some(superapp_core::PanelState::CalendarDraft { .. })
                        )
                    {
                        self.active_form_field = Some((draft_pid, "title".into()));
                        let title_val = self
                            .form_field_value(draft_pid, "title")
                            .unwrap_or_default();
                        self.form_cursor.borrow_mut().move_to_end(&title_val);
                    }
                    self.animate_camera_to_focus();
                }
            }
            BlockEvent::InspectLivePill { key } => {
                self.refresh_all_terminal_context_excerpts();
                self.editing_panel = None;
                self.active_form_field = None;
                Self::scroll_handle_to_top(&self.context_scroll);
                self.state.inspect_live_pill_context(&key);
                // Evaluate the exact `<panel>` SQL preview OFF the UI thread with a generation
                // guard so slow queries never block input and late results never overwrite another inspector!
                self.inspect_preview_gen = self.inspect_preview_gen.wrapping_add(1);
                let expected_gen = self.inspect_preview_gen;
                if let Some(ref eng) = self.agent_engine {
                    let db_path = eng.db_path().to_path_buf();
                    let notes_eng = self.notes_engine.clone();
                    let send_pill = self.state.capture_send_pill(&key);
                    let expected_key = key.clone();
                    let bg = cx.background_executor().spawn(async move {
                        if let Some(notes) = notes_eng {
                            let _ = notes.flush_blocking(std::time::Duration::from_secs(2));
                        }
                        superapp_agents::freeze_context_pill(&db_path, &send_pill)
                            .rendered_markdown
                    });
                    self._inspect_preview_task = Some(cx.spawn(async move |this, cx| {
                        let md = bg.await;
                        let _ = this.update(cx, |shell, cx| {
                            if shell.inspect_preview_gen == expected_gen
                                && shell.state.overlay == OverlayMode::ContextInspector
                                && shell
                                    .state
                                    .inspected_context
                                    .as_ref()
                                    .is_some_and(|c| !c.is_frozen && c.key == expected_key)
                            {
                                shell.state.set_inspected_context_markdown(md);
                                shell.notify_ui_only_changed(cx);
                            }
                        });
                    }));
                }
            }
            BlockEvent::InspectFrozenPill { pill } => {
                self.inspect_preview_gen = self.inspect_preview_gen.wrapping_add(1);
                self.editing_panel = None;
                self.active_form_field = None;
                Self::scroll_handle_to_top(&self.context_scroll);
                self.state.inspect_frozen_pill_context(pill);
            }
            BlockEvent::RemoveComposerPill { panel_id, index } => {
                self.state.focus_panel(panel_id);
                self.state.remove_composer_pill(panel_id, index);
            }
            BlockEvent::ToggleComposerPicker { panel_id } => {
                self.state.focus_panel(panel_id);
                self.state.toggle_composer_picker(panel_id, None);
            }
            BlockEvent::SelectComposerPicker { panel_id, index } => {
                self.state.focus_panel(panel_id);
                if self.state.confirm_composer_picker(panel_id, Some(index)) {
                    self.editing_panel = Some(panel_id);
                }
            }
            BlockEvent::SelectAgentModel { panel_id, model_id } => {
                self.state.focus_panel(panel_id);
                self.state.set_agent_chat_model(panel_id, model_id);
            }
            BlockEvent::SendAgentComposer { panel_id } => {
                self.refresh_all_terminal_context_excerpts();
                self.state.focus_panel(panel_id);
                if self.state.send_agent_composer(panel_id) {
                    self.editor_cursor.borrow_mut().move_to_end("");
                    self.scroll_focused_panel_edge(true);
                }
            }
            BlockEvent::ToggleAgentThinking { panel_id, turn_id } => {
                self.state.focus_panel(panel_id);
                self.state.toggle_agent_thinking(panel_id, &turn_id);
            }
            BlockEvent::ToggleAgentCall { panel_id, call_id } => {
                self.state.focus_panel(panel_id);
                self.state.toggle_agent_call_card(panel_id, &call_id);
            }
            BlockEvent::ResolveAgentApproval {
                chat_id,
                run_id,
                call_id,
                allow,
            } => {
                self.state
                    .resolve_agent_approval(chat_id, run_id, call_id, allow);
            }
            BlockEvent::CustomPanelCallback {
                panel_id,
                generation,
                callback_id,
                payload_json,
            } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.active_custom_input_gen = None;
                self.state.focus_panel(panel_id);
                self.state.dispatch_custom_panel_event(
                    panel_id,
                    generation,
                    callback_id,
                    payload_json,
                );
            }
            BlockEvent::TerminalFocusGrid { panel_id } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state.terminal_blur_find(panel_id);
            }
            BlockEvent::TerminalFocusFind { panel_id } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state.terminal_focus_find(panel_id);
                // Preserve `terminal_find_cursor` placed by `EditableText::mouse_down` so click
                // positioning, double-click word select, and drag-select work naturally.
                if let Some(q) = self.state.terminal_find_query(panel_id) {
                    self.terminal_find_cursor.borrow_mut().clamp(q);
                }
            }
            BlockEvent::TerminalFindStep { panel_id, older } => {
                self.state.focus_panel(panel_id);
                if let Some(superapp_core::PanelState::Terminal { session_id, .. }) =
                    self.state.panels.get(&panel_id).map(|p| &p.state)
                    && let Some(sess) = self.terminal_session_for(session_id)
                {
                    sess.find_step(older);
                }
            }
            BlockEvent::TerminalCloseFind { panel_id } => {
                if let Some(sid) = self.state.terminal_close_find(panel_id)
                    && let Some(sess) = self.terminal_session_for(&sid)
                {
                    sess.find_clear();
                }
            }
            BlockEvent::CalendarSelectEvent { panel_id, event_id } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state
                    .calendar_grid_select_event(panel_id, &event_id, false);
                self.animate_camera_to_focus();
            }
            BlockEvent::CalendarSelectDate { panel_id, date } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state
                    .calendar_month_select_date(panel_id, &date, false);
                self.animate_camera_to_focus();
            }
            BlockEvent::CalendarGridDragCreate {
                panel_id,
                date,
                start_min,
                end_min,
            } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                if self
                    .state
                    .calendar_grid_drag_create(panel_id, &date, start_min, end_min)
                    && let Some(draft_pid) = self.state.focused_panel_id()
                    && matches!(
                        self.state.panels.get(&draft_pid).map(|p| &p.state),
                        Some(superapp_core::PanelState::CalendarDraft { .. })
                    )
                {
                    // Immediately focus the TITLE input so the user can type & press ⌘⏎ right away!
                    self.active_form_field = Some((draft_pid, "title".into()));
                    let title_val = self
                        .form_field_value(draft_pid, "title")
                        .unwrap_or_default();
                    self.form_cursor.borrow_mut().move_to_end(&title_val);
                }
                self.animate_camera_to_focus();
            }
            BlockEvent::CalendarGridDragReschedule {
                panel_id,
                event_id,
                new_date,
                new_start_min,
                new_end_min,
            } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state.calendar_grid_drag_reschedule(
                    panel_id,
                    &event_id,
                    &new_date,
                    new_start_min,
                    new_end_min,
                );
                self.animate_camera_to_focus();
            }
            BlockEvent::CalendarTracksSelectSlot {
                panel_id,
                start_min,
                duration_mins: _,
            } => {
                self.state.focus_panel(panel_id);
                self.state.calendar_tracks_select_slot(panel_id, start_min);
            }
            BlockEvent::CalendarFocusFilter { panel_id } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                if let Some(p) = self.state.panels.get_mut(&panel_id) {
                    match &mut p.state {
                        PanelState::CalendarGrid {
                            filter_focused,
                            filter_text,
                            ..
                        }
                        | PanelState::CalendarMonth {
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
            }
            BlockEvent::CalendarClearFilter { panel_id } => {
                self.state.set_calendar_filter_text(panel_id, String::new());
                self.refresh_calendar_fts(panel_id);
            }
            BlockEvent::MediaTogglePlay {
                panel_id,
                media_id,
                kind,
                src_url,
                muted,
                looping,
                autoplay,
            } => {
                self.state.focus_panel(panel_id);
                let key = crate::media_player::MediaKey::new(panel_id, media_id);
                let interactive = !self.media.is_muted(&key, muted);
                self.toggle_media_playback(
                    crate::media_player::MediaSpec {
                        key,
                        kind,
                        src_url,
                        muted,
                        looping,
                        autoplay,
                    },
                    interactive,
                    cx,
                );
                return;
            }
            BlockEvent::FilesNavigateCrumb { panel_id, path } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
                self.state.files_navigate_dir(panel_id, path);
                self.animate_camera_to_focus();
            }
            BlockEvent::FilesFocusPathBar { panel_id } => {
                self.editing_panel = None;
                self.active_form_field = None;
                self.state.focus_panel(panel_id);
            }
            BlockEvent::FilesAcceptPathCompletion { panel_id, index } => {
                self.state.focus_panel(panel_id);
                self.state
                    .files_accept_path_completion(panel_id, Some(index));
                if let Some(superapp_core::PanelState::FilesDir {
                    path_bar: superapp_core::PathBarMode::GoTo { input, .. },
                    ..
                }) = self.state.panels.get(&panel_id).map(|p| &p.state)
                {
                    self.path_bar_cursor.borrow_mut().move_to_end(input);
                }
            }
            BlockEvent::FilesSubmitPathBar { panel_id } => {
                self.state.focus_panel(panel_id);
                self.state.files_submit_path_bar(panel_id);
                self.animate_camera_to_focus();
            }
            BlockEvent::FilesCancelPathBar { panel_id } => {
                self.state.focus_panel(panel_id);
                self.state.files_cancel_path_bar(panel_id);
            }
            BlockEvent::FilesPdfSelectPage {
                panel_id,
                page_index,
            } => {
                self.state.focus_panel(panel_id);
                self.state.files_set_pdf_page(panel_id, page_index);
            }
            BlockEvent::FilesPdfPointerDown {
                panel_id,
                doc_id,
                page_index,
                nx,
                ny,
                shift,
                click_count,
            } => {
                self.handle_files_pdf_pointer_down(
                    panel_id,
                    doc_id,
                    page_index,
                    nx,
                    ny,
                    shift,
                    click_count,
                    cx,
                );
            }
            BlockEvent::FilesPdfPointerUp {
                panel_id,
                doc_id,
                page_index,
                nx,
                ny,
            } => {
                self.handle_files_pdf_pointer_up(panel_id, doc_id, page_index, nx, ny, cx);
            }
            BlockEvent::FilesSeekMedia {
                panel_id,
                position_ms,
            } => {
                self.state.focus_panel(panel_id);
                self.state.files_seek_media(panel_id, position_ms);
            }
            BlockEvent::FilesMediaScrubStart {
                panel_id,
                track_left_x,
                track_width,
                duration_ms,
                position_ms,
            } => {
                self.start_media_scrub(
                    panel_id,
                    track_left_x,
                    track_width,
                    duration_ms,
                    position_ms,
                    cx,
                );
                return;
            }
            BlockEvent::MediaSeek {
                panel_id,
                media_id,
                fraction,
            } => {
                self.seek_media_fraction(panel_id, media_id, fraction, cx);
                return;
            }
            BlockEvent::MediaToggleMute {
                panel_id,
                media_id,
                default_muted,
            } => {
                self.toggle_media_mute(panel_id, media_id, default_muted, cx);
                return;
            }
            BlockEvent::FilesViewerToggleZoom { panel_id, x, y } => {
                self.state.focus_panel(panel_id);
                self.toggle_viewer_zoom_at(panel_id, x, y, cx);
                return;
            }
            BlockEvent::FilesImagePanStart {
                panel_id,
                start_x,
                start_y,
            } => {
                self.state.focus_panel(panel_id);
                let handle = self.viewer_cache.borrow().image_scroll_handle(panel_id.0);
                let off = handle.offset();
                self.active_image_pan = Some(super::ActiveImagePan {
                    panel_id,
                    start_x,
                    start_y,
                    origin_offset_x: f32::from(off.x),
                    origin_offset_y: f32::from(off.y),
                });
                return;
            }
            BlockEvent::PressCodeCopyButton { panel_id: _ } => {
                self.pressed_copy_button = true;
                return;
            }
            BlockEvent::CopyCodeBlock {
                panel_id: _,
                block_id,
                text,
            } => {
                self.pressed_copy_button = false;
                let raw = text.to_string();
                self.copied_code_gen = self.copied_code_gen.wrapping_add(1).max(1);
                let copy_gen = self.copied_code_gen;
                self.copied_code_block = Some(CopiedCodeBlock::new(block_id, &raw));
                self.state.emit_copy_text(raw);
                if self.deferred_camera_pan {
                    self.animate_camera_to_focus();
                }
                self._copied_code_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1500))
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        if shell.copied_code_gen == copy_gen {
                            shell.copied_code_block = None;
                            cx.notify();
                        }
                    });
                }));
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
                self.state.close_overlay();
                self.state.launcher_query.clear();
                self.help_query.clear();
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
                if let Some(inspected) = self.state.active_inspected_context() {
                    self.state.emit_copy_text(inspected.rendered_markdown);
                } else {
                    self.state.copy_focused_context_effect();
                }
            }
            OverlayAction::JumpToInspectedPanel => {
                if self.state.jump_to_inspected_panel() {
                    self.editing_panel = None;
                    self.snap_camera_to_active_locus();
                } else {
                    ui_only = true;
                }
            }
            OverlayAction::JumpHistory(idx) => {
                self.state.nav_jump_to(idx);
                self.editing_panel = None;
                self.snap_camera_to_active_locus();
            }
            OverlayAction::HistoryBack => {
                self.state.nav_back();
                self.sync_history_selection_to_cursor();
                self.snap_camera_to_active_locus();
            }
            OverlayAction::HistoryForward => {
                self.state.nav_forward();
                self.sync_history_selection_to_cursor();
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
                self.sync_history_selection_to_cursor();
                ui_only = !self.state.blur_all_list_filters(None);
            }
            OverlayAction::OpenContextInspector => {
                self.state.overview_open = false;
                self.overview_spring.set_target(0.0);
                Self::scroll_handle_to_top(&self.context_scroll);
                self.state.inspected_context = None;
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
        let rows = self.cached_launcher_rows();
        let sel = self
            .state
            .launcher_selected
            .min(rows.len().saturating_sub(1));
        if let Some(row) = rows.get(sel) {
            let item = &row.item;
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
                self.state
                    .launch_into_sidebar(item.template.key.clone(), true);
            } else if alt {
                self.state
                    .launch_into_sidebar(item.template.key.clone(), false);
            } else if shift && self.state.current_locus().main.is_empty() {
                self.state.launch_into_main(item.template.key.clone());
            } else {
                self.state.launch_into_new_locus(item.template.key.clone());
            }
            self.snap_camera_to_active_locus();
        }
    }
}
