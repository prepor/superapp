//! Live `superapp-notes` runtime host integration for the macOS GPUI desktop shell:
//! - Purely async `smol::channel` `NotesEvent` wakeup bridge (0% idle CPU, safe in `VisualTestContext`).
//! - Wires `NotesEngine` <-> `SyncEngine` (`set_sync_kick`) and `NotesEngine` <-> `AgentEngine`
//!   (`set_notes_engine`) so autosaves sync immediately and agents always read fresh note text.
//! - Flushes all pending debounced edits on window blur and blocks cleanly on `Cmd+Q` / quit.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::Context;
use superapp_core::{Effect, OverlayMode, PanelId, PanelState};
use superapp_notes::{NotesEngine, NotesEvent};

use super::SuperappShell;
use super::deps::NotesRuntimeMode;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuitRetryStage {
    /// 1st quit failed to commit to SQLite: next `Cmd+Q` within 5 s attempts atomic local
    /// recovery journal fallback and quits ONLY if that succeeds.
    RecoverOnSecondPress,
    /// Both SQLite AND local recovery journal failed (e.g. disk full / read-only dir): next
    /// `Cmd+Q` within 8 s explicitly confirms discarding unsaved edits so the user is never
    /// permanently trapped.
    ConfirmDiscardOnThirdPress,
}

