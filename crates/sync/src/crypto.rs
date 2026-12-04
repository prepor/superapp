//! Zero-knowledge E2EE key hierarchy, XChaCha20-Poly1305 envelopes, keycheck sentinel,
//! and pairing token parser/formatter (`docs/SYNC_SPEC.md` §3).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use superapp_storage::sync_meta::{hex_encode, is_valid_device_id};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const ENVELOPE_VERSION: u8 = 1;
pub const KEYCHECK_MAGIC: &str = "superapp-keycheck-v1";
pub const PAIRING_TOKEN_PREFIX: &str = "superapp-sync-v1:";
const HKDF_SALT: &[u8] = b"superapp-sync-v1";
const AAD_PREFIX: &[u8] = b"superapp-sync-v1\0";

#[derive(Debug, Error)]
pub enum SyncCryptoError {
    #[error("CSPRNG failure: {0}")]
    Random(String),
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD authentication/decryption failed")]
    DecryptFailed,
    #[error("invalid envelope: {0}")]
    InvalidEnvelope(String),
    #[error("invalid keycheck sentinel: {0}")]
    InvalidKeycheck(String),
    #[error("invalid pairing token: {0}")]
    InvalidPairingToken(String),
    #[error("invalid relay URL: {0}")]
    InvalidRelayUrl(String),
}

/// 256-bit root E2EE master key. Automatically zeroized on drop and NEVER printed in `Debug`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SyncMasterKey([u8; 32]);

impl std::fmt::Debug for SyncMasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SyncMasterKey(<redacted>)")
    }
}

impl SyncMasterKey {
    pub fn generate() -> Result<Self, SyncCryptoError> {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes).map_err(|e| SyncCryptoError::Random(e.to_string()))?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn from_base64url(s: &str) -> Result<Self, SyncCryptoError> {
        let raw = URL_SAFE_NO_PAD
            .decode(s.trim())
            .map_err(|e| SyncCryptoError::InvalidPairingToken(format!("bad base64url key: {e}")))?;
        if raw.len() != 32 {
            return Err(SyncCryptoError::InvalidPairingToken(format!(
                "master_key must be 32 bytes (got {})",
                raw.len()
            )));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        Ok(Self(arr))
    }

    pub fn to_base64url(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(self.0))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Derives all domain-separated subkeys via HKDF-SHA256 (`docs/SYNC_SPEC.md` §3.1).
    pub fn derive_keys(&self) -> DerivedSyncKeys {
        let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), &self.0);

        let mut auth_raw = Zeroizing::new([0u8; 32]);
        hk.expand(b"relay-auth", &mut auth_raw[..])
            .expect("32-byte HKDF expand cannot fail");
        let auth_token = Zeroizing::new(URL_SAFE_NO_PAD.encode(&auth_raw[..]));

        let mut admin_raw = Zeroizing::new([0u8; 32]);
        hk.expand(b"relay-admin-delete", &mut admin_raw[..])
            .expect("32-byte HKDF expand cannot fail");
        let admin_token = Zeroizing::new(URL_SAFE_NO_PAD.encode(&admin_raw[..]));

        let mut enc_key = Zeroizing::new([0u8; 32]);
        hk.expand(b"batch-aead-xchacha20poly1305", &mut enc_key[..])
            .expect("32-byte HKDF expand cannot fail");

        // Self-authenticating account_id = hex(SHA-256("superapp-do-v1:" || auth_token)[0..16])
        // MUST match `workers/sync-relay/src/wire.ts:deriveExpectedAccountId(authToken)`!
        let mut id_hasher = Sha256::new();
        id_hasher.update(b"superapp-do-v1:");
        id_hasher.update(auth_token.as_bytes());
        let id_digest = id_hasher.finalize();
        let account_id = hex_encode(&id_digest[..16]);

        // Public human verification fingerprint = hex(SHA-256("superapp-fp-v1:" || enc_key)[0..4])
        // formatted as `a1b2-c3d4`.
        let mut fp_hasher = Sha256::new();
        fp_hasher.update(b"superapp-fp-v1:");
        fp_hasher.update(&enc_key[..]);
        let fp_digest = fp_hasher.finalize();
        let fp_hex = hex_encode(&fp_digest[..4]);
        let account_fp = format!("{}-{}", &fp_hex[..4], &fp_hex[4..8]);

