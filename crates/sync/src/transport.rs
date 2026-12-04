//! Relay transport abstraction: production `HttpWsTransport` (`reqwest` + `tokio-tungstenite`
//! WS Hibernation) and full-fidelity `InMemoryRelay` / `InMemoryTransport` for deterministic
//! multi-device convergence & adversarial testing.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use sha2::{Digest, Sha256};
use superapp_storage::sync_meta::{hex_encode, sha256_bytes};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::protocol::{
    MAX_KEYCHECK_BYTES, MAX_PULL_BODY_BYTES, PullBatchItem, PullResponse, PullResponseHeader,
    PushAckItem, PushBatchItem, PushResponse, RelayError, WsClientMsg, WsServerMsg,
    decode_pull_response, decode_push_request, encode_pull_response, encode_push_request,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsEvent {
    HeadAdvanced {
        head_seq: i64,
        origin: Option<String>,
    },
    ResetRequired {
        head_seq: i64,
    },
    Disconnected(String),
}

/// Abstract sync relay transport (HTTP binary push/pull + WebSocket push notifications).
pub trait SyncTransport: Send + Sync + 'static {
    fn get_keycheck<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, RelayError>>;

    #[allow(clippy::too_many_arguments)]
    fn put_keycheck<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
        sentinel_bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), RelayError>>;

    #[allow(clippy::too_many_arguments)]
    fn push<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        batches: Vec<PushBatchItem>,
    ) -> BoxFuture<'a, Result<PushResponse, RelayError>>;

    #[allow(clippy::too_many_arguments)]
    fn pull<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        since: i64,
        since_batch_id: &'a str,
        limit: usize,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<PullResponse, RelayError>>;

    fn delete_account<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), RelayError>>;

    #[allow(clippy::too_many_arguments)]
    fn connect_ws<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        since: i64,
        since_batch_id: &'a str,
    ) -> BoxFuture<'a, Result<mpsc::UnboundedReceiver<WsEvent>, RelayError>>;
}

// =============================================================================
// Production HTTP + WebSocket Transport (`reqwest` + `tokio-tungstenite`)
// =============================================================================

pub struct HttpWsTransport {
    client: reqwest::Client,
}

impl Default for HttpWsTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpWsTransport {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("superapp-sync/1")
            .build()
            .expect("reqwest client builder with rustls-tls-webpki-roots");
        Self { client }
    }

    fn apply_auth_headers(
        builder: reqwest::RequestBuilder,
        auth_token: &str,
        relay_access_token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let b = builder.header("authorization", format!("Bearer {auth_token}"));
        if let Some(tok) = relay_access_token.filter(|s| !s.is_empty()) {
            b.header("x-superapp-relay-token", tok)
        } else {
            b
        }
    }
}

const MAX_HTTP_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_PUSH_RESPONSE_JSON_BYTES: usize = 256 * 1024;
const MAX_PULL_HTTP_BODY_BYTES: usize = MAX_PULL_BODY_BYTES + 64 * 1024;

