//! Layer 2 full-stack backend integration tests for `superapp-calendar` against
//! `calendar-test-support` mock Google Calendar v3 HTTP server.

use std::sync::Arc;
use std::time::Duration;

use calendar_test_support::{MockCalendarServer, MockFreeBusyEntry};
use chrono::{DateTime, Utc};
use serde_json::json;
use superapp_accounts::{
    CredentialStore, GoogleTokenManager, MemoryCredentialStore, StoredSecret, union_scopes,
};
use superapp_calendar::{CalendarDb, CalendarEngine, CalendarSchedule};
use superapp_core::calendar_model::{
    CalendarDraftForm, CalendarDraftLifecycle, RecurrenceScope, RsvpStatus, TrackCoverage,
};
use superapp_core::effects::Effect;
use tempfile::tempdir;

fn seed_google_account(
    db: &CalendarDb,
    creds: &Arc<dyn CredentialStore>,
    id: &str,
    email: &str,
    access_token: &str,
) {
    let scopes = union_scopes(true, true);
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO accounts (
                id, provider, email, display_name, google_sub, granted_scopes,
                mail_enabled, calendar_enabled
             ) VALUES (?1, 'gmail', ?2, ?2, ?3, ?4, 1, 1)",
            rusqlite::params![id, email, format!("sub-{id}"), scopes],
        )?;
        Ok(())
    })
    .unwrap();
    creds
        .set(
            id,
            &StoredSecret::GmailOAuth {
                client_id: "test-cid".into(),
                client_secret: None,
                access_token: access_token.into(),
                refresh_token: "test-rt".into(),
                expires_at_ms: Utc::now().timestamp_millis() + 3_600_000,
            },
        )
        .unwrap();
}

fn build_engine(
    db_path: std::path::PathBuf,
    creds: Arc<dyn CredentialStore>,
    server: &MockCalendarServer,
    fixed_now_rfc3339: &str,
) -> CalendarEngine {
    let tm = Arc::new(GoogleTokenManager::with_token_url(
        creds,
        server.oauth_token_url(),
    ));
    let eng = CalendarEngine::start_with_test_harness(
        db_path,
        tm,
        server.calendar_api_base(),
        "Europe/Berlin".into(),
        CalendarSchedule::manual_test(),
        Arc::new(|| {}),
    )
    .unwrap();
    let fixed_ms = DateTime::parse_from_rfc3339(fixed_now_rfc3339)
        .unwrap()
        .timestamp_millis();
    eng.set_fixed_now_ms(Some(fixed_ms));
    eng
}

#[test]
fn paginated_sync_preserves_cache_on_mid_page_failure_and_recovers_on_429_403() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.set_page_size(2);
    server.add_calendar(
        "work@co.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "Europe/Berlin",
            "accessRole": "owner",
            "primary": true,
            "conferenceProperties": { "allowedConferenceSolutionTypes": ["hangoutsMeet"] }
        }),
    );

    for i in 1..=5 {
        server.add_event(
            "work@co.com",
            "primary",
            json!({
                "id": format!("ev-{i}"),
                "summary": format!("Sprint Block {i}"),
                "start": { "dateTime": format!("2026-06-15T{:02}:00:00Z", 7 + i), "timeZone": "Europe/Berlin" },
                "end": { "dateTime": format!("2026-06-15T{:02}:30:00Z", 7 + i), "timeZone": "Europe/Berlin" },
                "location": if i == 1 { "https://zoom.us/j/111222333" } else { "Room A" }
            }),
        );
    }

    // Inject both 429 and 403 userRateLimitExceeded before first sync.
    server.inject_rate_limit_429_once("/calendarList", 1);
    server.inject_rate_limit_403_once("/events");

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let snap = eng.hydrate_now().unwrap();
    assert_eq!(snap.events.len(), 5);
    let ev1 = snap.events.iter().find(|e| e.remote_id == "ev-1").unwrap();
    assert_eq!(ev1.video_provider.as_deref(), Some("Zoom"));
    assert_eq!(ev1.video_url.as_deref(), Some("https://zoom.us/j/111222333"));

    // Now fail page 1 mid-pagination: atomic replacement MUST NOT delete our 5 cached events!
    server.fail_events_page_once("primary", 1, 500);
    eng.flush_sync_now();
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let snap_after_fail = eng.hydrate_now().unwrap();
    assert_eq!(
        snap_after_fail.events.len(),
        5,
        "mid-page failure must leave previously cached events completely intact"
    );
    assert!(snap_after_fail.sources[0].last_error.is_some());
}

#[test]
fn idempotent_create_recovers_post_commit_timeout_via_409_without_duplicate_and_adds_meet() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "Europe/Berlin",
            "accessRole": "owner",
            "primary": true,
            "conferenceProperties": { "allowedConferenceSolutionTypes": ["hangoutsMeet"] }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let source_id = eng.hydrate_now().unwrap().sources[0].id.clone();

    // Simulate network drop AFTER Google already persisted the event!
    server.fail_after_create_once();

    let form = CalendarDraftForm {
        title: "Design Critique".into(),
        source_id,
        all_day: false,
        start: "2026-06-16T10:00".into(),
        end: "2026-06-16T11:00".into(),
        zone: "Europe/Berlin".into(),
        guests: "maya@co.com, ?dan@co.com".into(),
        location: "Studio".into(),
        notes: "Bring slides".into(),
        meet: true,
        notify: true,
        ..CalendarDraftForm::default()
    };

    let first = eng.agent_create_event(form).unwrap();
    let op_id = first["op_id"].as_str().unwrap().to_string();
    assert_eq!(first["state"], "failed");
    assert_eq!(server.events_for("work@co.com", "primary").len(), 1);

    // Retry the exact pending op: server returns 409 on same base32hex ID -> engine recovers via GET!
    let retried = eng.agent_retry_op(&op_id).unwrap();
    assert_eq!(retried["state"], "done");
    assert_eq!(
        server.events_for("work@co.com", "primary").len(),
        1,
        "idempotent retry MUST NOT create a duplicate event"
    );

    let snap = eng.hydrate_now().unwrap();
    let created = snap
        .events
        .iter()
        .find(|e| e.title == "Design Critique")
        .unwrap();
    assert_eq!(created.video_provider.as_deref(), Some("Google Meet"));
    assert!(
        created
            .video_url
            .as_deref()
            .unwrap()
            .starts_with("https://meet.google.com/")
    );
}

