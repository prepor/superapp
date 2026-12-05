//! Guarded local HTTP/1.1 Range media proxy shared by macOS `AVPlayer` and Android `MediaPlayer`.
//!
//! Solves TOCTOU DNS-rebinding, unchecked 30x redirects, proxy bypass, and HLS/DASH playlist
//! subresource SSRF (`docs/RSS_SPEC.md` §5.3):
//! - Binds strictly to `127.0.0.1:0` with a per-process 128-bit random URL path token.
//! - Every upstream request (including `Range: bytes=...` seeks) walks redirects manually (max 5
//!   hops) with `resolve_public_target` DNS pinning + `.no_proxy()` + `.redirect(Policy::none())`
//!   under a single bounded timeout.
//! - Rejects HLS/DASH playlists (`.m3u8`, `.mpd`, `mpegurl`, `dash+xml`) and HTML/JSON/XML bodies
//!   so native OS media frameworks NEVER issue unguarded outbound requests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::Client;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::{Semaphore, watch};
use url::Url;

use crate::html::policy::sanitize_media_url;
#[cfg(feature = "test-harness")]
use crate::images::{MediaHostOverrides, resolve_public_target_with_overrides};
#[cfg(not(feature = "test-harness"))]
use crate::images::resolve_public_target;

const MAX_REDIRECT_HOPS: usize = 5;
const PREFLIGHT_TIMEOUT_SECS: u64 = 20;
const REQUEST_HEADER_TIMEOUT_SECS: u64 = 25;
const STREAM_IO_IDLE_TIMEOUT_SECS: u64 = 20;
const MAX_CONCURRENT_PROXY_REQUESTS: usize = 12;
const MAX_LOCAL_REQ_BYTES: usize = 16 * 1024;
const MAX_REGISTERED_STREAMS: usize = 64;
const MAX_STREAM_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB hard safety cap per request

const MEDIA_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) SuperappRSS/2.0";

struct StreamEntry {
    url: String,
    cancel_tx: watch::Sender<bool>,
}

struct ProxyRegistry {
    by_id: HashMap<String, StreamEntry>,
    order: VecDeque<String>,
    next_id: u64,
}

impl ProxyRegistry {
    fn new() -> Self {
        Self {
            by_id: HashMap::new(),
            order: VecDeque::new(),
            next_id: 1,
        }
    }

    fn insert(&mut self, url: String) -> String {
        let id = format!("s{}", self.next_id);
        self.next_id += 1;
        while self.by_id.len() >= MAX_REGISTERED_STREAMS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.by_id.remove(&oldest) {
                let _ = evicted.cancel_tx.send(true);
            }
        }
        let (cancel_tx, _) = watch::channel(false);
        self.by_id.insert(id.clone(), StreamEntry { url, cancel_tx });
        self.order.push_back(id.clone());
        id
    }

    fn get(&self, id: &str) -> Option<(String, watch::Receiver<bool>)> {
        self.by_id
            .get(id)
            .map(|e| (e.url.clone(), e.cancel_tx.subscribe()))
    }

    fn revoke(&mut self, id: &str) {
        if let Some(entry) = self.by_id.remove(id) {
            let _ = entry.cancel_tx.send(true);
        }
        self.order.retain(|existing| existing != id);
    }
}

pub struct GuardedMediaProxy {
    port: u16,
    token: String,
    registry: Arc<Mutex<ProxyRegistry>>,
    conn_sem: Arc<Semaphore>,
    #[cfg(feature = "test-harness")]
    overrides: Option<MediaHostOverrides>,
    rt: Runtime,
}

static GLOBAL_PROXY: OnceLock<Result<GuardedMediaProxy, String>> = OnceLock::new();

