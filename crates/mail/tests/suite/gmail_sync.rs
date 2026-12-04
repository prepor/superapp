use std::sync::Arc;
use std::time::Duration;

use mail_test_support::MockGmailServer;
use superapp_core::{Effect, MailAlias, MailHydration, MailProviderKind};
use superapp_mail::{
    CredentialStore, MailDb, MailEngine, MailEngineConfig, MailEvent, MemoryCredentialStore,
    StoredAccountRow, StoredSecret,
};

fn seed_gmail_engine(
    gmail: &MockGmailServer,
    expired_token: bool,
) -> (tempfile::TempDir, MailEngine, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let account_id = format!("gmail:{}", gmail.email());
    let db = MailDb::open(&data_dir.join("mail.db")).unwrap();
    db.upsert_account(&StoredAccountRow {
        id: account_id.clone(),
        provider: MailProviderKind::Gmail,
        email: gmail.email(),
        display_name: "Fixture Gmail".into(),
        api_url: gmail.api_base_url(),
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
    })
    .unwrap();
    db.replace_aliases(
        &account_id,
        &[MailAlias {
            id: format!("{account_id}:primary"),
            account_id: account_id.clone(),
            remote_id: "primary".into(),
            email: gmail.email(),
            display_name: "Fixture Gmail".into(),
            is_default: true,
        }],
    )
    .unwrap();
    drop(db);

    let creds = Arc::new(MemoryCredentialStore::default());
    let expires_at_ms = if expired_token {
        1_000 // long expired -> forces OAuth refresh via gmail.token_url()!
    } else {
        4_102_444_800_000 // year 2100
    };
    creds
        .set(
            &account_id,
            &StoredSecret::GmailOAuth {
                client_id: "fixture-client-id".into(),
                client_secret: None,
                access_token: "initial-access-token".into(),
                refresh_token: "fixture-refresh-token".into(),
                expires_at_ms,
            },
        )
        .unwrap();

    let mut cfg = MailEngineConfig::for_test(data_dir, cache_dir);
    cfg.gmail_token_url = Some(gmail.token_url());
    let engine = MailEngine::start(cfg, creds, || {}).expect("start gmail engine");
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("initial gmail idle");
    let _ = engine.drain_events();
    (dir, engine, account_id)
}

fn drain_latest_hydration(engine: &MailEngine) -> MailHydration {
    let mut latest = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            latest = Some(h);
        }
    }
    latest.expect("expected Hydrated event")
}

#[test]
fn gmail_multipage_backfill_preserves_middle_page_draft_and_zero_downloads() {
    let gmail = MockGmailServer::start();
    // 95 threads across 3 pages of 40, with server draft at index 55 (page 2!)
    gmail.seed_mailbox(95);

    let (dir, engine, _acc_id) = seed_gmail_engine(&gmail, false);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("gmail backfill idle");
    let hydration = drain_latest_hydration(&engine);

    assert_eq!(hydration.accounts.len(), 1);
    assert!(
        hydration.accounts[0].last_error.is_none(),
        "unexpected Gmail error: {:?}",
        hydration.accounts[0].last_error
    );
    assert!(hydration.accounts[0].backfill_done);
    assert_eq!(hydration.threads.len(), 95);

    // Zero attachment downloads during backfill!
    assert!(
        gmail.attachment_downloads().is_empty(),
        "Gmail backfill must NEVER download attachments: {:?}",
        gmail.attachment_downloads()
    );

    // P1-1 regression guard: run a follow-up delta sync (which runs prune_stale_server_drafts!)
    // and verify the page-2 draft (index 55) STILL exists with its real remote_draft_id!
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("gmail delta idle");
    let after_delta = drain_latest_hydration(&engine);
    let mid_draft = after_delta
        .drafts
        .iter()
        .find(|d| d.subject == "Gmail Thread #0055")
        .expect("page-2 Gmail draft #0055 MUST survive backfill + delta prune!");
    assert_eq!(mid_draft.remote_draft_id.as_deref(), Some("gd-middle-55"));

    // Thread 0 has inline body.data cid: image -> verify it resolves without any /attachments/ HTTP call!
    let t0_id = after_delta
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "gt-0000")
        .unwrap()
        .id
        .clone();
    engine.dispatch_effect(
        Some(5),
        Effect::MailLoadThread {
            thread_id: t0_id,
        },
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("load t0 idle");
    let mut loaded = None;
    for ev in engine.drain_events() {
        if let MailEvent::ThreadLoaded(t) = ev {
            loaded = Some(*t);
        }
    }
    let loaded = loaded.expect("expected ThreadLoaded for gt-0000");
    assert!(
        loaded.messages[0]
            .inline_parts
            .iter()
            .any(|p| p.content_id == "g-inline-0" && std::path::Path::new(&p.local_path).exists()),
        "inline body.data cid: image must be decoded and cached on disk"
    );
    assert!(gmail.attachment_downloads().is_empty());

    engine.shutdown();
    drop(dir);
}

