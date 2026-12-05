//! Live `superapp-sync` runtime host integration for the macOS GPUI desktop shell:
//! - Startup migration barrier (`ensure_unified_db` -> `migrate_agents_schema_at_startup` ->
//!   `SyncEngine::start` -> `AgentEngine::start(defer_startup_sweep)`).
//! - Purely async `smol::channel` `SyncEvent` bridge (0% idle CPU, zero polling timers).
//! - Process-local `Zeroizing` [`superapp_sync::SyncSecretVault`] handle resolution so raw
//!   pairing tokens / relay access tokens NEVER enter `ShellState`, `Effect`, or `EffectLog`.
//! - Hardened macOS `.currentHostOnly` + `ConcealedType`/`TransientType` clipboard copy with
//!   60-second conditional SHA-256 auto-clear for `Effect::SyncCopyPairingToken`.

use std::sync::Arc;
use std::time::Duration;

use gpui::Context;
use superapp_core::{Effect, PanelId, PanelState};
use superapp_sync::{
    HttpWsTransport, SyncCommand, SyncCredentialStore, SyncEngine, SyncEngineConfig, SyncEvent,
    SyncJoinMode,
};

use super::SuperappShell;
use super::deps::SyncRuntimeMode;

#[cfg(target_os = "macos")]
fn default_macos_device_name() -> String {
    if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        && out.status.success()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    "Mac".into()
}

#[cfg(not(target_os = "macos"))]
fn default_macos_device_name() -> String {
    "Desktop".into()
}

impl SuperappShell {
    /// Starts `SyncEngine` BEFORE `AgentEngine` and returns `startup_catchup_required` so
    /// `AgentEngine` defers durable interrupted-run sweeps until initial catch-up finishes.
    pub(super) fn start_sync_runtime(
        &mut self,
        mode: SyncRuntimeMode,
        cx: &mut Context<Self>,
    ) -> bool {
        let (engine, event_rx) = match mode {
            SyncRuntimeMode::Disabled => return false,
            SyncRuntimeMode::Injected { engine, event_rx } => (engine, event_rx),
            SyncRuntimeMode::Production => {
                let agent_cfg = superapp_agents::AgentEngineConfig::macos_default();
                let db_path = match superapp_storage::ensure_unified_db(&agent_cfg.data_dir) {
                    Ok(p) => p,
                    Err(e) => {
                        self.state.apply_sync_effect_outcome(
                            None,
                            false,
                            format!("Failed to initialize unified database: {e}"),
                        );
                        return false;
                    }
                };
                if let Err(e) =
                    superapp_agents::migrate_agents_schema_at_startup(&db_path, &agent_cfg.data_dir)
                {
                    self.state.apply_sync_effect_outcome(
                        None,
                        false,
                        format!("Agents v3 migration failed: {e}"),
                    );
                    return false;
                }

                // Decide startup catch-up deferral directly from `superapp.db` BEFORE attempting
                // `SyncEngine::start` so a startup/Keychain failure on a configured/cloned DB
                // NEVER fails open and lets `AgentEngine` sweep a source device's live runs!
                let configured_in_db =
                    superapp_storage::sync_meta::db_has_configured_sync_account(&db_path);

                #[cfg(target_os = "macos")]
                let creds: Arc<dyn SyncCredentialStore> =
                    Arc::new(superapp_sync::MacSyncKeychainStore::default());
                #[cfg(not(target_os = "macos"))]
                let creds: Arc<dyn SyncCredentialStore> =
                    Arc::new(superapp_sync::MemorySyncCredentialStore::new());

                #[cfg(target_os = "macos")]
                let install_fp = superapp_sync::macos_install_fingerprint();
                #[cfg(not(target_os = "macos"))]
                let install_fp = String::new();

                let sync_cfg = SyncEngineConfig::new(
                    db_path,
                    default_macos_device_name(),
                    "macOS",
                    install_fp,
                );
                let transport = Arc::new(HttpWsTransport::new());
                let (ev_tx, ev_rx) = smol::channel::unbounded::<SyncEvent>();

                match SyncEngine::start(
                    sync_cfg,
                    creds,
                    transport,
                    Arc::new(move |ev| {
                        let _ = ev_tx.try_send(ev);
                    }),
                ) {
                    Ok(eng) => (Arc::new(eng), ev_rx),
                    Err(err) => {
                        self.state.apply_sync_effect_outcome(
                            None,
                            false,
                            format!("Device Sync unavailable: {err}"),
                        );
                        return configured_in_db;
                    }
                }
            }
        };

        let catchup_required = engine.startup_catchup_required;
        self.sync_engine = Some(engine);

        self._sync_host_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(ev) = event_rx.recv().await {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.handle_sync_event(ev, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));

        catchup_required
    }

