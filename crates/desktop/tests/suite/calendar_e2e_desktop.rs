//! Layer 3 full-stack GPUI desktop integration tests for Calendar & Shared Accounts:
//! - Time-Grid -> Event Preview -> Universal `v` Video Join + `y` RSVP against `MockCalendarServer`
//! - 10,000-move pointer drag perf regression proving redraws trigger ONLY on 15-min snap transitions
//! - Draft -> Find a Time (multi-account FreeBusy fallback, unknown ≠ free) -> Use This Time -> Save
//! - Month -> Day Agenda -> Event navigation + shared `@tag` filter
//! - Agent `calendar.create_draft` CoreShell action + `calendar.commit_draft` BackgroundWorker

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use calendar_test_support::{MockCalendarServer, MockFreeBusyEntry};
use gpui::{Entity, Keystroke, TestAppContext, VisualTestContext};
use serde_json::json;
use superapp_accounts::{
    CredentialStore, GoogleTokenManager, MemoryCredentialStore, StoredSecret, db, union_scopes,
};
use superapp_calendar::{CalendarDb, CalendarEngine, CalendarSchedule, dates};
use superapp_core::{
    CalendarDraftLifecycle, Effect, PanelId, PanelKey, PanelState, RsvpStatus, ShellState,
    TrackCoverage,
};
use superapp_desktop::render_calendar::{
    CalendarInteractionState, CompletedGridDrag, GRID_HOUR_HEIGHT_PX,
};
use superapp_desktop::{
    CalendarRuntimeMode, MailRuntimeMode, RecordingOsHooks, ShellDeps, SuperappShell,
};
use tempfile::tempdir;

fn seed_account(
    db: &CalendarDb,
    creds: &Arc<dyn CredentialStore>,
    id: &str,
    email: &str,
    token: &str,
) {
    let scopes = union_scopes(true, true);
    db.with_conn(|conn| {
        db::upsert_google_account(
            conn,
            id,
            email,
            email,
            &format!("sub-{id}"),
            &scopes,
            true,
            true,
        )?;
        Ok(())
    })
    .unwrap();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    creds
        .set(
            id,
            &StoredSecret::GmailOAuth {
                client_id: "test-cid".into(),
                client_secret: None,
                access_token: token.into(),
                refresh_token: "test-rt".into(),
                expires_at_ms: now_ms + 3_600_000,
            },
        )
        .unwrap();
}

fn dispatch_key(cx: &mut VisualTestContext, key: &str) {
    cx.update(|window, cx| {
        let ks = Keystroke::parse(key).unwrap_or_else(|e| panic!("bad key `{key}`: {e}"));
        window.dispatch_keystroke(ks, cx);
    });
}

fn mount_calendar_shell(
    cx: &mut TestAppContext,
    cal_engine: Arc<CalendarEngine>,
    wake_rx: smol::channel::Receiver<()>,
    os_hooks: Arc<RecordingOsHooks>,
) -> (Entity<SuperappShell>, &mut VisualTestContext) {
    let mut state = ShellState::demo();
    state.launch_into_main(PanelKey::new("calendar.grid", "default"));
    let mut deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled).with_calendar_mode(
        CalendarRuntimeMode::Injected {
            engine: cal_engine,
            wake_rx: Some(wake_rx),
        },
    );
    deps.os_hooks = os_hooks;
    let (view, vcx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();
    (view, vcx)
}

