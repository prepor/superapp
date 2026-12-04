//! OS-backed credential storage for Gmail OAuth2 tokens and Fastmail JMAP API tokens.
//!
//! Secrets are NEVER persisted inside SQLite:
//! - macOS uses the native Keychain (`security-framework`).
//! - Android bridges to `EncryptedSharedPreferences` / Android Keystore via a pluggable callback.
//! - Headless/unit tests use an isolated in-memory store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CredError {
    #[error("credential store error: {0}")]
    Backend(String),
    #[error("credential json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type CredResult<T> = Result<T, CredError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum StoredSecret {
    FastmailToken {
        token: String,
    },
    GmailOAuth {
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_secret: Option<String>,
        access_token: String,
        refresh_token: String,
        expires_at_ms: i64,
    },
}

pub trait CredentialStore: Send + Sync {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>>;
    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()>;
    fn delete_raw(&self, account_key: &str) -> CredResult<()>;

    fn get(&self, account_key: &str) -> CredResult<Option<StoredSecret>> {
        match self.get_raw(account_key)? {
            Some(s) if !s.trim().is_empty() => Ok(Some(serde_json::from_str(&s)?)),
            _ => Ok(None),
        }
    }

    fn set(&self, account_key: &str, secret: &StoredSecret) -> CredResult<()> {
        let json = serde_json::to_string(secret)?;
        self.set_raw(account_key, &json)
    }

    fn delete(&self, account_key: &str) -> CredResult<()> {
        self.delete_raw(account_key)
    }
}

/// In-memory credential store for deterministic unit/integration tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    inner: Mutex<HashMap<String, String>>,
}

impl CredentialStore for MemoryCredentialStore {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>> {
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account_key)
            .cloned())
    }

    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account_key.to_string(), secret_json.to_string());
        Ok(())
    }

    fn delete_raw(&self, account_key: &str) -> CredResult<()> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account_key);
        Ok(())
    }
}

type CredGetter = Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;
type CredSetter = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
type CredDeleter = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Callback-backed credential store for Android Keystore / `EncryptedSharedPreferences`.
pub struct CallbackCredentialStore {
    getter: CredGetter,
    setter: CredSetter,
    deleter: CredDeleter,
}

impl CallbackCredentialStore {
    pub fn new(
        getter: impl Fn(&str) -> Result<Option<String>, String> + Send + Sync + 'static,
        setter: impl Fn(&str, &str) -> Result<(), String> + Send + Sync + 'static,
        deleter: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            getter: Arc::new(getter),
            setter: Arc::new(setter),
            deleter: Arc::new(deleter),
        }
    }
}

impl CredentialStore for CallbackCredentialStore {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>> {
        (self.getter)(account_key).map_err(CredError::Backend)
    }

    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()> {
        (self.setter)(account_key, secret_json).map_err(CredError::Backend)
    }

    fn delete_raw(&self, account_key: &str) -> CredResult<()> {
        (self.deleter)(account_key).map_err(CredError::Backend)
    }
}

/// Encrypted vault-backed credential store (`dev.superapp.v2.mail` namespace inside
/// [`superapp_storage::SecretVault`]).
pub struct VaultCredentialStore {
    service: String,
    vault: Arc<superapp_storage::SecretVault>,
}

impl VaultCredentialStore {
    pub const DEFAULT_SERVICE: &str = "dev.superapp.v2.mail";

    pub fn new(vault: Arc<superapp_storage::SecretVault>) -> Self {
        Self {
            service: Self::DEFAULT_SERVICE.into(),
            vault,
        }
    }

    pub fn with_service(
        service: impl Into<String>,
        vault: Arc<superapp_storage::SecretVault>,
    ) -> Self {
        Self {
            service: service.into(),
            vault,
        }
    }
}

impl CredentialStore for VaultCredentialStore {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>> {
        self.vault
            .get(&self.service, account_key)
            .map_err(CredError::Backend)
    }

    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()> {
        self.vault
            .set(&self.service, account_key, secret_json)
            .map_err(CredError::Backend)
    }

    fn delete_raw(&self, account_key: &str) -> CredResult<()> {
        self.vault
            .delete(&self.service, account_key)
            .map_err(CredError::Backend)
    }
}

