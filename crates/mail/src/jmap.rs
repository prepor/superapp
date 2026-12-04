//! Native Fastmail JMAP (RFC 8620 / RFC 8621) client:
//! session discovery, Mailbox/Identity mapping, batched initial & incremental delta sync
//! (`Email/changes`), 5-folder mutations, blob upload/download, atomic `$draft` sync,
//! and `EmailSubmission/set` with rich `htmlBody` + inline `cid:` preservation.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superapp_core::mail_model::{
    DraftLifecycle, MailAlias, MailDraftRecord, MailFolder, MailMessageRecord, MailProviderKind,
    MailThreadRecord,
};
use superapp_core::ui::DocMode;

use crate::db::{MailDb, StoredAccountRow};
use crate::html::{ImageResolver, normalize_cid, parse_email_html};
use crate::mime::{MimeBinaryPart, compose_body_parts, split_address_list, split_draft_quote};

pub const FASTMAIL_SESSION_URL: &str = "https://api.fastmail.com/jmap/session";

const JMAP_USING: [&str; 3] = [
    "urn:ietf:params:jmap:core",
    "urn:ietf:params:jmap:mail",
    "urn:ietf:params:jmap:submission",
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JmapFolderMap {
    pub inbox: String,
    pub archive: String,
    pub sent: String,
    pub spam: String,
    pub trash: String,
    pub drafts: String,
}

impl JmapFolderMap {
    pub fn id_for(&self, folder: MailFolder) -> Option<&str> {
        let s = match folder {
            MailFolder::Inbox => &self.inbox,
            MailFolder::Archive => &self.archive,
            MailFolder::Sent => &self.sent,
            MailFolder::Spam => &self.spam,
            MailFolder::Trash => &self.trash,
            MailFolder::Drafts => &self.drafts,
        };
        (!s.is_empty()).then_some(s.as_str())
    }

    pub fn folder_from_mailboxes(&self, ids: &serde_json::Map<String, Value>) -> MailFolder {
        if !self.trash.is_empty() && ids.contains_key(&self.trash) {
            MailFolder::Trash
        } else if !self.spam.is_empty() && ids.contains_key(&self.spam) {
            MailFolder::Spam
        } else if !self.inbox.is_empty() && ids.contains_key(&self.inbox) {
            MailFolder::Inbox
        } else if !self.drafts.is_empty() && ids.contains_key(&self.drafts) {
            MailFolder::Drafts
        } else if !self.archive.is_empty() && ids.contains_key(&self.archive) {
            MailFolder::Archive
        } else if !self.sent.is_empty() && ids.contains_key(&self.sent) {
            MailFolder::Sent
        } else {
            MailFolder::Archive
        }
    }
}

fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("SuperappMail/2.0")
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

fn format_reqwest_error(e: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(src) = cur {
        let s = src.to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push_str(": ");
            out.push_str(&s);
        }
        cur = src.source();
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JmapRetryPolicy {
    /// Safe for read-only calls (`Mailbox/get`, `Email/query`, `Email/changes`, `Email/get`, GET):
    /// retries transient transport errors and HTTP 429/502/503/504 up to 2 times.
    Idempotent,
    /// Safe for mutating calls (`Email/set`, `EmailSubmission/set`): retries ONLY when TCP/TLS
    /// connect failed before any request bytes were sent (`e.is_connect()`).
    ConnectOnly,
}

const JMAP_RETRY_BACKOFFS_MS: [u64; 2] = [300, 1000];

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 429 | 502 | 503 | 504)
}

fn is_retryable_reqwest_err(e: &reqwest::Error, policy: JmapRetryPolicy) -> bool {
    match policy {
        JmapRetryPolicy::ConnectOnly => e.is_connect(),
        JmapRetryPolicy::Idempotent => {
            e.is_connect() || e.is_timeout() || e.is_request() || e.is_body()
        }
    }
}

