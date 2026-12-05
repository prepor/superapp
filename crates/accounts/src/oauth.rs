//! Shared Google OAuth 2.0 PKCE (S256), union-scope consent, identity verification (`sub`),
//! and serialized per-account token refresh shared across Mail and Calendar.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

use crate::credentials::{CredentialStore, StoredSecret};

pub const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";

pub const SCOPE_OPENID: &str = "openid";
pub const SCOPE_EMAIL: &str = "email";
pub const SCOPE_PROFILE: &str = "profile";
pub const SCOPE_GMAIL_MODIFY: &str = "https://www.googleapis.com/auth/gmail.modify";
pub const SCOPE_GMAIL_SETTINGS: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
pub const SCOPE_GMAIL_FULL: &str = "https://mail.google.com/";
pub const SCOPE_CALENDAR_LIST_RO: &str =
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly";
pub const SCOPE_CALENDAR_EVENTS: &str = "https://www.googleapis.com/auth/calendar.events";
pub const SCOPE_CALENDAR_FREEBUSY: &str =
    "https://www.googleapis.com/auth/calendar.events.freebusy";
pub const SCOPE_CALENDAR_FULL: &str = "https://www.googleapis.com/auth/calendar";

pub const GMAIL_ONLY_SCOPES: &str =
    "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/gmail.settings.basic openid email profile";

/// Builds the union scope string required for the requested services.
/// Google's installed-app OAuth does not support incremental authorization, so
/// enabling Calendar on an existing Gmail connection requests the union of enabled services.
pub fn union_scopes(mail_enabled: bool, calendar_enabled: bool) -> String {
    let mut scopes = Vec::new();
    if mail_enabled {
        scopes.push(SCOPE_GMAIL_MODIFY);
        scopes.push(SCOPE_GMAIL_SETTINGS);
    }
    if calendar_enabled {
        scopes.push(SCOPE_CALENDAR_LIST_RO);
        scopes.push(SCOPE_CALENDAR_EVENTS);
        scopes.push(SCOPE_CALENDAR_FREEBUSY);
    }
    scopes.push(SCOPE_OPENID);
    scopes.push(SCOPE_EMAIL);
    scopes.push(SCOPE_PROFILE);
    scopes.join(" ")
}

