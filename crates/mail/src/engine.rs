//! Unified asynchronous `MailEngine` runtime shared by macOS (`superapp-desktop`)
//! and Android Galaxy Fold 8 (`superapp-android-jni`).
//!
//! Runs on a small dedicated Tokio runtime, executes drained `Effect`s against
//! SQLite + Gmail REST + Fastmail JMAP, manages the 10-second Undo-Send outbox
//! timer, fetches remote & inline `cid:` images on demand, retries offline
//! `pending_ops`, and pushes `MailEvent` notifications back to the host UI shell.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Utc;
use superapp_core::effects::Effect;
use superapp_core::mail_model::{
    DraftLifecycle, MailDraftRecord, MailFolder, MailHydration, MailProviderKind, MailSyncPhase,
    MailThreadRecord, MailtoPayload,
};
use tokio::sync::{Semaphore, mpsc};

use crate::credentials::{CredentialStore, StoredSecret};
use crate::db::{MailDb, StoredAccountRow};
use crate::gmail::{self, GOOGLE_TOKEN_URL, PkceChallenge};
use crate::html::{ImageResolver, sanitize_for_browser};
#[cfg(not(feature = "test-harness"))]
use crate::images::fetch_and_cache_image;
use crate::images::{IMAGE_CACHE_MAX_BYTES, ImageFetchOutcome};
use crate::jmap::{self, FASTMAIL_SESSION_URL};
use crate::mime::{MimeBinaryPart, prepare_forward_draft, prepare_reply_draft};
use crate::unsubscribe::{UnsubscribeResult, execute_unsubscribe};

/// Sentinel string compiled ONLY when `feature = "test-harness"` is enabled.
/// `scripts/verify.sh` inspects release desktop & Android binaries to guarantee this never leaks into production!
#[cfg(feature = "test-harness")]
pub const SUPERAPP_TEST_HARNESS_SENTINEL: &str = "SUPERAPP_TEST_HARNESS_LINKED_DO_NOT_SHIP";

#[cfg(feature = "test-harness")]
#[used]
static SUPERAPP_TEST_HARNESS_SENTINEL_BYTES: [u8; 41] =
    *b"SUPERAPP_TEST_HARNESS_LINKED_DO_NOT_SHIP\0";

/// Events emitted by `MailEngine` to wake GPUI (`cx.notify`) or Android JNI.
#[derive(Clone, Debug)]
pub enum MailEvent {
    Hydrated(MailHydration),
    EffectOutcome {
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    },
    PendingSendTick {
        draft_id: String,
        to: String,
        remaining_secs: u16,
    },
    PendingSendCleared {
        draft_id: String,
    },
    DraftSynced {
        draft_id: String,
        remote_draft_id: String,
    },
    OpenBrowserPath(PathBuf),
    OpenUrl(String),
    OpenMailto(MailtoPayload),
    AttachmentReady {
        message_id: String,
        attachment_id: String,
        mime_type: String,
        local_path: PathBuf,
    },
    GmailOAuthLaunch {
        auth_url: String,
        state: String,
    },
    GmailOAuthFinished,
    /// Emitted when shared Google Accounts state changes (Calendar enabled/disabled/reconnected/disconnected)
    /// so host shells wake `CalendarEngine` immediately.
    CalendarAccountsChanged,
    DraftCreated {
        draft: Box<MailDraftRecord>,
    },
    ThreadLoaded(Box<MailThreadRecord>),
    ThreadLoadFailed {
        thread_id: String,
    },
}

/// Configurable worker timers and retry pacing (`production()` by default; `manual_test()` disables
/// automatic background timers for 100% deterministic testing!).
#[derive(Clone, Debug)]
pub struct EngineSchedule {
    pub sync_interval: Option<Duration>,
    pub send_tick: Option<Duration>,
    pub img_flush: Option<Duration>,
    pub backfill_batch_delay: Duration,
    pub hydrate_throttle: Duration,
    pub gmail_429_base_ms: u64,
    pub pending_op_backoff_base_ms: i64,
}

impl Default for EngineSchedule {
    fn default() -> Self {
        Self::production()
    }
}

impl EngineSchedule {
    pub fn production() -> Self {
        Self {
            sync_interval: Some(Duration::from_secs(30)),
            send_tick: Some(Duration::from_secs(1)),
            img_flush: Some(Duration::from_millis(200)),
            backfill_batch_delay: Duration::from_millis(120),
            hydrate_throttle: Duration::from_millis(1500),
            gmail_429_base_ms: 1000,
            pending_op_backoff_base_ms: 5000,
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn manual_test() -> Self {
        Self {
            sync_interval: None,
            send_tick: None,
            img_flush: None,
            backfill_batch_delay: Duration::ZERO,
            hydrate_throttle: Duration::ZERO,
            gmail_429_base_ms: 1,
            pending_op_backoff_base_ms: 1,
        }
    }
}

#[cfg(feature = "test-harness")]
#[derive(Clone, Debug)]
pub struct EngineIdleStats {
    pub event_seq: u64,
    pub hydration_count: u64,
}

/// Pre-spawn in-flight job tracker so `wait_idle` waits until EVERY accepted command,
/// startup recovery, child Tokio task, and event publication (`push_event` + `on_wake`) has finished,
/// and propagates any spawned-task panic instead of silently reporting idle!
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
    fn take_panic(&self) -> Option<String> {
        self.panic_msg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    #[cfg(feature = "test-harness")]
    fn pending(&self) -> usize {
        let (lock, _) = &*self.inner;
        *lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(feature = "test-harness")]
    fn wait_zero(&self, timeout: Duration) -> Result<(), usize> {
        let (lock, cvar) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *guard > 0 {
            let now = Instant::now();
            if now >= deadline {
                return Err(*guard);
            }
            let (g, _) = cvar
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        Ok(())
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.inner;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            cvar.notify_all();
        }
    }
}

#[derive(Clone, Default)]
struct HydrateScope {
    account_phases: Arc<Mutex<HashMap<String, MailSyncPhase>>>,
    open_thread_ids: Arc<Mutex<Vec<String>>>,
}

impl HydrateScope {
    fn record_open_thread(&self, thread_id: &str) {
        if thread_id.is_empty() {
            return;
        }
        let mut ids = self
            .open_thread_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = ids.iter().position(|id| id == thread_id) {
            ids.remove(pos);
        }
        ids.push(thread_id.to_string());
        if ids.len() > 12 {
            let excess = ids.len() - 12;
            ids.drain(0..excess);
        }
    }

    fn open_set(&self) -> HashSet<String> {
        self.open_thread_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn set_phase(&self, account_id: &str, phase: MailSyncPhase) {
        self.account_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account_id.to_string(), phase);
    }

    fn clear_phase(&self, account_id: &str) {
        self.account_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account_id);
    }

    fn phases(&self) -> HashMap<String, MailSyncPhase> {
        self.account_phases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyForwardMode {
    Reply,
    ReplyAll,
    Forward,
}

#[derive(Clone, Debug)]
struct PendingOAuth {
    client_id: String,
    client_secret: Option<String>,
    redirect_uri: String,
    pkce: PkceChallenge,
    target_account_id: Option<String>,
    enable_mail: bool,
    enable_calendar: bool,
}

struct FenceCallback(Option<Box<dyn FnOnce() + Send>>);

impl FenceCallback {
    fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(f)))
    }

