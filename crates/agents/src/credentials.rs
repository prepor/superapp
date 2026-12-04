//! Secure Anthropic API key storage (macOS Keychain `dev.superapp.v2.agent`, Android Keystore
//! hook, `ANTHROPIC_API_KEY` env fallback on desktop, and non-secret `agent_prefs.json` for
//! default model preference). Secrets are NEVER written to SQLite.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use superapp_core::DEFAULT_AGENT_MODEL;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AgentPrefs {
    #[serde(default = "default_model_string")]
    default_model: String,
}

fn default_model_string() -> String {
    DEFAULT_AGENT_MODEL.to_string()
}

pub trait AgentCredentialStore: Send + Sync + 'static {
    /// Returns `(key, source_label)` if configured, else `None`.
    fn get_api_key(&self) -> Option<(String, String)>;
    fn set_api_key(&self, api_key: &str) -> Result<(), String>;
    fn clear_api_key(&self) -> Result<(), String>;
    fn get_default_model(&self) -> String;
    fn set_default_model(&self, model: &str) -> Result<(), String>;
}

/// In-memory credential store for deterministic unit/integration tests and non-macOS fallbacks.
pub struct MemoryAgentCredentialStore {
    inner: Mutex<(Option<String>, String)>,
}

impl Default for MemoryAgentCredentialStore {
    fn default() -> Self {
        Self::new(None)
    }
}

impl MemoryAgentCredentialStore {
    pub fn new(initial_key: Option<String>) -> Self {
        Self {
            inner: Mutex::new((initial_key, DEFAULT_AGENT_MODEL.to_string())),
        }
    }
}

impl AgentCredentialStore for MemoryAgentCredentialStore {
    fn get_api_key(&self) -> Option<(String, String)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
            .map(|k| (k, "Memory".into()))
    }

    fn set_api_key(&self, api_key: &str) -> Result<(), String> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(api_key.trim().to_string());
        Ok(())
    }

    fn clear_api_key(&self) -> Result<(), String> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).0 = None;
        Ok(())
    }

    fn get_default_model(&self) -> String {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).1.clone()
    }

    fn set_default_model(&self, model: &str) -> Result<(), String> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).1 = model.to_string();
        Ok(())
    }
}

/// Encrypted vault-backed credential store (`dev.superapp.v2.agent` / `anthropic_api_key`) with
/// optional `ANTHROPIC_API_KEY` env fallback and `agent_prefs.json` for non-secret model prefs.
pub struct VaultAgentCredentialStore {
    service: String,
    account: String,
    prefs_path: PathBuf,
    vault: Arc<superapp_storage::SecretVault>,
    source_label: String,
    allow_env_fallback: bool,
}

impl VaultAgentCredentialStore {
    pub const DEFAULT_SERVICE: &str = "dev.superapp.v2.agent";
    pub const DEFAULT_ACCOUNT: &str = "anthropic_api_key";

    pub fn new(
        data_dir: PathBuf,
        vault: Arc<superapp_storage::SecretVault>,
        source_label: impl Into<String>,
        allow_env_fallback: bool,
    ) -> Self {
        Self {
            service: Self::DEFAULT_SERVICE.into(),
            account: Self::DEFAULT_ACCOUNT.into(),
            prefs_path: data_dir.join("agent_prefs.json"),
            vault,
            source_label: source_label.into(),
            allow_env_fallback,
        }
    }
}

impl AgentCredentialStore for VaultAgentCredentialStore {
    fn get_api_key(&self) -> Option<(String, String)> {
        if let Ok(Some(s)) = self.vault.get(&self.service, &self.account) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), self.source_label.clone()));
            }
        }
        if self.allow_env_fallback
            && let Ok(env_key) = std::env::var("ANTHROPIC_API_KEY")
        {
            let trimmed = env_key.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), "ANTHROPIC_API_KEY env".into()));
            }
        }
        None
    }

    fn set_api_key(&self, api_key: &str) -> Result<(), String> {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Err("Anthropic API key cannot be empty".into());
        }
        self.vault
            .set(&self.service, &self.account, trimmed)
            .map_err(|e| format!("macOS Keychain vault write failed: {e}"))
    }

    fn clear_api_key(&self) -> Result<(), String> {
        self.vault
            .delete(&self.service, &self.account)
            .map_err(|e| format!("macOS Keychain vault delete failed: {e}"))
    }

    fn get_default_model(&self) -> String {
        std::fs::read_to_string(&self.prefs_path)
            .ok()
            .and_then(|s| serde_json::from_str::<AgentPrefs>(&s).ok())
            .map(|p| p.default_model)
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string())
    }

    fn set_default_model(&self, model: &str) -> Result<(), String> {
        if let Some(parent) = self.prefs_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let prefs = AgentPrefs {
            default_model: model.to_string(),
        };
        let body = serde_json::to_string_pretty(&prefs).map_err(|e| e.to_string())?;
        std::fs::write(&self.prefs_path, body).map_err(|e| e.to_string())
    }
}

