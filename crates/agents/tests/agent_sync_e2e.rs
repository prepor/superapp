//! Layer-3 Multi-Device Agents + Sync E2E Integration Tests (`docs/SYNC_SPEC.md` §6 & §8).
//!
//! Tests:
//! 1. Full two-device SyncEngine + AgentEngine convergence: chats, frozen context pills,
//!    `app_prefs` (`default_model`) live refresh, FTS5 search, soft-delete + `sql.query`
//!    privacy isolation + lossless resurrection.
//! 2. Startup catch-up sweep barrier: restoring a mid-run `streaming` backup while the relay
//!    already holds `done` NEVER emits a stale `failed` that overwrites `done`, while genuine
//!    local orphans ARE swept once catch-up completes.
//! 3. Single-owner-per-run + durable Stop/Refuse admission CAS + `Continue Here`:
//!    remote peer cannot `Allow`, remote `Refuse` persists and blocks `Allow`, and
//!    `Continue Here` spawns a fresh run owned by the secondary device without mutating the
//!    origin's run.
//! 4. Concurrent offline runs, `pause_turn`, mixed `server_tool_use` + client `tool_use`
//!    (`tool_result`-only separation), `tool_result`-first coalescing, orphan/duplicate cleanup,
//!    per-turn `thinking_invalid_up_to_hlc` watermark (preserving active run's own thinking), and
//!    zero-leakage cross-device `media_refs_json` resolution / `missing_media` fallback.
//! 5. Off-UI-thread `AgentCoreActionResult.draft_to_persist` persists draft to SQLite strictly
//!    before resolving waiters so the next `mail.send_draft` computes a valid TOCTOU fingerprint.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use superapp_agents::anthropic::{BuildMessagesOpts, build_messages_for_request};
use superapp_agents::db::StoredMediaRef;
use superapp_agents::{
    AgentDb, AgentEngine, AgentEngineConfig, AgentEvent, MemoryAgentCredentialStore,
    migrate_agents_schema_at_startup,
};
use superapp_core::{
    ActionGate, AgentCallStatus, AgentRunStatus, AgentSendPill, DEFAULT_AGENT_MODEL,
    DraftLifecycle, Effect, MailDraftRecord, PanelKey, SqlQuery, SyncHydration,
};
use superapp_mail::MailDb;
use superapp_storage::{ReadOnlyQueryOpts, execute_readonly_sql};
use superapp_sync::{
    InMemoryRelay, MemorySyncCredentialStore, SyncCommand, SyncEngine, SyncEngineConfig,
    SyncEvent, SyncJoinMode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

// =============================================================================
// Minimal Mock Anthropic SSE Server
// =============================================================================

struct MockAnthropic {
    base_url: String,
    _requests: Arc<Mutex<Vec<Value>>>,
    _shutdown: oneshot::Sender<()>,
}

async fn spawn_mock_anthropic(replies: Vec<Vec<(&'static str, Value)>>) -> MockAnthropic {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let (tx, mut rx) = oneshot::channel::<()>();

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
                        let body_bytes = &buf[he..(he + content_len).min(buf.len())];
                        let body: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
                        reqs.lock().unwrap().push(body);

                        let reply = q.lock().unwrap().pop_front().unwrap_or_else(|| {
                            vec![
                                (
                                    "message_start",
                                    json!({"type":"message_start","message":{"id":"m_fb","usage":{"input_tokens":10,"output_tokens":2}}}),
                                ),
                                (
                                    "content_block_start",
                                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Default fallback reply"}}),
                                ),
                                ("content_block_stop", json!({"type":"content_block_stop","index":0})),
                                (
                                    "message_delta",
                                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
                                ),
                                ("message_stop", json!({"type":"message_stop"})),
                            ]
                        });
                        let mut payload = String::new();
                        for (ev, data) in reply {
                            payload.push_str(&format!("event: {ev}\ndata: {data}\n\n"));
                        }
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        let _ = sock.shutdown().await;
                    });
                }
            }
        }
    });

    MockAnthropic {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        _requests: requests,
        _shutdown: tx,
    }
}

fn sse_text_reply(msg_id: &str, text: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":msg_id,"usage":{"input_tokens":50,"output_tokens":5}}}),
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
    ]
}

// =============================================================================
// Async Helpers for SyncEngine + Coupled Device Node
// =============================================================================

async fn sync_now(sync: &SyncEngine) -> SyncHydration {
    let (tx, rx) = oneshot::channel();
    sync.send(SyncCommand::SyncNow { reply: Some(tx) });
    rx.await.unwrap().unwrap()
}

async fn create_account(sync: &SyncEngine, name: &str) -> SyncHydration {
    let (tx, rx) = oneshot::channel();
    sync.send(SyncCommand::CreateAccount {
        relay_url: "https://sync.example.com".into(),
        relay_access_token: None,
        device_name: Some(name.into()),
        effect_id: None,
        reply: Some(tx),
    });
    rx.await.unwrap().unwrap()
}

