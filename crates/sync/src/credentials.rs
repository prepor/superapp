//! Durable secret storage for Device Sync (`master_key`, optional `relay_access_token`,
//! and Keychain/Keystore mirrored `device_id`) with mandatory read-back verification and
//! explicit `KeyInvalidated` vs `NotFound` distinction (`docs/SYNC_SPEC.md` §3.1, §3.5).

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::crypto::SyncMasterKey;

pub const KEY_SYNC_MASTER_KEY: &str = "sync_master_key";
pub const KEY_SYNC_RELAY_TOKEN: &str = "sync_relay_token";
pub const KEY_SYNC_DEVICE_ID: &str = "sync_device_id";
/// Single atomic staged-bundle slot storing JSON `{ master_key_b64, relay_access_token }` so
/// master key + relay token are NEVER split across separate Keychain writes or partially read.
pub const KEY_SYNC_STAGED_BUNDLE: &str = "sync_staged_bundle";
pub const KEY_SYNC_STAGED_MASTER_KEY: &str = "sync_staged_master_key";
pub const KEY_SYNC_STAGED_RELAY_TOKEN: &str = "sync_staged_relay_token";
pub const KEY_SYNC_PENDING_RETIRE: &str = "sync_pending_retire";

#[derive(Clone, Serialize, Deserialize, ZeroizeOnDrop)]
struct StagedCredentialRecord {
    master_key_b64: String,
    relay_access_token: Option<String>,
}

/// Outcome of resolving verified credentials for a specific committed `account_id`.
#[derive(Clone, Debug)]
pub enum ResolvedAccountBundle {
    Matched(SyncCredentialBundle),
    WrongKey,
    Missing,
}

/// Persisted credentials for a rotated-away old relay account awaiting durable `DELETE`
/// retirement (`410 account_retired`), stored ONLY in OS Keychain / Keystore (NEVER SQLite!).
#[derive(Clone, Serialize, Deserialize, ZeroizeOnDrop)]
pub struct PendingRetireAccount {
    #[zeroize(skip)]
    pub relay_url: String,
    #[zeroize(skip)]
    pub account_id: String,
    /// Active successor account ID that MUST be committed in `sync_self.account_id` (with
    /// backfill/rebase complete) BEFORE `account_id` is ever retired — prevents self-retiring
    /// the live account after a crash prior to SQLite account switch!
    #[zeroize(skip)]
    #[serde(default)]
    pub successor_account_id: String,
    pub auth_token: String,
    pub admin_token: String,
    pub relay_access_token: Option<String>,
}

impl std::fmt::Debug for PendingRetireAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingRetireAccount")
            .field("relay_url", &self.relay_url)
            .field("account_id", &self.account_id)
            .field("successor_account_id", &self.successor_account_id)
            .field("auth_token", &"<redacted>")
            .field("admin_token", &"<redacted>")
            .field("has_relay_access_token", &self.relay_access_token.is_some())
            .finish()
    }
}

/// Explicit secret retrieval outcome so Android D2D backup transfers (`KeyInvalidated`)
/// are distinguished cleanly from fresh unconfigured installs (`NotFound`).
#[derive(Clone, PartialEq, Eq)]
pub enum GetSecretResult {
    Found(Zeroizing<String>),
    NotFound,
    KeyInvalidated(String),
    Error(String),
}

impl std::fmt::Debug for GetSecretResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GetSecretResult::Found(_) => f.debug_tuple("Found").field(&"<redacted>").finish(),
            GetSecretResult::NotFound => f.write_str("NotFound"),
            GetSecretResult::KeyInvalidated(reason) => {
                f.debug_tuple("KeyInvalidated").field(reason).finish()
            }
            GetSecretResult::Error(err) => f.debug_tuple("Error").field(err).finish(),
        }
    }
}

/// Complete sync credential bundle loaded from OS Keychain / Keystore.
#[derive(Clone)]
pub struct SyncCredentialBundle {
    pub master_key: SyncMasterKey,
    pub relay_access_token: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for SyncCredentialBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncCredentialBundle")
            .field("master_key", &"<redacted>")
            .field("has_relay_access_token", &self.relay_access_token.is_some())
            .finish()
    }
}