/// macOS Keychain-backed credential store (`dev.superapp.v2.agent` via the shared single-item
/// [`superapp_storage::SecretVault`], with `ANTHROPIC_API_KEY` env fallback).
#[cfg(target_os = "macos")]
pub struct MacAgentKeychainStore(VaultAgentCredentialStore);

#[cfg(target_os = "macos")]
impl MacAgentKeychainStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let vault = superapp_storage::SecretVault::macos_default(data_dir.clone());
        Self::with_vault(data_dir, vault)
    }

    pub fn with_vault(data_dir: PathBuf, vault: Arc<superapp_storage::SecretVault>) -> Self {
        Self(VaultAgentCredentialStore::new(
            data_dir, vault, "Keychain", true,
        ))
    }
}

#[cfg(target_os = "macos")]
impl AgentCredentialStore for MacAgentKeychainStore {
    fn get_api_key(&self) -> Option<(String, String)> {
        self.0.get_api_key()
    }

    fn set_api_key(&self, api_key: &str) -> Result<(), String> {
        self.0.set_api_key(api_key)
    }

    fn clear_api_key(&self) -> Result<(), String> {
        self.0.clear_api_key()
    }

    fn get_default_model(&self) -> String {
        self.0.get_default_model()
    }

    fn set_default_model(&self, model: &str) -> Result<(), String> {
        self.0.set_default_model(model)
    }
}

/// File-backed prefs + delegated secret callbacks (used by Android EncryptedSharedPreferences).
pub struct CallbackAgentCredentialStore<G, S, D>
where
    G: Fn() -> Option<String> + Send + Sync + 'static,
    S: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn() -> Result<(), String> + Send + Sync + 'static,
{
    get_fn: G,
    set_fn: S,
    del_fn: D,
    source_label: String,
    prefs_path: PathBuf,
}

impl<G, S, D> CallbackAgentCredentialStore<G, S, D>
where
    G: Fn() -> Option<String> + Send + Sync + 'static,
    S: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn() -> Result<(), String> + Send + Sync + 'static,
{
    pub fn new(
        source_label: impl Into<String>,
        data_dir: PathBuf,
        get_fn: G,
        set_fn: S,
        del_fn: D,
    ) -> Self {
        Self {
            get_fn,
            set_fn,
            del_fn,
            source_label: source_label.into(),
            prefs_path: data_dir.join("agent_prefs.json"),
        }
    }
}