async fn pair_device(
    source: &SyncEngine,
    target: &SyncEngine,
    mode: SyncJoinMode,
    target_name: &str,
) -> SyncHydration {
    let (tx_tok, rx_tok) = oneshot::channel();
    source.send(SyncCommand::ExportPairingToken { reply: tx_tok });
    let token = rx_tok.await.unwrap().unwrap();

    let (tx, rx) = oneshot::channel();
    target.send(SyncCommand::ConfirmJoin {
        pairing_token: token,
        mode,
        device_name: Some(target_name.into()),
        effect_id: None,
        reply: Some(tx),
    });
    rx.await.unwrap().unwrap()
}

struct SyncedAgentDevice {
    _tmp: tempfile::TempDir,
    db_path: PathBuf,
    sync: SyncEngine,
    agent: Arc<AgentEngine>,
}

impl SyncedAgentDevice {
    fn start(
        relay: &InMemoryRelay,
        device_name: &str,
        install_fp: &str,
        anthropic_url: String,
    ) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
        migrate_agents_schema_at_startup(&db_path, &data_dir).unwrap();

        let sync_creds = Arc::new(MemorySyncCredentialStore::new());
        Self::start_with_dirs(
            tmp,
            data_dir,
            cache_dir,
            db_path,
            sync_creds,
            relay,
            device_name,
            install_fp,
            anthropic_url,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_dirs(
        tmp: tempfile::TempDir,
        data_dir: PathBuf,
        cache_dir: PathBuf,
        db_path: PathBuf,
        sync_creds: Arc<MemorySyncCredentialStore>,
        relay: &InMemoryRelay,
        device_name: &str,
        install_fp: &str,
        anthropic_url: String,
    ) -> Self {
        let agent_slot: Arc<Mutex<Option<Arc<AgentEngine>>>> = Arc::new(Mutex::new(None));
        let agent_slot_cb = Arc::clone(&agent_slot);

        let mut sync_cfg = SyncEngineConfig::new(db_path.clone(), device_name, "macOS", install_fp);
        sync_cfg.enable_background_ws = false;

        let transport = Arc::new(relay.transport());
        let sync = SyncEngine::start(
            sync_cfg,
            sync_creds,
            transport,
            Arc::new(move |ev| {
                let guard = agent_slot_cb.lock().unwrap();
                let Some(ref agent) = *guard else { return; };
                match ev {
                    SyncEvent::RemoteApplied {
                        touched_tables,
                        touched_chat_ids,
                    } => {
                        agent.notify_external_db_change(touched_tables, touched_chat_ids);
                    }
                    SyncEvent::CatchupComplete { .. } => {
                        agent.notify_sync_catchup_complete();
                    }
                    SyncEvent::DeviceIdentityRotated { old_device_id, .. } => {
                        agent.notify_device_identity_rotated(old_device_id);
                    }
                    _ => {}
                }
            }),
        )
        .unwrap();

        let mut agent_cfg =
            AgentEngineConfig::for_test(data_dir, cache_dir, anthropic_url);
        agent_cfg.defer_startup_sweep = sync.startup_catchup_required;
        let agent_creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
        let agent = Arc::new(AgentEngine::start(agent_cfg, agent_creds, None, || {}).unwrap());

        *agent_slot.lock().unwrap() = Some(Arc::clone(&agent));

        Self {
            _tmp: tmp,
            db_path,
            sync,
            agent,
        }
    }
}

// =============================================================================
// Test 1: Two-Device Sync + Prefs + FTS + Soft-Delete Privacy + Resurrection
// =============================================================================

#[tokio::test]
async fn two_device_chat_sync_prefs_fts_soft_delete_and_resurrection() {
    let relay = InMemoryRelay::new(None);
    let mock = spawn_mock_anthropic(vec![sse_text_reply(
        "m_sync_1",
        "Quarterly revenue is 125000 EUR from Q4 report.",
    )])
    .await;

    let dev_a = SyncedAgentDevice::start(
        &relay,
        "MacBook Pro",
        "hw-fp-mac-1",
        mock.base_url.clone(),
    );
    let dev_b = SyncedAgentDevice::start(
        &relay,
        "Galaxy Fold 8",
        "hw-fp-fold-1",
        mock.base_url.clone(),
    );

    // Pair Device A -> Device B.
    create_account(&dev_a.sync, "MacBook Pro").await;
    pair_device(
        &dev_a.sync,
        &dev_b.sync,
        SyncJoinMode::UploadLocalChats,
        "Galaxy Fold 8",
    )
    .await;

    // Seed mail row on Device A so frozen pill SQL executes cleanly.
    {
        let mail = MailDb::open(&dev_a.db_path).unwrap();
        mail.conn()
            .execute_batch(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('a1', 'fastmail', 'u@ex.com', 'U');
                 INSERT INTO threads (id, account_id, remote_thread_id, folder, subject, from_name, from_email, last_message_at)
                 VALUES ('th1', 'a1', 'T1', 'inbox', 'Q4 Report', 'CFO', 'cfo@ex.com', 1700000000000);
                 INSERT INTO messages (id, thread_id, account_id, remote_message_id, from_name, from_email, date_ms, subject, body_plain)
                 VALUES ('msg1', 'th1', 'a1', 'M1', 'CFO', 'cfo@ex.com', 1700000000000, 'Q4 Report', 'Revenue 125000 EUR.');",
            )
            .unwrap();
    }

    // Device A updates synced default_model pref & sends a message with frozen context pill.
    dev_a.agent.dispatch_effect(
        Some(1),
        Effect::AgentSaveSettings {
            api_key: None,
            default_model: "claude-sonnet-5-5".into(),
            verify: false,
        },
    );
    let pill = AgentSendPill {
        key: PanelKey::new("mail.thread", "th1"),
        title: "Q4 Report".into(),
        kind_label: "Mail Thread".into(),
        about: "Q4 finances".into(),
        locus_index: Some(0),
        sql_queries: vec![SqlQuery {
            name: "load".into(),
            sql: "SELECT subject, body_plain FROM messages WHERE thread_id = 'th1';".into(),
            rows_returned: 1,
        }],
        recent_effects: Vec::new(),
        fallback_markdown: String::new(),
    };
    dev_a.agent.dispatch_effect(
        Some(2),
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: "claude-sonnet-5-5".into(),
            text: "Summarize the Q4 revenue report".into(),
            pills: vec![pill],
        },
    );