/// Parses a space-separated OAuth scope string into a deduplicated set.
pub fn parse_scope_set(raw: &str) -> BTreeSet<String> {
    raw.split_whitespace()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Returns `true` iff `granted_scopes` satisfies Superapp Mail's Gmail requirements.
pub fn scopes_cover_mail(granted_scopes: &str) -> bool {
    let set = parse_scope_set(granted_scopes);
    let has_modify = set.contains(SCOPE_GMAIL_MODIFY) || set.contains(SCOPE_GMAIL_FULL);
    let has_settings = set.contains(SCOPE_GMAIL_SETTINGS) || set.contains(SCOPE_GMAIL_FULL);
    has_modify && has_settings
}

/// Returns `true` iff `granted_scopes` satisfies Superapp Calendar's Google Calendar v3 requirements.
pub fn scopes_cover_calendar(granted_scopes: &str) -> bool {
    let set = parse_scope_set(granted_scopes);
    if set.contains(SCOPE_CALENDAR_FULL) {
        return true;
    }
    set.contains(SCOPE_CALENDAR_LIST_RO)
        && set.contains(SCOPE_CALENDAR_EVENTS)
        && set.contains(SCOPE_CALENDAR_FREEBUSY)
}

/// Validates that `token_url` is Google's official OAuth token endpoint.
pub fn validate_production_google_token_url(token_url: &str) -> Result<(), String> {
    if token_url != GOOGLE_TOKEN_URL {
        return Err("refusing non-Google OAuth token endpoint".into());
    }
    Ok(())
}

/// Validates that `userinfo_url` is Google's official OpenID Connect userinfo endpoint.
pub fn validate_production_google_userinfo_url(userinfo_url: &str) -> Result<(), String> {
    if userinfo_url != GOOGLE_USERINFO_URL {
        return Err("refusing non-Google OAuth userinfo endpoint".into());
    }
    Ok(())
}

#[cfg(feature = "test-harness")]
fn is_allowed_test_loopback(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://[::1]:")
        || url.starts_with("http://localhost:")
}

fn check_token_url(token_url: &str) -> Result<(), String> {
    if let Err(err) = validate_production_google_token_url(token_url) {
        #[cfg(feature = "test-harness")]
        let allowed = is_allowed_test_loopback(token_url);
        #[cfg(not(feature = "test-harness"))]
        let allowed = false;
        if !allowed {
            return Err(err);
        }
    }
    Ok(())
}

fn check_userinfo_url(userinfo_url: &str) -> Result<(), String> {
    if let Err(err) = validate_production_google_userinfo_url(userinfo_url) {
        #[cfg(feature = "test-harness")]
        let allowed = is_allowed_test_loopback(userinfo_url);
        #[cfg(not(feature = "test-harness"))]
        let allowed = false;
        if !allowed {
            return Err(err);
        }
    }
    Ok(())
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

/// Builds a Google OAuth 2.0 PKCE authorization URL for explicit requested scopes and optional `login_hint`.
pub fn build_oauth_url_with_scopes(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    scopes: &str,
    login_hint: Option<&str>,
) -> Result<String, String> {
    let mut url = Url::parse(GOOGLE_AUTH_URL).map_err(|e| e.to_string())?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", scopes)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &pkce.state)
            .append_pair("access_type", "offline")
            .append_pair("include_granted_scopes", "true")
            .append_pair("prompt", "consent");
        if let Some(hint) = login_hint.map(str::trim).filter(|s| !s.is_empty()) {
            qp.append_pair("login_hint", hint);
        }
    }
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
    expected_state: Arc<str>,
    return_deep_link: Option<Arc<str>>,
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
             <p>Returning to Superapp to finish connecting your Google account. You can close this tab.</p>\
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

pub async fn await_loopback_code(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String, String> {
    await_loopback_code_with_return(listener, expected_state, None).await
}

pub async fn await_loopback_code_with_return(
    listener: TcpListener,
    expected_state: &str,
    return_deep_link: Option<&str>,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let expected: Arc<str> = Arc::from(expected_state);
    let return_link: Option<Arc<str>> = sanitize_return_deep_link(return_deep_link).map(Arc::from);
    let sem = Arc::new(tokio::sync::Semaphore::new(32));
    let (res_tx, mut res_rx) = tokio::sync::mpsc::channel::<Result<String, String>>(4);

    loop {
        tokio::select! {
            biased;
            Some(outcome) = res_rx.recv() => {
                return outcome;
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err("Google OAuth sign-in timed out".into());
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(|e| format!("loopback accept failed: {e}"))?;
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                tokio::spawn(handle_loopback_connection(
                    stream,
                    Arc::clone(&expected),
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
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

fn default_expires() -> i64 {
    3600
}

#[derive(Clone, Debug)]
pub struct GoogleOAuthExchange {
    pub secret: StoredSecret,
    pub granted_scopes: String,
    pub id_token: Option<String>,
    pub returned_refresh_token: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleIdentity {
    pub sub: String,
    pub email: String,
    pub name: String,
}

fn oauth_http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Superapp/2.0")
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

/// Exchanges a Google OAuth 2.0 PKCE authorization code for tokens + granted scopes.
pub async fn exchange_oauth_code_at(
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
    token_url: &str,
) -> Result<GoogleOAuthExchange, String> {
    check_token_url(token_url)?;
    let client = oauth_http_client()?;
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("code", code),
        ("code_verifier", verifier),
    ];
    if let Some(sec) = client_secret.filter(|s| !s.trim().is_empty()) {
        form.push(("client_secret", sec));
    }
    let resp = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Google token exchange failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Google token exchange HTTP {status}: {body}"));
    }
    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Google token parse failed: {e}"))?;
    let now = Utc::now().timestamp_millis();
    let returned_refresh_token = tok
        .refresh_token
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let refresh_token = tok.refresh_token.unwrap_or_default();
    let granted_scopes = tok.scope.unwrap_or_default();
    Ok(GoogleOAuthExchange {
        secret: StoredSecret::GmailOAuth {
            client_id: client_id.to_string(),
            client_secret: client_secret.map(ToString::to_string),
            access_token: tok.access_token,
            refresh_token,
            expires_at_ms: now + (tok.expires_in - 60).max(60) * 1000,
        },
        granted_scopes,
        id_token: tok.id_token,
        returned_refresh_token,
    })
}

/// Fetches verified Google user identity (`sub`, `email`, `name`) from OpenID Connect `/userinfo`.
pub async fn fetch_google_userinfo_at(
    access_token: &str,
    userinfo_url: &str,
) -> Result<GoogleIdentity, String> {
    check_userinfo_url(userinfo_url)?;
    let client = oauth_http_client()?;
    let resp = client
        .get(userinfo_url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Google userinfo failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Google userinfo HTTP {status}: {body}"));
    }
    #[derive(Deserialize)]
    struct UserInfoResp {
        #[serde(default)]
        sub: String,
        #[serde(default)]
        email: String,
        #[serde(default)]
        name: String,
    }
    let info: UserInfoResp = resp
        .json()
        .await
        .map_err(|e| format!("Google userinfo parse failed: {e}"))?;
    if info.email.trim().is_empty() {
        return Err("Google userinfo did not return an email address".into());
    }
    Ok(GoogleIdentity {
        sub: info.sub.trim().to_string(),
        email: info.email.trim().to_string(),
        name: info.name.trim().to_string(),
    })
}

/// Refreshes an expired Google OAuth access token at `token_url`.
pub async fn refresh_access_token_at(
    secret: &StoredSecret,
    token_url: &str,
) -> Result<StoredSecret, String> {
    check_token_url(token_url)?;
    let StoredSecret::GmailOAuth {
        client_id,
        client_secret,
        refresh_token,
        ..
    } = secret
    else {
        return Err("Not a Google OAuth secret".into());
    };
    if refresh_token.trim().is_empty() {
        return Err("Google OAuth refresh token missing; please reconnect account".into());
    }
    let client = oauth_http_client()?;
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("client_id", client_id.as_str()),
        ("refresh_token", refresh_token.as_str()),
    ];
    if let Some(sec) = client_secret.as_deref().filter(|s| !s.trim().is_empty()) {
        form.push(("client_secret", sec));
    }
    let resp = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Google token refresh failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Google token refresh HTTP {status}: {body}"));
    }
    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Google refresh parse failed: {e}"))?;
    let now = Utc::now().timestamp_millis();
    Ok(StoredSecret::GmailOAuth {
        client_id: client_id.clone(),
        client_secret: client_secret.clone(),
        access_token: tok.access_token,
        refresh_token: tok
            .refresh_token
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| refresh_token.clone()),
        expires_at_ms: now + (tok.expires_in - 60).max(60) * 1000,
    })
}

/// Context about an existing account being reconnected / having services changed.
#[derive(Clone, Debug)]
pub struct ReconsentTarget {
    pub account_id: String,
    pub existing_google_sub: String,
    pub existing_email: String,
    pub existing_granted_scopes: String,
    pub existing_mail_enabled: bool,
    pub existing_calendar_enabled: bool,
    pub existing_secret: Option<StoredSecret>,
}

/// Result of validating and merging a fresh Google OAuth grant with an optional existing account.
#[derive(Clone, Debug)]
pub struct ValidatedGoogleGrant {
    pub merged_secret: StoredSecret,
    pub granted_scopes: String,
    pub mail_enabled: bool,
    pub calendar_enabled: bool,
    pub partial_warning: Option<String>,
}

/// Enforces all union-scope & identity safety invariants before persisting a Google OAuth grant:
/// 1. When reconnecting an existing account with a verified `google_sub`, a different `sub` is rejected.
/// 2. A partial consent that drops Mail on an account where Mail is enabled NEVER replaces the working grant.
/// 3. Missing `refresh_token` in the response preserves the prior refresh token ONLY if prior scopes
///    already covered the requested services; otherwise rejects cleanly without clobbering.
pub fn validate_and_merge_reconsent(
    target: Option<&ReconsentTarget>,
    identity: &GoogleIdentity,
    exchange: &GoogleOAuthExchange,
    want_mail: bool,
    want_calendar: bool,
) -> Result<ValidatedGoogleGrant, String> {
    let effective_want_mail = want_mail || target.is_some_and(|t| t.existing_mail_enabled);
    let effective_want_cal = want_calendar || target.is_some_and(|t| t.existing_calendar_enabled);

    if let Some(t) = target {
        if !t.existing_google_sub.is_empty() {
            if identity.sub.trim().is_empty() {
                return Err(format!(
                    "Could not verify Google account identity (sub missing) while reconnecting {}; existing account was left unchanged",
                    t.existing_email
                ));
            }
            if t.existing_google_sub != identity.sub {
                return Err(format!(
                    "Signed in as {} (different Google identity) while reconnecting {}; existing account was left unchanged",
                    identity.email, t.existing_email
                ));
            }
        } else if !t.existing_email.is_empty()
            && !t.existing_email.eq_ignore_ascii_case(&identity.email)
        {
            return Err(format!(
                "Signed in as {} while reconnecting {}; existing account was left unchanged",
                identity.email, t.existing_email
            ));
        }
    }

    // If token response omitted `scope` (e.g. minimal mock servers), treat requested union as granted.
    let granted_scopes = if exchange.granted_scopes.trim().is_empty() {
        union_scopes(effective_want_mail, effective_want_cal)
    } else {
        exchange.granted_scopes.clone()
    };

    let has_mail = scopes_cover_mail(&granted_scopes);
    let has_cal = scopes_cover_calendar(&granted_scopes);

    if let Some(t) = target
        && t.existing_mail_enabled
        && !has_mail
    {
        return Err(
            "Google consent did not include Gmail access; kept your existing Mail grant intact"
                .into(),
        );
    }
    if let Some(t) = target
        && t.existing_calendar_enabled
        && !has_cal
    {
        return Err(
            "Google consent did not include Calendar access; kept your existing Calendar grant intact. Reconnect from Accounts to grant both Mail and Calendar."
                .into(),
        );
    }

    if want_mail && !has_mail && !want_calendar {
        return Err("Google consent did not grant required Gmail permissions".into());
    }
    if want_calendar && !has_cal && !effective_want_mail {
        return Err("Google consent did not grant required Google Calendar permissions".into());
    }

    let merged_secret = match &exchange.secret {
        StoredSecret::GmailOAuth {
            client_id,
            client_secret,
            access_token,
            refresh_token,
            expires_at_ms,
        } => {
            let final_refresh = if exchange.returned_refresh_token && !refresh_token.is_empty() {
                refresh_token.clone()
            } else if let Some(StoredSecret::GmailOAuth {
                refresh_token: old_rt,
                ..
            }) = target.and_then(|t| t.existing_secret.as_ref())
                && !old_rt.trim().is_empty()
            {
                let old_scopes = target
                    .map(|t| t.existing_granted_scopes.as_str())
                    .unwrap_or("");
                let old_covers_requested = (!effective_want_mail || scopes_cover_mail(old_scopes))
                    && (!effective_want_cal || scopes_cover_calendar(old_scopes));
                if old_covers_requested {
                    old_rt.clone()
                } else {
                    return Err(
                        "Google did not return a refresh token for the newly added scopes; reconnect and approve consent"
                            .into(),
                    );
                }
            } else if target.is_none() {
                // Fresh sign-in where mock or Google omitted refresh_token: allow access-only if non-empty
                // only when existing code expects it, otherwise keep empty so refresh prompts reconnect.
                refresh_token.clone()
            } else {
                return Err(
                    "Google did not return a refresh token; reconnect and approve offline access"
                        .into(),
                );
            };
            StoredSecret::GmailOAuth {
                client_id: client_id.clone(),
                client_secret: client_secret.clone(),
                access_token: access_token.clone(),
                refresh_token: final_refresh,
                expires_at_ms: *expires_at_ms,
            }
        }
        other => other.clone(),
    };

    let partial_warning = if want_calendar && !has_cal {
        Some(
            "Google Calendar permission was not granted during consent; Mail remains enabled"
                .into(),
        )
    } else if want_mail && !has_mail {
        Some("Gmail permission was not granted during consent".into())
    } else {
        None
    };

    Ok(ValidatedGoogleGrant {
        merged_secret,
        granted_scopes,
        mail_enabled: effective_want_mail && has_mail,
        calendar_enabled: effective_want_cal && has_cal,
        partial_warning,
    })
}

/// Serialized per-account Google OAuth access-token manager shared across `MailEngine` and
/// `CalendarEngine` so concurrent Mail + Calendar syncs never race on token refreshes.
pub struct GoogleTokenManager {
    creds: Arc<dyn CredentialStore>,
    token_url: String,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl GoogleTokenManager {
    pub fn new(creds: Arc<dyn CredentialStore>) -> Self {
        Self::with_token_url(creds, GOOGLE_TOKEN_URL)
    }

    pub fn with_token_url(creds: Arc<dyn CredentialStore>, token_url: impl Into<String>) -> Self {
        Self {
            creds,
            token_url: token_url.into(),
            locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    pub fn credential_store(&self) -> &Arc<dyn CredentialStore> {
        &self.creds
    }

    fn lock_for(&self, account_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(account_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Returns a valid Google OAuth access token for `account_id`, refreshing & persisting
    /// atomically under a per-account async mutex if expired or within 60s of expiry.
    pub async fn ensure_access_token(&self, account_id: &str) -> Result<String, String> {
        let acct_lock = self.lock_for(account_id);
        let _guard = acct_lock.lock().await;

        let secret = self
            .creds
            .get(account_id)
            .map_err(|e| format!("Credential read failed: {e}"))?
            .ok_or_else(|| format!("Missing OAuth credentials for {account_id}"))?;

        let now = Utc::now().timestamp_millis();
        match &secret {
            StoredSecret::GmailOAuth {
                access_token,
                expires_at_ms,
                ..
            } if !access_token.is_empty() && *expires_at_ms > now + 60_000 => {
                Ok(access_token.clone())
            }
            StoredSecret::GmailOAuth { .. } => {
                let refreshed = refresh_access_token_at(&secret, &self.token_url).await?;
                self.creds
                    .set(account_id, &refreshed)
                    .map_err(|e| format!("Credential save failed after refresh: {e}"))?;
                match refreshed {
                    StoredSecret::GmailOAuth { access_token, .. } => Ok(access_token),
                    _ => Err("Unexpected secret type after refresh".into()),
                }
            }
            StoredSecret::FastmailToken { .. } => {
                Err(format!("{account_id} is a Fastmail account, not Google OAuth"))
            }
        }
    }

    /// Atomically persists a freshly obtained OAuth secret under the same per-account lock used by
    /// token refresh, preventing an in-flight refresh of an old secret from clobbering a new grant.
    pub async fn store_secret_locked(
        &self,
        account_id: &str,
        secret: &StoredSecret,
    ) -> Result<(), String> {
        let acct_lock = self.lock_for(account_id);
        let _guard = acct_lock.lock().await;
        self.creds
            .set(account_id, secret)
            .map_err(|e| format!("Credential save failed: {e}"))
    }

    /// Forces an immediate access-token refresh (e.g. after receiving HTTP 401 from Google).
    pub async fn force_refresh_access_token(&self, account_id: &str) -> Result<String, String> {
        self.force_refresh_if_unchanged(account_id, None).await
    }

    /// Refreshes the access token unless a concurrent caller has already rotated it away from
    /// `failed_access_token` to a non-expiring token.
    pub async fn force_refresh_if_unchanged(
        &self,
        account_id: &str,
        failed_access_token: Option<&str>,
    ) -> Result<String, String> {
        let acct_lock = self.lock_for(account_id);
        let _guard = acct_lock.lock().await;

        let secret = self
            .creds
            .get(account_id)
            .map_err(|e| format!("Credential read failed: {e}"))?
            .ok_or_else(|| format!("Missing OAuth credentials for {account_id}"))?;
        let now = Utc::now().timestamp_millis();
        if let Some(failed) = failed_access_token
            && let StoredSecret::GmailOAuth {
                access_token,
                expires_at_ms,
                ..
            } = &secret
            && !access_token.is_empty()
            && access_token != failed
            && *expires_at_ms > now + 60_000
        {
            return Ok(access_token.clone());
        }
        let refreshed = refresh_access_token_at(&secret, &self.token_url).await?;
        self.creds
            .set(account_id, &refreshed)
            .map_err(|e| format!("Credential save failed after refresh: {e}"))?;
        match refreshed {
            StoredSecret::GmailOAuth { access_token, .. } => Ok(access_token),
            _ => Err("Unexpected secret type after refresh".into()),
        }
    }
}
