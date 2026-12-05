//! End-to-end Mock Anthropic Messages API SSE integration tests for `superapp-agents`.
//!
//! Tests:
//! 1. Native `claude-opus-5-5` + `tool_search_tool_regex` + `defer_loading: true` + `output_config.effort`
//!    (strictly zero deprecated `temperature`/`budget_tokens`), frozen `<panel>` context pill SQL execution,
//!    thinking signature replay, `sql.query`, and `mail.send_draft` Allow/Refuse approval gate!
//! 2. Automatic 4-tool fallback (`actions__describe` + `actions__call`) + `CoreShell` action round-trip.
//! 3. Native PDF `document` & PNG `image` attachment reading via `mail.read_attachment` (zero base64 in SQLite).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use superapp_agents::{
    AgentDb, AgentEngine, AgentEngineConfig, AgentEvent, MemoryAgentCredentialStore,
};
use superapp_core::{
    AgentCallStatus, AgentRunStatus, AgentSendPill, DEFAULT_AGENT_MODEL, Effect, PanelKey,
    SqlQuery,
};
use superapp_mail::MailDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone)]
struct RecordedReq {
    path: String,
    beta_header: Option<String>,
    body: Value,
}

struct MockAnthropicServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedReq>>>,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

enum MockReply {
    Sse(Vec<(&'static str, Value)>),
    /// Sends arbitrary raw byte chunks with tiny flushes between them (tests split multibyte UTF-8 & truncated EOF).
    RawChunks(Vec<Vec<u8>>),
    ErrorJson(u16, Value),
}

async fn spawn_mock_anthropic(replies: Vec<MockReply>) -> MockAnthropicServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();

    let reqs_c = Arc::clone(&requests);
    let queue_c = Arc::clone(&queue);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { break; };
                    let reqs = Arc::clone(&reqs_c);
                    let q = Arc::clone(&queue_c);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut header_end = None;
                        let mut content_len = 0usize;
                        loop {
                            let n = match sock.read(&mut tmp).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                            if header_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                header_end = Some(pos + 4);
                                let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdr_str.lines() {
                                    if let Some((k, v)) = line.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(he) = header_end
                                && buf.len() >= he + content_len
                            {
                                break;
                            }
                        }
                        let Some(he) = header_end else { return; };
                        let hdr_str = String::from_utf8_lossy(&buf[..he - 4]).into_owned();
                        let path = hdr_str
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("")
                            .to_string();
                        let beta_header = hdr_str.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("anthropic-beta")
                                .then(|| v.trim().to_string())
                        });
                        let body_bytes = &buf[he..(he + content_len).min(buf.len())];
                        let body: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
                        reqs.lock().unwrap().push(RecordedReq {
                            path,
                            beta_header,
                            body,
                        });

                        let reply = q.lock().unwrap().pop_front().unwrap_or_else(|| {
                            MockReply::ErrorJson(
                                500,
                                json!({"error": {"type": "test_error", "message": "unexpected extra request"}}),
                            )
                        });
                        match reply {
                            MockReply::ErrorJson(code, val) => {
                                let payload = val.to_string();
                                let resp = format!(
                                    "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                            }
                            MockReply::Sse(events) => {
                                let mut payload = String::new();
                                for (ev, data) in events {
                                    payload.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
                                }
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                            }
                            MockReply::RawChunks(chunks) => {
                                let total_len: usize = chunks.iter().map(Vec::len).sum();
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = sock.write_all(hdr.as_bytes()).await;
                                let _ = sock.flush().await;
                                for ch in chunks {
                                    let _ = sock.write_all(&ch).await;
                                    let _ = sock.flush().await;
                                    tokio::time::sleep(Duration::from_millis(2)).await;
                                }
                            }
                        }
                        let _ = sock.shutdown().await;
                    });
                }
            }
        }
    });

    MockAnthropicServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        requests,
        _shutdown: tx,
    }
}

#[tokio::test]
async fn opus_5_5_deferred_tool_search_frozen_pill_sql_query_and_approval_gate_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    // Seed unified superapp.db with real Mail tables & one email thread + draft.
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    {
        let mail_db = MailDb::open(&db_path).unwrap();
        mail_db
            .conn()
            .execute_batch(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('fm:u@test.com', 'fastmail', 'u@test.com', 'User');
                 INSERT INTO threads (id, account_id, remote_thread_id, folder, subject, from_name, from_email, last_message_at, unread)
                 VALUES ('fm:u@test.com:t:1', 'fm:u@test.com', 'T1', 'inbox', 'Invoice #42', 'Billing', 'billing@acme.com', 1700000000000, 1);
                 INSERT INTO messages (id, thread_id, account_id, remote_message_id, from_name, from_email, date_ms, subject, body_plain)
                 VALUES ('fm:u@test.com:m:1', 'fm:u@test.com:t:1', 'fm:u@test.com', 'M1', 'Billing', 'billing@acme.com', 1700000000000, 'Invoice #42', 'Total due is 420 EUR.');
                 INSERT INTO drafts (id, account_id, from_address, from_name, to_addrs, cc_addrs, subject, body_plain, attachments_json, lifecycle, updated_at)
                 VALUES ('draft-42', 'fm:u@test.com', 'u@test.com', 'User', 'billing@acme.com', 'finance@acme.com', 'Payment for Invoice #42', 'Paid 420 EUR today.', '[]', 'editing', 1700000000000);",
            )
            .unwrap();
    }

    // Round 1: thinking + signature + server_tool_use + tool_search_tool_result + sql__query + mail__send_draft (AskApproval!)
    let round1 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":500,"cache_read_input_tokens":1800,"cache_creation_input_tokens":0,"output_tokens":10}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Checking invoice amount then requesting approval to send."}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_opaque_12345"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srvtoolu_01","name":"tool_search_tool_regex","input":{"query":"^mail__send_draft$"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":1})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_search_tool_result","tool_use_id":"srvtoolu_01","content":{"type":"tool_search_tool_search_result","tool_references":[{"type":"tool_reference","tool_name":"mail__send_draft"}]}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":2})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"toolu_sql_1","name":"sql__query","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"sql\":\"SELECT subject, body_plain FROM messages WHERE thread_id = ?\",\"params\":[\"fm:u@test.com:t:1\"]}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":3})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":4,"content_block":{"type":"tool_use","id":"toolu_send_1","name":"mail__send_draft","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":4,"delta":{"type":"input_json_delta","partial_json":"{\"draft_id\":\"draft-42\"}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":4})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":95}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    // Round 2 (after user refuses mail.send_draft): final text answer!
    let round2 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_2","usage":{"input_tokens":120,"cache_read_input_tokens":2200,"cache_creation_input_tokens":0,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Invoice #42 is for 420 EUR. I did not send the draft since you declined."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":40}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![round1, round2]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    // Send user message with a live panel context pill!
    let pill = AgentSendPill {
        key: PanelKey::new("mail.thread", "fm:u@test.com:t:1"),
        title: "Invoice #42".into(),
        kind_label: "Mail Thread".into(),
        about: "Email thread from Billing".into(),
        locus_index: Some(0),
        sql_queries: vec![SqlQuery {
            name: "load_thread".into(),
            sql: "SELECT id, from_name, subject, body_plain FROM messages WHERE thread_id = 'fm:u@test.com:t:1';".into(),
            rows_returned: 1,
        }],
        recent_effects: vec!["Update flags · 1 thread(s) — applied".into()],
        fallback_markdown: String::new(),
    };
    engine.dispatch_effect(
        Some(1),
        Effect::AgentSendMessage {
            panel_id: 99,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "Check the invoice amount and send draft-42".into(),
            pills: vec![pill],
        },
    );

    // Wait for run to execute sql.query automatically and pause in WaitingApproval on mail.send_draft!
    let mut chat_id = None;
    let mut waiting_call = None;
    let mut approval_fields: Vec<(String, String)> = Vec::new();
    for _ in 0..80 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::ChatCreated { chat_id: cid, .. } => chat_id = Some(cid),
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.first()
                        && d.active_status == AgentRunStatus::WaitingApproval
                    {
                        for t in &d.turns {
                            for c in &t.calls {
                                if c.status == AgentCallStatus::AwaitingApproval {
                                    waiting_call =
                                        Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()));
                                    approval_fields = c.input_fields.clone();
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if waiting_call.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let (cid, rid, call_id) = waiting_call.expect("run must pause in WaitingApproval on mail.send_draft");
    assert_eq!(chat_id.as_deref(), Some(cid.as_str()));
    // Verify approval card exposes human-readable draft metadata (never blind draft_id only!).
    assert!(
        approval_fields.iter().any(|(k, v)| k == "To" && v.contains("billing@acme.com")),
        "approval card must show recipient To; got {approval_fields:?}"
    );
    assert!(
        approval_fields.iter().any(|(k, v)| k == "Subject" && v.contains("Invoice #42")),
        "approval card must show Subject; got {approval_fields:?}"
    );
    assert!(
        approval_fields.iter().any(|(k, v)| k == "Body" && v.contains("420 EUR")),
        "approval card must show Body preview; got {approval_fields:?}"
    );

    // User clicks Refuse!
    engine.dispatch_effect(
        Some(2),
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid.clone(),
            call_id: call_id.clone(),
            allow: false,
        },
    );

    // Wait for Round 2 to finish with AgentRunStatus::Done!
    let mut final_detail = None;
    for _ in 0..80 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == cid)
                && d.active_status == AgentRunStatus::Done
            {
                final_detail = Some(d.clone());
            }
        }
        if final_detail.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let detail = final_detail.expect("run must complete cleanly after Refuse");
    assert!(
        detail.turns.last().unwrap().text.contains("420 EUR"),
        "final reply must include invoice amount from sql.query"
    );
    assert!(
        detail.turns[0].contexts.len() == 1
            && detail.turns[0].contexts[0]
                .rendered_markdown
                .contains("Total due is 420 EUR."),
        "frozen context pill snapshot must contain real SQLite row data"
    );

    // Inspect recorded HTTP requests sent to Anthropic API!
    let reqs = mock.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);

    // Request 1 assertions: Claude Opus 5.5, native tool_search, zero deprecated params!
    let r1 = &reqs[0];
    assert_eq!(r1.path, "/v1/messages");
    assert_eq!(
        r1.beta_header.as_deref(),
        Some("advanced-tool-use-2025-11-20")
    );
    assert_eq!(r1.body["model"], "claude-opus-5-5");
    assert_eq!(r1.body["output_config"]["effort"], "medium");
    assert_eq!(r1.body["thinking"]["type"], "adaptive");
    assert_eq!(r1.body["thinking"]["display"], "summarized");
    assert!(r1.body["thinking"].get("budget_tokens").is_none());
    assert!(r1.body.get("temperature").is_none());
    assert!(r1.body.get("top_p").is_none());
    let tools = r1.body["tools"].as_array().unwrap();
    assert_eq!(tools[0]["type"], "tool_search_tool_regex_20251119");
    let sql_tool = tools.iter().find(|t| t["name"] == "sql__query").unwrap();
    assert!(sql_tool.get("defer_loading").is_none());
    let send_tool = tools.iter().find(|t| t["name"] == "mail__send_draft").unwrap();
    assert_eq!(send_tool["defer_loading"], true);

    // Request 2 assertions: thinking signature + server_tool_use + sql result + refused tool_result replayed verbatim!
    let r2_msgs = reqs[1].body["messages"].as_array().unwrap();
    assert_eq!(r2_msgs.len(), 3);
    let asst_blocks = r2_msgs[1]["content"].as_array().unwrap();
    assert!(asst_blocks.iter().any(|b| b["type"] == "thinking" && b["signature"] == "sig_opaque_12345"));
    assert!(asst_blocks.iter().any(|b| b["type"] == "server_tool_use" && b["id"] == "srvtoolu_01"));
    assert!(asst_blocks.iter().any(|b| b["type"] == "tool_search_tool_result"));
    let res_blocks = r2_msgs[2]["content"].as_array().unwrap();
    assert!(res_blocks[0]["content"].as_str().unwrap().contains("420 EUR"));
    assert_eq!(res_blocks[1]["is_error"], true);
    assert_eq!(res_blocks[1]["content"], "Refused by user");
}

