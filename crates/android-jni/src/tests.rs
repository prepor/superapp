//! Headless JNI bridge tests verifying wire compatibility, snapshot invariants,
//! filter lifecycle, relocation/closing, effect draining, and mutex poison recovery.

use std::sync::Mutex;

use superapp_core::ShellState;

use crate::{
    AppSnapshot, BrickDto, BridgeRuntime, CoreCommand, DocBlockDto, FormFieldDto, InlineSpanDto,
    LaunchDestination, OverlayTarget, RelocateDestination, apply_command, build_snapshot,
    lock_runtime_with, serialize_and_clear_pending,
};

fn assert_snapshot_invariants(snap: &AppSnapshot) {
    assert!(!snap.loci.is_empty(), "snapshot must have at least one Locus");
    assert!(snap.active_locus < snap.loci.len());
    assert_eq!(snap.locus_mru.len(), snap.loci.len());

    for locus in &snap.loci {
        for &pid in &locus.main_panel_ids {
            assert!(
                snap.panels.contains_key(&pid.to_string()),
                "main panel {} missing from snapshot.panels",
                pid
            );
        }
        if locus.sidebar_count > 0 {
            let sb = locus
                .sidebar_info
                .as_ref()
                .expect("force_open=true sidebar_info must be populated whenever sidebar_count > 0");
            assert!(
                snap.panels.contains_key(&sb.active_panel.to_string()),
                "sidebar active_panel {} missing from snapshot.panels",
                sb.active_panel
            );
            if locus.index == snap.active_locus {
                for tab in &sb.tabs {
                    assert!(
                        snap.panels.contains_key(&tab.active_panel_id.to_string()),
                        "active locus sidebar tab panel {} missing from snapshot.panels",
                        tab.active_panel_id
                    );
                }
            }
        }
    }

    if let Some(fid) = snap.focused_panel_id {
        assert!(snap.panels.contains_key(&fid.to_string()));
    }
    if let Some(pid) = snap.preview_panel_id {
        assert!(snap.panels.contains_key(&pid.to_string()));
    }
    if let Some(fs_id) = snap.fullscreen_panel_id {
        assert!(snap.panels.contains_key(&fs_id.to_string()));
        assert_eq!(snap.focused_panel_id, Some(fs_id));
        assert_eq!(snap.preview_panel_id, None);
    }
    if snap.overlay != "Launcher" {
        assert!(snap.launcher_items.is_empty());
    }
    if snap.overlay != "ContextInspector" {
        assert!(snap.focused_context.is_none());
    }
    if snap.overlay != "History" {
        assert!(snap.history.is_empty());
    }
}

fn find_listview(snap: &AppSnapshot, panel_id: u64) -> &crate::ListViewModelDto {
    snap.panels[&panel_id.to_string()]
        .bricks
        .iter()
        .find_map(|b| match b {
            BrickDto::ListView { model } => Some(model),
            _ => None,
        })
        .expect("expected ListView brick")
}