#[test]
fn etag_412_conflict_refreshes_cache_blocks_blind_retry_and_patch_preserves_unexposed_fields() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "Europe/Berlin",
            "accessRole": "owner",
            "primary": true
        }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "ev-patch-1",
            "summary": "Original Title",
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T11:00:00Z", "timeZone": "UTC" },
            "extendedProperties": { "private": { "crmDealId": "deal-99" } }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let ev = eng.hydrate_now().unwrap().events[0].clone();
    let old_etag = ev.etag.clone();

    // 1. Clean PATCH preserves unexposed extendedProperties on server.
    let res = eng
        .agent_update_event(
            &ev.id,
            &old_etag,
            RecurrenceScope::This,
            false,
            json!({ "title": "Updated Title" }),
        )
        .unwrap();
    assert_eq!(res["state"], "done");
    let srv_ev = &server.events_for("work@co.com", "primary")[0];
    assert_eq!(srv_ev["summary"], "Updated Title");
    assert_eq!(srv_ev["extendedProperties"]["private"]["crmDealId"], "deal-99");

    // 2. Concurrent remote edit changes server ETag while client still holds stale `old_etag`.
    server.replace_event(
        "work@co.com",
        "primary",
        "ev-patch-1",
        json!({
            "id": "ev-patch-1",
            "summary": "Server Concurrent Edit",
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T11:00:00Z", "timeZone": "UTC" }
        }),
    );

    // Create a local edit draft carrying the stale ETag and commit it.
    let mut draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-conflict-1".into(),
        event_id: Some(ev.id.clone()),
        revision: 1,
        form: CalendarDraftForm {
            title: "Stale Local Edit".into(),
            source_id: ev.source_id.clone(),
            start: "2026-06-15T10:00".into(),
            end: "2026-06-15T11:00".into(),
            zone: "UTC".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: old_etag,
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.persist_draft_sync(&draft).unwrap();
    let commit = eng.agent_commit_draft(&draft.id, 1).unwrap();
    assert_eq!(commit["state"], "conflict");

    // Cache MUST already reflect the latest server event title, and draft MUST be in Conflict state
    // WITH the fresh server ETag recorded so Rebase & Edit succeeds on the next save!
    let snap = eng.hydrate_now().unwrap();
    assert_eq!(snap.events[0].title, "Server Concurrent Edit");
    let conflicted_draft = snap.drafts.iter().find(|d| d.id == draft.id).unwrap();
    assert_eq!(conflicted_draft.lifecycle, CalendarDraftLifecycle::Conflict);
    assert_eq!(
        conflicted_draft.conflict_remote_etag.as_deref(),
        Some(snap.events[0].etag.as_str())
    );
    // Blind retry on conflict op MUST be rejected!
    assert!(eng.agent_retry_op(commit["op_id"].as_str().unwrap()).is_err());

    // Strict revision CAS: saving stale rev 1 after rev 2 MUST be rejected!
    draft.revision = 2;
    draft.form.title = "Newer Revision 2".into();
    eng.persist_draft_sync(&draft).unwrap();
    let mut stale_draft = draft.clone();
    stale_draft.revision = 1;
    stale_draft.form.title = "Stale Revision 1".into();
    assert!(eng.persist_draft_sync(&stale_draft).is_err());
    let persisted = eng.hydrate_now().unwrap();
    assert_eq!(
        persisted
            .drafts
            .iter()
            .find(|d| d.id == draft.id)
            .unwrap()
            .form
            .title,
        "Newer Revision 2"
    );
}

#[test]
fn recurring_following_split_partial_retry_and_rdate_rejection() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "UTC",
            "accessRole": "owner",
            "primary": true
        }),
    );

    // Master + instance for clean weekly series.
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-weekly",
            "summary": "Weekly Sync",
            "start": { "dateTime": "2026-06-08T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-08T10:30:00Z", "timeZone": "UTC" },
            "recurrence": ["RRULE:FREQ=WEEKLY"]
        }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-weekly_20260615T100000Z",
            "recurringEventId": "master-weekly",
            "summary": "Weekly Sync",
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T10:30:00Z", "timeZone": "UTC" }
        }),
    );

    // Complex RDATE series that must be rejected cleanly.
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-rdate",
            "summary": "Complex Series",
            "start": { "dateTime": "2026-06-08T12:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-08T12:30:00Z", "timeZone": "UTC" },
            "recurrence": ["RRULE:FREQ=WEEKLY", "RDATE:20260618T120000Z"]
        }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-rdate_20260615T120000Z",
            "recurringEventId": "master-rdate",
            "summary": "Complex Series",
            "start": { "dateTime": "2026-06-15T12:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T12:30:00Z", "timeZone": "UTC" }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let snap = eng.hydrate_now().unwrap();
    let inst = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-weekly_20260615T100000Z")
        .unwrap();

    // Fail Step 2 (create replacement series) AFTER Step 1 (master truncate) succeeds!
    server.fail_before_create_once();
    let first = eng
        .agent_update_event(
            &inst.id,
            &inst.etag,
            RecurrenceScope::Following,
            false,
            json!({
                "title": "Weekly Sync (New Time)",
                "start": "2026-06-15T11:00",
                "end": "2026-06-15T11:30",
                "zone": "UTC"
            }),
        )
        .unwrap();
    assert_eq!(first["state"], "failed");
    let op_id = first["op_id"].as_str().unwrap().to_string();

    // Verify Step 1 truncated master at the ORIGINAL 10:00 boundary (`UNTIL=20260615T095959Z`),
    // NOT the newly edited 11:00 start!
    let master_after_step1 = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "master-weekly")
        .unwrap();
    assert!(
        master_after_step1["recurrence"][0]
            .as_str()
            .unwrap()
            .contains("UNTIL=20260615T095959Z"),
        "expected UNTIL at original 10:00 - 1s, got {:?}",
        master_after_step1["recurrence"]
    );

    // Retry completes Step 2 without re-truncating master or duplicating the split series!
    server.clear_requests();
    let second = eng.agent_retry_op(&op_id).unwrap();
    assert_eq!(second["state"], "done");
    let patch_count = server
        .requests()
        .iter()
        .filter(|r| r.method == "PATCH")
        .count();
    assert_eq!(patch_count, 0, "Step 1 must not re-run after partial failure");

    // Complex RDATE split must fail cleanly with Open in Google guidance.
    let rdate_inst = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-rdate_20260615T120000Z")
        .unwrap();
    let rdate_res = eng
        .agent_update_event(
            &rdate_inst.id,
            &rdate_inst.etag,
            RecurrenceScope::Following,
            false,
            json!({ "title": "Nope" }),
        )
        .unwrap();
    assert_eq!(rdate_res["state"], "failed");
    assert!(
        rdate_res["error"]
            .as_str()
            .unwrap()
            .contains("Open in Google")
    );
}