/// Streams an HTTP response body into memory while enforcing a hard byte cap BEFORE buffering
/// (protecting against malicious/compromised relays or gzip decompression bombs).
async fn read_response_bytes_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, RelayError> {
    if let Some(len) = resp.content_length()
        && (len as usize) > max_bytes
    {
        return Err(RelayError::WireFormat(format!(
            "relay response content-length {len} exceeds {max_bytes}-byte cap"
        )));
    }
    let initial_cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes).min(64 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| RelayError::Network(e.to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(RelayError::WireFormat(format!(
                "relay response body exceeds {max_bytes}-byte cap"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn parse_http_error(resp: reqwest::Response) -> RelayError {
    let status = resp.status().as_u16();
    let body_bytes = read_response_bytes_bounded(resp, MAX_HTTP_ERROR_BODY_BYTES)
        .await
        .unwrap_or_default();
    let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
    let json = serde_json::from_str::<Value>(&body_text).ok();
    let err_code = json
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let detail = json
        .as_ref()
        .and_then(|v| v.get("detail").or_else(|| v.get("error")))
        .and_then(Value::as_str)
        .unwrap_or(body_text.as_str())
        .to_string();

    match status {
        401 | 403 => RelayError::Unauthorized {
            status,
            message: detail,
        },
        409 => {
            if err_code == "cursor_diverged" {
                let head_seq = json
                    .as_ref()
                    .and_then(|v| v.get("head_seq"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                RelayError::CursorDiverged { head_seq }
            } else {
                RelayError::KeycheckConflict(detail)
            }
        }
        410 => match err_code {
            "account_retired" => RelayError::AccountRetired,
            "snapshot_required" => {
                let snapshot_seq = json
                    .as_ref()
                    .and_then(|v| v.get("snapshot_seq"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                RelayError::SnapshotRequired { snapshot_seq }
            }
            _ => RelayError::ServerError {
                status,
                message: detail,
            },
        },
        507 => RelayError::StorageQuotaExceeded(detail),
        400 | 404 | 413 | 422 => RelayError::PermanentClientError {
            status,
            message: detail,
        },
        _ => RelayError::ServerError {
            status,
            message: detail,
        },
    }
}

impl SyncTransport for HttpWsTransport {
    fn get_keycheck<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, RelayError>> {
        Box::pin(async move {
            let url = format!("{relay_url}/v1/accounts/{account_id}/keycheck");
            let req = Self::apply_auth_headers(self.client.get(&url), auth_token, relay_access_token);
            let resp = req
                .send()
                .await
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if resp.status().as_u16() == 404 {
                return Ok(None);
            }
            if !resp.status().is_success() {
                return Err(parse_http_error(resp).await);
            }
            let bytes = read_response_bytes_bounded(resp, MAX_KEYCHECK_BYTES).await?;
            Ok(Some(bytes))
        })
    }

    fn put_keycheck<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
        sentinel_bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), RelayError>> {
        Box::pin(async move {
            let url = format!("{relay_url}/v1/accounts/{account_id}/keycheck");
            let req = Self::apply_auth_headers(
                self.client
                    .put(&url)
                    .header("content-type", "application/octet-stream")
                    .header("x-superapp-admin-token", admin_token)
                    .body(sentinel_bytes),
                auth_token,
                relay_access_token,
            );
            let resp = req
                .send()
                .await
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(parse_http_error(resp).await);
            }
            Ok(())
        })
    }

    fn push<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        batches: Vec<PushBatchItem>,
    ) -> BoxFuture<'a, Result<PushResponse, RelayError>> {
        Box::pin(async move {
            let body = encode_push_request(device_id, &batches)?;
            let url = format!("{relay_url}/v1/accounts/{account_id}/push");
            let req = Self::apply_auth_headers(
                self.client
                    .post(&url)
                    .header("content-type", "application/octet-stream")
                    .body(body),
                auth_token,
                relay_access_token,
            );
            let resp = req
                .send()
                .await
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(parse_http_error(resp).await);
            }
            let bytes = read_response_bytes_bounded(resp, MAX_PUSH_RESPONSE_JSON_BYTES).await?;
            serde_json::from_slice::<PushResponse>(&bytes)
                .map_err(|e| RelayError::WireFormat(format!("invalid push response JSON: {e}")))
        })
    }

    fn pull<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        since: i64,
        since_batch_id: &'a str,
        limit: usize,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<PullResponse, RelayError>> {
        Box::pin(async move {
            let capped_bytes = max_bytes.min(MAX_PULL_BODY_BYTES);
            let url = format!(
                "{relay_url}/v1/accounts/{account_id}/pull?since={since}&since_batch_id={since_batch_id}&limit={limit}&max_bytes={capped_bytes}"
            );
            let req = Self::apply_auth_headers(self.client.get(&url), auth_token, relay_access_token);
            let resp = req
                .send()
                .await
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(parse_http_error(resp).await);
            }
            let bytes = read_response_bytes_bounded(resp, MAX_PULL_HTTP_BODY_BYTES).await?;
            decode_pull_response(&bytes)
        })
    }

    fn delete_account<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), RelayError>> {
        Box::pin(async move {
            let url = format!("{relay_url}/v1/accounts/{account_id}");
            let req = Self::apply_auth_headers(
                self.client
                    .delete(&url)
                    .header("x-superapp-admin-token", admin_token),
                auth_token,
                relay_access_token,
            );
            let resp = req
                .send()
                .await
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(parse_http_error(resp).await);
            }
            Ok(())
        })
    }

    fn connect_ws<'a>(
        &'a self,
        relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        since: i64,
        since_batch_id: &'a str,
    ) -> BoxFuture<'a, Result<mpsc::UnboundedReceiver<WsEvent>, RelayError>> {
        let ws_url = if let Some(rest) = relay_url.strip_prefix("https://") {
            format!("wss://{rest}/v1/accounts/{account_id}/ws")
        } else if let Some(rest) = relay_url.strip_prefix("http://") {
            format!("ws://{rest}/v1/accounts/{account_id}/ws")
        } else {
            return Box::pin(async {
                Err(RelayError::Network("invalid relay URL scheme for WS".into()))
            });
        };
        let auth_header = format!("Bearer {auth_token}");
        let relay_tok = relay_access_token.map(str::to_string);
        let hello = WsClientMsg::Hello {
            device_id: device_id.to_string(),
            since,
            since_batch_id: since_batch_id.to_string(),
        };

        Box::pin(async move {
            let mut request = ws_url
                .into_client_request()
                .map_err(|e| RelayError::Network(format!("invalid WS request: {e}")))?;
            request.headers_mut().insert(
                "authorization",
                HeaderValue::from_str(&auth_header)
                    .map_err(|e| RelayError::Network(e.to_string()))?,
            );
            if let Some(tok) = relay_tok.as_deref().filter(|s| !s.is_empty()) {
                request.headers_mut().insert(
                    "x-superapp-relay-token",
                    HeaderValue::from_str(tok).map_err(|e| RelayError::Network(e.to_string()))?,
                );
            }

            let (ws_stream, _) = tokio_tungstenite::connect_async(request)
                .await
                .map_err(|e| RelayError::Network(format!("WS connect failed: {e}")))?;
            let (mut write, mut read) = ws_stream.split();

            let hello_json = serde_json::to_string(&hello)
                .map_err(|e| RelayError::WireFormat(e.to_string()))?;
            write
                .send(WsMessage::Text(hello_json.into()))
                .await
                .map_err(|e| RelayError::Network(format!("WS hello failed: {e}")))?;

            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
                ping_interval.tick().await;
                loop {
                    tokio::select! {
                        _ = ping_interval.tick() => {
                            if tx.is_closed() {
                                let _ = write.close().await;
                                break;
                            }
                            // Plain text `"ping"` triggers Cloudflare DO auto-response `"pong"` at $0 wake cost!
                            if write.send(WsMessage::Text("ping".into())).await.is_err() {
                                let _ = tx.send(WsEvent::Disconnected("keepalive send failed".into()));
                                break;
                            }
                        }
                        msg = read.next() => {
                            match msg {
                                Some(Ok(WsMessage::Text(txt))) => {
                                    if txt.as_str() == "pong" {
                                        continue;
                                    }
                                    if let Ok(parsed) = serde_json::from_str::<WsServerMsg>(&txt) {
                                        let ev = match parsed {
                                            WsServerMsg::Head { head_seq, origin } => WsEvent::HeadAdvanced { head_seq, origin },
                                            WsServerMsg::ResetRequired { head_seq } => WsEvent::ResetRequired { head_seq },
                                            WsServerMsg::Error { error } => WsEvent::Disconnected(error),
                                        };
                                        if tx.send(ev).is_err() {
                                            let _ = write.close().await;
                                            break;
                                        }
                                    }
                                }
                                Some(Ok(WsMessage::Close(_))) | None => {
                                    let _ = tx.send(WsEvent::Disconnected("closed".into()));
                                    break;
                                }
                                Some(Err(e)) => {
                                    let _ = tx.send(WsEvent::Disconnected(e.to_string()));
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            });

            Ok(rx)
        })
    }
}

// =============================================================================
// Full-Fidelity In-Memory Relay & Transport (Deterministic Convergence Tests)
// =============================================================================

#[derive(Clone, Debug)]
struct MemBatch {
    server_seq: i64,
    batch_id: String,
    origin: String,
    payload: Vec<u8>,
}

struct MemAccount {
    keycheck: Option<Vec<u8>>,
    admin_token_sha256: Option<[u8; 32]>,
    retired_ms: Option<i64>,
    next_seq: i64,
    min_retained_seq: i64,
    batches: Vec<MemBatch>,
    quota_bytes: u64,
    ws_tx: broadcast::Sender<(i64, Option<String>)>,
}

impl MemAccount {
    fn new() -> Self {
        let (ws_tx, _) = broadcast::channel(64);
        Self {
            keycheck: None,
            admin_token_sha256: None,
            retired_ms: None,
            next_seq: 1,
            min_retained_seq: 1,
            batches: Vec::new(),
            quota_bytes: 1_073_741_824,
            ws_tx,
        }
    }

    fn head_seq(&self) -> i64 {
        self.batches.last().map(|b| b.server_seq).unwrap_or(0)
    }

    fn approx_storage_bytes(&self) -> u64 {
        self.batches
            .iter()
            .map(|b| (b.payload.len() + 64) as u64)
            .sum()
    }
}

struct MemRelayInner {
    required_relay_token: Option<String>,
    accounts: HashMap<String, MemAccount>,
    offline: bool,
    push_delay_ms: u64,
    forced_push_error: Option<(u16, String)>,
    fail_next_delete: Option<String>,
    fail_next_push_network: Option<String>,
    rejected_batch_ids: std::collections::HashSet<String>,
}

/// Shared in-memory relay mirroring `workers/sync-relay/src/account_do.ts` semantics
/// (self-authenticating `account_id`, immutable `keycheck`, `410 account_retired` tombstone,
/// `409 cursor_diverged`, `507` quota, binary framing roundtrip, WS notifications, and
/// fault-injection hooks for adversarial tests).
#[derive(Clone)]
pub struct InMemoryRelay {
    inner: Arc<Mutex<MemRelayInner>>,
}

impl Default for InMemoryRelay {
    fn default() -> Self {
        Self::new(None)
    }
}

impl InMemoryRelay {
    pub fn new(required_relay_token: Option<String>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(MemRelayInner {
                required_relay_token,
                accounts: HashMap::new(),
                offline: false,
                push_delay_ms: 0,
                forced_push_error: None,
                fail_next_delete: None,
                fail_next_push_network: None,
                rejected_batch_ids: std::collections::HashSet::new(),
            })),
        }
    }

    pub fn transport(&self) -> InMemoryTransport {
        InMemoryTransport {
            relay: self.clone(),
        }
    }

    pub fn set_offline(&self, offline: bool) {
        self.inner.lock().unwrap().offline = offline;
    }

    pub fn set_push_delay_ms(&self, ms: u64) {
        self.inner.lock().unwrap().push_delay_ms = ms;
    }

    pub fn set_forced_push_error(&self, err: Option<(u16, String)>) {
        self.inner.lock().unwrap().forced_push_error = err;
    }

    pub fn set_fail_next_delete(&self, msg: Option<String>) {
        self.inner.lock().unwrap().fail_next_delete = msg;
    }

    pub fn set_fail_next_push_network(&self, msg: Option<String>) {
        self.inner.lock().unwrap().fail_next_push_network = msg;
    }

    pub fn reject_batch_id_with_4xx(&self, batch_id: String) {
        self.inner.lock().unwrap().rejected_batch_ids.insert(batch_id);
    }

    pub fn has_keycheck(&self, account_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .accounts
            .get(account_id)
            .is_some_and(|a| a.keycheck.is_some())
    }

    pub fn set_quota_bytes(&self, account_id: &str, quota_bytes: u64) {
        let mut g = self.inner.lock().unwrap();
        let acct = g
            .accounts
            .entry(account_id.to_string())
            .or_insert_with(MemAccount::new);
        acct.quota_bytes = quota_bytes;
    }

    /// Simulates a Cloudflare Durable Object PITR rollback / log reset retaining batches <= `keep_up_to_seq`.
    pub fn simulate_pitr_rollback(&self, account_id: &str, keep_up_to_seq: i64) {
        let mut g = self.inner.lock().unwrap();
        if let Some(acct) = g.accounts.get_mut(account_id) {
            acct.batches.retain(|b| b.server_seq <= keep_up_to_seq);
            acct.next_seq = acct.head_seq() + 1;
        }
    }

    /// Simulates a relay tampering with the stored keycheck sentinel.
    pub fn simulate_tamper_keycheck(&self, account_id: &str, new_bytes: Option<Vec<u8>>) {
        let mut g = self.inner.lock().unwrap();
        if let Some(acct) = g.accounts.get_mut(account_id) {
            acct.keycheck = new_bytes;
        }
    }

    /// Corrupts one stored batch's ciphertext on the relay (for single-batch quarantine tests).
    pub fn simulate_corrupt_batch(&self, account_id: &str, server_seq: i64) {
        let mut g = self.inner.lock().unwrap();
        if let Some(acct) = g.accounts.get_mut(account_id)
            && let Some(b) = acct.batches.iter_mut().find(|b| b.server_seq == server_seq)
            && let Some(last) = b.payload.last_mut()
        {
            *last ^= 0xFF;
        }
    }

    /// Returns total batch count currently stored on relay for `account_id`.
    pub fn batch_count(&self, account_id: &str) -> usize {
        self.inner
            .lock()
            .unwrap()
            .accounts
            .get(account_id)
            .map(|a| a.batches.len())
            .unwrap_or(0)
    }

    pub fn is_retired(&self, account_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .accounts
            .get(account_id)
            .is_some_and(|a| a.retired_ms.is_some())
    }

    fn check_auth(
        g: &MemRelayInner,
        account_id: &str,
        auth_token: &str,
        relay_access_token: Option<&str>,
    ) -> Result<(), RelayError> {
        if g.offline {
            return Err(RelayError::Network("simulated offline relay".into()));
        }
        if let Some(ref req_tok) = g.required_relay_token
            && relay_access_token != Some(req_tok.as_str())
        {
            return Err(RelayError::Unauthorized {
                status: 403,
                message: "invalid X-Superapp-Relay-Token".into(),
            });
        }
        let mut hasher = Sha256::new();
        hasher.update(b"superapp-do-v1:");
        hasher.update(auth_token.as_bytes());
        let expected_id = hex_encode(&hasher.finalize()[..16]);
        if expected_id != account_id {
            return Err(RelayError::Unauthorized {
                status: 403,
                message: "auth_token does not match account_id".into(),
            });
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct InMemoryTransport {
    relay: InMemoryRelay,
}

impl SyncTransport for InMemoryTransport {
    fn get_keycheck<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, RelayError>> {
        Box::pin(async move {
            let g = self.relay.inner.lock().unwrap();
            InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
            let Some(acct) = g.accounts.get(account_id) else {
                return Ok(None);
            };
            if acct.retired_ms.is_some() {
                return Err(RelayError::AccountRetired);
            }
            Ok(acct.keycheck.clone())
        })
    }

    fn put_keycheck<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
        sentinel_bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), RelayError>> {
        Box::pin(async move {
            let mut g = self.relay.inner.lock().unwrap();
            InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
            if sentinel_bytes.is_empty() || sentinel_bytes.len() > MAX_KEYCHECK_BYTES {
                return Err(RelayError::PermanentClientError {
                    status: 400,
                    message: "invalid keycheck length".into(),
                });
            }
            let admin_hash = sha256_bytes(admin_token.as_bytes());
            let acct = g
                .accounts
                .entry(account_id.to_string())
                .or_insert_with(MemAccount::new);
            if acct.retired_ms.is_some() {
                return Err(RelayError::AccountRetired);
            }
            if let Some(existing_hash) = acct.admin_token_sha256 {
                if existing_hash != admin_hash {
                    return Err(RelayError::KeycheckConflict("admin_token mismatch".into()));
                }
                if acct.keycheck.as_deref() != Some(sentinel_bytes.as_slice()) {
                    return Err(RelayError::KeycheckConflict(
                        "keycheck already initialized with different sentinel".into(),
                    ));
                }
                return Ok(());
            }
            acct.admin_token_sha256 = Some(admin_hash);
            acct.keycheck = Some(sentinel_bytes);
            Ok(())
        })
    }

    fn push<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        batches: Vec<PushBatchItem>,
    ) -> BoxFuture<'a, Result<PushResponse, RelayError>> {
        Box::pin(async move {
            let delay_ms = self.relay.inner.lock().unwrap().push_delay_ms;
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            // Exercise exact binary push codec on every in-memory push!
            let encoded = encode_push_request(device_id, &batches)?;
            let (dec_dev, dec_batches) = decode_push_request(&encoded)?;

            let mut g = self.relay.inner.lock().unwrap();
            InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
            if let Some(msg) = g.fail_next_push_network.take() {
                return Err(RelayError::Network(msg));
            }
            if let Some((status, ref msg)) = g.forced_push_error {
                return Err(RelayError::PermanentClientError {
                    status,
                    message: msg.clone(),
                });
            }
            if dec_batches
                .iter()
                .any(|b| g.rejected_batch_ids.contains(&b.batch_id))
            {
                return Err(RelayError::PermanentClientError {
                    status: 413,
                    message: "simulated offending batch rejected".into(),
                });
            }
            let acct = g
                .accounts
                .entry(account_id.to_string())
                .or_insert_with(MemAccount::new);
            if acct.retired_ms.is_some() {
                return Err(RelayError::AccountRetired);
            }
            let incoming_bytes: u64 = dec_batches
                .iter()
                .map(|b| (b.payload.len() + 64) as u64)
                .sum();
            let cur_bytes = acct.approx_storage_bytes();
            let hard_cap = (acct.quota_bytes as f64 * 0.95) as u64;
            if cur_bytes + incoming_bytes > hard_cap {
                return Err(RelayError::StorageQuotaExceeded(
                    "simulated DO storage quota exceeded".into(),
                ));
            }

            let mut acked = Vec::with_capacity(dec_batches.len());
            for item in dec_batches {
                if let Some(existing) = acct.batches.iter().find(|b| b.batch_id == item.batch_id) {
                    acked.push(PushAckItem {
                        batch_id: existing.batch_id.clone(),
                        server_seq: existing.server_seq,
                    });
                } else {
                    let seq = acct.next_seq;
                    acct.next_seq += 1;
                    acct.batches.push(MemBatch {
                        server_seq: seq,
                        batch_id: item.batch_id.clone(),
                        origin: dec_dev.clone(),
                        payload: item.payload,
                    });
                    acked.push(PushAckItem {
                        batch_id: item.batch_id,
                        server_seq: seq,
                    });
                }
            }
            let head_seq = acct.head_seq();
            let approx_storage_bytes = acct.approx_storage_bytes();
            let high_water = approx_storage_bytes >= (acct.quota_bytes as f64 * 0.70) as u64;
            let _ = acct.ws_tx.send((head_seq, Some(dec_dev)));
            Ok(PushResponse {
                acked,
                head_seq,
                approx_storage_bytes,
                high_water,
            })
        })
    }

    fn pull<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        since: i64,
        since_batch_id: &'a str,
        limit: usize,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<PullResponse, RelayError>> {
        Box::pin(async move {
            let g = self.relay.inner.lock().unwrap();
            InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
            let Some(acct) = g.accounts.get(account_id) else {
                return Ok(PullResponse {
                    header: PullResponseHeader {
                        next_cursor: 0,
                        next_batch_id: String::new(),
                        head_seq: 0,
                        has_more: false,
                        min_retained_seq: 1,
                        approx_storage_bytes: 0,
                        high_water: false,
                        batch_count: 0,
                    },
                    batches: Vec::new(),
                });
            };
            if acct.retired_ms.is_some() {
                return Err(RelayError::AccountRetired);
            }
            let head_seq = acct.head_seq();
            // Continuity check (409)
            if since > head_seq {
                return Err(RelayError::CursorDiverged { head_seq });
            }
            if since > 0 && since >= acct.min_retained_seq {
                let row = acct.batches.iter().find(|b| b.server_seq == since);
                match row {
                    Some(b) if b.batch_id == since_batch_id => {}
                    _ => return Err(RelayError::CursorDiverged { head_seq }),
                }
            }
            // Retention check (410)
            if since < acct.min_retained_seq - 1 {
                return Err(RelayError::SnapshotRequired {
                    snapshot_seq: acct.min_retained_seq - 1,
                });
            }

            let capped_limit = limit.clamp(1, 64);
            let capped_bytes = max_bytes.min(MAX_PULL_BODY_BYTES);
            let mut rows = Vec::new();
            let mut used_bytes = 256usize;
            for b in acct.batches.iter().filter(|b| b.server_seq > since) {
                let row_wire = 44 + b.payload.len();
                if !rows.is_empty()
                    && (rows.len() >= capped_limit || used_bytes + row_wire > capped_bytes)
                {
                    break;
                }
                rows.push(PullBatchItem {
                    server_seq: b.server_seq,
                    batch_id: b.batch_id.clone(),
                    origin: b.origin.clone(),
                    payload: b.payload.clone(),
                });
                used_bytes += row_wire;
            }
            let next_cursor = rows.last().map(|r| r.server_seq).unwrap_or(since);
            let next_batch_id = rows
                .last()
                .map(|r| r.batch_id.clone())
                .unwrap_or_else(|| since_batch_id.to_string());
            let has_more = next_cursor < head_seq;
            let approx_storage_bytes = acct.approx_storage_bytes();
            let high_water = approx_storage_bytes >= (acct.quota_bytes as f64 * 0.70) as u64;
            let hdr = PullResponseHeader {
                next_cursor,
                next_batch_id,
                head_seq,
                has_more,
                min_retained_seq: acct.min_retained_seq,
                approx_storage_bytes,
                high_water,
                batch_count: rows.len(),
            };
            // Exercise exact binary pull codec roundtrip on every test!
            let wire = encode_pull_response(&hdr, &rows)?;
            decode_pull_response(&wire)
        })
    }

    fn delete_account<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        admin_token: &'a str,
        relay_access_token: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), RelayError>> {
        Box::pin(async move {
            let mut g = self.relay.inner.lock().unwrap();
            InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
            if let Some(msg) = g.fail_next_delete.take() {
                return Err(RelayError::Network(msg));
            }
            let Some(acct) = g.accounts.get_mut(account_id) else {
                return Err(RelayError::PermanentClientError {
                    status: 404,
                    message: "account_not_initialized".into(),
                });
            };
            if acct.retired_ms.is_some() {
                return Err(RelayError::AccountRetired);
            }
            let Some(stored_admin_hash) = acct.admin_token_sha256 else {
                return Err(RelayError::PermanentClientError {
                    status: 404,
                    message: "account_not_initialized".into(),
                });
            };
            let admin_hash = sha256_bytes(admin_token.as_bytes());
            if stored_admin_hash != admin_hash {
                return Err(RelayError::Unauthorized {
                    status: 401,
                    message: "invalid X-Superapp-Admin-Token".into(),
                });
            }
            acct.batches.clear();
            acct.next_seq = 1;
            acct.retired_ms = Some(Utc::now().timestamp_millis());
            Ok(())
        })
    }

    fn connect_ws<'a>(
        &'a self,
        _relay_url: &'a str,
        account_id: &'a str,
        auth_token: &'a str,
        relay_access_token: Option<&'a str>,
        device_id: &'a str,
        _since: i64,
        _since_batch_id: &'a str,
    ) -> BoxFuture<'a, Result<mpsc::UnboundedReceiver<WsEvent>, RelayError>> {
        let own_dev = device_id.to_string();
        Box::pin(async move {
            let mut sub = {
                let mut g = self.relay.inner.lock().unwrap();
                InMemoryRelay::check_auth(&g, account_id, auth_token, relay_access_token)?;
                let acct = g
                    .accounts
                    .entry(account_id.to_string())
                    .or_insert_with(MemAccount::new);
                if acct.retired_ms.is_some() {
                    return Err(RelayError::AccountRetired);
                }
                acct.ws_tx.subscribe()
            };
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                while let Ok((head_seq, origin)) = sub.recv().await {
                    if origin.as_deref() == Some(own_dev.as_str()) {
                        continue;
                    }
                    if tx.send(WsEvent::HeadAdvanced { head_seq, origin }).is_err() {
                        break;
                    }
                }
            });
            Ok(rx)
        })
    }
}
