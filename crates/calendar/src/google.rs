//! Native Google Calendar REST API v3 client implementing [`CalendarProvider`].
//!
//! Security & reliability guarantees:
//! - Production base URL is locked strictly to `https://www.googleapis.com/calendar/v3`.
//!   Custom loopback overrides are compiled ONLY under `#[cfg(feature = "test-harness")]`.
//! - Uses `reqwest::redirect::Policy::none()` to prevent open-redirect token leakage / SSRF.
//! - Retries HTTP `429` and Google `403` rate-limit errors (`rateLimitExceeded` /
//!   `userRateLimitExceeded` / `quotaExceeded`) honoring `Retry-After` with bounded backoff.
//! - Enforces Google FreeBusy batching limits (≤ 50 calendars per request, ≤ 14 days span).

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, IF_MATCH};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use superapp_core::calendar_model::{
    CalendarAccessRole, CalendarAttendee, RsvpStatus, extract_video_call,
};
use url::Url;

use crate::provider::{
    BoxFuture, CalendarProvider, ProviderBusyInterval, ProviderCalendar, ProviderError,
    ProviderEvent, ProviderFreeBusyCalendar, ProviderFreeBusyRequest, ProviderFreeBusyResponse,
    SendUpdates,
};

pub const GOOGLE_CALENDAR_API_BASE: &str = "https://www.googleapis.com/calendar/v3";
pub const MAX_FREEBUSY_CALENDARS_PER_BATCH: usize = 50;
pub const MAX_FREEBUSY_SPAN_DAYS: i64 = 14;
const MAX_RATE_LIMIT_RETRIES: u32 = 4;

/// Strictly validates that a production Calendar API base URL targets Google Calendar v3 over HTTPS.
pub fn validate_production_calendar_api_base(raw: &str) -> Result<(), ProviderError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = Url::parse(trimmed)
        .map_err(|e| ProviderError::BadRequest(format!("invalid Calendar API URL: {e}")))?;
    if url.scheme() != "https" || url.host_str() != Some("www.googleapis.com") {
        return Err(ProviderError::Forbidden(format!(
            "untrusted Calendar API endpoint `{trimmed}` (must be https://www.googleapis.com/calendar/v3)"
        )));
    }
    if !url.path().starts_with("/calendar/v3") {
        return Err(ProviderError::Forbidden(format!(
            "unexpected Calendar API path `{}`",
            url.path()
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub struct GoogleCalendarProvider {
    client: Client,
    api_base: String,
    rate_limit_base_ms: u64,
}

impl GoogleCalendarProvider {
    pub fn production() -> Result<Self, ProviderError> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(45))
            .user_agent("SuperappCalendar/2.0")
            .build()
            .map_err(|e| ProviderError::Other(format!("http client init failed: {e}")))?;
        Ok(Self {
            client,
            api_base: GOOGLE_CALENDAR_API_BASE.to_string(),
            rate_limit_base_ms: 800,
        })
    }

    #[cfg(feature = "test-harness")]
    pub fn with_test_base_url(api_base: impl Into<String>, rate_limit_base_ms: u64) -> Self {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .user_agent("SuperappCalendar-Test/2.0")
            .build()
            .expect("test http client");
        Self {
            client,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            rate_limit_base_ms: rate_limit_base_ms.max(1),
        }
    }

    fn ensure_safe_endpoint(&self) -> Result<(), ProviderError> {
        #[cfg(not(feature = "test-harness"))]
        {
            validate_production_calendar_api_base(&self.api_base)?;
        }
        Ok(())
    }

    async fn send_with_retry(
        &self,
        method: Method,
        url: &str,
        access_token: &str,
        if_match: Option<&str>,
        json_body: Option<&Value>,
    ) -> Result<(StatusCode, String), ProviderError> {
        self.ensure_safe_endpoint()?;
        let mut attempt = 0u32;
        loop {
            let mut headers = HeaderMap::new();
            let auth_val = HeaderValue::from_str(&format!("Bearer {access_token}"))
                .map_err(|e| ProviderError::BadRequest(format!("invalid bearer token: {e}")))?;
            headers.insert(AUTHORIZATION, auth_val);
            if let Some(etag) = if_match
                && !etag.trim().is_empty()
                && let Ok(hv) = HeaderValue::from_str(etag.trim())
            {
                headers.insert(IF_MATCH, hv);
            }
            if json_body.is_some() {
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            }

            let mut req = self.client.request(method.clone(), url).headers(headers);
            if let Some(body) = json_body {
                req = req.json(body);
            }

            let resp: Response = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    return Err(ProviderError::Network(e.to_string()));
                }
            };

            let status = resp.status();
            let retry_after_secs = resp
                .headers()
                .get("retry-after")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());

            let text = resp
                .text()
                .await
                .map_err(|e| ProviderError::Network(format!("reading response body: {e}")))?;

            if status.is_success() {
                return Ok((status, text));
            }

            let is_rate_limit = status == StatusCode::TOO_MANY_REQUESTS
                || (status == StatusCode::FORBIDDEN && is_google_rate_limit_403(&text));

            if is_rate_limit && attempt < MAX_RATE_LIMIT_RETRIES {
                attempt += 1;
                let sleep_ms = retry_after_secs
                    .map(|s| {
                        // In test-harness with tiny base_ms, keep retries fast while still testing retry flow.
                        if self.rate_limit_base_ms <= 20 {
                            self.rate_limit_base_ms * attempt as u64
                        } else {
                            s.clamp(1, 30) * 1000
                        }
                    })
                    .unwrap_or_else(|| {
                        self.rate_limit_base_ms
                            .saturating_mul(1u64 << (attempt - 1))
                            .min(16_000)
                    });
                tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                continue;
            }

            return Err(classify_http_error(status, &text, retry_after_secs));
        }
    }
}

