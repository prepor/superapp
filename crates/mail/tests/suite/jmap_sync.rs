use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use mail_test_support::{MockJmapEmail, MockJmapServer, MockMediaServer};
use superapp_core::{
    DraftLifecycle, Effect, MailDraftRecord, MailFolder, MailHydration, QuotedRichContent,
};
use superapp_mail::{
    CredentialStore, MailDb, MailEngine, MailEngineConfig, MailEvent, MemoryCredentialStore,
    StoredSecret,
};

fn start_jmap_engine(
    jmap: &MockJmapServer,
    media: Option<&MockMediaServer>,
) -> (tempfile::TempDir, MailEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg.fastmail_session_url = Some(jmap.session_url());
    if let Some(m) = media {
        cfg.media_host_overrides = Some(m.host_overrides());
    }
    let creds = Arc::new(MemoryCredentialStore::default());
    let engine = MailEngine::start(cfg, creds, || {}).expect("start MailEngine");
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("initial idle");
    let _ = engine.drain_events();
    (dir, engine)
}

fn connect_fastmail(engine: &MailEngine) -> MailHydration {
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "test-jmap-token".into(),
            display_name: "Fixture Fastmail".into(),
        },
    );
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("connect + backfill idle");
    let mut latest = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            latest = Some(h);
        }
    }
    latest.expect("expected Hydrated event after Fastmail connect")
}

#[test]
fn jmap_unlimited_650_backfill_clamped_limit_and_zero_downloads() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let expected_remote_ids = jmap.seed_mailbox(650, &media.fixture_base_url());
    // RFC 8620 §5.5: force server-clamped query limit of 25 (client requests 150!).
    jmap.set_query_limit_cap(Some(25));
    // ANY /download/ request during sync fails HTTP 500 AND is recorded!
    jmap.set_reject_downloads(true);

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let hydration = connect_fastmail(&engine);

    assert_eq!(hydration.accounts.len(), 1);
    let acc = &hydration.accounts[0];
    assert!(
        acc.last_error.is_none(),
        "unexpected sync error: {:?}",
        acc.last_error
    );
    assert!(acc.backfill_done, "backfill should complete across 650 emails with limit=25");
    assert_eq!(acc.remote_total, Some(650));
    assert_eq!(hydration.threads.len(), 650, "all 650 threads must hydrate");

    // Verify exact remote thread ID set (catches duplicates + holes, not just total count!).
    let actual_remote_tids: HashSet<String> = hydration
        .threads
        .iter()
        .map(|t| t.remote_thread_id.clone())
        .collect();
    let expected_remote_tids: HashSet<String> = expected_remote_ids
        .iter()
        .map(|eid| eid.replace("em-", "th-"))
        .collect();
    assert_eq!(actual_remote_tids, expected_remote_tids);

    // Zero /download/ calls AND zero remote media calls during sync!
    assert!(
        jmap.download_requests().is_empty(),
        "sync must NEVER download attachments or inline blobs: {:?}",
        jmap.download_requests()
    );
    assert!(
        media.requests().is_empty(),
        "sync must NEVER prefetch remote media: {:?}",
        media.requests()
    );

    // Server draft em-0002 with attachment must exist cleanly without eager download
    assert!(
        hydration
            .drafts
            .iter()
            .any(|d| d.subject == "Server Draft With Attachment"),
        "expected server draft with attachment to hydrate"
    );

    // Lazy on-demand attachment download for server draft ONLY when MailEnsureDraftAttachments fires
    jmap.set_reject_downloads(false);
    let srv_draft_id = hydration
        .drafts
        .iter()
        .find(|d| d.subject == "Server Draft With Attachment")
        .unwrap()
        .id
        .clone();
    engine.dispatch_effect(
        Some(99),
        Effect::MailEnsureDraftAttachments {
            draft_id: srv_draft_id,
        },
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("draft attachment download idle");
    assert_eq!(
        jmap.download_requests(),
        vec!["blob-draft-att-2".to_string()],
        "draft attachment must download strictly on demand"
    );

    engine.shutdown();
    drop(dir);
}

