use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Entity, PaintedImageSprite, TestAppContext, VisualTestContext};
use mail_test_support::{MockJmapEmail, MockJmapServer, MockMediaServer};
use superapp_core::{Effect, NavTarget, PanelState, ShellState};
use superapp_desktop::{
    DesktopTestProbe, ImageViewState, MailRuntimeMode, ProbedRichImage, RecordingOsHooks,
    ShellDeps, SuperappShell,
};
use superapp_mail::{MailEngine, MailEngineConfig, MemoryCredentialStore};

struct DesktopMailHarness {
    _dir: tempfile::TempDir,
    engine: Arc<MailEngine>,
    jmap: MockJmapServer,
    media: MockMediaServer,
    _os_hooks: Arc<RecordingOsHooks>,
    probe: DesktopTestProbe,
}

impl DesktopMailHarness {
    fn setup(
        cx: &mut TestAppContext,
        seed_count: usize,
        query_limit_cap: Option<usize>,
        reject_downloads_during_sync: bool,
    ) -> (Self, Entity<SuperappShell>, &mut VisualTestContext) {
        let media = MockMediaServer::start();
        let jmap = MockJmapServer::start();
        if seed_count > 0 {
            jmap.seed_mailbox(seed_count, &media.fixture_base_url());
        }
        jmap.set_query_limit_cap(query_limit_cap);
        jmap.set_reject_downloads(reject_downloads_during_sync);

        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = MailEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"));
        cfg.fastmail_session_url = Some(jmap.session_url());
        cfg.media_host_overrides = Some(media.host_overrides());

        let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
        let creds = Arc::new(MemoryCredentialStore::default());
        let engine = Arc::new(
            MailEngine::start(cfg, creds, move || {
                let _ = wake_tx.try_send(());
            })
            .expect("start MailEngine for desktop test"),
        );
        engine
            .wait_idle(Duration::from_secs(10))
            .expect("initial engine idle");

        let probe = DesktopTestProbe::new();
        cx.set_global(probe.clone());
        let os_hooks = RecordingOsHooks::new();

        let mut deps = ShellDeps::for_test(
            ShellState::demo(),
            MailRuntimeMode::Injected {
                engine: Arc::clone(&engine),
                wake_rx: Some(wake_rx),
                poll_interval: None,
            },
        );
        deps.os_hooks = Arc::clone(&os_hooks) as Arc<dyn superapp_desktop::OsHooks>;

        let (shell, vcx) =
            cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
        vcx.simulate_frame();

        let h = Self {
            _dir: dir,
            engine,
            jmap,
            media,
            _os_hooks: os_hooks,
            probe,
        };
        (h, shell, vcx)
    }

    fn connect_and_settle(&self, _shell: &Entity<SuperappShell>, cx: &mut VisualTestContext) {
        self.engine.dispatch_effect(
            Some(1),
            Effect::MailAddFastmailAccount {
                token: "desktop-e2e-token".into(),
                display_name: "Desktop Fastmail".into(),
            },
        );
        self.settle(cx);
    }

    /// Drives the REAL production `smol::channel` wake task + GPUI image loader to an exact
    /// fixpoint (ZERO manual `poll_mail_runtime_now()` bypass!). Fails with full diagnostics if
    /// `(event_seq, hydration_count, painted_render_images, pending_jobs, has_events)` fails to stabilize.
    fn settle(&self, cx: &mut VisualTestContext) {
        let mut prev_state: Option<(u64, u64, usize)> = None;
        for _ in 0..32 {
            self.engine
                .wait_idle(Duration::from_secs(20))
                .expect("engine idle during settle");
            cx.run_until_parked();
            cx.simulate_frame();
            cx.run_until_parked();
            cx.simulate_frame();

            let pending = self.engine.pending_jobs();
            let has_evs = self.engine.has_events();
            let seq = self.engine.event_seq();
            let hyd = self.engine.hydration_count();
            let painted_imgs = cx
                .painted_image_sprites()
                .iter()
                .filter(|s| s.is_render_image)
                .count();
            let cur = (seq, hyd, painted_imgs);
            if pending == 0 && !has_evs && prev_state == Some(cur) {
                return;
            }
            prev_state = Some(cur);
        }
        panic!(
            "DesktopMailHarness::settle failed to reach fixpoint! pending_jobs={}, has_events={}, event_seq={}, hydrations={}",
            self.engine.pending_jobs(),
            self.engine.has_events(),
            self.engine.event_seq(),
            self.engine.hydration_count(),
        );
    }

    fn shutdown(&self) {
        self.engine.shutdown();
    }
}

/// Reads exact pixel `(width, height)` directly from a cached PNG, JPEG, GIF, or WebP file on disk.
fn read_image_dimensions(path: &Path) -> (i32, i32) {
    let bytes = std::fs::read(path)
        .unwrap_or_else(|e| panic!("failed to read cached image {}: {e}", path.display()));
    // PNG: signature + IHDR width/height at bytes 16..24
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as i32;
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as i32;
        return (w, h);
    }
    // GIF: GIF87a/GIF89a + little-endian u16 width/height at bytes 6..10
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as i32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as i32;
        return (w, h);
    }
    // JPEG: scan SOF0/SOF1/SOF2 marker (0xFF 0xC0..=0xC3)
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if matches!(marker, 0xC0..=0xC3) {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as i32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as i32;
                return (w, h);
            }
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if seg_len < 2 {
                break;
            }
            i += 2 + seg_len;
        }
    }
    panic!("unsupported cached image format in {}", path.display());
}