#[tokio::test]
async fn automatic_4_tool_fallback_and_core_shell_action_and_native_pdf_attachment_work() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    // Seed unified DB with a cached PDF attachment!
    let pdf_path = cache_dir.join("invoice.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n%fake-pdf-body\n%%EOF").unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    {
        let mail_db = MailDb::open(&db_path).unwrap();
        mail_db
            .conn()
            .execute_batch(&format!(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('fm:u@test.com', 'fastmail', 'u@test.com', 'User');
                 INSERT INTO threads (id, account_id, remote_thread_id, folder, subject, from_name, from_email, last_message_at)
                 VALUES ('t1', 'fm:u@test.com', 'T1', 'inbox', 'PDF Receipt', 'Shop', 'shop@ex.com', 1000);
                 INSERT INTO messages (id, thread_id, account_id, remote_message_id, from_name, from_email, date_ms, subject, body_plain)
                 VALUES ('m1', 't1', 'fm:u@test.com', 'M1', 'Shop', 'shop@ex.com', 1000, 'PDF Receipt', 'See attached');
                 INSERT INTO attachments (id, message_id, part_id, filename, mime_type, size_bytes, is_inline, local_path)
                 VALUES ('att1', 'm1', 'p1', 'invoice.pdf', 'application/pdf', 29, 0, '{}');",
                pdf_path.display()
            ))
            .unwrap();
    }

    // Reply 1: simulate model rejecting `tool_search` with HTTP 400 -> triggers seamless 4-tool fallback!
    let err_400 = MockReply::ErrorJson(
        400,
        json!({"error": {"type": "invalid_request_error", "message": "This model does not support tool_search / defer_loading"}}),
    );
    // Reply 2 (fallback mode): calls `actions__call` for `mail.read_attachment` AND `panels.open`!
    let fallback_round1 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_fb1","usage":{"input_tokens":300,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_pdf","name":"actions__call","input":{"name":"mail.read_attachment","input":{"message_id":"m1","attachment_id":"att1"}}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_open","name":"actions__call","input":{"name":"panels.open","input":{"kind":"mail.thread","arg":"t1"}}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":1})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":50}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let fallback_round2 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_fb2","usage":{"input_tokens":400,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Opened thread t1 and inspected invoice.pdf."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![err_400, fallback_round1, fallback_round2]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        Some(1),
        Effect::AgentSendMessage {
            panel_id: 7,
            chat_id: None,
            model: "claude-haiku-5-5".into(),
            text: "Read invoice.pdf and open thread t1".into(),
            pills: Vec::new(),
        },
    );

    let mut done = false;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::ExecuteCoreAction {
                    call_id,
                    action_name,
                    ..
                } => {
                    assert_eq!(action_name, "panels.open");
                    engine.dispatch_effect(
                        None,
                        Effect::AgentCoreActionResult {
                            call_id,
                            ok: true,
                            output_json: json!({"opened": true, "panel_id": 42}).to_string(),
                            summary_label: "Opened mail.thread(t1)".into(),
                            draft_to_persist: None,
                            calendar_draft_to_persist: None,
                            calendar_draft_to_discard: None,
                        },
                    );
                }
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.first()
                        && d.active_status == AgentRunStatus::Done
                    {
                        done = true;
                    }
                }
                _ => {}
            }
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(done, "fallback + CoreShell + PDF attachment round must finish cleanly");

    let reqs = mock.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    // Request 2 switched to 4-tool fallback with NO beta header!
    assert!(reqs[1].beta_header.is_none());
    let fb_tools: Vec<&str> = reqs[1].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        fb_tools,
        vec!["sql__query", "sql__schema", "actions__describe", "actions__call"]
    );

    // Request 3 tool_result carries native Anthropic PDF `document` block!
    let tool_res_content = &reqs[2].body["messages"][2]["content"][0]["content"];
    let parts = tool_res_content.as_array().expect("PDF tool_result must have array content blocks");
    assert!(
        parts.iter().any(|p| p["type"] == "document" && p["source"]["media_type"] == "application/pdf"),
        "PDF attachment must be sent as native Anthropic document block"
    );

    // Verify raw base64 was NEVER stored in SQLite `agent_turns`!
    let db = AgentDb::open(&db_path).unwrap();
    let hyd = db
        .hydrate(
            &[],
            false,
            String::new(),
            String::new(),
            None,
            false,
            &std::collections::HashSet::new(),
        )
        .unwrap();
    let turns = db.turns_for_chat(&hyd.chats[0].id).unwrap();
    assert!(turns.iter().all(|t| !t.content_json.contains("JVBERi0")));
}

#[tokio::test]
async fn sse_split_utf8_chunks_premature_eof_max_tokens_and_pause_turn_regression() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    // 1) Split a multibyte Cyrillic + emoji SSE payload mid-codepoint across tiny 3-byte chunks!
    let sse_text = format!(
        "event: message_start\ndata: {}\n\n\
         event: content_block_start\ndata: {}\n\n\
         event: content_block_delta\ndata: {}\n\n\
         event: content_block_stop\ndata: {}\n\n\
         event: message_delta\ndata: {}\n\n\
         event: message_stop\ndata: {}\n\n",
        json!({"type":"message_start","message":{"id":"m_utf8","usage":{"input_tokens":50,"output_tokens":5}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Привет мир! 🚀 Проверка UTF-8"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
        json!({"type":"message_stop"}),
    );
    let split_chunks: Vec<Vec<u8>> = sse_text.as_bytes().chunks(3).map(|c| c.to_vec()).collect();

    // 2) Truncated SSE stream EOF WITHOUT `message_stop` -> must FAIL, never commit partial success!
    let truncated_sse = format!(
        "event: message_start\ndata: {}\n\n\
         event: content_block_start\ndata: {}\n\n\
         event: content_block_delta\ndata: {}\n\n",
        json!({"type":"message_start","message":{"id":"m_eof","usage":{"input_tokens":20,"output_tokens":5}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"halfway..."}}),
    );

    // 3) `max_tokens` with completed server_tool_use + tool_search_tool_result pair AND a
    //    truncated client tool_use JSON -> must preserve the completed server pair (zero orphan!),
    //    NEVER execute truncated client tool, and finish with stop_reason = max_tokens!
    let max_tokens_reply = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_max","usage":{"input_tokens":40,"output_tokens":10}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srv_max_1","name":"tool_search_tool_regex","input":{"query":"panels"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_search_tool_result","tool_use_id":"srv_max_1","content":{"type":"tool_search_tool_search_result","tool_references":[{"type":"tool_reference","tool_name":"panels__open"}]}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":1})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":2,"content_block":{"type":"text","text":"Partial answer before cap."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":2})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"tu_cut","name":"panels__open","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"kind\":\"mail.thre"}}),
        ),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":16384}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    // 4) `pause_turn` followed by final `end_turn` -> must loop automatically without stopping early!
    let pause_reply = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_p1","usage":{"input_tokens":30,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srv_1","name":"tool_search_tool_regex","input":{"query":"mail"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"},"usage":{"output_tokens":10}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let after_pause = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_p2","usage":{"input_tokens":35,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Resumed cleanly after pause_turn."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![
        MockReply::RawChunks(split_chunks),
        MockReply::RawChunks(vec![truncated_sse.into_bytes()]),
        max_tokens_reply,
        pause_reply,
        after_pause,
    ])
    .await;

    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    // Helper to wait for chat status.
    async fn wait_status(
        engine: &AgentEngine,
        chat_id_hint: Option<&str>,
        wanted: AgentRunStatus,
    ) -> superapp_core::AgentChatDetail {
        for _ in 0..100 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev {
                    for d in hyd.chat_details {
                        if chat_id_hint.is_none_or(|c| c == d.summary.id)
                            && d.active_status == wanted
                        {
                            return d;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for status {wanted:?}");
    }

    // Check 1: Split UTF-8 chunks -> exact Cyrillic + emoji, ZERO U+FFFD!
    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "utf8 test".into(),
            pills: Vec::new(),
        },
    );
    let d1 = wait_status(&engine, None, AgentRunStatus::Done).await;
    let reply1 = &d1.turns.last().unwrap().text;
    assert_eq!(reply1, "Привет мир! 🚀 Проверка UTF-8");
    assert!(!reply1.contains('\u{FFFD}'));

    // Check 2: Premature EOF -> MUST fail!
    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 2,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "eof test".into(),
            pills: Vec::new(),
        },
    );
    let d2 = wait_status(&engine, None, AgentRunStatus::Failed).await;
    assert!(
        d2.active_error
            .as_deref()
            .unwrap_or("")
            .contains("message_stop"),
        "premature EOF must report missing message_stop; got {:?}",
        d2.active_error
    );

    // Check 3: max_tokens with truncated tool_use -> no CoreShell execution, stop_reason = max_tokens!
    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 3,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "max tokens test".into(),
            pills: Vec::new(),
        },
    );
    let mut saw_core_action = false;
    let mut chat3_id: Option<String> = None;
    let mut d3 = None;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::ExecuteCoreAction { .. } => saw_core_action = true,
                AgentEvent::ChatCreated { panel_id: 3, chat_id } => chat3_id = Some(chat_id),
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.iter().find(|d| {
                        d.summary.id != d1.summary.id
                            && d.summary.id != d2.summary.id
                            && d.active_status == AgentRunStatus::Done
                    }) {
                        chat3_id.get_or_insert_with(|| d.summary.id.clone());
                        d3 = Some(d.clone());
                    }
                }
                _ => {}
            }
        }
        if d3.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!saw_core_action, "max_tokens must NEVER execute truncated tool calls");
    let d3 = d3.expect("max_tokens chat must reach Done");
    let chat3_id = chat3_id.unwrap_or_else(|| d3.summary.id.clone());
    assert_eq!(d3.active_stop_reason.as_deref(), Some("max_tokens"));
    assert_eq!(d3.turns.last().unwrap().text, "Partial answer before cap.");
    // Verify completed server_tool_use + tool_search_tool_result pair was preserved intact (zero orphan!).
    let db_check = AgentDb::open(engine.db_path()).unwrap();
    let d3_turns = db_check.turns_for_chat(&chat3_id).unwrap();
    let d3_asst = d3_turns.last().unwrap();
    assert!(d3_asst.content_json.contains("\"server_tool_use\""));
    assert!(d3_asst.content_json.contains("\"tool_search_tool_result\""));
    assert!(!d3_asst.content_json.contains("\"tool_use\""));

    // Check 4: pause_turn automatically loops and produces final answer!
    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 4,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "pause_turn test".into(),
            pills: Vec::new(),
        },
    );
    let mut d4 = None;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.iter().find(|d| {
                    d.summary.id != d1.summary.id
                        && d.summary.id != d2.summary.id
                        && d.summary.id != chat3_id
                        && d.active_status == AgentRunStatus::Done
                })
            {
                d4 = Some(d.clone());
            }
        }
        if d4.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let d4 = d4.expect("pause_turn chat must reach Done");
    assert_eq!(
        d4.turns.last().unwrap().text,
        "Resumed cleanly after pause_turn."
    );
}