impl<G, S, D> AgentCredentialStore for CallbackAgentCredentialStore<G, S, D>
where
    G: Fn() -> Option<String> + Send + Sync + 'static,
    S: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    D: Fn() -> Result<(), String> + Send + Sync + 'static,
{
    fn get_api_key(&self) -> Option<(String, String)> {
        (self.get_fn)()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|k| (k, self.source_label.clone()))
    }

    fn set_api_key(&self, api_key: &str) -> Result<(), String> {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Err("Anthropic API key cannot be empty".into());
        }
        (self.set_fn)(trimmed)
    }

    fn clear_api_key(&self) -> Result<(), String> {
        (self.del_fn)()
    }

    fn get_default_model(&self) -> String {
        std::fs::read_to_string(&self.prefs_path)
            .ok()
            .and_then(|s| serde_json::from_str::<AgentPrefs>(&s).ok())
            .map(|p| p.default_model)
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string())
    }

    fn set_default_model(&self, model: &str) -> Result<(), String> {
        if let Some(parent) = self.prefs_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let prefs = AgentPrefs {
            default_model: model.to_string(),
        };
        let body = serde_json::to_string_pretty(&prefs).map_err(|e| e.to_string())?;
        std::fs::write(&self.prefs_path, body).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use superapp_mail::{CredentialStore, StoredSecret, VaultCredentialStore};
    use superapp_storage::{LegacySecretBridge, MasterKeyStore, SecretVault, Zeroizing};

    struct CountingMasterKey {
        key: Mutex<Option<Zeroizing<[u8; 32]>>>,
        loads: AtomicUsize,
        creates: AtomicUsize,
    }

    impl CountingMasterKey {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                key: Mutex::new(None),
                loads: AtomicUsize::new(0),
                creates: AtomicUsize::new(0),
            })
        }
    }

    impl MasterKeyStore for CountingMasterKey {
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

    struct MapLegacy(Mutex<HashMap<(String, String), String>>);

    impl LegacySecretBridge for MapLegacy {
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
    fn shared_vault_serves_mail_and_agents_with_single_master_key_load() {
        let dir = tempfile::tempdir().unwrap();
        let master = CountingMasterKey::new();
        let mut legacy_items = HashMap::new();
        legacy_items.insert(
            (
                VaultAgentCredentialStore::DEFAULT_SERVICE.to_string(),
                VaultAgentCredentialStore::DEFAULT_ACCOUNT.to_string(),
            ),
            "sk-ant-legacy-42".to_string(),
        );
        legacy_items.insert(
            (
                VaultCredentialStore::DEFAULT_SERVICE.to_string(),
                "fm:ceo@prepor.ru".to_string(),
            ),
            serde_json::to_string(&StoredSecret::FastmailToken {
                token: "fm-tok-99".into(),
            })
            .unwrap(),
        );
        let legacy = Arc::new(MapLegacy(Mutex::new(legacy_items)));

        // First launch migrates both Agent and Mail legacy entries into the shared encrypted vault.
        {
            let vault = SecretVault::new(
                dir.path().to_path_buf(),
                Arc::clone(&master) as Arc<dyn MasterKeyStore>,
                Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
            );
            let agent_creds = VaultAgentCredentialStore::new(
                dir.path().to_path_buf(),
                Arc::clone(&vault),
                "Keychain",
                false,
            );
            let mail_creds = VaultCredentialStore::new(vault);

            assert_eq!(
                agent_creds.get_api_key(),
                Some(("sk-ant-legacy-42".into(), "Keychain".into()))
            );
            match mail_creds.get("fm:ceo@prepor.ru").unwrap().unwrap() {
                StoredSecret::FastmailToken { token } => assert_eq!(token, "fm-tok-99"),
                other => panic!("unexpected mail secret: {other:?}"),
            }
            agent_creds.set_default_model("claude-opus-5-5").unwrap();
            assert_eq!(agent_creds.get_default_model(), "claude-opus-5-5");
        }

        // Second launch shares ONE vault between Agent & Mail -> master key loaded ONCE total!
        master.loads.store(0, Ordering::SeqCst);
        let vault2 = SecretVault::new(
            dir.path().to_path_buf(),
            Arc::clone(&master) as Arc<dyn MasterKeyStore>,
            Arc::clone(&legacy) as Arc<dyn LegacySecretBridge>,
        );
        let agent_creds2 = VaultAgentCredentialStore::new(
            dir.path().to_path_buf(),
            Arc::clone(&vault2),
            "Keychain",
            false,
        );
        let mail_creds2 = VaultCredentialStore::new(vault2);

        assert_eq!(
            agent_creds2.get_api_key(),
            Some(("sk-ant-legacy-42".into(), "Keychain".into()))
        );
        assert!(mail_creds2.get("fm:ceo@prepor.ru").unwrap().is_some());
        assert_eq!(
            master.loads.load(Ordering::SeqCst),
            1,
            "Mail + Agents sharing one SecretVault must read Keychain master key ONCE per startup"
        );

        // Clearing API key removes it from both vault and legacy bridge so it never resurrects.
        agent_creds2.clear_api_key().unwrap();
        assert_eq!(agent_creds2.get_api_key(), None);
        assert!(!legacy.0.lock().unwrap().contains_key(&(
            VaultAgentCredentialStore::DEFAULT_SERVICE.to_string(),
            VaultAgentCredentialStore::DEFAULT_ACCOUNT.to_string()
        )));
    }
}
