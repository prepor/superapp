//! Headless JNI bridge tests verifying wire compatibility, snapshot invariants,
//! filter lifecycle, relocation/closing, effect draining, and mutex poison recovery.

use std::sync::Mutex;

use superapp_core::ShellState;

use crate::{
    AppSnapshot, BrickDto, BridgeRuntime, CoreCommand, LaunchDestination, OverlayTarget,
    RelocateDestination, apply_command, build_snapshot, lock_runtime_with,
    serialize_and_clear_pending,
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
        },
    );
    apply_command(
        &mut rt.state,
        CoreCommand::ToggleListMark {
            panel_id: inbox_id,
            row_key: "thr-101".into(),
        },
    );
    let serialized = serialize_and_clear_pending(&mut rt, None).unwrap();
    assert!(serialized.contains("thr-101"));

    // Clearing filter must clear text AND blur filter_focused
    apply_command(&mut rt.state, CoreCommand::ClearListFilter { panel_id: inbox_id });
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
}

#[test]
fn preview_filter_action_focuses_preview_and_blurs_previous_filter() {
    let mut state = ShellState::demo();
    // Locus 3 has Files (/superapp) -> crates/ (preview), both ListViews!
    state.switch_locus_index(2);
    let root_id = state.loci[2].main.panels[0].0;
    let preview_id = state.loci[2].main.panels[1].0;

    apply_command(
        &mut state,
        CoreCommand::FocusListFilter {
            panel_id: root_id,
            focused: true,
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
        r#"{"type":"insertListTag","panelId":1,"tag":"@starred"}"#,
        r#"{"type":"applyAutocomplete","panelId":1,"index":0}"#,
        r#"{"type":"clearListFilter","panelId":1}"#,
        r#"{"type":"clearListMarks","panelId":1}"#,
        r#"{"type":"runPanelAction","panelId":1,"actionId":"inbox.batch_star"}"#,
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
        r#"{"type":"launchTemplate","kind":"notes.index","arg":"all","destination":"Sidebar","focusSidebar":false}"#,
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
    state.switch_locus_index(1);
    let note_pid = state.focused_panel_id().unwrap().0;

    apply_command(
        &mut state,
        CoreCommand::EditPanelText {
            panel_id: note_pid,
            text: "Updated via atomic IME edit".into(),
        },
    );
    assert_eq!(
        state.panels[&superapp_core::PanelId(note_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    apply_command(&mut state, CoreCommand::LocalUndoPanel { panel_id: note_pid });
    assert_ne!(
        state.panels[&superapp_core::PanelId(note_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    apply_command(&mut state, CoreCommand::LocalRedoPanel { panel_id: note_pid });
    assert_eq!(
        state.panels[&superapp_core::PanelId(note_pid)].editor_text(),
        Some("Updated via atomic IME edit")
    );

    // Park template in Sidebar without switching focus
    let before_focused = state.focused_panel_id();
    apply_command(
        &mut state,
        CoreCommand::LaunchTemplate {
            kind: "contacts.list".into(),
            arg: "all".into(),
            destination: LaunchDestination::Sidebar,
            focus_sidebar: false,
        },
    );
    assert_eq!(state.focused_panel_id(), before_focused);

    // Relocate into NewLocus
    let loci_before = state.loci.len();
    apply_command(
        &mut state,
        CoreCommand::RelocatePanel {
            panel_id: note_pid,
            destination: RelocateDestination::NewLocus,
            target_locus_id: None,
        },
    );
    assert_eq!(state.loci.len(), loci_before + 1);
}