#[test]
fn multi_account_freebusy_fallback_unknown_not_free_and_lazy_hover_details() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:personal", "me@gmail.com", "tok-personal");
    seed_google_account(&db, &creds, "gm:work", "me@work.com", "tok-work");
    server.register_account("tok-personal", "me@gmail.com");
    server.register_account("tok-work", "me@work.com");

    server.add_calendar(
        "me@gmail.com",
        json!({ "id": "primary", "summary": "Personal", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    server.add_calendar(
        "me@work.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );

    // Personal account knows own primary busy block, does NOT see work colleague `maya@work.com`.
    server.set_freebusy(
        "me@gmail.com",
        "primary",
        MockFreeBusyEntry {
            busy: vec![("2026-06-16T09:00:00Z".into(), "2026-06-16T10:00:00Z".into())],
            errors: vec![],
        },
    );
    server.add_event(
        "me@gmail.com",
        "primary",
        json!({
            "id": "dentist-1",
            "summary": "Dentist",
            "location": "Mitte Clinic",
            "start": { "dateTime": "2026-06-16T09:00:00Z" },
            "end": { "dateTime": "2026-06-16T10:00:00Z" }
        }),
    );

    // Work account knows own primary AND sees `maya@work.com`, while `external@other.org` is unknown to BOTH accounts!
    server.set_freebusy(
        "me@work.com",
        "primary",
        MockFreeBusyEntry {
            busy: vec![],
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
    server.add_event(
        "me@work.com",
        "maya@work.com",
        json!({
            "id": "maya-standup",
            "summary": "Maya Design Sync",
            "location": "Room 3",
            "start": { "dateTime": "2026-06-16T11:00:00Z" },
            "end": { "dateTime": "2026-06-16T12:00:00Z" }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    // Hide Personal calendar locally to prove `visible = 0` NEVER excludes own calendars from FreeBusy!
    let personal_src_id = eng
        .hydrate_now()
        .unwrap()
        .sources
        .iter()
        .find(|s| s.account_id == "gm:personal")
        .unwrap()
        .id
        .clone();
    eng.enqueue_effect(
        None,
        Effect::CalendarSetSourceVisible {
            source_id: personal_src_id,
            visible: false,
        },
    );
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    // Query starting on Personal account for Maya (work colleague) + external@other.org (unknown).
    let res = eng
        .agent_check_availability(
            "gm:personal".into(),
            "draft-1".into(),
            "2026-06-16".into(),
            8 * 60,
            18 * 60,
            30,
            "UTC".into(),
            vec!["maya@work.com".into(), "external@other.org".into()],
        )
        .unwrap();

    let snap = eng.hydrate_now().unwrap();
    let avail = snap
        .availabilities
        .iter()
        .find(|a| a.id == res["availability_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(avail.tracks.len(), 3);

    // 1. `You` track includes Personal busy block even though hidden, enriched with hover details!
    let you = &avail.tracks[0];
    assert_eq!(you.coverage, TrackCoverage::Checked);
    assert_eq!(you.busy.len(), 1);
    assert_eq!(you.busy[0].title, "Dentist");
    assert_eq!(you.busy[0].location, "Mitte Clinic");

    // 2. Maya fell back automatically to Work account and got enriched hover title!
    let maya = &avail.tracks[1];
    assert_eq!(maya.coverage, TrackCoverage::Checked);
    assert!(maya.detail.contains("me@work.com"));
    assert_eq!(maya.busy[0].title, "Maya Design Sync");

    // 3. External guest stays Unknown (never silently free!) with tried accounts listed.
    let ext = &avail.tracks[2];
    assert_eq!(ext.coverage, TrackCoverage::Unknown);
    assert!(ext.detail.contains("me@gmail.com"));
    assert!(ext.detail.contains("me@work.com"));
}

#[test]
fn rsvp_updates_own_attendee_and_auto_retries_on_412() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "me@work.com", "tok-work");
    server.register_account("tok-work", "me@work.com");
    server.add_calendar(
        "me@work.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    server.add_event(
        "me@work.com",
        "primary",
        json!({
            "id": "invite-1",
            "summary": "Partner Review",
            "start": { "dateTime": "2026-06-16T14:00:00Z" },
            "end": { "dateTime": "2026-06-16T15:00:00Z" },
            "organizer": { "email": "boss@work.com", "displayName": "Boss" },
            "attendees": [
                { "email": "boss@work.com", "organizer": true, "responseStatus": "accepted" },
                { "email": "me@work.com", "self": true, "responseStatus": "needsAction" }
            ]
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let ev = eng.hydrate_now().unwrap().events[0].clone();
    assert_eq!(ev.self_response, RsvpStatus::NeedsAction);

    // Bump server ETag right before RSVP to prove RSVP auto-refetches fresh attendees and retries!
    server.replace_event(
        "me@work.com",
        "primary",
        "invite-1",
        json!({
            "id": "invite-1",
            "summary": "Partner Review",
            "start": { "dateTime": "2026-06-16T14:00:00Z" },
            "end": { "dateTime": "2026-06-16T15:00:00Z" },
            "organizer": { "email": "boss@work.com", "displayName": "Boss" },
            "attendees": [
                { "email": "boss@work.com", "organizer": true, "responseStatus": "accepted" },
                { "email": "me@work.com", "self": true, "responseStatus": "needsAction" },
                { "email": "newguest@work.com", "responseStatus": "needsAction" }
            ]
        }),
    );

    let res = eng.agent_respond(&ev.id, RsvpStatus::Accepted).unwrap();
    assert_eq!(res["state"], "done");

    let snap = eng.hydrate_now().unwrap();
    assert_eq!(snap.events[0].self_response, RsvpStatus::Accepted);
    assert_eq!(
        snap.events[0].attendees.len(),
        3,
        "RSVP retry must preserve newly added server attendees"
    );
}

#[test]
fn sparse_following_split_preserves_fields_adjusts_count_and_all_preserves_master_dtstart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({
            "id": "primary",
            "summary": "Work",
            "timeZone": "America/New_York",
            "accessRole": "owner",
            "primary": true
        }),
    );

    // 1. Finite COUNT=10 weekly series starting 2026-06-01; split at occurrence #6 (2026-07-06)
    //    with a SPARSE title-only PATCH!
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-count",
            "summary": "Board Checkin",
            "location": "Conference Room A",
            "description": "<p><b>Important HTML</b> agenda</p>",
            "attendees": [{ "email": "cfo@co.com", "responseStatus": "accepted" }],
            "start": { "dateTime": "2026-06-01T09:00:00-04:00", "timeZone": "America/New_York" },
            "end": { "dateTime": "2026-06-01T10:00:00-04:00", "timeZone": "America/New_York" },
            "recurrence": ["RRULE:FREQ=WEEKLY;COUNT=10"]
        }),
    );
    for (i, day) in [
        "2026-06-01",
        "2026-06-08",
        "2026-06-15",
        "2026-06-22",
        "2026-06-29",
        "2026-07-06",
    ]
    .iter()
    .enumerate()
    {
        server.add_event(
            "work@co.com",
            "primary",
            json!({
                "id": format!("master-count_occ{}", i + 1),
                "recurringEventId": "master-count",
                "summary": "Board Checkin",
                "location": "Conference Room A",
                "description": "<p><b>Important HTML</b> agenda</p>",
                "attendees": [{ "email": "cfo@co.com", "responseStatus": "accepted" }],
                "start": { "dateTime": format!("{day}T09:00:00-04:00"), "timeZone": "America/New_York" },
                "end": { "dateTime": format!("{day}T10:00:00-04:00"), "timeZone": "America/New_York" },
                "originalStartTime": { "dateTime": format!("{day}T09:00:00-04:00"), "timeZone": "America/New_York" }
            }),
        );
    }

    // 2. Separate NY event edited while display_zone is Europe/Berlin (verifies TZ & HTML fidelity!).
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "ny-html-ev",
            "summary": "NY Client Call",
            "description": "<p>See <a href=\"https://example.com\">deck</a></p>",
            "start": { "dateTime": "2026-06-15T09:00:00-04:00", "timeZone": "America/New_York" },
            "end": { "dateTime": "2026-06-15T10:00:00-04:00", "timeZone": "America/New_York" }
        }),
    );

    let tm = Arc::new(GoogleTokenManager::with_token_url(
        creds,
        server.oauth_token_url(),
    ));
    let eng = CalendarEngine::start_with_test_harness(
        db_path,
        tm,
        server.calendar_api_base(),
        "Europe/Berlin".into(),
        CalendarSchedule::manual_test(),
        Arc::new(|| {}),
    )
    .unwrap();
    eng.set_fixed_now_ms(Some(
        DateTime::parse_from_rfc3339("2026-06-15T08:00:00Z")
            .unwrap()
            .timestamp_millis(),
    ));
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let snap = eng.hydrate_now().unwrap();

    // Verify sparse `following` split at occurrence #6 (July 6):
    let occ6 = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-count_occ6")
        .unwrap();
    let split_res = eng
        .agent_update_event(
            &occ6.id,
            &occ6.etag,
            RecurrenceScope::Following,
            false,
            json!({ "title": "Board Checkin v2" }),
        )
        .unwrap();
    assert_eq!(split_res["state"], "done", "split failed: {split_res:?}");
    let split_id = split_res["result"]["split_event_id"].as_str().unwrap();
    let replacement = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == split_id)
        .expect("replacement series created on server");
    assert_eq!(replacement["summary"], "Board Checkin v2");
    assert_eq!(replacement["location"], "Conference Room A");
    assert_eq!(replacement["description"], "<p><b>Important HTML</b> agenda</p>");
    assert_eq!(replacement["attendees"][0]["email"], "cfo@co.com");
    assert_eq!(
        replacement["recurrence"][0].as_str().unwrap(),
        "RRULE:FREQ=WEEKLY;COUNT=5",
        "finite COUNT=10 split at occ #6 must leave COUNT=5!"
    );

    // Verify `All`-series title-only edit from occ #3 preserves master DTSTART (June 1, NOT June 15)!
    let occ3 = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-count_occ3")
        .unwrap();
    let mut all_form = CalendarDraftForm::from_event(occ3);
    all_form.title = "Board Checkin Renamed".into();
    all_form.scope = RecurrenceScope::All;
    let all_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-all-series".into(),
        event_id: Some(occ3.id.clone()),
        revision: 1,
        form: all_form,
        initial_notes: occ3.description_plain.clone(),
        initial_form: None,
        client_event_id: None,
        base_etag: occ3.etag.clone(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: true,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.persist_draft_sync(&all_draft).unwrap();
    let all_commit = eng.agent_commit_draft(&all_draft.id, 1).unwrap();
    assert_eq!(all_commit["state"], "done", "all edit failed: {all_commit:?}");
    let master_after_all = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "master-count")
        .unwrap();
    assert_eq!(master_after_all["summary"], "Board Checkin Renamed");
    assert!(
        master_after_all["start"]["dateTime"]
            .as_str()
            .unwrap()
            .starts_with("2026-06-01T09:00:00"),
        "All edit must preserve master DTSTART 2026-06-01, got {:?}",
        master_after_all["start"]
    );

    // Verify cross-TZ edit (`America/New_York` event while `display_zone = Europe/Berlin`) keeps
    // exact UTC instant (13:00Z = 09:00 EDT) AND preserves HTML description!
    let ny_ev = snap
        .events
        .iter()
        .find(|e| e.remote_id == "ny-html-ev")
        .unwrap();
    assert_eq!(ny_ev.event_start_iso, "2026-06-15T09:00");
    assert_eq!(ny_ev.start_min, 15 * 60);
    let mut ny_form = CalendarDraftForm::from_event(ny_ev);
    ny_form.title = "NY Client Call (Renamed)".into();
    let ny_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-ny-tz".into(),
        event_id: Some(ny_ev.id.clone()),
        revision: 1,
        form: ny_form,
        initial_notes: ny_ev.description_plain.clone(),
        initial_form: None,
        client_event_id: None,
        base_etag: ny_ev.etag.clone(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.persist_draft_sync(&ny_draft).unwrap();
    let ny_commit = eng.agent_commit_draft(&ny_draft.id, 1).unwrap();
    assert_eq!(ny_commit["state"], "done");
    let ny_after = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "ny-html-ev")
        .unwrap();
    assert_eq!(ny_after["start"]["dateTime"], "2026-06-15T09:00:00-04:00");
    assert_eq!(ny_after["start"]["timeZone"], "America/New_York");
    assert_eq!(
        ny_after["description"],
        "<p>See <a href=\"https://example.com\">deck</a></p>",
        "Unchanged notes must NEVER clobber Google's HTML description!"
    );

    // Verify empty etag on agent_update_event / agent_delete_event is strictly rejected!
    assert!(
        eng.agent_update_event(
            &ny_ev.id,
            "",
            RecurrenceScope::This,
            false,
            json!({ "title": "Missing ETag" })
        )
        .is_err()
    );
    assert!(
        eng.agent_delete_event(&ny_ev.id, "", RecurrenceScope::This, false)
            .is_err()
    );
}

#[test]
fn conflict_recovery_refreshes_base_raw_json_and_preserves_rsvps_and_server_guests() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "rsvp-ev-1",
            "summary": "Design Review",
            "location": "Room 1",
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T11:00:00Z", "timeZone": "UTC" },
            "attendees": [
                { "email": "work@co.com", "organizer": true, "self": true, "responseStatus": "accepted" },
                { "email": "alice@example.com", "responseStatus": "needsAction" }
            ]
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let snap = eng.hydrate_now().unwrap();
    let ev = snap
        .events
        .iter()
        .find(|e| e.remote_id == "rsvp-ev-1")
        .unwrap()
        .clone();
    let orig_form = CalendarDraftForm::from_event(&ev);
    let mut edited_form = orig_form.clone();
    edited_form.title = "Design Review (Updated Title)".into();

    let mut draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-rsvp-rebase".into(),
        event_id: Some(ev.id.clone()),
        revision: 1,
        form: edited_form,
        initial_notes: ev.description_plain.clone(),
        initial_form: Some(Box::new(orig_form.clone())),
        client_event_id: None,
        base_etag: ev.etag.clone(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.persist_draft_sync(&draft).unwrap();

    // Concurrent server mutation: Alice accepts the invite AND organizer adds Bob + changes location!
    server.replace_event(
        "work@co.com",
        "primary",
        "rsvp-ev-1",
        json!({
            "id": "rsvp-ev-1",
            "summary": "Design Review",
            "location": "Room 4B",
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T11:00:00Z", "timeZone": "UTC" },
            "attendees": [
                { "email": "work@co.com", "organizer": true, "self": true, "responseStatus": "accepted" },
                { "email": "alice@example.com", "responseStatus": "accepted" },
                { "email": "bob@example.com", "responseStatus": "needsAction" }
            ]
        }),
    );

    let first = eng.agent_commit_draft(&draft.id, 1).unwrap();
    assert_eq!(first["state"], "conflict");

    // Rebase & Edit onto the cached latest server event (simulating UI `cal_draft.dismiss_error`)
    // AND ALSO add Carol as a new guest to verify `base_raw_json` refresh preserves Alice's `accepted`!
    let snap2 = eng.hydrate_now().unwrap();
    let latest_ev = snap2
        .events
        .iter()
        .find(|e| e.remote_id == "rsvp-ev-1")
        .unwrap();
    let server_form = CalendarDraftForm::from_event(latest_ev);
    let rebased = draft.form.rebase_onto_server(&orig_form, &server_form);
    assert_eq!(rebased.title, "Design Review (Updated Title)");
    assert_eq!(rebased.location, "Room 4B");
    assert!(rebased.guests.contains("bob@example.com"));

    draft.form = rebased;
    draft.form.guests.push_str(", carol@example.com");
    draft.initial_form = Some(Box::new(server_form));
    draft.initial_notes = latest_ev.description_plain.clone();
    draft.base_etag = latest_ev.etag.clone();
    draft.conflict_remote_etag = None;
    draft.lifecycle = CalendarDraftLifecycle::Draft;
    draft.revision = 2;
    eng.persist_draft_sync(&draft).unwrap();

    let second = eng.agent_commit_draft(&draft.id, 2).unwrap();
    assert_eq!(second["state"], "done", "rebased commit failed: {second:?}");

    let srv_ev = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "rsvp-ev-1")
        .unwrap();
    assert_eq!(srv_ev["summary"], "Design Review (Updated Title)");
    assert_eq!(srv_ev["location"], "Room 4B");
    let atts = srv_ev["attendees"].as_array().unwrap();
    let alice = atts
        .iter()
        .find(|a| a["email"] == "alice@example.com")
        .expect("alice kept");
    assert_eq!(
        alice["responseStatus"], "accepted",
        "Rebase & Edit must NEVER revert Alice's RSVP!"
    );
    assert!(
        atts.iter().any(|a| a["email"] == "bob@example.com"),
        "Server-added guest Bob must be preserved!"
    );
    assert!(
        atts.iter().any(|a| a["email"] == "carol@example.com"),
        "Newly added guest Carol must be present!"
    );
}

#[test]
fn following_split_validates_recurrence_before_step1_and_recovers_step1_response_loss() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-step1",
            "summary": "Weekly Eng",
            "start": { "dateTime": "2026-06-08T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-08T10:30:00Z", "timeZone": "UTC" },
            "recurrence": ["RRULE:FREQ=WEEKLY"]
        }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-step1_20260615T100000Z",
            "recurringEventId": "master-step1",
            "summary": "Weekly Eng",
            "originalStartTime": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T10:30:00Z", "timeZone": "UTC" }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let snap = eng.hydrate_now().unwrap();
    let inst = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-step1_20260615T100000Z")
        .unwrap();

    // 1. Invalid caller RRULE MUST fail locally BEFORE touching the master!
    server.clear_requests();
    let bogus = eng.agent_update_event(
        &inst.id,
        &inst.etag,
        RecurrenceScope::Following,
        false,
        json!({ "recurrence": "RRULE:FREQ=BOGUS" }),
    );
    assert!(bogus.is_err(), "Malformed RRULE must be rejected upfront");
    assert_eq!(
        server.requests().iter().filter(|r| r.method == "PATCH").count(),
        0,
        "Master must NOT be patched when recurrence validation fails"
    );

    // 2. Simulate Step-1 response loss (server applies truncate PATCH, then returns 502):
    server.clear_requests();
    server.fail_after_patch_once();
    let lost = eng
        .agent_update_event(
            &inst.id,
            &inst.etag,
            RecurrenceScope::Following,
            false,
            json!({ "title": "Weekly Eng (Split Recovered)" }),
        )
        .unwrap();
    assert_eq!(lost["state"], "failed");
    let op_id = lost["op_id"].as_str().unwrap().to_string();

    // Confirm Step 1 actually mutated master on Google despite the 502!
    let master_mid = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "master-step1")
        .unwrap();
    assert!(
        master_mid["recurrence"][0]
            .as_str()
            .unwrap()
            .contains("UNTIL=20260615T095959Z")
    );

    // Retry MUST reconcile via `split_prepared`, recognize master is already truncated,
    // skip Step 1 PATCH, and create the replacement series in Step 2!
    server.clear_requests();
    let recovered = eng.agent_retry_op(&op_id).unwrap();
    assert_eq!(
        recovered["state"], "done",
        "Step-1 response loss recovery failed: {recovered:?}"
    );
    assert_eq!(
        server.requests().iter().filter(|r| r.method == "PATCH").count(),
        0,
        "Retry must recognize master was already truncated and skip re-patching"
    );
    assert!(
        server
            .events_for("work@co.com", "primary")
            .iter()
            .any(|e| e["summary"] == "Weekly Eng (Split Recovered)"),
        "Replacement series must be created on recovery"
    );
}

