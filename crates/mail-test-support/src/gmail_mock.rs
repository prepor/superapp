//! Stateful Gmail REST API v1 + OAuth token mock server.
//!
//! Covers:
//! - `/profile`, `/threads` (paginated + stale pageToken HTTP 400 injection),
//!   `/threads/{id}` (HTTP 429 retry injection), `/messages/{id}`, `/messages/{id}/attachments/{aid}`
//!   (volatile attachmentId refresh!), `/history` (404 expired history -> NeedFullResync),
//!   `/drafts` (including middle-page drafts beyond thread #40!), `/modify`, `/trash`,
//!   `/batchDelete`, `/drafts/send`, `/messages/send`, and `/oauth2/token`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use crate::fixtures::encode_png;
use crate::http_server::{HttpRequest, HttpResponse, MockHttpServer};
use crate::jmap_mock::RequestBarrier;

#[derive(Clone, Debug)]
pub struct MockGmailAttachment {
    pub part_id: String,
    pub attachment_id: String,
    pub filename: String,
    pub mime_type: String,
    pub cid: Option<String>,
    pub inline_body_data: bool,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct MockGmailMessage {
    pub id: String,
    pub thread_id: String,
    pub label_ids: Vec<String>,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub snippet: String,
    pub internal_date_ms: i64,
    pub body_plain: String,
    pub body_html: Option<String>,
    /// Optional externalized HTML display body (`body.attachmentId`, empty filename, no CID)
    /// matching real Gmail API behavior for large HTML messages.
    pub external_html_att_id: Option<String>,
    pub attachments: Vec<MockGmailAttachment>,
}

#[derive(Clone, Debug)]
pub struct MockGmailThread {
    pub id: String,
    pub messages: Vec<MockGmailMessage>,
}

struct GmailInner {
    email: String,
    history_id: u64,
    history_expired: bool,
    threads: BTreeMap<String, MockGmailThread>,
    thread_order: Vec<String>,
    /// `draft_id -> (msg_id, thread_id)`
    drafts: HashMap<String, (String, String)>,
    /// `msg_id -> (att_id -> bytes)`
    attachments: HashMap<(String, String), Vec<u8>>,
    /// Expired attachment IDs (trigger HTTP 404 so refresh path runs!)
    expired_att_ids: HashMap<(String, String), String>,
    fail_next_page_token_400: bool,
    fail_next_thread_get_429: usize,
    fail_next_thread_get_403_rl: usize,
    fail_next_history_403_rl: usize,
    fail_next_modify_403_rl: usize,
    history_events: Vec<Value>,
    attachment_downloads: Vec<(String, String)>,
    recorded_calls: Vec<(String, String)>,
    barriers: Vec<(String, String, RequestBarrier)>,
    oauth_refreshes: usize,
    required_client_secret: Option<String>,
    last_oauth_token_body: Option<String>,
    next_seq: u64,
}

impl GmailInner {
    fn render_message_json(&self, m: &MockGmailMessage) -> Value {
        let mut parts = Vec::new();
        if !m.body_plain.is_empty() {
            parts.push(json!({
                "partId": "0",
                "mimeType": "text/plain",
                "headers": [],
                "body": {
                    "size": m.body_plain.len(),
                    "data": URL_SAFE_NO_PAD.encode(m.body_plain.as_bytes()),
                }
            }));
        }
        if let Some(ref ext_att_id) = m.external_html_att_id {
            let size = m.body_html.as_deref().map(str::len).unwrap_or(0);
            parts.push(json!({
                "partId": "1",
                "mimeType": "text/html",
                "filename": "",
                "headers": [{ "name": "Content-Type", "value": "text/html; charset=utf-8" }],
                "body": {
                    "size": size,
                    "attachmentId": ext_att_id,
                }
            }));
        } else if let Some(ref html) = m.body_html {
            parts.push(json!({
                "partId": "1",
                "mimeType": "text/html",
                "headers": [],
                "body": {
                    "size": html.len(),
                    "data": URL_SAFE_NO_PAD.encode(html.as_bytes()),
                }
            }));
        }
        for att in &m.attachments {
            let mut hdrs = Vec::new();
            if let Some(ref cid) = att.cid {
                hdrs.push(json!({ "name": "Content-ID", "value": format!("<{cid}>") }));
                hdrs.push(json!({ "name": "Content-Disposition", "value": format!("inline; filename=\"{}\"", att.filename) }));
            } else {
                hdrs.push(json!({ "name": "Content-Disposition", "value": format!("attachment; filename=\"{}\"", att.filename) }));
            }
            let body = if att.inline_body_data {
                json!({
                    "size": att.bytes.len(),
                    "data": URL_SAFE_NO_PAD.encode(&att.bytes),
                })
            } else {
                json!({
                    "size": att.bytes.len(),
                    "attachmentId": att.attachment_id,
                })
            };
            parts.push(json!({
                "partId": att.part_id,
                "mimeType": att.mime_type,
                "filename": att.filename,
                "headers": hdrs,
                "body": body,
            }));
        }
        json!({
            "id": m.id,
            "threadId": m.thread_id,
            "labelIds": m.label_ids,
            "snippet": m.snippet,
            "historyId": self.history_id.to_string(),
            "internalDate": m.internal_date_ms.to_string(),
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    { "name": "From", "value": m.from },
                    { "name": "To", "value": m.to },
                    { "name": "Subject", "value": m.subject },
                    { "name": "Message-ID", "value": format!("<{}@gmail.fixture>", m.id) },
                ],
                "parts": parts,
            }
        })
    }
}