impl GuardedMediaProxy {
    /// Returns the process-wide guarded media proxy (started lazily on first media play).
    #[allow(clippy::redundant_closure)]
    pub fn global() -> Result<&'static Self, String> {
        match GLOBAL_PROXY.get_or_init(|| {
            Self::start_inner(
                Duration::from_secs(STREAM_IO_IDLE_TIMEOUT_SECS),
                MAX_CONCURRENT_PROXY_REQUESTS,
                #[cfg(feature = "test-harness")]
                None,
            )
        }) {
            Ok(p) => Ok(p),
            Err(e) => Err(e.clone()),
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn start_for_test(overrides: Option<MediaHostOverrides>) -> Result<Self, String> {
        Self::start_inner(
            Duration::from_secs(STREAM_IO_IDLE_TIMEOUT_SECS),
            MAX_CONCURRENT_PROXY_REQUESTS,
            overrides,
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn start_for_test_with_limits(
        overrides: Option<MediaHostOverrides>,
        io_idle_timeout: Duration,
        max_concurrent: usize,
    ) -> Result<Self, String> {
        Self::start_inner(io_idle_timeout, max_concurrent, overrides)
    }

    fn start_inner(
        io_idle_timeout: Duration,
        max_concurrent: usize,
        #[cfg(feature = "test-harness")] overrides: Option<MediaHostOverrides>,
    ) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("superapp-media-proxy")
            .enable_all()
            .build()
            .map_err(|e| format!("failed to start media proxy runtime: {e}"))?;

        let token = generate_random_token();
        let registry = Arc::new(Mutex::new(ProxyRegistry::new()));
        let conn_sem = Arc::new(Semaphore::new(max_concurrent.max(1)));

        let listener = rt
            .block_on(TcpListener::bind("127.0.0.1:0"))
            .map_err(|e| format!("failed to bind media proxy loopback: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("failed to query media proxy port: {e}"))?
            .port();

        let token_srv = token.clone();
        let reg_srv = Arc::clone(&registry);
        let sem_srv = Arc::clone(&conn_sem);
        #[cfg(feature = "test-harness")]
        let ov_srv = overrides.clone();

        rt.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((mut stream, _peer)) => {
                        let Ok(permit) = Arc::clone(&sem_srv).try_acquire_owned() else {
                            let _ = write_simple_response(
                                &mut stream,
                                503,
                                "Service Unavailable",
                                "Too many concurrent media streams",
                            )
                            .await;
                            continue;
                        };
                        let tok = token_srv.clone();
                        let reg = Arc::clone(&reg_srv);
                        #[cfg(feature = "test-harness")]
                        let ov = ov_srv.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let _ = handle_local_client(
                                stream,
                                &tok,
                                &reg,
                                io_idle_timeout,
                                #[cfg(feature = "test-harness")]
                                ov.as_ref(),
                            )
                            .await;
                        });
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        });

        Ok(Self {
            port,
            token,
            registry,
            conn_sem,
            #[cfg(feature = "test-harness")]
            overrides,
            rt,
        })
    }

    /// Validates `raw_url` through the SSRF-pinned redirect walker (rejecting private IPs,
    /// redirect SSRF, playlists, and non-media types) and returns a localhost proxy URL safe to
    /// pass to `AVPlayer` or Android `MediaPlayer`.
    pub fn prepare_stream_url_blocking(&self, raw_url: &str) -> Result<String, String> {
        let sanitized = sanitize_media_url(raw_url.trim(), None)
            .ok_or_else(|| "Unsupported or unsafe media URL scheme".to_string())?;
        if is_disallowed_playlist_url(&sanitized) {
            return Err("Adaptive streaming playlists (HLS/DASH) are not supported inline".into());
        }

        #[cfg(feature = "test-harness")]
        let ov = self.overrides.clone();
        let url_for_check = sanitized.clone();

        // Preflight validates DNS, every redirect hop, and Content-Type strictly via our pinned
        // client BEFORE handing anything to AVPlayer / MediaPlayer.
        let (final_url, safe_ct) = self.rt.block_on(async move {
            preflight_media_url(
                &url_for_check,
                #[cfg(feature = "test-harness")]
                ov.as_ref(),
            )
            .await
        })?;

        let ext = infer_safe_media_extension(&final_url, &safe_ct);
        // Store the sanitized pre-redirect URL so expiring signed CDN redirects re-resolve cleanly
        // through our SSRF-pinned walker on subsequent Range requests!
        let stream_id = self
            .registry
            .lock()
            .map_err(|_| "Media proxy registry lock poisoned".to_string())?
            .insert(sanitized);

        Ok(format!(
            "http://127.0.0.1:{}/m/{}/{}{}",
            self.port, self.token, stream_id, ext
        ))
    }

    /// Revokes a previously prepared local proxy URL, immediately cancelling any in-flight
    /// upstream body stream for that player slot.
    pub fn revoke_stream_url(&self, proxy_url: &str) {
        let Ok(parsed) = Url::parse(proxy_url) else {
            return;
        };
        let segs: Vec<&str> = parsed.path().trim_start_matches('/').split('/').collect();
        if segs.len() == 3 && segs[0] == "m" && constant_time_eq(segs[1].as_bytes(), self.token.as_bytes()) {
            let stream_id = segs[2].split('.').next().unwrap_or("");
            if !stream_id.is_empty()
                && let Ok(mut reg) = self.registry.lock()
            {
                reg.revoke(stream_id);
            }
        }
    }

    pub fn available_permits(&self) -> usize {
        self.conn_sem.available_permits()
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

fn infer_safe_media_extension(url: &str, safe_ct: &str) -> &'static str {
    if let Ok(parsed) = Url::parse(url) {
        let path = parsed.path().to_ascii_lowercase();
        for ext in [
            ".mp4", ".m4v", ".mov", ".webm", ".mp3", ".m4a", ".ogg", ".opus", ".wav", ".aac",
            ".flac",
        ] {
            if path.ends_with(ext) {
                return ext;
            }
        }
    }
    match safe_ct {
        "video/mp4" | "application/mp4" => ".mp4",
        "video/quicktime" => ".mov",
        "video/webm" => ".webm",
        "audio/mpeg" => ".mp3",
        "audio/mp4" | "audio/x-m4a" => ".m4a",
        "audio/ogg" | "application/ogg" => ".ogg",
        "audio/wav" | "audio/x-wav" => ".wav",
        "audio/aac" => ".aac",
        "audio/flac" => ".flac",
        _ => "",
    }
}

fn generate_random_token() -> String {
    let mut entropy = [0u8; 32];
    let mut filled = false;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        if f.read_exact(&mut entropy).is_ok() {
            filled = true;
        }
    }
    let mut hasher = Sha256::new();
    if filled {
        hasher.update(entropy);
    }
    hasher.update(std::process::id().to_le_bytes());
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(now_nanos.to_le_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_disallowed_playlist_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return true;
    };
    let path = parsed.path().to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".m3u") || path.ends_with(".mpd")
}