    fn run(mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl Drop for FenceCallback {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

enum EngineCmd {
    ExecuteEffect {
        effect_id: Option<u64>,
        effect: Effect,
        _job: JobGuard,
    },
    LocalWriteFence {
        on_done: FenceCallback,
        _job: JobGuard,
    },
    SyncAll {
        _job: JobGuard,
    },
    PrepareReplyForward {
        message_id: String,
        mode: ReplyForwardMode,
        _job: JobGuard,
    },
    CompleteAndroidGmailOAuth {
        code: String,
        state: String,
        _job: JobGuard,
    },
    #[cfg(feature = "test-harness")]
    StepSendTick {
        now_ms: i64,
        _job: JobGuard,
    },
    #[cfg(feature = "test-harness")]
    FlushImages {
        _job: JobGuard,
    },
    Shutdown(Option<std::sync::mpsc::SyncSender<()>>),
}

pub struct MailEngineConfig {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub is_android: bool,
    pub default_gmail_client_id: Option<String>,
    pub default_gmail_client_secret: Option<String>,
    pub android_oauth_redirect_uri: String,
    pub schedule: EngineSchedule,
    #[cfg(feature = "test-harness")]
    pub media_host_overrides: Option<crate::images::MediaHostOverrides>,
    #[cfg(feature = "test-harness")]
    pub gmail_token_url: Option<String>,
    #[cfg(feature = "test-harness")]
    pub fastmail_session_url: Option<String>,
}

impl MailEngineConfig {
    pub fn macos_default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let base = PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("dev.superapp.v2");
        let cache = base.join("cache");
        Self {
            data_dir: base,
            cache_dir: cache,
            is_android: false,
            default_gmail_client_id: std::env::var("SUPERAPP_GMAIL_CLIENT_ID").ok(),
            default_gmail_client_secret: std::env::var("SUPERAPP_GMAIL_CLIENT_SECRET").ok(),
            android_oauth_redirect_uri: "dev.superapp.v2:/oauth2redirect".into(),
            schedule: EngineSchedule::production(),
            #[cfg(feature = "test-harness")]
            media_host_overrides: None,
            #[cfg(feature = "test-harness")]
            gmail_token_url: None,
            #[cfg(feature = "test-harness")]
            fastmail_session_url: None,
        }
    }

    pub fn android(files_dir: PathBuf, cache_dir: PathBuf, client_id: Option<String>) -> Self {
        Self {
            data_dir: files_dir,
            cache_dir,
            is_android: true,
            default_gmail_client_id: client_id,
            default_gmail_client_secret: None,
            // Empty by default so Android uses Google's supported RFC 8252 loopback flow
            // (`http://127.0.0.1:<port>/callback`); set a custom reverse-DNS URI only if configured.
            android_oauth_redirect_uri: String::new(),
            schedule: EngineSchedule::production(),
            #[cfg(feature = "test-harness")]
            media_host_overrides: None,
            #[cfg(feature = "test-harness")]
            gmail_token_url: None,
            #[cfg(feature = "test-harness")]
            fastmail_session_url: None,
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn for_test(data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cache_dir,
            is_android: false,
            default_gmail_client_id: None,
            default_gmail_client_secret: None,
            android_oauth_redirect_uri: String::new(),
            schedule: EngineSchedule::manual_test(),
            media_host_overrides: None,
            gmail_token_url: None,
            fastmail_session_url: None,
        }
    }
}

/// Handle owned by the desktop or Android host shell. Cheaply cloneable, thread-safe, non-blocking.
pub struct MailEngine {
    tx: mpsc::UnboundedSender<EngineCmd>,
    db_path: PathBuf,
    creds: Arc<dyn CredentialStore>,
    token_manager: Arc<superapp_accounts::GoogleTokenManager>,
    events: Arc<Mutex<Vec<MailEvent>>>,
    #[allow(dead_code)]
    event_seq: Arc<AtomicU64>,
    #[allow(dead_code)]
    hydration_count: Arc<AtomicU64>,
    jobs: JobTracker,
    on_wake: Arc<dyn Fn() + Send + Sync>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
}

impl MailEngine {
    pub fn start(
        config: MailEngineConfig,
        creds: Arc<dyn CredentialStore>,
        on_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        #[cfg(feature = "test-harness")]
        {
            // Force linker retention of the test-harness sentinel across rlib boundaries.
            let _ = std::hint::black_box(&SUPERAPP_TEST_HARNESS_SENTINEL_BYTES);
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("superapp-mail")
            .build()
            .map_err(|e| format!("failed to start mail tokio runtime: {e}"))?;

        let db_path = superapp_storage::ensure_unified_db(&config.data_dir)
            .map_err(|e| format!("unified db init/migration failed: {e}"))?;
        let initial_db = MailDb::open(&db_path).map_err(|e| format!("mail db open failed: {e}"))?;
        // Never allow persisted `effect_id`s from prior launches to collide with this session's EffectLog.
        let _ = initial_db.clear_stale_pending_op_effect_ids();
        // Automatically upgrade cached top-of-inbox HTML docs whenever `DOC_VERSION` advances.
        let _ = initial_db.rebuild_recent_stale_docs(25, Some(&config.cache_dir.join("images")));
        let (initial_rev, initial_hydration) = initial_db
            .hydrate_snapshot_scoped_with_rev(false, &HashMap::new(), &HashSet::new())
            .map_err(|e| format!("initial hydrate failed: {e}"))?;
        drop(initial_db);

        let (tx, rx) = mpsc::unbounded_channel();
        let events = Arc::new(Mutex::new(vec![MailEvent::Hydrated(initial_hydration)]));
        let event_seq = Arc::new(AtomicU64::new(1));
        let hydration_count = Arc::new(AtomicU64::new(1));
        let jobs = JobTracker::default();
        let on_wake: Arc<dyn Fn() + Send + Sync> = Arc::new(on_wake);

        let worker_events = Arc::clone(&events);
        let worker_seq = Arc::clone(&event_seq);
        let worker_hyd = Arc::clone(&hydration_count);
        let worker_jobs = jobs.clone();
        let worker_wake = Arc::clone(&on_wake);
        let worker_tx = tx.clone();
        let token_url = {
            #[cfg(feature = "test-harness")]
            {
                config
                    .gmail_token_url
                    .clone()
                    .unwrap_or_else(|| GOOGLE_TOKEN_URL.to_string())
            }
            #[cfg(not(feature = "test-harness"))]
            {
                GOOGLE_TOKEN_URL.to_string()
            }
        };
        let token_manager = Arc::new(superapp_accounts::GoogleTokenManager::with_token_url(
            Arc::clone(&creds),
            token_url,
        ));
        let worker_creds = Arc::clone(&creds);
        let worker_token_manager = Arc::clone(&token_manager);
        // Track startup recovery so immediate `wait_idle()` waits for QueuedSend/Sending recovery.
        let startup_job = jobs.begin();

        rt.spawn(async move {
            run_worker(
                config,
                worker_creds,
                worker_token_manager,
                rx,
                worker_tx,
                worker_events,
                initial_rev,
                worker_seq,
                worker_hyd,
                worker_jobs,
                worker_wake,
                startup_job,
            )
            .await;
        });

        Ok(Self {
            tx,
            db_path,
            creds,
            token_manager,
            events,
            event_seq,
            hydration_count,
            jobs,
            on_wake,
            runtime: Mutex::new(Some(rt)),
        })
    }

    pub fn token_manager(&self) -> Arc<superapp_accounts::GoogleTokenManager> {
        Arc::clone(&self.token_manager)
    }

    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        Arc::clone(&self.creds)
    }

    pub fn db_path(&self) -> &std::path::Path {
        &self.db_path
    }

    pub fn dispatch_effect(&self, effect_id: Option<u64>, effect: Effect) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::ExecuteEffect {
            effect_id,
            effect,
            _job,
        });
    }

    /// Runs `on_done` on the mail worker strictly AFTER all previously queued effects have
    /// committed their optimistic local SQLite writes to `superapp.db` (without waiting for
    /// slow remote IMAP/JMAP/Gmail network round-trips). Also invokes `on_done` if the engine
    /// is shutting down so callers waiting on a reply never hang.
    pub fn after_local_writes(&self, on_done: impl FnOnce() + Send + 'static) {
        let _job = self.jobs.begin();
        let cb = FenceCallback::new(on_done);
        let _ = self.tx.send(EngineCmd::LocalWriteFence { on_done: cb, _job });
    }

    pub fn trigger_sync(&self) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::SyncAll { _job });
    }

    pub fn prepare_reply_or_forward(&self, message_id: String, mode: ReplyForwardMode) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::PrepareReplyForward {
            message_id,
            mode,
            _job,
        });
    }

    pub fn complete_android_gmail_oauth(&self, code: String, state: String) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::CompleteAndroidGmailOAuth {
            code,
            state,
            _job,
        });
    }

    #[cfg(feature = "test-harness")]
    pub fn step_send_tick(&self, now_ms: i64) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::StepSendTick { now_ms, _job });
    }

    #[cfg(feature = "test-harness")]
    pub fn flush_images_now(&self) {
        let _job = self.jobs.begin();
        let _ = self.tx.send(EngineCmd::FlushImages { _job });
    }

    #[cfg(feature = "test-harness")]
    pub fn event_seq(&self) -> u64 {
        self.event_seq.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-harness")]
    pub fn hydration_count(&self) -> u64 {
        self.hydration_count.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-harness")]
    pub fn wait_idle(&self, timeout: Duration) -> Result<EngineIdleStats, String> {
        self.jobs.wait_zero(timeout).map_err(|rem| {
            format!(
                "MailEngine::wait_idle timed out after {:?} with {} in-flight job(s), event_seq={}, hydrations={}",
                timeout,
                rem,
                self.event_seq.load(Ordering::Acquire),
                self.hydration_count.load(Ordering::Acquire),
            )
        })?;
        if let Some(panic_msg) = self.jobs.take_panic() {
            return Err(panic_msg);
        }
        Ok(EngineIdleStats {
            event_seq: self.event_seq.load(Ordering::Acquire),
            hydration_count: self.hydration_count.load(Ordering::Acquire),
        })
    }

    #[cfg(feature = "test-harness")]
    pub fn pending_jobs(&self) -> usize {
        self.jobs.pending()
    }

    /// Cleanly terminates the worker loop, awaits worker acknowledgement, and shuts down the
    /// Tokio runtime with bounded timeout. Safe even if called from inside an async runtime.
    pub fn shutdown(&self) {
        let _ = self.shutdown_inner(Duration::from_secs(2), true);
    }

    #[cfg(feature = "test-harness")]
    pub fn shutdown_checked(&self, timeout: Duration) -> Result<(), String> {
        self.shutdown_inner(timeout, false)
    }

    fn shutdown_inner(
        &self,
        timeout: Duration,
        allow_background_in_async: bool,
    ) -> Result<(), String> {
        let in_async = tokio::runtime::Handle::try_current().is_ok();
        if in_async && !allow_background_in_async {
            return Err(
                "MailEngine::shutdown_checked cannot block/join inside a Tokio runtime; call from a sync thread"
                    .into(),
            );
        }
        let rt_opt = self.runtime.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(rt) = rt_opt else {
            return Ok(());
        };
        if in_async {
            let _ = self.tx.send(EngineCmd::Shutdown(None));
            rt.shutdown_background();
            return Ok(());
        }
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
        let sent = self.tx.send(EngineCmd::Shutdown(Some(ack_tx))).is_ok();
        let acked = if sent {
            ack_rx.recv_timeout(timeout).is_ok()
        } else {
            true
        };
        rt.shutdown_timeout(timeout);
        if !acked {
            return Err(format!(
                "MailEngine worker did not acknowledge Shutdown within {:?}",
                timeout
            ));
        }
        Ok(())
    }

    /// Runs a fast read-only FTS5 search directly against WAL SQLite without waiting on the worker loop.
    pub fn search_fts_blocking(&self, query: String) -> Vec<String> {
        MailDb::open(&self.db_path)
            .and_then(|db| db.search_threads_fts(&query, 2000))
            .unwrap_or_default()
    }

    /// Drains all queued `MailEvent`s ready to apply to `ShellState`.
    pub fn drain_events(&self) -> Vec<MailEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    pub fn has_events(&self) -> bool {
        !self
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub fn wake_now(&self) {
        (self.on_wake)();
    }
}

impl Drop for MailEngine {
    fn drop(&mut self) {
        // Keep GUI quit snappy & panic-free even if dropped on main thread or inside Tokio.
        let _ = self.shutdown_inner(Duration::from_millis(250), true);
    }
}

type DraftSaveLockMap = Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;
type FlagLockMap = Arc<Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>>;
type ThreadFlagGenMap = Arc<Mutex<HashMap<(String, String), (u64, u64)>>>;
type ThreadFolderGenMap = Arc<Mutex<HashMap<(String, String), u64>>>;

struct WorkerEnv {
    session_id: String,
    db_path: PathBuf,
    images_dir: PathBuf,
    attachments_dir: PathBuf,
    html_tmp_dir: PathBuf,
    is_android: bool,
    default_gmail_client_id: Option<String>,
    default_gmail_client_secret: Option<String>,
    android_oauth_redirect_uri: String,
    schedule: EngineSchedule,
    #[cfg(feature = "test-harness")]
    media_host_overrides: Option<crate::images::MediaHostOverrides>,
    #[cfg(feature = "test-harness")]
    gmail_token_url: Option<String>,
    #[cfg(feature = "test-harness")]
    fastmail_session_url: Option<String>,
    creds: Arc<dyn CredentialStore>,
    token_manager: Arc<superapp_accounts::GoogleTokenManager>,
    img_sem: Arc<Semaphore>,
    inflight_images: Arc<Mutex<HashSet<String>>>,
    inflight_draft_atts: Arc<Mutex<HashSet<String>>>,
    inflight_cid_threads: Arc<Mutex<HashSet<String>>>,
    image_hydrate_dirty: Arc<AtomicBool>,
    sync_in_flight: Arc<AtomicBool>,
    delta_requested: Arc<AtomicBool>,
    hydrate_scope: HydrateScope,
    sending_drafts: Arc<Mutex<HashSet<String>>>,
    discarded_drafts: Arc<Mutex<HashSet<String>>>,
    draft_save_locks: DraftSaveLockMap,
    flag_locks: FlagLockMap,
    thread_flag_gen: ThreadFlagGenMap,
    thread_folder_gen: ThreadFolderGenMap,
    published_seqs: Arc<Mutex<(u64, HashMap<String, u64>)>>,
    events: Arc<Mutex<Vec<MailEvent>>>,
    #[allow(dead_code)]
    event_seq: Arc<AtomicU64>,
    #[allow(dead_code)]
    hydration_count: Arc<AtomicU64>,
    jobs: JobTracker,
    wake: Arc<dyn Fn() + Send + Sync>,
    self_tx: mpsc::UnboundedSender<EngineCmd>,
}

impl WorkerEnv {
    fn push(&self, ev: MailEvent) {
        {
            let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
            // Coalesce full-snapshot `Hydrated` (and duplicate `ThreadLoaded` for the same thread)
            // so backgrounded/slow consumers (e.g. Android backgrounded or split-screen) stay O(1)
            // in memory and never suffer a resume ANR from queued full-mailbox snapshots.
            match &ev {
                MailEvent::Hydrated(_) => {
                    q.retain(|existing| !matches!(existing, MailEvent::Hydrated(_)));
                }
                MailEvent::ThreadLoaded(rec) => {
                    let tid = rec.id.as_str();
                    q.retain(|existing| {
                        !matches!(existing, MailEvent::ThreadLoaded(old) if old.id == tid)
                    });
                }
                _ => {}
            }
            q.push(ev);
        }
        self.event_seq.fetch_add(1, Ordering::Release);
        (self.wake)();
    }

    fn flag_lock_for(&self, account_id: &str, thread_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.flag_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .entry((account_id.to_string(), thread_id.to_string()))
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn publish_hydration_if_fresh(&self, snapshot_rev: u64, snap: MailHydration) -> bool {
        {
            let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
            // Compare against BOTH the highest published hydration revision AND SQLite's live
            // trigger-maintained `db_rev.seq` (which advances automatically on EVERY write to any
            // snapshot-visible table: image cache, flags, sync, drafts, attachments, etc.).
            let live_rev = MailDb::open(&self.db_path)
                .and_then(|db| db.current_write_rev())
                .unwrap_or(snapshot_rev);
            let mut seqs = self
                .published_seqs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if snapshot_rev < seqs.0 || snapshot_rev < live_rev {
                // Drop stale snapshot captured before a newer DB commit or newer published hydration
                // so it can NEVER evict a fresh Hydrated or land after an EffectOutcome Ack!
                return false;
            }
            seqs.0 = snapshot_rev;
            q.retain(|existing| !matches!(existing, MailEvent::Hydrated(_)));
            q.push(MailEvent::Hydrated(snap));
        }
        self.hydration_count.fetch_add(1, Ordering::Release);
        self.event_seq.fetch_add(1, Ordering::Release);
        (self.wake)();
        true
    }

    fn publish_thread_loaded_if_fresh(&self, snapshot_rev: u64, thread: MailThreadRecord) -> bool {
        {
            let mut q = self.events.lock().unwrap_or_else(|e| e.into_inner());
            let live_rev = MailDb::open(&self.db_path)
                .and_then(|db| db.current_write_rev())
                .unwrap_or(snapshot_rev);
            let mut seqs = self
                .published_seqs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let last_for_tid = seqs.1.get(&thread.id).copied().unwrap_or(0);
            if snapshot_rev < last_for_tid || snapshot_rev < live_rev {
                return false;
            }
            seqs.1.insert(thread.id.clone(), snapshot_rev);
            let tid = thread.id.as_str();
            q.retain(|existing| !matches!(existing, MailEvent::ThreadLoaded(old) if old.id == tid));
            q.push(MailEvent::ThreadLoaded(Box::new(thread)));
        }
        self.event_seq.fetch_add(1, Ordering::Release);
        (self.wake)();
        true
    }

    fn emit_thread_loaded(&self, thread_id: &str) -> bool {
        if let Ok(db) = MailDb::open(&self.db_path) {
            let _ = db.rebuild_thread_rich_docs_if_stale(thread_id, Some(&self.images_dir));
        }
        for _ in 0..3 {
            let loaded = MailDb::open(&self.db_path)
                .ok()
                .and_then(|db| db.load_thread_with_messages_with_rev(thread_id).ok().flatten());
            let Some((snapshot_rev, thread)) = loaded else {
                return false;
            };
            if self.publish_thread_loaded_if_fresh(snapshot_rev, thread) {
                return true;
            }
        }
        true
    }

    fn emit_hydration(&self, syncing: bool) {
        let open_set = self.hydrate_scope.open_set();
        if !open_set.is_empty()
            && let Ok(db) = MailDb::open(&self.db_path)
        {
            for tid in &open_set {
                let _ = db.rebuild_thread_rich_docs_if_stale(tid, Some(&self.images_dir));
            }
        }
        for _ in 0..3 {
            let Ok(db) = MailDb::open(&self.db_path) else {
                return;
            };
            let Ok((snapshot_rev, snap)) = db.hydrate_snapshot_scoped_with_rev(
                syncing,
                &self.hydrate_scope.phases(),
                &open_set,
            ) else {
                return;
            };
            if self.publish_hydration_if_fresh(snapshot_rev, snap) {
                return;
            }
        }
    }

    fn spawn_tracked<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let job = self.jobs.begin();
        let jobs_c = self.jobs.clone();
        tokio::spawn(async move {
            let res = tokio::spawn(fut).await;
            if let Err(err) = res
                && err.is_panic()
            {
                jobs_c.record_panic(format!("mail worker task panicked: {err}"));
            }
            drop(job);
        });
    }

    fn trigger_sync_tracked(&self) {
        let _job = self.jobs.begin();
        let _ = self.self_tx.send(EngineCmd::SyncAll { _job });
    }

    fn gmail_token_endpoint(&self) -> &str {
        #[cfg(feature = "test-harness")]
        if let Some(ref u) = self.gmail_token_url {
            return u.as_str();
        }
        GOOGLE_TOKEN_URL
    }

    fn fastmail_session_endpoint(&self) -> &str {
        #[cfg(feature = "test-harness")]
        if let Some(ref u) = self.fastmail_session_url {
            return u.as_str();
        }
        FASTMAIL_SESSION_URL
    }

    async fn get_gmail_token(&self, account_id: &str) -> Result<String, String> {
        self.token_manager.ensure_access_token(account_id).await
    }
}

async fn next_optional_tick(timer: &mut Option<tokio::time::Interval>) {
    match timer {
        Some(t) => {
            t.tick().await;
        }
        None => std::future::pending::<()>().await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_worker(
    config: MailEngineConfig,
    creds: Arc<dyn CredentialStore>,
    token_manager: Arc<superapp_accounts::GoogleTokenManager>,
    mut rx: mpsc::UnboundedReceiver<EngineCmd>,
    self_tx: mpsc::UnboundedSender<EngineCmd>,
    events: Arc<Mutex<Vec<MailEvent>>>,
    initial_rev: u64,
    #[allow(dead_code)]
    event_seq: Arc<AtomicU64>,
    #[allow(dead_code)]
    hydration_count: Arc<AtomicU64>,
    jobs: JobTracker,
    wake: Arc<dyn Fn() + Send + Sync>,
    startup_job: JobGuard,
) {
    let db_path = superapp_storage::unified_db_path(&config.data_dir);
    let images_dir = config.cache_dir.join("images");
    let attachments_dir = config.cache_dir.join("attachments");
    let html_tmp_dir = config.cache_dir.join("html_tmp");
    let _ = std::fs::create_dir_all(&images_dir);
    let _ = std::fs::create_dir_all(&attachments_dir);
    let _ = std::fs::create_dir_all(&html_tmp_dir);

    let env = Arc::new(WorkerEnv {
        session_id: uuid::Uuid::new_v4().to_string(),
        db_path,
        images_dir,
        attachments_dir,
        html_tmp_dir,
        is_android: config.is_android,
        default_gmail_client_id: config.default_gmail_client_id,
        default_gmail_client_secret: config.default_gmail_client_secret,
        android_oauth_redirect_uri: config.android_oauth_redirect_uri,
        schedule: config.schedule,
        #[cfg(feature = "test-harness")]
        media_host_overrides: config.media_host_overrides,
        #[cfg(feature = "test-harness")]
        gmail_token_url: config.gmail_token_url,
        #[cfg(feature = "test-harness")]
        fastmail_session_url: config.fastmail_session_url,
        creds,
        token_manager,
        img_sem: Arc::new(Semaphore::new(6)),
        inflight_images: Arc::new(Mutex::new(HashSet::new())),
        inflight_draft_atts: Arc::new(Mutex::new(HashSet::new())),
        inflight_cid_threads: Arc::new(Mutex::new(HashSet::new())),
        image_hydrate_dirty: Arc::new(AtomicBool::new(false)),
        sync_in_flight: Arc::new(AtomicBool::new(false)),
        delta_requested: Arc::new(AtomicBool::new(false)),
        hydrate_scope: HydrateScope::default(),
        sending_drafts: Arc::new(Mutex::new(HashSet::new())),
        discarded_drafts: Arc::new(Mutex::new(HashSet::new())),
        draft_save_locks: Arc::new(Mutex::new(HashMap::new())),
        flag_locks: Arc::new(Mutex::new(HashMap::new())),
        thread_flag_gen: Arc::new(Mutex::new(HashMap::new())),
        thread_folder_gen: Arc::new(Mutex::new(HashMap::new())),
        published_seqs: Arc::new(Mutex::new((initial_rev, HashMap::new()))),
        events,
        event_seq,
        hydration_count,
        jobs,
        wake,
        self_tx,
    });

    let pending_oauth: Arc<Mutex<Option<PendingOAuth>>> = Arc::new(Mutex::new(None));
    let mut oauth_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut queued_sends: HashMap<String, (MailDraftRecord, i64, Option<u64>)> = HashMap::new();

    // Recover any interrupted `QueuedSend` or `Sending` drafts after restart.
    if let Ok(db) = MailDb::open(&env.db_path)
        && let Ok(drafts) = db.list_drafts()
    {
        let mut recovered_sending = false;
        for mut d in drafts {
            if d.lifecycle == DraftLifecycle::QueuedSend {
                let due = d
                    .send_after_ms
                    .map(|v| v as i64)
                    .unwrap_or_else(|| Utc::now().timestamp_millis());
                queued_sends.insert(d.id.clone(), (d, due, None));
            } else if d.lifecycle == DraftLifecycle::Sending {
                d.lifecycle = DraftLifecycle::Failed;
                d.last_error =
                    Some("App restarted while sending — check Sent before retrying".into());
                let _ = db.upsert_draft(&d);
                recovered_sending = true;
            }
        }
        if recovered_sending {
            env.emit_hydration(false);
        }
    }
    drop(startup_job);

    let make_interval = |opt: Option<Duration>| {
        opt.map(|d| {
            let mut iv = tokio::time::interval(d);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv
        })
    };
    let mut sync_tick = make_interval(env.schedule.sync_interval);
    let mut send_tick = make_interval(env.schedule.send_tick);
    let mut img_flush_tick = make_interval(env.schedule.img_flush);

    loop {
        tokio::select! {
            biased;
            maybe_cmd = rx.recv() => {
                let Some(cmd) = maybe_cmd else { break };
                match cmd {
                    EngineCmd::Shutdown(ack) => {
                        if let Some(h) = oauth_task.take() {
                            h.abort();
                        }
                        if let Some(tx) = ack {
                            let _ = tx.send(());
                        }
                        break;
                    }
                    EngineCmd::SyncAll { _job } => {
                        spawn_sync(&env);
                        drop(_job);
                    }
                    EngineCmd::PrepareReplyForward { message_id, mode, _job } => {
                        let env_c = Arc::clone(&env);
                        env.spawn_tracked(async move {
                            prepare_reply_or_forward_task(&env_c, message_id, mode).await;
                        });
                        drop(_job);
                    }
                    EngineCmd::CompleteAndroidGmailOAuth { code, state, _job } => {
                        let pending = pending_oauth
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take();
                        if let Some(p) = pending {
                            if p.pkce.state != state {
                                env.push(MailEvent::EffectOutcome {
                                    effect_id: None,
                                    ok: false,
                                    message: "Gmail OAuth state mismatch".into(),
                                });
                            } else {
                                let env_c = Arc::clone(&env);
                                env.spawn_tracked(async move {
                                    finish_google_oauth(
                                        &env_c,
                                        &p.client_id,
                                        p.client_secret.as_deref(),
                                        &p.redirect_uri,
                                        &code,
                                        &p.pkce.verifier,
                                        p.target_account_id.as_deref(),
                                        p.enable_mail,
                                        p.enable_calendar,
                                        None,
                                    )
                                    .await;
                                });
                            }
                        }
                        drop(_job);
                    }
                    #[cfg(feature = "test-harness")]
                    EngineCmd::StepSendTick { now_ms, _job } => {
                        process_send_tick(&env, now_ms, &mut queued_sends);
                        drop(_job);
                    }
                    #[cfg(feature = "test-harness")]
                    EngineCmd::FlushImages { _job } => {
                        if env.image_hydrate_dirty.swap(false, Ordering::AcqRel) {
                            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
                        }
                        drop(_job);
                    }
                    EngineCmd::ExecuteEffect { effect_id, effect, _job } => {
                        handle_effect(
                            &env,
                            effect_id,
                            effect,
                            &pending_oauth,
                            &mut oauth_task,
                            &mut queued_sends,
                        )
                        .await;
                        drop(_job);
                    }
                    EngineCmd::LocalWriteFence { on_done, _job } => {
                        on_done.run();
                        drop(_job);
                    }
                }
            }
            _ = next_optional_tick(&mut send_tick), if !queued_sends.is_empty() => {
                process_send_tick(&env, Utc::now().timestamp_millis(), &mut queued_sends);
            }
            _ = next_optional_tick(&mut img_flush_tick) => {
                if env.image_hydrate_dirty.swap(false, Ordering::AcqRel) {
                    env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
                }
            }
            _ = next_optional_tick(&mut sync_tick) => {
                spawn_sync(&env);
            }
        }
    }
}

fn spawn_sync(env: &Arc<WorkerEnv>) {
    // Store `delta_requested` BEFORE the CAS with SeqCst ordering so the finisher's
    // Store(sync_in_flight=false) -> Load(delta_requested) check can never miss a concurrent wakeup.
    env.delta_requested.store(true, Ordering::SeqCst);
    if env
        .sync_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let env_c = Arc::clone(env);
    env.spawn_tracked(async move {
        loop {
            env_c.delta_requested.store(false, Ordering::SeqCst);
            sync_all_accounts(&env_c).await;
            if !env_c.delta_requested.load(Ordering::SeqCst) {
                env_c.sync_in_flight.store(false, Ordering::SeqCst);
                if env_c.delta_requested.load(Ordering::SeqCst)
                    && env_c
                        .sync_in_flight
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    continue;
                }
                break;
            }
        }
    });
}

fn process_send_tick(
    env: &Arc<WorkerEnv>,
    now: i64,
    queued_sends: &mut HashMap<String, (MailDraftRecord, i64, Option<u64>)>,
) {
    let mut ready_ids = Vec::new();
    for (draft_id, (draft, due_ms, _)) in queued_sends.iter() {
        if now >= *due_ms {
            ready_ids.push(draft_id.clone());
        } else {
            let rem = ((*due_ms - now + 999) / 1000).clamp(1, 60) as u16;
            env.push(MailEvent::PendingSendTick {
                draft_id: draft_id.clone(),
                to: draft.to.clone(),
                remaining_secs: rem,
            });
        }
    }
    for id in ready_ids {
        let Some((_, _, effect_id)) = queued_sends.remove(&id) else {
            continue;
        };
        env.push(MailEvent::PendingSendCleared {
            draft_id: id.clone(),
        });
        let promoted = MailDb::open(&env.db_path)
            .ok()
            .and_then(|db| db.promote_draft_to_sending(&id).ok().flatten());
        let Some(mut draft) = promoted else {
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            continue;
        };
        {
            let mut active = env
                .sending_drafts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !active.insert(id.clone()) {
                continue;
            }
        }
        env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));

        let env_c = Arc::clone(env);
        env.spawn_tracked(async move {
            let res = transmit_draft(&env_c, &draft).await;
            match res {
                Ok(()) => {
                    env_c
                        .discarded_drafts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(draft.id.clone());
                    if let Ok(db) = MailDb::open(&env_c.db_path) {
                        let _ = db.delete_draft(&draft.id);
                    }
                    env_c
                        .sending_drafts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&draft.id);
                    env_c.push(MailEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: format!("Sent to {}", draft.to),
                    });
                    env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                    env_c.trigger_sync_tracked();
                }
                Err(err) => {
                    draft.lifecycle = DraftLifecycle::Failed;
                    draft.last_error = Some(err.clone());
                    if let Ok(db) = MailDb::open(&env_c.db_path) {
                        let _ = db.upsert_draft(&draft);
                    }
                    env_c
                        .sending_drafts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&draft.id);
                    env_c.push(MailEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: format!("Send failed: {err}"),
                    });
                    env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                }
            }
        });
    }
}

