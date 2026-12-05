//! Unified SQLite (`superapp.db`) Calendar storage substrate (`CalendarDb`).
//!
//! Guarantees:
//! - 100% column parity with declarative `CALENDAR_TABLES` in `superapp_core::registry`.
//! - Atomic per-window event replacement inside `BEGIN IMMEDIATE` transactions (a mid-page
//!   network failure never partially deletes cached events).
//! - Trigger-maintained SQLite FTS5 index (`calendar_events_fts`).
//! - Persistent local drafts with revision CAS and durable `calendar_pending_ops`.
//! - Local guest & location autocomplete joining `calendar_events`, non-spam Mail `messages`,
//!   and `accounts`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use superapp_accounts::migrate_accounts_schema;
use superapp_core::calendar_model::{
    AvailabilityTrack, CalendarAccessRole, CalendarAttendee, CalendarAvailabilityRecord,
    CalendarDraftForm, CalendarDraftLifecycle, CalendarDraftRecord, CalendarEventRecord,
    CalendarHydration, CalendarSourceRecord, CalendarSyncStatus, RsvpStatus,
};
use superapp_core::ui::RichDoc;
use superapp_storage::{
    app_migration_version, new_uuidv7, open_ro, open_rw, set_app_migration_version,
    sync_meta::sha256_bytes,
};
use thiserror::Error;

use crate::dates::{
    format_event_wall_iso, format_reminders_summary, project_event_to_display_zone,
    summarize_recurrence, today_and_now_min,
};
use crate::html::{CALENDAR_DOC_VERSION, parse_event_description};
use crate::provider::{ProviderCalendar, ProviderEvent};

pub const CALENDAR_SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Error)]
pub enum CalendarDbError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("storage error: {0}")]
    Storage(#[from] superapp_storage::StorageError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    AlreadyInProgress(String),
    #[error("{0}")]
    Message(String),
}

pub type CalendarDbResult<T> = Result<T, CalendarDbError>;

#[derive(Clone, Debug)]
pub struct StoredSourceRow {
    pub id: String,
    pub account_id: String,
    pub account_email: String,
    pub remote_id: String,
    pub title: String,
    pub time_zone: String,
    pub access_role: CalendarAccessRole,
    pub is_primary: bool,
    pub supports_meet: bool,
    pub visible: bool,
    pub active: bool,
    pub last_synced_at: i64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StoredEventRow {
    pub id: String,
    pub source_id: String,
    pub account_id: String,
    pub account_email: String,
    pub source_remote_id: String,
    pub source_title: String,
    pub source_access_role: CalendarAccessRole,
    pub source_is_primary: bool,
    pub remote_id: String,
    pub ical_uid: String,
    pub recurring_event_id: Option<String>,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub start_date: String,
    pub end_date: String,
    pub all_day: bool,
    pub event_tz: String,
    pub location: String,
    pub description_plain: String,
    pub description_html: String,
    pub description_doc_json: Option<String>,
    pub organizer_email: String,
    pub organizer_name: String,
    pub attendees_json: String,
    pub self_response: String,
    pub status: String,
    pub event_type: String,
    pub visibility: String,
    pub transparency: String,
    pub video_url: Option<String>,
    pub video_provider: Option<String>,
    pub html_link: Option<String>,
    pub etag: String,
    pub raw_json: String,
}

#[derive(Clone, Debug)]
pub struct StoredPendingOp {
    pub id: String,
    pub account_id: String,
    pub source_id: String,
    pub draft_id: Option<String>,
    pub event_id: Option<String>,
    pub op_kind: String,
    pub client_event_id: String,
    pub split_event_id: String,
    pub payload_json: String,
    pub base_etag: String,
    pub effect_id: Option<i64>,
    pub state: String,
    pub uncertain: bool,
    pub attempts: i64,
    pub next_retry_at: i64,
    pub result_json: String,
    pub last_error: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug)]
pub struct SyncStateRow {
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub requested_gen: i64,
    pub completed_gen: i64,
    pub last_synced_at: i64,
    pub last_error: Option<String>,
}

/// Structured JSON envelope stored in `calendar_drafts.form_json` preserving exact schema parity
/// while persisting edit metadata (`initial_notes`, `initial_form`, `client_event_id`, `conflict_remote_etag`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct StoredDraftPayload {
    form: CalendarDraftForm,
    #[serde(default)]
    initial_notes: String,
    #[serde(default)]
    initial_form: Option<Box<CalendarDraftForm>>,
    #[serde(default)]
    client_event_id: Option<String>,
    #[serde(default)]
    conflict_remote_etag: Option<String>,
    #[serde(default)]
    pending_zone_conversion: bool,
}

fn encode_draft_payload(draft: &CalendarDraftRecord) -> CalendarDbResult<String> {
    let payload = StoredDraftPayload {
        form: draft.form.clone(),
        initial_notes: draft.initial_notes.clone(),
        initial_form: draft.initial_form.clone(),
        client_event_id: draft.client_event_id.clone(),
        conflict_remote_etag: draft.conflict_remote_etag.clone(),
        pending_zone_conversion: draft.pending_zone_conversion,
    };
    Ok(serde_json::to_string(&payload)?)
}

fn decode_draft_payload(raw: &str, fallback_source_id: &str) -> StoredDraftPayload {
    if let Ok(mut wrapped) = serde_json::from_str::<StoredDraftPayload>(raw) {
        if wrapped.form.source_id.is_empty() {
            wrapped.form.source_id = fallback_source_id.to_string();
        }
        return wrapped;
    }
    let mut form: CalendarDraftForm = serde_json::from_str(raw).unwrap_or_default();
    if form.source_id.is_empty() {
        form.source_id = fallback_source_id.to_string();
    }
    StoredDraftPayload {
        form,
        initial_notes: String::new(),
        initial_form: None,
        client_event_id: None,
        conflict_remote_etag: None,
        pending_zone_conversion: false,
    }
}

/// Prepared pending-op specification returned from the caller callback inside
/// [`CalendarDb::begin_draft_commit_tx`].
pub struct BuiltDraftOp {
    pub op_kind: &'static str,
    pub client_event_id: String,
    pub split_event_id: String,
    pub persisted_client_event_id: Option<String>,
    pub payload_json: String,
    pub base_etag: String,
}