fn validate_media_content_type(ct_raw: Option<&str>) -> Result<String, String> {
    let ct = ct_raw
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_ascii_lowercase();

    if ct.contains("mpegurl") || ct.contains("dash+xml") || ct.contains("f4m") {
        return Err("Adaptive streaming playlists (HLS/DASH) are not supported inline".into());
    }
    if ct.starts_with("video/")
        || ct.starts_with("audio/")
        || ct == "application/octet-stream"
        || ct == "binary/octet-stream"
        || ct == "application/ogg"
        || ct == "application/mp4"
    {
        return Ok(ct);
    }
    Err(format!("Unsupported media content-type '{ct}'"))
}

fn sanitize_range_header(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("bytes=") || trimmed.len() > 128 {
        return None;
    }
    if trimmed[6..]
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b',' | b' '))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

async fn preflight_media_url(
    raw_url: &str,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<(String, String), String> {
    // Try a pinned Range `bytes=0-0` GET first (widely supported by CDNs/S3 where HEAD may 405),
    // strictly under one overall 20s timeout.
    let res = tokio::time::timeout(
        Duration::from_secs(PREFLIGHT_TIMEOUT_SECS),
        fetch_pinned_media(
            raw_url,
            "GET",
            Some("bytes=0-0"),
            #[cfg(feature = "test-harness")]
            overrides,
        ),
    )
    .await
    .map_err(|_| "Media preflight timed out".to_string())??;

    let final_url = res.0;
    let resp = res.1;
    let status = resp.status().as_u16();
    if status != 200 && status != 206 {
        return Err(format!("Media server returned HTTP {status}"));
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let safe_ct = validate_media_content_type(ct)?;
    if is_disallowed_playlist_url(&final_url) {
        return Err("Adaptive streaming playlists (HLS/DASH) are not supported inline".into());
    }
    Ok((final_url, safe_ct))
}

async fn fetch_pinned_media(
    start_url: &str,
    method: &str,
    range_header: Option<&str>,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<(String, reqwest::Response), String> {
    let deadline = Instant::now() + Duration::from_secs(REQUEST_HEADER_TIMEOUT_SECS);
    let mut current_url = start_url.to_string();

    for hop in 0..=MAX_REDIRECT_HOPS {
        if is_disallowed_playlist_url(&current_url) {
            return Err("Adaptive streaming playlists (HLS/DASH) are not supported inline".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Media fetch timed out".into());
        }

        let (parsed, host, addrs) = {
            #[cfg(feature = "test-harness")]
            let fut = resolve_public_target_with_overrides(&current_url, overrides);
            #[cfg(not(feature = "test-harness"))]
            let fut = resolve_public_target(&current_url);
            tokio::time::timeout(remaining, fut)
                .await
                .map_err(|_| "Media DNS lookup timed out".to_string())??
        };

        let rem_req = deadline.saturating_duration_since(Instant::now());
        if rem_req.is_zero() {
            return Err("Media fetch timed out".into());
        }

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(rem_req.min(Duration::from_secs(10)))
            .user_agent(MEDIA_USER_AGENT)
            .resolve_to_addrs(&host, &addrs)
            .build()
            .map_err(|e| format!("media HTTP client error: {e}"))?;

        let mut req = if method.eq_ignore_ascii_case("HEAD") {
            client.head(parsed.clone())
        } else {
            client.get(parsed.clone())
        };
        if let Some(rng) = range_header {
            req = req.header(reqwest::header::RANGE, rng);
        }

        let resp = tokio::time::timeout(rem_req, req.send())
            .await
            .map_err(|_| "Media request timed out".to_string())?
            .map_err(|e| format!("Media network error: {e}"))?;

        if resp.status().is_redirection() {
            if hop >= MAX_REDIRECT_HOPS {
                return Err("Too many media redirects".into());
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect missing Location header".to_string())?;
            let next = parsed
                .join(loc.trim())
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            current_url = sanitize_media_url(next.as_str(), None)
                .ok_or_else(|| "Blocked unsafe media redirect target".to_string())?;
            continue;
        }

        return Ok((current_url, resp));
    }

    Err("Too many media redirects".into())
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn wait_downstream_closed(rx_sock: &mut tokio::net::tcp::OwnedReadHalf) {
    let mut drain = [0u8; 32];
    loop {
        match rx_sock.read(&mut drain).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

async fn handle_local_client(
    mut stream: TcpStream,
    expected_token: &str,
    registry: &Arc<Mutex<ProxyRegistry>>,
    io_idle_timeout: Duration,
    #[cfg(feature = "test-harness")] overrides: Option<&MediaHostOverrides>,
) -> Result<(), String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp))
            .await
            .map_err(|_| "local client read timeout".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_LOCAL_REQ_BYTES {
            write_simple_response(&mut stream, 431, "Request Header Fields Too Large", "Too large")
                .await;
            return Ok(());
        }
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.lines();
    let Some(req_line) = lines.next() else {
        write_simple_response(&mut stream, 400, "Bad Request", "Bad request").await;
        return Ok(());
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    if !matches!(method, "GET" | "HEAD") {
        write_simple_response(&mut stream, 405, "Method Not Allowed", "Method not allowed").await;
        return Ok(());
    }

    // Parse `/m/<token>/<stream_id>[.ext]` (ignoring any trailing query string).
    let path_only = raw_path.split('?').next().unwrap_or("");
    let segs: Vec<&str> = path_only.trim_start_matches('/').split('/').collect();
    if segs.len() != 3 || segs[0] != "m" || !constant_time_eq(segs[1].as_bytes(), expected_token.as_bytes())
    {
        write_simple_response(&mut stream, 403, "Forbidden", "Forbidden").await;
        return Ok(());
    }
    let stream_id = segs[2].split('.').next().unwrap_or("");
    let Some((upstream_url, mut cancel_rx)) = registry.lock().ok().and_then(|r| r.get(stream_id)) else {
        write_simple_response(&mut stream, 404, "Not Found", "Unknown stream").await;
        return Ok(());
    };

    let mut range_header = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range_header = sanitize_range_header(v);
        }
    }

    let (mut rx_sock, mut tx_sock) = stream.into_split();

    let upstream_res = tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx) => return Ok(()),
        _ = wait_downstream_closed(&mut rx_sock) => return Ok(()),
        res = fetch_pinned_media(
            &upstream_url,
            method,
            range_header.as_deref(),
            #[cfg(feature = "test-harness")]
            overrides,
        ) => res,
    };

    let (_, mut resp) = match upstream_res {
        Ok(v) => v,
        Err(err) => {
            let body = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                err.len()
            );
            let _ = tokio::time::timeout(io_idle_timeout, tx_sock.write_all(body.as_bytes())).await;
            return Ok(());
        }
    };

    let status = resp.status();
    let ct_raw = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let safe_ct = match validate_media_content_type(ct_raw.as_deref()) {
        Ok(ct) => ct,
        Err(err) => {
            let body = format!(
                "HTTP/1.1 415 Unsupported Media Type\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                err.len()
            );
            let _ = tokio::time::timeout(io_idle_timeout, tx_sock.write_all(body.as_bytes())).await;
            return Ok(());
        }
    };

    let mut out_headers = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("OK"),
        safe_ct,
    );
    if let Some(cl) = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && cl.trim().bytes().all(|b| b.is_ascii_digit())
    {
        out_headers.push_str(&format!("Content-Length: {}\r\n", cl.trim()));
    }
    if let Some(cr) = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        && !cr.contains('\r')
        && !cr.contains('\n')
    {
        out_headers.push_str(&format!("Content-Range: {}\r\n", cr.trim()));
    }
    let accept_ranges = resp
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.contains('\r') && !v.contains('\n'))
        .unwrap_or("bytes");
    out_headers.push_str(&format!("Accept-Ranges: {}\r\n\r\n", accept_ranges.trim()));

    if !matches!(
        tokio::time::timeout(io_idle_timeout, tx_sock.write_all(out_headers.as_bytes())).await,
        Ok(Ok(()))
    ) {
        return Ok(());
    }
    if method == "HEAD" {
        let _ = tokio::time::timeout(io_idle_timeout, tx_sock.flush()).await;
        return Ok(());
    }

    let mut total_sent = 0u64;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => break,
            _ = wait_downstream_closed(&mut rx_sock) => break,
            res = tokio::time::timeout(io_idle_timeout, resp.chunk()) => match res {
                Ok(Ok(Some(c))) => c,
                _ => break,
            }
        };
        total_sent = total_sent.saturating_add(chunk.len() as u64);
        if total_sent > MAX_STREAM_BYTES {
            break;
        }
        let wrote = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => false,
            res = tokio::time::timeout(io_idle_timeout, tx_sock.write_all(&chunk)) => matches!(res, Ok(Ok(()))),
        };
        if !wrote {
            break;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), tx_sock.flush()).await;
    Ok(())
}

