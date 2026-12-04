//! Binary wire codec and HTTP/WebSocket protocol types matching `workers/sync-relay/src/wire.ts`
//! byte-for-byte.

use serde::{Deserialize, Serialize};
use superapp_storage::sync_meta::{hex_decode, hex_encode, is_valid_device_id};
use thiserror::Error;
use uuid::Uuid;

pub const WIRE_VERSION: u8 = 1;
pub const MAX_PUSH_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PULL_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_BATCHES_PER_PUSH: usize = 16;
pub const MAX_BATCHES_PER_PULL: usize = 64;
pub const MAX_BATCH_PAYLOAD_BYTES: usize = 512 * 1024;
pub const MIN_BATCH_PAYLOAD_BYTES: usize = 41; // 1B ver + 24B nonce + 16B tag
pub const MAX_KEYCHECK_BYTES: usize = 512;

#[derive(Debug, Error)]
pub enum RelayError {
    #[error("network/transport error: {0}")]
    Network(String),
    #[error("wire format error: {0}")]
    WireFormat(String),
    #[error("unauthorized ({status}): {message}")]
    Unauthorized { status: u16, message: String },
    #[error("relay keycheck conflict (409): {0}")]
    KeycheckConflict(String),
    #[error("cursor diverged (409): head_seq={head_seq}")]
    CursorDiverged { head_seq: i64 },
    #[error("sync account permanently retired (410 account_retired)")]
    AccountRetired,
    #[error("relay requires snapshot recovery (410 snapshot_required, seq={snapshot_seq})")]
    SnapshotRequired { snapshot_seq: i64 },
    #[error("relay storage quota exceeded (507): {0}")]
    StorageQuotaExceeded(String),
    #[error("permanent client rejection ({status}): {message}")]
    PermanentClientError { status: u16, message: String },
    #[error("transient server error ({status}): {message}")]
    ServerError { status: u16, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushBatchItem {
    pub batch_id: String,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushAckItem {
    pub batch_id: String,
    pub server_seq: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushResponse {
    pub acked: Vec<PushAckItem>,
    pub head_seq: i64,
    #[serde(default)]
    pub approx_storage_bytes: u64,
    #[serde(default)]
    pub high_water: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullResponseHeader {
    pub next_cursor: i64,
    pub next_batch_id: String,
    pub head_seq: i64,
    pub has_more: bool,
    pub min_retained_seq: i64,
    #[serde(default)]
    pub approx_storage_bytes: u64,
    #[serde(default)]
    pub high_water: bool,
    pub batch_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullBatchItem {
    pub server_seq: i64,
    pub batch_id: String,
    pub origin: String,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullResponse {
    pub header: PullResponseHeader,
    pub batches: Vec<PullBatchItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMsg {
    Hello {
        device_id: String,
        since: i64,
        since_batch_id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMsg {
    Head {
        head_seq: i64,
        #[serde(default)]
        origin: Option<String>,
    },
    ResetRequired {
        head_seq: i64,
    },
    Error {
        error: String,
    },
}

/// Encodes `POST /v1/accounts/:id/push` binary body:
/// `[1B ver=1][16B device_id_raw][2B count_be]` + count × `[16B batch_id_raw][4B payload_len_be][payload]`.
pub fn encode_push_request(
    device_id: &str,
    batches: &[PushBatchItem],
) -> Result<Vec<u8>, RelayError> {
    if !is_valid_device_id(device_id) {
        return Err(RelayError::WireFormat(format!(
            "invalid device_id '{device_id}'"
        )));
    }
    if batches.is_empty() || batches.len() > MAX_BATCHES_PER_PUSH {
        return Err(RelayError::WireFormat(format!(
            "push batch count {} outside 1..={MAX_BATCHES_PER_PUSH}",
            batches.len()
        )));
    }
    let dev_bytes = hex_decode(device_id)
        .filter(|b| b.len() == 16)
        .ok_or_else(|| RelayError::WireFormat("invalid hex device_id".into()))?;

    let mut total = 19usize;
    for b in batches {
        if b.payload.len() < MIN_BATCH_PAYLOAD_BYTES || b.payload.len() > MAX_BATCH_PAYLOAD_BYTES {
            return Err(RelayError::WireFormat(format!(
                "batch {} payload length {} outside {MIN_BATCH_PAYLOAD_BYTES}..={MAX_BATCH_PAYLOAD_BYTES}",
                b.batch_id,
                b.payload.len()
            )));
        }
        total = total.saturating_add(20 + b.payload.len());
    }
    if total > MAX_PUSH_BODY_BYTES {
        return Err(RelayError::WireFormat(format!(
            "push request size {total} exceeds {MAX_PUSH_BODY_BYTES} bytes"
        )));
    }

    let mut out = Vec::with_capacity(total);
    out.push(WIRE_VERSION);
    out.extend_from_slice(&dev_bytes);
    out.extend_from_slice(&(batches.len() as u16).to_be_bytes());
    for b in batches {
        let uuid = Uuid::parse_str(&b.batch_id)
            .map_err(|e| RelayError::WireFormat(format!("invalid batch_id UUID: {e}")))?;
        out.extend_from_slice(uuid.as_bytes());
        out.extend_from_slice(&(b.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&b.payload);
    }
    Ok(out)
}

/// Decodes a binary `POST /push` request body (used by `InMemoryRelay` and parity tests).
pub fn decode_push_request(buf: &[u8]) -> Result<(String, Vec<PushBatchItem>), RelayError> {
    if buf.len() < 19 {
        return Err(RelayError::WireFormat(
            "push frame shorter than 19-byte header".into(),
        ));
    }
    if buf.len() > MAX_PUSH_BODY_BYTES {
        return Err(RelayError::PermanentClientError {
            status: 413,
            message: format!("push frame exceeds {MAX_PUSH_BODY_BYTES} bytes"),
        });
    }
    if buf[0] != WIRE_VERSION {
        return Err(RelayError::WireFormat(format!(
            "unsupported push wire version {}",
            buf[0]
        )));
    }
    let device_id = hex_encode(&buf[1..17]);
    let count = u16::from_be_bytes([buf[17], buf[18]]) as usize;
    if count == 0 || count > MAX_BATCHES_PER_PUSH {
        return Err(RelayError::WireFormat(format!(
            "batch count {count} out of bounds"
        )));
    }
    let mut offset = 19usize;
    let mut batches = Vec::with_capacity(count);
    for i in 0..count {
        if offset + 20 > buf.len() {
            return Err(RelayError::WireFormat(format!(
                "truncated batch header at index {i}"
            )));
        }
        let mut uuid_bytes = [0u8; 16];
        uuid_bytes.copy_from_slice(&buf[offset..offset + 16]);
        let batch_id = Uuid::from_bytes(uuid_bytes).to_string();
        offset += 16;
        let payload_len = u32::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        offset += 4;
        if payload_len < MIN_BATCH_PAYLOAD_BYTES {
            return Err(RelayError::WireFormat(format!(
                "batch {i} payload length {payload_len} below minimum {MIN_BATCH_PAYLOAD_BYTES}"
            )));
        }
        if payload_len > MAX_BATCH_PAYLOAD_BYTES {
            return Err(RelayError::PermanentClientError {
                status: 413,
                message: format!(
                    "batch {i} payload length {payload_len} exceeds {MAX_BATCH_PAYLOAD_BYTES}"
                ),
            });
        }
        if offset + payload_len > buf.len() {
            return Err(RelayError::WireFormat(format!(
                "truncated batch payload at index {i}"
            )));
        }
        let payload = buf[offset..offset + payload_len].to_vec();
        offset += payload_len;
        batches.push(PushBatchItem { batch_id, payload });
    }
    if offset != buf.len() {
        return Err(RelayError::WireFormat(format!(
            "trailing {} bytes in push frame",
            buf.len() - offset
        )));
    }
    Ok((device_id, batches))
}

/// Encodes a binary `GET /pull` response body (used by `InMemoryRelay` and parity tests).
pub fn encode_pull_response(
    header: &PullResponseHeader,
    batches: &[PullBatchItem],
) -> Result<Vec<u8>, RelayError> {
    let hdr_bytes =
        serde_json::to_vec(header).map_err(|e| RelayError::WireFormat(e.to_string()))?;
    let mut total = 4 + hdr_bytes.len();
    for b in batches {
        total = total.saturating_add(44 + b.payload.len());
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(hdr_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(&hdr_bytes);
    for b in batches {
        out.extend_from_slice(&(b.server_seq as u64).to_be_bytes());
        let uuid = Uuid::parse_str(&b.batch_id)
            .map_err(|e| RelayError::WireFormat(format!("invalid pull batch_id: {e}")))?;
        out.extend_from_slice(uuid.as_bytes());
        let orig = hex_decode(&b.origin)
            .filter(|v| v.len() == 16)
            .ok_or_else(|| RelayError::WireFormat("invalid pull origin hex".into()))?;
        out.extend_from_slice(&orig);
        out.extend_from_slice(&(b.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&b.payload);
    }
    Ok(out)
}

/// Decodes `GET /v1/accounts/:id/pull` binary response body:
/// `[4B hdr_len_be][hdr_json]` + batch_count × `[8B server_seq_be][16B batch_id][16B origin][4B payload_len_be][payload]`.
pub fn decode_pull_response(buf: &[u8]) -> Result<PullResponse, RelayError> {
    if buf.len() < 4 {
        return Err(RelayError::WireFormat(
            "pull response shorter than 4-byte header length".into(),
        ));
    }
    let hdr_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if 4 + hdr_len > buf.len() {
        return Err(RelayError::WireFormat(
            "truncated pull response header JSON".into(),
        ));
    }
    let header: PullResponseHeader = serde_json::from_slice(&buf[4..4 + hdr_len])
        .map_err(|e| RelayError::WireFormat(format!("invalid pull header JSON: {e}")))?;
    if header.batch_count > MAX_BATCHES_PER_PULL {
        return Err(RelayError::WireFormat(format!(
            "pull response batch_count {} exceeds max {}",
            header.batch_count, MAX_BATCHES_PER_PULL
        )));
    }
    let mut offset = 4 + hdr_len;
    let mut batches = Vec::with_capacity(header.batch_count);
    for i in 0..header.batch_count {
        if offset + 44 > buf.len() {
            return Err(RelayError::WireFormat(format!(
                "truncated pull batch header at index {i}"
            )));
        }
        let server_seq = u64::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]) as i64;
        offset += 8;
        let mut uuid_bytes = [0u8; 16];
        uuid_bytes.copy_from_slice(&buf[offset..offset + 16]);
        let batch_id = Uuid::from_bytes(uuid_bytes).to_string();
        offset += 16;
        let origin = hex_encode(&buf[offset..offset + 16]);
        offset += 16;
        let payload_len = u32::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        offset += 4;
        if offset + payload_len > buf.len() {
            return Err(RelayError::WireFormat(format!(
                "truncated pull batch payload at index {i}"
            )));
        }
        let payload = buf[offset..offset + payload_len].to_vec();
        offset += payload_len;
        batches.push(PullBatchItem {
            server_seq,
            batch_id,
            origin,
            payload,
        });
    }
    if offset != buf.len() {
        return Err(RelayError::WireFormat(format!(
            "trailing {} bytes in pull response",
            buf.len() - offset
        )));
    }
    Ok(PullResponse { header, batches })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_push_and_pull_roundtrip_exact_layout() {
        let dev = "0123456789abcdef0123456789abcdef";
        let bid = "01900000-0000-7000-8000-000000000001";
        let payload = vec![0x01; 64];
        let encoded = encode_push_request(
            dev,
            &[PushBatchItem {
                batch_id: bid.into(),
                payload: payload.clone(),
            }],
        )
        .unwrap();
        assert_eq!(encoded.len(), 19 + 20 + 64);
        let (dec_dev, dec_batches) = decode_push_request(&encoded).unwrap();
        assert_eq!(dec_dev, dev);
        assert_eq!(dec_batches.len(), 1);
        assert_eq!(dec_batches[0].batch_id, bid);
        assert_eq!(dec_batches[0].payload, payload);

        let hdr = PullResponseHeader {
            next_cursor: 7,
            next_batch_id: bid.into(),
            head_seq: 10,
            has_more: true,
            min_retained_seq: 1,
            approx_storage_bytes: 1024,
            high_water: false,
            batch_count: 1,
        };
        let pull_bytes = encode_pull_response(
            &hdr,
            &[PullBatchItem {
                server_seq: 7,
                batch_id: bid.into(),
                origin: dev.into(),
                payload: payload.clone(),
            }],
        )
        .unwrap();
        let decoded = decode_pull_response(&pull_bytes).unwrap();
        assert_eq!(decoded.header, hdr);
        assert_eq!(decoded.batches.len(), 1);
        assert_eq!(decoded.batches[0].server_seq, 7);
        assert_eq!(decoded.batches[0].origin, dev);
        assert_eq!(decoded.batches[0].payload, payload);
    }
}
