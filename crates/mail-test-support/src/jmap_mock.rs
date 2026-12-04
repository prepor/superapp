//! Strict stateful Fastmail JMAP mock server (RFC 8620 + RFC 8621 + RFC 8058).
//!
//! Enforces:
//! - RFC 8621 §4.1.2.2 vs RFC 8058 header property forms (`header:List-Unsubscribe:asText` REJECTED!)
//! - RFC 8620 §5.5 server-clamped `Email/query` limits
//! - `anchorNotFound`, `cannotCalculateChanges`, partial `Email/get` `notFound`, tied timestamps
//! - Zero-download assertions on `/jmap/download/...`
//! - Deterministic `RequestBarrier` synchronization for race tests (zero sleeps!)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};

use serde_json::{Value, json};

use crate::fixtures::{encode_png, rich_media_newsletter_html};
use crate::http_server::{HttpRequest, HttpResponse, MockHttpServer};

#[derive(Clone, Debug)]
pub struct MockJmapAttachment {
    pub blob_id: String,
    pub name: String,
    pub mime_type: String,
    pub cid: Option<String>,
    pub disposition: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct MockJmapEmail {
    pub id: String,
    pub thread_id: String,
    pub mailbox_ids: Vec<String>,
    pub keywords: Vec<String>,
    pub from_name: String,
    pub from_email: String,
    pub to: Vec<String>,
    pub subject: String,
    pub preview: String,
    pub received_at_ms: i64,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub attachments: Vec<MockJmapAttachment>,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
}

impl MockJmapEmail {
    pub fn simple(
        id: impl Into<String>,
        thread_id: impl Into<String>,
        mailbox: &str,
        subject: impl Into<String>,
        received_at_ms: i64,
        unread: bool,
    ) -> Self {
        let id = id.into();
        let thread_id = thread_id.into();
        let subject = subject.into();
        let mut keywords = Vec::new();
        if !unread {
            keywords.push("$seen".to_string());
        }
        Self {
            preview: format!("Preview for {subject}"),
            body_plain: format!("Plain body of {subject} ({id})"),
            id,
            thread_id,
            mailbox_ids: vec![mailbox.to_string()],
            keywords,
            from_name: "Fixture Sender".into(),
            from_email: "sender@example.com".into(),
            to: vec!["me@fastmail.test".into()],
            subject,
            received_at_ms,
            body_html: None,
            attachments: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        }
    }

    fn received_at_iso(&self) -> String {
        let secs = self.received_at_ms / 1000;
        let millis = (self.received_at_ms % 1000).unsigned_abs();
        chrono_iso_from_epoch(secs, millis)
    }

