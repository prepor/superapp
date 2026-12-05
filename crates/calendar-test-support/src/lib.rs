//! Dev-only mock Google Calendar v3 + OAuth HTTP server (`calendar-test-support`).
//!
//! NEVER add this crate to non-dev `[dependencies]`; `scripts/verify.sh` enforces that
//! `test-support` never appears in production release builds.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub authorization: Option<String>,
    pub if_match: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct MockFreeBusyEntry {
    pub busy: Vec<(String, String)>,
    pub errors: Vec<(&'static str, &'static str)>,
}

#[derive(Default)]
struct AccountBucket {
    calendars: Vec<Value>,
    /// calendar_id -> Vec<event JSON>
    events: HashMap<String, Vec<Value>>,
    /// target_id -> MockFreeBusyEntry
    freebusy: HashMap<String, MockFreeBusyEntry>,
}

#[derive(Default)]
struct MockState {
    token_to_email: HashMap<String, String>,
    accounts: HashMap<String, AccountBucket>,
    requests: Vec<RecordedRequest>,
    page_size: usize,
    etag_seq: u64,
    /// (calendar_id, page_index) -> HTTP status to return once
    fail_events_page: VecDeque<(String, usize, u16)>,
    /// (path_substring, status, retry_after, body_json)
    injected_errors: VecDeque<(String, u16, Option<u64>, String)>,
    /// If true, next POST /events persists the event on server AND returns 502 (simulating network timeout after commit)
    fail_after_create_once: bool,
    /// If true, next POST /events fails with 502 WITHOUT persisting (simulating Step 2 failure after Step 1 split)
    fail_before_create_once: bool,
    /// If true, next POST /events fails with permanent 403 Forbidden WITHOUT persisting
    fail_before_create_forbidden_once: bool,
    /// If > 0, decremented on every PATCH; when it hits 0, persists the PATCH on server AND returns 502!
    fail_after_patch_countdown: u32,
    /// If true, conferenceData.createRequest stays `pending` without video URI
    meet_pending_mode: bool,
}

impl MockState {
    fn next_etag(&mut self) -> String {
        self.etag_seq += 1;
        format!("\"etag-{}\"", self.etag_seq)
    }

    fn email_for_auth(&self, auth: Option<&str>) -> Option<String> {
        let token = auth?.strip_prefix("Bearer ")?.trim();
        self.token_to_email.get(token).cloned()
    }
}

pub struct MockCalendarServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockState>>,
    _shutdown_tx: tokio::sync::oneshot::Sender<()>,
    _rt: tokio::runtime::Runtime,
}

impl MockCalendarServer {
    pub fn start() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mock-gcal-server")
            .enable_all()
            .build()
            .expect("mock runtime");

