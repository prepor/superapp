use std::collections::HashSet;

use gpui::{
    Entity, Keystroke, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase,
    VisualTestContext, point, px, size,
};
use superapp_core::apps::{
    AgentSessionData, ContactData, FileEntryData, MilestoneData, NoteMeta, SqlTableData, TaskEntry,
};
use superapp_core::history::NavEventKind;
use superapp_core::mail_model::{DraftLifecycle, MailSyncPhase, QuotedRichContent};
use superapp_core::{
    Effect, FeedEntry, HierarchyId, LocusId, MailAccount, MailDraftRecord, MailFolder,
    MailHydration, MailMessageRecord, MailProviderKind, MailThreadRecord, OverlayMode,
    PanelId, PanelKey, PanelState, ShellState,
};
use superapp_desktop::{DesktopTestProbe, MailRuntimeMode, ShellDeps, SuperappShell};

/// Compile-time exhaustive classifier over every `OverlayMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayScrollClass {
    None,
    ScrollableSheet,
    ScrollableList,
}

fn classify_overlay(mode: OverlayMode) -> OverlayScrollClass {
    match mode {
        OverlayMode::None => OverlayScrollClass::None,
        OverlayMode::Help | OverlayMode::ContextInspector => OverlayScrollClass::ScrollableSheet,
        OverlayMode::Launcher | OverlayMode::History => OverlayScrollClass::ScrollableList,
    }
}

/// Compile-time exhaustive classifier over every `PanelState` variant.
/// Returns `(scroll_class, variant_slot)` so adding ANY new `PanelState` variant causes a
/// compile error here AND automatically requires extending `PANEL_STATE_VARIANT_SLOTS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelScrollClass {
    ListView,
    ScrollableDocument,
}

const PANEL_STATE_VARIANT_SLOTS: [usize; 22] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
];

fn classify_panel_state(state: &PanelState) -> (PanelScrollClass, usize) {
    match state {
        PanelState::MailInbox { .. } => (PanelScrollClass::ListView, 0),
        PanelState::MailAccounts { .. } => (PanelScrollClass::ListView, 1),
        PanelState::FilesDir { .. } => (PanelScrollClass::ListView, 2),
        PanelState::ContactsList { .. } => (PanelScrollClass::ListView, 3),
        PanelState::NotesIndex { .. } => (PanelScrollClass::ListView, 4),
        PanelState::NoteBacklinks { .. } => (PanelScrollClass::ListView, 5),
        PanelState::RoadmapIndex { .. } => (PanelScrollClass::ListView, 6),
        PanelState::MilestoneDetail { .. } => (PanelScrollClass::ListView, 7),
        PanelState::SqlTables { .. } => (PanelScrollClass::ListView, 8),
        PanelState::SqlQueryView { .. } => (PanelScrollClass::ListView, 9),
        PanelState::AgentSessions { .. } => (PanelScrollClass::ListView, 10),
        PanelState::EffectsLog { .. } => (PanelScrollClass::ListView, 11),
        PanelState::NavHistoryLog { .. } => (PanelScrollClass::ListView, 12),
        PanelState::MailThread { .. } => (PanelScrollClass::ScrollableDocument, 13),
        PanelState::MailDraft { .. } => (PanelScrollClass::ScrollableDocument, 14),
        PanelState::MailAccountSetup { .. } => (PanelScrollClass::ScrollableDocument, 15),
        PanelState::FileCard { .. } => (PanelScrollClass::ScrollableDocument, 16),
        PanelState::ContactCard { .. } => (PanelScrollClass::ScrollableDocument, 17),
        PanelState::NoteEditor { .. } => (PanelScrollClass::ScrollableDocument, 18),
        PanelState::SqlRowInspector { .. } => (PanelScrollClass::ScrollableDocument, 19),
        PanelState::AgentConversation { .. } => (PanelScrollClass::ScrollableDocument, 20),
        PanelState::EffectDetail { .. } => (PanelScrollClass::ScrollableDocument, 21),
    }
}