#[test]
fn pointer_drag_10000_subpixel_moves_redraw_only_on_15min_snap_transitions() {
    let mut inter = CalendarInteractionState::default();
    let pid = PanelId(42);
    // Start drag-to-create at 09:00 (`y = 9 * 48 = 432px`), drag smoothly down to 11:00 (`528px`)
    // across 10,000 sub-pixel pointer moves!
    inter.begin_create(pid, 0, "2026-06-15".into(), 9 * 60);
    let y_start = 9.0 * GRID_HOUR_HEIGHT_PX;
    let y_end = 11.0 * GRID_HOUR_HEIGHT_PX;
    for i in 0..10_000 {
        let frac = (i as f32) / 9_999.0;
        let y = y_start + (y_end - y_start) * frac;
        let _ = inter.update_drag_pointer(0, "2026-06-15", y);
    }

    assert_eq!(inter.total_drag_moves, 10_000);
    // From 09:00 (min 30m -> 09:30) to 11:00 is ONLY 6 snapped 15-min transitions (09:45, 10:00,
    // 10:15, 10:30, 10:45, 11:00)! Never 10,000 redraws!
    assert!(
        inter.snap_transition_redraws <= 10,
        "10,000 sub-pixel moves must redraw ONLY on 15-min snap boundaries, got {} redraws",
        inter.snap_transition_redraws
    );
    assert!(inter.snap_transition_redraws >= 4);

    let done = inter.finish_drag().expect("completed drag");
    assert_eq!(
        done,
        CompletedGridDrag::Create {
            panel_id: pid,
            date: "2026-06-15".into(),
            start_min: 9 * 60,
            end_min: 11 * 60,
        }
    );

    // Click-vs-drag threshold + real bounds-relative coordinate mapping:
    // 1. Plain click (mouse down -> tiny 2px jitter -> mouse up) MUST return None (no reschedule)!
    inter.record_col_bounds(
        pid,
        0,
        gpui::Bounds::new(
            gpui::point(gpui::px(120.0), gpui::px(142.0)),
            gpui::size(gpui::px(180.0), gpui::px(GRID_HOUR_HEIGHT_PX * 24.0)),
        ),
    );
    let local_10am = inter.local_y_for_col(pid, 0, gpui::px(142.0 + 10.0 * GRID_HOUR_HEIGHT_PX));
    assert_eq!(CalendarInteractionState::snap_y_to_15min(local_10am), 10 * 60);
    inter.begin_move(
        pid,
        "ev-1".into(),
        0,
        "2026-06-15".into(),
        10 * 60,
        11 * 60,
        10 * 60,
        Some(local_10am),
    );
    assert!(!inter.update_drag_pointer(0, "2026-06-15", local_10am + 2.0));
    assert_eq!(
        inter.finish_drag(),
        None,
        "Plain click with <6px jitter MUST NOT emit CalendarGridDragReschedule!"
    );

    // 2. Real drag down by 1 hour from exact painted bounds -> reschedules to 11:00–12:00!
    inter.begin_move(
        pid,
        "ev-1".into(),
        0,
        "2026-06-15".into(),
        10 * 60,
        11 * 60,
        10 * 60,
        Some(local_10am),
    );
    let local_11am = inter.local_y_for_col(pid, 0, gpui::px(142.0 + 11.0 * GRID_HOUR_HEIGHT_PX));
    assert!(inter.update_drag_pointer(0, "2026-06-15", local_11am));
    assert_eq!(
        inter.finish_drag(),
        Some(CompletedGridDrag::Reschedule {
            panel_id: pid,
            event_id: "ev-1".into(),
            new_date: "2026-06-15".into(),
            new_start_min: 11 * 60,
            new_end_min: 12 * 60,
        })
    );
}

