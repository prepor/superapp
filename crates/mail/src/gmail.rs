//! Native Gmail REST API v1 + OAuth 2.0 PKCE (S256) client:
//! browser PKCE auth (macOS loopback & Android Custom Tabs), token refresh,
//! `sendAs` alias discovery, initial & `historyId` incremental delta sync,
//! 5-folder label mutations, attachment downloads, and RFC 5322 Drafts/Send.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use superapp_core::mail_model::{
    DraftLifecycle, MailAlias, MailDraftRecord, MailFolder, MailMessageRecord, MailProviderKind,
    MailThreadRecord,
};
use superapp_core::ui::DocMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

use crate::credentials::StoredSecret;
use crate::db::{MailDb, StoredAccountRow};
use crate::html::{ImageResolver, normalize_cid, parse_email_html};
use crate::mime::{
    MimeBinaryPart, build_rfc5322_message, split_address_list, split_draft_quote,
};

pub const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
pub const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GMAIL_SCOPES: &str =
    "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/gmail.settings.basic openid email profile";

/// Validates that `base` is an official Google Gmail API HTTPS endpoint.
/// Always compiled in every build configuration so production SSRF/exfil guards are unit-tested.
pub fn validate_production_gmail_api_base(base: &str) -> Result<(), String> {
    if !base.starts_with("https://gmail.googleapis.com/") && base != "https://gmail.googleapis.com"
    {
        return Err("refusing non-Google Gmail API endpoint".into());
    }
    Ok(())
}

/// Validates that `token_url` is Google's official OAuth token endpoint.
/// Always compiled in every build configuration so production guards are unit-tested.
pub fn validate_production_google_token_url(token_url: &str) -> Result<(), String> {
    if token_url != GOOGLE_TOKEN_URL {
        return Err("refusing non-Google OAuth token endpoint".into());
    }
    Ok(())
}

#[cfg(feature = "test-harness")]
fn is_allowed_test_loopback(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://[::1]:")
        || url.starts_with("http://localhost:")
}

/// Resolves the Gmail API base URL for `acc`. Always enforces the production Google HTTPS guard;
/// under `test-harness`, ONLY explicit loopback mock addresses are additionally permitted.
pub fn gmail_api_base(acc: &StoredAccountRow) -> Result<&str, String> {
    let base = if acc.api_url.trim().is_empty() {
        GMAIL_API_BASE
    } else {
        acc.api_url.trim().trim_end_matches('/')
    };
    if let Err(err) = validate_production_gmail_api_base(base) {
        #[cfg(feature = "test-harness")]
        let allowed = is_allowed_test_loopback(base);
        #[cfg(not(feature = "test-harness"))]
        let allowed = false;
        if !allowed {
            return Err(err);
        }
    }
    Ok(base)
}

#[derive(Clone, Debug)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let verifier = URL_SAFE_NO_PAD.encode(raw);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
        Self {
            verifier,
            challenge,
            state,
        }
    }
}

/// Builds the Google OAuth 2.0 PKCE authorization URL.
pub fn build_oauth_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
) -> Result<String, String> {
    let mut url = Url::parse(GOOGLE_AUTH_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", GMAIL_SCOPES)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &pkce.state)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    Ok(url.into())
}

/// Binds an ephemeral `127.0.0.1:0` loopback listener for OAuth 2.0 PKCE callback.
pub async fn bind_loopback_listener() -> Result<(TcpListener, String), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("loopback bind failed: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    Ok((listener, format!("http://127.0.0.1:{port}/callback")))
}

fn sanitize_return_deep_link(raw: Option<&str>) -> Option<String> {
    let link = raw?.trim();
    if link.starts_with("dev.superapp.v2:/")
        && link.len() <= 128
        && link
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
    {
        Some(link.to_string())
    } else {
        None
    }
}

async fn handle_loopback_connection(
    mut stream: tokio::net::TcpStream,
    expected_state: std::sync::Arc<str>,
    return_deep_link: Option<std::sync::Arc<str>>,
    res_tx: tokio::sync::mpsc::Sender<Result<String, String>>,
    _permit: tokio::sync::OwnedSemaphorePermit,
) {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let read_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let Some(remaining) = read_deadline.checked_duration_since(tokio::time::Instant::now())
        else {
            return;
        };
        let n = match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => return,
        };
        if n == 0 {
            break;
        }
        let take = n.min(8192usize.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        // Drain the full HTTP header block (`\r\n\r\n`) before replying + closing so the OS TCP
        // stack sends a clean FIN rather than a TCP RST on unread browser request headers.
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 8192 {
            break;
        }
    }
    if buf.is_empty() {
        return;
    }

    let req = String::from_utf8_lossy(&buf);
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    let Ok(parsed) = Url::parse(&format!("http://127.0.0.1{path}")) else {
        return;
    };
    if parsed.path() != "/callback" {
        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
        return;
    }

    let mut code = None;
    let mut state = None;
    let mut err_param = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => err_param = Some(v.into_owned()),
            _ => {}
        }
    }

    let ok =
        err_param.is_none() && state.as_deref() == Some(expected_state.as_ref()) && code.is_some();
    let (head_extra, body_action) = if let Some(link) = return_deep_link.as_deref() {
        (
            format!(
                "<meta http-equiv=\"refresh\" content=\"0;url={link}\">\
                 <script>try{{window.location.replace(\"{link}\");}}catch(_e){{}}</script>"
            ),
            format!(
                "<p style=\"margin-top:24px\"><a href=\"{link}\" style=\"display:inline-block;\
                 padding:12px 20px;background:#111;color:#fff;text-decoration:none;\
                 font-weight:600\">Return to Superapp</a></p>"
            ),
        )
    } else {
        (String::new(), String::new())
    };
    let html = if ok {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">{head_extra}</head>\
             <body style=\"font-family:-apple-system,sans-serif;padding:48px;color:#111;background:#f2f2f2\">\
             <h2>Authorization received</h2>\
             <p>Returning to Superapp to finish connecting Gmail. You can close this tab.</p>\
             {body_action}</body></html>"
        )
    } else {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">{head_extra}</head>\
             <body style=\"font-family:-apple-system,sans-serif;padding:48px;color:#d9381e;background:#f2f2f2\">\
             <h2>Sign-in cancelled or invalid</h2>\
             <p>Return to Superapp to try again.</p>\
             {body_action}</body></html>"
        )
    };
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;

    let outcome = if let Some(err) = err_param {
        Err(format!("Google OAuth error: {err}"))
    } else if state.as_deref() != Some(expected_state.as_ref()) {
        Err("OAuth state mismatch (CSRF check failed)".into())
    } else {
        code.ok_or_else(|| "OAuth callback missing authorization code".into())
    };
    let _ = res_tx.send(outcome).await;
}

/// Waits up to 3 minutes for the loopback OAuth callback and validates the CSRF `state`.
/// Handles accepted sockets concurrently so Chrome speculative preconnects and `/favicon.ico`
/// probes never head-of-line block the real `/callback` request.
pub async fn await_loopback_code(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String, String> {
    await_loopback_code_with_return(listener, expected_state, None).await
}

/// Same as [`await_loopback_code`], with an optional `dev.superapp.v2:/...` deep link embedded in
/// the `200 OK` HTML callback response so Android Chrome Custom Tabs automatically return focus
/// to Superapp.
pub async fn await_loopback_code_with_return(
    listener: TcpListener,
    expected_state: &str,
    return_deep_link: Option<&str>,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let expected: std::sync::Arc<str> = std::sync::Arc::from(expected_state);
    let return_link: Option<std::sync::Arc<str>> =
        sanitize_return_deep_link(return_deep_link).map(std::sync::Arc::from);
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(32));
    let (res_tx, mut res_rx) = tokio::sync::mpsc::channel::<Result<String, String>>(4);

    loop {
        tokio::select! {
            biased;
            Some(outcome) = res_rx.recv() => {
                return outcome;
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err("Gmail OAuth sign-in timed out".into());
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(|e| format!("loopback accept failed: {e}"))?;
                let Ok(permit) = std::sync::Arc::clone(&sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                tokio::spawn(handle_loopback_connection(
                    stream,
                    std::sync::Arc::clone(&expected),
                    return_link.clone(),
                    res_tx.clone(),
                    permit,
                ));
            }
        }
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default = "default_expires")]
    expires_in: i64,
}

fn default_expires() -> i64 {
    3600
}

fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("SuperappMail/2.0")
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

fn collapse_inline(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(max_chars).collect();
    if collapsed.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Parses Google API JSON error details (`reason`, `message`) from a Gmail HTTP error body.
fn parse_gmail_error_details(body: &str) -> (Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return (None, None);
    };
    let err = v.get("error");
    let reason = err
        .and_then(|e| e.get("errors"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("reason"))
        .and_then(Value::as_str)
        .map(|s| collapse_inline(s, 64))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            err.and_then(|e| e.get("status"))
                .and_then(Value::as_str)
                .map(|s| collapse_inline(s, 64))
                .filter(|s| !s.is_empty())
        });
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(|s| collapse_inline(s, 180))
        .filter(|s| !s.is_empty());
    (reason, message)
}