async fn jmap_post_with_policy(
    api_url: &str,
    token: &str,
    method_calls: Value,
    policy: JmapRetryPolicy,
    backoffs_ms: &[u64],
) -> Result<Value, String> {
    let body = json!({
        "using": JMAP_USING,
        "methodCalls": method_calls,
    });
    let mut last_err = String::new();
    for attempt in 0..=backoffs_ms.len() {
        let next_delay = backoffs_ms.get(attempt).copied();
        let client = http_client()?;
        match client.post(api_url).bearer_auth(token).json(&body).send().await {
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    let code = status.as_u16();
                    let txt = resp.text().await.unwrap_or_default();
                    last_err = format!(
                        "JMAP HTTP {}: {}",
                        code,
                        txt.chars().take(200).collect::<String>()
                    );
                    if policy == JmapRetryPolicy::Idempotent
                        && is_retryable_status(code)
                        && let Some(delay_ms) = next_delay
                    {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(last_err);
                }
                match resp.json::<Value>().await {
                    Ok(v) => return Ok(v),
                    Err(e) => {
                        last_err = format!("JMAP JSON decode failed: {}", format_reqwest_error(&e));
                        if is_retryable_reqwest_err(&e, policy)
                            && let Some(delay_ms) = next_delay
                        {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(last_err);
                    }
                }
            }
            Err(e) => {
                last_err = format!("JMAP request failed: {}", format_reqwest_error(&e));
                if is_retryable_reqwest_err(&e, policy)
                    && let Some(delay_ms) = next_delay
                {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

async fn jmap_post_idempotent(
    api_url: &str,
    token: &str,
    method_calls: Value,
) -> Result<Value, String> {
    jmap_post_with_policy(
        api_url,
        token,
        method_calls,
        JmapRetryPolicy::Idempotent,
        &JMAP_RETRY_BACKOFFS_MS,
    )
    .await
}

async fn jmap_post_mutation(
    api_url: &str,
    token: &str,
    method_calls: Value,
) -> Result<Value, String> {
    jmap_post_with_policy(
        api_url,
        token,
        method_calls,
        JmapRetryPolicy::ConnectOnly,
        &JMAP_RETRY_BACKOFFS_MS,
    )
    .await
}

fn find_method_response<'a>(resp: &'a Value, call_id: &str) -> Result<(&'a str, &'a Value), String> {
    let arr = resp
        .get("methodResponses")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing methodResponses in JMAP response".to_string())?;
    for entry in arr {
        if let Some(items) = entry.as_array()
            && items.len() >= 3
            && items[2].as_str() == Some(call_id)
        {
            let name = items[0].as_str().unwrap_or("");
            if name == "error" {
                let err_type = items[1]
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("jmapError");
                let desc = items[1]
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = items[1]
                    .get("arguments")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let detail = match (desc.is_empty(), args.is_empty()) {
                    (false, false) => format!("{desc} ({args})"),
                    (false, true) => desc.to_string(),
                    (true, false) => args,
                    (true, true) => items[1].to_string(),
                };
                return Err(format!("JMAP {err_type}: {detail}"));
            }
            return Ok((name, &items[1]));
        }
    }
    Err(format!("missing JMAP response for call {call_id}"))
}

/// Discovers a Fastmail JMAP session, maps the 5 folders + Drafts, and fetches all sending identities.
pub async fn connect_fastmail(
    session_url: &str,
    token: &str,
    display_name_override: &str,
) -> Result<(StoredAccountRow, Vec<MailAlias>), String> {
    let mut session_resp = None;
    let mut last_session_err = String::new();
    for attempt in 0..=JMAP_RETRY_BACKOFFS_MS.len() {
        let next_delay = JMAP_RETRY_BACKOFFS_MS.get(attempt).copied();
        let client = http_client()?;
        match client.get(session_url).bearer_auth(token).send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    let code = resp.status().as_u16();
                    last_session_err = format!(
                        "Fastmail auth failed (HTTP {code}): check your API token"
                    );
                    if is_retryable_status(code)
                        && let Some(delay_ms) = next_delay
                    {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(last_session_err);
                }
                session_resp = Some(resp);
                break;
            }
            Err(e) => {
                last_session_err =
                    format!("Fastmail session request failed: {}", format_reqwest_error(&e));
                if is_retryable_reqwest_err(&e, JmapRetryPolicy::Idempotent)
                    && let Some(delay_ms) = next_delay
                {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
                return Err(last_session_err);
            }
        }
    }
    let resp = session_resp.ok_or(last_session_err)?;
    let session: Value = resp
        .json()
        .await
        .map_err(|e| format!("Fastmail session JSON error: {}", format_reqwest_error(&e)))?;

    let api_url = session["apiUrl"]
        .as_str()
        .ok_or("Fastmail session missing apiUrl")?
        .to_string();
    let upload_url = session["uploadUrl"].as_str().unwrap_or("").to_string();
    let download_url = session["downloadUrl"].as_str().unwrap_or("").to_string();
    let username = session["username"]
        .as_str()
        .unwrap_or("fastmail@fastmail.com")
        .to_string();
    let remote_account_id = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .ok_or("Fastmail session missing primary mail accountId")?
        .to_string();

    let calls = json!([
        ["Mailbox/get", { "accountId": remote_account_id, "ids": null }, "mb"],
        ["Identity/get", { "accountId": remote_account_id, "ids": null }, "id"]
    ]);
    let init_resp = jmap_post_idempotent(&api_url, token, calls).await?;
    let (_, mb_data) = find_method_response(&init_resp, "mb")?;
    let (_, id_data) = find_method_response(&init_resp, "id")?;

    let mut folder_map = JmapFolderMap::default();
    if let Some(list) = mb_data.get("list").and_then(Value::as_array) {
        for mb in list {
            let id = mb["id"].as_str().unwrap_or("");
            let role = mb["role"].as_str().unwrap_or("").to_ascii_lowercase();
            let name = mb["name"].as_str().unwrap_or("").to_ascii_lowercase();
            match role.as_str() {
                "inbox" => folder_map.inbox = id.to_string(),
                "archive" => folder_map.archive = id.to_string(),
                "sent" => folder_map.sent = id.to_string(),
                "junk" => folder_map.spam = id.to_string(),
                "trash" => folder_map.trash = id.to_string(),
                "drafts" => folder_map.drafts = id.to_string(),
                _ if folder_map.archive.is_empty() && name == "archive" => {
                    folder_map.archive = id.to_string();
                }
                _ => {}
            }
        }
    }

    let account_id = format!("fm:{}", username.to_ascii_lowercase());
    let mut aliases = Vec::new();
    if let Some(list) = id_data.get("list").and_then(Value::as_array) {
        for (idx, ident) in list.iter().enumerate() {
            let email = ident["email"].as_str().unwrap_or("").trim().to_string();
            if email.is_empty() {
                continue;
            }
            let remote_id = ident["id"].as_str().unwrap_or("").to_string();
            let name = ident["name"].as_str().unwrap_or("").trim().to_string();
            let is_default = email.eq_ignore_ascii_case(&username) || idx == 0;
            aliases.push(MailAlias {
                id: format!("{account_id}:id:{remote_id}"),
                account_id: account_id.clone(),
                remote_id,
                email,
                display_name: name,
                is_default,
            });
        }
    }
    if aliases.is_empty() {
        aliases.push(MailAlias {
            id: format!("{account_id}:primary"),
            account_id: account_id.clone(),
            remote_id: String::new(),
            email: username.clone(),
            display_name: display_name_override.to_string(),
            is_default: true,
        });
    }

    let display_name = if !display_name_override.trim().is_empty() {
        display_name_override.trim().to_string()
    } else {
        "Fastmail".to_string()
    };

    let row = StoredAccountRow {
        id: account_id,
        provider: MailProviderKind::Fastmail,
        email: username,
        display_name,
        api_url,
        upload_url,
        download_url,
        remote_account_id,
        sync_cursor: String::new(),
        folder_map_json: serde_json::to_string(&folder_map).unwrap_or_else(|_| "{}".into()),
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

pub const EMAIL_GET_PROPS: [&str; 22] = [
    "id",
    "blobId",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "replyTo",
    "subject",
    "sentAt",
    "receivedAt",
    "preview",
    "messageId",
    "inReplyTo",
    "references",
    "textBody",
    "htmlBody",
    "bodyValues",
    "attachments",
    // Raw RFC 8621 header form (RFC 8621 §4.1.2 forbids `:asText` on structured RFC 2369 headers!).
    "header:List-Unsubscribe",
    "header:List-Unsubscribe-Post",
];

/// Result of running unbounded incremental `Email/changes` sync on a Fastmail account.
pub enum JmapDeltaOutcome {
    Synced {
        new_state: String,
        discovered_images: Vec<String>,
    },
    NeedFullResync,
}

/// Result of running one paginated batch of unlimited Fastmail full-mailbox backfill.
pub struct JmapBackfillOutcome {
    pub initial_sync_cursor: Option<String>,
    pub next_backfill_cursor: String,
    pub done: bool,
    pub remote_total: u64,
    pub seen_remote_thread_ids: Vec<String>,
}

const JMAP_QUERY_BATCH_SIZE: usize = 150;
const JMAP_GET_CHUNK_SIZE: usize = 75;

/// Loops `Email/changes` until `hasMoreChanges == false` (NO arbitrary cap!) and persists
/// every created, updated, and destroyed message transactionally into local SQLite.
/// Never downloads attachment blobs during sync.
pub async fn sync_fastmail_delta(
    db_path: &Path,
    acc: &StoredAccountRow,
    token: &str,
    images_dir: &Path,
) -> Result<JmapDeltaOutcome, String> {
    let folder_map: JmapFolderMap =
        serde_json::from_str(&acc.folder_map_json).unwrap_or_default();
    let mut state = acc.sync_cursor.clone();
    let mut all_discovered = Vec::new();

    loop {
        let calls = json!([
            ["Email/changes", {
                "accountId": acc.remote_account_id,
                "sinceState": state,
                "maxChanges": 500
            }, "c"]
        ]);
        let resp = jmap_post_idempotent(&acc.api_url, token, calls).await?;
        let c_data = match find_method_response(&resp, "c") {
            Ok((_, v)) => v,
            Err(e) if e.contains("cannotCalculateChanges") => {
                return Ok(JmapDeltaOutcome::NeedFullResync);
            }
            Err(e) => return Err(e),
        };
        let new_state = c_data["newState"]
            .as_str()
            .unwrap_or(&state)
            .to_string();
        let has_more = c_data["hasMoreChanges"].as_bool().unwrap_or(false);
        let destroyed: Vec<String> = c_data["destroyed"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let mut fetch_ids: Vec<String> = Vec::new();
        for key in ["created", "updated"] {
            if let Some(arr) = c_data[key].as_array() {
                for id in arr.iter().filter_map(Value::as_str) {
                    if !fetch_ids.iter().any(|x| x == id) {
                        fetch_ids.push(id.to_string());
                    }
                }
            }
        }

        if !destroyed.is_empty() {
            let db = MailDb::open(db_path).map_err(|e| format!("db open failed: {e}"))?;
            db.with_transaction(|tx| {
                for rid in &destroyed {
                    tx.delete_message_and_recompute_thread(&acc.id, rid)?;
                }
                Ok(())
            })
            .map_err(|e| format!("db delete destroyed failed: {e}"))?;
        }

        if !fetch_ids.is_empty() {
            let emails = fetch_emails_by_ids(acc, token, &fetch_ids).await?.0;
            let imgs = persist_jmap_emails(
                db_path,
                acc,
                &folder_map,
                &emails,
                images_dir,
                true,
            )?;
            for u in imgs {
                if all_discovered.len() < 24 && !all_discovered.contains(&u) {
                    all_discovered.push(u);
                }
            }
        }

        // Checkpoint cursor after every changes page so interrupted large deltas resume cleanly.
        if let Ok(db) = MailDb::open(db_path) {
            let _ = db.update_account_sync(
                &acc.id,
                &new_state,
                Utc::now().timestamp_millis(),
                None,
            );
        }

        if !has_more || new_state == state {
            state = new_state;
            break;
        }
        state = new_state;
    }

    Ok(JmapDeltaOutcome::Synced {
        new_state: state,
        discovered_images: all_discovered,
    })
}

/// Executes ONE paginated batch of unlimited newest-to-oldest full-mailbox backfill via
/// `Email/query` (`calculateTotal: true`, anchor-based pagination with lossless step-back fallback) +
/// `Email/get` only for messages not yet stored locally (or all messages when `skip_cached == false`
/// during a full resync). Never downloads attachment blobs during sync.
pub async fn sync_fastmail_backfill_batch(
    db_path: &Path,
    acc: &StoredAccountRow,
    token: &str,
    images_dir: &Path,
    skip_cached: bool,
) -> Result<JmapBackfillOutcome, String> {
    let folder_map: JmapFolderMap =
        serde_json::from_str(&acc.folder_map_json).unwrap_or_default();
    let (anchor_opt, offset) = parse_jmap_backfill_cursor(&acc.backfill_cursor);

    let (mut ids, mut actual_position, mut total, mut queried_state, anchor_fell_back) =
        query_jmap_email_ids(
            acc,
            token,
            anchor_opt.as_deref(),
            offset,
            acc.sync_cursor.is_empty(),
        )
        .await?;

    // If our anchor was deleted remotely (`anchorNotFound`), restart cleanly from position 0.
    // Checking whether any single fallback ID exists in SQLite is NOT proof of contiguous prefix
    // coverage because a mid-backfill delta sync can cache isolated later-page messages; restarting
    // at 0 is cheap (already-synced IDs are skipped by `filter_missing_remote_message_ids`) and
    // mathematically guarantees ZERO skipped messages even across multi-page deletions + deltas.
    if anchor_fell_back && (actual_position > 0 || (ids.is_empty() && total > 0)) {
        let (r_ids, r_pos, r_tot, r_state, _) =
            query_jmap_email_ids(acc, token, None, 0, acc.sync_cursor.is_empty()).await?;
        ids = r_ids;
        actual_position = r_pos;
        total = r_tot;
        if queried_state.is_none() {
            queried_state = r_state;
        }
    }

    let batch_len = ids.len();
    let last_id = ids.last().cloned();
    let next_offset = actual_position.saturating_add(batch_len);

    let fetch_ids = if skip_cached {
        let db = MailDb::open(db_path).map_err(|e| format!("db open failed: {e}"))?;
        db.filter_missing_remote_message_ids(&acc.id, &ids)
            .map_err(|e| format!("db missing id filter failed: {e}"))?
    } else {
        ids.clone()
    };

    // Capture sync_cursor BEFORE (atomically with) page 0 `Email/query` so changes arriving
    // during a long multi-page backfill are guaranteed to be caught by the next `Email/changes`.
    let mut initial_sync_cursor = queried_state.filter(|s| !s.is_empty());
    let mut seen_remote_thread_ids = Vec::new();
    if !fetch_ids.is_empty() {
        let (emails, email_state) = fetch_emails_by_ids(acc, token, &fetch_ids).await?;
        if acc.sync_cursor.is_empty() && initial_sync_cursor.is_none() && !email_state.is_empty() {
            initial_sync_cursor = Some(email_state);
        }
        for e in &emails {
            if let Some(tid) = e["threadId"].as_str()
                && !tid.is_empty()
                && !seen_remote_thread_ids.iter().any(|x| x == tid)
            {
                seen_remote_thread_ids.push(tid.to_string());
            }
        }
        let _ = persist_jmap_emails(db_path, acc, &folder_map, &emails, images_dir, false)?;
    } else if acc.sync_cursor.is_empty() && initial_sync_cursor.is_none() {
        // Fallback if server omitted `st` response: capture current Email state.
        let (_, email_state) = fetch_emails_by_ids(acc, token, &[]).await?;
        if !email_state.is_empty() {
            initial_sync_cursor = Some(email_state);
        }
    }

    // RFC 8620 §5.5: servers may clamp `limit` below the requested batch size; NEVER assume
    // `batch_len < JMAP_QUERY_BATCH_SIZE` means end-of-mailbox! Done ONLY when ids is empty
    // or server-reported `actual_position + batch_len >= total`.
    let done = ids.is_empty() || (total > 0 && (next_offset as u64) >= total);
    let next_backfill_cursor = if done {
        String::new()
    } else if let Some(lid) = last_id {
        format!("anchor:{lid}|{next_offset}")
    } else {
        format!("pos:{next_offset}")
    };

    Ok(JmapBackfillOutcome {
        initial_sync_cursor,
        next_backfill_cursor,
        done,
        remote_total: total,
        seen_remote_thread_ids,
    })
}

fn parse_jmap_backfill_cursor(raw: &str) -> (Option<String>, usize) {
    if raw.is_empty() {
        return (None, 0);
    }
    if let Some(rest) = raw.strip_prefix("anchor:")
        && let Some((aid, off)) = rest.rsplit_once('|')
    {
        return (
            (!aid.is_empty()).then(|| aid.to_string()),
            off.parse::<usize>().unwrap_or(0),
        );
    }
    if let Some(off) = raw.strip_prefix("pos:") {
        return (None, off.parse::<usize>().unwrap_or(0));
    }
    (None, raw.parse::<usize>().unwrap_or(0))
}

async fn query_jmap_email_ids(
    acc: &StoredAccountRow,
    token: &str,
    anchor: Option<&str>,
    position: usize,
    capture_state: bool,
) -> Result<(Vec<String>, usize, u64, Option<String>, bool), String> {
    let build_calls = |query_obj: Value| {
        if capture_state {
            json!([
                ["Email/get", {
                    "accountId": acc.remote_account_id,
                    "ids": [],
                    "properties": ["id"]
                }, "st"],
                ["Email/query", query_obj, "q"]
            ])
        } else {
            json!([["Email/query", query_obj, "q"]])
        }
    };
    let extract_state = |resp: &Value| -> Option<String> {
        if !capture_state {
            return None;
        }
        find_method_response(resp, "st")
            .ok()
            .and_then(|(_, d)| d["state"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let mut anchor_fell_back = false;
    let mut query_pos = position;
    if let Some(anchor_id) = anchor {
        let calls = build_calls(json!({
            "accountId": acc.remote_account_id,
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "anchor": anchor_id,
            "anchorOffset": 1,
            "limit": JMAP_QUERY_BATCH_SIZE,
            "calculateTotal": true
        }));
        let resp = jmap_post_idempotent(&acc.api_url, token, calls).await?;
        match find_method_response(&resp, "q") {
            Ok((_, q_data)) => {
                let ids = q_data["ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let actual_pos = q_data["position"]
                    .as_u64()
                    .map(|p| p as usize)
                    .unwrap_or(position);
                let total = q_data["total"].as_u64().unwrap_or(0);
                return Ok((ids, actual_pos, total, extract_state(&resp), false));
            }
            Err(e) if e.contains("anchorNotFound") => {
                // Anchor message was deleted remotely during backfill: step back conservatively
                // by one full page so shifted messages right after the deleted anchor are NEVER skipped.
                anchor_fell_back = true;
                query_pos = position.saturating_sub(JMAP_QUERY_BATCH_SIZE);
            }
            Err(e) => return Err(e),
        }
    }

    let calls = build_calls(json!({
        "accountId": acc.remote_account_id,
        "sort": [{ "property": "receivedAt", "isAscending": false }],
        "position": query_pos,
        "limit": JMAP_QUERY_BATCH_SIZE,
        "calculateTotal": true
    }));
    let resp = jmap_post_idempotent(&acc.api_url, token, calls).await?;
    let (_, q_data) = find_method_response(&resp, "q")?;
    let ids = q_data["ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let actual_pos = q_data["position"]
        .as_u64()
        .map(|p| p as usize)
        .unwrap_or(query_pos);
    let total = q_data["total"].as_u64().unwrap_or(0);
    Ok((ids, actual_pos, total, extract_state(&resp), anchor_fell_back))
}

async fn fetch_emails_by_ids(
    acc: &StoredAccountRow,
    token: &str,
    ids: &[String],
) -> Result<(Vec<Value>, String), String> {
    if ids.is_empty() {
        let calls = json!([
            ["Email/get", {
                "accountId": acc.remote_account_id,
                "ids": [],
                "properties": ["id"]
            }, "g"]
        ]);
        let resp = jmap_post_idempotent(&acc.api_url, token, calls).await?;
        let (_, g_data) = find_method_response(&resp, "g")?;
        let state = g_data["state"].as_str().unwrap_or("").to_string();
        return Ok((Vec::new(), state));
    }

    let mut all = Vec::with_capacity(ids.len());
    let mut latest_state = String::new();
    for chunk in ids.chunks(JMAP_GET_CHUNK_SIZE) {
        let calls = json!([
            ["Email/get", {
                "accountId": acc.remote_account_id,
                "ids": chunk,
                "properties": EMAIL_GET_PROPS,
                "fetchTextBodyValues": true,
                "fetchHTMLBodyValues": true,
                "maxBodyValueBytes": 4_194_304
            }, "g"]
        ]);
        let resp = jmap_post_idempotent(&acc.api_url, token, calls).await?;
        let (_, g_data) = find_method_response(&resp, "g")?;
        if let Some(st) = g_data["state"].as_str()
            && !st.is_empty()
        {
            latest_state = st.to_string();
        }
        if let Some(list) = g_data["list"].as_array() {
            all.extend(list.iter().cloned());
        }
    }
    Ok((all, latest_state))
}

/// Persists a batch of fetched JMAP emails into SQLite (metadata + bodies + parsed `RichDoc`s,
/// ZERO attachment blob downloads!). Returns newest-first Inbox image URLs when requested.
fn persist_jmap_emails(
    db_path: &Path,
    acc: &StoredAccountRow,
    folder_map: &JmapFolderMap,
    emails: &[Value],
    images_dir: &Path,
    collect_inbox_images: bool,
) -> Result<Vec<String>, String> {
    if emails.is_empty() {
        return Ok(Vec::new());
    }
    let mut image_cache = MailDb::open(db_path)
        .and_then(|db| db.ready_images_map())
        .unwrap_or_default();
    let mut discovered_images: Vec<String> = Vec::new();

    // Group fetched emails by remote threadId and process threads newest-first so image prefetch
    // always prioritizes the user's most recent Inbox messages.
    let mut by_thread: HashMap<String, Vec<&Value>> = HashMap::new();
    for email in emails {
        let tid = email["threadId"]
            .as_str()
            .or_else(|| email["id"].as_str())
            .unwrap_or("unknown")
            .to_string();
        by_thread.entry(tid).or_default().push(email);
    }

    let mut ordered_threads: Vec<(i64, String, Vec<&Value>)> = by_thread
        .into_iter()
        .map(|(remote_tid, mut thread_emails)| {
            thread_emails.sort_by_key(|e| parse_iso_ms(e["receivedAt"].as_str()));
            let last_ms = thread_emails
                .last()
                .map(|e| parse_iso_ms(e["receivedAt"].as_str()))
                .unwrap_or(0);
            (last_ms, remote_tid, thread_emails)
        })
        .collect();
    ordered_threads.sort_by_key(|a| std::cmp::Reverse(a.0));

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
    struct PreparedJmapMessage {
        msg_rec: MailMessageRecord,
        msg_subject: String,
        msg_folder: MailFolder,
        body_html_raw: Option<String>,
        att_rows: Vec<AttachmentRow>,
        draft_rec: Option<MailDraftRecord>,
    }

    let db = MailDb::open(db_path).map_err(|e| format!("db open failed: {e}"))?;

    for (_all_last_ms, remote_tid, thread_emails) in ordered_threads {
        let local_tid = format!("{}:t:{remote_tid}", acc.id);
        let non_drafts: Vec<&Value> = thread_emails
            .iter()
            .copied()
            .filter(|e| {
                !e["keywords"]
                    .as_object()
                    .is_some_and(|m| m.contains_key("$draft"))
            })
            .collect();
        let has_non_draft = !non_drafts.is_empty();
        let effective: &[&Value] = if has_non_draft {
            &non_drafts
        } else {
            &thread_emails
        };
        let latest = effective.last().copied().unwrap();
        let subject = effective
            .iter()
            .filter_map(|e| e["subject"].as_str().map(str::trim))
            .find(|s| !s.is_empty())
            .unwrap_or("(no subject)")
            .to_string();
        let snippet = crate::db::clean_snippet(latest["preview"].as_str().unwrap_or(""));
        let (from_name, from_email) = parse_jmap_first_addr(&latest["from"]);
        let last_ms = parse_iso_ms(latest["receivedAt"].as_str());

        let mut unread = false;
        let mut starred = false;
        let mut has_attachments = false;
        let has_draft = thread_emails.iter().any(|e| {
            e["keywords"]
                .as_object()
                .is_some_and(|m| m.contains_key("$draft"))
        });
        let mut folder = MailFolder::Archive;

        for e in effective {
            let kw = e["keywords"].as_object();
            if has_non_draft && kw.is_none_or(|m| !m.contains_key("$seen")) {
                unread = true;
            }
            if kw.is_some_and(|m| m.contains_key("$flagged")) {
                starred = true;
            }
            if let Some(mbs) = e["mailboxIds"].as_object() {
                let f = folder_map.folder_from_mailboxes(mbs);
                if f == MailFolder::Inbox || folder == MailFolder::Archive {
                    folder = f;
                }
            }
            if e["attachments"]
                .as_array()
                .is_some_and(|a| a.iter().any(|p| p["disposition"].as_str() != Some("inline")))
            {
                has_attachments = true;
            }
        }

        let thread_rec = MailThreadRecord {
            id: local_tid.clone(),
            account_id: acc.id.clone(),
            account_label: acc.display_name.clone(),
            remote_thread_id: remote_tid.clone(),
            folder,
            subject: subject.clone(),
            snippet,
            from_name,
            from_email,
            last_message_at: last_ms,
            time_label: String::new(),
            unread,
            starred,
            has_attachments,
            has_draft,
            message_count: thread_emails.len() as u32,
            messages_loaded: false,
            messages: Vec::new(),
        };

        let mut prepared_msgs: Vec<PreparedJmapMessage> = Vec::with_capacity(thread_emails.len());

        for e in thread_emails {
            let remote_mid = e["id"].as_str().unwrap_or("").to_string();
            if remote_mid.is_empty() {
                continue;
            }
            let local_mid = format!("{}:m:{remote_mid}", acc.id);
            let kw = e["keywords"].as_object();
            let is_unread = kw.is_none_or(|m| !m.contains_key("$seen"));
            let is_starred = kw.is_some_and(|m| m.contains_key("$flagged"));
            let is_draft = kw.is_some_and(|m| m.contains_key("$draft"));

            let (m_from_name, m_from_email) = parse_jmap_first_addr(&e["from"]);
            let reply_to = e["replyTo"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v["email"].as_str())
                .map(str::to_string);
            let to = parse_jmap_addrs(&e["to"]);
            let cc = parse_jmap_addrs(&e["cc"]);
            let date_ms = parse_iso_ms(e["receivedAt"].as_str());

            let rfc_message_id = e["messageId"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(|s| format!("<{}>", s.trim_matches(&['<', '>'][..])));
            let in_reply_to = e["inReplyTo"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(|s| format!("<{}>", s.trim_matches(&['<', '>'][..])));
            let references = e["references"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| format!("<{}>", s.trim_matches(&['<', '>'][..])))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty());

            let (body_plain, body_html_raw) = extract_jmap_bodies(e);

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
            let html_lower = body_html_raw.as_deref().unwrap_or("").to_ascii_lowercase();
            if let Some(atts) = e["attachments"].as_array() {
                for (idx, att) in atts.iter().enumerate() {
                    let blob_id = att["blobId"].as_str().unwrap_or("");
                    let raw_cid = att["cid"]
                        .as_str()
                        .map(|c| c.trim().trim_matches(&['<', '>'][..]).to_string())
                        .filter(|s| !s.is_empty());
                    let cid_referenced = raw_cid.as_deref().is_some_and(|c| {
                        html_lower.contains(&format!("cid:{}", c.to_ascii_lowercase()))
                    });
                    let disp = att["disposition"].as_str().unwrap_or("");
                    let is_inline = (disp.eq_ignore_ascii_case("inline")
                        && !disp.eq_ignore_ascii_case("attachment"))
                        || cid_referenced;
                    let mime_type = att["type"]
                        .as_str()
                        .unwrap_or("application/octet-stream")
                        .to_string();
                    let filename = att["name"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("attachment-{}", idx + 1));
                    let size_bytes = att["size"].as_u64().unwrap_or(0);
                    let stable_part = att["partId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(blob_id);
                    let att_local_id = format!("{local_mid}:att:{stable_part}:{idx}");

                    let existing_lp = raw_cid
                        .as_deref()
                        .and_then(|c| cid_paths.get(&normalize_cid(c)).cloned());

                    if !is_inline {
                        non_inline_chips.push(superapp_core::AttachmentChip {
                            id: att_local_id.clone(),
                            filename: filename.clone(),
                            mime_type: mime_type.clone(),
                            size_bytes,
                            downloaded: false,
                            local_path: None,
                            removable: true,
                        });
                    }

                    att_rows.push((
                        att_local_id,
                        blob_id.to_string(),
                        raw_cid,
                        filename,
                        mime_type,
                        size_bytes,
                        is_inline,
                        existing_lp,
                    ));
                }
            }

            let mut resolver = ImageResolver {
                cid_paths: std::mem::take(&mut cid_paths),
                remote_cache: image_cache.clone(),
            };
            let prefetch_for_this =
                collect_inbox_images && folder == MailFolder::Inbox && discovered_images.len() < 24;
            let (reader_doc, original_doc) = if let Some(ref html) = body_html_raw {
                let mut o = parse_email_html(html, DocMode::Original, &resolver);
                // Decode any embedded inline `data:image/...;base64,...` rasters locally.
                if !o.inline_data_uris.is_empty() {
                    let mut re_cached = false;
                    for (h, uri) in &o.inline_data_uris {
                        if !image_cache.contains_key(h)
                            && let crate::images::ImageFetchOutcome::Ready {
                                local_path,
                                width,
                                height,
                                size_bytes,
                                ..
                            } = crate::images::cache_data_raster_uri(h, uri, images_dir)
                        {
                            let lp = local_path.to_string_lossy().into_owned();
                            let _ = db.upsert_image_cache(
                                h,
                                "data:image",
                                Some(&lp),
                                width,
                                height,
                                size_bytes,
                                "ready",
                            );
                            image_cache.insert(h.clone(), (lp, width, height));
                            re_cached = true;
                        }
                    }
                    if re_cached {
                        resolver.remote_cache = image_cache.clone();
                        o = parse_email_html(html, DocMode::Original, &resolver);
                    }
                }
                if prefetch_for_this {
                    for u in o.remote_image_urls {
                        if discovered_images.len() < 24 && !discovered_images.contains(&u) {
                            discovered_images.push(u);
                        }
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
                rfc_message_id,
                in_reply_to: in_reply_to.clone(),
                references: references.clone(),
                from_name: m_from_name.clone(),
                from_email: m_from_email.clone(),
                reply_to,
                to: to.clone(),
                cc: cc.clone(),
                date_ms,
                date_label: String::new(),
                unread: is_unread,
                starred: is_starred,
                is_draft,
                body_plain: body_plain.clone(),
                has_html: body_html_raw.is_some(),
                reader_doc,
                original_doc,
                attachments: Vec::new(),
                inline_parts: inline_parts.clone(),
                list_unsubscribe: e["header:List-Unsubscribe"]
                    .as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                list_unsubscribe_post: e["header:List-Unsubscribe-Post"]
                    .as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            };

            let msg_subject = e["subject"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(subject.as_str())
                .to_string();

            let draft_rec = if is_draft {
                let (editable_body, quoted) = split_draft_quote(
                    body_html_raw.as_deref(),
                    &body_plain,
                    &inline_parts,
                    &resolver,
                );
                let att_pending = non_inline_chips
                    .iter()
                    .any(|a| !a.downloaded || a.local_path.is_none());
                Some(MailDraftRecord {
                    id: format!("srv-{}-{remote_mid}", acc.id),
                    account_id: acc.id.clone(),
                    alias_id: String::new(),
                    from_address: m_from_email,
                    from_name: m_from_name,
                    remote_draft_id: Some(remote_mid),
                    remote_thread_id: Some(remote_tid.clone()),
                    thread_id: Some(local_tid.clone()),
                    in_reply_to,
                    references,
                    to: to.join(", "),
                    cc: cc.join(", "),
                    subject: msg_subject.clone(),
                    body_plain: editable_body,
                    include_quoted: quoted.kind != superapp_core::mail_model::QuotedKind::None,
                    quoted,
                    attachments: non_inline_chips,
                    forwarding_attachments_pending: att_pending,
                    lifecycle: DraftLifecycle::SavedServer,
                    send_after_ms: None,
                    last_error: None,
                })
            } else {
                None
            };

            let msg_folder = e["mailboxIds"]
                .as_object()
                .map(|mbs| folder_map.folder_from_mailboxes(mbs))
                .unwrap_or(folder);

            prepared_msgs.push(PreparedJmapMessage {
                msg_rec,
                msg_subject,
                msg_folder,
                body_html_raw,
                att_rows,
                draft_rec,
            });
        }

        db.with_transaction(|tx| {
            tx.upsert_thread(&thread_rec)?;
            for pm in &prepared_msgs {
                tx.upsert_message(
                    &pm.msg_rec,
                    &pm.msg_subject,
                    pm.body_html_raw.as_deref(),
                    Some(pm.msg_folder),
                )?;
                for (aid, blob_id, cid, fname, mime, sz, is_inl, lp) in &pm.att_rows {
                    tx.upsert_attachment(
                        aid,
                        &pm.msg_rec.id,
                        blob_id,
                        cid.as_deref(),
                        fname,
                        mime,
                        *sz,
                        *is_inl,
                        lp.as_deref(),
                    )?;
                }
                if let Some(ref d) = pm.draft_rec {
                    tx.reconcile_server_draft(d)?;
                }
            }
            tx.recompute_thread_metadata(&local_tid)?;
            Ok(())
        })
        .map_err(|e| format!("db sync thread commit failed: {e}"))?;
    }

    Ok(discovered_images)
}

/// Moves remote message IDs to one of the 5 unified folders via `Email/set`.
pub async fn move_messages(
    acc: &StoredAccountRow,
    token: &str,
    remote_message_ids: &[String],
    folder: MailFolder,
) -> Result<(), String> {
    if remote_message_ids.is_empty() {
        return Ok(());
    }
    let folder_map: JmapFolderMap =
        serde_json::from_str(&acc.folder_map_json).unwrap_or_default();
    let target_mb = folder_map
        .id_for(folder)
        .ok_or_else(|| format!("Fastmail mailbox role '{}' not found", folder.as_str()))?;

    let mut update = serde_json::Map::new();
    let remove_roles: &[MailFolder] = match folder {
        MailFolder::Archive => &[MailFolder::Inbox, MailFolder::Spam, MailFolder::Trash],
        MailFolder::Inbox => &[MailFolder::Archive, MailFolder::Spam, MailFolder::Trash],
        MailFolder::Spam => &[MailFolder::Inbox, MailFolder::Archive, MailFolder::Trash],
        MailFolder::Trash => &[MailFolder::Inbox, MailFolder::Archive, MailFolder::Spam],
        MailFolder::Sent | MailFolder::Drafts => &[],
    };
    for mid in remote_message_ids {
        // Use RFC 8621 patch keys (`mailboxIds/{id}`) instead of replacing `mailboxIds` wholesale
        // so `Sent` copies and custom folders in the thread are preserved when archiving/moving.
        let mut patch = serde_json::Map::new();
        for role in remove_roles {
            if let Some(mb_id) = folder_map.id_for(*role)
                && mb_id != target_mb
            {
                patch.insert(format!("mailboxIds/{mb_id}"), Value::Null);
            }
        }
        patch.insert(format!("mailboxIds/{target_mb}"), json!(true));
        update.insert(mid.clone(), Value::Object(patch));
    }
    let calls = json!([
        ["Email/set", { "accountId": acc.remote_account_id, "update": update }, "mv"]
    ]);
    let resp = jmap_post_mutation(&acc.api_url, token, calls).await?;
    let (_, data) = find_method_response(&resp, "mv")?;
    if let Some(nu) = data["notUpdated"].as_object()
        && !nu.is_empty()
    {
        return Err(format!("JMAP move rejected: {}", data["notUpdated"]));
    }
    Ok(())
}

/// Updates `$seen` and/or `$flagged` keywords via `Email/set`.
pub async fn set_flags(
    acc: &StoredAccountRow,
    token: &str,
    remote_message_ids: &[String],
    unread: Option<bool>,
    starred: Option<bool>,
) -> Result<(), String> {
    if remote_message_ids.is_empty() {
        return Ok(());
    }
    let mut update = serde_json::Map::new();
    for mid in remote_message_ids {
        let mut patch = serde_json::Map::new();
        if let Some(u) = unread {
            patch.insert("keywords/$seen".into(), if u { Value::Null } else { json!(true) });
        }
        if let Some(s) = starred {
            patch.insert(
                "keywords/$flagged".into(),
                if s { json!(true) } else { Value::Null },
            );
        }
        update.insert(mid.clone(), Value::Object(patch));
    }
    let calls = json!([
        ["Email/set", { "accountId": acc.remote_account_id, "update": update }, "fl"]
    ]);
    let resp = jmap_post_mutation(&acc.api_url, token, calls).await?;
    let (_, data) = find_method_response(&resp, "fl")?;
    if let Some(nu) = data["notUpdated"].as_object()
        && !nu.is_empty()
    {
        return Err(format!("JMAP flags rejected: {}", data["notUpdated"]));
    }
    Ok(())
}

/// Permanently destroys remote messages via `Email/set` `destroy`.
pub async fn destroy_messages(
    acc: &StoredAccountRow,
    token: &str,
    remote_message_ids: &[String],
) -> Result<(), String> {
    if remote_message_ids.is_empty() {
        return Ok(());
    }
    let calls = json!([
        ["Email/set", { "accountId": acc.remote_account_id, "destroy": remote_message_ids }, "rm"]
    ]);
    let resp = jmap_post_mutation(&acc.api_url, token, calls).await?;
    let (_, data) = find_method_response(&resp, "rm")?;
    if let Some(nd) = data["notDestroyed"].as_object()
        && !nd.is_empty()
    {
        return Err(format!("JMAP destroy rejected: {}", data["notDestroyed"]));
    }
    Ok(())
}

/// Downloads a JMAP blob (attachment or inline `cid:` image).
pub async fn download_jmap_blob(
    acc: &StoredAccountRow,
    token: &str,
    blob_id: &str,
    name: &str,
    mime_type: &str,
) -> Result<Vec<u8>, String> {
    if acc.download_url.is_empty() {
        return Err("missing JMAP downloadUrl".into());
    }
    let url = acc
        .download_url
        .replace("{accountId}", &acc.remote_account_id)
        .replace("{blobId}", blob_id)
        .replace(
            "{name}",
            &percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC)
                .to_string(),
        )
        .replace(
            "{type}",
            &percent_encoding::utf8_percent_encode(mime_type, percent_encoding::NON_ALPHANUMERIC)
                .to_string(),
        );
    let mut last_err = String::new();
    for attempt in 0..=JMAP_RETRY_BACKOFFS_MS.len() {
        let next_delay = JMAP_RETRY_BACKOFFS_MS.get(attempt).copied();
        let client = http_client()?;
        match client.get(&url).bearer_auth(token).send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    let code = resp.status().as_u16();
                    last_err = format!("JMAP blob HTTP {code}");
                    if is_retryable_status(code)
                        && let Some(delay_ms) = next_delay
                    {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(last_err);
                }
                match resp.bytes().await {
                    Ok(b) => return Ok(b.to_vec()),
                    Err(e) => {
                        last_err = format!("JMAP blob read failed: {}", format_reqwest_error(&e));
                        if is_retryable_reqwest_err(&e, JmapRetryPolicy::Idempotent)
                            && let Some(delay_ms) = next_delay
                        {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(last_err);
                    }
                }
            }
            Err(e) => {
                last_err = format!("JMAP blob download failed: {}", format_reqwest_error(&e));
                if is_retryable_reqwest_err(&e, JmapRetryPolicy::Idempotent)
                    && let Some(delay_ms) = next_delay
                {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

async fn upload_jmap_blob(
    acc: &StoredAccountRow,
    token: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<String, String> {
    if acc.upload_url.is_empty() {
        return Err("missing JMAP uploadUrl".into());
    }
    let url = acc
        .upload_url
        .replace("{accountId}", &acc.remote_account_id);
    let client = http_client()?;
    let resp = client
        .post(&url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, mime_type)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|e| format!("JMAP upload failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("JMAP upload HTTP {}", resp.status().as_u16()));
    }
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("JMAP upload json error: {e}"))?;
    data["blobId"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "JMAP upload missing blobId".into())
}

async fn build_jmap_email_object(
    acc: &StoredAccountRow,
    token: &str,
    draft: &MailDraftRecord,
    drafts_mailbox_id: &str,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
) -> Result<Value, String> {
    let (plain_body, html_body) = compose_body_parts(draft);
    let mut body_values = serde_json::Map::new();
    body_values.insert("text".into(), json!({ "value": plain_body }));
    let text_body = json!([{ "partId": "text", "type": "text/plain" }]);
    let html_body_parts = if let Some(html) = html_body {
        body_values.insert("html".into(), json!({ "value": html }));
        Some(json!([{ "partId": "html", "type": "text/html" }]))
    } else {
        None
    };

    let mut attachments_arr = Vec::new();
    for part in inline_parts {
        let blob_id = upload_jmap_blob(acc, token, &part.mime_type, &part.bytes).await?;
        let mut obj = json!({
            "blobId": blob_id,
            "type": part.mime_type,
            "name": part.filename,
            "disposition": "inline",
        });
        if let Some(cid) = &part.content_id {
            let trimmed = cid.trim().trim_matches(&['<', '>'][..]);
            obj["cid"] = json!(trimmed);
        }
        attachments_arr.push(obj);
    }
    for file in file_attachments {
        let blob_id = upload_jmap_blob(acc, token, &file.mime_type, &file.bytes).await?;
        attachments_arr.push(json!({
            "blobId": blob_id,
            "type": file.mime_type,
            "name": file.filename,
            "disposition": "attachment",
        }));
    }

    let mut email_obj = json!({
        "mailboxIds": { drafts_mailbox_id: true },
        "keywords": { "$draft": true, "$seen": true },
        "from": [{ "name": draft.from_name, "email": draft.from_address }],
        "to": split_address_list(&draft.to).into_iter().map(addr_to_jmap).collect::<Vec<_>>(),
        "subject": draft.subject,
        "textBody": text_body,
        "bodyValues": Value::Object(body_values),
    });
    if !draft.cc.trim().is_empty() {
        email_obj["cc"] = json!(
            split_address_list(&draft.cc)
                .into_iter()
                .map(addr_to_jmap)
                .collect::<Vec<_>>()
        );
    }
    if let Some(hb) = html_body_parts {
        email_obj["htmlBody"] = hb;
    }
    if !attachments_arr.is_empty() {
        email_obj["attachments"] = Value::Array(attachments_arr);
    }
    if let Some(irt) = draft.in_reply_to.as_deref().filter(|s| !s.trim().is_empty()) {
        email_obj["inReplyTo"] = json!([irt.trim_matches(&['<', '>'][..])]);
    }
    if let Some(refs) = draft.references.as_deref().filter(|s| !s.trim().is_empty()) {
        let list: Vec<String> = refs
            .split_whitespace()
            .map(|s| s.trim_matches(&['<', '>'][..]).to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !list.is_empty() {
            email_obj["references"] = json!(list);
        }
    }
    Ok(email_obj)
}

/// Atomically creates/replaces a server `$draft` in Fastmail and returns the new `remote_draft_id`.
pub async fn save_draft(
    acc: &StoredAccountRow,
    token: &str,
    draft: &MailDraftRecord,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
) -> Result<String, String> {
    let folder_map: JmapFolderMap =
        serde_json::from_str(&acc.folder_map_json).unwrap_or_default();
    let drafts_mb = folder_map
        .id_for(MailFolder::Drafts)
        .ok_or("Fastmail Drafts mailbox missing")?;

    let email_obj =
        build_jmap_email_object(acc, token, draft, drafts_mb, inline_parts, file_attachments)
            .await?;
    // Safe 2-step draft replacement: create new draft FIRST; destroy old draft ONLY after
    // creation succeeds so quota/validation errors NEVER wipe the user's previous draft.
    let set_args = json!({
        "accountId": acc.remote_account_id,
        "create": { "d1": email_obj },
    });
    let resp = jmap_post_mutation(&acc.api_url, token, json!([["Email/set", set_args, "sd"]])).await?;
    let (_, data) = find_method_response(&resp, "sd")?;
    let new_id = data["created"]["d1"]["id"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("JMAP draft save failed: {}", data["notCreated"]))?;
    if let Some(old_id) = draft
        .remote_draft_id
        .as_deref()
        .filter(|s| !s.trim().is_empty() && *s != new_id)
    {
        let _ = destroy_messages(acc, token, &[old_id.to_string()]).await;
    }
    Ok(new_id)
}

/// Creates final email, submits it via `EmailSubmission/set`, and destroys any prior server draft
/// ONLY after submission succeeds.
pub async fn send_draft(
    acc: &StoredAccountRow,
    token: &str,
    draft: &MailDraftRecord,
    identity_remote_id: &str,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
) -> Result<(), String> {
    let folder_map: JmapFolderMap =
        serde_json::from_str(&acc.folder_map_json).unwrap_or_default();
    let drafts_mb = folder_map
        .id_for(MailFolder::Drafts)
        .ok_or("Fastmail Drafts mailbox missing")?;
    let sent_mb = folder_map
        .id_for(MailFolder::Sent)
        .ok_or("Fastmail Sent mailbox missing")?;

    let email_obj =
        build_jmap_email_object(acc, token, draft, drafts_mb, inline_parts, file_attachments)
            .await?;
    let email_set_args = json!({
        "accountId": acc.remote_account_id,
        "create": { "msg1": email_obj },
    });

    let calls = json!([
        ["Email/set", email_set_args, "e1"],
        ["EmailSubmission/set", {
            "accountId": acc.remote_account_id,
            "create": {
                "sub1": {
                    "identityId": identity_remote_id,
                    "emailId": "#msg1"
                }
            },
            "onSuccessUpdateEmail": {
                "#sub1": {
                    "mailboxIds": { sent_mb: true },
                    "keywords/$draft": null,
                    "keywords/$seen": true
                }
            }
        }, "s1"]
    ]);

    let resp = jmap_post_mutation(&acc.api_url, token, calls).await?;
    let (_, e_data) = find_method_response(&resp, "e1")?;
    if e_data["created"].get("msg1").is_none() {
        return Err(format!("Fastmail email create failed: {}", e_data["notCreated"]));
    }
    let (_, s_data) = find_method_response(&resp, "s1")?;
    if s_data["created"].get("sub1").is_none() {
        return Err(format!("Fastmail send failed: {}", s_data["notCreated"]));
    }
    if let Some(old_id) = draft
        .remote_draft_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let _ = destroy_messages(acc, token, &[old_id.to_string()]).await;
    }
    Ok(())
}

fn addr_to_jmap(raw: String) -> Value {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.rfind('<')
        && let Some(end) = trimmed[start + 1..].find('>')
    {
        let name = trimmed[..start].trim().trim_matches('"');
        let email = trimmed[start + 1..start + 1 + end].trim();
        return json!({ "name": name, "email": email });
    }
    json!({ "email": trimmed })
}

fn parse_jmap_first_addr(val: &Value) -> (String, String) {
    let Some(first) = val.as_array().and_then(|a| a.first()) else {
        return ("Unknown".into(), String::new());
    };
    let email = first["email"].as_str().unwrap_or("").trim().to_string();
    let name = first["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| email.clone());
    (name, email)
}

fn parse_jmap_addrs(val: &Value) -> Vec<String> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            let email = v["email"].as_str()?.trim();
            let name = v["name"].as_str().map(str::trim).unwrap_or("");
            if name.is_empty() {
                Some(email.to_string())
            } else {
                Some(format!("{name} <{email}>"))
            }
        })
        .collect()
}

fn extract_jmap_bodies(email: &Value) -> (String, Option<String>) {
    let body_values = &email["bodyValues"];
    let mut plain = String::new();
    if let Some(parts) = email["textBody"].as_array() {
        for p in parts {
            let ptype = p["type"].as_str().unwrap_or("text/plain");
            if !ptype.eq_ignore_ascii_case("text/plain") {
                continue;
            }
            if let Some(pid) = p["partId"].as_str()
                && let Some(val) = body_values[pid]["value"].as_str()
            {
                if !plain.is_empty() {
                    plain.push('\n');
                }
                plain.push_str(val);
            }
        }
    }
    let mut html = String::new();
    if let Some(parts) = email["htmlBody"].as_array() {
        for p in parts {
            // RFC 8621 §4.1.4: JMAP servers place `text/plain` parts into `htmlBody` when a message
            // has no HTML part! Only treat genuine `text/html` parts as HTML.
            let ptype = p["type"].as_str().unwrap_or("");
            if !ptype.is_empty() && !ptype.eq_ignore_ascii_case("text/html") {
                continue;
            }
            if let Some(pid) = p["partId"].as_str()
                && let Some(val) = body_values[pid]["value"].as_str()
            {
                html.push_str(val);
            }
        }
    }
    let html_opt = (!html.trim().is_empty()).then_some(html);
    if plain.trim().is_empty()
        && let Some(ref h) = html_opt
    {
        plain = crate::html::html_to_plain_text(h);
    }
    (plain, html_opt)
}

fn parse_iso_ms(s: Option<&str>) -> i64 {
    s.and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_jmap_bodies_ignores_text_plain_fallback_inside_html_body() {
        // RFC 8621 §4.1.4: Fastmail returns `text/plain` parts inside `htmlBody` when a message
        // has no HTML part (e.g. plain-text Apple Mail replies like "Rechnung Tennistraining").
        let plain_email = json!({
            "textBody": [{ "partId": "p1", "type": "text/plain" }],
            "htmlBody": [{ "partId": "p1", "type": "text/plain" }],
            "bodyValues": { "p1": { "value": "Sehr geehrter Herr Rudenko,\nIm Anhang finden Sie die Rechnung." } }
        });
        let (plain, html) = extract_jmap_bodies(&plain_email);
        assert!(plain.contains("Rechnung"));
        assert_eq!(html, None, "plain-text part in htmlBody must NOT be treated as HTML");

        let html_email = json!({
            "textBody": [{ "partId": "p1", "type": "text/plain" }],
            "htmlBody": [{ "partId": "p2", "type": "text/html" }],
            "bodyValues": {
                "p1": { "value": "Hello" },
                "p2": { "value": "<p>Hello <b>world</b></p>" }
            }
        });
        let (plain2, html2) = extract_jmap_bodies(&html_email);
        assert_eq!(plain2, "Hello");
        assert_eq!(html2.as_deref(), Some("<p>Hello <b>world</b></p>"));
    }

    #[test]
    fn jmap_post_idempotent_retries_transient_disconnect_and_503_while_mutations_do_not() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 1. Idempotent read retries abrupt TCP drop + HTTP 503 and succeeds on attempt 3.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let attempts = Arc::new(AtomicUsize::new(0));
            let attempts_srv = Arc::clone(&attempts);
            let srv = tokio::spawn(async move {
                for _ in 0..3 {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let n = attempts_srv.fetch_add(1, Ordering::SeqCst);
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    if n == 0 {
                        // Drop immediately without HTTP response (simulates mobile socket reset).
                        drop(sock);
                    } else if n == 1 {
                        let resp =
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let body = r#"{"methodResponses":[["Email/changes",{"newState":"J9"}, "c"]]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                }
            });

            let url = format!("http://127.0.0.1:{port}/jmap/api/");
            let v = jmap_post_with_policy(
                &url,
                "tok",
                json!([["Email/changes", {}, "c"]]),
                JmapRetryPolicy::Idempotent,
                &[10, 10],
            )
            .await
            .expect("idempotent JMAP call must recover after transient drop + 503");
            srv.await.unwrap();
            assert_eq!(attempts.load(Ordering::SeqCst), 3);
            assert_eq!(v["methodResponses"][0][1]["newState"], "J9");

            // 2. Mutation (`ConnectOnly`) MUST NOT retry a post-connect drop (prevents double-send),
            //    and its error message must preserve the inner transport root cause.
            let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port2 = listener2.local_addr().unwrap().port();
            let mut_attempts = Arc::new(AtomicUsize::new(0));
            let mut_attempts_srv = Arc::clone(&mut_attempts);
            let srv2 = tokio::spawn(async move {
                let (mut sock, _) = listener2.accept().await.unwrap();
                mut_attempts_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                drop(sock);
            });

            let url2 = format!("http://127.0.0.1:{port2}/jmap/api/");
            let err = jmap_post_with_policy(
                &url2,
                "tok",
                json!([["EmailSubmission/set", {}, "s1"]]),
                JmapRetryPolicy::ConnectOnly,
                &[10, 10],
            )
            .await
            .expect_err("post-connect drop must fail mutation without retry");
            srv2.await.unwrap();
            assert_eq!(
                mut_attempts.load(Ordering::SeqCst),
                1,
                "ConnectOnly policy must NOT retry after request bytes were sent"
            );
            assert!(
                err.contains("JMAP request failed:") && err.matches(": ").count() >= 2,
                "error must preserve inner reqwest source chain, got: {err}"
            );
        });
    }
}