        let state = Arc::new(Mutex::new(MockState {
            page_size: 250,
            ..Default::default()
        }));
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let (addr, listener) = rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
            let a = l.local_addr().expect("local addr");
            (a, l)
        });

        let st_bg = Arc::clone(&state);
        rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept = listener.accept() => {
                        let Ok((stream, _)) = accept else { continue };
                        let io = TokioIo::new(stream);
                        let st = Arc::clone(&st_bg);
                        tokio::spawn(async move {
                            let svc = service_fn(move |req| {
                                let st = Arc::clone(&st);
                                async move { Ok::<_, std::convert::Infallible>(handle_request(st, req).await) }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            state,
            _shutdown_tx: shutdown_tx,
            _rt: rt,
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn calendar_api_base(&self) -> String {
        format!("http://{}/calendar/v3", self.addr)
    }

    pub fn oauth_token_url(&self) -> String {
        format!("http://{}/oauth/token", self.addr)
    }

    pub fn set_page_size(&self, size: usize) {
        self.state.lock().unwrap().page_size = size.max(1);
    }

    pub fn register_account(&self, access_token: &str, email: &str) {
        let mut st = self.state.lock().unwrap();
        st.token_to_email
            .insert(access_token.to_string(), email.to_string());
        st.accounts.entry(email.to_string()).or_default();
    }

    pub fn add_calendar(&self, email: &str, cal: Value) {
        let mut st = self.state.lock().unwrap();
        st.accounts
            .entry(email.to_string())
            .or_default()
            .calendars
            .push(cal);
    }

    pub fn add_event(&self, email: &str, calendar_id: &str, mut ev: Value) {
        let mut st = self.state.lock().unwrap();
        if ev.get("etag").is_none() {
            let et = st.next_etag();
            if let Some(obj) = ev.as_object_mut() {
                obj.insert("etag".into(), json!(et));
            }
        }
        st.accounts
            .entry(email.to_string())
            .or_default()
            .events
            .entry(calendar_id.to_string())
            .or_default()
            .push(ev);
    }

    pub fn replace_event(&self, email: &str, calendar_id: &str, event_id: &str, mut new_ev: Value) {
        let mut st = self.state.lock().unwrap();
        let et = st.next_etag();
        if let Some(obj) = new_ev.as_object_mut() {
            obj.insert("etag".into(), json!(et));
        }
        let list = st
            .accounts
            .entry(email.to_string())
            .or_default()
            .events
            .entry(calendar_id.to_string())
            .or_default();
        if let Some(slot) = list
            .iter_mut()
            .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(event_id))
        {
            *slot = new_ev;
        } else {
            list.push(new_ev);
        }
    }

    pub fn set_freebusy(&self, email: &str, target_cal_id: &str, entry: MockFreeBusyEntry) {
        let mut st = self.state.lock().unwrap();
        st.accounts
            .entry(email.to_string())
            .or_default()
            .freebusy
            .insert(target_cal_id.to_string(), entry);
    }

    pub fn fail_events_page_once(&self, calendar_id: &str, page_index: usize, status: u16) {
        self.state
            .lock()
            .unwrap()
            .fail_events_page
            .push_back((calendar_id.to_string(), page_index, status));
    }

    pub fn inject_rate_limit_429_once(&self, path_substr: &str, retry_after_secs: u64) {
        self.state.lock().unwrap().injected_errors.push_back((
            path_substr.to_string(),
            429,
            Some(retry_after_secs),
            r#"{"error":{"code":429,"message":"Rate limit exceeded"}}"#.into(),
        ));
    }

    pub fn inject_rate_limit_403_once(&self, path_substr: &str) {
        self.state.lock().unwrap().injected_errors.push_back((
            path_substr.to_string(),
            403,
            None,
            r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"reason":"userRateLimitExceeded"}]}}"#
                .into(),
        ));
    }

    pub fn fail_after_create_once(&self) {
        self.state.lock().unwrap().fail_after_create_once = true;
    }

    pub fn fail_before_create_once(&self) {
        self.state.lock().unwrap().fail_before_create_once = true;
    }

    pub fn fail_before_create_forbidden_once(&self) {
        self.state.lock().unwrap().fail_before_create_forbidden_once = true;
    }

    pub fn fail_after_patch_once(&self) {
        self.state.lock().unwrap().fail_after_patch_countdown = 1;
    }

    /// Causes the Nth upcoming PATCH (1-based) to persist on the mock server AND return 502.
    pub fn fail_after_patch_on_call(&self, nth: u32) {
        self.state.lock().unwrap().fail_after_patch_countdown = nth;
    }

    pub fn set_meet_pending_mode(&self, pending: bool) {
        self.state.lock().unwrap().meet_pending_mode = pending;
    }

    pub fn events_for(&self, email: &str, calendar_id: &str) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .accounts
            .get(email)
            .and_then(|b| b.events.get(calendar_id))
            .cloned()
            .unwrap_or_default()
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        self.state.lock().unwrap().requests.clear();
    }
}

