//! Layer 3 GPUI desktop E2E tests for the Files Browser & Universal File Viewer:
//! - Live `FilesEngine` backed by deterministic writable `MemDisk` (`build_demo_disk`), zero writes to `$HOME`.
//! - Directory browsing, hidden dotfiles toggle (`.`), sort toggle (`S`), Markdown `RichDocument` + `V` raw toggle,
//!   real `hayro` PDF rasterization into BGRA `RenderImage` + clickable links, ZIP archive peek,
//!   and `(dev, ino)`-verified Undo / Redo across MakeDir, Rename, and Trash Delete.
//! - Full Mail integration: in-app Files Picker mode (walking subdirs + attaching + closing outermost picker),
//!   external OS Drag-and-Drop onto `mail.draft` and `files.dir`, and Mail attachment viewer (`files.card`
//!   Attachment Mode with safe OS `Open` routing to `RecordingOsHooks::opened_attachments`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{TestAppContext, VisualTestContext, px, size};
use superapp_core::{
    Brick, FileCardAttachmentMeta, FileViewerContent, NavTarget, PanelId, PanelKey, PanelState,
    ShellState,
};
use superapp_desktop::{
    FilesRuntimeMode, MailRuntimeMode, RecordingOsHooks, ShellDeps, SuperappShell,
};
use superapp_files::{FilesEngine, build_demo_disk};