/// Returns `true` iff a Gmail API HTTP error response represents a transient rate-limit / quota
/// burst error that should be retried with backoff.
///
/// Gmail's per-user quota (`250 quota units/sec`) famously returns **HTTP 403** with reason
/// `userRateLimitExceeded` or `rateLimitExceeded` (not just HTTP 429). Permanent 403 errors
/// (`insufficientPermissions`, `ACCESS_TOKEN_SCOPE_INSUFFICIENT`, `dailyLimitExceeded`,
/// `forbidden`) return `false` so they fail fast with an actionable diagnostic message.
pub fn is_gmail_rate_limit_error(status: u16, body: &str) -> bool {
    if status == 429 {
        return true;
    }
    if status != 403 {
        return false;
    }
    let (reason, message) = parse_gmail_error_details(body);
    if let Some(ref r) = reason {
        if matches!(
            r.as_str(),
            "userRateLimitExceeded" | "rateLimitExceeded" | "backendError"
        ) {
            return true;
        }
        if matches!(
            r.as_str(),
            "dailyLimitExceeded"
                | "insufficientPermissions"
                | "ACCESS_TOKEN_SCOPE_INSUFFICIENT"
                | "PERMISSION_DENIED"
                | "forbidden"
                | "accountDeleted"
                | "accountDisabled"
        ) {
            return false;
        }
    }
    if let Some(ref m) = message {
        let lower = m.to_ascii_lowercase();
        if lower.contains("daily") || lower.contains("insufficient") || lower.contains("permission") {
            return false;
        }
        if lower.contains("rate limit")
            || lower.contains("rate-limit")
            || lower.contains("too many concurrent requests")
            || lower.contains("quota exceeded for quota metric")
        {
            return true;
        }
    }
    false
}

/// Returns `true` iff a formatted Gmail error string indicates a transient rate-limit pause
/// (used by `MailEngine` backfill to pause cleanly until the next tick instead of flashing a
/// false permanent sync error).
pub fn is_rate_limit_error_message(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("userratelimitexceeded")
        || lower.contains("ratelimitexceeded")
        || lower.contains("rate limited")
        || lower.contains("rate-limit")
        || lower.contains("rate limit")
        || lower.contains("http 429")
}

fn is_gmail_retryable_status(status: u16, body: &str, retry_5xx: bool) -> bool {
    is_gmail_rate_limit_error(status, body)
        || (retry_5xx && matches!(status, 500 | 502 | 503 | 504))
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(secs.saturating_mul(1000).clamp(250, 15_000))
}

fn gmail_retry_delay_ms(attempt: u32, retry_base_ms: u64, retry_after_ms: Option<u64>) -> u64 {
    if retry_base_ms == 0 {
        return 0;
    }
    let exp = retry_base_ms.saturating_mul(1u64 << attempt.min(4));
    // In fast unit/integration tests (`retry_base_ms < 50`), keep Retry-After bounded so mocks stay instant.
    if retry_base_ms < 50 {
        return exp;
    }
    retry_after_ms.map_or(exp, |ra| ra.max(exp)).min(15_000)
}

/// Formats a Gmail API HTTP error with Google's parsed `reason` and `message` while preserving
/// the `"{context} HTTP {status}"` prefix expected by callers.
pub fn format_gmail_api_error(context: &str, status: u16, body: &str) -> String {
    let (reason, message) = parse_gmail_error_details(body);
    match (reason, message) {
        (Some(r), Some(m)) => format!("{context} HTTP {status} ({r}): {m}"),
        (Some(r), None) => format!("{context} HTTP {status} ({r})"),
        (None, Some(m)) => format!("{context} HTTP {status}: {m}"),
        (None, None) => {
            let clean = collapse_inline(body, 140);
            if clean.is_empty() {
                format!("{context} HTTP {status}")
            } else {
                format!("{context} HTTP {status}: {clean}")
            }
        }
    }
}

/// Executes a Gmail API request with automatic backoff on HTTP 429, HTTP 403 rate-limit responses
/// (`userRateLimitExceeded` / `rateLimitExceeded`), and (when `retry_5xx == true`) transient 5xx.
/// Returns `Ok((status, body_text, hit_rate_limit))` on completion.
async fn send_gmail_with_retry<F>(
    mut build_req: F,
    context: &str,
    retry_base_ms: u64,
    max_attempts: u32,
    retry_5xx: bool,
) -> Result<(u16, String, bool), String>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let attempts = max_attempts.max(1);
    let mut hit_rate_limit = false;
    for attempt in 0..attempts {
        let resp = build_req()
            .send()
            .await
            .map_err(|e| format!("{context} failed: {e}"))?;
        let status = resp.status().as_u16();
        let retry_after = parse_retry_after_ms(resp.headers());
        let body = resp.text().await.unwrap_or_default();
        if (200..300).contains(&status) {
            return Ok((status, body, hit_rate_limit));
        }
        if is_gmail_rate_limit_error(status, &body) {
            hit_rate_limit = true;
        }
        if attempt + 1 < attempts && is_gmail_retryable_status(status, &body, retry_5xx) {
            let delay_ms = gmail_retry_delay_ms(attempt, retry_base_ms, retry_after);
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            continue;
        }
        return Ok((status, body, hit_rate_limit));
    }
    Err(format!("{context} rate limited"))
}

/// Formats a Google OAuth or Gmail API error response body into a clean, single-line message.
pub fn format_google_oauth_error(context: &str, status: u16, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(err_str) = v.get("error").and_then(Value::as_str) {
            let err_clean = collapse_inline(err_str, 64);
            let desc_clean = v
                .get("error_description")
                .and_then(Value::as_str)
                .map(|d| collapse_inline(d, 180))
                .filter(|d| !d.is_empty());
            if let Some(desc) = desc_clean {
                let lower = desc.to_ascii_lowercase();
                if lower.contains("client_secret") && lower.contains("missing") {
                    return "Google OAuth requires a Client Secret for Desktop clients — enter Client Secret in Connect Gmail (or set SUPERAPP_GMAIL_CLIENT_SECRET)".into();
                }
                return format!("{context} (HTTP {status} · {err_clean}): {desc}");
            }
            return format!("{context} (HTTP {status} · {err_clean})");
        }
        if let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            let clean = collapse_inline(msg, 180);
            if !clean.is_empty() {
                return format!("{context} (HTTP {status}): {clean}");
            }
        }
    }
    let clean = collapse_inline(body, 160);
    if clean.is_empty() {
        format!("{context} (HTTP {status})")
    } else {
        format!("{context} (HTTP {status}): {clean}")
    }
}

fn resolve_client_secret(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("SUPERAPP_GMAIL_CLIENT_SECRET")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

/// Exchanges a PKCE authorization code for Gmail access + refresh tokens.
pub async fn exchange_oauth_code(
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<StoredSecret, String> {
    exchange_oauth_code_at(
        client_id,
        client_secret,
        redirect_uri,
        code,
        verifier,
        GOOGLE_TOKEN_URL,
    )
    .await
}

/// Internal/test-harness variant allowing a local loopback mock token endpoint under `test-harness`.
pub async fn exchange_oauth_code_at(
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
    token_url: &str,
) -> Result<StoredSecret, String> {
    if let Err(err) = validate_production_google_token_url(token_url) {
        #[cfg(feature = "test-harness")]
        let allowed = is_allowed_test_loopback(token_url);
        #[cfg(not(feature = "test-harness"))]
        let allowed = false;
        if !allowed {
            return Err(err);
        }
    }
    let client = http_client()?;
    let effective_secret = resolve_client_secret(client_secret);
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".into()),
        ("client_id", client_id.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("code", code.to_string()),
        ("code_verifier", verifier.to_string()),
    ];
    if let Some(ref secret) = effective_secret {
        form.push(("client_secret", secret.clone()));
    }
    let resp = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Google token exchange failed: {e}"))?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format_google_oauth_error(
            "Google token exchange failed",
            status,
            &body,
        ));
    }
    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Google token JSON decode failed: {e}"))?;
    let refresh_token = tok
        .refresh_token
        .ok_or("Google did not return a refresh_token (try signing in again)")?;
    Ok(StoredSecret::GmailOAuth {
        client_id: client_id.to_string(),
        client_secret: effective_secret,
        access_token: tok.access_token,
        refresh_token,
        expires_at_ms: Utc::now().timestamp_millis() + (tok.expires_in - 60).max(60) * 1000,
    })
}