fn encode_seg(raw: &str) -> String {
    utf8_percent_encode(raw, NON_ALPHANUMERIC).to_string()
}

pub fn is_google_rate_limit_403(body: &str) -> bool {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(errors) = v
            .get("error")
            .and_then(|e| e.get("errors"))
            .and_then(|a| a.as_array())
    {
        for err in errors {
            if let Some(reason) = err.get("reason").and_then(|r| r.as_str())
                && matches!(
                    reason,
                    "rateLimitExceeded"
                        | "userRateLimitExceeded"
                        | "quotaExceeded"
                        | "calendarUsageLimitsExceeded"
                )
            {
                return true;
            }
        }
    }
    let lc = body.to_ascii_lowercase();
    lc.contains("ratelimitexceeded") || lc.contains("userratelimitexceeded")
}

fn extract_google_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
    {
        return msg.to_string();
    }
    let trimmed = body.trim();
    if trimmed.len() > 240 {
        format!("{}…", &trimmed[..trimmed.floor_char_boundary(240)])
    } else {
        trimmed.to_string()
    }
}

fn classify_http_error(
    status: StatusCode,
    body: &str,
    retry_after_secs: Option<u64>,
) -> ProviderError {
    let msg = extract_google_error_message(body);
    match status {
        StatusCode::PRECONDITION_FAILED => ProviderError::Conflict(msg),
        StatusCode::CONFLICT => ProviderError::AlreadyExists(msg),
        StatusCode::NOT_FOUND | StatusCode::GONE => ProviderError::NotFound(msg),
        StatusCode::UNAUTHORIZED => ProviderError::Unauthorized(msg),
        StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimited {
            retry_after_secs,
            message: msg,
        },
        StatusCode::FORBIDDEN => {
            if is_google_rate_limit_403(body) {
                ProviderError::RateLimited {
                    retry_after_secs,
                    message: msg,
                }
            } else {
                ProviderError::Forbidden(msg)
            }
        }
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            ProviderError::BadRequest(msg)
        }
        s if s.is_server_error() => ProviderError::Network(format!("HTTP {}: {msg}", s.as_u16())),
        s => ProviderError::Other(format!("HTTP {}: {msg}", s.as_u16())),
    }
}

impl CalendarProvider for GoogleCalendarProvider {
    fn list_calendars<'a>(
        &'a self,
        access_token: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ProviderCalendar>, ProviderError>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut page_token: Option<String> = None;