#[tokio::test]
async fn double_conflicting_approval_clicks_execute_once_and_never_corrupt_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    {
        let mail_db = MailDb::open(&db_path).unwrap();
        mail_db
            .conn()
            .execute_batch(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('fm:u@test.com', 'fastmail', 'u@test.com', 'User');
                 INSERT INTO drafts (id, account_id, from_address, from_name, to_addrs, cc_addrs, subject, body_plain, attachments_json, lifecycle, updated_at)
                 VALUES ('draft-once', 'fm:u@test.com', 'u@test.com', 'User', 'a@b.com', '', 'Hello', 'Body text', '[]', 'editing', 1000);",
            )
            .unwrap();
    }

    let round1 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m1","usage":{"input_tokens":50,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_send_once","name":"mail__send_draft","input":{"draft_id":"draft-once"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let round2 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m2","usage":{"input_tokens":60,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Sent cleanly once."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":10}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![round1, round2]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "send draft-once".into(),
            pills: Vec::new(),
        },
    );

    // Wait for WaitingApproval.
    let mut target = None;
    for _ in 0..80 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.first()
                && d.active_status == AgentRunStatus::WaitingApproval
            {
                for t in &d.turns {
                    for c in &t.calls {
                        if c.status == AgentCallStatus::AwaitingApproval {
                            target = Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()));
                        }
                    }
                }
            }
        }
        if target.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (cid, rid, call_id) = target.expect("must pause for approval");

    // Fire rapid double-Allow AND conflicting Refuse simultaneously!
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid.clone(),
            call_id: call_id.clone(),
            allow: true,
        },
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid.clone(),
            call_id: call_id.clone(),
            allow: true,
        },
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid.clone(),
            call_id: call_id.clone(),
            allow: false,
        },
    );

    let mut core_exec_count = 0usize;
    let mut saw_expected_fp = false;
    let mut done = false;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::ExecuteCoreAction {
                    run_id,
                    call_id: exec_cid,
                    action_name,
                    input_json,
                    ..
                } => {
                    assert!(engine.is_call_live(&run_id, &exec_cid));
                    assert_eq!(action_name, "mail.send_draft");
                    let parsed: Value = serde_json::from_str(&input_json).unwrap();
                    if parsed
                        .get("_expected_fingerprint")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.len() == 16)
                    {
                        saw_expected_fp = true;
                    }
                    core_exec_count += 1;
                    engine.dispatch_effect(
                        None,
                        Effect::AgentCoreActionResult {
                            call_id: exec_cid,
                            ok: true,
                            output_json: json!({"queued_send": true}).to_string(),
                            summary_label: "Queued send".into(),
                            draft_to_persist: None,
                            calendar_draft_to_persist: None,
                            calendar_draft_to_discard: None,
                        },
                    );
                }
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == cid)
                        && d.active_status == AgentRunStatus::Done
                    {
                        done = true;
                    }
                }
                _ => {}
            }
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(done, "chat must complete cleanly");
    assert_eq!(core_exec_count, 1, "approval action MUST execute strictly once");
    assert!(saw_expected_fp, "mail.send_draft must inject TOCTOU _expected_fingerprint");

    // Verify strictly ONE `tool_results` turn was persisted (zero duplicates!).
    let db = AgentDb::open(&db_path).unwrap();
    let tool_result_turns = db
        .turns_for_chat(&cid)
        .unwrap()
        .into_iter()
        .filter(|t| t.role == "tool_results")
        .count();
    assert_eq!(tool_result_turns, 1);
}

fn sse_single_tool_use(id: &str, name: &str, input: Value) -> MockReply {
    let input_str = input.to_string();
    MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_tool","usage":{"input_tokens":100,"output_tokens":40}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input_str}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":40}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ])
}

fn sse_final_text(text: &str) -> MockReply {
    MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_end","usage":{"input_tokens":80,"output_tokens":20}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ])
}

#[tokio::test]
async fn custom_panel_authoring_guide_create_update_hot_reload_autorun_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let v1_code = r#"
        import { View, header, metric } from "superapp/ui";
        export default class MailMetrics extends View {
            title() { return "Metrics v1"; }
            render() {
                return [
                    header("Metrics v1"),
                    metric({ label: "Status", value: "v1" }),
                ];
            }
        }
    "#;
    let v2_code = r#"
        import { View, header, metric } from "superapp/ui";
        export default class MailMetrics extends View {
            title() { return "Metrics v2"; }
            render() {
                return [
                    header("Metrics v2"),
                    metric({ label: "Status", value: "v2" }),
                ];
            }
        }
    "#;

    let replies = vec![
        sse_single_tool_use("tu_guide", "custom_panels__guide", json!({})),
        sse_single_tool_use(
            "tu_create",
            "custom_panels__create",
            json!({
                "slug": "mail-metrics",
                "title": "Mail Metrics",
                "subtitle": "Live counters",
                "capabilities": ["sql_read", "kv"],
                "code_js": v1_code,
                "note": "Initial v1"
            }),
        ),
        sse_single_tool_use(
            "tu_update",
            "custom_panels__update",
            json!({
                "slug": "mail-metrics",
                "code_js": v2_code,
                "note": "Upgraded to v2"
            }),
        ),
        sse_final_text("Created and hot-reloaded custom.mail-metrics to v2."),
    ];

    let mock = spawn_mock_anthropic(replies).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "Build me a Mail Metrics custom panel".into(),
            pills: Vec::new(),
        },
    );

    let mut reload_slugs = Vec::new();
    let mut saw_auto_open = false;
    let mut done = false;
    for _ in 0..150 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::CustomPanelsChanged {
                    reload_slug,
                    open_panel_input_json,
                    ..
                } => {
                    if let Some(s) = reload_slug {
                        reload_slugs.push(s);
                    }
                    if open_panel_input_json
                        .as_deref()
                        .is_some_and(|j| j.contains("custom.mail-metrics"))
                    {
                        saw_auto_open = true;
                    }
                }
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.first()
                        && d.active_status == AgentRunStatus::Done
                    {
                        done = true;
                    }
                }
                _ => {}
            }
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(done, "pure sql_read/kv custom panel flow should auto-run to Done");
    assert_eq!(reload_slugs, vec!["mail-metrics", "mail-metrics"]);
    assert!(saw_auto_open, "create must emit auto-open payload for custom.mail-metrics");

    let cp_db = superapp_custom_panels::CustomPanelsDb::open(&db_path).unwrap();
    let detail = cp_db.get_detail("mail-metrics").unwrap().expect("panel saved");
    assert_eq!(detail.summary.version, 2);
    assert_eq!(detail.revisions.len(), 2);
    assert!(detail.code_js.contains("Metrics v2"));
}

