//! Live `superapp-mail` runtime host integration for the macOS GPUI desktop shell:
//! - Async `smol::channel` `MailEngine` wakeup bridge (0% idle CPU, zero blocking `Condvar`
//!   so GPUI `TestDispatcher::run_until_parked()` never deadlocks)
//! - `MailEvent` -> `ShellState` application (hydration, 10s Undo-Send ticks, rich replies, `mailto:`)
//! - Core logical-clock 650ms auto-read dwell and 1.5s debounced server Drafts autosave
//! - Async OS file picker (`PickAttachment`) and OS browser/file opening via `OsHooks`

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use gpui::Context;
use superapp_core::{AttachmentChip, PanelId, PanelState};
use superapp_mail::{MailEngine, MailEngineConfig, MailEvent, parse_mailto_uri};

use super::SuperappShell;
use super::deps::MailRuntimeMode;

static NEXT_LOCAL_ATT_ID: AtomicU64 = AtomicU64::new(1);

fn guess_mime_from_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" | "md" | "rs" | "ts" | "kt" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        "html" | "htm" => "text/html",
        _ => "application/octet-stream",
    }
}

impl SuperappShell {
    pub(super) fn start_mail_runtime(&mut self, mode: MailRuntimeMode, cx: &mut Context<Self>) {
        let (engine, wake_rx, poll_interval) = match mode {
            MailRuntimeMode::Disabled => return,
            MailRuntimeMode::Injected {
                engine,
                wake_rx,
                poll_interval,
            } => (engine, wake_rx, poll_interval),
            MailRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let config = MailEngineConfig::macos_default();

                #[cfg(target_os = "macos")]
                let creds: Arc<dyn superapp_mail::CredentialStore> = Arc::new(
                    superapp_mail::MacKeychainStore::with_vault(
                        self.shared_secret_vault(&config.data_dir),
                    ),
                );
                #[cfg(not(target_os = "macos"))]
                let creds: Arc<dyn superapp_mail::CredentialStore> =
                    Arc::new(superapp_mail::MemoryCredentialStore::default());

                let engine = match MailEngine::start(config, creds, move || {
                    let _ = wake_tx.try_send(());
                }) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_mail_effect_outcome(
                            None,
                            false,
                            format!("Mail engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx), Some(Duration::from_millis(500)))
            }
        };

        self.mail_engine = Some(engine);

        // Populate live SQL Explorer snapshot off the UI thread from unified `superapp.db`.
        self.refresh_sql_explorer_snapshot_async(cx);

        // Drain initial synchronous hydration + any cold-start `mailto:` args immediately.
        self.poll_mail_runtime(cx);

        if wake_rx.is_none() && poll_interval.is_none() {
            return;
        }

        // Purely async wakeup listener (0% idle CPU, wakes immediately on any MailEvent;
        // optional fallback interval for macOS AppleEvent `mailto:` in production).
        self._mail_host_task = Some(cx.spawn(async move |this, cx| {
            loop {
                match (&wake_rx, poll_interval) {
                    (Some(rx), Some(interval)) => {
                        let wake = rx.recv().fuse();
                        let tick = cx.background_executor().timer(interval).fuse();
                        futures::pin_mut!(wake, tick);
                        futures::select_biased! {
                            res = wake => {
                                if res.is_err() {
                                    break;
                                }
                            }
                            _ = tick => {}
                        }
                    }
                    (Some(rx), None) => {
                        if rx.recv().await.is_err() {
                            break;
                        }
                    }
                    (None, Some(interval)) => {
                        cx.background_executor().timer(interval).await;
                    }
                    (None, None) => break,
                }

                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_mail_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_mail_runtime(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;

        if let Some(engine) = self.mail_engine.clone() {
            for ev in engine.drain_events() {
                match ev {
                    MailEvent::Hydrated(hydration) => {
                        let was_live = self.state.store.mail_live_mode;
                        let had_initial_preview = self.state.is_fresh_start_pending_preview();
                        self.state.apply_mail_hydration(hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::MAIL_REACTIVE_TABLES);
                        }
                        if !was_live {
                            self.refresh_restored_mail_fts();
                            if had_initial_preview {
                                self.animate_camera_to_focus();
                            }
                        }
                        changed = true;
                    }
                    MailEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state.apply_mail_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                    MailEvent::PendingSendTick {
                        draft_id,
                        to,
                        remaining_secs,
                    } => {
                        self.state
                            .apply_pending_send_tick(draft_id, to, remaining_secs);
                        changed = true;
                    }
                    MailEvent::PendingSendCleared { draft_id } => {
                        self.state.clear_pending_send(&draft_id);
                        changed = true;
                    }
                    MailEvent::DraftSynced { .. } => {}
                    MailEvent::OpenBrowserPath(path) => {
                        self.os_hooks.open_file(&path);
                    }
                    MailEvent::OpenUrl(url) => {
                        self.os_hooks.open_url(&url);
                    }
                    MailEvent::GmailOAuthLaunch { auth_url, .. } => {
                        self.os_hooks.open_url(&auth_url);
                    }
                    MailEvent::GmailOAuthFinished => {}
                    MailEvent::CalendarAccountsChanged => {
                        if let Some(ref cal) = self.calendar_engine {
                            cal.notify_accounts_changed();
                        }
                        changed = true;
                    }
                    MailEvent::OpenMailto(payload) => {
                        self.state.open_mailto_draft(payload);
                        self.animate_camera_to_focus();
                        changed = true;
                    }
                    MailEvent::AttachmentReady {
                        message_id,
                        attachment_id,
                        mime_type,
                        local_path,
                    } => {
                        let fallback_name = local_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("attachment")
                            .to_string();
                        let fallback_size =
                            std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
                        let mut filename = fallback_name;
                        let mut size_bytes = fallback_size;
                        let mut resolved_mime = mime_type;
                        'find_att: for thread in &self.state.store.mail.threads {
                            for msg in &thread.messages {
                                if msg.id == message_id
                                    && let Some(att) =
                                        msg.attachments.iter().find(|a| a.id == attachment_id)
                                {
                                    if !att.filename.is_empty() {
                                        filename = att.filename.clone();
                                    }
                                    if att.size_bytes > 0 {
                                        size_bytes = att.size_bytes;
                                    }
                                    if !att.mime_type.is_empty() {
                                        resolved_mime = att.mime_type.clone();
                                    }
                                    break 'find_att;
                                }
                            }
                        }
                        let meta = superapp_core::FileCardAttachmentMeta {
                            filename,
                            mime_type: resolved_mime,
                            size_bytes,
                            message_id: Some(message_id.clone()),
                            draft_id: None,
                        };
                        if self
                            .state
                            .open_downloaded_attachment_if_origin_live(
                                &message_id,
                                &attachment_id,
                                local_path.to_string_lossy().into_owned(),
                                meta,
                            )
                            .is_some()
                        {
                            self.animate_camera_to_focus();
                        }
                        changed = true;
                    }
                    MailEvent::DraftCreated { draft } => {
                        self.state.open_prepared_draft(*draft);
                        self.animate_camera_to_focus();
                        changed = true;
                    }
                    MailEvent::ThreadLoaded(thread) => {
                        self.state.apply_mail_thread_loaded(*thread);
                        changed = true;
                    }
                    MailEvent::ThreadLoadFailed { thread_id } => {
                        self.state.apply_mail_thread_load_failed(&thread_id);
                        changed = true;
                    }
                }
            }
        }

        for uri in self.os_hooks.drain_pending_mailto_urls() {
            if let Some(payload) = parse_mailto_uri(&uri) {
                self.state.open_mailto_draft(payload);
                self.animate_camera_to_focus();
                changed = true;
            }
        }

        let now_ms = self.now_ms(cx);
        if self.state.tick_draft_autosave(now_ms) > 0 {
            changed = true;
        }
        if self.state.enqueue_dirty_calendar_draft_saves() > 0 {
            changed = true;
        }

        // Smart 650ms dwell auto-mark-read via core logical clock (only when window is active).
        if self.state.tick_auto_read(now_ms, self.window_active) {
            changed = true;
        }

        if changed {
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        } else {
            self.reschedule_core_timers(cx);
        }
    }

    pub(super) fn refresh_mail_fts(&mut self, panel_id: PanelId) {
        if !self.state.store.mail_live_mode {
            return;
        }
        let Some(PanelState::MailInbox { list, .. }) =
            self.state.panels.get(&panel_id).map(|p| &p.state)
        else {
            return;
        };
        let free_text: String = list
            .filter_text
            .split_whitespace()
            .filter(|tok| !tok.starts_with('@'))
            .collect::<Vec<_>>()
            .join(" ");
        if free_text.is_empty() {
            self.state.set_mail_fts_matches(None);
        } else if let Some(ref engine) = self.mail_engine {
            let hits = engine.search_fts_blocking(free_text);
            self.state.set_mail_fts_matches(Some(hits));
        }
    }

    pub(super) fn pick_attachment_async(
        &mut self,
        panel_id: PanelId,
        draft_id: String,
        cx: &mut Context<Self>,
    ) {
        let hooks = Arc::clone(&self.os_hooks);
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { hooks.pick_attachment_dialog() })
                .await;
            let Some(path) = picked else { return };
            let Ok(meta) = std::fs::metadata(&path) else {
                return;
            };
            let filename = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment")
                .to_string();
            let mime = path
                .extension()
                .and_then(|s| s.to_str())
                .map(guess_mime_from_ext)
                .unwrap_or("application/octet-stream")
                .to_string();
            let att_seq = NEXT_LOCAL_ATT_ID.fetch_add(1, Ordering::Relaxed);
            let chip = AttachmentChip {
                id: format!("local-att-{att_seq}"),
                filename,
                mime_type: mime,
                size_bytes: meta.len(),
                downloaded: true,
                local_path: Some(path.to_string_lossy().into_owned()),
                removable: true,
            };
            let _ = this.update(cx, |shell, cx| {
                if shell
                    .state
                    .add_draft_attachment(Some(panel_id), &draft_id, chip)
                {
                    let now_ms = shell.now_ms(cx);
                    shell.state.note_draft_edited(now_ms);
                    shell.notify_state_changed(cx);
                }
            });
        })
        .detach();
    }
}