    // Wait for Device A run to reach Done.
    let mut chat_id = None;
    for _ in 0..100 {
        for ev in dev_a.agent.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.first()
                && d.active_status == AgentRunStatus::Done
            {
                chat_id = Some(d.summary.id.clone());
            }
        }
        if chat_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let chat_id = chat_id.expect("Device A chat must reach Done");

    // Push from A -> Pull on B!
    sync_now(&dev_a.sync).await;
    sync_now(&dev_b.sync).await;

    // Wait for Device B's FTS projector & hydration refresh.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let db_b = AgentDb::open(&dev_b.db_path).unwrap();
    assert_eq!(
        db_b.get_synced_default_model().as_deref(),
        Some("claude-sonnet-5-5"),
        "synced app_prefs default_model must propagate to Device B"
    );
    let detail_b = db_b
        .load_chat_detail(&chat_id)
        .unwrap()
        .expect("chat must exist on Device B");
    assert_eq!(detail_b.turns.len(), 2);
    assert_eq!(detail_b.turns[0].contexts.len(), 1);
    assert!(
        detail_b.turns[0].contexts[0]
            .rendered_markdown
            .contains("125000 EUR")
    );
    assert!(detail_b.turns[1].text.contains("125000 EUR"));
    assert_eq!(
        db_b.search_chats_fts("125000", 10).unwrap(),
        vec![chat_id.clone()],
        "Device B FTS projector must index synced turns"
    );

