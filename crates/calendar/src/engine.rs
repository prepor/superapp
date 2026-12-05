//! Unified asynchronous `CalendarEngine` runtime shared by macOS (`superapp-desktop`),
//! Android Galaxy Fold 8 (`superapp-android-jni`), and Agents (`superapp-agents`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use superapp_accounts::{
    GoogleTokenManager, SharedAccountRow, list_calendar_enabled_accounts,
    set_account_calendar_error,
};
use superapp_core::calendar_model::{
    AvailabilityTrack, CalendarAccessRole, CalendarDraftForm, CalendarDraftLifecycle,
    CalendarDraftRecord, CalendarHydration, RecurrenceScope, RsvpStatus, TrackBusyBlock,
    TrackCoverage, compute_availability_suggestions, draft_guest_fingerprint, format_hm,
};
use superapp_core::effects::Effect;
use superapp_storage::new_uuidv7;
use tokio::sync::mpsc;

use crate::dates::{
    convert_local_range_between_zones, day_window_utc_bounds, extract_rrule_count,
    format_utc_in_zone_rfc3339, generate_google_base32hex_id, local_system_zone,
    parse_all_day_range, parse_date_window_bounds_ms, parse_guests_csv, parse_iana_zone,
    parse_reminders_json, parse_user_datetime, prepare_following_split_rules,
    rewrite_rrule_with_remaining_count, utc_interval_to_day_minutes, validate_recurrence_rules,
};
use crate::db::{
    BuiltDraftOp, CalendarDb, CalendarDbError, StoredEventRow, StoredPendingOp, StoredSourceRow,
};
use crate::google::GoogleCalendarProvider;
use crate::provider::{
    CalendarProvider, ProviderError, ProviderEvent, ProviderFreeBusyRequest, SendUpdates,
};

const ROLLING_PAST_DAYS: i64 = 90;
const ROLLING_FUTURE_DAYS: i64 = 365;

/// Events emitted by `CalendarEngine` to wake GPUI (`cx.notify`) or Android JNI.
#[derive(Clone, Debug)]
pub enum CalendarEvent {
    Hydrated(Box<CalendarHydration>),
    EffectOutcome {
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    },
    AvailabilityUpdated {
        availability_id: String,
        draft_id: String,
    },
}

/// Configurable worker timers and retry pacing (`production()` by default; `manual_test()` for tests).
#[derive(Clone, Debug)]
pub struct CalendarSchedule {
    pub sync_interval: Option<Duration>,
    pub op_retry_base_ms: i64,
    pub max_auto_retries: i64,
}

impl Default for CalendarSchedule {
    fn default() -> Self {
        Self::production()
    }
}

impl CalendarSchedule {
    pub fn production() -> Self {
        Self {
            // 5-minute background cadence per CALENDAR_SPEC.md (not 60s full-window churn!).
            sync_interval: Some(Duration::from_secs(300)),
            op_retry_base_ms: 5_000,
            max_auto_retries: 3,
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn manual_test() -> Self {
        Self {
            sync_interval: None,
            op_retry_base_ms: 1,
            max_auto_retries: 1,
        }
    }
}

#[derive(Clone, Default)]
struct JobTracker {
    inner: Arc<(Mutex<usize>, Condvar)>,
    panic_msg: Arc<Mutex<Option<String>>>,
}

struct JobGuard {
    inner: Arc<(Mutex<usize>, Condvar)>,
}

impl JobTracker {
    fn begin(&self) -> JobGuard {
        let (lock, _) = &*self.inner;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        JobGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    fn record_panic(&self, msg: String) {
        let mut slot = self.panic_msg.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(msg);
        }
    }

    #[cfg(feature = "test-harness")]
    fn wait_idle(&self, timeout: Duration) -> Result<(), String> {
        let (lock, cv) = &*self.inner;
        let deadline = std::time::Instant::now() + timeout;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "CalendarEngine::wait_idle timed out with {} job(s) remaining",
                    *count
                ));
            }
            let (guard, _) = cv
                .wait_timeout(count, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            count = guard;
        }
        if let Some(msg) = self.panic_msg.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(format!("CalendarEngine worker panicked: {msg}"));
        }
        Ok(())
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.inner;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            cv.notify_all();
        }
    }
}

struct SharedState {
    db: Arc<CalendarDb>,
    token_manager: Arc<GoogleTokenManager>,
    provider: Arc<dyn CalendarProvider>,
    schedule: CalendarSchedule,
    display_zone: Mutex<String>,
    auto_refresh_zone: bool,
    events: Mutex<Vec<CalendarEvent>>,
    event_seq: AtomicU64,
    on_wake: Arc<dyn Fn() + Send + Sync>,
    tracker: JobTracker,
    /// Serializes sync runs so concurrent `EnsureRange` / `agent_sync` calls never drop range
    /// expansion and always wait for real fetched coverage.
    sync_lock: tokio::sync::Mutex<()>,
    /// Monotonically bumped around local event writes so an in-flight sync listing never reverts
    /// Serializes ALL UI + Agent calendar mutations (`SaveDraft`, `ConvertDraftZone`, `CommitDraft`,
    /// `Update`, `Delete`, `RSVP`, `RetryOp`, `ProcessPendingOps`) through one FIFO lock so UI and
    /// background agent calls can NEVER interleave or allocate duplicate creates!
    write_lock: tokio::sync::Mutex<()>,
    /// Wakes the backoff retry scheduler whenever `record_op_error` schedules a `next_retry_at`.
    retry_wake: Arc<tokio::sync::Notify>,
    /// Deduplicates queued `ProcessPendingOps` wakes so a slow write worker never accumulates
    /// redundant retry-poll commands or hydration bursts.
    retry_dispatch_queued: AtomicBool,
    /// Test-only clock override (Unix ms) when non-zero.
    #[cfg(feature = "test-harness")]
    fixed_now_ms: Mutex<Option<i64>>,
}

impl SharedState {
    fn now_ms(&self) -> i64 {
        #[cfg(feature = "test-harness")]
        if let Some(fixed) = *self.fixed_now_ms.lock().unwrap_or_else(|e| e.into_inner()) {
            return fixed;
        }
        Utc::now().timestamp_millis()
    }

    fn display_zone(&self) -> String {
        self.display_zone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn refresh_system_zone_if_enabled(&self) {
        if !self.auto_refresh_zone {
            return;
        }
        let sys = local_system_zone();
        let mut guard = self.display_zone.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != sys {
            *guard = sys;
        }
    }

    fn push_event(&self, ev: CalendarEvent) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ev);
        self.event_seq.fetch_add(1, Ordering::AcqRel);
        (self.on_wake)();
    }

    fn emit_hydration(&self) {
        let tz = self.display_zone();
        let now_ms = self.now_ms();
        if let Ok(snap) = self.db.hydrate_snapshot(&tz, now_ms) {
            self.push_event(CalendarEvent::Hydrated(Box::new(snap)));
        }
    }

    fn emit_outcome(&self, effect_id: Option<u64>, ok: bool, message: impl Into<String>) {
        self.push_event(CalendarEvent::EffectOutcome {
            effect_id,
            ok,
            message: message.into(),
        });
    }

    async fn access_token_for_account(&self, account_id: &str) -> Result<String, String> {
        self.token_manager
            .ensure_access_token(account_id)
            .await
            .map_err(|e| format!("Google OAuth token error: {e}"))
    }
}

enum WorkerCmd {
    Startup,
    AccountsChanged,
    Effect {
        effect_id: Option<u64>,
        effect: Box<Effect>,
    },
    ProcessPendingOps,
    #[cfg(feature = "test-harness")]
    FlushSync,
}

impl WorkerCmd {
    fn runs_concurrently(&self) -> bool {
        match self {
            Self::Startup | Self::AccountsChanged => true,
            #[cfg(feature = "test-harness")]
            Self::FlushSync => true,
            Self::ProcessPendingOps => false,
            Self::Effect { effect, .. } => matches!(
                effect.as_ref(),
                Effect::CalendarSync { .. }
                    | Effect::CalendarEnsureRange { .. }
                    | Effect::CalendarCheckAvailability { .. }
            ),
        }
    }
}

pub struct CalendarEngine {
    rt: tokio::runtime::Runtime,
    tx: mpsc::UnboundedSender<(WorkerCmd, JobGuard)>,
    state: Arc<SharedState>,
}

impl CalendarEngine {
    pub fn start(
        db_path: PathBuf,
        token_manager: Arc<GoogleTokenManager>,
        on_wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let provider: Arc<dyn CalendarProvider> = Arc::new(
            GoogleCalendarProvider::production().map_err(|e| e.to_string())?,
        );
        Self::start_inner(
            db_path,
            token_manager,
            provider,
            CalendarSchedule::production(),
            local_system_zone(),
            true,
            on_wake,
        )
    }

    #[cfg(feature = "test-harness")]
    pub fn start_with_test_harness(
        db_path: PathBuf,
        token_manager: Arc<GoogleTokenManager>,
        calendar_api_base: String,
        display_zone: String,
        schedule: CalendarSchedule,
        on_wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let provider: Arc<dyn CalendarProvider> = Arc::new(
            GoogleCalendarProvider::with_test_base_url(calendar_api_base, 1),
        );
        Self::start_inner(
            db_path,
            token_manager,
            provider,
            schedule,
            display_zone,
            false,
            on_wake,
        )
    }