    pub(super) fn handle_sync_event(&mut self, ev: SyncEvent, cx: &mut Context<Self>) {
        match ev {
            SyncEvent::Hydrated(hyd) => {
                self.state.apply_sync_hydration(*hyd);
            }
            SyncEvent::RemoteApplied {
                touched_tables,
                touched_chat_ids,
            } => {
                if let Some(ref notes) = self.notes_engine {
                    notes.notify_external_db_change(touched_tables.iter().cloned().collect());
                }
                if touched_tables
                    .iter()
                    .any(|t| t == "rss_feeds" || t == "rss_seen")
                    && let Some(ref rss) = self.rss_engine
                {
                    rss.notify_remote_sync();
                }
                if let Some(ref cp) = self.custom_panel_engine {
                    cp.notify_tables_changed(Some(touched_tables.clone()));
                }
                if let Some(ref agent) = self.agent_engine {
                    agent.notify_external_db_change(touched_tables, touched_chat_ids);
                }
                self.refresh_sql_explorer_snapshot_async(cx);
            }
            SyncEvent::CatchupComplete { .. } => {
                if let Some(ref agent) = self.agent_engine {
                    agent.notify_sync_catchup_complete();
                }
            }
            SyncEvent::DeviceIdentityRotated { old_device_id, .. } => {
                if let Some(ref agent) = self.agent_engine {
                    agent.notify_device_identity_rotated(old_device_id);
                }
            }
            SyncEvent::JoinPreviewReady { preview, effect_id } => {
                if let Some(eid) = effect_id {
                    self.state.effects.mark_applied(eid);
                }
                self.state.apply_sync_join_preview(preview);
            }
            SyncEvent::EffectOutcome {
                effect_id,
                ok,
                detail,
            } => {
                self.state
                    .apply_sync_effect_outcome(Some(effect_id), ok, detail);
            }
        }
        self.flush_effects(cx);
        self.notify_state_changed(cx);
    }

    /// Updates a form field on `panel_id`, intercepting sensitive `system.sync` fields
    /// (`"pairing_token"`, `"relay_token"`) into the host-local `Zeroizing` [`SyncSecretVault`]
    /// so plaintext secrets NEVER enter `ShellState` or `PanelState`!
    pub(super) fn set_form_field_or_secret(
        &mut self,
        panel_id: PanelId,
        field_id: &str,
        value: String,
    ) -> bool {
        let is_sync_secret = matches!(
            self.state.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::SystemSync { .. })
        ) && matches!(field_id, "relay_token" | "pairing_token");