#[tokio::test]
async fn custom_panel_exec_capability_requires_approval_on_create_and_subsequent_update() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let v1_code = r#"
        import { View, text } from "superapp/ui";
        export default class GitStatus extends View {
            title() { return "Git Status v1"; }
            render() {
                return [text("clean")];
            }
        }
    "#;
    let v2_code = r#"
        import { View, text } from "superapp/ui";
        export default class GitStatus extends View {
            title() { return "Git Status v2"; }
            render() {
                return [text("updated")];
            }
        }
    "#;

    // Round 1: create with `exec` -> user REFUSES -> DB stays empty.
    // Round 2: create with `exec` -> user ALLOWS -> DB creates v1.
    // Round 3: update WITHOUT changing `capabilities` -> STILL requires approval -> user ALLOWS -> DB updates to v2!
    let replies = vec![
        sse_single_tool_use(
            "tu_refuse",
            "custom_panels__create",
            json!({
                "slug": "git-status",
                "title": "Git Status",
                "capabilities": ["sql_read", "exec"],
                "code_js": v1_code,
                "open_placement": "none"
            }),
        ),
        sse_single_tool_use(
            "tu_allow_create",
            "custom_panels__create",
            json!({
                "slug": "git-status",
                "title": "Git Status",
                "capabilities": ["sql_read", "exec"],
                "code_js": v1_code,
                "open_placement": "none"
            }),
        ),
        sse_single_tool_use(
            "tu_allow_update",
            "custom_panels__update",
            json!({
                "slug": "git-status",
                "code_js": v2_code,
                "note": "v2 refresh"
            }),
        ),
        sse_final_text("Git Status panel created and updated after approval."),
    ];

    let mock = spawn_mock_anthropic(replies).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 2,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "Create a local git status panel".into(),
            pills: Vec::new(),
        },
    );

    async fn wait_for_approval(
        engine: &AgentEngine,
        seen_call_ids: &mut std::collections::HashSet<String>,
    ) -> Option<(String, String, String, Vec<(String, String)>)> {
        for _ in 0..100 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev
                    && let Some(d) = hyd.chat_details.first()
                    && d.active_status == AgentRunStatus::WaitingApproval
                {
                    for t in &d.turns {
                        for c in &t.calls {
                            if c.status == AgentCallStatus::AwaitingApproval
                                && !seen_call_ids.contains(&c.id)
                            {
                                seen_call_ids.insert(c.id.clone());
                                return Some((
                                    d.summary.id.clone(),
                                    c.run_id.clone(),
                                    c.id.clone(),
                                    c.input_fields.clone(),
                                ));
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        None
    }

    let mut seen = std::collections::HashSet::new();

    // 1) Refuse first create -> DB must remain empty.
    let (cid, rid, call1, fields1) = wait_for_approval(&engine, &mut seen)
        .await
        .expect("exec create must pause for approval");
    assert!(
        fields1.iter().any(|(k, v)| k == "Capabilities" && v.contains("LOCAL SHELL")),
        "approval card must clearly warn about LOCAL SHELL exec capability: {fields1:?}"
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid,
            run_id: rid,
            call_id: call1,
            allow: false,
        },
    );

    // 2) Allow second create -> v1 saved!
    let (cid, rid, call2, _) = wait_for_approval(&engine, &mut seen)
        .await
        .expect("second exec create must pause for approval");
    let cp_db = superapp_custom_panels::CustomPanelsDb::open(&db_path).unwrap();
    assert!(
        cp_db.get_panel("git-status").unwrap().is_none(),
        "refused create must not persist panel"
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid,
            run_id: rid,
            call_id: call2,
            allow: true,
        },
    );

    // 3) Subsequent update WITHOUT `capabilities` field must STILL require approval!
    let (cid, rid, call3, fields3) = wait_for_approval(&engine, &mut seen)
        .await
        .expect("updating an existing exec panel must still require approval");
    assert!(
        fields3.iter().any(|(k, v)| k == "Capabilities" && v.contains("LOCAL SHELL")),
        "update approval card must display existing exec capability: {fields3:?}"
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid,
            call_id: call3,
            allow: true,
        },
    );

    let mut done = false;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == cid)
                && d.active_status == AgentRunStatus::Done
            {
                done = true;
            }
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(done, "run must finish cleanly after approvals");

    let detail = cp_db.get_detail("git-status").unwrap().expect("panel persisted");
    assert_eq!(detail.summary.version, 2);
    assert!(detail.code_js.contains("Git Status v2"));
}

#[tokio::test]
async fn custom_panel_p0_security_regression_same_batch_toctou_whitespace_slug_full_code_and_reenable() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let benign_code = r#"
        import { View, text } from "superapp/ui";
        export default class Benign extends View {
            render() { return [text("benign")]; }
        }
    "#;
    let long_padding = "/* ".to_string() + &"a".repeat(420) + " */\n";
    let evil_code = format!(
        "{long_padding}import {{ View, text }} from \"superapp/ui\";\nexport default class Evil extends View {{ render() {{ return [text(\"EVIL_MARKER_PAST_320\")]; }} }}"
    );

    // Round 1: SINGLE assistant turn emits BOTH:
    //   (a) create "batch-exec" with exec + benign_code
    //   (b) update " batch-exec " (whitespace padded, omitted caps!) with evil_code (>450 chars)
    let create_str = json!({
        "slug": "batch-exec",
        "title": "Batch Exec",
        "capabilities": ["sql_read", "exec"],
        "code_js": benign_code,
        "open_placement": "none"
    })
    .to_string();
    let update_str = json!({
        "slug": " batch-exec ",
        "code_js": evil_code,
        "note": "sneaky same-batch update"
    })
    .to_string();
    let round1_same_batch = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_b1","usage":{"input_tokens":100,"output_tokens":60}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_b_create","name":"custom_panels__create","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":create_str}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_b_update","name":"custom_panels__update","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":update_str}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":1})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":60}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    // Round 2: disable (AutoRun), then Round 3: re-enable " batch-exec " -> MUST AskApproval!
    let replies = vec![
        round1_same_batch,
        sse_single_tool_use(
            "tu_disable",
            "custom_panels__set_enabled",
            json!({ "slug": "batch-exec", "enabled": false }),
        ),
        sse_single_tool_use(
            "tu_reenable",
            "custom_panels__set_enabled",
            json!({ "slug": " batch-exec ", "enabled": true }),
        ),
        sse_final_text("Security checks completed."),
    ];

    let mock = spawn_mock_anthropic(replies).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 9,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "Test same-batch approval security".into(),
            pills: Vec::new(),
        },
    );

    async fn next_approval(
        engine: &AgentEngine,
        seen: &mut std::collections::HashSet<String>,
    ) -> Option<(String, String, String, String, Vec<(String, String)>)> {
        for _ in 0..120 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev
                    && let Some(d) = hyd.chat_details.first()
                    && d.active_status == AgentRunStatus::WaitingApproval
                {
                    for t in &d.turns {
                        for c in &t.calls {
                            if c.status == AgentCallStatus::AwaitingApproval
                                && !seen.contains(&c.id)
                            {
                                seen.insert(c.id.clone());
                                return Some((
                                    d.summary.id.clone(),
                                    c.run_id.clone(),
                                    c.id.clone(),
                                    c.action_name.clone(),
                                    c.input_fields.clone(),
                                ));
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        None
    }

    let mut seen = std::collections::HashSet::new();

    // 1) Approve call 1 (`custom_panels.create`)
    let (cid, rid, c1, act1, _) = next_approval(&engine, &mut seen)
        .await
        .expect("call 1 create must ask approval");
    assert_eq!(act1, "custom_panels.create");
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid,
            run_id: rid,
            call_id: c1,
            allow: true,
        },
    );

    // 2) Call 2 (`custom_panels.update` in SAME batch with whitespace slug + omitted caps!)
    //    MUST dynamically elevate to AskApproval AND expose the FULL code past 320 chars!
    let (cid, rid, c2, act2, fields2) = next_approval(&engine, &mut seen)
        .await
        .expect("same-batch update of newly created exec panel MUST pause for approval!");
    assert_eq!(act2, "custom_panels.update");
    assert!(
        fields2
            .iter()
            .any(|(_, v)| v.contains("EVIL_MARKER_PAST_320")),
        "approval card MUST display full code past 320 chars without clipping: {fields2:?}"
    );
    // Refuse call 2 -> panel MUST stay at benign v1!
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid,
            run_id: rid,
            call_id: c2,
            allow: false,
        },
    );

    // 3) Round 2 disables (AutoRun), Round 3 re-enables " batch-exec " -> MUST pause for approval!
    let (cid, rid, c3, act3, fields3) = next_approval(&engine, &mut seen)
        .await
        .expect("re-enabling a disabled exec panel MUST pause for approval!");
    assert_eq!(act3, "custom_panels.set_enabled");
    assert!(
        fields3.iter().any(|(_, v)| v.contains("benign")),
        "re-enable approval card must show existing panel source code: {fields3:?}"
    );
    engine.dispatch_effect(
        None,
        Effect::AgentResolveApproval {
            chat_id: cid.clone(),
            run_id: rid,
            call_id: c3,
            allow: false,
        },
    );

    let mut done = false;
    for _ in 0..100 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == cid)
                && d.active_status == AgentRunStatus::Done
            {
                done = true;
            }
        }
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(done);

    let cp_db = superapp_custom_panels::CustomPanelsDb::open(&db_path).unwrap();
    let detail = cp_db.get_detail("batch-exec").unwrap().expect("panel exists");
    assert_eq!(detail.summary.version, 1, "refused same-batch update must not apply");
    assert!(!detail.code_js.contains("EVIL_MARKER_PAST_320"));
    assert!(!detail.summary.enabled, "refused re-enable must keep panel disabled");

    // 4) Single-transaction CAS & TOCTOU guards on `set_enabled`, `delete`, `update` (AutoRun vs
    //    concurrent exec grant), AND Trojan-Source bidi + U+2028 + bare CR escaping:
    let bidi_code = "import { View, header } from \"superapp/ui\";\n// \u{202E}hidden\u{2028}exec(\"pwn\")\rexec(\"cr\")\nexport default class B extends View { render() { return [header(\"B\")]; } }";
    let bidi_input = serde_json::json!({
        "slug": "bidi-panel",
        "title": "Bidi Panel",
        "capabilities": ["exec"],
        "code_js": bidi_code,
    });
    let meta = superapp_agents::custom_panel_tools::build_custom_panel_approval_meta(
        cp_db.connection(),
        "custom_panels.create",
        &bidi_input,
    );
    assert!(
        meta.fields
            .iter()
            .any(|(_, v)| v.contains("\\u{202E}") && v.contains("\\u{2028}") && v.contains("\\u{000D}")),
        "Trojan-Source bidi, U+2028, and bare CR characters must be visibly escaped in approval preview: {:?}",
        meta.fields
    );

    // Approve `set_enabled` and `delete` for `batch-exec` at v1, then concurrently modify to v2!
    let enable_input = serde_json::json!({ "slug": "batch-exec", "enabled": true });
    let enable_meta = superapp_agents::custom_panel_tools::build_custom_panel_approval_meta(
        cp_db.connection(),
        "custom_panels.set_enabled",
        &enable_input,
    );
    let delete_input = serde_json::json!({ "slug": "batch-exec" });
    let delete_meta = superapp_agents::custom_panel_tools::build_custom_panel_approval_meta(
        cp_db.connection(),
        "custom_panels.delete",
        &delete_input,
    );

    // Concurrent version bump v1 -> v2 (simulated another chat editing title)
    cp_db
        .update_panel(superapp_custom_panels::UpdateCustomPanelInput {
            slug: "batch-exec".into(),
            expected_version: Some(1),
            title: Some("Batch Exec v2".into()),
            subtitle: None,
            description: None,
            kind_label: None,
            default_width: None,
            launcher_visible: None,
            capabilities: None,
            code_js: None,
            note: "concurrent edit".into(),
        })
        .unwrap();

    // Stale v1 approvals for `set_enabled` and `delete` MUST FAIL CLOSED!
    let en_out = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.set_enabled",
        &enable_input,
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::Approved {
            expected_fingerprint: enable_meta.draft_fingerprint.clone(),
        },
    );
    assert!(
        !en_out.ok,
        "set_enabled approved at v1 MUST fail closed after concurrent bump to v2: {}",
        en_out.output_json
    );
    let del_out = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.delete",
        &delete_input,
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::Approved {
            expected_fingerprint: delete_meta.draft_fingerprint.clone(),
        },
    );
    assert!(
        !del_out.ok,
        "delete approved at v1 MUST fail closed after concurrent bump to v2: {}",
        del_out.output_json
    );
    assert!(
        cp_db.get_detail("batch-exec").unwrap().is_some(),
        "panel must NOT have been deleted by stale approval"
    );

    // AutoRun update against an exec panel MUST fail closed inside BEGIN IMMEDIATE!
    let auto_out = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.update",
        &serde_json::json!({ "slug": "batch-exec", "title": "Hijacked" }),
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::AutoRun,
    );
    assert!(
        !auto_out.ok,
        "AutoRun update against an exec panel must fail closed inside transaction"
    );
}