/// Computes a deterministic SHA-256 hex digest pinning a draft's exact committed content so Agent
/// `calendar.commit_draft` approvals can never be mutated between approval and execution.
pub fn canonical_draft_fingerprint(draft: &CalendarDraftRecord) -> String {
    let canon = serde_json::json!({
        "id": draft.id,
        "event_id": draft.event_id,
        "revision": draft.revision,
        "base_etag": draft.base_etag,
        "form": draft.form,
    });
    let bytes = serde_json::to_vec(&canon).unwrap_or_default();
    let digest = sha256_bytes(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Loads a persisted `calendar_drafts` record and computes its canonical SHA-256 fingerprint using
/// an existing SQLite connection (used by `AgentDb::build_approval_meta` so approval cards and
/// `CalendarEngine` share one single source of truth).
pub fn load_draft_for_approval(
    conn: &Connection,
    draft_id: &str,
) -> Option<(CalendarDraftRecord, String)> {
    let row = conn
        .query_row(
            "SELECT id, source_id, event_id, revision, form_json, base_etag,
                    state, last_error, updated_at
             FROM calendar_drafts WHERE id = ?1",
            params![draft_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()?;
    let (id, source_id, event_id, revision, form_json, base_etag, state, last_error, updated_at) =
        row;
    let payload = decode_draft_payload(&form_json, &source_id);
    let is_recurring_event = event_id
        .as_deref()
        .and_then(|eid| {
            conn.query_row(
                "SELECT recurring_event_id, raw_json FROM calendar_events WHERE id = ?1",
                params![eid],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
        })
        .is_some_and(|(rec_id, raw)| {
            rec_id.as_deref().is_some_and(|s| !s.is_empty())
                || !extract_recurrence_rules(&raw).is_empty()
        });
    let rec = CalendarDraftRecord {
        id,
        event_id,
        revision,
        form: payload.form,
        initial_notes: payload.initial_notes,
        initial_form: payload.initial_form,
        client_event_id: payload.client_event_id,
        base_etag,
        conflict_remote_etag: payload.conflict_remote_etag,
        pending_zone_conversion: payload.pending_zone_conversion,
        lifecycle: CalendarDraftLifecycle::from_str_lossy(&state),
        last_error,
        last_op_id: None,
        can_retry_op: false,
        is_recurring_event,
        meet_status_label: None,
        updated_at_ms: updated_at,
    };
    let fp = canonical_draft_fingerprint(&rec);
    Some((rec, fp))
}

pub struct CalendarDb {
    path: PathBuf,
    conn: Mutex<Connection>,
    /// Separate WAL read-only connection so UI-thread FTS5 searches never block on sync/hydration.
    ro_conn: Mutex<Option<Connection>>,
    /// Monotonic local-write epoch bumped INSIDE the `conn` mutex on every event mutation so
    /// window sync replacement can verify atomically that no local write raced before commit.
    write_epoch: AtomicU64,
}

impl CalendarDb {
    pub fn open(db_path: impl AsRef<Path>) -> CalendarDbResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        let conn = open_rw(&path)?;
        init_calendar_schema(&conn)?;
        let ro = open_ro(&path).ok();
        Ok(Self {
            path,
            conn: Mutex::new(conn),
            ro_conn: Mutex::new(ro),
            write_epoch: AtomicU64::new(0),
        })
    }

    pub fn write_epoch(&self) -> u64 {
        self.write_epoch.load(Ordering::Acquire)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> CalendarDbResult<T>) -> CalendarDbResult<T> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> CalendarDbResult<T>,
    ) -> CalendarDbResult<T> {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Upserts the server's calendar list for an account, preserving local `visible` toggles
    /// and marking calendars no longer present on the server `active = 0`.
    pub fn upsert_sources_for_account(
        &self,
        account_id: &str,
        sources: &[ProviderCalendar],
        synced_at_ms: i64,
    ) -> CalendarDbResult<Vec<StoredSourceRow>> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let mut seen_remote_ids = HashSet::new();

            for cal in sources {
                seen_remote_ids.insert(cal.remote_id.clone());
                let existing_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM calendar_sources WHERE account_id = ?1 AND remote_id = ?2",
                        params![account_id, cal.remote_id],
                        |r| r.get(0),
                    )
                    .optional()?;

                if let Some(id) = existing_id {
                    tx.execute(
                        "UPDATE calendar_sources
                         SET title = ?1, time_zone = ?2, access_role = ?3,
                             is_primary = ?4, supports_meet = ?5, active = 1,
                             last_synced_at = ?6, last_error = NULL
                         WHERE id = ?7",
                        params![
                            cal.title,
                            cal.time_zone,
                            cal.access_role.as_str(),
                            if cal.is_primary { 1 } else { 0 },
                            if cal.supports_meet { 1 } else { 0 },
                            synced_at_ms,
                            id,
                        ],
                    )?;
                } else {
                    let id = new_uuidv7();
                    tx.execute(
                        "INSERT INTO calendar_sources (
                            id, account_id, remote_id, title, time_zone, access_role,
                            is_primary, supports_meet, visible, active, last_synced_at, last_error
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 1, ?9, NULL)",
                        params![
                            id,
                            account_id,
                            cal.remote_id,
                            cal.title,
                            cal.time_zone,
                            cal.access_role.as_str(),
                            if cal.is_primary { 1 } else { 0 },
                            if cal.supports_meet { 1 } else { 0 },
                            synced_at_ms,
                        ],
                    )?;
                }
            }

            // Deactivate any previously synced calendars no longer in calendarList.
            let mut existing_all: Vec<(String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, remote_id FROM calendar_sources WHERE account_id = ?1 AND active = 1",
                )?;
                let rows = stmt.query_map(params![account_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for r in rows.flatten() {
                    existing_all.push(r);
                }
            }
            for (sid, rid) in existing_all {
                if !seen_remote_ids.contains(&rid) {
                    tx.execute(
                        "UPDATE calendar_sources SET active = 0 WHERE id = ?1",
                        params![sid],
                    )?;
                    tx.execute(
                        "UPDATE calendar_events SET active = 0 WHERE source_id = ?1",
                        params![sid],
                    )?;
                }
            }

            tx.commit()?;
            list_sources_inner(conn, Some(account_id))
        })
    }

    pub fn set_source_error(&self, source_id: &str, err: Option<&str>) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_sources SET last_error = ?1 WHERE id = ?2",
                params![err, source_id],
            )?;
            Ok(())
        })
    }

    pub fn set_source_visible(&self, source_id: &str, visible: bool) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_sources SET visible = ?1 WHERE id = ?2",
                params![if visible { 1 } else { 0 }, source_id],
            )?;
            Ok(())
        })
    }

    pub fn list_active_sources(&self, account_id: Option<&str>) -> CalendarDbResult<Vec<StoredSourceRow>> {
        self.with_conn(|conn| list_sources_inner(conn, account_id))
    }

    pub fn get_source(&self, source_id: &str) -> CalendarDbResult<Option<StoredSourceRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT s.id, s.account_id, a.email, s.remote_id, s.title, s.time_zone,
                        s.access_role, s.is_primary, s.supports_meet, s.visible, s.active,
                        s.last_synced_at, s.last_error
                 FROM calendar_sources s
                 JOIN accounts a ON a.id = s.account_id
                 WHERE s.id = ?1",
                params![source_id],
                row_to_source,
            )
            .optional()
            .map_err(CalendarDbError::from)
        })
    }

    /// Atomically replaces all cached events overlapping `[window_start_ms, window_end_ms]`
    /// for a single `source_id`. Only called AFTER all pages of the window succeed!
    pub fn replace_events_in_window(
        &self,
        source_id: &str,
        window_start_ms: i64,
        window_end_ms: i64,
        events: &[ProviderEvent],
        synced_at_ms: i64,
    ) -> CalendarDbResult<()> {
        let _ = self.replace_events_in_window_inner(
            source_id,
            window_start_ms,
            window_end_ms,
            events,
            synced_at_ms,
            None,
        )?;
        Ok(())
    }

    /// Atomically verifies `self.write_epoch == expected_epoch` INSIDE the DB connection mutex
    /// and replaces cached events in `[window_start_ms, window_end_ms]`. Returns `Ok(false)`
    /// without mutating SQLite if any local event write committed since `expected_epoch`.
    pub fn replace_events_in_window_if_epoch_matches(
        &self,
        source_id: &str,
        window_start_ms: i64,
        window_end_ms: i64,
        events: &[ProviderEvent],
        synced_at_ms: i64,
        expected_epoch: u64,
    ) -> CalendarDbResult<bool> {
        self.replace_events_in_window_inner(
            source_id,
            window_start_ms,
            window_end_ms,
            events,
            synced_at_ms,
            Some(expected_epoch),
        )
    }

    fn replace_events_in_window_inner(
        &self,
        source_id: &str,
        window_start_ms: i64,
        window_end_ms: i64,
        events: &[ProviderEvent],
        synced_at_ms: i64,
        expected_epoch: Option<u64>,
    ) -> CalendarDbResult<bool> {
        self.with_conn_mut(|conn| {
            if let Some(want) = expected_epoch
                && self.write_epoch.load(Ordering::Acquire) != want
            {
                return Ok(false);
            }
            let tx = conn.transaction()?;
            let mut seen_remotes = HashSet::with_capacity(events.len());

            for ev in events {
                seen_remotes.insert(ev.remote_id.clone());
                upsert_event_in_tx(&tx, source_id, ev)?;
            }

            // Deactivate any previously cached occurrences inside this window that vanished from Google.
            let mut stale_ids = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, remote_id FROM calendar_events
                     WHERE source_id = ?1 AND active = 1
                       AND end_ms > ?2 AND start_ms < ?3",
                )?;
                let rows = stmt.query_map(params![source_id, window_start_ms, window_end_ms], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for r in rows.flatten() {
                    if !seen_remotes.contains(&r.1) {
                        stale_ids.push(r.0);
                    }
                }
            }
            for id in stale_ids {
                tx.execute(
                    "UPDATE calendar_events SET active = 0 WHERE id = ?1",
                    params![id],
                )?;
            }

            tx.execute(
                "UPDATE calendar_sources SET last_synced_at = ?1, last_error = NULL WHERE id = ?2",
                params![synced_at_ms, source_id],
            )?;

            tx.commit()?;
            Ok(true)
        })
    }

    /// Upserts a single authoritative event from Google and returns its stable local `id`.
    /// Atomically bumps `write_epoch` inside the DB lock before returning.
    pub fn upsert_single_event(
        &self,
        source_id: &str,
        ev: &ProviderEvent,
    ) -> CalendarDbResult<String> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let id = upsert_event_in_tx(&tx, source_id, ev)?;
            tx.commit()?;
            self.write_epoch.fetch_add(1, Ordering::AcqRel);
            Ok(id)
        })
    }

    pub fn mark_event_deleted(&self, event_id: &str) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_events SET active = 0, status = 'cancelled' WHERE id = ?1",
                params![event_id],
            )?;
            self.write_epoch.fetch_add(1, Ordering::AcqRel);
            Ok(())
        })
    }

    pub fn mark_recurring_series_deleted(
        &self,
        source_id: &str,
        recurring_remote_id: &str,
        from_start_ms: Option<i64>,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            if let Some(cutoff) = from_start_ms {
                conn.execute(
                    "UPDATE calendar_events SET active = 0, status = 'cancelled'
                     WHERE source_id = ?1
                       AND (remote_id = ?2 OR recurring_event_id = ?2)
                       AND start_ms >= ?3",
                    params![source_id, recurring_remote_id, cutoff],
                )?;
            } else {
                conn.execute(
                    "UPDATE calendar_events SET active = 0, status = 'cancelled'
                     WHERE source_id = ?1
                       AND (remote_id = ?2 OR recurring_event_id = ?2)",
                    params![source_id, recurring_remote_id],
                )?;
            }
            self.write_epoch.fetch_add(1, Ordering::AcqRel);
            Ok(())
        })
    }

    pub fn get_event(&self, event_id: &str) -> CalendarDbResult<Option<StoredEventRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT e.id, e.source_id, s.account_id, a.email, s.remote_id, s.title,
                        s.access_role, s.is_primary, e.remote_id, e.ical_uid,
                        e.recurring_event_id, e.title, e.start_ms, e.end_ms, e.start_date,
                        e.end_date, e.all_day, e.event_tz, e.location, e.description_plain,
                        e.description_html, e.description_doc_json, e.organizer_email,
                        e.organizer_name, e.attendees_json, e.self_response, e.status,
                        e.event_type, e.visibility, e.transparency, e.video_url,
                        e.video_provider, e.html_link, e.etag, e.raw_json
                 FROM calendar_events e
                 JOIN calendar_sources s ON s.id = e.source_id
                 JOIN accounts a ON a.id = s.account_id
                 WHERE e.id = ?1",
                params![event_id],
                row_to_event,
            )
            .optional()
            .map_err(CalendarDbError::from)
        })
    }

    /// Searches active events via FTS5 (`calendar_events_fts`) on a dedicated WAL read-only
    /// connection so UI typing never blocks on background sync/hydration writes.
    pub fn search_event_ids_fts(&self, query: &str) -> CalendarDbResult<Vec<String>> {
        let fts_expr = build_fts5_query(query);
        if fts_expr.is_empty() {
            return Ok(Vec::new());
        }
        let run_query = |conn: &Connection| -> CalendarDbResult<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT f.event_id
                 FROM calendar_events_fts f
                 JOIN calendar_events e ON e.id = f.event_id
                 WHERE calendar_events_fts MATCH ?1 AND e.active = 1
                 LIMIT 500",
            )?;
            let rows = stmt.query_map(params![fts_expr], |r| r.get::<_, String>(0))?;
            Ok(rows.flatten().collect())
        };
        let ro_guard = self.ro_conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref ro) = *ro_guard {
            return run_query(ro);
        }
        drop(ro_guard);
        self.with_conn(run_query)
    }

    // -------------------------------------------------------------------------
    // Sync state
    // -------------------------------------------------------------------------

    pub fn sync_state(&self) -> CalendarDbResult<SyncStateRow> {
        self.with_conn(sync_state_inner)
    }

    /// Bumps `requested_gen` WITHOUT prematurely advancing fetched `window_start_ms`/`window_end_ms`
    /// so `calendar_sync_state` strictly reflects ranges that have actually been fetched!
    pub fn bump_requested_gen(&self) -> CalendarDbResult<SyncStateRow> {
        self.with_conn(|conn| {
            let cur = sync_state_inner(conn)?;
            let next_gen = cur.requested_gen + 1;
            conn.execute(
                "UPDATE calendar_sync_state SET requested_gen = ?1 WHERE id = 1",
                params![next_gen],
            )?;
            sync_state_inner(conn)
        })
    }

    /// Records a completed sync generation. ONLY advances `completed_gen` and fetched
    /// `window_start_ms`/`window_end_ms` when `all_succeeded == true` (never lies about coverage!).
    /// When `replace_window == true` (periodic rolling window sync), resets window bounds to the
    /// exact freshly fetched rolling range so stale far-out historical ranges never stay falsely certified.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_sync_gen(
        &self,
        gen_num: i64,
        window_start_ms: i64,
        window_end_ms: i64,
        synced_at_ms: i64,
        all_succeeded: bool,
        replace_window: bool,
        last_error: Option<&str>,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            if all_succeeded {
                if replace_window {
                    conn.execute(
                        "UPDATE calendar_sync_state
                         SET window_start_ms = ?1,
                             window_end_ms = ?2,
                             completed_gen = MAX(completed_gen, ?3),
                             last_synced_at = ?4,
                             last_error = NULL
                         WHERE id = 1",
                        params![window_start_ms, window_end_ms, gen_num, synced_at_ms],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE calendar_sync_state
                         SET window_start_ms = CASE WHEN window_start_ms = 0 THEN ?1 ELSE MIN(window_start_ms, ?1) END,
                             window_end_ms = MAX(window_end_ms, ?2),
                             completed_gen = MAX(completed_gen, ?3),
                             last_synced_at = ?4,
                             last_error = NULL
                         WHERE id = 1",
                        params![window_start_ms, window_end_ms, gen_num, synced_at_ms],
                    )?;
                }
            } else {
                conn.execute(
                    "UPDATE calendar_sync_state
                     SET last_error = ?1
                     WHERE id = 1",
                    params![last_error],
                )?;
            }
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // Drafts (persistent with strict revision CAS)
    // -------------------------------------------------------------------------

    pub fn save_draft(&self, draft: &CalendarDraftRecord) -> CalendarDbResult<CalendarDraftRecord> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

            if draft.lifecycle == CalendarDraftLifecycle::Saved {
                return Err(CalendarDbError::Message(format!(
                    "Draft `{}` has already been saved",
                    draft.id
                )));
            }
            // Never let a late autosave overwrite an in-flight commit or resurrect an already-committed draft!
            let active_or_done: Option<String> = tx
                .query_row(
                    "SELECT state FROM calendar_pending_ops
                     WHERE draft_id = ?1 AND state IN ('pending', 'running', 'done')
                     LIMIT 1",
                    params![draft.id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(op_state) = active_or_done {
                if op_state == "done" {
                    return Err(CalendarDbError::Message(format!(
                        "Draft `{}` has already been committed",
                        draft.id
                    )));
                }
                return Err(CalendarDbError::AlreadyInProgress(format!(
                    "Draft `{}` has a save in progress",
                    draft.id
                )));
            }

            let existing: Option<(i64, String, String, String, String)> = tx
                .query_row(
                    "SELECT revision, base_etag, base_raw_json, form_json, state
                     FROM calendar_drafts WHERE id = ?1",
                    params![draft.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            if let Some((cur_rev, _, _, _, _)) = existing.as_ref()
                && draft.revision < *cur_rev
            {
                return Err(CalendarDbError::Message(format!(
                    "Stale draft save rejected for `{}` (incoming rev {}, current rev {})",
                    draft.id, draft.revision, cur_rev
                )));
            }

            let base_refreshed = existing.as_ref().is_some_and(|(_, prev_etag, _, _, prev_state)| {
                prev_etag != &draft.base_etag || prev_state == "conflict"
            });

            let mut to_store = draft.clone();
            if let Some((cur_rev, _, _, existing_form_json, _)) = existing.as_ref() {
                let prev = decode_draft_payload(existing_form_json, &draft.form.source_id);
                // Reject stale equal-revision saves whose form content diverges from the stored
                // revision (e.g. a pre-hydration stale snapshot racing an engine revision bump!).
                if draft.revision == *cur_rev && prev.form != to_store.form {
                    return Err(CalendarDbError::Message(format!(
                        "Conflicting same-revision draft save rejected for `{}` (rev {cur_rev})",
                        draft.id
                    )));
                }
                // Always preserve persisted deterministic client_event_id once assigned!
                if to_store.client_event_id.is_none() {
                    to_store.client_event_id = prev.client_event_id;
                }
                if !base_refreshed {
                    if to_store.initial_notes.is_empty() && !prev.initial_notes.is_empty() {
                        to_store.initial_notes = prev.initial_notes;
                    }
                    if to_store.initial_form.is_none() {
                        to_store.initial_form = prev.initial_form;
                    }
                }
            }
            let form_json = encode_draft_payload(&to_store)?;
            // Refresh `base_raw_json` from `calendar_events` whenever creating a new edit draft,
            // whenever `base_etag` changed, or whenever recovering from a `conflict` state so
            // attendee responseStatus / server-added guests are NEVER merged against stale JSON!
            let base_raw_json = if existing.is_none() || base_refreshed {
                if let Some(ref eid) = draft.event_id {
                    tx.query_row(
                        "SELECT raw_json FROM calendar_events WHERE id = ?1",
                        params![eid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .map(|(_, _, raw, _, _)| raw.clone())
                            .unwrap_or_else(|| "{}".into())
                    })
                } else {
                    "{}".into()
                }
            } else {
                existing
                    .as_ref()
                    .map(|(_, _, raw, _, _)| raw.clone())
                    .unwrap_or_else(|| "{}".into())
            };

            let next_rev = draft.revision.max(1);
            let now_ms = if draft.updated_at_ms > 0 {
                draft.updated_at_ms
            } else {
                Utc::now().timestamp_millis()
            };

            tx.execute(
                "INSERT INTO calendar_drafts (
                    id, source_id, event_id, revision, form_json, base_etag, base_raw_json,
                    state, last_error, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    source_id = excluded.source_id,
                    event_id = excluded.event_id,
                    revision = excluded.revision,
                    form_json = excluded.form_json,
                    base_etag = excluded.base_etag,
                    base_raw_json = excluded.base_raw_json,
                    state = excluded.state,
                    last_error = excluded.last_error,
                    updated_at = excluded.updated_at
                 WHERE excluded.revision >= calendar_drafts.revision",
                params![
                    to_store.id,
                    to_store.form.source_id,
                    to_store.event_id,
                    next_rev,
                    form_json,
                    to_store.base_etag,
                    base_raw_json,
                    to_store.lifecycle.as_str(),
                    to_store.last_error,
                    now_ms,
                ],
            )?;
            tx.commit()?;

            to_store.revision = next_rev;
            to_store.updated_at_ms = now_ms;
            Ok(to_store)
        })
    }

    pub fn set_draft_client_event_id(
        &self,
        draft_id: &str,
        client_event_id: &str,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT source_id, form_json FROM calendar_drafts WHERE id = ?1",
                    params![draft_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((source_id, raw)) = row else {
                return Ok(());
            };
            let mut payload = decode_draft_payload(&raw, &source_id);
            payload.client_event_id = Some(client_event_id.to_string());
            let encoded = serde_json::to_string(&payload)?;
            conn.execute(
                "UPDATE calendar_drafts SET form_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![encoded, Utc::now().timestamp_millis(), draft_id],
            )?;
            Ok(())
        })
    }

    pub fn mark_draft_conflict(
        &self,
        draft_id: &str,
        conflict_remote_etag: Option<&str>,
        last_error: &str,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT source_id, form_json FROM calendar_drafts WHERE id = ?1",
                    params![draft_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((source_id, raw)) = row {
                let mut payload = decode_draft_payload(&raw, &source_id);
                if let Some(etag) = conflict_remote_etag.filter(|s| !s.is_empty()) {
                    payload.conflict_remote_etag = Some(etag.to_string());
                }
                let encoded = serde_json::to_string(&payload)?;
                conn.execute(
                    "UPDATE calendar_drafts
                     SET form_json = ?1, state = 'conflict', last_error = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![encoded, last_error, Utc::now().timestamp_millis(), draft_id],
                )?;
            }
            Ok(())
        })
    }

    pub fn get_draft(&self, draft_id: &str) -> CalendarDbResult<Option<(CalendarDraftRecord, String)>> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, source_id, event_id, revision, form_json, base_etag,
                            base_raw_json, state, last_error, updated_at
                     FROM calendar_drafts WHERE id = ?1",
                    params![draft_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, i64>(9)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                id,
                source_id,
                event_id,
                revision,
                form_json,
                base_etag,
                base_raw_json,
                state,
                last_error,
                updated_at,
            )) = row
            else {
                return Ok(None);
            };
            let payload = decode_draft_payload(&form_json, &source_id);
            let (last_op_id, can_retry_op) = latest_op_for_draft(conn, &id)?;
            let is_recurring_event = event_id
                .as_deref()
                .and_then(|eid| {
                    conn.query_row(
                        "SELECT recurring_event_id, raw_json FROM calendar_events WHERE id = ?1",
                        params![eid],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
                    )
                    .optional()
                    .ok()
                    .flatten()
                })
                .is_some_and(|(rec_id, raw)| {
                    rec_id.as_deref().is_some_and(|s| !s.is_empty())
                        || !extract_recurrence_rules(&raw).is_empty()
                });
            Ok(Some((
                CalendarDraftRecord {
                    id,
                    event_id,
                    revision,
                    form: payload.form,
                    initial_notes: payload.initial_notes,
                    initial_form: payload.initial_form,
                    client_event_id: payload.client_event_id,
                    base_etag,
                    conflict_remote_etag: payload.conflict_remote_etag,
                    pending_zone_conversion: payload.pending_zone_conversion,
                    lifecycle: CalendarDraftLifecycle::from_str_lossy(&state),
                    last_error,
                    last_op_id,
                    can_retry_op,
                    is_recurring_event,
                    meet_status_label: None,
                    updated_at_ms: updated_at,
                },
                base_raw_json,
            )))
        })
    }

    pub fn update_draft_state(
        &self,
        draft_id: &str,
        lifecycle: CalendarDraftLifecycle,
        last_error: Option<&str>,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_drafts SET state = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
                params![
                    lifecycle.as_str(),
                    last_error,
                    Utc::now().timestamp_millis(),
                    draft_id
                ],
            )?;
            Ok(())
        })
    }

    pub fn discard_draft(&self, draft_id: &str) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM calendar_drafts WHERE id = ?1", params![draft_id])?;
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // Durable Pending Ops
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_pending_op(
        &self,
        account_id: &str,
        source_id: &str,
        draft_id: Option<&str>,
        event_id: Option<&str>,
        op_kind: &str,
        client_event_id: &str,
        split_event_id: &str,
        payload_json: &str,
        base_etag: &str,
        effect_id: Option<i64>,
    ) -> CalendarDbResult<StoredPendingOp> {
        let id = new_uuidv7();
        let now_ms = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO calendar_pending_ops (
                    id, account_id, source_id, draft_id, event_id, op_kind,
                    client_event_id, split_event_id, payload_json, base_etag,
                    effect_id, state, uncertain, attempts, next_retry_at,
                    result_json, last_error, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 0, 0, 0, '{}', NULL, ?12)",
                params![
                    id,
                    account_id,
                    source_id,
                    draft_id,
                    event_id,
                    op_kind,
                    client_event_id,
                    split_event_id,
                    payload_json,
                    base_etag,
                    effect_id,
                    now_ms,
                ],
            )?;
            get_pending_op_inner(conn, &id)?
                .ok_or_else(|| CalendarDbError::Message("inserted pending op vanished".into()))
        })
    }

    pub fn get_pending_op(&self, op_id: &str) -> CalendarDbResult<Option<StoredPendingOp>> {
        self.with_conn(|conn| get_pending_op_inner(conn, op_id))
    }

    pub fn list_runnable_pending_ops(&self, now_ms: i64) -> CalendarDbResult<Vec<StoredPendingOp>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, account_id, source_id, draft_id, event_id, op_kind,
                        client_event_id, split_event_id, payload_json, base_etag,
                        effect_id, state, uncertain, attempts, next_retry_at,
                        result_json, last_error, updated_at
                 FROM calendar_pending_ops
                 WHERE state = 'pending' AND next_retry_at <= ?1
                 ORDER BY updated_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![now_ms], row_to_pending_op)?;
            Ok(rows.flatten().collect())
        })
    }

    pub fn recover_stale_running_ops(&self) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            let now = Utc::now().timestamp_millis();
            // Ops that crashed mid-flight are marked uncertain & failed so user/agent can explicitly
            // inspect or retry safely using their persisted idempotent client_event_id / split_event_id.
            conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = 'failed', uncertain = 1,
                     last_error = COALESCE(last_error, 'Interrupted before confirmation — retry safely to verify or complete'),
                     updated_at = ?1
                 WHERE state = 'running'",
                params![now],
            )?;

            // Also recover any draft left locked in `pending_zone_conversion` if the app crashed
            // between `CalendarSaveDraft` and `CalendarConvertDraftZone` (fail closed by clearing
            // approximate start/end and surfacing a clean error so it is never wedged forever).
            let mut stuck: Vec<(String, String, String)> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, source_id, form_json FROM calendar_drafts WHERE state = 'draft'",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                for (id, source_id, raw) in rows.flatten() {
                    let payload = decode_draft_payload(&raw, &source_id);
                    if payload.pending_zone_conversion {
                        stuck.push((id, source_id, raw));
                    }
                }
            }
            for (id, source_id, raw) in stuck {
                let mut payload = decode_draft_payload(&raw, &source_id);
                payload.pending_zone_conversion = false;
                payload.form.start.clear();
                payload.form.end.clear();
                if let Ok(encoded) = serde_json::to_string(&payload) {
                    conn.execute(
                        "UPDATE calendar_drafts
                         SET form_json = ?1, state = 'failed',
                             last_error = 'Time zone conversion was interrupted — enter a valid start/end time',
                             revision = revision + 1, updated_at = ?2
                         WHERE id = ?3",
                        params![encoded, now, id],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn active_op_for_draft(&self, draft_id: &str) -> CalendarDbResult<Option<StoredPendingOp>> {
        self.with_conn(|conn| {
            let op_id: Option<String> = conn
                .query_row(
                    "SELECT id FROM calendar_pending_ops
                     WHERE draft_id = ?1 AND state IN ('pending', 'running')
                     ORDER BY updated_at DESC LIMIT 1",
                    params![draft_id],
                    |r| r.get(0),
                )
                .optional()?;
            match op_id {
                Some(oid) => get_pending_op_inner(conn, &oid),
                None => Ok(None),
            }
        })
    }

    /// Atomically claims a `pending` op into `running` and increments `attempts`.
    /// Returns `Some(new_attempts)` if claimed, or `None` if another runner already claimed/finished it!
    pub fn claim_op_running(&self, op_id: &str) -> CalendarDbResult<Option<i64>> {
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = 'running', attempts = attempts + 1, updated_at = ?1
                 WHERE id = ?2 AND state = 'pending'",
                params![Utc::now().timestamp_millis(), op_id],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let attempts: i64 = conn.query_row(
                "SELECT attempts FROM calendar_pending_ops WHERE id = ?1",
                params![op_id],
                |r| r.get(0),
            )?;
            Ok(Some(attempts))
        })
    }

    pub fn mark_op_done(&self, op_id: &str, result_json: &str) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = 'done', uncertain = 0, result_json = ?1, last_error = NULL, updated_at = ?2
                 WHERE id = ?3",
                params![result_json, Utc::now().timestamp_millis(), op_id],
            )?;
            Ok(())
        })
    }

    pub fn mark_op_failed(
        &self,
        op_id: &str,
        uncertain: bool,
        next_retry_at: Option<i64>,
        last_error: &str,
    ) -> CalendarDbResult<()> {
        let state = if next_retry_at.is_some() {
            "pending"
        } else {
            "failed"
        };
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = ?1, uncertain = ?2, next_retry_at = ?3, last_error = ?4, updated_at = ?5
                 WHERE id = ?6",
                params![
                    state,
                    if uncertain { 1 } else { 0 },
                    next_retry_at.unwrap_or(0),
                    last_error,
                    Utc::now().timestamp_millis(),
                    op_id,
                ],
            )?;
            Ok(())
        })
    }

    pub fn mark_op_conflict(&self, op_id: &str, last_error: &str) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = 'conflict', uncertain = 0, last_error = ?1, updated_at = ?2
                 WHERE id = ?3",
                params![last_error, Utc::now().timestamp_millis(), op_id],
            )?;
            Ok(())
        })
    }

    pub fn update_op_payload(&self, op_id: &str, payload_json: &str) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_pending_ops SET payload_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![payload_json, Utc::now().timestamp_millis(), op_id],
            )?;
            Ok(())
        })
    }

    /// Atomically verifies draft revision/fingerprint/no-active-op, persists any newly allocated
    /// deterministic `client_event_id` into `calendar_drafts.form_json`, flips `state = 'saving'`,
    /// and inserts the `calendar_pending_ops` row inside ONE `BEGIN IMMEDIATE` transaction.
    /// Guarantees that concurrent UI + Agent commits can NEVER allocate duplicate `client_event_id`s
    /// or enqueue duplicate ops for the same draft!
    #[allow(clippy::too_many_arguments)]
    pub fn begin_draft_commit_tx<F>(
        &self,
        draft_id: &str,
        expected_revision: i64,
        expected_fingerprint: Option<&str>,
        effect_id: Option<i64>,
        build_op: F,
    ) -> CalendarDbResult<StoredPendingOp>
    where
        F: FnOnce(
            &CalendarDraftRecord,
            &str,
            &StoredSourceRow,
            Option<&StoredEventRow>,
        ) -> Result<BuiltDraftOp, String>,
    {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let active: Option<String> = tx
                .query_row(
                    "SELECT id FROM calendar_pending_ops
                     WHERE draft_id = ?1 AND state IN ('pending', 'running')
                     LIMIT 1",
                    params![draft_id],
                    |r| r.get(0),
                )
                .optional()?;
            if active.is_some() {
                return Err(CalendarDbError::AlreadyInProgress(
                    "Save is already in progress for this draft".into(),
                ));
            }

            let row = tx
                .query_row(
                    "SELECT id, source_id, event_id, revision, form_json, base_etag,
                            base_raw_json, state, last_error, updated_at
                     FROM calendar_drafts WHERE id = ?1",
                    params![draft_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, i64>(9)?,
                        ))
                    },
                )
                .optional()?;
            let Some((
                id,
                source_id,
                event_id,
                revision,
                form_json,
                base_etag,
                base_raw_json,
                state,
                last_error,
                updated_at,
            )) = row
            else {
                return Err(CalendarDbError::Message(format!("Draft `{draft_id}` not found")));
            };

            let mut payload = decode_draft_payload(&form_json, &source_id);
            let lifecycle = CalendarDraftLifecycle::from_str_lossy(&state);
            if revision != expected_revision {
                return Err(CalendarDbError::Message(format!(
                    "Draft revision mismatch (expected {expected_revision}, current {revision}) — review latest draft before saving"
                )));
            }
            if payload.pending_zone_conversion {
                return Err(CalendarDbError::Message(
                    "Draft time zone conversion is still pending — wait for conversion before saving"
                        .into(),
                ));
            }
            if lifecycle == CalendarDraftLifecycle::Conflict {
                return Err(CalendarDbError::Message(
                    "Draft is in conflict with Google Calendar — review latest event before saving"
                        .into(),
                ));
            }
            if lifecycle == CalendarDraftLifecycle::Saved {
                return Err(CalendarDbError::Message("Draft has already been saved".into()));
            }

            let existing_event: Option<StoredEventRow> = if let Some(ref eid) = event_id {
                let ev = tx
                    .query_row(
                        "SELECT e.id, e.source_id, s.account_id, a.email, s.remote_id, s.title,
                                s.access_role, s.is_primary, e.remote_id, e.ical_uid,
                                e.recurring_event_id, e.title, e.start_ms, e.end_ms, e.start_date,
                                e.end_date, e.all_day, e.event_tz, e.location, e.description_plain,
                                e.description_html, e.description_doc_json, e.organizer_email,
                                e.organizer_name, e.attendees_json, e.self_response, e.status,
                                e.event_type, e.visibility, e.transparency, e.video_url,
                                e.video_provider, e.html_link, e.etag, e.raw_json
                         FROM calendar_events e
                         JOIN calendar_sources s ON s.id = e.source_id
                         JOIN accounts a ON a.id = s.account_id
                         WHERE e.id = ?1",
                        params![eid],
                        row_to_event,
                    )
                    .optional()?;
                if ev.is_none() {
                    return Err(CalendarDbError::Message(format!("Event `{eid}` not found")));
                }
                ev
            } else {
                None
            };

            let is_recurring_event = existing_event.as_ref().is_some_and(|e| {
                e.recurring_event_id
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
                    || !extract_recurrence_rules(&e.raw_json).is_empty()
            });

            let draft = CalendarDraftRecord {
                id,
                event_id: event_id.clone(),
                revision,
                form: payload.form.clone(),
                initial_notes: payload.initial_notes.clone(),
                initial_form: payload.initial_form.clone(),
                client_event_id: payload.client_event_id.clone(),
                base_etag: base_etag.clone(),
                conflict_remote_etag: payload.conflict_remote_etag.clone(),
                pending_zone_conversion: payload.pending_zone_conversion,
                lifecycle,
                last_error,
                last_op_id: None,
                can_retry_op: false,
                is_recurring_event,
                meet_status_label: None,
                updated_at_ms: updated_at,
            };

            if let Some(exp_fp) = expected_fingerprint
                && !exp_fp.is_empty()
            {
                let actual_fp = canonical_draft_fingerprint(&draft);
                if actual_fp != exp_fp {
                    return Err(CalendarDbError::Message(
                        "Draft content changed after approval (fingerprint mismatch) — request a fresh approval before saving"
                            .into(),
                    ));
                }
            }

            let source: StoredSourceRow = tx
                .query_row(
                    "SELECT s.id, s.account_id, a.email, s.remote_id, s.title, s.time_zone,
                            s.access_role, s.is_primary, s.supports_meet, s.visible, s.active,
                            s.last_synced_at, s.last_error
                     FROM calendar_sources s
                     JOIN accounts a ON a.id = s.account_id
                     WHERE s.id = ?1",
                    params![draft.form.source_id],
                    row_to_source,
                )
                .optional()?
                .ok_or_else(|| {
                    CalendarDbError::Message(format!(
                        "Calendar source `{}` not found",
                        draft.form.source_id
                    ))
                })?;

            if !source.access_role.is_writable() {
                return Err(CalendarDbError::Message(format!(
                    "Calendar `{}` is read-only ({})",
                    source.title,
                    source.access_role.as_str()
                )));
            }

            let built = build_op(&draft, &base_raw_json, &source, existing_event.as_ref())
                .map_err(CalendarDbError::Message)?;

            let now_ms = Utc::now().timestamp_millis();
            if let Some(ref cid) = built.persisted_client_event_id {
                payload.client_event_id = Some(cid.clone());
                let encoded = serde_json::to_string(&payload)?;
                tx.execute(
                    "UPDATE calendar_drafts
                     SET form_json = ?1, state = 'saving', last_error = NULL, updated_at = ?2
                     WHERE id = ?3",
                    params![encoded, now_ms, draft_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE calendar_drafts
                     SET state = 'saving', last_error = NULL, updated_at = ?1
                     WHERE id = ?2",
                    params![now_ms, draft_id],
                )?;
            }

            let op_id = new_uuidv7();
            tx.execute(
                "INSERT INTO calendar_pending_ops (
                    id, account_id, source_id, draft_id, event_id, op_kind,
                    client_event_id, split_event_id, payload_json, base_etag,
                    effect_id, state, uncertain, attempts, next_retry_at,
                    result_json, last_error, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 0, 0, 0, '{}', NULL, ?12)",
                params![
                    op_id,
                    source.account_id,
                    source.id,
                    Some(draft_id),
                    event_id.as_deref(),
                    built.op_kind,
                    built.client_event_id,
                    built.split_event_id,
                    built.payload_json,
                    built.base_etag,
                    effect_id,
                    now_ms,
                ],
            )?;
            let inserted = get_pending_op_inner(&tx, &op_id)?
                .ok_or_else(|| CalendarDbError::Message("inserted pending op vanished".into()))?;
            tx.commit()?;
            Ok(inserted)
        })
    }

    pub fn next_pending_retry_at_ms(&self) -> CalendarDbResult<Option<i64>> {
        self.with_conn(|conn| {
            let val: Option<i64> = conn
                .query_row(
                    "SELECT MIN(next_retry_at) FROM calendar_pending_ops
                     WHERE state = 'pending' AND next_retry_at > 0",
                    [],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            Ok(val)
        })
    }

    pub fn reset_op_for_retry(&self, op_id: &str) -> CalendarDbResult<Option<StoredPendingOp>> {
        self.with_conn(|conn| {
            let Some(op) = get_pending_op_inner(conn, op_id)? else {
                return Ok(None);
            };
            if op.state == "conflict" {
                return Err(CalendarDbError::Message(
                    "Cannot blind-retry a conflicted operation — review latest server event first."
                        .into(),
                ));
            }
            if op.state == "done" {
                return Ok(Some(op));
            }
            if op.state != "failed" {
                return Err(CalendarDbError::AlreadyInProgress(
                    "Operation is already pending or running".into(),
                ));
            }
            let changed = conn.execute(
                "UPDATE calendar_pending_ops
                 SET state = 'pending', next_retry_at = 0, last_error = NULL, updated_at = ?1
                 WHERE id = ?2 AND state = 'failed'",
                params![Utc::now().timestamp_millis(), op_id],
            )?;
            if changed == 0 {
                return Err(CalendarDbError::AlreadyInProgress(
                    "Operation is already pending or running".into(),
                ));
            }
            if let Some(ref did) = op.draft_id {
                conn.execute(
                    "UPDATE calendar_drafts SET state = 'saving', last_error = NULL, updated_at = ?1 WHERE id = ?2",
                    params![Utc::now().timestamp_millis(), did],
                )?;
            }
            get_pending_op_inner(conn, op_id)
        })
    }

    // -------------------------------------------------------------------------
    // Availability (FreeBusy) persistence
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_availability(
        &self,
        id: &str,
        draft_id: &str,
        account_id: &str,
        request_json: &str,
        coverage_json: &str,
        slots_json: &str,
        details_json: &str,
        state: &str,
        checked_at: i64,
        last_error: Option<&str>,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO calendar_availability (
                    id, draft_id, account_id, request_json, coverage_json, slots_json,
                    details_json, state, checked_at, last_error
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    draft_id = excluded.draft_id,
                    account_id = excluded.account_id,
                    request_json = excluded.request_json,
                    coverage_json = excluded.coverage_json,
                    slots_json = excluded.slots_json,
                    details_json = excluded.details_json,
                    state = excluded.state,
                    checked_at = excluded.checked_at,
                    last_error = excluded.last_error",
                params![
                    id,
                    draft_id,
                    account_id,
                    request_json,
                    coverage_json,
                    slots_json,
                    details_json,
                    state,
                    checked_at,
                    last_error,
                ],
            )?;
            Ok(())
        })
    }

    pub fn update_availability_tracks(
        &self,
        id: &str,
        coverage_json: &str,
        details_json: &str,
    ) -> CalendarDbResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_availability SET coverage_json = ?1, details_json = ?2 WHERE id = ?3",
                params![coverage_json, details_json, id],
            )?;
            Ok(())
        })
    }

    /// Removes cached calendar sources, events, drafts, pending ops, and availability belonging
    /// to disabled or removed accounts so no orphaned references linger across re-enables.
    pub fn purge_disabled_accounts(&self) -> CalendarDbResult<()> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM calendar_sources
                 WHERE account_id IN (SELECT id FROM accounts WHERE calendar_enabled = 0)",
                [],
            )?;
            tx.execute(
                "DELETE FROM calendar_availability
                 WHERE account_id IN (SELECT id FROM accounts WHERE calendar_enabled = 0)",
                [],
            )?;
            tx.execute(
                "DELETE FROM calendar_pending_ops
                 WHERE account_id IN (SELECT id FROM accounts WHERE calendar_enabled = 0)
                    OR source_id NOT IN (SELECT id FROM calendar_sources)",
                [],
            )?;
            tx.execute(
                "DELETE FROM calendar_drafts
                 WHERE source_id != '' AND source_id NOT IN (SELECT id FROM calendar_sources)",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // Snapshot Hydration into `superapp-core`
    // -------------------------------------------------------------------------

    pub fn hydrate_snapshot(
        &self,
        display_zone: &str,
        now_ms: i64,
    ) -> CalendarDbResult<CalendarHydration> {
        self.with_conn(|conn| {
            let cal_account_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM accounts WHERE calendar_enabled = 1",
                [],
                |r| r.get(0),
            )?;
            let live_mode = cal_account_count > 0;
            let (today_date, now_min) = today_and_now_min(now_ms, display_zone);

            let raw_sources = list_sources_inner(conn, None)?;
            let sources: Vec<CalendarSourceRecord> = raw_sources
                .iter()
                .map(|s| CalendarSourceRecord {
                    id: s.id.clone(),
                    account_id: s.account_id.clone(),
                    account_email: s.account_email.clone(),
                    remote_id: s.remote_id.clone(),
                    title: s.title.clone(),
                    time_zone: s.time_zone.clone(),
                    access_role: s.access_role,
                    is_primary: s.is_primary,
                    supports_meet: s.supports_meet,
                    visible: s.visible,
                    last_synced_label: format_relative_sync_label(s.last_synced_at, now_ms),
                    last_error: s.last_error.clone(),
                })
                .collect();

            // Collect active pending ops by event_id and draft_id.
            let mut event_ops: HashMap<String, (bool, Option<String>)> = HashMap::new();
            let mut draft_ops: HashMap<String, (String, bool)> = HashMap::new();
            let mut pending_ops_count = 0u64;
            {
                let mut stmt = conn.prepare(
                    "SELECT id, draft_id, event_id, state, last_error
                     FROM calendar_pending_ops
                     WHERE state IN ('pending', 'running', 'failed', 'conflict')
                     ORDER BY updated_at DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?;
                for (op_id, draft_id, event_id, state, last_error) in rows.flatten() {
                    if state == "pending" || state == "running" {
                        pending_ops_count += 1;
                    }
                    if let Some(eid) = event_id {
                        event_ops
                            .entry(eid)
                            .or_insert((state == "pending" || state == "running", last_error.clone()));
                    }
                    if let Some(did) = draft_id {
                        let can_retry = state == "failed";
                        draft_ops.entry(did).or_insert((op_id, can_retry));
                    }
                }
            }

            // Load active events for calendar-enabled accounts.
            let mut events = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT e.id, e.source_id, s.account_id, a.email, s.remote_id, s.title,
                            s.access_role, s.is_primary, e.remote_id, e.ical_uid,
                            e.recurring_event_id, e.title, e.start_ms, e.end_ms, e.start_date,
                            e.end_date, e.all_day, e.event_tz, e.location, e.description_plain,
                            e.description_html, e.description_doc_json, e.organizer_email,
                            e.organizer_name, e.attendees_json, e.self_response, e.status,
                            e.event_type, e.visibility, e.transparency, e.video_url,
                            e.video_provider, e.html_link, e.etag, e.raw_json
                     FROM calendar_events e
                     JOIN calendar_sources s ON s.id = e.source_id
                     JOIN accounts a ON a.id = s.account_id
                     WHERE e.active = 1 AND s.active = 1 AND a.calendar_enabled = 1
                     ORDER BY e.start_ms ASC, e.title ASC",
                )?;
                let rows = stmt.query_map([], row_to_event)?;
                for row in rows.flatten() {
                    let proj = project_event_to_display_zone(
                        row.start_ms,
                        row.end_ms,
                        row.all_day,
                        &row.start_date,
                        &row.end_date,
                        display_zone,
                    );
                    let raw_val: Value =
                        serde_json::from_str(&row.raw_json).unwrap_or(Value::Null);
                    let attendees: Vec<CalendarAttendee> =
                        serde_json::from_str(&row.attendees_json).unwrap_or_default();
                    let description_doc: Option<RichDoc> = row
                        .description_doc_json
                        .as_deref()
                        .and_then(|j| serde_json::from_str(j).ok());
                    let recurrence_rules = extract_recurrence_rules(&row.raw_json);
                    let recurrence_summary = if !recurrence_rules.is_empty() {
                        summarize_recurrence(&recurrence_rules)
                    } else if row.recurring_event_id.is_some() {
                        "Recurring".into()
                    } else {
                        String::new()
                    };
                    let reminders_summary = format_reminders_summary(&raw_val);

                    let is_organizer = raw_val
                        .get("organizer")
                        .and_then(|o| o.get("self"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or_else(|| {
                            !row.organizer_email.is_empty()
                                && row.organizer_email.eq_ignore_ascii_case(&row.account_email)
                        });
                    let guests_can_modify = raw_val
                        .get("guestsCanModify")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let guests_can_invite = raw_val
                        .get("guestsCanInviteOthers")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let guests_can_see_other_guests = raw_val
                        .get("guestsCanSeeOtherGuests")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);

                    let is_special = !row.event_type.is_empty() && row.event_type != "default";
                    let writable_cal = row.source_access_role.is_writable();
                    let can_edit =
                        writable_cal && !is_special && (is_organizer || guests_can_modify || attendees.is_empty());
                    let can_delete = writable_cal && !is_special;
                    let has_self_attendee = attendees.iter().any(|a| a.is_self);
                    let can_rsvp = writable_cal && has_self_attendee && !is_organizer;

                    let (has_pending_op, pending_op_error) = event_ops
                        .get(&row.id)
                        .cloned()
                        .unwrap_or((false, None));

                    let (event_start_iso, event_end_iso) = format_event_wall_iso(
                        row.start_ms,
                        row.end_ms,
                        &row.event_tz,
                        row.all_day,
                        &row.start_date,
                        &row.end_date,
                    );

                    events.push(CalendarEventRecord {
                        id: row.id,
                        source_id: row.source_id,
                        account_id: row.account_id,
                        account_email: row.account_email,
                        calendar_title: row.source_title,
                        remote_id: row.remote_id,
                        ical_uid: row.ical_uid,
                        recurring_event_id: row.recurring_event_id,
                        title: row.title,
                        start_ms: row.start_ms,
                        end_ms: row.end_ms,
                        start_date: proj.start_date,
                        end_date: proj.end_date,
                        start_min: proj.start_min,
                        end_min: proj.end_min,
                        all_day: row.all_day,
                        event_tz: row.event_tz,
                        event_start_iso,
                        event_end_iso,
                        time_label: proj.time_label,
                        when_label: proj.when_label,
                        location: row.location,
                        description_plain: row.description_plain,
                        description_doc,
                        organizer_email: row.organizer_email,
                        organizer_name: row.organizer_name,
                        attendees,
                        self_response: RsvpStatus::from_str_lossy(&row.self_response),
                        status: row.status,
                        event_type: row.event_type,
                        visibility: row.visibility,
                        transparent: row.transparency == "transparent",
                        recurrence_summary,
                        recurrence_rules,
                        reminders_summary,
                        video_url: row.video_url,
                        video_provider: row.video_provider,
                        html_link: row.html_link,
                        etag: row.etag,
                        is_primary_calendar: row.source_is_primary,
                        can_edit,
                        can_rsvp,
                        can_delete,
                        is_organizer,
                        guests_can_modify,
                        guests_can_invite,
                        guests_can_see_other_guests,
                        has_pending_op,
                        pending_op_error,
                    });
                }
            }

            // Load local drafts.
            let mut drafts = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, source_id, event_id, revision, form_json, base_etag,
                            state, last_error, updated_at
                     FROM calendar_drafts
                     WHERE state != 'saved'
                     ORDER BY updated_at DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, i64>(8)?,
                    ))
                })?;
                for (id, source_id, event_id, revision, form_json, base_etag, state, last_error, updated_at) in
                    rows.flatten()
                {
                    let payload = decode_draft_payload(&form_json, &source_id);
                    let (last_op_id, can_retry_op) = draft_ops
                        .get(&id)
                        .map(|(oid, cr)| (Some(oid.clone()), *cr))
                        .unwrap_or((None, false));
                    let is_recurring_event = event_id
                        .as_deref()
                        .and_then(|eid| events.iter().find(|e| e.id == eid))
                        .is_some_and(|e| e.is_recurring());
                    drafts.push(CalendarDraftRecord {
                        id,
                        event_id,
                        revision,
                        form: payload.form,
                        initial_notes: payload.initial_notes,
                        initial_form: payload.initial_form,
                        client_event_id: payload.client_event_id,
                        base_etag,
                        conflict_remote_etag: payload.conflict_remote_etag,
                        pending_zone_conversion: payload.pending_zone_conversion,
                        lifecycle: CalendarDraftLifecycle::from_str_lossy(&state),
                        last_error,
                        last_op_id,
                        can_retry_op,
                        is_recurring_event,
                        meet_status_label: None,
                        updated_at_ms: updated_at,
                    });
                }
            }

            // Load recent availability records.
            let mut availabilities = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, draft_id, account_id, request_json, coverage_json, state, checked_at, last_error
                     FROM calendar_availability
                     ORDER BY checked_at DESC
                     LIMIT 25",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })?;
                for (id, draft_id, account_id, req_json, cov_json, state, checked_at, last_error) in
                    rows.flatten()
                {
                    let req: Value = serde_json::from_str(&req_json).unwrap_or(Value::Null);
                    let tracks: Vec<AvailabilityTrack> =
                        serde_json::from_str(&cov_json).unwrap_or_default();
                    availabilities.push(CalendarAvailabilityRecord {
                        id,
                        draft_id,
                        account_id,
                        date: req
                            .get("date")
                            .and_then(|v| v.as_str())
                            .unwrap_or(&today_date)
                            .to_string(),
                        window_start_min: req
                            .get("window_start_min")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(8 * 60) as u16,
                        window_end_min: req
                            .get("window_end_min")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(19 * 60) as u16,
                        duration_mins: req
                            .get("duration_mins")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(30) as u16,
                        zone: req
                            .get("zone")
                            .and_then(|v| v.as_str())
                            .unwrap_or(display_zone)
                            .to_string(),
                        guests_fingerprint: req
                            .get("guests_fingerprint")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        state,
                        checked_at_ms: checked_at,
                        last_error,
                        tracks,
                    });
                }
            }

            // Local autocomplete: known locations & known guests (calendar + non-spam Mail + accounts).
            let known_locations = load_known_locations(conn);
            let known_guests = load_known_guests(conn);

            let sync_row = sync_state_inner(conn)?;
            let window_start_date = ms_to_utc_date(sync_row.window_start_ms);
            let window_end_date = ms_to_utc_date(sync_row.window_end_ms);
            let sync = CalendarSyncStatus {
                window_start_date,
                window_end_date,
                syncing: sync_row.requested_gen > sync_row.completed_gen,
                last_synced_label: format_relative_sync_label(sync_row.last_synced_at, now_ms),
                last_error: sync_row.last_error,
                pending_ops_count,
            };

            Ok(CalendarHydration {
                live_mode,
                display_zone: display_zone.to_string(),
                today_date,
                now_min,
                now_ms,
                sources,
                events,
                drafts,
                availabilities,
                known_locations,
                known_guests,
                sync,
            })
        })
    }
}

