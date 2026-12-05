//! Local SQLite sync metadata, HLC clock, write capture (`SyncTx`), remote batch apply,
//! upgrade replay, resumable backfill, device rotation, and clock rebase primitives.
//!
//! Implements §5 of `docs/SYNC_SPEC.md` cleanly inside `crates/storage` so domain apps
//! (`agents`, future synced apps) can participate in declarative E2EE sync without depending
//! on networking or encryption crates (`crates/sync`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::time::Duration;

use chrono::Utc;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use superapp_core::{AppRegistry, SyncTablePolicy};

use crate::{StorageError, StorageResult, set_app_migration_version};

/// Schema migration version for the `sync` app metadata tables in `superapp.db`.
pub const SYNC_APP_MIGRATION_VERSION: i64 = 1;

/// Aligned HLC ceiling (`2100-01-01T00:00:00Z << 16`), enforced identically on BOTH
/// remote batch decode AND local `SyncTx` pre-commit issuance.
pub const MAX_VALID_HLC: i64 = 4_102_444_800_000i64 << 16;

/// Global `sync_self.last_hlc` jump clamp when observing remote timestamps (+5 minutes).
pub const HLC_REMOTE_CLAMP_AHEAD_MS: i64 = 300_000;

/// Clock skew threshold (60s) above which `system.sync` shows a non-blocking skew notice.
pub const HLC_SKEW_NOTICE_MS: i64 = 60_000;

/// SyncBatch wire/payload caps (§3.3 of `docs/SYNC_SPEC.md`, matched with `workers/sync-relay/src/wire.ts`).
pub const MAX_SINGLE_OP_UNCOMPRESSED_BYTES: usize = 384 * 1024;
pub const MAX_SINGLE_OP_COMPRESSED_BYTES: usize = 256 * 1024;
pub const MAX_SINGLE_BATCH_COMPRESSED_BYTES: usize = 256 * 1024;
pub const MAX_GROUP_PART_COMPRESSED_BYTES: usize = 250 * 1024;
pub const MAX_GROUP_PARTS: usize = 8;
pub const MAX_BATCH_DECOMPRESSED_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_GROUP_DECOMPRESSED_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PUSH_WIRE_BYTES: usize = 2 * 1024 * 1024;
pub const PUSH_HEADER_WIRE_BYTES: usize = 19; // 1B ver + 16B device_id + 2B count
pub const PUSH_PER_BATCH_FRAMING_BYTES: usize = 20; // 16B batch_id + 4B payload_len
pub const AEAD_ENVELOPE_OVERHEAD_BYTES: usize = 41; // 1B ver + 24B nonce + 16B tag
pub const MAX_BACKFILL_OPS_PER_CHUNK: usize = 64;

/// Sentinel first byte used ONLY inside local `sync_quarantine.ciphertext` when storing
/// an already-decrypted multi-part group JSON (wire envelopes always start with `0x01`).
pub const QUARANTINE_MULTIPART_JSON_PREFIX: u8 = 0x00;

/// Canonical parent-before-child table order for dependency-complete backfill & re-announce.
pub const REPLICATED_TABLE_ORDER: &[&str] = &[
    "sync_devices",
    "app_prefs",
    "notes",
    "rss_feeds",
    "rss_seen",
    "agent_chats",
    "agent_runs",
    "agent_turns",
    "agent_calls",
    "agent_turn_contexts",
];

// =============================================================================
// Exact Wire-Size & Compression Helpers
// =============================================================================

/// Exact encoded `POST /v1/accounts/:id/push` HTTP body byte length for a slice of
/// compressed batch payload lengths (accounting for header, per-batch framing, and AEAD envelope).
pub fn exact_push_wire_bytes(compressed_lens: &[usize]) -> usize {
    let mut total = PUSH_HEADER_WIRE_BYTES;
    for &len in compressed_lens {
        total = total
            .saturating_add(PUSH_PER_BATCH_FRAMING_BYTES)
            .saturating_add(AEAD_ENVELOPE_OVERHEAD_BYTES)
            .saturating_add(len);
    }
    total
}

/// Computes SHA-256 digest of arbitrary bytes.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Encodes bytes as lowercase hexadecimal.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes an even-length lowercase/uppercase hex string into raw bytes.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Generates a fresh 128-bit CSPRNG device ID (32 lowercase hex characters).
pub fn generate_device_id() -> StorageResult<String> {
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw)
        .map_err(|e| StorageError::Message(format!("CSPRNG failure generating device_id: {e}")))?;
    Ok(hex_encode(&raw))
}

/// Validates a 32-character lowercase hex device ID.
pub fn is_valid_device_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Generates a fresh lowercase RFC 9562 UUIDv7 string.
pub fn new_uuidv7() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Strictly monotonic UUIDv7 generator for deterministic `v2 -> v3` migrations.
///
/// Guarantees that rows minted in legacy `id ASC` order ALWAYS satisfy `new_uuid ASC`
/// even when thousands of legacy rows share the exact same millisecond timestamp.
pub struct MonotonicUuidV7Gen {
    last_ms: u64,
    counter: u16, // 12-bit rand_a counter (0..=4095)
}

impl MonotonicUuidV7Gen {
    pub fn new() -> Self {
        Self {
            last_ms: 0,
            counter: 0,
        }
    }

    /// Mints the next strictly monotonic UUIDv7 seeded from `hint_ms` (clamped to >= 1).
    pub fn next_for_ms(&mut self, hint_ms: i64) -> StorageResult<String> {
        let desired_ms = hint_ms.max(1) as u64;
        let ts_ms = if desired_ms > self.last_ms {
            self.last_ms = desired_ms;
            self.counter = 0;
            desired_ms
        } else if self.counter < 0x0FFF {
            self.counter += 1;
            self.last_ms
        } else {
            self.last_ms = self.last_ms.saturating_add(1);
            self.counter = 0;
            self.last_ms
        };

        let mut rand_tail = [0u8; 8];
        getrandom::getrandom(&mut rand_tail)
            .map_err(|e| StorageError::Message(format!("CSPRNG failure minting UUIDv7: {e}")))?;

        let mut bytes = [0u8; 16];
        // 48-bit big-endian Unix ms timestamp
        bytes[0] = ((ts_ms >> 40) & 0xFF) as u8;
        bytes[1] = ((ts_ms >> 32) & 0xFF) as u8;
        bytes[2] = ((ts_ms >> 24) & 0xFF) as u8;
        bytes[3] = ((ts_ms >> 16) & 0xFF) as u8;
        bytes[4] = ((ts_ms >> 8) & 0xFF) as u8;
        bytes[5] = (ts_ms & 0xFF) as u8;
        // 4-bit version (0111 = 7) + 12-bit monotonic rand_a counter
        bytes[6] = 0x70 | (((self.counter >> 8) & 0x0F) as u8);
        bytes[7] = (self.counter & 0xFF) as u8;
        // 2-bit variant (10) + 62-bit random rand_b
        bytes[8] = 0x80 | (rand_tail[0] & 0x3F);
        bytes[9..16].copy_from_slice(&rand_tail[1..8]);

        Ok(uuid::Uuid::from_bytes(bytes).to_string())
    }
}