pub struct MockGmailServer {
    server: MockHttpServer,
    inner: Arc<Mutex<GmailInner>>,
}

impl MockGmailServer {
    pub fn start() -> Self {
        let inner = Arc::new(Mutex::new(GmailInner {
            email: "tester@gmail.example".into(),
            history_id: 1000,
            history_expired: false,
            threads: BTreeMap::new(),
            thread_order: Vec::new(),
            drafts: HashMap::new(),
            attachments: HashMap::new(),
            expired_att_ids: HashMap::new(),
            fail_next_page_token_400: false,
            fail_next_thread_get_429: 0,
            fail_next_thread_get_403_rl: 0,
            fail_next_history_403_rl: 0,
            fail_next_modify_403_rl: 0,
            history_events: Vec::new(),
            attachment_downloads: Vec::new(),
            recorded_calls: Vec::new(),
            barriers: Vec::new(),
            oauth_refreshes: 0,
            required_client_secret: None,
            last_oauth_token_body: None,
            next_seq: 5000,
        }));
        let inner_srv = Arc::clone(&inner);
        let server = MockHttpServer::start(move |req| handle_gmail_http(&inner_srv, req));
        Self { server, inner }
    }

    pub fn api_base_url(&self) -> String {
        format!("{}/gmail/v1/users/me", self.server.base_url())
    }

    pub fn token_url(&self) -> String {
        format!("{}/oauth2/token", self.server.base_url())
    }

    pub fn email(&self) -> String {
        self.inner.lock().unwrap().email.clone()
    }

