//! Layer 3 GPUI Desktop E2E tests for workspace layout & scroll persistence across restarts.

use gpui::{Entity, TestAppContext, VisualTestContext, point, px, size};
use superapp_core::mail_model::{MailAccount, MailProviderKind, MailSyncPhase};
use superapp_core::{
    MailFolder, MailHydration, MailMessageRecord, MailThreadRecord, PanelId, PanelKey, PanelState,
    PanelWidth, SavedListScroll, SavedPanelScroll, ShellState,
};
use superapp_desktop::{MailRuntimeMode, ShellDeps, SuperappShell};

fn long_body(prefix: &str, paragraphs: usize) -> String {
    (0..paragraphs)
        .map(|i| {
            format!(
                "{prefix} paragraph {i:02}: deterministic overflowing document text verifying real GPUI scroll capture and deferred post-hydration restoration across restart."
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn overflowing_mail_hydration(thread_count: usize) -> MailHydration {
    let mut h = MailHydration::default();
    h.accounts.push(MailAccount {
        id: "acc-1".into(),
        provider: MailProviderKind::Fastmail,
        email: "andrey@example.com".into(),
        display_name: "Andrey".into(),
        last_synced_label: "just now".into(),
        syncing: false,
        last_error: None,
        aliases: Vec::new(),
        sync_phase: MailSyncPhase::Idle,
        synced_messages: thread_count as u64,
        synced_threads: thread_count as u64,
        remote_total: Some(thread_count as u64),
        backfill_done: true,
        pending_ops: 0,
        google_sub: String::new(),
        granted_scopes: String::new(),
        mail_enabled: true,
        calendar_enabled: false,
        calendar_last_error: None,
    });
    for i in 0..thread_count {
        let tid = format!("thr-live-{i:03}");
        let msgs = if i == 0 {
            (0..6)
                .map(|m| MailMessageRecord {
                    id: format!("msg-{i}-{m}"),
                    thread_id: tid.clone(),
                    account_id: "acc-1".into(),
                    remote_message_id: format!("rm-{i}-{m}"),
                    rfc_message_id: None,
                    in_reply_to: None,
                    references: None,
                    from_name: format!("Sender {m}"),
                    from_email: format!("sender{m}@example.com"),
                    reply_to: None,
                    to: vec!["andrey@example.com".into()],
                    cc: Vec::new(),
                    date_ms: 1_764_888_000_000 + m as i64 * 60_000,
                    date_label: format!("10:{m:02}"),
                    unread: false,
                    starred: false,
                    is_draft: false,
                    body_plain: long_body(&format!("Message {m}"), 28),
                    has_html: false,
                    reader_doc: None,
                    original_doc: None,
                    attachments: Vec::new(),
                    inline_parts: Vec::new(),
                    list_unsubscribe: None,
                    list_unsubscribe_post: None,
                })
                .collect()
        } else {
            Vec::new()
        };
        h.threads.push(MailThreadRecord {
            id: tid,
            account_id: "acc-1".into(),
            account_label: "Andrey".into(),
            remote_thread_id: format!("rt-{i:03}"),
            subject: format!("Inbox Subject #{i:03}"),
            snippet: format!("Preview snippet for row {i:03}"),
            from_name: format!("Contact {i:03}"),
            from_email: format!("c{i:03}@example.com"),
            folder: MailFolder::Inbox,
            unread: i % 3 == 0,
            starred: false,
            has_attachments: false,
            has_draft: false,
            last_message_at: 1_764_888_000 - i as i64 * 120,
            time_label: "10:00".into(),
            message_count: msgs.len().max(1) as u32,
            messages_loaded: !msgs.is_empty(),
            messages: msgs,
        });
    }
    h
}

fn mount_with_deps(
    cx: &mut TestAppContext,
    deps: ShellDeps,
) -> (Entity<SuperappShell>, VisualTestContext) {
    let win = cx.add_window(|window, cx| {
        window.resize(size(px(1440.0), px(900.0)));
        SuperappShell::new_with_deps(window, cx, deps)
    });
    let shell = win.root(cx).expect("root");
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (shell, vcx)
}

#[gpui::test]
fn desktop_workspace_persists_layout_panel_state_and_scroll_positions_across_restarts(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();

    // --- Session 1: Build a multi-locus workspace with overflowing lists & documents ---
    let mut initial = ShellState::fresh_start(true, false);
    initial.apply_mail_hydration(overflowing_mail_hydration(45));
    let inbox_pid = initial.loci[0].main.panels[0];
    let thread_pid = initial.loci[0].main.preview_panel().expect("initial preview");
    initial.panels.get_mut(&inbox_pid).unwrap().max_width = PanelWidth::new(6);
    if let PanelState::MailInbox { list, .. } = &mut initial.panels.get_mut(&inbox_pid).unwrap().state
    {
        list.cursor_key = Some("thr-live-010".into());
        list.cursor_index = 10;
    }

    // Locus 2: Overflowing Notes editor (we will scroll it, switch back to Locus 0, and later
    // verify its scroll survives an intermediate restart where Locus 2 is NEVER visited!).
    initial.launch_into_new_locus(PanelKey::new("notes.list", "active"));
    let notes_list_pid = initial.focused_panel_id().unwrap();
    initial.open_child_from(
        notes_list_pid,
        superapp_core::NavTarget::new("notes.editor", "note-demo-1", "Demo Note"),
        true,
    );
    let note_pid = initial.loci[1].main.preview_panel().unwrap();
    initial.store.notes.loaded_notes.insert(
        "note-demo-1".into(),
        superapp_core::NoteRecord {
            id: "note-demo-1".into(),
            title: "Long Note".into(),
            body: long_body("Note body", 50),
            excerpt: "Note body".into(),
            revision: "rev-1".into(),
            created_ms: 1000,
            updated_ms: 2000,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "Just now".into(),
        },
    );
    initial.apply_notes_loaded(
        "note-demo-1",
        initial.store.notes.loaded_notes.get("note-demo-1").cloned(),
        false,
        None,
        None,
    );
    // Focus Locus 1 first so we can scroll Note editor in real GPUI layout.
    let (shell1, mut vcx1) = mount_with_deps(
        cx,
        ShellDeps::for_test(initial, MailRuntimeMode::Disabled)
            .with_workspace_state_db(db_path.clone()),
    );

    // Scroll Note editor in Locus 2 down by 420px.
    shell1.update(&mut vcx1, |s, cx| {
        s.state_mut().focus_panel(note_pid);
        s.notify_state_changed_now(cx);
    });
    let _ = vcx1.refresh();
    vcx1.run_until_parked();
    let (_, note_max) = shell1.read_with(&vcx1, |s, _| s.panel_scroll_offset(note_pid));
    assert!(note_max > 500.0, "expected overflowing note editor, got max={note_max}");
    shell1.update(&mut vcx1, |s, cx| {
        s.set_panel_scroll_y_for_test(note_pid, 420.0);
        // Switch back to Locus 0 (Mail)
        s.state_mut().switch_locus_index(0);
        s.notify_state_changed_now(cx);
    });
    let _ = vcx1.refresh();
    vcx1.run_until_parked();

    // Scroll Mail Inbox list down by 360px and Mail Thread body down by 510px.
    let (_, list_max) = shell1.read_with(&vcx1, |s, _| s.list_scroll_offset(inbox_pid));
    let (_, thread_max) = shell1.read_with(&vcx1, |s, _| s.panel_scroll_offset(thread_pid));
    assert!(list_max > 500.0, "expected overflowing inbox list, got max={list_max}");
    assert!(thread_max > 600.0, "expected overflowing mail thread, got max={thread_max}");

    shell1.update(&mut vcx1, |s, cx| {
        s.set_list_scroll_y_for_test(inbox_pid, 360.0);
        s.set_panel_scroll_y_for_test(thread_pid, 510.0);
        s.notify_state_changed_now(cx);
    });
    let _ = vcx1.refresh();
    vcx1.run_until_parked();

    // Save workspace on exit!
    shell1.update(&mut vcx1, |s, _| {
        s.save_workspace_state_for_test();
    });
    drop(vcx1);
    drop(shell1);

    // --- Session 2: Cold restart from superapp.db (never visiting Locus 2!) ---
    let loaded_snap = superapp_storage::load_workspace_snapshot(&db_path)
        .unwrap()
        .expect("saved workspace must exist in superapp.db");
    let (mut restored2, rhost2) = ShellState::from_workspace_snapshot(loaded_snap, true, false);
    // Hydrate mail + note data before/after mount.
    restored2.apply_mail_hydration(overflowing_mail_hydration(45));
    let r2_inbox = restored2.loci[0].main.panels[0];
    let r2_thread = restored2.loci[0].main.preview_panel().expect("restored preview");
    assert_eq!(restored2.loci.len(), 2);
    assert_eq!(restored2.active_locus, 0);
    assert_eq!(restored2.panels[&r2_inbox].max_width, PanelWidth::new(6));

    let (shell2, mut vcx2) = mount_with_deps(
        cx,
        ShellDeps::for_test(restored2, MailRuntimeMode::Disabled)
            .with_restored_host(rhost2)
            .with_workspace_state_db(db_path.clone()),
    );
    // One extra refresh cycle after deferred post-prepaint scroll restore runs.
    let _ = vcx2.refresh();
    vcx2.run_until_parked();

    let (list_y2, _) = shell2.read_with(&vcx2, |s, _| s.list_scroll_offset(r2_inbox));
    let (thread_y2, _) = shell2.read_with(&vcx2, |s, _| s.panel_scroll_offset(r2_thread));
    assert!(
        (list_y2 + 360.0).abs() <= 2.0,
        "Mail inbox list scroll must restore to -360px, got {list_y2}"
    );
    assert!(
        (thread_y2 + 510.0).abs() <= 2.0,
        "Mail thread body scroll must restore to -510px, got {thread_y2}"
    );

    // Quit Session 2 WITHOUT ever visiting Locus 2!
    shell2.update(&mut vcx2, |s, _| {
        s.save_workspace_state_for_test();
    });
    drop(vcx2);
    drop(shell2);

    // --- Session 3: Verify Locus 2's unvisited scroll position STILL survived! ---
    let loaded_snap3 = superapp_storage::load_workspace_snapshot(&db_path)
        .unwrap()
        .expect("session 2 workspace saved");
    let (mut restored3, rhost3) = ShellState::from_workspace_snapshot(loaded_snap3, true, false);
    let r3_note = restored3.loci[1].main.panels[1];
    assert_eq!(restored3.loci[1].main.focused_panel(), Some(r3_note));
    assert_eq!(
        rhost3.panel_scrolls.get(&r3_note).map(|p| p.body_y),
        Some(420.0),
        "unvisited Locus 2 scroll position must survive repeated restarts untouched"
    );

    // Switch to Locus 2 and hydrate note body -> verify GPUI applies exact 420px scroll!
    restored3.switch_locus_index(1);
    restored3.store.notes.loaded_notes.insert(
        "note-demo-1".into(),
        superapp_core::NoteRecord {
            id: "note-demo-1".into(),
            title: "Long Note".into(),
            body: long_body("Note body", 50),
            excerpt: "Note body".into(),
            revision: "rev-1".into(),
            created_ms: 1000,
            updated_ms: 2000,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "Just now".into(),
        },
    );
    restored3.apply_notes_loaded(
        "note-demo-1",
        restored3.store.notes.loaded_notes.get("note-demo-1").cloned(),
        false,
        None,
        None,
    );
    let (shell3, mut vcx3) = mount_with_deps(
        cx,
        ShellDeps::for_test(restored3, MailRuntimeMode::Disabled)
            .with_restored_host(rhost3)
            .with_workspace_state_db(db_path),
    );
    let _ = vcx3.refresh();
    vcx3.run_until_parked();

    let (note_y3, _) = shell3.read_with(&vcx3, |s, _| s.panel_scroll_offset(r3_note));
    assert!(
        (note_y3 + 420.0).abs() <= 2.0,
        "Locus 2 Note editor must restore to -420px even after an unvisited restart, got {note_y3}"
    );

    // Unused imports sanity check
    let _ = (point(px(0.0), px(0.0)), PanelId(0), SavedListScroll::default(), SavedPanelScroll::default());
}

#[gpui::test]
fn desktop_restored_scrolled_up_agent_chat_does_not_snap_to_bottom_across_restart(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();

    // Build a long Agent chat in Locus 1.
    let mut initial = ShellState::fresh_start(true, false);
    initial.launch_into_new_locus(PanelKey::new("agent.session", "chat:chat-scroll-1"));
    let chat_pid = initial.focused_panel_id().unwrap();
    let long_turns: Vec<superapp_core::AgentTurnRecord> = (0..18)
        .map(|i| superapp_core::AgentTurnRecord {
            id: format!("turn-{i}"),
            run_id: Some("run-1".into()),
            seq: i as i64,
            role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
            text: long_body(&format!("Agent turn {i}"), 4),
            thinking: None,
            server_searches: Vec::new(),
            contexts: Vec::new(),
            calls: Vec::new(),
            stop_reason: None,
            usage_label: None,
            created_label: "10:00".into(),
        })
        .collect();
    let summary = superapp_core::AgentChatSummary {
        id: "chat-scroll-1".into(),
        title: "Long Chat".into(),
        model: "claude-sonnet-4-6".into(),
        status: superapp_core::AgentRunStatus::Done,
        last_preview: "Agent turn 17".into(),
        updated_ms: 1_764_888_000_000,
        updated_label: "10:00".into(),
        turn_count: long_turns.len(),
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_id: None,
        panel_origin_slug: None,
    };
    let hydration = superapp_core::AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![superapp_core::AgentChatDetail {
            summary,
            active_run_id: None,
            active_status: superapp_core::AgentRunStatus::Done,
            active_stop_reason: None,
            active_error: None,
            turns: long_turns,
            stream_tail: None,
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        ..Default::default()
    };
    initial.apply_agent_hydration(hydration.clone());

    let (shell1, mut vcx1) = mount_with_deps(
        cx,
        ShellDeps::for_test(initial, MailRuntimeMode::Disabled)
            .with_workspace_state_db(db_path.clone()),
    );
    let (_, chat_max) = shell1.read_with(&vcx1, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(chat_max > 600.0, "expected overflowing agent chat, got max={chat_max}");

    // Scroll UP to 260px from top (well away from bottom) and save on exit!
    shell1.update(&mut vcx1, |s, cx| {
        s.set_panel_scroll_y_for_test(chat_pid, 260.0);
        s.notify_state_changed_now(cx);
    });
    let _ = vcx1.refresh();
    vcx1.run_until_parked();
    shell1.update(&mut vcx1, |s, _| s.save_workspace_state_for_test());
    drop(vcx1);
    drop(shell1);

    // Cold restart: verify snapshot recorded `at_bottom == Some(false)` and `body_y ~ 260.0`!
    let snap = superapp_storage::load_workspace_snapshot(&db_path)
        .unwrap()
        .expect("saved workspace");
    let (mut restored, rhost) = ShellState::from_workspace_snapshot(snap, true, false);
    let r_chat = restored.focused_panel_id().unwrap();
    assert_eq!(
        rhost.panel_scrolls.get(&r_chat).and_then(|s| s.at_bottom),
        Some(false),
        "scrolled-up chat must persist at_bottom = Some(false)"
    );
    restored.apply_agent_hydration(hydration);

    let (shell2, mut vcx2) = mount_with_deps(
        cx,
        ShellDeps::for_test(restored, MailRuntimeMode::Disabled)
            .with_restored_host(rhost)
            .with_workspace_state_db(db_path),
    );
    let _ = vcx2.refresh();
    vcx2.run_until_parked();

    let (restored_y, restored_max) = shell2.read_with(&vcx2, |s, _| s.panel_scroll_offset(r_chat));
    assert!(restored_max > 600.0);
    assert!(
        (restored_y + 260.0).abs() <= 2.0,
        "restored scrolled-up Agent chat must land at -260px instead of snapping to bottom (-{restored_max}), got {restored_y}"
    );
}

#[gpui::test]
fn desktop_scrolled_up_agent_chat_survives_multiple_loading_frames_before_post_mount_hydration(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");

    // 1. Seed a snapshot where an `agent.session` panel was saved scrolled up (`body_y = 260`, `at_bottom = Some(false)`).
    let mut initial = ShellState::fresh_start(true, false);
    initial.launch_into_new_locus(PanelKey::new("agent.session", "chat:chat-post-mount-1"));
    let chat_pid = initial.focused_panel_id().unwrap();
    let mut host = superapp_core::HostWorkspaceCapture::default();
    host.panel_scrolls.insert(
        chat_pid,
        superapp_core::SavedPanelScroll {
            body_y: 260.0,
            body_x: 0.0,
            at_bottom: Some(false),
            lists: Vec::new(),
        },
    );
    let snap = initial.export_workspace_snapshot(&host);
    superapp_storage::save_workspace_snapshot(&db_path, &snap).unwrap();

    // 2. Cold restart: mount BEFORE Agent hydration arrives (`agents_live_mode == false`), expecting live agents!
    let loaded = superapp_storage::load_workspace_snapshot(&db_path)
        .unwrap()
        .expect("saved workspace");
    let (restored, rhost) = ShellState::from_workspace_snapshot(loaded, true, false);
    let r_chat = restored.focused_panel_id().unwrap();

    let (shell, mut vcx) = mount_with_deps(
        cx,
        ShellDeps::for_test(restored, MailRuntimeMode::Disabled)
            .with_restored_host(rhost)
            .with_workspace_state_db(db_path)
            .with_test_expected_live_engines(superapp_core::LiveEnginesExpected {
                agents: true,
                ..Default::default()
            }),
    );

    // Pump MULTIPLE empty loading frames where `max_offset.height <= 0.5`!
    // Regression check (P1-2 / Claude #3): `sync_agent_autoscroll` must NOT flip `at_bottom = true`!
    for _ in 0..4 {
        let _ = vcx.refresh();
        vcx.run_until_parked();
        shell.update(&mut vcx, |s, cx| s.notify_state_changed_now(cx));
    }
    assert!(
        shell.read_with(&vcx, |s, _| s.has_pending_scroll_restore_for_test(r_chat)),
        "pending scroll restore must stay unconsumed across empty loading frames"
    );

    // 3. NOW deliver live Agent hydration AFTER mount!
    let make_hydration = |turn_count: usize| {
        let turns: Vec<superapp_core::AgentTurnRecord> = (0..turn_count)
            .map(|i| superapp_core::AgentTurnRecord {
                id: format!("pm-turn-{i}"),
                run_id: None,
                seq: i as i64,
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                text: long_body(&format!("Post-mount turn {i}"), 4),
                thinking: None,
                server_searches: Vec::new(),
                contexts: Vec::new(),
                calls: Vec::new(),
                stop_reason: None,
                usage_label: None,
                created_label: "10:00".into(),
            })
            .collect();
        let summary = superapp_core::AgentChatSummary {
            id: "chat-post-mount-1".into(),
            title: "Delayed Hydration Chat".into(),
            model: "claude-sonnet-4-6".into(),
            status: superapp_core::AgentRunStatus::Done,
            last_preview: "Latest turn".into(),
            updated_ms: 1_764_888_000_000,
            updated_label: "10:00".into(),
            turn_count: turns.len(),
            awaiting_approval: false,
            last_error: None,
            sync_excluded: false,
            active_origin_label: None,
            panel_origin_id: None,
            panel_origin_slug: None,
        };
        superapp_core::AgentHydration {
            chats: vec![summary.clone()],
            chat_details: vec![superapp_core::AgentChatDetail {
                summary,
                active_run_id: None,
                active_status: superapp_core::AgentRunStatus::Done,
                active_stop_reason: None,
                active_error: None,
                turns,
                stream_tail: None,
                active_run_is_remote: false,
                active_origin_device_name: None,
                sync_excluded: false,
                remote_cancel_requested: false,
            }],
            ..Default::default()
        }
    };

    shell.update(&mut vcx, |s, cx| {
        s.state_mut().apply_agent_hydration(make_hydration(18));
        s.notify_state_changed_now(cx);
    });
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let (restored_y, restored_max) = shell.read_with(&vcx, |s, _| s.panel_scroll_offset(r_chat));
    assert!(restored_max > 600.0, "expected hydrated overflow, got {restored_max}");
    assert!(
        (restored_y + 260.0).abs() <= 2.0,
        "post-mount hydrated scrolled-up chat must restore to -260px (not snap to -{restored_max}), got {restored_y}"
    );
    assert!(
        !shell.read_with(&vcx, |s, _| s.has_pending_scroll_restore_for_test(r_chat)),
        "pending scroll restore should be consumed after applying"
    );

    // 4. Subsequent new turn arrives -> chat must REMAIN scrolled up at -260px (at_bottom stays false)!
    shell.update(&mut vcx, |s, cx| {
        s.state_mut().apply_agent_hydration(make_hydration(19));
        s.notify_state_changed_now(cx);
    });
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let (after_new_turn_y, after_new_turn_max) =
        shell.read_with(&vcx, |s, _| s.panel_scroll_offset(r_chat));
    assert!(after_new_turn_max > restored_max);
    assert!(
        (after_new_turn_y + 260.0).abs() <= 2.0,
        "new turn must NOT snap restored scrolled-up chat to bottom (-{after_new_turn_max}), got {after_new_turn_y}"
    );

    // 5. Quit path (`app.shutdown()` -> `on_app_quit`, same path as macOS `applicationWillTerminate`)
    //    MUST durably flush scroll-only changes before returning!
    shell.update(&mut vcx, |s, _| {
        s.set_panel_scroll_y_for_test(r_chat, 415.0);
    });
    let quit_db = shell.read_with(&vcx, |s, _| s.workspace_state_db_path().cloned().unwrap());
    drop(vcx);
    cx.update(|app| app.shutdown());

    let saved_on_quit = superapp_storage::load_workspace_snapshot(&quit_db)
        .unwrap()
        .expect("on_app_quit must durably persist workspace_state before returning");
    let (_, quit_host) = ShellState::from_workspace_snapshot(saved_on_quit, true, false);
    let saved_y = quit_host
        .panel_scrolls
        .values()
        .map(|s| s.body_y)
        .find(|&y| y > 0.0)
        .unwrap_or(0.0);
    assert!(
        (saved_y - 415.0).abs() <= 2.0,
        "on_app_quit must flush scroll-only update (415px) durably before returning, got {saved_y}"
    );
}