async fn handle_request(state: Arc<Mutex<MockState>>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let if_match = req
        .headers()
        .get("if-match")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body_bytes = req
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
    let body_str = String::from_utf8_lossy(&body_bytes).to_string();

    let mut st = state.lock().unwrap();
    st.requests.push(RecordedRequest {
        method: method.to_string(),
        path: path.clone(),
        query: query.clone(),
        authorization: auth.clone(),
        if_match: if_match.clone(),
        body: body_str.clone(),
    });

    // OAuth token refresh endpoint.
    if path == "/oauth/token" && method == Method::POST {
        return json_resp(
            StatusCode::OK,
            json!({
                "access_token": "refreshed-access-token",
                "expires_in": 3600,
                "token_type": "Bearer",
                "scope": "openid email profile https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.freebusy"
            }),
            None,
        );
    }

    // Check injected transient errors (429 / 403 rate limits).
    if let Some(pos) = st
        .injected_errors
        .iter()
        .position(|(sub, _, _, _)| path.contains(sub.as_str()))
    {
        let (_, code, retry_after, body) = st.injected_errors.remove(pos).unwrap();
        return raw_resp(
            StatusCode::from_u16(code).unwrap_or(StatusCode::TOO_MANY_REQUESTS),
            body,
            retry_after,
        );
    }

    let Some(email) = st.email_for_auth(auth.as_deref()) else {
        return json_resp(
            StatusCode::UNAUTHORIZED,
            json!({ "error": { "code": 401, "message": "Invalid credentials" } }),
            None,
        );
    };

    let qmap: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();

    // 1. GET /calendar/v3/users/me/calendarList
    if method == Method::GET && path == "/calendar/v3/users/me/calendarList" {
        let cals = st
            .accounts
            .get(&email)
            .map(|b| b.calendars.clone())
            .unwrap_or_default();
        let page: usize = qmap
            .get("pageToken")
            .and_then(|p| p.parse().ok())
            .unwrap_or(0);
        let page_size = st.page_size;
        let start = page * page_size;
        let end = (start + page_size).min(cals.len());
        let slice = if start < cals.len() {
            cals[start..end].to_vec()
        } else {
            Vec::new()
        };
        let mut resp = json!({ "items": slice });
        if end < cals.len() {
            resp["nextPageToken"] = json!((page + 1).to_string());
        }
        return json_resp(StatusCode::OK, resp, None);
    }

    // 2. POST /calendar/v3/freeBusy
    if method == Method::POST && path == "/calendar/v3/freeBusy" {
        let req_json: Value = serde_json::from_str(&body_str).unwrap_or(Value::Null);
        let items = req_json
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut calendars_out = serde_json::Map::new();
        let bucket = st.accounts.get(&email);
        for item in items {
            let Some(cid) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(entry) = bucket.and_then(|b| b.freebusy.get(cid)) {
                let busy: Vec<Value> = entry
                    .busy
                    .iter()
                    .map(|(s, e)| json!({ "start": s, "end": e }))
                    .collect();
                let errors: Vec<Value> = entry
                    .errors
                    .iter()
                    .map(|(d, r)| json!({ "domain": d, "reason": r }))
                    .collect();
                let mut obj = serde_json::Map::new();
                obj.insert("busy".into(), Value::Array(busy));
                if !errors.is_empty() {
                    obj.insert("errors".into(), Value::Array(errors));
                }
                calendars_out.insert(cid.to_string(), Value::Object(obj));
            } else {
                // Unknown calendar for this account -> return Google's `notFound` error!
                calendars_out.insert(
                    cid.to_string(),
                    json!({
                        "busy": [],
                        "errors": [{ "domain": "global", "reason": "notFound" }]
                    }),
                );
            }
        }
        return json_resp(StatusCode::OK, json!({ "calendars": calendars_out }), None);
    }

    // 3. /calendar/v3/calendars/{calId}/events[/{eventId}]
    if let Some(rest) = path.strip_prefix("/calendar/v3/calendars/") {
        let segs: Vec<String> = rest
            .split('/')
            .map(|s| percent_decode_str(s).decode_utf8_lossy().to_string())
            .collect();
        if segs.len() >= 2 && segs[1] == "events" {
            let cal_id = &segs[0];
            if segs.len() == 2 {
                // Collection endpoints: GET list / POST create
                match method {
                    Method::GET => {
                        let page: usize = qmap
                            .get("pageToken")
                            .and_then(|p| p.parse().ok())
                            .unwrap_or(0);
                        if let Some(pos) = st
                            .fail_events_page
                            .iter()
                            .position(|(c, p, _)| c == cal_id && *p == page)
                        {
                            let (_, _, code) = st.fail_events_page.remove(pos).unwrap();
                            return json_resp(
                                StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                                json!({ "error": { "code": code, "message": "Injected mid-page failure" } }),
                                None,
                            );
                        }
                        let all = st
                            .accounts
                            .get(&email)
                            .and_then(|b| b.events.get(cal_id))
                            .cloned()
                            .unwrap_or_default();
                        // Filter by timeMin / timeMax if provided.
                        let tmin = qmap
                            .get("timeMin")
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                            .map(|d| d.timestamp_millis());
                        let tmax = qmap
                            .get("timeMax")
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                            .map(|d| d.timestamp_millis());

                        let filtered: Vec<Value> = all
                            .into_iter()
                            .filter(|ev| {
                                let (sm, em) = extract_ev_bounds_ms(ev);
                                if let Some(min) = tmin
                                    && em <= min
                                {
                                    return false;
                                }
                                if let Some(max) = tmax
                                    && sm >= max
                                {
                                    return false;
                                }
                                true
                            })
                            .collect();

                        let page_size = st.page_size;
                        let start = page * page_size;
                        let end = (start + page_size).min(filtered.len());
                        let slice = if start < filtered.len() {
                            filtered[start..end].to_vec()
                        } else {
                            Vec::new()
                        };
                        let mut resp = json!({ "timeZone": "UTC", "items": slice });
                        if end < filtered.len() {
                            resp["nextPageToken"] = json!((page + 1).to_string());
                        }
                        return json_resp(StatusCode::OK, resp, None);
                    }
                    Method::POST => {
                        if st.fail_before_create_forbidden_once {
                            st.fail_before_create_forbidden_once = false;
                            return json_resp(
                                StatusCode::FORBIDDEN,
                                json!({ "error": { "code": 403, "message": "Forbidden: policy rejected event creation" } }),
                                None,
                            );
                        }
                        if st.fail_before_create_once {
                            st.fail_before_create_once = false;
                            return json_resp(
                                StatusCode::BAD_GATEWAY,
                                json!({ "error": { "code": 502, "message": "Injected create transport error" } }),
                                None,
                            );
                        }
                        let mut ev: Value = serde_json::from_str(&body_str).unwrap_or_else(|_| json!({}));
                        let has_start = ev.get("start").and_then(|v| v.as_object()).is_some_and(|m| {
                            m.contains_key("dateTime") || m.contains_key("date")
                        });
                        let has_end = ev.get("end").and_then(|v| v.as_object()).is_some_and(|m| {
                            m.contains_key("dateTime") || m.contains_key("date")
                        });
                        if !has_start || !has_end {
                            return json_resp(
                                StatusCode::BAD_REQUEST,
                                json!({ "error": { "code": 400, "message": "Missing start or end time" } }),
                                None,
                            );
                        }
                        let id = ev
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("srv-ev-{}", st.etag_seq + 1));

                        let dup = st
                            .accounts
                            .get(&email)
                            .and_then(|b| b.events.get(cal_id))
                            .is_some_and(|list| {
                                list.iter()
                                    .any(|e| e.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
                            });
                        if dup {
                            return json_resp(
                                StatusCode::CONFLICT,
                                json!({ "error": { "code": 409, "message": "The requested identifier already exists." } }),
                                None,
                            );
                        }

                        let etag = st.next_etag();
                        let meet_pending = st.meet_pending_mode;
                        let with_conf = qmap.get("conferenceDataVersion").map(|s| s.as_str()) == Some("1");
                        if let Some(obj) = ev.as_object_mut() {
                            obj.insert("id".into(), json!(id));
                            obj.insert("etag".into(), json!(etag));
                            obj.entry("status").or_insert_with(|| json!("confirmed"));
                            obj.entry("htmlLink").or_insert_with(|| {
                                json!(format!("https://calendar.google.com/calendar/event?eid={id}"))
                            });
                            if with_conf && obj.get("conferenceData").is_some() {
                                let has_create_req = obj
                                    .get("conferenceData")
                                    .and_then(|v| v.get("createRequest"))
                                    .is_some();
                                if has_create_req {
                                    if meet_pending {
                                        obj.insert(
                                            "conferenceData".into(),
                                            json!({
                                                "createRequest": {
                                                    "requestId": "pending",
                                                    "status": { "statusCode": "pending" }
                                                }
                                            }),
                                        );
                                    } else {
                                        let code = &id[..id.len().min(9)];
                                        obj.insert(
                                            "conferenceData".into(),
                                            json!({
                                                "conferenceId": code,
                                                "entryPoints": [{
                                                    "entryPointType": "video",
                                                    "uri": format!("https://meet.google.com/{code}"),
                                                    "label": format!("meet.google.com/{code}")
                                                }],
                                                "conferenceSolution": { "name": "Google Meet" }
                                            }),
                                        );
                                    }
                                }
                            } else if !with_conf {
                                // Realistic Google Calendar v3 behavior: conferenceData is ignored
                                // unless conferenceDataVersion=1 is passed!
                                obj.remove("conferenceData");
                            }
                        }

                        st.accounts
                            .entry(email.clone())
                            .or_default()
                            .events
                            .entry(cal_id.clone())
                            .or_default()
                            .push(ev.clone());

                        if st.fail_after_create_once {
                            st.fail_after_create_once = false;
                            return json_resp(
                                StatusCode::BAD_GATEWAY,
                                json!({ "error": { "code": 502, "message": "Simulated post-commit timeout" } }),
                                None,
                            );
                        }
                        return json_resp(StatusCode::OK, ev, None);
                    }
                    _ => {}
                }
            } else if segs.len() == 3 {
                let event_id = &segs[2];
                match method {
                    Method::GET => {
                        let found = st
                            .accounts
                            .get(&email)
                            .and_then(|b| b.events.get(cal_id))
                            .and_then(|list| {
                                list.iter().find(|e| {
                                    e.get("id").and_then(|v| v.as_str()) == Some(event_id.as_str())
                                })
                            })
                            .cloned();
                        return match found {
                            Some(ev) => json_resp(StatusCode::OK, ev, None),
                            None => json_resp(
                                StatusCode::NOT_FOUND,
                                json!({ "error": { "code": 404, "message": "Not Found" } }),
                                None,
                            ),
                        };
                    }
                    Method::PATCH => {
                        let patch: Value = serde_json::from_str(&body_str).unwrap_or_else(|_| json!({}));
                        let next_etag = st.next_etag();
                        let meet_pending = st.meet_pending_mode;
                        let with_conf = qmap.get("conferenceDataVersion").map(|s| s.as_str()) == Some("1");
                        let list = st
                            .accounts
                            .entry(email.clone())
                            .or_default()
                            .events
                            .entry(cal_id.clone())
                            .or_default();
                        let Some(ev) = list
                            .iter_mut()
                            .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(event_id.as_str()))
                        else {
                            return json_resp(
                                StatusCode::NOT_FOUND,
                                json!({ "error": { "code": 404, "message": "Event not found" } }),
                                None,
                            );
                        };
                        if let Some(ref want_etag) = if_match {
                            let cur_etag = ev.get("etag").and_then(|v| v.as_str()).unwrap_or("");
                            if cur_etag != want_etag.as_str() {
                                return json_resp(
                                    StatusCode::PRECONDITION_FAILED,
                                    json!({ "error": { "code": 412, "message": "Precondition Failed (ETag mismatch)" } }),
                                    None,
                                );
                            }
                        }
                        if let (Some(dst), Some(src)) = (ev.as_object_mut(), patch.as_object()) {
                            for (k, v) in src {
                                dst.insert(k.clone(), v.clone());
                            }
                            dst.insert("etag".into(), json!(next_etag));
                            if with_conf && src.contains_key("conferenceData") && !meet_pending {
                                let code = &event_id[..event_id.len().min(9)];
                                dst.insert(
                                    "conferenceData".into(),
                                    json!({
                                        "conferenceId": code,
                                        "entryPoints": [{
                                            "entryPointType": "video",
                                            "uri": format!("https://meet.google.com/{code}")
                                        }]
                                    }),
                                );
                            }
                        }
                        let updated = ev.clone();
                        if st.fail_after_patch_countdown > 0 {
                            st.fail_after_patch_countdown -= 1;
                            if st.fail_after_patch_countdown == 0 {
                                return json_resp(
                                    StatusCode::BAD_GATEWAY,
                                    json!({ "error": { "code": 502, "message": "Simulated post-patch response loss" } }),
                                    None,
                                );
                            }
                        }
                        return json_resp(StatusCode::OK, updated, None);
                    }
                    Method::DELETE => {
                        let list = st
                            .accounts
                            .entry(email.clone())
                            .or_default()
                            .events
                            .entry(cal_id.clone())
                            .or_default();
                        let Some(pos) = list
                            .iter()
                            .position(|e| e.get("id").and_then(|v| v.as_str()) == Some(event_id.as_str()))
                        else {
                            return json_resp(
                                StatusCode::NOT_FOUND,
                                json!({ "error": { "code": 404, "message": "Not Found" } }),
                                None,
                            );
                        };
                        if let Some(ref want_etag) = if_match {
                            let cur_etag = list[pos].get("etag").and_then(|v| v.as_str()).unwrap_or("");
                            if cur_etag != want_etag.as_str() {
                                return json_resp(
                                    StatusCode::PRECONDITION_FAILED,
                                    json!({ "error": { "code": 412, "message": "ETag mismatch" } }),
                                    None,
                                );
                            }
                        }
                        list.remove(pos);
                        return raw_resp(StatusCode::NO_CONTENT, String::new(), None);
                    }
                    _ => {}
                }
            } else if segs.len() == 4 && segs[3] == "instances" && method == Method::GET {
                let master_id = &segs[2];
                let show_deleted = qmap.get("showDeleted").map(|s| s.as_str()) == Some("true");
                let tmin = qmap
                    .get("timeMin")
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.timestamp_millis());
                let tmax = qmap
                    .get("timeMax")
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.timestamp_millis());
                let all = st
                    .accounts
                    .get(&email)
                    .and_then(|b| b.events.get(cal_id))
                    .cloned()
                    .unwrap_or_default();
                let mut instances: Vec<Value> = all
                    .iter()
                    .filter(|e| {
                        e.get("recurringEventId").and_then(|v| v.as_str())
                            == Some(master_id.as_str())
                    })
                    .cloned()
                    .collect();
                // If caller didn't pre-populate explicit instances, expand simple DAILY/WEEKLY RRULE from master!
                if instances.is_empty()
                    && let Some(master) = all
                        .iter()
                        .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(master_id.as_str()))
                {
                    instances = expand_mock_rrule_instances(master, master_id);
                }
                let filtered: Vec<Value> = instances
                    .into_iter()
                    .filter(|ev| {
                        let is_cancelled = ev.get("status").and_then(|v| v.as_str())
                            == Some("cancelled");
                        if is_cancelled && !show_deleted {
                            return false;
                        }
                        if is_cancelled {
                            return true;
                        }
                        let (sm, em) = extract_ev_bounds_ms(ev);
                        if let Some(min) = tmin
                            && em <= min
                        {
                            return false;
                        }
                        if let Some(max) = tmax
                            && sm >= max
                        {
                            return false;
                        }
                        true
                    })
                    .collect();
                return json_resp(StatusCode::OK, json!({ "timeZone": "UTC", "items": filtered }), None);
            }
        }
    }

    json_resp(
        StatusCode::NOT_FOUND,
        json!({ "error": { "code": 404, "message": format!("Unhandled mock route {method} {path}") } }),
        None,
    )
}