impl SuperappShell {
    pub(super) fn start_notes_runtime(
        &mut self,
        mode: NotesRuntimeMode,
        cx: &mut Context<Self>,
    ) {
        let (engine, event_rx) = match mode {
            NotesRuntimeMode::Disabled => return,
            NotesRuntimeMode::Injected { engine, event_rx } => (engine, event_rx),
            NotesRuntimeMode::Production => {
                let data_dir = superapp_storage::default_macos_data_dir();
                let db_path = match superapp_storage::ensure_unified_db(&data_dir) {
                    Ok(p) => p,
                    Err(err) => {
                        self.state.apply_notes_effect_outcome(
                            0,
                            false,
                            format!("Notes DB unavailable: {err}"),
                        );
                        return;
                    }
                };
                let (ev_tx, ev_rx) = smol::channel::unbounded::<NotesEvent>();
                let engine = match NotesEngine::start(db_path, move |ev| {
                    let _ = ev_tx.try_send(ev);
                }) {
                    Ok(e) => e,
                    Err(err) => {
                        self.state.apply_notes_effect_outcome(
                            0,
                            false,
                            format!("Notes engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, ev_rx)
            }
        };

        // Transition Notes store out of seeded demo mode immediately so there is zero pre-hydration
        // demo window where early `N` / typing could create ephemeral `note-local-*` records.
        self.state.enter_notes_live_mode();

        if let Some(ref sync_eng) = self.sync_engine {
            let s = Arc::clone(sync_eng);
            engine.set_sync_kick(Arc::new(move || s.kick()));
        }
        if let Some(ref agent_eng) = self.agent_engine {
            agent_eng.set_notes_engine(Arc::clone(&engine));
        }
        if let Some(ref cp_eng) = self.custom_panel_engine {
            let n = Arc::clone(&engine);
            cp_eng.set_before_sql_hook(Arc::new(move || {
                n.flush_blocking(Duration::from_secs(2))
            }));
        }

        self.notes_engine = Some(Arc::clone(&engine));
        self.sync_open_notes();

        self._notes_host_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(ev) = event_rx.recv().await {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.handle_notes_event(ev, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn handle_notes_event(&mut self, ev: NotesEvent, cx: &mut Context<Self>) {
        let mut refresh_sql = false;
        match ev {
            NotesEvent::Hydrated(hyd) => {
                self.state.apply_notes_hydration(hyd);
                if let Some(ref cp) = self.custom_panel_engine {
                    cp.notify_table_slice_changed(superapp_core::NOTES_REACTIVE_TABLES);
                }
            }
            NotesEvent::Created { note } => {
                self.state.apply_notes_created(note);
                refresh_sql = true;
            }
            NotesEvent::NoteLoaded {
                note_id,
                note,
                permanently_deleted,
                load_error,
                precomputed_spans,
            } => {
                let focused_was_unloaded = self.state.focused_panel_id().filter(|fid| {
                    matches!(
                        self.state.panels.get(fid).map(|p| &p.state),
                        Some(PanelState::NotesEditor {
                            note_id: nid,
                            loaded: false,
                            ..
                        }) if nid == &note_id
                    )
                });
                self.state.apply_notes_loaded(
                    &note_id,
                    note,
                    permanently_deleted,
                    load_error,
                    precomputed_spans,
                );
                if let Some(fid) = focused_was_unloaded
                    && self.state.overlay == OverlayMode::None
                    && !self.state.overview_open
                    && self.state.focused_panel_id() == Some(fid)
                    && self
                        .state
                        .panels
                        .get(&fid)
                        .is_some_and(|p| p.is_editable())
                {
                    self.restore_note_editor_focus(fid);
                }
            }
            NotesEvent::Saved {
                note_id,
                seq,
                title,
                excerpt,
                revision,
                updated_ms,
                time_label,
                precomputed_spans,
            } => {
                self.state.apply_notes_saved(
                    &note_id,
                    seq,
                    title,
                    excerpt,
                    revision,
                    updated_ms,
                    time_label,
                    precomputed_spans,
                );
                if let Some(ref cp) = self.custom_panel_engine {
                    cp.notify_table_slice_changed(superapp_core::NOTES_REACTIVE_TABLES);
                }
            }
            NotesEvent::SaveFailed {
                note_id,
                seq,
                error,
                conflict_remote,
            } => {
                self.state
                    .apply_notes_save_failed(&note_id, seq, error, conflict_remote);
            }
            NotesEvent::ExternalNoteUpdated {
                note_id,
                note,
                permanently_deleted,
                precomputed_spans,
            } => {
                self.state.apply_external_note_updated(
                    &note_id,
                    note,
                    permanently_deleted,
                    precomputed_spans,
                );
                // Clamp active editor cursor if the focused note was externally replaced.
                if let Some(fid) = self.editing_panel
                    && let Some(text) = self.state.panels.get(&fid).and_then(|p| p.editor_text())
                {
                    self.editor_cursor.borrow_mut().clamp(text);
                }
                refresh_sql = true;
            }
            NotesEvent::SearchResults {
                scope,
                query,
                request_id,
                matching_ids,
            } => {
                self.state
                    .apply_notes_search_results(scope, query, request_id, matching_ids);
            }
            NotesEvent::TrashUndoExpired { note_ids } => {
                self.state.apply_notes_trash_undo_expired(&note_ids);
            }
            NotesEvent::EffectOutcome {
                effect_id,
                ok,
                detail,
            } => {
                self.state
                    .apply_notes_effect_outcome(effect_id, ok, detail);
                if ok {
                    refresh_sql = true;
                }
            }
        }

        self.sync_open_notes();
        if refresh_sql {
            if let Some(ref cp) = self.custom_panel_engine {
                cp.notify_table_slice_changed(&["notes"]);
            }
            self.refresh_sql_explorer_snapshot_async(cx);
        }
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    pub(super) fn sync_open_notes(&mut self) {
        let Some(ref engine) = self.notes_engine else {
            return;
        };
        let open = self.state.open_note_ids();
        if open != self.last_open_notes {
            self.last_open_notes = open.clone();
            engine.set_open_note_ids(open);
        }
    }

    pub(super) fn dispatch_notes_effect(&self, effect_id: u64, eff: Effect) {
        let Some(ref engine) = self.notes_engine else {
            return;
        };
        match eff {
            Effect::NotesCreate { note_id, body } => {
                engine.create_note(effect_id, note_id, body);
            }
            Effect::NotesLoad { note_id } => {
                engine.load_note(note_id);
            }
            Effect::NotesSaveBody {
                note_id,
                body,
                seq,
                base_revision,
            } => {
                engine.save_body(note_id, body, seq, base_revision);
            }
            Effect::NotesFlush { note_id, on_close } => match note_id {
                Some(id) => engine.flush_note(id, on_close),
                None => engine.flush_all(),
            },
            Effect::NotesUpdateConflict { note_id, body, seq } => {
                engine.update_conflict_body(note_id, body, seq);
            }
            Effect::NotesDiscardConflict { note_id } => {
                engine.discard_conflict(note_id);
            }
            Effect::NotesTrash { note_ids } => {
                engine.trash_notes(effect_id, note_ids);
            }
            Effect::NotesRestore { note_ids } => {
                engine.restore_notes(effect_id, note_ids);
            }
            Effect::NotesPermanentDelete { note_ids } => {
                engine.permanent_delete_notes(effect_id, note_ids);
            }
            Effect::NotesEmptyTrash { note_ids } => {
                engine.empty_trash(effect_id, note_ids);
            }
            Effect::NotesSearch {
                scope,
                query,
                request_id,
            } => {
                engine.search(scope, query, request_id);
            }
            _ => {}
        }
    }

    pub(super) fn restore_note_editor_focus(&mut self, panel_id: PanelId) {
        if let Some(panel) = self.state.panels.get(&panel_id)
            && matches!(panel.state, PanelState::NotesEditor { .. })
            && panel.is_editable()
        {
            self.active_form_field = None;
            self.selection.borrow_mut().clear();
            self.editing_panel = Some(panel_id);
            if let Some(text) = panel.editor_text() {
                let mut cur = self.editor_cursor.borrow_mut();
                if let Some(saved) = self.saved_editor_cursors.get(&panel_id).cloned() {
                    *cur = saved;
                    cur.clamp(text);
                } else {
                    cur.move_to_end(text);
                }
            }
            self.caret_scroll_epoch = self.caret_scroll_epoch.wrapping_add(1);
        }
    }

    pub(super) fn toggle_note_mode_for_panel(&mut self, panel_id: PanelId) -> bool {
        let is_notes_editor = matches!(
            self.state.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::NotesEditor { .. })
        );
        if !is_notes_editor {
            return false;
        }
        let can_toggle = self.state.panel_view(panel_id).is_some_and(|v| {
            v.actions
                .iter()
                .any(|a| a.id == "notes.toggle_mode" && a.enabled)
        });
        if !can_toggle {
            return false;
        }
        if self.editing_panel == Some(panel_id) {
            self.saved_editor_cursors
                .insert(panel_id, self.editor_cursor.borrow().clone());
        }
        self.state.run_panel_action(panel_id, "notes.toggle_mode");
        if self
            .state
            .panels
            .get(&panel_id)
            .is_some_and(|p| p.is_editable())
        {
            self.restore_note_editor_focus(panel_id);
        } else if self.editing_panel == Some(panel_id) {
            self.editing_panel = None;
        }
        true
    }

    fn forward_pending_notes_effects_for_quit(&mut self) {
        // Drain ONLY Notes effects while preserving exact `EffectRecord` IDs and FIFO order for
        // all non-Notes effects (e.g., in-flight Mail effects) in case quit is cancelled!
        let notes_effects = self.state.effects.drain_matching_with_ids(|eff| {
            matches!(
                eff,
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
                    | Effect::NotesSearch { .. }
            )
        });
        for (eid, eff) in notes_effects {
            self.dispatch_notes_effect(eid, eff);
        }
    }

    /// Cancelable quit path (`Cmd+Q` / `Effect::QuitApp`).
    ///
    /// - 1st press: flushes queued Notes effects and waits up to 6 seconds (> 5s SQLite
    ///   `busy_timeout`) for `NotesEngine` to commit cleanly to SQLite.
    /// - 2nd press within 5 s: attempts `force_shutdown_blocking` (SQLite + atomic local recovery
    ///   journal fallback). Only returns `true` when persistence OR recovery actually succeeded!
    /// - If BOTH SQLite AND local recovery journal fail (e.g. full/read-only disk), keeps the app
    ///   alive with an explicit alert and requires a 3rd `Cmd+Q` within 8 s to explicitly discard
    ///   unsaved edits and exit.
    pub(super) fn flush_notes_on_quit(&mut self) -> bool {
        let Some(engine) = self.notes_engine.clone() else {
            return true;
        };
        self.forward_pending_notes_effects_for_quit();

        let active_stage = self.quit_retry_stage.and_then(|(stage, at)| {
            let window = match stage {
                QuitRetryStage::RecoverOnSecondPress => Duration::from_secs(5),
                QuitRetryStage::ConfirmDiscardOnThirdPress => Duration::from_secs(8),
            };
            (at.elapsed() <= window).then_some(stage)
        });

        match active_stage {
            Some(QuitRetryStage::ConfirmDiscardOnThirdPress) => {
                // User explicitly pressed Cmd+Q again after being warned that both SQLite and
                // local recovery failed; allow exit without hanging in `on_app_quit`.
                self.quit_retry_stage = None;
                self.notes_quit_completed = true;
                true
            }
            Some(QuitRetryStage::RecoverOnSecondPress) => {
                match engine.force_shutdown_blocking(Duration::from_secs(2)) {
                    Ok(()) => {
                        self.quit_retry_stage = None;
                        self.notes_quit_completed = true;
                        true
                    }
                    Err(rec_err) => {
                        self.quit_retry_stage =
                            Some((QuitRetryStage::ConfirmDiscardOnThirdPress, Instant::now()));
                        self.state.push_global_alert(
                            format!(
                                "Could not save Notes OR write local recovery file ({rec_err}). Press ⌘Q again within 8s to discard unsaved edits and quit anyway."
                            ),
                            superapp_core::Tone::Alert,
                            "Effects",
                            superapp_core::GlobalAlertAction::OpenEffects {
                                focus_effect_id: None,
                            },
                            None,
                        );
                        false
                    }
                }
            }
            None => match engine.shutdown_blocking(Duration::from_secs(6)) {
                Ok(()) => {
                    self.quit_retry_stage = None;
                    self.notes_quit_completed = true;
                    true
                }
                Err(err) => {
                    self.quit_retry_stage =
                        Some((QuitRetryStage::RecoverOnSecondPress, Instant::now()));
                    self.state.push_global_alert(
                        format!(
                            "Could not save Notes before quitting ({err}). Press ⌘Q again within 5s to save a local recovery file and quit."
                        ),
                        superapp_core::Tone::Alert,
                        "Effects",
                        superapp_core::GlobalAlertAction::OpenEffects {
                            focus_effect_id: None,
                        },
                        None,
                    );
                    false
                }
            },
        }
    }

    /// Non-cancelable teardown flush (`on_app_quit` / Dock Quit / macOS logout).
    /// Skips redundant work if `flush_notes_on_quit` already completed; otherwise attempts normal
    /// SQLite commit + conflict-copy rescue first, falling back to `<db_path>.notes_recovery.json`
    /// if SQLite fails, and logs any unrecoverable disk error to stderr.
    pub(super) fn force_flush_notes_on_quit(&mut self) {
        if self.notes_quit_completed {
            return;
        }
        let Some(engine) = self.notes_engine.clone() else {
            return;
        };
        self.forward_pending_notes_effects_for_quit();
        if let Err(err) = engine.force_shutdown_blocking(Duration::from_secs(7)) {
            eprintln!("superapp: failed to persist Notes or recovery journal on OS quit: {err}");
        }
        self.notes_quit_completed = true;
    }
}