        DerivedSyncKeys {
            auth_token,
            admin_token,
            account_id,
            enc_key,
            account_fp,
        }
    }
}

/// Domain-separated subkeys derived from [`SyncMasterKey`]. Secret fields are zeroized on drop
/// and strictly redacted in `Debug`.
#[derive(Clone, ZeroizeOnDrop)]
pub struct DerivedSyncKeys {
    pub auth_token: Zeroizing<String>,
    pub admin_token: Zeroizing<String>,
    #[zeroize(skip)]
    pub account_id: String,
    pub enc_key: Zeroizing<[u8; 32]>,
    #[zeroize(skip)]
    pub account_fp: String,
}

impl std::fmt::Debug for DerivedSyncKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DerivedSyncKeys")
            .field("account_id", &self.account_id)
            .field("account_fp", &self.account_fp)
            .field("auth_token", &"<redacted>")
            .field("admin_token", &"<redacted>")
            .field("enc_key", &"<redacted>")
            .finish()
    }
}

// =============================================================================
// Batch AEAD Encryption / Decryption (Versioned AAD)
// =============================================================================

fn build_batch_aad(
    envelope_version: u8,
    account_id: &str,
    batch_id: &str,
    origin_device_id: &str,
) -> Vec<u8> {
    let mut aad =
        Vec::with_capacity(AAD_PREFIX.len() + 4 + account_id.len() + batch_id.len() + origin_device_id.len());
    aad.extend_from_slice(AAD_PREFIX);
    aad.push(envelope_version);
    aad.push(0);
    aad.extend_from_slice(account_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(batch_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(origin_device_id.as_bytes());
    aad
}

/// Encrypts compressed `SyncBatch` bytes into wire envelope:
/// `[1B ver=1][24B CSPRNG nonce][XChaCha20-Poly1305 ciphertext + 16B tag]`.
pub fn encrypt_batch_payload(
    enc_key: &[u8; 32],
    account_id: &str,
    batch_id: &str,
    origin_device_id: &str,
    plaintext_compressed: &[u8],
) -> Result<Vec<u8>, SyncCryptoError> {
    if !is_valid_device_id(origin_device_id) {
        return Err(SyncCryptoError::InvalidEnvelope(
            "origin_device_id must be 32 lowercase hex chars".into(),
        ));
    }
    let mut nonce_bytes = [0u8; 24];
    getrandom::getrandom(&mut nonce_bytes).map_err(|e| SyncCryptoError::Random(e.to_string()))?;
    let aad = build_batch_aad(ENVELOPE_VERSION, account_id, batch_id, origin_device_id);
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext_compressed,
                aad: &aad,
            },
        )
        .map_err(|_| SyncCryptoError::EncryptFailed)?;

    let mut out = Vec::with_capacity(1 + 24 + ct.len());
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypts and authenticates a wire batch envelope using versioned AAD bound to
/// `(envelope_version, account_id, batch_id, origin_device_id)`.
pub fn decrypt_batch_payload(
    enc_key: &[u8; 32],
    account_id: &str,
    batch_id: &str,
    origin_device_id: &str,
    envelope: &[u8],
) -> Result<Vec<u8>, SyncCryptoError> {
    if envelope.len() < 1 + 24 + 16 {
        return Err(SyncCryptoError::InvalidEnvelope(format!(
            "envelope too short ({} bytes)",
            envelope.len()
        )));
    }
    let version = envelope[0];
    if version != ENVELOPE_VERSION {
        return Err(SyncCryptoError::InvalidEnvelope(format!(
            "unsupported envelope version {version}"
        )));
    }
    let nonce = XNonce::from_slice(&envelope[1..25]);
    let ct = &envelope[25..];
    let aad = build_batch_aad(version, account_id, batch_id, origin_device_id);
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    cipher
        .decrypt(nonce, Payload { msg: ct, aad: &aad })
        .map_err(|_| SyncCryptoError::DecryptFailed)
}

// =============================================================================
// Keycheck Sentinel (Immutable Account Key & Authenticated Clock-Rebase Proof)
// =============================================================================

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeycheckSentinel {
    pub v: u8,
    pub magic: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub clock_rebase: bool,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub rebase_baseline_count: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rebase_baseline_sha256: String,
}

impl KeycheckSentinel {
    pub fn standard() -> Self {
        Self {
            v: 1,
            magic: KEYCHECK_MAGIC.to_string(),
            clock_rebase: false,
            rebase_baseline_count: 0,
            rebase_baseline_sha256: String::new(),
        }
    }

    pub fn clock_rebase(baseline_count: u64, baseline_sha256: [u8; 32]) -> Self {
        Self {
            v: 1,
            magic: KEYCHECK_MAGIC.to_string(),
            clock_rebase: true,
            rebase_baseline_count: baseline_count,
            rebase_baseline_sha256: hex_encode(&baseline_sha256),
        }
    }
}

fn build_keycheck_aad(envelope_version: u8, account_id: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + 2 + account_id.len() + 9);
    aad.extend_from_slice(AAD_PREFIX);
    aad.push(envelope_version);
    aad.push(0);
    aad.extend_from_slice(account_id.as_bytes());
    aad.extend_from_slice(b"\0keycheck");
    aad
}