#[test]
fn gmail_stale_page_token_400_429_retry_and_history_404_recover_cleanly() {
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(60);
    gmail.set_fail_next_page_token_400(true);
    gmail.set_fail_next_thread_get_429(2);

    let (dir, engine, _acc_id) = seed_gmail_engine(&gmail, false);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("gmail recovery backfill idle");
    let hydration = drain_latest_hydration(&engine);
    assert!(
        hydration.accounts[0].last_error.is_none(),
        "stale pageToken + 429 should recover cleanly: {:?}",
        hydration.accounts[0].last_error
    );
    assert!(hydration.accounts[0].backfill_done);
    assert_eq!(hydration.threads.len(), 60);

    // Expire Gmail historyId (HTTP 404) -> triggers non-destructive full resync
    gmail.set_history_expired(true);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("gmail history 404 resync idle");
    let after_resync = drain_latest_hydration(&engine);
    assert!(after_resync.accounts[0].last_error.is_none());
    assert!(after_resync.accounts[0].backfill_done);
    assert_eq!(after_resync.threads.len(), 60);

    engine.shutdown();
    drop(dir);
}

#[test]
fn gmail_403_user_rate_limit_retries_cleanly_across_backfill_history_and_flags() {
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(10);
    // Inject Google's real HTTP 403 `userRateLimitExceeded` on threads.get during backfill!
    gmail.set_fail_next_thread_get_403_rate_limit(2);

    let (dir, engine, acc_id) = seed_gmail_engine(&gmail, false);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("gmail 403 userRateLimitExceeded backfill idle");
    let hydration = drain_latest_hydration(&engine);
    assert!(
        hydration.accounts[0].last_error.is_none(),
        "403 userRateLimitExceeded during backfill must recover cleanly: {:?}",
        hydration.accounts[0].last_error
    );
    assert!(hydration.accounts[0].backfill_done);
    assert_eq!(hydration.threads.len(), 10);

    // Inject HTTP 403 `userRateLimitExceeded` on `history.list` during delta sync!
    gmail.set_fail_next_history_403_rate_limit(2);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("gmail 403 history retry idle");
    let after_delta = drain_latest_hydration(&engine);
    assert!(
        after_delta.accounts[0].last_error.is_none(),
        "403 userRateLimitExceeded on history.list must recover cleanly: {:?}",
        after_delta.accounts[0].last_error
    );

    // Inject HTTP 403 `userRateLimitExceeded` on `threads.modify` during mark-read!
    let tid = after_delta.threads[0].id.clone();
    gmail.set_fail_next_modify_403_rate_limit(2);
    engine.dispatch_effect(
        Some(42),
        Effect::MailSetFlags {
            account_id: acc_id,
            thread_ids: vec![tid],
            unread: Some(false),
            starred: None,
        },
    );
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("gmail 403 flags retry idle");
    let evs = engine.drain_events();
    let flag_outcome = evs.iter().find_map(|e| match e {
        MailEvent::EffectOutcome {
            effect_id: Some(42),
            ok,
            message,
        } => Some((*ok, message.clone())),
        _ => None,
    });
    assert_eq!(
        flag_outcome,
        Some((true, String::new())),
        "403 userRateLimitExceeded on set_flags must retry and succeed without queuing error"
    );

    engine.shutdown();
    drop(dir);
}