    fn start_inner(
        db_path: PathBuf,
        token_manager: Arc<GoogleTokenManager>,
        provider: Arc<dyn CalendarProvider>,
        schedule: CalendarSchedule,
        display_zone: String,
        auto_refresh_zone: bool,
        on_wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let db = Arc::new(CalendarDb::open(&db_path).map_err(|e| e.to_string())?);
        let _ = db.recover_stale_running_ops();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("superapp-calendar")
            .enable_all()
            .build()
            .map_err(|e| format!("calendar tokio runtime failed: {e}"))?;

        let retry_wake = Arc::new(tokio::sync::Notify::new());
        let state = Arc::new(SharedState {
            db,
            token_manager,
            provider,
            schedule: schedule.clone(),
            display_zone: Mutex::new(display_zone),
            auto_refresh_zone,
            events: Mutex::new(Vec::new()),
            event_seq: AtomicU64::new(0),
            on_wake,
            tracker: JobTracker::default(),
            sync_lock: tokio::sync::Mutex::new(()),
            write_lock: tokio::sync::Mutex::new(()),
            retry_wake: Arc::clone(&retry_wake),
            retry_dispatch_queued: AtomicBool::new(false),
            #[cfg(feature = "test-harness")]
            fixed_now_ms: Mutex::new(None),
        });

        let (tx, mut rx) = mpsc::unbounded_channel::<(WorkerCmd, JobGuard)>();
        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<(WorkerCmd, JobGuard)>();
        let worker_state = Arc::clone(&state);
        let loop_tx = tx.clone();

        // Dedicated sequential FIFO write worker: processes ALL mutating commands in strict order
        // under `st.write_lock` WITHOUT blocking concurrent reads/syncs/FreeBusy on the main loop!
        // Each command runs inside a sequentially awaited task so even an unexpected panic is
        // isolated, logged, and NEVER kills the write worker or drops subsequent mutations.
        let write_state = Arc::clone(&state);
        let write_loop_tx = tx.clone();
        rt.spawn(async move {
            while let Some((cmd, guard)) = write_rx.recv().await {
                let st = Arc::clone(&write_state);
                let cmd_tx = write_loop_tx.clone();
                let _guard = guard;
                let _write_guard = write_state.write_lock.lock().await;
                let join = tokio::spawn(async move {
                    handle_worker_cmd(st, cmd, cmd_tx).await;
                });
                if let Err(e) = join.await
                    && e.is_panic()
                {
                    write_state
                        .tracker
                        .record_panic(format!("calendar write worker panic: {e:?}"));
                    write_state.emit_hydration();
                }
            }
        });

        // Dedicated backoff retry wake-up scheduler: wakes at exact `next_retry_at` instead of
        // waiting for the 300s periodic sync tick, deduplicated via `retry_dispatch_queued`!
        let retry_state = Arc::clone(&state);
        let retry_write_tx = write_tx.clone();
        rt.spawn(async move {
            loop {
                let next_at = retry_state
                    .db
                    .next_pending_retry_at_ms()
                    .ok()
                    .flatten();
                match next_at {
                    Some(ts) => {
                        let now = retry_state.now_ms();
                        if ts <= now {
                            if retry_state
                                .retry_dispatch_queued
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                let g = retry_state.tracker.begin();
                                if retry_write_tx.send((WorkerCmd::ProcessPendingOps, g)).is_err() {
                                    retry_state
                                        .retry_dispatch_queued
                                        .store(false, Ordering::Release);
                                    break;
                                }
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                                _ = retry_wake.notified() => {}
                            }
                        } else {
                            let wait_ms = (ts - now).clamp(10, 60_000) as u64;
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                                _ = retry_wake.notified() => {}
                            }
                        }
                    }
                    None => {
                        retry_wake.notified().await;
                    }
                }
            }
        });

        let dispatch_write_tx = write_tx.clone();
        rt.spawn(async move {
            let mut sync_tick = schedule.sync_interval.map(tokio::time::interval);
            if let Some(ref mut iv) = sync_tick {
                iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // Consume initial immediate tick; Startup triggers first sync explicitly.
                iv.tick().await;
            }

            loop {
                tokio::select! {
                    maybe_cmd = rx.recv() => {
                        let Some((cmd, guard)) = maybe_cmd else {
                            break;
                        };
                        let st = Arc::clone(&worker_state);
                        let cmd_tx = loop_tx.clone();
                        // Independent read/sync commands spawn concurrently without blocking writes;
                        // state-mutating commands forward into the dedicated FIFO write worker!
                        if cmd.runs_concurrently() {
                            let join = tokio::spawn(async move {
                                let _guard = guard;
                                handle_worker_cmd(st, cmd, cmd_tx).await;
                            });
                            let st_panic = Arc::clone(&worker_state);
                            tokio::spawn(async move {
                                if let Err(e) = join.await
                                    && e.is_panic()
                                {
                                    st_panic.tracker.record_panic(format!("{e:?}"));
                                }
                            });
                        } else {
                            let _ = dispatch_write_tx.send((cmd, guard));
                        }
                    }
                    _ = async {
                        if let Some(ref mut iv) = sync_tick {
                            iv.tick().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        worker_state.refresh_system_zone_if_enabled();
                        let guard = worker_state.tracker.begin();
                        let _ = dispatch_write_tx.send((WorkerCmd::ProcessPendingOps, guard));
                        let st = Arc::clone(&worker_state);
                        let sync_guard = st.tracker.begin();
                        tokio::spawn(async move {
                            let _g = sync_guard;
                            let _ = run_sync_all(&st, None, None).await;
                        });
                    }
                }
            }
        });

        let eng = Self { rt, tx, state };
        let g = eng.state.tracker.begin();
        let _ = eng.tx.send((WorkerCmd::Startup, g));
        Ok(eng)
    }

    pub fn db_path(&self) -> PathBuf {
        self.state.db.path().to_path_buf()
    }

    pub fn display_zone(&self) -> String {
        self.state.display_zone()
    }

    pub fn now_ms(&self) -> i64 {
        self.state.now_ms()
    }

    pub fn set_display_zone(&self, zone: impl Into<String>) {
        let z = zone.into();
        if parse_iana_zone(&z).is_ok() {
            *self
                .state
                .display_zone
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = z;
            self.state.emit_hydration();
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn set_fixed_now_ms(&self, now_ms: Option<i64>) {
        *self
            .state
            .fixed_now_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = now_ms;
    }

    #[cfg(feature = "test-harness")]
    pub fn wait_idle(&self, timeout: Duration) -> Result<(), String> {
        self.state.tracker.wait_idle(timeout)
    }

    #[cfg(feature = "test-harness")]
    pub fn trigger_pending_ops_now(&self) {
        let g = self.state.tracker.begin();
        let _ = self.tx.send((WorkerCmd::ProcessPendingOps, g));
    }

    #[cfg(feature = "test-harness")]
    pub fn flush_sync_now(&self) {
        let g = self.state.tracker.begin();
        let _ = self.tx.send((WorkerCmd::FlushSync, g));
    }

    pub fn drain_events(&self) -> Vec<CalendarEvent> {
        std::mem::take(&mut *self.state.events.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn notify_accounts_changed(&self) {
        let g = self.state.tracker.begin();
        let _ = self.tx.send((WorkerCmd::AccountsChanged, g));
    }

    pub fn enqueue_effect(&self, effect_id: Option<u64>, effect: Effect) {
        let g = self.state.tracker.begin();
        let _ = self.tx.send((
            WorkerCmd::Effect {
                effect_id,
                effect: Box::new(effect),
            },
            g,
        ));
    }

    /// Synchronous FTS5 search over cached events (safe to call off-network).
    pub fn search_events_fts(&self, query: &str) -> Vec<String> {
        self.state
            .db
            .search_event_ids_fts(query)
            .unwrap_or_default()
    }

    /// Persists a local draft synchronously (used by `AgentEngine` off the UI thread before
    /// resolving `calendar.create_draft` / `calendar.update_draft` so immediate `sql.query` sees it!).
    pub fn persist_draft_sync(&self, draft: &CalendarDraftRecord) -> Result<CalendarDraftRecord, String> {
        let saved = self
            .state
            .db
            .save_draft(draft)
            .map_err(|e| e.to_string())?;
        self.state.emit_hydration();
        Ok(saved)
    }

    pub fn discard_draft_sync(&self, draft_id: &str) -> Result<(), String> {
        self.state
            .db
            .discard_draft(draft_id)
            .map_err(|e| e.to_string())?;
        self.state.emit_hydration();
        Ok(())
    }

    pub fn hydrate_now(&self) -> Result<CalendarHydration, String> {
        self.state
            .db
            .hydrate_snapshot(&self.state.display_zone(), self.state.now_ms())
            .map_err(|e| e.to_string())
    }

    // -------------------------------------------------------------------------
    // Direct synchronous APIs for `superapp-agents` (BackgroundWorker lane)
    // -------------------------------------------------------------------------

    pub fn agent_sync(&self, account_id: Option<String>) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        self.rt.block_on(async move {
            let report = run_sync_all(&st, account_id.as_deref(), None).await;
            let sync = st.db.sync_state().map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": report.is_ok(),
                "error": report.err(),
                "window_start_ms": sync.window_start_ms,
                "window_end_ms": sync.window_end_ms,
                "completed_gen": sync.completed_gen,
                "last_synced_at": sync.last_synced_at,
            }))
        })
    }

    pub fn agent_ensure_range(&self, start_date: &str, end_date: &str) -> Result<Value, String> {
        let (s_ms, e_ms) = parse_date_window_bounds_ms(start_date, end_date)
            .map_err(|e| e.to_string())?;
        let st = Arc::clone(&self.state);
        self.rt.block_on(async move {
            let cur = st.db.sync_state().map_err(|e| e.to_string())?;
            let already_covered = cur.window_start_ms > 0
                && cur.window_start_ms <= s_ms
                && cur.window_end_ms >= e_ms
                && cur.completed_gen >= cur.requested_gen
                && cur.last_error.is_none();
            let sync_err = if !already_covered {
                let _ = st.db.bump_requested_gen();
                run_sync_all(&st, None, Some((s_ms, e_ms))).await.err()
            } else {
                None
            };
            let updated = st.db.sync_state().map_err(|e| e.to_string())?;
            let covered = sync_err.is_none()
                && updated.window_start_ms > 0
                && updated.window_start_ms <= s_ms
                && updated.window_end_ms >= e_ms
                && updated.last_error.is_none()
                && updated.completed_gen >= updated.requested_gen;
            Ok(json!({
                "covered": covered,
                "loading": updated.requested_gen > updated.completed_gen,
                "window_start_ms": updated.window_start_ms,
                "window_end_ms": updated.window_end_ms,
                "last_error": sync_err.or(updated.last_error),
            }))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn agent_check_availability(
        &self,
        account_id: String,
        draft_id: String,
        date: String,
        window_start_min: u16,
        window_end_min: u16,
        duration_mins: u16,
        zone: String,
        guests: Vec<String>,
    ) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        self.rt.block_on(async move {
            let avail_id = new_uuidv7();
            run_check_availability(
                &st,
                avail_id.clone(),
                draft_id,
                account_id,
                date,
                window_start_min,
                window_end_min,
                duration_mins,
                zone,
                guests,
                None,
            )
            .await?;
            let snap = st
                .db
                .hydrate_snapshot(&st.display_zone(), st.now_ms())
                .map_err(|e| e.to_string())?;
            let rec = snap.availabilities.into_iter().find(|a| a.id == avail_id);
            Ok(json!({
                "availability_id": avail_id,
                "record": rec,
            }))
        })
    }

    pub fn agent_create_event(
        &self,
        form: CalendarDraftForm,
    ) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let draft_id = new_uuidv7();
            let draft = CalendarDraftRecord {
                id: draft_id.clone(),
                event_id: None,
                revision: 1,
                form,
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
                updated_at_ms: st.now_ms(),
            };
            st.db.save_draft(&draft).map_err(|e| e.to_string())?;
            let op_id = queue_and_run_commit_draft(&st, &draft_id, 1, None, None)
                .await
                .map_err(CommitDraftError::into_message)?;
            let op = st.db.get_pending_op(&op_id).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": op_id,
                "draft_id": draft_id,
                "state": op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "result": op.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.result_json).ok()),
                "error": op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }

    pub fn agent_commit_draft(&self, draft_id: &str, revision: i64) -> Result<Value, String> {
        self.agent_commit_draft_verified(draft_id, revision, None)
    }

    pub fn agent_commit_draft_verified(
        &self,
        draft_id: &str,
        revision: i64,
        expected_fingerprint: Option<&str>,
    ) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        let did = draft_id.to_string();
        let fp = expected_fingerprint.map(ToString::to_string);
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let op_id =
                queue_and_run_commit_draft(&st, &did, revision, fp.as_deref(), None)
                    .await
                    .map_err(CommitDraftError::into_message)?;
            let op = st.db.get_pending_op(&op_id).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": op_id,
                "draft_id": did,
                "state": op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "result": op.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.result_json).ok()),
                "error": op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }

    pub fn agent_update_event(
        &self,
        event_id: &str,
        etag: &str,
        scope: RecurrenceScope,
        notify: bool,
        patch_fields: Value,
    ) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        let eid = event_id.to_string();
        let et = etag.to_string();
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let op_id = queue_and_run_direct_update(
                &st,
                &eid,
                &et,
                true,
                false,
                scope,
                notify,
                &patch_fields,
                None,
            )
            .await?;
            let op = st.db.get_pending_op(&op_id).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": op_id,
                "event_id": eid,
                "state": op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "result": op.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.result_json).ok()),
                "error": op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }

    pub fn agent_delete_event(
        &self,
        event_id: &str,
        etag: &str,
        scope: RecurrenceScope,
        notify: bool,
    ) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        let eid = event_id.to_string();
        let et = etag.to_string();
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let op_id = queue_and_run_delete(&st, &eid, &et, true, scope, notify, None).await?;
            let op = st.db.get_pending_op(&op_id).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": op_id,
                "event_id": eid,
                "state": op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "error": op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }

    pub fn agent_respond(&self, event_id: &str, response: RsvpStatus) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        let eid = event_id.to_string();
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let op_id = queue_and_run_rsvp(&st, &eid, response, None).await?;
            let op = st.db.get_pending_op(&op_id).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": op_id,
                "event_id": eid,
                "response": response.as_str(),
                "state": op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "error": op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }

    pub fn agent_retry_op(&self, op_id: &str) -> Result<Value, String> {
        let st = Arc::clone(&self.state);
        let oid = op_id.to_string();
        self.rt.block_on(async move {
            let _write_guard = st.write_lock.lock().await;
            let Some(op) = st.db.reset_op_for_retry(&oid).map_err(|e| e.to_string())? else {
                return Err(format!("Pending operation `{oid}` not found"));
            };
            if op.state != "done" {
                process_single_pending_op(&st, op).await;
            }
            st.emit_hydration();
            let final_op = st.db.get_pending_op(&oid).map_err(|e| e.to_string())?;
            Ok(json!({
                "op_id": oid,
                "state": final_op.as_ref().map(|o| o.state.as_str()).unwrap_or("unknown"),
                "result": final_op.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.result_json).ok()),
                "error": final_op.as_ref().and_then(|o| o.last_error.clone()),
            }))
        })
    }
}

// =============================================================================
// Worker Command Dispatch
// =============================================================================

async fn handle_worker_cmd(
    st: Arc<SharedState>,
    cmd: WorkerCmd,
    _cmd_tx: mpsc::UnboundedSender<(WorkerCmd, JobGuard)>,
) {
    match cmd {
        WorkerCmd::Startup => {
            let _ = st.db.purge_disabled_accounts();
            st.emit_hydration();
            let has_accounts = st
                .db
                .with_conn(|c| Ok(list_calendar_enabled_accounts(c)?))
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if has_accounts {
                process_all_runnable_ops(&st).await;
                let _ = run_sync_all(&st, None, None).await;
            }
        }
        WorkerCmd::AccountsChanged => {
            let _ = st.db.purge_disabled_accounts();
            st.emit_hydration();
            let _ = run_sync_all(&st, None, None).await;
        }
        WorkerCmd::ProcessPendingOps => {
            st.retry_dispatch_queued.store(false, Ordering::Release);
            process_all_runnable_ops(&st).await;
        }
        #[cfg(feature = "test-harness")]
        WorkerCmd::FlushSync => {
            let _ = run_sync_all(&st, None, None).await;
        }
        WorkerCmd::Effect { effect_id, effect } => {
            handle_effect(st, effect_id, *effect).await;
        }
    }
}

async fn handle_effect(st: Arc<SharedState>, effect_id: Option<u64>, effect: Effect) {
    match effect {
        Effect::CalendarSync { account_id } => {
            st.refresh_system_zone_if_enabled();
            match run_sync_all(&st, account_id.as_deref(), None).await {
                Ok(()) => st.emit_outcome(effect_id, true, "Calendar synced"),
                Err(e) => st.emit_outcome(effect_id, false, e),
            }
        }
        Effect::CalendarEnsureRange {
            start_date,
            end_date,
        } => {
            let Ok((s_ms, e_ms)) = parse_date_window_bounds_ms(&start_date, &end_date) else {
                st.emit_outcome(effect_id, false, "Invalid calendar date range");
                return;
            };
            let need_sync = st
                .db
                .sync_state()
                .map(|cur| {
                    cur.window_start_ms == 0
                        || s_ms < cur.window_start_ms
                        || e_ms > cur.window_end_ms
                        || cur.last_error.is_some()
                })
                .unwrap_or(true);
            if need_sync {
                let _ = st.db.bump_requested_gen();
                st.emit_hydration();
                match run_sync_all(&st, None, Some((s_ms, e_ms))).await {
                    Ok(()) => st.emit_outcome(effect_id, true, "Expanded calendar range"),
                    Err(e) => st.emit_outcome(effect_id, false, e),
                }
            } else {
                st.emit_outcome(effect_id, true, "Range already cached");
            }
        }
        Effect::CalendarSetSourceVisible { source_id, visible } => {
            match st.db.set_source_visible(&source_id, visible) {
                Ok(()) => {
                    st.emit_hydration();
                    st.emit_outcome(effect_id, true, "Calendar visibility updated");
                }
                Err(e) => st.emit_outcome(effect_id, false, e.to_string()),
            }
        }
        Effect::CalendarSaveDraft { draft } => match st.db.save_draft(&draft) {
            Ok(_) => {
                st.emit_hydration();
                st.emit_outcome(effect_id, true, "Draft saved locally");
            }
            Err(CalendarDbError::AlreadyInProgress(msg)) => {
                st.emit_outcome(effect_id, false, msg);
            }
            Err(e) => st.emit_outcome(effect_id, false, e.to_string()),
        },
        Effect::CalendarConvertDraftZone {
            draft_id,
            expected_revision,
            from_zone,
            to_zone,
            start_local,
            end_local,
        } => {
            let Ok(Some((mut draft, _))) = st.db.get_draft(&draft_id) else {
                st.emit_outcome(effect_id, false, format!("Draft `{draft_id}` not found for zone conversion"));
                return;
            };
            if draft.revision != expected_revision {
                st.emit_outcome(
                    effect_id,
                    false,
                    format!(
                        "Skipped stale zone conversion for `{draft_id}` (expected rev {expected_revision}, current {})",
                        draft.revision
                    ),
                );
                return;
            }
            if draft.lifecycle != CalendarDraftLifecycle::Draft {
                st.emit_outcome(effect_id, false, "Draft is no longer editable");
                return;
            }
            match convert_local_range_between_zones(&start_local, &end_local, &from_zone, &to_zone)
            {
                Ok((exact_start, exact_end)) => {
                    draft.form.start = exact_start;
                    draft.form.end = exact_end;
                    draft.form.zone = to_zone;
                    draft.pending_zone_conversion = false;
                    draft.last_error = None;
                    draft.revision = draft.revision.saturating_add(1);
                    draft.updated_at_ms = st.now_ms();
                    match st.db.save_draft(&draft) {
                        Ok(_) => {
                            st.emit_hydration();
                            st.emit_outcome(effect_id, true, "Converted draft time zone");
                        }
                        Err(e) => {
                            st.emit_hydration();
                            st.emit_outcome(effect_id, false, e.to_string());
                        }
                    }
                }
                Err(e) => {
                    // Fail closed: NEVER leave approximate times committable when the dragged slot
                    // falls inside a nonexistent DST gap or invalid timezone! Clear approximate
                    // start/end, mark Failed with explicit error so the user enters a valid time.
                    let msg = format!(
                        "Selected time is invalid in {from_zone} ({e}) — enter a valid start/end time"
                    );
                    draft.form.start.clear();
                    draft.form.end.clear();
                    draft.pending_zone_conversion = false;
                    draft.lifecycle = CalendarDraftLifecycle::Failed;
                    draft.last_error = Some(msg.clone());
                    draft.revision = draft.revision.saturating_add(1);
                    draft.updated_at_ms = st.now_ms();
                    let _ = st.db.save_draft(&draft);
                    st.emit_hydration();
                    st.emit_outcome(effect_id, false, msg);
                }
            }
        }
        Effect::CalendarDiscardDraft { draft_id } => match st.db.discard_draft(&draft_id) {
            Ok(()) => {
                st.emit_hydration();
                st.emit_outcome(effect_id, true, "Draft discarded");
            }
            Err(e) => st.emit_outcome(effect_id, false, e.to_string()),
        },
        Effect::CalendarDismissDraftError { draft_id } => {
            let _ = st
                .db
                .update_draft_state(&draft_id, CalendarDraftLifecycle::Draft, None);
            st.emit_hydration();
            st.emit_outcome(effect_id, true, "Cleared error");
        }
        Effect::CalendarCommitDraft { draft_id, revision } => {
            match queue_and_run_commit_draft(&st, &draft_id, revision, None, effect_id).await {
                Ok(_) => {}
                Err(CommitDraftError::AlreadyInProgress(msg)) => {
                    // Keep draft in `Saving` while the active op is running or scheduled for retry!
                    st.emit_outcome(effect_id, false, msg);
                }
                Err(CommitDraftError::Failed(e)) => {
                    let _ = st.db.update_draft_state(
                        &draft_id,
                        CalendarDraftLifecycle::Failed,
                        Some(&e),
                    );
                    st.emit_hydration();
                    st.emit_outcome(effect_id, false, e);
                }
            }
        }
        Effect::CalendarQuickReschedule {
            event_id,
            etag,
            new_start,
            new_end,
            zone,
            scope,
            notify,
        } => {
            let patch = json!({
                "start": new_start,
                "end": new_end,
                "zone": zone,
            });
            match queue_and_run_direct_update(
                &st,
                &event_id,
                &etag,
                false,
                true,
                scope,
                notify,
                &patch,
                effect_id,
            )
            .await
            {
                Ok(_) => {}
                Err(e) => {
                    st.emit_hydration();
                    st.emit_outcome(effect_id, false, e);
                }
            }
        }
        Effect::CalendarDeleteEvent {
            event_id,
            etag,
            scope,
            notify,
        } => match queue_and_run_delete(&st, &event_id, &etag, false, scope, notify, effect_id)
            .await
        {
            Ok(_) => {}
            Err(e) => {
                st.emit_hydration();
                st.emit_outcome(effect_id, false, e);
            }
        },
        Effect::CalendarRespond { event_id, response } => {
            match queue_and_run_rsvp(&st, &event_id, response, effect_id).await {
                Ok(_) => {}
                Err(e) => {
                    st.emit_hydration();
                    st.emit_outcome(effect_id, false, e);
                }
            }
        }
        Effect::CalendarRetryOp { op_id } => match st.db.reset_op_for_retry(&op_id) {
            Ok(Some(op)) => {
                if op.state != "done" {
                    process_single_pending_op(&st, op).await;
                }
                st.emit_hydration();
                st.emit_outcome(effect_id, true, "Retried operation");
            }
            Ok(None) => st.emit_outcome(effect_id, false, "Operation not found"),
            Err(e) => st.emit_outcome(effect_id, false, e.to_string()),
        },
        Effect::CalendarCheckAvailability {
            request_id,
            draft_id,
            account_id,
            date,
            window_start_min,
            window_end_min,
            duration_mins,
            zone,
            guests,
        } => {
            if let Err(e) = run_check_availability(
                &st,
                request_id,
                draft_id,
                account_id,
                date,
                window_start_min,
                window_end_min,
                duration_mins,
                zone,
                guests,
                effect_id,
            )
            .await
            {
                st.emit_outcome(effect_id, false, e);
            }
        }
        _ => {}
    }
}

