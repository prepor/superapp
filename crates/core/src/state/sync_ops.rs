//! Live E2EE Device Sync state-machine operations (`crates/core/src/state/sync_ops.rs`).
//!
//! Security & UX invariants (`docs/SYNC_SPEC.md` §3.4 & §7):
//! - NEVER stores plaintext `master_key`, pairing tokens, or `relay_access_token` in
//!   `ShellState`, `PanelState`, `Effect`, `EffectLog`, `Debug`, or `Serialize`.
//! - Offline stays completely quiet inside `system.sync` (ZERO global alerts).
//! - Fatal/actionable sync states (`WrongSyncKey`, `RelayKeycheckTampered`, `AccountRetired`,
//!   `QuotaExceeded`, `AuthError`, `Error`) raise a single deduplicated Vermilion `GlobalAlert`
//!   whose action opens `system.sync`, and auto-dismiss once sync recovers.

use crate::apps::PanelState;
use crate::panel::{PanelId, PanelKey};
use crate::sync_model::{SyncConnectionState, SyncHydration, SyncJoinPreview, SyncSecretHandle};
use crate::ui::{NavTarget, Tone};

use super::{GlobalAlertAction, OverlayMode, ShellState};

impl ShellState {
    /// Applies a fresh [`SyncHydration`] snapshot from the background `SyncEngine`.
    pub fn apply_sync_hydration(&mut self, hydration: SyncHydration) {
        // Preserve any active two-step join preview unless the account just became configured
        // or hydration explicitly replaced it.
        let prev_preview = self.store.sync.join_preview.take();
        let mut hydration = hydration;
        if hydration.join_preview.is_none() && !hydration.configured {
            hydration.join_preview = prev_preview;
        }
        let next_state = hydration.state.clone();
        let next_device_name = hydration.device_name.clone();
        let next_relay_host = hydration.relay_host.clone();
        let next_detail = hydration.status_detail.clone();
        let is_configured = hydration.configured;
        self.store.sync = hydration;

        // Refresh open `system.sync` panels: unlock submitted flag and pre-fill empty inputs.
        for panel in self.panels.values_mut() {
            if let PanelState::SystemSync {
                device_name_input,
                relay_url_input,
                submitted,
                ..
            } = &mut panel.state
            {
                *submitted = false;
                if device_name_input.trim().is_empty() && !next_device_name.is_empty() {
                    *device_name_input = next_device_name.clone();
                }
                if relay_url_input.trim().is_empty() && !next_relay_host.is_empty() {
                    *relay_url_input = format!("https://{next_relay_host}");
                }
            }
        }

        // Deduplicated global alert management:
        // - Clear any prior `system.sync` global alerts first so alerts never stack.
        self.global_alerts.retain(|a| {
            !matches!(
                &a.action,
                GlobalAlertAction::OpenPanel(t) if t.kind == "system.sync"
            )
        });

        // - `Offline` / `Synced` / `Syncing` / `Connecting` / `NotConfigured` stay strictly quiet!
        // - Fatal/actionable states surface ONE Vermilion global alert pointing to `system.sync`.
        if is_configured && next_state.is_alert() {
            let msg = match &next_state {
                SyncConnectionState::WrongSyncKey => {
                    "Device Sync key mismatch — re-pair with current pairing token".into()
                }
                SyncConnectionState::RelayKeycheckTampered => {
                    "Device Sync paused: relay keycheck mismatch detected".into()
                }
                SyncConnectionState::AccountRetired => {
                    "Device Sync account retired — paste new pairing token to re-pair".into()
                }
                SyncConnectionState::QuotaExceeded => {
                    "Device Sync relay storage quota full".into()
                }
                SyncConnectionState::AuthError(e) => format!("Device Sync auth error: {e}"),
                SyncConnectionState::Error(e) => {
                    next_detail.unwrap_or_else(|| format!("Device Sync error: {e}"))
                }
                _ => next_state.label(),
            };
            self.push_global_alert(
                msg,
                Tone::Alert,
                "Open Sync",
                GlobalAlertAction::OpenPanel(NavTarget::new(
                    "system.sync",
                    "overview",
                    "Device Sync",
                )),
                None,
            );
        }
    }