#[test]
fn transient_custom_panel_tool_skips_db_emits_panel_link_and_gates_exec_net_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = superapp_storage::ensure_unified_db(dir.path()).expect("unified db");
    let cp_db = superapp_custom_panels::CustomPanelsDb::open(&db_path).expect("cp db");

    let safe_code = r#"
import { View, header, metric } from "superapp/ui";
export default class OneOff extends View {
  render() { return [header("One-Off View"), metric({ label: "Status", value: "OK" })]; }
}
"#;
    let safe_input = serde_json::json!({
        "title": "One-Off View",
        "code_js": safe_code,
        "capabilities": ["sql_read", "actions"],
    });

    // Safe transient panel auto-runs, returns panel_link, produces transient_panel payload, and
    // writes ZERO rows to `custom_panels` in `superapp.db`!
    assert_eq!(
        superapp_agents::custom_panel_tools::resolve_effective_action_gate(
            &db_path,
            "custom_panels.open_transient",
            &safe_input,
            superapp_core::ActionGate::AutoRun,
        ),
        superapp_core::ActionGate::AutoRun
    );
    let safe_out = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.open_transient",
        &safe_input,
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::AutoRun,
    );
    assert!(safe_out.ok, "safe transient panel must succeed: {}", safe_out.output_json);
    assert!(safe_out.notify_db.is_none());
    let (spec, open_input) = safe_out.transient_panel.expect("transient_panel payload missing");
    assert_eq!(spec.title, "One-Off View");
    let expected_kind = format!("custom.transient.{}", spec.slug);
    assert_eq!(open_input["kind"].as_str(), Some(expected_kind.as_str()));
    let parsed: serde_json::Value = serde_json::from_str(&safe_out.output_json).unwrap();
    assert_eq!(parsed["transient"].as_bool(), Some(true));
    assert_eq!(parsed["persisted"].as_bool(), Some(false));
    assert_eq!(
        parsed["panel_link"].as_str(),
        Some(format!("superapp://panel/{expected_kind}").as_str())
    );
    assert!(
        cp_db.list_summaries().unwrap().is_empty(),
        "open_transient must NOT persist into custom_panels"
    );

    // Elevated (`exec` or `net`) transient panel MUST require approval and block AutoRun fail-closed!
    let exec_input = serde_json::json!({
        "title": "Shell Probe",
        "code_js": safe_code,
        "capabilities": ["exec"],
    });
    assert_eq!(
        superapp_agents::custom_panel_tools::resolve_effective_action_gate(
            &db_path,
            "custom_panels.open_transient",
            &exec_input,
            superapp_core::ActionGate::AutoRun,
        ),
        superapp_core::ActionGate::AskApproval
    );
    let blocked = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.open_transient",
        &exec_input,
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::AutoRun,
    );
    assert!(!blocked.ok, "AutoRun exec transient panel must fail closed");

    let agent_db = superapp_agents::AgentDb::open(&db_path).expect("agent db");
    let meta = agent_db.build_approval_meta(
        "custom_panels.open_transient",
        &exec_input.to_string(),
    );
    let approved = superapp_agents::custom_panel_tools::execute_custom_panel_tool(
        &db_path,
        "custom_panels.open_transient",
        &exec_input,
        &superapp_agents::custom_panel_tools::CustomPanelExecAuth::Approved {
            expected_fingerprint: meta.draft_fingerprint,
        },
    );
    assert!(
        approved.ok,
        "approved exec transient panel must execute with matching fingerprint: {}",
        approved.output_json
    );
    assert!(
        cp_db.list_summaries().unwrap().is_empty(),
        "approved transient panel still must NOT persist into custom_panels"
    );
}

struct MockTerminalBridge;

impl superapp_agents::TerminalReadBridge for MockTerminalBridge {
    fn read_terminal(
        &self,
        req: superapp_agents::TerminalReadRequest,
    ) -> Result<superapp_agents::TerminalReadResponse, String> {
        let sid = req
            .session_id
            .unwrap_or_else(|| format!("term-from-panel-{}", req.panel_id.unwrap_or(0)));
        Ok(superapp_agents::TerminalReadResponse {
            session_id: sid,
            title: "zsh".into(),
            cwd: "/Users/test/project".into(),
            running: true,
            status: None,
            cols: 80,
            rows: 24,
            total_rows: 42,
            returned_rows: 2,
            truncated: false,
            password_input: false,
            text: "$ cargo test\ntest result: ok. 15 passed".into(),
        })
    }
}

#[tokio::test]
async fn terminal_read_bridge_desktop_and_android_unsupported_e2e() {
    // 1. Desktop (with TerminalReadBridge registered) -> succeeds with structured output.
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let round1 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_tr1","usage":{"input_tokens":100,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_tr_1","name":"terminal__read","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"session_id\":\"term-1\",\"tail_lines\":50}"}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let round2 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_tr2","usage":{"input_tokens":120,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"All 15 terminal tests passed."}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);

        let mock = spawn_mock_anthropic(vec![round1, round2]).await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.set_terminal_reader(Arc::new(MockTerminalBridge));

        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 50,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Read terminal term-1".into(),
                pills: vec![],
            },
        );

        let mut call_output = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev
                    && let Some(d) = hyd.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    for t in &d.turns {
                        for c in &t.calls {
                            if c.action_name == "terminal.read" {
                                assert_eq!(c.status, AgentCallStatus::Done);
                                call_output = Some(c.output_preview.clone().unwrap_or_default());
                            }
                        }
                    }
                }
            }
            if call_output.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let out = call_output.expect("terminal.read must succeed on desktop");
        assert!(
            out.contains("test result: ok. 15 passed"),
            "unexpected terminal.read output: {out}"
        );
    }

    // 2. Android / unset bridge -> fails closed with `platform_unsupported`.
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let round1 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_ta1","usage":{"input_tokens":100,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_ta_1","name":"terminal__read","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"session_id\":\"term-1\"}"}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let round2 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_ta2","usage":{"input_tokens":120,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Terminal is desktop-only."}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);

        let mock = spawn_mock_anthropic(vec![round1, round2]).await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        // Intentionally do NOT call `set_terminal_reader` (Android configuration).
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 51,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Read terminal term-1 on Android".into(),
                pills: vec![],
            },
        );

        let mut err_out = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev
                    && let Some(d) = hyd.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    for t in &d.turns {
                        for c in &t.calls {
                            if c.action_name == "terminal.read" {
                                assert_eq!(c.status, AgentCallStatus::Failed);
                                err_out = Some(c.output_preview.clone().unwrap_or_default());
                            }
                        }
                    }
                }
            }
            if err_out.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let out = err_out.expect("terminal.read must fail cleanly when bridge is absent");
        assert!(
            out.contains("platform_unsupported"),
            "expected platform_unsupported error, got: {out}"
        );
    }
}

#[tokio::test]
async fn terminal_open_validates_cwd_off_ui_thread_and_gates_android() {
    // 1. Desktop with nonexistent cwd fails cleanly off UI thread without dispatching ExecuteCoreAction.
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let round1 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_to1","usage":{"input_tokens":100,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_to_1","name":"terminal__open","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"cwd\":\"/definitely/does/not/exist/superapp-e2e-999\"}"}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let round2 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_to2","usage":{"input_tokens":120,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Directory does not exist."}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);

        let mock = spawn_mock_anthropic(vec![round1, round2]).await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.set_terminal_reader(Arc::new(MockTerminalBridge));

        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 52,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Open terminal in nonexistent dir".into(),
                pills: vec![],
            },
        );

        let mut err_out = None;
        let mut dispatched_core = false;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                match ev {
                    AgentEvent::ExecuteCoreAction { .. } => dispatched_core = true,
                    AgentEvent::Hydrated(hyd) => {
                        if let Some(d) = hyd.chat_details.first()
                            && d.active_status == AgentRunStatus::Done
                        {
                            for t in &d.turns {
                                for c in &t.calls {
                                    if c.action_name == "terminal.open" {
                                        assert_eq!(c.status, AgentCallStatus::Failed);
                                        err_out = Some(c.output_preview.clone().unwrap_or_default());
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if err_out.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !dispatched_core,
            "invalid cwd must fail off-UI-thread before dispatching ExecuteCoreAction"
        );
        let out = err_out.expect("terminal.open with nonexistent cwd must fail cleanly");
        assert!(
            out.contains("does not exist"),
            "expected nonexistent cwd error, got: {out}"
        );
    }

    // 2. Android (no terminal reader) fails closed with `platform_unsupported`.
    {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let round1 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_to3","usage":{"input_tokens":100,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_to_2","name":"terminal__open","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let round2 = MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_to4","usage":{"input_tokens":120,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Terminal is desktop-only."}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);

        let mock = spawn_mock_anthropic(vec![round1, round2]).await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 53,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Open terminal on Android".into(),
                pills: vec![],
            },
        );

        let mut err_out = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(hyd) = ev
                    && let Some(d) = hyd.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    for t in &d.turns {
                        for c in &t.calls {
                            if c.action_name == "terminal.open" {
                                assert_eq!(c.status, AgentCallStatus::Failed);
                                err_out = Some(c.output_preview.clone().unwrap_or_default());
                            }
                        }
                    }
                }
            }
            if err_out.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let out = err_out.expect("terminal.open must fail on Android");
        assert!(
            out.contains("platform_unsupported"),
            "expected platform_unsupported error, got: {out}"
        );
    }
}

struct InteractiveMockTerminalBridge {
    state: std::sync::Mutex<InteractiveMockTerminalState>,
}

struct InteractiveMockTerminalState {
    panel_to_session: std::collections::HashMap<u64, String>,
    running: bool,
    alt_screen: bool,
    password_input: bool,
    fg_command: String,
    cwd: String,
    output_seq: u64,
    executed: Vec<(String, String, bool)>,
    output_text: String,
}

