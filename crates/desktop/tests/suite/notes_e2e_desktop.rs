use std::time::{Duration, Instant};

use gpui::{TestAppContext, VisualTestContext, px, size};
use superapp_core::{
    Brick, EditorPresentation, GlobalAlertAction, PanelKey, PanelState, ShellState,
};
use superapp_desktop::{MailRuntimeMode, NotesRuntimeMode, ShellDeps, SuperappShell};
use superapp_notes::{NotesDb, NotesEngine, NotesEvent};

fn wait_until(
    vcx: &mut VisualTestContext,
    timeout: Duration,
    label: &str,
    mut cond: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        vcx.run_until_parked();
        vcx.simulate_frame();
        if cond(vcx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {label}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[gpui::test]
fn desktop_notes_live_typing_spans_undo_read_toggle_trash_undo_and_agent_refresh(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = superapp_storage::ensure_unified_db(dir.path()).expect("ensure unified db");

    let (ev_tx, ev_rx) = smol::channel::unbounded::<NotesEvent>();
    let engine = NotesEngine::start(db_path.clone(), move |ev| {
        let _ = ev_tx.try_send(ev);
    })
    .expect("start NotesEngine");

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_notes_mode(NotesRuntimeMode::Injected {
            engine: engine.clone(),
            event_rx: ev_rx,
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    // Wait for initial Notes hydration (switches store into live mode with 0 notes).
    wait_until(vcx, Duration::from_secs(5), "notes hydration", |vcx| {
        shell.read_with(vcx, |s, _| s.state().store.notes_live_mode)
    });

    // 1. Open `notes.list` and press `n` to create + auto-focus a new note editor.
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.list", "active"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    vcx.simulate_keystrokes("n");
    vcx.simulate_frame();

    let ed_pid = shell.read_with(vcx, |s, _| {
        let fid = s.state().focused_panel_id().expect("focused editor");
        assert!(
            matches!(s.state().panels[&fid].state, PanelState::NotesEditor { .. }),
            "pressing n in notes.list must focus NotesEditor"
        );
        assert_eq!(
            s.editing_panel(),
            Some(fid),
            "new NotesEditor must auto-activate typing without an extra click"
        );
        fid
    });

    // Note ID is immediately a real UUIDv7 (no pending-id rebind window); wait until created row lands.
    let note_id = shell.read_with(vcx, |s, _| match &s.state().panels[&ed_pid].state {
        PanelState::NotesEditor {
            note_id, loaded, ..
        } => {
            assert!(*loaded, "newly created note must start loaded and editable");
            assert!(
                !note_id.starts_with("pending-note-") && !note_id.starts_with("note-local-"),
                "live new note must have an immediate UUIDv7 id, got {note_id}"
            );
            note_id.clone()
        }
        _ => unreachable!(),
    });
    wait_until(vcx, Duration::from_secs(5), "note created in sqlite", |vcx| {
        let _ = vcx;
        NotesDb::open(&db_path)
            .ok()
            .and_then(|db| db.get_live_note(&note_id).ok().flatten())
            .is_some()
    });

    // 2. Type CommonMark source + Tab + Enter and verify live spans & Document presentation.
    vcx.simulate_keystrokes("# space S h i p enter enter * * B o l d * * space * i t * space ` c o d e ` enter tab i n d e n t");
    vcx.simulate_frame();

    let expected_body = "# Ship\n\n**Bold** *it* `code`\n\tindent";
    shell.read_with(vcx, |s, _| {
        let view = s.state().panel_view(ed_pid).expect("editor view");
        assert_eq!(view.title, "Ship");
        let (pres, content, spans) = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Editor {
                    presentation,
                    content,
                    style_spans,
                    ..
                } => Some((*presentation, content.clone(), style_spans.clone())),
                _ => None,
            })
            .expect("Brick::Editor");
        assert_eq!(pres, EditorPresentation::Document);
        assert_eq!(content, expected_body);
        assert!(spans.iter().any(|sp| sp.style.bold), "heading/bold span missing");
        assert!(spans.iter().any(|sp| sp.style.italic), "italic span missing");
        assert!(spans.iter().any(|sp| sp.style.dim), "code dim span missing");
    });

    // 3. Flush and verify autosave persisted to SQLite + FTS5.
    engine.flush_blocking(Duration::from_secs(3)).expect("flush after type");
    wait_until(vcx, Duration::from_secs(5), "note saved ack", |vcx| {
        shell.read_with(vcx, |s, _| match &s.state().panels[&ed_pid].state {
            PanelState::NotesEditor {
                dirty,
                save_seq,
                acked_seq,
                ..
            } => !*dirty && *acked_seq >= *save_seq,
            _ => false,
        })
    });
    {
        let db = NotesDb::open(&db_path).expect("open NotesDb");
        let saved = db.get_live_note(&note_id).expect("get_live_note").expect("row exists");
        assert_eq!(saved.title, "Ship");
        assert_eq!(saved.body, expected_body);
        let hits = db
            .search_notes(superapp_core::NotesScope::Active, "indent")
            .expect("fts search");
        assert_eq!(hits, vec![note_id.clone()]);
    }

    // 4. Local Cmd+Z undo & Cmd+Shift+Z redo (Enter forces an undo boundary before `\tindent`).
    vcx.simulate_keystrokes("cmd-z");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        let txt = s.state().panels[&ed_pid].editor_text().unwrap();
        assert_ne!(txt, expected_body, "Cmd+Z must undo recent typing burst");
    });
    vcx.simulate_keystrokes("cmd-shift-z");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        let txt = s.state().panels[&ed_pid].editor_text().unwrap();
        assert_eq!(txt, expected_body, "Cmd+Shift+Z must redo back to full text");
    });
    engine.flush_blocking(Duration::from_secs(3)).expect("flush after redo");

    // 5. Cmd+E switches to Read (`Brick::RichDocument`), clearing `editing_panel`; Cmd+E again switches back to Source & restores typing.
    vcx.simulate_keystrokes("cmd-e");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.editing_panel(), None, "Read mode must blur editor");
        let view = s.state().panel_view(ed_pid).unwrap();
        assert!(
            view.document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::RichDocument(_))),
            "Read mode must render Brick::RichDocument"
        );
    });

    vcx.simulate_keystrokes("cmd-e");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.editing_panel(),
            Some(ed_pid),
            "Cmd+E from Read mode must restore Source typing immediately"
        );
    });

    // 6. Cmd+Left leaves active NotesEditor typing and moves focus back to parent notes.list;
    //    bare Right does NOT navigate panels; Cmd+Right returns to NotesEditor & restores typing!
    vcx.simulate_keystrokes("cmd-left");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_ne!(
            s.state().focused_panel_id(),
            Some(ed_pid),
            "Cmd+Left inside active text input must navigate to parent panel"
        );
        assert_eq!(s.editing_panel(), None);
    });
    let list_pid_after_cmd_left =
        shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    vcx.simulate_keystrokes("right");
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().focused_panel_id()),
        Some(list_pid_after_cmd_left),
        "bare Right arrow must not navigate between panels"
    );
    vcx.simulate_keystrokes("cmd-right");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.state().focused_panel_id(),
            Some(ed_pid),
            "Cmd+Right must move back to child NotesEditor"
        );
        assert_eq!(s.editing_panel(), Some(ed_pid));
    });

    // 7. Esc once collapses selection if selected; Esc again drops to panel-command mode.
    vcx.simulate_keystrokes("cmd-a escape");
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.editing_panel()),
        Some(ed_pid),
        "first Esc with active selection must collapse selection without leaving editor"
    );
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.editing_panel()),
        None,
        "second Esc must exit typing mode"
    );

    // 7. External Agent `notes.update` live-refreshes open editor AND preserves local Cmd+Z!
    let rev = {
        let db = NotesDb::open(&db_path).expect("open db");
        db.get_live_note(&note_id).unwrap().unwrap().revision
    };
    let agent_body = "# Ship v2\n\nUpdated by Agent cleanly.";
    let outcome = smol::block_on(engine.execute_agent_tool(
        "notes.update".into(),
        serde_json::json!({
            "id": note_id,
            "body": agent_body,
            "revision": rev
        }),
        None,
    ));
    assert!(outcome.ok, "agent notes.update failed: {}", outcome.output_json);

    wait_until(vcx, Duration::from_secs(5), "external note refresh", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panels[&ed_pid].editor_text() == Some(agent_body)
        })
    });

    // Pressing Cmd+Z reverts the Agent's edit cleanly!
    vcx.simulate_keystrokes("cmd-z");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.state().panels[&ed_pid].editor_text(),
            Some(expected_body),
            "Cmd+Z must locally undo an external Agent edit"
        );
    });
    engine.flush_blocking(Duration::from_secs(3)).expect("flush after agent undo");

    // 8. Bare Backspace must NEVER accidentally trash a note; Shift+Cmd+Backspace (`⇧⌘⌫`) trashes
    //    it cleanly -> Bottom Bar `[Undo]` alert -> restore!
    vcx.simulate_keystrokes("backspace");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert!(
            s.state().global_alerts.is_empty(),
            "bare Backspace must NEVER trash a note"
        );
    });
    vcx.simulate_keystrokes("cmd-shift-backspace");
    vcx.simulate_frame();
    let undo_alert_id = shell.read_with(vcx, |s, _| {
        s.state()
            .global_alerts
            .iter()
            .find_map(|a| match &a.action {
                GlobalAlertAction::RestoreTrashedNotes { note_ids }
                    if note_ids.contains(&note_id) =>
                {
                    Some(a.id)
                }
                _ => None,
            })
            .expect("Trashing note must push RestoreTrashedNotes Bottom Bar Undo alert")
    });

    // Wait for DB trash write, then trigger Bottom Bar `[Undo]`.
    wait_until(vcx, Duration::from_secs(5), "note trashed in db", |vcx| {
        let _ = vcx;
        let db = NotesDb::open(&db_path).unwrap();
        db.get_live_note(&note_id)
            .unwrap()
            .and_then(|n| n.trashed_ms)
            .is_some()
    });

    shell.update(vcx, |s, cx| {
        s.state_mut().trigger_global_alert(undo_alert_id);
        s.notify_state_changed_now(cx);
    });
    wait_until(vcx, Duration::from_secs(5), "note restored via undo alert", |vcx| {
        let _ = vcx;
        let db = NotesDb::open(&db_path).unwrap();
        db.get_live_note(&note_id)
            .unwrap()
            .is_some_and(|n| n.trashed_ms.is_none())
    });

    // 9. Trash again (`cmd-backspace`), switch list to Trash (`g`), two-step Delete Forever -> scrubbed tombstone hidden from guarded RO!
    vcx.simulate_keystrokes("cmd-backspace");
    vcx.simulate_frame();
    wait_until(vcx, Duration::from_secs(5), "note re-trashed in db", |vcx| {
        let _ = vcx;
        let db = NotesDb::open(&db_path).unwrap();
        db.get_live_note(&note_id)
            .unwrap()
            .and_then(|n| n.trashed_ms)
            .is_some()
    });
    vcx.simulate_keystrokes("g");
    vcx.simulate_frame();
    // Arm & confirm 2-step permanent delete via `cmd-backspace` twice in Trash view.
    vcx.simulate_keystrokes("cmd-backspace");
    vcx.simulate_frame();
    vcx.simulate_keystrokes("cmd-backspace");
    vcx.simulate_frame();
    wait_until(vcx, Duration::from_secs(5), "note permanently deleted", |vcx| {
        let _ = vcx;
        let db = NotesDb::open(&db_path).unwrap();
        db.get_live_note(&note_id).unwrap().is_none()
    });
    // Guarded RO connection (used by Agents & SQL Explorer) must not see the tombstoned note!
    {
        let out = superapp_storage::execute_readonly_sql(
            &db_path,
            "SELECT id FROM notes",
            &[],
            &superapp_storage::ReadOnlyQueryOpts::default(),
        )
        .expect("execute_readonly_sql");
        assert!(
            out.rows.is_empty(),
            "tombstoned note must be invisible to execute_readonly_sql, got {:?}",
            out.rows
        );
    }

    engine.shutdown_blocking(Duration::from_secs(3)).expect("shutdown cleanly");
}