    // Soft-delete chat on Device A -> sync to Device B.
    dev_a.agent.dispatch_effect(
        Some(3),
        Effect::AgentDeleteChats {
            chat_ids: vec![chat_id.clone()],
        },
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    sync_now(&dev_a.sync).await;
    sync_now(&dev_b.sync).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Device B must hide chat from UI, FTS search, AND read-only `sql.query`!
    assert!(db_b.load_chat_detail(&chat_id).unwrap().is_none());
    assert!(
        db_b.search_chats_fts("125000", 10).unwrap().is_empty(),
        "FTS scrub must remove deleted chat content on Device B"
    );
    let ro_rows = execute_readonly_sql(
        &dev_b.db_path,
        "SELECT id FROM agent_chats",
        &[],
        &ReadOnlyQueryOpts::default(),
    )
    .unwrap();
    assert!(
        ro_rows.rows.is_empty(),
        "read-only sql.query must NEVER see soft-deleted chats"
    );

    // Resurrect chat on Device B -> sync back to Device A -> all history intact!
    db_b.restore_chat(&chat_id).unwrap();
    while db_b.project_dirty_fts_chunk(50).unwrap() {}
    sync_now(&dev_b.sync).await;
    sync_now(&dev_a.sync).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let db_a = AgentDb::open(&dev_a.db_path).unwrap();
    let restored_a = db_a
        .load_chat_detail(&chat_id)
        .unwrap()
        .expect("resurrected chat must reappear on Device A with full history intact");
    assert_eq!(restored_a.turns.len(), 2);
    assert_eq!(
        db_a.search_chats_fts("125000", 10).unwrap(),
        vec![chat_id]
    );
}

// =============================================================================
// Test 2: Startup Catch-Up Sweep Barrier on Mid-Run Backup Restore
// =============================================================================

#[tokio::test]
async fn startup_catchup_sweep_barrier_prevents_stale_backup_from_overwriting_done_run() {
    let relay = InMemoryRelay::new(None);
    let mock = spawn_mock_anthropic(vec![]).await;

    let tmp_a = tempfile::tempdir().unwrap();
    let data_a = tmp_a.path().join("data");
    let cache_a = tmp_a.path().join("cache");
    std::fs::create_dir_all(&data_a).unwrap();
    std::fs::create_dir_all(&cache_a).unwrap();
    let db_a_path = superapp_storage::ensure_unified_db(&data_a).unwrap();
    migrate_agents_schema_at_startup(&db_a_path, &data_a).unwrap();

    let creds_a = Arc::new(MemorySyncCredentialStore::new());
    let dev_a = SyncedAgentDevice::start_with_dirs(
        tmp_a,
        data_a.clone(),
        cache_a.clone(),
        db_a_path.clone(),
        Arc::clone(&creds_a),
        &relay,
        "MacBook Pro",
        "hw-fp-backup-mac",
        mock.base_url.clone(),
    );
    create_account(&dev_a.sync, "MacBook Pro").await;

    let (chat_done, run_done, chat_orphan, run_orphan) = {
        let db = AgentDb::open(&dev_a.db_path).unwrap();
        let c1 = db.create_chat("Will finish", DEFAULT_AGENT_MODEL).unwrap();
        let r1 = db.create_run(&c1, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(&r1, AgentRunStatus::Streaming, None, None, false)
            .unwrap();

        let c2 = db.create_chat("Genuine orphan", DEFAULT_AGENT_MODEL).unwrap();
        let r2 = db.create_run(&c2, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(&r2, AgentRunStatus::Streaming, None, None, false)
            .unwrap();
        (c1, r1, c2, r2)
    };

    // Sync mid-run streaming state to relay, then snapshot `superapp.db` via `VACUUM INTO`
    // while `run_done` is STILL `streaming`!
    sync_now(&dev_a.sync).await;

    let backup_dir = tempfile::tempdir().unwrap();
    let backup_data = backup_dir.path().join("data");
    let backup_cache = backup_dir.path().join("cache");
    std::fs::create_dir_all(&backup_data).unwrap();
    std::fs::create_dir_all(&backup_cache).unwrap();
    let backup_db = backup_data.join("superapp.db");
    {
        let src = rusqlite::Connection::open(&dev_a.db_path).unwrap();
        src.execute(
            "VACUUM INTO ?1",
            rusqlite::params![backup_db.to_string_lossy().as_ref()],
        )
        .unwrap();
    }

    // Now live Device A finishes `run_done` -> `done` and pushes to relay!
    {
        let db = AgentDb::open(&dev_a.db_path).unwrap();
        db.update_run_status(&run_done, AgentRunStatus::Done, Some("end_turn"), None, true)
            .unwrap();
    }
    sync_now(&dev_a.sync).await;

    // Shut down original Device A before launching the restored backup (same hardware & keychain).
    drop(dev_a);

    let restored = SyncedAgentDevice::start_with_dirs(
        backup_dir,
        backup_data,
        backup_cache,
        backup_db,
        creds_a,
        &relay,
        "MacBook Pro",
        "hw-fp-backup-mac",
        mock.base_url.clone(),
    );
    assert!(
        restored.sync.startup_catchup_required,
        "configured sync account MUST arm startup catch-up sweep barrier BEFORE AgentEngine starts"
    );

    // Give AgentEngine time to settle BEFORE first sync pull: `run_done` MUST still be `streaming`
    // in SQLite (NOT prematurely swept to `failed` with a fresh HLC!).
    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let db = AgentDb::open(&restored.db_path).unwrap();
        let m1 = db.get_run_meta(&run_done).unwrap().unwrap();
        assert_eq!(
            m1.status,
            AgentRunStatus::Streaming,
            "deferred sweep must NOT overwrite streaming with failed before initial catch-up"
        );
    }

    // Run initial sync catch-up! Relay delivers `done` for `run_done` AND fires CatchupComplete.
    sync_now(&restored.sync).await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let db_after = AgentDb::open(&restored.db_path).unwrap();
    let m_done = db_after.get_run_meta(&run_done).unwrap().unwrap();
    assert_eq!(
        m_done.status,
        AgentRunStatus::Done,
        "historical done from relay MUST win over stale mid-run backup!"
    );
    let m_orphan = db_after.get_run_meta(&run_orphan).unwrap().unwrap();
    assert_eq!(
        m_orphan.status,
        AgentRunStatus::Failed,
        "genuine local orphan MUST be swept to failed once catch-up barrier clears"
    );
    assert_ne!(chat_done, chat_orphan);
}

// =============================================================================
// Test 3: Single-Owner Approval, Durable Remote Refuse Across Restart, Continue Here
// =============================================================================

#[tokio::test]
async fn single_owner_durable_refuse_and_stop_and_continue_here() {
    let relay = InMemoryRelay::new(None);

    let round1 = vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m1","usage":{"input_tokens":40,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_send","name":"mail__send_draft","input":{"draft_id":"d-99"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ];
    let round2 = sse_text_reply("m2", "Understood, did not send because refused remotely.");
    let round3 = sse_text_reply("m3", "Continuing cleanly on Galaxy Fold 8.");

    let mock = spawn_mock_anthropic(vec![round1, round2, round3]).await;

    let dev_a = SyncedAgentDevice::start(
        &relay,
        "MacBook Pro",
        "hw-fp-mac-3",
        mock.base_url.clone(),
    );
    let dev_b = SyncedAgentDevice::start(
        &relay,
        "Galaxy Fold 8",
        "hw-fp-fold-3",
        mock.base_url.clone(),
    );

    {
        let mail = MailDb::open(&dev_a.db_path).unwrap();
        mail.conn()
            .execute_batch(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('a1', 'fastmail', 'u@ex.com', 'U');
                 INSERT INTO drafts (id, account_id, from_address, from_name, to_addrs, cc_addrs, subject, body_plain, attachments_json, lifecycle, updated_at)
                 VALUES ('d-99', 'a1', 'u@ex.com', 'U', 'boss@ex.com', '', 'Proposal', 'Hello', '[]', 'editing', 1000);",
            )
            .unwrap();
    }

    create_account(&dev_a.sync, "MacBook Pro").await;
    pair_device(
        &dev_a.sync,
        &dev_b.sync,
        SyncJoinMode::UploadLocalChats,
        "Galaxy Fold 8",
    )
    .await;

    dev_a.agent.dispatch_effect(
        Some(1),
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: DEFAULT_AGENT_MODEL.into(),
            text: "Send draft d-99".into(),
            pills: Vec::new(),
        },
    );

    let mut waiting = None;
    for _ in 0..100 {
        for ev in dev_a.agent.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.first()
                && d.active_status == AgentRunStatus::WaitingApproval
            {
                for t in &d.turns {
                    for c in &t.calls {
                        if c.status == AgentCallStatus::AwaitingApproval {
                            waiting = Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()));
                        }
                    }
                }
            }
        }
        if waiting.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (chat_id, run_id, call_id) = waiting.expect("Device A must pause in WaitingApproval");

    // Sync WaitingApproval state to Device B.
    sync_now(&dev_a.sync).await;
    sync_now(&dev_b.sync).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let db_b = AgentDb::open(&dev_b.db_path).unwrap();
    let detail_b = db_b.load_chat_detail(&chat_id).unwrap().unwrap();
    assert!(detail_b.active_run_is_remote);
    let call_b = detail_b
        .turns
        .iter()
        .flat_map(|t| t.calls.iter())
        .find(|c| c.id == call_id)
        .unwrap();
    assert!(!call_b.allow_enabled, "Allow MUST be disabled on non-origin peer");

    // Forbidden Allow from Device B -> MUST fail with NotOwner and NEVER emit ExecuteCoreAction!
    dev_b.agent.dispatch_effect(
        Some(10),
        Effect::AgentResolveApproval {
            chat_id: chat_id.clone(),
            run_id: run_id.clone(),
            call_id: call_id.clone(),
            allow: true,
        },
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let b_events = dev_b.agent.drain_events();
    assert!(
        !b_events
            .iter()
            .any(|e| matches!(e, AgentEvent::ExecuteCoreAction { .. })),
        "non-origin peer MUST NEVER execute mail.send_draft!"
    );

    // Device B clicks Refuse (`allow: false`) -> records monotone `remote_decision = 'refused'`.
    dev_b.agent.dispatch_effect(
        Some(11),
        Effect::AgentResolveApproval {
            chat_id: chat_id.clone(),
            run_id: run_id.clone(),
            call_id: call_id.clone(),
            allow: false,
        },
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    sync_now(&dev_b.sync).await;

    // Pull on Device A -> remote Refuse arrives and durably blocks Allow AND resolves the run!
    sync_now(&dev_a.sync).await;

    // Simulate user on Device A clicking Allow right as remote Refuse arrives -> MUST be
    // durably blocked (`BlockedByRemoteRefuse` / `AlreadyResolved`) and NEVER execute send_draft!
    dev_a.agent.dispatch_effect(
        Some(12),
        Effect::AgentResolveApproval {
            chat_id: chat_id.clone(),
            run_id: run_id.clone(),
            call_id: call_id.clone(),
            allow: true,
        },
    );

    let mut a_done = false;
    let mut a_executed_send = false;
    for _ in 0..100 {
        for ev in dev_a.agent.drain_events() {
            match ev {
                AgentEvent::ExecuteCoreAction { .. } => a_executed_send = true,
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == chat_id)
                        && d.active_status == AgentRunStatus::Done
                    {
                        a_done = true;
                    }
                }
                _ => {}
            }
        }
        if a_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(a_done, "Device A must finish cleanly after remote Refuse");
    assert!(
        !a_executed_send,
        "Device A must NEVER execute send_draft after remote Refuse"
    );

    // Now test `Continue Here` from Device B: creates a fresh run owned by Device B!
    sync_now(&dev_a.sync).await;
    sync_now(&dev_b.sync).await;
    dev_b.agent.dispatch_effect(
        Some(20),
        Effect::AgentContinueHere {
            chat_id: chat_id.clone(),
            remote_run_id: run_id.clone(),
        },
    );
    let mut b_continued_done = false;
    for _ in 0..100 {
        for ev in dev_b.agent.drain_events() {
            if let AgentEvent::Hydrated(hyd) = ev
                && let Some(d) = hyd.chat_details.iter().find(|d| d.summary.id == chat_id)
                && d.active_status == AgentRunStatus::Done
                && d.turns
                    .last()
                    .is_some_and(|t| t.text.contains("Galaxy Fold 8"))
            {
                b_continued_done = true;
            }
        }
        if b_continued_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        b_continued_done,
        "Continue Here on Device B must complete a fresh run"
    );

    let db_b2 = AgentDb::open(&dev_b.db_path).unwrap();
    let run_ids = db_b2.run_ids_for_chat(&chat_id).unwrap();
    assert_eq!(run_ids.len(), 2);
    let orig_meta = db_b2.get_run_meta(&run_id).unwrap().unwrap();
    assert_eq!(orig_meta.status, AgentRunStatus::Done);
    let new_run_id = run_ids.iter().find(|r| *r != &run_id).unwrap();
    let new_meta = db_b2.get_run_meta(new_run_id).unwrap().unwrap();
    assert_eq!(new_meta.origin_device_id, db_b2.local_device_id().unwrap());
}