async fn prepare_reply_or_forward_task(
    env: &Arc<WorkerEnv>,
    message_id: String,
    mode: ReplyForwardMode,
) {
    if let Ok(db) = MailDb::open(&env.db_path)
        && let Ok(Some((_, _, msg, _))) = db.get_message_for_reply(&message_id)
    {
        if !db
            .get_unresolved_external_body_parts(&msg.thread_id)
            .unwrap_or_default()
            .is_empty()
        {
            let _ = resolve_external_body_parts_for_thread(env, &msg.thread_id).await;
        }
        if !db
            .get_missing_cid_attachments(&msg.thread_id)
            .unwrap_or_default()
            .is_empty()
        {
            let _ = download_missing_cid_attachments_for_thread(env, &msg.thread_id).await;
        }
    }
    if let Ok(db) = MailDb::open(&env.db_path)
        && let Ok(Some((thread_subject, remote_tid, msg, raw_html))) =
            db.get_message_for_reply(&message_id)
    {
        let aliases = db.list_aliases(None).unwrap_or_default();
        let image_cache = db.ready_images_map().unwrap_or_default();
        let cid_paths: HashMap<String, String> = msg
            .inline_parts
            .iter()
            .map(|p| {
                (
                    crate::html::policy::normalize_cid(&p.content_id),
                    p.local_path.clone(),
                )
            })
            .collect();
        let resolver = ImageResolver {
            cid_paths,
            remote_cache: image_cache,
        };
        let draft = match mode {
            ReplyForwardMode::Reply => prepare_reply_draft(
                &msg,
                raw_html.as_deref(),
                &thread_subject,
                Some(remote_tid),
                false,
                &aliases,
                &resolver,
            ),
            ReplyForwardMode::ReplyAll => prepare_reply_draft(
                &msg,
                raw_html.as_deref(),
                &thread_subject,
                Some(remote_tid),
                true,
                &aliases,
                &resolver,
            ),
            ReplyForwardMode::Forward => prepare_forward_draft(
                &msg,
                raw_html.as_deref(),
                &thread_subject,
                &aliases,
                &resolver,
            ),
        };
        let _ = db.upsert_draft(&draft);
        let needs_fwd_att_fetch =
            mode == ReplyForwardMode::Forward && draft.forwarding_attachments_pending;
        let fwd_draft_id = draft.id.clone();
        env.push(MailEvent::DraftCreated {
            draft: Box::new(draft),
        });
        env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
        if needs_fwd_att_fetch {
            // Share `inflight_draft_atts` deduplication & >25 MiB / error handling with `MailEnsureDraftAttachments`.
            spawn_single_draft_attachment_fetch(env, fwd_draft_id);
        }
    }
}

fn disconnect_account_guarded(
    env: &Arc<WorkerEnv>,
    effect_id: Option<u64>,
    account_id: String,
    force_discard_pending: bool,
    queued_sends: &mut HashMap<String, (MailDraftRecord, i64, Option<u64>)>,
) {
    if !force_discard_pending
        && let Ok(db) = MailDb::open(&env.db_path)
    {
        let (mail_ops, cal_ops) =
            superapp_accounts::count_pending_ops_for_account(db.conn(), &account_id);
        let queued_count = queued_sends
            .values()
            .filter(|(d, _, _)| d.account_id == account_id)
            .count() as u64;
        if mail_ops + queued_count > 0 || cal_ops > 0 {
            env.push(MailEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: format!(
                    "Cannot disconnect {account_id} while {} mail and {cal_ops} calendar writes are pending",
                    mail_ops + queued_count
                ),
            });
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            return;
        }
    }
    let cancelled: Vec<String> = queued_sends
        .iter()
        .filter(|(_, (d, _, _))| d.account_id == account_id)
        .map(|(id, _)| id.clone())
        .collect();
    for did in cancelled {
        queued_sends.remove(&did);
        env.push(MailEvent::PendingSendCleared { draft_id: did });
    }
    let _ = env.creds.delete(&account_id);
    if let Ok(db) = MailDb::open(&env.db_path)
        && let Ok(files) = db.delete_account_and_collect_files(&account_id)
    {
        for f in files {
            let _ = std::fs::remove_file(f);
        }
    }
    env.hydrate_scope.clear_phase(&account_id);
    env.push(MailEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: format!("Disconnected {account_id}"),
    });
    env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
    env.push(MailEvent::CalendarAccountsChanged);
}