// =============================================================================
// Sync Engine (Rolling Window + Atomic Replacement)
// =============================================================================

async fn run_sync_all(
    st: &SharedState,
    only_account_id: Option<&str>,
    explicit_range_ms: Option<(i64, i64)>,
) -> Result<(), String> {
    // Serialize sync runs so concurrent EnsureRange/agent_sync calls wait cleanly instead of
    // returning a fake `Ok(())` without fetching the newly requested range.
    let _sync_guard = st.sync_lock.lock().await;

    let accounts: Vec<SharedAccountRow> = st
        .db
        .with_conn(|c| Ok(list_calendar_enabled_accounts(c)?))
        .map_err(|e| e.to_string())?;

    if accounts.is_empty() {
        st.emit_hydration();
        return Ok(());
    }

    let now_ms = st.now_ms();
    let now_dt = DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or_else(Utc::now);
    let default_start_ms = (now_dt - ChronoDuration::days(ROLLING_PAST_DAYS)).timestamp_millis();
    let default_end_ms = (now_dt + ChronoDuration::days(ROLLING_FUTURE_DAYS)).timestamp_millis();

    let cur_state = st.db.bump_requested_gen().map_err(|e| e.to_string())?;
    // Periodic ticks sync strictly the rolling [-90d, +365d] window so a one-off historical jump
    // never bloats every periodic tick forever; explicit EnsureRange fetches the union with rolling.
    let (target_start_ms, target_end_ms) = if let Some((req_s, req_e)) = explicit_range_ms {
        let base_s = if cur_state.window_start_ms > 0 {
            cur_state.window_start_ms.min(default_start_ms)
        } else {
            default_start_ms
        };
        let base_e = cur_state.window_end_ms.max(default_end_ms);
        (base_s.min(req_s), base_e.max(req_e))
    } else {
        (default_start_ms, default_end_ms)
    };
    let win_start = DateTime::<Utc>::from_timestamp_millis(target_start_ms)
        .unwrap_or_else(|| now_dt - ChronoDuration::days(ROLLING_PAST_DAYS));
    let win_end = DateTime::<Utc>::from_timestamp_millis(target_end_ms)
        .unwrap_or_else(|| now_dt + ChronoDuration::days(ROLLING_FUTURE_DAYS));

    let mut top_error: Option<String> = None;
    let mut any_skipped = false;

    for acct in &accounts {
        if let Some(only) = only_account_id
            && acct.id != only
        {
            continue;
        }
        let token = match st.access_token_for_account(&acct.id).await {
            Ok(t) => t,
            Err(e) => {
                let _ = st.db.with_conn(|c| {
                    set_account_calendar_error(c, &acct.id, Some(&e))?;
                    Ok(())
                });
                top_error = Some(e);
                continue;
            }
        };

        let remote_cals = match st.provider.list_calendars(&token).await {
            Ok(c) => c,
            Err(e) => {
                let msg = e.to_string();
                let _ = st.db.with_conn(|c| {
                    set_account_calendar_error(c, &acct.id, Some(&msg))?;
                    Ok(())
                });
                top_error = Some(msg);
                continue;
            }
        };

        let sources = match st
            .db
            .upsert_sources_for_account(&acct.id, &remote_cals, now_ms)
        {
            Ok(s) => s,
            Err(e) => {
                top_error = Some(e.to_string());
                continue;
            }
        };

        let mut acct_err: Option<String> = None;
        for src in &sources {
            // Atomic listing-vs-write fence: capture `write_epoch` before listing and verify it
            // INSIDE the SQLite DB mutex before replacing the window! Never certify skipped sources.
            let mut committed = false;
            for attempt in 0..2 {
                let epoch_before = st.db.write_epoch();
                match st
                    .provider
                    .list_events_window(&token, &src.remote_id, &acct.email, win_start, win_end)
                    .await
                {
                    Ok(events) => {
                        match st.db.replace_events_in_window_if_epoch_matches(
                            &src.id,
                            target_start_ms,
                            target_end_ms,
                            &events,
                            st.now_ms(),
                            epoch_before,
                        ) {
                            Ok(true) => {
                                committed = true;
                                break;
                            }
                            Ok(false) => {
                                if attempt == 0 {
                                    continue;
                                }
                                // Second concurrent write landed during retry; skip replacement AND
                                // do NOT certify this range as fetched!
                                any_skipped = true;
                                break;
                            }
                            Err(e) => {
                                acct_err = Some(e.to_string());
                                committed = true;
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let _ = st.db.set_source_error(&src.id, Some(&msg));
                        acct_err = Some(msg);
                        committed = true;
                        break;
                    }
                }
            }
            let _ = committed;
        }

        let _ = st.db.with_conn(|c| {
            set_account_calendar_error(c, &acct.id, acct_err.as_deref())?;
            Ok(())
        });
        if acct_err.is_some() {
            top_error = acct_err;
        }
    }

    // ONLY advance fetched coverage & completed_gen when ALL enabled accounts succeeded AND
    // zero sources were skipped due to concurrent writes!
    let all_succeeded = top_error.is_none() && !any_skipped && only_account_id.is_none();
    let replace_window = explicit_range_ms.is_none();
    let _ = st.db.complete_sync_gen(
        cur_state.requested_gen,
        target_start_ms,
        target_end_ms,
        st.now_ms(),
        all_succeeded,
        replace_window,
        top_error.as_deref(),
    );
    st.emit_hydration();

    match top_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// =============================================================================
// Write Queue: Create, Patch, Recurring Split, Delete, RSVP
// =============================================================================

enum CommitDraftError {
    AlreadyInProgress(String),
    Failed(String),
}

impl CommitDraftError {
    fn into_message(self) -> String {
        match self {
            Self::AlreadyInProgress(m) | Self::Failed(m) => m,
        }
    }
}

async fn queue_and_run_commit_draft(
    st: &SharedState,
    draft_id: &str,
    expected_revision: i64,
    expected_fingerprint: Option<&str>,
    effect_id: Option<u64>,
) -> Result<String, CommitDraftError> {
    // Atomically verify no active op + revision + fingerprint, allocate & persist deterministic
    // Google client_event_id / split_event_id, mark draft Saving, and enqueue op in ONE transaction!
    let op = st
        .db
        .begin_draft_commit_tx(
            draft_id,
            expected_revision,
            expected_fingerprint,
            effect_id.map(|v| v as i64),
            |draft, base_raw_json, _source, existing_event| {
                let is_edit = draft.event_id.is_some();
                let (body, _, _) = build_google_body_from_form(
                    &draft.form,
                    base_raw_json,
                    is_edit,
                    &draft.initial_notes,
                )?;

                if let Some(existing) = existing_event {
                    let effective_etag = if !draft.base_etag.is_empty() {
                        draft.base_etag.clone()
                    } else {
                        existing.etag.clone()
                    };
                    if draft.form.scope == RecurrenceScope::Following
                        && existing.recurring_event_id.is_some()
                    {
                        let (orig_utc, orig_date, orig_ms) =
                            extract_original_instance_start(existing);
                        let split_id = draft
                            .client_event_id
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(generate_google_base32hex_id);
                        let payload = json!({
                            "body": body,
                            "notify": draft.form.notify,
                            "meet": draft.form.meet,
                            "all_day": existing.all_day,
                            "split_start_rfc3339": orig_utc.to_rfc3339(),
                            "split_date": orig_date,
                            "orig_start_ms": orig_ms,
                            "master_truncated": false,
                        });
                        Ok(BuiltDraftOp {
                            op_kind: "split_following",
                            client_event_id: String::new(),
                            split_event_id: split_id.clone(),
                            persisted_client_event_id: Some(split_id),
                            payload_json: payload.to_string(),
                            base_etag: effective_etag,
                        })
                    } else {
                        let payload = json!({
                            "body": body,
                            "scope": draft.form.scope.as_str(),
                            "notify": draft.form.notify,
                            "meet": draft.form.meet,
                        });
                        Ok(BuiltDraftOp {
                            op_kind: "update",
                            client_event_id: String::new(),
                            split_event_id: String::new(),
                            persisted_client_event_id: None,
                            payload_json: payload.to_string(),
                            base_etag: effective_etag,
                        })
                    }
                } else {
                    let client_id = draft
                        .client_event_id
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(generate_google_base32hex_id);
                    let payload = json!({
                        "body": body,
                        "notify": draft.form.notify,
                        "meet": draft.form.meet,
                    });
                    Ok(BuiltDraftOp {
                        op_kind: "create",
                        client_event_id: client_id.clone(),
                        split_event_id: String::new(),
                        persisted_client_event_id: Some(client_id),
                        payload_json: payload.to_string(),
                        base_etag: String::new(),
                    })
                }
            },
        )
        .map_err(|e| match e {
            CalendarDbError::AlreadyInProgress(msg) => CommitDraftError::AlreadyInProgress(msg),
            other => CommitDraftError::Failed(other.to_string()),
        })?;

    let op_id = op.id.clone();
    st.emit_hydration();

    process_single_pending_op(st, op).await;
    st.emit_hydration();
    Ok(op_id)
}

#[allow(clippy::too_many_arguments)]
async fn queue_and_run_direct_update(
    st: &SharedState,
    event_id: &str,
    etag: &str,
    require_explicit_etag: bool,
    preserve_event_tz: bool,
    scope: RecurrenceScope,
    notify: bool,
    patch_fields: &Value,
    effect_id: Option<u64>,
) -> Result<String, String> {
    if require_explicit_etag && etag.trim().is_empty() {
        return Err("Explicit `etag` is required for calendar.update_event".into());
    }
    let ev = st
        .db
        .get_event(event_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Event `{event_id}` not found"))?;
    if !ev.source_access_role.is_writable() {
        return Err(format!("Calendar `{}` is read-only", ev.source_title));
    }

    let mut body = serde_json::Map::new();
    let input_zone = patch_fields
        .get("zone")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&ev.event_tz);
    let all_day = patch_fields
        .get("all_day")
        .and_then(|v| v.as_bool())
        .unwrap_or(ev.all_day);

    if let (Some(s_str), Some(e_str)) = (
        patch_fields.get("start").and_then(|v| v.as_str()),
        patch_fields.get("end").and_then(|v| v.as_str()),
    ) {
        if all_day {
            let (sd, ed, _, _) = parse_all_day_range(s_str, e_str).map_err(|e| e.to_string())?;
            body.insert("start".into(), json!({ "date": sd }));
            body.insert("end".into(), json!({ "date": ed }));
        } else {
            let input_tz = parse_iana_zone(input_zone).map_err(|e| e.to_string())?;
            let s_utc = parse_user_datetime(s_str, input_tz.name()).map_err(|e| e.to_string())?;
            let e_utc = parse_user_datetime(e_str, input_tz.name()).map_err(|e| e.to_string())?;
            if e_utc <= s_utc {
                return Err("End time must be after start time".into());
            }
            // For grid drags (`preserve_event_tz = true`), evaluate coordinates in `display_zone`
            // (input_tz) but emit Google API fields in the event's original `ev.event_tz` so the
            // exact UTC instant moves as dragged without changing the event's declared timezone!
            let out_tz_name = if preserve_event_tz && parse_iana_zone(&ev.event_tz).is_ok() {
                ev.event_tz.as_str()
            } else {
                input_tz.name()
            };
            let s_rfc = format_utc_in_zone_rfc3339(s_utc, out_tz_name).map_err(|e| e.to_string())?;
            let e_rfc = format_utc_in_zone_rfc3339(e_utc, out_tz_name).map_err(|e| e.to_string())?;
            body.insert(
                "start".into(),
                json!({
                    "dateTime": s_rfc,
                    "timeZone": out_tz_name,
                }),
            );
            body.insert(
                "end".into(),
                json!({
                    "dateTime": e_rfc,
                    "timeZone": out_tz_name,
                }),
            );
        }
    }

    if let Some(title) = patch_fields.get("title").and_then(|v| v.as_str()) {
        body.insert("summary".into(), json!(title.trim()));
    }
    if let Some(loc) = patch_fields.get("location").and_then(|v| v.as_str()) {
        body.insert("location".into(), json!(loc.trim()));
    }
    if let Some(notes) = patch_fields.get("notes").and_then(|v| v.as_str()) {
        body.insert("description".into(), json!(notes));
    }
    if let Some(guests) = patch_fields.get("guests").and_then(|v| v.as_str()) {
        let atts = build_attendees_preserving_responses(guests, &ev.raw_json);
        body.insert("attendees".into(), Value::Array(atts));
    }
    if let Some(busy) = patch_fields.get("busy").and_then(|v| v.as_bool()) {
        body.insert(
            "transparency".into(),
            json!(if busy { "opaque" } else { "transparent" }),
        );
    }
    if let Some(vis) = patch_fields.get("visibility").and_then(|v| v.as_str()) {
        body.insert("visibility".into(), json!(vis));
    }
    if let Some(rem) = patch_fields.get("reminders").and_then(|v| v.as_str()) {
        body.insert(
            "reminders".into(),
            parse_reminders_json(rem).map_err(|e| e.to_string())?,
        );
    }
    if let Some(rec) = patch_fields.get("recurrence").and_then(|v| v.as_str()) {
        let rules: Vec<String> = rec
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        validate_recurrence_rules(&rules).map_err(|e| e.to_string())?;
        body.insert("recurrence".into(), json!(rules));
    }
    let meet = patch_fields
        .get("meet")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let effective_etag = if !etag.trim().is_empty() {
        etag.trim().to_string()
    } else {
        ev.etag.clone()
    };

    let (op_kind, split_id, payload) =
        if scope == RecurrenceScope::Following && ev.recurring_event_id.is_some() {
            // ALWAYS cut master at the ORIGINAL occurrence start, NEVER the newly edited start!
            let (orig_utc, orig_date, orig_ms) = extract_original_instance_start(&ev);
            (
                "split_following",
                generate_google_base32hex_id(),
                json!({
                    "body": Value::Object(body),
                    "notify": notify,
                    "meet": meet,
                    "all_day": ev.all_day,
                    "split_start_rfc3339": orig_utc.to_rfc3339(),
                    "split_date": orig_date,
                    "orig_start_ms": orig_ms,
                    "master_truncated": false,
                }),
            )
        } else {
            (
                "update",
                String::new(),
                json!({
                    "body": Value::Object(body),
                    "scope": scope.as_str(),
                    "notify": notify,
                    "meet": meet,
                }),
            )
        };

    let op = st
        .db
        .enqueue_pending_op(
            &ev.account_id,
            &ev.source_id,
            None,
            Some(&ev.id),
            op_kind,
            "",
            &split_id,
            &payload.to_string(),
            &effective_etag,
            effect_id.map(|v| v as i64),
        )
        .map_err(|e| e.to_string())?;
    let op_id = op.id.clone();
    process_single_pending_op(st, op).await;
    st.emit_hydration();
    Ok(op_id)
}

async fn queue_and_run_delete(
    st: &SharedState,
    event_id: &str,
    etag: &str,
    require_explicit_etag: bool,
    scope: RecurrenceScope,
    notify: bool,
    effect_id: Option<u64>,
) -> Result<String, String> {
    if require_explicit_etag && etag.trim().is_empty() {
        return Err("Explicit `etag` is required for calendar.delete_event".into());
    }
    let ev = st
        .db
        .get_event(event_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Event `{event_id}` not found"))?;
    if !ev.source_access_role.is_writable() {
        return Err(format!("Calendar `{}` is read-only", ev.source_title));
    }
    let effective_etag = if !etag.trim().is_empty() {
        etag.trim().to_string()
    } else {
        ev.etag.clone()
    };
    let payload = json!({
        "scope": scope.as_str(),
        "notify": notify,
    });
    let op = st
        .db
        .enqueue_pending_op(
            &ev.account_id,
            &ev.source_id,
            None,
            Some(&ev.id),
            "delete",
            "",
            "",
            &payload.to_string(),
            &effective_etag,
            effect_id.map(|v| v as i64),
        )
        .map_err(|e| e.to_string())?;
    let op_id = op.id.clone();
    process_single_pending_op(st, op).await;
    st.emit_hydration();
    Ok(op_id)
}

async fn queue_and_run_rsvp(
    st: &SharedState,
    event_id: &str,
    response: RsvpStatus,
    effect_id: Option<u64>,
) -> Result<String, String> {
    let ev = st
        .db
        .get_event(event_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Event `{event_id}` not found"))?;
    let payload = json!({ "response": response.as_str() });
    let op = st
        .db
        .enqueue_pending_op(
            &ev.account_id,
            &ev.source_id,
            None,
            Some(&ev.id),
            "rsvp",
            "",
            "",
            &payload.to_string(),
            &ev.etag,
            effect_id.map(|v| v as i64),
        )
        .map_err(|e| e.to_string())?;
    let op_id = op.id.clone();
    process_single_pending_op(st, op).await;
    st.emit_hydration();
    Ok(op_id)
}

async fn process_all_runnable_ops(st: &SharedState) {
    let Ok(ops) = st.db.list_runnable_pending_ops(st.now_ms()) else {
        return;
    };
    if ops.is_empty() {
        return;
    }
    for op in ops {
        process_single_pending_op(st, op).await;
    }
    st.emit_hydration();
}

async fn process_single_pending_op(st: &SharedState, op: StoredPendingOp) {
    // Atomic claim: ONLY transition `pending -> running` once so concurrent startup/tick/retry
    // runners can NEVER double-execute the same op!
    let attempt_num = match st.db.claim_op_running(&op.id) {
        Ok(Some(n)) => n,
        _ => return,
    };
    let effect_id = op.effect_id.map(|v| v as u64);

    let source = match st.db.get_source(&op.source_id) {
        Ok(Some(s)) => s,
        _ => {
            let msg = "Calendar source no longer exists";
            let _ = st.db.mark_op_failed(&op.id, false, None, msg);
            if let Some(ref did) = op.draft_id {
                let _ = st
                    .db
                    .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(msg));
            }
            st.emit_outcome(effect_id, false, msg);
            return;
        }
    };

    let token = match st.access_token_for_account(&op.account_id).await {
        Ok(t) => t,
        Err(e) => {
            let _ = st.db.mark_op_failed(&op.id, false, None, &e);
            if let Some(ref did) = op.draft_id {
                let _ = st
                    .db
                    .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&e));
            }
            st.emit_outcome(effect_id, false, e);
            return;
        }
    };

    let payload: Value = serde_json::from_str(&op.payload_json).unwrap_or(Value::Null);

    match op.op_kind.as_str() {
        "create" => {
            exec_create_op(st, &op, attempt_num, &source, &token, &payload, effect_id).await;
        }
        "update" => {
            exec_update_op(st, &op, attempt_num, &source, &token, &payload, effect_id).await;
        }
        "split_following" => {
            exec_split_following_op(st, &op, attempt_num, &source, &token, &payload, effect_id)
                .await;
        }
        "delete" => {
            exec_delete_op(st, &op, attempt_num, &source, &token, &payload, effect_id).await;
        }
        "rsvp" => {
            exec_rsvp_op(st, &op, attempt_num, &source, &token, &payload, effect_id).await;
        }
        other => {
            let msg = format!("Unknown pending op kind `{other}`");
            let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
            st.emit_outcome(effect_id, false, msg);
        }
    }
}

/// Extracts the ORIGINAL occurrence boundary from an expanded recurring instance (`originalStartTime`
/// in Google JSON, falling back to `ev.start_ms` / `ev.start_date`) so `following` splits ALWAYS
/// cut at the original occurrence rather than the newly edited time!
fn extract_original_instance_start(ev: &StoredEventRow) -> (DateTime<Utc>, String, i64) {
    if let Ok(raw) = serde_json::from_str::<Value>(&ev.raw_json)
        && let Some(ost) = raw.get("originalStartTime")
    {
        if let Some(dt_str) = ost.get("dateTime").and_then(|v| v.as_str())
            && let Ok(parsed) = DateTime::parse_from_rfc3339(dt_str)
        {
            let utc = parsed.with_timezone(&Utc);
            let date_str = parsed.format("%Y-%m-%d").to_string();
            return (utc, date_str, utc.timestamp_millis());
        }
        if let Some(date_str) = ost.get("date").and_then(|v| v.as_str())
            && let Ok((sd, _, s_ms, _)) = parse_all_day_range(date_str, date_str)
        {
            let utc = DateTime::<Utc>::from_timestamp_millis(s_ms).unwrap_or_else(Utc::now);
            return (utc, sd, s_ms);
        }
    }
    let utc = DateTime::<Utc>::from_timestamp_millis(ev.start_ms).unwrap_or_else(Utc::now);
    (utc, ev.start_date.clone(), ev.start_ms)
}

/// Verifies that the reviewed instance's live ETag still matches `op.base_etag` BEFORE mutating or
/// deleting a recurring master (preventing silent overwrites/deletions of concurrent series edits!),
/// then returns the authoritative master event (with its live ETag for `If-Match`).
async fn verify_reviewed_etag_and_fetch_master(
    st: &SharedState,
    op: &StoredPendingOp,
    ev: &StoredEventRow,
    master_remote_id: &str,
    source: &StoredSourceRow,
    token: &str,
) -> Result<ProviderEvent, ProviderError> {
    let master = st
        .provider
        .get_event(
            token,
            &source.remote_id,
            master_remote_id,
            &source.account_email,
            &source.time_zone,
        )
        .await?;

    if !op.base_etag.is_empty() && master.etag != op.base_etag {
        // Also check live instance ETag (normal path: user/agent reviewed an expanded instance).
        let live_inst = st
            .provider
            .get_event(
                token,
                &source.remote_id,
                &ev.remote_id,
                &source.account_email,
                &source.time_zone,
            )
            .await?;
        if live_inst.etag != op.base_etag {
            let _ = st.db.upsert_single_event(&source.id, &live_inst);
            return Err(ProviderError::Conflict(format!(
                "Recurring event changed on Google Calendar (expected {}, current {})",
                op.base_etag, live_inst.etag
            )));
        }
    }
    Ok(master)
}

/// Upserts a newly created/updated event cleanly without leaving raw unexpanded recurring master
/// ghost rows in `calendar_events` (which holds expanded occurrences in the active sync window).
async fn upsert_event_or_expanded_instances(
    st: &SharedState,
    source: &StoredSourceRow,
    token: &str,
    ev: &ProviderEvent,
) -> String {
    let is_recurring_master = ev.recurring_event_id.is_none()
        && !crate::db::extract_recurrence_rules(&ev.raw_json).is_empty();
    if is_recurring_master {
        let sync = st.db.sync_state().ok();
        let now_dt = DateTime::<Utc>::from_timestamp_millis(st.now_ms()).unwrap_or_else(Utc::now);
        let tmin = sync
            .as_ref()
            .filter(|s| s.window_start_ms > 0)
            .and_then(|s| DateTime::<Utc>::from_timestamp_millis(s.window_start_ms))
            .unwrap_or_else(|| now_dt - ChronoDuration::days(ROLLING_PAST_DAYS));
        let tmax = sync
            .as_ref()
            .filter(|s| s.window_end_ms > 0)
            .and_then(|s| DateTime::<Utc>::from_timestamp_millis(s.window_end_ms))
            .unwrap_or_else(|| now_dt + ChronoDuration::days(ROLLING_FUTURE_DAYS));
        if let Ok(instances) = st
            .provider
            .list_instances(
                token,
                &source.remote_id,
                &ev.remote_id,
                &source.account_email,
                &source.time_zone,
                Some(tmin),
                Some(tmax),
                false,
            )
            .await
            && !instances.is_empty()
        {
            let mut first_id = String::new();
            for inst in &instances {
                if let Ok(lid) = st.db.upsert_single_event(&source.id, inst)
                    && first_id.is_empty()
                {
                    first_id = lid;
                }
            }
            return first_id;
        }
    }
    st.db.upsert_single_event(&source.id, ev).unwrap_or_default()
}

/// Adjusts `body["start"]` / `body["end"]` when patching a recurring master (`scope = all`) from
/// a selected instance so master `DTSTART` is NEVER overwritten with the later instance's date!
/// - Unchanged instance times -> removes `start`/`end` from the master patch.
/// - Changed instance times -> applies the exact time delta and new duration onto master `DTSTART`.
fn rebase_all_series_times_onto_master(
    body: &mut Value,
    ev: &StoredEventRow,
    master: &ProviderEvent,
) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let (Some(start_v), Some(end_v)) = (obj.get("start").cloned(), obj.get("end").cloned()) else {
        return;
    };

    if let (Some(sd), Some(ed)) = (
        start_v.get("date").and_then(|v| v.as_str()),
        end_v.get("date").and_then(|v| v.as_str()),
    ) {
        if sd == ev.start_date && ed == ev.end_date {
            obj.remove("start");
            obj.remove("end");
            return;
        }
        if let (Ok(orig_s), Ok(new_s), Ok(new_e), Ok(master_s)) = (
            chrono::NaiveDate::parse_from_str(&ev.start_date, "%Y-%m-%d"),
            chrono::NaiveDate::parse_from_str(sd, "%Y-%m-%d"),
            chrono::NaiveDate::parse_from_str(ed, "%Y-%m-%d"),
            chrono::NaiveDate::parse_from_str(&master.start_date, "%Y-%m-%d"),
        ) {
            let delta = new_s.signed_duration_since(orig_s);
            let dur = new_e.signed_duration_since(new_s).max(ChronoDuration::days(1));
            let shifted_s = master_s + delta;
            let shifted_e = shifted_s + dur;
            obj.insert(
                "start".into(),
                json!({ "date": shifted_s.format("%Y-%m-%d").to_string() }),
            );
            obj.insert(
                "end".into(),
                json!({ "date": shifted_e.format("%Y-%m-%d").to_string() }),
            );
        }
        return;
    }

    if let (Some(s_dt_str), Some(e_dt_str)) = (
        start_v.get("dateTime").and_then(|v| v.as_str()),
        end_v.get("dateTime").and_then(|v| v.as_str()),
    ) && let (Ok(new_s), Ok(new_e)) = (
        DateTime::parse_from_rfc3339(s_dt_str),
        DateTime::parse_from_rfc3339(e_dt_str),
    ) {
        let new_s_ms = new_s.timestamp_millis();
        let new_e_ms = new_e.timestamp_millis();
        if new_s_ms == ev.start_ms && new_e_ms == ev.end_ms {
            obj.remove("start");
            obj.remove("end");
            return;
        }
        let delta_ms = new_s_ms - ev.start_ms;
        let new_dur_ms = (new_e_ms - new_s_ms).max(60_000);
        let shifted_master_s_ms = master.start_ms.saturating_add(delta_ms);
        let shifted_master_e_ms = shifted_master_s_ms.saturating_add(new_dur_ms);
        let tz_name = start_v
            .get("timeZone")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&master.event_tz);
        if let (Some(s_utc), Some(e_utc)) = (
            DateTime::<Utc>::from_timestamp_millis(shifted_master_s_ms),
            DateTime::<Utc>::from_timestamp_millis(shifted_master_e_ms),
        ) && let (Ok(s_rfc), Ok(e_rfc)) = (
            format_utc_in_zone_rfc3339(s_utc, tz_name),
            format_utc_in_zone_rfc3339(e_utc, tz_name),
        ) {
            obj.insert(
                "start".into(),
                json!({ "dateTime": s_rfc, "timeZone": tz_name }),
            );
            obj.insert(
                "end".into(),
                json!({ "dateTime": e_rfc, "timeZone": tz_name }),
            );
        }
    }
}

