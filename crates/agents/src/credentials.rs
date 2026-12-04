//! Secure Anthropic API key storage (macOS Keychain `dev.superapp.v2.agent`, Android Keystore
//! hook, `ANTHROPIC_API_KEY` env fallback on desktop, and non-secret `agent_prefs.json` for
//! default model preference). Secrets are NEVER written to SQLite.

use std::path::PathBuf;
use std::sync::Mutex;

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

/// macOS Keychain credential store (`dev.superapp.v2.agent`) with `ANTHROPIC_API_KEY` env fallback.
#[cfg(target_os = "macos")]
pub struct MacAgentKeychainStore {
    service: String,
    account: String,
    prefs_path: PathBuf,
}

#[cfg(target_os = "macos")]
impl MacAgentKeychainStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            service: "dev.superapp.v2.agent".into(),
            account: "anthropic_api_key".into(),
            prefs_path: data_dir.join("agent_prefs.json"),
        }
    }
}

#[cfg(target_os = "macos")]
impl AgentCredentialStore for MacAgentKeychainStore {
    fn get_api_key(&self) -> Option<(String, String)> {
        if let Ok(bytes) =
            security_framework::passwords::get_generic_password(&self.service, &self.account)
            && let Ok(s) = String::from_utf8(bytes)
        {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), "Keychain".into()));
            }
        }
        if let Ok(env_key) = std::env::var("ANTHROPIC_API_KEY") {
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
        security_framework::passwords::set_generic_password(
            &self.service,
            &self.account,
            trimmed.as_bytes(),
        )
        .map_err(|e| format!("macOS Keychain write failed: {e}"))
    }

    fn clear_api_key(&self) -> Result<(), String> {
        let _ =
            security_framework::passwords::delete_generic_password(&self.service, &self.account);
        Ok(())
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