async fn handle_effect(
    env: &Arc<WorkerEnv>,
    effect_id: Option<u64>,
    effect: Effect,
    pending_oauth: &Arc<Mutex<Option<PendingOAuth>>>,
    oauth_task: &mut Option<tokio::task::JoinHandle<()>>,
    queued_sends: &mut HashMap<String, (MailDraftRecord, i64, Option<u64>)>,
) {
    match effect {
        Effect::MailAddFastmailAccount {
            token,
            display_name,
        } => {
            let trimmed = token.trim().to_string();
            if trimmed.is_empty() {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Fastmail API token cannot be empty".into(),
                });
                return;
            }
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                let session_url = env_c.fastmail_session_endpoint().to_string();
                match jmap::connect_fastmail(&session_url, &trimmed, &display_name).await {
                    Ok((acc, aliases)) => {
                        if let Err(e) = env_c.creds.set(
                            &acc.id,
                            &StoredSecret::FastmailToken { token: trimmed },
                        ) {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                message: format!("Keychain save failed: {e}"),
                            });
                            return;
                        }
                        if let Ok(db) = MailDb::open(&env_c.db_path) {
                            let _ = db.upsert_account(&acc);
                            let _ = db.replace_aliases(&acc.id, &aliases);
                        }
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: format!("Connected Fastmail ({})", acc.email),
                        });
                        env_c.emit_hydration(true);
                        env_c.trigger_sync_tracked();
                    }
                    Err(err) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: err,
                        });
                    }
                }
            });
        }
        Effect::MailStartGmailOAuth {
            client_id,
            client_secret,
        } => {
            start_google_oauth_effect(
                env,
                effect_id,
                None,
                client_id,
                client_secret,
                true,
                false,
                pending_oauth,
                oauth_task,
            )
            .await;
        }
        Effect::AccountStartGoogleOAuth {
            account_id,
            client_id,
            client_secret,
            enable_mail,
            enable_calendar,
        } => {
            start_google_oauth_effect(
                env,
                effect_id,
                account_id,
                client_id,
                client_secret,
                enable_mail,
                enable_calendar,
                pending_oauth,
                oauth_task,
            )
            .await;
        }
        Effect::AccountSetServices {
            account_id,
            mail_enabled,
            calendar_enabled,
        } => {
            if let Ok(db) = MailDb::open(&env.db_path) {
                let _ = superapp_accounts::set_account_services(
                    db.conn(),
                    &account_id,
                    mail_enabled,
                    calendar_enabled,
                );
            }
            env.push(MailEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: format!(
                    "Updated services for {account_id} (mail={mail_enabled}, calendar={calendar_enabled})"
                ),
            });
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            env.push(MailEvent::CalendarAccountsChanged);
            if mail_enabled {
                env.trigger_sync_tracked();
            }
        }
        Effect::AccountDisconnect {
            account_id,
            force_discard_pending,
        } => {
            disconnect_account_guarded(
                env,
                effect_id,
                account_id,
                force_discard_pending,
                queued_sends,
            );
        }
        Effect::MailDisconnectAccount { account_id } => {
            disconnect_account_guarded(env, effect_id, account_id, false, queued_sends);
        }
        Effect::MailSync { .. } => {
            spawn_sync(env);
        }
        Effect::MailLoadThread { thread_id } => {
            env.hydrate_scope.record_open_thread(&thread_id);
            if env.emit_thread_loaded(&thread_id) {
                spawn_cid_fetches_for_thread(env, thread_id);
            } else {
                env.push(MailEvent::ThreadLoadFailed { thread_id });
            }
        }
        Effect::MailEnsureDraftAttachments { draft_id } => {
            let exists_now = MailDb::open(&env.db_path)
                .and_then(|db| db.get_draft_by_id(&draft_id))
                .ok()
                .flatten()
                .is_some();
            if exists_now {
                spawn_single_draft_attachment_fetch(env, draft_id);
            } else {
                let maybe_lock = env
                    .draft_save_locks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&draft_id)
                    .cloned();
                if let Some(lock) = maybe_lock {
                    let env_c = Arc::clone(env);
                    env.spawn_tracked(async move {
                        let _guard = lock.lock().await;
                        drop(_guard);
                        spawn_single_draft_attachment_fetch(&env_c, draft_id);
                    });
                } else {
                    spawn_single_draft_attachment_fetch(env, draft_id);
                }
            }
        }
        Effect::MailMoveFolder {
            account_id,
            thread_ids,
            folder,
        } => {
            let mut sorted_tids = thread_ids;
            sorted_tids.sort();
            sorted_tids.dedup();
            // Advance per-(account, thread) folder generation AND supersede queued `move_folder`
            // retries atomically under `thread_folder_gen` so rapid Archive <-> Inbox cannot race.
            let target_gens: Vec<(String, u64)> = {
                let mut gen_map = env
                    .thread_folder_gen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let gens: Vec<(String, u64)> = sorted_tids
                    .iter()
                    .map(|tid| {
                        let entry = gen_map
                            .entry((account_id.clone(), tid.clone()))
                            .or_insert(0);
                        *entry += 1;
                        (tid.clone(), *entry)
                    })
                    .collect();
                if let Ok(db) = MailDb::open(&env.db_path) {
                    let _ = db.set_thread_folder(&sorted_tids, folder);
                    let _ = db.supersede_pending_move_ops(&account_id, &sorted_tids);
                }
                gens
            };
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                let lock_arcs: Vec<Arc<tokio::sync::Mutex<()>>> = target_gens
                    .iter()
                    .map(|(tid, _)| env_c.flag_lock_for(&account_id, tid))
                    .collect();
                let mut guards = Vec::with_capacity(lock_arcs.len());
                for lock_arc in &lock_arcs {
                    guards.push(lock_arc.lock().await);
                }

                let live_tids: Vec<String> = {
                    let gen_map = env_c
                        .thread_folder_gen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    target_gens
                        .iter()
                        .filter(|(tid, exp_g)| {
                            let cur_g = gen_map
                                .get(&(account_id.clone(), tid.clone()))
                                .copied()
                                .unwrap_or(0);
                            cur_g == *exp_g
                        })
                        .map(|(tid, _)| tid.clone())
                        .collect()
                };

                let res = if live_tids.is_empty() {
                    Ok(())
                } else {
                    execute_move_remote(&env_c, &account_id, &live_tids, folder).await
                };

                match res {
                    Ok(()) => {
                        // Re-assert local SQLite for still-current threads so any concurrent
                        // pre-mutation delta/backfill sync cannot revert the folder when
                        // `optimistic_folder` clears on EffectOutcome(ok: true).
                        let still_current: Vec<String> = {
                            let gen_map = env_c
                                .thread_folder_gen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            target_gens
                                .iter()
                                .filter(|(tid, exp_g)| {
                                    let cur_g = gen_map
                                        .get(&(account_id.clone(), tid.clone()))
                                        .copied()
                                        .unwrap_or(0);
                                    cur_g == *exp_g
                                })
                                .map(|(tid, _)| tid.clone())
                                .collect()
                        };
                        if !still_current.is_empty()
                            && let Ok(db) = MailDb::open(&env_c.db_path)
                        {
                            let _ = db.set_thread_folder(&still_current, folder);
                        }
                        drop(guards);
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                    Err(err) => {
                        let mut queued_any = false;
                        {
                            let gen_map = env_c
                                .thread_folder_gen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let mut still_tids = Vec::new();
                            let mut gen_map_json: HashMap<String, u64> = HashMap::new();
                            for (tid, exp_g) in &target_gens {
                                let cur_g = gen_map
                                    .get(&(account_id.clone(), tid.clone()))
                                    .copied()
                                    .unwrap_or(0);
                                if cur_g == *exp_g {
                                    still_tids.push(tid.clone());
                                    gen_map_json.insert(tid.clone(), *exp_g);
                                }
                            }
                            if !still_tids.is_empty()
                                && let Ok(db) = MailDb::open(&env_c.db_path)
                            {
                                let payload = serde_json::json!({
                                    "thread_ids": still_tids,
                                    "folder": folder.as_str(),
                                    "session_id": env_c.session_id,
                                    "gens": gen_map_json,
                                })
                                .to_string();
                                let _ = db.enqueue_pending_op(
                                    &account_id,
                                    "move_folder",
                                    &payload,
                                    effect_id,
                                );
                                queued_any = true;
                            }
                        }
                        drop(guards);
                        if queued_any {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                message: format!("Move queued for retry: {err}"),
                            });
                        } else {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                message: String::new(),
                            });
                        }
                    }
                }
            });
        }
        Effect::MailSetFlags {
            account_id,
            thread_ids,
            unread,
            starred,
        } => {
            let mut sorted_tids = thread_ids;
            sorted_tids.sort();
            sorted_tids.dedup();
            // Advance per-(account, thread, axis) monotonic generations AND supersede any queued
            // `set_flags` retries atomically under `thread_flag_gen` so a late-failing superseded
            // in-flight task can NEVER sneak a stale retry into SQLite `pending_ops`!
            let target_gens: Vec<(String, u64, u64)> = {
                let mut gen_map = env
                    .thread_flag_gen
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let gens: Vec<(String, u64, u64)> = sorted_tids
                    .iter()
                    .map(|tid| {
                        let entry = gen_map
                            .entry((account_id.clone(), tid.clone()))
                            .or_insert((0, 0));
                        if unread.is_some() {
                            entry.0 += 1;
                        }
                        if starred.is_some() {
                            entry.1 += 1;
                        }
                        (tid.clone(), entry.0, entry.1)
                    })
                    .collect();
                if let Ok(db) = MailDb::open(&env.db_path) {
                    let _ = db.set_thread_flags(&sorted_tids, unread, starred);
                    let _ = db.supersede_pending_flag_ops(
                        &account_id,
                        &sorted_tids,
                        unread.is_some(),
                        starred.is_some(),
                    );
                }
                gens
            };
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                // Acquire per-thread async locks in sorted deterministic order to prevent out-of-order
                // server writes (e.g., an earlier slow auto-read completing AFTER a newer manual unread).
                let lock_arcs: Vec<Arc<tokio::sync::Mutex<()>>> = target_gens
                    .iter()
                    .map(|(tid, _, _)| env_c.flag_lock_for(&account_id, tid))
                    .collect();
                let mut guards = Vec::with_capacity(lock_arcs.len());
                for lock_arc in &lock_arcs {
                    guards.push(lock_arc.lock().await);
                }

                // Filter out any thread/axis already superseded by a newer MailSetFlags!
                let mut both_tids = Vec::new();
                let mut unread_only_tids = Vec::new();
                let mut starred_only_tids = Vec::new();
                {
                    let gen_map = env_c
                        .thread_flag_gen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for (tid, exp_u, exp_s) in &target_gens {
                        let (cur_u, cur_s) = gen_map
                            .get(&(account_id.clone(), tid.clone()))
                            .copied()
                            .unwrap_or((0, 0));
                        let do_u = unread.is_some() && cur_u == *exp_u;
                        let do_s = starred.is_some() && cur_s == *exp_s;
                        match (do_u, do_s) {
                            (true, true) => both_tids.push(tid.clone()),
                            (true, false) => unread_only_tids.push(tid.clone()),
                            (false, true) => starred_only_tids.push(tid.clone()),
                            (false, false) => {}
                        }
                    }
                }

                let mut res: Result<(), String> = Ok(());
                if !both_tids.is_empty() {
                    res = execute_flags_remote(&env_c, &account_id, &both_tids, unread, starred)
                        .await;
                }
                if res.is_ok() && !unread_only_tids.is_empty() {
                    res = execute_flags_remote(
                        &env_c,
                        &account_id,
                        &unread_only_tids,
                        unread,
                        None,
                    )
                    .await;
                }
                if res.is_ok() && !starred_only_tids.is_empty() {
                    res = execute_flags_remote(
                        &env_c,
                        &account_id,
                        &starred_only_tids,
                        None,
                        starred,
                    )
                    .await;
                }
                match res {
                    Ok(()) => {
                        // Re-assert local SQLite for still-current axes BEFORE releasing locks so a
                        // concurrent pre-mutation sync snapshot cannot overwrite our committed flags
                        // before `optimistic_unread` clears on Ack!
                        let (cur_both, cur_u_only, cur_s_only) = {
                            let gen_map = env_c
                                .thread_flag_gen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let mut b = Vec::new();
                            let mut uo = Vec::new();
                            let mut so = Vec::new();
                            for (tid, exp_u, exp_s) in &target_gens {
                                let (cur_u, cur_s) = gen_map
                                    .get(&(account_id.clone(), tid.clone()))
                                    .copied()
                                    .unwrap_or((0, 0));
                                let keep_u = unread.is_some() && cur_u == *exp_u;
                                let keep_s = starred.is_some() && cur_s == *exp_s;
                                match (keep_u, keep_s) {
                                    (true, true) => b.push(tid.clone()),
                                    (true, false) => uo.push(tid.clone()),
                                    (false, true) => so.push(tid.clone()),
                                    (false, false) => {}
                                }
                            }
                            (b, uo, so)
                        };
                        if (!cur_both.is_empty() || !cur_u_only.is_empty() || !cur_s_only.is_empty())
                            && let Ok(db) = MailDb::open(&env_c.db_path)
                        {
                            if !cur_both.is_empty() {
                                let _ = db.set_thread_flags(&cur_both, unread, starred);
                            }
                            if !cur_u_only.is_empty() {
                                let _ = db.set_thread_flags(&cur_u_only, unread, None);
                            }
                            if !cur_s_only.is_empty() {
                                let _ = db.set_thread_flags(&cur_s_only, None, starred);
                            }
                        }
                        drop(guards);
                        // Emit a fresh hydration BEFORE acknowledging EffectOutcome so any snapshot
                        // preceding this mutation is already superseded before optimistic maps clear!
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                    Err(err) => {
                        drop(guards);
                        // Re-check per-axis generations atomically under `thread_flag_gen` BEFORE
                        // enqueuing into SQLite `pending_ops`: if a newer MailSetFlags superseded
                        // this in-flight task while it was on the network, NEVER enqueue a stale
                        // retry that could resurrect the old write after an app restart!
                        let mut queued_any = false;
                        {
                            let gen_map = env_c
                                .thread_flag_gen
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let mut still_unread_tids = Vec::new();
                            let mut still_starred_tids = Vec::new();
                            let mut gen_map_json: HashMap<String, (u64, u64)> = HashMap::new();
                            for (tid, exp_u, exp_s) in &target_gens {
                                let (cur_u, cur_s) = gen_map
                                    .get(&(account_id.clone(), tid.clone()))
                                    .copied()
                                    .unwrap_or((0, 0));
                                let keep_u = unread.is_some() && cur_u == *exp_u;
                                let keep_s = starred.is_some() && cur_s == *exp_s;
                                if keep_u {
                                    still_unread_tids.push(tid.clone());
                                }
                                if keep_s {
                                    still_starred_tids.push(tid.clone());
                                }
                                if keep_u || keep_s {
                                    gen_map_json.insert(tid.clone(), (*exp_u, *exp_s));
                                }
                            }
                            if let Ok(db) = MailDb::open(&env_c.db_path) {
                                // Normalize failed flag retries per axis so partial supersession
                                // across bulk thread sets is always cleanly isolated!
                                if !still_unread_tids.is_empty() {
                                    let payload = serde_json::json!({
                                        "thread_ids": still_unread_tids,
                                        "unread": unread,
                                        "starred": serde_json::Value::Null,
                                        "session_id": env_c.session_id,
                                        "gens": gen_map_json,
                                    })
                                    .to_string();
                                    let _ = db.enqueue_pending_op(
                                        &account_id,
                                        "set_flags",
                                        &payload,
                                        effect_id,
                                    );
                                    queued_any = true;
                                }
                                if !still_starred_tids.is_empty() {
                                    let payload = serde_json::json!({
                                        "thread_ids": still_starred_tids,
                                        "unread": serde_json::Value::Null,
                                        "starred": starred,
                                        "session_id": env_c.session_id,
                                        "gens": gen_map_json,
                                    })
                                    .to_string();
                                    let _ = db.enqueue_pending_op(
                                        &account_id,
                                        "set_flags",
                                        &payload,
                                        if queued_any { None } else { effect_id },
                                    );
                                    queued_any = true;
                                }
                            }
                        }
                        if queued_any {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                message: format!("Flag update queued for retry: {err}"),
                            });
                        } else {
                            // Completely superseded by a newer mutation while in-flight: no stale retry queued.
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                message: String::new(),
                            });
                        }
                    }
                }
            });
        }
        Effect::MailPermanentDelete {
            account_id,
            thread_ids,
        } => {
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                match execute_delete_remote(&env_c, &account_id, &thread_ids).await {
                    Ok(deleted_mids) => {
                        if let Ok(db) = MailDb::open(&env_c.db_path) {
                            if deleted_mids.is_empty() {
                                let _ = db.delete_threads(&thread_ids);
                            } else {
                                let _ = db.with_transaction(|tx| {
                                    for mid in &deleted_mids {
                                        tx.delete_message_and_recompute_thread(&account_id, mid)?;
                                    }
                                    Ok(())
                                });
                            }
                        }
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                    Err(err) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Permanent delete failed: {err}"),
                        });
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                    }
                }
            });
        }
        Effect::MailSaveDraft { draft } => {
            let is_active_send = queued_sends.contains_key(&draft.id)
                || env
                    .sending_drafts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&draft.id);
            let is_discarded = env
                .discarded_drafts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&draft.id);
            if is_active_send || is_discarded {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: true,
                    message: String::new(),
                });
                return;
            }
            let lock = {
                let mut map = env
                    .draft_save_locks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                Arc::clone(
                    map.entry(draft.id.clone())
                        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
                )
            };
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                let _guard = lock.lock().await;
                if env_c
                    .discarded_drafts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&draft.id)
                    || env_c
                        .sending_drafts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&draft.id)
                {
                    env_c.push(MailEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: String::new(),
                    });
                    return;
                }
                let db = match MailDb::open(&env_c.db_path) {
                    Ok(db) => db,
                    Err(err) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Draft save failed: {err}"),
                        });
                        return;
                    }
                };
                let (draft, sync_gen) = match db.begin_draft_sync(&draft) {
                    Ok(crate::db::BeginDraftSyncOutcome::ReadyToSync(d, g)) => (*d, g),
                    Ok(crate::db::BeginDraftSyncOutcome::SavedLocallyPendingAttachments) => {
                        drop(db);
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                        return;
                    }
                    Ok(crate::db::BeginDraftSyncOutcome::SkippedActiveSend) => {
                        drop(db);
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                        return;
                    }
                    Err(err) => {
                        drop(db);
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Draft save failed: {err}"),
                        });
                        return;
                    }
                };
                drop(db);
                match sync_draft_to_server(&env_c, &draft).await {
                    Ok(remote_id) => {
                        let is_discarded_now = env_c
                            .discarded_drafts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&draft.id);
                        let outcome = if is_discarded_now {
                            crate::db::DraftSyncOutcome::DiscardOrphanRemote
                        } else {
                            MailDb::open(&env_c.db_path)
                                .ok()
                                .and_then(|db| {
                                    db.finish_draft_sync(&draft, sync_gen, &remote_id).ok()
                                })
                                .unwrap_or(crate::db::DraftSyncOutcome::IgnoreActiveSend)
                        };
                        match outcome {
                            crate::db::DraftSyncOutcome::IgnoreActiveSend => {
                                env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                                env_c.push(MailEvent::EffectOutcome {
                                    effect_id,
                                    ok: true,
                                    message: String::new(),
                                });
                                return;
                            }
                            crate::db::DraftSyncOutcome::DiscardOrphanRemote => {
                                let _ =
                                    discard_remote_draft(&env_c, &draft.account_id, &remote_id)
                                        .await;
                                env_c.push(MailEvent::EffectOutcome {
                                    effect_id,
                                    ok: true,
                                    message: String::new(),
                                });
                                return;
                            }
                            crate::db::DraftSyncOutcome::Committed => {}
                        }
                        env_c.push(MailEvent::DraftSynced {
                            draft_id: draft.id,
                            remote_draft_id: remote_id,
                        });
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                    Err(err) => {
                        if !env_c
                            .discarded_drafts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&draft.id)
                            && let Ok(db) = MailDb::open(&env_c.db_path)
                        {
                            let _ = db.fail_draft_sync(&draft.id, sync_gen, &err);
                        }
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Draft saved locally (server sync failed: {err})"),
                        });
                    }
                }
            });
        }
        Effect::MailDiscardDraft {
            account_id,
            draft_id,
            remote_draft_id,
        } => {
            env.discarded_drafts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(draft_id.clone());
            queued_sends.remove(&draft_id);
            env.push(MailEvent::PendingSendCleared {
                draft_id: draft_id.clone(),
            });
            let effective_remote_id = remote_draft_id.or_else(|| {
                MailDb::open(&env.db_path)
                    .ok()
                    .and_then(|db| db.get_draft_by_id(&draft_id).ok().flatten())
                    .and_then(|d| d.remote_draft_id)
            });
            if let Ok(db) = MailDb::open(&env.db_path) {
                let _ = db.delete_draft(&draft_id);
                if let Some(ref rid) = effective_remote_id {
                    let _ = db.delete_draft_message_if_present(&account_id, rid);
                }
            }
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            if let Some(rid) = effective_remote_id {
                let env_c = Arc::clone(env);
                env.spawn_tracked(async move {
                    match discard_remote_draft(&env_c, &account_id, &rid).await {
                        Ok(()) => {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                message: "Draft discarded".into(),
                            });
                        }
                        Err(e) => {
                            env_c.push(MailEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                message: format!("Draft removed locally (server delete failed: {e})"),
                            });
                        }
                    }
                });
            } else {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: true,
                    message: "Draft discarded".into(),
                });
            }
        }
        Effect::MailQueueSend { draft, delay_secs } => {
            let already_active = queued_sends.contains_key(&draft.id)
                || env
                    .sending_drafts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&draft.id);
            if already_active {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Message is already queued or sending".into(),
                });
                return;
            }
            let now = Utc::now().timestamp_millis();
            let due = now + (delay_secs as i64) * 1000;
            let queued = MailDb::open(&env.db_path)
                .ok()
                .and_then(|db| db.queue_draft_send(&draft, due).ok().flatten());
            let Some(queued) = queued else {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Message is already sending".into(),
                });
                return;
            };
            let id = queued.id.clone();
            let to = queued.to.clone();
            queued_sends.insert(id.clone(), (queued, due, effect_id));
            env.push(MailEvent::PendingSendTick {
                draft_id: id,
                to,
                remaining_secs: delay_secs.max(1),
            });
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
        }
        Effect::MailCancelSend { draft_id } => {
            if queued_sends.remove(&draft_id).is_some() {
                if let Ok(db) = MailDb::open(&env.db_path) {
                    let _ = db.cancel_queued_draft(&draft_id);
                }
                env.push(MailEvent::PendingSendCleared { draft_id });
                env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
            } else {
                env.push(MailEvent::PendingSendCleared { draft_id });
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Too late to undo — message is already sending or sent".into(),
                });
            }
        }
        Effect::MailUnsubscribe {
            header_value,
            post_header,
            ..
        } => {
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                match execute_unsubscribe(&header_value, post_header.as_deref()).await {
                    UnsubscribeResult::PostedOneClick(url) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: format!("Unsubscribed via 1-click ({url})"),
                        });
                    }
                    UnsubscribeResult::OpenDraft(payload) => {
                        env_c.push(MailEvent::OpenMailto(payload));
                    }
                    UnsubscribeResult::OpenBrowser(url) => {
                        env_c.push(MailEvent::OpenUrl(url));
                    }
                    UnsubscribeResult::Error(err) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: err,
                        });
                    }
                }
            });
        }
        Effect::MailOpenOriginalHtml { message_id } => {
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                if let Ok(db) = MailDb::open(&env_c.db_path)
                    && let Ok(Some((_, _, msg, _))) = db.get_message_for_reply(&message_id)
                {
                    if !db
                        .get_unresolved_external_body_parts(&msg.thread_id)
                        .unwrap_or_default()
                        .is_empty()
                    {
                        let _ = resolve_external_body_parts_for_thread(&env_c, &msg.thread_id).await;
                    }
                    if !db
                        .get_missing_cid_attachments(&msg.thread_id)
                        .unwrap_or_default()
                        .is_empty()
                    {
                        let _ =
                            download_missing_cid_attachments_for_thread(&env_c, &msg.thread_id)
                                .await;
                    }
                }
                if let Ok(db) = MailDb::open(&env_c.db_path)
                    && let Ok(Some((subject, raw_html))) = db.get_message_raw_html(&message_id)
                {
                    let mut cid_uris = HashMap::new();
                    if let Ok(parts) = db.get_message_inline_parts(&message_id) {
                        for p in parts {
                            if let Ok(bytes) = std::fs::read(&p.local_path) {
                                cid_uris.insert(
                                    p.content_id,
                                    format!("data:{};base64,{}", p.mime_type, STANDARD.encode(bytes)),
                                );
                            }
                        }
                    }
                    let html = sanitize_for_browser(&subject, &raw_html, &cid_uris);
                    let fname = format!("mail-{}.html", crate::html::url_hash(&message_id));
                    let target = env_c.html_tmp_dir.join(fname);
                    if std::fs::write(&target, html).is_ok() {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(
                                &target,
                                std::fs::Permissions::from_mode(0o600),
                            );
                        }
                        env_c.push(MailEvent::OpenBrowserPath(target));
                    }
                }
            });
        }
        Effect::MailDownloadAttachment {
            account_id,
            message_id,
            attachment_id,
            filename,
        } => {
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                match download_attachment_to_disk(
                    &env_c,
                    &account_id,
                    &message_id,
                    &attachment_id,
                    &filename,
                )
                .await
                {
                    Ok((path, mime_type)) => {
                        env_c.push(MailEvent::AttachmentReady {
                            message_id,
                            attachment_id,
                            mime_type,
                            local_path: path,
                        });
                        env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                    Err(err) => {
                        env_c.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Attachment download failed: {err}"),
                        });
                    }
                }
            });
        }
        Effect::MailPrepareDraft { message_id, mode } => {
            let rf_mode = match mode.as_str() {
                "reply_all" => ReplyForwardMode::ReplyAll,
                "forward" => ReplyForwardMode::Forward,
                _ => ReplyForwardMode::Reply,
            };
            let env_c = Arc::clone(env);
            env.spawn_tracked(async move {
                prepare_reply_or_forward_task(&env_c, message_id, rf_mode).await;
            });
        }
        Effect::MailFetchImages { message_id, urls } => {
            // Track the viewed thread so image hydration refreshes it with freshly cached paths,
            // and fetch any unresolved external Gmail bodies or inline `cid:` parts even when `urls` is empty!
            env.hydrate_scope.record_open_thread(&message_id);
            spawn_cid_fetches_for_thread(env, message_id);
            if !urls.is_empty() {
                spawn_image_fetches(env, urls);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_google_oauth_effect(
    env: &Arc<WorkerEnv>,
    effect_id: Option<u64>,
    target_account_id: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    enable_mail: bool,
    enable_calendar: bool,
    pending_oauth: &Arc<Mutex<Option<PendingOAuth>>>,
    oauth_task: &mut Option<tokio::task::JoinHandle<()>>,
) {
    let existing_creds = target_account_id
        .as_deref()
        .and_then(|aid| env.creds.get(aid).ok().flatten());
    let (existing_cid, existing_csec) = match existing_creds {
        Some(StoredSecret::GmailOAuth {
            client_id,
            client_secret,
            ..
        }) => (Some(client_id), client_secret),
        _ => (None, None),
    };
    let existing_row = target_account_id.as_deref().and_then(|aid| {
        MailDb::open(&env.db_path)
            .ok()
            .and_then(|db| superapp_accounts::get_account(db.conn(), aid).ok().flatten())
    });
    let cid = client_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(existing_cid.filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            env.default_gmail_client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();
    if cid.is_empty() {
        env.push(MailEvent::EffectOutcome {
            effect_id,
            ok: false,
            message: "Enter your Google OAuth Client ID (Desktop/Android PKCE) first".into(),
        });
        return;
    }
    let csecret = client_secret
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(existing_csec.filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            env.default_gmail_client_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    if let Some(prev) = oauth_task.take() {
        prev.abort();
    }
    let req_mail = enable_mail || existing_row.as_ref().is_some_and(|r| r.mail_enabled);
    let req_cal = enable_calendar || existing_row.as_ref().is_some_and(|r| r.calendar_enabled);
    let scopes = superapp_accounts::union_scopes(req_mail, req_cal);
    let login_hint = existing_row.as_ref().map(|r| r.email.as_str());
    let pkce_acc = superapp_accounts::PkceChallenge::generate();
    let pkce = PkceChallenge {
        verifier: pkce_acc.verifier.clone(),
        challenge: pkce_acc.challenge.clone(),
        state: pkce_acc.state.clone(),
    };
    let use_custom_android_uri = env.is_android
        && !env.android_oauth_redirect_uri.is_empty()
        && !env.android_oauth_redirect_uri.starts_with("superapp://");
    if use_custom_android_uri {
        let redirect = env.android_oauth_redirect_uri.clone();
        match superapp_accounts::build_oauth_url_with_scopes(
            &cid,
            &redirect,
            &pkce_acc,
            &scopes,
            login_hint,
        ) {
            Ok(auth_url) => {
                let state = pkce.state.clone();
                *pending_oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingOAuth {
                    client_id: cid,
                    client_secret: csecret,
                    redirect_uri: redirect,
                    pkce,
                    target_account_id,
                    enable_mail: req_mail,
                    enable_calendar: req_cal,
                });
                env.push(MailEvent::GmailOAuthLaunch { auth_url, state });
            }
            Err(e) => {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: e,
                });
            }
        }
    } else {
        match superapp_accounts::bind_loopback_listener().await {
            Ok((listener, redirect_uri)) => {
                match superapp_accounts::build_oauth_url_with_scopes(
                    &cid,
                    &redirect_uri,
                    &pkce_acc,
                    &scopes,
                    login_hint,
                ) {
                    Ok(auth_url) => {
                        if env.is_android {
                            env.push(MailEvent::GmailOAuthLaunch {
                                auth_url,
                                state: pkce.state.clone(),
                            });
                        } else {
                            env.push(MailEvent::OpenUrl(auth_url));
                        }
                        let env_c = Arc::clone(env);
                        let return_link = env
                            .is_android
                            .then_some("dev.superapp.v2:/oauth2complete");
                        *oauth_task = Some(tokio::spawn(async move {
                            match superapp_accounts::await_loopback_code_with_return(
                                listener,
                                &pkce.state,
                                return_link,
                            )
                            .await
                            {
                                Ok(code) => {
                                    finish_google_oauth(
                                        &env_c,
                                        &cid,
                                        csecret.as_deref(),
                                        &redirect_uri,
                                        &code,
                                        &pkce.verifier,
                                        target_account_id.as_deref(),
                                        req_mail,
                                        req_cal,
                                        effect_id,
                                    )
                                    .await;
                                }
                                Err(e) => {
                                    env_c.push(MailEvent::EffectOutcome {
                                        effect_id,
                                        ok: false,
                                        message: e,
                                    });
                                    env_c.push(MailEvent::GmailOAuthFinished);
                                }
                            }
                        }));
                    }
                    Err(e) => {
                        env.push(MailEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: e,
                        });
                    }
                }
            }
            Err(e) => {
                env.push(MailEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: e,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn finish_google_oauth(
    env: &Arc<WorkerEnv>,
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
    target_account_id: Option<&str>,
    want_mail: bool,
    want_calendar: bool,
    effect_id: Option<u64>,
) {
    let exchange = match superapp_accounts::exchange_oauth_code_at(
        client_id,
        client_secret,
        redirect_uri,
        code,
        verifier,
        env.gmail_token_endpoint(),
    )
    .await
    {
        Ok(ex) => ex,
        Err(err) => {
            env.push(MailEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: err,
            });
            env.push(MailEvent::GmailOAuthFinished);
            return;
        }
    };
    let access = match &exchange.secret {
        StoredSecret::GmailOAuth { access_token, .. } => access_token.clone(),
        _ => String::new(),
    };

    let userinfo =
        superapp_accounts::fetch_google_userinfo_at(&access, superapp_accounts::GOOGLE_USERINFO_URL)
            .await
            .ok();
    let gmail_profile = if want_mail {
        gmail::fetch_profile_and_aliases(&access).await.ok()
    } else {
        None
    };

    let identity = match (userinfo, &gmail_profile) {
        (Some(ui), _) => ui,
        (None, Some((acc, _))) => superapp_accounts::GoogleIdentity {
            sub: String::new(),
            email: acc.email.clone(),
            name: acc.display_name.clone(),
        },
        (None, None) => {
            env.push(MailEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: "Could not verify Google account identity after OAuth".into(),
            });
            env.push(MailEvent::GmailOAuthFinished);
            return;
        }
    };

    let existing_row = MailDb::open(&env.db_path).ok().and_then(|db| {
        if let Some(tid) = target_account_id {
            superapp_accounts::get_account(db.conn(), tid).ok().flatten()
        } else {
            superapp_accounts::find_account_by_google_sub(db.conn(), &identity.sub)
                .ok()
                .flatten()
                .or_else(|| {
                    superapp_accounts::find_account_by_email(
                        db.conn(),
                        MailProviderKind::Gmail,
                        &identity.email,
                    )
                    .ok()
                    .flatten()
                })
        }
    });

    let reconsent_target = existing_row.as_ref().map(|r| superapp_accounts::ReconsentTarget {
        account_id: r.id.clone(),
        existing_google_sub: r.google_sub.clone(),
        existing_email: r.email.clone(),
        existing_granted_scopes: r.granted_scopes.clone(),
        existing_mail_enabled: r.mail_enabled,
        existing_calendar_enabled: r.calendar_enabled,
        existing_secret: env.creds.get(&r.id).ok().flatten(),
    });

    let validated = match superapp_accounts::validate_and_merge_reconsent(
        reconsent_target.as_ref(),
        &identity,
        &exchange,
        want_mail,
        want_calendar,
    ) {
        Ok(v) => v,
        Err(err) => {
            env.push(MailEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: err,
            });
            env.push(MailEvent::GmailOAuthFinished);
            return;
        }
    };

    let account_id = existing_row
        .as_ref()
        .map(|r| r.id.clone())
        .or_else(|| gmail_profile.as_ref().map(|(a, _)| a.id.clone()))
        .unwrap_or_else(|| format!("gm:{}", identity.email.to_ascii_lowercase()));

    if let Err(e) = env
        .token_manager
        .store_secret_locked(&account_id, &validated.merged_secret)
        .await
    {
        env.push(MailEvent::EffectOutcome {
            effect_id,
            ok: false,
            message: format!("Keychain save failed: {e}"),
        });
        env.push(MailEvent::GmailOAuthFinished);
        return;
    }

    if let Ok(db) = MailDb::open(&env.db_path) {
        let display_name = if !identity.name.is_empty() {
            identity.name.clone()
        } else {
            identity.email.clone()
        };
        let _ = superapp_accounts::upsert_google_account(
            db.conn(),
            &account_id,
            &identity.email,
            &display_name,
            &identity.sub,
            &validated.granted_scopes,
            validated.mail_enabled,
            validated.calendar_enabled,
        );
        if let Some((_, aliases)) = gmail_profile {
            let _ = db.replace_aliases(&account_id, &aliases);
        }
    }

    let msg = match validated.partial_warning {
        Some(w) => format!("Connected {} ({w})", identity.email),
        None => format!("Connected Google ({})", identity.email),
    };
    env.push(MailEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: msg,
    });
    env.push(MailEvent::GmailOAuthFinished);
    env.emit_hydration(true);
    env.push(MailEvent::CalendarAccountsChanged);
    if validated.mail_enabled {
        env.trigger_sync_tracked();
    }
}

enum DeltaStep {
    Synced,
    NeedFullResync,
    Error(String),
}

async fn run_account_delta(env: &Arc<WorkerEnv>, acc: &StoredAccountRow) -> DeltaStep {
    let now = Utc::now().timestamp_millis();
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = match get_fastmail_token(&acc.id, &env.creds) {
                Ok(t) => t,
                Err(e) => return DeltaStep::Error(e),
            };
            match jmap::sync_fastmail_delta(&env.db_path, acc, &token, &env.images_dir).await {
                Ok(jmap::JmapDeltaOutcome::Synced { new_state, .. }) => {
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.update_account_sync(&acc.id, &new_state, now, None);
                    }
                    DeltaStep::Synced
                }
                Ok(jmap::JmapDeltaOutcome::NeedFullResync) => DeltaStep::NeedFullResync,
                Err(err) => DeltaStep::Error(err),
            }
        }
        MailProviderKind::Gmail => {
            let access = match env.get_gmail_token(&acc.id).await {
                Ok(a) => a,
                Err(e) => return DeltaStep::Error(e),
            };
            match gmail::sync_gmail_delta(
                &env.db_path,
                acc,
                &access,
                &env.images_dir,
                env.schedule.gmail_429_base_ms,
            )
            .await
            {
                Ok(gmail::GmailDeltaOutcome::Synced { new_history_id }) => {
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.update_account_sync(&acc.id, &new_history_id, now, None);
                    }
                    DeltaStep::Synced
                }
                Ok(gmail::GmailDeltaOutcome::NeedFullResync) => DeltaStep::NeedFullResync,
                Err(err) => DeltaStep::Error(err),
            }
        }
    }
}