    /// Applies the Step-1 Read-Only Join Preview so `system.sync` shows account fingerprint,
    /// relay host, paired devices, and local chat count BEFORE any local data is uploaded.
    pub fn apply_sync_join_preview(&mut self, preview: SyncJoinPreview) {
        self.store.sync.join_preview = Some(preview);
        for panel in self.panels.values_mut() {
            if let PanelState::SystemSync { submitted, .. } = &mut panel.state {
                *submitted = false;
            }
        }
    }

    /// Applies completion / failure for a dispatched `Effect::Sync*`.
    pub fn apply_sync_effect_outcome(
        &mut self,
        effect_id: Option<u64>,
        ok: bool,
        detail: String,
    ) {
        if let Some(eid) = effect_id {
            if ok {
                self.effects.mark_applied(eid);
            } else {
                self.effects.mark_failed(eid, detail.clone());
            }
        }
        self.store.sync.status_detail = Some(detail.clone());
        for panel in self.panels.values_mut() {
            if let PanelState::SystemSync { submitted, .. } = &mut panel.state {
                *submitted = false;
            }
        }
        if !ok {
            self.global_alerts.retain(|a| {
                !matches!(
                    &a.action,
                    GlobalAlertAction::OpenPanel(t) if t.kind == "system.sync"
                )
            });
            self.push_global_alert(
                format!("Device Sync: {detail}"),
                Tone::Alert,
                "Open Sync",
                GlobalAlertAction::OpenPanel(NavTarget::new(
                    "system.sync",
                    "overview",
                    "Device Sync",
                )),
                effect_id,
            );
        }
    }

    /// Updates ONLY the opaque [`SyncSecretHandle`] + masked bullet length for a secret field
    /// (`"relay_token"` or `"pairing_token"`) on `system.sync`. Plaintext secrets NEVER enter `ShellState`.
    pub fn set_sync_secret_handle(
        &mut self,
        panel_id: PanelId,
        field_id: &str,
        handle: Option<SyncSecretHandle>,
        char_len: usize,
    ) -> bool {
        let Some(panel) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        panel.set_sync_secret_handle(field_id, handle, char_len)
    }