pub trait SyncCredentialStore: Send + Sync + 'static {
    fn get_secret(&self, key: &str) -> GetSecretResult;
    fn set_secret(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete_secret(&self, key: &str) -> Result<(), String>;

    /// Persists `key = value` and immediately verifies durable read-back equality before
    /// returning `Ok(())` (`docs/SYNC_SPEC.md` §3.1).
    fn set_secret_verified(&self, key: &str, value: &str) -> Result<(), String> {
        self.set_secret(key, value)?;
        match self.get_secret(key) {
            GetSecretResult::Found(read_back) if read_back.as_str() == value => Ok(()),
            GetSecretResult::Found(_) => {
                Err(format!("credential store read-back mismatch for '{key}'"))
            }
            GetSecretResult::NotFound => Err(format!(
                "credential store read-back missing immediately after write for '{key}'"
            )),
            GetSecretResult::KeyInvalidated(reason) => Err(format!(
                "credential store key invalidated during write verification for '{key}': {reason}"
            )),
            GetSecretResult::Error(err) => Err(format!(
                "credential store read-back error for '{key}': {err}"
            )),
        }
    }

    /// Deletes `key` and verifies read-back reports `NotFound` before returning `Ok(())`.
    fn delete_secret_verified(&self, key: &str) -> Result<(), String> {
        self.delete_secret(key)?;
        match self.get_secret(key) {
            GetSecretResult::NotFound => Ok(()),
            GetSecretResult::Found(_) => {
                Err(format!("credential store delete read-back still present for '{key}'"))
            }
            GetSecretResult::KeyInvalidated(reason) => Err(format!(
                "credential store key invalidated during delete verification for '{key}': {reason}"
            )),
            GetSecretResult::Error(err) => Err(format!(
                "credential store delete read-back error for '{key}': {err}"
            )),
        }
    }

    fn load_bundle(&self) -> Result<Option<SyncCredentialBundle>, GetSecretResult> {
        let master_b64 = match self.get_secret(KEY_SYNC_MASTER_KEY) {
            GetSecretResult::Found(v) => v,
            GetSecretResult::NotFound => return Ok(None),
            other => return Err(other),
        };
        let master_key = SyncMasterKey::from_base64url(&master_b64)
            .map_err(|e| GetSecretResult::Error(e.to_string()))?;
        let relay_access_token = match self.get_secret(KEY_SYNC_RELAY_TOKEN) {
            GetSecretResult::Found(v) if !v.trim().is_empty() => Some(v),
            GetSecretResult::Found(_) | GetSecretResult::NotFound => None,
            other => return Err(other),
        };
        Ok(Some(SyncCredentialBundle {
            master_key,
            relay_access_token,
        }))
    }

    fn save_bundle_verified(
        &self,
        master_key: &SyncMasterKey,
        relay_access_token: Option<&str>,
        device_id: &str,
    ) -> Result<(), String> {
        let b64 = master_key.to_base64url();
        self.set_secret_verified(KEY_SYNC_MASTER_KEY, &b64)?;
        if let Some(tok) = relay_access_token.map(str::trim).filter(|s| !s.is_empty()) {
            self.set_secret_verified(KEY_SYNC_RELAY_TOKEN, tok)?;
        } else {
            self.delete_secret_verified(KEY_SYNC_RELAY_TOKEN)?;
        }
        if !device_id.is_empty() {
            self.set_secret_verified(KEY_SYNC_DEVICE_ID, device_id)?;
        }
        Ok(())
    }

    /// Reads the single atomic staged bundle slot, strictly propagating any read/decrypt/parse
    /// error instead of silently treating a missing/errored relay token as absent!
    fn load_staged_bundle_checked(&self) -> Result<Option<SyncCredentialBundle>, GetSecretResult> {
        let json = match self.get_secret(KEY_SYNC_STAGED_BUNDLE) {
            GetSecretResult::Found(v) => v,
            GetSecretResult::NotFound => return Ok(None),
            other => return Err(other),
        };
        let rec: StagedCredentialRecord = serde_json::from_str(&json).map_err(|e| {
            GetSecretResult::Error(format!("corrupt staged sync credential bundle: {e}"))
        })?;
        let master_key = SyncMasterKey::from_base64url(&rec.master_key_b64)
            .map_err(|e| GetSecretResult::Error(e.to_string()))?;
        let relay_access_token = rec
            .relay_access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_string()));
        Ok(Some(SyncCredentialBundle {
            master_key,
            relay_access_token,
        }))
    }

    /// Convenience helper (for assertions/tests); production resolution MUST use
    /// [`Self::load_staged_bundle_checked`] or [`Self::resolve_bundle_for_account`].
    fn load_staged_bundle(&self) -> Option<SyncCredentialBundle> {
        self.load_staged_bundle_checked().ok().flatten()
    }

    fn clear_staged_bundle(&self) -> Result<(), String> {
        self.delete_secret_verified(KEY_SYNC_STAGED_BUNDLE)?;
        // Best-effort cleanup of any legacy split staged keys.
        let _ = self.delete_secret(KEY_SYNC_STAGED_MASTER_KEY);
        let _ = self.delete_secret(KEY_SYNC_STAGED_RELAY_TOKEN);
        Ok(())
    }

    fn promote_staged_bundle_verified(
        &self,
        master_key: &SyncMasterKey,
        relay_access_token: Option<&str>,
        device_id: &str,
    ) -> Result<(), String> {
        // Only clear `KEY_SYNC_STAGED_BUNDLE` AFTER every live field (master_key, relay_token
        // set/delete, and device_id) is durably written and read-back verified!
        self.save_bundle_verified(master_key, relay_access_token, device_id)?;
        let _ = self.clear_staged_bundle();
        Ok(())
    }

    /// Ensures that if `KEY_SYNC_STAGED_BUNDLE` holds the ONLY complete credentials for the
    /// currently committed `committed_account_id` (due to an earlier failed/interrupted promotion),
    /// it is durably promoted into the live slot BEFORE any new transition may overwrite the
    /// staged slot. Fails closed without modifying `KEY_SYNC_STAGED_BUNDLE` if promotion fails!
    fn ensure_committed_bundle_promoted(
        &self,
        committed_account_id: &str,
        device_id: &str,
    ) -> Result<(), String> {
        let staged = match self.load_staged_bundle_checked() {
            Ok(s) => s,
            Err(GetSecretResult::KeyInvalidated(_)) => {
                // An invalidated keystore entry (e.g. Android D2D backup transfer) is
                // cryptographically unrecoverable; clear the dead alias so re-pair can proceed.
                let _ = self.clear_staged_bundle();
                None
            }
            Err(e) => {
                return Err(format!(
                    "Failed to inspect staged sync credentials before transition ({e:?}); retry or Disconnect to reset"
                ));
            }
        };
        if let Some(bundle) = staged
            && !committed_account_id.is_empty()
            && bundle.master_key.derive_keys().account_id == committed_account_id
        {
            self.promote_staged_bundle_verified(
                &bundle.master_key,
                bundle.relay_access_token.as_deref().map(String::as_str),
                device_id,
            )?;
        }
        Ok(())
    }

    /// Two-phase crash-atomic credential staging:
    /// 1. First finalizes any unpromoted staged bundle belonging to `current_committed_account_id`
    ///    so a second transition can NEVER overwrite the only complete copy of the committed key!
    /// 2. Atomically writes & read-back verifies `{ master_key_b64, relay_access_token }` into
    ///    `KEY_SYNC_STAGED_BUNDLE` + `KEY_SYNC_DEVICE_ID` WITHOUT overwriting live slots.
    fn stage_bundle_verified(
        &self,
        current_committed_account_id: &str,
        master_key: &SyncMasterKey,
        relay_access_token: Option<&str>,
        device_id: &str,
    ) -> Result<(), String> {
        // Step 1: NEVER overwrite an unpromoted committed bundle!
        self.ensure_committed_bundle_promoted(current_committed_account_id, device_id)?;

        // Step 2: Write complete atomic JSON staged bundle + device_id.
        let rec = StagedCredentialRecord {
            master_key_b64: master_key.to_base64url().as_str().to_string(),
            relay_access_token: relay_access_token
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        };
        let json = Zeroizing::new(
            serde_json::to_string(&rec)
                .map_err(|e| format!("failed to serialize staged sync bundle: {e}"))?,
        );
        let res = (|| {
            self.set_secret_verified(KEY_SYNC_STAGED_BUNDLE, &json)?;
            if !device_id.is_empty() {
                self.set_secret_verified(KEY_SYNC_DEVICE_ID, device_id)?;
            }
            Ok(())
        })();
        if res.is_err() {
            let _ = self.clear_staged_bundle();
        }
        res
    }

    /// Resolves the complete verified credential bundle matching `account_id`:
    /// - Checks `KEY_SYNC_STAGED_BUNDLE` FIRST so any partial live promotion (e.g. crash between
    ///   updating `KEY_SYNC_MASTER_KEY` and `KEY_SYNC_RELAY_TOKEN`) ALWAYS recovers the complete
    ///   staged bundle and finishes promoting all live fields before clearing `KEY_SYNC_STAGED_BUNDLE`!
    /// - Fails closed on any read error from `KEY_SYNC_STAGED_BUNDLE` so a partial promotion is
    ///   never masked by an incomplete/mixed live bundle.
    /// - Falls back to live `KEY_SYNC_MASTER_KEY` + `KEY_SYNC_RELAY_TOKEN` and clears any orphan
    ///   staged bundle belonging to a different (uncommitted) account.
    fn resolve_bundle_for_account(
        &self,
        account_id: &str,
        device_id: &str,
    ) -> Result<ResolvedAccountBundle, GetSecretResult> {
        let staged = self.load_staged_bundle_checked()?;
        if let Some(ref sb) = staged
            && sb.master_key.derive_keys().account_id == account_id
        {
            let _ = self.promote_staged_bundle_verified(
                &sb.master_key,
                sb.relay_access_token.as_deref().map(String::as_str),
                device_id,
            );
            return Ok(ResolvedAccountBundle::Matched(sb.clone()));
        }

        match self.load_bundle()? {
            Some(live) if live.master_key.derive_keys().account_id == account_id => {
                if staged.is_some() {
                    let _ = self.clear_staged_bundle();
                }
                Ok(ResolvedAccountBundle::Matched(live))
            }
            Some(_) => Ok(ResolvedAccountBundle::WrongKey),
            None => Ok(ResolvedAccountBundle::Missing),
        }
    }

    fn load_pending_retires(&self) -> Vec<PendingRetireAccount> {
        match self.get_secret(KEY_SYNC_PENDING_RETIRE) {
            GetSecretResult::Found(json) => {
                if let Ok(list) = serde_json::from_str::<Vec<PendingRetireAccount>>(&json) {
                    list
                } else if let Ok(single) = serde_json::from_str::<PendingRetireAccount>(&json) {
                    vec![single]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn save_pending_retires_verified(&self, list: &[PendingRetireAccount]) -> Result<(), String> {
        if list.is_empty() {
            return self.delete_secret(KEY_SYNC_PENDING_RETIRE);
        }
        let json = Zeroizing::new(
            serde_json::to_string(list)
                .map_err(|e| format!("failed to serialize pending retirements: {e}"))?,
        );
        self.set_secret_verified(KEY_SYNC_PENDING_RETIRE, &json)
    }

    /// Appends (deduplicating by `account_id`) a pending retirement so consecutive key rotations
    /// while an earlier `DELETE` is still retrying NEVER overwrite or drop the earlier account!
    fn enqueue_pending_retire_verified(&self, pending: PendingRetireAccount) -> Result<(), String> {
        let mut list = self.load_pending_retires();
        list.retain(|p| p.account_id != pending.account_id);
        list.push(pending);
        self.save_pending_retires_verified(&list)
    }

    fn remove_pending_retire_for(&self, account_id: &str) -> Result<(), String> {
        let mut list = self.load_pending_retires();
        let before = list.len();
        list.retain(|p| p.account_id != account_id);
        if list.len() == before {
            return Ok(());
        }
        self.save_pending_retires_verified(&list)
    }

    fn save_pending_retire_verified(&self, pending: &PendingRetireAccount) -> Result<(), String> {
        self.enqueue_pending_retire_verified(pending.clone())
    }

    fn load_pending_retire(&self) -> Option<PendingRetireAccount> {
        self.load_pending_retires().into_iter().next()
    }

    fn clear_pending_retire(&self) -> Result<(), String> {
        self.delete_secret(KEY_SYNC_PENDING_RETIRE)
    }

    fn clear_account_secrets(&self) -> Result<(), String> {
        self.delete_secret(KEY_SYNC_MASTER_KEY)?;
        let _ = self.delete_secret(KEY_SYNC_RELAY_TOKEN);
        let _ = self.clear_staged_bundle();
        Ok(())
    }
}

/// Deterministic in-memory credential store for unit/integration tests (supports fault injection
/// for per-key `KeyInvalidated` recovery and write failure tests).
#[derive(Default)]
pub struct MemorySyncCredentialStore {
    inner: Mutex<MemoryCredInner>,
}

#[derive(Default)]
struct MemoryCredInner {
    secrets: HashMap<String, Zeroizing<String>>,
    /// Per-key invalidation simulating Android Keystore D2D transfer: existing encrypted entries
    /// return `KeyInvalidated` until deleted or overwritten with a fresh keystore key.
    invalidated_keys: HashMap<String, String>,
    fail_writes: Option<String>,
    fail_writes_for_key: HashMap<String, String>,
    fail_reads_for_key: HashMap<String, String>,
}

impl MemorySyncCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn simulate_key_invalidated(&self, reason: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match reason {
            Some(msg) => {
                let keys: Vec<String> = guard.secrets.keys().cloned().collect();
                for k in keys {
                    guard.invalidated_keys.insert(k, msg.clone());
                }
                // Ensure device_id & master_key report invalidated even if queried before prior set.
                guard
                    .invalidated_keys
                    .entry(KEY_SYNC_DEVICE_ID.to_string())
                    .or_insert_with(|| msg.clone());
                guard
                    .invalidated_keys
                    .entry(KEY_SYNC_MASTER_KEY.to_string())
                    .or_insert(msg);
            }
            None => {
                guard.invalidated_keys.clear();
            }
        }
    }

    pub fn simulate_write_failure(&self, err: Option<String>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_writes = err;
    }

    pub fn simulate_write_failure_for_key(&self, key: &str, err: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match err {
            Some(msg) => {
                guard.fail_writes_for_key.insert(key.to_string(), msg);
            }
            None => {
                guard.fail_writes_for_key.remove(key);
            }
        }
    }

    pub fn simulate_read_failure_for_key(&self, key: &str, err: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match err {
            Some(msg) => {
                guard.fail_reads_for_key.insert(key.to_string(), msg);
            }
            None => {
                guard.fail_reads_for_key.remove(key);
            }
        }
    }
}

impl SyncCredentialStore for MemorySyncCredentialStore {
    fn get_secret(&self, key: &str) -> GetSecretResult {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = guard.fail_reads_for_key.get(key) {
            return GetSecretResult::Error(err.clone());
        }
        if let Some(reason) = guard.invalidated_keys.get(key) {
            return GetSecretResult::KeyInvalidated(reason.clone());
        }
        match guard.secrets.get(key) {
            Some(v) => GetSecretResult::Found(v.clone()),
            None => GetSecretResult::NotFound,
        }
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = guard.fail_writes {
            return Err(err.clone());
        }
        if let Some(err) = guard.fail_writes_for_key.get(key) {
            return Err(err.clone());
        }
        guard.invalidated_keys.remove(key);
        guard
            .secrets
            .insert(key.to_string(), Zeroizing::new(value.to_string()));
        Ok(())
    }

    fn delete_secret(&self, key: &str) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = guard.fail_writes {
            return Err(err.clone());
        }
        if let Some(err) = guard.fail_writes_for_key.get(key) {
            return Err(err.clone());
        }
        guard.invalidated_keys.remove(key);
        guard.secrets.remove(key);
        Ok(())
    }
}

/// macOS Keychain credential store (`dev.superapp.v2.sync`, strictly local-only:
/// `kSecAttrSynchronizable = false` so secrets NEVER replicate to iCloud Keychain!).
#[cfg(target_os = "macos")]
pub struct MacSyncKeychainStore {
    service: String,
}

#[cfg(target_os = "macos")]
impl Default for MacSyncKeychainStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
impl MacSyncKeychainStore {
    pub fn new() -> Self {
        Self {
            service: "dev.superapp.v2.sync".into(),
        }
    }

    fn local_only_options(&self, key: &str) -> security_framework::passwords::PasswordOptions {
        let mut opts =
            security_framework::passwords::PasswordOptions::new_generic_password(&self.service, key);
        opts.set_access_synchronized(Some(false));
        opts
    }
}

#[cfg(target_os = "macos")]
impl SyncCredentialStore for MacSyncKeychainStore {
    fn get_secret(&self, key: &str) -> GetSecretResult {
        let opts = self.local_only_options(key);
        match security_framework::passwords::generic_password(opts) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(s) => GetSecretResult::Found(Zeroizing::new(s)),
                Err(e) => GetSecretResult::Error(format!("non-UTF-8 keychain item: {e}")),
            },
            Err(e) => {
                // errSecItemNotFound == -25300
                if e.code() == -25300 {
                    GetSecretResult::NotFound
                } else {
                    GetSecretResult::Error(format!("macOS Keychain read error: {e}"))
                }
            }
        }
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<(), String> {
        let opts = self.local_only_options(key);
        security_framework::passwords::set_generic_password_options(value.as_bytes(), opts)
            .map_err(|e| format!("macOS Keychain write failed: {e}"))
    }

    fn delete_secret(&self, key: &str) -> Result<(), String> {
        let opts = self.local_only_options(key);
        match security_framework::passwords::delete_generic_password_options(opts) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == -25300 => Ok(()),
            Err(e) => Err(format!("macOS Keychain delete failed: {e}")),
        }
    }
}