async fn sync_all_accounts(env: &Arc<WorkerEnv>) {
    let accounts = match MailDb::open(&env.db_path).and_then(|db| db.list_accounts()) {
        Ok(a) if !a.is_empty() => a,
        _ => return,
    };

    // First drain due offline `pending_ops`.
    drain_pending_ops(env).await;

    let enabled_mail_ids: Option<HashSet<String>> = MailDb::open(&env.db_path)
        .ok()
        .and_then(|db| superapp_accounts::list_accounts(db.conn()).ok())
        .map(|rows| {
            rows.into_iter()
                .filter(|r| r.mail_enabled)
                .map(|r| r.id)
                .collect()
        });

    for acc in accounts {
        if let Some(ref enabled) = enabled_mail_ids
            && !enabled.contains(&acc.id)
        {
            continue;
        }
        // Phase 1: Incremental delta sync first so new mail, moves, and flag updates appear immediately.
        if !acc.sync_cursor.is_empty() {
            env.hydrate_scope.set_phase(&acc.id, MailSyncPhase::Syncing);
            env.emit_hydration(true);
            match run_account_delta(env, &acc).await {
                DeltaStep::Synced => {}
                DeltaStep::NeedFullResync => {
                    // Persistent non-destructive reset: increments `resync_gen`, sets `resync_active = 1`,
                    // and keeps cached threads & user/edited drafts intact until full resync finishes.
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.begin_full_resync(&acc.id);
                    }
                    env.emit_hydration(true);
                }
                DeltaStep::Error(err) => {
                    if acc.provider == MailProviderKind::Gmail
                        && gmail::is_rate_limit_error_message(&err)
                    {
                        // Transient Gmail quota pause: skip this cycle cleanly without flashing a
                        // permanent sync error banner; next 30s sync tick resumes automatically.
                        env.hydrate_scope.clear_phase(&acc.id);
                        env.emit_hydration(true);
                        continue;
                    }
                    // Preserve any per-page sync_cursor checkpoints written before the error!
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.update_account_error(
                            &acc.id,
                            Utc::now().timestamp_millis(),
                            Some(&err),
                        );
                    }
                    env.hydrate_scope.set_phase(&acc.id, MailSyncPhase::Error);
                    env.emit_hydration(true);
                    env.hydrate_scope.clear_phase(&acc.id);
                    continue;
                }
            }
        }

        // Phase 2: Unlimited paginated full-mailbox backfill (ZERO email/thread/folder caps,
        // ZERO attachment downloads, ZERO background remote-image tracking fetches!).
        // Full-resync state (`resync_active`, `resync_gen`) is persisted in SQLite so interruptions
        // or restarts NEVER downgrade an active full resync into `skip_cached=true` without pruning!
        let mut batches_done: u32 = 0;
        let mut last_hydrate_at: Option<Instant> = None;
        let mut cached_gmail_drafts: Option<HashMap<String, String>> = None;

        loop {
            let cur_acc = match MailDb::open(&env.db_path).and_then(|db| db.get_account(&acc.id)) {
                Ok(Some(a)) => a,
                _ => break, // Account was disconnected mid-backfill.
            };
            if cur_acc.backfill_done {
                break;
            }

            // Periodically (or when user presses `R`) run an incremental delta during long backfills.
            // Any threads/messages persisted by delta automatically receive `synced_gen = resync_gen`,
            // so mid-resync arrivals are NEVER pruned when full resync finishes!
            if batches_done > 0
                && !cur_acc.sync_cursor.is_empty()
                && (batches_done.is_multiple_of(15)
                    || env.delta_requested.swap(false, Ordering::AcqRel))
                && let DeltaStep::NeedFullResync = run_account_delta(env, &cur_acc).await
            {
                if let Ok(db) = MailDb::open(&env.db_path) {
                    let _ = db.begin_full_resync(&cur_acc.id);
                }
                batches_done = 0;
                continue;
            }

            let cur_acc = match MailDb::open(&env.db_path).and_then(|db| db.get_account(&acc.id)) {
                Ok(Some(a)) => a,
                _ => break,
            };
            if cur_acc.backfill_done {
                break;
            }

            env.hydrate_scope
                .set_phase(&cur_acc.id, MailSyncPhase::Backfilling);
            if batches_done == 0 {
                env.emit_hydration(true);
                last_hydrate_at = Some(Instant::now());
            }

            let full_resync = cur_acc.resync_active;
            let skip_cached = !full_resync;
            let batch_res = match cur_acc.provider {
                MailProviderKind::Fastmail => match get_fastmail_token(&cur_acc.id, &env.creds) {
                    Ok(token) => jmap::sync_fastmail_backfill_batch(
                        &env.db_path,
                        &cur_acc,
                        &token,
                        &env.images_dir,
                        skip_cached,
                    )
                    .await
                    .map(|o| {
                        (
                            o.initial_sync_cursor,
                            o.next_backfill_cursor,
                            o.done,
                            false,
                            o.remote_total,
                        )
                    }),
                    Err(e) => Err(e),
                },
                MailProviderKind::Gmail => match env.get_gmail_token(&cur_acc.id).await {
                    Ok(access) => gmail::sync_gmail_backfill_batch(
                        &env.db_path,
                        &cur_acc,
                        &access,
                        &env.images_dir,
                        skip_cached,
                        &mut cached_gmail_drafts,
                        env.schedule.gmail_429_base_ms,
                    )
                    .await
                    .map(|o| {
                        (
                            o.initial_history_id,
                            o.next_page_token,
                            o.done,
                            o.stale_page_token,
                            o.remote_total,
                        )
                    }),
                    Err(e) => Err(e),
                },
            };

            let now = Utc::now().timestamp_millis();
            match batch_res {
                Ok((initial_sc, next_cursor, done, stale_page_token, remote_total)) => {
                    if stale_page_token {
                        // Gmail `pageToken` expired (HTTP 400): restart cleanly from page 0.
                        if let Ok(db) = MailDb::open(&env.db_path) {
                            if full_resync {
                                let _ = db.begin_full_resync(&cur_acc.id);
                            } else {
                                let _ = db.update_account_backfill(
                                    &cur_acc.id,
                                    "",
                                    false,
                                    remote_total,
                                    initial_sc.as_deref(),
                                    now,
                                    None,
                                );
                            }
                        }
                        continue;
                    }
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        if done && full_resync {
                            let _ = db.with_transaction(|tx| {
                                tx.finish_full_resync_prune(&cur_acc.id, cur_acc.resync_gen)?;
                                tx.update_account_backfill(
                                    &cur_acc.id,
                                    &next_cursor,
                                    true,
                                    remote_total,
                                    initial_sc.as_deref(),
                                    now,
                                    None,
                                )
                            });
                        } else {
                            let _ = db.update_account_backfill(
                                &cur_acc.id,
                                &next_cursor,
                                done,
                                remote_total,
                                initial_sc.as_deref(),
                                now,
                                None,
                            );
                        }
                    }
                    batches_done += 1;

                    let should_emit = batches_done == 1
                        || done
                        || env.schedule.hydrate_throttle.is_zero()
                        || last_hydrate_at
                            .is_none_or(|t| t.elapsed() >= env.schedule.hydrate_throttle);
                    if should_emit && !done {
                        env.emit_hydration(true);
                        last_hydrate_at = Some(Instant::now());
                    }

                    if done {
                        if let Ok(Some(done_acc)) =
                            MailDb::open(&env.db_path).and_then(|db| db.get_account(&cur_acc.id))
                            && !done_acc.sync_cursor.is_empty()
                        {
                            let _ = run_account_delta(env, &done_acc).await;
                        }
                        break;
                    }
                    if !env.schedule.backfill_batch_delay.is_zero() {
                        tokio::time::sleep(env.schedule.backfill_batch_delay).await;
                    }
                }
                Err(err) => {
                    if cur_acc.provider == MailProviderKind::Gmail
                        && gmail::is_rate_limit_error_message(&err)
                    {
                        // Transient Gmail quota pause during large-mailbox backfill: preserve
                        // saved `backfill_cursor`, avoid flashing a scary red sync error, and
                        // resume smoothly on the next periodic sync tick.
                        if let Ok(db) = MailDb::open(&env.db_path) {
                            let _ = db.update_account_error(&cur_acc.id, now, None);
                        }
                        env.hydrate_scope.clear_phase(&cur_acc.id);
                        env.emit_hydration(true);
                        break;
                    }
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.update_account_error(&cur_acc.id, now, Some(&err));
                    }
                    env.hydrate_scope
                        .set_phase(&cur_acc.id, MailSyncPhase::Error);
                    env.emit_hydration(true);
                    break;
                }
            }
        }

        env.hydrate_scope.clear_phase(&acc.id);
    }

    env.emit_hydration(false);
}