async fn write_simple_response(stream: &mut TcpStream, code: u16, reason: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

#[cfg(all(test, feature = "test-harness"))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener as StdTcpListener;

    fn spawn_media_test_server() -> (u16, std::thread::JoinHandle<()>) {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let payload = b"0123456789ABCDEF";
            for _ in 0..8 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let has_range = req.lines().any(|l| l.to_ascii_lowercase().starts_with("range:"));
                match path {
                    "/clip.mp4" => {
                        if has_range && req.contains("bytes=0-0") {
                            let resp = "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/16\r\nContent-Length: 1\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n0";
                            let _ = s.write_all(resp.as_bytes());
                        } else if has_range && req.contains("bytes=4-7") {
                            let resp = "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 4-7/16\r\nContent-Length: 4\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n4567";
                            let _ = s.write_all(resp.as_bytes());
                        } else {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                payload.len()
                            );
                            let _ = s.write_all(resp.as_bytes());
                            let _ = s.write_all(payload);
                        }
                    }
                    "/ssrf-redirect.mp4" => {
                        let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = s.write_all(resp.as_bytes());
                    }
                    "/playlist.mp4" => {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: 7\r\nConnection: close\r\n\r\n#EXTM3U";
                        let _ = s.write_all(resp.as_bytes());
                    }
                    _ => {
                        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = s.write_all(resp.as_bytes());
                    }
                }
            }
        });
        (port, handle)
    }

    #[test]
    fn guarded_media_proxy_streams_ranges_and_blocks_ssrf_redirects_and_hls() {
        let (port, _srv) = spawn_media_test_server();
        let mut overrides = MediaHostOverrides::default();
        overrides.map.insert(
            ("http".into(), "cdn.example".into(), 80),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        );
        let proxy = GuardedMediaProxy::start_for_test(Some(overrides)).unwrap();

        // 1. Valid mp4 streams through local proxy with exact Range support.
        let local_url = proxy
            .prepare_stream_url_blocking("http://cdn.example/clip.mp4")
            .expect("valid mp4 should register");
        assert!(local_url.starts_with(&format!("http://127.0.0.1:{}/m/", proxy.port())));

        // Verify Range request `bytes=4-7` returns exact slice `4567`!
        let parsed = Url::parse(&local_url).unwrap();
        let mut sock =
            std::net::TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=4-7\r\nConnection: close\r\n\r\n",
            parsed.path()
        );
        sock.write_all(req.as_bytes()).unwrap();
        let mut raw_resp = String::new();
        sock.read_to_string(&mut raw_resp).unwrap();
        assert!(raw_resp.contains("206 Partial Content"), "resp={raw_resp}");
        assert!(raw_resp.ends_with("4567"), "resp={raw_resp}");

        // 2. Wrong token gets 403 Forbidden!
        let mut sock2 =
            std::net::TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        sock2
            .write_all(b"GET /m/wrongtoken/s1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut bad_resp = String::new();
        sock2.read_to_string(&mut bad_resp).unwrap();
        assert!(bad_resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={bad_resp}");

        // 3. 302 redirect to loopback 127.0.0.1 is strictly BLOCKED!
        let ssrf_res = proxy.prepare_stream_url_blocking("http://cdn.example/ssrf-redirect.mp4");
        assert!(ssrf_res.is_err(), "302 redirect to 127.0.0.1 must fail");

        // 4. HLS playlist (.m3u8 extension OR mpegurl Content-Type) is strictly BLOCKED!
        assert!(proxy.prepare_stream_url_blocking("http://cdn.example/live.m3u8").is_err());
        assert!(proxy.prepare_stream_url_blocking("http://cdn.example/playlist.mp4").is_err());
    }

    #[test]
    fn headers_then_stall_cancels_on_disconnect_and_enforces_idle_timeout_and_concurrency_cap() {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = std::thread::spawn(move || {
            for _ in 0..10 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                std::thread::spawn(move || {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.contains("bytes=0-0") {
                        // Preflight succeeds immediately.
                        let _ = s.write_all(
                            b"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/1024\r\nContent-Length: 1\r\nConnection: close\r\n\r\n0",
                        );
                    } else {
                        // Playback request sends 200 OK headers then stalls body forever!
                        let _ = s.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n",
                        );
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_secs(10));
                    }
                });
            }
        });

        let mut overrides = MediaHostOverrides::default();
        overrides.map.insert(
            ("http".into(), "stall.example".into(), 80),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        );
        // Use a short 250ms idle timeout and concurrency cap of 2 to test both deterministically.
        let proxy = GuardedMediaProxy::start_for_test_with_limits(
            Some(overrides),
            Duration::from_millis(250),
            2,
        )
        .unwrap();

        let local_url = proxy
            .prepare_stream_url_blocking("http://stall.example/slow.mp4")
            .unwrap();
        assert!(local_url.ends_with(".mp4"), "proxy URL should preserve safe extension: {local_url}");
        let path = Url::parse(&local_url).unwrap().path().to_string();

        // 1. Downstream disconnect immediately cancels stalled upstream read & releases permit!
        {
            let mut client = std::net::TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
            let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
            client.write_all(req.as_bytes()).unwrap();
            let mut hdr = [0u8; 64];
            let _ = client.read(&mut hdr);
            // Drop client socket while upstream body is stalled!
        }
        let t0 = Instant::now();
        while proxy.available_permits() < 2 && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            proxy.available_permits(),
            2,
            "downstream disconnect must cancel stalled body read and release permit promptly"
        );

        // 2. Keeping client open while upstream stalls hits the 250ms idle timeout & frees permit!
        let mut client2 = std::net::TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        let req2 = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        client2.write_all(req2.as_bytes()).unwrap();
        let mut all = String::new();
        let t1 = Instant::now();
        let _ = client2.read_to_string(&mut all);
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "idle body timeout must close stalled stream instead of hanging forever"
        );
        assert!(all.contains("200 OK"));
        let t2 = Instant::now();
        while proxy.available_permits() < 2 && t2.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(proxy.available_permits(), 2);

        // 3. Explicit stream revocation cancels stalled playback & returns 404 on subsequent requests!
        proxy.revoke_stream_url(&local_url);
        let mut client3 = std::net::TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        client3.write_all(req2.as_bytes()).unwrap();
        let mut resp3 = String::new();
        let _ = client3.read_to_string(&mut resp3);
        assert!(resp3.starts_with("HTTP/1.1 404 Not Found"), "revoked stream must return 404: {resp3}");
    }

    #[test]
    fn proxy_registry_revoke_cleans_order_and_enforces_capacity_after_churn() {
        let mut reg = ProxyRegistry::new();
        // 1. Repeated insert + revoke cycles must not leak stale entries in `order`.
        for i in 0..200 {
            let id = reg.insert(format!("https://cdn.example/{i}.mp4"));
            reg.revoke(&id);
        }
        assert!(reg.by_id.is_empty());
        assert!(reg.order.is_empty(), "revoke must prune order queue to zero");

        // 2. Even if stale IDs somehow exist in `order`, saturation continues past them and strictly
        //    enforces MAX_REGISTERED_STREAMS while signalling cancellation on evicted entries.
        reg.order.push_back("ghost-stale-id".into());
        let first_id = reg.insert("https://cdn.example/first.mp4".into());
        let (_, first_cancel_rx) = reg.get(&first_id).unwrap();
        for i in 1..(MAX_REGISTERED_STREAMS + 25) {
            let _ = reg.insert(format!("https://cdn.example/live-{i}.mp4"));
            assert!(
                reg.by_id.len() <= MAX_REGISTERED_STREAMS,
                "registry must never exceed MAX_REGISTERED_STREAMS (len={})",
                reg.by_id.len()
            );
        }
        assert_eq!(reg.by_id.len(), MAX_REGISTERED_STREAMS);
        assert_eq!(reg.order.len(), MAX_REGISTERED_STREAMS);
        assert!(*first_cancel_rx.borrow(), "evicted stream must receive cancellation signal");
    }
}
