//! Single-Keychain encrypted secret vault (`secrets.vault`) for desktop credential storage.
//!
//! Why this exists:
//! - macOS Login Keychain ACLs are **per-item**, so storing each mail account and API key as a
//!   separate Keychain item caused N separate password prompts whenever an identity wasn't trusted.
//! - Updating an existing Keychain item (`SecItemUpdate`, e.g. hourly Gmail OAuth access-token
//!   refreshes) resets macOS `ACLAuthorizationPartitionID` to the updating binary's partition.
//! - By storing **one immutable 256-bit master key** in macOS Keychain (`dev.superapp.v2` /
//!   `vault_master_key`, created once via `add_generic_password` and NEVER updated) and keeping
//!   all app secrets inside an AES-256-GCM encrypted file (`secrets.vault`, mode `0600`) in
//!   `data_dir`:
//!   - Startup hits macOS Keychain at most **once** per process (shared across Mail & Agents).
//!   - OAuth token refreshes and account/API-key updates NEVER touch macOS Keychain again.
//!   - Secrets are NEVER stored in plaintext on disk and NEVER written into `superapp.db`.
//!   - Existing legacy per-item Keychain entries (`dev.superapp.v2.mail`, `dev.superapp.v2.agent`)
//!     are transparently migrated once on first lookup so users never re-enter credentials.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
pub use zeroize::Zeroizing;

pub const VAULT_FILENAME: &str = "secrets.vault";
pub const VAULT_LOCK_FILENAME: &str = ".secrets.vault.lock";
pub const VAULT_KEYCHAIN_SERVICE: &str = "dev.superapp.v2";
pub const VAULT_KEYCHAIN_ACCOUNT: &str = "vault_master_key";

const VAULT_MAGIC: &[u8; 8] = b"SAVLT1\0\0";
const VAULT_AAD: &[u8] = b"dev.superapp.v2.secrets.vault.v1";
const VAULT_PAYLOAD_VERSION: u32 = 1;
const KEY_ERROR_BACKOFF: Duration = Duration::from_secs(30);

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Abstraction over OS storage of the single immutable 256-bit vault master key.
pub trait MasterKeyStore: Send + Sync {
    /// Loads the existing 32-byte master key, or returns `Ok(None)` if not yet created.
    fn load_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String>;

    /// Atomically creates the master key ONLY if absent.
    ///
    /// Returns `Ok(true)` if created, `Ok(false)` if another writer already created it
    /// (`errSecDuplicateItem`). Implementations MUST NEVER overwrite an existing master key.
    fn create_key_if_absent(&self, key: &[u8; 32]) -> Result<bool, String>;
}

/// Optional read/delete bridge for one-time migration from legacy per-item Keychain entries.
pub trait LegacySecretBridge: Send + Sync {
    fn get_legacy(&self, service: &str, account: &str) -> Result<Option<String>, String>;
    fn delete_legacy(&self, service: &str, account: &str) -> Result<(), String>;
}

/// No-op legacy bridge (for tests or environments with no legacy Keychain entries).
pub struct NoopLegacyBridge;

