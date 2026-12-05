//! Desktop runtime host for `superapp_files::FilesEngine`, single-flight LRU-bounded
//! background PDF rasterization, off-thread cross-page PDF text selection & copy,
//! off-thread Ogg/Opus decode + native macOS `AVPlayer` playback (`MacMediaSession`),
//! and safe Mail attachment staging & external Drag-and-Drop path normalization.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use gpui::{ClipboardItem, Context, point, px};
use superapp_core::{
    AttachmentChip, Effect, FileViewerContent, GlobalAlertAction, MediaKind, OverlayMode, PanelId,
    PanelState, Tone, ViewerFitMode, display_basename, fmt_file_size,
};
use superapp_files::{FilesEngine, FilesEvent};

use crate::macos::{MacPinchEvent, MacPinchKind, MacPinchPhase, install_pinch_gesture_handler};
use crate::macos_media::{
    MacMediaSession, is_macos_dataless_file, materialize_cloud_file_cancellable,
};
use crate::render_files::{
    PdfSelectionRange, pdf_page_display_and_bucket, rgba_page_to_render_image,
};

use super::SuperappShell;
use super::deps::FilesRuntimeMode;

const MAIL_ATTACH_MAX_BYTES: u64 = 25 * 1024 * 1024;
const DESKTOP_IMAGE_MAX_EDGE: u32 = 2048;
static NEXT_FILES_ATT_ID: AtomicU64 = AtomicU64::new(1);

/// Single-slot queued Ogg/Opus decode request ensuring at most one 96 MiB decode runs at a time.
pub(crate) struct PendingOpusPlay {
    pub(super) panel_id: u64,
    pub(super) media_id: u64,
    pub(super) local_path: String,
    pub(super) real_path: PathBuf,
    pub(super) seek_ms: Option<u64>,
    pub(super) open_gen: u64,
}

/// Single-slot queued macOS cloud (`SF_DATALESS`) media materialization request so repeated
/// Play/Pause clicks never spawn unbounded blocking worker threads or starve GPUI's pool.
pub(crate) struct PendingCloudPlay {
    pub(super) panel_id: u64,
    pub(super) media_id: u64,
    pub(super) local_path: String,
    pub(super) real_path: PathBuf,
    pub(super) is_video: bool,
    pub(super) seek_ms: Option<u64>,
    pub(super) open_gen: u64,
}

