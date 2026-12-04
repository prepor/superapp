//! Real `BridgeRuntime` + `MailEngine` + `MockJmapServer` + `MockMediaServer` integration test
//! verifying the exact Android JNI command/snapshot/wake_seq/Tick boundary end-to-end.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mail_test_support::{MockJmapServer, MockMediaServer};
use superapp_android::{BridgeRuntime, dispatch_on_runtime};
use superapp_core::Effect;
use superapp_mail::{MailEngine, MailEngineConfig, MemoryCredentialStore};

#[test]
fn android_jni_bridge_runtime_syncs_mock_jmap_increments_wake_seq_and_drives_tick() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(80, &media.fixture_base_url());
    jmap.set_query_limit_cap(Some(25));
    jmap.set_reject_downloads(true);

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg.is_android = true;
    cfg.fastmail_session_url = Some(jmap.session_url());
    cfg.media_host_overrides = Some(media.host_overrides());

    let wake_seq = Arc::new(AtomicU64::new(0));
    let wake_cb = Arc::clone(&wake_seq);
    let creds = Arc::new(MemoryCredentialStore::default());
    let engine = Arc::new(
        MailEngine::start(cfg, creds, move || {
            wake_cb.fetch_add(1, Ordering::Release);
        })
        .expect("start android MailEngine"),
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("initial idle");

    let mut rt = BridgeRuntime::with_engine(1, Arc::clone(&engine), Arc::clone(&wake_seq));
    let seq_before = rt.wake_seq();

    // Connect Fastmail through engine, wait idle, then poll via Android CoreCommand::Tick!
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "android-jmap-tok".into(),
            display_name: "Android Fastmail".into(),
        },
    );
    engine
        .wait_idle(Duration::from_secs(20))
        .expect("android backfill idle");

    assert!(
        rt.wake_seq() > seq_before,
        "MailEngine wake callback must increment per-runtime wake_seq"
    );

    let snap_json =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":1000,"windowActive":true}"#, None)
            .expect("tick dispatch");
    let snap: serde_json::Value = serde_json::from_str(&snap_json).expect("decode snapshot JSON");
    assert!(snap["lastError"].is_null());

    // Inbox ListView must now show live synced threads from MockJmapServer
    let inbox_pid = snap["loci"][0]["mainPanelIds"][0].as_u64().unwrap();
    let inbox_panel = &snap["panels"][&inbox_pid.to_string()];
    let lv = inbox_panel["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"].as_str() == Some("listView"))
        .map(|b| &b["model"])
        .expect("expected inbox ListView");
    let total_count = lv["totalCount"].as_u64().unwrap();
    assert!(
        total_count >= 50,
        "expected synced Inbox threads in Android snapshot, got {total_count}"
    );
    assert!(
        jmap.download_requests().is_empty(),
        "Android sync must NEVER download attachments"
    );

    // Tap first unread thread to preview, verify click marks it read & pushes MailSetFlags!
    let unread_key = lv["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["unread"].as_bool() == Some(true))
        .expect("expected at least one unread thread")["key"]
        .as_str()
        .unwrap()
        .to_string();
    dispatch_on_runtime(
        &mut rt,
        &format!(
            r#"{{"type":"tapListRow","panelId":{inbox_pid},"rowKey":"{unread_key}","openFocused":false}}"#
        ),
        None,
    )
    .expect("tap unread row");
    // Tapping a row explicitly in click_listview_row opens/marks read immediately -> verify read & MailSetFlags dispatched!
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("read flag sync idle");
    assert!(!rt.state.is_thread_unread(&unread_key));

    engine.shutdown();
    drop(rt);
    drop(dir);
}