/// Callback-backed credential store for Android JNI (`AndroidCredentialBridge`).
pub struct CallbackSyncCredentialStore<G, S, D>
where
    G: Fn(&str) -> GetSecretResult + Send + Sync + 'static,
    S: Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
{
    get_fn: G,
    set_fn: S,
    del_fn: D,
}

impl<G, S, D> CallbackSyncCredentialStore<G, S, D>
where
    G: Fn(&str) -> GetSecretResult + Send + Sync + 'static,
    S: Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
{
    pub fn new(get_fn: G, set_fn: S, del_fn: D) -> Self {
        Self {
            get_fn,
            set_fn,
            del_fn,
        }
    }
}

impl<G, S, D> SyncCredentialStore for CallbackSyncCredentialStore<G, S, D>
where
    G: Fn(&str) -> GetSecretResult + Send + Sync + 'static,
    S: Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
{
    fn get_secret(&self, key: &str) -> GetSecretResult {
        (self.get_fn)(key)
    }

    fn set_secret(&self, key: &str, value: &str) -> Result<(), String> {
        (self.set_fn)(key, value)
    }

    fn delete_secret(&self, key: &str) -> Result<(), String> {
        (self.del_fn)(key)
    }
}

/// Process-local `Zeroizing` secret slot vault shared by Desktop and Android host shells.
///
/// Maps `(panel_id, field_id)` edits to opaque [`superapp_core::SyncSecretHandle`] IDs so raw
/// `pairing_token` / `relay_access_token` bytes NEVER enter `ShellState`, `PanelState`, `Effect`,
/// `EffectLog`, `Debug`, `Serialize`, or Android JNI JSON snapshots (`docs/SYNC_SPEC.md` §3.4).
#[derive(Default)]
pub struct SyncSecretVault {
    inner: Mutex<SecretVaultInner>,
}

