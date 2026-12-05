use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{Entity, TestAppContext, VisualTestContext};
use superapp_core::{Brick, DocBlock, PanelKey, PanelState, ShellState};
use superapp_desktop::{
    MailRuntimeMode, RecordingOsHooks, RssRuntimeMode, ShellDeps, SuperappShell,
};
use superapp_rich_html::images::MediaHostOverrides;
use superapp_rss::{RssEngine, RssEngineConfig};

struct TinyRssHttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TinyRssHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock rss http");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_ref.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, ctype, body) = match path {
                            "/" => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                r#"<!doctype html><html><head>
                                    <link rel="alternate" type="application/atom+xml" title="Grumpy Main" href="/atom.xml">
                                    <link rel="alternate" type="application/rss+xml" title="Grumpy Comments" href="/comments.xml">
                                </head><body>Hello blog</body></html>"#,
                            ),
                            "/atom.xml" => (
                                "200 OK",
                                "application/atom+xml; charset=utf-8",
                                r#"<?xml version="1.0" encoding="utf-8"?>
                                <feed xmlns="http://www.w3.org/2005/Atom">
                                  <title>Grumpy Website</title>
                                  <entry>
                                    <id>tag:grumpy.example,2026:older</id>
                                    <title>Older Post With Video</title>
                                    <link href="https://grumpy.example/posts/older"/>
                                    <author><name>Nikita</name></author>
                                    <published>2026-08-01T10:00:00Z</published>
                                    <content type="html">&lt;p&gt;Body keyword quantum mechanics.&lt;/p&gt;&lt;video width="480" height="270" controls&gt;&lt;source src="/clips/hover.mp4" type="video/mp4"&gt;&lt;/video&gt;</content>
                                  </entry>
                                  <entry>
                                    <id>tag:grumpy.example,2026:newer</id>
                                    <title>Newer Audio Post</title>
                                    <link href="https://grumpy.example/posts/newer"/>
                                    <author><name>Nikita</name></author>
                                    <published>2026-08-02T10:00:00Z</published>
                                    <content type="html">&lt;p&gt;Second story with audio.&lt;/p&gt;&lt;audio src="https://grumpy.example/clips/ep.mp3" controls&gt;&lt;/audio&gt;</content>
                                  </entry>
                                </feed>"#,
                            ),
                            _ => ("404 Not Found", "text/plain", "not found"),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn overrides(&self) -> MediaHostOverrides {
        let mut o = MediaHostOverrides::default();
        o.map.insert(
            ("http".into(), "grumpy.example".into(), 80),
            std::net::SocketAddr::from(([127, 0, 0, 1], self.port)),
        );
        o
    }
}

impl Drop for TinyRssHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn wait_until(
    cx: &mut VisualTestContext,
    shell: &Entity<SuperappShell>,
    timeout: Duration,
    mut pred: impl FnMut(&SuperappShell) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        cx.run_until_parked();
        cx.simulate_frame();
        if shell.read_with(cx, |s, _| pred(s)) {
            return;
        }
        thread::sleep(Duration::from_millis(15));
    }
    cx.run_until_parked();
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| pred(s)),
        "timed out waiting for RSS desktop shell condition"
    );
}