    /// Seeds `count` threads (e.g. 95 across 3 pages of 40), placing a server draft on page 2
    /// (`index = 55`, past the first 40 threads!) AND an inline `body.data` `cid:` image on thread 0
    /// AND a downloadable attachment on thread 1.
    pub fn seed_mailbox(&self, count: usize) {
        let mut g = self.inner.lock().unwrap();
        let base_ts: i64 = 1_730_000_000_000;
        let inline_png = encode_png(32, 32, [217, 56, 30, 255]);

        for i in 0..count {
            let tid = format!("gt-{i:04}");
            let mid = format!("gm-{i:04}");
            let mut labels = vec!["INBOX".to_string()];
            if i < 3 {
                labels.push("UNREAD".to_string());
            }
            let mut body_html = None;
            let mut atts = Vec::new();

            if i == 0 {
                // Inline body.data cid image (no separate attachmentId roundtrip!)
                body_html = Some(
                    r#"<html><body><p>Inline body data: <img src="cid:g-inline-0" alt="Inline" width="32" height="32" /></p></body></html>"#
                        .into(),
                );
                atts.push(MockGmailAttachment {
                    part_id: "2".into(),
                    attachment_id: String::new(),
                    filename: "inline.png".into(),
                    mime_type: "image/png".into(),
                    cid: Some("g-inline-0".into()),
                    inline_body_data: true,
                    bytes: inline_png.clone(),
                });
            } else if i == 1 {
                // Volatile attachmentId test target
                let att_id = "att-v1-stale".to_string();
                let bytes = b"%PDF-1.4 gmail volatile attachment bytes".to_vec();
                g.attachments.insert((mid.clone(), att_id.clone()), bytes.clone());
                atts.push(MockGmailAttachment {
                    part_id: "2".into(),
                    attachment_id: att_id,
                    filename: "invoice.pdf".into(),
                    mime_type: "application/pdf".into(),
                    cid: None,
                    inline_body_data: false,
                    bytes,
                });
            } else if i == 55 && count > 55 {
                // Middle-page server draft (regression guard for P1-1: older than newest 40 threads!)
                labels = vec!["DRAFT".to_string()];
                g.drafts
                    .insert("gd-middle-55".into(), (mid.clone(), tid.clone()));
            }

            let msg = MockGmailMessage {
                id: mid,
                thread_id: tid.clone(),
                label_ids: labels,
                from: format!("Sender {i} <sender{i}@example.com>"),
                to: g.email.clone(),
                subject: format!("Gmail Thread #{i:04}"),
                snippet: format!("Snippet for Gmail #{i:04}"),
                internal_date_ms: base_ts - (i as i64) * 60_000,
                body_plain: format!("Plain Gmail body {i}"),
                body_html,
                external_html_att_id: None,
                attachments: atts,
            };
            g.thread_order.push(tid.clone());
            g.threads.insert(
                tid.clone(),
                MockGmailThread {
                    id: tid,
                    messages: vec![msg],
                },
            );
        }
    }

    pub fn set_fail_next_page_token_400(&self, fail: bool) {
        self.inner.lock().unwrap().fail_next_page_token_400 = fail;
    }

    pub fn set_fail_next_thread_get_429(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_thread_get_429 = count;
    }

    pub fn set_fail_next_thread_get_403_rate_limit(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_thread_get_403_rl = count;
    }

    pub fn set_fail_next_history_403_rate_limit(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_history_403_rl = count;
    }

    pub fn set_fail_next_modify_403_rate_limit(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_modify_403_rl = count;
    }

    pub fn set_history_expired(&self, expired: bool) {
        self.inner.lock().unwrap().history_expired = expired;
    }

    /// Simulates another Gmail client editing an existing draft mid-backfill (Gmail assigns a new
    /// message ID to the draft while keeping the same `draft_id`), invalidating any stale page-0
    /// `drafts.list` message-ID mapping.
    pub fn rotate_draft_message_id(&self, draft_id: &str, new_msg_id: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some((old_mid, tid)) = g.drafts.get(draft_id).cloned() {
            g.drafts
                .insert(draft_id.to_string(), (new_msg_id.to_string(), tid.clone()));
            if let Some(thr) = g.threads.get_mut(&tid) {
                for m in &mut thr.messages {
                    if m.id == old_mid {
                        m.id = new_msg_id.to_string();
                    }
                }
            }
        }
    }

    /// Inserts a trashed Gmail thread containing a message labeled `["DRAFT", "TRASH"]` that is
    /// absent from `drafts.list` (exactly what happens when a user deletes a thread with a draft).
    pub fn insert_trashed_draft_thread(&self, thread_id: &str, msg_id: &str) {
        let mut g = self.inner.lock().unwrap();
        let msg = MockGmailMessage {
            id: msg_id.to_string(),
            thread_id: thread_id.to_string(),
            label_ids: vec!["DRAFT".into(), "TRASH".into()],
            from: g.email.clone(),
            to: "someone@example.com".into(),
            subject: "Trashed Thread With Draft".into(),
            snippet: "unsent draft in trash".into(),
            internal_date_ms: 1_730_100_000_000,
            body_plain: "trashed draft body".into(),
            body_html: None,
            external_html_att_id: None,
            attachments: Vec::new(),
        };
        g.thread_order.insert(0, thread_id.to_string());
        g.threads.insert(
            thread_id.to_string(),
            MockGmailThread {
                id: thread_id.to_string(),
                messages: vec![msg],
            },
        );
    }