fn spawn_cid_fetches_for_thread(env: &Arc<WorkerEnv>, thread_id: String) {
    let has_work = MailDb::open(&env.db_path)
        .map(|db| {
            let has_ext = db
                .get_unresolved_external_body_parts(&thread_id)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let has_cid = db
                .get_missing_cid_attachments(&thread_id)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            has_ext || has_cid
        })
        .unwrap_or(false);
    if !has_work {
        return;
    }
    {
        let mut set = env
            .inflight_cid_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(thread_id.clone()) {
            return;
        }
    }
    let env_c = Arc::clone(env);
    env.spawn_tracked(async move {
        let ext_changed = resolve_external_body_parts_for_thread(&env_c, &thread_id).await;
        let cid_changed = download_missing_cid_attachments_for_thread(&env_c, &thread_id).await;
        if ext_changed || cid_changed {
            let _ = env_c.emit_thread_loaded(&thread_id);
        }
        env_c
            .inflight_cid_threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&thread_id);
    });
}

/// Lazily fetches large externalized Gmail `text/html` / `text/plain` display bodies ONLY when the
/// user opens, replies to, or prints a thread (zero sync downloads, zero user attachment downloads!).
async fn resolve_external_body_parts_for_thread(env: &Arc<WorkerEnv>, thread_id: &str) -> bool {
    let unresolved = match MailDb::open(&env.db_path)
        .and_then(|db| db.get_unresolved_external_body_parts(thread_id))
    {
        Ok(list) if !list.is_empty() => list,
        _ => return false,
    };
    let mut changed = false;
    for part in unresolved {
        // Bound external display body downloads to 16 MiB to prevent memory exhaustion.
        if part.size_bytes > 16 * 1024 * 1024 || part.attachment_id.is_empty() {
            continue;
        }
        let Ok(acc) = load_account(&env.db_path, &part.account_id) else {
            continue;
        };
        if acc.provider != MailProviderKind::Gmail {
            continue;
        }
        let Ok(access) = env.get_gmail_token(&part.account_id).await else {
            continue;
        };
        let stable_part = (!part.part_id.is_empty()).then_some(part.part_id.as_str());
        let Ok((bytes, _)) = gmail::download_attachment_with_refresh(
            &acc,
            &access,
            &part.remote_message_id,
            &part.attachment_id,
            stable_part,
            None,
        )
        .await
        else {
            continue;
        };
        let ct = (!part.content_type.is_empty()).then_some(part.content_type.as_str());
        let decoded = gmail::decode_body_with_charset(&bytes, ct);
        if let Ok(db) = MailDb::open(&env.db_path)
            && db
                .apply_resolved_external_body_part(
                    &part.id,
                    &part.message_id,
                    &part.mime_type,
                    &decoded,
                    Some(&env.images_dir),
                )
                .is_ok()
        {
            changed = true;
        }
    }
    changed
}

/// On-demand downloader for inline `cid:` images of a single viewed/replied thread.
/// Never runs during mailbox sync; only called when the user opens, replies to, or prints a thread.
/// Failure & tracker entries are scoped per `(message_id, cid)` so one message never poisons another.
async fn download_missing_cid_attachments_for_thread(
    env: &Arc<WorkerEnv>,
    thread_id: &str,
) -> bool {
    let missing = match MailDb::open(&env.db_path)
        .and_then(|db| db.get_missing_cid_attachments(thread_id))
    {
        Ok(m) if !m.is_empty() => m,
        _ => return false,
    };
    let _ = std::fs::create_dir_all(&env.attachments_dir);
    let mut updated_any = false;
    let mut state_changed = false;

    for item in missing {
        let norm_cid = crate::html::normalize_cid(&item.content_id);
        let scoped_cid_key = format!("cid:{}:{norm_cid}", item.message_id);
        if item.size_bytes > 4 * 1024 * 1024 || item.part_id.is_empty() {
            if let Ok(db) = MailDb::open(&env.db_path) {
                let _ = db.upsert_image_cache(
                    &scoped_cid_key,
                    &scoped_cid_key,
                    None,
                    0,
                    0,
                    0,
                    "failed",
                );
            }
            state_changed = true;
            continue;
        }
        let Ok(acc) = load_account(&env.db_path, &item.account_id) else {
            continue;
        };
        let dl_res: Result<(Vec<u8>, Option<String>), String> = match acc.provider {
            MailProviderKind::Fastmail => match get_fastmail_token(&item.account_id, &env.creds) {
                Ok(token) => jmap::download_jmap_blob(
                    &acc,
                    &token,
                    &item.part_id,
                    &item.filename,
                    &item.mime_type,
                )
                .await
                .map(|b| (b, None)),
                Err(e) => Err(e),
            },
            MailProviderKind::Gmail => match env.get_gmail_token(&item.account_id).await {
                Ok(access) => {
                    let stable_part = item
                        .attachment_id
                        .split(":att:")
                        .nth(1)
                        .filter(|s| !s.starts_with("idx"));
                    gmail::download_attachment_with_refresh(
                        &acc,
                        &access,
                        &item.remote_message_id,
                        &item.part_id,
                        stable_part,
                        Some(&item.filename),
                    )
                    .await
                    .map(|(b, fresh_id)| (b, Some(fresh_id)))
                }
                Err(e) => Err(e),
            },
        };
        let Ok((bytes, fresh_part_id)) = dl_res else {
            if let Ok(db) = MailDb::open(&env.db_path) {
                let _ = db.upsert_image_cache(
                    &scoped_cid_key,
                    &scoped_cid_key,
                    None,
                    0,
                    0,
                    0,
                    "failed",
                );
            }
            state_changed = true;
            continue;
        };
        let hash_prefix = format!("cid-{}", &crate::html::url_hash(&item.attachment_id)[..16]);
        if item.mime_type.to_ascii_lowercase().starts_with("image/") {
            let dir_c = env.attachments_dir.clone();
            let hp = hash_prefix.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                crate::images::process_and_save_raster(&hp, &bytes, &dir_c)
            })
            .await
            .ok();
            match outcome {
                Some(ImageFetchOutcome::Ready { local_path, .. }) => {
                    if let Ok(db) = MailDb::open(&env.db_path)
                        && db
                            .set_attachment_local_path(
                                &item.attachment_id,
                                &local_path.to_string_lossy(),
                                fresh_part_id.as_deref(),
                            )
                            .is_ok()
                    {
                        let _ = db.delete_image_cache_key(&scoped_cid_key);
                        updated_any = true;
                        state_changed = true;
                    }
                }
                Some(ImageFetchOutcome::BlockedTracker { .. }) => {
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.upsert_image_cache(
                            &scoped_cid_key,
                            &scoped_cid_key,
                            None,
                            0,
                            0,
                            0,
                            "blocked_tracker",
                        );
                    }
                    state_changed = true;
                }
                _ => {
                    if let Ok(db) = MailDb::open(&env.db_path) {
                        let _ = db.upsert_image_cache(
                            &scoped_cid_key,
                            &scoped_cid_key,
                            None,
                            0,
                            0,
                            0,
                            "failed",
                        );
                    }
                    state_changed = true;
                }
            }
        } else {
            let p = env.attachments_dir.join(format!("{hash_prefix}.bin"));
            if std::fs::write(&p, &bytes).is_ok()
                && let Ok(db) = MailDb::open(&env.db_path)
                && db
                    .set_attachment_local_path(
                        &item.attachment_id,
                        &p.to_string_lossy(),
                        fresh_part_id.as_deref(),
                    )
                    .is_ok()
            {
                let _ = db.delete_image_cache_key(&scoped_cid_key);
                updated_any = true;
                state_changed = true;
            }
        }
    }

    if updated_any && let Ok(db) = MailDb::open(&env.db_path) {
        let _ = db.rebuild_thread_rich_docs(thread_id, Some(&env.images_dir));
    }
    state_changed
}