pub fn encrypt_keycheck(
    enc_key: &[u8; 32],
    account_id: &str,
    sentinel: &KeycheckSentinel,
) -> Result<Vec<u8>, SyncCryptoError> {
    let json = serde_json::to_vec(sentinel)
        .map_err(|e| SyncCryptoError::InvalidKeycheck(e.to_string()))?;
    let mut nonce_bytes = [0u8; 24];
    getrandom::getrandom(&mut nonce_bytes).map_err(|e| SyncCryptoError::Random(e.to_string()))?;
    let aad = build_keycheck_aad(ENVELOPE_VERSION, account_id);
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: &json,
                aad: &aad,
            },
        )
        .map_err(|_| SyncCryptoError::EncryptFailed)?;

    let mut out = Vec::with_capacity(1 + 24 + ct.len());
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn decrypt_keycheck(
    enc_key: &[u8; 32],
    account_id: &str,
    envelope: &[u8],
) -> Result<KeycheckSentinel, SyncCryptoError> {
    if envelope.len() < 1 + 24 + 16 {
        return Err(SyncCryptoError::InvalidKeycheck(
            "keycheck envelope too short".into(),
        ));
    }
    let version = envelope[0];
    if version != ENVELOPE_VERSION {
        return Err(SyncCryptoError::InvalidKeycheck(format!(
            "unsupported keycheck version {version}"
        )));
    }
    let nonce = XNonce::from_slice(&envelope[1..25]);
    let ct = &envelope[25..];
    let aad = build_keycheck_aad(version, account_id);
    let cipher = XChaCha20Poly1305::new(enc_key.into());
    let pt = cipher
        .decrypt(nonce, Payload { msg: ct, aad: &aad })
        .map_err(|_| SyncCryptoError::DecryptFailed)?;
    let sentinel: KeycheckSentinel = serde_json::from_slice(&pt)
        .map_err(|e| SyncCryptoError::InvalidKeycheck(format!("invalid sentinel JSON: {e}")))?;
    if sentinel.v != 1 || sentinel.magic != KEYCHECK_MAGIC {
        return Err(SyncCryptoError::InvalidKeycheck(
            "keycheck magic/version mismatch".into(),
        ));
    }
    if sentinel.clock_rebase && sentinel.rebase_baseline_sha256.len() != 64 {
        return Err(SyncCryptoError::InvalidKeycheck(
            "clock_rebase sentinel missing valid 64-hex baseline SHA-256".into(),
        ));
    }
    Ok(sentinel)
}

// =============================================================================
// Relay URL Validation & Pairing Token Codec
// =============================================================================