    fn to_jmap_json(
        &self,
        properties: Option<&[String]>,
        fetch_text_body_values: bool,
        fetch_html_body_values: bool,
        fetch_all_body_values: bool,
    ) -> Value {
        let mut mailbox_map = serde_json::Map::new();
        for mb in &self.mailbox_ids {
            mailbox_map.insert(mb.clone(), Value::Bool(true));
        }
        let mut kw_map = serde_json::Map::new();
        for kw in &self.keywords {
            kw_map.insert(kw.clone(), Value::Bool(true));
        }
        let mut body_values = serde_json::Map::new();
        if fetch_all_body_values || fetch_text_body_values {
            body_values.insert(
                "p1".into(),
                json!({ "value": self.body_plain, "isEncodingProblem": false }),
            );
        }
        let mut html_body = Vec::new();
        if let Some(ref html) = self.body_html {
            if fetch_all_body_values || fetch_html_body_values {
                body_values.insert(
                    "p2".into(),
                    json!({ "value": html, "isEncodingProblem": false }),
                );
            }
            html_body.push(json!({ "partId": "p2", "type": "text/html" }));
        }
        let atts: Vec<Value> = self
            .attachments
            .iter()
            .map(|a| {
                let mut obj = json!({
                    "blobId": a.blob_id,
                    "name": a.name,
                    "type": a.mime_type,
                    "size": a.bytes.len() as u64,
                    "disposition": a.disposition,
                });
                if let Some(ref cid) = a.cid {
                    obj["cid"] = Value::String(cid.clone());
                }
                obj
            })
            .collect();

        let to_arr: Vec<Value> = self
            .to
            .iter()
            .map(|addr| json!({ "name": "", "email": addr }))
            .collect();

        let mut full = serde_json::Map::new();
        full.insert("id".into(), Value::String(self.id.clone()));
        full.insert("blobId".into(), Value::String(format!("blob-{}", self.id)));
        full.insert("threadId".into(), Value::String(self.thread_id.clone()));
        full.insert("mailboxIds".into(), Value::Object(mailbox_map));
        full.insert("keywords".into(), Value::Object(kw_map));
        full.insert(
            "from".into(),
            json!([{ "name": self.from_name, "email": self.from_email }]),
        );
        full.insert("to".into(), Value::Array(to_arr));
        full.insert("cc".into(), json!([]));
        full.insert("replyTo".into(), json!([]));
        full.insert("subject".into(), Value::String(self.subject.clone()));
        full.insert("sentAt".into(), Value::String(self.received_at_iso()));
        full.insert("receivedAt".into(), Value::String(self.received_at_iso()));
        full.insert("preview".into(), Value::String(self.preview.clone()));
        full.insert(
            "messageId".into(),
            json!([format!("{}@fixture.example.com", self.id)]),
        );
        full.insert("inReplyTo".into(), json!([]));
        full.insert("references".into(), json!([]));
        full.insert(
            "textBody".into(),
            json!([{ "partId": "p1", "type": "text/plain" }]),
        );
        full.insert("htmlBody".into(), Value::Array(html_body));
        full.insert("bodyValues".into(), Value::Object(body_values));
        full.insert("attachments".into(), Value::Array(atts));
        full.insert(
            "hasAttachment".into(),
            Value::Bool(!self.attachments.is_empty()),
        );
        if let Some(ref u) = self.list_unsubscribe {
            full.insert("header:List-Unsubscribe".into(), Value::String(u.clone()));
            let urls: Vec<Value> = u
                .split(',')
                .map(|s| s.trim().trim_matches(&['<', '>'][..]))
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_string()))
                .collect();
            full.insert(
                "header:List-Unsubscribe:asURLs".into(),
                Value::Array(urls),
            );
        }
        if let Some(ref up) = self.list_unsubscribe_post {
            full.insert(
                "header:List-Unsubscribe-Post".into(),
                Value::String(up.clone()),
            );
            full.insert(
                "header:List-Unsubscribe-Post:asText".into(),
                Value::String(up.clone()),
            );
        }

        // Honor requested `properties` strictly (always including `id` per RFC 8620 §5.1).
        if let Some(req_props) = properties {
            let mut filtered = serde_json::Map::new();
            filtered.insert("id".into(), Value::String(self.id.clone()));
            for prop in req_props {
                if let Some(v) = full.get(prop) {
                    filtered.insert(prop.clone(), v.clone());
                } else if prop.starts_with("header:") {
                    filtered.insert(prop.clone(), Value::Null);
                }
            }
            Value::Object(filtered)
        } else {
            Value::Object(full)
        }
    }
}

fn chrono_iso_from_epoch(secs: i64, millis: u64) -> String {
    // Simple deterministic UTC formatter without adding chrono dependency to mail-test-support.
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{millis:03}Z")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as i64, d as i64)
}

#[derive(Clone)]
pub struct RequestBarrier {
    inner: Arc<(Mutex<BarrierState>, Condvar)>,
}

struct BarrierState {
    arrived: bool,
    released: bool,
}

impl RequestBarrier {
    pub(crate) fn new_public() -> Self {
        Self::new()
    }

    fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(BarrierState {
                    arrived: false,
                    released: false,
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn wait_arrived(&self, timeout: std::time::Duration) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        while !g.arrived {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (ng, res) = cvar.wait_timeout(g, rem).unwrap();
            g = ng;
            if res.timed_out() && !g.arrived {
                return false;
            }
        }
        true
    }

    pub fn release(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.released = true;
        cvar.notify_all();
    }

    pub(crate) fn hit_and_wait(&self) {
        let (lock, cvar) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.arrived = true;
        cvar.notify_all();
        while !g.released {
            g = cvar.wait(g).unwrap();
        }
    }
}

#[derive(Clone, Debug)]
struct ChangeEntry {
    state_after: u64,
    created: Vec<String>,
    updated: Vec<String>,
    destroyed: Vec<String>,
}

struct JmapInner {
    username: String,
    account_id: String,
    base_url: String,
    emails: BTreeMap<String, MockJmapEmail>,
    blobs: HashMap<String, Vec<u8>>,
    state_version: u64,
    min_valid_state: u64,
    changes: Vec<ChangeEntry>,
    query_limit_cap: Option<usize>,
    force_not_found: HashSet<String>,
    fail_query_after_n: Option<usize>,
    fail_next_email_set: usize,
    query_calls_seen: usize,
    reject_downloads: bool,
    download_requests: Vec<String>,
    method_calls: Vec<(String, Value)>,
    anchor_not_found_count: usize,
    barriers: HashMap<String, RequestBarrier>,
    next_id_seq: u64,
}

/// Table-driven RFC 8621 §4.1.2.2 + RFC 8058 JMAP `header:*` property form validator.
/// Case-insensitively enforces allowed header forms (e.g. allows `:asURLs` and `:all` on
/// `List-Unsubscribe`, forbids `:asText` on structured headers like `List-Unsubscribe`, `From`, `Date`).
pub fn validate_jmap_email_property(prop: &str) -> Result<(), String> {
    let Some(rest) = prop.strip_prefix("header:") else {
        return Ok(());
    };
    let mut parts = rest.split(':');
    let header_name = parts.next().unwrap_or("");
    if header_name.is_empty() {
        return Err(format!("empty header name in property '{prop}'"));
    }
    let lower = header_name.to_ascii_lowercase();
    let mut form: Option<&str> = None;
    let mut saw_all = false;
    for seg in parts {
        match seg {
            "all" if !saw_all => saw_all = true,
            "asRaw" | "asText" | "asAddresses" | "asGroupedAddresses" | "asMessageIds"
            | "asDate" | "asURLs"
                if form.is_none() && !saw_all =>
            {
                form = Some(seg);
            }
            other => {
                return Err(format!("invalid header modifier '{other}' in '{prop}'"));
            }
        }
    }
    if let Some(f) = form {
        let valid = match lower.as_str() {
            "from" | "to" | "cc" | "bcc" | "reply-to" | "sender" | "resent-from"
            | "resent-sender" | "resent-to" | "resent-cc" | "resent-bcc" | "resent-reply-to" => {
                matches!(f, "asRaw" | "asAddresses" | "asGroupedAddresses")
            }
            "date" | "resent-date" => matches!(f, "asRaw" | "asDate"),
            "message-id" | "resent-message-id" | "in-reply-to" | "references" => {
                matches!(f, "asRaw" | "asMessageIds")
            }
            "received" | "return-path" => matches!(f, "asRaw"),
            "list-unsubscribe" | "list-post" | "list-help" | "list-subscribe"
            | "list-owner" | "list-archive" => matches!(f, "asRaw" | "asURLs"),
            _ => true,
        };
        if !valid {
            return Err(format!(
                "RFC 8621 §4.1.2.2 forbids header form ':{f}' on header '{header_name}' in '{prop}'"
            ));
        }
    }
    Ok(())
}

impl JmapInner {
    fn sorted_email_ids_with(&self, filter_mailbox: Option<&str>, ascending: bool) -> Vec<String> {
        let mut items: Vec<(&String, i64)> = self
            .emails
            .iter()
            .filter(|(_, e)| {
                filter_mailbox
                    .is_none_or(|mb| e.mailbox_ids.iter().any(|m| m == mb))
            })
            .map(|(id, e)| (id, e.received_at_ms))
            .collect();
        if ascending {
            items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
        } else {
            items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(a.0)));
        }
        items.into_iter().map(|(id, _)| id.clone()).collect()
    }

    fn current_state(&self) -> String {
        format!("st-{}", self.state_version)
    }

    fn current_query_state(&self) -> String {
        format!("qst-{}", self.state_version)
    }

    fn parse_state(s: &str) -> Option<u64> {
        s.strip_prefix("st-")?.parse::<u64>().ok()
    }

    fn record_change(&mut self, created: Vec<String>, updated: Vec<String>, destroyed: Vec<String>) {
        self.state_version += 1;
        self.changes.push(ChangeEntry {
            state_after: self.state_version,
            created,
            updated,
            destroyed,
        });
    }
}

pub struct MockJmapServer {
    server: MockHttpServer,
    inner: Arc<Mutex<JmapInner>>,
}

impl MockJmapServer {
    pub fn start() -> Self {
        let inner = Arc::new(Mutex::new(JmapInner {
            username: "tester@fastmail.example".into(),
            account_id: "u-fixture-1".into(),
            base_url: String::new(),
            emails: BTreeMap::new(),
            blobs: HashMap::new(),
            state_version: 1,
            min_valid_state: 1,
            changes: Vec::new(),
            query_limit_cap: None,
            force_not_found: HashSet::new(),
            fail_query_after_n: None,
            fail_next_email_set: 0,
            query_calls_seen: 0,
            reject_downloads: false,
            download_requests: Vec::new(),
            method_calls: Vec::new(),
            anchor_not_found_count: 0,
            barriers: HashMap::new(),
            next_id_seq: 10_000,
        }));

        let inner_srv = Arc::clone(&inner);
        let server = MockHttpServer::start(move |req: HttpRequest| {
            handle_jmap_http(&inner_srv, req)
        });
        inner.lock().unwrap().base_url = server.base_url();
        Self { server, inner }
    }