/// On-demand downloader for missing attachments of a SINGLE resumed server draft (`srv-*`) or
/// forwarded draft, deduplicated via `inflight_draft_atts` so forward creation + panel open NEVER
/// race on disk writes. Drops oversized (>25 MiB) attachments with a clear error message and
/// surfaces download failures so `Send` is never silently deadlocked!
fn spawn_single_draft_attachment_fetch(env: &Arc<WorkerEnv>, draft_id: String) {
    let draft = match MailDb::open(&env.db_path).and_then(|db| db.get_draft_by_id(&draft_id)) {
        Ok(Some(d)) if d.forwarding_attachments_pending => d,
        _ => return,
    };
    const MAX_DRAFT_ATT_BYTES: u64 = 25 * 1024 * 1024;
    let is_server_draft = draft.id.starts_with("srv-");
    let mut oversized_ids = HashSet::new();
    let mut oversized_names = Vec::new();
    let mut pending: Vec<(String, String, String)> = Vec::new();
    for a in &draft.attachments {
        if a.local_path.is_some() {
            continue;
        }
        if a.size_bytes > MAX_DRAFT_ATT_BYTES {
            // Never silently strip an existing >25 MiB attachment from a server draft (`srv-*`);
            // Fastmail permits larger server attachments and stripping would delete it on autosave.
            if !is_server_draft {
                oversized_ids.insert(a.id.clone());
            }
            oversized_names.push(a.filename.clone());
            continue;
        }
        if let Some((msg_id, _)) = a.id.split_once(":att:") {
            pending.push((msg_id.to_string(), a.id.clone(), a.filename.clone()));
        }
    }
    if pending.is_empty() && oversized_ids.is_empty() {
        if !oversized_names.is_empty() {
            env.push(MailEvent::EffectOutcome {
                effect_id: None,
                ok: false,
                message: format!(
                    "Attachment >25 MiB on server draft cannot be edited/sent locally: {}",
                    oversized_names.join(", ")
                ),
            });
        }
        return;
    }
    {
        let mut set = env
            .inflight_draft_atts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(draft.id.clone()) {
            return;
        }
    }
    let env_c = Arc::clone(env);
    let acc_id = draft.account_id;
    let did = draft.id;
    env.spawn_tracked(async move {
        let mut updated_paths = HashMap::new();
        let mut failed_names = Vec::new();
        for (mid, aid, fname) in pending {
            match download_attachment_to_disk(&env_c, &acc_id, &mid, &aid, &fname).await {
                Ok((path, _)) => {
                    updated_paths.insert(aid, path.to_string_lossy().into_owned());
                }
                Err(_) => {
                    failed_names.push(fname);
                }
            }
        }
        let mut err_parts = Vec::new();
        if !oversized_names.is_empty() {
            err_parts.push(format!(
                "Attachment >25 MiB not auto-forwarded: {}",
                oversized_names.join(", ")
            ));
        }
        if !failed_names.is_empty() {
            err_parts.push(format!(
                "Attachment download failed (remove or reopen draft): {}",
                failed_names.join(", ")
            ));
        }
        let err_msg = (!err_parts.is_empty()).then(|| err_parts.join("; "));
        if let Ok(db) = MailDb::open(&env_c.db_path)
            && db
                .finalize_draft_attachment_fetch(&did, &updated_paths, &oversized_ids)
                .unwrap_or(false)
        {
            env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
        }
        if let Some(msg) = err_msg {
            env_c.push(MailEvent::EffectOutcome {
                effect_id: None,
                ok: false,
                message: msg,
            });
        }
        env_c
            .inflight_draft_atts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&did);
    });
}

fn spawn_image_fetches(env: &Arc<WorkerEnv>, urls: Vec<String>) {
    let existing = MailDb::open(&env.db_path)
        .and_then(|db| db.all_images_map())
        .unwrap_or_default();
    let mut fetched_any_cached = false;
    let mut spawned_count = 0usize;

    // Enqueue EVERY requested URL (bounded in concurrency by `img_sem`) so large multi-message
    // threads with >96 distinct images never abandon their tail in permanent `Loading`.
    for url in urls {
        let hash = crate::html::url_hash(&url);
        if let Some(entry) = existing.get(&hash)
            && (entry.status == "ready" || entry.status == "blocked_tracker")
        {
            fetched_any_cached = true;
            continue;
        }
        {
            let mut set = env
                .inflight_images
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !set.insert(hash.clone()) {
                continue;
            }
        }
        spawned_count += 1;
        let env_c = Arc::clone(env);
        env.spawn_tracked(async move {
            let _permit = env_c.img_sem.acquire().await;
            #[cfg(feature = "test-harness")]
            let outcome = crate::images::fetch_and_cache_image_with_overrides(
                &url,
                &env_c.images_dir,
                env_c.media_host_overrides.as_ref(),
            )
            .await;
            #[cfg(not(feature = "test-harness"))]
            let outcome = fetch_and_cache_image(&url, &env_c.images_dir).await;

            if let Ok(db) = MailDb::open(&env_c.db_path) {
                match outcome {
                    ImageFetchOutcome::Ready {
                        hash: ref h,
                        ref local_path,
                        width,
                        height,
                        size_bytes,
                    } => {
                        let _ = db.upsert_image_cache(
                            h,
                            &url,
                            Some(&local_path.to_string_lossy()),
                            width,
                            height,
                            size_bytes,
                            "ready",
                        );
                        if let Ok(evicted) = db.evict_images_lru(IMAGE_CACHE_MAX_BYTES) {
                            for p in evicted {
                                let _ = std::fs::remove_file(p);
                            }
                        }
                        env_c.image_hydrate_dirty.store(true, Ordering::Release);
                    }
                    ImageFetchOutcome::BlockedTracker { hash: ref h } => {
                        let _ = db.upsert_image_cache(h, &url, None, 0, 0, 0, "blocked_tracker");
                        env_c.image_hydrate_dirty.store(true, Ordering::Release);
                    }
                    ImageFetchOutcome::Failed { hash: ref h, .. } => {
                        let _ = db.upsert_image_cache(h, &url, None, 0, 0, 0, "failed");
                        env_c.image_hydrate_dirty.store(true, Ordering::Release);
                    }
                }
            }
            let remaining = {
                let mut set = env_c
                    .inflight_images
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                set.remove(&hash);
                set.len()
            };
            // Event-driven final flush in BOTH production and tests: as soon as the last in-flight
            // image finishes, flush immediately instead of waiting for the next 200ms timer tick!
            if remaining == 0 && env_c.image_hydrate_dirty.swap(false, Ordering::AcqRel) {
                env_c.emit_hydration(env_c.sync_in_flight.load(Ordering::Acquire));
            }
        });
    }

    if fetched_any_cached {
        if spawned_count == 0 {
            env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
        } else {
            env.image_hydrate_dirty.store(true, Ordering::Release);
        }
    }
}

fn collect_remote_ids(
    db_path: &Path,
    thread_ids: &[String],
    trash_spam_only: bool,
) -> (Vec<String>, Vec<String>) {
    let Ok(db) = MailDb::open(db_path) else {
        return (Vec::new(), Vec::new());
    };
    db.collect_remote_ids_for_threads(thread_ids, true, trash_spam_only)
        .unwrap_or_default()
}

async fn execute_move_remote(
    env: &Arc<WorkerEnv>,
    account_id: &str,
    thread_ids: &[String],
    folder: MailFolder,
) -> Result<(), String> {
    let acc = load_account(&env.db_path, account_id)?;
    let (r_tids, r_mids) = collect_remote_ids(&env.db_path, thread_ids, false);
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(account_id, &env.creds)?;
            jmap::move_messages(&acc, &token, &r_mids, folder).await
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(account_id).await?;
            gmail::move_threads(
                &acc,
                &access,
                &r_tids,
                folder,
                env.schedule.gmail_429_base_ms,
            )
            .await
        }
    }
}

async fn execute_flags_remote(
    env: &Arc<WorkerEnv>,
    account_id: &str,
    thread_ids: &[String],
    unread: Option<bool>,
    starred: Option<bool>,
) -> Result<(), String> {
    let acc = load_account(&env.db_path, account_id)?;
    let (r_tids, r_mids) = collect_remote_ids(&env.db_path, thread_ids, false);
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(account_id, &env.creds)?;
            jmap::set_flags(&acc, &token, &r_mids, unread, starred).await
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(account_id).await?;
            gmail::set_flags(
                &acc,
                &access,
                &r_tids,
                unread,
                starred,
                env.schedule.gmail_429_base_ms,
            )
            .await
        }
    }
}

async fn execute_delete_remote(
    env: &Arc<WorkerEnv>,
    account_id: &str,
    thread_ids: &[String],
) -> Result<Vec<String>, String> {
    let acc = load_account(&env.db_path, account_id)?;
    let (r_tids, r_mids) = collect_remote_ids(&env.db_path, thread_ids, true);
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(account_id, &env.creds)?;
            jmap::destroy_messages(&acc, &token, &r_mids).await?;
            Ok(r_mids)
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(account_id).await?;
            if r_mids.is_empty() {
                gmail::delete_threads(&acc, &access, &r_tids, env.schedule.gmail_429_base_ms)
                    .await?;
                Ok(Vec::new())
            } else {
                gmail::delete_messages(&acc, &access, &r_mids, env.schedule.gmail_429_base_ms)
                    .await?;
                Ok(r_mids)
            }
        }
    }
}

fn load_draft_binary_parts(
    draft: &MailDraftRecord,
) -> Result<(Vec<MimeBinaryPart>, Vec<MimeBinaryPart>), String> {
    let mut inline = Vec::new();
    if draft.include_quoted {
        for p in &draft.quoted.inline_parts {
            let bytes = std::fs::read(&p.local_path).map_err(|e| {
                format!(
                    "Quoted inline image '{}' is unavailable on disk: {e}",
                    p.content_id
                )
            })?;
            inline.push(MimeBinaryPart {
                filename: format!("inline-{}", p.content_id),
                mime_type: p.mime_type.clone(),
                content_id: Some(p.content_id.clone()),
                bytes,
            });
        }
    }
    let mut files = Vec::new();
    for a in &draft.attachments {
        let Some(path) = a.local_path.as_deref() else {
            return Err(format!(
                "Attachment '{}' has not finished downloading yet",
                a.filename
            ));
        };
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Attachment '{}' could not be read: {e}", a.filename))?;
        files.push(MimeBinaryPart {
            filename: a.filename.clone(),
            mime_type: a.mime_type.clone(),
            content_id: None,
            bytes,
        });
    }
    Ok((inline, files))
}

async fn sync_draft_to_server(
    env: &Arc<WorkerEnv>,
    draft: &MailDraftRecord,
) -> Result<String, String> {
    let acc = load_account(&env.db_path, &draft.account_id)?;
    let (inline, files) = load_draft_binary_parts(draft)?;
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(&acc.id, &env.creds)?;
            jmap::save_draft(&acc, &token, draft, &inline, &files).await
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(&acc.id).await?;
            gmail::save_draft(
                &acc,
                &access,
                draft,
                &inline,
                &files,
                env.schedule.gmail_429_base_ms,
            )
            .await
        }
    }
}

async fn discard_remote_draft(
    env: &Arc<WorkerEnv>,
    account_id: &str,
    remote_draft_id: &str,
) -> Result<(), String> {
    let acc = load_account(&env.db_path, account_id)?;
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(account_id, &env.creds)?;
            jmap::destroy_messages(&acc, &token, &[remote_draft_id.to_string()]).await
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(account_id).await?;
            gmail::discard_draft(
                &acc,
                &access,
                remote_draft_id,
                env.schedule.gmail_429_base_ms,
            )
            .await
        }
    }
}

async fn transmit_draft(env: &Arc<WorkerEnv>, draft: &MailDraftRecord) -> Result<(), String> {
    let acc = load_account(&env.db_path, &draft.account_id)?;
    let (inline, files) = load_draft_binary_parts(draft)?;
    match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(&acc.id, &env.creds)?;
            let aliases = MailDb::open(&env.db_path)
                .and_then(|db| db.list_aliases(Some(&acc.id)))
                .unwrap_or_default();
            let identity_id = aliases
                .iter()
                .find(|a| {
                    a.id == draft.alias_id || a.email.eq_ignore_ascii_case(&draft.from_address)
                })
                .or_else(|| aliases.first())
                .map(|a| a.remote_id.clone())
                .ok_or("Fastmail sending identity missing")?;
            jmap::send_draft(&acc, &token, draft, &identity_id, &inline, &files).await
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(&acc.id).await?;
            gmail::send_draft(
                &acc,
                &access,
                draft,
                &inline,
                &files,
                env.schedule.gmail_429_base_ms,
            )
            .await
        }
    }
}

async fn download_attachment_to_disk(
    env: &Arc<WorkerEnv>,
    account_id: &str,
    message_id: &str,
    attachment_id: &str,
    filename: &str,
) -> Result<(PathBuf, String), String> {
    let acc = load_account(&env.db_path, account_id)?;
    let lookup = {
        let db = MailDb::open(&env.db_path).map_err(|e| e.to_string())?;
        db.get_attachment_lookup(message_id, attachment_id)
            .map_err(|e| e.to_string())?
    };

    let (remote_mid, mut remote_part_key, mime_type, existing_path) =
        lookup.ok_or_else(|| format!("Attachment '{filename}' metadata not found"))?;
    if let Some(lp) = existing_path
        && Path::new(&lp).exists()
    {
        return Ok((PathBuf::from(lp), mime_type));
    }

    let bytes = match acc.provider {
        MailProviderKind::Fastmail => {
            let token = get_fastmail_token(account_id, &env.creds)?;
            jmap::download_jmap_blob(&acc, &token, &remote_part_key, filename, &mime_type).await?
        }
        MailProviderKind::Gmail => {
            let access = env.get_gmail_token(account_id).await?;
            let stable_part = attachment_id
                .split(":att:")
                .nth(1)
                .filter(|s| !s.starts_with("idx"));
            let (b, fresh_att_id) = gmail::download_attachment_with_refresh(
                &acc,
                &access,
                &remote_mid,
                &remote_part_key,
                stable_part,
                Some(filename),
            )
            .await?;
            remote_part_key = fresh_att_id;
            b
        }
    };

    let _ = std::fs::create_dir_all(&env.attachments_dir);
    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let target = env.attachments_dir.join(format!(
        "{}-{}",
        &crate::html::url_hash(attachment_id)[..8],
        if safe_name.is_empty() {
            "attachment.bin"
        } else {
            &safe_name
        }
    ));
    let tmp_name = format!(
        ".tmp-{}-{}",
        &crate::html::url_hash(attachment_id)[..8],
        uuid::Uuid::new_v4()
    );
    let tmp_path = env.attachments_dir.join(tmp_name);
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("write attachment failed: {e}"))?;

    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args([
                "-w",
                "com.apple.quarantine",
                "0081;00000000;Superapp;",
            ])
            .arg(&tmp_path)
            .status();
    }

    std::fs::rename(&tmp_path, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("commit attachment failed: {e}")
    })?;

    if let Ok(db) = MailDb::open(&env.db_path) {
        let _ = db.upsert_attachment(
            attachment_id,
            message_id,
            &remote_part_key,
            None,
            filename,
            &mime_type,
            bytes.len() as u64,
            false,
            Some(&target.to_string_lossy()),
        );
    }
    Ok((target, mime_type))
}