#[gpui::test]
fn desktop_notes_long_document_caret_autoscroll(cx: &mut TestAppContext) {
    let mut state = ShellState::demo();
    let long_body = (0..70)
        .map(|i| format!("Line {i:02} — **bold** notes autoscroll test paragraph."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let id = "note-autoscroll-1".to_string();
    let rev = superapp_core::compute_note_revision(&id, &long_body);
    state.store.notes = superapp_core::NotesHydration {
        active_notes: vec![superapp_core::NoteSummary {
            id: id.clone(),
            title: "Line 00".into(),
            excerpt: "autoscroll".into(),
            revision: rev.clone(),
            body_bytes: long_body.len(),
            created_ms: 1_730_000_000_000,
            updated_ms: 1_730_000_000_000,
            trashed_ms: None,
            time_label: "10:00".into(),
        }],
        trashed_notes: Vec::new(),
        loaded_notes: std::collections::HashMap::from([(
            id.clone(),
            superapp_core::NoteRecord {
                id: id.clone(),
                title: "Line 00".into(),
                excerpt: "autoscroll".into(),
                body: long_body,
                revision: rev,
                created_ms: 1_730_000_000_000,
                updated_ms: 1_730_000_000_000,
                trashed_ms: None,
                deleted_ms: None,
                time_label: "10:00".into(),
            },
        )]),
    };

    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1280.0), px(460.0)));
    vcx.simulate_frame();

    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.editor", id));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let ed_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    // Move to top (`Home`), confirm scroll near 0, then jump to bottom (`End`) & type.
    vcx.simulate_keystrokes("home");
    vcx.simulate_frame();
    vcx.simulate_frame();
    let (y_top, max_h) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(ed_pid));
    assert!(max_h > 200.0, "long note must overflow vertically; got max_h={max_h}");
    assert!(y_top.abs() < 20.0, "Home must keep viewport near top; got y_top={y_top}");

    vcx.simulate_keystrokes("end enter x");
    vcx.simulate_frame();
    vcx.simulate_frame();
    let (y_bottom, _) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(ed_pid));
    assert!(
        y_bottom < -150.0,
        "typing at end of long note must auto-scroll caret into view; got y_bottom={y_bottom}"
    );
}