#[test]
fn jni_json_roundtrip_and_fold_commands_work() {
    let mut rt = BridgeRuntime::fresh(1);
    let initial = build_snapshot(&rt.state, rt.revision, None);
    assert_snapshot_invariants(&initial);
    assert_eq!(initial.loci.len(), 3);
    assert_eq!(initial.active_locus, 0);

    // Switch to recent Locus and ping-pong back
    let cmd: CoreCommand = serde_json::from_str(r#"{"type":"switchToRecentLocus"}"#).unwrap();
    apply_command(&mut rt.state, cmd);
    let after = build_snapshot(&rt.state, 2, None);
    assert_snapshot_invariants(&after);
    assert_eq!(after.active_locus, 1);

    let cmd2: CoreCommand = serde_json::from_str(r#"{"type":"switchToRecentLocus"}"#).unwrap();
    apply_command(&mut rt.state, cmd2);
    assert_eq!(rt.state.active_locus, 0);

    // Open Sidebar atomically with focus and switch sidebar hierarchy
    apply_command(
        &mut rt.state,
        CoreCommand::SetSidebarOpen {
            open: true,
            focus: true,
        },
    );
    apply_command(
        &mut rt.state,
        CoreCommand::SelectSidebarHierarchy { index: 1 },
    );
    let sb_snap = build_snapshot(&rt.state, 3, None);
    assert_snapshot_invariants(&sb_snap);
    assert!(sb_snap.loci[0].sidebar_open);
    assert!(sb_snap.loci[0].focus_in_sidebar);

    // Filter & mark in Inbox ListView
    let inbox_id = sb_snap.loci[0].main_panel_ids[0];
    apply_command(
        &mut rt.state,
        CoreCommand::SetListFilter {
            panel_id: inbox_id,
            text: "@unread".into(),
            list_id: None,
            generation: None,
        },
    );
    apply_command(
        &mut rt.state,
        CoreCommand::ToggleListMark {
            panel_id: inbox_id,
            row_key: "thr-101".into(),
            list_id: None,
            generation: None,
        },
    );
    let serialized = serialize_and_clear_pending(&mut rt, None).unwrap();
    assert!(serialized.contains("thr-101"));

    // Clearing filter must clear text AND blur filter_focused
    apply_command(
        &mut rt.state,
        CoreCommand::ClearListFilter {
            panel_id: inbox_id,
            list_id: None,
            generation: None,
        },
    );
    let cleared = build_snapshot(&rt.state, 4, None);
    let lv = find_listview(&cleared, inbox_id);
    assert!(lv.filter_text.is_empty());
    assert!(!lv.filter_focused);
    assert!(lv.autocomplete.is_empty());

    // Focusing filter then moving focus or opening an overlay blurs filter_focused
    apply_command(
        &mut rt.state,
        CoreCommand::FocusListFilter {
            panel_id: inbox_id,
            focused: true,
            list_id: None,
            generation: None,
        },
    );
    apply_command(
        &mut rt.state,
        CoreCommand::SetOverlay {
            mode: OverlayTarget::Launcher,
        },
    );
    let overlay_snap = build_snapshot(&rt.state, 5, None);
    assert_snapshot_invariants(&overlay_snap);
    assert!(!overlay_snap.launcher_items.is_empty());
    assert!(!find_listview(&overlay_snap, inbox_id).filter_focused);

    // Fullscreen toggle / exit roundtrip via wire JSON
    apply_command(
        &mut rt.state,
        CoreCommand::SetOverlay {
            mode: OverlayTarget::None,
        },
    );
    let fs_on: CoreCommand = serde_json::from_str(r#"{"type":"toggleFullscreen"}"#).unwrap();
    apply_command(&mut rt.state, fs_on);
    let fs_snap = build_snapshot(&rt.state, 6, None);
    assert_snapshot_invariants(&fs_snap);
    assert_eq!(fs_snap.fullscreen_panel_id, fs_snap.focused_panel_id);
    assert!(!fs_snap.footer.has_preview);

    let fs_off: CoreCommand = serde_json::from_str(r#"{"type":"exitFullscreen"}"#).unwrap();
    apply_command(&mut rt.state, fs_off);
    let fs_exit_snap = build_snapshot(&rt.state, 7, None);
    assert_snapshot_invariants(&fs_exit_snap);
    assert_eq!(fs_exit_snap.fullscreen_panel_id, None);
}

#[test]
fn preview_filter_action_focuses_preview_and_blurs_previous_filter() {
    let mut state = ShellState::demo();
    // Locus 3 has Effects -> Navigation History (preview), both ListViews!
    state.switch_locus_index(2);
    let root_id = state.loci[2].main.panels[0].0;
    let preview_id = state.loci[2].main.panels[1].0;

    apply_command(
        &mut state,
        CoreCommand::FocusListFilter {
            panel_id: root_id,
            focused: true,
            list_id: None,
            generation: None,
        },
    );
    apply_command(
        &mut state,
        CoreCommand::RunPanelAction {
            panel_id: preview_id,
            action_id: "list.filter".into(),
        },
    );
    let snap = build_snapshot(&state, 2, None);
    assert_snapshot_invariants(&snap);
    assert_eq!(snap.focused_panel_id, Some(preview_id));
    assert!(!find_listview(&snap, root_id).filter_focused);
    assert!(find_listview(&snap, preview_id).filter_focused);
}

#[test]
fn all_wire_commands_deserialize_and_negative_inputs_never_panic() {
    let payloads = [
        r#"{"type":"tapListRow","panelId":1,"rowKey":"thr-101","openFocused":false}"#,
        r#"{"type":"toggleListMark","panelId":1,"rowKey":"thr-101"}"#,
        r#"{"type":"setListFilter","panelId":1,"text":"@unread"}"#,
        r#"{"type":"focusListFilter","panelId":1,"focused":true}"#,
        r#"{"type":"insertListTag","panelId":1,"tag":"@unread"}"#,
        r#"{"type":"applyAutocomplete","panelId":1,"index":0}"#,
        r#"{"type":"clearListFilter","panelId":1}"#,
        r#"{"type":"clearListMarks","panelId":1}"#,
        r#"{"type":"runPanelAction","panelId":1,"actionId":"inbox.batch_read"}"#,
        r#"{"type":"openNavTarget","panelId":1,"kind":"mail.thread","arg":"thr-102","label":"T","asPreview":true}"#,
        r#"{"type":"focusPanel","panelId":1}"#,
        r#"{"type":"focusMainIndex","index":99}"#,
        r#"{"type":"focusMainRegion"}"#,
        r#"{"type":"focusSidebarRegion"}"#,
        r#"{"type":"toggleSidebar"}"#,
        r#"{"type":"setSidebarOpen","open":true}"#,
        r#"{"type":"setSidebarOpen","open":true,"focus":true}"#,
        r#"{"type":"selectSidebarHierarchy","index":99}"#,
        r#"{"type":"sidebarBack"}"#,
        r#"{"type":"sidebarForward"}"#,
        r#"{"type":"focusSidebarDepth","index":99}"#,
        r#"{"type":"moveFocusedToSidebar"}"#,
        r#"{"type":"moveSidebarToMain"}"#,
        r#"{"type":"extractFocusedToNewLocus"}"#,
        r#"{"type":"relocatePanel","panelId":999,"destination":"LocusSidebar","targetLocusId":999}"#,
        r#"{"type":"toggleOverview"}"#,
        r#"{"type":"toggleFullscreen"}"#,
        r#"{"type":"exitFullscreen"}"#,
        r#"{"type":"setOverviewOpen","open":false}"#,
        r#"{"type":"switchLocusIndex","index":99}"#,
        r#"{"type":"switchLocusById","locusId":999}"#,
        r#"{"type":"switchToRecentLocus"}"#,
        r#"{"type":"stepActiveLocus","forward":true}"#,
        r#"{"type":"setOverlay","mode":"History"}"#,
        r#"{"type":"setOverlay","mode":"ContextInspector"}"#,
        r#"{"type":"setOverlay","mode":"Help"}"#,
        r#"{"type":"setOverlay","mode":"Launcher"}"#,
        r#"{"type":"setLauncherQuery","query":"mail"}"#,
        r#"{"type":"setOverlay","mode":"None"}"#,
        r#"{"type":"launchTemplate","kind":"sql.tables","arg":"local","destination":"Sidebar","focusSidebar":false}"#,
        r#"{"type":"switchExistingPanel","panelId":1}"#,
        r#"{"type":"moveExistingToSidebar","panelId":1}"#,
        r#"{"type":"extractExistingToNewLocus","panelId":1}"#,
        r#"{"type":"editFocusedText","text":"hello"}"#,
        r#"{"type":"editPanelText","panelId":1,"text":"hello"}"#,
        r#"{"type":"localUndo"}"#,
        r#"{"type":"localRedo"}"#,
        r#"{"type":"localUndoPanel","panelId":1}"#,
        r#"{"type":"localRedoPanel","panelId":1}"#,
        r#"{"type":"copyFocusedContext"}"#,
        r#"{"type":"navBack"}"#,
        r#"{"type":"navForward"}"#,
        r#"{"type":"navJumpTo","index":99}"#,
        r#"{"type":"simulateSyncError"}"#,
        r#"{"type":"triggerGlobalAlert","alertId":999}"#,
        r#"{"type":"dismissGlobalAlert","alertId":999}"#,
        r#"{"type":"openEffects","inSidebar":true}"#,
        r#"{"type":"closePanel","panelId":999}"#,
    ];

    let mut state = ShellState::demo();
    for (idx, raw) in payloads.iter().enumerate() {
        let cmd: CoreCommand = serde_json::from_str(raw)
            .unwrap_or_else(|e| panic!("failed to parse command #{idx} ({raw}): {e}"));
        apply_command(&mut state, cmd);
        let snap = build_snapshot(&state, idx as u64 + 1, None);
        assert_snapshot_invariants(&snap);
    }

    // Closing every panel down to empty respawns root mail.inbox cleanly
    for _ in 0..30 {
        if let Some(fid) = state.focused_panel_id() {
            apply_command(&mut state, CoreCommand::ClosePanel { panel_id: fid.0 });
        }
        let snap = build_snapshot(&state, 100, None);
        assert_snapshot_invariants(&snap);
    }
    assert!(!state.loci.is_empty());
    assert!(state.focused_panel_id().is_some());
}

#[test]
fn malformed_command_reports_last_error_and_pending_effects_drain_atomically() {
    let mut rt = BridgeRuntime::fresh(1);
    apply_command(&mut rt.state, CoreCommand::CopyFocusedContext);
    let snap1 = build_snapshot(&rt.state, 1, None);
    assert_eq!(snap1.pending_effects.len(), 1);
    // Peek did not drain yet
    assert_eq!(rt.state.effects.peek_pending().len(), 1);

    let json = serialize_and_clear_pending(&mut rt, None).unwrap();
    assert!(json.contains("copyToClipboard"));
    // Cleared only after serialization succeeded
    assert!(rt.state.effects.peek_pending().is_empty());

    // Malformed command JSON returns diagnostic in lastError without panicking
    let bad_res = crate::dispatch_json("{not valid json");
    let bad_json = bad_res.expect("dispatch_json should still serialize snapshot");
    assert!(bad_json.contains("\"lastError\""));
}

#[test]
fn poisoned_mutex_recovers_cleanly_to_fresh_workspace() {
    let mtx = Mutex::new(BridgeRuntime::fresh(42));
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = mtx.lock().unwrap();
        panic!("simulated panic holding runtime mutex");
    }));
    assert!(mtx.is_poisoned());

    let (mut guard, recovery_err) = lock_runtime_with(&mtx);
    assert!(recovery_err.is_some());
    assert_eq!(guard.revision, 43);
    assert_eq!(guard.state.loci.len(), 3);
    assert!(
        !mtx.is_poisoned(),
        "poison flag must be cleared after recovery"
    );
    // Subsequent lock after recovery must NOT reset the workspace again
    guard.state.switch_locus_index(1);
    drop(guard);

    let (guard2, recovery_err2) = lock_runtime_with(&mtx);
    assert!(recovery_err2.is_none());
    assert_eq!(guard2.state.active_locus, 1);
    assert_eq!(guard2.revision, 43);
}

#[test]
fn atomic_editor_and_relocation_commands_work_end_to_end() {
    let mut state = ShellState::demo();
    state.launch_into_new_locus(superapp_core::PanelKey::new("mail.draft", "thr-101"));
    let draft_pid = state.focused_panel_id().unwrap().0;

    apply_command(
        &mut state,
        CoreCommand::EditPanelText {
            panel_id: draft_pid,
            text: "Updated via atomic IME edit".into(),
            selection_start: None,
            selection_end: None,
            before_selection_start: None,
            before_selection_end: None,
        },
    );
    assert_eq!(
        state.panels[&superapp_core::PanelId(draft_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    apply_command(&mut state, CoreCommand::LocalUndoPanel { panel_id: draft_pid });
    assert_ne!(
        state.panels[&superapp_core::PanelId(draft_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    apply_command(&mut state, CoreCommand::LocalRedoPanel { panel_id: draft_pid });
    assert_eq!(
        state.panels[&superapp_core::PanelId(draft_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    // Park template in Sidebar without switching focus
    let before_focused = state.focused_panel_id();
    apply_command(
        &mut state,
        CoreCommand::LaunchTemplate {
            kind: "mail.accounts".into(),
            arg: "all".into(),
            destination: LaunchDestination::Sidebar,
            focus_sidebar: false,
        },
    );
    assert_eq!(state.focused_panel_id(), before_focused);

    // Relocate into NewLocus (since draft is alone in Main with a sidebar item, it moves out cleanly)
    let loci_before = state.loci.len();
    apply_command(
        &mut state,
        CoreCommand::RelocatePanel {
            panel_id: draft_pid,
            destination: RelocateDestination::NewLocus,
            target_locus_id: None,
        },
    );
    assert_eq!(state.loci.len(), loci_before + 1);
}

#[test]
fn move_focused_to_sidebar_preserves_panel_and_filter_focus_in_snapshot() {
    let mut state = ShellState::demo();
    // Locus 2 has Main = [SQL Tables, SQL Query (focused), SQL Row (preview)].
    state.switch_locus_index(1);
    let query_id = state.focused_panel_id().unwrap().0;
    apply_command(
        &mut state,
        CoreCommand::FocusListFilter {
            panel_id: query_id,
            focused: true,
            list_id: None,
            generation: None,
        },
    );
    apply_command(&mut state, CoreCommand::MoveFocusedToSidebar);

    let snap = build_snapshot(&state, 2, None);
    assert_snapshot_invariants(&snap);
    let locus = &snap.loci[snap.active_locus];
    assert_eq!(snap.focused_panel_id, Some(query_id));
    assert!(!locus.main_panel_ids.is_empty());
    assert!(locus.sidebar_open);
    assert!(locus.focus_in_sidebar);
    let sb = locus.sidebar_info.as_ref().expect("sidebar_info");
    assert_eq!(sb.active_panel, query_id);
    assert!(sb.is_focused);
    assert!(find_listview(&snap, query_id).filter_focused);
}

#[cfg(feature = "test-harness")]
#[test]
fn tick_command_drives_logical_auto_read_and_draft_autosave() {
    let mut rt = BridgeRuntime::fresh(1);
    let inbox_id = rt.state.loci[0].main.panels[0].0;
    // Focus an unread thread in preview without clicking it open
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":1000,"windowActive":true}"#,
        None,
    )
    .unwrap();
    // Mark first demo thread unread explicitly so dwell has an active unread target.
    let first_tid = rt.state.store.threads[0].id.clone();
    rt.state.store.threads[0].unread = true;
    crate::dispatch_on_runtime(
        &mut rt,
        &format!(r#"{{"type":"focusPanel","panelId":{inbox_id}}}"#),
        None,
    )
    .unwrap();

    // At +600ms (< 650ms) still unread
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":1600,"windowActive":true}"#,
        None,
    )
    .unwrap();
    assert!(rt.state.is_thread_unread(&first_tid));

    // At +700ms with window_active=false pauses dwell -> still unread
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":1700,"windowActive":false}"#,
        None,
    )
    .unwrap();
    assert!(rt.state.is_thread_unread(&first_tid));

    // Regaining focus at 1700 re-arms a fresh 650ms dwell (still unread at 1700 & 2300)
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":1700,"windowActive":true}"#,
        None,
    )
    .unwrap();
    assert!(rt.state.is_thread_unread(&first_tid));

    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":2300,"windowActive":true}"#,
        None,
    )
    .unwrap();
    assert!(rt.state.is_thread_unread(&first_tid));

    // At 2350 (>= 1700 + 650) marks read!
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":2350,"windowActive":true}"#,
        None,
    )
    .unwrap();
    assert!(!rt.state.is_thread_unread(&first_tid));
}

#[cfg(not(feature = "test-harness"))]
#[test]
fn prod_tick_never_freezes_monotonic_clock() {
    let mut rt = BridgeRuntime::fresh(1);
    crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"tick","nowMs":999999,"windowActive":true}"#,
        None,
    )
    .unwrap();
    // In production builds without `test-harness`, Tick's optional nowMs MUST NOT override the monotonic clock!
    assert!(
        rt.current_now_ms() < 60_000,
        "production Tick must ignore virtual nowMs and read Rust monotonic Instant"
    );
}

#[test]
fn golden_snapshots_match_or_update() {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use superapp_core::{
        Align, AttachmentChip, DocBlock, DocMode, DraftLifecycle, InlineSpan, MailDraftRecord,
        MailFolder, MailHydration, MailMessageRecord, MailThreadRecord, QuotedRichContent, RichDoc,
    };

    let mut goldens: BTreeMap<&str, AppSnapshot> = BTreeMap::new();

    // 1. Initial demo workspace
    let rt0 = BridgeRuntime::fresh(1);
    goldens.insert("initial", build_snapshot(&rt0.state, 1, None));

    // 2. Filtered mail inbox with marks + hidden marks
    let mut rt1 = BridgeRuntime::fresh(1);
    let inbox_id = rt1.state.loci[0].main.panels[0].0;
    apply_command(
        &mut rt1.state,
        CoreCommand::ToggleListMark {
            panel_id: inbox_id,
            row_key: "thr-101".into(),
            list_id: None,
            generation: None,
        },
    );
    apply_command(
        &mut rt1.state,
        CoreCommand::SetListFilter {
            panel_id: inbox_id,
            text: "@unread".into(),
            list_id: None,
            generation: None,
        },
    );
    goldens.insert("mail_filtered", build_snapshot(&rt1.state, 2, None));

    // 3. Live-mode mail thread covering ALL 11 DocBlockDto & ALL 3 InlineSpanDto variants
    let mut rt2 = BridgeRuntime::fresh(1);
    let mut hydration = MailHydration::default();
    hydration.accounts.push(superapp_core::mail_model::MailAccount {
        id: "acc-1".into(),
        provider: superapp_core::mail_model::MailProviderKind::Fastmail,
        email: "me@example.com".into(),
        display_name: "Fastmail".into(),
        last_synced_label: "Just now".into(),
        syncing: false,
        last_error: None,
        aliases: vec![
            superapp_core::mail_model::MailAlias {
                id: "alias-1".into(),
                account_id: "acc-1".into(),
                remote_id: "r1".into(),
                email: "me@example.com".into(),
                display_name: "Me Primary".into(),
                is_default: true,
            },
            superapp_core::mail_model::MailAlias {
                id: "alias-2".into(),
                account_id: "acc-1".into(),
                remote_id: "r2".into(),
                email: "work@example.com".into(),
                display_name: "Me Work".into(),
                is_default: false,
            },
        ],
        sync_phase: superapp_core::mail_model::MailSyncPhase::Idle,
        synced_messages: 1,
        synced_threads: 1,
        remote_total: Some(1),
        backfill_done: true,
        pending_ops: 0,
        google_sub: String::new(),
        granted_scopes: String::new(),
        mail_enabled: true,
        calendar_enabled: false,
        calendar_last_error: None,
    });
    hydration.threads.push(MailThreadRecord {
        id: "t-golden-1".into(),
        account_id: "acc-1".into(),
        account_label: "Fastmail".into(),
        remote_thread_id: "rt-golden-1".into(),
        folder: MailFolder::Inbox,
        subject: "Golden Rich Media Thread".into(),
        from_name: "Alice".into(),
        from_email: "alice@example.com".into(),
        snippet: "Hero + table + failed".into(),
        last_message_at: 1_700_000_000_000,
        time_label: "10:00".into(),
        unread: true,
        starred: true,
        has_attachments: true,
        has_draft: false,
        message_count: 1,
        messages_loaded: true,
        messages: vec![MailMessageRecord {
            id: "m-golden-1".into(),
            thread_id: "t-golden-1".into(),
            account_id: "acc-1".into(),
            remote_message_id: "rm-golden-1".into(),
            rfc_message_id: Some("<golden-1@example.com>".into()),
            in_reply_to: None,
            references: None,
            from_name: "Alice".into(),
            from_email: "alice@example.com".into(),
            reply_to: None,
            to: vec!["me@example.com".into()],
            cc: vec![],
            date_ms: 1_700_000_000_000,
            date_label: "10:00".into(),
            unread: true,
            starred: true,
            is_draft: false,
            body_plain: "Plain fallback".into(),
            has_html: true,
            reader_doc: Some(RichDoc {
                mode: DocMode::Reader,
                fallback_note: Some("Reader view".into()),
                blocks: vec![
                    DocBlock::Heading {
                        level: 1,
                        align: Align::Left,
                        spans: vec![InlineSpan::Text {
                            text: "Quarterly Update".into(),
                            bold: true,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }],
                    },
                    DocBlock::Image {
                        hash: "h-ready".into(),
                        source_url: Some("http://cdn.fixture-mail.example.com/hero.png".into()),
                        local_path: Some("/tmp/golden-hero.png".into()),
                        alt: "Hero banner".into(),
                        width: Some(640),
                        height: Some(320),
                        link: Some("https://example.com".into()),
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    },
                    DocBlock::Image {
                        hash: "h-loading".into(),
                        source_url: Some("http://cdn.fixture-mail.example.com/loading.png".into()),
                        local_path: None,
                        alt: "Loading chart".into(),
                        width: None,
                        height: None,
                        link: None,
                        align: Align::Left,
                        is_avatar: false,
                        failed: false,
                    },
                    DocBlock::Image {
                        hash: "h-failed".into(),
                        source_url: Some("http://cdn.fixture-mail.example.com/missing.png".into()),
                        local_path: None,
                        alt: "Broken image".into(),
                        width: None,
                        height: None,
                        link: None,
                        align: Align::Left,
                        is_avatar: false,
                        failed: true,
                    },
                    DocBlock::Table {
                        headers: vec![vec![InlineSpan::Text {
                            text: "Item".into(),
                            bold: true,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }]],
                        rows: vec![vec![vec![InlineSpan::InlineImage {
                            hash: "h-cell".into(),
                            source_url: Some("http://cdn.fixture-mail.example.com/cell.png".into()),
                            local_path: Some("/tmp/golden-cell.png".into()),
                            alt: "Cell icon".into(),
                            width: 32,
                            height: 32,
                            link: None,
                            failed: false,
                        }]]],
                        col_aligns: vec![Align::Left],
                    },
                    DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![
                            InlineSpan::Swatch { color: 0x7553FF },
                            InlineSpan::Text {
                                text: "First line".into(),
                                bold: false,
                                italic: true,
                                underline: false,
                                strike: false,
                                code: false,
                                color: Some(0x1A56DB),
                                link: Some("https://example.com/docs".into()),
                            },
                            InlineSpan::Badge {
                                text: "↑ 144%".into(),
                                bg: 0xF9F0D2,
                                color: Some(0xA45200),
                            },
                            InlineSpan::LineBreak,
                            InlineSpan::Text {
                                text: "Second line".into(),
                                bold: false,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: true,
                                color: None,
                                link: None,
                            },
                        ],
                    },
                    DocBlock::BarChart {
                        bars: vec![
                            superapp_core::BarChartColumn {
                                label: "S".into(),
                                segments: vec![superapp_core::BarSegment {
                                    value: 110,
                                    color: 0x7553FF,
                                }],
                            },
                            superapp_core::BarChartColumn {
                                label: "M".into(),
                                segments: vec![superapp_core::BarSegment {
                                    value: 81,
                                    color: 0x7553FF,
                                }],
                            },
                        ],
                        max_height_px: 110,
                    },
                    DocBlock::SegmentedBar {
                        segments: vec![
                            superapp_core::BarSegment {
                                value: 290,
                                color: 0xEDCA60,
                            },
                            superapp_core::BarSegment {
                                value: 710,
                                color: 0xDAD9DE,
                            },
                        ],
                        height_px: 12,
                    },
                    DocBlock::List {
                        ordered: false,
                        items: vec![vec![DocBlock::Paragraph {
                            align: Align::Left,
                            truncate: false,
                            spans: vec![InlineSpan::Text {
                                text: "Bullet item".into(),
                                bold: false,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: None,
                            }],
                        }]],
                    },
                    DocBlock::CodeBlock {
                        text: "fn main() { println!(\"hello\"); }".into(),
                    },
                    DocBlock::Rule,
                    DocBlock::Card {
                        bg: Some(0xF7F7F7),
                        fg: Some(0x111111),
                        border: Some(0xE0E0E0),
                        padding_px: 12,
                        radius_px: 8,
                        max_width_px: None,
                        align: Align::Left,
                        blocks: vec![DocBlock::ButtonLink {
                            label: "Review Build".into(),
                            href: "https://example.com/build".into(),
                            bg: Some(0x111111),
                            fg: Some(0xFFFFFF),
                            align: Align::Center,
                            full_width: false,
                        }],
                    },
                    DocBlock::Columns {
                        cols: vec![
                            vec![DocBlock::Rule],
                            vec![DocBlock::CodeBlock {
                                text: "col2".into(),
                            }],
                        ],
                    },
                    DocBlock::Quote {
                        toggle_id: "q1".into(),
                        collapsed_label: Some("Show quoted".into()),
                        expanded: false,
                        blocks: vec![],
                    },
                ],
            }),
            original_doc: None,
            attachments: vec![AttachmentChip {
                id: "att-1".into(),
                filename: "report.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 2048,
                downloaded: false,
                local_path: None,
                removable: false,
            }],
            inline_parts: vec![],
            list_unsubscribe: Some("<https://example.com/unsub>".into()),
            list_unsubscribe_post: Some("List-Unsubscribe=One-Click".into()),
        }],
    });
    hydration.drafts.push(MailDraftRecord {
        id: "d-golden-1".into(),
        account_id: "acc-1".into(),
        alias_id: "alias-1".into(),
        from_address: "me@example.com".into(),
        from_name: "Me".into(),
        remote_draft_id: None,
        remote_thread_id: Some("rt-golden-1".into()),
        thread_id: Some("t-golden-1".into()),
        in_reply_to: None,
        references: None,
        to: "alice@example.com".into(),
        cc: String::new(),
        subject: "Re: Golden".into(),
        body_plain: "Draft reply body".into(),
        quoted: QuotedRichContent::default(),
        include_quoted: false,
        attachments: vec![],
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    });
    rt2.state.apply_mail_hydration(hydration);
    let live_inbox_id = rt2.state.loci[0].main.panels[0].0;
    apply_command(
        &mut rt2.state,
        CoreCommand::TapListRow {
            panel_id: live_inbox_id,
            row_key: "t-golden-1".into(),
            open_focused: true,
            list_id: None,
            generation: None,
        },
    );
    goldens.insert("mail_thread_rich_images", build_snapshot(&rt2.state, 3, None));

    // 4. Draft Form (Select + TextLine + AttachmentList) + Editor + RichDocument (expanded quote preview)
    rt2.state.open_prepared_draft(MailDraftRecord {
        id: "d-golden-2".into(),
        account_id: "acc-1".into(),
        alias_id: "alias-1".into(),
        from_address: "me@example.com".into(),
        from_name: "Me".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "bob@example.com".into(),
        cc: "carol@example.com".into(),
        subject: "Compose Test".into(),
        body_plain: "Hello Bob".into(),
        quoted: QuotedRichContent {
            kind: superapp_core::mail_model::QuotedKind::Reply,
            header: "On Mon, Alice wrote:".into(),
            plain: "> Previous message".into(),
            html: Some("<p>Previous message</p>".into()),
            source_message_id: None,
            inline_parts: vec![],
            preview_doc: Some(RichDoc {
                mode: DocMode::Reader,
                fallback_note: None,
                blocks: vec![DocBlock::Paragraph {
                    align: Align::Left,
                    truncate: false,
                    spans: vec![InlineSpan::Text {
                        text: "Quoted rich preview".into(),
                        bold: false,
                        italic: false,
                        underline: false,
                        strike: false,
                        code: false,
                        color: None,
                        link: None,
                    }],
                }],
            }),
        },
        include_quoted: true,
        attachments: vec![],
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    });
    if let Some(draft_pid) = rt2.state.focused_panel_id() {
        apply_command(
            &mut rt2.state,
            CoreCommand::RunPanelAction {
                panel_id: draft_pid.0,
                action_id: "draft.toggle_quote".into(),
            },
        );
    }
    goldens.insert("mail_draft_form", build_snapshot(&rt2.state, 4, None));

    // 5. Launcher overlay + Overview
    let mut rt3 = BridgeRuntime::fresh(1);
    apply_command(
        &mut rt3.state,
        CoreCommand::SetOverlay {
            mode: OverlayTarget::Launcher,
        },
    );
    goldens.insert("overlay_launcher", build_snapshot(&rt3.state, 5, None));

    let mut rt4 = BridgeRuntime::fresh(1);
    apply_command(&mut rt4.state, CoreCommand::SetOverviewOpen { open: true });
    goldens.insert("overview_open", build_snapshot(&rt4.state, 6, None));

    // 6. Agent chat (`Conversation` with Markdown `richBody` + `Composer` + live context pill + open panel picker)
    let mut rt5 = BridgeRuntime::fresh(1);
    rt5.state.apply_agent_hydration(superapp_core::AgentHydration {
        chats: vec![superapp_core::AgentChatSummary {
            id: "0194b8c0-0000-7000-8000-000000000007".into(),
            title: "Invoice Check".into(),
            model: superapp_core::DEFAULT_AGENT_MODEL.into(),
            status: superapp_core::AgentRunStatus::Done,
            last_preview: "Summary ready".into(),
            updated_ms: 1_700_000_000_000,
            updated_label: "12:00".into(),
            turn_count: 2,
            awaiting_approval: false,
            last_error: None,
            active_origin_label: None,
            sync_excluded: false,
            panel_origin_slug: None,
            panel_origin_id: None,
        }],
        chat_details: vec![superapp_core::AgentChatDetail {
            summary: superapp_core::AgentChatSummary {
                id: "0194b8c0-0000-7000-8000-000000000007".into(),
                title: "Invoice Check".into(),
                model: superapp_core::DEFAULT_AGENT_MODEL.into(),
                status: superapp_core::AgentRunStatus::Done,
                last_preview: "Summary ready".into(),
                updated_ms: 1_700_000_000_000,
                updated_label: "12:00".into(),
                turn_count: 2,
                awaiting_approval: false,
                last_error: None,
                active_origin_label: None,
                sync_excluded: false,
                panel_origin_slug: None,
                panel_origin_id: None,
            },
            active_run_id: Some("0194b8c0-0001-7000-8000-000000000001".into()),
            active_status: superapp_core::AgentRunStatus::Done,
            active_stop_reason: Some("end_turn".into()),
            active_error: None,
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
            turns: vec![
                superapp_core::AgentTurnRecord {
                    id: "0194b8c0-0002-7000-8000-000000000001".into(),
                    run_id: Some("0194b8c0-0001-7000-8000-000000000001".into()),
                    seq: 1,
                    role: "user".into(),
                    text: "Summarize".into(),
                    thinking: None,
                    server_searches: vec![],
                    contexts: vec![],
                    calls: vec![],
                    stop_reason: None,
                    usage_label: None,
                    created_label: "12:00".into(),
                },
                superapp_core::AgentTurnRecord {
                    id: "0194b8c0-0003-7000-8000-000000000002".into(),
                    run_id: Some("0194b8c0-0001-7000-8000-000000000001".into()),
                    seq: 2,
                    role: "assistant".into(),
                    text: "## Summary\n\n- **Total:** `420 EUR`\n".into(),
                    thinking: Some("Checked invoice.".into()),
                    server_searches: vec![],
                    contexts: vec![],
                    calls: vec![],
                    stop_reason: Some("end_turn".into()),
                    usage_label: Some("1.2k in · 40 out".into()),
                    created_label: "12:00".into(),
                },
            ],
            stream_tail: None,
        }],
        api_key_configured: true,
        api_key_source: "Android Keystore".into(),
        default_model: superapp_core::DEFAULT_AGENT_MODEL.into(),
        settings_status: None,
        local_device_id: "dev-local".into(),
        panel_approvals: Vec::new(),
    });
    apply_command(&mut rt5.state, CoreCommand::StartAgentChatWithFocusedPanel);
    if let Some(chat_pid) = rt5.state.focused_panel_id() {
        rt5.state
            .apply_agent_chat_created(chat_pid, "0194b8c0-0000-7000-8000-000000000007".into());
        apply_command(
            &mut rt5.state,
            CoreCommand::ToggleComposerPicker {
                panel_id: chat_pid.0,
                open: Some(true),
            },
        );
    }
    goldens.insert("agent_chat", build_snapshot(&rt5.state, 7, None));

    // 8) Custom Panel golden covering BrickDto::Custom + all 18 CustomNodeKindDto variants!
    let mut rt6 = BridgeRuntime::fresh(8);
    rt6.state.apply_custom_panels_hydration(superapp_core::CustomPanelsHydration {
        panels: vec![superapp_core::CustomPanelSummary {
            slug: "ops-board".into(),
            title: "Ops Board".into(),
            subtitle: "Fold 8 portable dashboard".into(),
            description: "Cross-platform custom panel".into(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: superapp_core::CustomPanelCapability::DEFAULT_SET.to_vec(),
            version: 1,
            enabled: true,
            last_error: None,
            created_ms: 1_730_000_000_000,
            updated_ms: 1_730_000_000_000,
        }],
        details: vec![],
    });
    apply_command(
        &mut rt6.state,
        CoreCommand::LaunchTemplate {
            kind: "custom.ops-board".into(),
            arg: String::new(),
            destination: LaunchDestination::NewLocus,
            focus_sidebar: false,
        },
    );
    if let Some(cp_pid) = rt6.state.focused_panel_id() {
        use superapp_core::{
            CustomBarItem, CustomFontSize, CustomFontWeight, CustomNodeKind, CustomPanelBrick,
            CustomPanelSnapshot, CustomStyle, CustomSurface, CustomTabItem, CustomUiNode, Tone,
        };
        let tree = CustomUiNode::container(
            CustomNodeKind::Column,
            CustomStyle {
                gap_px: 8,
                ..Default::default()
            },
            vec![
                CustomUiNode::container(
                    CustomNodeKind::Row,
                    CustomStyle {
                        gap_px: 8,
                        ..Default::default()
                    },
                    vec![
                        CustomUiNode::leaf(CustomNodeKind::Metric {
                            label: "Unread".into(),
                            value: "12".into(),
                            detail: Some("+3 today".into()),
                            tone: Tone::Signal,
                        }),
                        CustomUiNode::leaf(CustomNodeKind::Badge {
                            label: "LIVE".into(),
                            tone: Tone::Strong,
                        }),
                    ],
                ),
                CustomUiNode::container(
                    CustomNodeKind::Wrap,
                    CustomStyle {
                        gap_px: 6,
                        ..Default::default()
                    },
                    vec![
                        CustomUiNode::leaf(CustomNodeKind::Button {
                            label: "Refresh".into(),
                            tone: Tone::Strong,
                            disabled: false,
                            on_click: 1,
                        }),
                        CustomUiNode::leaf(CustomNodeKind::Toggle {
                            label: "Auto".into(),
                            checked: true,
                            disabled: false,
                            on_change: 2,
                        }),
                    ],
                ),
                CustomUiNode::container(
                    CustomNodeKind::Card { on_click: Some(3) },
                    CustomStyle {
                        surface: CustomSurface::Inset,
                        pad_x_px: 12,
                        pad_y_px: 8,
                        border: true,
                        radius_px: 4,
                        ..Default::default()
                    },
                    vec![
                        CustomUiNode::container(
                            CustomNodeKind::Scroll {
                                max_height_px: Some(120),
                            },
                            CustomStyle::default(),
                            vec![
                                CustomUiNode {
                                    id: Some("txt-1".into()),
                                    kind: CustomNodeKind::Text {
                                        text: "Selectable custom panel prose".into(),
                                        selectable: true,
                                    },
                                    style: CustomStyle {
                                        font_size: CustomFontSize::Md,
                                        font_weight: CustomFontWeight::Medium,
                                        ..Default::default()
                                    },
                                    children: vec![],
                                },
                                CustomUiNode::leaf(CustomNodeKind::Divider),
                                CustomUiNode::leaf(CustomNodeKind::Spacer { size_px: 6 }),
                                CustomUiNode::leaf(CustomNodeKind::Progress {
                                    value_permille: 650,
                                    label: Some("Sync".into()),
                                    tone: Tone::Neutral,
                                }),
                                CustomUiNode::leaf(CustomNodeKind::BarChart {
                                    items: vec![CustomBarItem {
                                        label: "Inbox".into(),
                                        value: 12,
                                        detail: Some("12".into()),
                                        tone: Tone::Strong,
                                    }],
                                    max_value: Some(20),
                                }),
                                CustomUiNode::leaf(CustomNodeKind::Sparkline {
                                    values: vec![2, 5, 3, 8, 6],
                                    label: Some("7d".into()),
                                    tone: Tone::Signal,
                                }),
                                CustomUiNode::leaf(CustomNodeKind::Spinner {
                                    label: Some("Updating…".into()),
                                }),
                                CustomUiNode::leaf(CustomNodeKind::Tabs {
                                    items: vec![
                                        CustomTabItem {
                                            id: "all".into(),
                                            label: "All".into(),
                                        },
                                        CustomTabItem {
                                            id: "vip".into(),
                                            label: "VIP".into(),
                                        },
                                    ],
                                    active_id: "all".into(),
                                    on_select: 4,
                                }),
                                CustomUiNode::leaf(CustomNodeKind::Input {
                                    input_id: "note".into(),
                                    value: "hello".into(),
                                    placeholder: "Type…".into(),
                                    multiline: false,
                                    on_change: Some(5),
                                    on_submit: Some(6),
                                }),
                            ],
                        ),
                    ],
                ),
            ],
        );
        rt6.state.apply_custom_panel_snapshot(CustomPanelSnapshot {
            panel_id: cp_pid.0,
            slug: "ops-board".into(),
            arg: String::new(),
            generation: 1,
            version: 1,
            title: "Ops Board".into(),
            about: "Ops Board Fold 8 golden".into(),
            width_units: 6,
            bricks: vec![
                CustomPanelBrick::Header {
                    title: "Ops Board".into(),
                    stats: vec![],
                },
                CustomPanelBrick::Custom(tree),
            ],
            actions: vec![],
            sql_queries: vec![],
            error: None,
        });
        rt6.state.apply_agent_hydration(superapp_core::AgentHydration {
            chats: Vec::new(),
            chat_details: Vec::new(),
            api_key_configured: true,
            api_key_source: "Android Keystore".into(),
            default_model: superapp_core::DEFAULT_AGENT_MODEL.into(),
            settings_status: None,
            local_device_id: "dev-local".into(),
            panel_approvals: vec![superapp_core::PanelApprovalItem {
                panel_id: cp_pid.0,
                panel_slug: "ops-board".into(),
                panel_title: "Ops Board".into(),
                transient: false,
                from_user_gesture: false,
                chat_id: "0194b8c0-0000-7000-8000-000000000099".into(),
                run_id: "0194b8c0-0001-7000-8000-000000000099".into(),
                call_id: "call_ops_approval_1".into(),
                action_name: "mail.send".into(),
                summary_label: "Send status email".into(),
                prompt_preview: "Send daily ops digest to team@example.com".into(),
                input_fields: vec![
                    (
                        "Origin Panel".into(),
                        "custom.ops-board (reactive trigger)".into(),
                    ),
                    ("To".into(), "team@example.com".into()),
                ],
                input_json: r#"{"to":"team@example.com"}"#.into(),
                allow_enabled: true,
            }],
        });
    }
    goldens.insert("custom_panel", build_snapshot(&rt6.state, 8, None));

    // 9. Notes: `notes.list` + borderless Markdown Document `notes.editor` with UTF-16 styleSpans
    let mut rt7 = BridgeRuntime::fresh(9);
    rt7.state
        .launch_into_new_locus(superapp_core::PanelKey::new("notes.list", "active"));
    let note_ed_pid = rt7.state.create_and_open_note_from(rt7.state.focused_panel_id());
    rt7.state.edit_panel_text(
        note_ed_pid,
        "# 🚀 Launch\n\nShip **bold**, *italic*, and `code` cleanly.".into(),
    );
    goldens.insert("notes_editor", build_snapshot(&rt7.state, 9, None));

    // 10. Terminal panel on Android -> renders desktop-only fallback BrickDto::Terminal
    let mut rt8 = BridgeRuntime::fresh(10);
    rt8.state
        .launch_into_new_locus(superapp_core::PanelKey::new("terminal.session", "new"));
    goldens.insert("terminal_desktop_only", build_snapshot(&rt8.state, 10, None));

    // 11. Calendar Time-Grid, Month-Grid, Agenda (sectionHeader), Draft (FormField::Toggle),
    //     and Find a Time (TimeTracks) — exercising all 3 spatial bricks + FormField::Toggle!
    let mut rt_cal1 = BridgeRuntime::fresh(11);
    rt_cal1.state.launch_into_main(superapp_core::PanelKey::new("calendar.grid", "default"));
    goldens.insert("calendar_grid", build_snapshot(&rt_cal1.state, 11, None));

    let mut rt_cal2 = BridgeRuntime::fresh(12);
    rt_cal2.state.launch_into_main(superapp_core::PanelKey::new("calendar.month", "current"));
    goldens.insert("calendar_month", build_snapshot(&rt_cal2.state, 12, None));

    let mut rt9 = BridgeRuntime::fresh(13);
    rt9.state.launch_into_main(superapp_core::PanelKey::new("calendar.agenda", "upcoming"));
    goldens.insert("calendar_agenda", build_snapshot(&rt9.state, 13, None));

    let mut rt10 = BridgeRuntime::fresh(14);
    let golden_draft = superapp_core::CalendarDraftRecord {
        id: "draft-golden-cal".into(),
        event_id: None,
        revision: 1,
        form: superapp_core::CalendarDraftForm {
            title: "Design Review".into(),
            source_id: "cal-work".into(),
            start: "2026-06-16T10:00".into(),
            end: "2026-06-16T11:00".into(),
            zone: "Europe/Berlin".into(),
            guests: "maya@company.com".into(),
            location: "Room 4B".into(),
            meet: true,
            ..superapp_core::CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: superapp_core::CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1_781_517_600_000,
    };
    rt10.state.store.calendar.drafts.push(golden_draft);
    rt10.state
        .launch_into_main(superapp_core::PanelKey::new("calendar.draft", "draft:draft-golden-cal"));
    goldens.insert("calendar_draft", build_snapshot(&rt10.state, 12, None));

    let mut rt11 = BridgeRuntime::fresh(13);
    rt11.state
        .store
        .calendar
        .availabilities
        .push(superapp_core::CalendarAvailabilityRecord {
            id: "avail-golden-1".into(),
            draft_id: "draft-golden-1".into(),
            account_id: "acc-demo".into(),
            date: rt11.state.store.calendar.today_date.clone(),
            window_start_min: 8 * 60,
            window_end_min: 19 * 60,
            duration_mins: 30,
            zone: "Europe/Berlin".into(),
            guests_fingerprint: "maya@company.com".into(),
            state: "ready".into(),
            checked_at_ms: rt11.state.store.calendar.now_ms,
            last_error: None,
            tracks: vec![superapp_core::AvailabilityTrack {
                id: "you".into(),
                label: "You".into(),
                detail: "Checked across 1 calendar".into(),
                coverage: superapp_core::TrackCoverage::Checked,
                optional: false,
                busy: vec![superapp_core::TrackBusyBlock {
                    start_min: 10 * 60,
                    end_min: 11 * 60,
                    title: "Standup".into(),
                    time_label: "10:00–11:00".into(),
                    location: "Room A".into(),
                    calendar_label: "Work".into(),
                    is_private: false,
                }],
            }],
        });
    rt11.state
        .launch_into_main(superapp_core::PanelKey::new("calendar.availability", "avail-golden-1"));
    goldens.insert("calendar_availability", build_snapshot(&rt11.state, 13, None));

    // 12. RSS Reader with inline `<video>` (`DocBlockDto::Media`)
    let mut rt_rss = BridgeRuntime::fresh(14);
    rt_rss
        .state
        .launch_into_new_locus(superapp_core::PanelKey::new("rss.article", "demo-art-5"));
    goldens.insert("rss_article_media", build_snapshot(&rt_rss.state, 14, None));

    // 13. Files browser (`files.dir` with `PathBar`) + Universal File Viewer (`files.card` with `FileViewer`)
    let mut rt_files = BridgeRuntime::fresh(15);
    rt_files
        .state
        .launch_into_new_locus(superapp_core::PanelKey::new("files.dir", "~"));
    if let Some(dir_pid) = rt_files.state.focused_panel_id() {
        rt_files.state.open_child_from(
            dir_pid,
            superapp_core::NavTarget::new("files.card", "~/notes.txt", "notes.txt"),
            false,
        );
    }
    goldens.insert("files_browser", build_snapshot(&rt_files.state, 15, None));

    // Compile-time exhaustive variant coverage check across all 54 polymorphic DTO variants
    // (17 BrickDto + 4 FormFieldDto + 3 InlineSpanDto + 12 DocBlockDto + 18 CustomNodeKindDto).
    let mut seen_bricks = std::collections::BTreeSet::<&'static str>::new();
    let mut seen_forms = std::collections::BTreeSet::<&'static str>::new();
    let mut seen_spans = std::collections::BTreeSet::<&'static str>::new();
    let mut seen_blocks = std::collections::BTreeSet::<&'static str>::new();
    let mut seen_custom_nodes = std::collections::BTreeSet::<&'static str>::new();

    fn record_custom_node(
        node: &crate::CustomUiNodeDto,
        out: &mut std::collections::BTreeSet<&'static str>,
    ) {
        use crate::CustomNodeKindDto;
        let name = match &node.kind {
            CustomNodeKindDto::Column => "Column",
            CustomNodeKindDto::Row => "Row",
            CustomNodeKindDto::Wrap => "Wrap",
            CustomNodeKindDto::Card { .. } => "Card",
            CustomNodeKindDto::Scroll { .. } => "Scroll",
            CustomNodeKindDto::Divider => "Divider",
            CustomNodeKindDto::Spacer { .. } => "Spacer",
            CustomNodeKindDto::Text { .. } => "Text",
            CustomNodeKindDto::Metric { .. } => "Metric",
            CustomNodeKindDto::Badge { .. } => "Badge",
            CustomNodeKindDto::Progress { .. } => "Progress",
            CustomNodeKindDto::BarChart { .. } => "BarChart",
            CustomNodeKindDto::Sparkline { .. } => "Sparkline",
            CustomNodeKindDto::Spinner { .. } => "Spinner",
            CustomNodeKindDto::Button { .. } => "Button",
            CustomNodeKindDto::Toggle { .. } => "Toggle",
            CustomNodeKindDto::Tabs { .. } => "Tabs",
            CustomNodeKindDto::Input { .. } => "Input",
        };
        out.insert(name);
        for c in &node.children {
            record_custom_node(c, out);
        }
    }

    fn record_span(span: &InlineSpanDto, out: &mut std::collections::BTreeSet<&'static str>) {
        match span {
            InlineSpanDto::Text { .. } => {
                out.insert("Text");
            }
            InlineSpanDto::InlineImage { .. } => {
                out.insert("InlineImage");
            }
            InlineSpanDto::Swatch { .. } => {
                out.insert("Swatch");
            }
            InlineSpanDto::Badge { .. } => {
                out.insert("Badge");
            }
            InlineSpanDto::LineBreak => {
                out.insert("LineBreak");
            }
        }
    }

    fn record_block(
        block: &DocBlockDto,
        blocks_out: &mut std::collections::BTreeSet<&'static str>,
        spans_out: &mut std::collections::BTreeSet<&'static str>,
    ) {
        match block {
            DocBlockDto::Paragraph { spans, .. } => {
                blocks_out.insert("Paragraph");
                for s in spans {
                    record_span(s, spans_out);
                }
            }
            DocBlockDto::Heading { spans, .. } => {
                blocks_out.insert("Heading");
                for s in spans {
                    record_span(s, spans_out);
                }
            }
            DocBlockDto::Quote { blocks, .. } => {
                blocks_out.insert("Quote");
                for b in blocks {
                    record_block(b, blocks_out, spans_out);
                }
            }
            DocBlockDto::List { items, .. } => {
                blocks_out.insert("List");
                for item in items {
                    for b in item {
                        record_block(b, blocks_out, spans_out);
                    }
                }
            }
            DocBlockDto::CodeBlock { .. } => {
                blocks_out.insert("CodeBlock");
            }
            DocBlockDto::Rule => {
                blocks_out.insert("Rule");
            }
            DocBlockDto::Image { .. } => {
                blocks_out.insert("Image");
            }
            DocBlockDto::Table { headers, rows, .. } => {
                blocks_out.insert("Table");
                for cell in headers {
                    for s in cell {
                        record_span(s, spans_out);
                    }
                }
                for row in rows {
                    for cell in row {
                        for s in cell {
                            record_span(s, spans_out);
                        }
                    }
                }
            }
            DocBlockDto::Card { blocks, .. } => {
                blocks_out.insert("Card");
                for b in blocks {
                    record_block(b, blocks_out, spans_out);
                }
            }
            DocBlockDto::Columns { cols } => {
                blocks_out.insert("Columns");
                for col in cols {
                    for b in col {
                        record_block(b, blocks_out, spans_out);
                    }
                }
            }
            DocBlockDto::ButtonLink { .. } => {
                blocks_out.insert("ButtonLink");
            }
            DocBlockDto::Media { .. } => {
                blocks_out.insert("Media");
            }
            DocBlockDto::BarChart { .. } => {
                blocks_out.insert("BarChart");
            }
            DocBlockDto::SegmentedBar { .. } => {
                blocks_out.insert("SegmentedBar");
            }
        }
    }

    for snap in goldens.values() {
        for panel in snap.panels.values() {
            for brick in &panel.bricks {
                match brick {
                    BrickDto::Header { .. } => {
                        seen_bricks.insert("Header");
                    }
                    BrickDto::ListView { .. } => {
                        seen_bricks.insert("ListView");
                    }
                    BrickDto::Meta { .. } => {
                        seen_bricks.insert("Meta");
                    }
                    BrickDto::Text { .. } => {
                        seen_bricks.insert("Text");
                    }
                    BrickDto::Feed { entries } => {
                        seen_bricks.insert("Feed");
                        for e in entries {
                            if let Some(doc) = &e.rich_body {
                                for b in &doc.blocks {
                                    record_block(b, &mut seen_blocks, &mut seen_spans);
                                }
                            }
                        }
                    }
                    BrickDto::Editor { .. } => {
                        seen_bricks.insert("Editor");
                    }
                    BrickDto::RichDocument { doc } => {
                        seen_bricks.insert("RichDocument");
                        for b in &doc.blocks {
                            record_block(b, &mut seen_blocks, &mut seen_spans);
                        }
                    }
                    BrickDto::Form { fields } => {
                        seen_bricks.insert("Form");
                        for f in fields {
                            match f {
                                FormFieldDto::Select { .. } => {
                                    seen_forms.insert("Select");
                                }
                                FormFieldDto::TextLine { .. } => {
                                    seen_forms.insert("TextLine");
                                }
                                FormFieldDto::AttachmentList { .. } => {
                                    seen_forms.insert("AttachmentList");
                                }
                                FormFieldDto::Toggle { .. } => {
                                    seen_forms.insert("Toggle");
                                }
                            }
                        }
                    }
                    BrickDto::Conversation { .. } => {
                        seen_bricks.insert("Conversation");
                    }
                    BrickDto::Composer { .. } => {
                        seen_bricks.insert("Composer");
                    }
                    BrickDto::Custom { node } => {
                        seen_bricks.insert("Custom");
                        record_custom_node(node, &mut seen_custom_nodes);
                    }
                    BrickDto::Terminal { .. } => {
                        seen_bricks.insert("Terminal");
                    }
                    BrickDto::TimeGrid { .. } => {
                        seen_bricks.insert("TimeGrid");
                    }
                    BrickDto::MonthGrid { .. } => {
                        seen_bricks.insert("MonthGrid");
                    }
                    BrickDto::TimeTracks { .. } => {
                        seen_bricks.insert("TimeTracks");
                    }
                    BrickDto::PathBar { .. } => {
                        seen_bricks.insert("PathBar");
                    }
                    BrickDto::FileViewer { .. } => {
                        seen_bricks.insert("FileViewer");
                    }
                    BrickDto::PanelApprovals { .. } => {
                        seen_bricks.insert("PanelApprovals");
                    }
                }
            }
        }
    }
    assert_eq!(seen_bricks.len(), 18, "missing BrickDto variants: {seen_bricks:?}");
    assert_eq!(seen_forms.len(), 4, "missing FormFieldDto variants: {seen_forms:?}");
    assert_eq!(seen_spans.len(), 5, "missing InlineSpanDto variants: {seen_spans:?}");
    assert_eq!(seen_blocks.len(), 14, "missing DocBlockDto variants: {seen_blocks:?}");
    assert_eq!(
        seen_custom_nodes.len(),
        18,
        "missing CustomNodeKindDto variants: {seen_custom_nodes:?}"
    );

    let rendered = serde_json::to_string_pretty(&goldens).expect("serialize golden snapshots");
    let golden_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../android/app/src/test/resources/golden_snapshots.json");

    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        if let Some(parent) = golden_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&golden_path, format!("{rendered}\n")).unwrap();
    } else {
        let existing = std::fs::read_to_string(&golden_path).unwrap_or_else(|e| {
            panic!(
                "Missing golden fixture {} ({e}). Re-run with UPDATE_GOLDEN=1 cargo test -p superapp-android-jni",
                golden_path.display()
            )
        });
        assert_eq!(
            existing.trim_end(),
            rendered.trim_end(),
            "Android AppSnapshot golden JSON drifted! Update Kotlin DTOs and re-run with UPDATE_GOLDEN=1 if intentional."
        );
    }
}

#[test]
fn android_custom_panel_jni_roundtrip_posture_and_exec_disabled() {
    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
    use std::time::{Duration, Instant};
    use superapp_core::CustomPanelCapability;
    use superapp_custom_panels::{
        CreateCustomPanelInput, CustomPanelConfig, CustomPanelEngine, CustomPanelsDb,
    };

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let code_js = r#"
import { exec, viewport } from "superapp";
import { View, header, metric, button } from "superapp/ui";
export default class FoldProbe extends View {
  init() {
    this.clicks = 0;
  }
  render() {
    const vp = viewport();
    return [
      header("Fold Probe"),
      metric({ label: "Posture", value: vp.posture + ":" + (vp.compact ? "compact" : "wide") }),
      metric({ label: "ExecAvailable", value: String(exec.available) }),
      metric({ label: "Clicks", value: String(this.clicks) }),
      button("Tap", { onClick: (cx) => { this.clicks += 1; cx.notify(); } }),
    ];
  }
}
"#;

    let cp_db = CustomPanelsDb::open(&db_path).unwrap();
    cp_db
        .create_panel(CreateCustomPanelInput {
            slug: "fold-probe".into(),
            title: "Fold Probe".into(),
            subtitle: "Tests Fold 8 posture & exec.available".into(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![
                CustomPanelCapability::SqlRead,
                CustomPanelCapability::Kv,
                CustomPanelCapability::Exec,
            ],
            code_js: code_js.into(),
            note: "initial".into(),
        })
        .unwrap();

    let wake = Arc::new(AtomicU64::new(0));
    let ws = Arc::clone(&wake);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::android(data_dir), move || {
            ws.fetch_add(1, Ordering::Release);
        })
        .unwrap(),
    );

    let mut rt = BridgeRuntime::fresh_with_wake(1, wake);
    rt.custom_panel_engine = Some(Arc::clone(&cp_engine));

    // Launch custom.fold-probe via JSON wire command
    let launch_cmd = r#"{"type":"launchTemplate","kind":"custom.fold-probe","arg":"","destination":"NewLocus","focusSidebar":false}"#;
    let _ = crate::dispatch_on_runtime(&mut rt, launch_cmd, None).unwrap();

    // Wait for initial fold_inner snapshot
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut last_json = String::new();
    while Instant::now() < deadline {
        last_json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        if last_json.contains("fold_inner:compact") && last_json.contains(r#""value":"false""#) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        last_json.contains("fold_inner:compact"),
        "Android Fold Inner panel should report fold_inner posture: {last_json}"
    );
    assert!(
        last_json.contains(r#""label":"ExecAvailable","value":"false""#),
        "Android runtime MUST report exec.available === false: {last_json}"
    );

    // Switch posture to fold_cover via JSON wire command
    let _ = crate::dispatch_on_runtime(
        &mut rt,
        r#"{"type":"setViewportPosture","posture":"fold_cover"}"#,
        None,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        last_json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        if last_json.contains("fold_cover:compact") {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        last_json.contains("fold_cover:compact"),
        "SetViewportPosture must update mounted JS viewport().posture: {last_json}"
    );

    // Extract live panelId, customPanelGeneration, and button callbackId from rendered snapshot.
    let parsed: serde_json::Value = serde_json::from_str(&last_json).unwrap();
    let panel = parsed["panels"]
        .as_object()
        .unwrap()
        .values()
        .find(|p| p["kind"] == "custom.fold-probe")
        .expect("custom.fold-probe panel in snapshot");
    let pid = panel["id"].as_u64().unwrap();
    let live_gen = panel["customPanelGeneration"].as_u64().unwrap_or(0);
    assert!(
        live_gen >= 1,
        "rendered custom panel DTO must expose non-zero customPanelGeneration"
    );
    let tap_cb = panel["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| {
            if b["type"] == "custom" && b["node"]["kind"]["type"] == "button" {
                b["node"]["kind"]["onClick"].as_u64()
            } else {
                None
            }
        })
        .expect("Tap button callbackId");

    // 1) Stale generation (999) MUST be dropped (Clicks remains 0)!
    let stale_cmd = format!(
        r#"{{"type":"customPanelEvent","panelId":{pid},"generation":999,"callbackId":{tap_cb},"payloadJson":"{{}}"}}"#
    );
    let _ = crate::dispatch_on_runtime(&mut rt, &stale_cmd, None).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    last_json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
    assert!(
        last_json.contains(r#""label":"Clicks","value":"0""#),
        "stale generation callback MUST be dropped: {last_json}"
    );

    // 2) Matching origin generation MUST succeed (Clicks becomes 1)!
    let live_cmd = format!(
        r#"{{"type":"customPanelEvent","panelId":{pid},"generation":{live_gen},"callbackId":{tap_cb},"payloadJson":"{{}}"}}"#
    );
    let _ = crate::dispatch_on_runtime(&mut rt, &live_cmd, None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        last_json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        if last_json.contains(r#""label":"Clicks","value":"1""#) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        last_json.contains(r#""label":"Clicks","value":"1""#),
        "matching origin generation callback must update JS state: {last_json}"
    );

    cp_engine.shutdown();
}

#[test]
fn android_sync_secret_vault_never_leaks_plaintext_in_snapshot_json() {
    let mut rt = BridgeRuntime::fresh(1);
    rt.state.open_sync_panel(true);
    let pid = rt.state.focused_panel_id().unwrap().0;

    let cmd = serde_json::json!({
        "type": "setFormField",
        "panelId": pid,
        "fieldId": "pairing_token",
        "value": "superapp-sync-v1:TOP_SECRET_ANDROID_KEY"
    })
    .to_string();
    let snap_json =
        crate::dispatch_on_runtime(&mut rt, &cmd, None).expect("dispatch setFormField");
    assert!(
        !snap_json.contains("TOP_SECRET_ANDROID_KEY"),
        "Android AppSnapshot JSON must NEVER contain raw sync pairing token!"
    );
    assert!(
        snap_json.contains("Preview Account"),
        "Preview Account action must activate once opaque handle is stored"
    );

    // Submitting `sync.preview_join` emits handle-only Effect with zero secret in EffectLog or JSON.
    let preview_cmd = serde_json::json!({
        "type": "runPanelAction",
        "panelId": pid,
        "actionId": "sync.preview_join"
    })
    .to_string();
    let snap2 =
        crate::dispatch_on_runtime(&mut rt, &preview_cmd, None).expect("dispatch preview");
    assert!(!snap2.contains("TOP_SECRET_ANDROID_KEY"));
    for rec in rt.state.effects.records() {
        assert!(!rec.effect.payload_text().contains("TOP_SECRET_ANDROID_KEY"));
        assert!(!format!("{:?}", rec.effect).contains("TOP_SECRET_ANDROID_KEY"));
    }
}

#[test]
fn android_panel_menu_commands_toggle_fullscreen_copy_context_and_ask_agent() {
    let mut rt = BridgeRuntime::fresh(1);
    let main_pid = rt.state.current_locus().main.panels[0];
    // Open Effects Log in Sidebar, capture its exact PanelId, then refocus Main so sidebar_pid is unfocused.
    rt.state.open_effects_panel(None, true);
    let sidebar_pid = rt.state.focused_panel_id().expect("sidebar effects panel");
    assert_eq!(rt.state.panels[&sidebar_pid].key.kind, "system.effects");
    rt.state.focus_panel(main_pid);
    assert_eq!(rt.state.focused_panel_id(), Some(main_pid));

    // 1. CopyPanelContext copies the specified non-focused panel's Markdown context.
    let copy_cmd = serde_json::json!({
        "type": "copyPanelContext",
        "panelId": sidebar_pid.0
    })
    .to_string();
    let copy_snap: serde_json::Value = serde_json::from_str(
        &crate::dispatch_on_runtime(&mut rt, &copy_cmd, None).expect("dispatch copyPanelContext"),
    )
    .unwrap();
    let pending = copy_snap["pendingEffects"].as_array().unwrap();
    assert!(
        pending.iter().any(|e| {
            e["kind"] == "copyToClipboard"
                && e["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("superapp-panel: system.effects"))
        }),
        "copyPanelContext must emit CopyToClipboard for sidebar panel: {pending:?}"
    );
    // Focus must remain unchanged after copying another panel's context.
    assert_eq!(rt.state.focused_panel_id(), Some(main_pid));

    // 2. TogglePanelFullscreen enters fullscreen for sidebar_pid and toggles back off.
    let fs_cmd = serde_json::json!({
        "type": "togglePanelFullscreen",
        "panelId": sidebar_pid.0
    })
    .to_string();
    let fs_on: serde_json::Value = serde_json::from_str(
        &crate::dispatch_on_runtime(&mut rt, &fs_cmd, None).expect("dispatch fullscreen on"),
    )
    .unwrap();
    assert_eq!(fs_on["fullscreenPanelId"].as_u64(), Some(sidebar_pid.0));

    let fs_off: serde_json::Value = serde_json::from_str(
        &crate::dispatch_on_runtime(&mut rt, &fs_cmd, None).expect("dispatch fullscreen off"),
    )
    .unwrap();
    assert!(fs_off["fullscreenPanelId"].is_null());

    // 3. Stale panelId is safely ignored by StartAgentChatWithPanel.
    let stale_cmd = serde_json::json!({
        "type": "startAgentChatWithPanel",
        "panelId": 999_999u64
    })
    .to_string();
    let _ = crate::dispatch_on_runtime(&mut rt, &stale_cmd, None).expect("dispatch stale");
    assert!(
        !rt.state
            .panels
            .values()
            .any(|p| p.key.kind == "agent.session" && p.key.arg == "new"),
        "stale panelId must not spawn a new Agent chat"
    );

    // 4. StartAgentChatWithPanel from Launcher/Overview dismisses both and attaches exact panel pill.
    rt.state.overlay = superapp_core::OverlayMode::Launcher;
    rt.state.launcher_query = "effects".into();
    rt.state.overview_open = true;
    let ask_cmd = serde_json::json!({
        "type": "startAgentChatWithPanel",
        "panelId": sidebar_pid.0
    })
    .to_string();
    let ask_snap: serde_json::Value = serde_json::from_str(
        &crate::dispatch_on_runtime(&mut rt, &ask_cmd, None).expect("dispatch startAgentChatWithPanel"),
    )
    .unwrap();
    assert_eq!(ask_snap["overlay"], "None");
    assert_eq!(ask_snap["launcherQuery"], "");
    assert_eq!(ask_snap["overviewOpen"], false);
    let focused_id = ask_snap["focusedPanelId"].as_u64().unwrap().to_string();
    let chat_panel = &ask_snap["panels"][&focused_id];
    assert_eq!(chat_panel["kind"], "agent.session");
    let composer = chat_panel["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "composer")
        .expect("composer brick");
    let pills = composer["composer"]["pills"].as_array().unwrap();
    assert!(
        pills.iter().any(|p| p["kind"] == "system.effects"),
        "new Agent chat must attach sidebar panel pill: {pills:?}"
    );

    // 5. CopyText emits CopyToClipboard into pendingEffects and EffectLog without changing focus.
    let before_focus = rt.state.focused_panel_id();
    let copy_text_cmd = serde_json::json!({
        "type": "copyText",
        "text": "SELECT count(*) FROM threads;"
    })
    .to_string();
    let copy_text_snap: serde_json::Value = serde_json::from_str(
        &crate::dispatch_on_runtime(&mut rt, &copy_text_cmd, None).expect("dispatch copyText"),
    )
    .unwrap();
    let copy_pending = copy_text_snap["pendingEffects"].as_array().unwrap();
    assert!(
        copy_pending.iter().any(|e| {
            e["kind"] == "copyToClipboard" && e["text"] == "SELECT count(*) FROM threads;"
        }),
        "copyText must emit CopyToClipboard in pendingEffects: {copy_pending:?}"
    );
    assert!(
        rt.state.effects.records().iter().any(|r| matches!(
            &r.effect,
            superapp_core::Effect::CopyToClipboard { text, .. }
                if text == "SELECT count(*) FROM threads;"
        )),
        "copyText must record CopyToClipboard in EffectLog"
    );
    assert_eq!(rt.state.focused_panel_id(), before_focus);
}

#[test]
fn android_notes_engine_autosave_utf16_spans_on_pause_flush_and_trash_undo() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    };
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = superapp_storage::ensure_unified_db(dir.path()).expect("ensure_unified_db");
    let wake_seq = Arc::new(AtomicU64::new(0));
    let notes_events = Arc::new(Mutex::new(Vec::new()));
    let q = Arc::clone(&notes_events);
    let w = Arc::clone(&wake_seq);
    let engine = superapp_notes::NotesEngine::start(db_path.clone(), move |ev| {
        q.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
        w.fetch_add(1, Ordering::Release);
    })
    .expect("start NotesEngine");

    let mut rt = BridgeRuntime::with_notes_engine(1, engine.clone(), notes_events, wake_seq);

    // Wait for initial hydration.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rt.state.store.notes_live_mode {
        rt.drain_mail_into_state();
        assert!(Instant::now() < deadline, "timed out waiting for notes hydration");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Launch Notes list + create new note via `RunPanelAction("notes.new")`.
    let launch_cmd = serde_json::json!({
        "type": "launchTemplate",
        "kind": "notes.list",
        "arg": "active",
        "destination": "NewLocus"
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt, &launch_cmd, None).expect("launch notes.list");
    let list_pid = rt.state.focused_panel_id().unwrap().0;

    let new_cmd = serde_json::json!({
        "type": "runPanelAction",
        "panelId": list_pid,
        "actionId": "notes.new"
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt, &new_cmd, None).expect("notes.new");
    let ed_pid = rt.state.focused_panel_id().unwrap().0;

    // Immediately binds to a real UUIDv7 (no pending-id rebind window); typing & pausing right away
    // MUST persist to SQLite without waiting for `NotesEvent::Created` first!
    let note_id = match rt
        .state
        .panels
        .get(&superapp_core::PanelId(ed_pid))
        .map(|p| &p.state)
    {
        Some(superapp_core::PanelState::NotesEditor {
            note_id,
            loaded: true,
            ..
        }) => {
            assert!(!note_id.starts_with("pending-note-") && !note_id.starts_with("note-local-"));
            note_id.clone()
        }
        other => panic!("expected loaded NotesEditor, got {other:?}"),
    };

    // Type emoji + CommonMark source with explicit UTF-16 selection offsets and verify spans.
    let body = "# 🚀 Fold 8\n\n**Bold** *italic* `code`";
    let utf16_len = body.encode_utf16().count();
    let edit_cmd = serde_json::json!({
        "type": "editPanelText",
        "panelId": ed_pid,
        "text": body,
        "beforeSelectionStart": 0,
        "beforeSelectionEnd": 0,
        "selectionStart": utf16_len,
        "selectionEnd": utf16_len
    })
    .to_string();
    let snap_json = crate::dispatch_on_runtime(&mut rt, &edit_cmd, None).expect("editPanelText");
    let snap: serde_json::Value = serde_json::from_str(&snap_json).unwrap();
    let ed_brick = snap["panels"][ed_pid.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "editor")
        .expect("editor brick");
    assert_eq!(ed_brick["presentation"], "document");
    assert_eq!(ed_brick["syntax"], "markdown");
    assert_eq!(ed_brick["readOnly"], false);
    // `🚀` is 4 UTF-8 bytes / 2 UTF-16 code units; verify span end matches UTF-16 length!
    let spans = ed_brick["styleSpans"].as_array().unwrap();
    assert!(!spans.is_empty());
    for sp in spans {
        let end = sp["end"].as_u64().unwrap() as usize;
        assert!(end <= utf16_len, "UTF-16 span end {end} > {utf16_len}");
    }

    // Undo restores exact UTF-16 caret position & advances `restoredSelectionEpoch`, then Redo restores text!
    let undo_edit_cmd = serde_json::json!({
        "type": "localUndoPanel",
        "panelId": ed_pid
    })
    .to_string();
    let undo_snap_json =
        crate::dispatch_on_runtime(&mut rt, &undo_edit_cmd, None).expect("localUndoPanel");
    let undo_snap: serde_json::Value = serde_json::from_str(&undo_snap_json).unwrap();
    let undo_brick = undo_snap["panels"][ed_pid.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "editor")
        .expect("editor brick after undo");
    assert_eq!(undo_brick["content"], "");
    assert_eq!(undo_brick["restoredSelectionStart"], 0);
    assert_eq!(undo_brick["restoredSelectionEnd"], 0);
    assert!(undo_brick["restoredSelectionEpoch"].as_u64().unwrap() >= 1);

    let redo_edit_cmd = serde_json::json!({
        "type": "localRedoPanel",
        "panelId": ed_pid
    })
    .to_string();
    let redo_snap_json =
        crate::dispatch_on_runtime(&mut rt, &redo_edit_cmd, None).expect("localRedoPanel");
    let redo_snap: serde_json::Value = serde_json::from_str(&redo_snap_json).unwrap();
    let redo_brick = redo_snap["panels"][ed_pid.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "editor")
        .expect("editor brick after redo");
    assert_eq!(redo_brick["content"], body);
    assert_eq!(redo_brick["restoredSelectionStart"], utf16_len);
    assert_eq!(redo_brick["restoredSelectionEnd"], utf16_len);

    // Simulating Android `onPause()` (`setWindowActive(false)`) flushes synchronously to SQLite!
    let pause_cmd = r#"{"type":"setWindowActive","active":false}"#;
    crate::dispatch_on_runtime(&mut rt, pause_cmd, None).expect("onPause flush");
    {
        let db = superapp_notes::NotesDb::open(&db_path).expect("open NotesDb");
        let saved = db.get_live_note(&note_id).unwrap().expect("note persisted on pause");
        assert_eq!(saved.body, body);
        assert_eq!(saved.title, "🚀 Fold 8");
    }

    // Trash note via `notes.editor_trash` -> raises Bottom Bar Undo alert -> Restore via alert!
    let trash_cmd = serde_json::json!({
        "type": "runPanelAction",
        "panelId": ed_pid,
        "actionId": "notes.editor_trash"
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt, &trash_cmd, None).expect("trash note");
    let undo_id = rt
        .state
        .global_alerts
        .iter()
        .find_map(|a| match &a.action {
            superapp_core::GlobalAlertAction::RestoreTrashedNotes { note_ids }
                if note_ids.contains(&note_id) =>
            {
                Some(a.id)
            }
            _ => None,
        })
        .expect("trash undo alert");

    let undo_cmd = serde_json::json!({
        "type": "triggerGlobalAlert",
        "alertId": undo_id
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt, &undo_cmd, None).expect("undo trash");
    engine.flush_blocking(Duration::from_secs(3)).expect("flush before restore wait");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let db = superapp_notes::NotesDb::open(&db_path).unwrap();
        if db
            .get_live_note(&note_id)
            .unwrap()
            .is_some_and(|n| n.trashed_ms.is_none())
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for restore");
        std::thread::sleep(Duration::from_millis(10));
    }

    engine.shutdown_blocking(Duration::from_secs(3)).expect("shutdown cleanly");
}

#[test]
fn android_custom_panel_reactive_sql_and_panel_ai_approval_roundtrip() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};
    use superapp_agents::{
        AgentCredentialStore, AgentEngine, AgentEngineConfig, MemoryAgentCredentialStore,
    };
    use superapp_core::CustomPanelCapability;
    use superapp_custom_panels::{
        CreateCustomPanelInput, CustomPanelConfig, CustomPanelEngine, CustomPanelsDb,
    };

    fn sse_tool(id: &str, name: &str, input_json: &str) -> String {
        let escaped = serde_json::to_string(input_json).unwrap();
        [
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m_t\",\"usage\":{\"input_tokens\":80}}}\n\n".to_string(),
            format!("event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}}}}\n\n"),
            format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{escaped}}}}}\n\n"),
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":20}}\n\n".to_string(),
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
        ]
        .concat()
    }
    fn sse_text(text: &str) -> String {
        let escaped = serde_json::to_string(text).unwrap();
        [
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m_e\",\"usage\":{\"input_tokens\":60}}}\n\n".to_string(),
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string(),
            format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":{escaped}}}}}\n\n"),
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\n".to_string(),
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
        ]
        .concat()
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock anthropic");
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let turns = Arc::new(vec![
        sse_tool("tu_fold_send", "mail__send_draft", r#"{"draft_id":"d-fold-1"}"#),
        sse_text("Fold refusal handled"),
    ]);
    let idx = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 32768];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            if let Some((hdr, body_part)) = raw.split_once("\r\n\r\n") {
                let cl: usize = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut have = body_part.len();
                while have < cl {
                    let mut more = [0u8; 8192];
                    match stream.read(&mut more) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => have += k,
                    }
                }
            }
            let i = idx.fetch_add(1, Ordering::SeqCst);
            let body = turns
                .get(i)
                .cloned()
                .unwrap_or_else(|| turns.last().cloned().unwrap_or_default());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    {
        let ndb = superapp_notes::NotesDb::open(&db_path).unwrap();
        ndb.create_note("# Fold Note 1\nBody").unwrap();
    }

    let code_js = r#"
import { ai } from "superapp";
import { View, header, metric, button } from "superapp/ui";
export default class FoldAi extends View {
  init(_props, cx) {
    this.status = "ready";
    this.notesLive = cx.sql.live("SELECT id FROM notes WHERE trashed_ms IS NULL", [], { debounceMs: 10 });
  }
  render() {
    return [
      header("Fold AI"),
      metric({ label: "NoteCount", value: String(this.notesLive.rows.length) }),
      metric({ label: "AiStatus", value: this.status }),
      button("Ask AI", {
        onClick: async (cx) => {
          const res = await ai.ask({
            prompt: "Send update about superapp://panel/mail.inbox/all",
            model: "haiku",
            tools: "full",
          });
          this.status = res.text;
          cx.notify();
        },
      }),
    ];
  }
}
"#;

    let cp_db = CustomPanelsDb::open(&db_path).unwrap();
    cp_db
        .create_panel(CreateCustomPanelInput {
            slug: "fold-ai".into(),
            title: "Fold AI".into(),
            subtitle: "Android reactive SQL + AI approval".into(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![
                CustomPanelCapability::SqlRead,
                CustomPanelCapability::Kv,
                CustomPanelCapability::Ai,
                CustomPanelCapability::AiActions,
            ],
            code_js: code_js.into(),
            note: "initial".into(),
        })
        .unwrap();

    let wake = Arc::new(AtomicU64::new(0));
    let ws1 = Arc::clone(&wake);
    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-fold-ai").unwrap();
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir.clone(), cache_dir, base_url),
            creds,
            None,
            move || {
                ws1.fetch_add(1, Ordering::Release);
            },
        )
        .unwrap(),
    );

    let ws2 = Arc::clone(&wake);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::android(data_dir), move || {
            ws2.fetch_add(1, Ordering::Release);
        })
        .unwrap(),
    );

    let mut rt = BridgeRuntime::fresh_with_wake(1, wake);
    rt.agent_engine = Some(Arc::clone(&agent_engine));
    rt.custom_panel_engine = Some(Arc::clone(&cp_engine));

    let launch_cmd = r#"{"type":"launchTemplate","kind":"custom.fold-ai","arg":"","destination":"NewLocus","focusSidebar":false}"#;
    let _ = crate::dispatch_on_runtime(&mut rt, launch_cmd, None).unwrap();

    // 1. Wait for initial reactive SQL mount (`NoteCount == 1`).
    let deadline = Instant::now() + Duration::from_secs(6);
    let (panel_id, generation, btn_cb) = loop {
        let json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        let snap: serde_json::Value = serde_json::from_str(&json).unwrap();
        if let Some(pid) = snap["focusedPanelId"].as_u64()
            && let Some(panel) = snap["panels"].get(pid.to_string())
            && json.contains(r#""label":"NoteCount","value":"1""#)
        {
            let panel_gen = panel["customPanelGeneration"].as_u64().unwrap();
            let cb = panel["bricks"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|b| {
                    if b["type"] == "custom" && b["node"]["kind"]["type"] == "button" {
                        b["node"]["kind"]["onClick"].as_u64()
                    } else {
                        None
                    }
                })
                .expect("Ask AI button callback");
            break (pid, panel_gen, cb);
        }
        assert!(Instant::now() < deadline, "timed out waiting for fold-ai initial mount");
        std::thread::sleep(Duration::from_millis(15));
    };

    // 2. Insert a second note & notify -> Android snapshot updates reactively to `NoteCount == 2`!
    {
        let ndb = superapp_notes::NotesDb::open(&db_path).unwrap();
        ndb.create_note("# Fold Note 2\nLive reactive").unwrap();
    }
    cp_engine.notify_table_slice_changed(&["notes"]);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        if json.contains(r#""label":"NoteCount","value":"2""#) {
            break;
        }
        assert!(Instant::now() < deadline, "Android reactive SQL did not update NoteCount to 2");
        std::thread::sleep(Duration::from_millis(15));
    }

    // 3. Trigger `Ask AI` button -> pauses on `mail.send` -> renders `BrickDto::PanelApprovals`!
    let click_cmd = serde_json::json!({
        "type": "customPanelEvent",
        "panelId": panel_id,
        "generation": generation,
        "callbackId": btn_cb,
        "payloadJson": "{}"
    })
    .to_string();
    let _ = crate::dispatch_on_runtime(&mut rt, &click_cmd, None).unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    let (chat_id, run_id, call_id) = loop {
        let json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        let snap: serde_json::Value = serde_json::from_str(&json).unwrap();
        if let Some(panel) = snap["panels"].get(panel_id.to_string())
            && let Some(card) = panel["bricks"].as_array().and_then(|bricks| {
                bricks.iter().find_map(|b| {
                    if b["type"] == "panelApprovals" {
                        b["cards"].as_array().and_then(|arr| arr.first()).cloned()
                    } else {
                        None
                    }
                })
            })
        {
            assert_eq!(card["actionName"], "mail.send_draft");
            assert!(
                card["originLabel"]
                    .as_str()
                    .unwrap_or("")
                    .contains("custom.fold-ai")
            );
            break (
                card["chatId"].as_str().unwrap().to_string(),
                card["runId"].as_str().unwrap().to_string(),
                card["callId"].as_str().unwrap().to_string(),
            );
        }
        assert!(Instant::now() < deadline, "Android snapshot missing BrickDto::PanelApprovals");
        std::thread::sleep(Duration::from_millis(15));
    };

    // 4. Refuse approval via wire command -> `panelApprovals` clears and JS Promise resolves!
    let refuse_cmd = serde_json::json!({
        "type": "resolveAgentApproval",
        "chatId": chat_id,
        "runId": run_id,
        "callId": call_id,
        "allow": false
    })
    .to_string();
    let _ = crate::dispatch_on_runtime(&mut rt, &refuse_cmd, None).unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let json = crate::dispatch_on_runtime(&mut rt, r#"{"type":"pollMailEvents"}"#, None).unwrap();
        if json.contains(r#""label":"AiStatus","value":"Fold refusal handled""#)
            && !json.contains(r#""type":"panelApprovals""#)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Android custom panel AI did not complete after refusal"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    cp_engine.shutdown();
}

#[test]
fn android_workspace_persistence_cold_start_scrolls_and_unvisited_loci() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    let dir = tempfile::tempdir().unwrap();
    let wake = Arc::new(AtomicU64::new(0));

    // 1. Brand-new cold start -> clean 1-Locus Mail Inbox (no demo SQL/System loci, no Terminal)
    let mut rt1 = BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt1.expect_live_engines = false;
    assert_eq!(rt1.state.loci.len(), 1);
    assert_eq!(rt1.state.loci[0].main.panels.len(), 1);
    assert!(!rt1.state.store.terminal_supported);
    assert!(rt1.state.mobile_compact_slots);
    let inbox_pid = rt1.state.loci[0].main.panels[0].0;

    // Launch Locus 2 (Notes) and switch back to Locus 0
    let launch_cmd = serde_json::json!({
        "type": "launchTemplate",
        "kind": "notes.list",
        "arg": "active",
        "destination": "NewLocus",
        "focusSidebar": false
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &launch_cmd, None).unwrap();
    let notes_pid = rt1.state.loci[1].main.panels[0].0;
    let locus0_id = rt1.state.loci[0].id.0;

    let switch_cmd = serde_json::json!({ "type": "switchLocusIndex", "index": 0 }).to_string();
    crate::dispatch_on_runtime(&mut rt1, &switch_cmd, None).unwrap();

    // Save workspace state with measured list scroll on Locus 0 + measured body scroll on Locus 1 + Fold Inner cameraXDp
    let save_cmd = serde_json::json!({
        "type": "saveWorkspaceState",
        "panelScrolls": {
            inbox_pid.to_string(): {
                "bodyYDp": 0.0,
                "bodyMeasured": false,
                "atBottom": null,
                "lists": {
                    "primary": {
                        "offsetYDp": 180.0,
                        "firstItemIndex": 11,
                        "firstItemOffsetDp": 22.5
                    }
                }
            },
            notes_pid.to_string(): {
                "bodyYDp": 310.0,
                "bodyMeasured": true,
                "atBottom": null,
                "lists": {}
            }
        },
        "locusCameraDp": {
            locus0_id.to_string(): 145.0
        },
        "editorCursors": {}
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &save_cmd, None).unwrap();

    // 2. Simulate process kill & cold start on same data_dir!
    let mut rt2 = BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt2.expect_live_engines = false;
    assert_eq!(rt2.state.loci.len(), 2);
    assert_eq!(rt2.state.active_locus, 0);
    assert_eq!(rt2.state.loci[0].camera_x, 145.0);

    let snap2_json = crate::serialize_and_clear_pending(&mut rt2, None).unwrap();
    let snap2: serde_json::Value = serde_json::from_str(&snap2_json).unwrap();
    let r2_inbox = rt2.state.loci[0].main.panels[0].0;
    let r2_notes = rt2.state.loci[1].main.panels[0].0;
    assert_eq!(snap2["loci"][0]["cameraXDp"], 145.0);
    assert_eq!(
        snap2["restoredScrolls"][r2_inbox.to_string()]["lists"]["primary"]["firstItemIndex"],
        11
    );
    assert_eq!(
        snap2["restoredScrolls"][r2_notes.to_string()]["bodyYDp"],
        310.0
    );

    // 3. Save again from Session 2 WITHOUT visiting Locus 1 (notes panel not measured in save payload) ->
    //    unvisited Locus 1 scroll MUST survive into Session 3!
    let save_cmd2 = serde_json::json!({
        "type": "saveWorkspaceState",
        "panelScrolls": {
            r2_inbox.to_string(): {
                "bodyYDp": 0.0,
                "bodyMeasured": false,
                "atBottom": null,
                "lists": {
                    "primary": {
                        "offsetYDp": 200.0,
                        "firstItemIndex": 14,
                        "firstItemOffsetDp": 8.0
                    }
                }
            }
        },
        "locusCameraDp": {},
        "editorCursors": {}
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt2, &save_cmd2, None).unwrap();

    let mut rt3 = BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt3.expect_live_engines = false;
    let r3_notes = rt3.state.loci[1].main.panels[0].0;
    let snap3_json = crate::serialize_and_clear_pending(&mut rt3, None).unwrap();
    let snap3: serde_json::Value = serde_json::from_str(&snap3_json).unwrap();
    assert_eq!(
        snap3["restoredScrolls"][r3_notes.to_string()]["bodyYDp"],
        310.0,
        "unvisited Android Locus 2 scroll must survive repeated restarts"
    );

    // 4. Consuming restored scroll removes it cleanly from subsequent snapshots.
    let consume_cmd = serde_json::json!({
        "type": "consumeRestoredScroll",
        "panelId": r3_notes,
        "body": true,
        "listId": null
    })
    .to_string();
    let after_consume_json = crate::dispatch_on_runtime(&mut rt3, &consume_cmd, None).unwrap();
    let after_consume: serde_json::Value = serde_json::from_str(&after_consume_json).unwrap();
    assert!(after_consume["restoredScrolls"][r3_notes.to_string()].is_null());
}

#[test]
fn android_workspace_onpause_guards_poison_recovery_load_error_and_camera_invalidation() {
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let wake = Arc::new(AtomicU64::new(0));

    // 1. Seed a 2-Locus workspace with scrolled-up Agent chat + scrolled Inbox list + camera_x = 0.0
    let mut rt1 =
        BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt1.expect_live_engines = false;
    let inbox_pid = rt1.state.loci[0].main.panels[0].0;
    let launch_chat = serde_json::json!({
        "type": "launchTemplate",
        "kind": "agent.session",
        "arg": "chat:chat-android-1",
        "destination": "NewLocus",
        "focusSidebar": false
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &launch_chat, None).unwrap();
    let chat_pid = rt1.state.loci[1].main.panels[0].0;
    let locus0_id = rt1.state.loci[0].id.0;
    let locus1_id = rt1.state.loci[1].id.0;

    let save_initial = serde_json::json!({
        "type": "saveWorkspaceState",
        "panelScrolls": {
            inbox_pid.to_string(): {
                "bodyYDp": 0.0,
                "bodyMeasured": false,
                "atBottom": null,
                "lists": {
                    "primary": {
                        "offsetYDp": 160.0,
                        "firstItemIndex": 9,
                        "firstItemOffsetDp": 14.0
                    }
                }
            },
            chat_pid.to_string(): {
                "bodyYDp": 240.0,
                "bodyMeasured": true,
                "atBottom": false,
                "lists": {}
            }
        },
        "locusCameraDp": {
            locus0_id.to_string(): 0.0,
            locus1_id.to_string(): 120.0
        },
        "editorCursors": {}
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &save_initial, None).unwrap();

    // 2. Cold start -> immediate `onPause` BEFORE hydration while Compose reports loading 0 / atBottom=true!
    //    Regression check (Codex P1-3): MUST NOT clobber pending bodyYDp=240, atBottom=false, or list idx=9!
    let mut rt2 =
        BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    let r2_inbox = rt2.state.loci[0].main.panels[0].0;
    let r2_chat = rt2.state.loci[1].main.panels[0].0;

    // Also verify `cameraXDp == 0.0` is preserved as `0.0` (NOT null)!
    let snap2_before: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt2, None).unwrap()).unwrap();
    assert_eq!(snap2_before["loci"][0]["cameraXDp"], 0.0);
    assert_eq!(snap2_before["loci"][1]["cameraXDp"], 120.0);

    // Queue a host effect and ensure `save_workspace_state` does NOT clear it (Claude P2-1)!
    rt2.host_effects.push(crate::dto::EffectDto {
        kind: "copy".into(),
        label: "copy".into(),
        text: Some("keep-me".into()),
        extra: None,
    });

    let loading_pause_scrolls: HashMap<String, crate::command::HostPanelScrollInput> = [
        (
            r2_inbox.to_string(),
            crate::command::HostPanelScrollInput {
                body_y_dp: 0.0,
                body_measured: false,
                at_bottom: None,
                lists: [(
                    "primary".to_string(),
                    crate::command::HostListScrollInput {
                        offset_y_dp: 0.0,
                        first_item_index: 0,
                        first_item_offset_dp: 0.0,
                    },
                )]
                .into_iter()
                .collect(),
            },
        ),
        (
            r2_chat.to_string(),
            crate::command::HostPanelScrollInput {
                body_y_dp: 0.0,
                body_measured: true,
                at_bottom: Some(true),
                lists: HashMap::new(),
            },
        ),
    ]
    .into_iter()
    .collect();
    let job = rt2
        .save_workspace_state(loading_pause_scrolls, HashMap::new(), HashMap::new())
        .expect("save job expected");
    superapp_storage::save_workspace_snapshot(&job.0, &job.1).unwrap();
    assert_eq!(
        rt2.host_effects.len(),
        1,
        "direct save_workspace_state must never clear queued host_effects"
    );

    // Reload after that pre-hydration `onPause`: saved reading positions must survive intact!
    let mut rt3 =
        BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt3.expect_live_engines = false;
    let r3_inbox = rt3.state.loci[0].main.panels[0].0;
    let r3_chat = rt3.state.loci[1].main.panels[0].0;
    assert_eq!(rt3.restored_scrolls[&superapp_core::PanelId(r3_chat)].body_y, 240.0);
    assert_eq!(
        rt3.restored_scrolls[&superapp_core::PanelId(r3_chat)].at_bottom,
        Some(false)
    );
    assert_eq!(
        rt3.restored_scrolls[&superapp_core::PanelId(r3_inbox)].lists[0]
            .1
            .first_item_index,
        9
    );

    // 3. Consume restored scroll on chat, then run normal `onPause` with live scroll 350.0.
    //    Regression check (Claude #4): `onPause` must NOT repopulate `restored_scrolls` for live panels!
    rt3.consume_restored_scroll(superapp_core::PanelId(r3_chat), true, None);
    let live_pause_scrolls: HashMap<String, crate::command::HostPanelScrollInput> = [(
        r3_chat.to_string(),
        crate::command::HostPanelScrollInput {
            body_y_dp: 350.0,
            body_measured: true,
            at_bottom: Some(false),
            lists: HashMap::new(),
        },
    )]
    .into_iter()
    .collect();
    let job3 = rt3
        .save_workspace_state(live_pause_scrolls, HashMap::new(), HashMap::new())
        .unwrap();
    superapp_storage::save_workspace_snapshot(&job3.0, &job3.1).unwrap();
    assert!(
        !rt3.restored_scrolls
            .contains_key(&superapp_core::PanelId(r3_chat)),
        "normal onPause must NOT repopulate restored_scrolls for consumed live panels"
    );
    // Activity recreation promotion DOES re-seed `restored_scrolls` from `last_saved_scrolls`!
    rt3.promote_last_saved_for_activity_recreation();
    assert_eq!(
        rt3.restored_scrolls[&superapp_core::PanelId(r3_chat)].body_y,
        350.0
    );

    // 4. Cover-screen navigation invalidates stale `cameraXDp` before unfolding (Claude P2-3)!
    let r3_l0_id = rt3.state.loci[0].id;
    assert!(rt3.restored_camera_x.contains_key(&r3_l0_id));
    rt3.state.open_child_from(
        superapp_core::PanelId(r3_inbox),
        superapp_core::NavTarget::new("mail.accounts", "all", "Accounts"),
        false,
    );
    let snap_after_nav: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt3, None).unwrap()).unwrap();
    assert!(
        snap_after_nav["loci"][0]["cameraXDp"].is_null(),
        "navigating panels must invalidate stale restored cameraXDp before unfold"
    );

    // 5. Poison recovery on production DB must NEVER reset to ShellState::demo() (Claude #2)!
    let poisoned_mutex = Mutex::new(rt3);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = poisoned_mutex.lock().unwrap();
        panic!("simulated runtime panic");
    }));
    let (recovered, err_msg) = crate::lock_runtime_with(&poisoned_mutex);
    assert!(err_msg.is_some());
    assert_eq!(
        recovered.state.loci.len(),
        2,
        "poison recovery must reload saved 2-locus workspace, NOT 3-locus ShellState::demo()"
    );
    assert!(
        recovered.state.store.threads.is_empty(),
        "poison recovery on production DB must NOT restore demo threads"
    );
    drop(recovered);

    // 6. Real SQLite/IO load failure disables workspace saves so corrupt/locked DB isn't clobbered (Claude #6)!
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_db = bad_dir.path().join("superapp.db");
    let sentinel_bytes = b"corrupt-or-locked-sentinel-bytes";
    std::fs::write(&bad_db, sentinel_bytes).unwrap();
    let mut rt_err =
        BridgeRuntime::fresh_for_android_dir(bad_dir.path().to_path_buf(), 1, Arc::clone(&wake));
    assert!(rt_err.workspace_save_disabled);
    assert!(rt_err.workspace_state_db.is_none());
    assert!(
        rt_err
            .save_workspace_state(HashMap::new(), HashMap::new(), HashMap::new())
            .is_none()
    );
    assert_eq!(std::fs::read(&bad_db).unwrap(), sentinel_bytes);
}