        if is_sync_secret {
            let (handle, char_len) =
                self.sync_secret_vault
                    .set_field_secret(panel_id.0, field_id, value);
            self.state
                .set_sync_secret_handle(panel_id, field_id, handle, char_len)
        } else {
            self.state.set_panel_form_field(panel_id, field_id, value)
        }
    }

    pub(super) fn dispatch_sync_effect(
        &mut self,
        eid: u64,
        eff: Effect,
        cx: &mut Context<Self>,
    ) {
        let Some(sync_engine) = self.sync_engine.clone() else {
            self.state.apply_sync_effect_outcome(
                Some(eid),
                false,
                "Device Sync engine is not running".into(),
            );
            return;
        };

        match eff {
            Effect::SyncNow => {
                sync_engine.send(SyncCommand::SyncNow { reply: None });
            }
            Effect::SyncCreateAccount {
                relay_url,
                relay_token_handle,
                device_name,
            } => {
                let relay_access_token =
                    relay_token_handle.and_then(|h| self.sync_secret_vault.take_handle(h));
                sync_engine.send(SyncCommand::CreateAccount {
                    relay_url,
                    relay_access_token,
                    device_name: (!device_name.trim().is_empty()).then_some(device_name),
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncPreviewJoin { token_handle } => {
                let Some(token) = self.sync_secret_vault.peek_handle(token_handle) else {
                    self.state.apply_sync_effect_outcome(
                        Some(eid),
                        false,
                        "Pairing token expired — paste it again to preview".into(),
                    );
                    return;
                };
                sync_engine.send(SyncCommand::PreviewJoin {
                    pairing_token: token,
                    preview_handle: token_handle,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncConfirmJoin {
                token_handle,
                upload_local_chats,
                device_name,
            } => {
                let Some(token) = self.sync_secret_vault.take_handle(token_handle) else {
                    self.state.apply_sync_effect_outcome(
                        Some(eid),
                        false,
                        "Pairing token expired — paste and preview again".into(),
                    );
                    return;
                };
                let mode = if upload_local_chats {
                    SyncJoinMode::UploadLocalChats
                } else {
                    SyncJoinMode::DownloadOnly
                };
                sync_engine.send(SyncCommand::ConfirmJoin {
                    pairing_token: token,
                    mode,
                    device_name: (!device_name.trim().is_empty()).then_some(device_name),
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncDisconnect => {
                sync_engine.send(SyncCommand::Disconnect {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncSaveDeviceName { name } => {
                sync_engine.send(SyncCommand::SaveDeviceName {
                    name,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncCopyPairingToken => {
                let os_hooks = Arc::clone(&self.os_hooks);
                let sync_bg = Arc::clone(&sync_engine);
                let export_task = cx
                    .background_executor()
                    .spawn(async move { sync_bg.export_pairing_token_blocking() });
                self._clipboard_clear_task = Some(cx.spawn(async move |this, cx| {
                    let export_res = export_task.await;
                    match export_res {
                        Ok(token) => {
                            let copy_res = os_hooks.copy_sensitive_local_only(&token);
                            drop(token); // Immediately zeroize token buffer!
                            match copy_res {
                                Ok(digest) => {
                                    let _ = this.update(cx, |shell, cx| {
                                        shell.state.apply_sync_effect_outcome(
                                            Some(eid),
                                            true,
                                            "Pairing token copied (local clipboard only · auto-clears in 60s)"
                                                .into(),
                                        );
                                        shell.notify_state_changed(cx);
                                    });
                                    cx.background_executor()
                                        .timer(Duration::from_secs(60))
                                        .await;
                                    os_hooks.clear_clipboard_if_sha256_matches(&digest);
                                }
                                Err(err) => {
                                    let _ = this.update(cx, |shell, cx| {
                                        shell.state.apply_sync_effect_outcome(
                                            Some(eid),
                                            false,
                                            err,
                                        );
                                        shell.notify_state_changed(cx);
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            let _ = this.update(cx, |shell, cx| {
                                shell
                                    .state
                                    .apply_sync_effect_outcome(Some(eid), false, err);
                                shell.notify_state_changed(cx);
                            });
                        }
                    }
                }));
            }
            Effect::SyncRotateKey {
                retire_old_account,
                rebase_clocks,
            } => {
                if rebase_clocks {
                    sync_engine.send(SyncCommand::RotateAndRebaseClocks {
                        retire_old_account,
                        effect_id: Some(eid),
                        reply: None,
                    });
                } else {
                    sync_engine.send(SyncCommand::RotateSyncKey {
                        retire_old_account,
                        effect_id: Some(eid),
                        reply: None,
                    });
                }
            }
            Effect::SyncRetryQuarantined => {
                sync_engine.send(SyncCommand::RetryQuarantined {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncShareLocalChat { chat_id } => {
                sync_engine.send(SyncCommand::ShareLocalChat {
                    chat_id,
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncImportRebaseBuffer => {
                sync_engine.send(SyncCommand::ImportRebaseBuffer {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            Effect::SyncDiscardRebaseBuffer => {
                sync_engine.send(SyncCommand::DiscardRebaseBuffer {
                    effect_id: Some(eid),
                    reply: None,
                });
            }
            _ => {}
        }
    }
}