/// Refreshes an expired Gmail OAuth access token using the stored refresh token.
pub async fn ensure_fresh_access_token(
    secret: &StoredSecret,
) -> Result<(String, Option<StoredSecret>), String> {
    ensure_fresh_access_token_at(secret, GOOGLE_TOKEN_URL).await
}

/// Internal/test-harness variant allowing a local loopback mock token endpoint under `test-harness`.
pub async fn ensure_fresh_access_token_at(
    secret: &StoredSecret,
    token_url: &str,
) -> Result<(String, Option<StoredSecret>), String> {
    if let Err(err) = validate_production_google_token_url(token_url) {
        #[cfg(feature = "test-harness")]
        let allowed = is_allowed_test_loopback(token_url);
        #[cfg(not(feature = "test-harness"))]
        let allowed = false;
        if !allowed {
            return Err(err);
        }
    }
    let StoredSecret::GmailOAuth {
        client_id,
        client_secret,
        access_token,
        refresh_token,
        expires_at_ms,
    } = secret
    else {
        return Err("expected Gmail OAuth credentials".into());
    };
    let now = Utc::now().timestamp_millis();
    if !access_token.is_empty() && now + 30_000 < *expires_at_ms {
        return Ok((access_token.clone(), None));
    }
    let client = http_client()?;
    let effective_secret = resolve_client_secret(client_secret.as_deref());
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".into()),
        ("client_id", client_id.clone()),
        ("refresh_token", refresh_token.clone()),
    ];
    if let Some(ref sec) = effective_secret {
        form.push(("client_secret", sec.clone()));
    }
    let resp = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Gmail token refresh failed: {e}"))?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format_google_oauth_error(
            "Gmail token refresh failed",
            status,
            &body,
        ));
    }
    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Gmail refresh JSON error: {e}"))?;
    let updated = StoredSecret::GmailOAuth {
        client_id: client_id.clone(),
        client_secret: effective_secret,
        access_token: tok.access_token.clone(),
        refresh_token: tok.refresh_token.unwrap_or_else(|| refresh_token.clone()),
        expires_at_ms: now + (tok.expires_in - 60).max(60) * 1000,
    };
    Ok((tok.access_token, Some(updated)))
}

/// Fetches the Gmail profile address and all verified `sendAs` aliases.
pub async fn fetch_profile_and_aliases(
    access_token: &str,
) -> Result<(StoredAccountRow, Vec<MailAlias>), String> {
    let client = http_client()?;
    let prof_resp = client
        .get(format!("{GMAIL_API_BASE}/profile"))
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Gmail profile failed: {e}"))?;
    let prof_status = prof_resp.status().as_u16();
    if !prof_resp.status().is_success() {
        let body = prof_resp.text().await.unwrap_or_default();
        return Err(format_google_oauth_error(
            "Gmail profile failed",
            prof_status,
            &body,
        ));
    }
    let prof: Value = prof_resp.json().await.map_err(|e| e.to_string())?;
    let email = prof["emailAddress"]
        .as_str()
        .ok_or("Gmail profile missing emailAddress")?
        .to_string();
    let account_id = format!("gm:{}", email.to_ascii_lowercase());

    let mut aliases = Vec::new();
    if let Ok(sa_resp) = client
        .get(format!("{GMAIL_API_BASE}/settings/sendAs"))
        .bearer_auth(access_token)
        .send()
        .await
        && sa_resp.status().is_success()
        && let Ok(sa_json) = sa_resp.json::<Value>().await
        && let Some(list) = sa_json["sendAs"].as_array()
    {
        for entry in list {
            let addr = entry["sendAsEmail"].as_str().unwrap_or("").trim().to_string();
            if addr.is_empty() {
                continue;
            }
            let status = entry["verificationStatus"].as_str().unwrap_or("accepted");
            if status != "accepted" && !entry["isPrimary"].as_bool().unwrap_or(false) {
                continue;
            }
            let display = entry["displayName"].as_str().unwrap_or("").trim().to_string();
            let is_default = entry["isDefault"].as_bool().unwrap_or(false)
                || entry["isPrimary"].as_bool().unwrap_or(false);
            aliases.push(MailAlias {
                id: format!("{account_id}:sa:{}", addr.to_ascii_lowercase()),
                account_id: account_id.clone(),
                remote_id: addr.clone(),
                email: addr,
                display_name: display,
                is_default,
            });
        }
    }
    if aliases.is_empty() {
        aliases.push(MailAlias {
            id: format!("{account_id}:primary"),
            account_id: account_id.clone(),
            remote_id: email.clone(),
            email: email.clone(),
            display_name: String::new(),
            is_default: true,
        });
    }

    let row = StoredAccountRow {
        id: account_id,
        provider: MailProviderKind::Gmail,
        email,
        display_name: "Gmail".into(),
        api_url: GMAIL_API_BASE.into(),
        upload_url: String::new(),
        download_url: String::new(),
        remote_account_id: "me".into(),
        sync_cursor: String::new(),
        folder_map_json: "{}".into(),
        last_synced_at: 0,
        last_error: None,
        backfill_cursor: String::new(),
        backfill_done: false,
        remote_total: 0,
        resync_gen: 0,
        resync_active: false,
    };
    Ok((row, aliases))
}

fn gmail_folder_from_labels<S: std::borrow::Borrow<str> + Eq + std::hash::Hash>(
    labels: &HashSet<S>,
) -> MailFolder {
    if labels.contains("TRASH") {
        MailFolder::Trash
    } else if labels.contains("SPAM") {
        MailFolder::Spam
    } else if labels.contains("INBOX") {
        MailFolder::Inbox
    } else if labels.contains("DRAFT") && !labels.contains("SENT") {
        MailFolder::Drafts
    } else if labels.contains("SENT") {
        MailFolder::Sent
    } else {
        MailFolder::Archive
    }
}

/// Result of running unbounded Gmail `history.list` incremental delta sync.
pub enum GmailDeltaOutcome {
    Synced {
        new_history_id: String,
    },
    NeedFullResync,
}

/// Result of running one paginated batch of unlimited Gmail full-mailbox backfill.
pub struct GmailBackfillOutcome {
    pub initial_history_id: Option<String>,
    pub next_page_token: String,
    pub done: bool,
    pub stale_page_token: bool,
    pub remote_total: u64,
    pub seen_remote_thread_ids: Vec<String>,
}

