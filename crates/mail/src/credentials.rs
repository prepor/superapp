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

/// macOS Keychain credential store (`dev.superapp.v2.mail`).
#[cfg(target_os = "macos")]
pub struct MacKeychainStore {
    service: String,
}

#[cfg(target_os = "macos")]
impl Default for MacKeychainStore {
    fn default() -> Self {
        Self {
            service: "dev.superapp.v2.mail".into(),
        }
    }
}

#[cfg(target_os = "macos")]
impl CredentialStore for MacKeychainStore {
    fn get_raw(&self, account_key: &str) -> CredResult<Option<String>> {
        use security_framework::passwords::get_generic_password;
        match get_generic_password(&self.service, account_key) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|e| CredError::Backend(e.to_string())),
            Err(err) => {
                // errSecItemNotFound == -25300
                if err.code() == -25300 {
                    Ok(None)
                } else {
                    Err(CredError::Backend(err.to_string()))
                }
            }
        }
    }

    fn set_raw(&self, account_key: &str, secret_json: &str) -> CredResult<()> {
        use security_framework::passwords::set_generic_password;
        set_generic_password(&self.service, account_key, secret_json.as_bytes())
            .map_err(|e| CredError::Backend(e.to_string()))
    }

    fn delete_raw(&self, account_key: &str) -> CredResult<()> {
        use security_framework::passwords::delete_generic_password;
        match delete_generic_password(&self.service, account_key) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == -25300 => Ok(()),
            Err(err) => Err(CredError::Backend(err.to_string())),
        }
    }
}