#[test]
fn jmap_anchor_not_found_and_partial_not_found_never_skip_messages() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let all_ids = jmap.seed_mailbox(180, &media.fixture_base_url());
    jmap.set_query_limit_cap(Some(50));
    jmap.set_reject_downloads(true);

    // Mark 2 middle emails as Email/get notFound
    jmap.force_not_found_ids(["em-0040".to_string(), "em-0120".to_string()]);

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    // Pause on the 2nd Email/query (which carries anchor="em-0049") and delete the anchor remotely!
    let _ = connect_fastmail(&engine);
    // Reset to test interrupted + anchor-deleted mid-backfill deterministically:
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    let acc = db.list_accounts().unwrap().remove(0);
    // Delete the anchor email em-0049 remotely AND wipe cached threads >= 50 from SQLite so
    // this test genuinely proves anchorNotFound step-back re-downloads every surviving email!
    jmap.delete_email("em-0049", false);
    let to_wipe: Vec<String> = (50..180)
        .map(|i| format!("{}:t:th-{i:04}", acc.id))
        .collect();
    db.delete_threads(&to_wipe).unwrap();
    db.update_account_backfill(&acc.id, "anchor:em-0049|50", false, 180, None, 0, None)
        .unwrap();
    drop(db);

    // Trigger sync: query with anchor:em-0049 returns anchorNotFound -> steps back cleanly!
    jmap.clear_method_calls();
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("anchor fallback idle");

    assert!(
        jmap.anchor_not_found_count() >= 1,
        "test must actually trigger a server anchorNotFound response!"
    );

    let mut latest = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            latest = Some(h);
        }
    }
    let hydration = latest.expect("hydrated after anchor fallback");
    assert!(hydration.accounts[0].backfill_done);
    assert!(hydration.accounts[0].last_error.is_none());

    // Every surviving email (all 180 minus 2 notFound & em-0049) must exist in SQLite!
    let actual_tids: HashSet<String> = hydration
        .threads
        .iter()
        .map(|t| t.remote_thread_id.clone())
        .collect();
    for eid in &all_ids {
        if eid == "em-0040" || eid == "em-0120" || eid == "em-0049" {
            continue;
        }
        let expected_tid = eid.replace("em-", "th-");
        assert!(
            actual_tids.contains(&expected_tid),
            "anchorNotFound fallback skipped {expected_tid}!"
        );
    }

    engine.shutdown();
    drop(dir);

    // Empty-fallback regression guard (t20 P1 #2):
    // 650 emails -> cache first 300 -> delete first 500 remotely (including anchor em-0299) ->
    // step-back position=150 lands past remaining 150 and returns empty `ids: []` -> client MUST
    // restart at position=0 and fetch ALL 150 remaining emails (`em-0500..em-0649`)!
    let jmap2 = MockJmapServer::start();
    jmap2.seed_mailbox(650, &media.fixture_base_url());
    jmap2.set_query_limit_cap(Some(150));
    jmap2.set_fail_query_after(Some(2)); // stop cleanly right after 300 emails (anchor em-0299|300)
    jmap2.set_reject_downloads(true);

    let (dir2, engine2) = start_jmap_engine(&jmap2, Some(&media));
    let _ = connect_fastmail(&engine2);
    jmap2.set_fail_query_after(None);
    for i in 0..500 {
        jmap2.delete_email(&format!("em-{i:04}"), false);
    }
    jmap2.clear_method_calls();
    engine2.trigger_sync();
    engine2
        .wait_idle(Duration::from_secs(20))
        .expect("empty-fallback restart idle");
    assert!(
        jmap2.anchor_not_found_count() >= 1,
        "empty-fallback test must trigger anchorNotFound"
    );
    let mut latest2 = None;
    for ev in engine2.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            latest2 = Some(h);
        }
    }
    let h2 = latest2.expect("hydrated after empty-fallback restart");
    assert!(h2.accounts[0].backfill_done);
    let tids2: HashSet<String> = h2
        .threads
        .iter()
        .map(|t| t.remote_thread_id.clone())
        .collect();
    for i in 500..650 {
        let tid = format!("th-{i:04}");
        assert!(
            tids2.contains(&tid),
            "empty-fallback after anchorNotFound skipped surviving tail {tid}!"
        );
    }
    engine2.shutdown();
    drop(dir2);
}

#[test]
fn jmap_delta_changes_and_cannot_calculate_changes_preserves_local_drafts() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(20, &media.fixture_base_url());
    jmap.set_reject_downloads(true);

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let initial = connect_fastmail(&engine);
    let acc_id = initial.accounts[0].id.clone();
    assert_eq!(initial.threads.len(), 20);

    // 1. Incremental delta: add 1 email, delete 1 email
    jmap.insert_email(
        MockJmapEmail::simple(
            "em-delta-1",
            "th-delta-1",
            "mb-inbox",
            "Delta Arrived",
            1_730_100_000_000,
            true,
        ),
        true,
    );
    jmap.delete_email("em-0019", true);
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(10)).expect("delta idle");
    let mut after_delta = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            after_delta = Some(h);
        }
    }
    let after_delta = after_delta.expect("hydrated after delta");
    assert!(
        after_delta
            .threads
            .iter()
            .any(|t| t.remote_thread_id == "th-delta-1")
    );
    assert!(
        !after_delta
            .threads
            .iter()
            .any(|t| t.remote_thread_id == "th-0019")
    );

    // 2. Save a local user draft (Editing) BEFORE expiring changes state!
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    db.upsert_draft(&MailDraftRecord {
        id: "local-unsent-draft-1".into(),
        account_id: acc_id.clone(),
        alias_id: format!("{acc_id}:id:ident-1"),
        from_address: jmap.username(),
        from_name: "Fixture User".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "bob@example.com".into(),
        cc: String::new(),
        subject: "Unsaved Local Draft Must Survive Resync".into(),
        body_plain: "Important unsent body".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    })
    .unwrap();
    drop(db);

    // Expire JMAP state -> Email/changes returns cannotCalculateChanges -> non-destructive full resync!
    jmap.delete_email("em-0018", false);
    jmap.expire_changes_state();
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("resync idle");

    let mut after_resync = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            after_resync = Some(h);
        }
    }
    let after_resync = after_resync.expect("hydrated after resync");
    assert!(after_resync.accounts[0].backfill_done);
    assert!(after_resync.accounts[0].last_error.is_none());
    // Stale deleted remote thread pruned transactionally at backfill completion:
    assert!(
        !after_resync
            .threads
            .iter()
            .any(|t| t.remote_thread_id == "th-0018"),
        "remotely deleted thread must be pruned at full resync completion"
    );
    // Local unsent draft MUST survive!
    assert!(
        after_resync
            .drafts
            .iter()
            .any(|d| d.id == "local-unsent-draft-1" && d.body_plain == "Important unsent body"),
        "local editing draft MUST NEVER be wiped by NeedFullResync"
    );

    engine.shutdown();
    drop(dir);
}