            for _ in 0..40 {
                let mut url = format!("{}/users/me/calendarList?maxResults=250", self.api_base);
                if let Some(ref tok) = page_token {
                    url.push_str("&pageToken=");
                    url.push_str(&encode_seg(tok));
                }
                let (_, body) = self
                    .send_with_retry(Method::GET, &url, access_token, None, None)
                    .await?;
                let parsed: Value = serde_json::from_str(&body)
                    .map_err(|e| ProviderError::Other(format!("invalid calendarList JSON: {e}")))?;
                if let Some(items) = parsed.get("items").and_then(|v| v.as_array()) {
                    for item in items {
                        if item.get("deleted").and_then(|v| v.as_bool()) == Some(true) {
                            continue;
                        }
                        let Some(remote_id) = item.get("id").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let title = item
                            .get("summaryOverride")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| item.get("summary").and_then(|v| v.as_str()))
                            .unwrap_or(remote_id)
                            .to_string();
                        let time_zone = item
                            .get("timeZone")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("UTC")
                            .to_string();
                        let access_role = item
                            .get("accessRole")
                            .and_then(|v| v.as_str())
                            .map(CalendarAccessRole::from_str_lossy)
                            .unwrap_or(CalendarAccessRole::Reader);
                        let is_primary =
                            item.get("primary").and_then(|v| v.as_bool()).unwrap_or(false);
                        let supports_meet = item
                            .get("conferenceProperties")
                            .and_then(|c| c.get("allowedConferenceSolutionTypes"))
                            .and_then(|a| a.as_array())
                            .is_some_and(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .any(|s| s == "hangoutsMeet")
                            });
                        out.push(ProviderCalendar {
                            remote_id: remote_id.to_string(),
                            title,
                            time_zone,
                            access_role,
                            is_primary,
                            supports_meet,
                        });
                    }
                }
                page_token = parsed
                    .get("nextPageToken")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if page_token.is_none() {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn list_events_window<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        account_email: &'a str,
        time_min: DateTime<Utc>,
        time_max: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<Vec<ProviderEvent>, ProviderError>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut page_token: Option<String> = None;
            let cal_seg = encode_seg(calendar_remote_id);
            let tmin = encode_seg(&time_min.to_rfc3339());
            let tmax = encode_seg(&time_max.to_rfc3339());

            for _ in 0..100 {
                let mut url = format!(
                    "{}/calendars/{cal_seg}/events?singleEvents=true&orderBy=startTime&showDeleted=false&maxResults=250&timeMin={tmin}&timeMax={tmax}",
                    self.api_base
                );
                if let Some(ref tok) = page_token {
                    url.push_str("&pageToken=");
                    url.push_str(&encode_seg(tok));
                }
                let (_, body) = self
                    .send_with_retry(Method::GET, &url, access_token, None, None)
                    .await?;
                let parsed: Value = serde_json::from_str(&body)
                    .map_err(|e| ProviderError::Other(format!("invalid events list JSON: {e}")))?;
                let default_tz = parsed
                    .get("timeZone")
                    .and_then(|v| v.as_str())
                    .unwrap_or("UTC");
                if let Some(items) = parsed.get("items").and_then(|v| v.as_array()) {
                    for item in items {
                        if let Some(ev) = normalize_google_event(item, default_tz, account_email) {
                            out.push(ev);
                        }
                    }
                }
                page_token = parsed
                    .get("nextPageToken")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if page_token.is_none() {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn get_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>> {
        Box::pin(async move {
            let url = format!(
                "{}/calendars/{}/events/{}",
                self.api_base,
                encode_seg(calendar_remote_id),
                encode_seg(event_remote_id)
            );
            let (_, body) = self
                .send_with_retry(Method::GET, &url, access_token, None, None)
                .await?;
            let parsed: Value = serde_json::from_str(&body)
                .map_err(|e| ProviderError::Other(format!("invalid event JSON: {e}")))?;
            let tz_fallback = if default_tz.trim().is_empty() {
                "UTC"
            } else {
                default_tz
            };
            normalize_google_event(&parsed, tz_fallback, account_email)
                .ok_or_else(|| ProviderError::Other("event missing id or start/end time".into()))
        })
    }

    fn list_instances<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        master_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        time_min: Option<DateTime<Utc>>,
        time_max: Option<DateTime<Utc>>,
        show_deleted: bool,
    ) -> BoxFuture<'a, Result<Vec<ProviderEvent>, ProviderError>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut page_token: Option<String> = None;
            let tz_fallback = if default_tz.trim().is_empty() {
                "UTC"
            } else {
                default_tz
            };
            for _ in 0..50 {
                let mut url = format!(
                    "{}/calendars/{}/events/{}/instances?maxResults=250",
                    self.api_base,
                    encode_seg(calendar_remote_id),
                    encode_seg(master_remote_id),
                );
                if show_deleted {
                    url.push_str("&showDeleted=true");
                }
                if let Some(tmin) = time_min {
                    url.push_str(&format!(
                        "&timeMin={}",
                        encode_seg(&tmin.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    ));
                }
                if let Some(tmax) = time_max {
                    url.push_str(&format!(
                        "&timeMax={}",
                        encode_seg(&tmax.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    ));
                }
                if let Some(ref pt) = page_token {
                    url.push_str(&format!("&pageToken={}", encode_seg(pt)));
                }
                let (_, body) = self
                    .send_with_retry(Method::GET, &url, access_token, None, None)
                    .await?;
                let parsed: Value = serde_json::from_str(&body)
                    .map_err(|e| ProviderError::Other(format!("invalid instances JSON: {e}")))?;
                let cal_tz = parsed
                    .get("timeZone")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(tz_fallback);
                if let Some(items) = parsed.get("items").and_then(|v| v.as_array()) {
                    for item in items {
                        if let Some(ev) = normalize_google_event_with_options(
                            item,
                            cal_tz,
                            account_email,
                            show_deleted,
                        ) {
                            out.push(ev);
                        }
                    }
                }
                page_token = parsed
                    .get("nextPageToken")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if page_token.is_none() {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn create_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        body: &'a Value,
        send_updates: SendUpdates,
        with_conference: bool,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>> {
        Box::pin(async move {
            let mut url = format!(
                "{}/calendars/{}/events?sendUpdates={}",
                self.api_base,
                encode_seg(calendar_remote_id),
                send_updates.as_google_query()
            );
            if with_conference {
                url.push_str("&conferenceDataVersion=1");
            }
            let (_, resp_body) = self
                .send_with_retry(Method::POST, &url, access_token, None, Some(body))
                .await?;
            let parsed: Value = serde_json::from_str(&resp_body)
                .map_err(|e| ProviderError::Other(format!("invalid create response JSON: {e}")))?;
            let tz_fallback = if default_tz.trim().is_empty() {
                "UTC"
            } else {
                default_tz
            };
            normalize_google_event(&parsed, tz_fallback, account_email)
                .ok_or_else(|| ProviderError::Other("created event missing id/start".into()))
        })
    }

    fn patch_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        account_email: &'a str,
        default_tz: &'a str,
        if_match_etag: Option<&'a str>,
        body: &'a Value,
        send_updates: SendUpdates,
        with_conference: bool,
    ) -> BoxFuture<'a, Result<ProviderEvent, ProviderError>> {
        Box::pin(async move {
            let mut url = format!(
                "{}/calendars/{}/events/{}?sendUpdates={}",
                self.api_base,
                encode_seg(calendar_remote_id),
                encode_seg(event_remote_id),
                send_updates.as_google_query()
            );
            if with_conference {
                url.push_str("&conferenceDataVersion=1");
            }
            let (_, resp_body) = self
                .send_with_retry(Method::PATCH, &url, access_token, if_match_etag, Some(body))
                .await?;
            let parsed: Value = serde_json::from_str(&resp_body)
                .map_err(|e| ProviderError::Other(format!("invalid patch response JSON: {e}")))?;
            let tz_fallback = if default_tz.trim().is_empty() {
                "UTC"
            } else {
                default_tz
            };
            normalize_google_event(&parsed, tz_fallback, account_email)
                .ok_or_else(|| ProviderError::Other("patched event missing id/start".into()))
        })
    }

    fn delete_event<'a>(
        &'a self,
        access_token: &'a str,
        calendar_remote_id: &'a str,
        event_remote_id: &'a str,
        if_match_etag: Option<&'a str>,
        send_updates: SendUpdates,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let url = format!(
                "{}/calendars/{}/events/{}?sendUpdates={}",
                self.api_base,
                encode_seg(calendar_remote_id),
                encode_seg(event_remote_id),
                send_updates.as_google_query()
            );
            let _ = self
                .send_with_retry(Method::DELETE, &url, access_token, if_match_etag, None)
                .await?;
            Ok(())
        })
    }

    fn free_busy<'a>(
        &'a self,
        access_token: &'a str,
        req: &'a ProviderFreeBusyRequest,
    ) -> BoxFuture<'a, Result<ProviderFreeBusyResponse, ProviderError>> {
        Box::pin(async move {
            let span = req.time_max - req.time_min;
            if span.num_seconds() <= 0 {
                return Err(ProviderError::BadRequest(
                    "FreeBusy timeMax must be after timeMin".into(),
                ));
            }
            if span.num_hours() > MAX_FREEBUSY_SPAN_DAYS * 24 {
                return Err(ProviderError::BadRequest(format!(
                    "FreeBusy window exceeds {MAX_FREEBUSY_SPAN_DAYS} days"
                )));
            }
            if req.calendar_ids.is_empty() {
                return Ok(ProviderFreeBusyResponse::default());
            }

            let mut merged = HashMap::<String, ProviderFreeBusyCalendar>::new();
            let url = format!("{}/freeBusy", self.api_base);

            for chunk in req.calendar_ids.chunks(MAX_FREEBUSY_CALENDARS_PER_BATCH) {
                let items: Vec<Value> = chunk.iter().map(|id| json!({ "id": id })).collect();
                let body = json!({
                    "timeMin": req.time_min.to_rfc3339(),
                    "timeMax": req.time_max.to_rfc3339(),
                    "timeZone": req.time_zone,
                    "items": items,
                });
                let (_, resp_body) = self
                    .send_with_retry(Method::POST, &url, access_token, None, Some(&body))
                    .await?;
                let parsed: Value = serde_json::from_str(&resp_body).map_err(|e| {
                    ProviderError::Other(format!("invalid freeBusy response JSON: {e}"))
                })?;
                if let Some(cals) = parsed.get("calendars").and_then(|v| v.as_object()) {
                    for (cal_id, cal_val) in cals {
                        let mut entry = ProviderFreeBusyCalendar::default();
                        if let Some(errs) = cal_val.get("errors").and_then(|v| v.as_array()) {
                            for e in errs {
                                let reason = e
                                    .get("reason")
                                    .and_then(|r| r.as_str())
                                    .unwrap_or("unknown");
                                let domain = e
                                    .get("domain")
                                    .and_then(|d| d.as_str())
                                    .unwrap_or("global");
                                entry.errors.push(format!("{domain}:{reason}"));
                            }
                        }
                        if let Some(busy_arr) = cal_val.get("busy").and_then(|v| v.as_array()) {
                            for b in busy_arr {
                                let Some(s_str) = b.get("start").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                let Some(e_str) = b.get("end").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                if let (Ok(s_dt), Ok(e_dt)) = (
                                    DateTime::parse_from_rfc3339(s_str),
                                    DateTime::parse_from_rfc3339(e_str),
                                ) {
                                    entry.busy.push(ProviderBusyInterval {
                                        start: s_dt.with_timezone(&Utc),
                                        end: e_dt.with_timezone(&Utc),
                                    });
                                }
                            }
                        }
                        merged.insert(cal_id.clone(), entry);
                    }
                }
            }
            Ok(ProviderFreeBusyResponse { calendars: merged })
        })
    }
}