    /// Rotates an attachment's volatile `attachmentId` so the old ID returns HTTP 404
    /// and a fresh `messages.get?format=full` returns the new working ID!
    pub fn rotate_attachment_id(&self, msg_id: &str, old_att_id: &str, new_att_id: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some(bytes) = g
            .attachments
            .remove(&(msg_id.to_string(), old_att_id.to_string()))
        {
            g.attachments
                .insert((msg_id.to_string(), new_att_id.to_string()), bytes);
            g.expired_att_ids.insert(
                (msg_id.to_string(), old_att_id.to_string()),
                new_att_id.to_string(),
            );
        }
        for thr in g.threads.values_mut() {
            for m in &mut thr.messages {
                if m.id == msg_id {
                    for a in &mut m.attachments {
                        if a.attachment_id == old_att_id {
                            a.attachment_id = new_att_id.to_string();
                        }
                    }
                }
            }
        }
    }

    pub fn attachment_downloads(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().attachment_downloads.clone()
    }

    pub fn recorded_calls(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().recorded_calls.clone()
    }

    /// Inserts a Gmail thread whose HTML display body is externalized via `body.attachmentId`
    /// (no filename, no CID) alongside a normal PDF user attachment, verifying that sync fetches
    /// ZERO bytes, thread open resolves the HTML body lazily, and user attachments stay untouched!
    pub fn insert_external_body_thread(
        &self,
        thread_id: &str,
        msg_id: &str,
        html_body: &str,
        pdf_bytes: &[u8],
    ) {
        let mut g = self.inner.lock().unwrap();
        let ext_att_id = format!("ext-html-{msg_id}");
        let pdf_att_id = format!("pdf-att-{msg_id}");
        g.attachments.insert(
            (msg_id.to_string(), ext_att_id.clone()),
            html_body.as_bytes().to_vec(),
        );
        g.attachments.insert(
            (msg_id.to_string(), pdf_att_id.clone()),
            pdf_bytes.to_vec(),
        );
        let msg = MockGmailMessage {
            id: msg_id.to_string(),
            thread_id: thread_id.to_string(),
            label_ids: vec!["INBOX".into(), "UNREAD".into()],
            from: "Newsletter <news@example.com>".into(),
            to: g.email.clone(),
            subject: "External Large HTML Display Body".into(),
            snippet: "External display body snippet".into(),
            internal_date_ms: 1_730_005_000_000,
            body_plain: String::new(),
            body_html: Some(html_body.to_string()),
            external_html_att_id: Some(ext_att_id),
            attachments: vec![MockGmailAttachment {
                part_id: "2".into(),
                attachment_id: pdf_att_id,
                filename: "brochure.pdf".into(),
                mime_type: "application/pdf".into(),
                cid: None,
                inline_body_data: false,
                bytes: pdf_bytes.to_vec(),
            }],
        };
        if !g.thread_order.iter().any(|t| t == thread_id) {
            g.thread_order.insert(0, thread_id.to_string());
        }
        g.threads.insert(
            thread_id.to_string(),
            MockGmailThread {
                id: thread_id.to_string(),
                messages: vec![msg],
            },
        );
    }

    /// Removes a specific message from an existing Gmail thread (for partial-thread deletion tests).
    pub fn remove_message_from_thread(&self, thread_id: &str, msg_id: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.threads.get_mut(thread_id) {
            t.messages.retain(|m| m.id != msg_id);
        }
    }