    pub fn session_url(&self) -> String {
        format!("{}/jmap/session", self.server.base_url())
    }

    pub fn api_url(&self) -> String {
        format!("{}/jmap/api", self.server.base_url())
    }

    pub fn username(&self) -> String {
        self.inner.lock().unwrap().username.clone()
    }

    pub fn set_query_limit_cap(&self, cap: Option<usize>) {
        self.inner.lock().unwrap().query_limit_cap = cap;
    }

    pub fn set_reject_downloads(&self, reject: bool) {
        self.inner.lock().unwrap().reject_downloads = reject;
    }

    pub fn set_fail_query_after(&self, count: Option<usize>) {
        let mut g = self.inner.lock().unwrap();
        g.fail_query_after_n = count;
        g.query_calls_seen = 0;
    }

    pub fn set_fail_next_email_set(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_email_set = count;
    }

    pub fn force_not_found_ids(&self, ids: impl IntoIterator<Item = String>) {
        let mut g = self.inner.lock().unwrap();
        g.force_not_found.clear();
        g.force_not_found.extend(ids);
    }

    pub fn install_barrier(&self, method_name: &str) -> RequestBarrier {
        let barrier = RequestBarrier::new();
        self.inner
            .lock()
            .unwrap()
            .barriers
            .insert(method_name.to_string(), barrier.clone());
        barrier
    }

    pub fn insert_email(&self, email: MockJmapEmail, log_change: bool) {
        let mut g = self.inner.lock().unwrap();
        for att in &email.attachments {
            g.blobs.insert(att.blob_id.clone(), att.bytes.clone());
        }
        let id = email.id.clone();
        let existed = g.emails.insert(id.clone(), email).is_some();
        if log_change {
            if existed {
                g.record_change(Vec::new(), vec![id], Vec::new());
            } else {
                g.record_change(vec![id], Vec::new(), Vec::new());
            }
        }
    }

    pub fn delete_email(&self, email_id: &str, log_change: bool) {
        let mut g = self.inner.lock().unwrap();
        g.emails.remove(email_id);
        if log_change {
            g.record_change(Vec::new(), Vec::new(), vec![email_id.to_string()]);
        }
    }

    pub fn expire_changes_state(&self) {
        let mut g = self.inner.lock().unwrap();
        g.state_version += 10;
        g.min_valid_state = g.state_version;
        g.changes.clear();
    }

