//! Zero-Knowledge End-to-End Encrypted Multi-Device State Sync (`crates/sync`).
//!
//! Implements:
//! - HKDF-SHA256 key hierarchy (`auth_token`, `admin_token`, `account_id`, `enc_key`, `account_fp`)
//!   and XChaCha20-Poly1305 batch encryption with versioned AAD (`crypto.rs`).
//! - Exact binary wire codec matching `workers/sync-relay/src/wire.ts` (`protocol.rs`).
//! - Durable OS Keychain / Keystore credential abstraction with read-back verification (`credentials.rs`).
//! - `SyncTransport` trait with `HttpWsTransport` (`reqwest` + `tokio-tungstenite` WS Hibernation)
//!   and full-fidelity `InMemoryTransport` for deterministic testing (`transport.rs`).
//! - Single-process advisory-locked `SyncEngine` with epoch fencing, restore/clone detection,
//!   `409` continuity recovery, `410 account_retired` handling, resumable backfill, and
//!   authenticated `Rotate & Rebase Clocks` (`engine.rs`).

pub mod credentials;
pub mod crypto;
pub mod engine;
pub mod protocol;
pub mod transport;

pub use credentials::{
    CallbackSyncCredentialStore, GetSecretResult, KEY_SYNC_DEVICE_ID, KEY_SYNC_MASTER_KEY,
    KEY_SYNC_RELAY_TOKEN, KEY_SYNC_STAGED_BUNDLE, MemorySyncCredentialStore, PendingRetireAccount,
    ResolvedAccountBundle, SyncCredentialBundle, SyncCredentialStore, SyncSecretVault,
    hash_install_fingerprint,
};
#[cfg(target_os = "macos")]
pub use credentials::{MacSyncKeychainStore, macos_install_fingerprint};
pub use crypto::{
    DerivedSyncKeys, ENVELOPE_VERSION, KEYCHECK_MAGIC, KeycheckSentinel, PairingToken,
    SyncCryptoError, SyncMasterKey, decrypt_batch_payload, decrypt_keycheck,
    encrypt_batch_payload, encrypt_keycheck, validate_relay_url,
};
pub use engine::{
    SyncCommand, SyncEngine, SyncEngineConfig, SyncEvent, SyncJoinMode, SyncStatusSnapshot,
};
pub use protocol::{
    MAX_BATCH_PAYLOAD_BYTES, MAX_BATCHES_PER_PULL, MAX_BATCHES_PER_PUSH, MAX_KEYCHECK_BYTES,
    MAX_PULL_BODY_BYTES, MAX_PUSH_BODY_BYTES, MIN_BATCH_PAYLOAD_BYTES, PullBatchItem,
    PullResponse, PullResponseHeader, PushAckItem, PushBatchItem, PushResponse, RelayError,
    WIRE_VERSION, WsClientMsg, WsServerMsg, decode_pull_response, decode_push_request,
    encode_pull_response, encode_push_request,
};
pub use transport::{HttpWsTransport, InMemoryRelay, InMemoryTransport, SyncTransport, WsEvent};
