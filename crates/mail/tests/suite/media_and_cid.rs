use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mail_test_support::{MockJmapAttachment, MockJmapEmail, MockJmapServer, MockMediaServer};
use superapp_core::{
    DocBlock, Effect, InlineSpan, MailThreadRecord, PanelKey, RichDoc, ShellState,
    mail_draft_fingerprint,
};
use superapp_mail::{MailEngine, MailEngineConfig, MailEvent, MemoryCredentialStore};

fn start_engine(
    jmap: &MockJmapServer,
    media: &MockMediaServer,
) -> (tempfile::TempDir, MailEngine) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
    cfg.fastmail_session_url = Some(jmap.session_url());
    cfg.media_host_overrides = Some(media.host_overrides());
    let creds = Arc::new(MemoryCredentialStore::default());
    let engine = MailEngine::start(cfg, creds, || {}).expect("start MailEngine");
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("initial idle");
    let _ = engine.drain_events();
    (dir, engine)
}

fn collect_doc_images(doc: &RichDoc) -> HashMap<String, (Option<String>, bool, String)> {
    let mut out = HashMap::new();
    fn walk_spans(
        spans: &[InlineSpan],
        out: &mut HashMap<String, (Option<String>, bool, String)>,
    ) {
        for s in spans {
            if let InlineSpan::InlineImage {
                hash,
                local_path,
                failed,
                alt,
                ..
            } = s
            {
                out.insert(hash.clone(), (local_path.clone(), *failed, alt.clone()));
            }
        }
    }
    fn walk_blocks(
        blocks: &[DocBlock],
        out: &mut HashMap<String, (Option<String>, bool, String)>,
    ) {
        for b in blocks {
            match b {
                DocBlock::Image {
                    hash,
                    local_path,
                    failed,
                    alt,
                    ..
                } => {
                    out.insert(hash.clone(), (local_path.clone(), *failed, alt.clone()));
                }
                DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                    walk_spans(spans, out);
                }
                DocBlock::Table { headers, rows, .. } => {
                    for c in headers {
                        walk_spans(c, out);
                    }
                    for r in rows {
                        for c in r {
                            walk_spans(c, out);
                        }
                    }
                }
                DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                    walk_blocks(blocks, out);
                }
                DocBlock::List { items, .. } => {
                    for it in items {
                        walk_blocks(it, out);
                    }
                }
                DocBlock::Columns { cols } => {
                    for col in cols {
                        walk_blocks(col, out);
                    }
                }
                DocBlock::CodeBlock { .. }
                | DocBlock::Rule
                | DocBlock::ButtonLink { .. }
                | DocBlock::Media { .. }
                | DocBlock::BarChart { .. }
                | DocBlock::SegmentedBar { .. } => {}
            }
        }
    }
    walk_blocks(&doc.blocks, &mut out);
    out
}

fn load_thread(engine: &MailEngine, thread_id: &str) -> MailThreadRecord {
    engine.dispatch_effect(
        Some(100),
        Effect::MailLoadThread {
            thread_id: thread_id.to_string(),
        },
    );
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("load_thread idle");
    engine
        .drain_events()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            MailEvent::ThreadLoaded(t) if t.id == thread_id => Some(*t),
            _ => None,
        })
        .expect("expected ThreadLoaded event")
}