/// Correlates EVERY `ImageViewState::Ready(path)` probe 1-to-1 to a real `PaintedImageSprite`
/// (`is_render_image == true`, NOT a color emoji!), asserting:
/// - sprite bounds lie inside the probed image element bounds
/// - sprite tile_size equals the EXACT decoded pixel dimensions on disk
/// - opacity > 0.99 and non-transparent decoded center pixel
/// - visible intersection with `clip_bounds` when the probe itself is inside the viewport clip!
fn assert_every_ready_probe_correlates_to_painted_sprite(
    probes: &[&ProbedRichImage],
    sprites: &[PaintedImageSprite],
    label: &str,
) {
    let render_sprites: Vec<&PaintedImageSprite> =
        sprites.iter().filter(|s| s.is_render_image).collect();
    let mut used = vec![false; render_sprites.len()];
    for p in probes {
        let ImageViewState::Ready(ref path) = p.state else {
            continue;
        };
        let (exp_w, exp_h) = read_image_dimensions(Path::new(path));
        let p_left: f32 = p.bounds.origin.x.into();
        let p_top: f32 = p.bounds.origin.y.into();
        let p_right: f32 = (p.bounds.origin.x + p.bounds.size.width).into();
        let p_bottom: f32 = (p.bounds.origin.y + p.bounds.size.height).into();

        // Only expect a painted sprite when the probe itself is inside its ancestor clip mask
        let probe_vis = p.bounds.intersect(&p.clip_bounds);
        let probe_vis_w: f32 = probe_vis.size.width.into();
        let probe_vis_h: f32 = probe_vis.size.height.into();
        if probe_vis_w <= 0.5 || probe_vis_h <= 0.5 {
            continue;
        }

        let matched_idx = render_sprites.iter().enumerate().position(|(idx, sp)| {
            if used[idx] {
                return false;
            }
            let s_left: f32 = sp.bounds.origin.x.into();
            let s_top: f32 = sp.bounds.origin.y.into();
            let s_right: f32 = (sp.bounds.origin.x + sp.bounds.size.width).into();
            let s_bottom: f32 = (sp.bounds.origin.y + sp.bounds.size.height).into();
            let inside = s_left >= p_left - 2.0
                && s_top >= p_top - 2.0
                && s_right <= p_right + 2.0
                && s_bottom <= p_bottom + 2.0;
            let exact_tile = sp.tile_size.width.0 == exp_w && sp.tile_size.height.0 == exp_h;
            let vis = sp.bounds.intersect(&sp.clip_bounds);
            let vis_w: f32 = vis.size.width.into();
            let vis_h: f32 = vis.size.height.into();
            inside && exact_tile && sp.opacity > 0.99 && vis_w > 0.0 && vis_h > 0.0
        });
        let idx = matched_idx.unwrap_or_else(|| {
            panic!(
                "[{label}] Ready image hash={} path={} ({exp_w}x{exp_h}) bounds=({p_left:.1},{p_top:.1}..{p_right:.1},{p_bottom:.1}) had NO matching painted RenderImage sprite! sprites={render_sprites:#?}",
                p.hash,
                path.display()
            )
        });
        used[idx] = true;
        assert!(
            render_sprites[idx]
                .center_pixel_bgra
                .is_some_and(|bgra| bgra[3] > 0),
            "[{label}] matched sprite for {} had transparent/missing pixel data",
            p.hash
        );
    }
}