#[gpui::test]
fn find_a_time_last_15min_slot_in_wide_window_never_panics(cx: &mut TestAppContext) {
    // Repro for P0-1: window 07:00–22:00 (15h > 12.5h), duration 15m, selected 21:45
    // -> `1.0 - sel_left_pct = 15/900 = 0.01667 < 0.02`. Must render cleanly without panic!
    let mut state = ShellState::demo();
    state.launch_into_main(PanelKey::new("calendar.availability", "new"));
    let pid = state.focused_panel_id().unwrap();
    if let Some(panel) = state.panels.get_mut(&pid) {
        panel.state = PanelState::CalendarAvailability {
            draft_id: "demo-draft".into(),
            request_id: None,
            date: "2026-12-07".into(),
            window_start_min: 7 * 60,
            window_end_min: 22 * 60,
            duration_mins: 15,
            zone: "Europe/Berlin".into(),
            selected_start_min: 21 * 60 + 45,
        };
    }
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (_view, vcx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();
}

#[gpui::test]
fn calendar_draft_cmd_enter_saves_while_typing_title_and_cmd_backspace_discards(
    cx: &mut TestAppContext,
) {
    let mut state = ShellState::demo();
    state.launch_into_main(PanelKey::new("calendar.grid", "default"));
    let grid_pid = state.focused_panel_id().unwrap();
    let today = state.store.calendar.today_date.clone();
    assert!(state.calendar_grid_drag_create(grid_pid, &today, 14 * 60, 15 * 60));
    let draft_pid = state.focused_panel_id().unwrap();

    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (view, vcx) = cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_frame();

    // Type title into the open CalendarDraft and press Cmd+Enter (`⌘⏎`) to save!
    view.update(vcx, |shell, cx| {
        assert!(shell.set_form_field_for_test(draft_pid, "title", "Quick Coffee".into()));
        shell.focus_form_field_for_test(draft_pid, "title");
        cx.notify();
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("cmd-enter");
    vcx.simulate_frame();

    view.read_with(vcx, |shell, _| {
        assert!(
            shell
                .state()
                .store
                .calendar
                .events
                .iter()
                .any(|e| e.title == "Quick Coffee"),
            "Cmd+Enter while typing in CalendarDraft must save the event!"
        );
    });

    // Open a second draft and press Shift+Cmd+Backspace (`⇧⌘⌫`) to discard cleanly.
    view.update(vcx, |shell, cx| {
        assert!(shell
            .state_mut()
            .calendar_grid_drag_create(grid_pid, &today, 16 * 60, 16 * 60 + 30));
        shell.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("cmd-shift-backspace");
    vcx.simulate_frame();
    view.read_with(vcx, |shell, _| {
        assert!(
            shell.state().store.calendar.drafts.is_empty(),
            "Shift+Cmd+Backspace must discard the new draft!"
        );
    });
}

#[gpui::test]
fn calendar_desktop_e2e_grid_preview_video_join_rsvp_find_a_time_and_agent_draft(
    cx: &mut TestAppContext,
) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_account(&db, &creds, "gm:work", "me@work.com", "tok-work");
    server.register_account("tok-work", "me@work.com");
    server.add_calendar(
        "me@work.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "Europe/Berlin",
            "accessRole": "owner",
            "primary": true,
            "conferenceProperties": { "allowedConferenceSolutionTypes": ["hangoutsMeet"] }
        }),
    );
    server.add_event(
        "me@work.com",
        "primary",
        json!({
            "id": "ev-standup-1",
            "summary": "Platform Architecture Sync",
            "location": "https://zoom.us/j/555444333",
            "start": { "dateTime": "2026-06-15T10:00:00+02:00", "timeZone": "Europe/Berlin" },
            "end": { "dateTime": "2026-06-15T11:00:00+02:00", "timeZone": "Europe/Berlin" },
            "organizer": { "email": "lead@work.com", "displayName": "Lead" },
            "attendees": [
                { "email": "lead@work.com", "organizer": true, "responseStatus": "accepted" },
                { "email": "me@work.com", "self": true, "responseStatus": "needsAction" }
            ]
        }),
    );
    server.set_freebusy(
        "me@work.com",
        "primary",
        MockFreeBusyEntry {
            busy: vec![("2026-06-16T09:00:00Z".into(), "2026-06-16T10:00:00Z".into())],
            errors: vec![],
        },
    );
    server.set_freebusy(
        "me@work.com",
        "maya@work.com",
        MockFreeBusyEntry {
            busy: vec![("2026-06-16T11:00:00Z".into(), "2026-06-16T12:00:00Z".into())],
            errors: vec![],
        },
    );

    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(8);
    let tm = Arc::new(GoogleTokenManager::with_token_url(
        Arc::clone(&creds),
        server.oauth_token_url(),
    ));
    let cal_engine = Arc::new(
        CalendarEngine::start_with_test_harness(
            db_path.clone(),
            tm,
            server.calendar_api_base(),
            "Europe/Berlin".into(),
            CalendarSchedule::manual_test(),
            Arc::new(move || {
                let _ = wake_tx.try_send(());
            }),
        )
        .unwrap(),
    );
    let fixed_ms = dates::parse_user_datetime("2026-06-15T09:30:00+02:00", "Europe/Berlin")
        .unwrap()
        .timestamp_millis();
    cal_engine.set_fixed_now_ms(Some(fixed_ms));
    cal_engine.wait_idle(Duration::from_secs(5)).unwrap();

    let hooks = RecordingOsHooks::new();
    let (shell, vcx) = mount_calendar_shell(cx, Arc::clone(&cal_engine), wake_rx, Arc::clone(&hooks));
    vcx.run_until_parked();
    vcx.simulate_frame();

    // 1. Live hydration arrived on Time-Grid
    let (grid_pid, event_id) = shell.read_with(vcx, |s, _| {
        assert!(s.state().store.calendar.live_mode);
        let ev = s
            .state()
            .store
            .calendar
            .events
            .iter()
            .find(|e| e.remote_id == "ev-standup-1")
            .expect("hydrated standup event");
        (s.state().focused_panel_id().unwrap(), ev.id.clone())
    });

    // 2. Select event -> Preview (`calendar.event`) opens -> press `v` Join Call & `y` RSVP Yes!
    shell.update(vcx, |s, cx| {
        s.state_mut().calendar_grid_select_event(grid_pid, &event_id, false);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let preview_kind = shell.read_with(vcx, |s, _| {
        let ppid = s.state().preview_panel_id().expect("preview event panel");
        s.state().panels[&ppid].key.kind.clone()
    });
    assert_eq!(preview_kind, "calendar.event");

    // `v` Join Call opens Zoom URL cleanly via RecordingOsHooks!
    dispatch_key(vcx, "v");
    vcx.simulate_frame();
    assert_eq!(
        hooks.opened_urls.lock().unwrap().as_slice(),
        &["https://zoom.us/j/555444333"]
    );

    // `y` RSVP Yes queues CalendarRespond -> Google PATCH -> hydrates Accepted!
    dispatch_key(vcx, "y");
    cal_engine.wait_idle(Duration::from_secs(5)).unwrap();
    vcx.run_until_parked();
    vcx.simulate_frame();

    let rsvp_after = shell.read_with(vcx, |s, _| {
        s.state()
            .store
            .calendar
            .events
            .iter()
            .find(|e| e.id == event_id)
            .unwrap()
            .self_response
    });
    assert_eq!(rsvp_after, RsvpStatus::Accepted);

    // 3. Switch to Month (`shift-m`) -> select date -> Agenda (`a`) renders date section headers!
    dispatch_key(vcx, "shift-m");
    vcx.simulate_frame();
    assert!(shell.read_with(vcx, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        matches!(s.state().panels[&fid].state, PanelState::CalendarMonth { .. })
    }));
    dispatch_key(vcx, "a");
    vcx.simulate_frame();
    assert!(shell.read_with(vcx, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        matches!(s.state().panels[&fid].state, PanelState::CalendarAgenda { .. })
    }));

    // 4. Agent CoreShell `calendar.create_draft` -> persists draft -> Find a Time (multi-account
    //    FreeBusy + unknown guest) -> `calendar.commit_draft` creates event on mock Google server!
    let source_id = shell.read_with(vcx, |s, _| s.state().store.calendar.sources[0].id.clone());
    let draft_id = shell.update(vcx, |s, cx| {
        let _ = s.state_mut().execute_agent_core_action(
            "chat-1",
            "call-1".into(),
            "calendar.create_draft",
            &json!({
                "source_id": source_id,
                "title": "Agent Planned Review",
                "start": "2026-06-16T14:00",
                "end": "2026-06-16T14:30",
                "zone": "UTC",
                "guests": "maya@work.com, unknown@other.org",
                "meet": true,
                "notify": true
            })
            .to_string(),
        );
        // Simulate off-UI draft persistence that AgentEngine performs before resolving core_waiters.
        let mut cal_draft = None;
        for (_, eff) in s.state_mut().effects.drain_pending_with_ids() {
            if let Effect::AgentCoreActionResult {
                calendar_draft_to_persist: Some(d),
                ..
            } = eff
            {
                cal_draft = Some(*d);
            }
        }
        let d = cal_draft.expect("AgentCoreActionResult carries calendar_draft_to_persist");
        cal_engine.persist_draft_sync(&d).unwrap();
        s.notify_state_changed_now(cx);
        d.id
    });
    vcx.run_until_parked();
    vcx.simulate_frame();

    // Run Find a Time (`calendar.check_availability`) on that draft and verify unknown ≠ free!
    let avail_res = cal_engine
        .agent_check_availability(
            "gm:work".into(),
            draft_id.clone(),
            "2026-06-16".into(),
            8 * 60,
            18 * 60,
            30,
            "UTC".into(),
            vec!["maya@work.com".into(), "unknown@other.org".into()],
        )
        .unwrap();
    let avail_id = avail_res["availability_id"].as_str().unwrap().to_string();
    cal_engine.wait_idle(Duration::from_secs(5)).unwrap();
    vcx.run_until_parked();
    vcx.simulate_frame();

    shell.read_with(vcx, |s, _| {
        let rec = s
            .state()
            .store
            .calendar
            .availabilities
            .iter()
            .find(|a| a.id == avail_id)
            .expect("hydrated availability");
        assert_eq!(rec.tracks.len(), 3);
        assert_eq!(rec.tracks[1].coverage, TrackCoverage::Checked);
        assert_eq!(rec.tracks[2].coverage, TrackCoverage::Unknown);
    });

    // Commit draft via BackgroundWorker `agent_commit_draft`!
    let commit = cal_engine.agent_commit_draft(&draft_id, 1).unwrap();
    assert_eq!(commit["state"], "done");
    cal_engine.wait_idle(Duration::from_secs(5)).unwrap();
    vcx.run_until_parked();
    vcx.simulate_frame();

    shell.read_with(vcx, |s, _| {
        let created = s
            .state()
            .store
            .calendar
            .events
            .iter()
            .find(|e| e.title == "Agent Planned Review")
            .expect("created event hydrated into desktop UI");
        assert_eq!(created.video_provider.as_deref(), Some("Google Meet"));
        assert!(
            s.state()
                .store
                .calendar
                .drafts
                .iter()
                .all(|d| d.id != draft_id || d.lifecycle == CalendarDraftLifecycle::Saved)
        );
    });
}