    /// Seeds a rich deterministic mailbox with `total_emails` messages across all 5 folders +
    /// server drafts WITH attachments, rich HTML newsletters (hero + table + `cid:` + `data:` +
    /// 1×1 tracker + 404 + 302 redirect), tied timestamps, and binary PDF attachments.
    pub fn seed_mailbox(&self, total_emails: usize, media_base: &str) -> Vec<String> {
        let base_ts: i64 = 1_730_000_000_000;
        let cid_png = encode_png(48, 48, [17, 17, 17, 255]);
        let mut all_ids = Vec::with_capacity(total_emails);

        for i in 0..total_emails {
            let id = format!("em-{i:04}");
            let tid = format!("th-{i:04}");
            // Deliberately create tied timestamps on i=10..15 to exercise tie stability.
            let ts = if (10..=15).contains(&i) {
                base_ts - 10_000
            } else {
                base_ts - (i as i64) * 60_000
            };
            let mailbox = match i % 20 {
                16 => "mb-archive",
                17 => "mb-sent",
                18 => "mb-spam",
                19 => "mb-trash",
                _ => "mb-inbox",
            };
            let unread = i < 5 || i % 7 == 0;
            let mut em = MockJmapEmail::simple(
                id.clone(),
                tid.clone(),
                mailbox,
                format!("Thread #{i:04}: Engineering Update"),
                ts,
                unread,
            );
            em.from_name = format!("Sender {i}");
            em.from_email = format!("sender{i}@example.com");

            if i == 0 {
                // Top Inbox thread: rich newsletter with hero, table image, cid:, data:, tracker, 404, redirect + PDF attachment
                em.subject = "Rich Media Newsletter #0000".into();
                em.body_html = Some(rich_media_newsletter_html(media_base, "logo-cid-0"));
                em.list_unsubscribe = Some("<https://example.com/unsub/0>".into());
                em.list_unsubscribe_post = Some("List-Unsubscribe=One-Click".into());
                em.attachments.push(MockJmapAttachment {
                    blob_id: "blob-cid-0".into(),
                    name: "logo.png".into(),
                    mime_type: "image/png".into(),
                    cid: Some("logo-cid-0".into()),
                    disposition: "inline".into(),
                    bytes: cid_png.clone(),
                });
                em.attachments.push(MockJmapAttachment {
                    blob_id: "blob-pdf-0".into(),
                    name: "spec.pdf".into(),
                    mime_type: "application/pdf".into(),
                    cid: None,
                    disposition: "attachment".into(),
                    bytes: b"%PDF-1.4 fixture attachment payload".to_vec(),
                });
            } else if i == 1 {
                // CID-only thread (regression guard for prehydrated cid-only fetch!)
                em.subject = "CID Only Inline Thread #0001".into();
                em.body_html = Some(
                    r#"<html><body><p>Screenshot: <img src="cid:only-cid-1" alt="CID Shot" width="48" height="48" /></p></body></html>"#
                        .into(),
                );
                em.attachments.push(MockJmapAttachment {
                    blob_id: "blob-cid-1".into(),
                    name: "shot.png".into(),
                    mime_type: "image/png".into(),
                    cid: Some("only-cid-1".into()),
                    disposition: "inline".into(),
                    bytes: cid_png.clone(),
                });
            } else if i == 2 {
                // Server draft WITH a binary attachment — MUST NOT trigger /download/ during sync!
                em.subject = "Server Draft With Attachment".into();
                em.mailbox_ids = vec!["mb-drafts".into()];
                em.keywords = vec!["$seen".into(), "$draft".into()];
                em.attachments.push(MockJmapAttachment {
                    blob_id: "blob-draft-att-2".into(),
                    name: "draft-slides.pdf".into(),
                    mime_type: "application/pdf".into(),
                    cid: None,
                    disposition: "attachment".into(),
                    bytes: b"%PDF-1.4 draft attachment must stay lazy".to_vec(),
                });
            } else if i == 3 {
                // Spam thread with remote image (must stay blocked/masked!)
                em.mailbox_ids = vec!["mb-spam".into()];
                em.subject = "Spam Remote Image Guard".into();
                em.body_html = Some(format!(
                    r#"<html><body><p><img src="{media_base}/hero.png" alt="Spam Banner" /></p></body></html>"#
                ));
            } else if i % 10 == 0 {
                // Regular PDF attachments across deep threads (must stay 0 downloads during sync!)
                em.attachments.push(MockJmapAttachment {
                    blob_id: format!("blob-att-{i:04}"),
                    name: format!("doc-{i:04}.pdf"),
                    mime_type: "application/pdf".into(),
                    cid: None,
                    disposition: "attachment".into(),
                    bytes: format!("%PDF-1.4 payload {i}").into_bytes(),
                });
            }

            all_ids.push(id);
            self.insert_email(em, false);
        }

        all_ids
    }

    pub fn download_requests(&self) -> Vec<String> {
        self.inner.lock().unwrap().download_requests.clone()
    }

    pub fn clear_download_requests(&self) {
        self.inner.lock().unwrap().download_requests.clear();
    }

    pub fn method_calls(&self) -> Vec<(String, Value)> {
        self.inner.lock().unwrap().method_calls.clone()
    }

    pub fn clear_method_calls(&self) {
        let mut g = self.inner.lock().unwrap();
        g.method_calls.clear();
        g.anchor_not_found_count = 0;
    }

    pub fn anchor_not_found_count(&self) -> usize {
        self.inner.lock().unwrap().anchor_not_found_count
    }

    pub fn email_keywords(&self, email_id: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .unwrap()
            .emails
            .get(email_id)
            .map(|e| e.keywords.clone())
    }

    pub fn email_mailboxes(&self, email_id: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .unwrap()
            .emails
            .get(email_id)
            .map(|e| e.mailbox_ids.clone())
    }

    pub fn email_count(&self) -> usize {
        self.inner.lock().unwrap().emails.len()
    }
}