#[gpui::test]
fn desktop_full_stack_sync_images_painted_sprites_and_deep_lazy_load(cx: &mut TestAppContext) {
    let (h, shell, cx) = DesktopMailHarness::setup(cx, 650, Some(25), true);
    h.connect_and_settle(&shell, cx);

    // 1. Unlimited sync invariant: 650 threads hydrated via REAL smol::channel wake, ZERO /download/, ZERO media!
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().store.mail.threads.len()),
        650
    );
    assert!(h.jmap.download_requests().is_empty());
    assert!(h.media.requests().is_empty());

    // 2. Open Thread #0 (rich media newsletter: hero + table cell + 302 redirect + cid: + data: + 404 + 1x1 tracker)
    h.jmap.set_reject_downloads(false);
    cx.activate_window();
    cx.simulate_keystrokes("enter");
    h.settle(cx);

    let focused_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let snap = h.probe.snapshot();
    let thread_imgs: Vec<_> = snap
        .rich_images
        .iter()
        .filter(|im| im.panel_id == focused_pid)
        .collect();
    assert!(!thread_imgs.is_empty());

    let still_loading: Vec<_> = thread_imgs
        .iter()
        .filter(|im| matches!(im.state, ImageViewState::Loading))
        .collect();
    assert!(
        still_loading.is_empty(),
        "NO images should remain stuck in Loading state after settle: {still_loading:?}"
    );

    let ready_probes: Vec<_> = thread_imgs
        .iter()
        .copied()
        .filter(|im| matches!(im.state, ImageViewState::Ready(_)))
        .collect();
    let failed_count = thread_imgs
        .iter()
        .filter(|im| matches!(im.state, ImageViewState::Failed))
        .count();
    assert_eq!(ready_probes.len(), 5, "expected 5 Ready images; got {thread_imgs:?}");
    assert_eq!(failed_count, 1, "expected 1 Failed image (404); got {thread_imgs:?}");

    // 3. 1-to-1 CORRELATED PAINTED SPRITES CHECK (source RenderImage, exact tile_size, bounds containment, clip, opacity!)
    let painted = cx.painted_image_sprites();
    assert_every_ready_probe_correlates_to_painted_sprite(
        &ready_probes,
        &painted,
        "newsletter thread #0",
    );

    // 4. Deep lazy thread load (row #600 starts unloaded -> opening loads full body via real wake!)
    let deep_tid = shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.remote_thread_id == "th-0600")
            .expect("th-0600 exists")
            .id
            .clone()
    });
    assert!(!shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.id == deep_tid)
            .unwrap()
            .messages_loaded
    }));
    shell.update(cx, |s, cx| {
        let inbox_pid = s.state().loci[0].main.panels[0];
        s.state_mut().open_child_from(
            inbox_pid,
            NavTarget::new("mail.thread", deep_tid.clone(), "Deep Thread"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    h.settle(cx);
    let deep_loaded = shell.read_with(cx, |s, _| {
        let t = s
            .state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.id == deep_tid)
            .unwrap();
        (t.messages_loaded, t.messages.len())
    });
    assert!(deep_loaded.0 && deep_loaded.1 == 1);

    h.shutdown();
}

#[gpui::test]
fn desktop_auto_read_dwell_650ms_blurred_guard_manual_unread_stale_hydration_and_non_collapse(
    cx: &mut TestAppContext,
) {
    let (h, shell, cx) = DesktopMailHarness::setup(cx, 12, None, false);

    // Add a 3-message unread thread to verify auto-read NEVER collapses an open message mid-read!
    for idx in 0..3 {
        let mut m = MockJmapEmail::simple(
            format!("em-multi-{idx}"),
            "th-multi",
            "mb-inbox",
            "Multi-Message Unread Thread",
            1_730_000_500_000 + (idx as i64) * 1000,
            true,
        );
        m.body_plain = format!("Message #{idx} content in multi-message thread");
        h.jmap.insert_email(m, false);
    }

    // Activate window BEFORE cold-boot hydration so ONLY `has_user_interacted == false` guards auto-read!
    cx.activate_window();
    h.connect_and_settle(&shell, cx);

    // Cold-boot invariant WITH ACTIVE WINDOW: advancing virtual clock 5s BEFORE any user interaction MUST NOT mark read!
    cx.background_executor.advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.simulate_frame();
    let multi_tid = shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.remote_thread_id == "th-multi")
            .unwrap()
            .id
            .clone()
    });
    assert!(
        shell.read_with(cx, |s, _| s.state().is_thread_unread(&multi_tid)),
        "cold boot in ACTIVE window MUST NEVER auto-mark threads read before user interacts"
    );

    // Capture stale unread=true snapshot BEFORE navigating so we can prove stale Hydrated/ThreadLoaded
    // cannot revert our instant optimistic Read while Email/set is STILL blocked on the server!
    let pre_nav_hydration = shell.read_with(cx, |s, _| s.state().store.mail.clone());
    let next_unread_tid = pre_nav_hydration
        .threads
        .iter()
        .skip(1)
        .find(|t| t.folder == superapp_core::mail_model::MailFolder::Inbox && t.unread)
        .expect("expected second unread inbox thread")
        .id
        .clone();
    let stale_unread_thread = pre_nav_hydration
        .threads
        .iter()
        .find(|t| t.id == next_unread_tid)
        .unwrap()
        .clone();
    assert!(stale_unread_thread.unread);

    // Block JMAP Email/set BEFORE pressing `down`: focusing an unread mail MUST flip to Read
    // INSTANTLY (0ms optimistically, NOT waiting for the server or a 650ms dwell)!
    let focus_read_barrier = h.jmap.install_barrier("Email/set");
    cx.simulate_keystrokes("down");
    assert!(
        focus_read_barrier.wait_arrived(Duration::from_secs(5)),
        "focusing an unread mail via Down must immediately dispatch Email/set without waiting 650ms"
    );
    let active_tid = shell
        .read_with(cx, |s, _| {
            s.state()
                .preview_panel_id()
                .and_then(|pid| s.state().panels.get(&pid))
                .map(|p| p.key.arg.clone())
        })
        .expect("cursor should preview the focused thread");
    assert_eq!(active_tid, next_unread_tid);
    assert!(
        !shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)),
        "focused unread mail must instantly become Read at 0ms while Email/set is still in-flight!"
    );

    // Inject stale unread=true Hydrated + ThreadLoaded while Email/set is STILL blocked -> MUST stay Read!
    shell.update(cx, |s, cx| {
        s.state_mut().apply_mail_hydration(pre_nav_hydration);
        s.state_mut().apply_mail_thread_loaded(stale_unread_thread);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    assert!(
        !shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)),
        "stale unread=true Hydrated/ThreadLoaded MUST NOT revert optimistic focus-read!"
    );

    // Release server Email/set and verify `$seen` committed to MockJmapServer!
    focus_read_barrier.release();
    h.settle(cx);
    assert!(!shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)));
    let remote_mid = active_tid.rsplit(':').next().unwrap().replace("th-", "em-");
    assert!(
        h.jmap
            .email_keywords(&remote_mid)
            .unwrap_or_default()
            .contains(&"$seen".to_string())
    );

    // Capture a stale read=true snapshot BEFORE pressing `m` (to test stale hydration/ThreadLoaded race!)
    let stale_hydration = shell.read_with(cx, |s, _| s.state().store.mail.clone());
    let stale_thread = stale_hydration
        .threads
        .iter()
        .find(|t| t.id == active_tid)
        .unwrap()
        .clone();
    assert!(!stale_thread.unread);

    // Pause JMAP Email/set so `m` (mark unread) is STILL in-flight remotely when stale events arrive!
    let flags_barrier = h.jmap.install_barrier("Email/set");
    cx.simulate_keystrokes("m");
    assert!(flags_barrier.wait_arrived(Duration::from_secs(5)));
    assert!(shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)));

    // Inject BOTH stale `Hydrated` AND stale `ThreadLoaded` carrying `unread = false` while `m` is in-flight!
    shell.update(cx, |s, cx| {
        s.state_mut().apply_mail_hydration(stale_hydration);
        s.state_mut().apply_mail_thread_loaded(stale_thread);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)),
        "stale pre-`m` Hydrated/ThreadLoaded MUST NOT clobber optimistic unread intent!"
    );

    // Release remote flag write and settle; staying 2s MUST STILL keep it unread (`manual_unread_thread`)!
    flags_barrier.release();
    h.settle(cx);
    assert!(shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)));
    cx.background_executor
        .advance_clock(Duration::from_millis(2000));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.state().is_thread_unread(&active_tid)));

    // Star actions are completely dropped, zero footer action duplications with Preview,
    // and Backspace triggers optimistic Trash (0ms) surviving stale Hydrated!
    shell.read_with(cx, |s, _| {
        let footer = s.state().footer_snapshot();
        assert!(
            !footer
                .focused_actions
                .iter()
                .chain(footer.preview_actions.iter())
                .any(|a| a.id.contains("star") || a.label.to_lowercase().contains("star")),
            "mail views must not expose any star actions"
        );
        assert!(
            !footer.focused_actions.iter().any(|a| matches!(
                a.id.as_str(),
                "inbox.batch_trash" | "inbox.batch_archive" | "inbox.batch_read" | "inbox.batch_spam"
            )),
            "focused inbox with marks == 0 must not duplicate single-email actions from preview"
        );
        assert!(
            footer
                .focused_actions
                .iter()
                .any(|a| a.id == "inbox.sync" && a.shortcut.as_deref() == Some("⇧R"))
                && footer
                    .focused_actions
                    .iter()
                    .any(|a| a.id == "inbox.accounts" && a.shortcut.as_deref() == Some("⇧A")),
            "focused inbox Sync / Accounts must be mapped to ⇧R / ⇧A"
        );
        assert!(
            footer.has_preview
                && footer.preview_actions.iter().any(|a| {
                    a.id == "thread.reply"
                        && a.shortcut.as_deref() == Some("r")
                        && a.preview_shortcut.as_deref() == Some("r")
                })
                && footer.preview_actions.iter().any(|a| {
                    a.id == "thread.archive"
                        && a.shortcut.as_deref() == Some("e")
                        && a.preview_shortcut.as_deref() == Some("e")
                })
                && footer.preview_actions.iter().any(|a| {
                    a.id == "thread.trash"
                        && a.shortcut.as_deref() == Some("⌫")
                        && a.preview_shortcut.as_deref() == Some("⌫")
                }),
            "preview mail thread Reply/Archive/Trash must use unshifted r / e / ⌫ shortcuts"
        );
    });

    // Pressing `backspace` while blocked on Email/set optimistically moves thread to Trash at 0ms & survives stale Hydrated!
    let pre_trash_hyd = shell.read_with(cx, |s, _| s.state().store.mail.clone());
    let trash_barrier = h.jmap.install_barrier("Email/set");
    cx.simulate_keystrokes("backspace");
    assert!(trash_barrier.wait_arrived(Duration::from_secs(5)));
    assert!(
        shell.read_with(cx, |s, _| s
            .state()
            .store
            .mail
            .threads
            .iter()
            .any(|t| t.id == active_tid
                && t.folder == superapp_core::mail_model::MailFolder::Trash)),
        "pressing `backspace` must optimistically move thread to Trash immediately before server responds"
    );
    shell.update(cx, |s, cx| {
        s.state_mut().apply_mail_hydration(pre_trash_hyd);
        s.notify_state_changed_now(cx);
    });
    assert!(
        shell.read_with(cx, |s, _| s
            .state()
            .store
            .mail
            .threads
            .iter()
            .any(|t| t.id == active_tid
                && t.folder == superapp_core::mail_model::MailFolder::Trash)),
        "stale Hydrated must not pull optimistically trashed thread back to Inbox while Email/set is in-flight!"
    );
    trash_barrier.release();
    h.settle(cx);
    assert!(
        shell.read_with(cx, |s, _| s
            .state()
            .store
            .mail
            .threads
            .iter()
            .any(|t| t.id == active_tid
                && t.folder == superapp_core::mail_model::MailFolder::Trash)),
        "trashed thread must remain in Trash after server Email/set settles"
    );

    // Shift+Down (multi-select) does NOT auto-read -> also exercises blurred-window guard on fallback dwell!
    let mut blurred_tid = None;
    for _ in 0..6 {
        cx.simulate_keystrokes("shift-down");
        h.settle(cx);
        if let Some(tid) = shell.read_with(cx, |s, _| s.state().active_unread_thread_id()) {
            blurred_tid = Some(tid);
            break;
        }
    }
    let blurred_tid = blurred_tid.expect("expected next unread thread within 6 Shift+Down steps");
    assert!(
        shell.read_with(cx, |s, _| s.state().is_thread_unread(&blurred_tid)),
        "Shift+Down range selection must NOT immediately mark threads read"
    );
    cx.deactivate_window();
    cx.background_executor
        .advance_clock(Duration::from_millis(2000));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.state().is_thread_unread(&blurred_tid)));

    // Returning focus gives fresh 650ms fallback dwell for any unread preview left open after Shift-select
    cx.activate_window();
    cx.background_executor
        .advance_clock(Duration::from_millis(640));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.state().is_thread_unread(&blurred_tid)));
    cx.background_executor
        .advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    h.settle(cx);
    assert!(!shell.read_with(cx, |s, _| s.state().is_thread_unread(&blurred_tid)));

    // Multi-message non-collapse + non-XOR idempotency guard on INSTANT 0ms focus (`home`)!
    cx.simulate_keystrokes("home");
    assert!(
        !shell.read_with(cx, |s, _| s.state().is_thread_unread(&multi_tid)),
        "Home onto unread multi-message thread must mark read instantly (0ms)!"
    );
    h.settle(cx);
    assert!(!shell.read_with(cx, |s, _| s.state().is_thread_unread(&multi_tid)));
    let expanded_all_true = shell.read_with(cx, |s, _| {
        s.state()
            .panels
            .values()
            .find_map(|p| match &p.state {
                PanelState::MailThread {
                    thread_id,
                    expanded_msgs,
                    ..
                } if thread_id == &multi_tid => {
                    Some((expanded_msgs.len(), expanded_msgs.values().all(|&v| v)))
                }
                _ => None,
            })
            .unwrap_or((0, false))
    });
    assert!(
        expanded_all_true.0 >= 2 && expanded_all_true.1,
        "instant focus-read must record explicit expanded=true for newly-read non-last messages! got {expanded_all_true:?}"
    );

    h.shutdown();
}