    /// Adds a reply message to an existing Gmail thread.
    pub fn add_message_to_thread(&self, thread_id: &str, msg_id: &str, body_plain: &str) {
        let mut g = self.inner.lock().unwrap();
        let email = g.email.clone();
        if let Some(t) = g.threads.get_mut(thread_id) {
            let subj = t
                .messages
                .first()
                .map(|m| m.subject.clone())
                .unwrap_or_else(|| "Thread".into());
            t.messages.push(MockGmailMessage {
                id: msg_id.to_string(),
                thread_id: thread_id.to_string(),
                label_ids: vec!["INBOX".into()],
                from: "Reply <reply@example.com>".into(),
                to: email,
                subject: subj,
                snippet: body_plain.to_string(),
                internal_date_ms: 1_730_004_000_000,
                body_plain: body_plain.to_string(),
                body_html: None,
                external_html_att_id: None,
                attachments: Vec::new(),
            });
        }
    }

    pub fn install_barrier(&self, method: &str, path_contains: &str) -> RequestBarrier {
        let b = RequestBarrier::new_public();
        self.inner.lock().unwrap().barriers.push((
            method.to_string(),
            path_contains.to_string(),
            b.clone(),
        ));
        b
    }

    pub fn draft_exists(&self, draft_id: &str) -> bool {
        self.inner.lock().unwrap().drafts.contains_key(draft_id)
    }

    pub fn oauth_refreshes(&self) -> usize {
        self.inner.lock().unwrap().oauth_refreshes
    }

    pub fn set_required_client_secret(&self, secret: Option<&str>) {
        self.inner.lock().unwrap().required_client_secret = secret.map(str::to_string);
    }

    pub fn last_oauth_token_body(&self) -> Option<String> {
        self.inner.lock().unwrap().last_oauth_token_body.clone()
    }
}