#[derive(Default)]
struct SecretVaultInner {
    next_id: u64,
    by_handle: HashMap<u64, Zeroizing<String>>,
    by_field: HashMap<(u64, String), u64>,
}

impl SyncSecretVault {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces the secret for `(panel_id, field_id)`.
    /// If `raw` is empty, removes any existing slot and returns `(None, 0)`.
    pub fn set_field_secret(
        &self,
        panel_id: u64,
        field_id: &str,
        raw: String,
    ) -> (Option<superapp_core::SyncSecretHandle>, usize) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let key = (panel_id, field_id.to_string());
        if raw.is_empty() {
            if let Some(old_id) = g.by_field.remove(&key) {
                g.by_handle.remove(&old_id);
            }
            return (None, 0);
        }
        let char_len = raw.chars().count();
        if let Some(&existing_id) = g.by_field.get(&key) {
            g.by_handle.insert(existing_id, Zeroizing::new(raw));
            return (Some(superapp_core::SyncSecretHandle(existing_id)), char_len);
        }
        g.next_id = g.next_id.saturating_add(1).max(1);
        let id = g.next_id;
        g.by_field.insert(key, id);
        g.by_handle.insert(id, Zeroizing::new(raw));
        (Some(superapp_core::SyncSecretHandle(id)), char_len)
    }

    /// Reads the current plaintext value for `(panel_id, field_id)` strictly inside the host UI
    /// shell (used by Desktop keyboard input handlers while typing/editing).
    pub fn get_field_secret(&self, panel_id: u64, field_id: &str) -> String {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let key = (panel_id, field_id.to_string());
        g.by_field
            .get(&key)
            .and_then(|id| g.by_handle.get(id))
            .map(|z| z.as_str().to_string())
            .unwrap_or_default()
    }

    /// Reads a clone of the secret for `handle` without removing it (used during Step-1 Preview
    /// so Step-2 Confirm can consume the exact verified handle).
    pub fn peek_handle(&self, handle: superapp_core::SyncSecretHandle) -> Option<Zeroizing<String>> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.by_handle.get(&handle.0).cloned()
    }

    /// One-shot consume: removes and returns the `Zeroizing<String>` for `handle`, also unlinking
    /// any `(panel_id, field_id)` binding pointing to it.
    pub fn take_handle(&self, handle: superapp_core::SyncSecretHandle) -> Option<Zeroizing<String>> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.by_field.retain(|_, id| *id != handle.0);
        g.by_handle.remove(&handle.0)
    }

    /// Wipes all secret slots belonging to `panel_id` (call on panel close or cancel).
    pub fn clear_panel(&self, panel_id: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut remove_ids = Vec::new();
        g.by_field.retain(|(pid, _), id| {
            if *pid == panel_id {
                remove_ids.push(*id);
                false
            } else {
                true
            }
        });
        for id in remove_ids {
            g.by_handle.remove(&id);
        }
    }
}

