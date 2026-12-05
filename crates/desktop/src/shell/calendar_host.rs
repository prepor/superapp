//! Live `superapp-calendar` runtime host integration for the macOS GPUI desktop shell:
//! - Async `smol::channel` `CalendarEngine` wakeup bridge (0% idle CPU, zero blocking `Condvar`
//!   so GPUI `TestDispatcher::run_until_parked()` never deadlocks)
//! - Shares `MailEngine::token_manager()` for unified Google OAuth refresh serialization
//! - Applies `CalendarEvent::Hydrated`, `EffectOutcome`, and `AvailabilityUpdated` into `ShellState`
//! - Local FTS5 search over `calendar_events_fts` for `calendar.grid`, `calendar.agenda`, `calendar.month`

use std::sync::Arc;

use gpui::Context;
use superapp_accounts::{CredentialStore, GoogleTokenManager};
use superapp_calendar::{CalendarEngine, CalendarEvent};
use superapp_core::{PanelId, PanelState};

use super::SuperappShell;
use super::deps::CalendarRuntimeMode;

impl SuperappShell {
    pub(super) fn start_calendar_runtime(
        &mut self,
        mode: CalendarRuntimeMode,
        cx: &mut Context<Self>,
    ) {
        let (engine, wake_rx) = match mode {
            CalendarRuntimeMode::Disabled => return,
            CalendarRuntimeMode::Injected { engine, wake_rx } => (engine, wake_rx),
            CalendarRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let data_dir = superapp_mail::MailEngineConfig::macos_default().data_dir;
                let db_path = match superapp_storage::ensure_unified_db(&data_dir) {
                    Ok(p) => p,
                    Err(err) => {
                        self.state.apply_mail_effect_outcome(
                            None,
                            false,
                            format!("Calendar DB init failed: {err}"),
                        );
                        return;
                    }
                };

                // Share the exact same `GoogleTokenManager` as `MailEngine` whenever available so
                // concurrent Gmail + Calendar token refreshes serialize cleanly per account!
                let token_manager = if let Some(ref mail) = self.mail_engine {
                    mail.token_manager()
                } else {
                    #[cfg(target_os = "macos")]
                    let creds: Arc<dyn CredentialStore> = Arc::new(
                        superapp_accounts::MacKeychainStore::with_vault(
                            self.shared_secret_vault(&data_dir),
                        ),
                    );
                    #[cfg(not(target_os = "macos"))]
                    let creds: Arc<dyn CredentialStore> =
                        Arc::new(superapp_accounts::MemoryCredentialStore::default());
                    Arc::new(GoogleTokenManager::new(creds))
                };

                let engine = match CalendarEngine::start(
                    db_path,
                    token_manager,
                    Arc::new(move || {
                        let _ = wake_tx.try_send(());
                    }),
                ) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_mail_effect_outcome(
                            None,
                            false,
                            format!("Calendar engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx))
            }
        };

        self.calendar_engine = Some(engine);
        self.poll_calendar_runtime(cx);

        let Some(rx) = wake_rx else {
            return;
        };

        self._calendar_host_task = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_calendar_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_calendar_runtime(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;

        if let Some(engine) = self.calendar_engine.clone() {
            for ev in engine.drain_events() {
                match ev {
                    CalendarEvent::Hydrated(hydration) => {
                        let was_live = self.state.store.calendar.live_mode;
                        self.state.apply_calendar_hydration(*hydration);
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(superapp_core::CALENDAR_REACTIVE_TABLES);
                        }
                        if !was_live && self.state.store.calendar.live_mode {
                            self.refresh_restored_calendar_fts();
                        }
                        changed = true;
                    }
                    CalendarEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state
                            .apply_mail_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                    CalendarEvent::AvailabilityUpdated { .. } => {
                        if let Some(ref cp) = self.custom_panel_engine {
                            cp.notify_table_slice_changed(&["calendar_availability"]);
                        }
                        changed = true;
                    }
                }
            }
        }

        if self.state.enqueue_dirty_calendar_draft_saves() > 0 {
            changed = true;
        }

        if changed {
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    /// Runs local SQLite FTS5 search (`calendar_events_fts`) when the user types free-text
    /// inside `calendar.grid`, `calendar.agenda`, or `calendar.month`.
    pub(super) fn refresh_calendar_fts(&mut self, panel_id: PanelId) {
        if !self.state.store.calendar.live_mode {
            return;
        }
        let filter_text = match self.state.panels.get(&panel_id).map(|p| &p.state) {
            Some(PanelState::CalendarGrid { filter_text, .. }) => filter_text.clone(),
            Some(PanelState::CalendarMonth { filter_text, .. }) => filter_text.clone(),
            Some(PanelState::CalendarAgenda { list, .. }) => list.filter_text.clone(),
            _ => return,
        };
        let free_text: String = filter_text
            .split_whitespace()
            .filter(|tok| !tok.starts_with('@'))
            .collect::<Vec<_>>()
            .join(" ");
        if free_text.is_empty() {
            self.state.set_calendar_fts_matches(None);
        } else if let Some(ref engine) = self.calendar_engine {
            let hits = engine.search_events_fts(&free_text);
            self.state
                .set_calendar_fts_matches(Some(hits.into_iter().collect()));
        }
    }
}