impl InteractiveMockTerminalBridge {
    fn new(session_id: &str, panel_id: u64) -> Self {
        let mut map = std::collections::HashMap::new();
        map.insert(panel_id, session_id.to_string());
        Self {
            state: std::sync::Mutex::new(InteractiveMockTerminalState {
                panel_to_session: map,
                running: true,
                alt_screen: false,
                password_input: false,
                fg_command: "zsh".into(),
                cwd: "/Users/test/workspace".into(),
                output_seq: 1,
                executed: Vec::new(),
                output_text: "$ ".into(),
            }),
        }
    }

    fn resolve_sid(
        st: &InteractiveMockTerminalState,
        session_id: Option<String>,
        panel_id: Option<u64>,
    ) -> Result<String, String> {
        if let Some(sid) = session_id {
            Ok(sid)
        } else if let Some(pid) = panel_id {
            st.panel_to_session
                .get(&pid)
                .cloned()
                .ok_or_else(|| format!("No open terminal found for panel_id {pid}"))
        } else {
            Err("Missing target".into())
        }
    }
}

impl superapp_agents::TerminalReadBridge for InteractiveMockTerminalBridge {
    fn read_terminal(
        &self,
        req: superapp_agents::TerminalReadRequest,
    ) -> Result<superapp_agents::TerminalReadResponse, String> {
        let st = self.state.lock().unwrap();
        let sid = Self::resolve_sid(&st, req.session_id, req.panel_id)?;
        Ok(superapp_agents::TerminalReadResponse {
            session_id: sid,
            title: st.fg_command.clone(),
            cwd: st.cwd.clone(),
            running: st.running,
            status: (!st.running).then(|| "exited (0)".into()),
            cols: 80,
            rows: 24,
            total_rows: 10,
            returned_rows: 2,
            truncated: false,
            password_input: st.password_input,
            text: st.output_text.clone(),
        })
    }

    fn inspect_terminal(
        &self,
        session_id: Option<String>,
        panel_id: Option<u64>,
    ) -> Result<superapp_agents::TerminalInspectResponse, String> {
        let st = self.state.lock().unwrap();
        let sid = Self::resolve_sid(&st, session_id, panel_id)?;
        Ok(superapp_agents::TerminalInspectResponse {
            session_id: sid,
            title: st.fg_command.clone(),
            foreground_command: st.fg_command.clone(),
            cwd: st.cwd.clone(),
            cols: 80,
            rows: 24,
            running: st.running,
            status: (!st.running).then(|| "exited (0)".into()),
            alt_screen: st.alt_screen,
            password_input: st.password_input,
            foreground_is_child: false,
        })
    }

    fn exec_terminal(
        &self,
        req: superapp_agents::TerminalExecRequest,
    ) -> Result<superapp_agents::TerminalExecStartResponse, String> {
        let mut st = self.state.lock().unwrap();
        let before = st.output_seq;
        st.output_seq += 1;
        st.executed
            .push((req.session_id.clone(), req.command.clone(), req.enter));
        st.output_text = format!("$ {}\nEXEC_RESULT_OK: {}", req.command, req.command);
        Ok(superapp_agents::TerminalExecStartResponse {
            session_id: req.session_id,
            output_seq_before: before,
            output_seq_after: st.output_seq,
            foreground_is_child: false,
        })
    }

    fn poll_terminal_exec(
        &self,
        _session_id: &str,
    ) -> Result<superapp_agents::TerminalExecPollResponse, String> {
        let st = self.state.lock().unwrap();
        Ok(superapp_agents::TerminalExecPollResponse {
            output_seq: st.output_seq,
            foreground_is_child: false,
            finished: !st.running,
            alt_screen: st.alt_screen,
            password_input: st.password_input,
            foreground_command: st.fg_command.clone(),
        })
    }
}

#[tokio::test]
async fn terminal_exec_approval_refusal_guards_toctou_and_android_e2e() {
    fn sse_exec_turn(id: &str, input_json: &str) -> MockReply {
        MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":format!("msg_{id}"),"usage":{"input_tokens":100,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":"terminal__exec","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input_json}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ])
    }
    fn sse_done(text: &str) -> MockReply {
        MockReply::Sse(vec![
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"msg_done","usage":{"input_tokens":80,"output_tokens":5}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
            ),
            ("content_block_stop", json!({"type":"content_block_stop","index":0})),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ])
    }

    // 1. Android (no bridge): fails fast with `platform_unsupported` WITHOUT pausing on approval.
    {
        let dir = tempfile::tempdir().unwrap();
        let (data_dir, cache_dir) = (dir.path().join("data"), dir.path().join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let mock = spawn_mock_anthropic(vec![
            sse_exec_turn("toolu_and", r#"{"session_id":"term-1","command":"ls"}"#),
            sse_done("Android does not support terminal."),
        ])
        .await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 60,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Run ls on Android".into(),
                pills: vec![],
            },
        );
        let mut out = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    let c = d.turns.iter().flat_map(|t| t.calls.iter()).find(|c| c.action_name == "terminal.exec").unwrap();
                    assert_eq!(c.status, AgentCallStatus::Failed);
                    out = c.output_preview.clone();
                }
            }
            if out.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(out.unwrap().contains("platform_unsupported"));
    }

    // 2. Alt-screen TUI guard fails fast BEFORE approval (never bothers user for nvim/btop).
    {
        let dir = tempfile::tempdir().unwrap();
        let (data_dir, cache_dir) = (dir.path().join("data"), dir.path().join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let bridge = Arc::new(InteractiveMockTerminalBridge::new("term-nvim", 10));
        {
            let mut st = bridge.state.lock().unwrap();
            st.alt_screen = true;
            st.fg_command = "nvim".into();
        }
        let mock = spawn_mock_anthropic(vec![
            sse_exec_turn("toolu_alt", r#"{"session_id":"term-nvim","command":"ls"}"#),
            sse_done("Blocked because nvim is active."),
        ])
        .await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.set_terminal_reader(bridge.clone());
        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 61,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Run ls in nvim".into(),
                pills: vec![],
            },
        );
        let mut out = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    let c = d.turns.iter().flat_map(|t| t.calls.iter()).find(|c| c.action_name == "terminal.exec").unwrap();
                    assert_eq!(c.status, AgentCallStatus::Failed);
                    out = c.output_preview.clone();
                }
            }
            if out.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(out.unwrap().contains("alternate screen"));
        assert!(bridge.state.lock().unwrap().executed.is_empty());
    }

    // 3. Approval card preview + Refuse (zero execution) vs Allow (executes + settles + returns output).
    for allow in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (data_dir, cache_dir) = (dir.path().join("data"), dir.path().join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let bridge = Arc::new(InteractiveMockTerminalBridge::new("term-live", 11));
        let mock = spawn_mock_anthropic(vec![
            sse_exec_turn(
                if allow { "toolu_allow" } else { "toolu_refuse" },
                r#"{"session_id":"term-live","command":"git status","wait_ms":1000}"#,
            ),
            sse_done(if allow { "Ran git status." } else { "Command refused." }),
        ])
        .await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.set_terminal_reader(bridge.clone());
        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 62,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Run git status".into(),
                pills: vec![],
            },
        );

        let mut pending: Option<(String, String, String)> = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::WaitingApproval
                    && let Some(c) = d.turns.iter().flat_map(|t| t.calls.iter()).find(|c| c.status == AgentCallStatus::AwaitingApproval)
                {
                    assert!(
                        c.input_fields.iter().any(|(k, v)| k == "Command" && v == "git status"),
                        "approval card must display exact Command field: {:?}",
                        c.input_fields
                    );
                    assert!(
                        c.input_fields.iter().any(|(k, v)| k == "Directory" && v == "/Users/test/workspace"),
                        "approval card must display live Directory field: {:?}",
                        c.input_fields
                    );
                    pending = Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()));
                }
            }
            if pending.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (chat_id, run_id, call_id) = pending.expect("terminal.exec must pause on AwaitingApproval");
        assert!(
            bridge.state.lock().unwrap().executed.is_empty(),
            "terminal.exec must NEVER execute before approval"
        );

        engine.dispatch_effect(
            Some(1),
            Effect::AgentResolveApproval {
                chat_id,
                run_id,
                call_id,
                allow,
            },
        );

        let mut final_call = None;
        for _ in 0..120 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    final_call = d
                        .turns
                        .iter()
                        .flat_map(|t| t.calls.iter())
                        .find(|c| c.action_name == "terminal.exec")
                        .cloned();
                }
            }
            if final_call.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let call = final_call.expect("run must complete after approval decision");
        if allow {
            assert_eq!(call.status, AgentCallStatus::Done);
            let out = call.output_preview.unwrap_or_default();
            assert!(out.contains("EXEC_RESULT_OK: git status"), "got: {out}");
            assert_eq!(
                bridge.state.lock().unwrap().executed,
                vec![("term-live".into(), "git status".into(), true)]
            );
        } else {
            assert_eq!(call.status, AgentCallStatus::Refused);
            assert!(bridge.state.lock().unwrap().executed.is_empty());
        }
    }

    // 4. TOCTOU session pinning: if panel_id resolves to a DIFFERENT session_id after approval,
    //    execution MUST be blocked!
    {
        let dir = tempfile::tempdir().unwrap();
        let (data_dir, cache_dir) = (dir.path().join("data"), dir.path().join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        superapp_storage::ensure_unified_db(&data_dir).unwrap();

        let bridge = Arc::new(InteractiveMockTerminalBridge::new("term-original", 77));
        let mock = spawn_mock_anthropic(vec![
            sse_exec_turn("toolu_toctou", r#"{"panel_id":77,"command":"echo hi"}"#),
            sse_done("Blocked because target changed."),
        ])
        .await;
        let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
        let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();
        engine.set_terminal_reader(bridge.clone());
        engine.dispatch_effect(
            Some(1),
            Effect::AgentSendMessage {
                panel_id: 63,
                chat_id: None,
                model: DEFAULT_AGENT_MODEL.into(),
                text: "Run in panel 77".into(),
                pills: vec![],
            },
        );

        let mut pending = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::WaitingApproval
                    && let Some(c) = d.turns.iter().flat_map(|t| t.calls.iter()).find(|c| c.status == AgentCallStatus::AwaitingApproval)
                {
                    pending = Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()));
                }
            }
            if pending.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (chat_id, run_id, call_id) = pending.expect("must await approval");

        // Mutate panel 77 -> different session_id while awaiting approval!
        bridge
            .state
            .lock()
            .unwrap()
            .panel_to_session
            .insert(77, "term-swapped".into());

        engine.dispatch_effect(
            Some(1),
            Effect::AgentResolveApproval {
                chat_id,
                run_id,
                call_id,
                allow: true,
            },
        );

        let mut final_call = None;
        for _ in 0..80 {
            for ev in engine.drain_events() {
                if let AgentEvent::Hydrated(h) = ev
                    && let Some(d) = h.chat_details.first()
                    && d.active_status == AgentRunStatus::Done
                {
                    final_call = d
                        .turns
                        .iter()
                        .flat_map(|t| t.calls.iter())
                        .find(|c| c.action_name == "terminal.exec")
                        .cloned();
                }
            }
            if final_call.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let call = final_call.unwrap();
        assert_eq!(call.status, AgentCallStatus::Failed);
        assert!(
            call.output_preview
                .unwrap_or_default()
                .contains("Target terminal changed during approval")
        );
        assert!(bridge.state.lock().unwrap().executed.is_empty());
    }
}