/// Builds a COMPLETE validated replacement event body for Step 2 of a `following` split by
/// starting from the authoritative `master` event, seeding default `start`/`end` from the selected
/// instance `ev`, overlaying all fields from `patch_body`, and applying the computed replacement
/// recurrence rules. Always called & validated BEFORE Step 1 truncates the master!
fn build_complete_following_replacement(
    master: &ProviderEvent,
    ev: &StoredEventRow,
    patch_body: &Value,
    replacement_rules: Option<Vec<String>>,
    split_event_id: &str,
    op_id: &str,
    meet: bool,
) -> Result<Value, String> {
    let master_raw: Value = serde_json::from_str(&master.raw_json).unwrap_or(Value::Null);
    let ev_raw: Value = serde_json::from_str(&ev.raw_json).unwrap_or(Value::Null);

    let mut out = serde_json::Map::new();
    // Copy full master properties so sparse updates (drag or partial agent PATCH) NEVER lose
    // description, location, attendees, reminders, visibility, transparency, or permissions!
    for key in [
        "summary",
        "description",
        "location",
        "attendees",
        "reminders",
        "visibility",
        "transparency",
        "guestsCanModify",
        "guestsCanInviteOthers",
        "guestsCanSeeOtherGuests",
    ] {
        if let Some(v) = master_raw.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    if !meet && let Some(conf) = master_raw.get("conferenceData") {
        out.insert("conferenceData".into(), conf.clone());
    }

    // Default start/end to the selected instance's start/end!
    if let Some(s) = ev_raw.get("start") {
        out.insert("start".into(), s.clone());
    } else if ev.all_day {
        out.insert("start".into(), json!({ "date": ev.start_date }));
    } else if let Some(s_utc) = DateTime::<Utc>::from_timestamp_millis(ev.start_ms)
        && let Ok(s_rfc) = format_utc_in_zone_rfc3339(s_utc, &ev.event_tz)
    {
        out.insert(
            "start".into(),
            json!({ "dateTime": s_rfc, "timeZone": ev.event_tz }),
        );
    }
    if let Some(e) = ev_raw.get("end") {
        out.insert("end".into(), e.clone());
    } else if ev.all_day {
        out.insert("end".into(), json!({ "date": ev.end_date }));
    } else if let Some(e_utc) = DateTime::<Utc>::from_timestamp_millis(ev.end_ms)
        && let Ok(e_rfc) = format_utc_in_zone_rfc3339(e_utc, &ev.event_tz)
    {
        out.insert(
            "end".into(),
            json!({ "dateTime": e_rfc, "timeZone": ev.event_tz }),
        );
    }

    // Overlay every explicit patch field on top of the complete master+instance base.
    if let Some(patch_map) = patch_body.as_object() {
        for (k, v) in patch_map {
            out.insert(k.clone(), v.clone());
        }
    }

    out.insert("id".into(), json!(split_event_id));
    if !out.contains_key("summary") {
        out.insert("summary".into(), json!(ev.title));
    }

    // Apply recurrence rules unless caller explicitly specified custom recurrence in patch_body.
    let caller_set_rec = patch_body
        .get("recurrence")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    if !caller_set_rec {
        if let Some(rules) = replacement_rules {
            if !rules.is_empty() {
                out.insert("recurrence".into(), json!(rules));
            } else {
                out.remove("recurrence");
            }
        } else {
            out.remove("recurrence");
        }
    }

    if meet && !out.contains_key("conferenceData") {
        out.insert(
            "conferenceData".into(),
            json!({
                "createRequest": {
                    "requestId": format!("{op_id}-split"),
                    "conferenceSolutionKey": { "type": "hangoutsMeet" },
                }
            }),
        );
    }

    // Validate mandatory Google Calendar POST fields AND caller-supplied recurrence rules
    // BEFORE Step 1 ever touches the master!
    if let Some(rec_arr) = out.get("recurrence").and_then(|v| v.as_array()) {
        let rec_lines: Vec<String> = rec_arr
            .iter()
            .filter_map(|v| v.as_str().map(ToString::to_string))
            .collect();
        validate_recurrence_rules(&rec_lines).map_err(|e| {
            format!("Cannot split recurring series: invalid recurrence rule ({e})")
        })?;
    }
    let summary_ok = out
        .get("summary")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let has_start = out.get("start").and_then(|v| v.as_object()).is_some_and(|m| {
        m.contains_key("dateTime") || m.contains_key("date")
    });
    let has_end = out.get("end").and_then(|v| v.as_object()).is_some_and(|m| {
        m.contains_key("dateTime") || m.contains_key("date")
    });
    if !summary_ok || !has_start || !has_end {
        return Err(
            "Cannot split recurring series: replacement event is missing required summary/start/end"
                .into(),
        );
    }

    Ok(Value::Object(out))
}

async fn exec_create_op(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    source: &StoredSourceRow,
    token: &str,
    payload: &Value,
    effect_id: Option<u64>,
) {
    let mut body = payload.get("body").cloned().unwrap_or_else(|| json!({}));
    if let Some(obj) = body.as_object_mut() {
        obj.insert("id".into(), json!(op.client_event_id));
        let wants_meet = payload.get("meet").and_then(|v| v.as_bool()).unwrap_or(false);
        if wants_meet && !obj.contains_key("conferenceData") {
            obj.insert(
                "conferenceData".into(),
                json!({
                    "createRequest": {
                        "requestId": op.id,
                        "conferenceSolutionKey": { "type": "hangoutsMeet" },
                    }
                }),
            );
        }
    }
    let notify = payload.get("notify").and_then(|v| v.as_bool()).unwrap_or(false);
    let meet = payload.get("meet").and_then(|v| v.as_bool()).unwrap_or(false);
    let send_updates = if notify {
        SendUpdates::All
    } else {
        SendUpdates::None
    };

    let res = st
        .provider
        .create_event(
            token,
            &source.remote_id,
            &source.account_email,
            &source.time_zone,
            &body,
            send_updates,
            meet,
        )
        .await;

    let created = match res {
        Ok(ev) => ev,
        Err(ProviderError::AlreadyExists(_)) => {
            // Idempotent recovery: a prior attempt succeeded on Google before timing out!
            match st
                .provider
                .get_event(
                    token,
                    &source.remote_id,
                    &op.client_event_id,
                    &source.account_email,
                    &source.time_zone,
                )
                .await
            {
                Ok(ev) => ev,
                Err(e) => {
                    record_op_error(st, op, attempt_num, &e, effect_id);
                    return;
                }
            }
        }
        Err(e) => {
            record_op_error(st, op, attempt_num, &e, effect_id);
            return;
        }
    };

    let local_id = upsert_event_or_expanded_instances(st, source, token, &created).await;
    let result_json = json!({
        "event_id": local_id,
        "remote_id": created.remote_id,
        "etag": created.etag,
        "video_url": created.video_url,
    })
    .to_string();
    let _ = st.db.mark_op_done(&op.id, &result_json);
    if let Some(ref did) = op.draft_id {
        let _ = st.db.discard_draft(did);
    }
    st.emit_outcome(effect_id, true, format!("Saved “{}”", created.title));
}

async fn exec_update_op(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    source: &StoredSourceRow,
    token: &str,
    payload: &Value,
    effect_id: Option<u64>,
) {
    let Some(ref event_id) = op.event_id else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Missing event_id");
        return;
    };
    let Some(ev) = st.db.get_event(event_id).ok().flatten() else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Event not found");
        return;
    };

    let scope = RecurrenceScope::from_str_lossy(
        payload.get("scope").and_then(|v| v.as_str()).unwrap_or("this"),
    );
    let target_remote_id = if scope == RecurrenceScope::All {
        ev.recurring_event_id
            .clone()
            .unwrap_or_else(|| ev.remote_id.clone())
    } else {
        ev.remote_id.clone()
    };

    let mut body = payload.get("body").cloned().unwrap_or_else(|| json!({}));
    let meet = payload.get("meet").and_then(|v| v.as_bool()).unwrap_or(false);
    if meet && ev.video_url.is_none()
        && let Some(obj) = body.as_object_mut()
        && !obj.contains_key("conferenceData")
    {
        obj.insert(
            "conferenceData".into(),
            json!({
                "createRequest": {
                    "requestId": op.id,
                    "conferenceSolutionKey": { "type": "hangoutsMeet" },
                }
            }),
        );
    }

    let notify = payload.get("notify").and_then(|v| v.as_bool()).unwrap_or(false);
    let send_updates = if notify {
        SendUpdates::All
    } else {
        SendUpdates::None
    };

    let if_match = if scope == RecurrenceScope::All
        && let Some(ref master_remote_id) = ev.recurring_event_id
    {
        // Verify reviewed instance ETag before mutating master, and rebase instance start/end delta
        // onto master DTSTART so earlier occurrences are NEVER wiped out!
        match verify_reviewed_etag_and_fetch_master(st, op, &ev, master_remote_id, source, token)
            .await
        {
            Ok(master) => {
                rebase_all_series_times_onto_master(&mut body, &ev, &master);
                Some(master.etag)
            }
            Err(ProviderError::Conflict(_)) => {
                let latest = st
                    .provider
                    .get_event(
                        token,
                        &source.remote_id,
                        &ev.remote_id,
                        &source.account_email,
                        &source.time_zone,
                    )
                    .await
                    .ok();
                let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
                if let Some(ref l) = latest {
                    let _ = st.db.upsert_single_event(&source.id, l);
                }
                let msg = "Recurring event changed on Google Calendar (412 ETag conflict) — review latest before saving";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        }
    } else {
        (!op.base_etag.is_empty()).then(|| op.base_etag.clone())
    };

    match st
        .provider
        .patch_event(
            token,
            &source.remote_id,
            &target_remote_id,
            &source.account_email,
            &source.time_zone,
            if_match.as_deref(),
            &body,
            send_updates,
            meet,
        )
        .await
    {
        Ok(updated) => {
            let local_id = upsert_event_or_expanded_instances(st, source, token, &updated).await;
            let result_json = json!({
                "event_id": if local_id.is_empty() { ev.id.clone() } else { local_id },
                "remote_id": updated.remote_id,
                "etag": updated.etag,
                "video_url": updated.video_url,
            })
            .to_string();
            let _ = st.db.mark_op_done(&op.id, &result_json);
            if let Some(ref did) = op.draft_id {
                let _ = st.db.discard_draft(did);
            }
            st.emit_outcome(effect_id, true, format!("Updated “{}”", updated.title));
        }
        Err(ProviderError::Conflict(_)) => {
            // Immediately fetch and cache the latest server version so Review Latest & Rebase have fresh ETag!
            let latest = st
                .provider
                .get_event(
                    token,
                    &source.remote_id,
                    &ev.remote_id,
                    &source.account_email,
                    &source.time_zone,
                )
                .await
                .ok();
            let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
            if let Some(ref l) = latest {
                let _ = st.db.upsert_single_event(&source.id, l);
            }
            let msg = "Event changed on Google Calendar (412 ETag conflict) — review latest before saving";
            let _ = st.db.mark_op_conflict(&op.id, msg);
            if let Some(ref did) = op.draft_id {
                let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
            }
            st.emit_outcome(effect_id, false, msg);
        }
        Err(e) => {
            record_op_error(st, op, attempt_num, &e, effect_id);
        }
    }
}