#[test]
fn remote_images_table_cid_data_tracker_404_redirect_and_retry_work() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let base = media.fixture_base_url();
    jmap.seed_mailbox(5, &base);

    // Add a flaky-once image thread for transient-error retry verification
    let mut flaky = MockJmapEmail::simple(
        "em-flaky",
        "th-flaky",
        "mb-inbox",
        "Flaky Image Retry Thread",
        1_730_000_050_000,
        true,
    );
    flaky.body_html = Some(format!(
        r#"<html><body><p><img src="{base}/flaky-once.png" alt="Flaky Chart" width="120" height="80" /></p></body></html>"#
    ));
    jmap.insert_email(flaky, false);

    let (dir, engine) = start_engine(&jmap, &media);
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "tok".into(),
            display_name: "FM".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).expect("sync idle");
    let hydration = engine
        .drain_events()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .expect("hydrated");

    // Privacy invariant: zero media fetches during sync!
    assert!(media.requests().is_empty());

    let t0_id = hydration
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-0000")
        .unwrap()
        .id
        .clone();
    let t1_id = hydration
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-0001")
        .unwrap()
        .id
        .clone();
    let t_flaky_id = hydration
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-flaky")
        .unwrap()
        .id
        .clone();

    // Fetch all remote images + cid inline images for thread 0
    let loaded0_pre = load_thread(&engine, &t0_id);
    let m0_id = loaded0_pre.messages[0].id.clone();
    let urls = vec![
        format!("{base}/hero.png"),
        format!("{base}/cell.jpg"),
        format!("{base}/redirect-hero.png"),
        format!("{base}/missing.png"),
        format!("{base}/tiny-1x1.png"),
    ];
    engine.dispatch_effect(
        Some(2),
        Effect::MailFetchImages {
            message_id: m0_id,
            urls,
        },
    );
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("image fetch idle");
    engine.flush_images_now();
    engine
        .wait_idle(Duration::from_secs(10))
        .expect("flush idle");
    let _ = engine.drain_events();

    let loaded0 = load_thread(&engine, &t0_id);
    let doc0 = loaded0.messages[0]
        .original_doc
        .as_ref()
        .expect("original_doc for newsletter");
    let imgs = collect_doc_images(doc0);

    let check_ready = |alt_name: &str| {
        let (_, (lp, failed, _)) = imgs
            .iter()
            .find(|(_, (_, _, alt))| alt == alt_name)
            .unwrap_or_else(|| panic!("missing image alt={alt_name}; got {imgs:?}"));
        assert!(!failed, "expected {alt_name} to succeed, got failed=true");
        let path = lp
            .as_deref()
            .unwrap_or_else(|| panic!("expected local_path for {alt_name}"));
        assert!(Path::new(path).exists(), "cached image file missing: {path}");
    };
    check_ready("Hero Banner");
    check_ready("Table Cell Photo");
    check_ready("Redirected Badge");
    check_ready("CID Logo");
    check_ready("Data Raster");

    // 404 image must be marked failed=true (never stuck loading!)
    let (_, (miss_lp, miss_failed, _)) = imgs
        .iter()
        .find(|(_, (_, _, alt))| alt == "Missing Chart")
        .expect("Missing Chart entry");
    assert!(miss_lp.is_none());
    assert!(*miss_failed, "404 image must have failed=true");

    // 1x1 tracker (neutral filename + NO HTML width/height attributes!) must hit HTTP,
    // get decoded as 1x1 BlockedTracker, and be stripped completely out of the patched RichDoc!
    assert!(
        media.requests().iter().any(|p| p == "/tiny-1x1.png"),
        "neutral-named 1x1 tracker must reach HTTP decode check"
    );
    let tracker_hash = superapp_mail::html::url_hash(&format!("{base}/tiny-1x1.png"));
    assert!(
        !imgs.contains_key(&tracker_hash),
        "decoded 1x1 tracker must be stripped completely from RichDoc"
    );
    let db = superapp_mail::MailDb::open(&dir.path().join("data/superapp.db")).unwrap();
    assert_eq!(
        db.all_images_map()
            .unwrap()
            .get(&tracker_hash)
            .map(|e| e.status.as_str()),
        Some("blocked_tracker")
    );
    drop(db);

    // CID-only thread (P1-2 regression guard): empty remote urls list STILL fetches cid: inline!
    let loaded1_pre = load_thread(&engine, &t1_id);
    let m1_id = loaded1_pre.messages[0].id.clone();
    engine.dispatch_effect(
        Some(3),
        Effect::MailFetchImages {
            message_id: m1_id,
            urls: Vec::new(),
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("cid-only idle");
    engine.flush_images_now();
    engine.wait_idle(Duration::from_secs(10)).expect("cid-only flush");
    let _ = engine.drain_events();
    let loaded1 = load_thread(&engine, &t1_id);
    let imgs1 = collect_doc_images(loaded1.messages[0].original_doc.as_ref().unwrap());
    let (_, (cid1_lp, cid1_failed, _)) = imgs1
        .iter()
        .find(|(_, (_, _, alt))| alt == "CID Shot")
        .expect("CID Shot");
    assert!(!cid1_failed);
    assert!(cid1_lp.as_deref().is_some_and(|p| Path::new(p).exists()));

    // Flaky image: 1st fetch returns HTTP 500 -> failed=true; 2nd fetch succeeds!
    let loaded_flaky_pre = load_thread(&engine, &t_flaky_id);
    let m_flaky_id = loaded_flaky_pre.messages[0].id.clone();
    let flaky_url = format!("{base}/flaky-once.png");
    engine.dispatch_effect(
        Some(4),
        Effect::MailFetchImages {
            message_id: m_flaky_id.clone(),
            urls: vec![flaky_url.clone()],
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("flaky 1 idle");
    engine.flush_images_now();
    engine.wait_idle(Duration::from_secs(10)).expect("flaky 1 flush");
    let _ = engine.drain_events();
    let loaded_flaky_1 = load_thread(&engine, &t_flaky_id);
    let imgs_f1 = collect_doc_images(loaded_flaky_1.messages[0].original_doc.as_ref().unwrap());
    assert!(imgs_f1.values().all(|(lp, failed, _)| lp.is_none() && *failed));

    // Retry fetch succeeds on attempt 2!
    engine.dispatch_effect(
        Some(5),
        Effect::MailFetchImages {
            message_id: m_flaky_id,
            urls: vec![flaky_url],
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("flaky 2 idle");
    engine.flush_images_now();
    engine.wait_idle(Duration::from_secs(10)).expect("flaky 2 flush");
    let _ = engine.drain_events();
    let loaded_flaky_2 = load_thread(&engine, &t_flaky_id);
    let imgs_f2 = collect_doc_images(loaded_flaky_2.messages[0].original_doc.as_ref().unwrap());
    assert!(
        imgs_f2
            .values()
            .any(|(lp, failed, _)| !failed && lp.as_deref().is_some_and(|p| Path::new(p).exists())),
        "retrying transiently failed image must succeed on reopen"
    );

    // Race regression guard: JMAP delta sync updating em-0001 AFTER cid: inline cached must
    // NEVER wipe the resolved cid: path from load_messages_for_thread!
    let mut updated_cid_msg = MockJmapEmail::simple(
        "em-0001",
        "th-0001",
        "mb-inbox",
        "CID Only Inline Thread #0001",
        1_730_000_000_000,
        false,
    );
    updated_cid_msg.body_html = Some(
        r#"<html><body><p>Screenshot: <img src="cid:only-cid-1" alt="CID Shot" width="48" height="48" /></p></body></html>"#
            .into(),
    );
    jmap.insert_email(updated_cid_msg, true);
    engine.trigger_sync();
    engine.wait_idle(Duration::from_secs(10)).expect("delta after cid idle");
    let _ = engine.drain_events();
    let reloaded1 = load_thread(&engine, &t1_id);
    let imgs1_after = collect_doc_images(reloaded1.messages[0].original_doc.as_ref().unwrap());
    assert!(
        imgs1_after
            .values()
            .any(|(lp, failed, _)| !failed && lp.as_deref().is_some_and(|p| Path::new(p).exists())),
        "delta sync MUST preserve already-cached cid: inline image resolution"
    );

    engine.shutdown();
    drop(dir);
}

#[test]
fn ssrf_blocks_loopback_private_redirects_and_fake_html_images() {
    // 1. Production HTML URL policy rejects loopback / private / local hosts untouched!
    assert!(!superapp_mail::html::is_public_url("http://127.0.0.1/a.png"));
    assert!(!superapp_mail::html::is_public_url("http://localhost/a.png"));
    assert!(!superapp_mail::html::is_public_url("http://mail.local/a.png"));
    assert!(!superapp_mail::html::is_public_url("http://mail.test/a.png"));
    assert!(!superapp_mail::html::is_public_url("http://10.0.0.1/a.png"));
    assert!(!superapp_mail::html::is_public_url("http://169.254.169.254/latest"));
    assert!(superapp_mail::html::is_public_url(
        "http://cdn.fixture-mail.example.com/hero.png"
    ));

    // 2. Redirect to loopback AND fake text/html .png are BOTH blocked and marked failed=true!
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let base = media.fixture_base_url();
    let mut bad = MockJmapEmail::simple(
        "em-ssrf",
        "th-ssrf",
        "mb-inbox",
        "SSRF + Fake HTML Guard",
        1_730_000_000_000,
        true,
    );
    bad.body_html = Some(format!(
        r#"<html><body>
            <p><img src="{base}/redirect-loopback.png" alt="Loopback Redirect" /></p>
            <p><img src="{base}/fake-html.png" alt="Fake HTML" /></p>
        </body></html>"#
    ));
    jmap.insert_email(bad, false);

    let (dir, engine) = start_engine(&jmap, &media);
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "tok".into(),
            display_name: "FM".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).expect("sync idle");
    let hydration = engine
        .drain_events()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .expect("hydrated");
    let tid = hydration.threads[0].id.clone();

    let loaded_pre = load_thread(&engine, &tid);
    let mid = loaded_pre.messages[0].id.clone();
    engine.dispatch_effect(
        Some(2),
        Effect::MailFetchImages {
            message_id: mid,
            urls: vec![
                format!("{base}/redirect-loopback.png"),
                format!("{base}/fake-html.png"),
            ],
        },
    );
    engine.wait_idle(Duration::from_secs(10)).expect("ssrf fetch idle");
    engine.flush_images_now();
    engine.wait_idle(Duration::from_secs(10)).expect("ssrf flush idle");
    let _ = engine.drain_events();

    let loaded = load_thread(&engine, &tid);
    let imgs = collect_doc_images(loaded.messages[0].original_doc.as_ref().unwrap());
    assert_eq!(imgs.len(), 2);
    for (hash, (lp, failed, alt)) in &imgs {
        assert!(
            lp.is_none() && *failed,
            "SSRF redirect / fake HTML image ({alt}, {hash}) must fail cleanly without caching!"
        );
    }

    engine.shutdown();
    drop(dir);
}

#[test]
fn over_100_remote_images_all_resolve_and_cid_failures_are_per_message_and_overrides_fail_closed() {
    use mail_test_support::fixtures::encode_png;
    use mail_test_support::MockJmapAttachment;

    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();
    let base = media.fixture_base_url();

    // 1. Two-message thread with 64 + 64 = 128 distinct remote images (> old 96 URL truncation cap!)
    let build_64_html = |start: usize| {
        let mut s = String::from("<html><body>");
        for i in start..(start + 64) {
            s.push_str(&format!(
                r#"<p><img src="{base}/batch-{i}.png" alt="Img {i}" width="24" height="24" /></p>"#
            ));
        }
        s.push_str("</body></html>");
        s
    };
    let mut m_a = MockJmapEmail::simple(
        "em-many-a",
        "th-many",
        "mb-inbox",
        "128 Images Multi-Message Thread",
        1_730_000_010_000,
        true,
    );
    m_a.body_html = Some(build_64_html(0));
    let mut m_b = MockJmapEmail::simple(
        "em-many-b",
        "th-many",
        "mb-inbox",
        "128 Images Multi-Message Thread",
        1_730_000_020_000,
        true,
    );
    m_b.body_html = Some(build_64_html(64));
    jmap.insert_email(m_a, false);
    jmap.insert_email(m_b, false);

    // 2. Two messages sharing the SAME bare `cid:logo` — Message 1's blob is missing (404),
    //    while Message 2's blob is valid PNG! Message 1's failure MUST NOT poison Message 2!
    let mut m_cid_bad = MockJmapEmail::simple(
        "em-cid-bad",
        "th-cid-bad",
        "mb-inbox",
        "Broken CID Message",
        1_730_000_030_000,
        true,
    );
    m_cid_bad.body_html =
        Some(r#"<html><body><p><img src="cid:logo" alt="Bad Logo" width="32" height="32" /></p></body></html>"#.into());
    m_cid_bad.attachments.push(MockJmapAttachment {
        blob_id: String::new(), // triggers failed cid download
        name: "logo.png".into(),
        mime_type: "image/png".into(),
        cid: Some("logo".into()),
        disposition: "inline".into(),
        bytes: Vec::new(),
    });
    let mut m_cid_good = MockJmapEmail::simple(
        "em-cid-good",
        "th-cid-good",
        "mb-inbox",
        "Good CID Message",
        1_730_000_040_000,
        true,
    );
    m_cid_good.body_html =
        Some(r#"<html><body><p><img src="cid:logo" alt="Good Logo" width="32" height="32" /></p></body></html>"#.into());
    m_cid_good.attachments.push(MockJmapAttachment {
        blob_id: "blob-cid-good-logo".into(),
        name: "logo.png".into(),
        mime_type: "image/png".into(),
        cid: Some("logo".into()),
        disposition: "inline".into(),
        bytes: encode_png(32, 32, [26, 86, 219, 255]),
    });
    jmap.insert_email(m_cid_bad, false);
    jmap.insert_email(m_cid_good, false);

    let (dir, engine) = start_engine(&jmap, &media);
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "tok".into(),
            display_name: "FM".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).unwrap();
    let h = engine
        .drain_events()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            MailEvent::Hydrated(h) => Some(h),
            _ => None,
        })
        .expect("hydrated");

    let many_tid = h
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-many")
        .unwrap()
        .id
        .clone();
    let bad_tid = h
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-cid-bad")
        .unwrap()
        .id
        .clone();
    let good_tid = h
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-cid-good")
        .unwrap()
        .id
        .clone();

    // Fetch ALL 128 distinct remote URLs (exceeding old 96 cap!)
    let all_128_urls: Vec<String> = (0..128).map(|i| format!("{base}/batch-{i}.png")).collect();
    engine.dispatch_effect(
        Some(2),
        Effect::MailFetchImages {
            message_id: many_tid.clone(),
            urls: all_128_urls,
        },
    );
    engine.wait_idle(Duration::from_secs(20)).unwrap();
    let _ = engine.drain_events();

    let loaded_many = load_thread(&engine, &many_tid);
    assert_eq!(loaded_many.messages.len(), 2);
    let mut ready_count = 0usize;
    for msg in &loaded_many.messages {
        let imgs = collect_doc_images(msg.original_doc.as_ref().unwrap());
        for (_, (lp, failed, _)) in imgs {
            assert!(!failed, "none of the 128 images should fail");
            assert!(
                lp.as_deref().is_some_and(|p| Path::new(p).exists()),
                "every one of the 128 images must resolve to a local PNG (no tail abandoned >96!)"
            );
            ready_count += 1;
        }
    }
    assert_eq!(
        ready_count, 128,
        "all 128 distinct remote images across both messages must resolve to Ready"
    );

    // Load broken-CID thread FIRST so its `cid:logo` fails, then load good-CID thread sharing `cid:logo`!
    let loaded_bad = load_thread(&engine, &bad_tid);
    let bad_imgs = collect_doc_images(loaded_bad.messages[0].original_doc.as_ref().unwrap());
    let (bad_lp, bad_failed, _) = bad_imgs.get("cid:logo").expect("bad cid:logo");
    assert!(bad_lp.is_none() && *bad_failed);

    let loaded_good = load_thread(&engine, &good_tid);
    let good_imgs = collect_doc_images(loaded_good.messages[0].original_doc.as_ref().unwrap());
    let (good_lp, good_failed, _) = good_imgs.get("cid:logo").expect("good cid:logo");
    assert!(
        !*good_failed && good_lp.as_deref().is_some_and(|p| Path::new(p).exists()),
        "failed cid:logo on another message must NEVER poison good cid:logo!"
    );

    // 3. Fail-closed MediaHostOverrides: unmapped public host MUST be rejected immediately without DNS!
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let unmapped_outcome = rt.block_on(superapp_mail::images::fetch_and_cache_image_with_overrides(
        "http://unmapped.fixture-mail.example.com/secret.png",
        &dir.path().join("cache/images"),
        Some(&media.host_overrides()),
    ));
    match unmapped_outcome {
        superapp_mail::images::ImageFetchOutcome::Failed { reason, .. } => {
            assert!(
                reason.contains("unmapped media host"),
                "expected fail-closed unmapped host error, got: {reason}"
            );
        }
        other => panic!("unmapped host under MediaHostOverrides must fail closed, got {other:?}"),
    }

    engine.shutdown();
    drop(dir);
}

#[test]
fn forward_draft_pending_and_oversized_attachment_releases_save_overlay_and_allows_send() {
    let media = MockMediaServer::start();
    let jmap = MockJmapServer::start();

    let mut fwd_src = MockJmapEmail::simple(
        "em-fwd-mixed",
        "th-fwd-mixed",
        "mb-inbox",
        "Mixed Attachments To Forward",
        1_730_000_090_000,
        true,
    );
    fwd_src.attachments.push(MockJmapAttachment {
        blob_id: "b-oversized".into(),
        name: "huge-video.bin".into(),
        mime_type: "application/octet-stream".into(),
        cid: None,
        disposition: "attachment".into(),
        bytes: vec![0u8; 26 * 1024 * 1024],
    });
    fwd_src.attachments.push(MockJmapAttachment {
        blob_id: "b-small".into(),
        name: "notes.txt".into(),
        mime_type: "text/plain".into(),
        cid: None,
        disposition: "attachment".into(),
        bytes: b"forwarded notes!".to_vec(),
    });
    jmap.insert_email(fwd_src, false);

    let (dir, engine) = start_engine(&jmap, &media);
    engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "tok".into(),
            display_name: "FM".into(),
        },
    );
    engine.wait_idle(Duration::from_secs(15)).expect("sync idle");

    let mut state = ShellState::demo();
    for ev in engine.drain_events() {
        if let MailEvent::Hydrated(h) = ev {
            state.apply_mail_hydration(h);
        }
    }
    let tid = state
        .store
        .mail
        .threads
        .iter()
        .find(|t| t.remote_thread_id == "th-fwd-mixed")
        .expect("synced thread")
        .id
        .clone();
    let loaded = load_thread(&engine, &tid);
    assert_eq!(loaded.messages[0].attachments.len(), 2);
    let forward_msg_id = loaded.messages[0].id.clone();
    state.apply_mail_thread_loaded(loaded);

    let before_eff_len = state.effects.records().len();
    state.execute_agent_core_action(
        "chat-1",
        "call-501".into(),
        "mail.create_draft",
        &serde_json::json!({
            "forward_message_id": forward_msg_id,
            "to": "alice@example.com",
            "body": "Forwarding notes",
            "open_panel": false
        })
        .to_string(),
    );
    let new_effects: Vec<(u64, Effect)> = state
        .effects
        .records()
        .iter()
        .skip(before_eff_len)
        .map(|r| (r.id, r.effect.clone()))
        .collect();
    let (save_eid, save_eff) = new_effects
        .iter()
        .find(|(_, e)| matches!(e, Effect::MailSaveDraft { .. }))
        .cloned()
        .expect("MailSaveDraft effect");
    let (ensure_eid, ensure_eff) = new_effects
        .iter()
        .find(|(_, e)| matches!(e, Effect::MailEnsureDraftAttachments { .. }))
        .cloned()
        .expect("MailEnsureDraftAttachments effect");
    let draft_id = match &save_eff {
        Effect::MailSaveDraft { draft } => {
            assert_eq!(draft.attachments.len(), 2);
            assert!(draft.forwarding_attachments_pending);
            draft.id.clone()
        }
        _ => unreachable!(),
    };

    // 1. Dispatch ONLY MailSaveDraft first (simulating delayed attachment download).
    //    begin_draft_sync takes the SavedLocallyPendingAttachments branch and MUST emit
    //    canonical local hydration + EffectOutcome(ok: true) so optimistic_saved_drafts releases!
    engine.dispatch_effect(Some(save_eid), save_eff);
    engine.wait_idle(Duration::from_secs(10)).expect("save idle");
    let mut saw_save_outcome = false;
    for ev in engine.drain_events() {
        match ev {
            MailEvent::Hydrated(h) => state.apply_mail_hydration(h),
            MailEvent::EffectOutcome {
                effect_id,
                ok,
                message,
            } => {
                if effect_id == Some(save_eid) {
                    assert!(ok, "pending-attachment local save must succeed: {message}");
                    saw_save_outcome = true;
                }
                state.apply_mail_effect_outcome(effect_id, ok, message);
            }
            _ => {}
        }
    }
    assert!(
        saw_save_outcome,
        "MailSaveDraft local-only pending-attachment path MUST emit EffectOutcome"
    );

    // 2. Now run MailEnsureDraftAttachments: drops >25 MiB `huge-video.bin`, downloads `notes.txt`,
    //    WITHOUT draining its hydration into `ShellState` yet!
    engine.dispatch_effect(Some(ensure_eid), ensure_eff);
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("ensure attachments idle");
    let finalize_events = engine.drain_events();

    // 3. Before `ShellState` sees the finalization hydration, the user edits and closes the draft
    //    panel — enqueueing a STALE `MailSaveDraft` that still carries the pre-finalization
    //    oversized attachment and installing `optimistic_saved_drafts`!
    let before_close_eff = state.effects.records().len();
    state.launch_into_new_locus(PanelKey::new(
        "mail.draft",
        format!("draft:{draft_id}"),
    ));
    let draft_pid = state.focused_panel_id().expect("opened draft panel");
    assert!(state.edit_panel_text(draft_pid, "Edited while download finished".into()));
    state.close_panel(draft_pid);
    let (stale_save_eid, stale_save_eff) = state
        .effects
        .records()
        .iter()
        .skip(before_close_eff)
        .find_map(|r| {
            matches!(&r.effect, Effect::MailSaveDraft { .. }).then(|| (r.id, r.effect.clone()))
        })
        .expect("close_panel must enqueue stale MailSaveDraft");

    // Apply the delayed finalization hydration while `stale_save_eid` is still pending, then
    // execute `stale_save_eff` and consume ONLY the real `MailEngine` events (`Hydrated` followed
    // by `EffectOutcome`) with ZERO extra hydration injected afterward!
    for ev in finalize_events {
        match ev {
            MailEvent::Hydrated(h) => state.apply_mail_hydration(h),
            MailEvent::EffectOutcome {
                effect_id,
                ok,
                message,
            } => state.apply_mail_effect_outcome(effect_id, ok, message),
            _ => {}
        }
    }
    engine.dispatch_effect(Some(stale_save_eid), stale_save_eff);
    engine
        .wait_idle(Duration::from_secs(15))
        .expect("stale save idle");
    let mut saw_stale_save_outcome = false;
    for ev in engine.drain_events() {
        match ev {
            MailEvent::Hydrated(h) => state.apply_mail_hydration(h),
            MailEvent::EffectOutcome {
                effect_id,
                ok,
                message,
            } => {
                if effect_id == Some(stale_save_eid) {
                    assert!(ok, "stale save after finalization must succeed: {message}");
                    saw_stale_save_outcome = true;
                }
                state.apply_mail_effect_outcome(effect_id, ok, message);
            }
            _ => {}
        }
    }
    assert!(saw_stale_save_outcome);

    // IMMEDIATELY after the matching save ACK (zero extra hydrations!), `store.mail.drafts` MUST
    // hold the edited body AND canonical finalized attachments (`notes.txt` only, not pending!).
    let finalized = state
        .store
        .mail
        .drafts
        .iter()
        .find(|d| d.id == draft_id)
        .expect("finalized draft in store")
        .clone();
    assert_eq!(finalized.body_plain, "Edited while download finished");
    assert!(
        !finalized.forwarding_attachments_pending,
        "forwarding_attachments_pending must be false immediately after save ACK without extra hydration"
    );
    assert_eq!(finalized.attachments.len(), 1);
    assert_eq!(finalized.attachments[0].filename, "notes.txt");
    assert!(finalized.attachments[0].downloaded);
    assert!(
        finalized.attachments[0]
            .local_path
            .as_deref()
            .is_some_and(|p| Path::new(p).exists())
    );

    // 4. Approving mail.send_draft with the finalized draft fingerprint MUST succeed immediately!
    let att_ids: Vec<String> = finalized
        .attachments
        .iter()
        .map(|a| format!("{}:{}:{}", a.id, a.filename, a.size_bytes))
        .collect();
    let fp = mail_draft_fingerprint(
        &finalized.from_address,
        &finalized.to,
        &finalized.cc,
        &finalized.subject,
        &finalized.body_plain,
        finalized.include_quoted,
        &finalized.quoted.plain,
        finalized.quoted.html.as_deref(),
        &att_ids,
    );
    state.execute_agent_core_action(
        "chat-1",
        "call-502".into(),
        "mail.send_draft",
        &serde_json::json!({
            "draft_id": draft_id,
            "_expected_fingerprint": fp
        })
        .to_string(),
    );
    match &state.effects.records().last().unwrap().effect {
        Effect::AgentCoreActionResult {
            ok, output_json, ..
        } => {
            assert!(
                *ok,
                "mail.send_draft must succeed immediately after save ACK: {output_json}"
            );
        }
        other => panic!("unexpected effect: {other:?}"),
    }
    assert!(state.effects.records().iter().any(|r| matches!(
        &r.effect,
        Effect::MailQueueSend { draft, .. }
            if draft.id == draft_id
                && draft.body_plain == "Edited while download finished"
                && draft.attachments.len() == 1
                && draft.attachments[0].filename == "notes.txt"
    )));

    engine.shutdown();
    drop(dir);
}