/// Runs unbounded `historyId` incremental sync for a Gmail account (NO page cap!).
/// Never downloads attachments during sync.
pub async fn sync_gmail_delta(
    db_path: &Path,
    acc: &StoredAccountRow,
    access_token: &str,
    images_dir: &Path,
    retry_429_base_ms: u64,
) -> Result<GmailDeltaOutcome, String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let (thread_ids, deleted_msg_ids, latest_history) = match list_delta_gmail_threads(
        &client,
        base,
        access_token,
        &acc.sync_cursor,
        retry_429_base_ms,
    )
    .await
    {
        Ok(v) => v,
        Err(e) if e.contains("HTTP 404") => return Ok(GmailDeltaOutcome::NeedFullResync),
        Err(e) => return Err(e),
    };

    if !deleted_msg_ids.is_empty() {
        let db = MailDb::open(db_path).map_err(|e| e.to_string())?;
        db.with_transaction(|tx| {
            for mid in &deleted_msg_ids {
                tx.delete_message_and_recompute_thread(&acc.id, mid)?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    }

    let draft_list_res =
        list_gmail_draft_ids(&client, base, access_token, retry_429_base_ms).await;
    let mut draft_map_opt = draft_list_res.as_ref().cloned().ok();

    fetch_and_persist_gmail_threads(
        db_path,
        acc,
        &client,
        base,
        access_token,
        &thread_ids,
        &mut draft_map_opt,
        images_dir,
        retry_429_base_ms,
        false,
    )
    .await?;

    if let Ok(ref active_draft_map) = draft_list_res
        && let Ok(db) = MailDb::open(db_path)
    {
        let active_dids: HashSet<String> = active_draft_map.values().cloned().collect();
        let _ = db.prune_stale_server_drafts(&acc.id, &active_dids);
    }

    Ok(GmailDeltaOutcome::Synced {
        new_history_id: latest_history,
    })
}

/// Executes ONE paginated batch of unlimited Gmail full-mailbox backfill (`includeSpamTrash=true`,
/// NO arbitrary folder caps, NO attachment downloads!).
#[allow(clippy::too_many_arguments)]
pub async fn sync_gmail_backfill_batch(
    db_path: &Path,
    acc: &StoredAccountRow,
    access_token: &str,
    images_dir: &Path,
    skip_cached: bool,
    cached_draft_map: &mut Option<HashMap<String, String>>,
    retry_429_base_ms: u64,
) -> Result<GmailBackfillOutcome, String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let is_first_page = acc.backfill_cursor.is_empty();
    let mut initial_history_id = None;
    let mut remote_total = acc.remote_total;

    if is_first_page || acc.sync_cursor.is_empty() || remote_total == 0 {
        let prof_url = format!("{base}/profile");
        let (prof_status, prof_body, _) = send_gmail_with_retry(
            || client.get(&prof_url).bearer_auth(access_token),
            "Gmail profile",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if !(200..300).contains(&prof_status) {
            return Err(format_gmail_api_error(
                "Gmail profile",
                prof_status,
                &prof_body,
            ));
        }
        let prof: Value = serde_json::from_str(&prof_body).map_err(|e| e.to_string())?;
        if acc.sync_cursor.is_empty()
            && let Some(hid) = prof["historyId"].as_str()
            && !hid.is_empty()
        {
            initial_history_id = Some(hid.to_string());
        }
        if let Some(mt) = prof["messagesTotal"].as_u64()
            && mt > 0
        {
            remote_total = mt;
        }
    }

    let mut url = Url::parse(&format!("{base}/threads")).map_err(|e| e.to_string())?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("maxResults", "40")
            .append_pair("includeSpamTrash", "true");
        if !acc.backfill_cursor.is_empty() {
            qp.append_pair("pageToken", &acc.backfill_cursor);
        }
    }
    let (status, list_body, _) = send_gmail_with_retry(
        || client.get(url.clone()).bearer_auth(access_token),
        "Gmail threads.list",
        retry_429_base_ms,
        4,
        true,
    )
    .await?;
    if status == 400 && !acc.backfill_cursor.is_empty() {
        return Ok(GmailBackfillOutcome {
            initial_history_id,
            next_page_token: String::new(),
            done: false,
            stale_page_token: true,
            remote_total,
            seen_remote_thread_ids: Vec::new(),
        });
    }
    if !(200..300).contains(&status) {
        return Err(format_gmail_api_error(
            "Gmail threads.list",
            status,
            &list_body,
        ));
    }
    let body: Value = serde_json::from_str(&list_body).map_err(|e| e.to_string())?;
    let next_page = body["nextPageToken"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_default();
    let raw_tids: Vec<String> = body["threads"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|t| t["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let fetch_tids = if skip_cached {
        let db = MailDb::open(db_path).map_err(|e| e.to_string())?;
        db.filter_missing_remote_thread_ids(&acc.id, &raw_tids)
            .map_err(|e| e.to_string())?
    } else {
        raw_tids.clone()
    };

    let done = next_page.is_empty();
    if (is_first_page || done) && cached_draft_map.is_none() {
        *cached_draft_map =
            list_gmail_draft_ids(&client, base, access_token, retry_429_base_ms)
                .await
                .ok();
    }

    fetch_and_persist_gmail_threads(
        db_path,
        acc,
        &client,
        base,
        access_token,
        &fetch_tids,
        cached_draft_map,
        images_dir,
        retry_429_base_ms,
        true,
    )
    .await?;

    if done
        && let Ok(fresh_drafts) =
            list_gmail_draft_ids(&client, base, access_token, retry_429_base_ms).await
        && let Ok(db) = MailDb::open(db_path)
    {
        let active_dids: HashSet<String> = fresh_drafts.values().cloned().collect();
        let _ = db.prune_stale_server_drafts(&acc.id, &active_dids);
        *cached_draft_map = Some(fresh_drafts);
    }

    Ok(GmailBackfillOutcome {
        initial_history_id,
        next_page_token: next_page,
        done,
        stale_page_token: false,
        remote_total,
        seen_remote_thread_ids: raw_tids,
    })
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_persist_gmail_threads(
    db_path: &Path,
    acc: &StoredAccountRow,
    client: &Client,
    base: &str,
    access_token: &str,
    thread_ids: &[String],
    draft_id_by_msg: &mut Option<HashMap<String, String>>,
    images_dir: &Path,
    retry_429_base_ms: u64,
    is_backfill: bool,
) -> Result<(), String> {
    if thread_ids.is_empty() {
        return Ok(());
    }
    let mut image_cache = MailDb::open(db_path)
        .and_then(|db| db.ready_images_map())
        .unwrap_or_default();

    // Gmail enforces a per-user quota of 250 quota units/sec (`threads.get` = 10 units each)
    // and returns HTTP 403 (`userRateLimitExceeded`) or 429 when burst-exceeded.
    // Pace production backfill at <= ~115 units/sec (chunks of 3 every >= 260ms) so >50% of
    // quota stays permanently available for interactive flag/move actions and `history.list`.
    let paced_backfill = is_backfill && retry_429_base_ms >= 100;
    let chunk_size = if paced_backfill { 3 } else { 4 };
    let mut min_chunk_interval_ms: u64 = if paced_backfill { 260 } else { 0 };

    for chunk in thread_ids.chunks(chunk_size) {
        let chunk_started = Instant::now();
        let chunk_hit_rate_limit = Arc::new(AtomicBool::new(false));
        let mut join_set = tokio::task::JoinSet::new();
        for (order, remote_tid) in chunk.iter().cloned().enumerate() {
            let cli = client.clone();
            let tok = access_token.to_string();
            let base_owned = base.to_string();
            let rl_flag = Arc::clone(&chunk_hit_rate_limit);
            join_set.spawn(async move {
                let url = format!("{base_owned}/threads/{remote_tid}?format=full");
                let ctx = format!("Gmail thread.get {remote_tid}");
                let (status, body, hit_rl) = send_gmail_with_retry(
                    || cli.get(&url).bearer_auth(&tok),
                    &ctx,
                    retry_429_base_ms,
                    4,
                    true,
                )
                .await?;
                if hit_rl {
                    rl_flag.store(true, Ordering::Relaxed);
                }
                if status == 404 {
                    return Ok((order, remote_tid, None));
                }
                if !(200..300).contains(&status) {
                    return Err(format_gmail_api_error(&ctx, status, &body));
                }
                let thread_json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
                Ok((order, remote_tid, Some(thread_json)))
            });
        }

        let mut fetched: Vec<(usize, String, Option<Value>)> = Vec::with_capacity(chunk.len());
        while let Some(res) = join_set.join_next().await {
            let item = res.map_err(|e| format!("Gmail fetch task join error: {e}"))??;
            fetched.push(item);
        }
        fetched.sort_by_key(|(ord, _, _)| *ord);
        if chunk_hit_rate_limit.load(Ordering::Relaxed) && paced_backfill {
            min_chunk_interval_ms = (min_chunk_interval_ms.saturating_mul(2)).clamp(500, 1500);
        }

        // Ensure EVERY active (non-Trash, non-Spam) DRAFT message resolves its authoritative
        // `remote_draft_id`! Even if `draft_id_by_msg` was fetched on page 0, a draft created/updated
        // on another client mid-backfill has a new message ID absent from the stale map — refresh on
        // any missing key. Never hard-fail sync if a draft was trashed/spammed or deleted between
        // `threads.get` and `drafts.list`: trashed/unresolved drafts simply skip `draft_rec` cleanly
        // so the account never stalls AND no `remote_draft_id = None` fallback is ever persisted.
        let draft_mids_in_chunk: Vec<String> = fetched
            .iter()
            .filter_map(|(_, _, opt)| opt.as_ref()?.get("messages")?.as_array())
            .flatten()
            .filter(|m| {
                m["labelIds"].as_array().is_some_and(|labs| {
                    let has_draft = labs.iter().any(|l| l.as_str() == Some("DRAFT"));
                    let in_trash_or_spam = labs
                        .iter()
                        .any(|l| matches!(l.as_str(), Some("TRASH") | Some("SPAM")));
                    has_draft && !in_trash_or_spam
                })
            })
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect();
        if !draft_mids_in_chunk.is_empty() {
            let needs_refresh = match draft_id_by_msg.as_ref() {
                None => true,
                Some(map) => draft_mids_in_chunk.iter().any(|mid| !map.contains_key(mid)),
            };
            if needs_refresh {
                let fresh_map =
                    list_gmail_draft_ids(client, base, access_token, retry_429_base_ms).await?;
                *draft_id_by_msg = Some(fresh_map);
            }
        }

        let db = MailDb::open(db_path).map_err(|e| e.to_string())?;
        for (_, remote_tid, thread_json_opt) in fetched {
            let Some(thread_json) = thread_json_opt else {
                let _ = db.delete_threads(&[format!("{}:t:{remote_tid}", acc.id)]);
                continue;
            };
            let Some(messages) = thread_json["messages"].as_array() else {
                continue;
            };
            if messages.is_empty() {
                continue;
            }

            let local_tid = format!("{}:t:{remote_tid}", acc.id);
            let has_non_draft = messages.iter().any(|m| {
                !m["labelIds"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|l| l.as_str() == Some("DRAFT")))
            });
            let mut effective_labels: HashSet<String> = HashSet::new();
            let mut unread = false;
            let mut starred = false;
            let mut has_draft = false;
            let mut has_attachments = false;
            let mut first_ms = i64::MAX;
            let mut last_ms = 0i64;
            let mut subject = String::from("(no subject)");
            let mut snippet = String::new();
            let mut from_name = String::from("Unknown");
            let mut from_email = String::new();

            for m in messages {
                let is_draft_msg = m["labelIds"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|l| l.as_str() == Some("DRAFT")));
                if is_draft_msg {
                    has_draft = true;
                }
                let in_effective = !has_non_draft || !is_draft_msg;
                if !in_effective {
                    continue;
                }
                if let Some(labs) = m["labelIds"].as_array() {
                    for l in labs.iter().filter_map(Value::as_str) {
                        effective_labels.insert(l.to_string());
                        if has_non_draft && l == "UNREAD" {
                            unread = true;
                        }
                        if l == "STARRED" {
                            starred = true;
                        }
                    }
                }
                let ts = m["internalDate"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                let headers = extract_gmail_headers(&m["payload"]);
                if ts <= first_ms
                    && let Some(s) = headers.get("subject")
                    && !s.trim().is_empty()
                {
                    first_ms = ts;
                    subject = s.trim().to_string();
                }
                if ts >= last_ms {
                    last_ms = ts;
                    snippet = crate::db::clean_snippet(&crate::html::policy::decode_entities(
                        m["snippet"].as_str().unwrap_or(""),
                    ));
                    if let Some(f) = headers.get("from") {
                        let (n, e) = split_display_email(f);
                        from_name = n;
                        from_email = e;
                    }
                }
            }

            let folder = gmail_folder_from_labels(&effective_labels);

            type AttachmentRow = (
                String,
                String,
                Option<String>,
                String,
                String,
                u64,
                bool,
                Option<String>,
            );
            type ExtBodyRow = (String, String, String, String, String, u64);
            struct PreparedGmailMessage {
                msg_rec: MailMessageRecord,
                msg_subject: String,
                msg_folder: MailFolder,
                body_html_raw: Option<String>,
                att_rows: Vec<AttachmentRow>,
                ext_body_rows: Vec<ExtBodyRow>,
                draft_rec: Option<MailDraftRecord>,
            }
            let mut prepared_msgs: Vec<PreparedGmailMessage> = Vec::with_capacity(messages.len());

            for m in messages {
                let remote_mid = m["id"].as_str().unwrap_or("").to_string();
                if remote_mid.is_empty() {
                    continue;
                }
                let local_mid = format!("{}:m:{remote_mid}", acc.id);
                let labs: HashSet<&str> = m["labelIds"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let headers = extract_gmail_headers(&m["payload"]);
                let (m_from_name, m_from_email) = headers
                    .get("from")
                    .map(|f| split_display_email(f))
                    .unwrap_or_else(|| ("Unknown".into(), String::new()));
                let to = headers
                    .get("to")
                    .map(|s| split_address_list(s))
                    .unwrap_or_default();
                let cc = headers
                    .get("cc")
                    .map(|s| split_address_list(s))
                    .unwrap_or_default();
                let date_ms = m["internalDate"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(last_ms);

                let mut plain = String::new();
                let mut html = String::new();
                let mut parts_meta = Vec::new();
                let mut ext_bodies = Vec::new();
                walk_gmail_parts(
                    &m["payload"],
                    &mut plain,
                    &mut html,
                    &mut parts_meta,
                    &mut ext_bodies,
                );
                let ext_body_rows: Vec<ExtBodyRow> = ext_bodies
                    .into_iter()
                    .enumerate()
                    .map(|(idx, eb)| {
                        let key = if eb.part_id.is_empty() {
                            format!("idx{idx}")
                        } else {
                            eb.part_id.clone()
                        };
                        (
                            format!("{local_mid}:extbody:{key}"),
                            eb.part_id,
                            eb.attachment_id,
                            eb.mime_type,
                            eb.content_type,
                            eb.size_bytes,
                        )
                    })
                    .collect();

                let body_html_raw = (!html.trim().is_empty()).then_some(html);
                if plain.trim().is_empty()
                    && let Some(ref h) = body_html_raw
                {
                    plain = crate::html::html_to_plain_text(h);
                }

                let html_lower = body_html_raw.as_deref().unwrap_or("").to_ascii_lowercase();
                // Preserve any previously downloaded inline cid paths (zero downloads during sync!).
                let existing_inlines = db.get_message_inline_parts(&local_mid).unwrap_or_default();
                let mut cid_paths: HashMap<String, String> = existing_inlines
                    .iter()
                    .filter(|p| Path::new(&p.local_path).exists())
                    .map(|p| (normalize_cid(&p.content_id), p.local_path.clone()))
                    .collect();
                let inline_parts = existing_inlines;
                let mut non_inline_chips = Vec::new();
                let mut att_rows = Vec::new();
                for (idx, p) in parts_meta.into_iter().enumerate() {
                    let cid_referenced = p.content_id.as_deref().is_some_and(|c| {
                        html_lower.contains(&format!("cid:{}", c.to_ascii_lowercase()))
                    });
                    let is_inline = (p.is_inline && !p.is_explicit_attachment) || cid_referenced;
                    if !is_inline {
                        has_attachments = true;
                    }
                    let stable_key = if p.part_id.is_empty() {
                        format!("idx{idx}")
                    } else {
                        p.part_id.clone()
                    };
                    let att_local_id = format!("{local_mid}:att:{stable_key}");
                    let mut existing_lp = p
                        .content_id
                        .as_deref()
                        .and_then(|cid| cid_paths.get(&normalize_cid(cid)).cloned());
                    // Cache small inline `cid:` parts whose bytes arrived directly in Gmail `body.data`.
                    if existing_lp.is_none()
                        && is_inline
                        && let Some(ref raw_bytes) = p.inline_bytes
                        && let Some(ref cid_str) = p.content_id
                        && p.mime_type.starts_with("image/")
                    {
                        let hash_prefix = format!("cid-{}", &crate::html::url_hash(&att_local_id)[..16]);
                        if let crate::images::ImageFetchOutcome::Ready { local_path, .. } =
                            crate::images::process_and_save_raster(&hash_prefix, raw_bytes, images_dir)
                        {
                            let lp = local_path.to_string_lossy().into_owned();
                            cid_paths.insert(normalize_cid(cid_str), lp.clone());
                            existing_lp = Some(lp);
                        }
                    }
                    if !is_inline {
                        non_inline_chips.push(superapp_core::AttachmentChip {
                            id: att_local_id.clone(),
                            filename: p.filename.clone(),
                            mime_type: p.mime_type.clone(),
                            size_bytes: p.size_bytes,
                            downloaded: false,
                            local_path: None,
                            removable: true,
                        });
                    }
                    att_rows.push((
                        att_local_id,
                        p.attachment_id,
                        p.content_id,
                        p.filename,
                        p.mime_type,
                        p.size_bytes,
                        is_inline,
                        existing_lp,
                    ));
                }

                let mut resolver = ImageResolver {
                    cid_paths: std::mem::take(&mut cid_paths),
                    remote_cache: image_cache.clone(),
                };
                let (reader_doc, original_doc) = if let Some(ref h) = body_html_raw {
                    let mut o = parse_email_html(h, DocMode::Original, &resolver);
                    if !o.inline_data_uris.is_empty() {
                        let mut re_cached = false;
                        for (hash, uri) in &o.inline_data_uris {
                            if !image_cache.contains_key(hash)
                                && let crate::images::ImageFetchOutcome::Ready {
                                    local_path,
                                    width,
                                    height,
                                    size_bytes,
                                    ..
                                } = crate::images::cache_data_raster_uri(hash, uri, images_dir)
                            {
                                let lp = local_path.to_string_lossy().into_owned();
                                let _ = db.upsert_image_cache(
                                    hash,
                                    "data:image",
                                    Some(&lp),
                                    width,
                                    height,
                                    size_bytes,
                                    "ready",
                                );
                                image_cache.insert(hash.clone(), (lp, width, height));
                                re_cached = true;
                            }
                        }
                        if re_cached {
                            resolver.remote_cache = image_cache.clone();
                            o = parse_email_html(h, DocMode::Original, &resolver);
                        }
                    }
                    (None, Some(o.doc))
                } else {
                    (None, None)
                };

                let msg_rec = MailMessageRecord {
                    id: local_mid.clone(),
                    thread_id: local_tid.clone(),
                    account_id: acc.id.clone(),
                    remote_message_id: remote_mid.clone(),
                    rfc_message_id: headers.get("message-id").cloned(),
                    in_reply_to: headers.get("in-reply-to").cloned(),
                    references: headers.get("references").cloned(),
                    from_name: m_from_name.clone(),
                    from_email: m_from_email.clone(),
                    reply_to: headers.get("reply-to").cloned(),
                    to: to.clone(),
                    cc: cc.clone(),
                    date_ms,
                    date_label: String::new(),
                    unread: labs.contains("UNREAD"),
                    starred: labs.contains("STARRED"),
                    is_draft: labs.contains("DRAFT"),
                    body_plain: plain.clone(),
                    has_html: body_html_raw.is_some(),
                    reader_doc,
                    original_doc,
                    attachments: Vec::new(),
                    inline_parts: inline_parts.clone(),
                    list_unsubscribe: headers.get("list-unsubscribe").cloned(),
                    list_unsubscribe_post: headers.get("list-unsubscribe-post").cloned(),
                };

                let msg_subject = headers
                    .get("subject")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(subject.as_str())
                    .to_string();

                let draft_rec = if labs.contains("DRAFT")
                    && !labs.contains("TRASH")
                    && !labs.contains("SPAM")
                {
                    // Persist an editable server draft ONLY when we have its authoritative
                    // `remote_draft_id` (never persist a broken `remote_draft_id = None` fallback
                    // if the draft was deleted between `threads.get` and `drafts.list`).
                    draft_id_by_msg
                        .as_ref()
                        .and_then(|m| m.get(&remote_mid))
                        .cloned()
                        .map(|remote_did| {
                            let (editable_body, quoted) = split_draft_quote(
                                body_html_raw.as_deref(),
                                &plain,
                                &inline_parts,
                                &resolver,
                            );
                            let stable_id = format!("srv-{}-{remote_did}", acc.id);
                            let att_pending = non_inline_chips
                                .iter()
                                .any(|a| !a.downloaded || a.local_path.is_none());
                            MailDraftRecord {
                                id: stable_id,
                                account_id: acc.id.clone(),
                                alias_id: String::new(),
                                from_address: m_from_email,
                                from_name: m_from_name,
                                remote_draft_id: Some(remote_did),
                                remote_thread_id: Some(remote_tid.clone()),
                                thread_id: Some(local_tid.clone()),
                                in_reply_to: headers.get("in-reply-to").cloned(),
                                references: headers.get("references").cloned(),
                                to: to.join(", "),
                                cc: cc.join(", "),
                                subject: msg_subject.clone(),
                                body_plain: editable_body,
                                include_quoted: quoted.kind
                                    != superapp_core::mail_model::QuotedKind::None,
                                quoted,
                                attachments: non_inline_chips,
                                forwarding_attachments_pending: att_pending,
                                lifecycle: DraftLifecycle::SavedServer,
                                send_after_ms: None,
                                last_error: None,
                            }
                        })
                } else {
                    None
                };

                let msg_folder = gmail_folder_from_labels(&labs);

                prepared_msgs.push(PreparedGmailMessage {
                    msg_rec,
                    msg_subject,
                    msg_folder,
                    body_html_raw,
                    att_rows,
                    ext_body_rows,
                    draft_rec,
                });
            }

            let thread_rec = MailThreadRecord {
                id: local_tid.clone(),
                account_id: acc.id.clone(),
                account_label: acc.display_name.clone(),
                remote_thread_id: remote_tid.clone(),
                folder,
                subject: subject.clone(),
                snippet: snippet.clone(),
                from_name: from_name.clone(),
                from_email: from_email.clone(),
                last_message_at: last_ms,
                time_label: String::new(),
                unread,
                starred,
                has_attachments,
                has_draft,
                message_count: prepared_msgs.len() as u32,
                messages_loaded: false,
                messages: Vec::new(),
            };

            let present_remote_mids: HashSet<String> = prepared_msgs
                .iter()
                .map(|pm| pm.msg_rec.remote_message_id.clone())
                .collect();

            db.with_transaction(|tx| {
                tx.upsert_thread(&thread_rec)?;
                for pm in &prepared_msgs {
                    tx.upsert_message(
                        &pm.msg_rec,
                        &pm.msg_subject,
                        pm.body_html_raw.as_deref(),
                        Some(pm.msg_folder),
                    )?;
                    for (aid, remote_att_id, cid, fname, mime, sz, is_inl, lp) in &pm.att_rows {
                        tx.upsert_attachment(
                            aid,
                            &pm.msg_rec.id,
                            remote_att_id,
                            cid.as_deref(),
                            fname,
                            mime,
                            *sz,
                            *is_inl,
                            lp.as_deref(),
                        )?;
                    }
                    for (eb_id, part_id, att_id, mime, ct, sz) in &pm.ext_body_rows {
                        tx.upsert_external_body_part(
                            eb_id,
                            &pm.msg_rec.id,
                            part_id,
                            att_id,
                            mime,
                            ct,
                            *sz,
                        )?;
                    }
                    if let Some(ref d) = pm.draft_rec {
                        tx.reconcile_server_draft(d)?;
                    }
                }
                // Gmail `threads.get` is authoritative for the thread: prune any locally cached
                // message that was deleted inside this surviving thread!
                tx.prune_thread_messages_not_in(&acc.id, &local_tid, &present_remote_mids)?;
                tx.recompute_thread_metadata(&local_tid)?;
                Ok(())
            })
            .map_err(|e| format!("Gmail db commit failed: {e}"))?;
        }
        if min_chunk_interval_ms > 0 {
            let target = Duration::from_millis(min_chunk_interval_ms);
            if let Some(remaining) = target.checked_sub(chunk_started.elapsed()) {
                tokio::time::sleep(remaining).await;
            }
        }
    }

    Ok(())
}

async fn list_delta_gmail_threads(
    client: &Client,
    base: &str,
    access_token: &str,
    start_history_id: &str,
    retry_429_base_ms: u64,
) -> Result<(Vec<String>, Vec<String>, String), String> {
    let mut touched = HashSet::new();
    let mut deleted_msgs = Vec::new();
    let mut next_hid = start_history_id.to_string();
    let mut page_token: Option<String> = None;

    loop {
        let mut url = Url::parse(&format!("{base}/history")).map_err(|e| e.to_string())?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("startHistoryId", start_history_id)
                .append_pair("maxResults", "500");
            if let Some(ref pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }
        let (status, body_text, _) = send_gmail_with_retry(
            || client.get(url.clone()).bearer_auth(access_token),
            "Gmail history",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(format_gmail_api_error("Gmail history", status, &body_text));
        }
        let body: Value = serde_json::from_str(&body_text).map_err(|e| e.to_string())?;
        if let Some(hid) = body["historyId"].as_str() {
            next_hid = hid.to_string();
        }
        if let Some(entries) = body["history"].as_array() {
            for h in entries {
                for key in ["messagesAdded", "labelsAdded", "labelsRemoved"] {
                    if let Some(arr) = h[key].as_array() {
                        for item in arr {
                            if let Some(tid) = item["message"]["threadId"].as_str() {
                                touched.insert(tid.to_string());
                            }
                        }
                    }
                }
                if let Some(arr) = h["messagesDeleted"].as_array() {
                    for item in arr {
                        if let Some(mid) = item["message"]["id"].as_str() {
                            deleted_msgs.push(mid.to_string());
                        }
                        if let Some(tid) = item["message"]["threadId"].as_str() {
                            touched.insert(tid.to_string());
                        }
                    }
                }
            }
        }
        page_token = body["nextPageToken"].as_str().map(str::to_string);
        if page_token.is_none() {
            break;
        }
    }
    Ok((touched.into_iter().collect(), deleted_msgs, next_hid))
}

async fn list_gmail_draft_ids(
    client: &Client,
    base: &str,
    access_token: &str,
    retry_429_base_ms: u64,
) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut url = Url::parse(&format!("{base}/drafts")).map_err(|e| e.to_string())?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("maxResults", "100");
            if let Some(ref pt) = page_token {
                qp.append_pair("pageToken", pt);
            }
        }
        let (status, body_text, _) = send_gmail_with_retry(
            || client.get(url.clone()).bearer_auth(access_token),
            "Gmail drafts.list",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(format_gmail_api_error(
                "Gmail drafts.list",
                status,
                &body_text,
            ));
        }
        let body: Value = serde_json::from_str(&body_text).map_err(|e| e.to_string())?;
        if let Some(list) = body["drafts"].as_array() {
            for d in list {
                if let (Some(did), Some(mid)) = (d["id"].as_str(), d["message"]["id"].as_str()) {
                    map.insert(mid.to_string(), did.to_string());
                }
            }
        }
        page_token = body["nextPageToken"].as_str().map(str::to_string);
        if page_token.is_none() {
            break;
        }
    }
    Ok(map)
}

pub async fn move_threads(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_thread_ids: &[String],
    folder: MailFolder,
    retry_429_base_ms: u64,
) -> Result<(), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    for tid in remote_thread_ids {
        let (url, payload_opt) = match folder {
            MailFolder::Trash => (format!("{base}/threads/{tid}/trash"), None),
            MailFolder::Archive => (
                format!("{base}/threads/{tid}/modify"),
                Some(json!({ "removeLabelIds": ["INBOX", "SPAM", "TRASH"] })),
            ),
            MailFolder::Inbox => (
                format!("{base}/threads/{tid}/modify"),
                Some(json!({ "addLabelIds": ["INBOX"], "removeLabelIds": ["SPAM", "TRASH"] })),
            ),
            MailFolder::Spam => (
                format!("{base}/threads/{tid}/modify"),
                Some(json!({ "addLabelIds": ["SPAM"], "removeLabelIds": ["INBOX"] })),
            ),
            MailFolder::Sent | MailFolder::Drafts => continue,
        };
        let (status, body, _) = send_gmail_with_retry(
            || {
                let req = client.post(&url).bearer_auth(access_token);
                if let Some(ref p) = payload_opt {
                    req.json(p)
                } else {
                    req
                }
            },
            "Gmail move",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(format_gmail_api_error("Gmail move", status, &body));
        }
    }
    Ok(())
}

pub async fn set_flags(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_thread_ids: &[String],
    unread: Option<bool>,
    starred: Option<bool>,
    retry_429_base_ms: u64,
) -> Result<(), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let mut add = Vec::new();
    let mut remove = Vec::new();
    match unread {
        Some(true) => add.push("UNREAD"),
        Some(false) => remove.push("UNREAD"),
        None => {}
    }
    match starred {
        Some(true) => add.push("STARRED"),
        Some(false) => remove.push("STARRED"),
        None => {}
    }
    if add.is_empty() && remove.is_empty() {
        return Ok(());
    }
    let payload = json!({ "addLabelIds": add, "removeLabelIds": remove });
    for tid in remote_thread_ids {
        let url = format!("{base}/threads/{tid}/modify");
        let (status, body, _) = send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&payload),
            "Gmail flags",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(format_gmail_api_error("Gmail flags", status, &body));
        }
    }
    Ok(())
}