/// macOS Keychain-backed credential store (`dev.superapp.v2.mail` via the shared single-item
/// [`superapp_storage::SecretVault`], with transparent one-time migration of legacy Keychain
/// items).
#[cfg(target_os = "macos")]
pub struct MacKeychainStore(VaultCredentialStore);

#[cfg(target_os = "macos")]
impl MacKeychainStore {
    pub fn with_vault(vault: Arc<superapp_storage::SecretVault>) -> Self {
        Self(VaultCredentialStore::new(vault))
    }
}

#[cfg(target_os = "macos")]
impl Default for MacKeychainStore {
    fn default() -> Self {
        Self::with_vault(superapp_storage::SecretVault::macos_default(
            superapp_storage::default_macos_data_dir(),
        ))
    }
}

#[cfg(target_os = "macos")]
impl CredentialStore for MacKeychainStore {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>> {
        self.0.get_raw(account_key)
    }

    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()> {
        self.0.set_raw(account_key, secret_json)
    }

    fn delete_raw(&self, account_key: &str) -> CredResult<()> {
        self.0.delete_raw(account_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use superapp_storage::{LegacySecretBridge, MasterKeyStore, SecretVault, Zeroizing};

    struct TestKeyStore {
        key: Mutex<Option<Zeroizing<[u8; 32]>>>,
        loads: AtomicUsize,
        creates: AtomicUsize,
    }

    impl TestKeyStore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                key: Mutex::new(None),
                loads: AtomicUsize::new(0),
                creates: AtomicUsize::new(0),
            })
        }
    }

    impl MasterKeyStore for TestKeyStore {
        fn load_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            Ok(self.key.lock().unwrap().clone())
        }

        fn create_key_if_absent(&self, key: &[u8; 32]) -> Result<bool, String> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            let mut slot = self.key.lock().unwrap();
            if slot.is_some() {
                return Ok(false);
            }
            *slot = Some(Zeroizing::new(*key));
            Ok(true)
        }
    }

    struct TestLegacy(Mutex<HashMap<(String, String), String>>);

    impl LegacySecretBridge for TestLegacy {
        fn get_legacy(&self, service: &str, account: &str) -> Result<Option<String>, String> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(service.to_string(), account.to_string()))
                .cloned())
        }

        fn delete_legacy(&self, service: &str, account: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    #[test]
    fn vault_credential_store_migrates_legacy_and_refreshes_gmail_without_keychain_writes() {
        let dir = tempfile::tempdir().unwrap();
        let master = TestKeyStore::new();
        let legacy_fm = serde_json::to_string(&StoredSecret::FastmailToken {
            token: "fm-legacy-token".into(),
        })
        .unwrap();
        let mut init = HashMap::new();
        init.insert(
            (
                VaultCredentialStore::DEFAULT_SERVICE.to_string(),
                "fm:ceo@prepor.ru".to_string(),
            ),
            legacy_fm,
        );
        let legacy = Arc::new(TestLegacy(Mutex::new(init)));

        let vault = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        let store = VaultCredentialStore::new(vault);

        // Migrates Fastmail token from legacy Keychain once.
        match store.get("fm:ceo@prepor.ru").unwrap().unwrap() {
            StoredSecret::FastmailToken { token } => assert_eq!(token, "fm-legacy-token"),
            other => panic!("unexpected secret: {other:?}"),
        }

        // Stores and repeatedly refreshes Gmail OAuth tokens with ZERO extra Keychain writes.
        for i in 1..=5 {
            store
                .set(
                    "gm:andrey@example.com",
                    &StoredSecret::GmailOAuth {
                        client_id: "cid".into(),
                        client_secret: None,
                        access_token: format!("access-{i}"),
                        refresh_token: "refresh-1".into(),
                        expires_at_ms: 1_000_000 + i,
                    },
                )
                .unwrap();
        }
        assert_eq!(master.creates.load(Ordering::SeqCst), 1);

        // Delete removes both vault entry and legacy item.
        store.delete("fm:ceo@prepor.ru").unwrap();
        assert!(store.get("fm:ceo@prepor.ru").unwrap().is_none());
        assert!(legacy.0.lock().unwrap().is_empty());
    }
}