fn handle_jmap_http(inner: &Arc<Mutex<JmapInner>>, req: HttpRequest) -> HttpResponse {
    if req.method == "GET" && req.path == "/jmap/session" {
        let g = inner.lock().unwrap();
        let base = &g.base_url;
        return HttpResponse::json(
            200,
            &json!({
                "username": g.username,
                "apiUrl": format!("{base}/jmap/api"),
                "downloadUrl": format!("{base}/jmap/download/{{accountId}}/{{blobId}}/{{name}}?type={{type}}"),
                "uploadUrl": format!("{base}/jmap/upload/{{accountId}}"),
                "primaryAccounts": {
                    "urn:ietf:params:jmap:mail": g.account_id,
                    "urn:ietf:params:jmap:submission": g.account_id,
                }
            }),
        );
    }

    if req.method == "GET" && req.path.starts_with("/jmap/download/") {
        // /jmap/download/{accountId}/{blobId}/{name}
        let parts: Vec<&str> = req.path.split('/').collect();
        let blob_id = parts.get(4).copied().unwrap_or("").to_string();
        let mut g = inner.lock().unwrap();
        g.download_requests.push(blob_id.clone());
        if g.reject_downloads {
            return HttpResponse::text(500, "MockJmapServer: /download/ forbidden during sync!");
        }
        if let Some(bytes) = g.blobs.get(&blob_id).cloned() {
            return HttpResponse::bytes(200, "application/octet-stream", bytes);
        }
        return HttpResponse::text(404, "blob not found");
    }

    if req.method == "POST" && req.path.starts_with("/jmap/upload/") {
        let mut g = inner.lock().unwrap();
        g.next_id_seq += 1;
        let blob_id = format!("up-blob-{}", g.next_id_seq);
        let size = req.body.len();
        g.blobs.insert(blob_id.clone(), req.body);
        return HttpResponse::json(
            201,
            &json!({
                "accountId": g.account_id,
                "blobId": blob_id,
                "type": req.headers.get("content-type").cloned().unwrap_or_else(|| "application/octet-stream".into()),
                "size": size,
            }),
        );
    }

    if req.method == "POST" && req.path == "/jmap/api" {
        let Ok(body) = req.json_body() else {
            return HttpResponse::text(400, "invalid JMAP JSON");
        };
        let Some(calls) = body["methodCalls"].as_array() else {
            return HttpResponse::text(400, "missing methodCalls");
        };

        // Check for any installed barrier on any method in this batch BEFORE holding mutex.
        for call in calls {
            if let Some(method) = call.get(0).and_then(Value::as_str) {
                let maybe_barrier = inner.lock().unwrap().barriers.remove(method);
                if let Some(barrier) = maybe_barrier {
                    barrier.hit_and_wait();
                }
            }
        }

        let mut g = inner.lock().unwrap();
        let mut responses = Vec::new();
        for call in calls {
            let method = call.get(0).and_then(Value::as_str).unwrap_or("");
            let args = call.get(1).cloned().unwrap_or(Value::Null);
            let call_id = call.get(2).and_then(Value::as_str).unwrap_or("0");
            g.method_calls.push((method.to_string(), args.clone()));

            let resp = dispatch_jmap_method(&mut g, method, &args, call_id);
            responses.push(resp);
        }
        return HttpResponse::json(200, &json!({ "methodResponses": responses }));
    }

    HttpResponse::text(404, "unknown JMAP route")
}