async fn exec_split_following_op(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    source: &StoredSourceRow,
    token: &str,
    payload: &Value,
    effect_id: Option<u64>,
) {
    let Some(ref event_id) = op.event_id else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Missing event_id");
        return;
    };
    let Some(ev) = st.db.get_event(event_id).ok().flatten() else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Event not found");
        return;
    };
    let Some(master_remote_id) = ev.recurring_event_id.clone() else {
        // Not a recurring instance; fall back to normal update.
        exec_update_op(st, op, attempt_num, source, token, payload, effect_id).await;
        return;
    };

    let notify = payload.get("notify").and_then(|v| v.as_bool()).unwrap_or(false);
    let meet = payload.get("meet").and_then(|v| v.as_bool()).unwrap_or(false);
    let all_day = payload
        .get("all_day")
        .and_then(|v| v.as_bool())
        .unwrap_or(ev.all_day);
    let (default_orig_utc, default_orig_date, default_orig_ms) =
        extract_original_instance_start(&ev);
    let split_date = payload
        .get("split_date")
        .and_then(|v| v.as_str())
        .unwrap_or(&default_orig_date)
        .to_string();
    let split_start_utc = payload
        .get("split_start_rfc3339")
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(default_orig_utc);
    let orig_start_ms = payload
        .get("orig_start_ms")
        .and_then(|v| v.as_i64())
        .unwrap_or(default_orig_ms);
    let send_updates = if notify {
        SendUpdates::All
    } else {
        SendUpdates::None
    };

    let already_truncated = payload
        .get("master_truncated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let split_prepared = payload
        .get("split_prepared")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let rollback_pending = payload
        .get("rollback_pending")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Step -1: If a compensating rollback after a permanent Step-2 rejection was interrupted
    // (response lost / crash), ALWAYS reconcile `rollback_pending` FIRST before ANY Step-2 create!
    // Guarantees original future occurrences and a replacement series can NEVER coexist.
    if rollback_pending {
        let orig_rules: Vec<String> = payload
            .get("original_master_rules")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let expected_trunc_rules: Vec<String> = payload
            .get("expected_truncated_rules")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let trunc_etag = payload
            .get("truncated_master_etag")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());

        let master = match st
            .provider
            .get_event(
                token,
                &source.remote_id,
                &master_remote_id,
                &source.account_email,
                &source.time_zone,
            )
            .await
        {
            Ok(m) => m,
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        };
        let live_rules = crate::db::extract_recurrence_rules(&master.raw_json);
        let latest_inst = st
            .provider
            .get_event(
                token,
                &source.remote_id,
                &ev.remote_id,
                &source.account_email,
                &source.time_zone,
            )
            .await
            .ok();
        let latest_etag = latest_inst.as_ref().map(|e| e.etag.as_str());
        if let Some(ref l) = latest_inst {
            let _ = st.db.upsert_single_event(&source.id, l);
        }

        if !orig_rules.is_empty()
            && normalize_rrule_set(&live_rules) == normalize_rrule_set(&orig_rules)
        {
            // Rollback ALREADY landed on Google before our response was lost! Clear split state
            // and mark op terminal (`conflict`) so it can NEVER proceed to Step 2 and duplicate!
            let mut reverted = payload.clone();
            if let Some(obj) = reverted.as_object_mut() {
                obj.insert("rollback_pending".into(), json!(false));
                obj.insert("master_truncated".into(), json!(false));
                obj.insert("split_prepared".into(), json!(false));
            }
            let _ = st.db.update_op_payload(&op.id, &reverted.to_string());
            let msg = "Original recurring series was already restored on Google Calendar after a previous Step-2 rejection — review latest event before splitting again";
            let _ = st.db.mark_op_conflict(&op.id, msg);
            if let Some(ref did) = op.draft_id {
                let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
            }
            st.emit_outcome(effect_id, false, msg);
            return;
        }

        if !orig_rules.is_empty()
            && !expected_trunc_rules.is_empty()
            && normalize_rrule_set(&live_rules) == normalize_rrule_set(&expected_trunc_rules)
            && trunc_etag.is_some_and(|te| te == master.etag)
        {
            // Rollback PATCH never reached Google; retry rollback with strict If-Match!
            match st
                .provider
                .patch_event(
                    token,
                    &source.remote_id,
                    &master_remote_id,
                    &source.account_email,
                    &source.time_zone,
                    Some(&master.etag),
                    &json!({ "recurrence": orig_rules }),
                    SendUpdates::None,
                    false,
                )
                .await
            {
                Ok(_) => {
                    let mut reverted = payload.clone();
                    if let Some(obj) = reverted.as_object_mut() {
                        obj.insert("rollback_pending".into(), json!(false));
                        obj.insert("master_truncated".into(), json!(false));
                        obj.insert("split_prepared".into(), json!(false));
                    }
                    let _ = st.db.update_op_payload(&op.id, &reverted.to_string());
                    let msg = "Restored original recurring series on Google Calendar — review latest event before splitting again";
                    let _ = st.db.mark_op_conflict(&op.id, msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                    }
                    st.emit_outcome(effect_id, false, msg);
                    return;
                }
                Err(ProviderError::Conflict(_)) => {
                    let msg = "Recurring series changed on Google Calendar during rollback — inspect series in Open in Google";
                    let _ = st.db.mark_op_conflict(&op.id, msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                    }
                    st.emit_outcome(effect_id, false, msg);
                    return;
                }
                Err(e) => {
                    record_op_error(st, op, attempt_num, &e, effect_id);
                    return;
                }
            }
        }

        // Master rules match neither original nor truncated (modified externally) or missing ETag:
        // fail closed as terminal conflict so we NEVER create a duplicate replacement!
        let msg = "Recurring series changed on Google Calendar during split rollback — inspect series in Open in Google";
        let _ = st.db.mark_op_conflict(&op.id, msg);
        if let Some(ref did) = op.draft_id {
            let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
        }
        st.emit_outcome(effect_id, false, msg);
        return;
    }

    // Step 0 & Step 1:
    // - If `already_truncated`: verify live `master` is STILL truncated to `expected_truncated_rules`
    //   before proceeding to Step 2 so Step 2 can NEVER coexist with an untruncated/restored master!
    // - If `split_prepared && !already_truncated`: Step 1 was attempted before a network response
    //   loss or crash! Reconcile live `master` recurrence rules against `expected_truncated_rules`:
    //   if Google already applied the truncate, mark `master_truncated = true` and proceed to Step 2;
    //   if untouched (same ETag), re-send Step 1 PATCH; otherwise report conflict cleanly.
    // - Otherwise: verify reviewed ETag, check first-instance edge case, compute exact remaining
    //   COUNT (with `showDeleted=true` + `originalStartTime`), build & validate the complete
    //   replacement body, PERSIST the prepared checkpoint BEFORE Step 1 PATCH, then execute Step 1!
    let new_body = if already_truncated {
        // Verify live master is STILL truncated before Step 2 (prevents duplicate series if master
        // was externally restored or modified while Step 2 was pending retry!).
        let master = match st
            .provider
            .get_event(
                token,
                &source.remote_id,
                &master_remote_id,
                &source.account_email,
                &source.time_zone,
            )
            .await
        {
            Ok(m) => m,
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        };
        if let Some(expected_truncated_rules) = payload
            .get("expected_truncated_rules")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
            && !expected_truncated_rules.is_empty()
        {
            let live_rules = crate::db::extract_recurrence_rules(&master.raw_json);
            if normalize_rrule_set(&live_rules) != normalize_rrule_set(&expected_truncated_rules) {
                let latest = st
                    .provider
                    .get_event(
                        token,
                        &source.remote_id,
                        &ev.remote_id,
                        &source.account_email,
                        &source.time_zone,
                    )
                    .await
                    .ok();
                let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
                if let Some(ref l) = latest {
                    let _ = st.db.upsert_single_event(&source.id, l);
                }
                let msg = "Recurring series changed on Google Calendar before replacement was created — review latest event before splitting again";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
        }
        if let Some(prebuilt) = payload.get("built_replacement_body").cloned() {
            prebuilt
        } else {
            let preserved: Option<Vec<String>> = payload
                .get("preserved_recurrence")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            match build_complete_following_replacement(
                &master,
                &ev,
                payload.get("body").unwrap_or(&Value::Null),
                preserved,
                &op.split_event_id,
                &op.id,
                meet,
            ) {
                Ok(b) => b,
                Err(msg) => {
                    let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st
                            .db
                            .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&msg));
                    }
                    st.emit_outcome(effect_id, false, msg);
                    return;
                }
            }
        }
    } else if split_prepared
        && let Some(prebuilt) = payload.get("built_replacement_body").cloned()
        && let Some(expected_truncated_rules) = payload
            .get("expected_truncated_rules")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
    {
        let master = match st
            .provider
            .get_event(
                token,
                &source.remote_id,
                &master_remote_id,
                &source.account_email,
                &source.time_zone,
            )
            .await
        {
            Ok(m) => m,
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        };
        let live_rules = crate::db::extract_recurrence_rules(&master.raw_json);
        let prev_master_etag = payload
            .get("master_etag_before_split")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if normalize_rrule_set(&live_rules) == normalize_rrule_set(&expected_truncated_rules) {
            // Step 1 ALREADY landed on Google before our response was lost / process crashed!
            let mut next_payload = payload.clone();
            if let Some(obj) = next_payload.as_object_mut() {
                obj.insert("master_truncated".into(), json!(true));
                obj.insert("truncated_master_etag".into(), json!(master.etag));
            }
            let _ = st.db.update_op_payload(&op.id, &next_payload.to_string());
            prebuilt
        } else if !prev_master_etag.is_empty() && master.etag == prev_master_etag {
            // Step 1 never reached Google; re-run Step 1 PATCH safely with the exact checkpoint!
            let trunc_body = json!({ "recurrence": expected_truncated_rules });
            match st
                .provider
                .patch_event(
                    token,
                    &source.remote_id,
                    &master_remote_id,
                    &source.account_email,
                    &source.time_zone,
                    Some(&master.etag),
                    &trunc_body,
                    SendUpdates::None,
                    false,
                )
                .await
            {
                Ok(truncated_master) => {
                    let mut next_payload = payload.clone();
                    if let Some(obj) = next_payload.as_object_mut() {
                        obj.insert("master_truncated".into(), json!(true));
                        obj.insert("truncated_master_etag".into(), json!(truncated_master.etag));
                    }
                    let _ = st.db.update_op_payload(&op.id, &next_payload.to_string());
                    prebuilt
                }
                Err(ProviderError::Conflict(_)) => {
                    let latest = st
                        .provider
                        .get_event(
                            token,
                            &source.remote_id,
                            &ev.remote_id,
                            &source.account_email,
                            &source.time_zone,
                        )
                        .await
                        .ok();
                    let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
                    if let Some(ref l) = latest {
                        let _ = st.db.upsert_single_event(&source.id, l);
                    }
                    let msg = "Recurring series changed on Google Calendar — review latest before splitting";
                    let _ = st.db.mark_op_conflict(&op.id, msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                    }
                    st.emit_outcome(effect_id, false, msg);
                    return;
                }
                Err(e) => {
                    record_op_error(st, op, attempt_num, &e, effect_id);
                    return;
                }
            }
        } else {
            // Master changed concurrently to something else before Step 1 landed.
            let latest = st
                .provider
                .get_event(
                    token,
                    &source.remote_id,
                    &ev.remote_id,
                    &source.account_email,
                    &source.time_zone,
                )
                .await
                .ok();
            let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
            if let Some(ref l) = latest {
                let _ = st.db.upsert_single_event(&source.id, l);
            }
            let msg = "Recurring series changed on Google Calendar — review latest before splitting";
            let _ = st.db.mark_op_conflict(&op.id, msg);
            if let Some(ref did) = op.draft_id {
                let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
            }
            st.emit_outcome(effect_id, false, msg);
            return;
        }
    } else {
        let master = match verify_reviewed_etag_and_fetch_master(
            st,
            op,
            &ev,
            &master_remote_id,
            source,
            token,
        )
        .await
        {
            Ok(m) => m,
            Err(ProviderError::Conflict(_)) => {
                let latest = st
                    .provider
                    .get_event(
                        token,
                        &source.remote_id,
                        &ev.remote_id,
                        &source.account_email,
                        &source.time_zone,
                    )
                    .await
                    .ok();
                let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
                if let Some(ref l) = latest {
                    let _ = st.db.upsert_single_event(&source.id, l);
                }
                let msg = "Recurring series changed on Google Calendar — review latest before splitting";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        };

        // Splitting at the FIRST occurrence (`orig_start <= master.start`) would produce UNTIL < DTSTART;
        // semantically "this & following" from the first occurrence IS editing the whole series (`all`).
        let is_first_occurrence = if all_day {
            split_date.as_str() <= master.start_date.as_str()
        } else {
            orig_start_ms <= master.start_ms
        };
        if is_first_occurrence {
            let mut all_payload = payload.clone();
            if let Some(obj) = all_payload.as_object_mut() {
                obj.insert("scope".into(), json!("all"));
            }
            exec_update_op(st, op, attempt_num, source, token, &all_payload, effect_id).await;
            return;
        }

        let master_rules = crate::db::extract_recurrence_rules(&master.raw_json);
        let truncated_rules = match prepare_following_split_rules(
            &master_rules,
            split_start_utc,
            all_day,
            &split_date,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st
                        .db
                        .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&msg));
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
        };

        // Recompute remaining COUNT if master has a finite `COUNT=N` by counting ORIGINAL
        // recurrence slots (`originalStartTime` including `showDeleted=true` cancelled instances)
        // and rejecting moved instances that crossed the split boundary BEFORE Step 1!
        let replacement_rules: Option<Vec<String>> = if let Some(total_count) =
            extract_rrule_count(&master_rules)
        {
            match st
                .provider
                .list_instances(
                    token,
                    &source.remote_id,
                    &master_remote_id,
                    &source.account_email,
                    &source.time_zone,
                    None,
                    None,
                    true,
                )
                .await
            {
                Ok(all_instances) => {
                    let mut prior_slots = HashSet::<i64>::new();
                    for inst in &all_instances {
                        let inst_orig_ms = extract_provider_instance_original_start_ms(inst);
                        if inst.status != "cancelled" {
                            let crossed = (inst_orig_ms < orig_start_ms
                                && inst.start_ms >= orig_start_ms)
                                || (inst_orig_ms >= orig_start_ms && inst.start_ms < orig_start_ms);
                            if crossed {
                                let msg = "Series has an overridden occurrence moved across the split point — use Open in Google to split safely";
                                let _ = st.db.mark_op_failed(&op.id, false, None, msg);
                                if let Some(ref did) = op.draft_id {
                                    let _ = st.db.update_draft_state(
                                        did,
                                        CalendarDraftLifecycle::Failed,
                                        Some(msg),
                                    );
                                }
                                st.emit_outcome(effect_id, false, msg);
                                return;
                            }
                        }
                        if inst_orig_ms < orig_start_ms {
                            prior_slots.insert(inst_orig_ms);
                        }
                    }
                    let prior_count = prior_slots.len() as u32;
                    let remaining = total_count.saturating_sub(prior_count);
                    if remaining == 0 {
                        let msg = "No remaining occurrences in finite COUNT series after split point";
                        let _ = st.db.mark_op_failed(&op.id, false, None, msg);
                        if let Some(ref did) = op.draft_id {
                            let _ = st.db.update_draft_state(
                                did,
                                CalendarDraftLifecycle::Failed,
                                Some(msg),
                            );
                        }
                        st.emit_outcome(effect_id, false, msg);
                        return;
                    }
                    rewrite_rrule_with_remaining_count(&master_rules, remaining)
                }
                Err(_) => {
                    let msg = "Could not compute remaining COUNT for finite recurring split — use Open in Google";
                    let _ = st.db.mark_op_failed(&op.id, false, None, msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st
                            .db
                            .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(msg));
                    }
                    st.emit_outcome(effect_id, false, msg);
                    return;
                }
            }
        } else {
            Some(master_rules.clone())
        };

        // Build & VALIDATE the COMPLETE replacement body (including recurrence syntax) BEFORE Step 1!
        let built_replacement = match build_complete_following_replacement(
            &master,
            &ev,
            payload.get("body").unwrap_or(&Value::Null),
            replacement_rules.clone(),
            &op.split_event_id,
            &op.id,
            meet,
        ) {
            Ok(b) => b,
            Err(msg) => {
                let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st
                        .db
                        .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&msg));
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
        };

        // DURABLE CHECKPOINT BEFORE STEP 1 PATCH: persist prepared split intent, expected truncated
        // RRULE, and complete replacement body so a response loss or crash during Step 1 reconciles
        // cleanly on retry instead of losing the future series!
        let mut prep_payload = payload.clone();
        if let Some(obj) = prep_payload.as_object_mut() {
            obj.insert("split_prepared".into(), json!(true));
            obj.insert("master_etag_before_split".into(), json!(master.etag));
            obj.insert("original_master_rules".into(), json!(master_rules));
            obj.insert("expected_truncated_rules".into(), json!(truncated_rules));
            obj.insert(
                "preserved_recurrence".into(),
                json!(replacement_rules.unwrap_or_default()),
            );
            obj.insert("built_replacement_body".into(), built_replacement.clone());
        }
        if let Err(e) = st.db.update_op_payload(&op.id, &prep_payload.to_string()) {
            let msg = format!("Failed to checkpoint recurring split before Step 1: {e}");
            let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
            if let Some(ref did) = op.draft_id {
                let _ = st
                    .db
                    .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&msg));
            }
            st.emit_outcome(effect_id, false, msg);
            return;
        }

        // Step 1: Truncate master RRULE with UNTIL.
        let trunc_body = json!({ "recurrence": truncated_rules });
        match st
            .provider
            .patch_event(
                token,
                &source.remote_id,
                &master_remote_id,
                &source.account_email,
                &source.time_zone,
                Some(&master.etag),
                &trunc_body,
                SendUpdates::None,
                false,
            )
            .await
        {
            Ok(truncated_master) => {
                if let Some(obj) = prep_payload.as_object_mut() {
                    obj.insert("master_truncated".into(), json!(true));
                    obj.insert("truncated_master_etag".into(), json!(truncated_master.etag));
                }
                let _ = st.db.update_op_payload(&op.id, &prep_payload.to_string());
            }
            Err(ProviderError::Conflict(_)) => {
                let latest = st
                    .provider
                    .get_event(
                        token,
                        &source.remote_id,
                        &ev.remote_id,
                        &source.account_email,
                        &source.time_zone,
                    )
                    .await
                    .ok();
                let latest_etag = latest.as_ref().map(|e| e.etag.as_str());
                if let Some(ref l) = latest {
                    let _ = st.db.upsert_single_event(&source.id, l);
                }
                let msg = "Recurring series changed on Google Calendar — review latest before splitting";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, latest_etag, msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        }
        built_replacement
    };

    // Step 2: Create replacement series with deterministic persisted `op.split_event_id`.
    // Pass `conferenceDataVersion=1` whenever `meet == true` OR preserved `conferenceData` is
    // present so copied master Meet/Zoom links are never stripped by Google!
    let create_with_conf = meet || new_body.get("conferenceData").is_some();
    let created = match st
        .provider
        .create_event(
            token,
            &source.remote_id,
            &source.account_email,
            &source.time_zone,
            &new_body,
            send_updates,
            create_with_conf,
        )
        .await
    {
        Ok(ev) => ev,
        Err(ProviderError::AlreadyExists(_)) => {
            // Partial retry recovery: replacement series already created under `op.split_event_id`!
            match st
                .provider
                .get_event(
                    token,
                    &source.remote_id,
                    &op.split_event_id,
                    &source.account_email,
                    &source.time_zone,
                )
                .await
            {
                Ok(ev) => ev,
                Err(e) => {
                    record_op_error(st, op, attempt_num, &e, effect_id);
                    return;
                }
            }
        }
        Err(e @ (ProviderError::BadRequest(_) | ProviderError::Forbidden(_))) => {
            // Permanent non-retryable Step-2 rejection:
            // 1. Require BOTH `original_master_rules` AND an explicit `truncated_master_etag`
            //    (NEVER send rollback PATCH with `If-Match: None`!).
            // 2. Persist `rollback_pending = true` BEFORE sending the restoring PATCH so a lost
            //    response or crash reconciles live master on retry instead of duplicating future series!
            // 3. Once rollback is confirmed, mark the op terminal (`conflict`) so blind retry can
            //    NEVER re-run Step 2 against the restored series!
            let latest_payload: Value = st
                .db
                .get_pending_op(&op.id)
                .ok()
                .flatten()
                .and_then(|o| serde_json::from_str(&o.payload_json).ok())
                .unwrap_or_else(|| payload.clone());
            let orig_rules: Vec<String> = latest_payload
                .get("original_master_rules")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let trunc_etag = latest_payload
                .get("truncated_master_etag")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let Some(if_match_etag) = trunc_etag.filter(|_| !orig_rules.is_empty()) else {
                let msg = format!(
                    "Google rejected replacement series ({e}) and rollback ETag is unavailable — inspect series in Open in Google"
                );
                let _ = st.db.mark_op_conflict(&op.id, &msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, None, &msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            };

            let mut pending_rb_payload = latest_payload.clone();
            if let Some(obj) = pending_rb_payload.as_object_mut() {
                obj.insert("rollback_pending".into(), json!(true));
            }
            if let Err(db_err) = st
                .db
                .update_op_payload(&op.id, &pending_rb_payload.to_string())
            {
                let msg = format!(
                    "Google rejected replacement series ({e}); failed to checkpoint rollback ({db_err}) — inspect series in Open in Google"
                );
                let _ = st.db.mark_op_conflict(&op.id, &msg);
                if let Some(ref did) = op.draft_id {
                    let _ = st.db.mark_draft_conflict(did, None, &msg);
                }
                st.emit_outcome(effect_id, false, msg);
                return;
            }

            match st
                .provider
                .patch_event(
                    token,
                    &source.remote_id,
                    &master_remote_id,
                    &source.account_email,
                    &source.time_zone,
                    Some(&if_match_etag),
                    &json!({ "recurrence": orig_rules }),
                    SendUpdates::None,
                    false,
                )
                .await
            {
                Ok(_) => {
                    let mut reverted = pending_rb_payload;
                    if let Some(obj) = reverted.as_object_mut() {
                        obj.insert("rollback_pending".into(), json!(false));
                        obj.insert("master_truncated".into(), json!(false));
                        obj.insert("split_prepared".into(), json!(false));
                    }
                    let _ = st.db.update_op_payload(&op.id, &reverted.to_string());
                    let latest = st
                        .provider
                        .get_event(
                            token,
                            &source.remote_id,
                            &ev.remote_id,
                            &source.account_email,
                            &source.time_zone,
                        )
                        .await
                        .ok();
                    let latest_etag = latest.as_ref().map(|x| x.etag.as_str());
                    if let Some(ref l) = latest {
                        let _ = st.db.upsert_single_event(&source.id, l);
                    }
                    let msg = format!(
                        "Google rejected replacement series ({e}); original recurring series was restored — review latest before splitting again"
                    );
                    let _ = st.db.mark_op_conflict(&op.id, &msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st.db.mark_draft_conflict(did, latest_etag, &msg);
                    }
                    st.emit_outcome(effect_id, false, msg);
                }
                Err(ProviderError::Conflict(_)) => {
                    let msg = format!(
                        "Google rejected replacement series ({e}) and master changed concurrently before rollback — inspect series in Open in Google"
                    );
                    let _ = st.db.mark_op_conflict(&op.id, &msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st.db.mark_draft_conflict(did, None, &msg);
                    }
                    st.emit_outcome(effect_id, false, msg);
                }
                Err(rb_err) => {
                    // Rollback outcome is uncertain (e.g. response lost): keep `rollback_pending = true`
                    // so retry reconciles live master rather than ever executing Step 2!
                    let msg = format!(
                        "Google rejected replacement series ({e}); rollback confirmation interrupted ({rb_err}) — retry safely to verify series state"
                    );
                    let _ = st.db.mark_op_failed(&op.id, true, None, &msg);
                    if let Some(ref did) = op.draft_id {
                        let _ = st
                            .db
                            .update_draft_state(did, CalendarDraftLifecycle::Failed, Some(&msg));
                    }
                    st.emit_outcome(effect_id, false, msg);
                }
            }
            return;
        }
        Err(e) => {
            record_op_error(st, op, attempt_num, &e, effect_id);
            return;
        }
    };

    let _ = st
        .db
        .mark_recurring_series_deleted(&source.id, &master_remote_id, Some(orig_start_ms));
    let local_id = upsert_event_or_expanded_instances(st, source, token, &created).await;
    let result_json = json!({
        "event_id": local_id,
        "remote_id": created.remote_id,
        "split_event_id": op.split_event_id,
        "etag": created.etag,
    })
    .to_string();
    let _ = st.db.mark_op_done(&op.id, &result_json);
    if let Some(ref did) = op.draft_id {
        let _ = st.db.discard_draft(did);
    }
    st.emit_outcome(effect_id, true, format!("Split & updated “{}”", created.title));
}