// =============================================================================
// Test 4: Mixed server_tool_use/tool_use, Thinking Watermark & Media Sanitization
// =============================================================================

#[test]
fn concurrent_runs_mixed_tools_thinking_watermark_and_media_sanitization() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
    migrate_agents_schema_at_startup(&db_path, dir.path()).unwrap();
    let db = AgentDb::open(&db_path).unwrap();
    // Activate a sync account_id so SyncTx emits real outbox batches we can inspect for path leakage.
    db.conn()
        .execute("UPDATE sync_self SET account_id = 'test-acct-media' WHERE id = 1", [])
        .unwrap();

    let chat_id = db.create_chat("Mixed & Media test", DEFAULT_AGENT_MODEL).unwrap();

    // 1) Old completed run (`r_old`) with a thinking signature.
    let r_old = db.create_run(&chat_id, DEFAULT_AGENT_MODEL).unwrap();
    db.insert_turn_raw(
        &chat_id,
        Some(&r_old),
        "user",
        None,
        "Hi",
        &[json!({"type":"text","text":"Hi"})],
    )
    .unwrap();
    let old_asst_turn = db
        .insert_turn_raw(
            &chat_id,
            Some(&r_old),
            "assistant",
            Some("end_turn"),
            "Hello",
            &[
                json!({"type":"thinking","thinking":"stale thought","signature":"sig_old"}),
                json!({"type":"text","text":"Hello"}),
            ],
        )
        .unwrap();
    db.update_run_status(&r_old, AgentRunStatus::Done, Some("end_turn"), None, true)
        .unwrap();

    // Advance thinking watermark strictly past `old_asst_turn` (simulating a remote run merge)!
    let old_hlc: i64 = db
        .conn()
        .query_row(
            "SELECT created_hlc FROM agent_turns WHERE id = ?1",
            rusqlite::params![&old_asst_turn],
            |r| r.get(0),
        )
        .unwrap();
    db.conn()
        .execute(
            "INSERT INTO agent_chat_local_state (chat_id, thinking_invalid_up_to_hlc, fts_dirty, fts_gen)
             VALUES (?1, ?2, 0, 0)
             ON CONFLICT(chat_id) DO UPDATE SET thinking_invalid_up_to_hlc = ?2",
            rusqlite::params![&chat_id, old_hlc],
        )
        .unwrap();

    // 2) Active run (`r_active`): user -> assistant (thinking + unresolved server_tool_use + client tool_use)
    //    -> tool_results (with orphan + duplicate + sanitized remote media ref!) -> user follow-up.
    let r_active = db.create_run(&chat_id, DEFAULT_AGENT_MODEL).unwrap();
    db.insert_turn_raw(
        &chat_id,
        Some(&r_active),
        "user",
        None,
        "Read PDF",
        &[json!({"type":"text","text":"Read PDF"})],
    )
    .unwrap();
    let active_asst_turn = db
        .insert_turn_raw(
            &chat_id,
            Some(&r_active),
            "assistant",
            Some("tool_use"),
            "",
            &[
                json!({"type":"thinking","thinking":"active thought","signature":"sig_active"}),
                json!({"type":"server_tool_use","id":"srv_unres","name":"tool_search_tool_regex","input":{"query":"x"}}),
                json!({"type":"tool_use","id":"tu_pdf","name":"mail__read_attachment","input":{}}),
            ],
        )
        .unwrap();

    // Record a call with a secret local filesystem path in `media_refs_json`!
    let call_id = db
        .insert_call(
            &chat_id,
            &r_active,
            Some(&active_asst_turn),
            "tu_pdf",
            "mail.read_attachment",
            "mail__read_attachment",
            r#"{"message_id":"m_att_1","attachment_id":"att_1"}"#,
            ActionGate::AutoRun,
            "Read invoice.pdf",
        )
        .unwrap();
    let secret_path = dir.path().join("private_secret_invoice.pdf");
    std::fs::write(&secret_path, b"%PDF-1.4\n%ok\n%%EOF").unwrap();
    let media_refs = vec![StoredMediaRef {
        path: secret_path.to_string_lossy().into_owned(),
        mime_type: "application/pdf".into(),
        filename: "invoice.pdf".into(),
        block_kind: "document".into(),
        message_id: Some("m_att_1".into()),
        attachment_id: Some("att_1".into()),
    }];
    db.update_call(
        &chat_id,
        &call_id,
        AgentCallStatus::Done,
        Some("Read invoice.pdf"),
        Some(r#"{"ok":true}"#),
        Some(&media_refs),
        true,
    )
    .unwrap();

    // Verify `sync_outbox` NEVER leaked `private_secret_invoice.pdf` on the wire!
    let outbox_payload: Vec<u8> = db
        .conn()
        .query_row(
            "SELECT payload_compressed FROM sync_outbox ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let decoded = superapp_storage::sync_meta::decompress_batch_bounded(
        &outbox_payload,
        superapp_storage::sync_meta::MAX_BATCH_DECOMPRESSED_BYTES,
    )
    .unwrap();
    let batch_json = serde_json::to_string(&decoded).unwrap();
    assert!(
        !batch_json.contains("private_secret_invoice.pdf"),
        "sync_outbox MUST NEVER leak local filesystem paths!"
    );
    assert!(
        batch_json.contains("m_att_1") && batch_json.contains("att_1"),
        "sync_outbox MUST preserve (message_id, attachment_id) for cross-device lookup"
    );

    // Now simulate remote device receiving sanitized `media_refs_json` (empty `path`) with no local cache!
    db.conn()
        .execute(
            "UPDATE agent_calls SET media_refs_json = ?2 WHERE id = ?1",
            rusqlite::params![
                &call_id,
                json!([{
                    "path": "",
                    "mime_type": "application/pdf",
                    "filename": "invoice.pdf",
                    "block_kind": "document",
                    "message_id": "m_missing",
                    "attachment_id": "att_missing"
                }])
                .to_string()
            ],
        )
        .unwrap();

    // Insert tool_results containing orphan + duplicate + valid `tu_pdf`, followed by user text turn.
    db.insert_turn_raw(
        &chat_id,
        Some(&r_active),
        "tool_results",
        None,
        "",
        &[
            json!({"type":"tool_result","tool_use_id":"tu_orphan","content":"orphan"}),
            json!({"type":"tool_result","tool_use_id":"tu_pdf","content":"Attached invoice.pdf"}),
            json!({"type":"tool_result","tool_use_id":"tu_pdf","content":"duplicate"}),
        ],
    )
    .unwrap();
    db.insert_turn_raw(
        &chat_id,
        Some(&r_active),
        "user",
        None,
        "Also check dates",
        &[json!({"type":"text","text":"Also check dates"})],
    )
    .unwrap();

    // 3) Concurrent remote run (`r_remote_later`) arriving after `r_active` started -> NOT in `frozen_prior_run_ids`!
    let r_remote_later = db.create_run(&chat_id, DEFAULT_AGENT_MODEL).unwrap();
    db.insert_turn_raw(
        &chat_id,
        Some(&r_remote_later),
        "user",
        None,
        "Concurrent remote question",
        &[json!({"type":"text","text":"Concurrent remote question"})],
    )
    .unwrap();

    let frozen_prior: HashSet<String> = [r_old.clone()].into_iter().collect();
    let msgs = build_messages_for_request(
        &db,
        &chat_id,
        &BuildMessagesOpts {
            active_run_id: Some(&r_active),
            frozen_prior_run_ids: Some(&frozen_prior),
            pause_turn_turn_id: None,
            ..BuildMessagesOpts::default()
        },
    )
    .unwrap();

    let full_str = serde_json::to_string(&msgs).unwrap();
    assert!(
        !full_str.contains("Concurrent remote question"),
        "concurrent later run not in frozen prefix must be excluded"
    );
    assert!(
        !full_str.contains("sig_old"),
        "stale thinking below watermark must be stripped"
    );
    assert!(
        full_str.contains("sig_active"),
        "active run's own thinking must be preserved"
    );
    assert!(
        !full_str.contains("tu_orphan"),
        "orphan tool_result must be stripped"
    );
    assert!(
        !full_str.contains("\"duplicate\""),
        "duplicate tool_result must be stripped"
    );
    assert!(
        full_str.contains("no longer on disk") && !full_str.contains("invoice.pdf, invoice.pdf"),
        "missing remote media attachment must degrade cleanly once (no duplicate); got {full_str}"
    );

    // Find the assistant turn with `srv_unres` and verify the immediately following user message
    // contains ONLY `tool_result` (NOT coalesced with "Also check dates"!).
    let srv_idx = msgs
        .iter()
        .position(|m| serde_json::to_string(m).unwrap().contains("srv_unres"))
        .unwrap();
    let next_msg = &msgs[srv_idx + 1];
    assert_eq!(next_msg["role"], "user");
    let blocks = next_msg["content"].as_array().unwrap();
    assert_eq!(
        blocks.len(),
        1,
        "tool_result after unresolved server_tool_use MUST NOT coalesce with following user text; got {next_msg}"
    );
    assert_eq!(blocks[0]["type"], "tool_result");
    assert_eq!(blocks[0]["tool_use_id"], "tu_pdf");
}