/// Computes `SHA-256("superapp-hw-v1:" || raw_hw_id)` as lowercase hex for `sync_self.install_fp`.
pub fn hash_install_fingerprint(raw_hw_id: &str) -> String {
    let trimmed = raw_hw_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut input = Vec::with_capacity(15 + trimmed.len());
    input.extend_from_slice(b"superapp-hw-v1:");
    input.extend_from_slice(trimmed.as_bytes());
    let digest = superapp_storage::sync_meta::sha256_bytes(&input);
    superapp_storage::sync_meta::hex_encode(&digest)
}

/// Reads macOS `IOPlatformUUID` via `ioreg` and returns `SHA-256("superapp-hw-v1:" || uuid)`.
#[cfg(target_os = "macos")]
pub fn macos_install_fingerprint() -> String {
    let out = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-rd1", "-c", "IOPlatformExpertDevice"])
        .output();
    if let Ok(o) = out
        && o.status.success()
    {
        let stdout = String::from_utf8_lossy(&o.stdout);
        for line in stdout.lines() {
            if line.contains("IOPlatformUUID")
                && let Some(rhs) = line.split('=').nth(1)
            {
                let cleaned = rhs.trim().trim_matches('"').trim();
                if !cleaned.is_empty() {
                    return hash_install_fingerprint(cleaned);
                }
            }
        }
    }
    String::new()
}