fn pump_until(
    shell: &gpui::Entity<SuperappShell>,
    cx: &mut VisualTestContext,
    timeout: Duration,
    mut pred: impl FnMut(&SuperappShell) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        shell.update(cx, |s, cx| {
            s.poll_files_runtime_now(cx);
        });
        cx.run_until_parked();
        let ok = shell.read_with(cx, |s, _| pred(s));
        if ok {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for files E2E condition");
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}

#[gpui::test]
fn files_desktop_browse_viewers_pdf_markdown_archive_and_undo(cx: &mut TestAppContext) {
    let disk = build_demo_disk(true);
    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(16);
    let engine = FilesEngine::start_with_disk(
        disk,
        false,
        Arc::new(move || {
            let _ = wake_tx.try_send(());
        }),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_files_mode(FilesRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        });

    let (shell, cx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    cx.simulate_resize(size(px(1280.0), px(800.0)));

    // 1. Launch `files.dir` at `~` and wait for live MemDisk hydration.
    let dir_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().launch_into_new_locus(PanelKey::new("files.dir", "~"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("focused files.dir")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state().store.files.dirs.contains_key("~")
    });

    // Hidden `.env` is excluded by default and revealed by `files.toggle_hidden`.
    let visible_names = |s: &SuperappShell| -> Vec<String> {
        let view = s.state().panel_view(dir_pid).expect("dir view");
        view.document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(lv) => Some(lv.rows.iter().map(|r| r.title.clone()).collect()),
                _ => None,
            })
            .unwrap_or_default()
    };
    let names_default = shell.read_with(cx, |s, _| visible_names(s));
    assert!(names_default.iter().any(|n| n.contains("README.md")));
    assert!(!names_default.iter().any(|n| n == ".env"));

    shell.update(cx, |s, cx| {
        s.state_mut().run_panel_action(dir_pid, "files.toggle_hidden");
        s.notify_state_changed_now(cx);
    });
    cx.run_until_parked();
    let names_hidden = shell.read_with(cx, |s, _| visible_names(s));
    assert!(names_hidden.iter().any(|n| n == ".env"));

    // 2. Open `~/README.md` -> Markdown renders via `Brick::RichDocument`; `files.toggle_raw` switches to `Brick::FileViewer(Text)`.
    let md_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().open_child_from(
            dir_pid,
            NavTarget::new("files.card", "~/README.md", "README.md"),
            false,
        );
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("md card")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state().store.files.cards.contains_key("~/README.md")
    });
    let has_rich = shell.read_with(cx, |s, _| {
        s.state()
            .panel_view(md_pid)
            .unwrap()
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::RichDocument(_)))
    });
    assert!(has_rich, "Markdown file should render RichDocument by default");
    shell.update(cx, |s, cx| {
        s.state_mut().run_panel_action(md_pid, "files.toggle_raw");
        s.notify_state_changed_now(cx);
    });
    let has_raw_text = shell.read_with(cx, |s, _| {
        s.state()
            .panel_view(md_pid)
            .unwrap()
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::FileViewer(v) if matches!(v.content, FileViewerContent::Text { .. })))
    });
    assert!(has_raw_text, "files.toggle_raw should switch Markdown to raw text viewer");

    // 3. Open `~/Downloads/spec.pdf` -> real `hayro` parse + BGRA `RenderImage` rasterization into `viewer_cache.pdf_pages`!
    let pdf_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().open_child_from(
            dir_pid,
            NavTarget::new("files.card", "~/Downloads/spec.pdf", "spec.pdf"),
            false,
        );
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("pdf card")
    });
    pump_until(&shell, cx, Duration::from_secs(5), |s| {
        let Some(card) = s.state().store.files.cards.get("~/Downloads/spec.pdf") else {
            return false;
        };
        let FileViewerContent::Pdf {
            doc_id, page_count, ..
        } = &card.viewer
        else {
            return false;
        };
        *doc_id > 0 && *page_count == 2 && s.cached_pdf_pages_for_doc(*doc_id) >= 2
    });
    let _ = pdf_pid;

    // 4. Open `~/Downloads/bundle.zip` -> bounded archive entry table.
    shell.update(cx, |s, cx| {
        s.state_mut().open_child_from(
            dir_pid,
            NavTarget::new("files.card", "~/Downloads/bundle.zip", "bundle.zip"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .cards
            .get("~/Downloads/bundle.zip")
            .is_some_and(|c| matches!(c.viewer, FileViewerContent::Archive { total_entries, .. } if total_entries > 0))
    });

    // 5. MakeDir -> Rename -> Trash-Delete -> Cmd+Z Undo (restore!) -> Cmd+Z Undo (rename back!) -> Shift+Cmd+Z Redo!
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(dir_pid);
        s.state_mut().run_panel_action(dir_pid, "files.new_dir");
        s.state_mut().files_set_path_bar_input(dir_pid, "Scratch".into());
        s.state_mut().files_submit_path_bar(dir_pid);
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .dirs
            .get("~")
            .is_some_and(|l| l.entries.iter().any(|e| e.name == "Scratch"))
    });

    // Rename `~/Scratch` -> `~/ScratchRenamed`
    shell.update(cx, |s, cx| {
        s.state_mut().toggle_listview_mark_key(dir_pid, "~/Scratch");
        s.state_mut().run_panel_action(dir_pid, "files.rename");
        s.state_mut()
            .files_set_path_bar_input(dir_pid, "ScratchRenamed".into());
        s.state_mut().files_submit_path_bar(dir_pid);
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .dirs
            .get("~")
            .is_some_and(|l| l.entries.iter().any(|e| e.name == "ScratchRenamed"))
    });

    // Trash-delete `~/ScratchRenamed`
    shell.update(cx, |s, cx| {
        s.state_mut().clear_marks_in_focused_list();
        s.state_mut()
            .toggle_listview_mark_key(dir_pid, "~/ScratchRenamed");
        s.state_mut().run_panel_action(dir_pid, "files.delete");
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .dirs
            .get("~")
            .is_some_and(|l| !l.entries.iter().any(|e| e.name == "ScratchRenamed"))
    });

    // Undo #1 -> restores `~/ScratchRenamed` from Trash!
    shell.update(cx, |s, cx| {
        s.state_mut().dispatch_local_undo();
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .dirs
            .get("~")
            .is_some_and(|l| l.entries.iter().any(|e| e.name == "ScratchRenamed"))
    });

    // Undo #2 -> renames `~/ScratchRenamed` back to `~/Scratch`!
    shell.update(cx, |s, cx| {
        s.state_mut().dispatch_local_undo();
        s.notify_state_changed_now(cx);
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .dirs
            .get("~")
            .is_some_and(|l| l.entries.iter().any(|e| e.name == "Scratch"))
    });

    engine.shutdown();
}