fn long_text(prefix: &str, lines: usize) -> String {
    (0..lines)
        .map(|i| {
            format!(
                "{prefix} line {i:02} — overflow fixture paragraph ensuring real vertical scroll range inside native GPUI."
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Builds a rich overflowing `ShellState` where EVERY ONE of the 13 `ListView` kinds and ALL 9
/// `ScrollableDocument` kinds has substantial overflowing content (`max_offset > 50px`).
fn build_overflowing_workspace_state(inbox_count: usize) -> ShellState {
    let mut state = ShellState::demo();
    let mut hydration = MailHydration::default();

    // 40 mail accounts for `mail.accounts`
    for i in 0..40 {
        hydration.accounts.push(MailAccount {
            id: format!("fm:acc{i:02}@example.com"),
            provider: MailProviderKind::Fastmail,
            email: format!("acc{i:02}@example.com"),
            display_name: format!("Account {i:02}"),
            last_synced_label: "Just now".into(),
            syncing: false,
            last_error: None,
            aliases: vec![],
            sync_phase: MailSyncPhase::Idle,
            synced_messages: 100,
            synced_threads: 50,
            remote_total: Some(100),
            backfill_done: true,
            pending_ops: 0,
        });
    }

    // `inbox_count` threads for `mail.inbox` + long body for `mail.thread`
    for i in 0..inbox_count {
        hydration.threads.push(MailThreadRecord {
            id: format!("fm:test:t:{i:04}"),
            account_id: "fm:acc00@example.com".into(),
            account_label: "Account 00".into(),
            remote_thread_id: format!("rt-{i:04}"),
            folder: MailFolder::Inbox,
            subject: format!(
                "{}Thread #{i:04}: Engineering Scroll Matrix",
                if i < 2 { "NEEDLE " } else { "" }
            ),
            snippet: format!("Snippet text for row {i:04}"),
            from_name: format!("Sender {i}"),
            from_email: format!("sender{i}@example.com"),
            last_message_at: 1_730_000_000_000 - (i as i64) * 60_000,
            time_label: "10:00".into(),
            unread: i % 3 == 0,
            starred: i < 2,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: true,
            messages: vec![MailMessageRecord {
                id: format!("fm:test:m:{i:04}"),
                thread_id: format!("fm:test:t:{i:04}"),
                account_id: "fm:acc00@example.com".into(),
                remote_message_id: format!("rm-{i:04}"),
                rfc_message_id: None,
                in_reply_to: None,
                references: None,
                from_name: format!("Sender {i}"),
                from_email: format!("sender{i}@example.com"),
                reply_to: None,
                to: vec!["me@example.com".into()],
                cc: vec![],
                date_ms: 1_730_000_000_000 - (i as i64) * 60_000,
                date_label: "10:00".into(),
                unread: i % 3 == 0,
                starred: i < 2,
                is_draft: false,
                body_plain: long_text(&format!("Mail thread #{i:04}"), 80),
                has_html: false,
                reader_doc: None,
                original_doc: None,
                attachments: vec![],
                inline_parts: vec![],
                list_unsubscribe: None,
                list_unsubscribe_post: None,
            }],
        });
    }
    hydration.drafts.push(MailDraftRecord {
        id: "draft-scroll-00".into(),
        account_id: "fm:acc00@example.com".into(),
        alias_id: "alias-0".into(),
        from_address: "acc00@example.com".into(),
        from_name: "Account 00".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "recipient@example.com".into(),
        cc: "team@example.com".into(),
        subject: "Overflowing Draft Subject".into(),
        body_plain: long_text("Draft body paragraph", 60),
        include_quoted: false,
        quoted: QuotedRichContent::default(),
        attachments: vec![],
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    });
    state.apply_mail_hydration(hydration);

    // 40 files in `/superapp` + long `preview_content` for `files.file`
    state.store.files.clear();
    for i in 0..40 {
        state.store.files.push(FileEntryData {
            path: format!("/superapp/file_{i:02}.rs"),
            parent_dir: "/superapp".into(),
            name: format!("file_{i:02}.rs"),
            is_dir: false,
            ext: Some("rs".into()),
            size: "4.2 KB".into(),
            modified: "Just now".into(),
            modified_recently: true,
            summary: format!("Module {i:02} source file"),
            preview_content: long_text(&format!("Source file {i:02}"), 90),
            deleted: false,
        });
    }

    // 40 contacts + long `notes` for `contacts.card`
    state.store.contacts.clear();
    for i in 0..40 {
        state.store.contacts.push(ContactData {
            id: format!("ct-{i:02}"),
            name: format!("Contact Person {i:02}"),
            role: "Staff Engineer".into(),
            email: format!("person{i:02}@example.com"),
            location: "Zurich".into(),
            notes: long_text(&format!("Contact dossier {i:02}"), 90),
            primary_thread_id: None,
        });
    }

    // 40 notes + 40 backlinks on `note-00` + long body for `notes.doc`
    state.store.notes.clear();
    let backlinks: Vec<(String, String, String)> = (0..40)
        .map(|i| {
            (
                format!("Backlink Reference #{i:02}"),
                "notes.doc".into(),
                format!("note-{i:02}"),
            )
        })
        .collect();
    for i in 0..40 {
        state.store.notes.push(NoteMeta {
            id: format!("note-{i:02}"),
            title: format!("Architecture Note #{i:02}"),
            updated: "Today".into(),
            tags: vec!["core".into(), "scroll".into()],
            initial_body: long_text(&format!("Note document {i:02}"), 90),
            backlinks: if i == 0 {
                backlinks.clone()
            } else {
                Vec::new()
            },
        });
    }

    // 40 milestones + 40 tasks on `ms-00`
    state.store.milestones.clear();
    let tasks: Vec<TaskEntry> = (0..40)
        .map(|i| TaskEntry {
            id: format!("tk-{i:02}"),
            label: format!("Deliverable Task #{i:02}"),
            detail: format!("Detail for task #{i:02}"),
            checked: i % 2 == 0,
            area: "Core".into(),
        })
        .collect();
    for i in 0..40 {
        state.store.milestones.push(MilestoneData {
            id: format!("ms-{i:02}"),
            title: format!("Milestone Phase #{i:02}"),
            phase: format!("Phase {i:02}"),
            owner: "Team".into(),
            summary: format!("Summary for milestone {i:02}"),
            initial_tasks: if i == 0 { tasks.clone() } else { Vec::new() },
        });
    }

    // 40 SQL tables + 40 rows + 35 columns on `tbl_00` (so `sql.row` overflows cleanly!)
    state.store.sql_tables.clear();
    let cols: Vec<String> = (0..35).map(|c| format!("col_{c:02}")).collect();
    let rows: Vec<Vec<String>> = (0..40)
        .map(|r| {
            (0..35)
                .map(|c| format!("row_{r:02}_val_{c:02}_payload_text"))
                .collect()
        })
        .collect();
    for i in 0..40 {
        state.store.sql_tables.push(SqlTableData {
            name: format!("tbl_{i:02}"),
            row_count: 40,
            size_label: "128 KB".into(),
            description: format!("SQL table {i:02}"),
            schema_sql: format!("CREATE TABLE tbl_{i:02} (id INTEGER PRIMARY KEY);"),
            columns: cols.clone(),
            rows: rows.clone(),
        });
    }

    // 40 agent sessions + 40 long turns on `ag-00`
    state.store.agent_sessions.clear();
    let turns: Vec<FeedEntry> = (0..30)
        .map(|i| FeedEntry {
            id: format!("turn-{i:02}"),
            author: if i % 2 == 0 { "User" } else { "Agent" }.into(),
            role: Some("session".into()),
            timestamp: "10:00".into(),
            body: long_text(&format!("Turn #{i:02}"), 4),
            emphasized: i % 2 == 1,
            rich_body: None,
            collapsed: false,
            preview_snippet: String::new(),
            recipients_summary: None,
            attachments: vec![],
            is_draft: false,
            draft_status: None,
            draft_target: None,
        })
        .collect();
    for i in 0..40 {
        state.store.agent_sessions.push(AgentSessionData {
            id: format!("ag-{i:02}"),
            title: format!("Agent Session #{i:02}"),
            model: "superapp-pro".into(),
            status: "ready".into(),
            summary: format!("Session summary {i:02}"),
            attached_context: "mail.inbox".into(),
            turns: if i == 0 { turns.clone() } else { Vec::new() },
        });
    }

    // 40 effects in `effects` (with huge text payload on effect #1 for `system.effect` detail!)
    state.effects.push(Effect::CopyToClipboard {
        label: "Long Effect Payload".into(),
        text: long_text("Effect payload detail", 80),
    });
    for i in 1..40 {
        state.effects.push(Effect::CopyToClipboard {
            label: format!("Effect #{i:02}"),
            text: format!("payload-{i:02}"),
        });
    }

    // Seed 35 distinct nav history entries so BOTH `system.history` AND `OverlayMode::History` overflow!
    for i in 0..35 {
        state.history.record(
            NavEventKind::OpenedPanel,
            LocusId(1),
            0,
            HierarchyId(1),
            PanelId(100 + i as u64),
            PanelKey::new("notes.doc", format!("note-{i:02}")),
            format!("History Entry #{i:02}"),
        );
    }

    state
}

fn mount_shell(
    cx: &mut TestAppContext,
    initial_state: ShellState,
) -> (Entity<SuperappShell>, &mut VisualTestContext, DesktopTestProbe) {
    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let (view, vcx) = cx.add_window_view(|window, cx| {
        SuperappShell::new_with_deps(
            window,
            cx,
            ShellDeps::for_test(initial_state, MailRuntimeMode::Disabled),
        )
    });
    vcx.activate_window();
    vcx.simulate_frame();
    (view, vcx, probe)
}

/// Dispatches a rapid burst of keystrokes inside ONE `cx.update` closure before any explicit test
/// `simulate_frame()`, matching production GPUI dirty-redraw behavior on immediate open-then-key!
fn dispatch_keys_burst(cx: &mut VisualTestContext, keys: &[&str]) {
    cx.update(|window, cx| {
        for &k in keys {
            let ks = Keystroke::parse(k).unwrap_or_else(|e| panic!("invalid keystroke '{k}': {e}"));
            window.dispatch_keystroke(ks, cx);
        }
    });
}

/// Strict FULL-CONTAINMENT check inside the effective clipped viewport (`bounds.intersect(&clip_bounds)`).
/// A row that is merely 1px peeking or clipped off-camera FAILS!
fn assert_cursor_row_fully_contained_in_viewport(
    probe: &DesktopTestProbe,
    panel_id: PanelId,
    expected_cursor_idx: usize,
    label: &str,
) {
    let snap = probe.snapshot();
    let vp = snap
        .list_viewports
        .get(&panel_id)
        .unwrap_or_else(|| panic!("[{label}] missing probed list_viewport for {panel_id:?}"));
    let vp_w: f32 = vp.size.width.into();
    let vp_h: f32 = vp.size.height.into();
    assert!(
        vp_w >= 120.0 && vp_h >= 120.0,
        "[{label}] effective clipped list viewport collapsed: {vp_w}x{vp_h}"
    );
    let rows = snap
        .list_rows
        .get(&panel_id)
        .unwrap_or_else(|| panic!("[{label}] missing probed list_rows for {panel_id:?}"));
    let cursor_row = rows
        .iter()
        .find(|r| r.index == expected_cursor_idx && r.is_cursor)
        .unwrap_or_else(|| {
            panic!(
                "[{label}] cursor row index={expected_cursor_idx} not rendered in visible range! rendered={:?}",
                rows.iter().map(|r| (r.index, r.is_cursor)).collect::<Vec<_>>()
            )
        });
    let row_top: f32 = cursor_row.bounds.origin.y.into();
    let row_h: f32 = cursor_row.bounds.size.height.into();
    let row_bottom = row_top + row_h;
    let vp_top: f32 = vp.origin.y.into();
    let vp_bottom: f32 = (vp.origin.y + vp.size.height).into();
    assert!(
        row_h >= 18.0,
        "[{label}] cursor row {expected_cursor_idx} collapsed to height={row_h}"
    );
    // Strict full vertical containment (1.5px float tolerance for subpixel rounding)
    assert!(
        row_top >= vp_top - 1.5 && row_bottom <= vp_bottom + 1.5,
        "[{label}] cursor row {expected_cursor_idx} ({row_top:.1}..{row_bottom:.1}) NOT fully contained in effective clipped viewport ({vp_top:.1}..{vp_bottom:.1})!"
    );
    let visible_clip = cursor_row.bounds.intersect(&cursor_row.clip_bounds);
    let vis_h: f32 = visible_clip.size.height.into();
    assert!(
        vis_h >= row_h - 2.0,
        "[{label}] cursor row {expected_cursor_idx} clipped by ancestor mask: visible_h={vis_h:.1} < row_h={row_h:.1}"
    );
}

#[gpui::test]
fn scroll_listview_keyboard_arrow_page_home_end_and_real_row_bounds(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(1000));
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());

    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "initial row 0");

    for _ in 0..25 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        25
    );
    let (off_y, max_h) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(max_h > 1000.0, "expected max_h > 1000, got {max_h}");
    assert!(off_y < -100.0, "expected off_y < -100, got {off_y}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 25, "after 25x down");

    cx.simulate_keystrokes("pagedown");
    cx.simulate_frame();
    let cursor_pgdn = shell.read_with(cx, |s, _| {
        s.state().panels[&inbox_pid].list_state().unwrap().cursor_index
    });
    assert!(cursor_pgdn > 25);
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, cursor_pgdn, "after pagedown");

    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        999
    );
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 999, "after end");

    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    let (off_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(off_home.abs() < 1.0, "Home must reset offset to 0, got {off_home}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "after home");

    cx.simulate_keystrokes("j j j k");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        2
    );
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 2, "after j/k");
}