async fn exec_delete_op(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    source: &StoredSourceRow,
    token: &str,
    payload: &Value,
    effect_id: Option<u64>,
) {
    let Some(ref event_id) = op.event_id else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Missing event_id");
        return;
    };
    let Some(ev) = st.db.get_event(event_id).ok().flatten() else {
        let _ = st.db.mark_op_done(&op.id, "{}");
        return;
    };
    let scope = RecurrenceScope::from_str_lossy(
        payload.get("scope").and_then(|v| v.as_str()).unwrap_or("this"),
    );
    let notify = payload.get("notify").and_then(|v| v.as_bool()).unwrap_or(false);
    let send_updates = if notify {
        SendUpdates::All
    } else {
        SendUpdates::None
    };

    if scope == RecurrenceScope::Following
        && let Some(ref master_remote_id) = ev.recurring_event_id
    {
        let master = match verify_reviewed_etag_and_fetch_master(
            st,
            op,
            &ev,
            master_remote_id,
            source,
            token,
        )
        .await
        {
            Ok(m) => m,
            Err(ProviderError::Conflict(_)) => {
                let msg = "Recurring series changed on Google Calendar before delete — review latest";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                st.emit_outcome(effect_id, false, msg);
                return;
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        };
        let (orig_utc, orig_date, orig_ms) = extract_original_instance_start(&ev);
        let is_first_occurrence = if ev.all_day {
            orig_date.as_str() <= master.start_date.as_str()
        } else {
            orig_ms <= master.start_ms
        };
        if is_first_occurrence {
            // Deleting "this & following" from the first occurrence deletes the whole series!
            match st
                .provider
                .delete_event(
                    token,
                    &source.remote_id,
                    master_remote_id,
                    Some(&master.etag),
                    send_updates,
                )
                .await
            {
                Ok(()) | Err(ProviderError::NotFound(_)) => {
                    let _ = st
                        .db
                        .mark_recurring_series_deleted(&source.id, master_remote_id, None);
                    let _ = st.db.mark_op_done(&op.id, r#"{"deleted":"all"}"#);
                    st.emit_outcome(effect_id, true, format!("Deleted “{}”", ev.title));
                }
                Err(ProviderError::Conflict(_)) => {
                    let msg = "Event changed on Google Calendar before delete — review latest";
                    let _ = st.db.mark_op_conflict(&op.id, msg);
                    st.emit_outcome(effect_id, false, msg);
                }
                Err(e) => record_op_error(st, op, attempt_num, &e, effect_id),
            }
            return;
        }
        let master_rules = crate::db::extract_recurrence_rules(&master.raw_json);
        let truncated = match prepare_following_split_rules(
            &master_rules,
            orig_utc,
            ev.all_day,
            &orig_date,
        ) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                let _ = st.db.mark_op_failed(&op.id, false, None, &msg);
                st.emit_outcome(effect_id, false, msg);
                return;
            }
        };
        let trunc_body = json!({ "recurrence": truncated });
        match st
            .provider
            .patch_event(
                token,
                &source.remote_id,
                master_remote_id,
                &source.account_email,
                &source.time_zone,
                Some(&master.etag),
                &trunc_body,
                send_updates,
                false,
            )
            .await
        {
            Ok(_) => {
                let _ = st.db.mark_recurring_series_deleted(
                    &source.id,
                    master_remote_id,
                    Some(orig_ms),
                );
                let _ = st.db.mark_op_done(&op.id, r#"{"deleted":"following"}"#);
                st.emit_outcome(effect_id, true, format!("Removed following “{}”", ev.title));
            }
            Err(ProviderError::Conflict(_)) => {
                let msg = "Event changed on Google Calendar before delete — review latest";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                st.emit_outcome(effect_id, false, msg);
            }
            Err(e) => record_op_error(st, op, attempt_num, &e, effect_id),
        }
        return;
    }

    let (target_remote_id, if_match) = if scope == RecurrenceScope::All
        && let Some(ref master_remote_id) = ev.recurring_event_id
    {
        match verify_reviewed_etag_and_fetch_master(
            st,
            op,
            &ev,
            master_remote_id,
            source,
            token,
        )
        .await
        {
            Ok(master) => (master_remote_id.clone(), Some(master.etag)),
            Err(ProviderError::Conflict(_)) => {
                let msg = "Recurring series changed on Google Calendar before delete — review latest";
                let _ = st.db.mark_op_conflict(&op.id, msg);
                st.emit_outcome(effect_id, false, msg);
                return;
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        }
    } else {
        (
            ev.remote_id.clone(),
            (!op.base_etag.is_empty()).then(|| op.base_etag.clone()),
        )
    };

    match st
        .provider
        .delete_event(
            token,
            &source.remote_id,
            &target_remote_id,
            if_match.as_deref(),
            send_updates,
        )
        .await
    {
        Ok(()) | Err(ProviderError::NotFound(_)) => {
            if scope == RecurrenceScope::All
                && let Some(ref master_id) = ev.recurring_event_id
            {
                let _ = st
                    .db
                    .mark_recurring_series_deleted(&source.id, master_id, None);
            } else {
                let _ = st.db.mark_event_deleted(&ev.id);
            }
            let _ = st.db.mark_op_done(&op.id, r#"{"deleted":true}"#);
            st.emit_outcome(effect_id, true, format!("Deleted “{}”", ev.title));
        }
        Err(ProviderError::Conflict(_)) => {
            if let Ok(latest) = st
                .provider
                .get_event(
                    token,
                    &source.remote_id,
                    &ev.remote_id,
                    &source.account_email,
                    &source.time_zone,
                )
                .await
            {
                let _ = st.db.upsert_single_event(&source.id, &latest);
            }
            let msg = "Event changed on Google Calendar before delete — review latest";
            let _ = st.db.mark_op_conflict(&op.id, msg);
            st.emit_outcome(effect_id, false, msg);
        }
        Err(e) => record_op_error(st, op, attempt_num, &e, effect_id),
    }
}

async fn exec_rsvp_op(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    source: &StoredSourceRow,
    token: &str,
    payload: &Value,
    effect_id: Option<u64>,
) {
    let Some(ref event_id) = op.event_id else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Missing event_id");
        return;
    };
    let Some(ev) = st.db.get_event(event_id).ok().flatten() else {
        let _ = st.db.mark_op_failed(&op.id, false, None, "Event not found");
        return;
    };
    let resp_str = payload
        .get("response")
        .and_then(|v| v.as_str())
        .unwrap_or("accepted");

    let mut current_raw = ev.raw_json.clone();
    let mut current_etag = ev.etag.clone();

    for attempt in 0..2 {
        let body = build_rsvp_patch_body(&current_raw, &ev.account_email, resp_str);
        match st
            .provider
            .patch_event(
                token,
                &source.remote_id,
                &ev.remote_id,
                &source.account_email,
                &source.time_zone,
                (!current_etag.is_empty()).then_some(current_etag.as_str()),
                &body,
                SendUpdates::All,
                false,
            )
            .await
        {
            Ok(updated) => {
                let _ = st.db.upsert_single_event(&source.id, &updated);
                let _ = st
                    .db
                    .mark_op_done(&op.id, &json!({ "response": resp_str }).to_string());
                st.emit_outcome(effect_id, true, format!("RSVP: {resp_str}"));
                return;
            }
            Err(ProviderError::Conflict(_)) if attempt == 0 => {
                // Fetch fresh attendee list and retry RSVP once cleanly.
                if let Ok(latest) = st
                    .provider
                    .get_event(
                        token,
                        &source.remote_id,
                        &ev.remote_id,
                        &source.account_email,
                        &source.time_zone,
                    )
                    .await
                {
                    current_raw = latest.raw_json.clone();
                    current_etag = latest.etag.clone();
                    let _ = st.db.upsert_single_event(&source.id, &latest);
                    continue;
                }
            }
            Err(e) => {
                record_op_error(st, op, attempt_num, &e, effect_id);
                return;
            }
        }
    }
}

fn record_op_error(
    st: &SharedState,
    op: &StoredPendingOp,
    attempt_num: i64,
    err: &ProviderError,
    effect_id: Option<u64>,
) {
    let uncertain = err.is_uncertain_network();
    let msg = err.to_string();
    let next_retry = if err.is_retryable() && attempt_num < st.schedule.max_auto_retries {
        let shift = (attempt_num.saturating_sub(1)).clamp(0, 5) as u32;
        let backoff = st.schedule.op_retry_base_ms.saturating_mul(1i64 << shift);
        Some(st.now_ms() + backoff)
    } else {
        None
    };
    let _ = st.db.mark_op_failed(&op.id, uncertain, next_retry, &msg);
    if next_retry.is_some() {
        st.retry_wake.notify_one();
    }
    if let Some(ref did) = op.draft_id {
        let draft_state = if next_retry.is_some() {
            // Keep draft in Saving while automatic backoff retries are still scheduled!
            CalendarDraftLifecycle::Saving
        } else {
            CalendarDraftLifecycle::Failed
        };
        let _ = st.db.update_draft_state(did, draft_state, Some(&msg));
    }
    st.emit_outcome(effect_id, false, msg);
}

// =============================================================================
// Multi-Account Google FreeBusy + Lazy Hover Details (`Find a Time`)
// =============================================================================

#[allow(clippy::too_many_arguments)]
async fn run_check_availability(
    st: &SharedState,
    availability_id: String,
    draft_id: String,
    primary_account_id: String,
    date: String,
    window_start_min: u16,
    window_end_min: u16,
    duration_mins: u16,
    zone: String,
    raw_guests: Vec<String>,
    effect_id: Option<u64>,
) -> Result<(), String> {
    let tz = parse_iana_zone(&zone).map_err(|e| e.to_string())?;
    let (time_min, time_max) =
        day_window_utc_bounds(&date, window_start_min, window_end_min, tz.name())
            .map_err(|e| e.to_string())?;

    let accounts: Vec<SharedAccountRow> = st
        .db
        .with_conn(|c| Ok(list_calendar_enabled_accounts(c)?))
        .map_err(|e| e.to_string())?;
    if accounts.is_empty() {
        return Err("No Calendar-enabled Google accounts connected".into());
    }

    // Order connected accounts with `primary_account_id` first for deterministic fallback!
    let mut ordered_accounts: Vec<SharedAccountRow> = Vec::with_capacity(accounts.len());
    if let Some(primary) = accounts.iter().find(|a| a.id == primary_account_id) {
        ordered_accounts.push(primary.clone());
    }
    for a in &accounts {
        if ordered_accounts.iter().all(|x| x.id != a.id) {
            ordered_accounts.push(a.clone());
        }
    }
    let effective_primary_id = ordered_accounts[0].id.clone();

    // Parse guests preserving `?` optional flag, using canonical fingerprint shared with Core/Agents.
    let parsed_guests: Vec<(String, bool)> = raw_guests
        .iter()
        .flat_map(|g| parse_guests_csv(g))
        .collect();
    let guests_fingerprint = draft_guest_fingerprint(&raw_guests.join(", "));

    let req_json = json!({
        "date": date,
        "window_start_min": window_start_min,
        "window_end_min": window_end_min,
        "duration_mins": duration_mins,
        "zone": tz.name(),
        "guests_fingerprint": guests_fingerprint,
        "guests": parsed_guests.iter().map(|(e, _)| e).collect::<Vec<_>>(),
    })
    .to_string();

    // Record pending state immediately so UI opens Find a Time cleanly.
    let _ = st.db.upsert_availability(
        &availability_id,
        &draft_id,
        &effective_primary_id,
        &req_json,
        "[]",
        "[]",
        "{}",
        "pending",
        st.now_ms(),
        None,
    );
    st.emit_hydration();

    // Pre-fetch valid tokens per connected account.
    let mut acct_tokens: HashMap<String, Result<String, String>> = HashMap::new();
    for a in &ordered_accounts {
        let tok = st.access_token_for_account(&a.id).await;
        acct_tokens.insert(a.id.clone(), tok);
    }

    // 1. Build `You` track across ALL owned calendars of ALL connected accounts (ignoring `visible`!).
    let all_sources = st.db.list_active_sources(None).unwrap_or_default();
    let mut you_busy: Vec<TrackBusyBlock> = Vec::new();
    let mut you_checked_cals = 0usize;
    let mut you_errors: Vec<String> = Vec::new();
    let mut detail_targets: Vec<(String, String, String, String)> = Vec::new(); // (track_id, account_id, cal_remote_id, cal_label)

    for acct in &ordered_accounts {
        // Only include calendars OWNED by this account (primary or owner role), never a
        // colleague's shared calendar where we merely have `writer` access!
        let owned_cals: Vec<&StoredSourceRow> = all_sources
            .iter()
            .filter(|s| {
                s.account_id == acct.id
                    && (s.is_primary || s.access_role == CalendarAccessRole::Owner)
            })
            .collect();
        let cal_ids: Vec<String> = if owned_cals.is_empty() {
            vec!["primary".into()]
        } else {
            owned_cals.iter().map(|s| s.remote_id.clone()).collect()
        };

        let token = match acct_tokens.get(&acct.id) {
            Some(Ok(t)) => t,
            Some(Err(e)) => {
                you_errors.push(format!("{}: {e}", acct.email));
                continue;
            }
            None => continue,
        };

        let fb_req = ProviderFreeBusyRequest {
            time_min,
            time_max,
            time_zone: tz.name().to_string(),
            calendar_ids: cal_ids.clone(),
        };
        match st.provider.free_busy(token, &fb_req).await {
            Ok(resp) => {
                for cid in &cal_ids {
                    let cal_label = owned_cals
                        .iter()
                        .find(|s| &s.remote_id == cid)
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| acct.email.clone());
                    if let Some(entry) = resp.calendars.get(cid) {
                        if !entry.errors.is_empty() {
                            you_errors.push(format!("{cal_label}: {}", entry.errors.join(", ")));
                        } else {
                            you_checked_cals += 1;
                            for b in &entry.busy {
                                if let Some((sm, em)) =
                                    utc_interval_to_day_minutes(b.start, b.end, &date, tz)
                                {
                                    you_busy.push(TrackBusyBlock {
                                        start_min: sm,
                                        end_min: em,
                                        title: "Busy".into(),
                                        time_label: format!("{}–{}", format_hm(sm), format_hm(em)),
                                        location: String::new(),
                                        calendar_label: cal_label.clone(),
                                        is_private: true,
                                    });
                                }
                            }
                            if !entry.busy.is_empty() {
                                detail_targets.push((
                                    "you".into(),
                                    acct.id.clone(),
                                    cid.clone(),
                                    cal_label,
                                ));
                            }
                        }
                    } else {
                        you_errors.push(format!("{cal_label}: missing from FreeBusy response"));
                    }
                }
            }
            Err(e) => {
                you_errors.push(format!("{}: {e}", acct.email));
            }
        }
    }

    let you_coverage = if !you_errors.is_empty() {
        TrackCoverage::Error
    } else if you_checked_cals > 0 {
        TrackCoverage::Checked
    } else {
        TrackCoverage::Unknown
    };
    let you_detail = if !you_errors.is_empty() {
        format!("Partial/error: {}", you_errors.join("; "))
    } else {
        format!(
            "Checked across {you_checked_cals} calendar{}",
            if you_checked_cals == 1 { "" } else { "s" }
        )
    };

    let mut tracks: Vec<AvailabilityTrack> = vec![AvailabilityTrack {
        id: "you".into(),
        label: "You".into(),
        detail: you_detail,
        coverage: you_coverage,
        optional: false,
        busy: you_busy,
    }];

    // 2. Query guests on primary account first, falling back across remaining connected accounts
    //    for any guest returning `notFound` / `groupTooBig` / error!
    let mut unresolved: Vec<(String, bool)> = parsed_guests.clone();
    let mut guest_results: HashMap<String, AvailabilityTrack> = HashMap::new();
    let mut guest_attempts: HashMap<String, Vec<String>> = HashMap::new();

    for acct in &ordered_accounts {
        if unresolved.is_empty() {
            break;
        }
        let token = match acct_tokens.get(&acct.id) {
            Some(Ok(t)) => t,
            Some(Err(e)) => {
                for (email, _) in &unresolved {
                    guest_attempts
                        .entry(email.clone())
                        .or_default()
                        .push(format!("{}: {e}", acct.email));
                }
                continue;
            }
            None => continue,
        };

        let cal_ids: Vec<String> = unresolved.iter().map(|(e, _)| e.clone()).collect();
        let fb_req = ProviderFreeBusyRequest {
            time_min,
            time_max,
            time_zone: tz.name().to_string(),
            calendar_ids: cal_ids,
        };

        match st.provider.free_busy(token, &fb_req).await {
            Ok(resp) => {
                let mut still_unresolved = Vec::new();
                for (email, optional) in unresolved {
                    if let Some(entry) = resp.calendars.get(&email)
                        && entry.errors.is_empty()
                    {
                        let mut blocks = Vec::new();
                        for b in &entry.busy {
                            if let Some((sm, em)) =
                                utc_interval_to_day_minutes(b.start, b.end, &date, tz)
                            {
                                blocks.push(TrackBusyBlock {
                                    start_min: sm,
                                    end_min: em,
                                    title: "Busy".into(),
                                    time_label: format!("{}–{}", format_hm(sm), format_hm(em)),
                                    location: String::new(),
                                    calendar_label: email.clone(),
                                    is_private: true,
                                });
                            }
                        }
                        if !blocks.is_empty() {
                            detail_targets.push((
                                email.clone(),
                                acct.id.clone(),
                                email.clone(),
                                email.clone(),
                            ));
                        }
                        guest_results.insert(
                            email.clone(),
                            AvailabilityTrack {
                                id: email.clone(),
                                label: email.clone(),
                                detail: format!("Checked via {}", acct.email),
                                coverage: TrackCoverage::Checked,
                                optional,
                                busy: blocks,
                            },
                        );
                    } else {
                        let reason = resp
                            .calendars
                            .get(&email)
                            .map(|c| c.errors.join(", "))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "notFound".into());
                        guest_attempts
                            .entry(email.clone())
                            .or_default()
                            .push(format!("{} ({reason})", acct.email));
                        still_unresolved.push((email, optional));
                    }
                }
                unresolved = still_unresolved;
            }
            Err(e) => {
                for (email, _) in &unresolved {
                    guest_attempts
                        .entry(email.clone())
                        .or_default()
                        .push(format!("{} ({e})", acct.email));
                }
            }
        }
    }

    // Preserve guest input order; unresolved guests stay explicitly `Unknown` (NEVER treated as free!).
    for (email, optional) in &parsed_guests {
        if let Some(track) = guest_results.remove(email) {
            tracks.push(track);
        } else {
            let tried = guest_attempts
                .get(email)
                .map(|v| v.join("; "))
                .unwrap_or_else(|| "no account access".into());
            tracks.push(AvailabilityTrack {
                id: email.clone(),
                label: email.clone(),
                detail: format!("Unknown — tried {tried}"),
                coverage: TrackCoverage::Unknown,
                optional: *optional,
                busy: Vec::new(),
            });
        }
    }

    let suggestions = compute_availability_suggestions(
        &tracks,
        window_start_min,
        window_end_min,
        duration_mins,
        window_start_min,
    );
    let coverage_json = serde_json::to_string(&tracks).unwrap_or_else(|_| "[]".into());
    let slots_json = serde_json::to_string(&suggestions).unwrap_or_else(|_| "[]".into());
    let checked_at = st.now_ms();

    st.db
        .upsert_availability(
            &availability_id,
            &draft_id,
            &effective_primary_id,
            &req_json,
            &coverage_json,
            &slots_json,
            "{}",
            "ready",
            checked_at,
            None,
        )
        .map_err(|e| e.to_string())?;

    st.emit_hydration();
    st.push_event(CalendarEvent::AvailabilityUpdated {
        availability_id: availability_id.clone(),
        draft_id: draft_id.clone(),
    });
    st.emit_outcome(effect_id, true, "Checked availability");

    // 3. Lazily enrich busy blocks with readable event titles & locations in background!
    if !detail_targets.is_empty() {
        let mut enriched = tracks;
        let mut details_map: HashMap<String, Vec<Value>> = HashMap::new();
        let mut any_enriched = false;

        for (track_id, acct_id, cal_remote_id, cal_label) in detail_targets {
            let Some(Ok(token)) = acct_tokens.get(&acct_id) else {
                continue;
            };
            let acct_email = ordered_accounts
                .iter()
                .find(|a| a.id == acct_id)
                .map(|a| a.email.as_str())
                .unwrap_or("");
            if let Ok(events) = st
                .provider
                .list_events_window(token, &cal_remote_id, acct_email, time_min, time_max)
                .await
            {
                let mut matched_blocks: Vec<TrackBusyBlock> = Vec::new();
                for ev in events {
                    if ev.transparency == "transparent" || ev.all_day {
                        continue;
                    }
                    let s_dt = DateTime::<Utc>::from_timestamp_millis(ev.start_ms);
                    let e_dt = DateTime::<Utc>::from_timestamp_millis(ev.end_ms);
                    if let (Some(s), Some(e)) = (s_dt, e_dt)
                        && let Some((sm, em)) = utc_interval_to_day_minutes(s, e, &date, tz)
                    {
                        let is_private = ev.visibility == "private"
                            || ev.visibility == "confidential"
                            || ev.title == "(No title)";
                        let title = if is_private {
                            "Busy".into()
                        } else {
                            ev.title.clone()
                        };
                        let loc = if is_private {
                            String::new()
                        } else {
                            ev.location.clone()
                        };
                        matched_blocks.push(TrackBusyBlock {
                            start_min: sm,
                            end_min: em,
                            title: title.clone(),
                            time_label: format!("{}–{}", format_hm(sm), format_hm(em)),
                            location: loc.clone(),
                            calendar_label: cal_label.clone(),
                            is_private,
                        });
                        details_map.entry(track_id.clone()).or_default().push(json!({
                            "start_min": sm,
                            "end_min": em,
                            "title": title,
                            "location": loc,
                            "calendar": cal_label,
                        }));
                    }
                }
                if !matched_blocks.is_empty()
                    && let Some(track) = enriched.iter_mut().find(|t| t.id == track_id)
                {
                    // Update any matching FreeBusy intervals with readable titles/locations.
                    for blk in &mut track.busy {
                        if let Some(m) = matched_blocks
                            .iter()
                            .find(|m| m.start_min < blk.end_min && m.end_min > blk.start_min)
                        {
                            blk.title = m.title.clone();
                            blk.location = m.location.clone();
                            blk.calendar_label = m.calendar_label.clone();
                            blk.is_private = m.is_private;
                            any_enriched = true;
                        }
                    }
                }
            }
        }

        if any_enriched {
            let cov_json = serde_json::to_string(&enriched).unwrap_or_else(|_| "[]".into());
            let det_json = serde_json::to_string(&details_map).unwrap_or_else(|_| "{}".into());
            let _ = st
                .db
                .update_availability_tracks(&availability_id, &cov_json, &det_json);
            st.emit_hydration();
            st.push_event(CalendarEvent::AvailabilityUpdated {
                availability_id,
                draft_id,
            });
        }
    }

    Ok(())
}