pub async fn delete_messages(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_message_ids: &[String],
    retry_429_base_ms: u64,
) -> Result<(), String> {
    if remote_message_ids.is_empty() {
        return Ok(());
    }
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let url = format!("{base}/messages/batchDelete");
    let payload = json!({ "ids": remote_message_ids });
    let (status, body, _) = send_gmail_with_retry(
        || client.post(&url).bearer_auth(access_token).json(&payload),
        "Gmail batchDelete",
        retry_429_base_ms,
        4,
        true,
    )
    .await?;
    if status == 403 && !is_gmail_rate_limit_error(status, &body) {
        return Err(
            "Permanent delete requires full Gmail scope (moved to Trash; empty Trash in Gmail web)"
                .into(),
        );
    }
    if !(200..300).contains(&status) && status != 404 {
        return Err(format_gmail_api_error("Gmail batchDelete", status, &body));
    }
    Ok(())
}

pub async fn delete_threads(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_thread_ids: &[String],
    retry_429_base_ms: u64,
) -> Result<(), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    for tid in remote_thread_ids {
        let url = format!("{base}/threads/{tid}");
        let (status, body, _) = send_gmail_with_retry(
            || client.delete(&url).bearer_auth(access_token),
            "Gmail delete",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        if status == 403 && !is_gmail_rate_limit_error(status, &body) {
            return Err(
                "Permanent delete requires full Gmail scope (moved to Trash; empty Trash in Gmail web)"
                    .into(),
            );
        }
        if !(200..300).contains(&status) && status != 404 {
            return Err(format_gmail_api_error("Gmail delete", status, &body));
        }
    }
    Ok(())
}