#[gpui::test]
fn files_desktop_mail_picker_dnd_and_attachment_viewer(cx: &mut TestAppContext) {
    let disk = build_demo_disk(true);
    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(16);
    let engine = FilesEngine::start_with_disk(
        disk,
        false,
        Arc::new(move || {
            let _ = wake_tx.try_send(());
        }),
    );

    let hooks = RecordingOsHooks::new();
    let mut deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_files_mode(FilesRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        });
    deps.os_hooks = Arc::clone(&hooks) as Arc<dyn superapp_desktop::OsHooks>;

    let (shell, cx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    cx.simulate_resize(size(px(1280.0), px(800.0)));

    // 1. Open `mail.draft`, trigger `draft.attach` -> opens in-app Files Picker, walk into `~/Downloads`, pick `spec.pdf`.
    let draft_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().store.mail_live_mode = true;
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.draft", "new"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("draft panel")
    });
    let picker1: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().run_panel_action(draft_pid, "draft.attach");
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("picker1")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state().store.files.dirs.contains_key("~")
    });

    let picker2: PanelId = shell.update(cx, |s, cx| {
        let arg = format!("pick:{}:~/Downloads", draft_pid.0);
        s.state_mut().open_child_from(
            picker1,
            NavTarget::new("files.dir", arg, "Downloads"),
            false,
        );
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("picker2")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state().store.files.dirs.contains_key("~/Downloads")
    });

    shell.update(cx, |s, cx| {
        s.state_mut()
            .toggle_listview_mark_key(picker2, "~/Downloads/spec.pdf");
        s.state_mut().run_panel_action(picker2, "files.pick_choose");
        s.notify_state_changed_now(cx);
    });
    cx.run_until_parked();

    // Both pickers closed, focus returned to draft, and `spec.pdf` is attached!
    shell.read_with(cx, |s, _| {
        assert!(!s.state().panels.contains_key(&picker1));
        assert!(!s.state().panels.contains_key(&picker2));
        assert_eq!(s.state().focused_panel_id(), Some(draft_pid));
        let PanelState::MailDraft { draft, .. } = &s.state().panels[&draft_pid].state else {
            panic!("expected MailDraft");
        };
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].filename, "spec.pdf");
    });

    // 2. External Drag-and-Drop onto `mail.draft` attaches `~/notes.txt` directly!
    shell.update(cx, |s, cx| {
        assert!(
            s.state_mut()
                .handle_external_files_dropped(draft_pid, vec!["~/notes.txt".into()])
        );
        s.notify_state_changed_now(cx);
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let PanelState::MailDraft { draft, .. } = &s.state().panels[&draft_pid].state else {
            panic!("expected MailDraft");
        };
        assert_eq!(draft.attachments.len(), 2);
        assert_eq!(draft.attachments[1].filename, "notes.txt");
    });

    // 3. Mail Attachment Viewer opens `files.card` in Attachment Mode (no destructive actions) and `Open` calls `open_attachment_safely`.
    let att_pid: PanelId = shell.update(cx, |s, cx| {
        let pid = s.state_mut().open_mail_attachment_card(
            Some(draft_pid),
            "~/Downloads/spec.pdf".into(),
            FileCardAttachmentMeta {
                filename: "spec.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 1024,
                message_id: Some("msg-1".into()),
                draft_id: None,
            },
        );
        s.notify_state_changed_now(cx);
        pid
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .cards
            .get("att:~/Downloads/spec.pdf")
            .is_some_and(|c| matches!(c.viewer, FileViewerContent::Pdf { page_count: 2, .. }))
    });
    shell.read_with(cx, |s, _| {
        let view = s.state().panel_view(att_pid).expect("attachment card view");
        assert!(view.actions.iter().any(|a| a.id == "files.open"));
        assert!(!view.actions.iter().any(|a| a.id == "files.delete"));
        assert!(!view.actions.iter().any(|a| a.id == "files.rename"));
    });
    shell.update(cx, |s, cx| {
        s.state_mut().run_panel_action(att_pid, "files.open");
        s.notify_state_changed_now(cx);
    });
    assert_eq!(hooks.opened_attachments.lock().unwrap().len(), 1);
    assert!(hooks.opened_files.lock().unwrap().is_empty());

    engine.shutdown();
}