// =============================================================================
// Google Event JSON Payload Builders
// =============================================================================

fn build_google_body_from_form(
    form: &CalendarDraftForm,
    base_raw_json: &str,
    is_edit: bool,
    initial_notes: &str,
) -> Result<(Value, DateTime<Utc>, String), String> {
    let title = form.title.trim();
    if title.is_empty() {
        return Err("Event title is required".into());
    }

    let mut obj = serde_json::Map::new();
    obj.insert("summary".into(), json!(title));

    let (start_utc, split_date) = if form.all_day {
        let (sd, ed, s_ms, _) =
            parse_all_day_range(&form.start, &form.end).map_err(|e| e.to_string())?;
        obj.insert("start".into(), json!({ "date": sd }));
        obj.insert("end".into(), json!({ "date": ed }));
        (
            DateTime::<Utc>::from_timestamp_millis(s_ms).unwrap_or_else(Utc::now),
            sd,
        )
    } else {
        let tz = parse_iana_zone(&form.zone).map_err(|e| e.to_string())?;
        let s_utc = parse_user_datetime(&form.start, tz.name()).map_err(|e| e.to_string())?;
        let e_utc = parse_user_datetime(&form.end, tz.name()).map_err(|e| e.to_string())?;
        if e_utc <= s_utc {
            return Err("End time must be after start time".into());
        }
        let sd = s_utc.with_timezone(&tz).format("%Y-%m-%d").to_string();
        obj.insert(
            "start".into(),
            json!({
                "dateTime": s_utc.with_timezone(&tz).to_rfc3339(),
                "timeZone": tz.name(),
            }),
        );
        obj.insert(
            "end".into(),
            json!({
                "dateTime": e_utc.with_timezone(&tz).to_rfc3339(),
                "timeZone": tz.name(),
            }),
        );
        (s_utc, sd)
    };

    obj.insert("location".into(), json!(form.location.trim()));
    // On edits, ONLY send `description` when the user actually edited the notes text — never
    // silently clobber Google's rich HTML description with plain text on time/title-only edits!
    if !is_edit || form.notes != initial_notes {
        obj.insert("description".into(), json!(form.notes));
    }

    // On edits, ONLY include `attendees` when the guest set or optional flags actually changed
    // relative to the current `base_raw_json` so routine Reload/Rebase/time/title edits NEVER
    // overwrite other attendees' RSVPs or server-added guests!
    if !is_edit || normalized_form_guests(&form.guests) != base_non_implicit_guests(base_raw_json) {
        let attendees = build_attendees_preserving_responses(&form.guests, base_raw_json);
        if !is_edit {
            if !attendees.is_empty() {
                obj.insert("attendees".into(), Value::Array(attendees));
            }
        } else {
            obj.insert("attendees".into(), Value::Array(attendees));
        }
    }

    let rules: Vec<String> = form
        .recurrence
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if !rules.is_empty() {
        validate_recurrence_rules(&rules).map_err(|e| e.to_string())?;
        obj.insert("recurrence".into(), json!(rules));
    }

    obj.insert(
        "transparency".into(),
        json!(if form.busy { "opaque" } else { "transparent" }),
    );
    let vis = match form.visibility.trim() {
        "public" | "private" | "confidential" => form.visibility.trim(),
        _ => "default",
    };
    obj.insert("visibility".into(), json!(vis));
    obj.insert(
        "reminders".into(),
        parse_reminders_json(&form.reminders).map_err(|e| e.to_string())?,
    );
    obj.insert("guestsCanModify".into(), json!(form.guests_can_modify));
    obj.insert("guestsCanInviteOthers".into(), json!(form.guests_can_invite));
    obj.insert(
        "guestsCanSeeOtherGuests".into(),
        json!(form.guests_can_see_other_guests),
    );

    Ok((Value::Object(obj), start_utc, split_date))
}