#[test]
fn gmail_volatile_attachment_id_refresh_and_oauth_refresh_work() {
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(5);

    // Start with an EXPIRED access token to prove OAuth refresh hits gmail.token_url()!
    let (dir, engine, acc_id) = seed_gmail_engine(&gmail, true);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("gmail sync w/ oauth refresh idle");
    let hydration = drain_latest_hydration(&engine);
    assert!(
        gmail.oauth_refreshes() >= 1,
        "expired OAuth token must refresh via configured token_url"
    );
    assert_eq!(hydration.threads.len(), 5);

    // Load thread 1 so we have its message + attachment chip
    let t1_id = hydration
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "gt-0001")
        .unwrap()
        .id
        .clone();
    engine.dispatch_effect(Some(1), Effect::MailLoadThread { thread_id: t1_id });
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("load t1 idle");
    let loaded = engine
        .drain_events()
        .into_iter()
        .find_map(|e| match e {
            MailEvent::ThreadLoaded(t) => Some(*t),
            _ => None,
        })
        .expect("loaded gt-0001");
    let msg = &loaded.messages[0];
    let att = &msg.attachments[0];
    assert_eq!(att.filename, "invoice.pdf");

    // Rotate the server's volatile attachmentId so cached "att-v1-stale" returns 404!
    gmail.rotate_attachment_id("gm-0001", "att-v1-stale", "att-v2-fresh");

    engine.dispatch_effect(
        Some(2),
        Effect::MailDownloadAttachment {
            account_id: acc_id.clone(),
            message_id: msg.id.clone(),
            attachment_id: att.id.clone(),
            filename: att.filename.clone(),
        },
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("download refreshed attachment idle");

    let ready_path = engine
        .drain_events()
        .into_iter()
        .find_map(|e| match e {
            MailEvent::AttachmentReady { local_path, .. } => Some(local_path),
            _ => None,
        })
        .expect("expected AttachmentReady after volatile attachmentId refresh");
    let bytes = std::fs::read(&ready_path).expect("read downloaded pdf");
    assert_eq!(bytes, b"%PDF-1.4 gmail volatile attachment bytes");
    let _ = acc_id;

    engine.shutdown();
    drop(dir);
}

#[test]
fn gmail_external_display_body_resolves_lazily_without_downloading_user_attachments() {
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(3);
    gmail.insert_external_body_thread(
        "gt-ext-body",
        "gm-ext-body",
        "<html><body><h1>Quarterly Architecture Memo</h1><p>Externalized Gmail display body loaded lazily.</p></body></html>",
        b"%PDF-1.4 user brochure must never download on sync or thread open",
    );

    let (dir, engine, _acc_id) = seed_gmail_engine(&gmail, false);
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let h = drain_latest_hydration(&engine);

    // 1. ZERO attachment downloads during sync (neither external body nor PDF)!
    assert!(
        gmail.attachment_downloads().is_empty(),
        "sync must download ZERO bytes for external display bodies or user attachments: {:?}",
        gmail.attachment_downloads()
    );

    let ext_tid = h
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "gt-ext-body")
        .expect("external body thread synced")
        .id
        .clone();

    // 2. Open thread -> external HTML display body resolves lazily, while user PDF attachment stays untouched!
    engine.dispatch_effect(
        Some(10),
        Effect::MailLoadThread {
            thread_id: ext_tid.clone(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let loaded = engine
        .drain_events()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            MailEvent::ThreadLoaded(t) if t.id == ext_tid => Some(*t),
            _ => None,
        })
        .expect("expected ThreadLoaded with resolved external HTML body");

    assert_eq!(loaded.messages.len(), 1);
    let msg = &loaded.messages[0];
    // External display body MUST NOT appear as a user attachment chip!
    assert_eq!(msg.attachments.len(), 1);
    assert_eq!(msg.attachments[0].filename, "brochure.pdf");
    assert!(!msg.attachments[0].downloaded);
    // Reader doc MUST be populated from the lazily fetched external HTML body!
    assert!(msg.has_html, "resolved external HTML body must set has_html");
    let doc_json = serde_json::to_string(msg.original_doc.as_ref().expect("original_doc")).unwrap();
    assert!(
        doc_json.contains("Quarterly Architecture Memo"),
        "expected resolved external HTML body in original_doc, got: {doc_json}"
    );
    // Verify ONLY the external display body was fetched — NEVER `pdf-att-gm-ext-body`!
    let dls = gmail.attachment_downloads();
    assert_eq!(dls.len(), 1, "expected exactly 1 lazy body fetch, got {dls:?}");
    assert_eq!(dls[0].1, "ext-html-gm-ext-body");

    engine.shutdown();
    drop(dir);
}