pub async fn download_attachment(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_message_id: &str,
    attachment_id: &str,
) -> Result<Vec<u8>, String> {
    download_attachment_with_refresh(acc, access_token, remote_message_id, attachment_id, None, None)
        .await
        .map(|(bytes, _)| bytes)
}

/// Downloads a Gmail attachment, automatically refreshing Gmail's volatile `attachmentId`
/// via `messages.get?format=full` (matching by stable `partId` or filename) if the cached id expired.
pub async fn download_attachment_with_refresh(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_message_id: &str,
    attachment_id: &str,
    stable_part_id: Option<&str>,
    filename: Option<&str>,
) -> Result<(Vec<u8>, String), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    match fetch_attachment_bytes(&client, base, access_token, remote_message_id, attachment_id).await {
        Ok(bytes) => Ok((bytes, attachment_id.to_string())),
        Err((status, err)) if matches!(status, 400 | 404) && (stable_part_id.is_some() || filename.is_some()) => {
            // Re-fetch message metadata to obtain a fresh volatile `attachmentId`.
            let resp = client
                .get(format!("{base}/messages/{remote_message_id}?format=full"))
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|e| format!("Gmail attachment refresh failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(err);
            }
            let body: Value = resp.json().await.map_err(|_| err.clone())?;
            let mut plain = String::new();
            let mut html = String::new();
            let mut parts = Vec::new();
            let mut ext_bodies = Vec::new();
            walk_gmail_parts(
                &body["payload"],
                &mut plain,
                &mut html,
                &mut parts,
                &mut ext_bodies,
            );
            let fresh_id = stable_part_id
                .and_then(|pid| {
                    parts
                        .iter()
                        .find(|p| !p.part_id.is_empty() && p.part_id == pid)
                        .map(|p| p.attachment_id.clone())
                        .or_else(|| {
                            ext_bodies
                                .iter()
                                .find(|p| !p.part_id.is_empty() && p.part_id == pid)
                                .map(|p| p.attachment_id.clone())
                        })
                })
                .or_else(|| {
                    filename.and_then(|fnm| {
                        parts
                            .iter()
                            .find(|p| p.filename.eq_ignore_ascii_case(fnm))
                            .map(|p| p.attachment_id.clone())
                    })
                })
                .ok_or(err)?;
            let bytes =
                fetch_attachment_bytes(&client, base, access_token, remote_message_id, &fresh_id)
                    .await
                    .map_err(|(_, e)| e)?;
            Ok((bytes, fresh_id))
        }
        Err((_, err)) => Err(err),
    }
}