#[gpui::test]
fn desktop_spam_masked_non_empty_cid_only_and_over_100_images_painted(cx: &mut TestAppContext) {
    let (h, shell, cx) = DesktopMailHarness::setup(cx, 6, None, false);
    let base = h.media.fixture_base_url();

    // Add a 2-message thread with 64 + 64 = 128 distinct remote images (> old 96 URL cap!)
    let build_64 = |start: usize| {
        let mut s = String::from("<html><body><p>");
        for i in start..(start + 64) {
            s.push_str(&format!(
                r#"<img src="{base}/batch-{i}.png" alt="B{i}" width="24" height="24" /> "#
            ));
        }
        s.push_str("</p></body></html>");
        s
    };
    let mut m1 = MockJmapEmail::simple(
        "em-big-1",
        "th-big-128",
        "mb-inbox",
        "128 Images E2E Render Thread",
        1_730_000_001_000,
        true,
    );
    m1.body_html = Some(build_64(0));
    let mut m2 = MockJmapEmail::simple(
        "em-big-2",
        "th-big-128",
        "mb-inbox",
        "128 Images E2E Render Thread",
        1_730_000_002_000,
        true,
    );
    m2.body_html = Some(build_64(64));
    h.jmap.insert_email(m1, false);
    h.jmap.insert_email(m2, false);

    h.connect_and_settle(&shell, cx);

    // 1. Spam thread #3 has remote hero.png -> MUST be non-empty & masked (zero HTTP, exact counts!)
    let spam_tid = shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.remote_thread_id == "th-0003")
            .unwrap()
            .id
            .clone()
    });
    shell.update(cx, |s, cx| {
        let inbox_pid = s.state().loci[0].main.panels[0];
        s.state_mut().open_child_from(
            inbox_pid,
            NavTarget::new("mail.thread", spam_tid.clone(), "Spam"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    h.settle(cx);
    assert!(!h.media.requests().iter().any(|p| p == "/hero.png"));
    let spam_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let spam_imgs: Vec<_> = h
        .probe
        .snapshot()
        .rich_images
        .into_iter()
        .filter(|i| i.panel_id == spam_pid)
        .collect();
    assert!(
        !spam_imgs.is_empty(),
        "Spam thread must probe its masked remote image (non-vacuous check!)"
    );
    assert_eq!(
        spam_imgs
            .iter()
            .filter(|i| matches!(i.state, ImageViewState::Failed))
            .count(),
        1,
        "Spam banner with alt text must render as masked Failed state: {spam_imgs:?}"
    );
    assert_eq!(
        spam_imgs
            .iter()
            .filter(|i| matches!(i.state, ImageViewState::Loading | ImageViewState::Ready(_)))
            .count(),
        0
    );

    // 2. CID-only thread #1 -> fetches cid: with empty remote URLs -> 1-to-1 correlated RenderImage sprite!
    let cid_tid = shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.remote_thread_id == "th-0001")
            .unwrap()
            .id
            .clone()
    });
    shell.update(cx, |s, cx| {
        let inbox_pid = s.state().loci[0].main.panels[0];
        s.state_mut().open_child_from(
            inbox_pid,
            NavTarget::new("mail.thread", cid_tid.clone(), "CID Only"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    h.settle(cx);
    let cid_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let cid_snap = h.probe.snapshot();
    let cid_ready: Vec<_> = cid_snap
        .rich_images
        .iter()
        .filter(|i| i.panel_id == cid_pid && matches!(i.state, ImageViewState::Ready(_)))
        .collect();
    assert_eq!(cid_ready.len(), 1);
    assert_every_ready_probe_correlates_to_painted_sprite(
        &cid_ready,
        &cx.painted_image_sprites(),
        "cid-only thread #1",
    );

    // 3. Multi-message thread with 128 distinct remote images (> old 96 URL cap!):
    //    ALL 128 resolve to Ready (0 Loading, 0 Failed) and visible ones correlate 1-to-1 to painted sprites!
    let big_tid = shell.read_with(cx, |s, _| {
        s.state()
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.remote_thread_id == "th-big-128")
            .unwrap()
            .id
            .clone()
    });
    shell.update(cx, |s, cx| {
        let inbox_pid = s.state().loci[0].main.panels[0];
        s.state_mut().open_child_from(
            inbox_pid,
            NavTarget::new("mail.thread", big_tid.clone(), "128 Images"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    h.settle(cx);
    let big_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let big_snap = h.probe.snapshot();
    let big_imgs: Vec<_> = big_snap
        .rich_images
        .iter()
        .filter(|i| i.panel_id == big_pid)
        .collect();
    let big_ready: Vec<_> = big_imgs
        .iter()
        .copied()
        .filter(|i| matches!(i.state, ImageViewState::Ready(_)))
        .collect();
    assert_eq!(
        big_ready.len(),
        128,
        "ALL 128 remote images across two messages must reach Ready (zero tail abandoned >96)! got {} ready of {}",
        big_ready.len(),
        big_imgs.len()
    );
    assert_every_ready_probe_correlates_to_painted_sprite(
        &big_ready,
        &cx.painted_image_sprites(),
        "128-image multi-message thread",
    );

    h.shutdown();
}

#[gpui::test]
fn email_inline_links_register_pointer_cursor_hitboxes_and_open_on_click(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    use superapp_core::{
        Align, DocBlock, DocMode, InlineSpan, MailMessageRecord, MailThreadRecord, PanelKey,
        RichDoc,
    };

    let mut state = ShellState::demo();
    state.store.mail_live_mode = true;
    let thread_id = "th-link-cursor-test".to_string();
    let rich_doc = RichDoc {
        mode: DocMode::Original,
        fallback_note: None,
        blocks: vec![
            DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans: vec![
                    InlineSpan::plain("Read the "),
                    InlineSpan::Text {
                        text: "release notes".into(),
                        bold: false,
                        italic: false,
                        underline: true,
                        strike: false,
                        code: false,
                        color: None,
                        link: Some("https://example.com/inline-link".into()),
                    },
                    InlineSpan::plain(" before deploying."),
                ],
            },
            DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans: vec![
                    InlineSpan::plain("Wrapped link: "),
                    InlineSpan::Text {
                        text: "this is a deliberately long inline link label that wraps cleanly across multiple rendered lines inside the mail thread panel viewport".into(),
                        bold: false,
                        italic: false,
                        underline: true,
                        strike: false,
                        code: false,
                        color: None,
                        link: Some("https://example.com/wrapped-link".into()),
                    },
                ],
            },
            DocBlock::Paragraph {
                align: Align::Center,
                truncate: false,
                spans: vec![
                    InlineSpan::plain("Manage preferences · "),
                    InlineSpan::Text {
                        text: "Unsubscribe".into(),
                        bold: false,
                        italic: false,
                        underline: true,
                        strike: false,
                        code: false,
                        color: None,
                        link: Some("https://example.com/centered-link".into()),
                    },
                ],
            },
        ],
    };
    state.store.mail.threads.push(MailThreadRecord {
        id: thread_id.clone(),
        account_id: "acc-1".into(),
        account_label: "Fastmail".into(),
        remote_thread_id: "rth-links".into(),
        folder: superapp_core::MailFolder::Inbox,
        subject: "Inline Link Cursor Verification".into(),
        snippet: "Check inline, wrapped, and centered links".into(),
        from_name: "Alice".into(),
        from_email: "alice@example.com".into(),
        last_message_at: 1_700_000_000_000,
        time_label: "12:00".into(),
        unread: false,
        starred: false,
        has_attachments: false,
        has_draft: false,
        message_count: 1,
        messages_loaded: true,
        messages: vec![MailMessageRecord {
            id: "msg-links-1".into(),
            thread_id: thread_id.clone(),
            account_id: "acc-1".into(),
            remote_message_id: "rm-1".into(),
            rfc_message_id: Some("<links-1@example.com>".into()),
            in_reply_to: None,
            references: None,
            from_name: "Alice".into(),
            from_email: "alice@example.com".into(),
            reply_to: None,
            to: vec!["me@example.com".into()],
            cc: Vec::new(),
            date_ms: 1_700_000_000_000,
            date_label: "12:00".into(),
            unread: false,
            starred: false,
            is_draft: false,
            body_plain: "Read the release notes before deploying.".into(),
            has_html: true,
            reader_doc: Some(rich_doc.clone()),
            original_doc: Some(rich_doc),
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        }],
    });
    state.launch_into_new_locus(PanelKey::new("mail.thread", thread_id));

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let os_hooks = RecordingOsHooks::new();
    let mut deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    deps.os_hooks = Arc::clone(&os_hooks) as Arc<dyn superapp_desktop::OsHooks>;

    let (_shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();

    let snap = probe.snapshot();
    let inline_segs: Vec<_> = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "https://example.com/inline-link")
        .collect();
    let wrapped_segs: Vec<_> = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "https://example.com/wrapped-link")
        .collect();
    let centered_segs: Vec<_> = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "https://example.com/centered-link")
        .collect();

    assert_eq!(inline_segs.len(), 1, "expected 1 segment for inline link");
    assert!(inline_segs[0].pointer_cursor, "inline link must register PointingHand cursor");
    assert!(
        f32::from(inline_segs[0].bounds.size.width) > 20.0
            && f32::from(inline_segs[0].bounds.size.height) > 10.0,
        "inline link hitbox must have non-zero visual size: {:?}",
        inline_segs[0].bounds
    );
    assert!(
        wrapped_segs.len() >= 2,
        "wrapped inline link must register one PointingHand hitbox per wrapped line; got {}",
        wrapped_segs.len()
    );
    assert!(
        wrapped_segs.iter().all(|s| s.pointer_cursor),
        "every wrapped segment must register PointingHand cursor"
    );
    assert_eq!(centered_segs.len(), 1, "expected 1 segment for centered link");
    assert!(centered_segs[0].pointer_cursor);
    assert!(
        f32::from(centered_segs[0].bounds.origin.x) > f32::from(inline_segs[0].bounds.origin.x) + 40.0,
        "centered link hitbox must be shifted right to match TextAlign::Center (centered={:?}, inline={:?})",
        centered_segs[0].bounds,
        inline_segs[0].bounds
    );

    // 1. Hovering & clicking inside plain text BEFORE the inline link shows IBeam and must NOT open any link.
    let plain_pt = point(
        inline_segs[0].bounds.origin.x - px(12.0),
        inline_segs[0].bounds.center().y,
    );
    vcx.simulate_mouse_move(plain_pt, None, Modifiers::none());
    assert_eq!(vcx.active_cursor_style(), gpui::CursorStyle::IBeam);
    vcx.simulate_click(plain_pt, Modifiers::none());
    vcx.simulate_frame();
    assert!(
        os_hooks.opened_urls.lock().unwrap().is_empty(),
        "clicking plain text beside link must not open a URL"
    );

    // 2. Hovering inside the inline link hitbox switches platform cursor to PointingHand and clicking opens the exact URL.
    vcx.simulate_mouse_move(inline_segs[0].bounds.center(), None, Modifiers::none());
    assert_eq!(vcx.active_cursor_style(), gpui::CursorStyle::PointingHand);
    vcx.simulate_click(inline_segs[0].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        *os_hooks.opened_urls.lock().unwrap(),
        vec!["https://example.com/inline-link".to_string()]
    );

    // 3. Clicking the centered link at its centered visual bounds opens the centered URL,
    //    whereas clicking empty left margin on that centered line does NOT.
    let centered_margin_pt = point(
        inline_segs[0].bounds.origin.x,
        centered_segs[0].bounds.center().y,
    );
    vcx.simulate_click(centered_margin_pt, Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        os_hooks.opened_urls.lock().unwrap().len(),
        1,
        "clicking empty margin to the left of a centered link must not activate it"
    );
    vcx.simulate_click(centered_segs[0].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        *os_hooks.opened_urls.lock().unwrap(),
        vec![
            "https://example.com/inline-link".to_string(),
            "https://example.com/centered-link".to_string(),
        ]
    );

    // 4. Drag-selecting across a link suppresses PointingHand during the drag, does NOT open
    //    the link on release, and immediately restores PointingHand on MouseUp!
    let drag_start = point(
        inline_segs[0].bounds.origin.x + px(4.0),
        inline_segs[0].bounds.center().y,
    );
    let drag_end = point(
        inline_segs[0].bounds.right() - px(4.0),
        inline_segs[0].bounds.center().y,
    );
    vcx.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    let during_drag = probe.snapshot();
    assert!(
        during_drag.selectable_links.iter().all(|l| !l.pointer_cursor),
        "PointingHand must pause while actively drag-selecting text across links"
    );
    vcx.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    let after_drag = probe.snapshot();
    assert!(
        after_drag.selectable_links.iter().all(|l| l.pointer_cursor),
        "PointingHand must immediately restore after drag selection ends"
    );
    assert_eq!(
        os_hooks.opened_urls.lock().unwrap().len(),
        2,
        "drag-selecting across a link must NOT trigger link navigation"
    );
}

#[gpui::test]
fn desktop_multiselect_preserves_header_and_list_layout(cx: &mut TestAppContext) {
    let (h, shell, vcx) = DesktopMailHarness::setup(cx, 12, None, false);
    h.connect_and_settle(&shell, vcx);

    let inbox_pid = shell.read_with(vcx, |s, _| {
        s.state()
            .focused_panel_id()
            .expect("focused mail inbox panel")
    });

    // Test at BOTH default width (5u) AND minimum width (4u), where adding any extra Header stat
    // would immediately wrap onto a 2nd line and shift the filter bar + list viewport downward.
    for (label, narrow_steps) in [("default-5u", 0usize), ("narrow-4u", 1usize)] {
        for _ in 0..narrow_steps {
            shell.update(vcx, |s, cx| {
                s.state_mut().run_panel_action(inbox_pid, "width.narrow");
                s.notify_state_changed_now(cx);
            });
            vcx.simulate_frame();
        }
        vcx.simulate_frame();

        let snap0 = h.probe.snapshot();
        let hdr0 = *snap0
            .header_bounds
            .get(&inbox_pid)
            .unwrap_or_else(|| panic!("[{label}] missing header bounds before mark"));
        let vp0 = *snap0
            .list_viewports
            .get(&inbox_pid)
            .unwrap_or_else(|| panic!("[{label}] missing list viewport before mark"));
        let rows0 = snap0
            .list_rows
            .get(&inbox_pid)
            .unwrap_or_else(|| panic!("[{label}] missing list rows before mark"));
        assert!(rows0.len() >= 2, "[{label}] expected at least 2 visible rows");
        let row0_key = rows0[0].key.clone();
        let row0_bounds0 = rows0[0].bounds;
        let row0_content0 = *snap0
            .list_row_content_bounds
            .get(&(inbox_pid, row0_key.clone()))
            .expect("row0 content bounds");

        // 1. Mark 1 row (`Space` equivalent)
        shell.update(vcx, |s, cx| {
            s.state_mut().trigger_space_action();
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
        assert_eq!(
            shell.read_with(vcx, |s, _| {
                s.state().panels[&inbox_pid].list_state().unwrap().marked_count()
            }),
            1,
            "[{label}] expected 1 marked row after toggle"
        );

        let check_layout = |phase: &str, snap: &superapp_desktop::FrameProbeSnapshot| {
            let hdr = *snap
                .header_bounds
                .get(&inbox_pid)
                .unwrap_or_else(|| panic!("[{label}/{phase}] missing header bounds"));
            let vp = *snap
                .list_viewports
                .get(&inbox_pid)
                .unwrap_or_else(|| panic!("[{label}/{phase}] missing list viewport"));
            let rows = snap
                .list_rows
                .get(&inbox_pid)
                .unwrap_or_else(|| panic!("[{label}/{phase}] missing list rows"));
            let row0 = rows
                .iter()
                .find(|r| r.key == row0_key)
                .unwrap_or_else(|| panic!("[{label}/{phase}] missing row0"));
            let row0_content = *snap
                .list_row_content_bounds
                .get(&(inbox_pid, row0_key.clone()))
                .unwrap_or_else(|| panic!("[{label}/{phase}] missing row0 content bounds"));

            let approx = |a: gpui::Pixels, b: gpui::Pixels| (f32::from(a) - f32::from(b)).abs() < 0.5;
            assert!(
                approx(hdr.origin.y, hdr0.origin.y) && approx(hdr.size.height, hdr0.size.height),
                "[{label}/{phase}] Header bounds changed on multiselect: before={hdr0:?}, after={hdr:?}"
            );
            assert!(
                approx(vp.origin.y, vp0.origin.y) && approx(vp.size.height, vp0.size.height),
                "[{label}/{phase}] List viewport shifted on multiselect: before={vp0:?}, after={vp:?}"
            );
            assert!(
                approx(row0.bounds.origin.y, row0_bounds0.origin.y)
                    && approx(row0.bounds.size.height, row0_bounds0.size.height),
                "[{label}/{phase}] First row shifted on multiselect: before={row0_bounds0:?}, after={:?}",
                row0.bounds
            );
            assert!(
                approx(row0_content.origin.x, row0_content0.origin.x)
                    && approx(row0_content.origin.y, row0_content0.origin.y)
                    && approx(row0_content.size.width, row0_content0.size.width)
                    && approx(row0_content.size.height, row0_content0.size.height),
                "[{label}/{phase}] First row content shifted on multiselect: before={row0_content0:?}, after={row0_content:?}"
            );
        };

        check_layout("1-marked", &h.probe.snapshot());

        // 2. Extend range selection to 2 rows (`Shift+Down` equivalent)
        shell.update(vcx, |s, cx| {
            s.state_mut().move_focused_selection(1, true);
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
        assert_eq!(
            shell.read_with(vcx, |s, _| {
                s.state().panels[&inbox_pid].list_state().unwrap().marked_count()
            }),
            2,
            "[{label}] expected 2 marked rows after Shift+Down"
        );
        check_layout("2-marked", &h.probe.snapshot());

        // 3. Clear marks (`Esc` equivalent)
        shell.update(vcx, |s, cx| {
            assert!(s.state_mut().clear_marks_in_focused_list());
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
        assert_eq!(
            shell.read_with(vcx, |s, _| {
                s.state().panels[&inbox_pid].list_state().unwrap().marked_count()
            }),
            0,
            "[{label}] expected 0 marked rows after clear"
        );
        check_layout("cleared", &h.probe.snapshot());
    }
}
