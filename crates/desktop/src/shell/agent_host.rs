//! Live `superapp-agents` runtime host integration for the macOS GPUI desktop shell:
//! - Purely async `smol::channel` `AgentEngine` wakeup bridge (0% idle CPU, zero blocking
//!   `Condvar`, safe inside GPUI `VisualTestContext`)
//! - `AgentEvent` -> `ShellState` application (hydration, `ChatCreated` panel re-keying,
//!   throttled live streaming tail, synchronous `CoreShell` tool execution, effect outcomes)
//! - Synchronizes open live chat IDs to `AgentEngine` and refreshes live SQL Explorer snapshots.

use std::sync::Arc;

use gpui::Context;
use superapp_agents::{AgentCredentialStore, AgentEngine, AgentEngineConfig, AgentEvent};
use superapp_core::PanelId;

use super::SuperappShell;
use super::deps::AgentRuntimeMode;

impl SuperappShell {
    pub(super) fn start_agent_runtime(&mut self, mode: AgentRuntimeMode, cx: &mut Context<Self>) {
        let (engine, wake_rx) = match mode {
            AgentRuntimeMode::Disabled => return,
            AgentRuntimeMode::Injected { engine, wake_rx } => (engine, wake_rx),
            AgentRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let config = AgentEngineConfig::macos_default();

                #[cfg(target_os = "macos")]
                let creds: Arc<dyn AgentCredentialStore> = Arc::new(
                    superapp_agents::MacAgentKeychainStore::new(config.data_dir.clone()),
                );
                #[cfg(not(target_os = "macos"))]
                let creds: Arc<dyn AgentCredentialStore> =
                    Arc::new(superapp_agents::MemoryAgentCredentialStore::default());

                #[cfg(target_os = "macos")]
                let mail_creds: Option<Arc<dyn superapp_mail::CredentialStore>> =
                    Some(Arc::new(superapp_mail::MacKeychainStore::default()));
                #[cfg(not(target_os = "macos"))]
                let mail_creds: Option<Arc<dyn superapp_mail::CredentialStore>> = None;

                let engine = match AgentEngine::start(config, creds, mail_creds, move || {
                    let _ = wake_tx.try_send(());
                }) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_agent_effect_outcome(
                            None,
                            false,
                            format!("Agent engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx))
            }
        };

        self.agent_engine = Some(engine);
        self.sync_open_agent_chats();
        self.refresh_sql_explorer_snapshot_async(cx);
        self.poll_agent_runtime(cx);

        let Some(rx) = wake_rx else {
            return;
        };

        self._agent_host_task = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_agent_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_agent_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.agent_engine.clone() else {
            return;
        };
        let events = engine.drain_events();
        if events.is_empty() {
            return;
        }

        let mut changed = false;
        for ev in events {
            match ev {
                AgentEvent::Hydrated(hydration) => {
                    self.state.apply_agent_hydration(hydration);
                    changed = true;
                }
                AgentEvent::ChatCreated { panel_id, chat_id } => {
                    self.state
                        .apply_agent_chat_created(PanelId(panel_id), chat_id);
                    changed = true;
                }
                AgentEvent::StreamDelta { chat_id, tail } => {
                    if self.state.apply_agent_stream_delta(chat_id, tail) {
                        changed = true;
                    }
                }
                AgentEvent::ExecuteCoreAction {
                    chat_id,
                    run_id,
                    call_id,
                    action_name,
                    input_json,
                } => {
                    // Guard against stale queued actions from timed-out, stopped, or deleted runs.
                    if !engine.is_call_live(run_id, call_id) {
                        continue;
                    }
                    // Synchronously persist any newly created/updated draft into unified
                    // `superapp.db` directly from the returned record (immune to `EffectLog` cap)
                    // before replying so a same-batch `mail.send_draft` approval card sees exact data!
                    if let Some(saved_draft) = self.state.execute_agent_core_action(
                        chat_id,
                        call_id,
                        &action_name,
                        &input_json,
                    ) && let Ok(mail_db) = superapp_mail::MailDb::open(engine.db_path())
                    {
                        let _ = mail_db.upsert_draft(&saved_draft);
                    }
                    self.animate_camera_to_focus();
                    changed = true;
                }
                AgentEvent::EffectOutcome {
                    effect_id,
                    ok,
                    message,
                } => {
                    self.state
                        .apply_agent_effect_outcome(effect_id, ok, message);
                    changed = true;
                }
            }
        }

        if changed {
            self.sync_open_agent_chats();
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    pub(super) fn sync_open_agent_chats(&mut self) {
        let Some(ref engine) = self.agent_engine else {
            return;
        };
        let open_ids = self.state.open_agent_chat_ids();
        if open_ids != self.last_open_agent_chats {
            self.last_open_agent_chats = open_ids.clone();
            engine.set_open_chats(open_ids);
        }
    }

    /// Loads the unified `superapp.db` SQL Explorer snapshot off the UI thread (coalesced so
    /// typing, scrolling, and agent streaming NEVER stall on database table scans).
    pub(super) fn refresh_sql_explorer_snapshot_async(&mut self, cx: &mut Context<Self>) {
        if self.sql_refresh_in_flight {
            return;
        }
        let db_path = self
            .agent_engine
            .as_ref()
            .map(|e| e.db_path().to_path_buf())
            .or_else(|| self.mail_engine.as_ref().map(|e| e.db_path().to_path_buf()));
        let Some(path) = db_path else {
            return;
        };
        self.sql_refresh_in_flight = true;
        let bg = cx.background_executor().spawn(async move {
            superapp_storage::load_sql_explorer_snapshot(&path, superapp_core::default_registry())
        });
        self._sql_refresh_task = Some(cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |shell, cx| {
                shell.sql_refresh_in_flight = false;
                if let Ok(tables) = res {
                    shell.state.apply_sql_explorer_snapshot(tables);
                    shell.invalidate_view_caches();
                    cx.notify();
                }
            });
        }));
    }
}