fn handle_gmail_http(inner: &Arc<Mutex<GmailInner>>, req: HttpRequest) -> HttpResponse {
    // Check installed RequestBarriers BEFORE holding mutex!
    let maybe_barrier = {
        let mut g = inner.lock().unwrap();
        g.barriers
            .iter()
            .position(|(m, p, _)| m == &req.method && req.path.contains(p.as_str()))
            .map(|idx| g.barriers.remove(idx).2)
    };
    if let Some(barrier) = maybe_barrier {
        barrier.hit_and_wait();
    }

    let mut g = inner.lock().unwrap();
    g.recorded_calls
        .push((req.method.clone(), req.path.clone()));

    if req.method == "POST" && req.path == "/oauth2/token" {
        let body_str = String::from_utf8_lossy(&req.body).into_owned();
        g.last_oauth_token_body = Some(body_str.clone());
        let params: HashMap<String, String> = url::form_urlencoded::parse(body_str.as_bytes())
            .into_owned()
            .collect();
        if let Some(ref expected) = g.required_client_secret {
            match params.get("client_secret") {
                None => {
                    return HttpResponse::json(
                        400,
                        &json!({
                            "error": "invalid_request",
                            "error_description": "client_secret is missing."
                        }),
                    );
                }
                Some(got) if got != expected => {
                    return HttpResponse::json(
                        401,
                        &json!({
                            "error": "invalid_client",
                            "error_description": "Unauthorized"
                        }),
                    );
                }
                Some(_) => {}
            }
        }
        g.oauth_refreshes += 1;
        let is_auth_code = params.get("grant_type").map(String::as_str) == Some("authorization_code");
        let mut resp = json!({
            "access_token": format!("fresh-token-{}", g.oauth_refreshes),
            "expires_in": 3600,
            "token_type": "Bearer",
        });
        if is_auth_code {
            resp["refresh_token"] = json!(format!("fresh-refresh-{}", g.oauth_refreshes));
        }
        return HttpResponse::json(200, &resp);
    }

    let prefix = "/gmail/v1/users/me";
    let Some(rel) = req.path.strip_prefix(prefix) else {
        return HttpResponse::text(404, "unknown gmail route");
    };

    if req.method == "GET" && rel == "/profile" {
        let total = g.threads.len() as u64;
        return HttpResponse::json(
            200,
            &json!({
                "emailAddress": g.email,
                "messagesTotal": total,
                "threadsTotal": total,
                "historyId": g.history_id.to_string(),
            }),
        );
    }

    if req.method == "GET" && rel == "/threads" {
        let page_token = req.query_param("pageToken").unwrap_or_default();
        if !page_token.is_empty() && g.fail_next_page_token_400 {
            g.fail_next_page_token_400 = false;
            return HttpResponse::json(
                400,
                &json!({ "error": { "code": 400, "message": "Invalid pageToken" } }),
            );
        }
        let offset = page_token
            .strip_prefix("p:")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let max_results = req
            .query_param("maxResults")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(40);
        let total = g.thread_order.len();
        let end = (offset + max_results).min(total);
        let threads_json: Vec<Value> = if offset < total {
            g.thread_order[offset..end]
                .iter()
                .filter_map(|tid| g.threads.get(tid))
                .map(|t| {
                    json!({
                        "id": t.id,
                        "snippet": t.messages.last().map(|m| m.snippet.as_str()).unwrap_or(""),
                        "historyId": g.history_id.to_string(),
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut body = json!({ "threads": threads_json });
        if end < total {
            body["nextPageToken"] = Value::String(format!("p:{end}"));
        }
        return HttpResponse::json(200, &body);
    }

    if req.method == "GET" && rel == "/drafts" {
        let list: Vec<Value> = g
            .drafts
            .iter()
            .map(|(did, (mid, tid))| {
                json!({
                    "id": did,
                    "message": { "id": mid, "threadId": tid }
                })
            })
            .collect();
        return HttpResponse::json(200, &json!({ "drafts": list }));
    }

    if req.method == "POST" && rel == "/drafts" {
        g.next_seq += 1;
        let did = format!("gd-new-{}", g.next_seq);
        let mid = format!("gm-new-{}", g.next_seq);
        let tid = format!("gt-new-{}", g.next_seq);
        g.drafts.insert(did.clone(), (mid.clone(), tid.clone()));
        return HttpResponse::json(
            200,
            &json!({ "id": did, "message": { "id": mid, "threadId": tid } }),
        );
    }

    if req.method == "PUT" && rel.starts_with("/drafts/") {
        let did = rel.trim_start_matches("/drafts/").to_string();
        let (mid, tid) = g
            .drafts
            .get(&did)
            .cloned()
            .unwrap_or_else(|| ("gm-upd".into(), "gt-upd".into()));
        return HttpResponse::json(
            200,
            &json!({ "id": did, "message": { "id": mid, "threadId": tid } }),
        );
    }

    if req.method == "DELETE" && rel.starts_with("/drafts/") {
        let did = rel.trim_start_matches("/drafts/");
        g.drafts.remove(did);
        return HttpResponse::bytes(204, "text/plain", Vec::new());
    }

    if req.method == "POST" && (rel == "/drafts/send" || rel == "/messages/send") {
        g.next_seq += 1;
        return HttpResponse::json(
            200,
            &json!({ "id": format!("gm-sent-{}", g.next_seq), "threadId": format!("gt-sent-{}", g.next_seq) }),
        );
    }

    if req.method == "GET" && rel == "/history" {
        if g.fail_next_history_403_rl > 0 {
            g.fail_next_history_403_rl -= 1;
            return HttpResponse::json(
                403,
                &json!({
                    "error": {
                        "code": 403,
                        "message": "User-rate limit exceeded.",
                        "errors": [{ "domain": "usageLimits", "reason": "userRateLimitExceeded" }]
                    }
                }),
            );
        }
        if g.history_expired {
            return HttpResponse::json(
                404,
                &json!({ "error": { "code": 404, "message": "historyId too old" } }),
            );
        }
        return HttpResponse::json(
            200,
            &json!({
                "historyId": g.history_id.to_string(),
                "history": g.history_events,
            }),
        );
    }

    if req.method == "POST" && rel == "/messages/batchDelete" {
        if let Ok(body) = req.json_body()
            && let Some(ids) = body["ids"].as_array()
        {
            let doomed: std::collections::HashSet<&str> =
                ids.iter().filter_map(Value::as_str).collect();
            for thr in g.threads.values_mut() {
                thr.messages.retain(|m| !doomed.contains(m.id.as_str()));
            }
            g.threads.retain(|_, t| !t.messages.is_empty());
        }
        return HttpResponse::bytes(204, "text/plain", Vec::new());
    }

    if let Some(rest) = rel.strip_prefix("/threads/") {
        if let Some(tid) = rest.strip_suffix("/trash")
            && req.method == "POST"
        {
            if let Some(thr) = g.threads.get_mut(tid) {
                for m in &mut thr.messages {
                    m.label_ids.retain(|l| l != "INBOX");
                    if !m.label_ids.iter().any(|l| l == "TRASH") {
                        m.label_ids.push("TRASH".into());
                    }
                }
            }
            return HttpResponse::json(200, &json!({ "id": tid }));
        }
        if let Some(tid) = rest.strip_suffix("/modify")
            && req.method == "POST"
        {
            if g.fail_next_modify_403_rl > 0 {
                g.fail_next_modify_403_rl -= 1;
                return HttpResponse::json(
                    403,
                    &json!({
                        "error": {
                            "code": 403,
                            "message": "User-rate limit exceeded.",
                            "errors": [{ "domain": "usageLimits", "reason": "userRateLimitExceeded" }]
                        }
                    }),
                );
            }
            if let Ok(body) = req.json_body()
                && let Some(thr) = g.threads.get_mut(tid)
            {
                let add: Vec<String> = body["addLabelIds"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let rem: Vec<String> = body["removeLabelIds"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                for m in &mut thr.messages {
                    m.label_ids.retain(|l| !rem.contains(l));
                    for l in &add {
                        if !m.label_ids.contains(l) {
                            m.label_ids.push(l.clone());
                        }
                    }
                }
            }
            return HttpResponse::json(200, &json!({ "id": tid }));
        }
        if req.method == "DELETE" {
            g.threads.remove(rest);
            g.thread_order.retain(|t| t != rest);
            return HttpResponse::bytes(204, "text/plain", Vec::new());
        }
        if req.method == "GET" {
            if g.fail_next_thread_get_429 > 0 {
                g.fail_next_thread_get_429 -= 1;
                return HttpResponse::json(
                    429,
                    &json!({ "error": { "code": 429, "message": "Rate limit exceeded" } }),
                );
            }
            if g.fail_next_thread_get_403_rl > 0 {
                g.fail_next_thread_get_403_rl -= 1;
                return HttpResponse::json(
                    403,
                    &json!({
                        "error": {
                            "code": 403,
                            "message": "User-rate limit exceeded.",
                            "errors": [{ "domain": "usageLimits", "reason": "userRateLimitExceeded" }]
                        }
                    }),
                );
            }
            let Some(thr) = g.threads.get(rest) else {
                return HttpResponse::text(404, "thread not found");
            };
            let msgs: Vec<Value> = thr.messages.iter().map(|m| g.render_message_json(m)).collect();
            return HttpResponse::json(
                200,
                &json!({
                    "id": thr.id,
                    "historyId": g.history_id.to_string(),
                    "messages": msgs,
                }),
            );
        }
    }

    if let Some(rest) = rel.strip_prefix("/messages/")
        && req.method == "GET"
    {
        if let Some((mid, aid)) = rest.split_once("/attachments/") {
            g.attachment_downloads
                .push((mid.to_string(), aid.to_string()));
            if let Some(bytes) = g.attachments.get(&(mid.to_string(), aid.to_string())) {
                return HttpResponse::json(
                    200,
                    &json!({
                        "size": bytes.len(),
                        "data": URL_SAFE_NO_PAD.encode(bytes),
                    }),
                );
            }
            return HttpResponse::text(404, "attachment not found or expired");
        }
        for thr in g.threads.values() {
            if let Some(m) = thr.messages.iter().find(|m| m.id == rest) {
                return HttpResponse::json(200, &g.render_message_json(m));
            }
        }
        return HttpResponse::text(404, "message not found");
    }

    HttpResponse::text(404, &format!("unhandled gmail route: {} {}", req.method, rel))
}