#[test]
fn android_jni_dwell_timing_uses_fresh_clock_and_pauses_when_window_inactive() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(10, &media.fixture_base_url());

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg.is_android = true;
    cfg.fastmail_session_url = Some(jmap.session_url());
    cfg.media_host_overrides = Some(media.host_overrides());

    let wake_seq = Arc::new(AtomicU64::new(0));
    let wake_cb = Arc::clone(&wake_seq);
    let creds = Arc::new(MemoryCredentialStore::default());
    let engine = Arc::new(
        MailEngine::start(cfg, creds, move || {
            wake_cb.fetch_add(1, Ordering::Release);
        })
        .expect("start android MailEngine"),
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();

    let mut rt = BridgeRuntime::with_engine(1, Arc::clone(&engine), Arc::clone(&wake_seq));
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "dwell-tok".into(),
            display_name: "Dwell Fastmail".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).unwrap();

    // Cold boot Tick at T0=1000: unread threads MUST stay unread before user interaction.
    rt.set_test_clock_ms(1000);
    let snap_raw =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":1000,"windowActive":true}"#, None)
            .expect("cold tick");
    let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
    assert!(
        snap["nextTimerDelayMs"].is_null(),
        "idle cold boot must not schedule any timer"
    );

    let inbox_pid = snap["loci"][0]["mainPanelIds"][0].as_u64().unwrap();
    let rows = snap["panels"][&inbox_pid.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"].as_str() == Some("listView"))
        .unwrap()["model"]["rows"]
        .as_array()
        .unwrap();
    let unread_keys: Vec<String> = rows
        .iter()
        .filter(|r| r["unread"].as_bool() == Some(true))
        .map(|r| r["key"].as_str().unwrap().to_string())
        .collect();
    assert!(unread_keys.len() >= 2, "need at least 2 unread threads");
    let target_tid = unread_keys[0].clone();
    let instant_tid = unread_keys[1].clone();

    // Advance virtual clock to T0+600 = 1600ms, then focus Inbox (user interacts without switching
    // threads -> arms fresh 650ms fallback dwell on the cold-boot unread preview at t=1600!).
    rt.set_test_clock_ms(1600);
    let preview_raw = dispatch_on_runtime(
        &mut rt,
        &format!(r#"{{"type":"focusPanel","panelId":{inbox_pid}}}"#),
        None,
    )
    .expect("focus inbox at 1600");
    let preview_snap: serde_json::Value = serde_json::from_str(&preview_raw).unwrap();
    assert_eq!(
        preview_snap["nextTimerDelayMs"].as_u64(),
        Some(650),
        "interacting at t=1600 with cold-boot unread preview must schedule 650ms dwell timer"
    );
    assert!(rt.state.is_thread_unread(&target_tid));

    // Tick at T0+700 = 1700ms (only 100ms after 1600): MUST stay unread!
    // (Regression guard: stale-clock bug stamped interaction at 1000 and marked read at 1700!)
    let t1700_raw =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":1700,"windowActive":true}"#, None)
            .expect("tick 1700");
    let t1700: serde_json::Value = serde_json::from_str(&t1700_raw).unwrap();
    assert!(
        rt.state.is_thread_unread(&target_tid),
        "thread must remain unread after only 100ms dwell (t=1600 -> t=1700)"
    );
    assert_eq!(t1700["nextTimerDelayMs"].as_u64(), Some(550));

    // Background / lose focus at 2000 -> even after 1000ms inactive, MUST stay unread & clear timer!
    rt.set_test_clock_ms(2000);
    let bg_raw = dispatch_on_runtime(
        &mut rt,
        r#"{"type":"setWindowActive","active":false}"#,
        None,
    )
    .expect("pause window");
    let bg_snap: serde_json::Value = serde_json::from_str(&bg_raw).unwrap();
    assert!(bg_snap["nextTimerDelayMs"].is_null());

    dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":3000,"windowActive":false}"#, None)
        .expect("tick while backgrounded");
    assert!(
        rt.state.is_thread_unread(&target_tid),
        "inactive/backgrounded window must NEVER auto-mark read"
    );

    // Regain focus at 3100 -> re-arms fresh 650ms dwell (deadline = 3750).
    rt.set_test_clock_ms(3100);
    let fg_raw = dispatch_on_runtime(
        &mut rt,
        r#"{"type":"setWindowActive","active":true}"#,
        None,
    )
    .expect("resume window");
    let fg_snap: serde_json::Value = serde_json::from_str(&fg_raw).unwrap();
    assert_eq!(fg_snap["nextTimerDelayMs"].as_u64(), Some(650));

    // Tick at 3500 (400ms after refocus) -> still unread!
    dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":3500,"windowActive":true}"#, None)
        .expect("tick 3500");
    assert!(rt.state.is_thread_unread(&target_tid));

    // Tick at 3760 (>= 650ms after refocus at 3100) -> NOW marked read & timer cleared!
    let done_raw =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":3760,"windowActive":true}"#, None)
            .expect("tick 3760");
    let done_snap: serde_json::Value = serde_json::from_str(&done_raw).unwrap();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    assert!(
        !rt.state.is_thread_unread(&target_tid),
        "thread must be marked read once 650ms active dwell matures"
    );
    assert!(done_snap["nextTimerDelayMs"].is_null());

    // Explicitly focusing another unread mail via OpenNavTarget(asPreview: true) marks it Read
    // INSTANTLY (0ms optimistically, even while JMAP Email/set is held on a barrier!).
    let barrier = jmap.install_barrier("Email/set");
    rt.set_test_clock_ms(4000);
    let open_raw = dispatch_on_runtime(
        &mut rt,
        &format!(
            r#"{{"type":"openNavTarget","panelId":{inbox_pid},"kind":"mail.thread","arg":"{instant_tid}","label":"Preview","asPreview":true}}"#
        ),
        None,
    )
    .expect("instant optimistic openNavTarget");
    let open_snap: serde_json::Value = serde_json::from_str(&open_raw).unwrap();
    assert!(
        barrier.wait_arrived(Duration::from_secs(5)),
        "OpenNavTarget on unread mail must immediately dispatch Email/set"
    );
    assert!(
        !rt.state.is_thread_unread(&instant_tid),
        "OpenNavTarget on unread mail must mark it Read at 0ms before server responds!"
    );
    assert!(open_snap["nextTimerDelayMs"].is_null());
    barrier.release();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    let remote_mid = instant_tid.rsplit(':').next().unwrap().replace("th-", "em-");
    assert!(
        jmap.email_keywords(&remote_mid)
            .unwrap_or_default()
            .contains(&"$seen".to_string()),
        "server must receive $seen once Email/set completes"
    );

    engine.shutdown();
    drop(rt);
    drop(dir);
}

#[test]
fn android_jni_background_flushes_dirty_draft_within_debounce_and_preserves_drain_gap_wake_seq() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    jmap.seed_mailbox(5, &media.fixture_base_url());

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg.is_android = true;
    cfg.fastmail_session_url = Some(jmap.session_url());
    cfg.media_host_overrides = Some(media.host_overrides());

    let wake_seq = Arc::new(AtomicU64::new(0));
    let wake_cb = Arc::clone(&wake_seq);
    let creds = Arc::new(MemoryCredentialStore::default());
    let engine = Arc::new(
        MailEngine::start(cfg, creds, move || {
            wake_cb.fetch_add(1, Ordering::Release);
        })
        .expect("start android MailEngine"),
    );
    engine.wait_idle(Duration::from_secs(10)).unwrap();

    let mut rt = BridgeRuntime::with_engine(1, Arc::clone(&engine), Arc::clone(&wake_seq));
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "bg-flush-tok".into(),
            display_name: "BG Flush Fastmail".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).unwrap();

    rt.set_test_clock_ms(1000);
    let init_snap_raw =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":1000,"windowActive":true}"#, None)
            .expect("initial drain tick");
    let init_snap: serde_json::Value = serde_json::from_str(&init_snap_raw).unwrap();
    let drained_seq = init_snap["mailWakeSeq"].as_u64().expect("mailWakeSeq present");
    assert_eq!(
        drained_seq,
        rt.wake_seq(),
        "snapshot mailWakeSeq must match wake_seq drained before drain_events"
    );

    // 1. Drain-to-commit wake gap proof: simulate an event arriving right AFTER snapshot drain!
    //    `rt.wake_seq()` advances past `init_snap["mailWakeSeq"]`, so Kotlin's `seq != lastMailWakeSeq`
    //    check is GUARANTEED to trigger a follow-up Tick and never lose the event!
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(10)).unwrap();
    assert!(
        rt.wake_seq() > drained_seq,
        "event emitted after snapshot drain must advance wake_seq ({}) past snapshot mailWakeSeq ({drained_seq})",
        rt.wake_seq()
    );
    let post_gap_raw =
        dispatch_on_runtime(&mut rt, r#"{"type":"tick","nowMs":1050,"windowActive":true}"#, None)
            .expect("follow-up drain tick");
    let post_gap: serde_json::Value = serde_json::from_str(&post_gap_raw).unwrap();
    assert_eq!(post_gap["mailWakeSeq"].as_u64(), Some(rt.wake_seq()));

    // 2. Background draft-edit flush proof: open a compose draft, type into it at t=1100 (1500ms debounce),
    //    and immediately background (`SetWindowActive(false)`) at t=1200 (<1500ms!).
    //    SetWindowActive(false) MUST flush MailSaveDraft immediately to MailEngine -> JMAP Email/set create!
    let inbox_pid = post_gap["loci"][0]["mainPanelIds"][0].as_u64().unwrap();
    rt.set_test_clock_ms(1100);
    let open_draft_raw = dispatch_on_runtime(
        &mut rt,
        &format!(
            r#"{{"type":"openNavTarget","panelId":{inbox_pid},"kind":"mail.draft","arg":"new","label":"Compose","asPreview":false}}"#
        ),
        None,
    )
    .expect("open draft");
    let open_draft: serde_json::Value = serde_json::from_str(&open_draft_raw).unwrap();
    let draft_pid = open_draft["focusedPanelId"].as_u64().unwrap();

    dispatch_on_runtime(
        &mut rt,
        &format!(
            r#"{{"type":"setFormField","panelId":{draft_pid},"fieldId":"to","value":"urgent@example.com"}}"#
        ),
        None,
    )
    .expect("set to field");
    dispatch_on_runtime(
        &mut rt,
        &format!(
            r#"{{"type":"updateEditor","panelId":{draft_pid},"content":"Don't lose this edit on Home!"}}"#
        ),
        None,
    )
    .expect("edit draft body");

    jmap.clear_method_calls();
    // Only 100ms elapsed (< 1500ms debounce) when user hits Home -> SetWindowActive(false)!
    rt.set_test_clock_ms(1200);
    dispatch_on_runtime(
        &mut rt,
        r#"{"type":"setWindowActive","active":false}"#,
        None,
    )
    .expect("background flush");
    engine.wait_idle(Duration::from_secs(10)).unwrap();

    let created_remote_draft = jmap.method_calls().iter().any(|(m, args)| {
        m == "Email/set" && args["create"].as_object().is_some_and(|c| !c.is_empty())
    });
    assert!(
        created_remote_draft,
        "SetWindowActive(false) within 1500ms debounce MUST immediately flush dirty draft via MailSaveDraft -> JMAP Email/set create!"
    );

    engine.shutdown_checked(Duration::from_secs(5)).unwrap();
    drop(rt);
    drop(dir);
}