async fn fetch_attachment_bytes(
    client: &Client,
    base: &str,
    access_token: &str,
    remote_message_id: &str,
    attachment_id: &str,
) -> Result<Vec<u8>, (u16, String)> {
    let url = format!("{base}/messages/{remote_message_id}/attachments/{attachment_id}");
    let (status, body_text, _) = send_gmail_with_retry(
        || client.get(&url).bearer_auth(access_token),
        "Gmail attachment",
        500,
        4,
        true,
    )
    .await
    .map_err(|e| (0, e))?;
    if !(200..300).contains(&status) {
        return Err((
            status,
            format_gmail_api_error("Gmail attachment", status, &body_text),
        ));
    }
    let body: Value = serde_json::from_str(&body_text).map_err(|e| (status, e.to_string()))?;
    let data = body["data"]
        .as_str()
        .ok_or_else(|| (status, "Gmail attachment missing data".to_string()))?;
    URL_SAFE_NO_PAD
        .decode(data.trim_end_matches('='))
        .map_err(|e| (status, format!("Gmail attachment base64 decode failed: {e}")))
}

pub async fn save_draft(
    acc: &StoredAccountRow,
    access_token: &str,
    draft: &MailDraftRecord,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
    retry_429_base_ms: u64,
) -> Result<String, String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let raw = URL_SAFE_NO_PAD.encode(build_rfc5322_message(draft, inline_parts, file_attachments));
    let mut msg = json!({ "raw": raw });
    if let Some(tid) = draft
        .remote_thread_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        msg["threadId"] = json!(tid);
    }
    let payload = json!({ "message": msg });
    let existing_did = draft
        .remote_draft_id
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let (mut status, mut body_text, _) = if let Some(did) = existing_did {
        let url = format!("{base}/drafts/{did}");
        send_gmail_with_retry(
            || client.put(&url).bearer_auth(access_token).json(&payload),
            "Gmail save draft",
            retry_429_base_ms,
            4,
            true,
        )
        .await?
    } else {
        let url = format!("{base}/drafts");
        send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&payload),
            "Gmail save draft",
            retry_429_base_ms,
            4,
            true,
        )
        .await?
    };
    // If updating a stale/deleted Gmail draft ID returned 404, fall back to creating a fresh draft.
    if status == 404 && existing_did.is_some() {
        let url = format!("{base}/drafts");
        let (st, bt, _) = send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&payload),
            "Gmail save draft fallback",
            retry_429_base_ms,
            4,
            true,
        )
        .await?;
        status = st;
        body_text = bt;
    }
    if !(200..300).contains(&status) {
        return Err(format_gmail_api_error(
            "Gmail save draft",
            status,
            &body_text,
        ));
    }
    let body: Value = serde_json::from_str(&body_text).map_err(|e| e.to_string())?;
    body["id"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "Gmail draft missing id".into())
}

