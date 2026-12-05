//! Shared Rust Mail runtime for Superapp v2 (macOS desktop + Android Galaxy Fold 8).
//!
//! Owns SQLite + FTS5 persistence, Omamail-based dual Reader/Original HTML parsing,
//! RFC 5322 MIME + rich Reply/Forward composition, Fastmail JMAP, Gmail REST API v1
//! with OAuth 2.0 PKCE, SSRF-safe remote image proxy/cache, 1-click List-Unsubscribe,
//! and background sync with 10-second Undo-Send outbox scheduling.

pub mod credentials;
pub mod db;
pub mod engine;
pub mod gmail;
pub use superapp_rich_html::html;
pub use superapp_rich_html::images;
pub mod jmap;
pub mod mime;
pub mod unsubscribe;

pub use credentials::{
    CallbackCredentialStore, CredentialStore, MemoryCredentialStore, StoredSecret,
    VaultCredentialStore,
};
#[cfg(target_os = "macos")]
pub use credentials::MacKeychainStore;
pub use db::{MailDb, StoredAccountRow};
pub use engine::{EngineSchedule, MailEngine, MailEngineConfig, MailEvent, ReplyForwardMode};
#[cfg(feature = "test-harness")]
pub use engine::{EngineIdleStats, SUPERAPP_TEST_HARNESS_SENTINEL};
#[cfg(feature = "test-harness")]
pub use images::MediaHostOverrides;
pub use mime::parse_mailto_uri;