#[gpui::test]
fn scroll_listview_filter_1000_to_2_to_0_to_1000_and_hidden_marks_cap(cx: &mut TestAppContext) {
    let mut state = build_overflowing_workspace_state(1000);
    let inbox_pid = state.focused_panel_id().unwrap();
    for i in 10..110 {
        state.toggle_listview_mark_key(inbox_pid, &format!("fm:test:t:{i:04}"));
    }
    let (shell, cx, probe) = mount_shell(cx, state);

    shell.update(cx, |s, cx| {
        s.state_mut().set_list_filter_text(inbox_pid, "NEEDLE".into());
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    let vp = probe
        .snapshot()
        .list_viewports
        .get(&inbox_pid)
        .copied()
        .expect("viewport must still exist with 100 hidden marks");
    let vp_h: f32 = vp.size.height.into();
    assert!(vp_h >= 200.0, "100 hidden marks crushed list viewport: {vp_h}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "filtered to 2 rows");

    shell.update(cx, |s, cx| {
        s.state_mut()
            .set_list_filter_text(inbox_pid, "ZZZ_NO_MATCHES_999".into());
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("down up pagedown pageup home end");
    cx.simulate_frame();

    shell.update(cx, |s, cx| {
        s.state_mut().list_filter_clear(inbox_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("down down down");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 3, "restored 1000 rows");

    cx.simulate_keystrokes("/");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_focused_filter_active()));
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert!(!shell.read_with(cx, |s, _| s.state().is_focused_filter_active()));
    cx.simulate_keystrokes("j");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 4, "after blur + j");
}

#[gpui::test]
fn scroll_true_open_then_key_without_intermediate_draw_and_resize(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(200));
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());

    // 1. Rapid single-update open-then-key burst before explicit test frame:
    //    Launcher opens AND immediately moves selection down 12 items!
    dispatch_keys_burst(
        cx,
        &["cmd-k", "pagedown", "pagedown", "down"],
    );
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Launcher);
    assert!(
        shell.read_with(cx, |s, _| s.state().launcher_selected) >= 10,
        "burst keys in single update must move launcher selection"
    );
    let (l_off, l_max) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
    assert!(l_max > 50.0 && l_off < -20.0, "launcher must scroll on burst open+keys: off={l_off}, max={l_max}");
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();

    // 2. Rapid single-update open-Help + scroll (verifying first-key `max_offset == 0` guard!):
    dispatch_keys_burst(cx, &["?", "down", "pagedown"]);
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Help);
    let (h_off, h_max) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    assert!(
        h_max > 100.0 && h_off < -100.0,
        "Help opened and immediately scrolled BEFORE first layout must NOT swallow keypress (off={h_off}, max={h_max})!"
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();

    // 3. Resize smaller (900x540) and verify strict full-containment visibility!
    cx.simulate_resize(size(px(900.0), px(540.0)));
    cx.simulate_frame();
    for _ in 0..20 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 20, "after resize 900x540");
}