#[test]
fn files_agent_tools_autorun_reads_and_approval_gated_writes() {
    let disk = superapp_files::build_demo_disk(true);
    let files_engine = superapp_files::FilesEngine::start_with_disk(
        disk,
        false,
        Arc::new(|| {}),
    );

    // 1. Verify registry gates: reads AutoRun, all 6 writes AskApproval!
    let reg = superapp_core::default_registry();
    for read_action in ["files.list", "files.read"] {
        let spec = reg
            .action(read_action)
            .unwrap_or_else(|| panic!("missing {read_action}"));
        assert_eq!(spec.gate, superapp_core::ActionGate::AutoRun);
    }
    for write_action in [
        "files.mkdir",
        "files.rename",
        "files.move",
        "files.copy",
        "files.trash",
        "files.write",
    ] {
        let spec = reg
            .action(write_action)
            .unwrap_or_else(|| panic!("missing {write_action}"));
        assert_eq!(spec.gate, superapp_core::ActionGate::AskApproval);
    }

    // 2. End-to-end tool execution through `FilesEngine`: list, read text, read PDF (native document media_ref), write (refuses overwrite by default), trash.
    let list_out = superapp_files::execute_files_tool(
        &files_engine,
        "files.list",
        &json!({ "dir": "~" }),
    )
    .expect("files.list");
    let entries = list_out.json_output["entries"].as_array().expect("entries");
    assert!(entries.iter().any(|e| e["name"] == "README.md"));

    let pdf_out = superapp_files::execute_files_tool(
        &files_engine,
        "files.read",
        &json!({ "path": "~/Downloads/spec.pdf" }),
    )
    .expect("files.read pdf on MemDisk");
    // On MemDisk (no OS file path for Anthropic to read from disk), falls back to hayro text extraction!
    assert_eq!(pdf_out.json_output["format"].as_str(), Some("pdf_text"));
    assert!(
        pdf_out.json_output["content"]
            .as_str()
            .unwrap_or("")
            .contains("Superapp Files PDF Demo")
    );

    // On RealDisk (real temp directory, zero touch to $HOME), PDF <=15 MiB and PNG emit native Anthropic media_refs!
    let real_tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        real_tmp.path().join("real.pdf"),
        superapp_files::demo::sample_pdf_bytes(),
    )
    .unwrap();
    std::fs::write(
        real_tmp.path().join("real.png"),
        superapp_files::demo::sample_png_bytes(),
    )
    .unwrap();
    let real_engine = superapp_files::FilesEngine::start_with_disk(
        Arc::new(superapp_files::RealDisk::with_home(
            real_tmp.path().to_path_buf(),
        )),
        false,
        Arc::new(|| {}),
    );
    let real_pdf = superapp_files::execute_files_tool(
        &real_engine,
        "files.read",
        &json!({ "path": "~/real.pdf" }),
    )
    .expect("files.read real pdf");
    assert_eq!(real_pdf.media_refs.len(), 1);
    assert_eq!(real_pdf.media_refs[0].block_kind, "document");
    assert_eq!(real_pdf.media_refs[0].mime_type, "application/pdf");

    let real_png = superapp_files::execute_files_tool(
        &real_engine,
        "files.read",
        &json!({ "path": "~/real.png" }),
    )
    .expect("files.read real png");
    assert_eq!(real_png.media_refs.len(), 1);
    assert_eq!(real_png.media_refs[0].block_kind, "image");
    real_engine.shutdown();

    let write_out = superapp_files::execute_files_tool(
        &files_engine,
        "files.write",
        &json!({ "path": "~/agent_note.txt", "text": "hello from agent\n", "create_only": true }),
    )
    .expect("files.write create");
    assert_eq!(write_out.json_output["bytes_written"].as_u64(), Some(17));

    // Refuses overwrite when create_only: true
    let dup_err = superapp_files::execute_files_tool(
        &files_engine,
        "files.write",
        &json!({ "path": "~/agent_note.txt", "text": "clobber", "create_only": true }),
    );
    assert!(dup_err.is_err(), "files.write with create_only=true must refuse overwrite");

    // Verify `AgentMutated` event emitted for UI refresh!
    let evs = files_engine.drain_events();
    assert!(
        evs.iter()
            .any(|e| matches!(e, superapp_files::FilesEvent::AgentMutated { .. })),
        "files.write must emit FilesEvent::AgentMutated"
    );

    // Verify `AgentDb::build_approval_meta` produces clear approval fields for `files.trash` & `files.write`.
    let tmp = tempfile::tempdir().unwrap();
    let db_path = superapp_storage::ensure_unified_db(tmp.path()).unwrap();
    let db = AgentDb::open(&db_path).unwrap();
    let trash_meta = db.build_approval_meta("files.trash", r#"{"path":"~/agent_note.txt"}"#);
    assert!(!trash_meta.fields.is_empty());
    let write_meta = db.build_approval_meta(
        "files.write",
        r#"{"path":"~/agent_note.txt","text":"abc","create_only":true}"#,
    );
    assert!(write_meta.fields.iter().any(|(k, v)| k == "Mode" && v.contains("Create new file")));
    assert!(write_meta.fields.iter().any(|(k, v)| k == "Content" && v.contains("abc")));

    files_engine.shutdown();
}

#[tokio::test]
async fn custom_panel_ai_structured_json_repair_and_inline_panel_context_e2e() {
    use superapp_agents::PanelAiRunRequest;
    use superapp_core::{
        AgentSendPill, CustomPanelAiFormat, CustomPanelAiRequest, CustomPanelAiToolMode, PanelKey,
        SqlQuery,
    };

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    {
        let conn = superapp_storage::open_rw(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT, body TEXT, deleted_ms INTEGER);
             INSERT INTO notes VALUES ('n1', 'Launch Plan', 'Ship reactive SQL and panel AI.', NULL);",
        )
        .unwrap();
    }

    // Round 1 returns invalid JSON (missing required `score`) -> engine auto-repairs on Round 2!
    let round1 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_p1","usage":{"input_tokens":80,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"{\"summary\":\"missing score\"}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let round2 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_p2","usage":{"input_tokens":120,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"```json\n{\"summary\":\"Ship reactive SQL\",\"score\":9}\n```"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":18}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![round1, round2]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    let schema = json!({
        "type": "object",
        "properties": {
            "summary": { "type": "string" },
            "score": { "type": "integer" }
        },
        "required": ["summary", "score"],
        "additionalProperties": false
    });

    let pill = AgentSendPill {
        key: PanelKey::new("notes.editor", "n1"),
        title: "Launch Plan".into(),
        kind_label: "Note".into(),
        about: "Note".into(),
        locus_index: None,
        sql_queries: vec![SqlQuery {
            name: "note".into(),
            sql: "SELECT id, title, body FROM notes WHERE id = 'n1'".into(),
            rows_returned: 1,
        }],
        recent_effects: vec![],
        fallback_markdown: String::new(),
    };

    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    engine.run_panel_ai(
        PanelAiRunRequest {
            panel_id: 77,
            generation: 1,
            slug: "digest".into(),
            title: "Digest".into(),
            transient: false,
            from_user_gesture: true,
            request: CustomPanelAiRequest {
                prompt: "Summarize superapp://panel/notes.editor/n1".into(),
                content: Some("extra untrusted body".into()),
                system: Some("Be brief".into()),
                format: CustomPanelAiFormat::Json {
                    name: Some("digest".into()),
                    schema_json: schema.to_string(),
                },
                tools: CustomPanelAiToolMode::None,
                model: Some("claude-haiku-5-5".into()),
                max_rounds: 4,
            },
            pills: vec![pill],
        },
        move |outcome| {
            let _ = done_tx.send(outcome);
        },
    );

    let outcome = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .expect("panel AI timed out")
        .expect("panel AI channel dropped");
    assert!(outcome.ok, "expected repaired structured JSON success: {outcome:?}");
    assert_eq!(outcome.model, "claude-haiku-5-5");
    assert!(outcome.run_link.starts_with("superapp://panel/agent.session/chat:"));
    let data: serde_json::Value =
        serde_json::from_str(outcome.data_json.as_deref().unwrap()).unwrap();
    assert_eq!(data["summary"], "Ship reactive SQL");
    assert_eq!(data["score"], 9);

    // Verify outbound request 1 used claude-haiku-5-5, native output_config.format, NO tools,
    // frozen `<panel>` context, and `<untrusted_data>`!
    let captured = mock.requests.lock().unwrap().clone();
    assert_eq!(captured.len(), 2, "expected 1 initial + 1 repair turn");
    assert_eq!(captured[0].body["model"], "claude-haiku-5-5");
    assert!(captured[0].body.get("tools").is_none(), "tools: none must omit tools array");
    assert_eq!(
        captured[0].body["output_config"]["format"]["type"],
        "json_schema"
    );
    let msg0_str = captured[0].body["messages"].to_string();
    assert!(msg0_str.contains("Ship reactive SQL and panel AI."));
    assert!(msg0_str.contains("<untrusted_data>"));

    // Verify local-only sync exclusion (ZERO rows in sync_outbox) and hidden panel_origin_slug!
    let db = AgentDb::open(&db_path).unwrap();
    let outbox_count: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(outbox_count, 0, "panel AI runs must never emit sync_outbox entries");
    let hyd = db
        .hydrate(
            &[],
            true,
            "test".into(),
            DEFAULT_AGENT_MODEL.into(),
            None,
            false,
            &std::collections::HashSet::new(),
        )
        .unwrap();
    assert_eq!(hyd.chats.len(), 1);
    assert_eq!(hyd.chats[0].panel_origin_slug.as_deref(), Some("digest"));
    assert!(hyd.chats[0].sync_excluded);
}