    /// Opens or focuses the dedicated `Device Sync` system panel (`system.sync`).
    pub fn open_sync_panel(&mut self, in_sidebar: bool) {
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
        self.overview_open = false;
        self.blur_all_list_filters(None);
        let key = PanelKey::new("system.sync", "overview");
        if let Some(existing) = self.find_existing_by_key(&key) {
            self.focus_panel(existing.panel_id);
        } else if in_sidebar {
            self.launch_into_sidebar(key, true);
        } else {
            self.launch_into_new_locus(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::Effect;
    use crate::sync_model::SyncDeviceRecord;

    #[test]
    fn system_sync_never_stores_plaintext_secrets_in_panel_view_or_effects() {
        let mut state = ShellState::demo();
        state.open_sync_panel(true);
        let pid = state.focused_panel_id().unwrap();

        // Populate non-secret URL + opaque secret handles ONLY.
        assert!(state.set_panel_form_field(pid, "relay_url", "https://sync.example.com".into()));
        assert!(state.set_sync_secret_handle(pid, "relay_token", Some(SyncSecretHandle(7)), 12));
        assert!(state.set_sync_secret_handle(pid, "pairing_token", Some(SyncSecretHandle(9)), 40));

        // Direct set_panel_form_field on secret field names MUST be rejected!
        assert!(!state.set_panel_form_field(pid, "pairing_token", "superapp-sync-v1:LEAK".into()));
        assert!(!state.set_panel_form_field(pid, "relay_token", "sk-relay-LEAK".into()));

        // Verify PanelView renders masked bullets and never contains secret strings.
        let view = state.panel_view(pid).unwrap();
        let dbg = format!("{view:?}");
        assert!(!dbg.contains("LEAK"));
        assert!(dbg.contains("Preview Account"));
        assert!(dbg.contains("Create Account"));

        // Step 1: Preview Join emits handle-only Effect::SyncPreviewJoin!
        state.run_panel_action(pid, "sync.preview_join");
        let last = state.effects.records().last().unwrap();
        assert_eq!(
            last.effect,
            Effect::SyncPreviewJoin {
                token_handle: SyncSecretHandle(9)
            }
        );
        let payload = last.effect.payload_text();
        assert!(payload.contains("token: [redacted]"));
        assert!(!payload.contains("LEAK"));

        // Step 2: Apply Join Preview -> displays fingerprint, relay host, local chat count, devices.
        state.apply_sync_join_preview(SyncJoinPreview {
            preview_token_handle: SyncSecretHandle(9),
            account_fingerprint: "ABCD-1234-EF56".into(),
            relay_host: "sync.example.com".into(),
            clock_rebase: false,
            local_chat_count: 3,
            paired_devices: vec![SyncDeviceRecord {
                device_id: "dev-mac".into(),
                short_id: "dev-mac".into(),
                name: "MacBook Pro".into(),
                platform: "macOS".into(),
                last_seen_ms: 1700000000000,
                last_seen_label: "just now".into(),
                is_this_device: false,
                hidden: false,
            }],
        });
        let preview_view = state.panel_view(pid).unwrap();
        let preview_dbg = format!("{preview_view:?}");
        assert!(preview_dbg.contains("ABCD-1234-EF56"));
        assert!(preview_dbg.contains("Join & Upload 3 Chat(s)"));
        assert!(preview_dbg.contains("Join & Download Only"));

        // Confirm Join (Download Only) -> emits handle-only Effect::SyncConfirmJoin!
        state.run_panel_action(pid, "sync.confirm_join_download_only");
        let confirm = state.effects.records().last().unwrap();
        assert!(matches!(
            confirm.effect,
            Effect::SyncConfirmJoin {
                token_handle: SyncSecretHandle(9),
                upload_local_chats: false,
                ..
            }
        ));
    }

    #[test]
    fn offline_stays_quiet_while_fatal_sync_states_raise_and_clear_single_vermilion_alert() {
        let mut state = ShellState::demo();

        // Offline MUST stay quiet (zero global alerts!).
        state.apply_sync_hydration(SyncHydration {
            configured: true,
            state: SyncConnectionState::Offline,
            device_name: "MacBook Pro".into(),
            relay_host: "sync.example.com".into(),
            ..SyncHydration::default()
        });
        assert!(
            state.global_alerts.is_empty(),
            "Offline sync state must stay quiet with zero global alerts"
        );

        // Fatal AccountRetired MUST raise exactly ONE Vermilion alert pointing to system.sync.
        state.apply_sync_hydration(SyncHydration {
            configured: true,
            state: SyncConnectionState::AccountRetired,
            device_name: "MacBook Pro".into(),
            relay_host: "sync.example.com".into(),
            ..SyncHydration::default()
        });
        assert_eq!(state.global_alerts.len(), 1);
        assert_eq!(state.global_alerts[0].tone, Tone::Alert);
        assert_eq!(state.global_alerts[0].action_label, "Open Sync");

        // Repeated hydration in alert state must replace, NEVER pile up duplicate alerts!
        state.apply_sync_hydration(SyncHydration {
            configured: true,
            state: SyncConnectionState::WrongSyncKey,
            device_name: "MacBook Pro".into(),
            relay_host: "sync.example.com".into(),
            ..SyncHydration::default()
        });
        assert_eq!(state.global_alerts.len(), 1);

        // Recovery to Synced automatically clears the sync alert!
        state.apply_sync_hydration(SyncHydration {
            configured: true,
            state: SyncConnectionState::Synced,
            device_name: "MacBook Pro".into(),
            relay_host: "sync.example.com".into(),
            ..SyncHydration::default()
        });
        assert!(state.global_alerts.is_empty());
    }
}