/// Normalizes a raw Google Calendar v3 event JSON object into a [`ProviderEvent`].
pub fn normalize_google_event(
    item: &Value,
    default_tz: &str,
    account_email: &str,
) -> Option<ProviderEvent> {
    normalize_google_event_with_options(item, default_tz, account_email, false)
}

/// Normalizes a raw Google Calendar v3 event JSON object, optionally preserving `status == "cancelled"`
/// recurring instances (which may carry `originalStartTime` without `start`/`end`) when `keep_cancelled`
/// is `true` for exact finite `COUNT` slot accounting.
pub fn normalize_google_event_with_options(
    item: &Value,
    default_tz: &str,
    account_email: &str,
    keep_cancelled: bool,
) -> Option<ProviderEvent> {
    let remote_id = item.get("id").and_then(|v| v.as_str())?.trim().to_string();
    if remote_id.is_empty() {
        return None;
    }
    let status = item
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("confirmed")
        .to_string();
    if status == "cancelled" && !keep_cancelled {
        return None;
    }

    let start_obj = item.get("start").or_else(|| {
        if keep_cancelled && status == "cancelled" {
            item.get("originalStartTime")
        } else {
            None
        }
    })?;
    let end_obj = item.get("end").or_else(|| {
        if keep_cancelled && status == "cancelled" {
            Some(start_obj)
        } else {
            None
        }
    })?;

    let (all_day, start_ms, end_ms, start_date, end_date, event_tz) =
        if let (Some(sd), Some(ed)) = (
            start_obj.get("date").and_then(|v| v.as_str()),
            end_obj.get("date").and_then(|v| v.as_str()),
        ) {
            let s_d = NaiveDate::parse_from_str(sd, "%Y-%m-%d").ok()?;
            let e_d = NaiveDate::parse_from_str(ed, "%Y-%m-%d").ok()?;
            let s_ms = s_d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            let e_ms = e_d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis();
            (
                true,
                s_ms,
                e_ms,
                sd.to_string(),
                ed.to_string(),
                default_tz.to_string(),
            )
        } else {
            let s_raw = start_obj.get("dateTime").and_then(|v| v.as_str())?;
            let e_raw = end_obj.get("dateTime").and_then(|v| v.as_str())?;
            let s_dt = DateTime::parse_from_rfc3339(s_raw).ok()?;
            let e_dt = DateTime::parse_from_rfc3339(e_raw).ok()?;
            let tz = start_obj
                .get("timeZone")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_tz)
                .to_string();
            (
                false,
                s_dt.timestamp_millis(),
                e_dt.timestamp_millis(),
                s_dt.format("%Y-%m-%d").to_string(),
                e_dt.format("%Y-%m-%d").to_string(),
                tz,
            )
        };

    let ical_uid = item
        .get("iCalUID")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let recurring_event_id = item
        .get("recurringEventId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let title = item
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("(No title)")
        .to_string();
    let location = item
        .get("location")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let description_raw = item
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let organizer_email = item
        .get("organizer")
        .and_then(|o| o.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let organizer_name = item
        .get("organizer")
        .and_then(|o| o.get("displayName"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut attendees = Vec::new();
    let mut self_response = String::new();
    let mut guests_search_parts = Vec::new();

    if let Some(arr) = item.get("attendees").and_then(|v| v.as_array()) {
        for att in arr {
            let email = att
                .get("email")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if email.is_empty() {
                continue;
            }
            let display_name = att
                .get("displayName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let resp_raw = att
                .get("responseStatus")
                .and_then(|v| v.as_str())
                .unwrap_or("needsAction");
            let optional = att
                .get("optional")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let organizer = att
                .get("organizer")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let resource = att
                .get("resource")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let is_self = att.get("self").and_then(|v| v.as_bool()).unwrap_or(false)
                || (!account_email.is_empty() && email.eq_ignore_ascii_case(account_email));
            if is_self {
                self_response = resp_raw.to_string();
            }
            if !display_name.is_empty() {
                guests_search_parts.push(display_name.clone());
            }
            guests_search_parts.push(email.clone());

            attendees.push(CalendarAttendee {
                email,
                display_name,
                response: RsvpStatus::from_str_lossy(resp_raw),
                optional,
                organizer,
                is_self,
                resource,
            });
        }
    }

    // Universal video-call URL extraction:
    // 1. Google conferenceData.entryPoints (video) — only once a real https:// URI exists!
    // 2. hangoutLink
    // 3. location + description (Google Meet, Zoom, Microsoft Teams, Jitsi, Webex, Whereby)
    let conference_video_url = item
        .get("conferenceData")
        .and_then(|c| c.get("entryPoints"))
        .and_then(|e| e.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|ep| ep.get("entryPointType").and_then(|v| v.as_str()) == Some("video"))
                .and_then(|ep| ep.get("uri").and_then(|v| v.as_str()))
        })
        .or_else(|| item.get("hangoutLink").and_then(|v| v.as_str()));

    let conference_label = item
        .get("conferenceData")
        .and_then(|c| c.get("conferenceSolution"))
        .and_then(|s| s.get("name"))
        .and_then(|v| v.as_str());

    let (video_url, video_provider) = match extract_video_call(
        conference_video_url,
        conference_label,
        &location,
        &description_raw,
    ) {
        Some((u, p)) => (Some(u), Some(p)),
        None => (None, None),
    };

    let event_type = item
        .get("eventType")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();
    let visibility = item
        .get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();
    let transparency = item
        .get("transparency")
        .and_then(|v| v.as_str())
        .unwrap_or("opaque")
        .to_string();
    let html_link = item
        .get("htmlLink")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("https://"))
        .map(|s| s.to_string());
    let etag = item
        .get("etag")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let attendees_json = serde_json::to_string(&attendees).unwrap_or_else(|_| "[]".into());
    let raw_json = serde_json::to_string(item).unwrap_or_else(|_| "{}".into());

    Some(ProviderEvent {
        remote_id,
        ical_uid,
        recurring_event_id,
        title,
        start_ms,
        end_ms,
        start_date,
        end_date,
        all_day,
        event_tz,
        location,
        description_raw,
        organizer_email,
        organizer_name,
        attendees_json,
        guests_search: guests_search_parts.join(" "),
        self_response,
        status,
        event_type,
        visibility,
        transparency,
        video_url,
        video_provider,
        html_link,
        etag,
        raw_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_endpoint_guard_blocks_untrusted_hosts() {
        assert!(validate_production_calendar_api_base(GOOGLE_CALENDAR_API_BASE).is_ok());
        assert!(validate_production_calendar_api_base("http://127.0.0.1:9999/calendar/v3").is_err());
        assert!(validate_production_calendar_api_base("https://evil.example/calendar/v3").is_err());
        assert!(validate_production_calendar_api_base("https://www.googleapis.com/gmail/v1").is_err());
    }

    #[test]
    fn rate_limit_403_distinguishes_quota_from_permission_denied() {
        let rate = r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"reason":"userRateLimitExceeded"}]}}"#;
        let perm = r#"{"error":{"code":403,"message":"Forbidden","errors":[{"reason":"forbidden"}]}}"#;
        assert!(is_google_rate_limit_403(rate));
        assert!(!is_google_rate_limit_403(perm));
    }

    #[test]
    fn pending_meet_without_video_uri_does_not_expose_fake_join_url() {
        let pending = json!({
            "id": "ev1",
            "status": "confirmed",
            "summary": "Sync",
            "start": { "dateTime": "2026-06-15T10:00:00Z" },
            "end": { "dateTime": "2026-06-15T10:30:00Z" },
            "conferenceData": {
                "createRequest": {
                    "requestId": "req-1",
                    "status": { "statusCode": "pending" }
                }
            }
        });
        let ev = normalize_google_event(&pending, "UTC", "me@co.com").unwrap();
        assert!(ev.video_url.is_none());

        let zoom = json!({
            "id": "ev2",
            "status": "confirmed",
            "summary": "Zoom Call",
            "start": { "dateTime": "2026-06-15T11:00:00Z" },
            "end": { "dateTime": "2026-06-15T11:30:00Z" },
            "location": "https://zoom.us/j/987654321"
        });
        let ev2 = normalize_google_event(&zoom, "UTC", "me@co.com").unwrap();
        assert_eq!(ev2.video_url.as_deref(), Some("https://zoom.us/j/987654321"));
        assert_eq!(ev2.video_provider.as_deref(), Some("Zoom"));
    }
}