#[gpui::test]
fn scroll_overlays_overview_and_sidebar_assert_live_offsets_and_unchanged_background(
    cx: &mut TestAppContext,
) {
    let mut state = build_overflowing_workspace_state(60);
    // Add 22 more loci so Overview (25 loci total = 7 rows of 4 cols) overflows vertically at 1280x560
    // AND Launcher has >30 items!
    for i in 0..22 {
        state.launch_into_new_locus(PanelKey::new("notes.index", format!("all-{i}")));
    }
    state.switch_locus_index(0);
    let (shell, cx, probe) = mount_shell(cx, state);
    // Use compact 1280x560 window so ContextInspector, Help, History, Launcher & Overview all overflow!
    cx.simulate_resize(size(px(1280.0), px(560.0)));
    cx.simulate_frame();

    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let bg_cursor_before = shell.read_with(cx, |s, _| {
        s.state().panels[&inbox_pid].list_state().unwrap().cursor_index
    });
    let (bg_off_before, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));

    // 1. Exhaustively test EVERY OverlayMode with real live-handle offset assertions!
    for mode in [
        OverlayMode::None,
        OverlayMode::Help,
        OverlayMode::ContextInspector,
        OverlayMode::History,
        OverlayMode::Launcher,
    ] {
        let class = classify_overlay(mode);
        shell.update(cx, |s, cx| {
            s.state_mut().overlay = mode;
            s.notify_state_changed_now(cx);
        });
        cx.simulate_frame();

        match (mode, class) {
            (OverlayMode::None, OverlayScrollClass::None) => {}
            (OverlayMode::Help, OverlayScrollClass::ScrollableSheet) => {
                let (y0, max_h) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(max_h > 100.0, "Help sheet must overflow; max_h={max_h}");
                assert!(y0.abs() < 1.0);
                // Verify each individual scroll shortcut independently from a known position!
                for key in ["down", "pagedown", "space", "ctrl-d"] {
                    cx.simulate_keystrokes("home");
                    cx.simulate_frame();
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    assert!(
                        y_after < -10.0,
                        "Help shortcut '{key}' must independently scroll downward from 0; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "Help End must clamp to -max ({max_end}), got {y_end}"
                );
                for key in ["up", "pageup", "shift-space", "ctrl-u"] {
                    cx.simulate_keystrokes("end");
                    cx.simulate_frame();
                    let (start_y, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    assert!(
                        y_after > start_y + 10.0,
                        "Help shortcut '{key}' must independently scroll upward from {start_y}; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(y_home.abs() < 1.0, "Help Home must return to 0, got {y_home}");
            }
            (OverlayMode::ContextInspector, OverlayScrollClass::ScrollableSheet) => {
                // Shrink briefly to 360px height so ContextInspector sheet is guaranteed to overflow!
                cx.simulate_resize(size(px(1280.0), px(360.0)));
                cx.simulate_frame();
                let (y0, max_h) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(
                    max_h > 40.0,
                    "ContextInspector sheet must overflow at 360px height; max_h={max_h}"
                );
                assert!(y0.abs() < 1.0);
                cx.simulate_keystrokes("down pagedown");
                cx.simulate_frame();
                let (y1, _) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(y1 < -30.0, "ContextInspector must scroll down; y1={y1}");
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "ContextInspector End must clamp to -max ({max_end}), got {y_end}"
                );
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(y_home.abs() < 1.0);
                cx.simulate_resize(size(px(1280.0), px(560.0)));
                cx.simulate_frame();
            }
            (OverlayMode::History, OverlayScrollClass::ScrollableList) => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(max_h > 100.0, "History overlay with 35 entries must overflow; max_h={max_h}");
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let sel_end = shell.read_with(cx, |s, _| s.history_selected());
                let (y_end, _) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(sel_end >= 30, "History End must select last entry; got {sel_end}");
                assert!(y_end < -80.0, "History End must scroll list handle; got {y_end}");
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                assert_eq!(shell.read_with(cx, |s, _| s.history_selected()), 0);
                let (y_home, _) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(y_home.abs() < 1.0, "History Home must reset scroll to 0; got {y_home}");
            }
            (OverlayMode::Launcher, OverlayScrollClass::ScrollableList) => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(max_h > 100.0, "Launcher with >25 items must overflow; max_h={max_h}");
                cx.simulate_keystrokes("cmd-down");
                cx.simulate_frame();
                let sel_end = shell.read_with(cx, |s, _| s.state().launcher_selected);
                let (y_end, _) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(sel_end >= 20, "Launcher Cmd+Down must jump to last item; got {sel_end}");
                assert!(y_end < -80.0, "Launcher Cmd+Down must scroll list handle; got {y_end}");
                cx.simulate_keystrokes("cmd-up");
                cx.simulate_frame();
                assert_eq!(shell.read_with(cx, |s, _| s.state().launcher_selected), 0);
                let (y_home, _) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(y_home.abs() < 1.0, "Launcher Cmd+Up must reset scroll to 0; got {y_home}");
            }
            _ => unreachable!(),
        }

        // Background panel cursor & scroll offset MUST remain untouched while overlay handles keys!
        assert_eq!(
            shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
                .list_state()
                .unwrap()
                .cursor_index),
            bg_cursor_before,
            "overlay {mode:?} leaked keys to background ListView cursor!"
        );
        let (bg_off_after, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
        assert!(
            (bg_off_after - bg_off_before).abs() < 1.0,
            "overlay {mode:?} leaked scroll to background ListView!"
        );
    }

    shell.update(cx, |s, cx| {
        s.state_mut().overlay = OverlayMode::None;
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    // 2. Overview vertical scrolling with 25 loci!
    cx.simulate_keystrokes("cmd-o");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().overview_open));
    assert_eq!(shell.read_with(cx, |s, _| s.overview_scroll_y()), 0.0);
    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    let ov_end_y = shell.read_with(cx, |s, _| s.overview_scroll_y());
    let ov_end_locus = shell.read_with(cx, |s, _| s.state().active_locus);
    assert!(ov_end_locus >= 24, "Overview End must jump to last locus; got {ov_end_locus}");
    assert!(
        ov_end_y > 50.0,
        "Overview End with 25 loci must advance overview_scroll_y! got {ov_end_y}"
    );
    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().active_locus), 0);
    assert_eq!(shell.read_with(cx, |s, _| s.overview_scroll_y()), 0.0);
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert!(!shell.read_with(cx, |s, _| s.state().overview_open));

    // 3. Sidebar ListView scrolling (40 contacts inside right sidebar, main stage untouched!)
    shell.update(cx, |s, cx| {
        s.state_mut().switch_locus_index(0);
        s.state_mut().set_sidebar_open(true);
        s.state_mut()
            .launch_into_sidebar(PanelKey::new("contacts.list", "all"), true);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let sb_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(sb_pid, inbox_pid);
    for _ in 0..25 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&sb_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        25
    );
    let (sb_off, sb_max) = shell.read_with(cx, |s, _| s.list_scroll_offset(sb_pid));
    assert!(sb_max > 200.0 && sb_off < -100.0, "sidebar ListView must scroll: off={sb_off}, max={sb_max}");
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 25, "sidebar 25x down");
    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 39, "sidebar end");
    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    let (sb_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(sb_pid));
    assert!(sb_home.abs() < 1.0);
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 0, "sidebar home");
    // Main panel untouched!
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        bg_cursor_before
    );
}