/// Enforces `https://` relay URLs (allowing `http://127.0.0.1` / `http://localhost` / `http://[::1]`
/// ONLY under `debug_assertions`, `test`, or `feature = "test-harness"`).
pub fn validate_relay_url(raw: &str) -> Result<String, SyncCryptoError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SyncCryptoError::InvalidRelayUrl("relay URL is empty".into()));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| SyncCryptoError::InvalidRelayUrl(format!("malformed URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SyncCryptoError::InvalidRelayUrl(
            "relay URL must not embed credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(SyncCryptoError::InvalidRelayUrl(
            "relay URL must not contain query parameters or fragments".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| SyncCryptoError::InvalidRelayUrl("relay URL missing host".into()))?;
    let _ = host;
    match parsed.scheme() {
        "https" => {}
        #[cfg(any(debug_assertions, test, feature = "test-harness"))]
        "http" if matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1") => {}
        other => {
            return Err(SyncCryptoError::InvalidRelayUrl(format!(
                "relay URL must use https:// (got '{other}://')"
            )));
        }
    }
    let normalized = parsed.as_str().trim_end_matches('/').to_string();
    Ok(normalized)
}

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
struct PairingTokenWire {
    #[zeroize(skip)]
    v: u8,
    #[zeroize(skip)]
    url: String,
    k: String,
    r: Option<String>,
}

/// Parsed pairing token (`superapp-sync-v1:<base64url(JSON)>`). Secret fields auto-zeroize on drop.
#[derive(Clone, ZeroizeOnDrop)]
pub struct PairingToken {
    #[zeroize(skip)]
    pub relay_url: String,
    pub master_key: SyncMasterKey,
    pub relay_access_token: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingToken")
            .field("relay_url", &self.relay_url)
            .field("master_key", &"<redacted>")
            .field(
                "has_relay_access_token",
                &self.relay_access_token.is_some(),
            )
            .finish()
    }
}