fn expand_mock_rrule_instances(master: &Value, master_id: &str) -> Vec<Value> {
    let rules = master
        .get("recurrence")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let Some(rrule) = rules
        .iter()
        .filter_map(|v| v.as_str())
        .find(|s| s.to_ascii_uppercase().starts_with("RRULE:"))
    else {
        return Vec::new();
    };
    let upper = rrule[6..].to_ascii_uppercase();
    let mut step_days: i64 = 7;
    let mut count: usize = 10;
    let mut until_ms: Option<i64> = None;
    for part in upper.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "FREQ" => {
                    step_days = if v.trim() == "DAILY" { 1 } else { 7 };
                }
                "COUNT" => {
                    if let Ok(c) = v.trim().parse::<usize>() {
                        count = c.min(60);
                    }
                }
                "UNTIL" => {
                    let s = v.trim();
                    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%SZ") {
                        until_ms = Some(ndt.and_utc().timestamp_millis());
                    } else if let Ok(nd) = chrono::NaiveDate::parse_from_str(s, "%Y%m%d")
                        && let Some(ndt) = nd.and_hms_opt(23, 59, 59)
                    {
                        until_ms = Some(ndt.and_utc().timestamp_millis());
                    }
                }
                _ => {}
            }
        }
    }
    let (s_ms, e_ms) = extract_ev_bounds_ms(master);
    let dur_ms = (e_ms - s_ms).max(1_800_000);
    let mut out = Vec::new();
    for i in 0..count {
        let inst_s = s_ms + (i as i64) * step_days * 86_400_000;
        if let Some(u) = until_ms
            && inst_s > u
        {
            break;
        }
        let inst_e = inst_s + dur_ms;
        let s_dt = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(inst_s)
            .unwrap_or_else(chrono::Utc::now);
        let e_dt = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(inst_e)
            .unwrap_or_else(chrono::Utc::now);
        let mut inst = master.clone();
        if let Some(obj) = inst.as_object_mut() {
            let suffix = s_dt.format("%Y%m%dT%H%M%SZ");
            obj.insert("id".into(), json!(format!("{master_id}_{suffix}")));
            obj.insert("recurringEventId".into(), json!(master_id));
            obj.remove("recurrence");
            let tz = master
                .get("start")
                .and_then(|v| v.get("timeZone"))
                .and_then(|v| v.as_str())
                .unwrap_or("UTC");
            obj.insert(
                "start".into(),
                json!({ "dateTime": s_dt.to_rfc3339(), "timeZone": tz }),
            );
            obj.insert(
                "end".into(),
                json!({ "dateTime": e_dt.to_rfc3339(), "timeZone": tz }),
            );
            obj.insert(
                "originalStartTime".into(),
                json!({ "dateTime": s_dt.to_rfc3339(), "timeZone": tz }),
            );
        }
        out.push(inst);
    }
    out
}