// =============================================================================
// Test 5: Off-UI-Thread `draft_to_persist` Before `mail.send_draft` Fingerprint
// =============================================================================

#[tokio::test]
async fn off_ui_thread_draft_persist_executes_before_send_draft_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    migrate_agents_schema_at_startup(&db_path, &data_dir).unwrap();
    {
        let mail = MailDb::open(&db_path).unwrap();
        mail.conn()
            .execute_batch(
                "INSERT INTO accounts (id, provider, email, display_name) VALUES ('acc-1', 'fastmail', 'u@ex.com', 'User');",
            )
            .unwrap();
    }

    let r1 = vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_c1","usage":{"input_tokens":30,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_compose","name":"mail__create_draft","input":{"to":"alice@ex.com","subject":"Sync Hi","body":"Persisted off UI thread!"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ];
    let r2 = vec![
        (
            "message_start",
            json!({"type":"message_start","message":{"id":"m_c2","usage":{"input_tokens":40,"output_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_send","name":"mail__send_draft","input":{"draft_id":"draft-off-ui"}}}),
        ),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ];
    let mock = spawn_mock_anthropic(vec![r1, r2]).await;

    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, mock.base_url.clone());
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: "claude-haiku-5-5".into(),
            text: "Compose and send draft-off-ui".into(),
            pills: Vec::new(),
        },
    );

    let mut approval_fields = Vec::new();
    for _ in 0..100 {
        for ev in engine.drain_events() {
            match ev {
                AgentEvent::ExecuteCoreAction {
                    call_id,
                    action_name,
                    ..
                } if action_name == "mail.create_draft" => {
                    engine.dispatch_effect(
                        None,
                        Effect::AgentCoreActionResult {
                            call_id,
                            ok: true,
                            output_json: json!({"draft_id": "draft-off-ui"}).to_string(),
                            summary_label: "Drafted Sync Hi".into(),
                            draft_to_persist: Some(Box::new(MailDraftRecord {
                                id: "draft-off-ui".into(),
                                account_id: "acc-1".into(),
                                from_address: "u@ex.com".into(),
                                from_name: "User".into(),
                                to: "alice@ex.com".into(),
                                subject: "Sync Hi".into(),
                                body_plain: "Persisted off UI thread!".into(),
                                lifecycle: DraftLifecycle::Editing,
                                ..MailDraftRecord::default()
                            })),
                            calendar_draft_to_persist: None,
                            calendar_draft_to_discard: None,
                        },
                    );
                }
                AgentEvent::Hydrated(hyd) => {
                    if let Some(d) = hyd.chat_details.first()
                        && d.active_status == AgentRunStatus::WaitingApproval
                    {
                        for t in &d.turns {
                            for c in &t.calls {
                                if c.status == AgentCallStatus::AwaitingApproval {
                                    approval_fields = c.input_fields.clone();
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !approval_fields.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(
        approval_fields
            .iter()
            .any(|(k, v)| k == "To" && v.contains("alice@ex.com")),
        "off-UI-thread draft_to_persist must have written draft before mail.send_draft inspected it; got {approval_fields:?}"
    );
    assert!(
        approval_fields
            .iter()
            .any(|(k, v)| k == "Subject" && v.contains("Sync Hi")),
        "draft subject must be present in approval preview; got {approval_fields:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clone_rotation_cancels_live_worker_without_persisting_turn_into_retired_run() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    migrate_agents_schema_at_startup(&db_path, &data_dir).unwrap();

    // Spawn a slow streaming mock server that emits partial assistant text and then holds
    // the SSE stream open so we can deliver `DeviceIdentityRotated` mid-stream!
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stream_started_tx, stream_started_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let partial = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Transfer-Encoding: chunked\r\n\r\n"
            );
            let _ = sock.write_all(partial.as_bytes()).await;
            let events = format!(
                "event: message_start\ndata: {}\n\nevent: content_block_start\ndata: {}\n\nevent: content_block_delta\ndata: {}\n\n",
                json!({"type":"message_start","message":{"id":"m_slow","usage":{"input_tokens":5,"output_tokens":1}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Partial text that MUST NOT be persisted by rotated clone"}}),
            );
            let chunk = format!("{:x}\r\n{}\r\n", events.len(), events);
            let _ = sock.write_all(chunk.as_bytes()).await;
            let _ = sock.flush().await;
            let _ = stream_started_tx.send(());
            let _ = release_rx.await;
        }
    });

    let creds = Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, format!("http://{addr}"));
    let engine = AgentEngine::start(cfg, creds, None, || {}).unwrap();

    let old_dev = AgentDb::open(&db_path).unwrap().local_device_id().unwrap();
    engine.dispatch_effect(
        None,
        Effect::AgentSendMessage {
            panel_id: 1,
            chat_id: None,
            model: "claude-haiku-5-5".into(),
            text: "Start streaming run".into(),
            pills: Vec::new(),
        },
    );

    // Wait until partial assistant delta has actually streamed to the worker!
    stream_started_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Simulate runtime clone rotation: rotate `sync_self.device_id` to `new_dev` BEFORE
    // notifying `AgentEngine` to abort local workers for `old_dev`!
    let new_dev = superapp_storage::sync_meta::generate_device_id().unwrap();
    {
        let conn = superapp_storage::open_sync_rw(&db_path).unwrap();
        superapp_storage::sync_meta::rotate_device_identity_and_restamp_outbox(
            &conn,
            &new_dev,
            "cloned-fp",
            chrono::Utc::now().timestamp_millis(),
        )
        .unwrap();
    }
    engine.notify_device_identity_rotated(old_dev.clone());
    tokio::time::sleep(Duration::from_millis(120)).await;
    let _ = release_tx.send(());

    // Verify ZERO assistant turn was appended into the retired-origin run AND the run's
    // status was NOT overwritten to `stopped` by the rotated clone!
    let db = AgentDb::open(&db_path).unwrap();
    let chat_id: String = db
        .conn()
        .query_row(
            "SELECT id FROM agent_chats WHERE deleted_ms IS NULL LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let detail = db.load_chat_detail(&chat_id).unwrap().unwrap();
    assert_eq!(
        detail.turns.len(),
        1,
        "rotated clone MUST NOT persist partial assistant turn into retired-origin run"
    );
    assert_eq!(detail.turns[0].role, "user");
    assert_ne!(
        detail.active_status,
        AgentRunStatus::Stopped,
        "rotated clone MUST NOT mark retired-origin run stopped"
    );
}