#[test]
fn jmap_interrupted_backfill_resumes_cleanly_and_mutations_and_undo_send_work() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(120, &media.fixture_base_url());
    jmap.set_query_limit_cap(Some(30));
    jmap.set_fail_query_after(Some(2)); // fail on page 3!

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let partial = connect_fastmail(&engine);
    assert!(
        !partial.accounts[0].backfill_done,
        "interrupted backfill must not report done"
    );
    assert!(
        partial.accounts[0].last_error.is_some(),
        "interrupted backfill must surface error"
    );
    assert!(partial.threads.len() >= 60 && partial.threads.len() < 120);

    // Clear injected failure and resume!
    jmap.set_fail_query_after(None);
    engine.trigger_sync();
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("resumed backfill idle");
    let mut full = None;
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            full = Some(h);
        }
    }
    let full = full.expect("hydrated after resume");
    assert!(full.accounts[0].backfill_done);
    assert!(full.accounts[0].last_error.is_none());
    assert_eq!(full.threads.len(), 120);

    // Test read/star flags + archive folder move
    let tid0 = full
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-0000")
        .unwrap()
        .id
        .clone();
    let acc_id = full.accounts[0].id.clone();
    engine.dispatch_effect(
        Some(10),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![tid0.clone()],
            unread: Some(false),
            starred: Some(true),
        },
    );
    engine.dispatch_effect(
        Some(11),
        Effect::MailMoveFolder {
            account_id: acc_id,
            thread_ids: vec![tid0],
            folder: MailFolder::Archive,
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("mut idle");
    let kws = jmap.email_keywords("em-0000").unwrap();
    assert!(kws.contains(&"$seen".to_string()));
    assert!(kws.contains(&"$flagged".to_string()));
    assert_eq!(
        jmap.email_mailboxes("em-0000").unwrap(),
        vec!["mb-archive".to_string()]
    );

    // Test deterministic 10-second Undo-Send tick + Cancel (zero wall-clock sleeps!)
    let draft = MailDraftRecord {
        id: "draft-undo-1".into(),
        account_id: full.accounts[0].id.clone(),
        alias_id: format!("{}:id:ident-1", full.accounts[0].id),
        from_address: jmap.username(),
        from_name: "Fixture User".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "recipient@example.com".into(),
        cc: String::new(),
        subject: "Undoable Send".into(),
        body_plain: "Cancel me before 10s".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    };
    jmap.clear_method_calls();
    engine.dispatch_effect(
        Some(20),
        Effect::MailQueueSend {
            draft: Box::new(draft),
            delay_secs: 10,
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("queue idle");
    let _ = engine.drain_events();

    // Advance virtual send tick relative to persisted `send_after_ms` (still queued!) -> expect PendingSendTick, zero submission
    let send_after = MailDb::open(&dir.path().join("data/superapp.db"))
        .unwrap()
        .get_draft_by_id("draft-undo-1")
        .unwrap()
        .unwrap()
        .send_after_ms
        .expect("queued draft must have send_after_ms") as i64;
    engine.step_send_tick(send_after - 5_000);
    engine.wait_idle(Duration::from_secs(10)).expect("tick idle");
    let evs = engine.drain_events();
    assert!(
        evs.iter()
            .any(|e| matches!(e, MailEvent::PendingSendTick { draft_id, .. } if draft_id == "draft-undo-1")),
        "expected PendingSendTick event"
    );

    // Cancel before 10s elapses -> expect PendingSendCleared and ZERO EmailSubmission/set!
    engine.dispatch_effect(
        Some(21),
        Effect::MailCancelSend {
            draft_id: "draft-undo-1".into(),
        },
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("cancel idle");
    let cancel_evs = engine.drain_events();
    assert!(
        cancel_evs
            .iter()
            .any(|e| matches!(e, MailEvent::PendingSendCleared { draft_id } if draft_id == "draft-undo-1"))
    );
    assert!(
        !jmap
            .method_calls()
            .iter()
            .any(|(m, _)| m == "EmailSubmission/set"),
        "cancelled draft must NEVER be submitted to JMAP"
    );

    // Positive Undo-Send test: step past 10s deadline -> EXACTLY ONE EmailSubmission/set!
    let send_draft = MailDraftRecord {
        id: "draft-send-positive".into(),
        account_id: full.accounts[0].id.clone(),
        alias_id: format!("{}:id:ident-1", full.accounts[0].id),
        from_address: jmap.username(),
        from_name: "Fixture User".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "recipient@example.com".into(),
        cc: String::new(),
        subject: "Confirmed Send".into(),
        body_plain: "Deliver this after 10s deadline".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    };
    jmap.clear_method_calls();
    engine.dispatch_effect(
        Some(22),
        Effect::MailQueueSend {
            draft: Box::new(send_draft),
            delay_secs: 10,
        },
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();

    let pos_send_after = MailDb::open(&dir.path().join("data/superapp.db"))
        .unwrap()
        .get_draft_by_id("draft-send-positive")
        .unwrap()
        .unwrap()
        .send_after_ms
        .expect("queued positive draft must have send_after_ms") as i64;
    engine.step_send_tick(pos_send_after + 5_000);
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let sub_calls = jmap
        .method_calls()
        .into_iter()
        .filter(|(m, _)| m == "EmailSubmission/set")
        .count();
    assert_eq!(
        sub_calls, 1,
        "stepping past Undo-Send deadline must invoke exactly one EmailSubmission/set"
    );
    let db_check = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert!(
        db_check
            .get_draft_by_id("draft-send-positive")
            .unwrap()
            .is_none(),
        "transmitted draft must be deleted from local drafts table"
    );

    engine.shutdown();
    drop(dir);
}

#[test]
fn jmap_request_shape_golden_and_rfc8621_header_validation() {
    use mail_test_support::validate_jmap_email_property;
    use superapp_mail::jmap::EMAIL_GET_PROPS;

    // 1. Snapshot exact EMAIL_GET_PROPS wire contract & verify every entry passes RFC 8621 §4.1.2.2
    let expected_props = [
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
        "header:List-Unsubscribe",
        "header:List-Unsubscribe-Post",
    ];
    assert_eq!(EMAIL_GET_PROPS, expected_props);
    for p in EMAIL_GET_PROPS {
        assert!(
            validate_jmap_email_property(p).is_ok(),
            "EMAIL_GET_PROPS entry '{p}' must pass RFC 8621 validation"
        );
    }

    // 2. Verify strict RFC 8621 header-form table: allow :asURLs/:all on List-Unsubscribe,
    //    forbid :asText on List-Unsubscribe (case-insensitive), From, and Date!
    assert!(validate_jmap_email_property("header:List-Unsubscribe").is_ok());
    assert!(validate_jmap_email_property("header:List-Unsubscribe:asURLs").is_ok());
    assert!(validate_jmap_email_property("header:List-Unsubscribe:all").is_ok());
    assert!(validate_jmap_email_property("header:List-Unsubscribe:asURLs:all").is_ok());
    assert!(validate_jmap_email_property("header:List-Unsubscribe:asText").is_err());
    assert!(validate_jmap_email_property("header:list-unsubscribe:asText").is_err());
    assert!(validate_jmap_email_property("header:From:asText").is_err());
    assert!(validate_jmap_email_property("header:Date:asText").is_err());

    // 3. Verify live Email/query & Email/get request shapes sent by MailEngine
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(5, &media.fixture_base_url());
    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let _ = connect_fastmail(&engine);

    let calls = jmap.method_calls();
    let query_args = calls
        .iter()
        .find(|(m, _)| m == "Email/query")
        .map(|(_, a)| a)
        .expect("expected Email/query call");
    assert_eq!(query_args["calculateTotal"].as_bool(), Some(true));
    assert_eq!(
        query_args["sort"][0]["property"].as_str(),
        Some("receivedAt")
    );
    assert_eq!(
        query_args["sort"][0]["isAscending"].as_bool(),
        Some(false)
    );

    let get_args = calls
        .iter()
        .find(|(m, a)| m == "Email/get" && a["ids"].as_array().is_some_and(|ids| !ids.is_empty()))
        .map(|(_, a)| a)
        .expect("expected non-empty Email/get call");
    assert_eq!(get_args["fetchTextBodyValues"].as_bool(), Some(true));
    assert_eq!(get_args["fetchHTMLBodyValues"].as_bool(), Some(true));
    let sent_props: Vec<&str> = get_args["properties"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(sent_props, expected_props);

    engine.shutdown();
    drop(dir);
}

#[test]
fn jmap_interrupted_full_resync_resumes_prunes_deleted_threads_and_partial_thread_messages_and_keeps_mid_delta_mail() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(60, &media.fixture_base_url());
    // Add a 2-message surviving thread (`th-multi`: `em-multi-old` + `em-multi-keep`)
    jmap.insert_email(
        MockJmapEmail::simple(
            "em-multi-old",
            "th-multi",
            "mb-inbox",
            "Multi-Message Surviving Thread",
            1_730_000_010_000,
            false,
        ),
        false,
    );
    jmap.insert_email(
        MockJmapEmail::simple(
            "em-multi-keep",
            "th-multi",
            "mb-inbox",
            "Multi-Message Surviving Thread",
            1_730_000_020_000,
            false,
        ),
        false,
    );
    jmap.set_query_limit_cap(Some(20));

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let initial = connect_fastmail(&engine);
    assert_eq!(initial.threads.len(), 61);
    let multi_tid = initial
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-multi")
        .unwrap()
        .id
        .clone();
    assert_eq!(
        initial
            .threads
            .iter()
            .find(|t| t.id == multi_tid)
            .unwrap()
            .message_count,
        2
    );

    // Simulate expired state (`cannotCalculateChanges`): delete whole thread `em-0055` AND delete
    // ONLY `em-multi-old` inside surviving `th-multi`, then inject failure after page 1 of resync!
    jmap.delete_email("em-0055", false);
    jmap.delete_email("em-multi-old", false);
    jmap.expire_changes_state();
    jmap.set_fail_query_after(Some(1)); // page 0 succeeds (persists sync_cursor + resync_active=1), page 1 fails!

    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let _ = engine.drain_events();

    // Verify persistent `resync_active = true` survived the interruption on disk!
    {
        let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
        let acc = db.list_accounts().unwrap().remove(0);
        assert!(
            acc.resync_active,
            "resync_active MUST persist in SQLite across interrupted full resync!"
        );
        assert!(acc.resync_gen >= 1);
        assert!(!acc.backfill_done);
    }

    // Simulate full process restart: shut down old engine, start a brand new MailEngine on the same DB!
    engine.shutdown();

    // While resync is paused, a brand-new message arrives (newest-first, ALREADY passed page 0,
    // so ONLY delta sync can deliver it — and full resync prune MUST NOT delete it!).
    jmap.insert_email(
        MockJmapEmail::simple(
            "em-mid-resync-new",
            "th-mid-resync-new",
            "mb-inbox",
            "Arrived Mid-Resync",
            1_730_500_000_000,
            true,
        ),
        true,
    );
    jmap.set_fail_query_after(None);

    let mut cfg2 = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg2.fastmail_session_url = Some(jmap.session_url());
    cfg2.media_host_overrides = Some(media.host_overrides());
    use superapp_mail::CredentialStore;
    let creds2 = Arc::new(MemoryCredentialStore::default());
    creds2
        .set(
            &initial.accounts[0].id,
            &superapp_mail::StoredSecret::FastmailToken {
                token: "test-jmap-token".into(),
            },
        )
        .unwrap();
    let engine2 = MailEngine::start(cfg2, creds2, || {}).expect("restart MailEngine");
    engine2.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine2.drain_events();

    engine2.trigger_sync();
    engine2.wait_idle(Duration::from_secs(20)).unwrap();
    let mut final_h = None;
    for ev in engine2.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            final_h = Some(h);
        }
    }
    let final_h = final_h.expect("hydrated after resumed resync");
    assert!(final_h.accounts[0].backfill_done);
    assert!(final_h.accounts[0].last_error.is_none());

    // 1. Deleted whole thread MUST be pruned even though resync was interrupted and restarted!
    assert!(
        !final_h
            .threads
            .iter()
            .any(|t| t.remote_thread_id == "th-0055"),
        "interrupted + restarted full resync must still prune deleted thread th-0055"
    );
    // 2. Deleted message inside surviving thread MUST be pruned and message_count recomputed to 1!
    let db2 = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    let surviving_multi = db2
        .load_thread_with_messages(&multi_tid)
        .unwrap()
        .expect("th-multi must survive");
    assert_eq!(
        surviving_multi.messages.len(),
        1,
        "deleted message em-multi-old inside surviving thread must be pruned!"
    );
    assert_eq!(surviving_multi.messages[0].remote_message_id, "em-multi-keep");
    assert!(!db2.list_accounts().unwrap()[0].resync_active);

    // 3. Brand-new thread brought in by delta during resync MUST SURVIVE final prune!
    assert!(
        final_h
            .threads
            .iter()
            .any(|t| t.remote_thread_id == "th-mid-resync-new"),
        "mid-resync delta arrival MUST NOT be deleted by full-resync prune!"
    );

    engine2.shutdown();
    drop(dir);
}

#[test]
fn jmap_discard_draft_during_inflight_save_cleans_up_orphan_remote_draft() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(5, &media.fixture_base_url());
    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let initial = connect_fastmail(&engine);
    let acc_id = initial.accounts[0].id.clone();

    let draft = MailDraftRecord {
        id: "draft-race-orphan".into(),
        account_id: acc_id.clone(),
        alias_id: format!("{acc_id}:id:ident-1"),
        from_address: jmap.username(),
        from_name: "Fixture User".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "race@example.com".into(),
        cc: String::new(),
        subject: "Race Discard Draft".into(),
        body_plain: "Should be discarded and remote orphan destroyed".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    };

    // Pause the Email/set draft-create request on MockJmapServer!
    jmap.clear_method_calls();
    let barrier = jmap.install_barrier("Email/set");
    engine.dispatch_effect(
        Some(100),
        Effect::MailSaveDraft {
            draft: Box::new(draft),
        },
    );
    assert!(
        barrier.wait_arrived(Duration::from_secs(5)),
        "expected MailSaveDraft Email/set to hit RequestBarrier"
    );

    // While save is in-flight remotely, user discards the draft!
    engine.dispatch_effect(
        Some(101),
        Effect::MailDiscardDraft {
            account_id: acc_id,
            draft_id: "draft-race-orphan".into(),
            remote_draft_id: None,
        },
    );
    // Let the in-flight create complete: engine MUST see DiscardOrphanRemote and destroy the new remote draft!
    barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();

    let calls = jmap.method_calls();
    let destroyed_orphan = calls.iter().any(|(m, a)| {
        m == "Email/set" && a["destroy"].as_array().is_some_and(|d| !d.is_empty())
    });
    assert!(
        destroyed_orphan,
        "late Email/set create completing after Discard must issue Email/set destroy for the orphan remote draft! calls={calls:?}"
    );
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert!(db.get_draft_by_id("draft-race-orphan").unwrap().is_none());

    engine.shutdown();
    drop(dir);
}

#[test]
fn jmap_unread_ordering_barrier_stale_retry_supersede_session_isolation_and_reconnect_preserve() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(10, &media.fixture_base_url());

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let full = connect_fastmail(&engine);
    let acc_id = full.accounts[0].id.clone();
    let t0 = full.threads[0].clone();
    let em0 = t0.messages[0].remote_message_id.clone();
    assert!(t0.unread, "thread 0 starts unread");

    // 1. Hold old auto-read (unread=false) on RequestBarrier, then dispatch newer manual-unread (unread=true).
    //    Release old auto-read -> per-thread lock serializes A before B so server MUST end unread=true!
    let barrier = jmap.install_barrier("Email/set");
    engine.dispatch_effect(
        Some(10),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(false),
            starred: None,
        },
    );
    assert!(
        barrier.wait_arrived(Duration::from_secs(5)),
        "old auto-read Email/set must reach barrier"
    );
    engine.dispatch_effect(
        Some(11),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(true),
            starred: None,
        },
    );
    barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();

    let server_kws = jmap.email_keywords(&em0).unwrap();
    assert!(
        !server_kws.iter().any(|k| k == "$seen"),
        "serialized per-thread MailSetFlags must leave server UNREAD after old-read + newer-unread; kws={server_kws:?}"
    );
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let after_sync = engine
        .drain_events()
        .into_iter()
        .filter_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(
        after_sync.threads.iter().find(|t| t.id == t0.id).unwrap().unread,
        "subsequent sync must preserve manual Unread!"
    );

    // 2. Old failed read=true queued into pending_ops -> newer unread=true succeeds -> drain_pending_ops
    //    must NEVER replay the superseded read=true op!
    jmap.set_fail_next_email_set(1);
    engine.dispatch_effect(
        Some(12),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(false),
            starred: None,
        },
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert_eq!(
        db.due_pending_ops(i64::MAX, 20).unwrap().len(),
        1,
        "failed read=true must be queued in pending_ops"
    );
    drop(db);

    // Newer manual unread=true supersedes and strips the stale pending op!
    engine.dispatch_effect(
        Some(13),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(true),
            starred: None,
        },
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert_eq!(
        db.due_pending_ops(i64::MAX, 20).unwrap().len(),
        0,
        "newer MailSetFlags must supersede & remove older queued set_flags retry!"
    );

    // 3. Verify upsert_account on reconnect preserves sync_cursor, backfill_cursor, backfill_done, resync_gen, resync_active!
    db.begin_full_resync(&acc_id).unwrap();
    let before_reauth = db.get_account(&acc_id).unwrap().unwrap();
    assert!(before_reauth.resync_active && before_reauth.resync_gen >= 1);
    let saved_gen = before_reauth.resync_gen;
    let saved_cursor = before_reauth.sync_cursor.clone();

    let mut fresh_reauth = before_reauth.clone();
    fresh_reauth.sync_cursor = String::new();
    fresh_reauth.backfill_cursor = String::new();
    fresh_reauth.backfill_done = false;
    fresh_reauth.resync_gen = 0;
    fresh_reauth.resync_active = false;
    fresh_reauth.display_name = "Reconnected User".into();
    db.upsert_account(&fresh_reauth).unwrap();
    let after_reauth = db.get_account(&acc_id).unwrap().unwrap();
    assert_eq!(after_reauth.display_name, "Reconnected User");
    assert_eq!(after_reauth.resync_gen, saved_gen, "reconnect must preserve resync_gen");
    assert!(after_reauth.resync_active, "reconnect must preserve resync_active");
    assert_eq!(after_reauth.sync_cursor, saved_cursor, "reconnect must preserve sync_cursor");

    // 4. Cross-session persisted pending_ops effect_id isolation: enqueue a pending op with effect_id=1,
    //    restart MailEngine -> startup MUST clear stale effect_id so it never emits effect_id=1 in new session!
    db.enqueue_pending_op(
        &acc_id,
        "set_flags",
        &serde_json::json!({
            "thread_ids": [t0.id],
            "unread": true,
            "starred": serde_json::Value::Null,
            "session_id": "old-session-uuid",
        })
        .to_string(),
        Some(1),
    )
    .unwrap();
    drop(db);
    engine.shutdown_checked(Duration::from_secs(5)).unwrap();

    let creds2 = Arc::new(MemoryCredentialStore::default());
    creds2
        .set(
            &acc_id,
            &StoredSecret::FastmailToken {
                token: "test-jmap-token".into(),
            },
        )
        .unwrap();
    let mut cfg2 = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg2.fastmail_session_url = Some(jmap.session_url());
    cfg2.media_host_overrides = Some(media.host_overrides());
    let engine2 = MailEngine::start(cfg2, creds2, || {}).unwrap();
    engine2.wait_idle(Duration::from_secs(10)).unwrap();
    let db2 = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    let ops_after_restart = db2.due_pending_ops(i64::MAX, 20).unwrap();
    assert!(
        ops_after_restart.iter().all(|o| o.effect_id.is_none()),
        "MailEngine::start must clear stale cross-session pending_ops.effect_id!"
    );
    drop(db2);
    engine2.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn jmap_anchor_not_found_with_isolated_delta_cached_later_page_still_restarts_from_zero() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let all_ids = jmap.seed_mailbox(650, &media.fixture_base_url());
    jmap.set_query_limit_cap(Some(150));
    // Pause after 2 pages (300 emails fetched: em-0000..em-0299; anchor is em-0299 at offset 300).
    jmap.set_fail_query_after(Some(2));

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let partial = connect_fastmail(&engine);
    let acc_id = partial.accounts[0].id.clone();
    assert_eq!(partial.threads.len(), 300);

    // Simulate a mid-backfill delta caching an isolated later-page message (`em-0600`) while
    // `em-0300..em-0599` are STILL unfetched!
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    db.upsert_thread(&superapp_core::MailThreadRecord {
        id: format!("{acc_id}:t:th-0600"),
        account_id: acc_id.clone(),
        account_label: "Fixture User".into(),
        remote_thread_id: "th-0600".into(),
        folder: MailFolder::Inbox,
        subject: "Delta-cached isolated #600".into(),
        snippet: "isolated".into(),
        from_name: "Sender".into(),
        from_email: "s@example.com".into(),
        last_message_at: 1_730_000_000_000,
        time_label: "10:00".into(),
        unread: false,
        starred: false,
        has_attachments: false,
        has_draft: false,
        message_count: 1,
        messages_loaded: false,
        messages: vec![],
    })
    .unwrap();
    db.upsert_message(
        &superapp_core::MailMessageRecord {
            id: format!("{acc_id}:m:em-0600"),
            thread_id: format!("{acc_id}:t:th-0600"),
            account_id: acc_id.clone(),
            remote_message_id: "em-0600".into(),
            rfc_message_id: None,
            in_reply_to: None,
            references: None,
            from_name: "Sender".into(),
            from_email: "s@example.com".into(),
            reply_to: None,
            to: vec![],
            cc: vec![],
            date_ms: 1_730_000_000_000,
            date_label: "10:00".into(),
            unread: false,
            starred: false,
            is_draft: false,
            body_plain: "delta".into(),
            has_html: false,
            reader_doc: None,
            original_doc: None,
            attachments: vec![],
            inline_parts: vec![],
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        },
        "inbox",
        None,
        None,
    )
    .unwrap();
    drop(db);

    // Now delete the FIRST 450 messages remotely (including anchor em-0299!).
    // Remaining 200 messages are em-0450..em-0649. A naive 1-page step-back to position 150 would land on
    // em-0600..em-0649, see cached em-0600, and SKIP em-0450..em-0599 forever!
    for id in &all_ids[..450] {
        jmap.delete_email(id, false);
    }
    jmap.set_fail_query_after(None);

    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(20)).unwrap();
    let _ = engine.drain_events();

    assert!(
        jmap.anchor_not_found_count() >= 1,
        "test must trigger real anchorNotFound"
    );
    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    for idx in 450..650 {
        let tid = format!("{acc_id}:t:th-{idx:04}");
        assert!(
            db.load_thread_with_messages(&tid).unwrap().is_some(),
            "unconditional restart-from-0 on anchorNotFound must NOT skip {tid} even when em-0600 was delta-cached!"
        );
    }
    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn jmap_late_failed_read_after_newer_unread_never_enqueues_or_replays_after_restart() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(6, &media.fixture_base_url());

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let full = connect_fastmail(&engine);
    let acc_id = full.accounts[0].id.clone();
    let t0 = full.threads[0].clone();
    let em0 = t0.messages[0].remote_message_id.clone();
    assert!(t0.unread);

    // Exact race scenario:
    // 1) Arm RequestBarrier on Email/set AND fail that first Email/set (A: read=true)!
    // 2) Dispatch A (read=true); wait until A reaches the server barrier (in-flight!).
    // 3) While A is in-flight, accept B (manual unread=true)!
    // 4) Release A -> A FAILS remotely after B was already accepted!
    //    A MUST re-check `thread_flag_gen` atomically before enqueueing and NOT insert a stale
    //    `pending_ops` row! B completes cleanly; restart engine; trigger sync -> server & UI stay UNREAD!
    let barrier = jmap.install_barrier("Email/set");
    jmap.set_fail_next_email_set(1);
    engine.dispatch_effect(
        Some(30),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(false),
            starred: None,
        },
    );
    assert!(
        barrier.wait_arrived(Duration::from_secs(5)),
        "in-flight A (read=true) must reach barrier"
    );
    engine.dispatch_effect(
        Some(31),
        Effect::MailSetFlags {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            unread: Some(true),
            starred: None,
        },
    );
    // Deterministically observe that the worker has accepted B (which synchronously writes
    // unread=true to SQLite and bumps `thread_flag_gen` under the same lock) BEFORE releasing A!
    let db_path = dir.path().join("data/superapp.db");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut b_accepted = false;
    while std::time::Instant::now() < deadline {
        if let Ok(db) = MailDb::open(&db_path)
            && let Ok(Some(thr)) = db.load_thread_with_messages(&t0.id)
            && thr.unread
        {
            b_accepted = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(
        b_accepted,
        "worker must accept B (unread=true in SQLite + generation bump) before releasing A's barrier!"
    );
    barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();

    let db = MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert_eq!(
        db.due_pending_ops(i64::MAX, 20).unwrap().len(),
        0,
        "late-failing superseded in-flight A MUST NOT enqueue a stale pending_ops row!"
    );
    drop(db);
    engine.shutdown_checked(Duration::from_secs(5)).unwrap();

    // Restart MailEngine cleanly and run sync -> server & UI MUST still be UNREAD!
    let creds2 = Arc::new(MemoryCredentialStore::default());
    creds2
        .set(
            &acc_id,
            &StoredSecret::FastmailToken {
                token: "test-jmap-token".into(),
            },
        )
        .unwrap();
    let mut cfg2 = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg2.fastmail_session_url = Some(jmap.session_url());
    cfg2.media_host_overrides = Some(media.host_overrides());
    let engine2 = MailEngine::start(cfg2, creds2, || {}).unwrap();
    engine2.trigger_sync();
    engine2.wait_idle(Duration::from_secs(10)).unwrap();
    let after_restart = engine2
        .drain_events()
        .into_iter()
        .filter_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(
        after_restart.threads.iter().find(|t| t.id == t0.id).unwrap().unread,
        "after restart + sync, manual Unread MUST survive with zero stale retry replay!"
    );
    assert!(
        !jmap.email_keywords(&em0).unwrap().iter().any(|k| k == "$seen"),
        "server must remain UNREAD after restart!"
    );
    engine2.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}

#[test]
fn jmap_move_folder_ordering_supersede_sqlite_reassert_and_delete_ack_work() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(4, &media.fixture_base_url());

    let (dir, engine) = start_jmap_engine(&jmap, Some(&media));
    let initial = connect_fastmail(&engine);
    let acc_id = initial.accounts[0].id.clone();
    let t0 = initial.threads[0].clone();
    let t1 = initial.threads[1].clone();
    let db_path = dir.path().join("data/superapp.db");

    // 1. Concurrent stale SQLite write during in-flight Archive MUST be overridden before Ack!
    let barrier = jmap.install_barrier("Email/set");
    engine.dispatch_effect(
        Some(201),
        Effect::MailMoveFolder {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            folder: MailFolder::Archive,
        },
    );
    assert!(barrier.wait_arrived(Duration::from_secs(5)));
    // Simulate a pre-mutation delta/backfill overwriting SQLite back to Inbox while Archive is in-flight!
    {
        let db = MailDb::open(&db_path).unwrap();
        db.set_thread_folder(std::slice::from_ref(&t0.id), MailFolder::Inbox).unwrap();
    }
    barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let evs = engine.drain_events();
    assert!(
        evs.iter().any(|e| matches!(
            e,
            MailEvent::EffectOutcome {
                effect_id: Some(201),
                ok: true,
                ..
            }
        )),
        "MailMoveFolder must emit EffectOutcome(ok: true) so optimistic_folder clears cleanly!"
    );
    let last_hyd = evs
        .iter()
        .filter_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .next_back()
        .expect("expected fresh Hydrated before Ack");
    assert_eq!(
        last_hyd.threads.iter().find(|t| t.id == t0.id).unwrap().folder,
        MailFolder::Archive,
        "SQLite re-assertion on MailMoveFolder Ok must override any concurrent pre-mutation sync write!"
    );

    // 2. Late-failing superseded MoveFolder(Trash) after newer MoveFolder(Inbox) must never enqueue retry!
    let fail_barrier = jmap.install_barrier("Email/set");
    jmap.set_fail_next_email_set(1);
    engine.dispatch_effect(
        Some(202),
        Effect::MailMoveFolder {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            folder: MailFolder::Trash,
        },
    );
    assert!(fail_barrier.wait_arrived(Duration::from_secs(5)));
    engine.dispatch_effect(
        Some(203),
        Effect::MailMoveFolder {
            account_id: acc_id.clone(),
            thread_ids: vec![t0.id.clone()],
            folder: MailFolder::Inbox,
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(db) = MailDb::open(&db_path)
            && let Ok(Some(thr)) = db.load_thread_with_messages(&t0.id)
            && thr.folder == MailFolder::Inbox
        {
            break;
        }
        std::thread::yield_now();
    }
    fail_barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let _ = engine.drain_events();
    {
        let db = MailDb::open(&db_path).unwrap();
        assert_eq!(
            db.due_pending_ops(i64::MAX, 20).unwrap().len(),
            0,
            "superseded failing MoveFolder(Trash) must never enqueue a stale retry!"
        );
        assert_eq!(
            db.load_thread_with_messages(&t0.id).unwrap().unwrap().folder,
            MailFolder::Inbox
        );
    }

    // 3. MailPermanentDelete must emit EffectOutcome(ok: true) so optimistic_deleted clears cleanly!
    engine.dispatch_effect(
        Some(204),
        Effect::MailPermanentDelete {
            account_id: acc_id,
            thread_ids: vec![t1.id.clone()],
        },
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let del_evs = engine.drain_events();
    assert!(
        del_evs.iter().any(|e| matches!(
            e,
            MailEvent::EffectOutcome {
                effect_id: Some(204),
                ok: true,
                ..
            }
        )),
        "MailPermanentDelete must emit EffectOutcome(ok: true)!"
    );

    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(dir);
}