#[gpui::test]
fn scroll_runtime_coverage_for_all_22_panel_state_variants(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(45));

    // Seeded panel keys covering EVERY SINGLE ONE of the 22 PanelState variants!
    let all_panels: Vec<(PanelKey, PanelScrollClass, f32)> = vec![
        // 13 ListView variants
        (PanelKey::new("mail.inbox", "inbox"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("mail.accounts", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("files.dir", "/superapp"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("contacts.list", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("notes.index", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("notes.backlinks", "note-00"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("tasks.roadmap", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("tasks.milestone", "ms-00"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("sql.tables", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("sql.query", "tbl_00"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("agent.sessions", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("system.effects", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("system.history", "all"), PanelScrollClass::ListView, 640.0),
        // 9 ScrollableDocument variants
        (PanelKey::new("mail.thread", "fm:test:t:0000"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("mail.draft", "draft:draft-scroll-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("mail.account_setup", "fastmail"), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("files.card", "/superapp/file_00.rs"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("contacts.card", "ct-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("notes.doc", "note-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("sql.row", "tbl_00:0"), PanelScrollClass::ScrollableDocument, 420.0),
        (PanelKey::new("agent.session", "ag-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("system.effect_detail", "1"), PanelScrollClass::ScrollableDocument, 640.0),
    ];

    let mut seen_slots = HashSet::new();

    for (key, expected_class, win_h) in all_panels {
        let label = format!("{}:{}", key.kind, key.arg);
        cx.simulate_resize(size(px(1280.0), px(win_h)));
        shell.update(cx, |s, cx| {
            s.state_mut().launch_into_new_locus(key.clone());
            s.notify_state_changed_now(cx);
        });
        cx.simulate_frame();

        let (pid, actual_class, slot) = shell.read_with(cx, |s, _| {
            let pid = s.state().focused_panel_id().unwrap();
            let st = &s.state().panels[&pid].state;
            let (cls, slot) = classify_panel_state(st);
            (pid, cls, slot)
        });
        assert_eq!(actual_class, expected_class, "[{label}] mismatched scroll class");
        seen_slots.insert(slot);

        match expected_class {
            PanelScrollClass::ListView => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(
                    max_h > 100.0,
                    "[{label}] ListView must overflow vertically; got max_h={max_h}"
                );
                for _ in 0..20 {
                    cx.simulate_keystrokes("down");
                }
                cx.simulate_frame();
                let (off_20, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(off_20 < -50.0, "[{label}] 20x down must scroll; got {off_20}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, 20, &label);
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let last_idx = shell.read_with(cx, |s, _| {
                    s.state().panels[&pid].list_state().unwrap().cursor_index
                });
                assert!(last_idx >= 30, "[{label}] End must move to last row; got {last_idx}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, last_idx, &format!("{label} end"));
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (off_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(off_home.abs() < 1.0, "[{label}] Home must reset offset to 0; got {off_home}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, 0, &format!("{label} home"));
            }
            PanelScrollClass::ScrollableDocument => {
                // Ensure text editor isn't focused so navigation keys scroll the panel cleanly
                cx.simulate_keystrokes("escape");
                cx.simulate_frame();
                let (y0, max_h) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(y0.abs() < 1.0, "[{label}] initial offset should be 0, got {y0}");
                assert!(
                    max_h > 40.0,
                    "[{label}] ScrollableDocument must overflow vertically at h={win_h}; got max_h={max_h}"
                );
                // Assert EVERY individual scroll shortcut independently from a known position so
                // removing ANY single key handler fails immediately!
                for key in ["down", "pagedown", "space", "ctrl-d"] {
                    cx.simulate_keystrokes("home");
                    cx.simulate_frame();
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    assert!(
                        y_after < -10.0,
                        "[{label}] shortcut '{key}' must independently scroll down from 0; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "[{label}] End must clamp to -max ({max_end}), got {y_end}"
                );
                for key in ["up", "pageup", "shift-space", "ctrl-u"] {
                    cx.simulate_keystrokes("end");
                    cx.simulate_frame();
                    let (start_y, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    assert!(
                        y_after > start_y + 10.0,
                        "[{label}] shortcut '{key}' must independently scroll up from {start_y}; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(
                    y_home.abs() < 1.0,
                    "[{label}] Home must reset scroll to 0, got {y_home}"
                );
            }
        }
    }

    let expected_slots: HashSet<usize> = PANEL_STATE_VARIANT_SLOTS.into_iter().collect();
    assert_eq!(
        seen_slots, expected_slots,
        "runtime scroll matrix MUST mount and verify EVERY PanelState variant slot!"
    );
}

#[gpui::test]
fn help_modal_blocks_wheel_scroll_leak_focuses_search_and_footer_wraps_when_narrow(
    cx: &mut TestAppContext,
) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(45));
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.simulate_frame();

    // 1. Wide desktop window with deduplicated Focused MailInbox + Preview MailThread fits cleanly on 1 line,
    //    while narrower widths wrap onto a 2nd line instead of clipping — with panels strictly above the footer!
    cx.simulate_resize(size(px(1440.0), px(720.0)));
    cx.simulate_frame();
    let single_line_h: f32 = probe
        .snapshot()
        .footer_bounds
        .expect("wide footer bounds should be probed")
        .size
        .height
        .into();
    assert!(
        single_line_h <= 46.0,
        "deduplicated Focused+Preview footer at 1440px should fit cleanly on 1 line (~42px), got {single_line_h}px"
    );

    cx.simulate_resize(size(px(760.0), px(720.0)));
    cx.simulate_frame();
    let wrapped_footer = probe
        .snapshot()
        .footer_bounds
        .expect("wrapped footer bounds should be probed");
    let wrapped_footer_h: f32 = wrapped_footer.size.height.into();
    assert!(
        (62.0..=115.0).contains(&wrapped_footer_h),
        "narrow Focused+Preview footer at 760px must wrap cleanly onto multiple lines (>= 62px), got {wrapped_footer_h}px"
    );
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let list_vp = probe
        .snapshot()
        .list_viewports
        .get(&inbox_pid)
        .copied()
        .expect("focused inbox viewport should be probed");
    let list_bottom: f32 = list_vp.bottom().into();
    let footer_top: f32 = wrapped_footer.top().into();
    assert!(
        list_bottom <= footer_top - 4.0,
        "focused panel viewport bottom ({list_bottom}) must stay strictly above wrapped footer top ({footer_top})!"
    );

    // Restore standard viewport for modal wheel-scroll & Help search checks.
    cx.simulate_resize(size(px(1280.0), px(560.0)));
    cx.simulate_frame();

    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let (bg_y0, bg_max) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(bg_max > 200.0, "background MailInbox must be scrollable");
    assert!(bg_y0.abs() < 1.0);

    // 2. Open Help via `?`: search field is immediately focused!
    cx.simulate_keystrokes("?");
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Help);
    assert_eq!(shell.read_with(cx, |s, _| s.help_query().to_string()), "");

    // 3. Real ScrollWheelEvent over the Help modal center (directly above the scrollable focused MailInbox!):
    //    Help modal MUST scroll AND the underlying MailInbox MUST NOT move by a single pixel!
    let (help_y0, help_max) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    assert!(help_max > 100.0, "Help modal must overflow vertically");
    assert!(help_y0.abs() < 1.0);

    cx.simulate_event(ScrollWheelEvent {
        position: point(px(420.0), px(280.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    cx.simulate_frame();

    let (help_y1, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    let (bg_y1, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(
        help_y1 < -40.0,
        "wheel scroll over Help modal must scroll Help body; got {help_y1}"
    );
    assert!(
        (bg_y1 - bg_y0).abs() < 0.5,
        "wheel scroll over Help modal MUST NOT leak to focused panel underneath! bg moved from {bg_y0} to {bg_y1}"
    );

    // 4. Typing immediately filters the focused-by-open Help search bar, and Escape clears query before closing!
    cx.simulate_keystrokes("t r a s h");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.help_query().to_string()),
        "trash",
        "typing right after opening Help must enter the focused-by-open search field"
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().overlay),
        OverlayMode::Help,
        "first Escape with non-empty Help search query must clear search and keep Help open"
    );
    assert_eq!(shell.read_with(cx, |s, _| s.help_query().to_string()), "");

    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().overlay),
        OverlayMode::None,
        "second Escape with empty Help search query must close Help"
    );
}

#[gpui::test]
fn panel_headers_align_and_compact_right_columns_never_crush(cx: &mut TestAppContext) {
    use superapp_core::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

    let mut state = build_overflowing_workspace_state(20);
    // Lock down GPUI multi-byte UTF-8 `.truncate()` (Cyrillic + long ASCII) so narrow/resize
    // measure passes never slice inside a multi-byte char boundary or clip prematurely.
    state.store.mail.threads[1].subject =
        "Да зачем нам целый ящик? Специальное предложение недели для постоянных покупателей".into();
    state.store.mail.threads[1].snippet =
        "Ну что ж, наша Чёрная пятница сыграла в ящик. В лучшем смысле этого слова — подробности внутри."
            .into();
    state.store.mail.threads[2].subject =
        "Dispatched: Warrior Cats - Die Prophezeiungen beginnen Graphic Novel 3 complete collector edition with bonus artbook and slipcase"
            .into();
    // Give the first thread an Amazon-style `[Logo | Your Orders | Your Account]` header,
    // `[Total | €24.00]` row, a 32x32 loading icon strip, and overflowing body height.
    let rich_doc = RichDoc {
        mode: DocMode::Original,
        fallback_note: None,
        blocks: vec![
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Image {
                        hash: "amz-logo".into(),
                        source_url: None,
                        local_path: None,
                        alt: "Amazon".into(),
                        width: Some(82),
                        height: Some(36),
                        link: None,
                        align: Align::Left,
                        is_avatar: false,
                        failed: false,
                    }],
                    vec![DocBlock::Paragraph {
                        align: Align::Right,
                        spans: vec![
                            InlineSpan::Text {
                                text: "Your Orders".into(),
                                bold: true,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: Some("https://amazon.de/orders".into()),
                            },
                            InlineSpan::Text {
                                text: "  |  ".into(),
                                bold: false,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: None,
                            },
                            InlineSpan::Text {
                                text: "Your Account".into(),
                                bold: true,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: Some("https://amazon.de/account".into()),
                            },
                        ],
                    }],
                ],
            },
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Paragraph {
                        align: Align::Left,
                        spans: vec![InlineSpan::Text {
                            text: "Total".into(),
                            bold: false,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }],
                    }],
                    vec![DocBlock::Paragraph {
                        align: Align::Right,
                        spans: vec![InlineSpan::Text {
                            text: "€24.00".into(),
                            bold: true,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }],
                    }],
                ],
            },
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Image {
                        hash: "ig-icon".into(),
                        source_url: None,
                        local_path: None,
                        alt: "Instagram".into(),
                        width: Some(32),
                        height: Some(32),
                        link: Some("https://instagram.com".into()),
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    }],
                    vec![DocBlock::Image {
                        hash: "yt-icon".into(),
                        source_url: None,
                        local_path: None,
                        alt: "YouTube".into(),
                        width: Some(32),
                        height: Some(32),
                        link: Some("https://youtube.com".into()),
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    }],
                ],
            },
            DocBlock::Paragraph {
                align: Align::Left,
                spans: vec![InlineSpan::Text {
                    text: long_text("Body", 35),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: false,
                    color: None,
                    link: None,
                }],
            },
        ],
    };
    state.store.mail.threads[0].messages[0].original_doc = Some(rich_doc);
    let (shell, cx, probe) = mount_shell(cx, state);
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let thread_pid = shell.read_with(cx, |s, _| s.state().preview_panel_id().unwrap());

    cx.simulate_frame();
    cx.simulate_frame();

    let snap = probe.snapshot();
    let inbox_hdr = snap.header_bounds.get(&inbox_pid).copied().expect("inbox header bounds");
    let thread_hdr = snap.header_bounds.get(&thread_pid).copied().expect("thread header bounds");

    let dy = (f32::from(inbox_hdr.origin.y) - f32::from(thread_hdr.origin.y)).abs();
    assert!(
        dy < 0.5,
        "ListView panel header (y={:?}) and scrollable thread panel header (y={:?}) MUST align vertically (delta={dy}px)",
        inbox_hdr.origin.y,
        thread_hdr.origin.y
    );

    // Every `CompactRight` column ("Your Orders | Your Account" and "€24.00") MUST stay horizontal (width >= 48px, height <= 52px),
    // and compact 32x32 loading icon columns MUST never inflate into vertical text towers (height <= 56px)!
    let thread_cols: Vec<_> = snap
        .rich_column_bounds
        .iter()
        .filter(|(pid, _, _)| *pid == thread_pid)
        .collect();
    assert_eq!(thread_cols.len(), 6, "expected 6 columns across navbar + price + 2 social icons");
    for (_, cid, b) in &thread_cols {
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        assert!(
            h <= 56.0 && w >= 28.0,
            "column {cid} crushed or inflated vertically! bounds={b:?}"
        );
    }
    let right_cols: Vec<_> = thread_cols
        .iter()
        .filter(|(_, cid, _)| cid.contains("-b0-col1") || cid.contains("-b1-col1"))
        .collect();
    assert_eq!(right_cols.len(), 2, "expected 2 right columns (navbar + price)");
    for (_, cid, b) in right_cols {
        assert!(
            f32::from(b.size.width) >= 48.0 && f32::from(b.size.height) <= 52.0,
            "CompactRight column {cid} crushed vertically! bounds={b:?}"
        );
    }

    // Scrolling the thread panel down via PageDown MUST keep its pinned header aligned with the Inbox header!
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(thread_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("pagedown");
    cx.simulate_frame();
    cx.simulate_frame();
    let (scroll_y, max_y) = shell.read_with(cx, |s, _| s.panel_scroll_offset(thread_pid));
    assert!(max_y > 100.0 && scroll_y < -40.0, "thread body must scroll under pinned header: y={scroll_y}, max={max_y}");
    let snap2 = probe.snapshot();
    let inbox_hdr2 = snap2.header_bounds.get(&inbox_pid).copied().unwrap();
    let thread_hdr2 = snap2.header_bounds.get(&thread_pid).copied().unwrap();
    assert!(
        (f32::from(inbox_hdr2.origin.y) - f32::from(thread_hdr2.origin.y)).abs() < 0.5,
        "scrolling thread must keep pinned header aligned with inbox header: inbox={:?}, thread={:?}",
        inbox_hdr2.origin.y,
        thread_hdr2.origin.y
    );
}

#[gpui::test]
fn draft_discard_shortcuts_work_when_idle_while_typing_on_thread_and_in_drafts_folder(
    cx: &mut TestAppContext,
) {
    use superapp_core::{DraftLifecycle, MailDraftRecord, MailFolder, QuotedRichContent};

    let mut state = build_overflowing_workspace_state(5);
    let tid0 = state.store.mail.threads[0].id.clone();
    state.store.mail.threads[0].has_draft = true;
    let mk_draft = |id: &str, subj: &str, body: &str, thread_id: Option<String>| MailDraftRecord {
        id: id.into(),
        account_id: "fm:test".into(),
        alias_id: "al-1".into(),
        from_address: "me@test.com".into(),
        from_name: "Me".into(),
        remote_draft_id: Some(format!("rem-{id}")),
        remote_thread_id: None,
        thread_id,
        in_reply_to: None,
        references: None,
        to: "alice@example.com".into(),
        cc: String::new(),
        subject: subj.into(),
        body_plain: body.into(),
        include_quoted: false,
        quoted: QuotedRichContent::default(),
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::SavedServer,
        send_after_ms: None,
        last_error: None,
    };
    state.store.mail.drafts = vec![
        mk_draft("d-idle", "Idle Discard", "hello world", None),
        mk_draft("d-typing", "Typing Discard", "first line\nsecond line", None),
        mk_draft("d-thread", "Thread Draft", "reply body", Some(tid0.clone())),
        mk_draft("d-folder-1", "Folder Draft 1", "body 1", None),
        mk_draft("d-folder-2", "Folder Draft 2", "body 2", None),
    ];

    let (shell, cx, _probe) = mount_shell(cx, state);
    cx.simulate_frame();

    // 1. Focused MailDraft while NOT editing text: `cmd-backspace` MUST discard & close (NOT enter editor)!
    shell.update(cx, |s, cx| {
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.draft", "draft:d-idle"));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let idle_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    cx.simulate_keystrokes("cmd-backspace");
    cx.simulate_frame();
    assert!(
        !shell.read_with(cx, |s, _| s.state().panels.contains_key(&idle_pid)),
        "cmd-backspace on unfocused-editor MailDraft must discard and close the draft, not focus editor!"
    );
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-idle")),
        "discarded draft d-idle must be removed optimistically from store"
    );

    // 2. Focused MailDraft while ACTIVELY editing text:
    //    - `cmd-backspace` deletes to line start (macOS Cocoa standard, draft stays open!)
    //    - `cmd-shift-backspace` discards & closes immediately even while typing!
    shell.update(cx, |s, cx| {
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.draft", "draft:d-typing"));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let typing_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    // Enter edit mode on body (Enter enters editor when focused on editable panel with no preview).
    cx.simulate_keystrokes("enter");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| s.state().panels.contains_key(&typing_pid)),
        "cmd-backspace while actively typing must delete line, not discard draft"
    );
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&typing_pid].editor_text().unwrap().to_string()),
        "first line\n",
        "cmd-backspace while typing must delete to start of current line"
    );
    cx.simulate_keystrokes("cmd-shift-backspace");
    cx.simulate_frame();
    assert!(
        !shell.read_with(cx, |s, _| s.state().panels.contains_key(&typing_pid)),
        "cmd-shift-backspace while actively typing must discard and close draft immediately"
    );
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-typing"))
    );

    // 3. Focused Inbox with previewed Thread that has an unsent draft: `cmd-shift-backspace` discards the draft!
    shell.update(cx, |s, cx| {
        s.state_mut().switch_locus_index(0);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().store.mail.threads[0].has_draft));
    cx.simulate_keystrokes("cmd-shift-backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.threads[0].has_draft
            && !s.state().store.mail.drafts.iter().any(|d| d.id == "d-thread")),
        "cmd-shift-backspace on Inbox with previewed thread draft must discard the thread draft"
    );

    // 4. Drafts folder: plain `backspace` discards previewed draft and advances preview to next draft!
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    shell.update(cx, |s, cx| {
        if let Some(p) = s.state_mut().panels.get_mut(&inbox_pid)
            && let superapp_core::PanelState::MailInbox { folder, list } = &mut p.state
        {
            *folder = MailFolder::Drafts;
            list.cursor_index = 0;
            list.cursor_key = Some("d-folder-1".into());
        }
        s.state_mut().open_child_from(
            inbox_pid,
            superapp_core::NavTarget::new("mail.draft", "draft:d-folder-1", "Folder Draft 1"),
            true,
        );
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-folder-1")),
        "plain backspace in Drafts folder must discard previewed draft d-folder-1"
    );
    let next_prev_arg = shell.read_with(cx, |s, _| {
        s.state()
            .preview_panel_id()
            .and_then(|pid| s.state().panels.get(&pid))
            .map(|p| p.key.arg.clone())
    });
    assert_eq!(
        next_prev_arg.as_deref(),
        Some("draft:d-folder-2"),
        "discarding in Drafts folder must advance preview to the next draft"
    );
}