#[gpui::test]
fn desktop_rss_discovery_oldest_first_dwell_fts5_undo_and_inline_media_e2e(
    cx: &mut TestAppContext,
) {
    let server = TinyRssHttpServer::start();
    let dir = tempfile::tempdir().expect("tempdir");

    let mut cfg = RssEngineConfig::new(dir.path().to_path_buf());
    cfg.enable_background_refresh = false;
    cfg.media_host_overrides = Some(server.overrides());

    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
    let engine = Arc::new(
        RssEngine::start(
            cfg,
            Arc::new(move || {
                let _ = wake_tx.try_send(());
            }),
            None,
        )
        .expect("start RssEngine"),
    );

    let os_hooks = RecordingOsHooks::new();
    let mut deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_rss_mode(RssRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        });
    deps.os_hooks = Arc::clone(&os_hooks) as Arc<dyn superapp_desktop::OsHooks>;

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();

    // 1. Open Add Feed panel and paste website URL -> auto-discovers 2 alternate feeds!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.add_feed", ""));
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut()
            .set_panel_form_field(pid, "url", "http://grumpy.example/".into());
        s.state_mut().run_panel_action(pid, "rss.add_feed.submit");
        s.notify_state_changed_now(cx);
    });

    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().panels.values().any(|p| {
            matches!(&p.state, PanelState::RssAddFeed { choices, .. } if choices.len() == 2)
        })
    });

    // 2. Pick the first discovered feed ("Grumpy Main" -> /atom.xml) -> subscribes & opens queue!
    shell.update(vcx, |s, cx| {
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut().run_panel_action(pid, "rss.add_feed.pick");
        s.notify_state_changed_now(cx);
    });

    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss.feeds.len() == 1 && s.state().store.rss.articles.len() == 2
    });

    // Verify oldest-first ordering (`Older Post With Video` precedes `Newer Audio Post`)!
    let (older_id, newer_id) = shell.read_with(vcx, |s, _| {
        let arts = &s.state().store.rss.articles;
        assert_eq!(arts[0].title, "Older Post With Video");
        assert_eq!(arts[1].title, "Newer Audio Post");
        assert_eq!(s.state().store.rss.total_unseen, 2);
        (arts[0].id.clone(), arts[1].id.clone())
    });

    // 3. Open the video article and verify DocBlock::Media rendered natively in Brick::RichDocument!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.article", &older_id));
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss_article_cache.contains_key(&older_id)
    });
    vcx.simulate_frame();

    shell.read_with(vcx, |s, _| {
        let pid = s.state().focused_panel_id().unwrap();
        let view = s.state().panel_view(pid).unwrap();
        let has_video_block = view.document.bricks.iter().any(|b| match b {
            Brick::RichDocument(doc) => doc.blocks.iter().any(|db| {
                matches!(
                    db,
                    DocBlock::Media { src_url, .. } if src_url == "https://grumpy.example/clips/hover.mp4"
                )
            }),
            _ => false,
        });
        assert!(has_video_block, "rss.article must render DocBlock::Media natively");
        assert!(
            view.actions.iter().any(|a| a.id == "rss.article.toggle_media"),
            "article with media must expose Play/Pause [Y] action"
        );
    });

    // 4. Open RSS reading queue and search body text (`quantum`) via SQLite FTS5!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.articles", ""));
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut().set_list_filter_text(pid, "quantum".into());
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss.articles.len() == 1
            && s.state().store.rss.articles[0].id == older_id
    });

    // 5. Open Feeds panel, Unsubscribe -> verify 10s Undo alert -> click Undo -> feed restored!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.feeds", ""));
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut()
            .run_panel_action(pid, "rss.feeds.unsubscribe");
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss.feeds.is_empty() && !s.state().global_alerts.is_empty()
    });

    shell.update(vcx, |s, cx| {
        let alert_id = s.state().global_alerts[0].id;
        s.state_mut().trigger_global_alert(alert_id);
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss.feeds.len() == 1
    });

    // 6. Verify OPML import panel parses pasted XML cleanly!
    let opml = r#"<?xml version="1.0" encoding="UTF-8"?><opml version="2.0"><body><outline text="Tech"><outline text="Second Feed" xmlUrl="https://second.example/rss.xml"/></outline></body></opml>"#;
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.import", ""));
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut().set_panel_form_field(pid, "input", opml.into());
        s.state_mut().run_panel_action(pid, "rss.import.submit");
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.state().store.rss.feeds.len() == 2
    });
    let _ = newer_id;
}