impl SuperappShell {
    pub(super) fn start_files_runtime(&mut self, mode: FilesRuntimeMode, cx: &mut Context<Self>) {
        match mode {
            FilesRuntimeMode::Disabled => {}
            FilesRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(8);
                let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    let _ = wake_tx.try_send(());
                });
                let engine = FilesEngine::start_real(wake_fn);
                let trash_supported = engine.disk().trash_supported();
                let storage_granted = engine.is_storage_permission_granted();
                self.files_engine = Some(engine);
                self.state
                    .set_files_live_mode(true, trash_supported, storage_granted);
                self.spawn_files_wake_loop(wake_rx, cx);
                self.flush_effects(cx);
            }
            FilesRuntimeMode::Injected { engine, wake_rx } => {
                let trash_supported = engine.disk().trash_supported();
                let storage_granted = engine.is_storage_permission_granted();
                self.files_engine = Some(engine);
                self.state
                    .set_files_live_mode(true, trash_supported, storage_granted);
                if let Some(rx) = wake_rx {
                    self.spawn_files_wake_loop(rx, cx);
                }
                self.flush_effects(cx);
            }
        }
    }

    fn spawn_files_wake_loop(
        &mut self,
        wake_rx: smol::channel::Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        self._files_host_task = Some(cx.spawn(async move |this, cx| {
            while wake_rx.recv().await.is_ok() {
                // Coalesce bursts cleanly.
                while wake_rx.try_recv().is_ok() {}
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_files_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_files_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.files_engine.clone() else {
            return;
        };
        let events = engine.drain_events();
        if events.is_empty() {
            return;
        }
        for ev in events {
            match ev {
                FilesEvent::DirLoaded {
                    panel_id,
                    request_id,
                    listing,
                } => {
                    self.state
                        .apply_files_dir_loaded(PanelId(panel_id), request_id, listing);
                }
                FilesEvent::CardLoaded {
                    panel_id,
                    request_id,
                    card,
                } => {
                    self.state
                        .apply_files_card_loaded(PanelId(panel_id), request_id, card);
                }
                FilesEvent::CardUnchanged {
                    panel_id,
                    request_id,
                    path,
                } => {
                    self.state
                        .apply_files_card_unchanged(PanelId(panel_id), request_id, &path);
                }
                FilesEvent::GoToResolved {
                    panel_id,
                    request_id,
                    resolution,
                } => {
                    self.state
                        .apply_files_goto_resolved(PanelId(panel_id), request_id, resolution);
                }
                FilesEvent::PathCompletions {
                    panel_id,
                    request_id,
                    input,
                    items,
                } => {
                    self.state.apply_files_path_completions(
                        PanelId(panel_id),
                        request_id,
                        input,
                        items,
                    );
                }
                FilesEvent::RunProgress(progress) => {
                    self.state.apply_files_run_progress(progress);
                }
                FilesEvent::RunFinished(outcome) => {
                    self.state.apply_files_run_finished(outcome);
                }
                FilesEvent::UndoOutcome {
                    origin_panel_id,
                    is_redo: _,
                    summary,
                    errors,
                    renamed,
                    undo,
                } => {
                    self.state.apply_files_undo_outcome(
                        PanelId(origin_panel_id),
                        summary,
                        errors,
                        renamed,
                        undo,
                    );
                }
                FilesEvent::DirsChanged {
                    display_dirs,
                    write_counter,
                } => {
                    self.state
                        .apply_files_dirs_changed(display_dirs, write_counter);
                }
                FilesEvent::AgentMutated {
                    renamed,
                    trashed,
                    touched_dirs,
                    write_counter,
                } => {
                    self.state.apply_files_agent_mutated(
                        renamed,
                        trashed,
                        touched_dirs,
                        write_counter,
                    );
                }
            }
        }
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    /// Normalizes OS Drag-and-Drop paths into display spelling (`~/…` / `/…`) so same-directory
    /// drops match `dir_path` cleanly and auto-suffix, and rejects non-UTF-8 paths explicitly.
    pub(super) fn handle_os_external_drop(
        &mut self,
        target_panel_id: PanelId,
        raw_paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let home = self
            .files_engine
            .as_ref()
            .map(|e| e.disk().home_dir())
            .unwrap_or_else(superapp_files::default_home_dir);
        let mut display_paths = Vec::with_capacity(raw_paths.len());
        let mut skipped_non_utf8 = 0usize;
        for p in raw_paths {
            if p.to_str().is_none() {
                skipped_non_utf8 += 1;
                continue;
            }
            display_paths.push(superapp_files::display_path_with_home(&home, p));
        }
        if skipped_non_utf8 > 0 {
            self.state.push_global_alert(
                format!("Skipped {skipped_non_utf8} dropped item(s) with non-UTF-8 paths"),
                Tone::Alert,
                "Effects",
                GlobalAlertAction::OpenEffects {
                    focus_effect_id: None,
                },
                None,
            );
        }
        let handled = !display_paths.is_empty()
            && self
                .state
                .handle_external_files_dropped(target_panel_id, display_paths);
        if handled || skipped_non_utf8 > 0 {
            self.notify_state_changed(cx);
        }
    }

    pub(super) fn handle_files_effect(&mut self, eff: Effect, cx: &mut Context<Self>) {
        match eff {
            Effect::FilesListDir {
                panel_id,
                request_id,
                dir,
            } => {
                if let Some(ref eng) = self.files_engine {
                    eng.list_dir_async(panel_id, request_id, dir);
                }
            }
            Effect::FilesLoadCard {
                panel_id,
                request_id,
                path,
                attachment_meta,
                existing_fingerprint,
            } => {
                if let Some(ref eng) = self.files_engine {
                    eng.load_card_async(
                        panel_id,
                        request_id,
                        path,
                        attachment_meta,
                        existing_fingerprint,
                    );
                }
            }
            Effect::FilesCompletePath {
                panel_id,
                request_id,
                input,
            } => {
                if let Some(ref eng) = self.files_engine {
                    eng.complete_path_async(panel_id, request_id, input);
                }
            }
            Effect::FilesResolveGoTo {
                panel_id,
                request_id,
                input,
            } => {
                if let Some(ref eng) = self.files_engine {
                    eng.resolve_goto_async(panel_id, request_id, input);
                }
            }
            Effect::FilesClosePdfDoc { doc_id } => {
                self.viewer_cache.borrow_mut().clear_doc(doc_id);
                if let Some(ref eng) = self.files_engine {
                    eng.close_pdf_doc(doc_id);
                }
            }
            Effect::FilesRunOp {
                origin_panel_id,
                origin_path,
                op,
            } => {
                if let Some(ref eng) = self.files_engine {
                    eng.enqueue_op(origin_panel_id, origin_path, op);
                }
            }
            Effect::FilesCancelRun { run_id } => {
                if let Some(ref eng) = self.files_engine {
                    eng.cancel_run(run_id);
                }
            }
            Effect::FilesUndo { origin_panel_id } => {
                if let Some(ref eng) = self.files_engine {
                    eng.undo_async(origin_panel_id);
                }
            }
            Effect::FilesRedo { origin_panel_id } => {
                if let Some(ref eng) = self.files_engine {
                    eng.redo_async(origin_panel_id);
                }
            }
            Effect::FilesWatchDirs { dirs } => {
                if let Some(ref eng) = self.files_engine {
                    eng.set_watched_display_dirs(dirs);
                }
            }
            Effect::FilesOpenOs {
                path,
                is_attachment,
            } => match self.resolve_real_path(&path) {
                Ok(real_path) => {
                    if is_attachment {
                        self.os_hooks.open_attachment_safely(&real_path);
                    } else {
                        self.os_hooks.open_file(&real_path);
                    }
                }
                Err(err) => {
                    self.state.push_global_alert(
                        format!("Cannot open path: {err}"),
                        Tone::Alert,
                        "Effects",
                        GlobalAlertAction::OpenEffects {
                            focus_effect_id: None,
                        },
                        None,
                    );
                }
            },
            Effect::FilesMediaControl {
                panel_id,
                media_id,
                local_path,
                playing,
                seek_ms,
                release,
            } => {
                self.apply_media_control(
                    panel_id, media_id, local_path, playing, seek_ms, release, cx,
                );
            }
            Effect::FilesPdfCopyText {
                panel_id,
                doc_id,
                start_page,
                start_glyph,
                end_page,
                end_glyph,
            } => {
                let Some(pdf_cache) = self
                    .files_engine
                    .as_ref()
                    .map(|eng| Arc::clone(eng.pdf_cache()))
                else {
                    self.state.apply_files_pdf_copy_finished(
                        PanelId(panel_id),
                        Some("Files engine is not running".into()),
                    );
                    return;
                };
                self.cancel_in_flight_pdf_copy();
                self.pdf_copy_gen = self.pdf_copy_gen.wrapping_add(1).max(1);
                let copy_gen = self.pdf_copy_gen;
                let cancel = Arc::new(AtomicBool::new(false));
                self.pdf_copy_cancel = Some(Arc::clone(&cancel));
                cx.spawn(async move |this, cx| {
                    let cancel_bg = Arc::clone(&cancel);
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            pdf_cache.copy_text_range(
                                doc_id,
                                superapp_files::PdfTextAnchor {
                                    page_index: start_page,
                                    glyph_index: start_glyph,
                                },
                                superapp_files::PdfTextAnchor {
                                    page_index: end_page,
                                    glyph_index: end_glyph,
                                },
                                &cancel_bg,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        // Drop late/cancelled completion without clobbering the OS clipboard!
                        if shell.pdf_copy_gen != copy_gen
                            || cancel.load(Ordering::Acquire)
                            || !shell.state.panels.contains_key(&PanelId(panel_id))
                        {
                            return;
                        }
                        shell.pdf_copy_cancel = None;
                        match res {
                            Ok(text) => {
                                if !text.is_empty() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                                shell
                                    .state
                                    .apply_files_pdf_copy_finished(PanelId(panel_id), None);
                            }
                            Err(err) => {
                                shell
                                    .state
                                    .apply_files_pdf_copy_finished(PanelId(panel_id), Some(err));
                            }
                        }
                        shell.notify_state_changed(cx);
                    });
                })
                .detach();
            }
            Effect::FilesAttachPathsToDraft {
                panel_id,
                draft_id,
                paths,
            } => {
                self.attach_paths_to_draft(PanelId(panel_id), &draft_id, paths, cx);
            }
            Effect::FilesRequestStoragePermission => {
                // macOS does not require runtime MANAGE_EXTERNAL_STORAGE.
            }
            _ => {}
        }
    }

    pub(super) fn cancel_in_flight_pdf_copy(&mut self) {
        self.pdf_copy_gen = self.pdf_copy_gen.wrapping_add(1).max(1);
        if let Some(flag) = self.pdf_copy_cancel.take() {
            flag.store(true, Ordering::Release);
        }
    }

    pub(super) fn resolve_real_path(&self, display_or_real: &str) -> Result<PathBuf, String> {
        let home = self
            .files_engine
            .as_ref()
            .map(|eng| eng.disk().home_dir())
            .unwrap_or_else(superapp_files::path::default_home_dir);
        superapp_files::path::try_real_path_with_home(&home, display_or_real)
    }

    /// Validates each draft attachment via `O_NONBLOCK` + `fstat` (`is_file()` only — never FIFOs,
    /// `/dev/zero`, sockets, devices, or dirs) and stages a bounded immutable copy (<= 25 MiB)
    /// into a private directory so post-attach mutations can never grow or hang Mail send/autosave.
    fn attach_paths_to_draft(
        &mut self,
        panel_id: PanelId,
        draft_id: &str,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let mut attached = 0usize;
        let mut skipped: Vec<String> = Vec::new();
        for raw_path in paths {
            let real_path = match self.resolve_real_path(&raw_path) {
                Ok(p) => p,
                Err(err) => {
                    skipped.push(format!("{}: {err}", display_basename(&raw_path)));
                    continue;
                }
            };
            let name = real_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| display_basename(&raw_path).to_string());

            let stage_dir = std::env::temp_dir().join("superapp-staged-attachments");
            let staged = match superapp_files::stage_regular_file_bounded(
                &real_path,
                &stage_dir,
                &name,
                MAIL_ATTACH_MAX_BYTES,
            ) {
                Ok((staged_path, size_bytes)) => Ok((staged_path, size_bytes)),
                Err(os_err) => {
                    // Fallback STRICTLY for the virtual in-memory `MemDisk` test backend
                    // (NEVER `RealDisk`, so FIFOs / `/dev/zero` / devices always fail closed!).
                    if let Some(ref eng) = self.files_engine
                        && eng.disk().is_virtual_mem_disk()
                        && let Ok(Some(entry)) = eng.disk().stat(&real_path)
                    {
                        if entry.is_dir {
                            Err("folders cannot be attached".into())
                        } else if entry.size_bytes > MAIL_ATTACH_MAX_BYTES {
                            Err(format!("exceeds {} limit", fmt_file_size(MAIL_ATTACH_MAX_BYTES)))
                        } else {
                            Ok((real_path.clone(), entry.size_bytes))
                        }
                    } else {
                        Err(os_err)
                    }
                }
            };

            let (staged_path, size_bytes) = match staged {
                Ok(v) => v,
                Err(reason) => {
                    skipped.push(format!("{name}: {reason}"));
                    continue;
                }
            };

            let mime_type = superapp_files::path::mime_of_name(&name).to_string();
            let seq = NEXT_FILES_ATT_ID.fetch_add(1, Ordering::Relaxed);
            let chip = AttachmentChip {
                id: format!("files-att-{seq}"),
                filename: name,
                mime_type,
                size_bytes,
                downloaded: true,
                local_path: Some(staged_path.to_string_lossy().into_owned()),
                removable: true,
            };
            if self
                .state
                .add_draft_attachment(Some(panel_id), draft_id, chip)
            {
                attached += 1;
            }
        }
        if attached > 0 {
            let now_ms = self.now_ms(cx);
            self.state.note_draft_edited(now_ms);
        }
        if !skipped.is_empty() {
            let msg = format!("Skipped attachment(s): {}", skipped.join("; "));
            self.state.push_global_alert(
                msg,
                Tone::Alert,
                "Effects",
                GlobalAlertAction::OpenEffects {
                    focus_effect_id: None,
                },
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_media_control(
        &mut self,
        panel_id: u64,
        media_id: u64,
        local_path: String,
        playing: bool,
        seek_ms: Option<u64>,
        release: bool,
        cx: &mut Context<Self>,
    ) {
        // Explicit release or pause ONLY cancels matching panel requests (or all on global stop
        // `media_id == 0 && local_path.is_empty()`), so pausing/scrubbing/closing an unrelated
        // paused media panel never silently cancels another panel's in-flight cloud/Opus open!
        if release || !playing {
            let is_global_stop = media_id == 0 && local_path.is_empty();
            let cancelled_opus = self.cancel_opus_decode_for(if is_global_stop {
                None
            } else {
                Some(panel_id)
            });
            let cancelled_cloud = self.cancel_cloud_materialize_for(if is_global_stop {
                None
            } else {
                Some(panel_id)
            });
            let matches_active = self
                .active_media
                .as_ref()
                .is_some_and(|s| s.panel_id == panel_id || is_global_stop);
            if is_global_stop || cancelled_opus || cancelled_cloud || matches_active {
                self.media_open_gen = self.media_open_gen.wrapping_add(1);
            }
            if matches_active {
                if release {
                    if let Some(old) = self.active_media.take() {
                        self.viewer_cache
                            .borrow_mut()
                            .remove_video_frame(old.panel_id);
                    }
                    self._media_pump_task = None;
                    return;
                }
                if let Some(ref mut session) = self.active_media {
                    if let Some(ms) = seek_ms {
                        session.seek_ms_exact(ms, true);
                    }
                    session.set_playing(false);
                    let snap = session.snapshot();
                    let active_pid = session.panel_id;
                    let active_mid = session.media_id;
                    let reported_pos = seek_ms.unwrap_or(snap.position_ms);
                    self.state.apply_files_media_progress(
                        PanelId(active_pid),
                        false,
                        reported_pos,
                        snap.duration_ms,
                        snap.aspect_ratio,
                        snap.error,
                    );
                    if seek_ms.is_some() {
                        self.spawn_paused_seek_frame_refresh(active_pid, active_mid, cx);
                    }
                }
                self._media_pump_task = None;
            } else if self.active_media.is_none() {
                self._media_pump_task = None;
            }
            return;
        }

        let same_session = self.active_media.as_ref().is_some_and(|s| {
            s.panel_id == panel_id && s.media_id == media_id && s.local_path == local_path
        });

        if !same_session {
            // Strict one-at-a-time: drop previous media session first & queue its GPU frame for release.
            if let Some(old) = self.active_media.take() {
                self.viewer_cache
                    .borrow_mut()
                    .remove_video_frame(old.panel_id);
            }
            self._media_pump_task = None;
            self.media_open_gen = self.media_open_gen.wrapping_add(1);
            self.cancel_in_flight_opus_decode();
            self.cancel_in_flight_cloud_materialize();
            let open_gen = self.media_open_gen;

            let is_video = self
                .state
                .panels
                .get(&PanelId(panel_id))
                .and_then(|p| match &p.state {
                    PanelState::FilesCard { path, .. } => self.state.store.files.cards.get(path),
                    _ => None,
                })
                .is_some_and(|c| {
                    matches!(
                        c.viewer,
                        FileViewerContent::Media {
                            kind: MediaKind::Video,
                            ..
                        }
                    )
                });

            let real_path = match self.resolve_real_path(&local_path) {
                Ok(p) => p,
                Err(err) => {
                    self.state.apply_files_media_progress(
                        PanelId(panel_id),
                        false,
                        0,
                        None,
                        None,
                        Some(format!("Invalid media path: {err}")),
                    );
                    self.notify_state_changed(cx);
                    return;
                }
            };
            // Decode Ogg/Opus strictly OFF the GPUI main thread with single-flight packet-level
            // cancellation so rapid Play/Pause/Play can never pile up concurrent 96 MiB decodes!
            #[cfg(target_os = "macos")]
            if !is_video && superapp_files::opus::decode::is_opus_extension(&real_path) {
                self.pending_opus_play = Some(PendingOpusPlay {
                    panel_id,
                    media_id,
                    local_path,
                    real_path,
                    seek_ms,
                    open_gen,
                });
                self.kick_next_opus_decode(cx);
                return;
            }

            // If the media file is an evicted / cloud-only dataless placeholder (`SF_DATALESS`,
            // e.g. iCloud Drive or FileProvider CloudStorage), materialize it strictly single-flight
            // on a dedicated worker thread (never GPUI's background pool) so playback downloads
            // smoothly without freezing the app or exhausting background workers!
            if is_macos_dataless_file(&real_path) {
                self.state.apply_files_media_progress(
                    PanelId(panel_id),
                    true,
                    seek_ms.unwrap_or(0),
                    None,
                    None,
                    None,
                );
                self.notify_state_changed(cx);
                self.pending_cloud_play = Some(PendingCloudPlay {
                    panel_id,
                    media_id,
                    local_path,
                    real_path,
                    is_video,
                    seek_ms,
                    open_gen,
                });
                self.kick_next_cloud_materialize(cx);
                return;
            }

            if !self.open_and_play_av_session(
                panel_id,
                media_id,
                local_path,
                &real_path,
                is_video,
                seek_ms,
                cx,
            ) {
                return;
            }
            return;
        }

        if let Some(ref mut session) = self.active_media {
            self._paused_seek_refresh_task = None;
            if let Some(ms) = seek_ms {
                session.seek_ms_exact(ms, true);
            }
            session.set_playing(true);
            if let Some(frame) = session.poll_video_frame() {
                self.viewer_cache
                    .borrow_mut()
                    .insert_video_frame(panel_id, frame);
            }
            let snap = session.snapshot();
            let reported_pos = seek_ms.unwrap_or(snap.position_ms);
            self.state.apply_files_media_progress(
                PanelId(panel_id),
                snap.error.is_none(),
                reported_pos,
                snap.duration_ms,
                snap.aspect_ratio,
                snap.error,
            );
        }

        self.ensure_media_pump_running(panel_id, media_id, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_and_play_av_session(
        &mut self,
        panel_id: u64,
        media_id: u64,
        local_path: String,
        real_path: &std::path::Path,
        is_video: bool,
        seek_ms: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let real_str = real_path.to_string_lossy().into_owned();
        match MacMediaSession::open(panel_id, media_id, &real_str, is_video) {
            Ok(mut session) => {
                session.local_path = local_path;
                self._paused_seek_refresh_task = None;
                if let Some(ms) = seek_ms {
                    session.seek_ms_exact(ms, true);
                }
                session.set_playing(true);
                if let Some(frame) = session.poll_video_frame() {
                    self.viewer_cache
                        .borrow_mut()
                        .insert_video_frame(panel_id, frame);
                }
                let snap = session.snapshot();
                let reported_pos = seek_ms.unwrap_or(snap.position_ms);
                self.active_media = Some(session);
                self.state.apply_files_media_progress(
                    PanelId(panel_id),
                    snap.error.is_none(),
                    reported_pos,
                    snap.duration_ms,
                    snap.aspect_ratio,
                    snap.error,
                );
                self.ensure_media_pump_running(panel_id, media_id, cx);
                self.notify_state_changed(cx);
                true
            }
            Err(err) => {
                self.state.apply_files_media_progress(
                    PanelId(panel_id),
                    false,
                    0,
                    None,
                    None,
                    Some(err),
                );
                self.notify_state_changed(cx);
                false
            }
        }
    }

    fn spawn_paused_seek_frame_refresh(
        &mut self,
        expected_panel: u64,
        expected_media: u64,
        cx: &mut Context<Self>,
    ) {
        self._paused_seek_refresh_task = Some(cx.spawn(async move |this, cx| {
            for _ in 0..12 {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let done = this
                    .update(cx, |shell, cx| {
                        let Some(ref mut session) = shell.active_media else {
                            return true;
                        };
                        if session.panel_id != expected_panel || session.media_id != expected_media {
                            return true;
                        }
                        if let Some(frame) = session.poll_video_frame() {
                            shell
                                .viewer_cache
                                .borrow_mut()
                                .insert_video_frame(expected_panel, frame);
                            shell.invalidate_view_caches();
                            cx.notify();
                            return true;
                        }
                        false
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
            let _ = this.update(cx, |shell, _cx| {
                shell._paused_seek_refresh_task = None;
            });
        }));
    }

    fn ensure_media_pump_running(
        &mut self,
        expected_panel: u64,
        expected_media: u64,
        cx: &mut Context<Self>,
    ) {
        self._media_pump_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let keep_going = this
                    .update(cx, |shell, cx| {
                        let Some(ref mut session) = shell.active_media else {
                            return false;
                        };
                        if session.panel_id != expected_panel || session.media_id != expected_media {
                            return false;
                        }
                        let mut frame_updated = false;
                        if let Some(frame) = session.poll_video_frame() {
                            shell
                                .viewer_cache
                                .borrow_mut()
                                .insert_video_frame(expected_panel, frame);
                            frame_updated = true;
                        }
                        let snap = session.snapshot();
                        let still_playing = snap.playing && snap.error.is_none();
                        let reported_pos = match shell.active_media_scrub {
                            Some(scrub) if scrub.panel_id.0 == expected_panel => scrub.last_seek_ms,
                            _ => snap.position_ms,
                        };
                        shell.state.apply_files_media_progress(
                            PanelId(expected_panel),
                            still_playing,
                            reported_pos,
                            snap.duration_ms,
                            snap.aspect_ratio,
                            snap.error,
                        );
                        if frame_updated || still_playing {
                            shell.invalidate_view_caches();
                            cx.notify();
                        }
                        if !still_playing {
                            shell._media_pump_task = None;
                            shell.invalidate_view_caches();
                            cx.notify();
                        }
                        still_playing
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    /// Reconciles continuous PDF scroll positions <-> `current_page` on each frame:
    /// - Executes programmatic scroll-to-page requests from Prev/Next buttons and internal links.
    /// - Updates `current_page` passively from user scroll offset so pages 6+ render smoothly!
    pub(super) fn cancel_in_flight_opus_decode(&mut self) {
        let _ = self.cancel_opus_decode_for(None);
    }

    fn cancel_opus_decode_for(&mut self, panel_filter: Option<u64>) -> bool {
        let mut matched = false;
        if let Some(target_pid) = panel_filter {
            if self
                .pending_opus_play
                .as_ref()
                .is_some_and(|p| p.panel_id == target_pid)
            {
                self.pending_opus_play = None;
                matched = true;
            }
            if self.opus_decode_in_flight == Some(target_pid)
                && let Some(flag) = self.opus_decode_cancel.take()
            {
                flag.store(true, Ordering::Release);
                matched = true;
            }
        } else {
            if self.pending_opus_play.take().is_some() {
                matched = true;
            }
            if let Some(flag) = self.opus_decode_cancel.take() {
                flag.store(true, Ordering::Release);
                matched = true;
            }
        }
        matched
    }

    pub(super) fn cancel_in_flight_cloud_materialize(&mut self) {
        let _ = self.cancel_cloud_materialize_for(None);
    }

    fn cancel_cloud_materialize_for(&mut self, panel_filter: Option<u64>) -> bool {
        let mut matched = false;
        if let Some(target_pid) = panel_filter {
            if self
                .pending_cloud_play
                .as_ref()
                .is_some_and(|p| p.panel_id == target_pid)
            {
                self.pending_cloud_play = None;
                matched = true;
            }
            if self.cloud_mat_in_flight == Some(target_pid)
                && let Some(flag) = self.cloud_mat_cancel.take()
            {
                flag.store(true, Ordering::Release);
                matched = true;
            }
        } else {
            if self.pending_cloud_play.take().is_some() {
                matched = true;
            }
            if let Some(flag) = self.cloud_mat_cancel.take() {
                flag.store(true, Ordering::Release);
                matched = true;
            }
        }
        matched
    }

    fn kick_next_cloud_materialize(&mut self, cx: &mut Context<Self>) {
        if self.cloud_mat_in_flight.is_some() {
            return;
        }
        let Some(req) = self.pending_cloud_play.take() else {
            return;
        };
        if req.open_gen != self.media_open_gen
            || !self.state.panels.contains_key(&PanelId(req.panel_id))
        {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cloud_mat_cancel = Some(Arc::clone(&cancel));
        self.cloud_mat_in_flight = Some(req.panel_id);
        let real_bg = req.real_path.clone();
        let cancel_bg = Arc::clone(&cancel);
        let (done_tx, done_rx) = smol::channel::bounded::<Result<(), String>>(1);

        // Run cloud materialization on a single dedicated OS thread (never GPUI's background_executor)
        // so slow multi-GB iCloud/FileProvider downloads can never starve PDF/image rendering!
        let spawned = std::thread::Builder::new()
            .name("superapp-cloud-media".into())
            .spawn(move || {
                let res = materialize_cloud_file_cancellable(&real_bg, &cancel_bg);
                let _ = done_tx.try_send(res);
            });
        if let Err(err) = spawned {
            self.cloud_mat_in_flight = None;
            self.cloud_mat_cancel = None;
            self.state.apply_files_media_progress(
                PanelId(req.panel_id),
                false,
                0,
                None,
                None,
                Some(format!("Could not start cloud media worker: {err}")),
            );
            self.notify_state_changed(cx);
            return;
        }

        cx.spawn(async move |this, cx| {
            let mat_res = done_rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Cloud media download interrupted".into()));
            let _ = this.update(cx, |shell, cx| {
                shell.cloud_mat_in_flight = None;
                if shell
                    .cloud_mat_cancel
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                {
                    shell.cloud_mat_cancel = None;
                }
                if !cancel.load(Ordering::Acquire)
                    && shell.media_open_gen == req.open_gen
                    && shell.state.panels.contains_key(&PanelId(req.panel_id))
                {
                    match mat_res {
                        Ok(()) => {
                            shell.open_and_play_av_session(
                                req.panel_id,
                                req.media_id,
                                req.local_path,
                                &req.real_path,
                                req.is_video,
                                req.seek_ms,
                                cx,
                            );
                        }
                        Err(err) => {
                            shell.state.apply_files_media_progress(
                                PanelId(req.panel_id),
                                false,
                                0,
                                None,
                                None,
                                Some(err),
                            );
                            shell.notify_state_changed(cx);
                        }
                    }
                }
                shell.kick_next_cloud_materialize(cx);
            });
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    fn kick_next_opus_decode(&mut self, cx: &mut Context<Self>) {
        if self.opus_decode_in_flight.is_some() {
            return;
        }
        let Some(req) = self.pending_opus_play.take() else {
            return;
        };
        if req.open_gen != self.media_open_gen
            || !self.state.panels.contains_key(&PanelId(req.panel_id))
        {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.opus_decode_cancel = Some(Arc::clone(&cancel));
        self.opus_decode_in_flight = Some(req.panel_id);
        let real_bg = req.real_path.clone();
        let cancel_bg = Arc::clone(&cancel);
        cx.spawn(async move |this, cx| {
            let decoded_res = cx
                .background_executor()
                .spawn(async move {
                    superapp_files::opus::decode::decode_ogg_opus_file_cancellable(
                        &real_bg,
                        Some(&cancel_bg),
                    )
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.opus_decode_in_flight = None;
                if shell
                    .opus_decode_cancel
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                {
                    shell.opus_decode_cancel = None;
                }
                if !cancel.load(Ordering::Acquire)
                    && shell.media_open_gen == req.open_gen
                    && shell.state.panels.contains_key(&PanelId(req.panel_id))
                {
                    match decoded_res.and_then(|decoded| {
                        MacMediaSession::open_from_decoded_opus(
                            req.panel_id,
                            req.media_id,
                            &req.local_path,
                            decoded,
                        )
                    }) {
                        Ok(mut session) => {
                            if let Some(ms) = req.seek_ms {
                                session.seek_ms(ms);
                            }
                            session.set_playing(true);
                            let snap = session.snapshot();
                            shell.active_media = Some(session);
                            shell.state.apply_files_media_progress(
                                PanelId(req.panel_id),
                                snap.playing && snap.error.is_none(),
                                snap.position_ms,
                                snap.duration_ms,
                                snap.aspect_ratio,
                                snap.error,
                            );
                            shell.ensure_media_pump_running(req.panel_id, req.media_id, cx);
                        }
                        Err(err) => {
                            shell.state.apply_files_media_progress(
                                PanelId(req.panel_id),
                                false,
                                0,
                                None,
                                None,
                                Some(err),
                            );
                        }
                    }
                    shell.notify_state_changed(cx);
                }
                // Start the latest queued Opus request if the user toggled Play while we were cancelling.
                shell.kick_next_opus_decode(cx);
            });
        })
        .detach();
    }

    /// Computes the exact set of panel IDs currently intersecting the visible viewport in the active
    /// Locus (matching `workspace.rs` horizontal culling + visible sidebar + fullscreen; empty in Overview).
    fn compute_visible_active_locus_panels(&self) -> HashSet<PanelId> {
        let mut visible = HashSet::new();
        if self.state.overview_open || self.state.loci.is_empty() {
            return visible;
        }
        if let Some(fs_pid) = self.state.active_fullscreen_panel() {
            visible.insert(fs_pid);
            return visible;
        }
        let locus_idx = self
            .state
            .active_locus
            .min(self.state.loci.len().saturating_sub(1));
        let locus = &self.state.loci[locus_idx];
        let layout = self.state.compute_layout_for_locus(
            locus_idx,
            self.last_viewport_width,
            Some(locus.sidebar_open),
            false,
        );
        let cam_x = self.camera_spring.value.clamp(0.0, layout.max_scroll);
        let stage_w = layout.stage_width;
        for placement in &layout.placements {
            let left = placement.x - cam_x;
            let right = left + placement.width;
            if right >= -2.0
                && left <= stage_w + 2.0
                && let Some(&pid) = locus.main.panels.get(placement.index)
            {
                visible.insert(pid);
            }
        }
        if locus.sidebar_open
            && let Some(sb_pid) = locus
                .active_sidebar_hierarchy()
                .and_then(|h| h.focused_panel())
        {
            visible.insert(sb_pid);
        }
        visible
    }

    /// Reconciles offscreen media visibility, continuous PDF scroll positions <-> `current_page`,
    /// and visible PDF + Image background queues using the exact active-Locus viewport geometry.
    pub(super) fn reconcile_pdf_scroll_and_queue(&mut self, cx: &mut Context<Self>) {
        let visible_panels = self.compute_visible_active_locus_panels();

        // Pause & release active media whenever its panel scrolls completely outside the visible
        // viewport (or when Overview opens), preserving `position_ms` for instant resume!
        if let Some(active_pid_raw) = self.state.store.files.active_media_panel {
            let active_pid = PanelId(active_pid_raw);
            if !visible_panels.contains(&active_pid)
                && self.state.pause_files_media_if_panel_offscreen(active_pid)
            {
                self.flush_effects(cx);
                self.invalidate_view_caches();
            }
        }

        if self.state.overview_open {
            return;
        }

        let mut page_updates: Vec<(PanelId, usize)> = Vec::new();
        {
            let widths = self.viewer_cache.borrow().panel_pdf_widths.borrow().clone();
            let scrolls = self.panel_scrolls.borrow();
            let fallback_w = (self.last_viewport_width * 0.55 - 36.0).clamp(240.0, 960.0);

            for &pid in &visible_panels {
                let Some(inst) = self.state.panels.get(&pid) else {
                    continue;
                };
                let PanelState::FilesCard {
                    path,
                    fit_mode,
                    current_page,
                    pdf_scroll_seq,
                    ..
                } = &inst.state
                else {
                    continue;
                };
                let Some(card) = self.state.store.files.cards.get(path) else {
                    continue;
                };
                let FileViewerContent::Pdf {
                    doc_id,
                    page_count,
                    pages,
                    ..
                } = &card.viewer
                else {
                    continue;
                };
                if *doc_id == 0 || *page_count == 0 {
                    continue;
                }
                let Some(handle) = scrolls.get(&pid) else {
                    continue;
                };
                let content_w = widths.get(&pid.0).copied().unwrap_or(fallback_w);

                // Compute cumulative vertical layout offset of every page (matching `render_pdf_viewer` 10px gap).
                const HEADER_PREFIX_PX: f32 = 128.0;
                const PAGE_GAP_PX: f32 = 10.0;
                let mut y = HEADER_PREFIX_PX;
                let mut page_tops: Vec<(f32, f32)> = Vec::with_capacity(pages.len());
                for dim in pages {
                    let (_pw, ph, _bucket) = pdf_page_display_and_bucket(*dim, content_w, *fit_mode);
                    page_tops.push((y, y + ph));
                    y += ph + PAGE_GAP_PX;
                }

                let prev_seq = self.last_pdf_scroll_seq.get(&pid).copied().unwrap_or(0);
                if *pdf_scroll_seq != prev_seq {
                    self.last_pdf_scroll_seq.insert(pid, *pdf_scroll_seq);
                    if let Some(&(top, _)) = page_tops.get(*current_page) {
                        let target_y = (top - 16.0).max(0.0);
                        handle.set_offset(point(px(0.0), px(-target_y)));
                    }
                    continue;
                }

                // Passive scroll tracking: map scroll offset to visible page index!
                let cur_scroll_y = (-f32::from(handle.offset().y)).max(0.0);
                let probe_y = cur_scroll_y + 180.0;
                let mut visible_page = 0usize;
                for (idx, &(top, bot)) in page_tops.iter().enumerate() {
                    if probe_y >= top {
                        visible_page = idx;
                    }
                    if probe_y < bot {
                        break;
                    }
                }
                if visible_page != *current_page {
                    page_updates.push((pid, visible_page));
                }
            }
        }

        if !page_updates.is_empty() {
            for (pid, page) in page_updates {
                self.state.files_sync_pdf_visible_page(pid, page);
            }
            self.invalidate_view_caches();
        }
        self.ensure_visible_pdf_pages_queued_for(&visible_panels, cx);
        self.ensure_visible_images_queued_for(&visible_panels, cx);
    }

    /// Public entry called after state mutations (computes active-Locus visible panels first).
    pub(super) fn ensure_visible_pdf_pages_queued(&mut self, cx: &mut Context<Self>) {
        if self.state.overview_open {
            return;
        }
        let visible_panels = self.compute_visible_active_locus_panels();
        self.ensure_visible_pdf_pages_queued_for(&visible_panels, cx);
        self.ensure_visible_images_queued_for(&visible_panels, cx);
    }

    /// Ensures PDF pages around the active page of **visible active-Locus** `files.card` PDF panels
    /// are pinned in `desired_pdf_keys` (preventing LRU thrashing!) and queued single-flight.
    fn ensure_visible_pdf_pages_queued_for(
        &mut self,
        visible_panels: &HashSet<PanelId>,
        cx: &mut Context<Self>,
    ) {
        if self.state.overview_open || self.files_engine.is_none() {
            return;
        }
        let mut desired_queue: VecDeque<(u64, usize, u32)> = VecDeque::new();
        let mut desired_set: HashSet<(u64, usize, u32)> = HashSet::new();
        let mut seen_queue: HashSet<(u64, usize, u32)> = HashSet::new();
        {
            let cache = self.viewer_cache.borrow();
            let measured = cache.panel_pdf_widths.borrow();
            let fallback_w = (self.last_viewport_width * 0.55 - 36.0).clamp(240.0, 960.0);

            for &pid in visible_panels {
                let Some(inst) = self.state.panels.get(&pid) else {
                    continue;
                };
                let PanelState::FilesCard {
                    path,
                    fit_mode,
                    current_page,
                    ..
                } = &inst.state
                else {
                    continue;
                };
                let Some(card) = self.state.store.files.cards.get(path) else {
                    continue;
                };
                let FileViewerContent::Pdf {
                    doc_id,
                    page_count,
                    pages,
                    ..
                } = &card.viewer
                else {
                    continue;
                };
                if *doc_id == 0 || *page_count == 0 {
                    continue;
                }
                let content_w = measured.get(&pid.0).copied().unwrap_or(fallback_w);

                // Priority order: current page first, then +1, -1 (3-page visible window).
                let offsets: [isize; 3] = [0, 1, -1];
                for delta in offsets {
                    let target = *current_page as isize + delta;
                    if target < 0 || (target as usize) >= *page_count {
                        continue;
                    }
                    let page_idx = target as usize;
                    let Some(dim) = pages.get(page_idx) else {
                        continue;
                    };
                    let (_pw, _ph, bucket_w) =
                        pdf_page_display_and_bucket(*dim, content_w, *fit_mode);
                    let key = (*doc_id, page_idx, bucket_w);
                    desired_set.insert(key);
                    if !cache.pdf_pages.contains_key(&key)
                        && !cache.pdf_failed_pages.contains(&key)
                        && cache.pdf_active_key != Some(key)
                        && seen_queue.insert(key)
                    {
                        desired_queue.push_back(key);
                    }
                }
            }
        }

        {
            let mut cache = self.viewer_cache.borrow_mut();
            cache.desired_pdf_keys = desired_set;
            cache.evict_pdf_pages_over_budget(0);
            if cache.pdf_render_queue != desired_queue {
                cache.pdf_render_queue = desired_queue;
                self.pdf_render_gen = self.pdf_render_gen.wrapping_add(1).max(1);
            }
        }

        if !self.pdf_render_active {
            self.pump_next_pdf_render(cx);
        }
    }

    /// Queues off-thread downsampled (`<=2048px`) image decoding strictly for visible active-Locus
    /// image cards, replacing GPUI's unbounded `img(PathBuf)` asset loader and refreshing whenever
    /// `card.revision` advances after an external file edit!
    fn ensure_visible_images_queued_for(
        &mut self,
        visible_panels: &HashSet<PanelId>,
        cx: &mut Context<Self>,
    ) {
        if self.state.overview_open || self.files_engine.is_none() {
            return;
        }
        let mut desired_paths: HashSet<String> = HashSet::new();
        let mut desired_queue: VecDeque<(String, u64)> = VecDeque::new();
        let mut seen: HashSet<(String, u64)> = HashSet::new();
        {
            let cache = self.viewer_cache.borrow();
            for &pid in visible_panels {
                let Some(inst) = self.state.panels.get(&pid) else {
                    continue;
                };
                let PanelState::FilesCard { path, .. } = &inst.state else {
                    continue;
                };
                let Some(card) = self.state.store.files.cards.get(path) else {
                    continue;
                };
                let FileViewerContent::Image { local_path, .. } = &card.viewer else {
                    continue;
                };
                if local_path.is_empty() {
                    continue;
                }
                desired_paths.insert(local_path.clone());
                let fresh_hit = cache
                    .image_previews
                    .get(local_path)
                    .is_some_and(|e| e.revision == card.revision);
                let key = (local_path.clone(), card.revision);
                if !fresh_hit
                    && !cache.image_failed.contains(&key)
                    && cache.image_active_key.as_ref() != Some(&key)
                    && seen.insert(key.clone())
                {
                    desired_queue.push_back(key);
                }
            }
        }
        {
            let mut cache = self.viewer_cache.borrow_mut();
            cache.desired_image_paths = desired_paths;
            cache.evict_image_previews_over_budget(0);
            cache.image_decode_queue = desired_queue;
        }
        if !self.image_decode_active {
            self.pump_next_image_decode(cx);
        }
    }

    fn pump_next_image_decode(&mut self, cx: &mut Context<Self>) {
        if self.image_decode_active {
            return;
        }
        let Some(ref eng) = self.files_engine else {
            return;
        };
        let next_key = {
            let mut cache = self.viewer_cache.borrow_mut();
            let mut picked = None;
            while let Some((p, rev)) = cache.image_decode_queue.pop_front() {
                let fresh_hit = cache
                    .image_previews
                    .get(&p)
                    .is_some_and(|e| e.revision == rev);
                if !fresh_hit && !cache.image_failed.contains(&(p.clone(), rev)) {
                    picked = Some((p, rev));
                    break;
                }
            }
            cache.image_active_key = picked.clone();
            picked
        };
        let Some((local_path, revision)) = next_key else {
            return;
        };
        let Ok(real_path) = self.resolve_real_path(&local_path) else {
            let mut cache = self.viewer_cache.borrow_mut();
            cache.image_active_key = None;
            cache.image_failed.insert((local_path, revision));
            return;
        };
        self.image_decode_active = true;
        let disk = Arc::clone(eng.disk());
        let local_bg = local_path.clone();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let (w, h, rgba) = superapp_files::decode_image_preview_rgba(
                        disk.as_ref(),
                        &real_path,
                        DESKTOP_IMAGE_MAX_EDGE,
                    )?;
                    let byte_size = rgba.len();
                    let img = rgba_page_to_render_image(w, h, &rgba)
                        .ok_or_else(|| "failed to allocate image buffer".to_string())?;
                    Ok::<_, String>((img, byte_size))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.image_decode_active = false;
                let key = (local_bg.clone(), revision);
                {
                    let mut cache = shell.viewer_cache.borrow_mut();
                    if cache.image_active_key.as_ref() == Some(&key) {
                        cache.image_active_key = None;
                    }
                    let card_still_live = shell.state.store.files.cards.values().any(|c| {
                        c.revision == revision
                            && matches!(&c.viewer, FileViewerContent::Image { local_path: lp, .. } if lp == &local_bg)
                    });
                    match decoded {
                        Ok((img, byte_size)) if card_still_live => {
                            cache.insert_image_preview(local_bg, revision, img, byte_size);
                        }
                        Ok((img, _)) => {
                            cache.pending_drop_images.push(img);
                        }
                        Err(_) if card_still_live => {
                            cache.image_failed.insert(key);
                        }
                        Err(_) => {}
                    }
                }
                shell.notify_ui_only_changed(cx);
                shell.pump_next_image_decode(cx);
            });
        })
        .detach();
    }

    fn pump_next_pdf_render(&mut self, cx: &mut Context<Self>) {
        if self.pdf_render_active {
            return;
        }
        let Some(ref eng) = self.files_engine else {
            return;
        };
        let next_key = {
            let mut cache = self.viewer_cache.borrow_mut();
            let mut picked = None;
            while let Some(k) = cache.pdf_render_queue.pop_front() {
                if !cache.pdf_pages.contains_key(&k) && !cache.pdf_failed_pages.contains(&k) {
                    picked = Some(k);
                    break;
                }
            }
            cache.pdf_active_key = picked;
            picked
        };
        let Some((doc_id, page_idx, bucket_w)) = next_key else {
            return;
        };

        self.pdf_render_active = true;
        let pdf_cache = Arc::clone(eng.pdf_cache());
        let expected_gen = self.pdf_render_gen;
        cx.spawn(async move |this, cx| {
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let page = pdf_cache.render_page(doc_id, page_idx, bucket_w)?;
                    let byte_size = page.rgba.len();
                    let img = rgba_page_to_render_image(page.width, page.height, &page.rgba)
                        .ok_or_else(|| "failed to allocate PDF image buffer".to_string())?;
                    Ok::<_, String>((img, page.links.clone(), byte_size))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.pdf_render_active = false;
                let key = (doc_id, page_idx, bucket_w);
                {
                    let mut cache = shell.viewer_cache.borrow_mut();
                    if cache.pdf_active_key == Some(key) {
                        cache.pdf_active_key = None;
                    }
                    // Verify document is still open before retaining its GPU texture!
                    let doc_still_live = shell.state.store.files.cards.values().any(|c| {
                        matches!(c.viewer, FileViewerContent::Pdf { doc_id: d, .. } if d == doc_id)
                    });
                    match rendered {
                        Ok((img, links, byte_size)) if doc_still_live => {
                            cache.insert_pdf_page(key, img, links, byte_size);
                        }
                        Ok((img, _, _)) => {
                            // Document closed while rendering -> release immediately!
                            cache.pending_drop_images.push(img);
                        }
                        Err(_) if shell.pdf_render_gen == expected_gen && doc_still_live => {
                            cache.pdf_failed_pages.insert(key);
                        }
                        Err(_) => {}
                    }
                }
                cx.notify();
                shell.pump_next_pdf_render(cx);
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_files_pdf_pointer_down(
        &mut self,
        panel_id: PanelId,
        doc_id: u64,
        page_index: usize,
        nx: f32,
        ny: f32,
        shift: bool,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        self.state.focus_panel(panel_id);
        self.state.files_sync_pdf_visible_page(panel_id, page_index);
        self.cancel_in_flight_pdf_copy();
        let Some(ref eng) = self.files_engine else {
            return;
        };
        let pdf_cache = Arc::clone(eng.pdf_cache());
        self.pdf_pointer_gen = self.pdf_pointer_gen.wrapping_add(1).max(1);
        let ptr_gen = self.pdf_pointer_gen;

        cx.spawn(async move |this, cx| {
            let tp_res = cx
                .background_executor()
                .spawn(async move { pdf_cache.text_page(doc_id, page_index) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.pdf_pointer_gen != ptr_gen
                    || !shell.state.panels.contains_key(&panel_id)
                {
                    return;
                }
                let Ok(tp) = tp_res else {
                    return;
                };
                let Some(glyph_idx) = tp.hit_test_glyph(nx as f64, ny as f64) else {
                    if !shift {
                        shell
                            .viewer_cache
                            .borrow_mut()
                            .pdf_selections
                            .remove(&panel_id.0);
                    }
                    return;
                };

                let mut cache = shell.viewer_cache.borrow_mut();
                if click_count >= 3 {
                    // Triple-click: inclusive glyph bounds of line/paragraph around glyph.
                    let text = &tp.text;
                    let byte_pos = tp.glyphs.get(glyph_idx).map(|g| g.range.start).unwrap_or(0);
                    let line_start = text[..byte_pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let line_end = text[byte_pos..]
                        .find('\n')
                        .map(|i| byte_pos + i)
                        .unwrap_or(text.len());
                    let start_g = tp
                        .glyphs
                        .iter()
                        .position(|g| g.range.start >= line_start)
                        .unwrap_or(glyph_idx);
                    let end_g = tp
                        .glyphs
                        .iter()
                        .rposition(|g| g.range.end <= line_end)
                        .unwrap_or(glyph_idx);
                    cache.pdf_selections.insert(
                        panel_id.0,
                        PdfSelectionRange {
                            doc_id,
                            start_page: page_index,
                            start_glyph: start_g,
                            end_page: page_index,
                            end_glyph: end_g,
                            has_selection: true,
                        },
                    );
                } else if click_count == 2 {
                    // Double-click: select contiguous word checking BOTH glyph chars AND zero whitespace gap!
                    let is_word = |idx: usize| -> bool {
                        tp.glyphs.get(idx).is_some_and(|g| {
                            tp.text
                                .get(g.range.start..g.range.end)
                                .and_then(|s| s.chars().next())
                                .is_some_and(|c| c.is_alphanumeric() || c == '_')
                        })
                    };
                    let no_space_between = |left_idx: usize, right_idx: usize| -> bool {
                        let (Some(l), Some(r)) =
                            (tp.glyphs.get(left_idx), tp.glyphs.get(right_idx))
                        else {
                            return false;
                        };
                        if r.range.start < l.range.end {
                            return false;
                        }
                        tp.text
                            .get(l.range.end..r.range.start)
                            .is_some_and(|gap| !gap.chars().any(char::is_whitespace))
                    };
                    let mut s = glyph_idx;
                    while s > 0 && is_word(s - 1) && no_space_between(s - 1, s) {
                        s -= 1;
                    }
                    let mut e = glyph_idx;
                    while e + 1 < tp.glyphs.len() && is_word(e + 1) && no_space_between(e, e + 1) {
                        e += 1;
                    }
                    cache.pdf_selections.insert(
                        panel_id.0,
                        PdfSelectionRange {
                            doc_id,
                            start_page: page_index,
                            start_glyph: s,
                            end_page: page_index,
                            end_glyph: e,
                            has_selection: true,
                        },
                    );
                } else if shift
                    && let Some(&prev) = cache.pdf_selections.get(&panel_id.0)
                    && prev.doc_id == doc_id
                {
                    cache.pdf_selections.insert(
                        panel_id.0,
                        PdfSelectionRange {
                            doc_id,
                            start_page: prev.start_page,
                            start_glyph: prev.start_glyph,
                            end_page: page_index,
                            end_glyph: glyph_idx,
                            has_selection: true,
                        },
                    );
                } else {
                    cache.pdf_selections.insert(
                        panel_id.0,
                        PdfSelectionRange {
                            doc_id,
                            start_page: page_index,
                            start_glyph: glyph_idx,
                            end_page: page_index,
                            end_glyph: glyph_idx,
                            has_selection: false,
                        },
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn handle_files_pdf_pointer_up(
        &mut self,
        panel_id: PanelId,
        doc_id: u64,
        page_index: usize,
        nx: f32,
        ny: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(ref eng) = self.files_engine else {
            return;
        };
        let pdf_cache = Arc::clone(eng.pdf_cache());
        let expected_gen = self.pdf_pointer_gen;

        cx.spawn(async move |this, cx| {
            let tp_res = cx
                .background_executor()
                .spawn(async move { pdf_cache.text_page(doc_id, page_index) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.pdf_pointer_gen != expected_gen
                    || !shell.state.panels.contains_key(&panel_id)
                {
                    return;
                }
                let Ok(tp) = tp_res else {
                    return;
                };
                let Some(end_glyph) = tp.hit_test_glyph(nx as f64, ny as f64) else {
                    return;
                };
                let mut cache = shell.viewer_cache.borrow_mut();
                if let Some(&prev) = cache.pdf_selections.get(&panel_id.0)
                    && prev.doc_id == doc_id
                    && !prev.has_selection
                    && (page_index, end_glyph) != (prev.start_page, prev.start_glyph)
                {
                    cache.pdf_selections.insert(
                        panel_id.0,
                        PdfSelectionRange {
                            doc_id,
                            start_page: prev.start_page,
                            start_glyph: prev.start_glyph,
                            end_page: page_index,
                            end_glyph,
                            has_selection: true,
                        },
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn copy_focused_pdf_selection(&mut self) -> bool {
        let Some(fid) = self.state.focused_panel_id() else {
            return false;
        };
        let Some(&sel) = self.viewer_cache.borrow().pdf_selections.get(&fid.0) else {
            return false;
        };
        if !sel.has_selection {
            return false;
        }
        self.state.files_request_pdf_copy(
            fid,
            sel.doc_id,
            sel.start_page,
            sel.start_glyph,
            sel.end_page,
            sel.end_glyph,
        );
        true
    }

    /// Selects the entire PDF document in O(1) on the UI thread (zero main-thread PDF parsing;
    /// `PdfTextPage::slice_glyphs` clamps `usize::MAX` cleanly when `⌘C` extracts on the worker).
    pub(super) fn select_all_focused_pdf(&mut self) -> bool {
        let Some(fid) = self.state.focused_panel_id() else {
            return false;
        };
        let Some(PanelState::FilesCard { path, .. }) =
            self.state.panels.get(&fid).map(|p| &p.state)
        else {
            return false;
        };
        let Some(card) = self.state.store.files.cards.get(path) else {
            return false;
        };
        let FileViewerContent::Pdf {
            doc_id, page_count, ..
        } = &card.viewer
        else {
            return false;
        };
        let (doc_id, page_count) = (*doc_id, *page_count);
        if doc_id == 0 || page_count == 0 {
            return false;
        }
        self.cancel_in_flight_pdf_copy();
        let last_page = page_count.saturating_sub(1);
        self.viewer_cache.borrow_mut().pdf_selections.insert(
            fid.0,
            PdfSelectionRange {
                doc_id,
                start_page: 0,
                start_glyph: 0,
                end_page: last_page,
                end_glyph: usize::MAX,
                has_selection: true,
            },
        );
        true
    }

    pub(super) fn prune_files_viewer_cache(&mut self) {
        let live_panels: HashSet<u64> = self.state.panels.keys().map(|p| p.0).collect();
        let mut live_docs: HashSet<u64> = HashSet::new();
        let mut live_images: HashSet<String> = HashSet::new();
        for inst in self.state.panels.values() {
            if let PanelState::FilesCard { path, .. } = &inst.state
                && let Some(card) = self.state.store.files.cards.get(path)
            {
                match &card.viewer {
                    FileViewerContent::Pdf { doc_id, .. } if *doc_id != 0 => {
                        live_docs.insert(*doc_id);
                    }
                    FileViewerContent::Image { local_path, .. } if !local_path.is_empty() => {
                        live_images.insert(local_path.clone());
                    }
                    _ => {}
                }
            }
        }

        self.viewer_cache
            .borrow_mut()
            .prune_dead(&live_panels, &live_docs, &live_images);
        self.last_pdf_scroll_seq
            .retain(|pid, _| live_panels.contains(&pid.0));
        if let Some(ref media) = self.active_media
            && !live_panels.contains(&media.panel_id)
        {
            let old = self.active_media.take();
            if let Some(m) = old {
                self.viewer_cache.borrow_mut().remove_video_frame(m.panel_id);
            }
            self._media_pump_task = None;
            self.media_open_gen = self.media_open_gen.wrapping_add(1);
            self.cancel_in_flight_opus_decode();
        }
    }

    /// Starts the async listener draining native macOS trackpad pinch-to-zoom events.
    pub(super) fn start_pinch_gesture_listener(&mut self, cx: &mut Context<Self>) {
        let rx = install_pinch_gesture_handler();
        self._pinch_host_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = rx.try_recv() {
                    batch.push(next);
                }
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.handle_pinch_events(&batch, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn is_zoomable_files_card(&self, panel_id: PanelId) -> Option<(bool /* is_pdf */, ViewerFitMode)> {
        let PanelState::FilesCard { path, fit_mode, .. } =
            &self.state.panels.get(&panel_id)?.state
        else {
            return None;
        };
        let card = self.state.store.files.cards.get(path)?;
        match &card.viewer {
            FileViewerContent::Image { .. } => Some((false, *fit_mode)),
            FileViewerContent::Pdf { .. } => Some((true, *fit_mode)),
            _ => None,
        }
    }

    fn resolve_pinch_target_panel(&self, x: f32, y: f32) -> Option<(PanelId, bool, ViewerFitMode)> {
        let visible = self.compute_visible_active_locus_panels();
        let hit = {
            let cache = self.viewer_cache.borrow();
            let viewports = cache.zoom_viewports.borrow();
            visible.iter().copied().find(|pid| {
                viewports.get(&pid.0).is_some_and(|b| {
                    let left: f32 = b.origin.x.into();
                    let top: f32 = b.origin.y.into();
                    let w: f32 = b.size.width.into();
                    let h: f32 = b.size.height.into();
                    x >= left && x <= left + w && y >= top && y <= top + h
                })
            })
        };
        if let Some(pid) = hit
            && let Some((is_pdf, fit_mode)) = self.is_zoomable_files_card(pid)
        {
            return Some((pid, is_pdf, fit_mode));
        }
        // Fallback to focused panel if it is a zoomable image/PDF (e.g. pointer slightly on panel padding).
        if let Some(fid) = self.state.focused_panel_id()
            && visible.contains(&fid)
            && let Some((is_pdf, fit_mode)) = self.is_zoomable_files_card(fid)
        {
            return Some((fid, is_pdf, fit_mode));
        }
        None
    }

    /// True when `pos` currently lies over a zoomed (`> 1.0x`) Image or PDF viewer viewport
    /// so horizontal two-finger scrolling pans the zoomed media instead of sliding the Main Stage.
    pub(super) fn is_point_over_zoomed_viewer(&self, pos: gpui::Point<gpui::Pixels>) -> bool {
        if self.state.overview_open || self.state.overlay != OverlayMode::None {
            return false;
        }
        let x: f32 = pos.x.into();
        let y: f32 = pos.y.into();
        let visible = self.compute_visible_active_locus_panels();
        let cache = self.viewer_cache.borrow();
        let viewports = cache.zoom_viewports.borrow();
        for pid in visible {
            let Some(b) = viewports.get(&pid.0) else {
                continue;
            };
            let left: f32 = b.origin.x.into();
            let top: f32 = b.origin.y.into();
            let w: f32 = b.size.width.into();
            let h: f32 = b.size.height.into();
            if x >= left && x <= left + w && y >= top && y <= top + h
                && let Some((_, fit_mode)) = self.is_zoomable_files_card(pid)
                && cache.effective_zoom_scale(pid.0, fit_mode) > 1.005
            {
                return true;
            }
        }
        false
    }

    fn anchor_zoom_scroll(
        &self,
        panel_id: PanelId,
        is_pdf: bool,
        old_scale: f32,
        new_scale: f32,
        cursor_x: f32,
        cursor_y: f32,
    ) {
        if old_scale <= 0.01 || (new_scale - old_scale).abs() < 0.0005 {
            return;
        }
        let ratio = new_scale / old_scale;
        let bounds = self
            .viewer_cache
            .borrow()
            .zoom_viewports
            .borrow()
            .get(&panel_id.0)
            .copied();
        let (local_x, local_y) = if let Some(b) = bounds {
            let left: f32 = b.origin.x.into();
            let top: f32 = b.origin.y.into();
            let w: f32 = b.size.width.into();
            let h: f32 = b.size.height.into();
            ((cursor_x - left).clamp(0.0, w), (cursor_y - top).clamp(0.0, h))
        } else {
            (200.0, 200.0)
        };
        if !is_pdf {
            let handle = self.viewer_cache.borrow().image_scroll_handle(panel_id.0);
            if new_scale <= 1.02 {
                handle.set_offset(point(px(0.0), px(0.0)));
            } else {
                let off = handle.offset();
                let sx = -f32::from(off.x);
                let sy = -f32::from(off.y);
                let next_sx = ((sx + local_x) * ratio - local_x).max(0.0);
                let next_sy = ((sy + local_y) * ratio - local_y).max(0.0);
                handle.set_offset(point(px(-next_sx), px(-next_sy)));
            }
        } else {
            let hscroll = self.viewer_cache.borrow().pdf_hscroll_handle(panel_id.0);
            if new_scale <= 1.02 {
                hscroll.set_offset(point(px(0.0), px(0.0)));
            } else {
                let off = hscroll.offset();
                let sx = -f32::from(off.x);
                let next_sx = ((sx + local_x) * ratio - local_x).max(0.0);
                hscroll.set_offset(point(px(-next_sx), px(0.0)));
            }
        }
    }

    pub(super) fn handle_pinch_events(&mut self, events: &[MacPinchEvent], cx: &mut Context<Self>) {
        if self.state.overview_open
            || self.state.overlay != OverlayMode::None
            || self.state.locus_switcher.is_some()
        {
            return;
        }
        let mut any_changed = false;
        let mut needs_idle_commit = false;

        for &ev in events {
            let Some((pid, is_pdf, fit_mode)) = self.resolve_pinch_target_panel(ev.x, ev.y) else {
                continue;
            };
            match ev.kind {
                MacPinchKind::SmartToggle => {
                    self.toggle_viewer_zoom_at(pid, ev.x, ev.y, cx);
                    any_changed = true;
                }
                MacPinchKind::Magnify {
                    magnification,
                    phase,
                } => {
                    let old_scale = self
                        .viewer_cache
                        .borrow()
                        .effective_zoom_scale(pid.0, fit_mode);
                    let factor = (1.0 + magnification).clamp(0.5, 2.0);
                    let new_scale = (old_scale * factor).clamp(1.0, 5.0);

                    self.anchor_zoom_scroll(pid, is_pdf, old_scale, new_scale, ev.x, ev.y);

                    match phase {
                        MacPinchPhase::Ended | MacPinchPhase::Cancelled => {
                            self.viewer_cache.borrow_mut().live_pinch_scale.remove(&pid.0);
                            let committed = if new_scale <= 1.02 {
                                self.anchor_zoom_scroll(pid, is_pdf, new_scale, 1.0, ev.x, ev.y);
                                ViewerFitMode::FitPage
                            } else {
                                ViewerFitMode::ZoomPercent(
                                    (new_scale * 100.0).round().clamp(100.0, 500.0) as u16,
                                )
                            };
                            self.state.files_set_fit_mode(pid, committed);
                            self.invalidate_view_caches();
                            self.ensure_visible_pdf_pages_queued(cx);
                            any_changed = true;
                        }
                        MacPinchPhase::Began | MacPinchPhase::Changed => {
                            self.viewer_cache
                                .borrow_mut()
                                .live_pinch_scale
                                .insert(pid.0, new_scale);
                            needs_idle_commit = true;
                            any_changed = true;
                        }
                    }
                }
            }
        }

        if needs_idle_commit {
            self.schedule_pinch_idle_commit(cx);
        }
        if any_changed {
            cx.notify();
        }
    }

    pub(super) fn toggle_viewer_zoom_at(
        &mut self,
        panel_id: PanelId,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        let Some((is_pdf, fit_mode)) = self.is_zoomable_files_card(panel_id) else {
            return;
        };
        let old_scale = self
            .viewer_cache
            .borrow()
            .effective_zoom_scale(panel_id.0, fit_mode);
        self.viewer_cache
            .borrow_mut()
            .live_pinch_scale
            .remove(&panel_id.0);
        let (next_mode, next_scale) = if old_scale > 1.05 {
            (ViewerFitMode::FitPage, 1.0)
        } else {
            (ViewerFitMode::ZoomPercent(200), 2.0)
        };
        self.anchor_zoom_scroll(panel_id, is_pdf, old_scale, next_scale, x, y);
        self.state.files_set_fit_mode(panel_id, next_mode);
        self.invalidate_view_caches();
        self.ensure_visible_pdf_pages_queued(cx);
        cx.notify();
    }

    fn schedule_pinch_idle_commit(&mut self, cx: &mut Context<Self>) {
        self.pinch_commit_gen = self.pinch_commit_gen.wrapping_add(1).max(1);
        let commit_gen = self.pinch_commit_gen;
        self._pinch_commit_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(260))
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.pinch_commit_gen == commit_gen {
                    shell.commit_all_live_pinch_scales(cx);
                }
            });
        }));
    }

    pub(super) fn commit_all_live_pinch_scales(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<(u64, f32)> = self
            .viewer_cache
            .borrow_mut()
            .live_pinch_scale
            .drain()
            .collect();
        if pending.is_empty() {
            return;
        }
        for (pid_raw, scale) in pending {
            let pid = PanelId(pid_raw);
            let mode = if scale <= 1.02 {
                ViewerFitMode::FitPage
            } else {
                ViewerFitMode::ZoomPercent((scale * 100.0).round().clamp(100.0, 500.0) as u16)
            };
            self.state.files_set_fit_mode(pid, mode);
        }
        self.invalidate_view_caches();
        self.ensure_visible_pdf_pages_queued(cx);
        cx.notify();
    }

    pub(super) fn start_media_scrub(
        &mut self,
        panel_id: PanelId,
        track_left_x: f32,
        track_width: f32,
        duration_ms: u64,
        position_ms: u64,
        cx: &mut Context<Self>,
    ) {
        self.state.focus_panel(panel_id);
        let now = cx.background_executor().now();
        self.active_media_scrub = Some(super::ActiveMediaScrub {
            panel_id,
            track_left_x,
            track_width: track_width.max(1.0),
            duration_ms,
            last_seek_ms: position_ms,
            last_dispatched_at: now,
        });
        self.state
            .files_set_media_position_local(panel_id, position_ms);
        if let Some(ref mut session) = self.active_media
            && session.panel_id == panel_id.0
        {
            session.seek_ms_exact(position_ms, false);
            if let Some(frame) = session.poll_video_frame() {
                self.viewer_cache
                    .borrow_mut()
                    .insert_video_frame(panel_id.0, frame);
            }
        }
        self.invalidate_view_caches();
        cx.notify();
    }

    pub(super) fn update_media_scrub(&mut self, pointer_x: f32, cx: &mut Context<Self>) {
        let Some(mut scrub) = self.active_media_scrub else {
            return;
        };
        let ratio = ((pointer_x - scrub.track_left_x) / scrub.track_width.max(1.0)).clamp(0.0, 1.0);
        let target_ms = (scrub.duration_ms as f64 * ratio as f64).round() as u64;
        let changed = target_ms != scrub.last_seek_ms;
        scrub.last_seek_ms = target_ms;

        let now = cx.background_executor().now();
        let due_for_seek = now.duration_since(scrub.last_dispatched_at) >= Duration::from_millis(33);
        if changed {
            self.state
                .files_set_media_position_local(scrub.panel_id, target_ms);
            if due_for_seek
                && let Some(ref mut session) = self.active_media
                && session.panel_id == scrub.panel_id.0
            {
                scrub.last_dispatched_at = now;
                session.seek_ms_exact(target_ms, false);
                if let Some(frame) = session.poll_video_frame() {
                    self.viewer_cache
                        .borrow_mut()
                        .insert_video_frame(scrub.panel_id.0, frame);
                }
            }
        } else if let Some(ref mut session) = self.active_media
            && session.panel_id == scrub.panel_id.0
            && let Some(frame) = session.poll_video_frame()
        {
            self.viewer_cache
                .borrow_mut()
                .insert_video_frame(scrub.panel_id.0, frame);
            self.invalidate_view_caches();
            cx.notify();
        }
        self.active_media_scrub = Some(scrub);
        if changed {
            self.invalidate_view_caches();
            cx.notify();
        }
    }

    pub(super) fn finish_media_scrub(&mut self, pointer_x: Option<f32>, cx: &mut Context<Self>) {
        let Some(scrub) = self.active_media_scrub.take() else {
            return;
        };
        let final_ms = if let Some(px_x) = pointer_x {
            let ratio =
                ((px_x - scrub.track_left_x) / scrub.track_width.max(1.0)).clamp(0.0, 1.0);
            (scrub.duration_ms as f64 * ratio as f64).round() as u64
        } else {
            scrub.last_seek_ms
        };
        self.state.files_seek_media(scrub.panel_id, final_ms);
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    pub(super) fn shutdown_files(&mut self) {
        self.active_media_scrub = None;
        self.active_image_pan = None;
        self._pinch_host_task = None;
        self._pinch_commit_task = None;
        self._paused_seek_refresh_task = None;
        self.cancel_in_flight_cloud_materialize();
        self.cancel_in_flight_pdf_copy();
        self.cancel_in_flight_opus_decode();
        self._media_pump_task = None;
        self.media_open_gen = self.media_open_gen.wrapping_add(1);
        if let Some(old) = self.active_media.take() {
            self.viewer_cache
                .borrow_mut()
                .remove_video_frame(old.panel_id);
        }
        if let Some(ref eng) = self.files_engine {
            eng.shutdown();
        }
    }
}