#[test]
fn android_recreation_camera_manual_pan_and_notes_list_editor_hydration_readiness() {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    let dir = tempfile::tempdir().unwrap();
    let wake = Arc::new(AtomicU64::new(0));

    // 1. Seed a workspace with camera=120, an unfiltered NotesList (scrolled to idx 7), and a NotesEditor (cursor 6..11).
    let mut rt1 =
        BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    rt1.expect_live_engines = false;
    let launch_nlist = serde_json::json!({
        "type": "launchTemplate",
        "kind": "notes.list",
        "arg": "active",
        "destination": "NewLocus",
        "focusSidebar": false
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &launch_nlist, None).unwrap();
    let nlist_pid = rt1.state.loci[1].main.panels[0].0;
    rt1.state.open_child_from(
        superapp_core::PanelId(nlist_pid),
        superapp_core::NavTarget::new("notes.editor", "note-r2", "Note"),
        false,
    );
    let ned_pid = rt1.state.loci[1].main.panels[1].0;
    let l1_id = rt1.state.loci[1].id.0;

    let save_cmd = serde_json::json!({
        "type": "saveWorkspaceState",
        "panelScrolls": {
            nlist_pid.to_string(): {
                "bodyYDp": 0.0,
                "bodyMeasured": false,
                "atBottom": null,
                "lists": {
                    "primary": {
                        "offsetYDp": 140.0,
                        "firstItemIndex": 7,
                        "firstItemOffsetDp": 12.0
                    }
                }
            }
        },
        "locusCameraDp": {
            l1_id.to_string(): 120.0
        },
        "editorCursors": {
            ned_pid.to_string(): [6, 11]
        }
    })
    .to_string();
    crate::dispatch_on_runtime(&mut rt1, &save_cmd, None).unwrap();

    // 2. Cold boot: verify initial camera=120, then user manually pans to 350 WITHOUT changing focus ->
    //    onPause save -> Activity recreation must emit cameraXDp=350 (NOT stale 120!).
    let mut rt2 =
        BridgeRuntime::fresh_for_android_dir(dir.path().to_path_buf(), 1, Arc::clone(&wake));
    let r2_l1_id = rt2.state.loci[1].id.0;
    let r2_nlist = rt2.state.loci[1].main.panels[0].0;
    let r2_ned = rt2.state.loci[1].main.panels[1].0;

    let snap_boot: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt2, None).unwrap()).unwrap();
    assert_eq!(snap_boot["loci"][1]["cameraXDp"], 120.0);

    let pan_cams: HashMap<String, f32> = [(r2_l1_id.to_string(), 350.0)].into_iter().collect();
    let _ = rt2.save_workspace_state(HashMap::new(), pan_cams, HashMap::new());
    rt2.promote_last_saved_for_activity_recreation();
    let snap_recreated: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt2, None).unwrap()).unwrap();
    assert_eq!(
        snap_recreated["loci"][1]["cameraXDp"], 350.0,
        "Activity recreation after manual pan must emit 350.0, not stale boot camera 120.0"
    );

    // 3. Entering Notes live mode before NotesEvent::Hydrated arrives MUST NOT mark unfiltered NotesList ready
    //    AND MUST NOT emit a non-zero restoredSelectionEpoch on the empty loading NotesEditor!
    rt2.state.enter_notes_live_mode();
    let snap_loading: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt2, None).unwrap()).unwrap();
    assert_eq!(
        snap_loading["restoredScrolls"][r2_nlist.to_string()]["contentReady"],
        false,
        "unfiltered NotesList must NOT be contentReady before apply_notes_hydration"
    );
    let loading_editor_brick = snap_loading["panels"][r2_ned.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "editor")
        .expect("loading NotesEditor emits editor brick");
    assert_eq!(loading_editor_brick["restoredSelectionEpoch"], 0);
    assert!(loading_editor_brick["restoredSelectionStart"].is_null());

    // 4. Real NotesHydration lands -> NotesList becomes contentReady=true AND NotesEditor emits epoch=1 + 6..11!
    let mut nh = superapp_core::NotesHydration::default();
    let body_str = "Hello world restored cursor!".to_string();
    let rec = superapp_core::NoteRecord {
        id: "note-r2".into(),
        title: "Round 2".into(),
        body: body_str.clone(),
        excerpt: "Hello world".into(),
        revision: superapp_core::compute_note_revision("note-r2", &body_str),
        created_ms: 1000,
        updated_ms: 1000,
        trashed_ms: None,
        deleted_ms: None,
        time_label: "10:00".into(),
    };
    nh.active_notes.push(rec.summary());
    nh.loaded_notes.insert("note-r2".into(), rec.clone());
    rt2.state.apply_notes_hydration(nh);
    rt2.state
        .apply_notes_loaded("note-r2", Some(rec), false, None, None);

    let snap_hydrated: serde_json::Value =
        serde_json::from_str(&crate::serialize_and_clear_pending(&mut rt2, None).unwrap()).unwrap();
    assert_eq!(
        snap_hydrated["restoredScrolls"][r2_nlist.to_string()]["contentReady"],
        true
    );
    let hydrated_editor_brick = snap_hydrated["panels"][r2_ned.to_string()]["bricks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "editor")
        .expect("hydrated NotesEditor emits editor brick");
    assert_eq!(hydrated_editor_brick["restoredSelectionEpoch"], 1);
    assert_eq!(hydrated_editor_brick["restoredSelectionStart"], 6);
    assert_eq!(hydrated_editor_brick["restoredSelectionEnd"], 11);
}