#[test]
fn following_split_count_accounts_for_cancelled_slots_and_preserves_conference_data() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );

    // Weekly COUNT=10 series WITH existing Google Meet conferenceData on master.
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-c10",
            "summary": "Weekly Standup",
            "start": { "dateTime": "2026-06-01T09:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-01T09:30:00Z", "timeZone": "UTC" },
            "recurrence": ["RRULE:FREQ=WEEKLY;COUNT=10"],
            "conferenceData": {
                "conferenceId": "keep-meet-1",
                "entryPoints": [{
                    "entryPointType": "video",
                    "uri": "https://meet.google.com/keep-meet-1"
                }],
                "conferenceSolution": { "name": "Google Meet" }
            }
        }),
    );
    // 6 occurrences (#1..#6), where occurrence #2 (2026-06-08) is CANCELLED!
    let dates = [
        ("2026-06-01", "20260601", false),
        ("2026-06-08", "20260608", true),
        ("2026-06-15", "20260615", false),
        ("2026-06-22", "20260622", false),
        ("2026-06-29", "20260629", false),
        ("2026-07-06", "20260706", false),
    ];
    for (d, compact, cancelled) in dates {
        if cancelled {
            server.add_event(
                "work@co.com",
                "primary",
                json!({
                    "id": format!("master-c10_{compact}T090000Z"),
                    "recurringEventId": "master-c10",
                    "status": "cancelled",
                    "originalStartTime": { "dateTime": format!("{d}T09:00:00Z"), "timeZone": "UTC" }
                }),
            );
        } else {
            server.add_event(
                "work@co.com",
                "primary",
                json!({
                    "id": format!("master-c10_{compact}T090000Z"),
                    "recurringEventId": "master-c10",
                    "summary": "Weekly Standup",
                    "originalStartTime": { "dateTime": format!("{d}T09:00:00Z"), "timeZone": "UTC" },
                    "start": { "dateTime": format!("{d}T09:00:00Z"), "timeZone": "UTC" },
                    "end": { "dateTime": format!("{d}T09:30:00Z"), "timeZone": "UTC" }
                }),
            );
        }
    }

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let snap = eng.hydrate_now().unwrap();
    let occ6 = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-c10_20260706T090000Z")
        .unwrap();

    // Split at occurrence #6 with `meet = false`:
    // - Prior slots #1..#5 include cancelled #2 => remaining COUNT MUST be 5 (NOT 6!).
    // - Master's `conferenceData` MUST be preserved via `conferenceDataVersion=1`!
    let split = eng
        .agent_update_event(
            &occ6.id,
            &occ6.etag,
            RecurrenceScope::Following,
            false,
            json!({ "title": "Weekly Standup (Part 2)" }),
        )
        .unwrap();
    assert_eq!(split["state"], "done", "split failed: {split:?}");

    let repl = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["summary"] == "Weekly Standup (Part 2)")
        .expect("replacement created");
    assert_eq!(
        repl["recurrence"][0].as_str().unwrap(),
        "RRULE:FREQ=WEEKLY;COUNT=5",
        "Cancelled occurrence #2 must count toward prior slots (10 - 5 = 5)"
    );
    assert_eq!(
        repl["conferenceData"]["entryPoints"][0]["uri"].as_str(),
        Some("https://meet.google.com/keep-meet-1"),
        "Preserved master conferenceData must survive POST with conferenceDataVersion=1"
    );
}