impl LegacySecretBridge for NoopLegacyBridge {
    fn get_legacy(&self, _service: &str, _account: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn delete_legacy(&self, _service: &str, _account: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Canonical macOS `Application Support/dev.superapp.v2` directory.
pub fn default_macos_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("Library")
        .join("Application Support")
        .join("dev.superapp.v2")
}

#[cfg(target_os = "macos")]
mod macos_backend {
    use super::*;

    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;

    pub struct MacKeychainMasterKey {
        service: String,
        account: String,
    }

    impl Default for MacKeychainMasterKey {
        fn default() -> Self {
            Self {
                service: VAULT_KEYCHAIN_SERVICE.into(),
                account: VAULT_KEYCHAIN_ACCOUNT.into(),
            }
        }
    }

    impl MasterKeyStore for MacKeychainMasterKey {
        fn load_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            match security_framework::passwords::get_generic_password(&self.service, &self.account)
            {
                Ok(raw_bytes) => {
                    let raw = Zeroizing::new(raw_bytes);
                    let encoded = std::str::from_utf8(&raw)
                        .map_err(|e| format!("vault master key is not valid UTF-8: {e}"))?
                        .trim();
                    let decoded = Zeroizing::new(
                        BASE64_STD
                            .decode(encoded)
                            .map_err(|e| format!("vault master key base64 decode failed: {e}"))?,
                    );
                    if decoded.len() != 32 {
                        return Err(format!(
                            "vault master key has invalid length {} (expected 32)",
                            decoded.len()
                        ));
                    }
                    let mut key = Zeroizing::new([0u8; 32]);
                    key.copy_from_slice(&decoded);
                    Ok(Some(key))
                }
                Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
                Err(err) => Err(format!(
                    "macOS Keychain master key read failed (code {}): {err}",
                    err.code()
                )),
            }
        }

        fn create_key_if_absent(&self, key: &[u8; 32]) -> Result<bool, String> {
            let encoded = Zeroizing::new(BASE64_STD.encode(key));
            let kc = security_framework::os::macos::keychain::SecKeychain::default()
                .map_err(|e| format!("macOS default Keychain open failed: {e}"))?;
            match kc.add_generic_password(&self.service, &self.account, encoded.as_bytes()) {
                Ok(()) => Ok(true),
                Err(err) if err.code() == ERR_SEC_DUPLICATE_ITEM => Ok(false),
                Err(err) => Err(format!(
                    "macOS Keychain master key write failed (code {}): {err}",
                    err.code()
                )),
            }
        }
    }

    pub struct MacLegacyKeychainBridge;

    impl LegacySecretBridge for MacLegacyKeychainBridge {
        fn get_legacy(&self, service: &str, account: &str) -> Result<Option<String>, String> {
            match security_framework::passwords::get_generic_password(service, account) {
                Ok(bytes) => String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|e| format!("legacy Keychain item UTF-8 error: {e}")),
                Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
                Err(err) => Err(format!(
                    "legacy macOS Keychain read failed (code {}): {err}",
                    err.code()
                )),
            }
        }

        fn delete_legacy(&self, service: &str, account: &str) -> Result<(), String> {
            match security_framework::passwords::delete_generic_password(service, account) {
                Ok(()) => Ok(()),
                Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
                Err(err) => Err(format!(
                    "legacy macOS Keychain delete failed (code {}): {err}",
                    err.code()
                )),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    #[cfg(unix)]
    ino: u64,
    len: u64,
    modified: Option<SystemTime>,
}

fn read_file_stamp(path: &Path) -> Result<Option<FileStamp>, String> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            let ino = {
                use std::os::unix::fs::MetadataExt as _;
                meta.ino()
            };
            Ok(Some(FileStamp {
                #[cfg(unix)]
                ino,
                len: meta.len(),
                modified: meta.modified().ok(),
            }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("stat {} failed: {e}", path.display())),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct VaultPayload {
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    legacy_checked: BTreeMap<String, BTreeSet<String>>,
}

impl VaultPayload {
    fn new_empty() -> Self {
        Self {
            version: VAULT_PAYLOAD_VERSION,
            entries: BTreeMap::new(),
            legacy_checked: BTreeMap::new(),
        }
    }

    fn get(&self, service: &str, account: &str) -> Option<&str> {
        self.entries
            .get(service)
            .and_then(|accounts| accounts.get(account))
            .map(String::as_str)
    }

    fn is_legacy_checked(&self, service: &str, account: &str) -> bool {
        self.legacy_checked
            .get(service)
            .is_some_and(|accounts| accounts.contains(account))
    }

    fn mark_legacy_checked(&mut self, service: &str, account: &str) {
        self.legacy_checked
            .entry(service.to_string())
            .or_default()
            .insert(account.to_string());
    }

    fn insert(&mut self, service: &str, account: &str, secret: String) {
        self.entries
            .entry(service.to_string())
            .or_default()
            .insert(account.to_string(), secret);
        self.mark_legacy_checked(service, account);
    }

    fn remove(&mut self, service: &str, account: &str) -> bool {
        let mut removed = false;
        if let Some(accounts) = self.entries.get_mut(service) {
            removed = accounts.remove(account).is_some();
            if accounts.is_empty() {
                self.entries.remove(service);
            }
        }
        self.mark_legacy_checked(service, account);
        removed
    }
}

#[derive(Default)]
struct VaultInner {
    master_key: Option<Zeroizing<[u8; 32]>>,
    cached_payload: Option<VaultPayload>,
    cached_stamp: Option<FileStamp>,
    last_key_error: Option<(Instant, String)>,
    session_legacy_errors: HashMap<(String, String), (Instant, String)>,
}

struct AdvisoryLockGuard(File);

impl Drop for AdvisoryLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Shared, thread-safe, multi-process-safe encrypted secret vault.
pub struct SecretVault {
    data_dir: PathBuf,
    vault_path: PathBuf,
    lock_path: PathBuf,
    master_key_store: Arc<dyn MasterKeyStore>,
    legacy_bridge: Arc<dyn LegacySecretBridge>,
    rng: SystemRandom,
    inner: Mutex<VaultInner>,
}

impl SecretVault {
    pub fn new(
        data_dir: PathBuf,
        master_key_store: Arc<dyn MasterKeyStore>,
        legacy_bridge: Arc<dyn LegacySecretBridge>,
    ) -> Arc<Self> {
        let vault_path = data_dir.join(VAULT_FILENAME);
        let lock_path = data_dir.join(VAULT_LOCK_FILENAME);
        Arc::new(Self {
            data_dir,
            vault_path,
            lock_path,
            master_key_store,
            legacy_bridge,
            rng: SystemRandom::new(),
            inner: Mutex::new(VaultInner::default()),
        })
    }

    #[cfg(target_os = "macos")]
    pub fn macos_default(data_dir: PathBuf) -> Arc<Self> {
        Self::new(
            data_dir,
            Arc::new(macos_backend::MacKeychainMasterKey::default()),
            Arc::new(macos_backend::MacLegacyKeychainBridge),
        )
    }

    pub fn vault_path(&self) -> &Path {
        &self.vault_path
    }

    /// Reads a secret from the encrypted vault, using the in-memory cache when the on-disk file
    /// has not changed and lazily migrating any legacy per-item Keychain secret at most once.
    pub fn get(&self, service: &str, account: &str) -> Result<Option<String>, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // Fast path: if we already loaded a key + payload and the on-disk stamp hasn't changed,
        // serve directly from memory with ZERO Keychain calls and ZERO decryption.
        if inner.master_key.is_some() {
            self.sync_cache_from_disk_locked(&mut inner)?;
            if let Some(payload) = inner.cached_payload.as_ref() {
                if let Some(val) = payload.get(service, account) {
                    return Ok(Some(val.to_string()));
                }
                if payload.is_legacy_checked(service, account) {
                    return Ok(None);
                }
            }
        }

        // Ensure master key + on-disk cache are initialized (returns cached error during backoff
        // so denying a Keychain dialog never causes a prompt storm across background ticks).
        self.ensure_master_key_locked(&mut inner, true)?;
        self.sync_cache_from_disk_locked(&mut inner)?;

        if let Some(payload) = inner.cached_payload.as_ref() {
            if let Some(val) = payload.get(service, account) {
                return Ok(Some(val.to_string()));
            }
            if payload.is_legacy_checked(service, account) {
                return Ok(None);
            }
        }

        // One-time lazy migration from legacy per-item Keychain entry (performed outside the OS
        // file lock so a potential Keychain dialog never holds `.secrets.vault.lock`).
        let legacy_key = (service.to_string(), account.to_string());
        if let Some((at, msg)) = inner.session_legacy_errors.get(&legacy_key)
            && at.elapsed() < KEY_ERROR_BACKOFF
        {
            return Err(msg.clone());
        }

        let legacy_val = match self.legacy_bridge.get_legacy(service, account) {
            Ok(v) => {
                inner.session_legacy_errors.remove(&legacy_key);
                v
            }
            Err(err) => {
                inner
                    .session_legacy_errors
                    .insert(legacy_key, (Instant::now(), err.clone()));
                return Err(err);
            }
        };

        // Persist the migration result (either the migrated secret or `legacy_checked` absence
        // marker) under the advisory lock, re-reading on disk so we NEVER overwrite a newer
        // secret written concurrently by another process while the legacy lookup ran.
        let _file_lock = self.acquire_file_lock()?;
        self.sync_cache_from_disk_locked(&mut inner)?;

        let mut payload = inner
            .cached_payload
            .clone()
            .unwrap_or_else(VaultPayload::new_empty);
        if let Some(existing) = payload.get(service, account) {
            return Ok(Some(existing.to_string()));
        }
        if payload.is_legacy_checked(service, account) {
            return Ok(None);
        }

        let result = match legacy_val {
            Some(secret) => {
                payload.insert(service, account, secret.clone());
                Some(secret)
            }
            None => {
                payload.mark_legacy_checked(service, account);
                None
            }
        };

        self.write_payload_under_lock(&mut inner, payload)?;
        Ok(result)
    }

    /// Encrypts and atomically persists a secret into `secrets.vault` (0 Keychain updates).
    pub fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Explicit user-driven write clears any earlier read backoff.
        inner.last_key_error = None;
        inner
            .session_legacy_errors
            .remove(&(service.to_string(), account.to_string()));

        self.ensure_master_key_locked(&mut inner, false)?;

        let _file_lock = self.acquire_file_lock()?;
        self.sync_cache_from_disk_locked(&mut inner)?;

        let mut payload = inner
            .cached_payload
            .clone()
            .unwrap_or_else(VaultPayload::new_empty);
        payload.insert(service, account, secret.to_string());
        self.write_payload_under_lock(&mut inner, payload)
    }

    /// Removes a secret from `secrets.vault` and deletes any corresponding legacy Keychain item
    /// so a cleared secret can never resurrect on a future launch.
    pub fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_key_error = None;
        inner
            .session_legacy_errors
            .remove(&(service.to_string(), account.to_string()));

        let vault_exists = read_file_stamp(&self.vault_path)?.is_some();
        if vault_exists || inner.master_key.is_some() {
            self.ensure_master_key_locked(&mut inner, false)?;
            let _file_lock = self.acquire_file_lock()?;
            self.sync_cache_from_disk_locked(&mut inner)?;

            let mut payload = inner
                .cached_payload
                .clone()
                .unwrap_or_else(VaultPayload::new_empty);
            payload.remove(service, account);
            self.write_payload_under_lock(&mut inner, payload)?;
        }

        self.legacy_bridge.delete_legacy(service, account)
    }

    fn ensure_master_key_locked(
        &self,
        inner: &mut VaultInner,
        respect_backoff: bool,
    ) -> Result<(), String> {
        if inner.master_key.is_some() {
            return Ok(());
        }
        if respect_backoff
            && let Some((at, msg)) = inner.last_key_error.as_ref()
            && at.elapsed() < KEY_ERROR_BACKOFF
        {
            return Err(msg.clone());
        }

        // First try loading the existing master key WITHOUT holding `.secrets.vault.lock` so a
        // Keychain unlock dialog can never block sibling processes waiting on the file lock.
        match self.master_key_store.load_key() {
            Ok(Some(key)) => {
                inner.master_key = Some(key);
                inner.last_key_error = None;
                return Ok(());
            }
            Ok(None) => {}
            Err(err) => {
                inner.last_key_error = Some((Instant::now(), err.clone()));
                return Err(err);
            }
        }

        // Master key absent: coordinate creation across processes under the advisory lock.
        let _file_lock = self.acquire_file_lock()?;

        // Re-check under the lock in case a sibling process created the master key moments ago.
        match self.master_key_store.load_key() {
            Ok(Some(key)) => {
                inner.master_key = Some(key);
                inner.last_key_error = None;
                return Ok(());
            }
            Ok(None) => {}
            Err(err) => {
                inner.last_key_error = Some((Instant::now(), err.clone()));
                return Err(err);
            }
        }

        // Data-safety guard: never mint a fresh key when an encrypted `secrets.vault` already
        // exists on disk (that would make the existing vault undecryptable or overwrite it).
        if read_file_stamp(&self.vault_path)?.is_some() {
            let err = format!(
                "Keychain item '{VAULT_KEYCHAIN_SERVICE} / {VAULT_KEYCHAIN_ACCOUNT}' is missing while {} exists",
                self.vault_path.display()
            );
            inner.last_key_error = Some((Instant::now(), err.clone()));
            return Err(err);
        }

        let mut new_key = Zeroizing::new([0u8; 32]);
        self.rng
            .fill(&mut new_key[..])
            .map_err(|_| "CSPRNG failed while generating vault master key".to_string())?;

        match self.master_key_store.create_key_if_absent(&new_key) {
            Ok(true) => {
                inner.master_key = Some(new_key);
                inner.last_key_error = None;
                Ok(())
            }
            Ok(false) => {
                // Another process won the creation race: load their key instead of overwriting.
                match self.master_key_store.load_key() {
                    Ok(Some(existing)) => {
                        inner.master_key = Some(existing);
                        inner.last_key_error = None;
                        Ok(())
                    }
                    Ok(None) => Err(
                        "Keychain reported duplicate master key but subsequent load returned None"
                            .into(),
                    ),
                    Err(err) => {
                        inner.last_key_error = Some((Instant::now(), err.clone()));
                        Err(err)
                    }
                }
            }
            Err(err) => {
                inner.last_key_error = Some((Instant::now(), err.clone()));
                Err(err)
            }
        }
    }

    fn sync_cache_from_disk_locked(&self, inner: &mut VaultInner) -> Result<(), String> {
        let stamp = read_file_stamp(&self.vault_path)?;
        if inner.cached_payload.is_some() && stamp == inner.cached_stamp {
            return Ok(());
        }
        let Some(ref key) = inner.master_key else {
            return Err("vault master key not loaded".into());
        };
        match stamp {
            None => {
                inner.cached_payload = Some(VaultPayload::new_empty());
                inner.cached_stamp = None;
                Ok(())
            }
            Some(st) => {
                let bytes = std::fs::read(&self.vault_path).map_err(|e| {
                    format!("failed to read {}: {e}", self.vault_path.display())
                })?;
                let payload = decrypt_payload(key, &bytes)?;
                inner.cached_payload = Some(payload);
                inner.cached_stamp = Some(st);
                Ok(())
            }
        }
    }

    fn write_payload_under_lock(
        &self,
        inner: &mut VaultInner,
        mut payload: VaultPayload,
    ) -> Result<(), String> {
        payload.version = VAULT_PAYLOAD_VERSION;
        let key = inner
            .master_key
            .as_ref()
            .ok_or_else(|| "vault master key not loaded".to_string())?;
        let ciphertext = encrypt_payload(&self.rng, key, &payload)?;

        std::fs::create_dir_all(&self.data_dir).map_err(|e| {
            format!(
                "failed to create vault directory {}: {e}",
                self.data_dir.display()
            )
        })?;

        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.data_dir.join(format!(
            "{VAULT_FILENAME}.tmp.{}.{seq}",
            std::process::id()
        ));

        let write_res = (|| -> Result<(), String> {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut f = opts
                .open(&tmp_path)
                .map_err(|e| format!("failed to create temp vault {}: {e}", tmp_path.display()))?;
            f.write_all(&ciphertext)
                .map_err(|e| format!("failed to write temp vault: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("failed to sync temp vault: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            drop(f);

            std::fs::rename(&tmp_path, &self.vault_path).map_err(|e| {
                format!(
                    "failed to atomically replace {}: {e}",
                    self.vault_path.display()
                )
            })?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        inner.cached_stamp = read_file_stamp(&self.vault_path)?;
        inner.cached_payload = Some(payload);
        Ok(())
    }

    fn acquire_file_lock(&self) -> Result<AdvisoryLockGuard, String> {
        std::fs::create_dir_all(&self.data_dir).map_err(|e| {
            format!(
                "failed to create vault directory {}: {e}",
                self.data_dir.display()
            )
        })?;

        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let lock_file = opts
            .open(&self.lock_path)
            .map_err(|e| format!("failed to open {}: {e}", self.lock_path.display()))?;

        for _ in 0..200 {
            match lock_file.try_lock() {
                Ok(()) => return Ok(AdvisoryLockGuard(lock_file)),
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(format!("vault advisory lock failed: {e}"));
                }
            }
        }
        Err("timed out waiting for secrets.vault advisory lock".into())
    }
}

fn encrypt_payload(
    rng: &SystemRandom,
    key_bytes: &[u8; 32],
    payload: &VaultPayload,
) -> Result<Vec<u8>, String> {
    let plaintext = Zeroizing::new(
        serde_json::to_vec(payload).map_err(|e| format!("vault serialize failed: {e}"))?,
    );
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| "CSPRNG failed while generating vault nonce".to_string())?;

    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| "invalid AES-256-GCM key".to_string())?;
    let sealing_key = LessSafeKey::new(unbound);

    let mut in_out = Zeroizing::new(Vec::with_capacity(
        plaintext.len() + AES_256_GCM.tag_len(),
    ));
    in_out.extend_from_slice(&plaintext);
    sealing_key
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(VAULT_AAD),
            &mut *in_out,
        )
        .map_err(|_| "vault AES-256-GCM encryption failed".to_string())?;

    let mut out = Vec::with_capacity(VAULT_MAGIC.len() + NONCE_LEN + in_out.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

fn decrypt_payload(key_bytes: &[u8; 32], ciphertext: &[u8]) -> Result<VaultPayload, String> {
    let min_len = VAULT_MAGIC.len() + NONCE_LEN + AES_256_GCM.tag_len();
    if ciphertext.len() < min_len {
        return Err("secrets.vault is truncated or corrupted".into());
    }
    if &ciphertext[..VAULT_MAGIC.len()] != VAULT_MAGIC {
        return Err("secrets.vault has unrecognized format header".into());
    }
    let nonce_bytes: [u8; NONCE_LEN] = ciphertext[VAULT_MAGIC.len()..VAULT_MAGIC.len() + NONCE_LEN]
        .try_into()
        .map_err(|_| "invalid vault nonce".to_string())?;

    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| "invalid AES-256-GCM key".to_string())?;
    let opening_key = LessSafeKey::new(unbound);

    let mut buf = Zeroizing::new(ciphertext[VAULT_MAGIC.len() + NONCE_LEN..].to_vec());
    let plaintext = opening_key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(VAULT_AAD),
            &mut buf,
        )
        .map_err(|_| "secrets.vault decryption failed (wrong key or tampered data)".to_string())?;

    let payload: VaultPayload =
        serde_json::from_slice(plaintext).map_err(|e| format!("vault JSON decode failed: {e}"))?;
    if payload.version != VAULT_PAYLOAD_VERSION {
        return Err(format!(
            "unsupported secrets.vault payload version {}",
            payload.version
        ));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct MockMasterKeyStore {
        key: Mutex<Option<Zeroizing<[u8; 32]>>>,
        load_calls: AtomicUsize,
        create_calls: AtomicUsize,
        fail_load: Mutex<Option<String>>,
        simulate_duplicate_race: Mutex<Option<[u8; 32]>>,
    }

    impl MockMasterKeyStore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                key: Mutex::new(None),
                load_calls: AtomicUsize::new(0),
                create_calls: AtomicUsize::new(0),
                fail_load: Mutex::new(None),
                simulate_duplicate_race: Mutex::new(None),
            })
        }

        fn with_key(bytes: [u8; 32]) -> Arc<Self> {
            Arc::new(Self {
                key: Mutex::new(Some(Zeroizing::new(bytes))),
                load_calls: AtomicUsize::new(0),
                create_calls: AtomicUsize::new(0),
                fail_load: Mutex::new(None),
                simulate_duplicate_race: Mutex::new(None),
            })
        }
    }

    impl MasterKeyStore for MockMasterKeyStore {
        fn load_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            self.load_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.fail_load.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(self.key.lock().unwrap().clone())
        }

        fn create_key_if_absent(&self, key: &[u8; 32]) -> Result<bool, String> {
            self.create_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(winner) = self.simulate_duplicate_race.lock().unwrap().take() {
                *self.key.lock().unwrap() = Some(Zeroizing::new(winner));
                return Ok(false);
            }
            let mut slot = self.key.lock().unwrap();
            if slot.is_some() {
                return Ok(false);
            }
            *slot = Some(Zeroizing::new(*key));
            Ok(true)
        }
    }

    struct MockLegacyBridge {
        items: Mutex<HashMap<(String, String), String>>,
        get_calls: AtomicUsize,
        delete_calls: AtomicUsize,
        fail_for: Mutex<HashMap<(String, String), String>>,
    }

    impl MockLegacyBridge {
        fn new(initial: &[(&str, &str, &str)]) -> Arc<Self> {
            let mut map = HashMap::new();
            for (s, a, v) in initial {
                map.insert(((*s).to_string(), (*a).to_string()), (*v).to_string());
            }
            Arc::new(Self {
                items: Mutex::new(map),
                get_calls: AtomicUsize::new(0),
                delete_calls: AtomicUsize::new(0),
                fail_for: Mutex::new(HashMap::new()),
            })
        }
    }

    impl LegacySecretBridge for MockLegacyBridge {
        fn get_legacy(&self, service: &str, account: &str) -> Result<Option<String>, String> {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            let k = (service.to_string(), account.to_string());
            if let Some(err) = self.fail_for.lock().unwrap().get(&k) {
                return Err(err.clone());
            }
            Ok(self.items.lock().unwrap().get(&k).cloned())
        }

        fn delete_legacy(&self, service: &str, account: &str) -> Result<(), String> {
            self.delete_calls.fetch_add(1, Ordering::SeqCst);
            self.items
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    #[test]
    fn single_master_key_encrypts_multiple_secrets_with_zero_keychain_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::new();
        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );

        vault
            .set("dev.superapp.v2.mail", "fm:a@example.com", "fm-secret-1")
            .unwrap();
        vault
            .set(
                "dev.superapp.v2.mail",
                "gm:b@example.com",
                "{\"access_token\":\"tok-1\"}",
            )
            .unwrap();
        vault
            .set("dev.superapp.v2.agent", "anthropic_api_key", "sk-ant-123")
            .unwrap();
        // Simulate hourly Gmail OAuth refresh updating the token repeatedly.
        for i in 2..=6 {
            vault
                .set(
                    "dev.superapp.v2.mail",
                    "gm:b@example.com",
                    &format!("{{\"access_token\":\"tok-{i}\"}}"),
                )
                .unwrap();
        }

        // Master key was created ONCE and NEVER updated/reloaded after caching!
        assert_eq!(master.create_calls.load(Ordering::SeqCst), 1);

        // Ciphertext on disk must NEVER contain any plaintext secret.
        let disk_bytes = std::fs::read(vault.vault_path()).unwrap();
        let disk_str = String::from_utf8_lossy(&disk_bytes);
        assert!(!disk_str.contains("fm-secret-1"));
        assert!(!disk_str.contains("sk-ant-123"));
        assert!(!disk_str.contains("tok-6"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(vault.vault_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secrets.vault must have strict 0600 permissions");
        }

        // Fresh process instance loads master key ONCE total for all 3 secrets.
        master.load_calls.store(0, Ordering::SeqCst);
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.mail", "fm:a@example.com")
                .unwrap()
                .as_deref(),
            Some("fm-secret-1")
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.mail", "gm:b@example.com")
                .unwrap()
                .as_deref(),
            Some("{\"access_token\":\"tok-6\"}")
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap()
                .as_deref(),
            Some("sk-ant-123")
        );
        // Repeated reads stay in-memory with zero extra master-key loads!
        for _ in 0..10 {
            assert_eq!(
                vault2
                    .get("dev.superapp.v2.agent", "anthropic_api_key")
                    .unwrap()
                    .as_deref(),
                Some("sk-ant-123")
            );
        }
        assert_eq!(
            master.load_calls.load(Ordering::SeqCst),
            1,
            "master key must be loaded from Keychain exactly ONCE per process"
        );
    }

    #[test]
    fn lazy_one_time_legacy_migration_and_delete_prevent_resurrection() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::new();
        let legacy = MockLegacyBridge::new(&[
            ("dev.superapp.v2.mail", "fm:ceo@prepor.ru", "legacy-fm-tok"),
            ("dev.superapp.v2.agent", "anthropic_api_key", "legacy-sk-ant"),
        ]);

        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );

        // First lookup migrates each legacy item once.
        assert_eq!(
            vault
                .get("dev.superapp.v2.mail", "fm:ceo@prepor.ru")
                .unwrap()
                .as_deref(),
            Some("legacy-fm-tok")
        );
        assert_eq!(
            vault
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap()
                .as_deref(),
            Some("legacy-sk-ant")
        );
        // Absent key is checked once and cached as checked.
        assert_eq!(
            vault
                .get("dev.superapp.v2.mail", "gm:missing@example.com")
                .unwrap(),
            None
        );
        assert_eq!(legacy.get_calls.load(Ordering::SeqCst), 3);

        // New process launch NEVER queries legacy Keychain again for migrated or checked keys!
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.mail", "fm:ceo@prepor.ru")
                .unwrap()
                .as_deref(),
            Some("legacy-fm-tok")
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap()
                .as_deref(),
            Some("legacy-sk-ant")
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.mail", "gm:missing@example.com")
                .unwrap(),
            None
        );
        assert_eq!(
            legacy.get_calls.load(Ordering::SeqCst),
            3,
            "second process must perform ZERO legacy Keychain lookups"
        );

        // Explicit delete removes both vault entry and legacy item and never resurrects.
        vault2
            .delete("dev.superapp.v2.agent", "anthropic_api_key")
            .unwrap();
        assert_eq!(legacy.delete_calls.load(Ordering::SeqCst), 1);

        let vault3 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        assert_eq!(
            vault3
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap(),
            None
        );
        assert_eq!(legacy.get_calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn legacy_denial_does_not_mark_migrated_and_backs_off() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::new();
        let legacy = MockLegacyBridge::new(&[("dev.superapp.v2.mail", "gm:a@b.com", "tok")]);
        legacy.fail_for.lock().unwrap().insert(
            ("dev.superapp.v2.mail".into(), "gm:a@b.com".into()),
            "User canceled".into(),
        );

        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        assert!(vault.get("dev.superapp.v2.mail", "gm:a@b.com").is_err());
        // Immediate retry hits backoff instead of hammering Keychain again.
        assert!(vault.get("dev.superapp.v2.mail", "gm:a@b.com").is_err());
        assert_eq!(legacy.get_calls.load(Ordering::SeqCst), 1);

        // On next launch (after denial clears), migration succeeds cleanly!
        legacy.fail_for.lock().unwrap().clear();
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        assert_eq!(
            vault2
                .get("dev.superapp.v2.mail", "gm:a@b.com")
                .unwrap()
                .as_deref(),
            Some("tok")
        );
        assert_eq!(legacy.get_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn missing_master_key_with_existing_vault_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([7u8; 32]);
        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        vault.set("svc", "acct", "important-secret").unwrap();

        // Simulate user deleting master key from Keychain while secrets.vault remains on disk.
        let empty_master = MockMasterKeyStore::new();
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&empty_master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        let err = vault2.get("svc", "acct").unwrap_err();
        assert!(err.contains("missing while"), "unexpected error: {err}");
        assert_eq!(
            empty_master.create_calls.load(Ordering::SeqCst),
            0,
            "must never mint a replacement key when secrets.vault already exists"
        );
    }

    #[test]
    fn duplicate_master_key_race_adopts_winner_key() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::new();
        *master.simulate_duplicate_race.lock().unwrap() = Some([42u8; 32]);

        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        vault.set("svc", "acct", "val").unwrap();

        let reader_master = MockMasterKeyStore::with_key([42u8; 32]);
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            reader_master as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        assert_eq!(vault2.get("svc", "acct").unwrap().as_deref(), Some("val"));
    }

    #[test]
    fn cross_process_writes_merge_and_invalidate_cache_without_keychain_calls() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([9u8; 32]);
        let proc_a = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        let proc_b = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );

        proc_a.set("dev.superapp.v2.mail", "fm:a", "t1").unwrap();
        assert_eq!(
            proc_b.get("dev.superapp.v2.mail", "fm:a").unwrap().as_deref(),
            Some("t1")
        );

        // Both processes now have master key cached; zero further Keychain calls!
        master.load_calls.store(0, Ordering::SeqCst);

        // Process B writes a new secret, then Process A updates its own secret (same-length token).
        proc_b
            .set("dev.superapp.v2.agent", "anthropic_api_key", "sk-1")
            .unwrap();
        proc_a.set("dev.superapp.v2.mail", "fm:a", "t2").unwrap();

        // Both writes must survive and be immediately visible across both instances!
        assert_eq!(
            proc_a
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap()
                .as_deref(),
            Some("sk-1")
        );
        assert_eq!(
            proc_b.get("dev.superapp.v2.mail", "fm:a").unwrap().as_deref(),
            Some("t2")
        );
        assert_eq!(master.load_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn tampered_vault_file_fails_authentication() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([3u8; 32]);
        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        vault.set("svc", "acct", "secret").unwrap();

        let mut bytes = std::fs::read(vault.vault_path()).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        std::fs::write(vault.vault_path(), &bytes).unwrap();

        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            master as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        assert!(vault2.get("svc", "acct").is_err());
    }

    #[test]
    fn concurrent_cold_start_loads_master_key_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([11u8; 32]);
        let setup = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        setup.set("dev.superapp.v2.agent", "anthropic_api_key", "sk-1").unwrap();
        setup.set("dev.superapp.v2.mail", "fm:a", "fm-1").unwrap();
        setup.set("dev.superapp.v2.mail", "gm:b", "gm-1").unwrap();

        master.load_calls.store(0, Ordering::SeqCst);
        let shared = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8 {
            let v = Arc::clone(&shared);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                match i % 3 {
                    0 => assert_eq!(
                        v.get("dev.superapp.v2.agent", "anthropic_api_key").unwrap().as_deref(),
                        Some("sk-1")
                    ),
                    1 => assert_eq!(
                        v.get("dev.superapp.v2.mail", "fm:a").unwrap().as_deref(),
                        Some("fm-1")
                    ),
                    _ => assert_eq!(
                        v.get("dev.superapp.v2.mail", "gm:b").unwrap().as_deref(),
                        Some("gm-1")
                    ),
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            master.load_calls.load(Ordering::SeqCst),
            1,
            "8 concurrent cold-start readers must hit Keychain exactly ONCE"
        );
    }

    #[test]
    fn master_key_denial_backs_off_on_reads_but_explicit_set_retries_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([5u8; 32]);
        *master.fail_load.lock().unwrap() = Some("errSecUserCanceled".into());

        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );

        // Multiple startup reads after a Keychain denial must NOT re-prompt!
        assert!(vault.get("dev.superapp.v2.agent", "anthropic_api_key").is_err());
        assert!(vault.get("dev.superapp.v2.mail", "fm:a").is_err());
        assert!(vault.get("dev.superapp.v2.mail", "gm:b").is_err());
        assert_eq!(
            master.load_calls.load(Ordering::SeqCst),
            1,
            "subsequent reads during backoff must not re-prompt Keychain"
        );

        // Explicit user-driven `set()` clears backoff and retries immediately.
        *master.fail_load.lock().unwrap() = None;
        vault.set("dev.superapp.v2.agent", "anthropic_api_key", "sk-fresh").unwrap();
        assert_eq!(master.load_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            vault
                .get("dev.superapp.v2.agent", "anthropic_api_key")
                .unwrap()
                .as_deref(),
            Some("sk-fresh")
        );
    }

    #[test]
    fn newer_vault_write_is_not_overwritten_by_stale_legacy_migration() {
        struct RacingLegacyBridge {
            peer_vault: Arc<SecretVault>,
        }
        impl LegacySecretBridge for RacingLegacyBridge {
            fn get_legacy(&self, service: &str, account: &str) -> Result<Option<String>, String> {
                // Simulate another process writing a fresh token while this process was blocked
                // on a legacy Keychain dialog.
                self.peer_vault.set(service, account, "fresh-from-peer")?;
                Ok(Some("stale-legacy-token".into()))
            }
            fn delete_legacy(&self, _service: &str, _account: &str) -> Result<(), String> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let master = MockMasterKeyStore::with_key([19u8; 32]);
        let peer = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(NoopLegacyBridge),
        );
        let migrating = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::new(RacingLegacyBridge {
                peer_vault: Arc::clone(&peer),
            }),
        );

        let val = migrating
            .get("dev.superapp.v2.mail", "gm:race@example.com")
            .unwrap();
        assert_eq!(val.as_deref(), Some("fresh-from-peer"));
        assert_eq!(
            peer.get("dev.superapp.v2.mail", "gm:race@example.com")
                .unwrap()
                .as_deref(),
            Some("fresh-from-peer")
        );
    }
}