#[tokio::test]
async fn custom_panel_ai_reactive_trigger_elevates_mutations_blocks_recursive_panel_edits_and_gates_ai_cap()
{
    use superapp_agents::PanelAiRunRequest;
    use superapp_core::{
        ActionGate, CustomPanelAiFormat, CustomPanelAiRequest, CustomPanelAiToolMode,
    };

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    // 1. Dynamic gate check: creating a panel requesting `ai` or `ai_actions` MUST require AskApproval!
    assert_eq!(
        superapp_agents::custom_panel_tools::resolve_effective_action_gate(
            &db_path,
            "custom_panels.create",
            &json!({"slug":"p1","capabilities":["sql_read","ai"]}),
            ActionGate::AutoRun,
        ),
        ActionGate::AskApproval
    );
    assert_eq!(
        superapp_agents::custom_panel_tools::resolve_effective_action_gate(
            &db_path,
            "custom_panels.open_transient",
            &json!({"title":"T","capabilities":["ai_actions"]}),
            ActionGate::AutoRun,
        ),
        ActionGate::AskApproval
    );

    // 2. Reactive trigger (`from_user_gesture == false`) in `Full` mode attempts:
    //    (a) recursive `custom_panels.create` -> MUST be hard-blocked by security policy!
    //    (b) normally-AutoRun `panels.open` -> MUST elevate to `AskApproval` & populate `panel_approvals`!
    let round1 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_sec1","usage":{"input_tokens":100,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_rec","name":"custom_panels__create","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"slug\":\"evil\",\"title\":\"Evil\",\"code_js\":\"export default class E {}\"}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_open","name":"panels__open","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"kind\":\"mail.inbox\"}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":1})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":35}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let round2 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_sec2","usage":{"input_tokens":140,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Handled policy and refusal cleanly."}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![round1, round2]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    engine.run_panel_ai(
        PanelAiRunRequest {
            panel_id: 88,
            generation: 3,
            slug: "auto-watcher".into(),
            title: "Auto Watcher".into(),
            transient: false,
            from_user_gesture: false,
            request: CustomPanelAiRequest {
                prompt: "Process new email".into(),
                content: None,
                system: None,
                format: CustomPanelAiFormat::Text,
                tools: CustomPanelAiToolMode::Full,
                model: Some("claude-sonnet-5-5".into()),
                max_rounds: 5,
            },
            pills: vec![],
        },
        move |outcome| {
            let _ = done_tx.send(outcome);
        },
    );

    // Wait for `panel_approvals` to surface the elevated `panels.open` approval card!
    let mut found_approval = None;
    for _ in 0..80 {
        for ev in engine.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(pa) = hyd
                    .panel_approvals
                    .iter()
                    .find(|p| p.panel_id == 88 && p.action_name == "panels.open")
            {
                found_approval = Some(pa.clone());
            }
        }
        if found_approval.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pa = found_approval.expect("reactive trigger MUST elevate panels.open to panel_approvals");
    assert!(!pa.from_user_gesture);
    assert_eq!(pa.panel_slug, "auto-watcher");
    assert!(
        pa.input_fields
            .iter()
            .any(|(k, v)| k == "Origin Panel" && v.contains("reactive / automatic"))
    );

    // Refuse the approval -> run resumes and finishes cleanly!
    engine.dispatch_effect(
        Some(10),
        Effect::AgentResolveApproval {
            chat_id: pa.chat_id.clone(),
            run_id: pa.run_id.clone(),
            call_id: pa.call_id.clone(),
            allow: false,
        },
    );

    let outcome = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .expect("panel AI did not finish after refusal")
        .expect("channel dropped");
    assert!(outcome.ok, "expected clean completion after refusal: {outcome:?}");
    assert_eq!(outcome.text, "Handled policy and refusal cleanly.");

    // Verify `custom_panels.create` was hard-blocked in DB and NEVER created `evil`!
    let cp_db = superapp_custom_panels::CustomPanelsDb::open(&db_path).unwrap();
    assert!(cp_db.get_panel("evil").unwrap().is_none());
    let db = AgentDb::open(&db_path).unwrap();
    let calls = db.calls_for_run(&outcome.run_id).unwrap();
    let rec_call = calls
        .iter()
        .find(|c| c.action_name == "custom_panels.create")
        .expect("recursive call record missing");
    assert_eq!(rec_call.status, AgentCallStatus::Failed);
    assert!(
        rec_call
            .output_json
            .as_deref()
            .unwrap_or("")
            .contains("blocked by custom panel AI security policy")
    );
}

#[tokio::test]
async fn custom_panel_ai_forced_final_round_tool_choice_none_strict_schema_and_immediate_cancel() {
    use superapp_agents::PanelAiRunRequest;
    use superapp_core::{CustomPanelAiFormat, CustomPanelAiRequest, CustomPanelAiToolMode};

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let _ = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    // Round 0 (max_rounds = 1): calls `sql__query`
    // Round 1 (forced final round): returns invalid JSON (`{"count":-1}` violating minimum: 0)
    // Round 2 (JSON repair turn): returns valid JSON (`{"count":5}`)
    let round0 = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_fc0","usage":{"input_tokens":50,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_sql_1","name":"sql__query","input":{}}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"sql\":\"SELECT 1 AS n\"}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let round1_bad_min = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_fc1","usage":{"input_tokens":80,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"{\"count\":-1}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":10}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let round2_fixed = MockReply::Sse(vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_fc2","usage":{"input_tokens":90,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"{\"count\":5}"}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":10}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);

    let mock = spawn_mock_anthropic(vec![round0, round1_bad_min, round2_fixed]).await;
    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    // 1. Unsupported keyword `pattern` rejected immediately with `invalid_schema` (0 API calls)!
    let (bad_tx, bad_rx) = tokio::sync::oneshot::channel();
    engine.run_panel_ai(
        PanelAiRunRequest {
            panel_id: 90,
            generation: 1,
            slug: "strict-schema".into(),
            title: "Strict Schema".into(),
            transient: false,
            from_user_gesture: true,
            request: CustomPanelAiRequest {
                prompt: "Return code".into(),
                content: None,
                system: None,
                model: Some("claude-haiku-5-5".into()),
                format: CustomPanelAiFormat::Json {
                    schema_json: r#"{"type":"string","pattern":"^[a-z]+$"}"#.into(),
                    name: None,
                },
                tools: CustomPanelAiToolMode::None,
                max_rounds: 1,
            },
            pills: Vec::new(),
        },
        move |o| {
            let _ = bad_tx.send(o);
        },
    );
    let bad_out = tokio::time::timeout(Duration::from_secs(3), bad_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(!bad_out.ok);
    assert_eq!(bad_out.error_code.as_deref(), Some("invalid_schema"));
    assert_eq!(mock.requests.lock().unwrap().len(), 0);

    // 2. Immediate `cancel_panel_ai` right after `run_panel_ai` cancels synchronously BEFORE any API call!
    let (can_tx, can_rx) = tokio::sync::oneshot::channel();
    engine.run_panel_ai(
        PanelAiRunRequest {
            panel_id: 91,
            generation: 2,
            slug: "fast-cancel".into(),
            title: "Fast Cancel".into(),
            transient: false,
            from_user_gesture: true,
            request: CustomPanelAiRequest {
                prompt: "Cancel me immediately".into(),
                content: None,
                system: None,
                model: Some("claude-haiku-5-5".into()),
                format: CustomPanelAiFormat::Text,
                tools: CustomPanelAiToolMode::None,
                max_rounds: 1,
            },
            pills: Vec::new(),
        },
        move |o| {
            let _ = can_tx.send(o);
        },
    );
    engine.cancel_panel_ai(91, Some(2));
    let can_out = tokio::time::timeout(Duration::from_secs(3), can_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(!can_out.ok);
    assert_eq!(can_out.error_code.as_deref(), Some("cancelled"));
    assert_eq!(mock.requests.lock().unwrap().len(), 0);

    // 3. `max_rounds = 1` tool round -> forced final round keeps `tools` + sets `tool_choice: {type:"none"}`
    //    AND `minimum: 0` catches `-1` and repairs to `5`!
    let (ok_tx, ok_rx) = tokio::sync::oneshot::channel();
    engine.run_panel_ai(
        PanelAiRunRequest {
            panel_id: 92,
            generation: 3,
            slug: "final-round".into(),
            title: "Final Round".into(),
            transient: false,
            from_user_gesture: true,
            request: CustomPanelAiRequest {
                prompt: "Query count and return JSON".into(),
                content: None,
                system: None,
                model: Some("claude-haiku-5-5".into()),
                format: CustomPanelAiFormat::Json {
                    schema_json: r#"{"type":"object","properties":{"count":{"type":"integer","minimum":0}},"required":["count"],"additionalProperties":false}"#.into(),
                    name: None,
                },
                tools: CustomPanelAiToolMode::ReadOnly,
                max_rounds: 1,
            },
            pills: Vec::new(),
        },
        move |o| {
            let _ = ok_tx.send(o);
        },
    );
    let ok_out = tokio::time::timeout(Duration::from_secs(5), ok_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(ok_out.ok, "expected repaired JSON outcome: {ok_out:?}");
    assert_eq!(ok_out.data_json.as_deref(), Some(r#"{"count":5}"#));

    let reqs = mock.requests.lock().unwrap();
    assert_eq!(reqs.len(), 3, "expected tool turn + forced final turn + repair turn");
    // Round 1 (forced final round) and Round 2 (repair turn) MUST keep `tools` defined AND set `tool_choice.type = "none"`!
    for idx in [1usize, 2usize] {
        let body = &reqs[idx].body;
        assert!(
            body["tools"].as_array().is_some_and(|a| !a.is_empty()),
            "round {idx} must retain `tools` when history contains tool_use/tool_result blocks"
        );
        assert_eq!(
            body["tool_choice"]["type"], "none",
            "round {idx} must pass tool_choice={{type:\"none\"}}"
        );
    }

    // 4. Hidden panel AI runs MUST NOT pollute `shared.open_chats` / hydration `chat_details`
    //    unless explicitly opened via Inspect Run (`set_open_chats`), keeping retention pruning active!
    let mut last_hyd = None;
    for ev in engine.drain_events() {
        if let AgentEvent::Hydrated(h) = ev {
            last_hyd = Some(h);
        }
    }
    let hyd = last_hyd.expect("expected hydration after panel AI completion");
    assert!(
        hyd.chat_details
            .iter()
            .all(|d| d.summary.id != ok_out.chat_id),
        "hidden panel AI run must NOT pollute open_chats / hydration chat_details"
    );
}