fn build_attendees_preserving_responses(guests_csv: &str, base_raw_json: &str) -> Vec<Value> {
    let mut existing_by_email: HashMap<String, Value> = HashMap::new();
    if let Ok(raw) = serde_json::from_str::<Value>(base_raw_json)
        && let Some(arr) = raw.get("attendees").and_then(|v| v.as_array())
    {
        for a in arr {
            if let Some(em) = a.get("email").and_then(|v| v.as_str()) {
                existing_by_email.insert(em.to_ascii_lowercase(), a.clone());
            }
        }
    }

    let parsed = parse_guests_csv(guests_csv);
    let mut out = Vec::with_capacity(parsed.len() + 1);
    let mut seen = HashSet::new();

    // Preserve organizer/self attendee entry if it existed on the base event.
    for (em, orig) in &existing_by_email {
        let keep_implicit = orig.get("organizer").and_then(|v| v.as_bool()) == Some(true)
            || orig.get("self").and_then(|v| v.as_bool()) == Some(true);
        if keep_implicit && seen.insert(em.clone()) {
            out.push(orig.clone());
        }
    }

    for (email, optional) in parsed {
        if !seen.insert(email.clone()) {
            continue;
        }
        if let Some(mut orig) = existing_by_email.remove(&email) {
            if let Some(m) = orig.as_object_mut() {
                m.insert("optional".into(), json!(optional));
            }
            out.push(orig);
        } else {
            out.push(json!({
                "email": email,
                "optional": optional,
            }));
        }
    }
    out
}

fn build_rsvp_patch_body(raw_json: &str, account_email: &str, response: &str) -> Value {
    let mut attendees: Vec<Value> = serde_json::from_str::<Value>(raw_json)
        .ok()
        .and_then(|v| v.get("attendees").and_then(|a| a.as_array()).cloned())
        .unwrap_or_default();

    let mut updated_self = false;
    for att in &mut attendees {
        let is_self = att.get("self").and_then(|v| v.as_bool()) == Some(true)
            || att
                .get("email")
                .and_then(|v| v.as_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(account_email));
        if is_self {
            if let Some(m) = att.as_object_mut() {
                m.insert("responseStatus".into(), json!(response));
            }
            updated_self = true;
        }
    }
    if !updated_self && !account_email.is_empty() {
        attendees.push(json!({
            "email": account_email,
            "responseStatus": response,
            "self": true,
        }));
    }
    json!({ "attendees": attendees })
}

fn extract_provider_instance_original_start_ms(ev: &ProviderEvent) -> i64 {
    if let Ok(raw) = serde_json::from_str::<Value>(&ev.raw_json)
        && let Some(orig) = raw.get("originalStartTime")
    {
        if let Some(dt_str) = orig.get("dateTime").and_then(|v| v.as_str())
            && let Ok(dt) = DateTime::parse_from_rfc3339(dt_str)
        {
            return dt.timestamp_millis();
        }
        if let Some(d_str) = orig.get("date").and_then(|v| v.as_str())
            && let Ok(nd) = chrono::NaiveDate::parse_from_str(d_str, "%Y-%m-%d")
            && let Some(ndt) = nd.and_hms_opt(0, 0, 0)
        {
            return ndt.and_utc().timestamp_millis();
        }
    }
    ev.start_ms
}

fn normalize_rrule_set(rules: &[String]) -> Vec<String> {
    let mut out: Vec<String> = rules
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let up = trimmed.to_ascii_uppercase();
            if let Some(body) = up.strip_prefix("RRULE:") {
                let mut parts: Vec<&str> = body
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                parts.sort_unstable();
                Some(format!("RRULE:{}", parts.join(";")))
            } else {
                Some(up)
            }
        })
        .collect();
    out.sort();
    out
}

fn normalized_form_guests(guests_csv: &str) -> Vec<(String, bool)> {
    let mut map = HashMap::<String, bool>::new();
    for (email, optional) in parse_guests_csv(guests_csv) {
        map.entry(email.to_ascii_lowercase()).or_insert(optional);
    }
    let mut out: Vec<(String, bool)> = map.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn base_non_implicit_guests(base_raw_json: &str) -> Vec<(String, bool)> {
    let mut map = HashMap::<String, bool>::new();
    if let Ok(raw) = serde_json::from_str::<Value>(base_raw_json)
        && let Some(arr) = raw.get("attendees").and_then(|v| v.as_array())
    {
        for a in arr {
            let is_implicit = a.get("organizer").and_then(|v| v.as_bool()) == Some(true)
                || a.get("self").and_then(|v| v.as_bool()) == Some(true);
            if is_implicit {
                continue;
            }
            if let Some(em) = a.get("email").and_then(|v| v.as_str()) {
                let optional = a.get("optional").and_then(|v| v.as_bool()).unwrap_or(false);
                map.entry(em.trim().to_ascii_lowercase()).or_insert(optional);
            }
        }
    }
    let mut out: Vec<(String, bool)> = map.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// Keep unused imports clean (StoredEventRow & ProviderEvent used across helpers).
#[allow(dead_code)]
fn _type_anchor(_: &StoredEventRow, _: &ProviderEvent) {}