async fn drain_pending_ops(env: &Arc<WorkerEnv>) {
    let now = Utc::now().timestamp_millis();
    let ops = match MailDb::open(&env.db_path).and_then(|db| db.due_pending_ops(now, 20)) {
        Ok(o) => o,
        Err(_) => return,
    };
    for op in ops {
        let payload: serde_json::Value =
            serde_json::from_str(&op.payload_json).unwrap_or(serde_json::Value::Null);
        let same_session = payload["session_id"].as_str() == Some(env.session_id.as_str());
        let outcome_effect_id = if same_session { op.effect_id } else { None };

        if op.attempts >= 10 {
            if let Ok(db) = MailDb::open(&env.db_path) {
                let _ = db.complete_pending_op(op.id);
            }
            if outcome_effect_id.is_some() {
                env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
                env.push(MailEvent::EffectOutcome {
                    effect_id: outcome_effect_id,
                    ok: false,
                    message: format!("Mail {} permanently failed after 10 retries", op.op_type),
                });
            }
            continue;
        }
        let res = match op.op_type.as_str() {
            "move_folder" => {
                let mut tids: Vec<String> = serde_json::from_value(payload["thread_ids"].clone())
                    .unwrap_or_default();
                tids.sort();
                tids.dedup();
                let folder = MailFolder::from_arg(payload["folder"].as_str().unwrap_or("inbox"));
                let gens_map: HashMap<String, u64> =
                    serde_json::from_value(payload["gens"].clone()).unwrap_or_default();
                let lock_arcs: Vec<Arc<tokio::sync::Mutex<()>>> = tids
                    .iter()
                    .map(|tid| env.flag_lock_for(&op.account_id, tid))
                    .collect();
                let mut guards = Vec::with_capacity(lock_arcs.len());
                for lock_arc in &lock_arcs {
                    guards.push(lock_arc.lock().await);
                }
                let live_tids: Vec<String> = {
                    let cur_gens = env
                        .thread_folder_gen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    tids.iter()
                        .filter(|tid| {
                            let cur_g = cur_gens
                                .get(&(op.account_id.clone(), (*tid).clone()))
                                .copied()
                                .unwrap_or(0);
                            let op_g = if same_session {
                                gens_map.get(*tid).copied().unwrap_or(0)
                            } else {
                                0
                            };
                            cur_g == op_g
                        })
                        .cloned()
                        .collect()
                };
                let move_res = if live_tids.is_empty() {
                    Ok(())
                } else {
                    execute_move_remote(env, &op.account_id, &live_tids, folder).await
                };
                if move_res.is_ok() && !live_tids.is_empty() {
                    let still_live: Vec<String> = {
                        let cur_gens = env
                            .thread_folder_gen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        live_tids
                            .iter()
                            .filter(|tid| {
                                let cur_g = cur_gens
                                    .get(&(op.account_id.clone(), (*tid).clone()))
                                    .copied()
                                    .unwrap_or(0);
                                let op_g = if same_session {
                                    gens_map.get(*tid).copied().unwrap_or(0)
                                } else {
                                    0
                                };
                                cur_g == op_g
                            })
                            .cloned()
                            .collect()
                    };
                    if !still_live.is_empty()
                        && let Ok(db) = MailDb::open(&env.db_path)
                    {
                        let _ = db.set_thread_folder(&still_live, folder);
                    }
                }
                drop(guards);
                move_res
            }
            "set_flags" => {
                let mut tids: Vec<String> = serde_json::from_value(payload["thread_ids"].clone())
                    .unwrap_or_default();
                tids.sort();
                tids.dedup();
                let unread = payload["unread"].as_bool();
                let starred = payload["starred"].as_bool();
                let gens_map: HashMap<String, (u64, u64)> =
                    serde_json::from_value(payload["gens"].clone()).unwrap_or_default();

                // Serialize with live `MailSetFlags` via the same per-thread lock and discard any
                // axis superseded by a newer mutation!
                let lock_arcs: Vec<Arc<tokio::sync::Mutex<()>>> = tids
                    .iter()
                    .map(|tid| env.flag_lock_for(&op.account_id, tid))
                    .collect();
                let mut guards = Vec::with_capacity(lock_arcs.len());
                for lock_arc in &lock_arcs {
                    guards.push(lock_arc.lock().await);
                }
                let mut both_tids = Vec::new();
                let mut unread_only_tids = Vec::new();
                let mut starred_only_tids = Vec::new();
                {
                    let cur_gens = env
                        .thread_flag_gen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for tid in &tids {
                        let (cur_u, cur_s) = cur_gens
                            .get(&(op.account_id.clone(), tid.clone()))
                            .copied()
                            .unwrap_or((0, 0));
                        let (op_u, op_s) = if same_session {
                            gens_map.get(tid).copied().unwrap_or((0, 0))
                        } else {
                            (0, 0)
                        };
                        let do_u = unread.is_some() && cur_u == op_u;
                        let do_s = starred.is_some() && cur_s == op_s;
                        match (do_u, do_s) {
                            (true, true) => both_tids.push(tid.clone()),
                            (true, false) => unread_only_tids.push(tid.clone()),
                            (false, true) => starred_only_tids.push(tid.clone()),
                            (false, false) => {}
                        }
                    }
                }
                let mut flag_res: Result<(), String> = Ok(());
                if !both_tids.is_empty() {
                    flag_res = execute_flags_remote(env, &op.account_id, &both_tids, unread, starred).await;
                }
                if flag_res.is_ok() && !unread_only_tids.is_empty() {
                    flag_res = execute_flags_remote(env, &op.account_id, &unread_only_tids, unread, None).await;
                }
                if flag_res.is_ok() && !starred_only_tids.is_empty() {
                    flag_res = execute_flags_remote(env, &op.account_id, &starred_only_tids, None, starred).await;
                }
                if flag_res.is_ok() {
                    let (cur_both, cur_u_only, cur_s_only) = {
                        let cur_gens = env
                            .thread_flag_gen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let mut b = Vec::new();
                        let mut uo = Vec::new();
                        let mut so = Vec::new();
                        for tid in &tids {
                            let (cur_u, cur_s) = cur_gens
                                .get(&(op.account_id.clone(), tid.clone()))
                                .copied()
                                .unwrap_or((0, 0));
                            let (op_u, op_s) = if same_session {
                                gens_map.get(tid).copied().unwrap_or((0, 0))
                            } else {
                                (0, 0)
                            };
                            let keep_u = unread.is_some() && cur_u == op_u;
                            let keep_s = starred.is_some() && cur_s == op_s;
                            match (keep_u, keep_s) {
                                (true, true) => b.push(tid.clone()),
                                (true, false) => uo.push(tid.clone()),
                                (false, true) => so.push(tid.clone()),
                                (false, false) => {}
                            }
                        }
                        (b, uo, so)
                    };
                    if (!cur_both.is_empty() || !cur_u_only.is_empty() || !cur_s_only.is_empty())
                        && let Ok(db) = MailDb::open(&env.db_path)
                    {
                        if !cur_both.is_empty() {
                            let _ = db.set_thread_flags(&cur_both, unread, starred);
                        }
                        if !cur_u_only.is_empty() {
                            let _ = db.set_thread_flags(&cur_u_only, unread, None);
                        }
                        if !cur_s_only.is_empty() {
                            let _ = db.set_thread_flags(&cur_s_only, None, starred);
                        }
                    }
                }
                drop(guards);
                flag_res
            }
            _ => Ok(()),
        };
        if let Ok(db) = MailDb::open(&env.db_path) {
            match res {
                Ok(()) => {
                    let _ = db.complete_pending_op(op.id);
                    if outcome_effect_id.is_some() {
                        env.emit_hydration(env.sync_in_flight.load(Ordering::Acquire));
                        env.push(MailEvent::EffectOutcome {
                            effect_id: outcome_effect_id,
                            ok: true,
                            message: String::new(),
                        });
                    }
                }
                Err(err) => {
                    let base = env.schedule.pending_op_backoff_base_ms.max(1);
                    let backoff_ms = (base << (op.attempts.min(6) as u32)).min(300_000);
                    let _ = db.fail_pending_op(op.id, &err, now + backoff_ms);
                }
            }
        }
    }
}

fn load_account(db_path: &Path, account_id: &str) -> Result<StoredAccountRow, String> {
    let db = MailDb::open(db_path).map_err(|e| e.to_string())?;
    db.get_account(account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("mail account '{account_id}' not found"))
}

fn get_fastmail_token(
    account_id: &str,
    creds: &Arc<dyn CredentialStore>,
) -> Result<String, String> {
    match creds.get(account_id).map_err(|e| e.to_string())? {
        Some(StoredSecret::FastmailToken { token }) => Ok(token),
        _ => Err("Fastmail token missing from Keychain".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::MemoryCredentialStore;
    use superapp_core::{
        Align, DocBlock, DocMode, MailMessageRecord, MailProviderKind, RichDoc,
    };

    #[test]
    fn real_db_image_cache_and_flag_commits_advance_db_rev_and_block_stale_hydration_and_thread_loaded()
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mail.db");
        let img_file = dir.path().join("hero.png");
        std::fs::write(&img_file, b"fake-png-bytes").unwrap();

        let db = MailDb::open(&db_path).unwrap();
        db.upsert_account(&StoredAccountRow {
            id: "fm:u".into(),
            provider: MailProviderKind::Fastmail,
            email: "u@example.com".into(),
            display_name: "User".into(),
            api_url: String::new(),
            upload_url: String::new(),
            download_url: String::new(),
            remote_account_id: "u1".into(),
            sync_cursor: String::new(),
            folder_map_json: "{}".into(),
            last_synced_at: 0,
            last_error: None,
            backfill_cursor: String::new(),
            backfill_done: true,
            remote_total: 1,
            resync_gen: 0,
            resync_active: false,
        })
        .unwrap();
        let img_hash = "hash-hero-1";
        let thr_id = "fm:u:t:1";
        db.upsert_thread(&MailThreadRecord {
            id: thr_id.into(),
            account_id: "fm:u".into(),
            account_label: "User".into(),
            remote_thread_id: "t1".into(),
            folder: MailFolder::Inbox,
            subject: "Image Race".into(),
            snippet: "s".into(),
            from_name: "Alice".into(),
            from_email: "a@example.com".into(),
            last_message_at: 1000,
            time_label: "10:00".into(),
            unread: false,
            starred: false,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: true,
            messages: vec![],
        })
        .unwrap();
        let reader_doc = RichDoc {
            mode: DocMode::Reader,
            fallback_note: None,
            blocks: vec![DocBlock::Image {
                hash: img_hash.into(),
                source_url: Some("https://cdn.example.com/hero.png".into()),
                local_path: None,
                alt: "Hero".into(),
                width: Some(100),
                height: Some(50),
                link: None,
                align: Align::Left,
                is_avatar: false,
                failed: false,
            }],
        };
        db.upsert_message(
            &MailMessageRecord {
                id: "fm:u:m:1".into(),
                thread_id: thr_id.into(),
                account_id: "fm:u".into(),
                remote_message_id: "m1".into(),
                rfc_message_id: None,
                in_reply_to: None,
                references: None,
                from_name: "Alice".into(),
                from_email: "a@example.com".into(),
                reply_to: None,
                to: vec![],
                cc: vec![],
                date_ms: 1000,
                date_label: "10:00".into(),
                unread: false,
                starred: false,
                is_draft: false,
                body_plain: "body".into(),
                has_html: true,
                reader_doc: Some(reader_doc),
                original_doc: None,
                attachments: vec![],
                inline_parts: vec![],
                list_unsubscribe: None,
                list_unsubscribe_post: None,
            },
            "inbox",
            None,
            None,
        )
        .unwrap();

        let (tx, _rx) = mpsc::unbounded_channel();
        let open_set: HashSet<String> = [thr_id.to_string()].into_iter().collect();
        let env = WorkerEnv {
            session_id: "test-sess".into(),
            db_path: db_path.clone(),
            images_dir: dir.path().join("img"),
            attachments_dir: dir.path().join("att"),
            html_tmp_dir: dir.path().join("html"),
            is_android: false,
            default_gmail_client_id: None,
            default_gmail_client_secret: None,
            android_oauth_redirect_uri: String::new(),
            schedule: EngineSchedule::production(),
            #[cfg(feature = "test-harness")]
            media_host_overrides: None,
            #[cfg(feature = "test-harness")]
            gmail_token_url: None,
            #[cfg(feature = "test-harness")]
            fastmail_session_url: None,
            creds: Arc::new(MemoryCredentialStore::default()),
            token_manager: Arc::new(superapp_accounts::GoogleTokenManager::new(Arc::new(
                MemoryCredentialStore::default(),
            ))),
            img_sem: Arc::new(Semaphore::new(2)),
            inflight_images: Arc::new(Mutex::new(HashSet::new())),
            inflight_draft_atts: Arc::new(Mutex::new(HashSet::new())),
            inflight_cid_threads: Arc::new(Mutex::new(HashSet::new())),
            image_hydrate_dirty: Arc::new(AtomicBool::new(false)),
            sync_in_flight: Arc::new(AtomicBool::new(false)),
            delta_requested: Arc::new(AtomicBool::new(false)),
            hydrate_scope: HydrateScope::default(),
            sending_drafts: Arc::new(Mutex::new(HashSet::new())),
            discarded_drafts: Arc::new(Mutex::new(HashSet::new())),
            draft_save_locks: Arc::new(Mutex::new(HashMap::new())),
            flag_locks: Arc::new(Mutex::new(HashMap::new())),
            thread_flag_gen: Arc::new(Mutex::new(HashMap::new())),
            thread_folder_gen: Arc::new(Mutex::new(HashMap::new())),
            published_seqs: Arc::new(Mutex::new((0, HashMap::new()))),
            events: Arc::new(Mutex::new(Vec::new())),
            event_seq: Arc::new(AtomicU64::new(0)),
            hydration_count: Arc::new(AtomicU64::new(0)),
            jobs: JobTracker::default(),
            wake: Arc::new(|| {}),
            self_tx: tx,
        };

        // 1. REAL image-cache write race (ZERO manual bumps!):
        //    Task X captures snapshot with image Loading (`local_path: None`).
        let (rev_loading, snap_loading) = db
            .hydrate_snapshot_scoped_with_rev(false, &HashMap::new(), &open_set)
            .unwrap();
        let is_loading = matches!(
            &snap_loading.threads[0].messages[0].reader_doc.as_ref().unwrap().blocks[0],
            DocBlock::Image { local_path: None, .. }
        );
        assert!(is_loading, "pre-cache snapshot must be Loading");

        //    Image worker commits REAL `upsert_image_cache(ready)` -> SQLite trigger bumps `db_rev`!
        db.upsert_image_cache(
            img_hash,
            "https://cdn.example.com/hero.png",
            Some(&img_file.to_string_lossy()),
            100,
            50,
            14,
            "ready",
        )
        .unwrap();
        let (rev_ready, snap_ready) = db
            .hydrate_snapshot_scoped_with_rev(false, &HashMap::new(), &open_set)
            .unwrap();
        assert!(
            rev_ready > rev_loading,
            "real upsert_image_cache commit MUST advance SQLite db_rev ({rev_loading} -> {rev_ready})"
        );
        assert!(env.publish_hydration_if_fresh(rev_ready, snap_ready));

        //    Stale Task X wakes up and tries to publish Loading snapshot -> MUST be rejected!
        assert!(
            !env.publish_hydration_if_fresh(rev_loading, snap_loading),
            "stale Loading hydration must NEVER replace Ready hydration!"
        );
        {
            let q = env.events.lock().unwrap();
            assert_eq!(q.len(), 1);
            let MailEvent::Hydrated(ref h) = q[0] else {
                panic!("expected Hydrated");
            };
            assert!(
                matches!(
                    &h.threads[0].messages[0].reader_doc.as_ref().unwrap().blocks[0],
                    DocBlock::Image { local_path: Some(_), .. }
                ),
                "Ready image must remain intact in queue!"
            );
        }

        // 2. REAL flag write + ThreadLoaded + EffectOutcome Ack race (ZERO manual bumps!):
        let (rev_read_thr, stale_thr) = db
            .load_thread_with_messages_with_rev(thr_id)
            .unwrap()
            .unwrap();
        assert!(!stale_thr.unread);
        db.set_thread_flags(&[thr_id.to_string()], Some(true), None)
            .unwrap();
        let (rev_unread_thr, fresh_thr) = db
            .load_thread_with_messages_with_rev(thr_id)
            .unwrap()
            .unwrap();
        assert!(rev_unread_thr > rev_read_thr);
        assert!(fresh_thr.unread);
        assert!(env.publish_thread_loaded_if_fresh(rev_unread_thr, fresh_thr));
        env.push(MailEvent::EffectOutcome {
            effect_id: Some(77),
            ok: true,
            message: String::new(),
        });
        assert!(
            !env.publish_thread_loaded_if_fresh(rev_read_thr, stale_thr),
            "stale ThreadLoaded captured before set_thread_flags must be rejected after Ack!"
        );
        let q = env.events.lock().unwrap();
        assert!(matches!(
            q.last(),
            Some(MailEvent::EffectOutcome {
                effect_id: Some(77),
                ok: true,
                ..
            })
        ));
    }
}