// =============================================================================
// Schema initialization & Helpers
// =============================================================================

pub fn init_calendar_schema(conn: &Connection) -> CalendarDbResult<()> {
    // Always ensure shared `accounts` table exists & has Calendar columns.
    migrate_accounts_schema(conn)?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS calendar_sources (
            id TEXT PRIMARY KEY,
            account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            remote_id TEXT NOT NULL,
            title TEXT NOT NULL,
            time_zone TEXT NOT NULL DEFAULT 'UTC',
            access_role TEXT NOT NULL DEFAULT 'reader',
            is_primary INTEGER NOT NULL DEFAULT 0,
            supports_meet INTEGER NOT NULL DEFAULT 0,
            visible INTEGER NOT NULL DEFAULT 1,
            active INTEGER NOT NULL DEFAULT 1,
            last_synced_at INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            UNIQUE(account_id, remote_id)
        );

        CREATE TABLE IF NOT EXISTS calendar_events (
            id TEXT PRIMARY KEY,
            source_id TEXT NOT NULL REFERENCES calendar_sources(id) ON DELETE CASCADE,
            remote_id TEXT NOT NULL,
            ical_uid TEXT NOT NULL DEFAULT '',
            recurring_event_id TEXT,
            title TEXT NOT NULL DEFAULT '',
            start_ms INTEGER NOT NULL,
            end_ms INTEGER NOT NULL,
            start_date TEXT NOT NULL,
            end_date TEXT NOT NULL,
            all_day INTEGER NOT NULL DEFAULT 0,
            event_tz TEXT NOT NULL DEFAULT 'UTC',
            location TEXT NOT NULL DEFAULT '',
            description_plain TEXT NOT NULL DEFAULT '',
            description_html TEXT NOT NULL DEFAULT '',
            description_doc_json TEXT,
            doc_version INTEGER NOT NULL DEFAULT 1,
            organizer_email TEXT NOT NULL DEFAULT '',
            organizer_name TEXT NOT NULL DEFAULT '',
            attendees_json TEXT NOT NULL DEFAULT '[]',
            guests_search TEXT NOT NULL DEFAULT '',
            self_response TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'confirmed',
            event_type TEXT NOT NULL DEFAULT 'default',
            visibility TEXT NOT NULL DEFAULT 'default',
            transparency TEXT NOT NULL DEFAULT 'opaque',
            video_url TEXT,
            video_provider TEXT,
            html_link TEXT,
            etag TEXT NOT NULL DEFAULT '',
            raw_json TEXT NOT NULL DEFAULT '{}',
            active INTEGER NOT NULL DEFAULT 1,
            UNIQUE(source_id, remote_id)
        );

        CREATE INDEX IF NOT EXISTS idx_calendar_events_range
            ON calendar_events(start_ms, end_ms);
        CREATE INDEX IF NOT EXISTS idx_calendar_events_source_start
            ON calendar_events(source_id, start_ms);

        CREATE VIRTUAL TABLE IF NOT EXISTS calendar_events_fts USING fts5(
            event_id UNINDEXED,
            title,
            location,
            description_plain,
            organizer_name,
            organizer_email,
            guests_search
        );

        CREATE TRIGGER IF NOT EXISTS trg_calendar_events_ai AFTER INSERT ON calendar_events BEGIN
            INSERT INTO calendar_events_fts(
                event_id, title, location, description_plain, organizer_name, organizer_email, guests_search
            ) VALUES (
                NEW.id, NEW.title, NEW.location, NEW.description_plain,
                NEW.organizer_name, NEW.organizer_email, NEW.guests_search
            );
        END;

        CREATE TRIGGER IF NOT EXISTS trg_calendar_events_au AFTER UPDATE ON calendar_events BEGIN
            DELETE FROM calendar_events_fts WHERE event_id = OLD.id;
            INSERT INTO calendar_events_fts(
                event_id, title, location, description_plain, organizer_name, organizer_email, guests_search
            ) SELECT
                NEW.id, NEW.title, NEW.location, NEW.description_plain,
                NEW.organizer_name, NEW.organizer_email, NEW.guests_search
              WHERE NEW.active = 1;
        END;

        CREATE TRIGGER IF NOT EXISTS trg_calendar_events_ad AFTER DELETE ON calendar_events BEGIN
            DELETE FROM calendar_events_fts WHERE event_id = OLD.id;
        END;

        CREATE TABLE IF NOT EXISTS calendar_drafts (
            id TEXT PRIMARY KEY,
            source_id TEXT NOT NULL,
            event_id TEXT,
            revision INTEGER NOT NULL DEFAULT 1,
            form_json TEXT NOT NULL,
            base_etag TEXT NOT NULL DEFAULT '',
            base_raw_json TEXT NOT NULL DEFAULT '{}',
            state TEXT NOT NULL DEFAULT 'draft',
            last_error TEXT,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS calendar_pending_ops (
            id TEXT PRIMARY KEY,
            account_id TEXT NOT NULL,
            source_id TEXT NOT NULL,
            draft_id TEXT,
            event_id TEXT,
            op_kind TEXT NOT NULL,
            client_event_id TEXT NOT NULL DEFAULT '',
            split_event_id TEXT NOT NULL DEFAULT '',
            payload_json TEXT NOT NULL,
            base_etag TEXT NOT NULL DEFAULT '',
            effect_id INTEGER,
            state TEXT NOT NULL DEFAULT 'pending',
            uncertain INTEGER NOT NULL DEFAULT 0,
            attempts INTEGER NOT NULL DEFAULT 0,
            next_retry_at INTEGER NOT NULL DEFAULT 0,
            result_json TEXT NOT NULL DEFAULT '{}',
            last_error TEXT,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS calendar_sync_state (
            id INTEGER PRIMARY KEY CHECK(id = 1),
            window_start_ms INTEGER NOT NULL DEFAULT 0,
            window_end_ms INTEGER NOT NULL DEFAULT 0,
            requested_gen INTEGER NOT NULL DEFAULT 0,
            completed_gen INTEGER NOT NULL DEFAULT 0,
            last_synced_at INTEGER NOT NULL DEFAULT 0,
            last_error TEXT
        );

        INSERT OR IGNORE INTO calendar_sync_state (
            id, window_start_ms, window_end_ms, requested_gen, completed_gen, last_synced_at, last_error
        ) VALUES (1, 0, 0, 0, 0, 0, NULL);

        CREATE TABLE IF NOT EXISTS calendar_availability (
            id TEXT PRIMARY KEY,
            draft_id TEXT NOT NULL DEFAULT '',
            account_id TEXT NOT NULL,
            request_json TEXT NOT NULL,
            coverage_json TEXT NOT NULL DEFAULT '[]',
            slots_json TEXT NOT NULL DEFAULT '[]',
            details_json TEXT NOT NULL DEFAULT '{}',
            state TEXT NOT NULL DEFAULT 'pending',
            checked_at INTEGER NOT NULL DEFAULT 0,
            last_error TEXT
        );",
    )?;

    let ver = app_migration_version(conn, "calendar")?;
    if ver < 2 {
        // Migrate persisted event `description_doc_json` rows to `CALENDAR_DOC_VERSION` (strict RichDoc v6 schema).
        let mut stmt = conn.prepare(
            "SELECT id, description_html, description_plain
             FROM calendar_events
             WHERE doc_version < ?1",
        )?;
        let stale_rows: Vec<(String, String, String)> = stmt
            .query_map(params![CALENDAR_DOC_VERSION], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        conn.execute_batch("SAVEPOINT calendar_mig_v2;")?;
        let mig_res = (|| -> CalendarDbResult<()> {
            for (id, desc_html, desc_plain_existing) in stale_rows {
                let raw = if !desc_html.trim().is_empty() {
                    desc_html.as_str()
                } else {
                    desc_plain_existing.as_str()
                };
                let (_, desc_doc) = parse_event_description(raw);
                let desc_doc_json = desc_doc
                    .as_ref()
                    .and_then(|d| serde_json::to_string(d).ok());
                conn.execute(
                    "UPDATE calendar_events
                     SET description_doc_json = ?2, doc_version = ?3
                     WHERE id = ?1",
                    params![id, desc_doc_json, CALENDAR_DOC_VERSION],
                )?;
            }
            set_app_migration_version(conn, "calendar", CALENDAR_SCHEMA_VERSION)?;
            Ok(())
        })();
        match mig_res {
            Ok(()) => conn.execute_batch("RELEASE SAVEPOINT calendar_mig_v2;")?,
            Err(err) => {
                let _ = conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT calendar_mig_v2; RELEASE SAVEPOINT calendar_mig_v2;",
                );
                return Err(err);
            }
        }
    } else if ver < CALENDAR_SCHEMA_VERSION {
        set_app_migration_version(conn, "calendar", CALENDAR_SCHEMA_VERSION)?;
    }
    Ok(())
}

fn upsert_event_in_tx(
    tx: &rusqlite::Transaction<'_>,
    source_id: &str,
    ev: &ProviderEvent,
) -> CalendarDbResult<String> {
    let existing: Option<(String, String, String, i64, String, i64)> = tx
        .query_row(
            "SELECT id, etag, raw_json, active, event_tz, doc_version FROM calendar_events WHERE source_id = ?1 AND remote_id = ?2",
            params![source_id, ev.remote_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;

    // Diff before writing: skip unchanged active rows so periodic sync causes ZERO FTS5 delete+reinsert churn!
    if let Some((
        ref existing_id,
        ref existing_etag,
        ref existing_raw,
        active,
        ref existing_tz,
        existing_doc_version,
    )) = existing
        && active == 1
        && existing_etag == &ev.etag
        && existing_raw == &ev.raw_json
        && existing_tz == &ev.event_tz
        && existing_doc_version == CALENDAR_DOC_VERSION
    {
        return Ok(existing_id.clone());
    }

    let (desc_plain, desc_doc) = parse_event_description(&ev.description_raw);
    let desc_doc_json = desc_doc
        .as_ref()
        .and_then(|d| serde_json::to_string(d).ok());

    let id = existing.map(|(id, ..)| id).unwrap_or_else(new_uuidv7);
    tx.execute(
        "INSERT INTO calendar_events (
            id, source_id, remote_id, ical_uid, recurring_event_id, title,
            start_ms, end_ms, start_date, end_date, all_day, event_tz,
            location, description_plain, description_html, description_doc_json, doc_version,
            organizer_email, organizer_name, attendees_json, guests_search, self_response,
            status, event_type, visibility, transparency, video_url, video_provider,
            html_link, etag, raw_json, active
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21, ?22,
            ?23, ?24, ?25, ?26, ?27, ?28,
            ?29, ?30, ?31, 1
         )
         ON CONFLICT(source_id, remote_id) DO UPDATE SET
            ical_uid = excluded.ical_uid,
            recurring_event_id = excluded.recurring_event_id,
            title = excluded.title,
            start_ms = excluded.start_ms,
            end_ms = excluded.end_ms,
            start_date = excluded.start_date,
            end_date = excluded.end_date,
            all_day = excluded.all_day,
            event_tz = excluded.event_tz,
            location = excluded.location,
            description_plain = excluded.description_plain,
            description_html = excluded.description_html,
            description_doc_json = excluded.description_doc_json,
            doc_version = excluded.doc_version,
            organizer_email = excluded.organizer_email,
            organizer_name = excluded.organizer_name,
            attendees_json = excluded.attendees_json,
            guests_search = excluded.guests_search,
            self_response = excluded.self_response,
            status = excluded.status,
            event_type = excluded.event_type,
            visibility = excluded.visibility,
            transparency = excluded.transparency,
            video_url = excluded.video_url,
            video_provider = excluded.video_provider,
            html_link = excluded.html_link,
            etag = excluded.etag,
            raw_json = excluded.raw_json,
            active = 1",
        params![
            id,
            source_id,
            ev.remote_id,
            ev.ical_uid,
            ev.recurring_event_id,
            ev.title,
            ev.start_ms,
            ev.end_ms,
            ev.start_date,
            ev.end_date,
            if ev.all_day { 1 } else { 0 },
            ev.event_tz,
            ev.location,
            desc_plain,
            ev.description_raw,
            desc_doc_json,
            CALENDAR_DOC_VERSION,
            ev.organizer_email,
            ev.organizer_name,
            ev.attendees_json,
            ev.guests_search,
            ev.self_response,
            ev.status,
            ev.event_type,
            ev.visibility,
            ev.transparency,
            ev.video_url,
            ev.video_provider,
            ev.html_link,
            ev.etag,
            ev.raw_json,
        ],
    )?;
    Ok(id)
}

fn list_sources_inner(
    conn: &Connection,
    account_id: Option<&str>,
) -> CalendarDbResult<Vec<StoredSourceRow>> {
    let mut out = Vec::new();
    if let Some(aid) = account_id {
        let mut stmt = conn.prepare(
            "SELECT s.id, s.account_id, a.email, s.remote_id, s.title, s.time_zone,
                    s.access_role, s.is_primary, s.supports_meet, s.visible, s.active,
                    s.last_synced_at, s.last_error
             FROM calendar_sources s
             JOIN accounts a ON a.id = s.account_id
             WHERE s.active = 1 AND a.calendar_enabled = 1 AND s.account_id = ?1
             ORDER BY s.is_primary DESC, s.title ASC",
        )?;
        let rows = stmt.query_map(params![aid], row_to_source)?;
        for r in rows.flatten() {
            out.push(r);
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT s.id, s.account_id, a.email, s.remote_id, s.title, s.time_zone,
                    s.access_role, s.is_primary, s.supports_meet, s.visible, s.active,
                    s.last_synced_at, s.last_error
             FROM calendar_sources s
             JOIN accounts a ON a.id = s.account_id
             WHERE s.active = 1 AND a.calendar_enabled = 1
             ORDER BY s.is_primary DESC, a.email ASC, s.title ASC",
        )?;
        let rows = stmt.query_map([], row_to_source)?;
        for r in rows.flatten() {
            out.push(r);
        }
    }
    Ok(out)
}

fn row_to_source(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredSourceRow> {
    let role_raw: String = r.get(6)?;
    Ok(StoredSourceRow {
        id: r.get(0)?,
        account_id: r.get(1)?,
        account_email: r.get(2)?,
        remote_id: r.get(3)?,
        title: r.get(4)?,
        time_zone: r.get(5)?,
        access_role: CalendarAccessRole::from_str_lossy(&role_raw),
        is_primary: r.get::<_, i64>(7)? != 0,
        supports_meet: r.get::<_, i64>(8)? != 0,
        visible: r.get::<_, i64>(9)? != 0,
        active: r.get::<_, i64>(10)? != 0,
        last_synced_at: r.get(11)?,
        last_error: r.get(12)?,
    })
}

fn row_to_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEventRow> {
    let role_raw: String = r.get(6)?;
    Ok(StoredEventRow {
        id: r.get(0)?,
        source_id: r.get(1)?,
        account_id: r.get(2)?,
        account_email: r.get(3)?,
        source_remote_id: r.get(4)?,
        source_title: r.get(5)?,
        source_access_role: CalendarAccessRole::from_str_lossy(&role_raw),
        source_is_primary: r.get::<_, i64>(7)? != 0,
        remote_id: r.get(8)?,
        ical_uid: r.get(9)?,
        recurring_event_id: r.get(10)?,
        title: r.get(11)?,
        start_ms: r.get(12)?,
        end_ms: r.get(13)?,
        start_date: r.get(14)?,
        end_date: r.get(15)?,
        all_day: r.get::<_, i64>(16)? != 0,
        event_tz: r.get(17)?,
        location: r.get(18)?,
        description_plain: r.get(19)?,
        description_html: r.get(20)?,
        description_doc_json: r.get(21)?,
        organizer_email: r.get(22)?,
        organizer_name: r.get(23)?,
        attendees_json: r.get(24)?,
        self_response: r.get(25)?,
        status: r.get(26)?,
        event_type: r.get(27)?,
        visibility: r.get(28)?,
        transparency: r.get(29)?,
        video_url: r.get(30)?,
        video_provider: r.get(31)?,
        html_link: r.get(32)?,
        etag: r.get(33)?,
        raw_json: r.get(34)?,
    })
}

fn row_to_pending_op(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredPendingOp> {
    Ok(StoredPendingOp {
        id: r.get(0)?,
        account_id: r.get(1)?,
        source_id: r.get(2)?,
        draft_id: r.get(3)?,
        event_id: r.get(4)?,
        op_kind: r.get(5)?,
        client_event_id: r.get(6)?,
        split_event_id: r.get(7)?,
        payload_json: r.get(8)?,
        base_etag: r.get(9)?,
        effect_id: r.get(10)?,
        state: r.get(11)?,
        uncertain: r.get::<_, i64>(12)? != 0,
        attempts: r.get(13)?,
        next_retry_at: r.get(14)?,
        result_json: r.get(15)?,
        last_error: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

fn get_pending_op_inner(conn: &Connection, op_id: &str) -> CalendarDbResult<Option<StoredPendingOp>> {
    conn.query_row(
        "SELECT id, account_id, source_id, draft_id, event_id, op_kind,
                client_event_id, split_event_id, payload_json, base_etag,
                effect_id, state, uncertain, attempts, next_retry_at,
                result_json, last_error, updated_at
         FROM calendar_pending_ops WHERE id = ?1",
        params![op_id],
        row_to_pending_op,
    )
    .optional()
    .map_err(CalendarDbError::from)
}

fn latest_op_for_draft(conn: &Connection, draft_id: &str) -> CalendarDbResult<(Option<String>, bool)> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, state FROM calendar_pending_ops
             WHERE draft_id = ?1 ORDER BY updated_at DESC LIMIT 1",
            params![draft_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((id, st)) => (Some(id), st == "failed"),
        None => (None, false),
    })
}

fn sync_state_inner(conn: &Connection) -> CalendarDbResult<SyncStateRow> {
    conn.query_row(
        "SELECT window_start_ms, window_end_ms, requested_gen, completed_gen, last_synced_at, last_error
         FROM calendar_sync_state WHERE id = 1",
        [],
        |r| {
            Ok(SyncStateRow {
                window_start_ms: r.get(0)?,
                window_end_ms: r.get(1)?,
                requested_gen: r.get(2)?,
                completed_gen: r.get(3)?,
                last_synced_at: r.get(4)?,
                last_error: r.get(5)?,
            })
        },
    )
    .map_err(CalendarDbError::from)
}

pub fn extract_recurrence_rules(raw_json: &str) -> Vec<String> {
    serde_json::from_str::<Value>(raw_json)
        .ok()
        .and_then(|v| v.get("recurrence").and_then(|a| a.as_array()).cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn build_fts5_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter_map(|tok| {
            let cleaned: String = tok
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '@' | '.' | '_' | '-'))
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\"*"))
            }
        })
        .collect();
    tokens.join(" AND ")
}

fn format_relative_sync_label(synced_at_ms: i64, now_ms: i64) -> String {
    if synced_at_ms <= 0 {
        return "Not synced".into();
    }
    let delta_s = ((now_ms - synced_at_ms) / 1000).max(0);
    if delta_s < 45 {
        "Just now".into()
    } else if delta_s < 3600 {
        format!("{}m ago", delta_s / 60)
    } else if delta_s < 86_400 {
        format!("{}h ago", delta_s / 3600)
    } else {
        format!("{}d ago", delta_s / 86_400)
    }
}

fn ms_to_utc_date(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn load_known_locations(conn: &Connection) -> Vec<String> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT location FROM calendar_events
         WHERE active = 1 AND TRIM(location) != ''
         ORDER BY start_ms DESC LIMIT 40",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |r| r.get::<_, String>(0))
        .ok()
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn load_known_guests(conn: &Connection) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    let mut push_email = |email: &str| {
        let e = email.trim().to_ascii_lowercase();
        if e.contains('@') && !e.contains(char::is_whitespace) && seen.insert(e.clone()) {
            out.push(e);
        }
    };

    // 1. Calendar organizers & attendees.
    if let Ok(mut stmt) = conn.prepare(
        "SELECT organizer_email, attendees_json FROM calendar_events
         WHERE active = 1 ORDER BY start_ms DESC LIMIT 200",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        for (org, att_json) in rows.flatten() {
            push_email(&org);
            if let Ok(atts) = serde_json::from_str::<Vec<CalendarAttendee>>(&att_json) {
                for a in atts {
                    push_email(&a.email);
                }
            }
        }
    }

    // 2. Non-spam Mail messages (if `messages` table exists in unified superapp.db).
    if let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT m.sender_email
         FROM messages m
         JOIN threads t ON t.id = m.thread_id
         WHERE t.folder != 'Spam' AND t.folder != 'Trash' AND TRIM(m.sender_email) != ''
         ORDER BY m.received_at DESC LIMIT 100",
    ) && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for email in rows.flatten() {
            push_email(&email);
        }
    }

    // 3. Connected account emails.
    if let Ok(mut stmt) = conn.prepare("SELECT email FROM accounts")
        && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for email in rows.flatten() {
            push_email(&email);
        }
    }

    out.truncate(120);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use superapp_core::registry::default_registry;
    use superapp_storage::verify_schema_parity;
    use tempfile::tempdir;

    #[test]
    fn calendar_sqlite_schema_matches_declarative_registry_100_percent() {
        let dir = tempdir().unwrap();
        let db = CalendarDb::open(dir.path().join("superapp.db")).unwrap();
        db.with_conn(|conn| {
            verify_schema_parity(conn, default_registry(), "calendar")
                .map_err(|e| CalendarDbError::Message(e.join("; ")))?;
            verify_schema_parity(conn, default_registry(), "accounts")
                .map_err(|e| CalendarDbError::Message(e.join("; ")))?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn atomic_window_replacement_and_fts5_search_roundtrip() {
        let dir = tempdir().unwrap();
        let db = CalendarDb::open(dir.path().join("superapp.db")).unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, provider, email, calendar_enabled) VALUES ('gm:a@co.com', 'gmail', 'a@co.com', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let sources = db
            .upsert_sources_for_account(
                "gm:a@co.com",
                &[ProviderCalendar {
                    remote_id: "primary".into(),
                    title: "Work".into(),
                    time_zone: "UTC".into(),
                    access_role: CalendarAccessRole::Owner,
                    is_primary: true,
                    supports_meet: true,
                }],
                1000,
            )
            .unwrap();
        assert_eq!(sources.len(), 1);
        let sid = &sources[0].id;

        let ev = ProviderEvent {
            remote_id: "ev-1".into(),
            ical_uid: "uid-1".into(),
            recurring_event_id: None,
            title: "Architecture Review".into(),
            start_ms: 1_781_517_600_000,
            end_ms: 1_781_521_200_000,
            start_date: "2026-06-15".into(),
            end_date: "2026-06-15".into(),
            all_day: false,
            event_tz: "UTC".into(),
            location: "Room 4B".into(),
            description_raw: "Discuss quarterly roadmap".into(),
            organizer_email: "a@co.com".into(),
            organizer_name: "Alice".into(),
            attendees_json: "[]".into(),
            guests_search: "Bob bob@co.com".into(),
            self_response: "accepted".into(),
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparency: "opaque".into(),
            video_url: Some("https://meet.google.com/abc-defg-hij".into()),
            video_provider: Some("Google Meet".into()),
            html_link: Some("https://calendar.google.com/event?eid=1".into()),
            etag: "\"etag-1\"".into(),
            raw_json: "{}".into(),
        };

        db.replace_events_in_window(sid, 1_781_000_000_000, 1_782_000_000_000, &[ev], 2000)
            .unwrap();

        let hits = db.search_event_ids_fts("roadmap").unwrap();
        assert_eq!(hits.len(), 1);
        let snap = db.hydrate_snapshot("UTC", 2500).unwrap();
        assert!(snap.live_mode);
        assert_eq!(snap.events.len(), 1);
        assert_eq!(snap.events[0].title, "Architecture Review");
        assert!(snap.known_locations.contains(&"Room 4B".to_string()));
    }

    #[test]
    fn migration_v2_rebuilds_stale_calendar_event_description_docs() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let db = CalendarDb::open(&db_path).unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, provider, email, calendar_enabled) VALUES ('gm:a@co.com', 'gmail', 'a@co.com', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let sources = db
            .upsert_sources_for_account(
                "gm:a@co.com",
                &[ProviderCalendar {
                    remote_id: "primary".into(),
                    title: "Work".into(),
                    time_zone: "UTC".into(),
                    access_role: CalendarAccessRole::Owner,
                    is_primary: true,
                    supports_meet: true,
                }],
                1000,
            )
            .unwrap();
        let sid = &sources[0].id;
        let ev = ProviderEvent {
            remote_id: "ev-mig".into(),
            ical_uid: "uid-mig".into(),
            recurring_event_id: None,
            title: "Sync".into(),
            start_ms: 1_781_517_600_000,
            end_ms: 1_781_521_200_000,
            start_date: "2026-06-15".into(),
            end_date: "2026-06-15".into(),
            all_day: false,
            event_tz: "UTC".into(),
            location: String::new(),
            description_raw: "<p>Agenda at <a href=\"https://example.com/agenda\">doc</a></p>".into(),
            organizer_email: "a@co.com".into(),
            organizer_name: "Alice".into(),
            attendees_json: "[]".into(),
            guests_search: String::new(),
            self_response: "accepted".into(),
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparency: "opaque".into(),
            video_url: None,
            video_provider: None,
            html_link: None,
            etag: "\"etag-mig\"".into(),
            raw_json: "{}".into(),
        };
        db.replace_events_in_window(sid, 1_781_000_000_000, 1_782_000_000_000, &[ev], 2000)
            .unwrap();

        // Simulate a v1 calendar DB holding pre-v6 RichDoc JSON (missing `truncate` on Paragraph).
        let v5_doc_json = r#"{"mode":"Reader","blocks":[{"Paragraph":{"align":"Left","spans":[{"Text":{"text":"Old"}}]}}],"fallback_note":null}"#;
        assert!(
            serde_json::from_str::<RichDoc>(v5_doc_json).is_err(),
            "strict RichDoc schema must reject pre-v6 Paragraph JSON"
        );
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE calendar_events SET description_doc_json = ?1, doc_version = 1",
                params![v5_doc_json],
            )?;
            set_app_migration_version(conn, "calendar", 1)?;
            Ok(())
        })
        .unwrap();
        drop(db);

        // Re-opening runs migration v2 and re-parses description_doc_json to CALENDAR_DOC_VERSION = 2.
        let db2 = CalendarDb::open(&db_path).unwrap();
        let (mig_ver, doc_ver): (i64, i64) = db2
            .with_conn(|conn| {
                let mv = app_migration_version(conn, "calendar")?;
                let dv: i64 = conn.query_row(
                    "SELECT doc_version FROM calendar_events WHERE remote_id = 'ev-mig'",
                    [],
                    |r| r.get(0),
                )?;
                Ok((mv, dv))
            })
            .unwrap();
        assert_eq!(mig_ver, CALENDAR_SCHEMA_VERSION);
        assert_eq!(doc_ver, CALENDAR_DOC_VERSION);

        let snap = db2.hydrate_snapshot("UTC", 2500).unwrap();
        assert_eq!(snap.events.len(), 1);
        let doc = snap.events[0]
            .description_doc
            .as_ref()
            .expect("migrated event must deserialize strictly into RichDoc");
        assert!(!doc.blocks.is_empty());
    }
}