#[gpui::test]
fn desktop_rss_deferred_vram_drop_on_cmd_w_and_ssrf_media_proxy_rejection_e2e(
    cx: &mut TestAppContext,
) {
    let mut state = ShellState::demo();
    state.enable_live_rss();
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();

    // Open an RSS article panel containing a real `DocBlock::Media` block (`clip-vram`) and inject
    // a GPU `RenderImage` frame so GPUI actually paints & uploads it into this window's SpriteAtlas!
    let article_pid = shell.update(vcx, |s, cx| {
        s.state_mut().store.rss_article_cache.insert(
            "vram-test".into(),
            superapp_core::RssArticleDetail {
                id: "vram-test".into(),
                feed_id: "f-vram".into(),
                feed_title: "VRAM Feed".into(),
                title: "VRAM Test Clip".into(),
                author: String::new(),
                url: "https://example.com/vram".into(),
                published_ms: 1_785_672_000_000,
                seen: false,
                reader_doc: superapp_core::RichDoc {
                    mode: superapp_core::DocMode::Original,
                    blocks: vec![DocBlock::Media {
                        media_id: "clip-vram".into(),
                        kind: superapp_core::MediaKind::Video,
                        src_url: "https://example.com/test.mp4".into(),
                        mime_type: None,
                        poster_url: None,
                        poster_hash: None,
                        poster_local_path: None,
                        width: Some(320),
                        height: Some(180),
                        autoplay: false,
                        muted: false,
                        looping: false,
                        fallback_label: "Open video ↗".into(),
                    }],
                    fallback_note: None,
                },
                original_doc: None,
                has_body: true,
            },
        );
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.article", "vram-test"));
        let pid = s.state().focused_panel_id().unwrap();
        s.notify_state_changed_now(cx);
        pid
    });

    let rgba = image::RgbaImage::from_pixel(16, 16, image::Rgba([0x80, 0x80, 0x80, 0xff]));
    let frame = Arc::new(gpui::RenderImage::new(smallvec::smallvec![
        image::Frame::new(rgba)
    ]));
    shell.update(vcx, |s, cx| {
        s.inject_media_frame_for_test(article_pid, "clip-vram", Arc::clone(&frame), cx);
    });
    vcx.simulate_frame();
    assert!(
        vcx.update(|window, _| window.is_image_cached_in_atlas(&frame)),
        "frame texture MUST be resident in this window's GPUI SpriteAtlas after painting"
    );

    // Close the panel via Cmd+W INSIDE GPUI's `on_key_down` window callback (where the current
    // window is temporarily leased out of `App.windows`). Deferred `cx.drop_image` MUST evict
    // the texture from this window's SpriteAtlas once the callback returns!
    vcx.simulate_keystrokes("cmd-w");
    vcx.run_until_parked();
    vcx.simulate_frame();
    assert!(
        !vcx.update(|window, _| window.is_image_cached_in_atlas(&frame)),
        "Cmd+W panel close MUST evict video texture from this window's GPUI SpriteAtlas (0 VRAM leak)"
    );
    assert_eq!(
        Arc::strong_count(&frame),
        1,
        "Cmd+W panel close must also drop all Rust references to the video RenderImage"
    );

    // Triggering media playback on a blocked loopback SSRF URL through the live Shell coordinator
    // must fail cleanly via GuardedMediaProxy without crashing or bypassing the proxy!
    let pid2 = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("rss.article", "ssrf-test"));
        let pid = s.state().focused_panel_id().unwrap();
        s.toggle_media_for_test(
            superapp_desktop::media_player::MediaSpec {
                key: superapp_desktop::media_player::MediaKey::new(pid, "evil-clip"),
                kind: superapp_core::MediaKind::Video,
                src_url: "http://127.0.0.1:9999/secret.mp4".into(),
                muted: false,
                looping: false,
                autoplay: false,
            },
            true,
            cx,
        );
        pid
    });
    wait_until(vcx, &shell, Duration::from_secs(5), |s| {
        s.media_snapshots_for_test(pid2)
            .get("evil-clip")
            .is_some_and(|snap| matches!(snap.status, superapp_desktop::media_player::MediaStatus::Failed(_)))
    });
}