pub async fn discard_draft(
    acc: &StoredAccountRow,
    access_token: &str,
    remote_draft_id: &str,
    retry_429_base_ms: u64,
) -> Result<(), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let url = format!("{base}/drafts/{remote_draft_id}");
    let (status, body, _) = send_gmail_with_retry(
        || client.delete(&url).bearer_auth(access_token),
        "Gmail discard",
        retry_429_base_ms,
        4,
        true,
    )
    .await?;
    if !(200..300).contains(&status) && status != 404 {
        return Err(format_gmail_api_error("Gmail discard", status, &body));
    }
    Ok(())
}

pub async fn send_draft(
    acc: &StoredAccountRow,
    access_token: &str,
    draft: &MailDraftRecord,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
    retry_429_base_ms: u64,
) -> Result<(), String> {
    let base = gmail_api_base(acc)?;
    let client = http_client()?;
    let raw = URL_SAFE_NO_PAD.encode(build_rfc5322_message(draft, inline_parts, file_attachments));
    let mut msg = json!({ "raw": raw });
    if let Some(tid) = draft
        .remote_thread_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        msg["threadId"] = json!(tid);
    }
    let existing_did = draft
        .remote_draft_id
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    // Retry send ONLY on explicit 429/403 rate-limit rejection (never 5xx!) so we never duplicate mail.
    let (mut status, mut body_text, _) = if let Some(did) = existing_did {
        let url = format!("{base}/drafts/send");
        let payload = json!({ "id": did, "message": msg });
        send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&payload),
            "Gmail send",
            retry_429_base_ms,
            4,
            false,
        )
        .await?
    } else {
        let url = format!("{base}/messages/send");
        send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&msg),
            "Gmail send",
            retry_429_base_ms,
            4,
            false,
        )
        .await?
    };
    // If `drafts/send` returned 404 because the server draft was removed externally, send raw directly.
    if status == 404 && existing_did.is_some() {
        let url = format!("{base}/messages/send");
        let (st, bt, _) = send_gmail_with_retry(
            || client.post(&url).bearer_auth(access_token).json(&msg),
            "Gmail send fallback",
            retry_429_base_ms,
            4,
            false,
        )
        .await?;
        status = st;
        body_text = bt;
    }
    if !(200..300).contains(&status) {
        return Err(format_gmail_api_error("Gmail send", status, &body_text));
    }
    Ok(())
}

fn extract_gmail_headers(payload: &Value) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(headers) = payload["headers"].as_array() {
        for h in headers {
            if let (Some(k), Some(v)) = (h["name"].as_str(), h["value"].as_str()) {
                map.insert(k.to_ascii_lowercase(), v.to_string());
            }
        }
    }
    map
}

fn split_display_email(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.rfind('<')
        && let Some(end) = trimmed[start + 1..].find('>')
    {
        let email = trimmed[start + 1..start + 1 + end].trim().to_string();
        let name = trimmed[..start].trim().trim_matches('"').to_string();
        let display = if name.is_empty() { email.clone() } else { name };
        return (display, email);
    }
    (trimmed.to_string(), trimmed.to_string())
}

struct GmailPartMeta {
    part_id: String,
    attachment_id: String,
    content_id: Option<String>,
    filename: String,
    mime_type: String,
    size_bytes: u64,
    is_inline: bool,
    is_explicit_attachment: bool,
    inline_bytes: Option<Vec<u8>>,
}

struct GmailExternalBodyMeta {
    part_id: String,
    attachment_id: String,
    mime_type: String,
    content_type: String,
    size_bytes: u64,
}

pub(crate) fn decode_body_with_charset(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some(ct) = content_type {
        for param in ct.split(';').skip(1) {
            if let Some((k, v)) = param.split_once('=')
                && k.trim().eq_ignore_ascii_case("charset")
            {
                let label = v.trim().trim_matches('"').trim_matches('\'');
                if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) {
                    let (cow, _, _) = enc.decode(bytes);
                    return cow.into_owned();
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn walk_gmail_parts(
    part: &Value,
    plain: &mut String,
    html: &mut String,
    attachments: &mut Vec<GmailPartMeta>,
    ext_bodies: &mut Vec<GmailExternalBodyMeta>,
) {
    let mime = part["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
    let filename = part["filename"].as_str().unwrap_or("").to_string();
    let part_id = part["partId"].as_str().unwrap_or("").to_string();
    let headers = extract_gmail_headers(part);
    let content_id = headers
        .get("content-id")
        .map(|s| s.trim().trim_matches(&['<', '>'][..]).to_string())
        .filter(|s| !s.is_empty());
    let disposition = headers
        .get("content-disposition")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if let Some(att_id) = part["body"]["attachmentId"].as_str()
        && !att_id.is_empty()
    {
        let is_explicit_attachment = disposition.starts_with("attachment");
        // Large Gmail `text/html` or `text/plain` display bodies are externalized via
        // `body.attachmentId` with no filename, no Content-ID, and non-attachment disposition.
        // Persist them distinctly for lazy resolution on thread open (zero sync downloads, never
        // exposed as user attachment chips!).
        if !is_explicit_attachment
            && filename.is_empty()
            && content_id.is_none()
            && matches!(mime.as_str(), "text/plain" | "text/html")
        {
            ext_bodies.push(GmailExternalBodyMeta {
                part_id,
                attachment_id: att_id.to_string(),
                mime_type: mime,
                content_type: headers.get("content-type").cloned().unwrap_or_default(),
                size_bytes: part["body"]["size"].as_u64().unwrap_or(0),
            });
            return;
        }
        let is_inline = disposition.starts_with("inline")
            || (!is_explicit_attachment && content_id.is_some());
        attachments.push(GmailPartMeta {
            part_id,
            attachment_id: att_id.to_string(),
            content_id,
            filename: if filename.is_empty() {
                "attachment".into()
            } else {
                filename
            },
            mime_type: if mime.is_empty() {
                "application/octet-stream".into()
            } else {
                mime
            },
            size_bytes: part["body"]["size"].as_u64().unwrap_or(0),
            is_inline,
            is_explicit_attachment,
            inline_bytes: None,
        });
        return;
    }

    if let Some(data) = part["body"]["data"].as_str()
        && !data.is_empty()
        && let Ok(bytes) = URL_SAFE_NO_PAD.decode(data.trim_end_matches('='))
    {
        if filename.is_empty() && mime == "text/plain" {
            let text =
                decode_body_with_charset(&bytes, headers.get("content-type").map(String::as_str));
            if !plain.is_empty() {
                plain.push('\n');
            }
            plain.push_str(&text);
        } else if filename.is_empty() && mime == "text/html" {
            let text =
                decode_body_with_charset(&bytes, headers.get("content-type").map(String::as_str));
            html.push_str(&text);
        } else if content_id.is_some() && mime.starts_with("image/") {
            let size_bytes = bytes.len() as u64;
            attachments.push(GmailPartMeta {
                part_id,
                attachment_id: String::new(),
                content_id,
                filename: if filename.is_empty() {
                    "inline.img".into()
                } else {
                    filename
                },
                mime_type: mime,
                size_bytes,
                is_inline: true,
                is_explicit_attachment: false,
                inline_bytes: Some(bytes),
            });
            return;
        }
    }

    if let Some(children) = part["parts"].as_array() {
        for c in children {
            walk_gmail_parts(c, plain, html, attachments, ext_bodies);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_403_rate_limit_classifier_distinguishes_quota_from_permissions() {
        let user_rl = r#"{"error":{"code":403,"message":"User-rate limit exceeded. Retry after 2026-12-04T22:30:00Z","errors":[{"message":"User-rate limit exceeded.","domain":"usageLimits","reason":"userRateLimitExceeded"}]}}"#;
        assert!(is_gmail_rate_limit_error(403, user_rl));
        let fmt = format_gmail_api_error("Gmail flags", 403, user_rl);
        assert!(fmt.contains("Gmail flags HTTP 403 (userRateLimitExceeded)"), "{fmt}");
        assert!(is_rate_limit_error_message(&fmt));

        let rl = r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"rateLimitExceeded"}]}}"#;
        assert!(is_gmail_rate_limit_error(403, rl));
        assert!(is_gmail_rate_limit_error(429, ""));

        let perm = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED","errors":[{"reason":"insufficientPermissions"}]}}"#;
        assert!(!is_gmail_rate_limit_error(403, perm));
        let fmt_perm = format_gmail_api_error("Gmail flags", 403, perm);
        assert!(!is_rate_limit_error_message(&fmt_perm));
        assert!(fmt_perm.contains("insufficientPermissions"), "{fmt_perm}");

        let daily = r#"{"error":{"code":403,"message":"Daily Limit Exceeded","errors":[{"reason":"dailyLimitExceeded"}]}}"#;
        assert!(!is_gmail_rate_limit_error(403, daily));
    }
}