#[gpui::test]
fn desktop_notes_p0_p1_safety_invariants(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = superapp_storage::ensure_unified_db(dir.path()).expect("ensure unified db");

    // Pre-seed two notes in SQLite before the shell boots.
    let (note_a, note_b) = {
        let db = NotesDb::open(&db_path).expect("open db");
        let a = db
            .create_note("# Sacred Note A\n\nDo not lose this body.")
            .expect("create a");
        let b = db
            .create_note("# Sacred Note B\n\nSecond note body.")
            .expect("create b");
        (a, b)
    };

    let (ev_tx, ev_rx) = smol::channel::unbounded::<NotesEvent>();
    let engine = NotesEngine::start(db_path.clone(), move |ev| {
        let _ = ev_tx.try_send(ev);
    })
    .expect("start NotesEngine");

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_notes_mode(NotesRuntimeMode::Injected {
            engine: engine.clone(),
            event_rx: ev_rx,
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    // Wait for initial hydration of Note A and Note B.
    wait_until(vcx, Duration::from_secs(5), "hydrated seeded notes", |vcx| {
        shell.read_with(vcx, |s, _| s.state().store.notes.active_notes.len() == 2)
    });

    // --- P0-1: Opening an unloaded existing note starts read-only until NoteLoaded ---
    let ed_a = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.editor", &note_a.id));
        let pid = s.state().focused_panel_id().unwrap();
        // Before NotesEvent::NoteLoaded arrives, panel MUST be unloaded & NOT editable!
        assert!(
            !s.state().panels[&pid].is_editable(),
            "unloaded NotesEditor must not be editable before NoteLoaded"
        );
        // Attempting to edit while unloaded must be rejected (zero clobber!).
        assert!(
            !s.state_mut()
                .edit_note_text_with_cursor(pid, "CLOBBER".into(), 7, 7, 1_000, false),
            "edits while unloaded must be rejected"
        );
        s.notify_state_changed_now(cx);
        pid
    });

    // Wait for lazy NoteLoaded -> body arrives intact & editor auto-activates.
    wait_until(vcx, Duration::from_secs(5), "note A loaded", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panels[&ed_a].is_editable()
                && s.state().panels[&ed_a].editor_text() == Some(note_a.body.as_str())
        })
    });

    // --- P0-2: Close note A -> external DB update -> reopen reloads fresh DB body ---
    shell.update(vcx, |s, cx| {
        s.state_mut().close_panel(ed_a);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let updated_a_body = "# Sacred Note A\n\nUpdated remotely while closed!";
    {
        let db = NotesDb::open(&db_path).expect("open db");
        db.update_note_cas(&note_a.id, updated_a_body, &note_a.revision)
            .expect("external update");
    }
    let ed_a2 = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.editor", &note_a.id));
        let pid = s.state().focused_panel_id().unwrap();
        s.notify_state_changed_now(cx);
        pid
    });
    wait_until(vcx, Duration::from_secs(5), "reopened note A fresh body", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panels[&ed_a2].editor_text() == Some(updated_a_body)
        })
    });

    // --- P1-5: Immediate Create + type + close before Created persists early text ---
    let early_id = shell.update(vcx, |s, cx| {
        let pid = s.state_mut().launch_new_note(false, true);
        let nid = match &s.state().panels[&pid].state {
            PanelState::NotesEditor { note_id, .. } => note_id.clone(),
            _ => unreachable!(),
        };
        assert!(s.state_mut().edit_note_text_with_cursor(
            pid,
            "# Early Typing\n\nSaved even if closed immediately".into(),
            49,
            49,
            2_000,
            false,
        ));
        s.state_mut().close_panel(pid);
        s.notify_state_changed_now(cx);
        nid
    });
    engine.flush_blocking(Duration::from_secs(3)).expect("flush early note");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        let saved = db
            .get_live_note(&early_id)
            .expect("query")
            .expect("early-closed created note must persist");
        assert_eq!(
            saved.body,
            "# Early Typing\n\nSaved even if closed immediately"
        );
    }

    // --- Codex P1-1: Reopening early-closed note after delayed Created/Hydrated/Saved reloads true body ---
    wait_until(vcx, Duration::from_secs(5), "early note hydrated", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state()
                .store
                .notes
                .active_notes
                .iter()
                .any(|n| n.id == early_id)
        })
    });
    let reopen_early = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.editor", &early_id));
        let pid = s.state().focused_panel_id().unwrap();
        s.notify_state_changed_now(cx);
        pid
    });
    wait_until(vcx, Duration::from_secs(5), "reopened early note has saved body", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panels[&reopen_early].editor_text()
                == Some("# Early Typing\n\nSaved even if closed immediately")
        })
    });

    // --- Codex P1-2: Duplicate editor opened while peer has unsaved typing uses committed CAS base ---
    let peer2 = shell.update(vcx, |s, cx| {
        assert!(s.state_mut().edit_note_text_with_cursor(
            reopen_early,
            "# Peer 1 Uncommitted".into(),
            20,
            20,
            3_000,
            false,
        ));
        // Open a second editor for the exact same note BEFORE debounce commits!
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.editor", &early_id));
        let p2 = s.state().focused_panel_id().unwrap();
        assert_eq!(
            s.state().panels[&p2].editor_text(),
            Some("# Peer 1 Uncommitted"),
            "second peer editor must inherit uncommitted peer buffer immediately"
        );
        assert!(s.state_mut().edit_note_text_with_cursor(
            p2,
            "# Peer 2 Followup".into(),
            17,
            17,
            3_100,
            false,
        ));
        s.notify_state_changed_now(cx);
        p2
    });
    engine.flush_blocking(Duration::from_secs(3)).expect("peer 2 edit must commit without CAS error");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        assert_eq!(
            db.get_live_note(&early_id).unwrap().unwrap().body,
            "# Peer 2 Followup"
        );
    }

    // --- Claude P1-A: CAS conflict offers Overwrite Remote recovery and never dead-ends ---
    wait_until(vcx, Duration::from_secs(5), "peer 2 acked", |vcx| {
        shell.read_with(vcx, |s, _| match &s.state().panels[&peer2].state {
            PanelState::NotesEditor { dirty, .. } => !*dirty,
            _ => false,
        })
    });
    {
        let db = NotesDb::open(&db_path).expect("open db");
        let cur = db.get_live_note(&early_id).unwrap().unwrap();
        db.update_note_cas(&early_id, "# External Peer Version", &cur.revision)
            .expect("external peer edit");
    }
    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().edit_note_text_with_cursor(
            peer2,
            "# My Conflicting Local Edit".into(),
            27,
            27,
            4_000,
            false,
        ));
        s.notify_state_changed_now(cx);
    });
    engine
        .flush_blocking(Duration::from_secs(3))
        .expect("global explicit flush must not be poisoned by an unresolved UI conflict");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        assert_eq!(
            db.get_live_note(&early_id).unwrap().unwrap().body,
            "# External Peer Version",
            "stale CAS save must NOT clobber remote peer version"
        );
    }
    wait_until(vcx, Duration::from_secs(5), "conflict recovery actions armed", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panel_view(peer2).is_some_and(|v| {
                v.actions.iter().any(|a| a.id == "notes.conflict_keep_mine")
                    && v.actions
                        .iter()
                        .any(|a| a.id == "notes.conflict_take_remote")
            })
        })
    });
    // Trigger Overwrite Remote -> rebases onto live revision and commits cleanly!
    shell.update(vcx, |s, cx| {
        s.state_mut().run_panel_action(peer2, "notes.conflict_keep_mine");
        s.notify_state_changed_now(cx);
    });
    engine.flush_blocking(Duration::from_secs(3)).expect("conflict keep_mine flush");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        assert_eq!(
            db.get_live_note(&early_id).unwrap().unwrap().body,
            "# My Conflicting Local Edit"
        );
    }

    // --- Round-3 durability E2E: conflict detected -> post-conflict typing -> Cmd+Q / shutdown rescues latest! ---
    wait_until(vcx, Duration::from_secs(5), "peer 2 acked post-overwrite", |vcx| {
        shell.read_with(vcx, |s, _| match &s.state().panels[&peer2].state {
            PanelState::NotesEditor { dirty, .. } => !*dirty,
            _ => false,
        })
    });
    {
        let db = NotesDb::open(&db_path).expect("open db");
        let cur = db.get_live_note(&early_id).unwrap().unwrap();
        db.update_note_cas(&early_id, "# Remote Winner V3", &cur.revision)
            .expect("external peer edit v3");
    }
    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().edit_note_text_with_cursor(
            peer2,
            "# First Conflicting Draft".into(),
            25,
            25,
            5_000,
            false,
        ));
        s.notify_state_changed_now(cx);
    });
    engine
        .flush_blocking(Duration::from_secs(3))
        .expect("global explicit flush must not be poisoned by conflict");
    wait_until(vcx, Duration::from_secs(5), "conflict banner active before post-conflict typing", |vcx| {
        shell.read_with(vcx, |s, _| {
            s.state().panel_view(peer2).is_some_and(|v| {
                v.actions.iter().any(|a| a.id == "notes.conflict_keep_mine")
            })
        })
    });
    // Type additional words AFTER the conflict banner is up, then close panel -> conflict copy
    // must contain the post-conflict typing!
    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().edit_note_text_with_cursor(
            peer2,
            "# First Conflicting Draft + Post-Conflict Words".into(),
            47,
            47,
            5_200,
            false,
        ));
        s.state_mut().close_panel(reopen_early);
        s.state_mut().close_panel(peer2);
        s.notify_state_changed_now(cx);
    });
    engine
        .flush_blocking(Duration::from_secs(3))
        .expect("close rescue must commit conflict copy");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        let hyd = db.hydrate(&[]).unwrap();
        assert!(
            hyd.active_notes.iter().any(|n| {
                db.get_live_note(&n.id)
                    .unwrap()
                    .is_some_and(|r| r.body.contains("Post-Conflict Words"))
            }),
            "closing conflicted editor must persist post-conflict typing into conflict copy"
        );
    }

    // --- P1-3: Target-bound 2-step Delete Forever resets when cursor moves in Trash ---
    {
        let db = NotesDb::open(&db_path).expect("open db");
        db.trash_notes(&[note_a.id.clone(), note_b.id.clone()])
            .expect("trash both");
    }
    engine.hydrate(Vec::new());
    wait_until(vcx, Duration::from_secs(5), "two trashed notes hydrated", |vcx| {
        shell.read_with(vcx, |s, _| s.state().store.notes.trashed_notes.len() == 2)
    });
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("notes.list", "trash"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Bare Backspace must NOT arm/delete; Cmd+Backspace arms Delete Forever on row 0, then moving
    // cursor `j` to row 1 and pressing `cmd-backspace` once must ONLY arm row 1 (never delete)!
    vcx.simulate_keystrokes("backspace backspace cmd-backspace j cmd-backspace");
    vcx.simulate_frame();
    engine.flush_blocking(Duration::from_secs(2)).expect("flush after delete arm");
    {
        let db = NotesDb::open(&db_path).expect("open db");
        assert!(
            db.get_live_note(&note_a.id).unwrap().is_some(),
            "Note A must NOT be deleted after cursor moved"
        );
        assert!(
            db.get_live_note(&note_b.id).unwrap().is_some(),
            "Note B must NOT be deleted on first backspace after cursor moved"
        );
    }

    engine.shutdown_blocking(Duration::from_secs(3)).expect("shutdown cleanly");
}