impl PairingToken {
    pub fn parse(raw: &str) -> Result<Self, SyncCryptoError> {
        let trimmed = raw.trim();
        let encoded = trimmed.strip_prefix(PAIRING_TOKEN_PREFIX).ok_or_else(|| {
            SyncCryptoError::InvalidPairingToken(format!(
                "token must start with '{PAIRING_TOKEN_PREFIX}'"
            ))
        })?;
        let json_bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(encoded).map_err(|e| {
            SyncCryptoError::InvalidPairingToken(format!("invalid base64url payload: {e}"))
        })?);
        let wire: PairingTokenWire = serde_json::from_slice(&json_bytes).map_err(|e| {
            SyncCryptoError::InvalidPairingToken(format!("invalid token JSON: {e}"))
        })?;
        if wire.v != 1 {
            return Err(SyncCryptoError::InvalidPairingToken(format!(
                "unsupported pairing token version {}",
                wire.v
            )));
        }
        let relay_url = validate_relay_url(&wire.url)?;
        let master_key = SyncMasterKey::from_base64url(&wire.k)?;
        let relay_access_token = wire
            .r
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_string()));
        Ok(Self {
            relay_url,
            master_key,
            relay_access_token,
        })
    }

    pub fn format_zeroizing(&self) -> Result<Zeroizing<String>, SyncCryptoError> {
        let relay_url = validate_relay_url(&self.relay_url)?;
        let key_b64 = self.master_key.to_base64url();
        let wire = PairingTokenWire {
            v: 1,
            url: relay_url,
            k: key_b64.to_string(),
            r: self.relay_access_token.as_ref().map(|t| t.to_string()),
        };
        let json = Zeroizing::new(
            serde_json::to_vec(&wire)
                .map_err(|e| SyncCryptoError::InvalidPairingToken(e.to_string()))?,
        );
        let b64 = URL_SAFE_NO_PAD.encode(&*json);
        Ok(Zeroizing::new(format!("{PAIRING_TOKEN_PREFIX}{b64}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_domain_separation_and_aead_tamper_resistance() {
        let mk = SyncMasterKey::from_bytes([0x42; 32]);
        let keys = mk.derive_keys();
        assert_eq!(keys.account_id.len(), 32);
        assert_eq!(keys.account_fp.len(), 9);
        assert_eq!(&keys.account_fp[4..5], "-");
        assert_ne!(&*keys.auth_token, &*keys.admin_token);
        assert_ne!(keys.enc_key.as_slice(), mk.as_bytes());
        assert!(!format!("{mk:?}").contains("42"));
        assert!(!format!("{keys:?}").contains(&*keys.auth_token));

        let origin = "0123456789abcdef0123456789abcdef";
        let batch_id = "01900000-0000-7000-8000-000000000001";
        let ct = encrypt_batch_payload(
            &keys.enc_key,
            &keys.account_id,
            batch_id,
            origin,
            b"compressed-batch-payload",
        )
        .unwrap();
        let pt = decrypt_batch_payload(
            &keys.enc_key,
            &keys.account_id,
            batch_id,
            origin,
            &ct,
        )
        .unwrap();
        assert_eq!(pt, b"compressed-batch-payload");

        // Mutating account_id, batch_id, origin, version, nonce, ciphertext, or tag MUST fail!
        assert!(decrypt_batch_payload(&keys.enc_key, "00000000000000000000000000000000", batch_id, origin, &ct).is_err());
        assert!(decrypt_batch_payload(&keys.enc_key, &keys.account_id, "01900000-0000-7000-8000-000000000002", origin, &ct).is_err());
        assert!(decrypt_batch_payload(&keys.enc_key, &keys.account_id, batch_id, "fedcba9876543210fedcba9876543210", &ct).is_err());
        let mut flipped_ver = ct.clone();
        flipped_ver[0] = 2;
        assert!(decrypt_batch_payload(&keys.enc_key, &keys.account_id, batch_id, origin, &flipped_ver).is_err());
        let mut flipped_nonce = ct.clone();
        flipped_nonce[5] ^= 0x01;
        assert!(decrypt_batch_payload(&keys.enc_key, &keys.account_id, batch_id, origin, &flipped_nonce).is_err());
        let mut flipped_tag = ct.clone();
        let last = flipped_tag.len() - 1;
        flipped_tag[last] ^= 0x80;
        assert!(decrypt_batch_payload(&keys.enc_key, &keys.account_id, batch_id, origin, &flipped_tag).is_err());
    }

    #[test]
    fn keycheck_and_pairing_token_roundtrip_and_url_enforcement() {
        let mk = SyncMasterKey::generate().unwrap();
        let keys = mk.derive_keys();

        let std_kc = encrypt_keycheck(&keys.enc_key, &keys.account_id, &KeycheckSentinel::standard()).unwrap();
        assert!(std_kc.len() <= 256);
        let dec = decrypt_keycheck(&keys.enc_key, &keys.account_id, &std_kc).unwrap();
        assert!(!dec.clock_rebase);

        let reb_kc = encrypt_keycheck(
            &keys.enc_key,
            &keys.account_id,
            &KeycheckSentinel::clock_rebase(42, [0xab; 32]),
        )
        .unwrap();
        assert!(reb_kc.len() <= 256);
        let dec_reb = decrypt_keycheck(&keys.enc_key, &keys.account_id, &reb_kc).unwrap();
        assert!(dec_reb.clock_rebase);
        assert_eq!(dec_reb.rebase_baseline_count, 42);

        // Wrong key must fail decryption.
        let other = SyncMasterKey::generate().unwrap().derive_keys();
        assert!(decrypt_keycheck(&other.enc_key, &keys.account_id, &std_kc).is_err());

        // Pairing token roundtrip & HTTP rejection for non-localhost.
        let tok = PairingToken {
            relay_url: "https://sync.example.com/".into(),
            master_key: mk.clone(),
            relay_access_token: Some(Zeroizing::new("relay-secret-1".into())),
        };
        let encoded = tok.format_zeroizing().unwrap();
        let parsed = PairingToken::parse(&encoded).unwrap();
        assert_eq!(parsed.relay_url, "https://sync.example.com");
        assert_eq!(parsed.master_key.as_bytes(), mk.as_bytes());
        assert_eq!(
            parsed.relay_access_token.as_deref().map(String::as_str),
            Some("relay-secret-1")
        );

        assert!(validate_relay_url("http://evil.example.com").is_err());
        assert!(validate_relay_url("https://user:pass@sync.example.com").is_err());
        assert!(validate_relay_url("https://sync.example.com?foo=bar").is_err());
    }
}