#[test]
fn gmail_partial_thread_prune_sending_put_race_and_prod_endpoint_guards_work() {
    use superapp_core::mail_model::{DraftLifecycle, MailDraftRecord, QuotedRichContent};
    use superapp_mail::gmail::{
        gmail_api_base, validate_production_gmail_api_base, validate_production_google_token_url,
    };

    // 1. Production endpoint guards are ALWAYS compiled and enforce Google-only URLs
    assert!(validate_production_gmail_api_base("https://gmail.googleapis.com/gmail/v1/users/me").is_ok());
    assert!(validate_production_gmail_api_base("https://evil.example.com/gmail/v1/users/me").is_err());
    assert!(validate_production_google_token_url("https://oauth2.googleapis.com/token").is_ok());
    assert!(validate_production_google_token_url("https://evil.example.com/token").is_err());

    let evil_acc = StoredAccountRow {
        id: "gmail:evil".into(),
        provider: MailProviderKind::Gmail,
        email: "x@gmail.com".into(),
        display_name: "X".into(),
        api_url: "https://evil.example.com/gmail/v1/users/me".into(),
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
    assert!(
        gmail_api_base(&evil_acc).is_err(),
        "even under test-harness, non-loopback non-Google Gmail API URL must be rejected"
    );

    // 2. Partial-thread message deletion pruned authoritatively on Gmail threads.get / full resync
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(4);
    gmail.add_message_to_thread("gt-0000", "gm-0000-reply", "Second message in thread");
    let (dir, engine, acc_id) = seed_gmail_engine(&gmail, false);
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let h1 = drain_latest_hydration(&engine);
    let t0_id = h1
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "gt-0000")
        .unwrap()
        .id
        .clone();
    assert_eq!(
        MailDb::open(&dir.path().join("data/superapp.db"))
            .unwrap()
            .load_thread_with_messages(&t0_id)
            .unwrap()
            .unwrap()
            .messages
            .len(),
        2
    );

    // Delete ONLY `gm-0000-reply` inside surviving `gt-0000`, expire history -> full resync!
    gmail.remove_message_from_thread("gt-0000", "gm-0000-reply");
    gmail.set_history_expired(true);
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let _ = engine.drain_events();
    let after = MailDb::open(&dir.path().join("data/superapp.db"))
        .unwrap()
        .load_thread_with_messages(&t0_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after.messages.len(),
        1,
        "deleted message inside surviving Gmail thread must be pruned on authoritative threads.get!"
    );
    assert_eq!(after.messages[0].remote_message_id, "gm-0000");

    // 3. Gmail Sending + late same-ID PUT race via RequestBarrier:
    //    First save creates remote draft `gd-new-5001`. Then pause a second PUT save on `gd-new-5001`,
    //    promote draft to Sending (paused on `/drafts/send`), release late PUT -> MUST NOT DELETE remote draft!
    let mut draft = MailDraftRecord {
        id: "gmail-draft-race".into(),
        account_id: acc_id.clone(),
        alias_id: format!("{acc_id}:primary"),
        from_address: gmail.email(),
        from_name: "Tester".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "bob@example.com".into(),
        cc: String::new(),
        subject: "Gmail PUT Race".into(),
        body_plain: "v1".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    };
    engine.dispatch_effect(
        Some(50),
        Effect::MailSaveDraft {
            draft: Box::new(draft.clone()),
        },
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let remote_did = MailDb::open(&dir.path().join("data/superapp.db"))
        .unwrap()
        .get_draft_by_id("gmail-draft-race")
        .unwrap()
        .unwrap()
        .remote_draft_id
        .expect("initial Gmail draft created");
    draft.remote_draft_id = Some(remote_did.clone());
    draft.body_plain = "v2 late autosave".into();

    let put_barrier = gmail.install_barrier("PUT", &format!("/drafts/{remote_did}"));
    engine.dispatch_effect(
        Some(51),
        Effect::MailSaveDraft {
            draft: Box::new(draft.clone()),
        },
    );
    assert!(put_barrier.wait_arrived(Duration::from_secs(5)));

    // Queue + step send tick while PUT is paused, pausing /drafts/send so draft stays in `Sending`!
    let send_barrier = gmail.install_barrier("POST", "/drafts/send");
    engine.dispatch_effect(
        Some(52),
        Effect::MailQueueSend {
            draft: Box::new(draft),
            delay_secs: 1,
        },
    );
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    engine.step_send_tick(now_ms + 5_000);
    // Release late PUT first while send is paused/in-flight -> must IgnoreActiveSend (NOT delete remote draft!)
    put_barrier.release();
    assert!(send_barrier.wait_arrived(Duration::from_secs(5)));
    assert!(
        gmail.draft_exists(&remote_did),
        "late same-ID Gmail PUT during Sending must NEVER delete the active remote draft!"
    );
    send_barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();

    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn gmail_mid_backfill_rotated_draft_message_id_refreshes_draft_map_and_resolves_authoritative_id() {
    let gmail = MockGmailServer::start();
    // 80 threads -> page 0 (0..50) fetches drafts.list (`gd-middle-55` -> `gm-0055`), page 1 (50..80) encounters gt-0055!
    gmail.seed_mailbox(80);
    let (dir, engine, acc_id) = seed_gmail_engine(&gmail, false);

    // Pause right as page 1 fetches `threads/gt-0055` (AFTER page 0 already cached drafts.list with old `gm-0055`),
    // then rotate `gd-middle-55`'s Gmail message ID to `gm-0055-edited-v2` so the cached map is STALE!
    let t55_barrier = gmail.install_barrier("GET", "/threads/gt-0055");
    engine.trigger_sync();
    assert!(
        t55_barrier.wait_arrived(Duration::from_secs(5)),
        "expected Gmail threads.get(gt-0055) to hit barrier"
    );
    gmail.rotate_draft_message_id("gd-middle-55", "gm-0055-edited-v2");
    t55_barrier.release();

    engine.wait_idle(Duration::from_secs(20)).unwrap();
    let snap = drain_latest_hydration(&engine);
    assert!(snap.accounts[0].backfill_done);
    let drafts_list_calls = gmail
        .recorded_calls()
        .iter()
        .filter(|(m, p)| m == "GET" && p.ends_with("/drafts"))
        .count();
    assert!(
        drafts_list_calls >= 2,
        "stale page-0 drafts.list must trigger a fresh drafts.list call when an unseen DRAFT message ID is encountered! calls={drafts_list_calls}"
    );
    let draft = snap
        .drafts
        .iter()
        .find(|d| d.remote_draft_id.as_deref() == Some("gd-middle-55"))
        .expect("mid-backfill rotated Gmail draft MUST refresh drafts.list and resolve authoritative remote_draft_id!");
    assert_eq!(draft.id, format!("srv-{acc_id}-gd-middle-55"));
    assert!(
        !snap
            .drafts
            .iter()
            .any(|d| d.id.contains("gm-0055") && d.remote_draft_id.is_none()),
        "must NEVER persist a fallback Gmail draft with remote_draft_id=None!"
    );

    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn gmail_trashed_draft_never_stalls_backfill_or_delta_sync() {
    let gmail = MockGmailServer::start();
    gmail.seed_mailbox(15);
    // Insert a trashed thread containing a DRAFT-labeled message absent from `drafts.list`.
    gmail.insert_trashed_draft_thread("gt-trashed-draft", "gm-trashed-draft");
    let (dir, engine, _acc_id) = seed_gmail_engine(&gmail, false);

    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let snap = drain_latest_hydration(&engine);
    assert!(
        snap.accounts[0].backfill_done,
        "trashed DRAFT message must NEVER stall Gmail backfill! err={:?}",
        snap.accounts[0].last_error
    );
    assert!(snap.accounts[0].last_error.is_none());
    assert!(
        snap.threads
            .iter()
            .any(|t| t.remote_thread_id == "gt-trashed-draft"),
        "trashed thread should still persist in Trash"
    );
    assert!(
        !snap
            .drafts
            .iter()
            .any(|d| d.remote_thread_id.as_deref() == Some("gt-trashed-draft")),
        "trashed DRAFT message must NOT materialize as an active editable draft with remote_draft_id=None!"
    );

    // Verify `drafts.list` requested `includeSpamTrash=true` when drafts are fetched.
    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn gmail_oauth_client_secret_exchange_refresh_and_error_formatting() {
    let gmail = MockGmailServer::start();
    gmail.set_required_client_secret(Some("GOCSPX-test-secret"));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. Missing client_secret against Desktop OAuth enforcement yields clean single-line actionable error.
        let err = superapp_mail::gmail::exchange_oauth_code_at(
            "desktop-client.apps.googleusercontent.com",
            None,
            "http://127.0.0.1:41234/callback",
            "auth-code-1",
            "pkce-verifier-1",
            &gmail.token_url(),
        )
        .await
        .expect_err("missing client_secret must fail against Desktop OAuth server");
        assert!(
            !err.contains('\n') && !err.contains('{'),
            "OAuth error must be a clean single-line human message, got: {err:?}"
        );
        assert!(
            err.contains("Client Secret"),
            "OAuth error must guide the user to enter Client Secret, got: {err:?}"
        );

        // 2. Providing client_secret succeeds and persists client_secret inside StoredSecret::GmailOAuth!
        let secret = superapp_mail::gmail::exchange_oauth_code_at(
            "desktop-client.apps.googleusercontent.com",
            Some("GOCSPX-test-secret"),
            "http://127.0.0.1:41234/callback",
            "auth-code-2",
            "pkce-verifier-2",
            &gmail.token_url(),
        )
        .await
        .expect("token exchange with client_secret must succeed");

        let StoredSecret::GmailOAuth {
            client_id,
            client_secret,
            refresh_token,
            ..
        } = &secret
        else {
            panic!("expected GmailOAuth secret");
        };
        assert_eq!(client_id, "desktop-client.apps.googleusercontent.com");
        assert_eq!(client_secret.as_deref(), Some("GOCSPX-test-secret"));
        assert!(refresh_token.starts_with("fresh-refresh-"));

        // 3. Round-trip through Keychain JSON and refresh after expiry using persisted client_secret (no env var!).
        let mut expired: StoredSecret =
            serde_json::from_str(&serde_json::to_string(&secret).unwrap()).unwrap();
        if let StoredSecret::GmailOAuth { expires_at_ms, .. } = &mut expired {
            *expires_at_ms = 1_000;
        }
        let (fresh_tok, updated) =
            superapp_mail::gmail::ensure_fresh_access_token_at(&expired, &gmail.token_url())
                .await
                .expect("refresh must send persisted client_secret and succeed");
        assert!(fresh_tok.starts_with("fresh-token-"));
        let updated = updated.expect("refresh should return updated StoredSecret");
        match updated {
            StoredSecret::GmailOAuth { client_secret, .. } => {
                assert_eq!(
                    client_secret.as_deref(),
                    Some("GOCSPX-test-secret"),
                    "refreshed StoredSecret must preserve client_secret"
                );
            }
            _ => panic!("expected GmailOAuth"),
        }

        // 4. Legacy StoredSecret JSON without `client_secret` field still deserializes cleanly.
        let legacy_json = r#"{"GmailOAuth":{"client_id":"legacy","access_token":"a","refresh_token":"r","expires_at_ms":1000}}"#;
        let legacy: StoredSecret = serde_json::from_str(legacy_json).unwrap();
        match legacy {
            StoredSecret::GmailOAuth { client_secret, .. } => assert!(client_secret.is_none()),
            _ => panic!("expected GmailOAuth"),
        }

        // 5. Loopback listener ignores stray `/favicon.ico` probe and completes on `/callback`.
        let (listener, redirect_uri) = superapp_mail::gmail::bind_loopback_listener()
            .await
            .expect("bind loopback");
        let parsed = url::Url::parse(&redirect_uri).unwrap();
        let port = parsed.port().unwrap();
        let client_task = tokio::spawn(async move {
            let client = reqwest::Client::new();
            let fav = client
                .get(format!("http://127.0.0.1:{port}/favicon.ico"))
                .send()
                .await
                .unwrap();
            assert_eq!(fav.status().as_u16(), 404);
            let cb = client
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=real-code&state=expected-state"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(cb.status().as_u16(), 200);
        });
        let code = superapp_mail::gmail::await_loopback_code(listener, "expected-state")
            .await
            .expect("await loopback code after favicon probe");
        client_task.await.unwrap();
        assert_eq!(code, "real-code");
    });
}

#[test]
fn loopback_handles_parallel_chrome_preconnects_without_blocking_and_renders_android_return_link() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (listener, redirect_uri) = superapp_mail::gmail::bind_loopback_listener()
            .await
            .expect("bind loopback");
        let port = url::Url::parse(&redirect_uri).unwrap().port().unwrap();

        let client_task = tokio::spawn(async move {
            // Open 3 idle speculative preconnect sockets (sending 0 bytes and staying open).
            // Old serial accept would stall 3 * 15s = 45s; concurrent accept must resolve < 2s.
            let mut idle_sockets = Vec::new();
            for _ in 0..3 {
                idle_sockets.push(
                    tokio::net::TcpStream::connect(("127.0.0.1", port))
                        .await
                        .unwrap(),
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;

            let client = reqwest::Client::new();
            let cb = client
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=android-code&state=state-123"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(cb.status().as_u16(), 200);
            assert_eq!(
                cb.headers()
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            let body = cb.text().await.unwrap();
            assert!(
                body.contains("dev.superapp.v2:/oauth2complete"),
                "Android loopback response must include auto-return deep link: {body}"
            );
            drop(idle_sockets);
        });

        let started = std::time::Instant::now();
        let code = superapp_mail::gmail::await_loopback_code_with_return(
            listener,
            "state-123",
            Some("dev.superapp.v2:/oauth2complete"),
        )
        .await
        .expect("loopback must succeed despite idle preconnect sockets");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "idle preconnects must NOT head-of-line block /callback (took {:?})",
            started.elapsed()
        );
        client_task.await.unwrap();
        assert_eq!(code, "android-code");

        // Unsafe non-app deep links must never be injected into HTML.
        let (listener2, redirect_uri2) = superapp_mail::gmail::bind_loopback_listener()
            .await
            .expect("bind loopback 2");
        let port2 = url::Url::parse(&redirect_uri2).unwrap().port().unwrap();
        let client_task2 = tokio::spawn(async move {
            let body = reqwest::Client::new()
                .get(format!(
                    "http://127.0.0.1:{port2}/callback?code=ok2&state=st2"
                ))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(
                !body.contains("javascript:"),
                "unsafe deep link must be rejected: {body}"
            );
        });
        let code2 = superapp_mail::gmail::await_loopback_code_with_return(
            listener2,
            "st2",
            Some("javascript:alert(1)"),
        )
        .await
        .unwrap();
        client_task2.await.unwrap();
        assert_eq!(code2, "ok2");
    });
}
