//! Pure domain models for Superapp v2 E2EE Device Sync (`system.sync`).
//!
//! Security law: NO plaintext `master_key`, pairing token, `auth_token`, `admin_token`, or
//! `relay_access_token` ever appears in these structs (preventing accidental leakage via
//! `Debug`, `Serialize`, `EffectLog`, `system.effects_recent`, or Android JNI snapshots).

/// Opaque handle referencing a process-local `Zeroizing` one-shot secret slot in the host shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncSecretHandle(pub u64);

/// High-level sync connection / health state rendered in `system.sync`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SyncConnectionState {
    #[default]
    NotConfigured,
    Connecting,
    Synced,
    Syncing,
    Offline,
    WrongSyncKey,
    RelayKeycheckTampered,
    AccountRetired,
    QuotaExceeded,
    AuthError(String),
    Error(String),
}

impl SyncConnectionState {
    pub fn label(&self) -> String {
        match self {
            Self::NotConfigured => "Not configured".into(),
            Self::Connecting => "Connecting…".into(),
            Self::Synced => "Synced".into(),
            Self::Syncing => "Syncing…".into(),
            Self::Offline => "Offline".into(),
            Self::WrongSyncKey => "Wrong Sync Key".into(),
            Self::RelayKeycheckTampered => "Relay keycheck tampered".into(),
            Self::AccountRetired => "Account retired (re-pair needed)".into(),
            Self::QuotaExceeded => "Relay storage quota full".into(),
            Self::AuthError(msg) => format!("Auth error · {msg}"),
            Self::Error(msg) => format!("Sync error · {msg}"),
        }
    }

    pub fn is_alert(&self) -> bool {
        matches!(
            self,
            Self::WrongSyncKey
                | Self::RelayKeycheckTampered
                | Self::AccountRetired
                | Self::QuotaExceeded
                | Self::AuthError(_)
                | Self::Error(_)
        )
    }
}

/// One paired device row from replicated `sync_devices`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncDeviceRecord {
    pub device_id: String,
    pub short_id: String,
    pub name: String,
    pub platform: String,
    pub last_seen_ms: i64,
    pub last_seen_label: String,
    pub is_this_device: bool,
    pub hidden: bool,
}

/// Read-only Step-1 Join Preview (displayed BEFORE any local data is uploaded).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncJoinPreview {
    pub preview_token_handle: SyncSecretHandle,
    pub account_fingerprint: String,
    pub relay_host: String,
    pub clock_rebase: bool,
    pub local_chat_count: usize,
    pub paired_devices: Vec<SyncDeviceRecord>,
}

/// Full hydrated sync snapshot pushed from `SyncEngine` into `ShellState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncHydration {
    pub configured: bool,
    pub state: SyncConnectionState,
    pub device_id: String,
    pub device_short_id: String,
    pub device_name: String,
    pub account_fingerprint: String,
    pub relay_host: String,
    pub pending_outbox_count: usize,
    pub applied_server_seq: i64,
    pub quarantined_count: usize,
    pub deferred_count: usize,
    pub local_dead_letter_count: usize,
    pub rebase_buffer_count: usize,
    pub high_water_warning: bool,
    pub clock_skew_notice: Option<String>,
    pub last_sync_label: String,
    pub status_detail: Option<String>,
    pub devices: Vec<SyncDeviceRecord>,
    pub join_preview: Option<SyncJoinPreview>,
}