fn extract_ev_bounds_ms(ev: &Value) -> (i64, i64) {
    let parse_edge = |obj: Option<&Value>| -> Option<i64> {
        let obj = obj?;
        if let Some(dt) = obj.get("dateTime").and_then(|v| v.as_str()) {
            return chrono::DateTime::parse_from_rfc3339(dt)
                .ok()
                .map(|d| d.timestamp_millis());
        }
        if let Some(d) = obj.get("date").and_then(|v| v.as_str()) {
            return chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .ok()
                .and_then(|nd| nd.and_hms_opt(0, 0, 0))
                .map(|ndt| ndt.and_utc().timestamp_millis());
        }
        None
    };
    let s = parse_edge(ev.get("start")).unwrap_or(0);
    let e = parse_edge(ev.get("end")).unwrap_or(s + 3_600_000);
    (s, e)
}

fn json_resp(status: StatusCode, body: Value, retry_after: Option<u64>) -> Response<Full<Bytes>> {
    raw_resp(status, body.to_string(), retry_after)
}

fn raw_resp(status: StatusCode, body: String, retry_after: Option<u64>) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(status)
        .header("content-type", "application/json");
    if let Some(ra) = retry_after {
        b = b.header("retry-after", ra.to_string());
    }
    b.body(Full::new(Bytes::from(body))).unwrap()
}