#[test]
fn atomic_commit_prevents_duplicate_ops_and_running_retry_cannot_double_run() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = Arc::new(CalendarDb::open(&db_path).unwrap());
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    let sources = db
        .upsert_sources_for_account(
            "gm:work",
            &[superapp_calendar::provider::ProviderCalendar {
                remote_id: "primary".into(),
                title: "Work".into(),
                time_zone: "UTC".into(),
                access_role: superapp_core::calendar_model::CalendarAccessRole::Owner,
                is_primary: true,
                supports_meet: true,
            }],
            1000,
        )
        .unwrap();

    let draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-atomic-1".into(),
        event_id: None,
        revision: 1,
        form: CalendarDraftForm {
            title: "Atomic Create".into(),
            source_id: sources[0].id.clone(),
            start: "2026-06-16T10:00".into(),
            end: "2026-06-16T11:00".into(),
            zone: "UTC".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    db.save_draft(&draft).unwrap();

    // Two concurrent threads attempt `begin_draft_commit_tx` simultaneously on the same draft!
    let db1 = Arc::clone(&db);
    let db2 = Arc::clone(&db);
    let run_commit = |d: Arc<CalendarDb>| {
        std::thread::spawn(move || {
            d.begin_draft_commit_tx("draft-atomic-1", 1, None, None, |dr, _, _, _| {
                let cid = dr
                    .client_event_id
                    .clone()
                    .unwrap_or_else(superapp_calendar::dates::generate_google_base32hex_id);
                Ok(superapp_calendar::db::BuiltDraftOp {
                    op_kind: "create",
                    client_event_id: cid.clone(),
                    split_event_id: String::new(),
                    persisted_client_event_id: Some(cid),
                    payload_json: "{}".into(),
                    base_etag: String::new(),
                })
            })
        })
    };
    let r1 = run_commit(db1).join().unwrap();
    let r2 = run_commit(db2).join().unwrap();
    let (ok_op, err_res) = match (r1, r2) {
        (Ok(op), Err(e)) | (Err(e), Ok(op)) => (op, e),
        other => panic!("Expected exactly one winner and one AlreadyInProgress, got {other:?}"),
    };
    assert!(
        matches!(err_res, superapp_calendar::db::CalendarDbError::AlreadyInProgress(_)),
        "Expected AlreadyInProgress, got {err_res:?}"
    );

    // Late autosave while op is pending MUST be rejected (cannot overwrite or resurrect)!
    let mut late = draft.clone();
    late.revision = 2;
    assert!(matches!(
        db.save_draft(&late),
        Err(superapp_calendar::db::CalendarDbError::AlreadyInProgress(_))
    ));

    // Claim op into `running`; `reset_op_for_retry` MUST refuse to reset a running op!
    assert_eq!(db.claim_op_running(&ok_op.id).unwrap(), Some(1));
    assert!(matches!(
        db.reset_op_for_retry(&ok_op.id),
        Err(superapp_calendar::db::CalendarDbError::AlreadyInProgress(_))
    ));

    // Once op is `done` and draft is discarded, a late `save_draft` MUST NOT resurrect the draft!
    db.mark_op_done(&ok_op.id, r#"{"ok":true}"#).unwrap();
    db.discard_draft(&draft.id).unwrap();
    assert!(db.save_draft(&late).is_err());
    assert!(db.get_draft(&draft.id).unwrap().is_none());
}

#[test]
fn recurrence_validator_rejects_utf8_out_of_range_and_malformed_exdate_without_killing_worker() {
    use superapp_calendar::dates::validate_recurrence_rules;

    // Non-ASCII BYDAY (used to panic at byte boundary!), out-of-range BYHOUR, duplicate keys,
    // cross-field constraints, and malformed EXDATE must all fail cleanly with Err, never panic!
    for bad in [
        vec!["RRULE:FREQ=WEEKLY;BYDAY=☃".to_string()],
        vec!["RRULE:FREQ=WEEKLY;BYHOUR=99".to_string()],
        vec!["RRULE:FREQ=WEEKLY;BYMINUTE=60".to_string()],
        vec!["RRULE:FREQ=DAILY;FREQ=WEEKLY".to_string()],
        vec!["RRULE:FREQ=WEEKLY;BYWEEKNO=1".to_string()],
        vec!["RRULE:FREQ=WEEKLY;BYDAY=1MO".to_string()],
        vec!["RRULE:FREQ=WEEKLY".to_string(), "EXDATE:not-a-date".to_string()],
        vec!["RRULE:FREQ=WEEKLY".to_string(), "EXDATE;TZID=Bad/Zone:20260615T090000".to_string()],
        vec!["RRULE:FREQ=WEEKLY".to_string(), "EXDATE;TZID=Europe/Berlin:20260615T090000Z".to_string()],
    ] {
        assert!(
            validate_recurrence_rules(&bad).is_err(),
            "Expected validation error for {bad:?}"
        );
    }

    // Valid RFC 5545 rules with EXDATE pass!
    assert!(validate_recurrence_rules(&[
        "RRULE:FREQ=MONTHLY;BYDAY=1MO;COUNT=6".to_string(),
        "EXDATE;TZID=Europe/Berlin:20260706T090000".to_string(),
    ]).is_ok());

    // End-to-end: submitting Unicode BYDAY via UI CommitDraft effect MUST NOT kill FIFO worker!
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let src_id = eng.hydrate_now().unwrap().sources[0].id.clone();

    let bad_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-unicode-rrule".into(),
        event_id: None,
        revision: 1,
        form: CalendarDraftForm {
            title: "Snowman Rule".into(),
            source_id: src_id.clone(),
            start: "2026-06-16T10:00".into(),
            end: "2026-06-16T11:00".into(),
            zone: "UTC".into(),
            recurrence: "RRULE:FREQ=WEEKLY;BYDAY=☃".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.enqueue_effect(None, Effect::CalendarSaveDraft { draft: Box::new(bad_draft) });
    eng.enqueue_effect(None, Effect::CalendarCommitDraft { draft_id: "draft-unicode-rrule".into(), revision: 1 });
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    // Subsequent valid SaveDraft + CommitDraft on the FIFO write worker MUST still succeed!
    let good_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-after-bad-rrule".into(),
        event_id: None,
        revision: 1,
        form: CalendarDraftForm {
            title: "Worker Still Alive".into(),
            source_id: src_id,
            start: "2026-06-16T12:00".into(),
            end: "2026-06-16T13:00".into(),
            zone: "UTC".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: false,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.enqueue_effect(None, Effect::CalendarSaveDraft { draft: Box::new(good_draft) });
    eng.enqueue_effect(None, Effect::CalendarCommitDraft { draft_id: "draft-after-bad-rrule".into(), revision: 1 });
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    assert!(
        server
            .events_for("work@co.com", "primary")
            .iter()
            .any(|e| e["summary"] == "Worker Still Alive"),
        "FIFO write worker must survive invalid UTF-8 RRULE and commit later drafts"
    );
}

#[test]
fn cross_tz_drag_conversion_fails_closed_on_dst_gap_and_rejects_stale_same_revision_overwrite() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "America/New_York", "accessRole": "owner", "primary": true }),
    );
    let eng = build_engine(db_path.clone(), creds, &server, "2026-03-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let src_id = eng.hydrate_now().unwrap().sources[0].id.clone();

    // 1. Berlin DST spring-forward gap (`2026-03-29 02:30` does not exist in Europe/Berlin):
    // MUST fail closed: clear approximate NY times, mark draft Failed, and refuse CommitDraft!
    let gap_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-dst-gap".into(),
        event_id: None,
        revision: 2,
        form: CalendarDraftForm {
            title: "NY Weekly".into(),
            source_id: src_id.clone(),
            start: "2026-03-28T21:30".into(), // approximate placeholder
            end: "2026-03-28T22:30".into(),
            zone: "America/New_York".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: true,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.enqueue_effect(None, Effect::CalendarSaveDraft { draft: Box::new(gap_draft) });
    eng.enqueue_effect(
        None,
        Effect::CalendarConvertDraftZone {
            draft_id: "draft-dst-gap".into(),
            expected_revision: 2,
            from_zone: "Europe/Berlin".into(),
            to_zone: "America/New_York".into(),
            start_local: "2026-03-29T02:30".into(),
            end_local: "2026-03-29T03:30".into(),
        },
    );
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let (after_gap, _) = db.get_draft("draft-dst-gap").unwrap().expect("gap draft present");
    assert!(!after_gap.pending_zone_conversion);
    assert_eq!(after_gap.lifecycle, CalendarDraftLifecycle::Failed);
    assert!(after_gap.form.start.is_empty(), "Approx start must be cleared on DST gap failure");
    assert!(after_gap.form.end.is_empty(), "Approx end must be cleared on DST gap failure");
    assert!(
        after_gap
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("Europe/Berlin"),
        "DST gap error must be surfaced, got {:?}",
        after_gap.last_error
    );
    assert!(
        eng.agent_commit_draft("draft-dst-gap", after_gap.revision).is_err(),
        "Committing a DST-gap failed draft without valid times must fail"
    );

    // 2. Valid cross-DST-week conversion (`2026-03-22T15:00` CET = UTC+1 -> `10:00` EDT = UTC-4,
    // 5h offset instead of winter 6h!): exact conversion wins at rev 3, AND a stale rev-3 save
    // carrying approximate times is rejected by `save_draft`!
    let ok_draft = superapp_core::calendar_model::CalendarDraftRecord {
        id: "draft-dst-ok".into(),
        event_id: None,
        revision: 2,
        form: CalendarDraftForm {
            title: "NY Weekly DST Week".into(),
            source_id: src_id,
            start: "2026-03-22T09:00".into(), // stale 6h approx
            end: "2026-03-22T10:00".into(),
            zone: "America/New_York".into(),
            ..CalendarDraftForm::default()
        },
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        base_etag: String::new(),
        conflict_remote_etag: None,
        pending_zone_conversion: true,
        lifecycle: CalendarDraftLifecycle::Draft,
        last_error: None,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event: false,
        meet_status_label: None,
        updated_at_ms: 1000,
    };
    eng.enqueue_effect(None, Effect::CalendarSaveDraft { draft: Box::new(ok_draft.clone()) });
    eng.enqueue_effect(
        None,
        Effect::CalendarConvertDraftZone {
            draft_id: "draft-dst-ok".into(),
            expected_revision: 2,
            from_zone: "Europe/Berlin".into(),
            to_zone: "America/New_York".into(),
            start_local: "2026-03-22T15:00".into(),
            end_local: "2026-03-22T16:00".into(),
        },
    );
    eng.wait_idle(Duration::from_secs(5)).unwrap();

    let (converted, _) = db.get_draft("draft-dst-ok").unwrap().expect("converted draft");
    assert!(!converted.pending_zone_conversion);
    assert_eq!(converted.revision, 3);
    assert_eq!(converted.form.start, "2026-03-22T10:00");
    assert_eq!(converted.form.end, "2026-03-22T11:00");
    assert_eq!(converted.form.zone, "America/New_York");

    // A stale equal-revision save (rev 3) carrying the old approximate times MUST be rejected!
    let mut stale_eq_rev = ok_draft;
    stale_eq_rev.revision = 3;
    stale_eq_rev.pending_zone_conversion = false;
    assert!(
        db.save_draft(&stale_eq_rev).is_err(),
        "Conflicting same-revision save with approximate times must be rejected"
    );
}

#[test]
fn following_split_rollback_response_loss_never_duplicates_restored_series_on_retry() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let db = CalendarDb::open(&db_path).unwrap();
    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::default());
    let server = MockCalendarServer::start();

    seed_google_account(&db, &creds, "gm:work", "work@co.com", "tok-work");
    server.register_account("tok-work", "work@co.com");
    server.add_calendar(
        "work@co.com",
        json!({ "id": "primary", "summary": "Work", "timeZone": "UTC", "accessRole": "owner", "primary": true }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-rb",
            "summary": "Weekly Sync",
            "start": { "dateTime": "2026-06-08T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-08T10:30:00Z", "timeZone": "UTC" },
            "recurrence": ["RRULE:FREQ=WEEKLY"]
        }),
    );
    server.add_event(
        "work@co.com",
        "primary",
        json!({
            "id": "master-rb_20260615T100000Z",
            "recurringEventId": "master-rb",
            "summary": "Weekly Sync",
            "originalStartTime": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "start": { "dateTime": "2026-06-15T10:00:00Z", "timeZone": "UTC" },
            "end": { "dateTime": "2026-06-15T10:30:00Z", "timeZone": "UTC" }
        }),
    );

    let eng = build_engine(db_path.clone(), creds, &server, "2026-06-15T08:00:00Z");
    eng.wait_idle(Duration::from_secs(5)).unwrap();
    let snap = eng.hydrate_now().unwrap();
    let inst = snap
        .events
        .iter()
        .find(|e| e.remote_id == "master-rb_20260615T100000Z")
        .unwrap();

    // Exact Codex Round-4 failure sequence:
    // - PATCH #1 (Step 1 truncate) succeeds.
    // - POST #1 (Step 2 replacement create) returns 403 Forbidden.
    // - PATCH #2 (compensating rollback) APPLIES on Google (restoring `RRULE:FREQ=WEEKLY`),
    //   then DROPS its HTTP response (502)!
    server.clear_requests();
    server.fail_before_create_forbidden_once();
    server.fail_after_patch_on_call(2);

    let first = eng
        .agent_update_event(
            &inst.id,
            &inst.etag,
            RecurrenceScope::Following,
            false,
            json!({ "title": "Weekly Sync (Should Not Duplicate)" }),
        )
        .unwrap();
    assert_eq!(first["state"], "failed");
    let op_id = first["op_id"].as_str().unwrap().to_string();

    // Confirm rollback PATCH sent an explicit If-Match header and restored original master RRULE!
    let patches: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "PATCH")
        .collect();
    assert_eq!(patches.len(), 2, "expected Step 1 PATCH + rollback PATCH");
    assert!(
        patches[1].if_match.as_deref().is_some_and(|s| !s.is_empty()),
        "rollback PATCH MUST include If-Match ETag"
    );
    let master_after_rb = server
        .events_for("work@co.com", "primary")
        .into_iter()
        .find(|e| e["id"] == "master-rb")
        .unwrap();
    assert_eq!(
        master_after_rb["recurrence"],
        json!(["RRULE:FREQ=WEEKLY"]),
        "master must have been restored on Google before response loss"
    );

    // Now creation IS allowed again on server! Retry the uncertain op:
    // MUST reconcile `rollback_pending == true`, recognize original master is restored,
    // mark op terminal (`conflict`), and MUST NOT POST a duplicate replacement series!
    server.clear_requests();
    let second = eng.agent_retry_op(&op_id).unwrap();
    assert_eq!(
        second["state"], "conflict",
        "Confirmed rollback reconciliation must be terminal (conflict), got {second:?}"
    );
    assert_eq!(
        server.requests().iter().filter(|r| r.method == "POST").count(),
        0,
        "Retry after uncertain rollback MUST NEVER POST a replacement alongside the restored master!"
    );
    assert!(
        !server
            .events_for("work@co.com", "primary")
            .iter()
            .any(|e| e["summary"] == "Weekly Sync (Should Not Duplicate)"),
        "Original and replacement future series must NEVER coexist"
    );
    // And further blind retries must be rejected because the reconciled op is terminal!
    assert!(eng.agent_retry_op(&op_id).is_err());
}