impl Default for MonotonicUuidV7Gen {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// Hybrid Logical Clock (HLC) — Aligned Bounds & Causal Monotonicity
// =============================================================================

#[inline]
pub fn hlc_wall_ms(hlc: i64) -> i64 {
    hlc >> 16
}

#[inline]
pub fn hlc_logical(hlc: i64) -> u16 {
    (hlc & 0xFFFF) as u16
}

#[inline]
pub fn hlc_pack(wall_ms: i64, logical: u16) -> Option<i64> {
    if wall_ms < 0 {
        return None;
    }
    let shifted = wall_ms.checked_shl(16)?;
    let packed = shifted | (logical as i64);
    if (0..=MAX_VALID_HLC).contains(&packed) {
        Some(packed)
    } else {
        None
    }
}

#[inline]
pub fn is_valid_remote_hlc(hlc: i64) -> bool {
    (0..=MAX_VALID_HLC).contains(&hlc)
}

/// Issues the next local HLC strictly greater than `last_hlc` and >= `(now_ms.max(1) << 16)`.
/// Fails closed with [`StorageError::ClockExhausted`] if advancing would exceed `MAX_VALID_HLC`.
pub fn next_hlc(last_hlc: i64, now_ms: i64) -> StorageResult<i64> {
    let now = now_ms.max(1);
    let clamped_last = last_hlc.max(0);
    let last_wall = hlc_wall_ms(clamped_last);
    let last_log = hlc_logical(clamped_last);

    let (wall, logical) = if now > last_wall {
        (now, 0u16)
    } else if last_log < u16::MAX {
        (last_wall, last_log + 1)
    } else {
        let next_wall = last_wall.checked_add(1).ok_or_else(|| {
            StorageError::ClockExhausted(
                "HLC wall clock overflowed; run Rotate & Rebase Clocks in Device Sync".into(),
            )
        })?;
        (next_wall, 0u16)
    };

    hlc_pack(wall, logical).ok_or_else(|| {
        StorageError::ClockExhausted(
            "HLC reached MAX_VALID_HLC ceiling; run Rotate & Rebase Clocks in Device Sync".into(),
        )
    })
}

/// Computes `max(base_issued, max_bound + 1)` enforcing `<= MAX_VALID_HLC`.
/// Guarantees local edits always strictly beat observed skewed remote winners without
/// ever emitting an HLC above `MAX_VALID_HLC`.
pub fn causal_next_hlc(base_issued: i64, lower_bounds: &[i64]) -> StorageResult<i64> {
    if !is_valid_remote_hlc(base_issued) {
        return Err(StorageError::ClockExhausted(
            "Issued HLC exceeds MAX_VALID_HLC; run Rotate & Rebase Clocks in Device Sync".into(),
        ));
    }
    let mut target = base_issued;
    for &bound in lower_bounds {
        if bound > 0 {
            let bumped = bound.checked_add(1).ok_or_else(|| {
                StorageError::ClockExhausted(
                    "Observed HLC reached i64::MAX; run Rotate & Rebase Clocks in Device Sync"
                        .into(),
                )
            })?;
            if bumped > MAX_VALID_HLC {
                return Err(StorageError::ClockExhausted(
                    "Observed cell/chat HLC reached MAX_VALID_HLC; run Rotate & Rebase Clocks in Device Sync"
                        .into(),
                ));
            }
            if bumped > target {
                target = bumped;
            }
        }
    }
    Ok(target)
}

/// Observes a validated remote HLC, advancing global `last_hlc` clamped to at most
/// `+HLC_REMOTE_CLAMP_AHEAD_MS` (+5 min) ahead of `now_ms`. Returns `(new_last_hlc, skew_notice_ms)`.
pub fn observe_remote_hlc_clamped(
    current_last_hlc: i64,
    remote_hlc: i64,
    now_ms: i64,
) -> (i64, Option<i64>) {
    let now = now_ms.max(1);
    let max_allowed = hlc_pack(now.saturating_add(HLC_REMOTE_CLAMP_AHEAD_MS), u16::MAX)
        .unwrap_or(MAX_VALID_HLC);
    let clamped = remote_hlc.clamp(0, max_allowed);
    let new_last = current_last_hlc.max(clamped).min(MAX_VALID_HLC);
    let skew_ms = hlc_wall_ms(remote_hlc).saturating_sub(now);
    let notice = if skew_ms.abs() > HLC_SKEW_NOTICE_MS {
        Some(skew_ms)
    } else {
        None
    };
    (new_last, notice)
}

// =============================================================================
// Wire Batch & Op Structures
// =============================================================================

fn default_part_index() -> u32 {
    0
}

fn default_part_count() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SyncBatch {
    pub v: u8,
    pub batch_id: String,
    pub origin: String,
    pub origin_seq: i64,
    pub created_hlc: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default = "default_part_index")]
    pub part_index: u32,
    #[serde(default = "default_part_count")]
    pub part_count: u32,
    pub ops: Vec<SyncOp>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum SyncOp {
    InsertRow {
        tbl: String,
        row_id: String,
        cols: BTreeMap<String, Value>,
    },
    SetCols {
        tbl: String,
        row_id: String,
        cells: Vec<LwwCell>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LwwCell {
    pub col: String,
    pub val: Value,
    pub hlc: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_origin: Option<String>,
}

/// Validates structural invariants and aligned HLC bounds (`0 <= hlc <= MAX_VALID_HLC`) of a batch.
pub fn validate_sync_batch(batch: &SyncBatch) -> StorageResult<()> {
    if batch.v != 1 {
        return Err(StorageError::Message(format!(
            "unsupported SyncBatch version {}",
            batch.v
        )));
    }
    if batch.batch_id.is_empty() || batch.batch_id.len() > 64 {
        return Err(StorageError::Message("invalid SyncBatch batch_id".into()));
    }
    if !is_valid_device_id(&batch.origin) {
        return Err(StorageError::Message(format!(
            "invalid SyncBatch origin '{}'",
            batch.origin
        )));
    }
    if batch.origin_seq < 0 {
        return Err(StorageError::Message(format!(
            "negative SyncBatch origin_seq {}",
            batch.origin_seq
        )));
    }
    if !is_valid_remote_hlc(batch.created_hlc) {
        return Err(StorageError::Message(format!(
            "SyncBatch created_hlc {} outside valid range [0, MAX_VALID_HLC]",
            batch.created_hlc
        )));
    }
    if batch.part_count == 0 || (batch.part_count as usize) > MAX_GROUP_PARTS {
        return Err(StorageError::Message(format!(
            "invalid SyncBatch part_count {}",
            batch.part_count
        )));
    }
    if batch.part_index >= batch.part_count {
        return Err(StorageError::Message(format!(
            "SyncBatch part_index {} >= part_count {}",
            batch.part_index, batch.part_count
        )));
    }
    if batch.part_count > 1 && batch.group_id.as_deref().unwrap_or("").is_empty() {
        return Err(StorageError::Message(
            "multi-part SyncBatch missing group_id".into(),
        ));
    }
    for op in &batch.ops {
        match op {
            SyncOp::InsertRow { tbl, row_id, cols } => {
                if tbl.is_empty() || row_id.is_empty() {
                    return Err(StorageError::Message(
                        "InsertRow op missing tbl or row_id".into(),
                    ));
                }
                if let Some(created_hlc) = cols.get("created_hlc").and_then(Value::as_i64)
                    && !is_valid_remote_hlc(created_hlc)
                {
                    return Err(StorageError::Message(format!(
                        "InsertRow {tbl}.{row_id} created_hlc {created_hlc} out of bounds"
                    )));
                }
            }
            SyncOp::SetCols { tbl, row_id, cells } => {
                if tbl.is_empty() || row_id.is_empty() {
                    return Err(StorageError::Message(
                        "SetCols op missing tbl or row_id".into(),
                    ));
                }
                for cell in cells {
                    if cell.col.is_empty() {
                        return Err(StorageError::Message("SetCols cell missing col".into()));
                    }
                    if !is_valid_remote_hlc(cell.hlc) {
                        return Err(StorageError::Message(format!(
                            "SetCols {tbl}.{row_id}.{} hlc {} outside valid range [0, MAX_VALID_HLC]",
                            cell.col, cell.hlc
                        )));
                    }
                    if let Some(ref w) = cell.writer_origin
                        && !is_valid_device_id(w)
                    {
                        return Err(StorageError::Message(format!(
                            "SetCols invalid writer_origin '{w}'"
                        )));
                    }
                    // Also validate HLC-bearing domain columns if written via SetCols.
                    if matches!(
                        cell.col.as_str(),
                        "created_hlc" | "cancel_requested_hlc" | "remote_decision_hlc"
                    ) && let Some(v) = cell.val.as_i64()
                        && !is_valid_remote_hlc(v)
                    {
                        return Err(StorageError::Message(format!(
                            "SetCols {tbl}.{row_id}.{} value {v} outside valid HLC range",
                            cell.col
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Serializes `batch` as compact JSON and raw-deflates it (level 6).
/// Returns `(compressed_bytes, canonical_sha256, uncompressed_json_len)`.
pub fn compress_batch(batch: &SyncBatch) -> StorageResult<(Vec<u8>, [u8; 32], usize)> {
    let json = serde_json::to_vec(batch)?;
    let uncompressed_len = json.len();
    let compressed = raw_deflate(&json)?;
    let hash = sha256_bytes(&compressed);
    Ok((compressed, hash, uncompressed_len))
}

/// Raw-deflates `input` at compression level 6.
pub fn raw_deflate(input: &[u8]) -> StorageResult<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(input)?;
    Ok(encoder.finish()?)
}

/// Bounded raw-inflate (`Read::take(max_decompressed + 1)`) BEFORE JSON deserialization,
/// defending against decompression bombs.
pub fn decompress_batch_bounded(
    compressed: &[u8],
    max_decompressed: usize,
) -> StorageResult<(SyncBatch, Vec<u8>)> {
    let mut decoder = DeflateDecoder::new(compressed).take((max_decompressed as u64) + 1);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).map_err(|e| {
        StorageError::Message(format!("sync batch deflate decompression failed: {e}"))
    })?;
    if raw.len() > max_decompressed {
        return Err(StorageError::Message(format!(
            "sync batch exceeds maximum decompressed size ({max_decompressed} bytes)"
        )));
    }
    let batch: SyncBatch = serde_json::from_slice(&raw)?;
    validate_sync_batch(&batch)?;
    Ok((batch, raw))
}

// =============================================================================
// Schema Init & `sync_self` Row
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncSelfRow {
    pub device_id: String,
    pub previous_device_ids: Vec<String>,
    pub install_fp: String,
    pub device_name: String,
    pub sync_epoch: i64,
    pub log_gen: i64,
    pub local_origin_seq: i64,
    pub last_hlc: i64,
    pub received_server_seq: i64,
    pub applied_server_seq: i64,
    pub last_server_batch_id: String,
    pub account_id: String,
    pub last_account_id: String,
    pub adopted_rebase_accounts: Vec<String>,
    pub last_synced_hlc: i64,
    pub relay_url: String,
    pub keycheck_sha256: Option<Vec<u8>>,
    pub last_sync_ms: i64,
    pub backfill_done: bool,
    pub backfill_cursor: String,
    pub restore_catchup_active: bool,
    pub recovery_409_pending: bool,
    pub pending_rebase_finalize: bool,
    pub pending_rebase_count: i64,
    pub pending_rebase_sha256: Option<Vec<u8>>,
}

/// Initializes all 12 sync metadata tables in `superapp.db` (`app_migrations('sync') = 1`)
/// and seeds `sync_self` (id = 1) if missing.
pub fn init_sync_schema(
    conn: &Connection,
    default_device_name: &str,
    install_fp: &str,
) -> StorageResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_self (
            id                       INTEGER PRIMARY KEY CHECK (id = 1),
            device_id                TEXT NOT NULL,
            previous_device_ids_json TEXT NOT NULL DEFAULT '[]',
            install_fp               TEXT NOT NULL DEFAULT '',
            device_name              TEXT NOT NULL DEFAULT '',
            sync_epoch               INTEGER NOT NULL DEFAULT 1,
            log_gen                  INTEGER NOT NULL DEFAULT 1,
            local_origin_seq         INTEGER NOT NULL DEFAULT 0,
            last_hlc                 INTEGER NOT NULL DEFAULT 0,
            received_server_seq      INTEGER NOT NULL DEFAULT 0,
            applied_server_seq       INTEGER NOT NULL DEFAULT 0,
            last_server_batch_id     TEXT NOT NULL DEFAULT '',
            account_id               TEXT NOT NULL DEFAULT '',
            last_account_id          TEXT NOT NULL DEFAULT '',
            adopted_rebase_accounts_json TEXT NOT NULL DEFAULT '[]',
            last_synced_hlc          INTEGER NOT NULL DEFAULT 0,
            relay_url                TEXT NOT NULL DEFAULT '',
            keycheck_sha256          BLOB,
            last_sync_ms             INTEGER NOT NULL DEFAULT 0,
            backfill_done            INTEGER NOT NULL DEFAULT 0,
            backfill_cursor          TEXT NOT NULL DEFAULT '',
            restore_catchup_active   INTEGER NOT NULL DEFAULT 0,
            recovery_409_pending     INTEGER NOT NULL DEFAULT 0,
            pending_rebase_finalize  INTEGER NOT NULL DEFAULT 0,
            pending_rebase_count     INTEGER NOT NULL DEFAULT 0,
            pending_rebase_sha256    BLOB
        );

        CREATE TABLE IF NOT EXISTS sync_devices (
            device_id    TEXT PRIMARY KEY,
            name         TEXT NOT NULL DEFAULT '',
            platform     TEXT NOT NULL DEFAULT '',
            last_seen_ms INTEGER NOT NULL DEFAULT 0,
            hidden       INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS app_prefs (
            key        TEXT PRIMARY KEY,
            value_json TEXT NOT NULL DEFAULT 'null',
            updated_ms INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS sync_col_hlc (
            tbl           TEXT NOT NULL,
            row_id        TEXT NOT NULL,
            col           TEXT NOT NULL,
            hlc           INTEGER NOT NULL,
            writer_origin TEXT NOT NULL,
            synced        INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (tbl, row_id, col)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS sync_outbox (
            seq                INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id         TEXT NOT NULL,
            sync_epoch         INTEGER NOT NULL,
            group_id           TEXT,
            batch_id           TEXT NOT NULL UNIQUE,
            origin             TEXT NOT NULL,
            origin_seq         INTEGER NOT NULL,
            created_hlc        INTEGER NOT NULL,
            payload_compressed BLOB NOT NULL,
            canonical_sha256   BLOB NOT NULL,
            attempts           INTEGER NOT NULL DEFAULT 0,
            next_retry_ms      INTEGER NOT NULL DEFAULT 0,
            last_error         TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_sync_outbox_acct
            ON sync_outbox(account_id, sync_epoch, seq ASC);

        CREATE TABLE IF NOT EXISTS sync_local_receipts (
            account_id       TEXT NOT NULL,
            batch_id         TEXT NOT NULL,
            origin           TEXT NOT NULL,
            origin_seq       INTEGER NOT NULL,
            canonical_sha256 BLOB NOT NULL,
            recorded_ms      INTEGER NOT NULL,
            PRIMARY KEY (account_id, batch_id)
        );
        CREATE INDEX IF NOT EXISTS idx_sync_receipts_origin_seq
            ON sync_local_receipts(account_id, origin, origin_seq);

        CREATE TABLE IF NOT EXISTS sync_staging (
            account_id   TEXT NOT NULL,
            group_id     TEXT NOT NULL,
            part_index   INTEGER NOT NULL,
            part_count   INTEGER NOT NULL,
            server_seq   INTEGER NOT NULL,
            batch_id     TEXT NOT NULL,
            origin       TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            received_ms  INTEGER NOT NULL,
            PRIMARY KEY (account_id, group_id, part_index)
        );

        CREATE TABLE IF NOT EXISTS sync_pending_cells (
            account_id    TEXT NOT NULL,
            tbl           TEXT NOT NULL,
            row_id        TEXT NOT NULL,
            col           TEXT NOT NULL,
            hlc           INTEGER NOT NULL,
            writer_origin TEXT NOT NULL,
            val_json      TEXT NOT NULL,
            PRIMARY KEY (account_id, tbl, row_id, col)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS sync_deferred_ops (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id  TEXT NOT NULL,
            sync_epoch  INTEGER NOT NULL,
            server_seq  INTEGER NOT NULL,
            batch_id    TEXT NOT NULL,
            origin      TEXT NOT NULL,
            tbl         TEXT NOT NULL,
            row_id      TEXT NOT NULL,
            op_kind     TEXT NOT NULL,
            op_json     TEXT NOT NULL,
            received_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_sync_deferred_acct
            ON sync_deferred_ops(account_id, id ASC);

        CREATE TABLE IF NOT EXISTS sync_quarantine (
            account_id  TEXT NOT NULL,
            log_gen     INTEGER NOT NULL,
            batch_id    TEXT NOT NULL,
            server_seq  INTEGER NOT NULL,
            origin      TEXT NOT NULL,
            ciphertext  BLOB NOT NULL,
            error       TEXT NOT NULL,
            received_ms INTEGER NOT NULL,
            PRIMARY KEY (account_id, log_gen, batch_id)
        );

        CREATE TABLE IF NOT EXISTS sync_local_dead_letter (
            account_id         TEXT NOT NULL,
            batch_id           TEXT NOT NULL,
            group_id           TEXT,
            created_hlc        INTEGER NOT NULL,
            payload_compressed BLOB NOT NULL,
            error              TEXT NOT NULL,
            failed_ms          INTEGER NOT NULL,
            PRIMARY KEY (account_id, batch_id)
        );

        CREATE TABLE IF NOT EXISTS sync_rebase_buffer (
            id                INTEGER PRIMARY KEY AUTOINCREMENT,
            target_account_id TEXT NOT NULL,
            payload_json      TEXT NOT NULL,
            created_ms        INTEGER NOT NULL
        );",
    )?;

    // Additive upgrade for any existing local v3 DB created before resumable state columns existed.
    for (tbl, col, ddl) in [
        (
            "sync_self",
            "recovery_409_pending",
            "ALTER TABLE sync_self ADD COLUMN recovery_409_pending INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "sync_self",
            "pending_rebase_finalize",
            "ALTER TABLE sync_self ADD COLUMN pending_rebase_finalize INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "sync_self",
            "pending_rebase_count",
            "ALTER TABLE sync_self ADD COLUMN pending_rebase_count INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "sync_self",
            "pending_rebase_sha256",
            "ALTER TABLE sync_self ADD COLUMN pending_rebase_sha256 BLOB",
        ),
        (
            "sync_self",
            "last_account_id",
            "ALTER TABLE sync_self ADD COLUMN last_account_id TEXT NOT NULL DEFAULT ''",
        ),
        (
            "sync_self",
            "adopted_rebase_accounts_json",
            "ALTER TABLE sync_self ADD COLUMN adopted_rebase_accounts_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "sync_self",
            "last_synced_hlc",
            "ALTER TABLE sync_self ADD COLUMN last_synced_hlc INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "sync_col_hlc",
            "synced",
            "ALTER TABLE sync_col_hlc ADD COLUMN synced INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !column_exists_raw(conn, tbl, col)? {
            conn.execute_batch(ddl)?;
        }
    }

    let exists: Option<i64> = conn
        .query_row("SELECT id FROM sync_self WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    if exists.is_none() {
        let device_id = generate_device_id()?;
        conn.execute(
            "INSERT INTO sync_self (id, device_id, install_fp, device_name)
             VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO NOTHING",
            params![device_id, install_fp, default_device_name],
        )?;
    }
    set_app_migration_version(conn, "sync", SYNC_APP_MIGRATION_VERSION)?;
    Ok(())
}

/// Cheap read-only check used by host shells BEFORE `AgentEngine::start` to decide
/// `defer_startup_sweep`, independent of whether `SyncEngine::start` succeeded (never fails open
/// on a cloned/broken sync DB!).
pub fn db_has_configured_sync_account(db_path: &std::path::Path) -> bool {
    if !db_path.exists() {
        return false;
    }
    let Ok(conn) = crate::open_ro(db_path) else {
        return false;
    };
    if !table_exists_raw(&conn, "sync_self").unwrap_or(false) {
        return false;
    }
    match conn.query_row("SELECT account_id FROM sync_self WHERE id = 1", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(acct) => !acct.trim().is_empty(),
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        // Fail closed if `sync_self` exists but could not be read cleanly.
        Err(_) => true,
    }
}

/// Loads the singleton `sync_self` row.
pub fn load_sync_self(conn: &Connection) -> StorageResult<SyncSelfRow> {
    conn.query_row(
        "SELECT device_id, previous_device_ids_json, install_fp, device_name,
                sync_epoch, log_gen, local_origin_seq, last_hlc,
                received_server_seq, applied_server_seq, last_server_batch_id,
                account_id, last_account_id, adopted_rebase_accounts_json,
                last_synced_hlc, relay_url, keycheck_sha256, last_sync_ms,
                backfill_done, backfill_cursor, restore_catchup_active,
                recovery_409_pending, pending_rebase_finalize,
                pending_rebase_count, pending_rebase_sha256
         FROM sync_self WHERE id = 1",
        [],
        |r| {
            let prev_json: String = r.get(1)?;
            let previous_device_ids: Vec<String> =
                serde_json::from_str(&prev_json).unwrap_or_default();
            let adopted_json: String = r.get(13)?;
            let adopted_rebase_accounts: Vec<String> =
                serde_json::from_str(&adopted_json).unwrap_or_default();
            Ok(SyncSelfRow {
                device_id: r.get(0)?,
                previous_device_ids,
                install_fp: r.get(2)?,
                device_name: r.get(3)?,
                sync_epoch: r.get(4)?,
                log_gen: r.get(5)?,
                local_origin_seq: r.get(6)?,
                last_hlc: r.get(7)?,
                received_server_seq: r.get(8)?,
                applied_server_seq: r.get(9)?,
                last_server_batch_id: r.get(10)?,
                account_id: r.get(11)?,
                last_account_id: r.get(12)?,
                adopted_rebase_accounts,
                last_synced_hlc: r.get(14)?,
                relay_url: r.get(15)?,
                keycheck_sha256: r.get(16)?,
                last_sync_ms: r.get(17)?,
                backfill_done: r.get::<_, i64>(18)? != 0,
                backfill_cursor: r.get(19)?,
                restore_catchup_active: r.get::<_, i64>(20)? != 0,
                recovery_409_pending: r.get::<_, i64>(21)? != 0,
                pending_rebase_finalize: r.get::<_, i64>(22)? != 0,
                pending_rebase_count: r.get(23)?,
                pending_rebase_sha256: r.get(24)?,
            })
        },
    )
    .map_err(StorageError::from)
}

/// Durably records `account_id` into `sync_self.adopted_rebase_accounts_json` so reconnecting
/// to this already-adopted rebased generation after `Disconnect` preserves post-baseline edits
/// instead of rolling local state back to the original baseline!
pub fn record_adopted_rebase_account_on_tx(
    tx: &Transaction<'_>,
    account_id: &str,
) -> StorageResult<()> {
    if account_id.is_empty() {
        return Ok(());
    }
    let sr = load_sync_self(tx)?;
    let mut list = sr.adopted_rebase_accounts;
    if !list.iter().any(|a| a == account_id) {
        list.push(account_id.to_string());
        let json = serde_json::to_string(&list)?;
        tx.execute(
            "UPDATE sync_self SET adopted_rebase_accounts_json = ?1 WHERE id = 1",
            params![&json],
        )?;
    }
    Ok(())
}

/// Returns true if a SQLite error is transient (busy, locked, I/O, disk full, OOM) and MUST
/// be retried instead of quarantined.
pub fn is_transient_sqlite_error(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => matches!(
            ffi.code,
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::SystemIoFailure
                | ErrorCode::DiskFull
                | ErrorCode::OutOfMemory
                | ErrorCode::OperationInterrupted
        ),
        _ => false,
    }
}

/// Opens a `BEGIN IMMEDIATE` transaction with bounded jittered retry on `SQLITE_BUSY`/`LOCKED`.
pub fn begin_immediate_retry(conn: &Connection) -> StorageResult<Transaction<'_>> {
    let mut attempt = 0u32;
    loop {
        match Transaction::new_unchecked(conn, TransactionBehavior::Immediate) {
            Ok(tx) => return Ok(tx),
            Err(e) if is_transient_sqlite_error(&e) && attempt < 12 => {
                attempt += 1;
                let mut jitter = [0u8; 1];
                let _ = getrandom::getrandom(&mut jitter);
                let base_ms = (5u64 << attempt.min(4)).min(80);
                let sleep_ms = base_ms + (jitter[0] as u64 % 15);
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            Err(e) => return Err(StorageError::Sql(e)),
        }
    }
}

// =============================================================================
// `SyncTx` — Atomic Local Write Capture + Multi-Part Atomic Grouping
// =============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitOutcome {
    pub enqueued_batches: usize,
    pub last_hlc: i64,
}

/// Atomic local transaction that records replicated operations into `sync_col_hlc`,
/// `sync_outbox`, and `sync_local_receipts` inside the exact same `BEGIN IMMEDIATE`
/// SQLite transaction as the domain mutation.
pub struct SyncTx<'a> {
    tx: Transaction<'a>,
    self_row: SyncSelfRow,
    now_ms: i64,
    ops: Vec<SyncOp>,
    suppress_outbox: bool,
    hlc_dirty: bool,
}

impl<'a> SyncTx<'a> {
    /// Opens an `IMMEDIATE` transaction (with jittered `SQLITE_BUSY` retry) and loads `sync_self`.
    pub fn begin(conn: &'a Connection, now_ms: i64) -> StorageResult<Self> {
        let tx = begin_immediate_retry(conn)?;
        let self_row = load_sync_self(&tx)?;
        Ok(Self {
            tx,
            self_row,
            now_ms: now_ms.max(1),
            ops: Vec::new(),
            suppress_outbox: false,
            hlc_dirty: false,
        })
    }

    pub fn begin_now(conn: &'a Connection) -> StorageResult<Self> {
        Self::begin(conn, Utc::now().timestamp_millis())
    }

    /// Underlying SQLite connection inside this `BEGIN IMMEDIATE` transaction.
    pub fn conn(&self) -> &Connection {
        &self.tx
    }

    pub fn device_id(&self) -> &str {
        &self.self_row.device_id
    }

    pub fn account_id(&self) -> &str {
        &self.self_row.account_id
    }

    pub fn sync_epoch(&self) -> i64 {
        self.self_row.sync_epoch
    }

    pub fn now_ms(&self) -> i64 {
        self.now_ms
    }

    pub fn set_suppress_outbox(&mut self, suppress: bool) {
        self.suppress_outbox = suppress;
    }

    /// Issues the next global HLC on `sync_self.last_hlc` (enforcing `<= MAX_VALID_HLC`).
    pub fn issue_hlc(&mut self) -> StorageResult<i64> {
        let hlc = next_hlc(self.self_row.last_hlc, self.now_ms)?;
        self.self_row.last_hlc = hlc;
        self.hlc_dirty = true;
        Ok(hlc)
    }

    /// Issues a causally monotone HLC strictly greater than every bound in `lower_bounds`,
    /// without raising global `sync_self.last_hlc` to a skewed remote clock!
    pub fn issue_causal_hlc(&mut self, lower_bounds: &[i64]) -> StorageResult<i64> {
        let base = self.issue_hlc()?;
        causal_next_hlc(base, lower_bounds)
    }

    /// Checks whether `chat_id` is excluded from sync (`agent_chat_sync_scope.sync_excluded = 1`).
    pub fn is_chat_sync_excluded(&self, chat_id: &str) -> StorageResult<bool> {
        if !table_exists(&self.tx, "agent_chat_sync_scope")? {
            return Ok(false);
        }
        let flag: Option<i64> = self
            .tx
            .query_row(
                "SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(flag.unwrap_or(0) != 0)
    }

    /// Records an `AppendOnly` row insert for replication (no-op for outbox if unconfigured,
    /// suppressed, or `chat_scope_id` is `sync_excluded = 1`).
    pub fn record_insert_row(
        &mut self,
        tbl: &str,
        row_id: &str,
        cols: BTreeMap<String, Value>,
        chat_scope_id: Option<&str>,
    ) -> StorageResult<()> {
        if let Some(cid) = chat_scope_id
            && self.is_chat_sync_excluded(cid)?
        {
            return Ok(());
        }
        let op = SyncOp::InsertRow {
            tbl: tbl.to_string(),
            row_id: row_id.to_string(),
            cols,
        };
        enforce_single_op_bounds(&op)?;
        self.ops.push(op);
        Ok(())
    }

    /// Stamps causally monotone per-cell HLCs into `sync_col_hlc` and queues `SetCols` for replication.
    ///
    /// Note: updates `sync_col_hlc` EVEN when sync is unconfigured or `chat_scope_id` is excluded,
    /// so later backfill or "Share to Synced Account" has exact local provenance.
    pub fn record_set_cols(
        &mut self,
        tbl: &str,
        row_id: &str,
        cols: Vec<(&str, Value)>,
        chat_scope_id: Option<&str>,
    ) -> StorageResult<i64> {
        if cols.is_empty() {
            return Ok(self.self_row.last_hlc);
        }
        let mut cells = Vec::with_capacity(cols.len());
        let mut max_stamped = 0i64;
        let device_id = self.self_row.device_id.clone();

        for (col, val) in cols {
            let existing: Option<i64> = self
                .tx
                .query_row(
                    "SELECT hlc FROM sync_col_hlc WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                    params![tbl, row_id, col],
                    |r| r.get(0),
                )
                .optional()?;
            let base = self.issue_hlc()?;
            let bounds = existing.map(|h| [h]);
            let op_hlc = match bounds {
                Some(ref b) => causal_next_hlc(base, b)?,
                None => base,
            };
            self.tx.execute(
                "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0)
                 ON CONFLICT(tbl, row_id, col) DO UPDATE SET
                    hlc = excluded.hlc,
                    writer_origin = excluded.writer_origin,
                    synced = 0",
                params![tbl, row_id, col, op_hlc, &device_id],
            )?;
            if op_hlc > max_stamped {
                max_stamped = op_hlc;
            }
            let wire_val = sanitize_wire_cell_value(tbl, col, val);
            cells.push(LwwCell {
                col: col.to_string(),
                val: wire_val,
                hlc: op_hlc,
                writer_origin: None, // implicit batch.origin == this device
            });
        }

        let excluded = match chat_scope_id {
            Some(cid) => self.is_chat_sync_excluded(cid)?,
            None => false,
        };
        if !excluded {
            let op = SyncOp::SetCols {
                tbl: tbl.to_string(),
                row_id: row_id.to_string(),
                cells,
            };
            enforce_single_op_bounds(&op)?;
            self.ops.push(op);
        }

        Ok(max_stamped)
    }

    /// Atomically stamps all `cols` in a single `SetCols` op with ONE shared causal HLC so an
    /// entire logical content group (e.g. `notes`: `title`, `body`, `revision`, `updated_ms`)
    /// wins or loses LWW together across peers even under clock skew or HLC ties.
    pub fn record_set_cols_atomic(
        &mut self,
        tbl: &str,
        row_id: &str,
        cols: Vec<(&str, Value)>,
        chat_scope_id: Option<&str>,
    ) -> StorageResult<i64> {
        if cols.is_empty() {
            return Ok(self.self_row.last_hlc);
        }
        let device_id = self.self_row.device_id.clone();
        let mut bounds = Vec::with_capacity(cols.len());
        for (col, _) in &cols {
            if let Some(existing) = self
                .tx
                .query_row(
                    "SELECT hlc FROM sync_col_hlc WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                    params![tbl, row_id, *col],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                bounds.push(existing);
            }
        }
        let base = self.issue_hlc()?;
        let op_hlc = if bounds.is_empty() {
            base
        } else {
            causal_next_hlc(base, &bounds)?
        };

        let mut cells = Vec::with_capacity(cols.len());
        for (col, val) in cols {
            self.tx.execute(
                "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0)
                 ON CONFLICT(tbl, row_id, col) DO UPDATE SET
                    hlc = excluded.hlc,
                    writer_origin = excluded.writer_origin,
                    synced = 0",
                params![tbl, row_id, col, op_hlc, &device_id],
            )?;
            let wire_val = sanitize_wire_cell_value(tbl, col, val);
            cells.push(LwwCell {
                col: col.to_string(),
                val: wire_val,
                hlc: op_hlc,
                writer_origin: None,
            });
        }

        let excluded = match chat_scope_id {
            Some(cid) => self.is_chat_sync_excluded(cid)?,
            None => false,
        };
        if !excluded {
            let op = SyncOp::SetCols {
                tbl: tbl.to_string(),
                row_id: row_id.to_string(),
                cells,
            };
            enforce_single_op_bounds(&op)?;
            self.ops.push(op);
        }

        Ok(op_hlc)
    }

    /// Queues an already-provenanced `SetCols` op (used by backfill, `409` re-announce, and
    /// "Share to Synced Account") preserving exact stored `(hlc, writer_origin)` per cell!
    pub fn record_set_cols_with_provenance(
        &mut self,
        tbl: &str,
        row_id: &str,
        cells: Vec<LwwCell>,
    ) -> StorageResult<()> {
        if cells.is_empty() {
            return Ok(());
        }
        let op = SyncOp::SetCols {
            tbl: tbl.to_string(),
            row_id: row_id.to_string(),
            cells,
        };
        enforce_single_op_bounds(&op)?;
        self.ops.push(op);
        Ok(())
    }

    /// Atomically partitions captured ops (if configured), writes `sync_outbox` + `sync_local_receipts`,
    /// updates `sync_self`, and commits the transaction.
    pub fn commit(mut self) -> StorageResult<CommitOutcome> {
        let mut enqueued_batches = 0usize;

        if !self.ops.is_empty()
            && !self.suppress_outbox
            && !self.self_row.account_id.is_empty()
        {
            let batch_hlc = self.issue_hlc()?;
            let parts = partition_ops_into_atomic_batches(
                &self.ops,
                &self.self_row.device_id,
                self.self_row.local_origin_seq,
                batch_hlc,
            )?;

            for part in parts {
                self.self_row.local_origin_seq = part.batch.origin_seq;
                self.tx.execute(
                    "INSERT INTO sync_outbox (
                        account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                        created_hlc, payload_compressed, canonical_sha256
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        &self.self_row.account_id,
                        self.self_row.sync_epoch,
                        &part.batch.group_id,
                        &part.batch.batch_id,
                        &part.batch.origin,
                        part.batch.origin_seq,
                        part.batch.created_hlc,
                        &part.compressed,
                        &part.canonical_sha256[..],
                    ],
                )?;
                self.tx.execute(
                    "INSERT INTO sync_local_receipts (
                        account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(account_id, batch_id) DO NOTHING",
                    params![
                        &self.self_row.account_id,
                        &part.batch.batch_id,
                        &part.batch.origin,
                        part.batch.origin_seq,
                        &part.canonical_sha256[..],
                        self.now_ms,
                    ],
                )?;
                enqueued_batches += 1;
            }
            self.hlc_dirty = true;
        }

        if self.hlc_dirty || enqueued_batches > 0 {
            self.tx.execute(
                "UPDATE sync_self SET last_hlc = ?1, local_origin_seq = ?2 WHERE id = 1",
                params![self.self_row.last_hlc, self.self_row.local_origin_seq],
            )?;
        }

        let last_hlc = self.self_row.last_hlc;
        self.tx.commit()?;
        Ok(CommitOutcome {
            enqueued_batches,
            last_hlc,
        })
    }
}

pub struct PreparedBatchPart {
    pub batch: SyncBatch,
    pub compressed: Vec<u8>,
    pub canonical_sha256: [u8; 32],
}

fn enforce_single_op_bounds(op: &SyncOp) -> StorageResult<()> {
    let raw = serde_json::to_vec(op)?;
    if raw.len() > MAX_SINGLE_OP_UNCOMPRESSED_BYTES {
        return Err(StorageError::Message(format!(
            "sync op exceeds {} KiB uncompressed limit ({} bytes)",
            MAX_SINGLE_OP_UNCOMPRESSED_BYTES / 1024,
            raw.len()
        )));
    }
    let compressed = raw_deflate(&raw)?;
    if compressed.len() > MAX_SINGLE_OP_COMPRESSED_BYTES {
        return Err(StorageError::Message(format!(
            "sync op exceeds {} KiB compressed limit ({} bytes)",
            MAX_SINGLE_OP_COMPRESSED_BYTES / 1024,
            compressed.len()
        )));
    }
    Ok(())
}

/// Partitions `ops` into either 1 single-part `SyncBatch` (<= 256 KiB compressed, <= 2 MiB
/// uncompressed) or a multi-part atomic group (`2..=8` parts, each <= 250 KiB compressed,
/// total uncompressed <= 4 MiB, and exact push wire size <= 2 MiB).
pub fn partition_ops_into_atomic_batches(
    ops: &[SyncOp],
    origin: &str,
    starting_origin_seq: i64,
    created_hlc: i64,
) -> StorageResult<Vec<PreparedBatchPart>> {
    // Fast path: try single batch first.
    let single = SyncBatch {
        v: 1,
        batch_id: new_uuidv7(),
        origin: origin.to_string(),
        origin_seq: starting_origin_seq + 1,
        created_hlc,
        group_id: None,
        part_index: 0,
        part_count: 1,
        ops: ops.to_vec(),
    };
    let (compressed, hash, uncompressed_len) = compress_batch(&single)?;
    if compressed.len() <= MAX_SINGLE_BATCH_COMPRESSED_BYTES
        && uncompressed_len <= MAX_BATCH_DECOMPRESSED_BYTES
        && exact_push_wire_bytes(&[compressed.len()]) <= MAX_PUSH_WIRE_BYTES
    {
        return Ok(vec![PreparedBatchPart {
            batch: single,
            compressed,
            canonical_sha256: hash,
        }]);
    }

    // Multi-part atomic group path: greedily pack ops into <= MAX_GROUP_PARTS parts,
    // each <= MAX_GROUP_PART_COMPRESSED_BYTES compressed and <= MAX_BATCH_DECOMPRESSED_BYTES uncompressed.
    let group_id = new_uuidv7();
    let mut grouped_ops: Vec<Vec<SyncOp>> = Vec::new();
    let mut current: Vec<SyncOp> = Vec::new();

    for op in ops {
        let mut candidate = current.clone();
        candidate.push(op.clone());
        let probe = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: origin.to_string(),
            origin_seq: starting_origin_seq + 1,
            created_hlc,
            group_id: Some(group_id.clone()),
            part_index: 0,
            part_count: MAX_GROUP_PARTS as u32,
            ops: candidate,
        };
        let (c_bytes, _, u_len) = compress_batch(&probe)?;
        if c_bytes.len() <= MAX_GROUP_PART_COMPRESSED_BYTES
            && u_len <= MAX_BATCH_DECOMPRESSED_BYTES
        {
            current.push(op.clone());
            continue;
        }
        if !current.is_empty() {
            grouped_ops.push(std::mem::take(&mut current));
            if grouped_ops.len() >= MAX_GROUP_PARTS {
                return Err(StorageError::Message(format!(
                    "sync transaction exceeds maximum {MAX_GROUP_PARTS} atomic parts"
                )));
            }
            // Retry this op alone in a fresh part.
            let single_op_probe = SyncBatch {
                v: 1,
                batch_id: new_uuidv7(),
                origin: origin.to_string(),
                origin_seq: starting_origin_seq + 1,
                created_hlc,
                group_id: Some(group_id.clone()),
                part_index: 0,
                part_count: MAX_GROUP_PARTS as u32,
                ops: vec![op.clone()],
            };
            let (s_comp, _, s_uncomp) = compress_batch(&single_op_probe)?;
            if s_comp.len() > MAX_GROUP_PART_COMPRESSED_BYTES
                || s_uncomp > MAX_BATCH_DECOMPRESSED_BYTES
            {
                return Err(StorageError::Message(format!(
                    "single sync op ({} compressed bytes) exceeds multi-part limit ({} bytes)",
                    s_comp.len(),
                    MAX_GROUP_PART_COMPRESSED_BYTES
                )));
            }
            current.push(op.clone());
        } else {
            return Err(StorageError::Message(format!(
                "single sync op ({} compressed bytes) exceeds multi-part limit ({} bytes)",
                c_bytes.len(),
                MAX_GROUP_PART_COMPRESSED_BYTES
            )));
        }
    }
    if !current.is_empty() {
        grouped_ops.push(current);
    }

    let part_count = grouped_ops.len();
    if part_count == 0 || part_count > MAX_GROUP_PARTS {
        return Err(StorageError::Message(format!(
            "sync transaction requires {part_count} parts (max {MAX_GROUP_PARTS})"
        )));
    }

    let mut prepared = Vec::with_capacity(part_count);
    let mut comp_lens = Vec::with_capacity(part_count);
    let mut total_uncompressed = 0usize;

    for (idx, part_ops) in grouped_ops.into_iter().enumerate() {
        let batch = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: origin.to_string(),
            origin_seq: starting_origin_seq + (idx as i64) + 1,
            created_hlc,
            group_id: Some(group_id.clone()),
            part_index: idx as u32,
            part_count: part_count as u32,
            ops: part_ops,
        };
        let (compressed, hash, u_len) = compress_batch(&batch)?;
        if compressed.len() > MAX_GROUP_PART_COMPRESSED_BYTES {
            return Err(StorageError::Message(format!(
                "atomic group part {idx} exceeds {} KiB compressed cap ({} bytes)",
                MAX_GROUP_PART_COMPRESSED_BYTES / 1024,
                compressed.len()
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(u_len);
        if total_uncompressed > MAX_GROUP_DECOMPRESSED_BYTES {
            return Err(StorageError::Message(format!(
                "atomic group exceeds {} MiB total uncompressed cap ({total_uncompressed} bytes)",
                MAX_GROUP_DECOMPRESSED_BYTES / (1024 * 1024)
            )));
        }
        comp_lens.push(compressed.len());
        prepared.push(PreparedBatchPart {
            batch,
            compressed,
            canonical_sha256: hash,
        });
    }

    let wire_bytes = exact_push_wire_bytes(&comp_lens);
    if wire_bytes > MAX_PUSH_WIRE_BYTES {
        return Err(StorageError::Message(format!(
            "atomic group wire push size ({wire_bytes} bytes) exceeds 2 MiB relay cap ({MAX_PUSH_WIRE_BYTES} bytes)"
        )));
    }

    Ok(prepared)
}

/// Strips local file paths from `agent_calls.media_refs_json` before syncing (§6.6).
pub fn sanitize_media_refs_json(raw: &str) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(raw) else {
        return "[]".to_string();
    };
    if let Some(arr) = val.as_array_mut() {
        for item in arr.iter_mut() {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("path".to_string(), Value::String(String::new()));
            }
        }
        serde_json::to_string(&val).unwrap_or_else(|_| "[]".to_string())
    } else {
        "[]".to_string()
    }
}

fn sanitize_wire_cell_value(tbl: &str, col: &str, val: Value) -> Value {
    if tbl == "agent_calls"
        && col == "media_refs_json"
        && let Value::String(raw) = val
    {
        return Value::String(sanitize_media_refs_json(&raw));
    }
    val
}

// =============================================================================
// Remote Batch Apply, Staging, Quarantine & Upgrade Replay
// =============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub touched_tables: BTreeSet<String>,
    pub touched_chat_ids: BTreeSet<String>,
    pub restored_own_origin: bool,
    pub skew_notice_ms: Option<i64>,
    pub deferred_count: usize,
    pub pending_cell_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyBatchOutcome {
    AlreadyAppliedLocalEcho,
    CloneConflict {
        conflicting_local_batch_id: String,
        remote_batch_id: String,
        origin_seq: i64,
    },
    Staged {
        group_id: String,
        received_parts: usize,
        total_parts: usize,
    },
    Applied(ApplyReport),
    Quarantined {
        error: String,
    },
}

/// Tracks every `(tbl, row_id)` (for `AppendOnly`) and `(tbl, row_id, col) -> (hlc, writer_origin)`
/// (for `LwwColumns`) observed during a `409` pull-from-0 scan so re-announcement uploads ONLY
/// rows/cells missing or newer locally (§4.3).
#[derive(Clone, Debug, Default)]
pub struct RelayPresenceSet {
    pub append_rows: HashSet<(String, String)>,
    pub lww_cells: HashMap<(String, String, String), (i64, String)>,
}

impl RelayPresenceSet {
    pub fn record_batch(&mut self, batch: &SyncBatch) {
        for op in &batch.ops {
            match op {
                SyncOp::InsertRow { tbl, row_id, .. } => {
                    self.append_rows.insert((tbl.clone(), row_id.clone()));
                }
                SyncOp::SetCols { tbl, row_id, cells } => {
                    for cell in cells {
                        let writer = cell
                            .writer_origin
                            .clone()
                            .unwrap_or_else(|| batch.origin.clone());
                        let key = (tbl.clone(), row_id.clone(), cell.col.clone());
                        let entry = self
                            .lww_cells
                            .entry(key)
                            .or_insert_with(|| (-1, String::new()));
                        if (cell.hlc, writer.as_str()) > (entry.0, entry.1.as_str()) {
                            *entry = (cell.hlc, writer);
                        }
                    }
                }
            }
        }
    }
}

/// Input parameters for [`apply_verified_batch`].
pub struct ApplyBatchInput<'a> {
    pub account_id: &'a str,
    pub sync_epoch: i64,
    pub log_gen: i64,
    pub server_seq: i64,
    pub batch: &'a SyncBatch,
    pub compressed_bytes: &'a [u8],
    pub raw_ciphertext: &'a [u8],
    pub now_ms: i64,
    pub rebase_apply_mode: bool,
    /// When true, applies a conflicting same-`origin` batch as a remote peer without rotating
    /// local identity or inserting a conflicting own-origin receipt (used by the winning side
    /// of deterministic single-side clone resolution).
    pub force_apply_as_remote: bool,
    /// When true (live relay pull), advances `received_server_seq`, `applied_server_seq`, and
    /// `last_server_batch_id`. MUST be `false` on quarantine replay so continuity cursors are
    /// never corrupted with stale `batch_id`s or old-`log_gen` `server_seq`s!
    pub advance_cursor: bool,
}

/// Applies a verified (AEAD-decrypted, decompressed, schema-validated) remote `SyncBatch`
/// according to §3.5 and §5.5 of `docs/SYNC_SPEC.md`.
///
/// Guarantees:
/// - Never quarantines transient SQLite errors (`SQLITE_BUSY`/`LOCKED`/`IOERR`/`FULL`).
/// - For multi-part atomic groups, the final arriving part stages, assembles, applies all ops,
///   clears `sync_staging`, and advances cursors in ONE single `BEGIN IMMEDIATE` transaction so
///   a crash or transient `SQLITE_BUSY` can NEVER strand a complete group past `received_server_seq`.
/// - On permanent constraint/FK error on `COMMIT` under `PRAGMA defer_foreign_keys = ON`,
///   explicitly verifies `conn.is_autocommit()` (calling `ROLLBACK` if still open) before
///   recording `sync_quarantine` in a fresh transaction.
#[allow(clippy::too_many_arguments)]
pub fn apply_verified_batch(
    conn: &Connection,
    registry: &AppRegistry,
    input: &ApplyBatchInput<'_>,
) -> StorageResult<ApplyBatchOutcome> {
    let canonical_sha256 = sha256_bytes(input.compressed_bytes);
    let self_row = load_sync_self(conn)?;
    let this_device_id = self_row.device_id.clone();

    // 1. Receipt / Restore / Fork check (§3.5)
    let existing_receipt: Option<Vec<u8>> = conn
        .query_row(
            "SELECT canonical_sha256 FROM sync_local_receipts
             WHERE account_id = ?1 AND batch_id = ?2",
            params![input.account_id, &input.batch.batch_id],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(stored_hash) = existing_receipt {
        if stored_hash.as_slice() == &canonical_sha256[..] {
            // Proven local echo: advance cursors cleanly without SQL re-apply (when live pull),
            // AND ensure any chat referenced by this verified relay batch has `sync_excluded = 0`
            // so a previously shared chat can NEVER remain stuck `Local only` after Download-Only
            // reconnects!
            if input.advance_cursor || !input.batch.ops.is_empty() {
                let tx = begin_immediate_retry(conn)?;
                let echo_chat_ids = resolve_chat_ids_for_ops_on_tx(&tx, &input.batch.ops)?;
                if !echo_chat_ids.is_empty() && table_exists_raw(&tx, "agent_chat_sync_scope")? {
                    for cid in &echo_chat_ids {
                        let _ = tx.execute(
                            "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 0)
                             ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 0",
                            params![cid],
                        );
                    }
                }
                mark_batch_ops_synced_on_tx(&tx, &input.batch.origin, &input.batch.ops)?;
                if input.advance_cursor {
                    let synced_hlc = if input.batch.origin == this_device_id {
                        input.batch.created_hlc
                    } else {
                        0
                    };
                    tx.execute(
                        "UPDATE sync_self SET
                            received_server_seq  = MAX(received_server_seq, ?1),
                            applied_server_seq   = MAX(applied_server_seq, ?1),
                            last_server_batch_id = ?2,
                            last_sync_ms         = ?3,
                            last_synced_hlc      = MAX(last_synced_hlc, ?4)
                         WHERE id = 1",
                        params![
                            input.server_seq,
                            &input.batch.batch_id,
                            input.now_ms,
                            synced_hlc
                        ],
                    )?;
                }
                tx.commit()?;
            }
            return Ok(ApplyBatchOutcome::AlreadyAppliedLocalEcho);
        } else {
            // Same batch_id with mismatched payload hash -> quarantine!
            return quarantine_batch(
                conn,
                input.account_id,
                input.log_gen,
                input.server_seq,
                &input.batch.batch_id,
                &input.batch.origin,
                input.raw_ciphertext,
                "canonical_sha256 mismatch against local receipt",
                input.now_ms,
                input.advance_cursor,
                None,
            );
        }
    }

    let mut is_restored_own_origin = false;
    if input.batch.origin == this_device_id && !input.force_apply_as_remote {
        let conflicting: Option<String> = conn
            .query_row(
                "SELECT batch_id FROM sync_local_receipts
                 WHERE account_id = ?1 AND origin = ?2 AND origin_seq = ?3 AND batch_id != ?4
                 LIMIT 1",
                params![
                    input.account_id,
                    &this_device_id,
                    input.batch.origin_seq,
                    &input.batch.batch_id
                ],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(conflicting_local_batch_id) = conflicting {
            return Ok(ApplyBatchOutcome::CloneConflict {
                conflicting_local_batch_id,
                remote_batch_id: input.batch.batch_id.clone(),
                origin_seq: input.batch.origin_seq,
            });
        }
        is_restored_own_origin = true;
    }

    // 2. Multi-part atomic group staging + single-txn assembly & apply (§5.5 steps 3–4)
    if input.batch.part_count > 1 {
        // NEVER stage a standalone partial batch during quarantine replay (`advance_cursor == false`):
        // a lone incomplete part in `sync_staging` would wedge the `CatchupComplete` barrier forever!
        if !input.advance_cursor {
            return Ok(ApplyBatchOutcome::Quarantined {
                error: "incomplete multi-part batch cannot be replayed standalone".into(),
            });
        }
        let Some(group_id) = input.batch.group_id.clone() else {
            return quarantine_batch(
                conn,
                input.account_id,
                input.log_gen,
                input.server_seq,
                &input.batch.batch_id,
                &input.batch.origin,
                input.raw_ciphertext,
                "multi-part batch missing group_id",
                input.now_ms,
                input.advance_cursor,
                None,
            );
        };
        let payload_json = serde_json::to_string(input.batch)?;
        let total_parts = input.batch.part_count as usize;

        enum MultipartTxOutcome {
            Staged { received_parts: usize },
            OversizedGroup,
            Applied(ApplyReport),
        }

        let mut assembled_for_quarantine: Vec<(i64, SyncBatch, [u8; 32])> = Vec::new();
        let tx_res: Result<MultipartTxOutcome, rusqlite::Error> = (|| {
            let tx = match begin_immediate_retry(conn) {
                Ok(t) => t,
                Err(StorageError::Sql(e)) => return Err(e),
                Err(other) => {
                    return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(other)));
                }
            };
            tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;

            // Stage incoming part inside this transaction.
            tx.execute(
                "INSERT INTO sync_staging (
                    account_id, group_id, part_index, part_count,
                    server_seq, batch_id, origin, payload_json, received_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(account_id, group_id, part_index) DO UPDATE SET
                    part_count   = excluded.part_count,
                    server_seq   = excluded.server_seq,
                    batch_id     = excluded.batch_id,
                    origin       = excluded.origin,
                    payload_json = excluded.payload_json,
                    received_ms  = excluded.received_ms",
                params![
                    input.account_id,
                    &group_id,
                    input.batch.part_index as i64,
                    input.batch.part_count as i64,
                    input.server_seq,
                    &input.batch.batch_id,
                    &input.batch.origin,
                    &payload_json,
                    input.now_ms,
                ],
            )?;

            // Check within the exact same transaction whether all parts 0..part_count are present.
            let staged: Vec<(u32, u32, i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT part_index, part_count, server_seq, payload_json
                     FROM sync_staging
                     WHERE account_id = ?1 AND group_id = ?2
                     ORDER BY part_index ASC",
                )?;
                stmt.query_map(params![input.account_id, &group_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u32,
                        r.get::<_, i64>(1)? as u32,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };

            let all_present = staged.len() == total_parts
                && staged
                    .iter()
                    .enumerate()
                    .all(|(idx, (pi, pc, _, _))| *pi == idx as u32 && *pc as usize == total_parts);

            if !all_present {
                if input.advance_cursor {
                    tx.execute(
                        "UPDATE sync_self SET
                            received_server_seq  = MAX(received_server_seq, ?1),
                            last_server_batch_id = ?2
                         WHERE id = 1",
                        params![input.server_seq, &input.batch.batch_id],
                    )?;
                }
                tx.commit()?;
                return Ok(MultipartTxOutcome::Staged {
                    received_parts: staged.len(),
                });
            }

            // All parts present: assemble & apply atomically in THIS SAME transaction!
            let mut total_json_bytes = 0usize;
            let mut batches_to_apply: Vec<(i64, SyncBatch, [u8; 32])> =
                Vec::with_capacity(staged.len());
            for (_, _, p_seq, p_json) in staged {
                total_json_bytes = total_json_bytes.saturating_add(p_json.len());
                if total_json_bytes > MAX_GROUP_DECOMPRESSED_BYTES {
                    // Roll back cleanly; caller will quarantine + delete staging atomically.
                    drop(tx);
                    return Ok(MultipartTxOutcome::OversizedGroup);
                }
                let part_batch: SyncBatch = serde_json::from_str(&p_json).map_err(|e| {
                    rusqlite::Error::ToSqlConversionFailure(Box::new(StorageError::Json(e)))
                })?;
                let (_, p_hash, _) = compress_batch(&part_batch)
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                batches_to_apply.push((p_seq, part_batch, p_hash));
            }
            assembled_for_quarantine = batches_to_apply.clone();

            let report = apply_batches_inside_tx(
                &tx,
                registry,
                &self_row,
                input.account_id,
                input.sync_epoch,
                &batches_to_apply,
                Some(&group_id),
                input.server_seq,
                &input.batch.batch_id,
                input.now_ms,
                input.rebase_apply_mode,
                input.force_apply_as_remote,
                is_restored_own_origin,
                input.advance_cursor,
            )?;

            tx.commit()?;
            Ok(MultipartTxOutcome::Applied(report))
        })();

        return match tx_res {
            Ok(MultipartTxOutcome::Staged { received_parts }) => Ok(ApplyBatchOutcome::Staged {
                group_id,
                received_parts,
                total_parts,
            }),
            Ok(MultipartTxOutcome::Applied(report)) => Ok(ApplyBatchOutcome::Applied(report)),
            Ok(MultipartTxOutcome::OversizedGroup) => quarantine_batch(
                conn,
                input.account_id,
                input.log_gen,
                input.server_seq,
                &input.batch.batch_id,
                &input.batch.origin,
                input.raw_ciphertext,
                "assembled multi-part group exceeds 4 MiB uncompressed cap",
                input.now_ms,
                input.advance_cursor,
                Some(&group_id),
            ),
            Err(err) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK;");
                }
                if is_transient_sqlite_error(&err) {
                    // Entire final-part staging + apply rolled back cleanly; cursor NOT advanced!
                    return Err(StorageError::Sql(err));
                }
                let quarantine_blob = build_multipart_quarantine_blob(
                    input.batch,
                    &assembled_for_quarantine,
                    input.raw_ciphertext,
                )?;
                quarantine_batch(
                    conn,
                    input.account_id,
                    input.log_gen,
                    input.server_seq,
                    &input.batch.batch_id,
                    &input.batch.origin,
                    &quarantine_blob,
                    &err.to_string(),
                    input.now_ms,
                    input.advance_cursor,
                    Some(&group_id),
                )
            }
        };
    }

    // 3. Single-part atomic Apply Transaction (§5.5 step 4)
    let batches_to_apply = vec![(input.server_seq, input.batch.clone(), canonical_sha256)];
    let apply_res: Result<ApplyReport, rusqlite::Error> = (|| {
        let tx = match begin_immediate_retry(conn) {
            Ok(t) => t,
            Err(StorageError::Sql(e)) => return Err(e),
            Err(other) => {
                return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(other)));
            }
        };
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        let report = apply_batches_inside_tx(
            &tx,
            registry,
            &self_row,
            input.account_id,
            input.sync_epoch,
            &batches_to_apply,
            None,
            input.server_seq,
            &input.batch.batch_id,
            input.now_ms,
            input.rebase_apply_mode,
            input.force_apply_as_remote,
            is_restored_own_origin,
            input.advance_cursor,
        )?;
        tx.commit()?;
        Ok(report)
    })();

    match apply_res {
        Ok(report) => Ok(ApplyBatchOutcome::Applied(report)),
        Err(err) => {
            // CRITICAL: Under `PRAGMA defer_foreign_keys = ON`, a failed COMMIT leaves the
            // SQLite transaction OPEN! Explicitly ROLLBACK so the WAL write lock is released
            // before opening the quarantine transaction.
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK;");
            }
            if is_transient_sqlite_error(&err) {
                return Err(StorageError::Sql(err));
            }
            quarantine_batch(
                conn,
                input.account_id,
                input.log_gen,
                input.server_seq,
                &input.batch.batch_id,
                &input.batch.origin,
                input.raw_ciphertext,
                &err.to_string(),
                input.now_ms,
                input.advance_cursor,
                None,
            )
        }
    }
}

/// Defensive startup / sync-cycle sweep for any already-complete multi-part groups in
/// `sync_staging` (e.g., from an interrupted older client before single-txn final-part apply).
/// Atomically applies each complete group (or quarantines on permanent error) and deletes its
/// `sync_staging` rows so `CatchupComplete` can never wedge indefinitely.
pub fn replay_complete_staged_groups(
    conn: &Connection,
    registry: &AppRegistry,
    account_id: &str,
    sync_epoch: i64,
    log_gen: i64,
    now_ms: i64,
) -> StorageResult<ApplyReport> {
    let complete_groups: Vec<(String, usize)> = {
        let mut stmt = conn.prepare(
            "SELECT group_id, MIN(part_count) AS pc
             FROM sync_staging
             WHERE account_id = ?1
             GROUP BY group_id
             HAVING COUNT(*) = MIN(part_count)
                AND MIN(part_count) = MAX(part_count)
                AND MIN(part_count) > 1
             ORDER BY MIN(server_seq) ASC",
        )?;
        stmt.query_map(params![account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut combined_report = ApplyReport::default();
    for (group_id, expected_parts) in complete_groups {
        let self_row = load_sync_self(conn)?;
        let staged: Vec<(u32, u32, i64, String, String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT part_index, part_count, server_seq, batch_id, origin, payload_json
                 FROM sync_staging
                 WHERE account_id = ?1 AND group_id = ?2
                 ORDER BY part_index ASC",
            )?;
            stmt.query_map(params![account_id, &group_id], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u32,
                    r.get::<_, i64>(1)? as u32,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let all_contiguous = staged.len() == expected_parts
            && staged
                .iter()
                .enumerate()
                .all(|(idx, (pi, pc, _, _, _, _))| {
                    *pi == idx as u32 && *pc as usize == expected_parts
                });
        if !all_contiguous {
            continue;
        }

        let last_seq = staged.iter().map(|r| r.2).max().unwrap_or(0);
        let last_batch_id = staged
            .last()
            .map(|r| r.3.clone())
            .unwrap_or_default();
        let last_origin = staged
            .last()
            .map(|r| r.4.clone())
            .unwrap_or_default();

        let mut total_json_bytes = 0usize;
        let mut oversized = false;
        let mut batches_to_apply: Vec<(i64, SyncBatch, [u8; 32])> =
            Vec::with_capacity(staged.len());
        let mut parse_err: Option<String> = None;

        for (_, _, p_seq, _, _, p_json) in &staged {
            total_json_bytes = total_json_bytes.saturating_add(p_json.len());
            if total_json_bytes > MAX_GROUP_DECOMPRESSED_BYTES {
                oversized = true;
                break;
            }
            match serde_json::from_str::<SyncBatch>(p_json) {
                Ok(part_batch) => match compress_batch(&part_batch) {
                    Ok((_, p_hash, _)) => batches_to_apply.push((*p_seq, part_batch, p_hash)),
                    Err(e) => {
                        parse_err = Some(e.to_string());
                        break;
                    }
                },
                Err(e) => {
                    parse_err = Some(e.to_string());
                    break;
                }
            }
        }

        if oversized || parse_err.is_some() {
            let err_msg = parse_err
                .unwrap_or_else(|| "assembled multi-part group exceeds 4 MiB uncompressed cap".into());
            let _ = quarantine_batch(
                conn,
                account_id,
                log_gen,
                last_seq,
                &last_batch_id,
                &last_origin,
                b"",
                &err_msg,
                now_ms,
                false,
                Some(&group_id),
            )?;
            continue;
        }

        let apply_res: Result<ApplyReport, rusqlite::Error> = (|| {
            let tx = match begin_immediate_retry(conn) {
                Ok(t) => t,
                Err(StorageError::Sql(e)) => return Err(e),
                Err(other) => {
                    return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(other)));
                }
            };
            tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
            let report = apply_batches_inside_tx(
                &tx,
                registry,
                &self_row,
                account_id,
                sync_epoch,
                &batches_to_apply,
                Some(&group_id),
                last_seq,
                &last_batch_id,
                now_ms,
                false,
                false,
                false,
                false,
            )?;
            // Advance applied_server_seq up to this completed staged group without altering
            // continuity cursor `last_server_batch_id`!
            tx.execute(
                "UPDATE sync_self SET applied_server_seq = MAX(applied_server_seq, ?1) WHERE id = 1",
                params![last_seq],
            )?;
            tx.commit()?;
            Ok(report)
        })();

        match apply_res {
            Ok(rep) => {
                combined_report.touched_tables.extend(rep.touched_tables);
                combined_report.touched_chat_ids.extend(rep.touched_chat_ids);
                combined_report.deferred_count += rep.deferred_count;
                combined_report.restored_own_origin |= rep.restored_own_origin;
                if let Some(s) = rep.skew_notice_ms {
                    combined_report.skew_notice_ms = Some(
                        combined_report
                            .skew_notice_ms
                            .map_or(s, |prev| if s.abs() > prev.abs() { s } else { prev }),
                    );
                }
            }
            Err(err) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK;");
                }
                if is_transient_sqlite_error(&err) {
                    return Err(StorageError::Sql(err));
                }
                let fallback_batch = batches_to_apply
                    .last()
                    .map(|(_, b, _)| b)
                    .cloned()
                    .unwrap_or(SyncBatch {
                        v: 1,
                        batch_id: last_batch_id.clone(),
                        origin: last_origin.clone(),
                        origin_seq: 0,
                        created_hlc: 0,
                        group_id: None,
                        part_index: 0,
                        part_count: 1,
                        ops: Vec::new(),
                    });
                let q_blob = build_multipart_quarantine_blob(
                    &fallback_batch,
                    &batches_to_apply,
                    b"",
                )?;
                let _ = quarantine_batch(
                    conn,
                    account_id,
                    log_gen,
                    last_seq,
                    &last_batch_id,
                    &last_origin,
                    &q_blob,
                    &err.to_string(),
                    now_ms,
                    false,
                    Some(&group_id),
                )?;
            }
        }
    }

    Ok(combined_report)
}

#[allow(clippy::too_many_arguments)]
fn apply_batches_inside_tx(
    tx: &Transaction<'_>,
    registry: &AppRegistry,
    self_row: &SyncSelfRow,
    account_id: &str,
    sync_epoch: i64,
    batches_to_apply: &[(i64, SyncBatch, [u8; 32])],
    completed_group_id: Option<&str>,
    fallback_server_seq: i64,
    cursor_batch_id: &str,
    now_ms: i64,
    rebase_apply_mode: bool,
    force_apply_as_remote: bool,
    initial_restored_own_origin: bool,
    advance_cursor: bool,
) -> Result<ApplyReport, rusqlite::Error> {
    let this_device_id = self_row.device_id.as_str();
    let mut report = ApplyReport::default();
    let mut max_hlc_seen = self_row.last_hlc;
    let mut max_origin_seq_restored = self_row.local_origin_seq;
    let mut any_restored = initial_restored_own_origin;

    for (b_seq, b, b_hash) in batches_to_apply {
        let (obs_hlc, skew) = observe_remote_hlc_clamped(max_hlc_seen, b.created_hlc, now_ms);
        max_hlc_seen = obs_hlc;
        if let Some(s) = skew {
            report.skew_notice_ms = Some(
                report
                    .skew_notice_ms
                    .map_or(s, |prev| if s.abs() > prev.abs() { s } else { prev }),
            );
        }

        for op in &b.ops {
            apply_single_op_in_tx(
                tx,
                registry,
                account_id,
                sync_epoch,
                *b_seq,
                &b.batch_id,
                &b.origin,
                this_device_id,
                op,
                now_ms,
                rebase_apply_mode,
                &mut max_hlc_seen,
                &mut report,
            )?;
        }

        if b.origin == this_device_id && !force_apply_as_remote {
            any_restored = true;
            max_origin_seq_restored = max_origin_seq_restored.max(b.origin_seq);
            tx.execute(
                "INSERT INTO sync_local_receipts (
                    account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(account_id, batch_id) DO NOTHING",
                params![
                    account_id,
                    &b.batch_id,
                    &b.origin,
                    b.origin_seq,
                    &b_hash[..],
                    now_ms,
                ],
            )?;
        }
    }

    if let Some(gid) = completed_group_id {
        tx.execute(
            "DELETE FROM sync_staging WHERE account_id = ?1 AND group_id = ?2",
            params![account_id, gid],
        )?;
    }

    let max_seq = batches_to_apply
        .iter()
        .map(|(s, _, _)| *s)
        .max()
        .unwrap_or(fallback_server_seq);

    let restore_flag: i64 =
        if (any_restored && !rebase_apply_mode) || self_row.restore_catchup_active {
            1
        } else {
            0
        };
    report.restored_own_origin = any_restored;

    if advance_cursor {
        tx.execute(
            "UPDATE sync_self SET
                last_hlc               = ?1,
                local_origin_seq       = MAX(local_origin_seq, ?2),
                received_server_seq    = MAX(received_server_seq, ?3),
                applied_server_seq     = MAX(applied_server_seq, ?3),
                last_server_batch_id   = ?4,
                last_sync_ms           = ?5,
                restore_catchup_active = ?6
             WHERE id = 1",
            params![
                max_hlc_seen,
                max_origin_seq_restored,
                max_seq,
                cursor_batch_id,
                now_ms,
                restore_flag,
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE sync_self SET
                last_hlc               = ?1,
                local_origin_seq       = MAX(local_origin_seq, ?2),
                restore_catchup_active = ?3
             WHERE id = 1",
            params![max_hlc_seen, max_origin_seq_restored, restore_flag],
        )?;
    }

    Ok(report)
}

fn build_multipart_quarantine_blob(
    last_batch: &SyncBatch,
    assembled_parts: &[(i64, SyncBatch, [u8; 32])],
    fallback_raw: &[u8],
) -> StorageResult<Vec<u8>> {
    if assembled_parts.is_empty() {
        return Ok(fallback_raw.to_vec());
    }
    let combined_ops: Vec<SyncOp> = assembled_parts
        .iter()
        .flat_map(|(_, b, _)| b.ops.clone())
        .collect();
    let combined = SyncBatch {
        v: 1,
        batch_id: last_batch.batch_id.clone(),
        origin: last_batch.origin.clone(),
        origin_seq: last_batch.origin_seq,
        created_hlc: last_batch.created_hlc,
        group_id: None,
        part_index: 0,
        part_count: 1,
        ops: combined_ops,
    };
    let mut buf = vec![QUARANTINE_MULTIPART_JSON_PREFIX];
    buf.extend_from_slice(&serde_json::to_vec(&combined)?);
    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
fn quarantine_batch(
    conn: &Connection,
    account_id: &str,
    log_gen: i64,
    server_seq: i64,
    batch_id: &str,
    origin: &str,
    ciphertext: &[u8],
    error_msg: &str,
    now_ms: i64,
    advance_cursor: bool,
    delete_staging_group_id: Option<&str>,
) -> StorageResult<ApplyBatchOutcome> {
    let tx = begin_immediate_retry(conn)?;
    if let Some(gid) = delete_staging_group_id {
        tx.execute(
            "DELETE FROM sync_staging WHERE account_id = ?1 AND group_id = ?2",
            params![account_id, gid],
        )?;
    }
    tx.execute(
        "INSERT INTO sync_quarantine (
            account_id, log_gen, batch_id, server_seq, origin, ciphertext, error, received_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(account_id, log_gen, batch_id) DO UPDATE SET
            server_seq  = excluded.server_seq,
            ciphertext  = excluded.ciphertext,
            error       = excluded.error,
            received_ms = excluded.received_ms",
        params![
            account_id,
            log_gen,
            batch_id,
            server_seq,
            origin,
            ciphertext,
            error_msg,
            now_ms,
        ],
    )?;
    if advance_cursor {
        tx.execute(
            "UPDATE sync_self SET
                received_server_seq  = MAX(received_server_seq, ?1),
                last_server_batch_id = ?2
             WHERE id = 1",
            params![server_seq, batch_id],
        )?;
    }
    tx.commit()?;
    Ok(ApplyBatchOutcome::Quarantined {
        error: error_msg.to_string(),
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_single_op_in_tx(
    tx: &Transaction<'_>,
    registry: &AppRegistry,
    account_id: &str,
    sync_epoch: i64,
    server_seq: i64,
    batch_id: &str,
    batch_origin: &str,
    this_device_id: &str,
    op: &SyncOp,
    now_ms: i64,
    rebase_apply_mode: bool,
    max_hlc_seen: &mut i64,
    report: &mut ApplyReport,
) -> Result<(), rusqlite::Error> {
    let tbl_name = match op {
        SyncOp::InsertRow { tbl, .. } | SyncOp::SetCols { tbl, .. } => tbl.as_str(),
    };
    let row_id = match op {
        SyncOp::InsertRow { row_id, .. } | SyncOp::SetCols { row_id, .. } => row_id.as_str(),
    };

    let Some(doc) = registry.table(tbl_name) else {
        save_deferred_op(
            tx,
            account_id,
            sync_epoch,
            server_seq,
            batch_id,
            batch_origin,
            tbl_name,
            row_id,
            "unknown_table",
            op,
            now_ms,
        )?;
        report.deferred_count += 1;
        return Ok(());
    };

    // If the table is registered as LocalOnly or doesn't physically exist yet in this DB, defer cleanly.
    if doc.sync == SyncTablePolicy::LocalOnly || !table_exists_raw(tx, tbl_name)? {
        save_deferred_op(
            tx,
            account_id,
            sync_epoch,
            server_seq,
            batch_id,
            batch_origin,
            tbl_name,
            row_id,
            "unknown_table",
            op,
            now_ms,
        )?;
        report.deferred_count += 1;
        return Ok(());
    }

    match (op, doc.sync) {
        (
            SyncOp::InsertRow { cols, .. },
            SyncTablePolicy::AppendOnly {
                pk,
                columns: known_policy_cols,
            },
        ) => {
            let mut known_cols: Vec<(&str, &Value)> = Vec::new();
            let mut unknown_cols: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in cols {
                if k == pk || known_policy_cols.contains(&k.as_str()) {
                    if k != pk {
                        known_cols.push((k.as_str(), v));
                    }
                } else {
                    unknown_cols.insert(k.clone(), v.clone());
                }
            }

            if !unknown_cols.is_empty() {
                save_deferred_json(
                    tx,
                    account_id,
                    sync_epoch,
                    server_seq,
                    batch_id,
                    batch_origin,
                    tbl_name,
                    row_id,
                    "append_col_backfill",
                    &serde_json::to_string(&unknown_cols).unwrap_or_else(|_| "{}".into()),
                    now_ms,
                )?;
                report.deferred_count += 1;
            }

            // Build `INSERT INTO "<tbl>" ("<pk>", "c1", ...) VALUES (?1, ?2, ...) ON CONFLICT("<pk>") DO NOTHING`
            // (or DO UPDATE in authenticated rebase_apply_mode so agent_turns.created_hlc updates!).
            let mut col_names = vec![format!("\"{}\"", escape_ident(pk))];
            let mut placeholders = vec!["?1".to_string()];
            let mut sql_params: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(row_id.to_string())];
            for (idx, (c, v)) in known_cols.iter().enumerate() {
                col_names.push(format!("\"{}\"", escape_ident(c)));
                placeholders.push(format!("?{}", idx + 2));
                sql_params.push(json_to_sql_value(v));
            }
            let conflict_clause = if rebase_apply_mode && !known_cols.is_empty() {
                let sets: Vec<String> = known_cols
                    .iter()
                    .map(|(c, _)| {
                        let e = escape_ident(c);
                        format!("\"{e}\" = excluded.\"{e}\"")
                    })
                    .collect();
                format!(
                    "ON CONFLICT(\"{}\") DO UPDATE SET {}",
                    escape_ident(pk),
                    sets.join(", ")
                )
            } else if tbl_name == "agent_turns"
                && known_cols.iter().any(|(c, _)| *c == "created_hlc")
            {
                // Pure join-semilattice (`MAX(created_hlc)`) reconciliation for immutable turns:
                // - Normal duplicates have identical `created_hlc` -> WHERE is false (`changed == 0`).
                // - Post-rebase imports of pre-rebase turns held by multiple peers converge
                //   deterministically to `MAX(created_hlc)` across all peers regardless of order!
                format!(
                    "ON CONFLICT(\"{0}\") DO UPDATE SET \"created_hlc\" = excluded.\"created_hlc\" WHERE excluded.\"created_hlc\" > \"{1}\".\"created_hlc\"",
                    escape_ident(pk),
                    escape_ident(tbl_name),
                )
            } else {
                format!("ON CONFLICT(\"{}\") DO NOTHING", escape_ident(pk))
            };
            let sql = format!(
                "INSERT INTO \"{}\" ({}) VALUES ({}) {}",
                escape_ident(tbl_name),
                col_names.join(", "),
                placeholders.join(", "),
                conflict_clause
            );
            let changed = tx.execute(&sql, rusqlite::params_from_iter(sql_params.iter()))?;
            if changed > 0 {
                report.touched_tables.insert(tbl_name.to_string());
                post_apply_append_projection(
                    tx,
                    tbl_name,
                    row_id,
                    cols,
                    batch_origin,
                    this_device_id,
                    rebase_apply_mode,
                    report,
                )?;
            }
        }
        (
            SyncOp::SetCols { cells, .. },
            SyncTablePolicy::LwwColumns {
                pk,
                columns: known_policy_cols,
                required_for_insert,
                soft_delete_col,
            },
        ) => {
            let mut known_cells: Vec<&LwwCell> = Vec::new();
            let mut unknown_cells: Vec<LwwCell> = Vec::new();
            for cell in cells {
                let (obs, skew) = observe_remote_hlc_clamped(*max_hlc_seen, cell.hlc, now_ms);
                *max_hlc_seen = obs;
                if let Some(s) = skew {
                    report.skew_notice_ms = Some(
                        report
                            .skew_notice_ms
                            .map_or(s, |prev| if s.abs() > prev.abs() { s } else { prev }),
                    );
                }
                if known_policy_cols.contains(&cell.col.as_str()) {
                    known_cells.push(cell);
                } else {
                    let mut saved = cell.clone();
                    if saved.writer_origin.is_none() {
                        saved.writer_origin = Some(batch_origin.to_string());
                    }
                    unknown_cells.push(saved);
                }
            }

            if !unknown_cells.is_empty() {
                save_deferred_json(
                    tx,
                    account_id,
                    sync_epoch,
                    server_seq,
                    batch_id,
                    batch_origin,
                    tbl_name,
                    row_id,
                    "lww_col",
                    &serde_json::to_string(&unknown_cells).unwrap_or_else(|_| "[]".into()),
                    now_ms,
                )?;
                report.deferred_count += 1;
            }

            if !known_cells.is_empty() {
                apply_known_lww_cells_in_tx(
                    tx,
                    account_id,
                    tbl_name,
                    pk,
                    row_id,
                    required_for_insert,
                    soft_delete_col,
                    batch_origin,
                    &known_cells,
                    rebase_apply_mode,
                    batch_id != "rebase-import",
                    report,
                )?;
            }
        }
        _ => {
            // Op kind doesn't match local policy (e.g. schema evolution) -> defer safely.
            save_deferred_op(
                tx,
                account_id,
                sync_epoch,
                server_seq,
                batch_id,
                batch_origin,
                tbl_name,
                row_id,
                "unknown_table",
                op,
                now_ms,
            )?;
            report.deferred_count += 1;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_known_lww_cells_in_tx(
    tx: &Transaction<'_>,
    account_id: &str,
    tbl_name: &str,
    pk: &str,
    row_id: &str,
    required_for_insert: &[&str],
    soft_delete_col: Option<&str>,
    batch_origin: &str,
    known_cells: &[&LwwCell],
    rebase_apply_mode: bool,
    mark_synced: bool,
    report: &mut ApplyReport,
) -> Result<(), rusqlite::Error> {
    // Check if target row already exists.
    let row_exists: bool = tx
        .query_row(
            &format!(
                "SELECT 1 FROM \"{}\" WHERE \"{}\" = ?1",
                escape_ident(tbl_name),
                escape_ident(pk)
            ),
            params![row_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();

    // Capture previous soft-delete state if applicable so we only flag fts_dirty on transitions.
    let prev_deleted_is_null: Option<bool> = if row_exists
        && let Some(del_col) = soft_delete_col
    {
        let v: Option<i64> = tx
            .query_row(
                &format!(
                    "SELECT \"{}\" FROM \"{}\" WHERE \"{}\" = ?1",
                    escape_ident(del_col),
                    escape_ident(tbl_name),
                    escape_ident(pk)
                ),
                params![row_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Some(v.is_none())
    } else {
        None
    };

    if row_exists {
        // Compute winning cells against sync_col_hlc (deduplicating multiple cells for same col).
        let mut winners: BTreeMap<String, (i64, String, Value)> = BTreeMap::new();
        for cell in known_cells {
            let writer = cell
                .writer_origin
                .as_deref()
                .unwrap_or(batch_origin)
                .to_string();
            let cur_best: Option<(i64, String)> = if let Some((h, w, _)) = winners.get(&cell.col) {
                Some((*h, w.clone()))
            } else if rebase_apply_mode {
                None
            } else {
                tx.query_row(
                    "SELECT hlc, writer_origin FROM sync_col_hlc
                     WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                    params![tbl_name, row_id, &cell.col],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            };
            let wins = match cur_best {
                None => true,
                Some((eh, ew)) => (cell.hlc, writer.as_str()) > (eh, ew.as_str()),
            };
            if wins {
                winners.insert(cell.col.clone(), (cell.hlc, writer, cell.val.clone()));
            }
        }

        if !winners.is_empty() {
            let mut set_clauses = Vec::with_capacity(winners.len());
            let mut sql_params: Vec<rusqlite::types::Value> = Vec::with_capacity(winners.len() + 1);
            for (idx, (col, (_, _, val))) in winners.iter().enumerate() {
                set_clauses.push(format!("\"{}\" = ?{}", escape_ident(col), idx + 1));
                sql_params.push(json_to_sql_value(val));
            }
            sql_params.push(rusqlite::types::Value::Text(row_id.to_string()));
            let sql = format!(
                "UPDATE \"{}\" SET {} WHERE \"{}\" = ?{}",
                escape_ident(tbl_name),
                set_clauses.join(", "),
                escape_ident(pk),
                sql_params.len()
            );
            tx.execute(&sql, rusqlite::params_from_iter(sql_params.iter()))?;

            let synced_int = i64::from(mark_synced);
            for (col, (hlc, writer, _)) in &winners {
                tx.execute(
                    "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(tbl, row_id, col) DO UPDATE SET
                        hlc = excluded.hlc,
                        writer_origin = excluded.writer_origin,
                        synced = excluded.synced",
                    params![tbl_name, row_id, col, hlc, writer, synced_int],
                )?;
            }

            report.touched_tables.insert(tbl_name.to_string());
            post_apply_lww_projection(
                tx,
                tbl_name,
                row_id,
                soft_delete_col,
                prev_deleted_is_null,
                &winners,
                report,
            )?;
        }
        // Confirm exact per-cell `(hlc, effective writer_origin)` version on relay: if an incoming
        // cell tied the exact local `(hlc, writer_origin)` (no column overwrite), mark it synced;
        // NEVER mark an unuploaded higher-writer local winner synced from a lower-writer equal-HLC tie!
        if mark_synced {
            for cell in known_cells {
                let writer = cell.writer_origin.as_deref().unwrap_or(batch_origin);
                tx.execute(
                    "UPDATE sync_col_hlc
                     SET synced = 1
                     WHERE tbl = ?1 AND row_id = ?2 AND col = ?3
                       AND hlc = ?4 AND writer_origin = ?5",
                    params![tbl_name, row_id, &cell.col, cell.hlc, writer],
                )?;
            }
        }
    } else {
        // Row does not exist yet: load any parked cells in sync_pending_cells and merge by (hlc, writer_origin).
        let mut merged: BTreeMap<String, (i64, String, Value)> = BTreeMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT col, hlc, writer_origin, val_json
                 FROM sync_pending_cells
                 WHERE account_id = ?1 AND tbl = ?2 AND row_id = ?3",
            )?;
            let iter = stmt.query_map(params![account_id, tbl_name, row_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for item in iter {
                let (col, hlc, writer, val_json) = item?;
                let val: Value = serde_json::from_str(&val_json).unwrap_or(Value::Null);
                merged.insert(col, (hlc, writer, val));
            }
        }

        for cell in known_cells {
            let writer = cell
                .writer_origin
                .as_deref()
                .unwrap_or(batch_origin)
                .to_string();
            let cur_best: Option<(i64, String)> = if let Some((h, w, _)) = merged.get(&cell.col) {
                Some((*h, w.clone()))
            } else if rebase_apply_mode {
                None
            } else {
                tx.query_row(
                    "SELECT hlc, writer_origin FROM sync_col_hlc
                     WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                    params![tbl_name, row_id, &cell.col],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            };
            let wins = match cur_best {
                None => true,
                Some((eh, ew)) => (cell.hlc, writer.as_str()) > (eh, ew.as_str()),
            };
            if wins {
                merged.insert(cell.col.clone(), (cell.hlc, writer, cell.val.clone()));
            }
        }

        let has_required = required_for_insert
            .iter()
            .all(|req| merged.contains_key(*req));

        if has_required && !merged.is_empty() {
            let mut col_names = vec![format!("\"{}\"", escape_ident(pk))];
            let mut placeholders = vec!["?1".to_string()];
            let mut sql_params: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(row_id.to_string())];
            for (idx, (col, (_, _, val))) in merged.iter().enumerate() {
                col_names.push(format!("\"{}\"", escape_ident(col)));
                placeholders.push(format!("?{}", idx + 2));
                sql_params.push(json_to_sql_value(val));
            }
            let sql = format!(
                "INSERT INTO \"{}\" ({}) VALUES ({})",
                escape_ident(tbl_name),
                col_names.join(", "),
                placeholders.join(", ")
            );
            tx.execute(&sql, rusqlite::params_from_iter(sql_params.iter()))?;

            tx.execute(
                "DELETE FROM sync_pending_cells
                 WHERE account_id = ?1 AND tbl = ?2 AND row_id = ?3",
                params![account_id, tbl_name, row_id],
            )?;

            let synced_int = i64::from(mark_synced);
            for (col, (hlc, writer, _)) in &merged {
                tx.execute(
                    "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(tbl, row_id, col) DO UPDATE SET
                        hlc = excluded.hlc,
                        writer_origin = excluded.writer_origin,
                        synced = excluded.synced",
                    params![tbl_name, row_id, col, hlc, writer, synced_int],
                )?;
            }

            report.touched_tables.insert(tbl_name.to_string());
            post_apply_lww_projection(
                tx,
                tbl_name,
                row_id,
                soft_delete_col,
                None,
                &merged,
                report,
            )?;
        } else {
            // Park incomplete row cells until required_for_insert columns arrive.
            for (col, (hlc, writer, val)) in &merged {
                let val_json = serde_json::to_string(val).unwrap_or_else(|_| "null".into());
                tx.execute(
                    "INSERT INTO sync_pending_cells (
                        account_id, tbl, row_id, col, hlc, writer_origin, val_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(account_id, tbl, row_id, col) DO UPDATE SET
                        hlc           = excluded.hlc,
                        writer_origin = excluded.writer_origin,
                        val_json      = excluded.val_json",
                    params![account_id, tbl_name, row_id, col, hlc, writer, &val_json],
                )?;
                report.pending_cell_count += 1;
            }
        }
    }

    Ok(())
}

/// O(1) post-apply local projections for `AppendOnly` tables (`agent_turns` FTS + thinking watermark).
#[allow(clippy::too_many_arguments)]
fn post_apply_append_projection(
    tx: &Transaction<'_>,
    tbl_name: &str,
    row_id: &str,
    cols: &BTreeMap<String, Value>,
    batch_origin: &str,
    this_device_id: &str,
    rebase_apply_mode: bool,
    report: &mut ApplyReport,
) -> Result<(), rusqlite::Error> {
    if tbl_name != "agent_turns" {
        if tbl_name == "agent_turn_contexts"
            && let Some(turn_id) = cols.get("turn_id").and_then(Value::as_str)
            && table_exists_raw(tx, "agent_turns")?
            && let Ok(Some(chat_id)) = tx
                .query_row(
                    "SELECT chat_id FROM agent_turns WHERE id = ?1",
                    params![turn_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
        {
            report.touched_chat_ids.insert(chat_id);
        }
        return Ok(());
    }

    let Some(chat_id) = cols.get("chat_id").and_then(Value::as_str) else {
        return Ok(());
    };
    report.touched_chat_ids.insert(chat_id.to_string());

    // Auto-clear sync_excluded when a remote op lands on an existing chat (§5.5 / §5.6).
    if table_exists_raw(tx, "agent_chat_sync_scope")? {
        let _ = tx.execute(
            "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 0)
             ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 0",
            params![chat_id],
        );
    }

    // 1. O(1) FTS insert for newly arrived user/assistant turn in a live chat.
    let role = cols.get("role").and_then(Value::as_str).unwrap_or("");
    let text_preview = cols
        .get("text_preview")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(role, "user" | "assistant")
        && !text_preview.is_empty()
        && table_exists_raw(tx, "agent_turns_fts")?
        && table_exists_raw(tx, "agent_turns_fts_map")?
        && table_exists_raw(tx, "agent_chats")?
    {
        let live_title: Option<String> = tx
            .query_row(
                "SELECT title FROM agent_chats WHERE id = ?1 AND deleted_ms IS NULL",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(title) = live_title {
            let already_mapped: Option<i64> = tx
                .query_row(
                    "SELECT fts_rowid FROM agent_turns_fts_map WHERE chat_id = ?1 AND turn_id = ?2",
                    params![chat_id, row_id],
                    |r| r.get(0),
                )
                .optional()?;
            if already_mapped.is_none() {
                tx.execute(
                    "INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![chat_id, row_id, title, text_preview],
                )?;
                let fts_rowid = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO agent_turns_fts_map (chat_id, turn_id, fts_rowid)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(chat_id, turn_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
                    params![chat_id, row_id, fts_rowid],
                )?;
            }
        }
    }

    // 2. Per-turn thinking watermark update (§6.5): ONLY on remote turns when prefix-altering,
    // NEVER raising above an active local run's open tool-loop turns!
    if !rebase_apply_mode
        && batch_origin != this_device_id
        && table_exists_raw(tx, "agent_chat_local_state")?
        && table_exists_raw(tx, "agent_runs")?
    {
        let turn_hlc = cols.get("created_hlc").and_then(Value::as_i64).unwrap_or(0);
        if turn_hlc > 0 {
            let active_local_run_hlc: Option<i64> = tx
                .query_row(
                    "SELECT MIN(created_hlc) FROM agent_runs
                     WHERE chat_id = ?1
                       AND origin_device_id = ?2
                       AND status IN ('pending', 'streaming', 'waiting_tools', 'waiting_approval')",
                    params![chat_id, this_device_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();

            // Determine max existing turn HLC in chat (excluding active local run's open turns).
            let candidate_watermark = match active_local_run_hlc {
                Some(active_hlc) => {
                    // Never invalidate the active local run's own turns!
                    let cap = active_hlc.saturating_sub(1);
                    if cap > 0 {
                        Some(turn_hlc.min(cap))
                    } else {
                        None
                    }
                }
                None => Some(turn_hlc),
            };

            if let Some(wm) = candidate_watermark
                && wm > 0
            {
                tx.execute(
                    "INSERT INTO agent_chat_local_state (chat_id, thinking_invalid_up_to_hlc, fts_dirty, fts_gen)
                     VALUES (?1, ?2, 0, 0)
                     ON CONFLICT(chat_id) DO UPDATE SET
                        thinking_invalid_up_to_hlc = MAX(thinking_invalid_up_to_hlc, excluded.thinking_invalid_up_to_hlc)",
                    params![chat_id, wm],
                )?;
            }
        }
    }

    Ok(())
}

/// O(1) post-apply local projections for `LwwColumns` tables (`agent_chats` soft-delete/resurrection
/// `fts_dirty` flag + `sync_excluded = 0` auto-clear + touched chat tracking).
fn post_apply_lww_projection(
    tx: &Transaction<'_>,
    tbl_name: &str,
    row_id: &str,
    soft_delete_col: Option<&str>,
    prev_deleted_is_null: Option<bool>,
    winners: &BTreeMap<String, (i64, String, Value)>,
    report: &mut ApplyReport,
) -> Result<(), rusqlite::Error> {
    match tbl_name {
        "agent_chats" => {
            report.touched_chat_ids.insert(row_id.to_string());
            if table_exists_raw(tx, "agent_chat_sync_scope")? {
                let _ = tx.execute(
                    "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 0)
                     ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 0",
                    params![row_id],
                );
            }
            if let Some(del_col) = soft_delete_col
                && table_exists_raw(tx, "agent_chat_local_state")?
            {
                let mut mark_dirty = false;
                if let Some((_, _, new_del_val)) = winners.get(del_col) {
                    let new_is_null = new_del_val.is_null();
                    match prev_deleted_is_null {
                        Some(prev_is_null) if prev_is_null != new_is_null => mark_dirty = true,
                        None if !new_is_null => mark_dirty = true,
                        _ => {}
                    }
                }
                // Also mark fts_dirty if chat title changed on a live chat so FTS title stays fresh.
                if winners.contains_key("title") && prev_deleted_is_null == Some(true) {
                    mark_dirty = true;
                }
                if mark_dirty {
                    tx.execute(
                        "INSERT INTO agent_chat_local_state (chat_id, thinking_invalid_up_to_hlc, fts_dirty, fts_gen)
                         VALUES (?1, 0, 1, 1)
                         ON CONFLICT(chat_id) DO UPDATE SET
                            fts_dirty = 1,
                            fts_gen = fts_gen + 1",
                        params![row_id],
                    )?;
                }
            }
        }
        "agent_runs" => {
            if let Some((_, _, Value::String(cid))) = winners.get("chat_id") {
                report.touched_chat_ids.insert(cid.clone());
            } else if table_exists_raw(tx, "agent_runs")?
                && let Ok(Some(cid)) = tx
                    .query_row(
                        "SELECT chat_id FROM agent_runs WHERE id = ?1",
                        params![row_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
            {
                report.touched_chat_ids.insert(cid);
            }
        }
        "agent_calls" => {
            if table_exists_raw(tx, "agent_calls")?
                && table_exists_raw(tx, "agent_runs")?
                && let Ok(Some(cid)) = tx
                    .query_row(
                        "SELECT r.chat_id FROM agent_calls c
                         JOIN agent_runs r ON r.id = c.run_id
                         WHERE c.id = ?1",
                        params![row_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
            {
                report.touched_chat_ids.insert(cid);
            }
        }
        "notes" => {
            let is_deleted: bool = if table_exists_raw(tx, "notes")? {
                tx.query_row(
                    "SELECT deleted_ms IS NOT NULL FROM notes WHERE id = ?1",
                    params![row_id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false)
            } else {
                false
            };

            if is_deleted {
                // Locally scrub tombstoned plaintext even if a concurrent remote body edit had a
                // newer HLC than `deleted_ms` (zero sync ops emitted; preserves tombstone privacy).
                tx.execute(
                    "UPDATE notes SET title = '', body = '', revision = '', trashed_ms = NULL WHERE id = ?1",
                    params![row_id],
                )?;
                if table_exists_raw(tx, "notes_fts")?
                    && table_exists_raw(tx, "notes_fts_map")?
                    && let Some(fts_rowid) = tx
                        .query_row(
                            "SELECT rowid_id FROM notes_fts_map WHERE note_id = ?1",
                            params![row_id],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()?
                {
                    let _ = tx.execute("DELETE FROM notes_fts WHERE rowid = ?1", params![fts_rowid]);
                    let _ = tx.execute("DELETE FROM notes_fts_map WHERE note_id = ?1", params![row_id]);
                }
                if table_exists_raw(tx, "notes_local_state")? {
                    let _ = tx.execute(
                        "DELETE FROM notes_local_state WHERE note_id = ?1",
                        params![row_id],
                    );
                }
            } else if table_exists_raw(tx, "notes_local_state")? {
                tx.execute(
                    "INSERT INTO notes_local_state (note_id, fts_dirty) VALUES (?1, 1)
                     ON CONFLICT(note_id) DO UPDATE SET fts_dirty = 1",
                    params![row_id],
                )?;
            }
        }
        "rss_seen" => {
            if let Some((_, _, val)) = winners.get("seen")
                && let Some(seen_val) = val.as_i64()
                && table_exists_raw(tx, "rss_articles")?
            {
                tx.execute(
                    "UPDATE rss_articles SET seen = ?1 WHERE id = ?2",
                    params![if seen_val != 0 { 1 } else { 0 }, row_id],
                )?;
            }
        }
        "rss_feeds" => {
            if let Some((_, _, val)) = winners.get("subscribed")
                && val.as_i64() == Some(1)
                && table_exists_raw(tx, "rss_feed_state")?
            {
                tx.execute(
                    "INSERT INTO rss_feed_state (feed_id, requested_seq, completed_seq)
                     VALUES (?1, 0, -1)
                     ON CONFLICT(feed_id) DO UPDATE SET requested_seq = requested_seq + 1",
                    params![row_id],
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn save_deferred_op(
    tx: &Transaction<'_>,
    account_id: &str,
    sync_epoch: i64,
    server_seq: i64,
    batch_id: &str,
    origin: &str,
    tbl: &str,
    row_id: &str,
    op_kind: &str,
    op: &SyncOp,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    let json = serde_json::to_string(op).unwrap_or_else(|_| "{}".into());
    save_deferred_json(
        tx, account_id, sync_epoch, server_seq, batch_id, origin, tbl, row_id, op_kind, &json,
        now_ms,
    )
}

#[allow(clippy::too_many_arguments)]
fn save_deferred_json(
    tx: &Transaction<'_>,
    account_id: &str,
    sync_epoch: i64,
    server_seq: i64,
    batch_id: &str,
    origin: &str,
    tbl: &str,
    row_id: &str,
    op_kind: &str,
    op_json: &str,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    tx.execute(
        "INSERT INTO sync_deferred_ops (
            account_id, sync_epoch, server_seq, batch_id, origin,
            tbl, row_id, op_kind, op_json, received_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            account_id, sync_epoch, server_seq, batch_id, origin, tbl, row_id, op_kind, op_json,
            now_ms,
        ],
    )?;
    Ok(())
}

// =============================================================================
// Upgrade Replay (`sync_deferred_ops`) — Including `append_col_backfill`
// =============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayDeferredSummary {
    pub replayed: usize,
    pub still_deferred: usize,
    pub touched_tables: BTreeSet<String>,
    pub touched_chat_ids: BTreeSet<String>,
}

/// Replays rows in `sync_deferred_ops` strictly scoped to `account_id` (§5.5 step 5).
///
/// Crucially, `append_col_backfill` executes targeted `UPDATE "<tbl>" SET <now_known_cols> WHERE <pk> = ?`
/// on existing `AppendOnly` rows so newly recognized extension columns are populated instead of
/// skipped by `ON CONFLICT DO NOTHING`!
pub fn replay_deferred_ops(
    conn: &Connection,
    registry: &AppRegistry,
    account_id: &str,
    now_ms: i64,
) -> StorageResult<ReplayDeferredSummary> {
    let self_row = load_sync_self(conn)?;
    let mut summary = ReplayDeferredSummary::default();

    struct DeferredRow {
        id: i64,
        sync_epoch: i64,
        server_seq: i64,
        batch_id: String,
        origin: String,
        tbl: String,
        row_id: String,
        op_kind: String,
        op_json: String,
    }
    let rows: Vec<DeferredRow> = {
        let mut stmt = conn.prepare(
            "SELECT id, sync_epoch, server_seq, batch_id, origin, tbl, row_id, op_kind, op_json
             FROM sync_deferred_ops
             WHERE account_id = ?1
             ORDER BY id ASC",
        )?;
        stmt.query_map(params![account_id], |r| {
            Ok(DeferredRow {
                id: r.get(0)?,
                sync_epoch: r.get(1)?,
                server_seq: r.get(2)?,
                batch_id: r.get(3)?,
                origin: r.get(4)?,
                tbl: r.get(5)?,
                row_id: r.get(6)?,
                op_kind: r.get(7)?,
                op_json: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if rows.is_empty() {
        return Ok(summary);
    }

    let tx = begin_immediate_retry(conn)?;
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    let mut max_hlc_seen = self_row.last_hlc;

    for DeferredRow {
        id: def_id,
        sync_epoch,
        server_seq,
        batch_id,
        origin,
        tbl,
        row_id,
        op_kind,
        op_json,
    } in rows
    {
        let Some(doc) = registry.table(&tbl) else {
            summary.still_deferred += 1;
            continue;
        };
        if doc.sync == SyncTablePolicy::LocalOnly || !table_exists_raw(&tx, &tbl)? {
            summary.still_deferred += 1;
            continue;
        }

        match op_kind.as_str() {
            "append_col_backfill" => {
                let SyncTablePolicy::AppendOnly {
                    pk,
                    columns: known_policy_cols,
                } = doc.sync
                else {
                    summary.still_deferred += 1;
                    continue;
                };
                let Ok(col_map) = serde_json::from_str::<BTreeMap<String, Value>>(&op_json) else {
                    tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                    continue;
                };
                let mut now_known: Vec<(String, Value)> = Vec::new();
                let mut still_unknown: BTreeMap<String, Value> = BTreeMap::new();
                for (k, v) in col_map {
                    if known_policy_cols.contains(&k.as_str()) {
                        now_known.push((k, v));
                    } else {
                        still_unknown.insert(k, v);
                    }
                }
                if now_known.is_empty() {
                    summary.still_deferred += 1;
                    continue;
                }
                let set_clauses: Vec<String> = now_known
                    .iter()
                    .enumerate()
                    .map(|(i, (c, _))| format!("\"{}\" = ?{}", escape_ident(c), i + 1))
                    .collect();
                let mut sql_params: Vec<rusqlite::types::Value> =
                    now_known.iter().map(|(_, v)| json_to_sql_value(v)).collect();
                sql_params.push(rusqlite::types::Value::Text(row_id.clone()));
                let sql = format!(
                    "UPDATE \"{}\" SET {} WHERE \"{}\" = ?{}",
                    escape_ident(&tbl),
                    set_clauses.join(", "),
                    escape_ident(pk),
                    sql_params.len()
                );
                tx.execute(&sql, rusqlite::params_from_iter(sql_params.iter()))?;
                summary.touched_tables.insert(tbl.clone());
                summary.replayed += 1;

                if still_unknown.is_empty() {
                    tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                } else {
                    let rem_json = serde_json::to_string(&still_unknown)?;
                    tx.execute(
                        "UPDATE sync_deferred_ops SET op_json = ?1 WHERE id = ?2",
                        params![rem_json, def_id],
                    )?;
                    summary.still_deferred += 1;
                }
            }
            "lww_col" => {
                let SyncTablePolicy::LwwColumns {
                    pk,
                    columns: known_policy_cols,
                    required_for_insert,
                    soft_delete_col,
                } = doc.sync
                else {
                    summary.still_deferred += 1;
                    continue;
                };
                let Ok(cells) = serde_json::from_str::<Vec<LwwCell>>(&op_json) else {
                    tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                    continue;
                };
                let mut now_known: Vec<LwwCell> = Vec::new();
                let mut still_unknown: Vec<LwwCell> = Vec::new();
                for c in cells {
                    if known_policy_cols.contains(&c.col.as_str()) {
                        now_known.push(c);
                    } else {
                        still_unknown.push(c);
                    }
                }
                if now_known.is_empty() {
                    summary.still_deferred += 1;
                    continue;
                }
                let refs: Vec<&LwwCell> = now_known.iter().collect();
                let mut report = ApplyReport::default();
                apply_known_lww_cells_in_tx(
                    &tx,
                    account_id,
                    &tbl,
                    pk,
                    &row_id,
                    required_for_insert,
                    soft_delete_col,
                    &origin,
                    &refs,
                    false,
                    true,
                    &mut report,
                )?;
                summary.touched_tables.extend(report.touched_tables);
                summary.touched_chat_ids.extend(report.touched_chat_ids);
                summary.replayed += 1;

                if still_unknown.is_empty() {
                    tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                } else {
                    let rem_json = serde_json::to_string(&still_unknown)?;
                    tx.execute(
                        "UPDATE sync_deferred_ops SET op_json = ?1 WHERE id = ?2",
                        params![rem_json, def_id],
                    )?;
                    summary.still_deferred += 1;
                }
            }
            "unknown_table" => {
                let Ok(op) = serde_json::from_str::<SyncOp>(&op_json) else {
                    tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                    continue;
                };
                let mut report = ApplyReport::default();
                apply_single_op_in_tx(
                    &tx,
                    registry,
                    account_id,
                    sync_epoch,
                    server_seq,
                    &batch_id,
                    &origin,
                    &self_row.device_id,
                    &op,
                    now_ms,
                    false,
                    &mut max_hlc_seen,
                    &mut report,
                )?;
                tx.execute("DELETE FROM sync_deferred_ops WHERE id = ?1", params![def_id])?;
                summary.touched_tables.extend(report.touched_tables);
                summary.touched_chat_ids.extend(report.touched_chat_ids);
                summary.replayed += 1;
            }
            _ => {
                summary.still_deferred += 1;
            }
        }
    }

    if max_hlc_seen > self_row.last_hlc {
        tx.execute(
            "UPDATE sync_self SET last_hlc = ?1 WHERE id = 1",
            params![max_hlc_seen],
        )?;
    }
    tx.commit()?;
    Ok(summary)
}

// =============================================================================
// Resumable Bounded Backfill, `409` Deduped Re-Announce & Single-Chat Share
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackfillStep {
    EnqueuedChunk { ops: usize, cursor: String },
    Complete,
}

/// Returns all replicated tables in topological parent-before-child order.
pub fn ordered_replicated_tables(registry: &AppRegistry) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for &name in REPLICATED_TABLE_ORDER {
        if let Some(doc) = registry.table(name)
            && doc.sync != SyncTablePolicy::LocalOnly
        {
            out.push(doc.name);
            seen.insert(doc.name);
        }
    }
    let mut extras: Vec<&'static str> = registry
        .all_tables()
        .into_iter()
        .filter(|t| t.sync != SyncTablePolicy::LocalOnly && !seen.contains(t.name))
        .map(|t| t.name)
        .collect();
    extras.sort_unstable();
    out.extend(extras);
    out
}

/// Emits one dependency-complete bounded backfill chunk (<= 64 ops / <= 256 KiB compressed)
/// advancing `sync_self.backfill_cursor` (`"<table>:<last_pk>"`), yielding cleanly between
/// chunks so Mail and Agent writers are never starved (§5.6).
///
/// When `skip_existing` is `Some` (`409` PITR recovery), skips rows/cells already present with
/// equal-or-newer provenance on the relay to prevent N-fold storage amplification!
pub fn backfill_next_chunk(
    conn: &Connection,
    registry: &AppRegistry,
    now_ms: i64,
    skip_existing: Option<&RelayPresenceSet>,
) -> StorageResult<BackfillStep> {
    let self_row = load_sync_self(conn)?;
    if self_row.account_id.is_empty() || self_row.backfill_done {
        return Ok(BackfillStep::Complete);
    }

    let tables = ordered_replicated_tables(registry);
    let (start_tbl, start_pk) = parse_backfill_cursor(&self_row.backfill_cursor);
    let start_idx = start_tbl
        .and_then(|t| tables.iter().position(|&n| n == t))
        .unwrap_or(0);

    let mut stx = SyncTx::begin(conn, now_ms)?;
    let device_id = stx.device_id().to_string();
    let mut ops_emitted = 0usize;
    let mut approx_bytes = 0usize;
    let mut next_cursor = String::new();
    let mut reached_end = true;

    'outer: for (t_idx, &tbl_name) in tables.iter().enumerate().skip(start_idx) {
        if !table_exists(stx.conn(), tbl_name)? {
            continue;
        }
        let Some(doc) = registry.table(tbl_name) else {
            continue;
        };
        let after_pk = if t_idx == start_idx {
            start_pk.unwrap_or("")
        } else {
            ""
        };

        let pk = match doc.sync {
            SyncTablePolicy::AppendOnly { pk, .. } | SyncTablePolicy::LwwColumns { pk, .. } => pk,
            SyncTablePolicy::LocalOnly => continue,
        };

        let row_pks = load_backfill_pks(stx.conn(), tbl_name, pk, after_pk, MAX_BACKFILL_OPS_PER_CHUNK)?;
        for row_id in row_pks {
            if is_row_sync_excluded(stx.conn(), tbl_name, &row_id)? {
                next_cursor = format!("{tbl_name}:{row_id}");
                continue;
            }
            if let Some(op) = build_backfill_op_for_row(
                stx.conn(),
                doc.name,
                doc.sync,
                &row_id,
                &device_id,
                skip_existing,
            )? {
                let op_size = serde_json::to_vec(&op)?.len();
                if ops_emitted > 0 && approx_bytes + op_size > MAX_SINGLE_BATCH_COMPRESSED_BYTES {
                    reached_end = false;
                    break 'outer;
                }
                match op {
                    SyncOp::InsertRow { tbl, row_id: rid, cols } => {
                        stx.record_insert_row(&tbl, &rid, cols, None)?;
                    }
                    SyncOp::SetCols { tbl, row_id: rid, cells } => {
                        stx.record_set_cols_with_provenance(&tbl, &rid, cells)?;
                    }
                }
                ops_emitted += 1;
                approx_bytes += op_size;
            }
            next_cursor = format!("{tbl_name}:{row_id}");
            if ops_emitted >= MAX_BACKFILL_OPS_PER_CHUNK {
                reached_end = false;
                break 'outer;
            }
        }
        // Check if this table has more rows beyond the chunk page we read.
        if let (Some(cur_tbl), Some(cur_pk)) = parse_backfill_cursor(&next_cursor)
            && cur_tbl == tbl_name
        {
            let more = load_backfill_pks(stx.conn(), tbl_name, pk, cur_pk, 1)?;
            if !more.is_empty() {
                reached_end = false;
                break 'outer;
            }
        }
    }

    if reached_end {
        stx.conn().execute(
            "UPDATE sync_self SET backfill_done = 1, backfill_cursor = '' WHERE id = 1",
            [],
        )?;
    } else {
        stx.conn().execute(
            "UPDATE sync_self SET backfill_done = 0, backfill_cursor = ?1 WHERE id = 1",
            params![&next_cursor],
        )?;
    }
    stx.commit()?;

    if reached_end && ops_emitted == 0 {
        Ok(BackfillStep::Complete)
    } else if reached_end {
        Ok(BackfillStep::EnqueuedChunk {
            ops: ops_emitted,
            cursor: String::new(),
        })
    } else {
        Ok(BackfillStep::EnqueuedChunk {
            ops: ops_emitted,
            cursor: next_cursor,
        })
    }
}

/// Opts a previously `sync_excluded = 1` local-only chat into sync: clears `sync_excluded = 0`
/// and publishes a dependency-complete baseline (`agent_chats` -> `agent_runs` -> `agent_turns`
/// -> `agent_calls` -> `agent_turn_contexts`) in chunked transactions (§5.6).
pub fn share_local_chat_to_sync(
    conn: &Connection,
    registry: &AppRegistry,
    chat_id: &str,
    now_ms: i64,
) -> StorageResult<usize> {
    let self_row = load_sync_self(conn)?;
    let device_id = self_row.device_id.clone();

    // Clear exclusion first inside a transaction with chat baseline.
    let mut ops_to_emit: Vec<SyncOp> = Vec::new();
    {
        let tx = begin_immediate_retry(conn)?;
        if table_exists_raw(&tx, "agent_chat_sync_scope")? {
            tx.execute(
                "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 0)
                 ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 0",
                params![chat_id],
            )?;
        }

        // Collect all rows for this chat in topological parent-before-child order.
        if let Some(doc) = registry.table("agent_chats")
            && table_exists_raw(&tx, "agent_chats")?
            && let Some(op) = build_backfill_op_for_row(&tx, doc.name, doc.sync, chat_id, &device_id, None)?
        {
            ops_to_emit.push(op);
        }
        if let Some(doc) = registry.table("agent_runs")
            && table_exists_raw(&tx, "agent_runs")?
        {
            let mut stmt = tx.prepare("SELECT id FROM agent_runs WHERE chat_id = ?1 ORDER BY id ASC")?;
            let ids: Vec<String> = stmt
                .query_map(params![chat_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for rid in ids {
                if let Some(op) = build_backfill_op_for_row(&tx, doc.name, doc.sync, &rid, &device_id, None)? {
                    ops_to_emit.push(op);
                }
            }
        }
        if let Some(doc) = registry.table("agent_turns")
            && table_exists_raw(&tx, "agent_turns")?
        {
            let mut stmt = tx.prepare("SELECT id FROM agent_turns WHERE chat_id = ?1 ORDER BY id ASC")?;
            let ids: Vec<String> = stmt
                .query_map(params![chat_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for tid in ids {
                if let Some(op) = build_backfill_op_for_row(&tx, doc.name, doc.sync, &tid, &device_id, None)? {
                    ops_to_emit.push(op);
                }
            }
        }
        if let Some(doc) = registry.table("agent_calls")
            && table_exists_raw(&tx, "agent_calls")?
        {
            let mut stmt = tx.prepare(
                "SELECT c.id FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE r.chat_id = ?1
                 ORDER BY c.id ASC",
            )?;
            let ids: Vec<String> = stmt
                .query_map(params![chat_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for cid in ids {
                if let Some(op) = build_backfill_op_for_row(&tx, doc.name, doc.sync, &cid, &device_id, None)? {
                    ops_to_emit.push(op);
                }
            }
        }
        if let Some(doc) = registry.table("agent_turn_contexts")
            && table_exists_raw(&tx, "agent_turn_contexts")?
        {
            let mut stmt = tx.prepare(
                "SELECT ctx.id FROM agent_turn_contexts ctx
                 JOIN agent_turns t ON t.id = ctx.turn_id
                 WHERE t.chat_id = ?1
                 ORDER BY ctx.id ASC",
            )?;
            let ids: Vec<String> = stmt
                .query_map(params![chat_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for xid in ids {
                if let Some(op) = build_backfill_op_for_row(&tx, doc.name, doc.sync, &xid, &device_id, None)? {
                    ops_to_emit.push(op);
                }
            }
        }
        tx.commit()?;
    }

    let total_ops = ops_to_emit.len();
    for chunk in ops_to_emit.chunks(MAX_BACKFILL_OPS_PER_CHUNK) {
        let mut stx = SyncTx::begin(conn, now_ms)?;
        for op in chunk {
            match op {
                SyncOp::InsertRow { tbl, row_id, cols } => {
                    stx.record_insert_row(tbl, row_id, cols.clone(), None)?;
                }
                SyncOp::SetCols { tbl, row_id, cells } => {
                    stx.record_set_cols_with_provenance(tbl, row_id, cells.clone())?;
                }
            }
        }
        stx.commit()?;
    }

    Ok(total_ops)
}

fn parse_backfill_cursor(cursor: &str) -> (Option<&str>, Option<&str>) {
    if cursor.is_empty() {
        return (None, None);
    }
    match cursor.split_once(':') {
        Some((t, pk)) if !t.is_empty() => (Some(t), Some(pk)),
        _ => (None, None),
    }
}

fn load_backfill_pks(
    conn: &Connection,
    tbl: &str,
    pk: &str,
    after_pk: &str,
    limit: usize,
) -> StorageResult<Vec<String>> {
    let sql = if after_pk.is_empty() {
        format!(
            "SELECT \"{}\" FROM \"{}\" ORDER BY \"{}\" ASC LIMIT ?1",
            escape_ident(pk),
            escape_ident(tbl),
            escape_ident(pk)
        )
    } else {
        format!(
            "SELECT \"{}\" FROM \"{}\" WHERE \"{}\" > ?1 ORDER BY \"{}\" ASC LIMIT ?2",
            escape_ident(pk),
            escape_ident(tbl),
            escape_ident(pk),
            escape_ident(pk)
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = if after_pk.is_empty() {
        stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map(params![after_pk, limit as i64], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(rows)
}

fn is_row_sync_excluded(conn: &Connection, tbl: &str, row_id: &str) -> StorageResult<bool> {
    if !table_exists(conn, "agent_chat_sync_scope")? {
        return Ok(false);
    }
    let chat_id: Option<String> = match tbl {
        "agent_chats" => Some(row_id.to_string()),
        "agent_runs" => conn
            .query_row(
                "SELECT chat_id FROM agent_runs WHERE id = ?1",
                params![row_id],
                |r| r.get(0),
            )
            .optional()?,
        "agent_turns" => conn
            .query_row(
                "SELECT chat_id FROM agent_turns WHERE id = ?1",
                params![row_id],
                |r| r.get(0),
            )
            .optional()?,
        "agent_calls" => conn
            .query_row(
                "SELECT r.chat_id FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE c.id = ?1",
                params![row_id],
                |r| r.get(0),
            )
            .optional()?,
        "agent_turn_contexts" => conn
            .query_row(
                "SELECT t.chat_id FROM agent_turn_contexts ctx
                 JOIN agent_turns t ON t.id = ctx.turn_id
                 WHERE ctx.id = ?1",
                params![row_id],
                |r| r.get(0),
            )
            .optional()?,
        _ => None,
    };
    let Some(cid) = chat_id else {
        return Ok(false);
    };
    let flag: Option<i64> = conn
        .query_row(
            "SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = ?1",
            params![cid],
            |r| r.get(0),
        )
        .optional()?;
    Ok(flag.unwrap_or(0) != 0)
}

fn build_backfill_op_for_row(
    conn: &Connection,
    tbl: &str,
    policy: SyncTablePolicy,
    row_id: &str,
    device_id: &str,
    skip_existing: Option<&RelayPresenceSet>,
) -> StorageResult<Option<SyncOp>> {
    match policy {
        SyncTablePolicy::LocalOnly => Ok(None),
        SyncTablePolicy::AppendOnly { pk, columns } => {
            if let Some(present) = skip_existing
                && present
                    .append_rows
                    .contains(&(tbl.to_string(), row_id.to_string()))
            {
                return Ok(None);
            }
            let select_cols: Vec<String> = columns
                .iter()
                .map(|c| format!("\"{}\"", escape_ident(c)))
                .collect();
            let sql = format!(
                "SELECT {} FROM \"{}\" WHERE \"{}\" = ?1",
                select_cols.join(", "),
                escape_ident(tbl),
                escape_ident(pk)
            );
            let mut stmt = conn.prepare(&sql)?;
            let row_vals: Option<BTreeMap<String, Value>> = stmt
                .query_row(params![row_id], |r| {
                    let mut m = BTreeMap::new();
                    for (i, &col) in columns.iter().enumerate() {
                        m.insert(col.to_string(), sql_ref_to_json(r.get_ref_unwrap(i)));
                    }
                    Ok(m)
                })
                .optional()?;
            Ok(row_vals.map(|cols| SyncOp::InsertRow {
                tbl: tbl.to_string(),
                row_id: row_id.to_string(),
                cols,
            }))
        }
        SyncTablePolicy::LwwColumns { pk, columns, .. } => {
            let select_cols: Vec<String> = columns
                .iter()
                .map(|c| format!("\"{}\"", escape_ident(c)))
                .collect();
            let sql = format!(
                "SELECT {} FROM \"{}\" WHERE \"{}\" = ?1",
                select_cols.join(", "),
                escape_ident(tbl),
                escape_ident(pk)
            );
            let mut stmt = conn.prepare(&sql)?;
            let row_vals: Option<Vec<(&str, Value)>> = stmt
                .query_row(params![row_id], |r| {
                    let mut v = Vec::with_capacity(columns.len());
                    for (i, &col) in columns.iter().enumerate() {
                        v.push((col, sql_ref_to_json(r.get_ref_unwrap(i))));
                    }
                    Ok(v)
                })
                .optional()?;
            let Some(row_vals) = row_vals else {
                return Ok(None);
            };

            // Derive fallback timestamp for pre-sync rows without sync_col_hlc entries.
            let fallback_ms = row_vals
                .iter()
                .find_map(|(c, v)| {
                    if matches!(*c, "updated_ms" | "created_ms" | "started_ms" | "last_seen_ms") {
                        v.as_i64().filter(|&ms| ms > 0)
                    } else {
                        None
                    }
                })
                .unwrap_or(1);
            let fallback_hlc = hlc_pack(fallback_ms, 0).unwrap_or(1 << 16);

            let mut cells = Vec::new();
            for (col, raw_val) in row_vals {
                let stored: Option<(i64, String)> = conn
                    .query_row(
                        "SELECT hlc, writer_origin FROM sync_col_hlc
                         WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                        params![tbl, row_id, col],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let (hlc, writer_origin) = match stored {
                    Some((h, w)) => (h, w),
                    None => {
                        // Persist deterministic baseline provenance so future edits/tie-breaks match!
                        conn.execute(
                            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin)
                             VALUES (?1, ?2, ?3, ?4, ?5)
                             ON CONFLICT(tbl, row_id, col) DO NOTHING",
                            params![tbl, row_id, col, fallback_hlc, device_id],
                        )?;
                        (fallback_hlc, device_id.to_string())
                    }
                };

                if let Some(present) = skip_existing
                    && let Some((relay_hlc, relay_writer)) = present
                        .lww_cells
                        .get(&(tbl.to_string(), row_id.to_string(), col.to_string()))
                    && (*relay_hlc, relay_writer.as_str()) >= (hlc, writer_origin.as_str())
                {
                    continue;
                }

                let val = sanitize_wire_cell_value(tbl, col, raw_val);
                let explicit_writer = if writer_origin == device_id {
                    None
                } else {
                    Some(writer_origin)
                };
                cells.push(LwwCell {
                    col: col.to_string(),
                    val,
                    hlc,
                    writer_origin: explicit_writer,
                });
            }

            if cells.is_empty() {
                Ok(None)
            } else {
                Ok(Some(SyncOp::SetCols {
                    tbl: tbl.to_string(),
                    row_id: row_id.to_string(),
                    cells,
                }))
            }
        }
    }
}

// =============================================================================
// Device Rotation, Same-Account Re-Stamp, Download-Only Scope & Clock Rebase
// =============================================================================

/// Rotates this device's identity safely (§3.5):
/// - Appends `old_device_id` to `previous_device_ids_json`, updates `device_id` + `install_fp`,
///   resets `local_origin_seq = 0`.
/// - If an unfinished `Rotate & Rebase Clocks` (`pending_rebase_finalize == 1`) was in progress on
///   a cloned/migrated copy, aborts the unsealed rebase staging cleanly (clearing the unsealed
///   outbox/account binding while preserving all local domain data) so a clone can NEVER upload
///   restamped batches under a mismatched baseline SHA-256 commitment or race to seal the source
///   device's unsealed rebase DO!
/// - Otherwise, re-stamps every queued `sync_outbox` row for `account_id` with fresh `batch_id`,
///   new `origin = new_device_id`, fresh sequential `origin_seq`, preserving original per-cell
///   `(hlc, writer_origin)` inside `SetCols`, and updates matching `sync_local_receipts`!
pub fn rotate_device_identity_and_restamp_outbox(
    conn: &Connection,
    new_device_id: &str,
    new_install_fp: &str,
    now_ms: i64,
) -> StorageResult<(String, usize)> {
    if !is_valid_device_id(new_device_id) {
        return Err(StorageError::Message(format!(
            "invalid replacement device_id '{new_device_id}'"
        )));
    }
    let tx = begin_immediate_retry(conn)?;
    let self_row = load_sync_self(&tx)?;
    let old_device_id = self_row.device_id.clone();

    let mut prev_ids = self_row.previous_device_ids.clone();
    if !prev_ids.contains(&old_device_id) {
        prev_ids.push(old_device_id.clone());
    }
    let prev_json = serde_json::to_string(&prev_ids)?;

    if self_row.pending_rebase_finalize {
        // Clone / keystore-invalidation occurred while a rebase DO was STILL unsealed!
        // Never restamp and seal a mismatched commitment or race the source device's rebase.
        if !self_row.account_id.is_empty() {
            tx.execute(
                "DELETE FROM sync_outbox WHERE account_id = ?1",
                params![&self_row.account_id],
            )?;
        }
        tx.execute(
            "UPDATE sync_self SET
                device_id                = ?1,
                previous_device_ids_json = ?2,
                install_fp               = ?3,
                sync_epoch               = sync_epoch + 1,
                local_origin_seq         = 0,
                account_id               = '',
                relay_url                = '',
                keycheck_sha256          = NULL,
                received_server_seq      = 0,
                applied_server_seq       = 0,
                last_server_batch_id     = '',
                backfill_done            = 0,
                backfill_cursor          = '',
                restore_catchup_active   = 0,
                recovery_409_pending     = 0,
                pending_rebase_finalize  = 0,
                pending_rebase_count     = 0,
                pending_rebase_sha256    = NULL
             WHERE id = 1",
            params![new_device_id, &prev_json, new_install_fp],
        )?;
        tx.commit()?;
        return Ok((old_device_id, 0));
    }

    // Collect pending outbox rows for the active account.
    let pending: Vec<(i64, String, Vec<u8>)> = if self_row.account_id.is_empty() {
        Vec::new()
    } else {
        let mut stmt = tx.prepare(
            "SELECT seq, batch_id, payload_compressed
             FROM sync_outbox
             WHERE account_id = ?1
             ORDER BY seq ASC",
        )?;
        stmt.query_map(params![&self_row.account_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut next_origin_seq = 0i64;
    let mut restamped = 0usize;
    let mut group_remap: HashMap<String, String> = HashMap::new();

    for (seq, old_batch_id, compressed) in pending {
        let (mut batch, _) = decompress_batch_bounded(&compressed, MAX_BATCH_DECOMPRESSED_BYTES)?;
        let orig_transport_origin = batch.origin.clone();
        // Pin original per-cell provenance before changing transport origin!
        for op in &mut batch.ops {
            if let SyncOp::SetCols { cells, .. } = op {
                for cell in cells {
                    if cell.writer_origin.is_none() {
                        cell.writer_origin = Some(orig_transport_origin.clone());
                    }
                }
            }
        }
        next_origin_seq += 1;
        let new_batch_id = new_uuidv7();
        if let Some(old_gid) = batch.group_id.take() {
            let new_gid = group_remap
                .entry(old_gid)
                .or_insert_with(new_uuidv7)
                .clone();
            batch.group_id = Some(new_gid);
        }
        batch.batch_id = new_batch_id.clone();
        batch.origin = new_device_id.to_string();
        batch.origin_seq = next_origin_seq;

        let (new_comp, new_hash, _) = compress_batch(&batch)?;
        tx.execute(
            "UPDATE sync_outbox SET
                group_id           = ?1,
                batch_id           = ?2,
                origin             = ?3,
                origin_seq         = ?4,
                payload_compressed = ?5,
                canonical_sha256   = ?6
             WHERE seq = ?7",
            params![
                &batch.group_id,
                &new_batch_id,
                new_device_id,
                next_origin_seq,
                &new_comp,
                &new_hash[..],
                seq,
            ],
        )?;
        tx.execute(
            "DELETE FROM sync_local_receipts WHERE account_id = ?1 AND batch_id = ?2",
            params![&self_row.account_id, &old_batch_id],
        )?;
        tx.execute(
            "INSERT INTO sync_local_receipts (
                account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &self_row.account_id,
                &new_batch_id,
                new_device_id,
                next_origin_seq,
                &new_hash[..],
                now_ms,
            ],
        )?;
        restamped += 1;
    }

    tx.execute(
        "UPDATE sync_self SET
            device_id                = ?1,
            previous_device_ids_json = ?2,
            install_fp               = ?3,
            local_origin_seq         = ?4
         WHERE id = 1",
        params![new_device_id, &prev_json, new_install_fp, next_origin_seq],
    )?;

    tx.commit()?;
    Ok((old_device_id, restamped))
}

/// Resolves every `chat_id` referenced directly or indirectly by `ops` inside `tx`.
fn resolve_chat_ids_for_ops_on_tx(
    tx: &Transaction<'_>,
    ops: &[SyncOp],
) -> StorageResult<BTreeSet<String>> {
    let mut chat_ids = BTreeSet::new();
    for op in ops {
        match op {
            SyncOp::SetCols { tbl, row_id, cells } => match tbl.as_str() {
                "agent_chats" => {
                    chat_ids.insert(row_id.clone());
                }
                "agent_runs" => {
                    if let Some(cid) = cells
                        .iter()
                        .find(|c| c.col == "chat_id")
                        .and_then(|c| c.val.as_str())
                    {
                        chat_ids.insert(cid.to_string());
                    } else if table_exists_raw(tx, "agent_runs")?
                        && let Some(cid) = tx
                            .query_row(
                                "SELECT chat_id FROM agent_runs WHERE id = ?1",
                                params![row_id],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()?
                    {
                        chat_ids.insert(cid);
                    }
                }
                "agent_calls" => {
                    if table_exists_raw(tx, "agent_calls")?
                        && table_exists_raw(tx, "agent_runs")?
                        && let Some(cid) = tx
                            .query_row(
                                "SELECT r.chat_id FROM agent_calls c
                                 JOIN agent_runs r ON r.id = c.run_id
                                 WHERE c.id = ?1",
                                params![row_id],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()?
                    {
                        chat_ids.insert(cid);
                    }
                }
                _ => {}
            },
            SyncOp::InsertRow { tbl, cols, .. } => match tbl.as_str() {
                "agent_turns" => {
                    if let Some(cid) = cols.get("chat_id").and_then(Value::as_str) {
                        chat_ids.insert(cid.to_string());
                    }
                }
                "agent_turn_contexts" => {
                    if let Some(tid) = cols.get("turn_id").and_then(Value::as_str)
                        && table_exists_raw(tx, "agent_turns")?
                        && let Some(cid) = tx
                            .query_row(
                                "SELECT chat_id FROM agent_turns WHERE id = ?1",
                                params![tid],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()?
                    {
                        chat_ids.insert(cid);
                    }
                }
                _ => {}
            },
        }
    }
    Ok(chat_ids)
}

/// Marks exact per-cell LWW versions `(hlc, effective writer_origin)` in `sync_col_hlc` as
/// confirmed synced (`synced = 1`) for every `SetCols` cell present in an ACKed push batch or
/// verified relay echo — NEVER marking a newer HLC or a higher-writer equal-HLC local winner
/// synced from an older or lower-writer cell!
pub fn mark_batch_ops_synced_on_tx(
    tx: &Transaction<'_>,
    batch_origin: &str,
    ops: &[SyncOp],
) -> StorageResult<()> {
    for op in ops {
        if let SyncOp::SetCols { tbl, row_id, cells } = op {
            for cell in cells {
                let writer = cell.writer_origin.as_deref().unwrap_or(batch_origin);
                tx.execute(
                    "UPDATE sync_col_hlc
                     SET synced = 1
                     WHERE tbl = ?1 AND row_id = ?2 AND col = ?3
                       AND hlc = ?4 AND writer_origin = ?5",
                    params![tbl, row_id, &cell.col, cell.hlc, writer],
                )?;
            }
        }
    }
    Ok(())
}

/// Re-stamps queued `sync_outbox` rows for `account_id` onto `new_sync_epoch` on same-account
/// Disconnect -> re-Join (preserving `sync_local_receipts` so zero false rotations occur!).
///
/// Operates per COMPLETE atomic unit (single-part batch OR full multi-part `group_id` group):
/// - If NO op in an intact unit targets a `sync_excluded = 1` chat, all rows of the unit are
///   re-stamped in place onto `new_sync_epoch` (preserving existing batch/group IDs).
/// - If ANY op in a mixed batch or multi-part group targets an excluded chat (or if a group is
///   incomplete), ALL old rows of that unit are removed from `sync_outbox` and the remaining
///   allowed ops are atomically re-partitioned into fresh complete batch(es)/group(s) with fresh
///   `batch_id`/`group_id`/`origin_seq` and `sync_local_receipts` — NEVER dropping unrelated
///   shared-chat/pref edits and NEVER publishing a broken/incomplete multi-part group!
pub fn restamp_non_excluded_outbox_for_same_account_on_tx(
    tx: &Transaction<'_>,
    account_id: &str,
    new_sync_epoch: i64,
    now_ms: i64,
) -> StorageResult<usize> {
    let rows: Vec<(i64, Option<String>, Vec<u8>)> = {
        let mut stmt = tx.prepare(
            "SELECT seq, group_id, payload_compressed FROM sync_outbox
             WHERE account_id = ?1
             ORDER BY seq ASC",
        )?;
        stmt.query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        return Ok(0);
    }

    // Group rows into complete atomic units preserving original FIFO order.
    type OutboxUnitRow = (i64, Option<String>, Vec<u8>);
    let mut units: Vec<Vec<OutboxUnitRow>> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    for row in rows {
        if let Some(ref gid) = row.1
            && !gid.is_empty()
        {
            if let Some(&idx) = group_idx.get(gid) {
                units[idx].push(row);
            } else {
                let idx = units.len();
                group_idx.insert(gid.clone(), idx);
                units.push(vec![row]);
            }
        } else {
            units.push(vec![row]);
        }
    }

    let has_scope = table_exists_raw(tx, "agent_chat_sync_scope")?;
    let self_row = load_sync_self(tx)?;
    let device_id = self_row.device_id.clone();
    let mut local_origin_seq = self_row.local_origin_seq;
    let mut cur_hlc = self_row.last_hlc;
    let mut updated_self_seq = false;
    let mut restamped = 0usize;

    for unit in units {
        let mut decoded: Vec<(i64, SyncBatch)> = Vec::with_capacity(unit.len());
        let mut decode_ok = true;
        for (seq, _gid, comp) in &unit {
            match decompress_batch_bounded(comp, MAX_BATCH_DECOMPRESSED_BYTES) {
                Ok((batch, _)) => decoded.push((*seq, batch)),
                Err(_) => {
                    decode_ok = false;
                    break;
                }
            }
        }
        if !decode_ok {
            // Corrupt/unreadable local outbox unit: remove so it cannot wedge push.
            for (seq, _, _) in &unit {
                tx.execute("DELETE FROM sync_outbox WHERE seq = ?1", params![seq])?;
            }
            continue;
        }
        decoded.sort_by_key(|(_, b)| b.part_index);

        let expected_part_count = decoded[0].1.part_count as usize;
        let expected_group_id = decoded[0].1.group_id.clone();
        let unit_is_complete_intact = expected_part_count >= 1
            && decoded.len() == expected_part_count
            && decoded.iter().enumerate().all(|(idx, (_, b))| {
                b.part_count as usize == expected_part_count
                    && b.part_index as usize == idx
                    && b.group_id == expected_group_id
            });

        let mut allowed_ops: Vec<SyncOp> = Vec::new();
        let mut excluded_ops = 0usize;
        for (_, batch) in &decoded {
            for op in &batch.ops {
                let mut is_excluded = false;
                if has_scope {
                    let cids = resolve_chat_ids_for_ops_on_tx(tx, std::slice::from_ref(op))?;
                    for cid in cids {
                        let excl: i64 = tx
                            .query_row(
                                "SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = ?1",
                                params![&cid],
                                |r| r.get(0),
                            )
                            .optional()?
                            .unwrap_or(0);
                        if excl != 0 {
                            is_excluded = true;
                            break;
                        }
                    }
                }
                if is_excluded {
                    excluded_ops += 1;
                } else {
                    allowed_ops.push(op.clone());
                }
            }
        }

        if excluded_ops == 0 && unit_is_complete_intact {
            // Fast path: intact unit has zero excluded ops -> re-stamp every part onto new epoch!
            for (seq, _, _) in &unit {
                tx.execute(
                    "UPDATE sync_outbox SET sync_epoch = ?1 WHERE seq = ?2",
                    params![new_sync_epoch, seq],
                )?;
                restamped += 1;
            }
        } else {
            // Filtered or damaged unit: remove ALL old parts of the unit and atomically rebuild
            // remaining allowed ops into fresh complete single/multi-part batch(es) + receipts!
            for (seq, _, _) in &unit {
                tx.execute("DELETE FROM sync_outbox WHERE seq = ?1", params![seq])?;
            }
            if !allowed_ops.is_empty() {
                cur_hlc = next_hlc(cur_hlc, now_ms)?;
                let rebuilt = partition_ops_into_atomic_batches(
                    &allowed_ops,
                    &device_id,
                    local_origin_seq,
                    cur_hlc,
                )?;
                for part in rebuilt {
                    local_origin_seq = part.batch.origin_seq;
                    updated_self_seq = true;
                    tx.execute(
                        "INSERT INTO sync_outbox (
                            account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                            created_hlc, payload_compressed, canonical_sha256
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            account_id,
                            new_sync_epoch,
                            &part.batch.group_id,
                            &part.batch.batch_id,
                            &part.batch.origin,
                            part.batch.origin_seq,
                            part.batch.created_hlc,
                            &part.compressed,
                            &part.canonical_sha256[..],
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO sync_local_receipts (
                            account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT(account_id, batch_id) DO NOTHING",
                        params![
                            account_id,
                            &part.batch.batch_id,
                            &part.batch.origin,
                            part.batch.origin_seq,
                            &part.canonical_sha256[..],
                            now_ms,
                        ],
                    )?;
                    restamped += 1;
                }
            }
        }
    }

    if updated_self_seq {
        tx.execute(
            "UPDATE sync_self SET last_hlc = ?1, local_origin_seq = ?2 WHERE id = 1",
            params![cur_hlc, local_origin_seq],
        )?;
    }
    Ok(restamped)
}

/// Re-stamps queued `sync_outbox` rows for `account_id` onto `new_sync_epoch` on same-account
/// Disconnect -> re-Join (preserving `sync_local_receipts` so zero false rotations occur!).
pub fn restamp_outbox_for_same_account(
    conn: &Connection,
    account_id: &str,
    new_sync_epoch: i64,
) -> StorageResult<usize> {
    let tx = begin_immediate_retry(conn)?;
    let changed = tx.execute(
        "UPDATE sync_outbox SET sync_epoch = ?1 WHERE account_id = ?2",
        params![new_sync_epoch, account_id],
    )?;
    tx.commit()?;
    Ok(changed)
}

/// Atomically applies "Join & Download Only" scoping on a same-account reconnect: preserves
/// already-synced chats (authored by peers OR having any per-cell confirmed `synced = 1` entry
/// in `sync_col_hlc`) and `app_prefs`, marking ONLY chats created while offline/disconnected
/// (zero synced cells) as `sync_excluded = 1` and setting `backfill_done = 1`.
pub fn activate_download_only_scope_same_account_on_tx(
    tx: &Transaction<'_>,
    last_sync_ms: i64,
    this_device_id: &str,
) -> StorageResult<usize> {
    let mut excluded_count = 0usize;
    if table_exists_raw(tx, "agent_chats")? && table_exists_raw(tx, "agent_chat_sync_scope")? {
        excluded_count = tx.execute(
            "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded)
             SELECT c.id, 1 FROM agent_chats c
             WHERE NOT EXISTS (
                 SELECT 1 FROM sync_col_hlc h
                 WHERE h.tbl = 'agent_chats'
                   AND h.row_id = c.id
                   AND (h.writer_origin != ?2 OR h.synced = 1)
             )
             AND (
                 EXISTS (
                     SELECT 1 FROM sync_col_hlc h2
                     WHERE h2.tbl = 'agent_chats' AND h2.row_id = c.id
                 )
                 OR c.created_ms > ?1
             )
             ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 1",
            params![last_sync_ms, this_device_id],
        )?;
    }
    tx.execute(
        "UPDATE sync_self SET backfill_done = 1, backfill_cursor = '' WHERE id = 1",
        [],
    )?;
    Ok(excluded_count)
}

/// Atomically applies "Join & Download Only" scoping inside an existing `BEGIN IMMEDIATE`
/// transaction so account activation and chat exclusions commit together with zero race window (§5.6).
pub fn activate_download_only_scope_on_tx(tx: &Transaction<'_>) -> StorageResult<usize> {
    let mut excluded_count = 0usize;
    if table_exists_raw(tx, "agent_chats")? && table_exists_raw(tx, "agent_chat_sync_scope")? {
        excluded_count = tx.execute(
            "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded)
             SELECT id, 1 FROM agent_chats WHERE 1 = 1
             ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 1",
            [],
        )?;
    }
    tx.execute(
        "UPDATE sync_col_hlc SET hlc = 0 WHERE tbl = 'app_prefs'",
        [],
    )?;
    tx.execute(
        "UPDATE sync_self SET backfill_done = 1, backfill_cursor = '' WHERE id = 1",
        [],
    )?;
    Ok(excluded_count)
}

/// Atomically applies "Join & Download Only" scoping at activation (§5.6):
/// - Marks ALL pre-existing local `agent_chats` as `sync_excluded = 1` (zero race window!).
/// - Resets local `app_prefs` HLCs to `0` so remote preferences converge cleanly.
/// - Sets `backfill_done = 1`, `backfill_cursor = ''`.
pub fn activate_download_only_scope(conn: &Connection) -> StorageResult<usize> {
    let tx = begin_immediate_retry(conn)?;
    let excluded_count = activate_download_only_scope_on_tx(&tx)?;
    tx.commit()?;
    Ok(excluded_count)
}

/// Computes the deterministic SHA-256 baseline commitment stored inside the AEAD-authenticated
/// `keycheck` sentinel for `Rotate & Rebase Clocks` (§3.6).
pub fn compute_rebase_baseline_commitment(batches: &[(String, [u8; 32])]) -> [u8; 32] {
    let mut sorted = batches.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    hasher.update(b"superapp-rebase-v1\0");
    for (batch_id, sha) in &sorted {
        hasher.update(batch_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(sha);
    }
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Outcome of [`rebase_local_clocks_and_stage_account`], durably committed into `sync_self`
/// and `sync_outbox` inside one atomic SQLite transaction so baseline upload and `PUT /keycheck`
/// are 100% resumable across crashes or transient network failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedRebaseCommit {
    pub sync_epoch: i64,
    pub max_hlc: i64,
    pub baseline_count: i64,
    pub baseline_sha256: [u8; 32],
}

/// Atomically remaps ALL local HLCs inside an existing `BEGIN IMMEDIATE` transaction.
pub fn rebase_local_clocks_in_place_on_tx(tx: &Transaction<'_>, now_ms: i64) -> StorageResult<i64> {
    let self_row = load_sync_self(tx)?;
    let device_id = self_row.device_id.clone();

    let mut distinct: BTreeSet<i64> = BTreeSet::new();
    {
        let mut stmt = tx.prepare("SELECT DISTINCT hlc FROM sync_col_hlc WHERE hlc > 0")?;
        for h in stmt.query_map([], |r| r.get::<_, i64>(0))?.flatten() {
            distinct.insert(h);
        }
    }
    if table_exists_raw(tx, "agent_runs")? {
        for col in ["created_hlc", "cancel_requested_hlc"] {
            if column_exists_raw(tx, "agent_runs", col)? {
                let mut stmt = tx.prepare(&format!(
                    "SELECT DISTINCT \"{col}\" FROM agent_runs WHERE \"{col}\" > 0"
                ))?;
                for h in stmt.query_map([], |r| r.get::<_, i64>(0))?.flatten() {
                    distinct.insert(h);
                }
            }
        }
    }
    if table_exists_raw(tx, "agent_turns")? && column_exists_raw(tx, "agent_turns", "created_hlc")?
    {
        let mut stmt =
            tx.prepare("SELECT DISTINCT created_hlc FROM agent_turns WHERE created_hlc > 0")?;
        for h in stmt.query_map([], |r| r.get::<_, i64>(0))?.flatten() {
            distinct.insert(h);
        }
    }
    if table_exists_raw(tx, "agent_calls")?
        && column_exists_raw(tx, "agent_calls", "remote_decision_hlc")?
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT remote_decision_hlc FROM agent_calls WHERE remote_decision_hlc > 0",
        )?;
        for h in stmt.query_map([], |r| r.get::<_, i64>(0))?.flatten() {
            distinct.insert(h);
        }
    }
    if table_exists_raw(tx, "agent_chat_local_state")?
        && column_exists_raw(tx, "agent_chat_local_state", "thinking_invalid_up_to_hlc")?
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT thinking_invalid_up_to_hlc FROM agent_chat_local_state WHERE thinking_invalid_up_to_hlc > 0",
        )?;
        for h in stmt.query_map([], |r| r.get::<_, i64>(0))?.flatten() {
            distinct.insert(h);
        }
    }

    let mut cur_hlc = hlc_pack(now_ms.max(1), 0).ok_or_else(|| {
        StorageError::ClockExhausted("system clock exceeds MAX_VALID_HLC during rebase".into())
    })?;
    let mut map: HashMap<i64, i64> = HashMap::with_capacity(distinct.len());
    for old_hlc in distinct {
        map.insert(old_hlc, cur_hlc);
        cur_hlc = next_hlc(cur_hlc, now_ms)?;
    }

    // Rewrite sync_col_hlc in place.
    {
        let mut stmt = tx.prepare("SELECT tbl, row_id, col, hlc FROM sync_col_hlc")?;
        let rows: Vec<(String, String, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (tbl, row_id, col, old_h) in rows {
            let new_h = map.get(&old_h).copied().unwrap_or(0);
            tx.execute(
                "UPDATE sync_col_hlc SET hlc = ?1, writer_origin = ?2
                 WHERE tbl = ?3 AND row_id = ?4 AND col = ?5",
                params![new_h, &device_id, &tbl, &row_id, &col],
            )?;
        }
    }

    // Rewrite agent_runs HLC columns.
    if table_exists_raw(tx, "agent_runs")? && column_exists_raw(tx, "agent_runs", "created_hlc")?
    {
        let mut stmt =
            tx.prepare("SELECT id, created_hlc, cancel_requested_hlc FROM agent_runs")?;
        let rows: Vec<(String, i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (id, c_hlc, x_hlc) in rows {
            let nc = map.get(&c_hlc).copied().unwrap_or(0);
            let nx = map.get(&x_hlc).copied().unwrap_or(0);
            tx.execute(
                "UPDATE agent_runs SET created_hlc = ?1, cancel_requested_hlc = ?2 WHERE id = ?3",
                params![nc, nx, &id],
            )?;
        }
    }

    // Rewrite agent_turns.created_hlc.
    if table_exists_raw(tx, "agent_turns")? && column_exists_raw(tx, "agent_turns", "created_hlc")?
    {
        let mut stmt = tx.prepare("SELECT id, created_hlc FROM agent_turns")?;
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (id, c_hlc) in rows {
            let nc = map.get(&c_hlc).copied().unwrap_or(0);
            tx.execute(
                "UPDATE agent_turns SET created_hlc = ?1 WHERE id = ?2",
                params![nc, &id],
            )?;
        }
    }

    // Rewrite agent_calls.remote_decision_hlc.
    if table_exists_raw(tx, "agent_calls")?
        && column_exists_raw(tx, "agent_calls", "remote_decision_hlc")?
    {
        let mut stmt = tx.prepare("SELECT id, remote_decision_hlc FROM agent_calls")?;
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (id, r_hlc) in rows {
            let nr = map.get(&r_hlc).copied().unwrap_or(0);
            tx.execute(
                "UPDATE agent_calls SET remote_decision_hlc = ?1 WHERE id = ?2",
                params![nr, &id],
            )?;
        }
    }

    // Rewrite agent_chat_local_state.thinking_invalid_up_to_hlc.
    if table_exists_raw(tx, "agent_chat_local_state")?
        && column_exists_raw(tx, "agent_chat_local_state", "thinking_invalid_up_to_hlc")?
    {
        let mut stmt = tx.prepare(
            "SELECT chat_id, thinking_invalid_up_to_hlc FROM agent_chat_local_state WHERE thinking_invalid_up_to_hlc > 0",
        )?;
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (cid, wm) in rows {
            let nwm = map.get(&wm).copied().unwrap_or(0);
            tx.execute(
                "UPDATE agent_chat_local_state SET thinking_invalid_up_to_hlc = ?1 WHERE chat_id = ?2",
                params![nwm, &cid],
            )?;
        }
    }

    tx.execute(
        "UPDATE sync_self SET last_hlc = ?1 WHERE id = 1",
        params![cur_hlc],
    )?;
    Ok(cur_hlc)
}

/// Exceptional `Rotate & Rebase Clocks` initiator step (§3.6):
/// Atomically remaps ALL distinct non-zero local HLCs across `sync_col_hlc`, `agent_runs`,
/// `agent_turns`, `agent_calls`, and `agent_chat_local_state` onto fresh strictly monotonic
/// current-time HLCs seeded from `now_ms`, preserving 100% of relative sort order!
/// Returns the new max HLC.
pub fn rebase_local_clocks_in_place(conn: &Connection, now_ms: i64) -> StorageResult<i64> {
    let tx = begin_immediate_retry(conn)?;
    let cur_hlc = rebase_local_clocks_in_place_on_tx(&tx, now_ms)?;
    tx.commit()?;
    Ok(cur_hlc)
}

/// Failure-atomic, crash-resumable `Rotate & Rebase Clocks` local commit (§3.6):
/// Inside ONE single `BEGIN IMMEDIATE` transaction:
/// 1. Rebases all local HLCs onto fresh monotonic clocks.
/// 2. Switches `sync_self` to `new_account_id` / `sync_epoch + 1`.
/// 3. Enqueues ALL non-excluded replicated rows into `sync_outbox` + `sync_local_receipts`
///    for `(new_account_id, new_epoch)`.
/// 4. Computes exact `(baseline_count, baseline_sha256)` over those baseline outbox batches
///    and persists `pending_rebase_finalize = 1`, `pending_rebase_count`, `pending_rebase_sha256`.
///
/// If anything fails before commit, SQLite rolls back completely so the old account is untouched!
pub fn rebase_local_clocks_and_stage_account(
    conn: &Connection,
    registry: &AppRegistry,
    new_account_id: &str,
    now_ms: i64,
) -> StorageResult<StagedRebaseCommit> {
    let tx = begin_immediate_retry(conn)?;
    let mut cur_hlc = rebase_local_clocks_in_place_on_tx(&tx, now_ms)?;
    // Cells are being staged onto a brand-new account; mark unsynced until ACKed on the new DO!
    tx.execute("UPDATE sync_col_hlc SET synced = 0", [])?;
    let prev = load_sync_self(&tx)?;
    let next_epoch = prev.sync_epoch + 1;
    let device_id = prev.device_id.clone();
    let mut local_origin_seq = prev.local_origin_seq;

    tx.execute(
        "UPDATE sync_self SET
            sync_epoch              = ?1,
            log_gen                 = 1,
            received_server_seq     = 0,
            applied_server_seq      = 0,
            last_server_batch_id    = '',
            account_id              = ?2,
            last_account_id         = ?2,
            last_synced_hlc         = 0,
            keycheck_sha256         = NULL,
            backfill_done           = 1,
            backfill_cursor         = '',
            restore_catchup_active  = 0,
            recovery_409_pending    = 0,
            pending_rebase_finalize = 1,
            pending_rebase_count    = 0,
            pending_rebase_sha256   = NULL
         WHERE id = 1",
        params![next_epoch, new_account_id],
    )?;

    // Enqueue all non-excluded replicated rows in topological parent-before-child order.
    let tables = ordered_replicated_tables(registry);
    let mut chunk_ops: Vec<SyncOp> = Vec::new();
    let mut chunk_approx_bytes = 0usize;
    let mut baseline_hashes: Vec<(String, [u8; 32])> = Vec::new();

    let flush_chunk = |tx: &Transaction<'_>,
                       ops: &mut Vec<SyncOp>,
                       cur_hlc: &mut i64,
                       local_origin_seq: &mut i64,
                       baseline_hashes: &mut Vec<(String, [u8; 32])>|
     -> StorageResult<()> {
        if ops.is_empty() {
            return Ok(());
        }
        *cur_hlc = next_hlc(*cur_hlc, now_ms)?;
        let parts =
            partition_ops_into_atomic_batches(ops, &device_id, *local_origin_seq, *cur_hlc)?;
        for part in parts {
            *local_origin_seq = part.batch.origin_seq;
            tx.execute(
                "INSERT INTO sync_outbox (
                    account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                    created_hlc, payload_compressed, canonical_sha256
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    new_account_id,
                    next_epoch,
                    &part.batch.group_id,
                    &part.batch.batch_id,
                    &part.batch.origin,
                    part.batch.origin_seq,
                    part.batch.created_hlc,
                    &part.compressed,
                    &part.canonical_sha256[..],
                ],
            )?;
            tx.execute(
                "INSERT INTO sync_local_receipts (
                    account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(account_id, batch_id) DO NOTHING",
                params![
                    new_account_id,
                    &part.batch.batch_id,
                    &part.batch.origin,
                    part.batch.origin_seq,
                    &part.canonical_sha256[..],
                    now_ms,
                ],
            )?;
            baseline_hashes.push((part.batch.batch_id, part.canonical_sha256));
        }
        ops.clear();
        Ok(())
    };

    for &tbl_name in &tables {
        if !table_exists_raw(&tx, tbl_name)? {
            continue;
        }
        let Some(doc) = registry.table(tbl_name) else {
            continue;
        };
        let pk = match doc.sync {
            SyncTablePolicy::AppendOnly { pk, .. } | SyncTablePolicy::LwwColumns { pk, .. } => pk,
            SyncTablePolicy::LocalOnly => continue,
        };
        let mut after_pk = String::new();
        loop {
            let pks = load_backfill_pks(&tx, tbl_name, pk, &after_pk, 256)?;
            if pks.is_empty() {
                break;
            }
            for row_id in pks {
                after_pk = row_id.clone();
                if is_row_sync_excluded(&tx, tbl_name, &row_id)? {
                    continue;
                }
                if let Some(op) =
                    build_backfill_op_for_row(&tx, doc.name, doc.sync, &row_id, &device_id, None)?
                {
                    enforce_single_op_bounds(&op)?;
                    let op_size = serde_json::to_vec(&op)?.len();
                    if !chunk_ops.is_empty()
                        && (chunk_ops.len() >= MAX_BACKFILL_OPS_PER_CHUNK
                            || chunk_approx_bytes + op_size > MAX_SINGLE_BATCH_COMPRESSED_BYTES)
                    {
                        flush_chunk(
                            &tx,
                            &mut chunk_ops,
                            &mut cur_hlc,
                            &mut local_origin_seq,
                            &mut baseline_hashes,
                        )?;
                        chunk_approx_bytes = 0;
                    }
                    chunk_ops.push(op);
                    chunk_approx_bytes += op_size;
                }
            }
        }
    }
    flush_chunk(
        &tx,
        &mut chunk_ops,
        &mut cur_hlc,
        &mut local_origin_seq,
        &mut baseline_hashes,
    )?;

    let baseline_count = baseline_hashes.len() as i64;
    let baseline_sha256 = compute_rebase_baseline_commitment(&baseline_hashes);

    tx.execute(
        "UPDATE sync_self SET
            last_hlc                = ?1,
            local_origin_seq        = ?2,
            pending_rebase_finalize = 1,
            pending_rebase_count    = ?3,
            pending_rebase_sha256   = ?4
         WHERE id = 1",
        params![cur_hlc, local_origin_seq, baseline_count, &baseline_sha256[..]],
    )?;

    tx.commit()?;
    Ok(StagedRebaseCommit {
        sync_epoch: next_epoch,
        max_hlc: cur_hlc,
        baseline_count,
        baseline_sha256,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RebaseBufferPayload {
    adopted_hlc: i64,
    ops: Vec<SyncOp>,
}

/// Returning-peer authenticated rebase baseline adoption inside an existing `BEGIN IMMEDIATE`
/// transaction (§3.6 step 2) so account switching, full local-vs-baseline diff buffering, clock
/// reset, and baseline adoption are strictly atomic!
///
/// - Captures ALL non-excluded local unsynced edits/chats/turns (including disconnected edits,
///   offline `AppendOnly` turns/contexts, and already-pushed rows missed by the rotator) by diffing
///   the local DB against `verified_batches[..baseline_count]`, while NEVER deleting or mixing
///   `sync_outbox` rows belonging to unrelated accounts!
/// - Applies `verified_batches[..baseline_count]` with `rebase_apply_mode = true` (adopting the
///   cryptographically committed rebased baseline).
/// - Applies any post-baseline tail `verified_batches[baseline_count..]` with
///   `rebase_apply_mode = false` (standard `(hlc, origin)` LWW convergence!).
#[allow(clippy::too_many_arguments)]
pub fn adopt_verified_rebase_baseline_on_tx(
    tx: &Transaction<'_>,
    registry: &AppRegistry,
    previous_account_id: &str,
    target_account_id: &str,
    target_sync_epoch: i64,
    verified_batches: &[(i64, SyncBatch, [u8; 32])],
    baseline_count: usize,
    now_ms: i64,
    download_only: bool,
) -> StorageResult<ApplyReport> {
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    let self_row = load_sync_self(tx)?;
    let this_device_id = self_row.device_id.clone();

    // 1. Index the committed baseline prefix (`..baseline_count`) AND compute the deterministic
    //    `baseline_max_hlc` strictly from the committed baseline batches (identical on ALL peers
    //    regardless of joiner wall-clock time `now_ms`!) BEFORE overwriting shared rows!
    let prefix_len = baseline_count.min(verified_batches.len());
    let mut baseline_append_rows: HashSet<(String, String)> = HashSet::new();
    let mut baseline_lww_rows: HashSet<(String, String)> = HashSet::new();
    let mut baseline_lww_cells: HashMap<(String, String, String), Value> = HashMap::new();
    let mut baseline_max_hlc = 1i64;

    for (_, batch, _) in &verified_batches[..prefix_len] {
        if batch.created_hlc > baseline_max_hlc && is_valid_remote_hlc(batch.created_hlc) {
            baseline_max_hlc = batch.created_hlc;
        }
        for op in &batch.ops {
            match op {
                SyncOp::InsertRow { tbl, row_id, cols } => {
                    baseline_append_rows.insert((tbl.clone(), row_id.clone()));
                    if let Some(h) = cols.get("created_hlc").and_then(Value::as_i64)
                        && h > baseline_max_hlc
                        && is_valid_remote_hlc(h)
                    {
                        baseline_max_hlc = h;
                    }
                }
                SyncOp::SetCols { tbl, row_id, cells } => {
                    baseline_lww_rows.insert((tbl.clone(), row_id.clone()));
                    for c in cells {
                        if c.hlc > baseline_max_hlc && is_valid_remote_hlc(c.hlc) {
                            baseline_max_hlc = c.hlc;
                        }
                        baseline_lww_cells.insert(
                            (tbl.clone(), row_id.clone(), c.col.clone()),
                            sanitize_wire_cell_value(tbl, &c.col, c.val.clone()),
                        );
                    }
                }
            }
        }
    }

    // Track post-baseline tail row IDs so Step 4's pre-rebase HLC clamp NEVER touches tail rows!
    let mut tail_turn_ids: HashSet<String> = HashSet::new();
    let mut tail_run_ids: HashSet<String> = HashSet::new();
    let mut tail_call_ids: HashSet<String> = HashSet::new();
    for (_, batch, _) in &verified_batches[prefix_len..] {
        for op in &batch.ops {
            match op {
                SyncOp::InsertRow { tbl, row_id, .. } if tbl == "agent_turns" => {
                    tail_turn_ids.insert(row_id.clone());
                }
                SyncOp::SetCols { tbl, row_id, .. } if tbl == "agent_runs" => {
                    tail_run_ids.insert(row_id.clone());
                }
                SyncOp::SetCols { tbl, row_id, .. } if tbl == "agent_calls" => {
                    tail_call_ids.insert(row_id.clone());
                }
                _ => {}
            }
        }
    }

    // Apply Download-Only privacy scoping for rebase joins: mark ONLY pre-existing local chats
    // ABSENT from the committed baseline as `sync_excluded = 1` (so private chats are NEVER
    // buffered or uploaded!), while keeping already-shared chats IN the baseline un-excluded
    // during the diff so offline edits/turns in shared chats ARE preserved in the recovery buffer!
    if download_only {
        if table_exists_raw(tx, "agent_chats")? && table_exists_raw(tx, "agent_chat_sync_scope")? {
            let local_chats: Vec<String> = {
                let mut stmt = tx.prepare("SELECT id FROM agent_chats")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for cid in local_chats {
                if !baseline_lww_rows.contains(&("agent_chats".to_string(), cid.clone())) {
                    tx.execute(
                        "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 1)
                         ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 1",
                        params![&cid],
                    )?;
                }
            }
        }
        tx.execute(
            "UPDATE sync_col_hlc SET hlc = 0 WHERE tbl = 'app_prefs'",
            [],
        )?;
    }

    // Also inspect ONLY `previous_account_id`'s outbox (strict account isolation: NEVER touch
    // unrelated accounts' outbox rows!) so any cell explicitly queued there is marked local-dirty.
    let mut prev_outbox_cells: HashSet<(String, String, String)> = HashSet::new();
    if !previous_account_id.is_empty() && previous_account_id != target_account_id {
        let mut stmt = tx.prepare(
            "SELECT payload_compressed FROM sync_outbox
             WHERE account_id = ?1
             ORDER BY seq ASC",
        )?;
        let blobs: Vec<Vec<u8>> = stmt
            .query_map(params![previous_account_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for comp in blobs {
            if let Ok((batch, _)) = decompress_batch_bounded(&comp, MAX_BATCH_DECOMPRESSED_BYTES) {
                for op in batch.ops {
                    if let SyncOp::SetCols { tbl, row_id, cells } = op {
                        for c in cells {
                            prev_outbox_cells.insert((tbl.clone(), row_id.clone(), c.col));
                        }
                    }
                }
            }
        }
        tx.execute(
            "DELETE FROM sync_outbox WHERE account_id = ?1",
            params![previous_account_id],
        )?;
    }

    // Diff all non-excluded local replicated rows (excluding `sync_devices`, which is always
    // re-announced cleanly) against the committed baseline prefix in parent-before-child order!
    let mut buffered_ops: Vec<SyncOp> = Vec::new();
    for tbl_name in ordered_replicated_tables(registry) {
        if tbl_name == "sync_devices" || !table_exists_raw(tx, tbl_name)? {
            continue;
        }
        let Some(doc) = registry.table(tbl_name) else {
            continue;
        };
        let pk = match doc.sync {
            SyncTablePolicy::AppendOnly { pk, .. } | SyncTablePolicy::LwwColumns { pk, .. } => pk,
            SyncTablePolicy::LocalOnly => continue,
        };
        let mut after_pk = String::new();
        loop {
            let pks = load_backfill_pks(tx, tbl_name, pk, &after_pk, 256)?;
            if pks.is_empty() {
                break;
            }
            for row_id in pks {
                after_pk = row_id.clone();
                // Respect Download-Only `sync_excluded = 1` privacy scope: excluded local chats
                // stay strictly local and are NEVER buffered for upload!
                if is_row_sync_excluded(tx, tbl_name, &row_id)? {
                    continue;
                }
                match doc.sync {
                    SyncTablePolicy::LocalOnly => {}
                    SyncTablePolicy::AppendOnly { pk: _, columns } => {
                        if baseline_append_rows.contains(&(tbl_name.to_string(), row_id.clone())) {
                            continue;
                        }
                        if let Some(op) = build_backfill_op_for_row(
                            tx,
                            doc.name,
                            SyncTablePolicy::AppendOnly { pk, columns },
                            &row_id,
                            &this_device_id,
                            None,
                        )? {
                            buffered_ops.push(op);
                        }
                    }
                    SyncTablePolicy::LwwColumns {
                        pk: _,
                        columns,
                        required_for_insert,
                        soft_delete_col,
                    } => {
                        let row_in_baseline =
                            baseline_lww_rows.contains(&(tbl_name.to_string(), row_id.clone()));
                        let Some(SyncOp::SetCols { cells, .. }) = build_backfill_op_for_row(
                            tx,
                            doc.name,
                            SyncTablePolicy::LwwColumns {
                                pk,
                                columns,
                                required_for_insert,
                                soft_delete_col,
                            },
                            &row_id,
                            &this_device_id,
                            None,
                        )?
                        else {
                            continue;
                        };

                        if !row_in_baseline {
                            // In Download-Only mode, never buffer local `app_prefs` rows absent
                            // from baseline either (remote prefs should converge cleanly).
                            if download_only && tbl_name == "app_prefs" {
                                continue;
                            }
                            // Full local-only row absent from baseline (e.g. offline/disconnected
                            // chat, run, call, pref, or already-pushed row missed by rotator).
                            buffered_ops.push(SyncOp::SetCols {
                                tbl: tbl_name.to_string(),
                                row_id: row_id.clone(),
                                cells,
                            });
                        } else {
                            // Shared row present in baseline: capture ONLY genuinely unsynced
                            // local non-HLC cells using exact per-cell acknowledgement state
                            // (`sync_col_hlc.synced == 0` OR queued in previous account's outbox),
                            // NEVER relying on a global ACK watermark (so an unrelated ACK like
                            // `sync_devices` can never mask a disconnected edit, while already-
                            // ACKed cells superseded by a peer are never over-captured!).
                            let mut diff_cells = Vec::new();
                            let mut has_non_timestamp_diff = false;
                            for cell in cells {
                                if matches!(
                                    cell.col.as_str(),
                                    "created_hlc" | "cancel_requested_hlc" | "remote_decision_hlc"
                                ) {
                                    continue;
                                }
                                let key = (
                                    tbl_name.to_string(),
                                    row_id.clone(),
                                    cell.col.clone(),
                                );
                                let base_val = baseline_lww_cells.get(&key);
                                if base_val == Some(&cell.val) {
                                    continue;
                                }
                                let cell_synced: bool = tx
                                    .query_row(
                                        "SELECT synced FROM sync_col_hlc
                                         WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                                        params![tbl_name, &row_id, &cell.col],
                                        |r| r.get::<_, i64>(0),
                                    )
                                    .optional()?
                                    .unwrap_or(0)
                                    != 0;
                                let authored_locally_unsynced = prev_outbox_cells.contains(&key)
                                    || (cell
                                        .writer_origin
                                        .as_deref()
                                        .is_none_or(|w| w == this_device_id)
                                        && !cell_synced);
                                if authored_locally_unsynced {
                                    if cell.col != "updated_ms" {
                                        has_non_timestamp_diff = true;
                                    }
                                    diff_cells.push(cell);
                                }
                            }
                            if has_non_timestamp_diff && !diff_cells.is_empty() {
                                buffered_ops.push(SyncOp::SetCols {
                                    tbl: tbl_name.to_string(),
                                    row_id: row_id.clone(),
                                    cells: diff_cells,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Clear local cell clocks, pending cells, and any prior receipts for `target_account_id`
    //    so the verified rebased baseline wins cleanly AND any subsequent own post-baseline tail
    //    batches are re-applied if this device ever bounced through another account!
    tx.execute("DELETE FROM sync_col_hlc", [])?;
    tx.execute(
        "DELETE FROM sync_pending_cells WHERE account_id = ?1",
        params![target_account_id],
    )?;
    tx.execute(
        "DELETE FROM sync_local_receipts WHERE account_id = ?1",
        params![target_account_id],
    )?;

    // 3. Apply committed baseline prefix with `rebase_apply_mode = true`, and any post-baseline
    //    tail with `rebase_apply_mode = false` so concurrent edits merge by `(hlc, origin)` LWW!
    let mut report = ApplyReport::default();
    let mut max_hlc = hlc_pack(now_ms.max(1), 0)
        .unwrap_or(1 << 16)
        .max(baseline_max_hlc);
    let adopted_baseline_hlc = baseline_max_hlc;
    let mut max_seq = 0i64;
    let mut last_batch_id = String::new();

    for (idx, (seq, batch, _hash)) in verified_batches.iter().enumerate() {
        let is_baseline_prefix = idx < baseline_count;
        if is_baseline_prefix {
            if batch.created_hlc > max_hlc && is_valid_remote_hlc(batch.created_hlc) {
                max_hlc = batch.created_hlc;
            }
        } else {
            let (obs, skew) = observe_remote_hlc_clamped(max_hlc, batch.created_hlc, now_ms);
            max_hlc = obs;
            if let Some(s) = skew {
                report.skew_notice_ms = Some(
                    report
                        .skew_notice_ms
                        .map_or(s, |prev| if s.abs() > prev.abs() { s } else { prev }),
                );
            }
        }
        for op in &batch.ops {
            apply_single_op_in_tx(
                tx,
                registry,
                target_account_id,
                target_sync_epoch,
                *seq,
                &batch.batch_id,
                &batch.origin,
                &this_device_id,
                op,
                now_ms,
                is_baseline_prefix,
                &mut max_hlc,
                &mut report,
            )?;
        }
        if *seq >= max_seq {
            max_seq = *seq;
            last_batch_id = batch.batch_id.clone();
        }
    }

    // 4. Clamp ONLY residual pre-rebase non-baseline/non-tail local row HLCs down to the
    //    deterministic `adopted_baseline_hlc` (`baseline_max_hlc`) so:
    //    - Pre-rebase `MAX_VALID_HLC` can NEVER linger anywhere in SQLite, AND
    //    - Any peer's post-rebase import (`h > baseline_max_hlc`) ALWAYS strictly beats clamped
    //      local rows via `MAX(created_hlc)` even on peers joining hours later!
    if table_exists_raw(tx, "agent_turns")? && column_exists_raw(tx, "agent_turns", "created_hlc")?
    {
        let over: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id FROM agent_turns WHERE created_hlc > ?1")?;
            stmt.query_map(params![adopted_baseline_hlc], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for id in over {
            if !tail_turn_ids.contains(&id) {
                tx.execute(
                    "UPDATE agent_turns SET created_hlc = ?1 WHERE id = ?2",
                    params![adopted_baseline_hlc, &id],
                )?;
            }
        }
    }
    if table_exists_raw(tx, "agent_runs")? && column_exists_raw(tx, "agent_runs", "created_hlc")? {
        let over: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id FROM agent_runs WHERE created_hlc > ?1")?;
            stmt.query_map(params![adopted_baseline_hlc], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for id in over {
            if !tail_run_ids.contains(&id) {
                tx.execute(
                    "UPDATE agent_runs SET created_hlc = ?1 WHERE id = ?2",
                    params![adopted_baseline_hlc, &id],
                )?;
            }
        }
        if column_exists_raw(tx, "agent_runs", "cancel_requested_hlc")? {
            let over_c: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM agent_runs WHERE cancel_requested_hlc > ?1",
                )?;
                stmt.query_map(params![adopted_baseline_hlc], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for id in over_c {
                if !tail_run_ids.contains(&id) {
                    tx.execute(
                        "UPDATE agent_runs SET cancel_requested_hlc = ?1 WHERE id = ?2",
                        params![adopted_baseline_hlc, &id],
                    )?;
                }
            }
        }
    }
    if table_exists_raw(tx, "agent_calls")?
        && column_exists_raw(tx, "agent_calls", "remote_decision_hlc")?
    {
        let over: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM agent_calls WHERE remote_decision_hlc > ?1",
            )?;
            stmt.query_map(params![adopted_baseline_hlc], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for id in over {
            if !tail_call_ids.contains(&id) {
                tx.execute(
                    "UPDATE agent_calls SET remote_decision_hlc = ?1 WHERE id = ?2",
                    params![adopted_baseline_hlc, &id],
                )?;
            }
        }
    }

    // 5. Recompute every chat's local thinking watermark from verified rebased turn HLCs so
    //    pre-rebase MAX_VALID_HLC can never linger in `agent_chat_local_state`!
    if table_exists_raw(tx, "agent_chat_local_state")?
        && table_exists_raw(tx, "agent_turns")?
        && column_exists_raw(tx, "agent_turns", "created_hlc")?
    {
        tx.execute(
            "UPDATE agent_chat_local_state
             SET thinking_invalid_up_to_hlc = COALESCE(
                 (SELECT MAX(t.created_hlc) FROM agent_turns t WHERE t.chat_id = agent_chat_local_state.chat_id),
                 0
             )
             WHERE thinking_invalid_up_to_hlc > 0",
            [],
        )?;
    }

    // 6. Durably store buffered pre-rebase local differences together with deterministic
    //    `adopted_baseline_hlc` so post-join edits (`hlc > adopted_baseline_hlc`) are never
    //    overwritten on later import!
    if !buffered_ops.is_empty() {
        for chunk in buffered_ops.chunks(MAX_BACKFILL_OPS_PER_CHUNK) {
            let entry = RebaseBufferPayload {
                adopted_hlc: adopted_baseline_hlc,
                ops: chunk.to_vec(),
            };
            let json = serde_json::to_string(&entry)?;
            tx.execute(
                "INSERT INTO sync_rebase_buffer (target_account_id, payload_json, created_ms)
                 VALUES (?1, ?2, ?3)",
                params![target_account_id, &json, now_ms],
            )?;
        }
    }

    // 7. Reset `sync_self.last_hlc` to the max verified baseline HLC (not the old poisoned MAX!),
    //    update `last_account_id` / `last_synced_hlc`, and mark `target_account_id` as adopted!
    tx.execute(
        "UPDATE sync_self SET
            last_hlc                = ?1,
            last_synced_hlc         = ?1,
            last_account_id         = ?5,
            received_server_seq     = ?2,
            applied_server_seq      = ?2,
            last_server_batch_id    = ?3,
            last_sync_ms            = ?4,
            backfill_done           = 1,
            backfill_cursor         = '',
            restore_catchup_active  = 0,
            recovery_409_pending    = 0,
            pending_rebase_finalize = 0,
            pending_rebase_count    = 0,
            pending_rebase_sha256   = NULL
         WHERE id = 1",
        params![max_hlc, max_seq, &last_batch_id, now_ms, target_account_id],
    )?;
    record_adopted_rebase_account_on_tx(tx, target_account_id)?;

    Ok(report)
}

/// Standalone transaction wrapper around [`adopt_verified_rebase_baseline_on_tx`].
#[allow(clippy::too_many_arguments)]
pub fn adopt_verified_rebase_baseline(
    conn: &Connection,
    registry: &AppRegistry,
    previous_account_id: &str,
    target_account_id: &str,
    target_sync_epoch: i64,
    verified_batches: &[(i64, SyncBatch, [u8; 32])],
    baseline_count: usize,
    now_ms: i64,
    download_only: bool,
) -> StorageResult<ApplyReport> {
    let tx = begin_immediate_retry(conn)?;
    let report = adopt_verified_rebase_baseline_on_tx(
        &tx,
        registry,
        previous_account_id,
        target_account_id,
        target_sync_epoch,
        verified_batches,
        baseline_count,
        now_ms,
        download_only,
    )?;
    tx.commit()?;
    Ok(report)
}

/// Returns the number of buffered pre-rebase local edit batches waiting for user decision (§3.6(c)).
pub fn count_rebase_buffer(conn: &Connection, account_id: &str) -> StorageResult<usize> {
    if account_id.is_empty() || !table_exists(conn, "sync_rebase_buffer")? {
        return Ok(0);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_rebase_buffer WHERE target_account_id = ?1",
        params![account_id],
        |r| r.get(0),
    )?;
    Ok(count.max(0) as usize)
}

/// Discards all buffered pre-rebase local edits for `account_id` (§3.6(c)).
pub fn discard_rebase_buffer(conn: &Connection, account_id: &str) -> StorageResult<usize> {
    let tx = begin_immediate_retry(conn)?;
    let deleted = if account_id.is_empty() {
        tx.execute("DELETE FROM sync_rebase_buffer", [])?
    } else {
        tx.execute(
            "DELETE FROM sync_rebase_buffer WHERE target_account_id = ?1",
            params![account_id],
        )?
    };
    tx.commit()?;
    Ok(deleted)
}

/// Re-imports user-approved pre-rebase local edits from `sync_rebase_buffer` under freshly
/// minted post-rebase monotonic HLCs (NEVER uploading pre-rebase `MAX_VALID_HLC` clocks!),
/// re-clocking & emitting both already-local `AppendOnly` rows and LWW cells (while never
/// overwriting LWW cells already edited after `adopted_hlc`!) into `sync_outbox` atomically (§3.6(c)).
pub fn import_rebase_buffer_with_fresh_clocks(
    conn: &Connection,
    registry: &AppRegistry,
    now_ms: i64,
) -> StorageResult<(usize, ApplyReport)> {
    let tx = begin_immediate_retry(conn)?;
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    let self_row = load_sync_self(&tx)?;
    if self_row.account_id.is_empty() {
        return Err(StorageError::Message(
            "Cannot import rebase buffer while sync is not configured".into(),
        ));
    }
    let account_id = self_row.account_id.clone();
    let sync_epoch = self_row.sync_epoch;
    let device_id = self_row.device_id.clone();
    let mut cur_hlc = self_row.last_hlc;
    let mut local_origin_seq = self_row.local_origin_seq;

    let buffered: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, payload_json
             FROM sync_rebase_buffer
             WHERE target_account_id = ?1
             ORDER BY id ASC",
        )?;
        stmt.query_map(params![&account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
    };

    if buffered.is_empty() {
        tx.commit()?;
        return Ok((0, ApplyReport::default()));
    }

    let mut report = ApplyReport::default();
    let mut emitted_ops: Vec<SyncOp> = Vec::new();
    let mut imported_batches = 0usize;

    for (_buf_id, payload_json) in &buffered {
        let (adopted_hlc, ops): (i64, Vec<SyncOp>) =
            if let Ok(entry) = serde_json::from_str::<RebaseBufferPayload>(payload_json) {
                (entry.adopted_hlc, entry.ops)
            } else {
                (0, serde_json::from_str(payload_json)?)
            };

        for op in ops {
            match op {
                SyncOp::InsertRow {
                    tbl,
                    row_id,
                    mut cols,
                } => {
                    let Some(doc) = registry.table(&tbl) else {
                        continue;
                    };
                    let SyncTablePolicy::AppendOnly { pk, .. } = doc.sync else {
                        continue;
                    };
                    if !table_exists_raw(&tx, &tbl)? {
                        continue;
                    }
                    // Buffered `AppendOnly` rows were already filtered against the baseline prefix
                    // during adoption. Check if the row still exists locally AND whether a peer
                    // already imported it into the rebased generation (`existing_hlc > adopted_hlc`)!
                    let already_exists_locally: bool = tx
                        .query_row(
                            &format!(
                                "SELECT 1 FROM \"{}\" WHERE \"{}\" = ?1",
                                escape_ident(&tbl),
                                escape_ident(pk)
                            ),
                            params![&row_id],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();

                    if already_exists_locally
                        && adopted_hlc > 0
                        && tbl == "agent_turns"
                        && column_exists_raw(&tx, &tbl, "created_hlc")?
                    {
                        let existing_created_hlc: i64 = tx
                            .query_row(
                                "SELECT created_hlc FROM agent_turns WHERE id = ?1",
                                params![&row_id],
                                |r| r.get(0),
                            )
                            .optional()?
                            .unwrap_or(0);
                        // If a peer ALREADY imported this turn into the rebased generation
                        // (`existing_created_hlc > adopted_hlc`), keep their converged clock!
                        if existing_created_hlc > adopted_hlc {
                            continue;
                        }
                    }

                    // Mint fresh post-rebase monotonic HLC strictly above `adopted_hlc` and the
                    // chat's existing turns so peer `MAX(created_hlc)` reconciliation converges!
                    let mut minted_hlc: Option<i64> = None;
                    if let Some(v) = cols.get("created_hlc").and_then(Value::as_i64)
                        && v > 0
                    {
                        cur_hlc = next_hlc(cur_hlc, now_ms)?;
                        let fresh_h = if tbl == "agent_turns"
                            && let Some(cid) = cols.get("chat_id").and_then(Value::as_str)
                        {
                            let max_turn_hlc: i64 = tx
                                .query_row(
                                    "SELECT COALESCE(MAX(created_hlc), 0) FROM agent_turns WHERE chat_id = ?1",
                                    params![cid],
                                    |r| r.get(0),
                                )
                                .unwrap_or(0);
                            let h = causal_next_hlc(cur_hlc, &[max_turn_hlc, adopted_hlc])?;
                            cur_hlc = cur_hlc.max(h);
                            h
                        } else {
                            let h = causal_next_hlc(cur_hlc, &[adopted_hlc])?;
                            cur_hlc = cur_hlc.max(h);
                            h
                        };
                        cols.insert("created_hlc".into(), Value::from(fresh_h));
                        minted_hlc = Some(fresh_h);
                    }

                    let fresh_op = SyncOp::InsertRow {
                        tbl: tbl.clone(),
                        row_id: row_id.clone(),
                        cols: cols.clone(),
                    };
                    if already_exists_locally {
                        if let Some(fresh_h) = minted_hlc
                            && column_exists_raw(&tx, &tbl, "created_hlc")?
                        {
                            tx.execute(
                                &format!(
                                    "UPDATE \"{}\" SET created_hlc = ?1 WHERE \"{}\" = ?2",
                                    escape_ident(&tbl),
                                    escape_ident(pk)
                                ),
                                params![fresh_h, &row_id],
                            )?;
                        }
                        report.touched_tables.insert(tbl.clone());
                        if let Some(cid) = cols.get("chat_id").and_then(Value::as_str) {
                            report.touched_chat_ids.insert(cid.to_string());
                        }
                    } else {
                        apply_single_op_in_tx(
                            &tx,
                            registry,
                            &account_id,
                            sync_epoch,
                            0,
                            "rebase-import",
                            &device_id,
                            &device_id,
                            &fresh_op,
                            now_ms,
                            false,
                            &mut cur_hlc,
                            &mut report,
                        )?;
                    }
                    enforce_single_op_bounds(&fresh_op)?;
                    emitted_ops.push(fresh_op);
                }
                SyncOp::SetCols { tbl, row_id, cells } => {
                    let Some(doc) = registry.table(&tbl) else {
                        continue;
                    };
                    let SyncTablePolicy::LwwColumns {
                        columns: known_cols,
                        ..
                    } = doc.sync
                    else {
                        continue;
                    };
                    if !table_exists_raw(&tx, &tbl)? {
                        continue;
                    }

                    // Permanent note tombstones are strictly irreversible: never allow a rebased
                    // pre-tombstone create/edit buffer to resurrect or un-scrub a deleted note.
                    if tbl == "notes" {
                        let already_deleted: bool = tx
                            .query_row(
                                "SELECT deleted_ms IS NOT NULL FROM notes WHERE id = ?1",
                                params![&row_id],
                                |r| r.get::<_, bool>(0),
                            )
                            .optional()?
                            .unwrap_or(false);
                        if already_deleted {
                            continue;
                        }
                    }

                    let mut fresh_cells = Vec::with_capacity(cells.len());
                    let mut notes_group_hlc: Option<i64> = None;
                    if tbl == "notes" {
                        let mut bounds = Vec::new();
                        for cell in &cells {
                            if !known_cols.contains(&cell.col.as_str()) {
                                continue;
                            }
                            if cell.col == "deleted_ms" && cell.val.is_null() {
                                continue;
                            }
                            let existing_hlc: i64 = tx
                                .query_row(
                                    "SELECT hlc FROM sync_col_hlc
                                     WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                                    params![&tbl, &row_id, &cell.col],
                                    |r| r.get(0),
                                )
                                .optional()?
                                .unwrap_or(0);
                            if adopted_hlc > 0 && existing_hlc > adopted_hlc {
                                continue;
                            }
                            bounds.push(existing_hlc);
                        }
                        if !bounds.is_empty() {
                            cur_hlc = next_hlc(cur_hlc, now_ms)?;
                            let grp = causal_next_hlc(cur_hlc, &bounds)?;
                            cur_hlc = cur_hlc.max(grp);
                            notes_group_hlc = Some(grp);
                        }
                    }
                    for cell in cells {
                        if !known_cols.contains(&cell.col.as_str()) {
                            continue;
                        }
                        if tbl == "notes" && cell.col == "deleted_ms" && cell.val.is_null() {
                            continue;
                        }
                        let existing_hlc: i64 = tx
                            .query_row(
                                "SELECT hlc FROM sync_col_hlc
                                 WHERE tbl = ?1 AND row_id = ?2 AND col = ?3",
                                params![&tbl, &row_id, &cell.col],
                                |r| r.get(0),
                            )
                            .optional()?
                            .unwrap_or(0);
                        // Protect post-join edits: if this cell was ALREADY updated by this device
                        // or a peer AFTER baseline adoption, do NOT clobber it with a stale
                        // pre-rebase value!
                        if adopted_hlc > 0 && existing_hlc > adopted_hlc {
                            continue;
                        }
                        let fresh_cell_hlc = if let Some(grp) = notes_group_hlc {
                            grp
                        } else {
                            cur_hlc = next_hlc(cur_hlc, now_ms)?;
                            let h = causal_next_hlc(cur_hlc, &[existing_hlc])?;
                            cur_hlc = cur_hlc.max(h);
                            h
                        };

                        // Remap any HLC-bearing domain value so pre-rebase MAX_VALID_HLC never re-enters!
                        let remapped_val = if matches!(
                            cell.col.as_str(),
                            "created_hlc" | "cancel_requested_hlc" | "remote_decision_hlc"
                        ) && cell.val.as_i64().is_some_and(|v| v > 0)
                        {
                            cur_hlc = next_hlc(cur_hlc, now_ms)?;
                            Value::from(cur_hlc)
                        } else {
                            sanitize_wire_cell_value(&tbl, &cell.col, cell.val)
                        };

                        fresh_cells.push(LwwCell {
                            col: cell.col,
                            val: remapped_val,
                            hlc: fresh_cell_hlc,
                            writer_origin: None,
                        });
                    }
                    if fresh_cells.is_empty() {
                        continue;
                    }

                    let fresh_op = SyncOp::SetCols {
                        tbl: tbl.clone(),
                        row_id: row_id.clone(),
                        cells: fresh_cells,
                    };
                    apply_single_op_in_tx(
                        &tx,
                        registry,
                        &account_id,
                        sync_epoch,
                        0,
                        "rebase-import",
                        &device_id,
                        &device_id,
                        &fresh_op,
                        now_ms,
                        false,
                        &mut cur_hlc,
                        &mut report,
                    )?;
                    enforce_single_op_bounds(&fresh_op)?;
                    emitted_ops.push(fresh_op);
                }
            }
        }
        imported_batches += 1;
    }

    // Enqueue all freshly clocked ops into sync_outbox + sync_local_receipts.
    for chunk in emitted_ops.chunks(MAX_BACKFILL_OPS_PER_CHUNK) {
        cur_hlc = next_hlc(cur_hlc, now_ms)?;
        let parts =
            partition_ops_into_atomic_batches(chunk, &device_id, local_origin_seq, cur_hlc)?;
        for part in parts {
            local_origin_seq = part.batch.origin_seq;
            tx.execute(
                "INSERT INTO sync_outbox (
                    account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                    created_hlc, payload_compressed, canonical_sha256
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    &account_id,
                    sync_epoch,
                    &part.batch.group_id,
                    &part.batch.batch_id,
                    &part.batch.origin,
                    part.batch.origin_seq,
                    part.batch.created_hlc,
                    &part.compressed,
                    &part.canonical_sha256[..],
                ],
            )?;
            tx.execute(
                "INSERT INTO sync_local_receipts (
                    account_id, batch_id, origin, origin_seq, canonical_sha256, recorded_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(account_id, batch_id) DO NOTHING",
                params![
                    &account_id,
                    &part.batch.batch_id,
                    &part.batch.origin,
                    part.batch.origin_seq,
                    &part.canonical_sha256[..],
                    now_ms,
                ],
            )?;
        }
    }

    tx.execute(
        "UPDATE sync_self SET last_hlc = ?1, local_origin_seq = ?2 WHERE id = 1",
        params![cur_hlc, local_origin_seq],
    )?;
    tx.execute(
        "DELETE FROM sync_rebase_buffer WHERE target_account_id = ?1",
        params![&account_id],
    )?;

    tx.commit()?;
    Ok((imported_batches, report))
}

// =============================================================================
// Internal SQL Helpers
// =============================================================================

fn escape_ident(s: &str) -> String {
    s.replace('"', "\"\"")
}

pub fn table_exists(conn: &Connection, table_name: &str) -> StorageResult<bool> {
    Ok(table_exists_raw(conn, table_name)?)
}

fn table_exists_raw(conn: &Connection, table_name: &str) -> Result<bool, rusqlite::Error> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table_name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn column_exists_raw(
    conn: &Connection,
    table_name: &str,
    col_name: &str,
) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "PRAGMA table_info(\"{}\")",
        escape_ident(table_name)
    ))?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cols.iter().any(|c| c == col_name))
}

fn json_to_sql_value(v: &Value) -> rusqlite::types::Value {
    match v {
        Value::Null => rusqlite::types::Value::Null,
        Value::Bool(b) => rusqlite::types::Value::Integer(if *b { 1 } else { 0 }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rusqlite::types::Value::Integer(i)
            } else if let Some(u) = n.as_u64() {
                rusqlite::types::Value::Integer(u.min(i64::MAX as u64) as i64)
            } else if let Some(f) = n.as_f64() {
                rusqlite::types::Value::Real(f)
            } else {
                rusqlite::types::Value::Null
            }
        }
        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
        other => rusqlite::types::Value::Text(other.to_string()),
    }
}

fn sql_ref_to_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => Value::String(hex_encode(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{open_in_memory, verify_schema_parity};
    use superapp_core::{
        AppDescriptor, ColumnDoc, TableSchemaDoc, default_registry,
    };

    #[test]
    fn sync_schema_passes_verify_schema_parity() {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Test Mac", "hw-fp-1").unwrap();
        let reg = default_registry();
        verify_schema_parity(&conn, reg, "sync").unwrap();
    }

    #[test]
    fn hlc_bounds_causal_monotonicity_and_clock_exhaustion() {
        let base = next_hlc(0, 1_700_000_000_000).unwrap();
        assert!(is_valid_remote_hlc(base));

        // Skewed remote cell 1 year in the future: global last_hlc clamps to +5 min,
        // yet causal local edit still strictly beats the skewed cell!
        let future_ms = 1_700_000_000_000 + 365 * 24 * 3600 * 1000;
        let skewed_remote = hlc_pack(future_ms, 7).unwrap();
        let (clamped, notice) = observe_remote_hlc_clamped(base, skewed_remote, 1_700_000_000_000);
        assert!(notice.is_some());
        assert!(hlc_wall_ms(clamped) <= 1_700_000_000_000 + HLC_REMOTE_CLAMP_AHEAD_MS);

        let local_win = causal_next_hlc(clamped, &[skewed_remote]).unwrap();
        assert!(local_win > skewed_remote);
        assert!(local_win <= MAX_VALID_HLC);

        // Aligned MAX_VALID_HLC boundary: accepted on decode, causal +1 fails closed with ClockExhausted!
        assert!(is_valid_remote_hlc(MAX_VALID_HLC));
        assert!(!is_valid_remote_hlc(MAX_VALID_HLC + 1));
        assert!(!is_valid_remote_hlc(-1));
        let err = causal_next_hlc(base, &[MAX_VALID_HLC]).unwrap_err();
        assert!(matches!(err, StorageError::ClockExhausted(_)));
    }

    #[test]
    fn monotonic_uuidv7_preserves_order_even_on_same_millisecond() {
        let mut uuid_gen = MonotonicUuidV7Gen::new();
        let mut ids = Vec::new();
        for _ in 0..5000 {
            ids.push(uuid_gen.next_for_ms(1_700_000_000_000).unwrap());
        }
        for pair in ids.windows(2) {
            assert!(
                pair[0] < pair[1],
                "UUIDv7 must stay strictly ascending: {} vs {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn decompression_bomb_rejected_before_json_parse() {
        let huge = vec![b'A'; MAX_BATCH_DECOMPRESSED_BYTES + 1024];
        let compressed = raw_deflate(&huge).unwrap();
        assert!(compressed.len() < 16 * 1024);
        let err = decompress_batch_bounded(&compressed, MAX_BATCH_DECOMPRESSED_BYTES).unwrap_err();
        assert!(err.to_string().contains("maximum decompressed size"));
    }

    #[test]
    fn partial_lww_pending_cells_and_append_col_backfill_upgrade_replay() {
        static TEST_V1_TABLES: &[TableSchemaDoc] = &[
            TableSchemaDoc {
                name: "demo_lww",
                app_id: "demo",
                summary: "",
                description: "",
                columns: &[
                    ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "" },
                    ColumnDoc { name: "required_tag", sql_type: "TEXT", nullable: false, description: "" },
                    ColumnDoc { name: "title", sql_type: "TEXT", nullable: false, description: "" },
                ],
                ddl: "",
                read_notes: "",
                write_policy: "",
                hidden_from_agent: false,
                sync: SyncTablePolicy::LwwColumns {
                    pk: "id",
                    columns: &["required_tag", "title"],
                    required_for_insert: &["required_tag"],
                    soft_delete_col: None,
                },
            },
            TableSchemaDoc {
                name: "demo_append",
                app_id: "demo",
                summary: "",
                description: "",
                columns: &[
                    ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "" },
                    ColumnDoc { name: "body", sql_type: "TEXT", nullable: false, description: "" },
                ],
                ddl: "",
                read_notes: "",
                write_policy: "",
                hidden_from_agent: false,
                sync: SyncTablePolicy::AppendOnly {
                    pk: "id",
                    columns: &["body"],
                },
            },
        ];
        static TEST_V1_APP: AppDescriptor = AppDescriptor {
            id: "demo",
            display_name: "Demo",
            agent_overview: "",
            panel_kinds: &[],
            tables: TEST_V1_TABLES,
            actions: &[],
        };

        let mut reg_v1 = AppRegistry::new();
        reg_v1.register(&superapp_core::registry::SYNC_APP).unwrap();
        reg_v1.register(&TEST_V1_APP).unwrap();

        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        conn.execute_batch(
            "CREATE TABLE demo_lww (
                id TEXT PRIMARY KEY,
                required_tag TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE demo_append (
                id TEXT PRIMARY KEY,
                body TEXT NOT NULL DEFAULT ''
             );",
        )
        .unwrap();

        let peer = generate_device_id().unwrap();
        let hlc1 = hlc_pack(1_700_000_000_000, 1).unwrap();
        let hlc2 = hlc_pack(1_700_000_000_000, 2).unwrap();

        // 1. Partial LWW update arrives BEFORE required_for_insert -> parks in sync_pending_cells!
        let b1 = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer.clone(),
            origin_seq: 1,
            created_hlc: hlc1,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "demo_lww".into(),
                row_id: "row-1".into(),
                cells: vec![LwwCell {
                    col: "title".into(),
                    val: Value::String("Early Title".into()),
                    hlc: hlc2,
                    writer_origin: None,
                }],
            }],
        };
        let (comp1, _, _) = compress_batch(&b1).unwrap();
        let out1 = apply_verified_batch(
            &conn,
            &reg_v1,
            &ApplyBatchInput {
                account_id: "acct-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 1,
                batch: &b1,
                compressed_bytes: &comp1,
                raw_ciphertext: b"ct1",
                now_ms: 1_700_000_000_000,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();
        assert!(matches!(out1, ApplyBatchOutcome::Applied(_)));
        let count_lww: i64 = conn
            .query_row("SELECT COUNT(*) FROM demo_lww", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count_lww, 0, "incomplete row must remain parked");

        // 2. Now required_tag + older title arrive -> row materializes with winning Early Title!
        let b2 = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer.clone(),
            origin_seq: 2,
            created_hlc: hlc2,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![
                SyncOp::SetCols {
                    tbl: "demo_lww".into(),
                    row_id: "row-1".into(),
                    cells: vec![
                        LwwCell {
                            col: "required_tag".into(),
                            val: Value::String("ok".into()),
                            hlc: hlc1,
                            writer_origin: None,
                        },
                        LwwCell {
                            col: "title".into(),
                            val: Value::String("Older Title".into()),
                            hlc: hlc1,
                            writer_origin: None,
                        },
                    ],
                },
                // AppendOnly row with a future unknown column `extra_note`!
                SyncOp::InsertRow {
                    tbl: "demo_append".into(),
                    row_id: "app-1".into(),
                    cols: BTreeMap::from([
                        ("body".into(), Value::String("hello".into())),
                        ("extra_note".into(), Value::String("from-v2-peer".into())),
                    ]),
                },
            ],
        };
        let (comp2, _, _) = compress_batch(&b2).unwrap();
        let out2 = apply_verified_batch(
            &conn,
            &reg_v1,
            &ApplyBatchInput {
                account_id: "acct-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 2,
                batch: &b2,
                compressed_bytes: &comp2,
                raw_ciphertext: b"ct2",
                now_ms: 1_700_000_000_000,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();
        assert!(matches!(out2, ApplyBatchOutcome::Applied(_)));
        let title: String = conn
            .query_row("SELECT title FROM demo_lww WHERE id = 'row-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "Early Title");

        // 3. Upgrade schema to add `extra_note` to `demo_append`, then replay deferred ops!
        conn.execute(
            "ALTER TABLE demo_append ADD COLUMN extra_note TEXT NOT NULL DEFAULT ''",
            [],
        )
        .unwrap();
        static TEST_V2_TABLES: &[TableSchemaDoc] = &[TableSchemaDoc {
            name: "demo_append",
            app_id: "demo",
            summary: "",
            description: "",
            columns: &[
                ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "" },
                ColumnDoc { name: "body", sql_type: "TEXT", nullable: false, description: "" },
                ColumnDoc { name: "extra_note", sql_type: "TEXT", nullable: false, description: "" },
            ],
            ddl: "",
            read_notes: "",
            write_policy: "",
            hidden_from_agent: false,
            sync: SyncTablePolicy::AppendOnly {
                pk: "id",
                columns: &["body", "extra_note"],
            },
        }];
        static TEST_V2_APP: AppDescriptor = AppDescriptor {
            id: "demo",
            display_name: "Demo",
            agent_overview: "",
            panel_kinds: &[],
            tables: TEST_V2_TABLES,
            actions: &[],
        };
        let mut reg_v2 = AppRegistry::new();
        reg_v2.register(&superapp_core::registry::SYNC_APP).unwrap();
        reg_v2.register(&TEST_V2_APP).unwrap();

        let summary = replay_deferred_ops(&conn, &reg_v2, "acct-1", 1_700_000_001_000).unwrap();
        assert_eq!(summary.replayed, 1);
        assert_eq!(summary.still_deferred, 0);
        let note: String = conn
            .query_row(
                "SELECT extra_note FROM demo_append WHERE id = 'app-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            note, "from-v2-peer",
            "append_col_backfill MUST populate newly added column via UPDATE"
        );
    }

    #[test]
    fn defer_foreign_keys_commit_failure_rolls_back_cleanly_and_quarantines() {
        static FK_TABLES: &[TableSchemaDoc] = &[
            TableSchemaDoc {
                name: "fk_parent",
                app_id: "fkdemo",
                summary: "",
                description: "",
                columns: &[ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "" }],
                ddl: "",
                read_notes: "",
                write_policy: "",
                hidden_from_agent: false,
                sync: SyncTablePolicy::AppendOnly { pk: "id", columns: &[] },
            },
            TableSchemaDoc {
                name: "fk_child",
                app_id: "fkdemo",
                summary: "",
                description: "",
                columns: &[
                    ColumnDoc { name: "id", sql_type: "TEXT", nullable: false, description: "" },
                    ColumnDoc { name: "parent_id", sql_type: "TEXT", nullable: false, description: "" },
                ],
                ddl: "",
                read_notes: "",
                write_policy: "",
                hidden_from_agent: false,
                sync: SyncTablePolicy::AppendOnly {
                    pk: "id",
                    columns: &["parent_id"],
                },
            },
        ];
        static FK_APP: AppDescriptor = AppDescriptor {
            id: "fkdemo",
            display_name: "FkDemo",
            agent_overview: "",
            panel_kinds: &[],
            tables: FK_TABLES,
            actions: &[],
        };
        let mut reg = AppRegistry::new();
        reg.register(&superapp_core::registry::SYNC_APP).unwrap();
        reg.register(&FK_APP).unwrap();

        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        conn.execute_batch(
            "CREATE TABLE fk_parent (id TEXT PRIMARY KEY);
             CREATE TABLE fk_child (
                id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL REFERENCES fk_parent(id) ON DELETE CASCADE
             );",
        )
        .unwrap();

        let peer = generate_device_id().unwrap();
        let bad_batch = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer,
            origin_seq: 1,
            created_hlc: hlc_pack(1_700_000_000_000, 1).unwrap(),
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::InsertRow {
                tbl: "fk_child".into(),
                row_id: "c1".into(),
                cols: BTreeMap::from([("parent_id".into(), Value::String("missing-parent".into()))]),
            }],
        };
        let (comp, _, _) = compress_batch(&bad_batch).unwrap();
        let out = apply_verified_batch(
            &conn,
            &reg,
            &ApplyBatchInput {
                account_id: "acct-1",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 1,
                batch: &bad_batch,
                compressed_bytes: &comp,
                raw_ciphertext: b"raw-ct-bytes",
                now_ms: 1_700_000_000_000,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();
        assert!(matches!(out, ApplyBatchOutcome::Quarantined { .. }));
        assert!(conn.is_autocommit(), "connection MUST be cleanly back in autocommit after FK commit rollback");
        let q_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_quarantine WHERE account_id = 'acct-1' AND log_gen = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(q_count, 1);
    }

    #[test]
    fn exact_push_wire_bytes_enforces_2mib_including_framing_and_aead() {
        // 8 x 256 KiB compressed parts would exceed 2 MiB by 507 bytes!
        assert!(exact_push_wire_bytes(&[256 * 1024; 8]) > MAX_PUSH_WIRE_BYTES);
        // 8 x 250 KiB compressed parts stays well below 2 MiB!
        assert!(exact_push_wire_bytes(&[MAX_GROUP_PART_COMPRESSED_BYTES; 8]) <= MAX_PUSH_WIRE_BYTES);
    }

    #[test]
    fn multipart_complete_staged_group_replays_cleanly_and_clears_staging() {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        let reg = default_registry();
        let peer = generate_device_id().unwrap();
        let gid = new_uuidv7();
        let h1 = hlc_pack(1_700_000_000_000, 1).unwrap();
        let h2 = hlc_pack(1_700_000_000_000, 2).unwrap();

        let p0 = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer.clone(),
            origin_seq: 1,
            created_hlc: h1,
            group_id: Some(gid.clone()),
            part_index: 0,
            part_count: 2,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "mp_k1".into(),
                cells: vec![
                    LwwCell { col: "value_json".into(), val: Value::String("\"v1\"".into()), hlc: h1, writer_origin: None },
                    LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_000_000i64), hlc: h1, writer_origin: None },
                ],
            }],
        };
        let p1 = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer.clone(),
            origin_seq: 2,
            created_hlc: h2,
            group_id: Some(gid.clone()),
            part_index: 1,
            part_count: 2,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "mp_k2".into(),
                cells: vec![
                    LwwCell { col: "value_json".into(), val: Value::String("\"v2\"".into()), hlc: h2, writer_origin: None },
                    LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_000_000i64), hlc: h2, writer_origin: None },
                ],
            }],
        };

        // Simulate a legacy/crash-stranded complete group already sitting in `sync_staging`
        // past `received_server_seq`: `replay_complete_staged_groups` MUST apply it & empty staging!
        for (seq, part) in [(1i64, &p0), (2i64, &p1)] {
            conn.execute(
                "INSERT INTO sync_staging (
                    account_id, group_id, part_index, part_count,
                    server_seq, batch_id, origin, payload_json, received_ms
                 ) VALUES ('acct-mp', ?1, ?2, 2, ?3, ?4, ?5, ?6, 1700000000000)",
                params![
                    &gid,
                    part.part_index as i64,
                    seq,
                    &part.batch_id,
                    &part.origin,
                    serde_json::to_string(part).unwrap(),
                ],
            )
            .unwrap();
        }
        let rep = replay_complete_staged_groups(
            &conn,
            reg,
            "acct-mp",
            1,
            1,
            1_700_000_000_000,
        )
        .unwrap();
        assert!(rep.touched_tables.contains("app_prefs"));
        let staged_left: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_staging", [], |r| r.get(0))
            .unwrap();
        assert_eq!(staged_left, 0);
        let v1: String = conn
            .query_row("SELECT value_json FROM app_prefs WHERE key = 'mp_k1'", [], |r| r.get(0))
            .unwrap();
        let v2: String = conn
            .query_row("SELECT value_json FROM app_prefs WHERE key = 'mp_k2'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v1, "\"v1\"");
        assert_eq!(v2, "\"v2\"");
    }

    #[test]
    fn waiting_tools_active_run_protects_thinking_watermark_from_remote_turn() {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        let self_row = load_sync_self(&conn).unwrap();
        let reg = default_registry();

        conn.execute_batch(
            "CREATE TABLE agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL DEFAULT '',
                origin_device_id TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                stop_reason TEXT,
                error TEXT,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_create_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                created_hlc INTEGER NOT NULL DEFAULT 0,
                started_ms INTEGER NOT NULL DEFAULT 0,
                ended_ms INTEGER,
                cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,
                cancel_requested_by TEXT
             );
             CREATE TABLE agent_turns (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL DEFAULT '',
                run_id TEXT,
                seq INTEGER NOT NULL DEFAULT 0,
                role TEXT NOT NULL DEFAULT 'user',
                stop_reason TEXT,
                text_preview TEXT NOT NULL DEFAULT '',
                content_json TEXT NOT NULL DEFAULT '[]',
                created_hlc INTEGER NOT NULL DEFAULT 0,
                created_ms INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE agent_chat_local_state (
                chat_id TEXT PRIMARY KEY,
                thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0,
                fts_dirty INTEGER NOT NULL DEFAULT 0,
                fts_gen INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();

        let active_run_hlc = hlc_pack(1_700_000_005_000, 1).unwrap();
        let remote_turn_hlc = hlc_pack(1_700_000_009_000, 1).unwrap();
        conn.execute(
            "INSERT INTO agent_chats (id, title, model, created_ms, updated_ms) VALUES ('c1', 'T', 'm', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_runs (id, chat_id, origin_device_id, status, created_hlc)
             VALUES ('r1', 'c1', ?1, 'waiting_tools', ?2)",
            params![&self_row.device_id, active_run_hlc],
        )
        .unwrap();

        let peer = generate_device_id().unwrap();
        let remote_batch = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer,
            origin_seq: 1,
            created_hlc: remote_turn_hlc,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::InsertRow {
                tbl: "agent_turns".into(),
                row_id: "t-remote".into(),
                cols: BTreeMap::from([
                    ("chat_id".into(), Value::String("c1".into())),
                    ("run_id".into(), Value::Null),
                    ("seq".into(), Value::from(1)),
                    ("role".into(), Value::String("assistant".into())),
                    ("stop_reason".into(), Value::String("end_turn".into())),
                    ("text_preview".into(), Value::String("remote msg".into())),
                    ("content_json".into(), Value::String("[]".into())),
                    ("created_hlc".into(), Value::from(remote_turn_hlc)),
                    ("created_ms".into(), Value::from(1_700_000_009_000i64)),
                ]),
            }],
        };
        let (comp, _, _) = compress_batch(&remote_batch).unwrap();
        apply_verified_batch(
            &conn,
            reg,
            &ApplyBatchInput {
                account_id: "acct-wm",
                sync_epoch: 1,
                log_gen: 1,
                server_seq: 1,
                batch: &remote_batch,
                compressed_bytes: &comp,
                raw_ciphertext: b"ct",
                now_ms: 1_700_000_009_000,
                rebase_apply_mode: false,
                force_apply_as_remote: false,
                advance_cursor: true,
            },
        )
        .unwrap();

        let wm: i64 = conn
            .query_row(
                "SELECT thinking_invalid_up_to_hlc FROM agent_chat_local_state WHERE chat_id = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            wm < active_run_hlc,
            "waiting_tools active run MUST cap thinking watermark strictly below active_run_hlc ({wm} vs {active_run_hlc})"
        );
    }

    #[test]
    fn rebase_adoption_merges_post_baseline_tail_by_lww_and_imports_buffer_with_fresh_clocks() {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        let reg = default_registry();
        let peer_a = generate_device_id().unwrap();
        let peer_c = generate_device_id().unwrap();

        // Seed BOTH a local offline row (with poisoned MAX_VALID_HLC in sync_col_hlc) AND
        // an unrelated account's outbox row (`unrelated-acct`) to verify strict account isolation!
        let local_dev = load_sync_self(&conn).unwrap().device_id;
        conn.execute(
            "INSERT INTO app_prefs (key, value_json, updated_ms)
             VALUES ('offline_pref', '\"buffered-offline-edit\"', 1700000000000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin)
             VALUES ('app_prefs', 'offline_pref', 'value_json', ?1, ?2)",
            params![MAX_VALID_HLC, &local_dev],
        )
        .unwrap();
        let old_op = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: local_dev,
            origin_seq: 1,
            created_hlc: MAX_VALID_HLC,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "unrelated_pref".into(),
                cells: vec![LwwCell {
                    col: "value_json".into(),
                    val: Value::String("\"keep-isolated\"".into()),
                    hlc: MAX_VALID_HLC,
                    writer_origin: None,
                }],
            }],
        };
        let (old_comp, old_sha, _) = compress_batch(&old_op).unwrap();
        conn.execute(
            "INSERT INTO sync_outbox (
                account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                created_hlc, payload_compressed, canonical_sha256
             ) VALUES ('unrelated-acct', 1, NULL, ?1, ?2, 1, ?3, ?4, ?5)",
            params![&old_op.batch_id, &old_op.origin, MAX_VALID_HLC, &old_comp, &old_sha[..]],
        )
        .unwrap();

        // Construct baseline (1 batch) + post-baseline tail (2 batches where seq=2 has HIGHER HLC
        // and seq=3 has LOWER HLC arriving later!).
        let h_base = hlc_pack(1_700_000_010_000, 1).unwrap();
        let h_tail_high = hlc_pack(1_700_000_020_000, 1).unwrap();
        let h_tail_low = hlc_pack(1_700_000_015_000, 1).unwrap();

        let b_base = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer_a.clone(),
            origin_seq: 1,
            created_hlc: h_base,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "shared_k".into(),
                cells: vec![
                    LwwCell { col: "value_json".into(), val: Value::String("\"base\"".into()), hlc: h_base, writer_origin: None },
                    LwwCell { col: "updated_ms".into(), val: Value::from(1_700_000_010_000i64), hlc: h_base, writer_origin: None },
                ],
            }],
        };
        let b_tail_hi = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer_c,
            origin_seq: 1,
            created_hlc: h_tail_high,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "shared_k".into(),
                cells: vec![LwwCell {
                    col: "value_json".into(),
                    val: Value::String("\"winner-high-hlc\"".into()),
                    hlc: h_tail_high,
                    writer_origin: None,
                }],
            }],
        };
        let b_tail_lo = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer_a,
            origin_seq: 2,
            created_hlc: h_tail_low,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "shared_k".into(),
                cells: vec![LwwCell {
                    col: "value_json".into(),
                    val: Value::String("\"loser-low-hlc\"".into()),
                    hlc: h_tail_low,
                    writer_origin: None,
                }],
            }],
        };

        let (_, h0, _) = compress_batch(&b_base).unwrap();
        let (_, h1, _) = compress_batch(&b_tail_hi).unwrap();
        let (_, h2, _) = compress_batch(&b_tail_lo).unwrap();

        conn.execute(
            "UPDATE sync_self SET account_id = 'new-acct', sync_epoch = 2 WHERE id = 1",
            [],
        )
        .unwrap();
        adopt_verified_rebase_baseline(
            &conn,
            reg,
            "old-acct",
            "new-acct",
            2,
            &[(1, b_base, h0), (2, b_tail_hi, h1), (3, b_tail_lo, h2)],
            1, // ONLY batch[0] is baseline prefix; [1..] MUST use normal LWW!
            1_700_000_025_000,
            false,
        )
        .unwrap();

        // Unrelated account's outbox MUST stay untouched (strict account isolation)!
        let unrelated_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE account_id = 'unrelated-acct'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            unrelated_left, 1,
            "adopt_verified_rebase_baseline MUST NOT delete unrelated accounts' outbox rows"
        );

        let val: String = conn
            .query_row("SELECT value_json FROM app_prefs WHERE key = 'shared_k'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            val, "\"winner-high-hlc\"",
            "post-baseline tail MUST merge by (hlc, origin) LWW, not arrival order"
        );
        assert_eq!(count_rebase_buffer(&conn, "new-acct").unwrap(), 1);

        // User approves importing buffered edits -> re-applied with fresh post-rebase HLCs!
        let (imported, _) =
            import_rebase_buffer_with_fresh_clocks(&conn, reg, 1_700_000_030_000).unwrap();
        assert_eq!(imported, 1);
        assert_eq!(count_rebase_buffer(&conn, "new-acct").unwrap(), 0);
        let imp_val: String = conn
            .query_row(
                "SELECT value_json FROM app_prefs WHERE key = 'offline_pref'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(imp_val, "\"buffered-offline-edit\"");
        let imp_hlc: i64 = conn
            .query_row(
                "SELECT hlc FROM sync_col_hlc WHERE tbl = 'app_prefs' AND row_id = 'offline_pref' AND col = 'value_json'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            imp_hlc > 0 && imp_hlc < MAX_VALID_HLC,
            "imported rebase buffer edit MUST use fresh post-rebase HLC (got {imp_hlc})"
        );
    }

    #[test]
    fn rebase_buffer_captures_disconnected_edits_and_local_append_turns_and_respects_post_join_edits()
    {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp").unwrap();
        let reg = default_registry();
        let peer_a = generate_device_id().unwrap();
        let local_dev = load_sync_self(&conn).unwrap().device_id;

        conn.execute_batch(
            "CREATE TABLE agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL DEFAULT '',
                origin_device_id TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                stop_reason TEXT,
                error TEXT,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_create_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                created_hlc INTEGER NOT NULL DEFAULT 0,
                started_ms INTEGER NOT NULL DEFAULT 0,
                ended_ms INTEGER,
                cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,
                cancel_requested_by TEXT
             );
             CREATE TABLE agent_turns (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL DEFAULT '',
                run_id TEXT,
                seq INTEGER NOT NULL DEFAULT 0,
                role TEXT NOT NULL DEFAULT 'user',
                stop_reason TEXT,
                text_preview TEXT NOT NULL DEFAULT '',
                content_json TEXT NOT NULL DEFAULT '[]',
                created_hlc INTEGER NOT NULL DEFAULT 0,
                created_ms INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();

        // Simulate a disconnected local rename of shared chat `c1` AND an already-local
        // AppendOnly turn `t_offline` (with NO sync_outbox rows because device was disconnected!).
        conn.execute(
            "INSERT INTO agent_chats VALUES ('c1', 'Renamed While Disconnected', 'claude', 1, 2, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
             VALUES ('agent_chats', 'c1', 'title', ?1, ?2, 0)",
            params![MAX_VALID_HLC, &local_dev],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_turns VALUES ('t_offline', 'c1', NULL, 2, 'user', NULL, 'offline turn', '[]', ?1, 2)",
            params![MAX_VALID_HLC],
        )
        .unwrap();
        // Also simulate a disconnected edit to `app_prefs.post_join_key` that we will later edit
        // AFTER baseline adoption to prove stale buffer does NOT clobber post-join edits!
        conn.execute(
            "INSERT INTO app_prefs VALUES ('post_join_key', '\"stale-pre-rebase\"', 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin, synced)
             VALUES ('app_prefs', 'post_join_key', 'value_json', ?1, ?2, 0)",
            params![MAX_VALID_HLC, &local_dev],
        )
        .unwrap();

        let h_base = hlc_pack(1_700_000_010_000, 1).unwrap();
        let b_base = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: peer_a,
            origin_seq: 1,
            created_hlc: h_base,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![
                SyncOp::SetCols {
                    tbl: "agent_chats".into(),
                    row_id: "c1".into(),
                    cells: vec![
                        LwwCell { col: "title".into(), val: Value::String("Baseline Title".into()), hlc: h_base, writer_origin: None },
                        LwwCell { col: "model".into(), val: Value::String("claude".into()), hlc: h_base, writer_origin: None },
                        LwwCell { col: "created_ms".into(), val: Value::from(1), hlc: h_base, writer_origin: None },
                        LwwCell { col: "updated_ms".into(), val: Value::from(1), hlc: h_base, writer_origin: None },
                        LwwCell { col: "deleted_ms".into(), val: Value::Null, hlc: h_base, writer_origin: None },
                    ],
                },
                SyncOp::SetCols {
                    tbl: "app_prefs".into(),
                    row_id: "post_join_key".into(),
                    cells: vec![
                        LwwCell { col: "value_json".into(), val: Value::String("\"baseline-val\"".into()), hlc: h_base, writer_origin: None },
                        LwwCell { col: "updated_ms".into(), val: Value::from(1), hlc: h_base, writer_origin: None },
                    ],
                },
            ],
        };
        let (_, sha0, _) = compress_batch(&b_base).unwrap();

        conn.execute(
            "UPDATE sync_self SET account_id = 'rebased-acct', sync_epoch = 2 WHERE id = 1",
            [],
        )
        .unwrap();
        adopt_verified_rebase_baseline(
            &conn,
            reg,
            "", // disconnected -> no previous_account_id!
            "rebased-acct",
            2,
            &[(1, b_base, sha0)],
            1,
            1_700_000_015_000,
            false,
        )
        .unwrap();

        assert_eq!(
            count_rebase_buffer(&conn, "rebased-acct").unwrap(),
            1,
            "disconnected local rename + offline turn MUST be buffered"
        );
        // Residual MAX_VALID_HLC on local turn MUST be clamped immediately!
        let clamped_turn_hlc: i64 = conn
            .query_row("SELECT created_hlc FROM agent_turns WHERE id = 't_offline'", [], |r| r.get(0))
            .unwrap();
        assert!(clamped_turn_hlc < MAX_VALID_HLC);

        // Post-join edit to `post_join_key` AFTER baseline adoption -> must survive buffer import!
        {
            let mut stx = SyncTx::begin(&conn, 1_700_000_020_000).unwrap();
            stx.conn()
                .execute(
                    "UPDATE app_prefs SET value_json = '\"fresh-post-join\"' WHERE key = 'post_join_key'",
                    [],
                )
                .unwrap();
            stx.record_set_cols(
                "app_prefs",
                "post_join_key",
                vec![("value_json", Value::String("\"fresh-post-join\"".into()))],
                None,
            )
            .unwrap();
            stx.commit().unwrap();
        }
        // Clear that post-join outbox row so we inspect ONLY what buffer import emits.
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        let (imported, _) =
            import_rebase_buffer_with_fresh_clocks(&conn, reg, 1_700_000_025_000).unwrap();
        assert_eq!(imported, 1);

        // 1. Disconnected chat rename was restored!
        let title: String = conn
            .query_row("SELECT title FROM agent_chats WHERE id = 'c1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "Renamed While Disconnected");

        // 2. Post-join edit was NOT clobbered by stale pre-rebase value!
        let pj_val: String = conn
            .query_row("SELECT value_json FROM app_prefs WHERE key = 'post_join_key'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pj_val, "\"fresh-post-join\"");

        // 3. Already-local AppendOnly turn `t_offline` WAS emitted into sync_outbox with fresh HLC!
        let outbox_blobs: Vec<Vec<u8>> = {
            let mut stmt = conn
                .prepare("SELECT payload_compressed FROM sync_outbox WHERE account_id = 'rebased-acct'")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let mut saw_offline_turn = false;
        for blob in outbox_blobs {
            let (batch, _) = decompress_batch_bounded(&blob, MAX_BATCH_DECOMPRESSED_BYTES).unwrap();
            for op in batch.ops {
                if let SyncOp::InsertRow { tbl, row_id, cols } = op
                    && tbl == "agent_turns"
                    && row_id == "t_offline"
                {
                    let h = cols.get("created_hlc").and_then(Value::as_i64).unwrap_or(0);
                    assert!(h > h_base && h < MAX_VALID_HLC);
                    saw_offline_turn = true;
                }
            }
        }
        assert!(
            saw_offline_turn,
            "import_rebase_buffer_with_fresh_clocks MUST re-clock & emit already-local AppendOnly turns!"
        );
    }

    #[test]
    fn clone_rotation_during_unfinished_rebase_aborts_unsealed_staging_cleanly() {
        let conn = open_in_memory().unwrap();
        init_sync_schema(&conn, "Node", "fp-old").unwrap();
        let reg = default_registry();
        conn.execute(
            "INSERT INTO app_prefs VALUES ('k', '\"v\"', 1700000000000)",
            [],
        )
        .unwrap();
        let staged = rebase_local_clocks_and_stage_account(
            &conn,
            reg,
            "new-rebased-acct",
            1_700_000_005_000,
        )
        .unwrap();
        assert!(staged.baseline_count >= 1);
        assert!(load_sync_self(&conn).unwrap().pending_rebase_finalize);

        let new_dev = generate_device_id().unwrap();
        let (_old_dev, restamped) = rotate_device_identity_and_restamp_outbox(
            &conn,
            &new_dev,
            "fp-cloned",
            1_700_000_006_000,
        )
        .unwrap();
        assert_eq!(restamped, 0);
        let sr = load_sync_self(&conn).unwrap();
        assert_eq!(sr.device_id, new_dev);
        assert!(!sr.pending_rebase_finalize);
        assert!(sr.account_id.is_empty());
        let outbox_left: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(outbox_left, 0);
    }
}