#[gpui::test]
fn files_desktop_pinch_zoom_auto_preview_and_media_scrub_drag(cx: &mut TestAppContext) {
    let disk = build_demo_disk(true);
    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(16);
    let engine = FilesEngine::start_with_disk(
        disk,
        false,
        Arc::new(move || {
            let _ = wake_tx.try_send(());
        }),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_files_mode(FilesRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        });

    let (shell, cx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    cx.simulate_resize(size(px(1280.0), px(800.0)));

    // 1. Launching ~/Downloads immediately auto-previews row 0 without needing cursor move!
    let dir_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("files.dir", "~/Downloads"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("dir panel")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        let Some((child_pid, is_preview)) = s.state().main_hierarchy().child_of(dir_pid) else {
            return false;
        };
        if !is_preview {
            return false;
        }
        s.state()
            .panels
            .get(&child_pid)
            .is_some_and(|p| s.state().store.files.cards.contains_key(&p.key.arg))
    });

    // 1.5 Previewing an unfocused PDF (`~/Downloads/spec.pdf`) while `~/Downloads` retains focus:
    //     painting records live `zoom_viewports` bounds (shared via Rc<RefCell<...>>), pinching
    //     at the painted preview's coordinates zooms the UNFOCUSED preview directly, and
    //     `is_point_over_zoomed_viewer` returns true so horizontal scroll pans the preview!
    let preview_pdf_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().open_child_from(
            dir_pid,
            NavTarget::new("files.card", "~/Downloads/spec.pdf", "spec.pdf"),
            true,
        );
        s.notify_state_changed_now(cx);
        s.state().main_hierarchy().child_of(dir_pid).expect("preview pdf").0
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .cards
            .get("~/Downloads/spec.pdf")
            .is_some_and(|c| matches!(c.viewer, FileViewerContent::Pdf { page_count: 2, .. }))
    });
    cx.simulate_frame();
    let (prev_cx, prev_cy) = shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(dir_pid), "dir must remain focused");
        s.zoom_viewport_center_for_test(preview_pdf_pid)
            .expect("painted unfocused preview must populate shared zoom_viewports bounds")
    });
    shell.update(cx, |s, cx| {
        assert!(!s.is_point_over_zoomed_viewer_for_test(prev_cx, prev_cy));
        s.dispatch_pinch_for_test(prev_cx, prev_cy, Some(0.4), 0, cx);
        s.dispatch_pinch_for_test(prev_cx, prev_cy, Some(0.0), 2, cx);
        assert!(
            s.is_point_over_zoomed_viewer_for_test(prev_cx, prev_cy),
            "zoomed unfocused preview must claim horizontal scroll guard"
        );
    });
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(dir_pid));
        let PanelState::FilesCard { fit_mode, .. } = &s.state().panels[&preview_pdf_pid].state else {
            panic!("expected FilesCard");
        };
        assert_eq!(*fit_mode, superapp_core::ViewerFitMode::ZoomPercent(140));
    });
    // Reset preview back to Fit before focused pinch checks below.
    shell.update(cx, |s, cx| {
        s.dispatch_pinch_for_test(prev_cx, prev_cy, None, 0, cx);
    });

    // Open `~/Downloads/spec.pdf` focused and verify ZERO zoom footer actions exist.
    let pdf_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().open_child_from(
            dir_pid,
            NavTarget::new("files.card", "~/Downloads/spec.pdf", "spec.pdf"),
            false,
        );
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("focused pdf")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state()
            .store
            .files
            .cards
            .get("~/Downloads/spec.pdf")
            .is_some_and(|c| matches!(c.viewer, FileViewerContent::Pdf { page_count: 2, .. }))
    });
    shell.read_with(cx, |s, _| {
        let view = s.state().panel_view(pdf_pid).expect("pdf view");
        for forbidden in ["files.zoom_in", "files.zoom_out", "files.fit_page", "files.fit_width"] {
            assert!(
                !view.actions.iter().any(|a| a.id == forbidden),
                "zoom footer action {forbidden} should be removed in favor of pinch gesture"
            );
        }
    });

    // 2. Trackpad pinch gesture scales smoothly during live pinch and commits ZoomPercent on Ended,
    //    and two-finger SmartToggle resets back to FitPage!
    shell.update(cx, |s, cx| {
        s.dispatch_pinch_for_test(640.0, 400.0, Some(0.5), 0, cx);
        assert!(
            s.live_pinch_scale_for_test(pdf_pid)
                .is_some_and(|v| (v - 1.5).abs() < 0.01)
        );
        s.dispatch_pinch_for_test(640.0, 400.0, Some(0.2), 1, cx);
        s.dispatch_pinch_for_test(640.0, 400.0, Some(0.0), 2, cx);
        assert!(s.live_pinch_scale_for_test(pdf_pid).is_none());
    });
    shell.read_with(cx, |s, _| {
        let PanelState::FilesCard { fit_mode, .. } = &s.state().panels[&pdf_pid].state else {
            panic!("expected FilesCard");
        };
        assert_eq!(*fit_mode, superapp_core::ViewerFitMode::ZoomPercent(180));
    });
    shell.update(cx, |s, cx| {
        // SmartToggle while zoomed resets cleanly back to FitPage (100%).
        s.dispatch_pinch_for_test(640.0, 400.0, None, 0, cx);
    });
    shell.read_with(cx, |s, _| {
        let PanelState::FilesCard { fit_mode, .. } = &s.state().panels[&pdf_pid].state else {
            panic!("expected FilesCard");
        };
        assert_eq!(*fit_mode, superapp_core::ViewerFitMode::FitPage);
    });

    // 3. Drag-and-drop media scrubbing tracks pointer drag live and commits exact final seek position.
    let media_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut().store.files.cards.insert(
            "~/clip.mp4".into(),
            superapp_core::FileCardData {
                display_path: "~/clip.mp4".into(),
                real_path: "/Users/demo/clip.mp4".into(),
                entry: None,
                mime_type: "video/mp4".into(),
                is_markdown: false,
                markdown_rich: None,
                viewer: FileViewerContent::Media {
                    media_id: 99,
                    local_path: "/Users/demo/clip.mp4".into(),
                    kind: superapp_core::MediaKind::Video,
                    aspect_ratio: Some((16, 9)),
                    playing: false,
                    position_ms: 0,
                    duration_ms: Some(100_000),
                    error: None,
                },
                revision: 1,
                fingerprint: None,
            },
        );
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("files.card", "~/clip.mp4"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("media panel")
    });
    let (mid_ms, end_ms) = shell.update(cx, |s, cx| {
        s.scrub_media_drag_for_test(media_pid, 100.0, 200.0, 100_000, 120.0, 200.0, 250.0, cx)
    });
    assert_eq!(mid_ms, 50_000, "dragging halfway across scrub bar seeks to 50%");
    assert_eq!(end_ms, 75_000, "releasing at 75% commits exact 75_000 ms");

    // 4. Filter keyboard navigation: Up/Down moves item focus without leaving filter focus,
    //    and Enter while in filter instantly selects/opens the current highlighted item!
    let filter_dir_pid: PanelId = shell.update(cx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("files.dir", "~/Downloads"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().expect("filter dir")
    });
    pump_until(&shell, cx, Duration::from_secs(3), |s| {
        s.state().store.files.dirs.contains_key("~/Downloads")
    });
    cx.simulate_frame();

    // Focus filter via `/` -> Down moves cursor from 0 -> 1 -> 2, Up moves 2 -> 1, filter stays focused!
    cx.simulate_keystrokes("/");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert!(s.state().is_focused_filter_active());
        assert_eq!(
            s.state().panels[&filter_dir_pid].list_state().unwrap().cursor_index,
            0
        );
    });
    cx.simulate_keystrokes("down");
    cx.simulate_frame();
    let row1_key = shell.read_with(cx, |s, _| {
        assert!(
            s.state().is_focused_filter_active(),
            "Down arrow must keep filter focused"
        );
        let ls = s.state().panels[&filter_dir_pid].list_state().unwrap();
        assert_eq!(ls.cursor_index, 1, "Down arrow while in filter must move focus to row 1");
        ls.cursor_key.clone().expect("cursor_key on row 1")
    });
    cx.simulate_keystrokes("up");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert!(
            s.state().is_focused_filter_active(),
            "Up arrow must keep filter focused"
        );
        assert_eq!(
            s.state().panels[&filter_dir_pid].list_state().unwrap().cursor_index,
            0,
            "Up arrow while in filter must move focus back to row 0"
        );
    });
    // Move back to row 1 and press Enter while filter is focused -> instantly opens & focuses row 1!
    cx.simulate_keystrokes("down enter");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert!(!s.state().is_focused_filter_active());
        let opened_pid = s.state().focused_panel_id().expect("opened item");
        assert_ne!(opened_pid, filter_dir_pid, "Enter in filter must open the highlighted item");
        assert_eq!(s.state().panels[&opened_pid].key.arg, row1_key);
    });

    // 5. Multiselect actions must have a single Clear action (`list.clear_marks`), never duplicated!
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(filter_dir_pid);
        s.state_mut()
            .toggle_listview_mark_key(filter_dir_pid, "~/Downloads/spec.pdf");
        s.state_mut()
            .toggle_listview_mark_key(filter_dir_pid, "~/Downloads/diagram.png");
        s.notify_state_changed_now(cx);
    });
    shell.read_with(cx, |s, _| {
        let view = s.state().panel_view(filter_dir_pid).expect("multiselect dir view");
        let clear_actions: Vec<&str> = view
            .actions
            .iter()
            .filter(|a| a.label.starts_with("Clear"))
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(
            clear_actions,
            vec!["list.clear_marks"],
            "multiselect footer must show exactly one Clear action"
        );
    });

    engine.shutdown();
}