fn dispatch_jmap_method(g: &mut JmapInner, method: &str, args: &Value, call_id: &str) -> Value {
    match method {
        "Mailbox/get" => json!([
            "Mailbox/get",
            {
                "accountId": g.account_id,
                "state": "mb-1",
                "list": [
                    { "id": "mb-inbox", "name": "Inbox", "role": "inbox" },
                    { "id": "mb-archive", "name": "Archive", "role": "archive" },
                    { "id": "mb-sent", "name": "Sent", "role": "sent" },
                    { "id": "mb-spam", "name": "Spam", "role": "junk" },
                    { "id": "mb-trash", "name": "Trash", "role": "trash" },
                    { "id": "mb-drafts", "name": "Drafts", "role": "drafts" }
                ]
            },
            call_id
        ]),
        "Identity/get" => json!([
            "Identity/get",
            {
                "accountId": g.account_id,
                "state": "id-1",
                "list": [
                    { "id": "ident-1", "name": "Fixture User", "email": g.username }
                ]
            },
            call_id
        ]),
        "Email/query" => {
            g.query_calls_seen += 1;
            if let Some(fail_after) = g.fail_query_after_n
                && g.query_calls_seen > fail_after
            {
                return json!([
                    "error",
                    { "type": "serverFail", "description": "injected query failure for interrupted sync test" },
                    call_id
                ]);
            }
            let filter_mb = args["filter"]["inMailbox"].as_str();
            let ascending = args["sort"]
                .as_array()
                .and_then(|s| s.first())
                .and_then(|s| s["isAscending"].as_bool())
                .unwrap_or(false);
            let sorted = g.sorted_email_ids_with(filter_mb, ascending);
            let total = sorted.len();
            let start = if let Some(anchor) = args["anchor"].as_str() {
                let Some(idx) = sorted.iter().position(|id| id == anchor) else {
                    g.anchor_not_found_count += 1;
                    return json!([
                        "error",
                        { "type": "anchorNotFound", "description": format!("anchor {anchor} not found") },
                        call_id
                    ]);
                };
                let offset = args["anchorOffset"].as_i64().unwrap_or(0);
                (idx as i64 + offset).clamp(0, total as i64) as usize
            } else {
                args["position"].as_u64().unwrap_or(0) as usize
            };

            let req_limit = args["limit"].as_u64().unwrap_or(150) as usize;
            let eff_limit = g
                .query_limit_cap
                .map(|cap| req_limit.min(cap))
                .unwrap_or(req_limit);
            let end = (start + eff_limit).min(total);
            let slice = if start < total {
                sorted[start..end].to_vec()
            } else {
                Vec::new()
            };
            let mut resp_obj = json!({
                "accountId": g.account_id,
                "queryState": g.current_query_state(),
                "canCalculateChanges": true,
                "position": start,
                "ids": slice,
                "limit": eff_limit,
            });
            if args["calculateTotal"].as_bool() == Some(true) {
                resp_obj["total"] = json!(total);
            }
            json!(["Email/query", resp_obj, call_id])
        }
        "Email/get" => {
            // Strict table-driven RFC 8621 §4.1.2.2 vs RFC 8058 validation!
            let req_props: Option<Vec<String>> = args["properties"].as_array().map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
            if let Some(ref props) = req_props {
                for p in props {
                    if let Err(desc) = validate_jmap_email_property(p) {
                        return json!([
                            "error",
                            {
                                "type": "invalidArguments",
                                "description": desc,
                                "arguments": ["properties"]
                            },
                            call_id
                        ]);
                    }
                }
            }
            let fetch_text = args["fetchTextBodyValues"].as_bool().unwrap_or(false);
            let fetch_html = args["fetchHTMLBodyValues"].as_bool().unwrap_or(false);
            let fetch_all = args["fetchAllBodyValues"].as_bool().unwrap_or(false);
            let mut list = Vec::new();
            let mut not_found = Vec::new();
            if let Some(ids) = args["ids"].as_array() {
                for id in ids.iter().filter_map(Value::as_str) {
                    if g.force_not_found.contains(id) {
                        not_found.push(Value::String(id.to_string()));
                        continue;
                    }
                    if let Some(em) = g.emails.get(id) {
                        list.push(em.to_jmap_json(
                            req_props.as_deref(),
                            fetch_text,
                            fetch_html,
                            fetch_all,
                        ));
                    } else {
                        not_found.push(Value::String(id.to_string()));
                    }
                }
            }
            json!([
                "Email/get",
                {
                    "accountId": g.account_id,
                    "state": g.current_state(),
                    "list": list,
                    "notFound": not_found,
                },
                call_id
            ])
        }
        "Email/changes" => {
            let since_raw = args["sinceState"].as_str().unwrap_or("");
            let Some(since_ver) = JmapInner::parse_state(since_raw) else {
                return json!([
                    "error",
                    { "type": "cannotCalculateChanges", "description": "invalid state" },
                    call_id
                ]);
            };
            if since_ver < g.min_valid_state || since_ver > g.state_version {
                return json!([
                    "error",
                    { "type": "cannotCalculateChanges", "description": "expired state" },
                    call_id
                ]);
            }
            let max_changes = args["maxChanges"].as_u64().unwrap_or(500) as usize;
            let mut created = Vec::new();
            let mut updated = Vec::new();
            let mut destroyed = Vec::new();
            let mut new_ver = since_ver;
            let mut has_more = false;
            for entry in &g.changes {
                if entry.state_after <= since_ver {
                    continue;
                }
                let next_total = created.len()
                    + updated.len()
                    + destroyed.len()
                    + entry.created.len()
                    + entry.updated.len()
                    + entry.destroyed.len();
                if next_total > max_changes && new_ver > since_ver {
                    has_more = true;
                    break;
                }
                created.extend(entry.created.iter().cloned());
                updated.extend(entry.updated.iter().cloned());
                destroyed.extend(entry.destroyed.iter().cloned());
                new_ver = entry.state_after;
            }
            if !has_more {
                new_ver = g.state_version;
            }
            json!([
                "Email/changes",
                {
                    "accountId": g.account_id,
                    "oldState": since_raw,
                    "newState": format!("st-{new_ver}"),
                    "hasMoreChanges": has_more,
                    "created": created,
                    "updated": updated,
                    "destroyed": destroyed,
                },
                call_id
            ])
        }
        "Email/set" => {
            if g.fail_next_email_set > 0 {
                g.fail_next_email_set -= 1;
                return json!([
                    "error",
                    { "type": "serverFail", "description": "injected transient Email/set failure" },
                    call_id
                ]);
            }
            let mut created_map = serde_json::Map::new();
            let mut updated_map = serde_json::Map::new();
            let mut destroyed_list = Vec::new();
            let mut log_created = Vec::new();
            let mut log_updated = Vec::new();
            let mut log_destroyed = Vec::new();

            if let Some(create_obj) = args["create"].as_object() {
                for (client_key, spec) in create_obj {
                    g.next_id_seq += 1;
                    let new_id = format!("em-srv-{}", g.next_id_seq);
                    let tid = format!("th-srv-{}", g.next_id_seq);
                    let mbs: Vec<String> = spec["mailboxIds"]
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_else(|| vec!["mb-drafts".into()]);
                    let kws: Vec<String> = spec["keywords"]
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_else(|| vec!["$seen".into(), "$draft".into()]);
                    let subject = spec["subject"].as_str().unwrap_or("(no subject)").to_string();
                    let body = spec["bodyValues"]["1"]["value"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let mut em = MockJmapEmail::simple(
                        new_id.clone(),
                        tid.clone(),
                        mbs.first().map(String::as_str).unwrap_or("mb-drafts"),
                        subject,
                        1_730_500_000_000 + (g.next_id_seq as i64) * 1000,
                        false,
                    );
                    em.mailbox_ids = mbs;
                    em.keywords = kws;
                    em.body_plain = body;
                    g.emails.insert(new_id.clone(), em);
                    log_created.push(new_id.clone());
                    created_map.insert(
                        client_key.clone(),
                        json!({ "id": new_id, "threadId": tid, "blobId": format!("blob-{new_id}"), "size": 256 }),
                    );
                }
            }
            if let Some(update_obj) = args["update"].as_object() {
                for (email_id, patch) in update_obj {
                    if let Some(em) = g.emails.get_mut(email_id) {
                        if let Some(patch_map) = patch.as_object() {
                            if let Some(mbs) = patch_map.get("mailboxIds").and_then(Value::as_object) {
                                em.mailbox_ids = mbs
                                    .iter()
                                    .filter(|(_, v)| v.as_bool() == Some(true))
                                    .map(|(k, _)| k.clone())
                                    .collect();
                            }
                            for (k, v) in patch_map {
                                if let Some(mb_id) = k.strip_prefix("mailboxIds/") {
                                    if v.as_bool() == Some(true) {
                                        if !em.mailbox_ids.iter().any(|x| x == mb_id) {
                                            em.mailbox_ids.push(mb_id.to_string());
                                        }
                                    } else {
                                        em.mailbox_ids.retain(|x| x != mb_id);
                                    }
                                } else if let Some(kw) = k.strip_prefix("keywords/") {
                                    if v.as_bool() == Some(true) {
                                        if !em.keywords.iter().any(|x| x == kw) {
                                            em.keywords.push(kw.to_string());
                                        }
                                    } else {
                                        em.keywords.retain(|x| x != kw);
                                    }
                                }
                            }
                        }
                        log_updated.push(email_id.clone());
                        updated_map.insert(email_id.clone(), Value::Null);
                    }
                }
            }
            if let Some(destroy_arr) = args["destroy"].as_array() {
                for id in destroy_arr.iter().filter_map(Value::as_str) {
                    g.emails.remove(id);
                    log_destroyed.push(id.to_string());
                    destroyed_list.push(Value::String(id.to_string()));
                }
            }
            if !log_created.is_empty() || !log_updated.is_empty() || !log_destroyed.is_empty() {
                g.record_change(log_created, log_updated, log_destroyed);
            }
            json!([
                "Email/set",
                {
                    "accountId": g.account_id,
                    "newState": g.current_state(),
                    "created": Value::Object(created_map),
                    "updated": Value::Object(updated_map),
                    "destroyed": destroyed_list,
                },
                call_id
            ])
        }
        "EmailSubmission/set" => {
            let mut created_map = serde_json::Map::new();
            if let Some(create_obj) = args["create"].as_object() {
                for client_key in create_obj.keys() {
                    g.next_id_seq += 1;
                    created_map.insert(
                        client_key.clone(),
                        json!({ "id": format!("sub-{}", g.next_id_seq) }),
                    );
                }
            }
            json!([
                "EmailSubmission/set",
                {
                    "accountId": g.account_id,
                    "created": Value::Object(created_map),
                },
                call_id
            ])
        }
        other => json!([
            "error",
            { "type": "unknownMethod", "description": format!("unmocked method {other}") },
            call_id
        ]),
    }
}