#[gpui::test]
fn desktop_rss_keyboard_shortcuts_multiselect_mark_read_and_feeds_e2e(cx: &mut TestAppContext) {
    let mut demo = ShellState::demo();
    demo.launch_into_new_locus(PanelKey::new("rss.articles", ""));
    let (shell_kb, vcx_kb) = cx.add_window_view(|window, cx| {
        SuperappShell::new_with_deps(window, cx, ShellDeps::for_test(demo, MailRuntimeMode::Disabled))
    });
    vcx_kb.activate_window();
    vcx_kb.simulate_frame();

    // Arrow down then up to open the live `rss.article` Preview for the first article (`demo-art-1`),
    // then verify preview-mode shortcuts while focused on `rss.articles`:
    // 1) No Reader/Original toggle (`rss.article.toggle_mode` removed — always Original like Mail).
    // 2) `o` triggers preview "Show Original" (`Effect::OpenUrl`).
    // 3) `u` toggles unread on the previewed article.
    // 4) `shift-f` triggers preview "Feed" (`@unseen @feed_id:...`).
    vcx_kb.simulate_keystrokes("down");
    vcx_kb.simulate_keystrokes("up");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        let prev_id = s
            .state()
            .preview_panel_id()
            .expect("rss.article preview must be open");
        let prev_view = s.state().panel_view(prev_id).unwrap();
        assert!(
            !prev_view
                .actions
                .iter()
                .any(|a| a.id == "rss.article.toggle_mode"),
            "Reader/Original toggle must be removed (always Original like Mail)"
        );
        assert!(
            prev_view
                .actions
                .iter()
                .any(|a| a.id == "rss.article.open_original"
                    && a.preview_shortcut.as_deref() == Some("o")),
            "Show Original must expose preview shortcut `o`"
        );
        assert!(
            prev_view
                .actions
                .iter()
                .any(|a| a.id == "rss.article.toggle_unread"
                    && a.preview_shortcut.as_deref() == Some("u")),
            "Mark Read/Unread must expose preview shortcut `u`"
        );
    });
    // Press `o` while focused on rss.articles -> executes preview `rss.article.open_original` -> OpenUrl!
    vcx_kb.simulate_keystrokes("o");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        assert!(
            s.state().effects.records().iter().any(|r| matches!(
                r.effect,
                superapp_core::Effect::OpenUrl { ref url } if url == "https://example.com/notes/reading"
            )),
            "Pressing 'o' in preview mode must emit Effect::OpenUrl for the previewed article!"
        );
    });
    // Press `u` while focused on rss.articles -> toggles previewed article seen -> true, then back to false!
    vcx_kb.simulate_keystrokes("u");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        assert!(
            s.state().store.rss.articles[0].seen,
            "Pressing 'u' in preview mode must mark the previewed article read"
        );
    });
    vcx_kb.simulate_keystrokes("u");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        assert!(
            !s.state().store.rss.articles[0].seen,
            "Pressing 'u' again in preview mode must toggle the previewed article back to unread"
        );
    });

    // Multiselect 2 unseen RSS articles via Shift+Down, then press `r` -> Mark Read!
    vcx_kb.simulate_keystrokes("shift-down");
    vcx_kb.run_until_parked();
    assert!(
        shell_kb.read_with(vcx_kb, |s, _| s.state().focused_has_marks()),
        "Shift+Down must multiselect RSS rows"
    );
    vcx_kb.simulate_keystrokes("r");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        assert!(
            !s.state().focused_has_marks(),
            "Pressing 'r' must execute Mark Read and clear multiselection marks"
        );
        assert!(
            s.state().store.rss.articles.iter().take(2).all(|a| a.seen),
            "Pressing 'r' on 2 multiselected articles must mark both read!"
        );
    });

    // Press `shift-f` while focused on rss.articles (0 marks, preview open) -> opens Feed queue!
    vcx_kb.simulate_keystrokes("shift-f");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        assert_eq!(s.state().panels[&fid].key.kind, "rss.articles");
        assert!(
            s.state().panels[&fid].key.arg.contains("@feed_id:"),
            "Pressing Shift+F in preview mode must open the previewed article's feed queue!"
        );
    });

    // Press `f` -> opens Feeds panel, then `a` -> opens Add Feed panel!
    vcx_kb.simulate_keystrokes("f");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        assert_eq!(
            s.state().panels[&fid].key.kind,
            "rss.feeds",
            "Pressing 'f' must open rss.feeds!"
        );
    });
    vcx_kb.simulate_keystrokes("a");
    vcx_kb.run_until_parked();
    shell_kb.read_with(vcx_kb, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        assert_eq!(
            s.state().panels[&fid].key.kind,
            "rss.add_feed",
            "Pressing 'a' on Feeds must open rss.add_feed!"
        );
    });
}
