//! Background `CustomPanelEngine` runtime:
//! - Dedicated single-threaded QuickJS-NG worker owning all mounted [`QuickJsPanelVm`] instances
//! - Shared Tokio runtime executing async `fetch`, `exec`, `actions.call`, and scoped timers
//! - Atomic hot-reload: broken updates preserve the last good [`CustomPanelSnapshot`] and surface
//!   the error cleanly (mirroring `herdr-app`)
//! - Lock-free wakeup callback (`on_wake`) + event drain mirroring `MailEngine` & `AgentEngine`
//! - Deterministic `wait_idle()` and `shutdown()` under `test-harness` / tests.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use superapp_core::{
    CustomPanelAiOutcome, CustomPanelAiRequest, CustomPanelCapability, CustomPanelMountSpec,
    CustomPanelSnapshot, CustomPanelsHydration, Effect, TransientCustomPanelSpec,
};
use superapp_storage::{ensure_unified_db, open_ro, read_data_version};
use tokio::sync::{mpsc, oneshot};

use crate::db::CustomPanelsDb;
use crate::engine::{
    AsyncHostOp, BeforeSqlHook, QuickJsPanelVm, ReactiveSqlMode, VmHostConfig, VmTurnOutput,
};
use crate::host::{
    ExecRequest, FetchRequest, hash_json_value, run_exec, run_fetch, run_sql_query_with_deps,
};

#[derive(Clone, Debug)]
pub struct CustomPanelConfig {
    pub data_dir: PathBuf,
    pub allow_exec: bool,
}

impl CustomPanelConfig {
    pub fn macos_default() -> Self {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library")
            .join("Application Support")
            .join("dev.superapp.v2");
        Self {
            data_dir: base,
            allow_exec: true,
        }
    }

    pub fn android(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            allow_exec: false,
        }
    }

    pub fn for_test(data_dir: PathBuf, allow_exec: bool) -> Self {
        Self {
            data_dir,
            allow_exec,
        }
    }
}

/// Asynchronous events pushed by [`CustomPanelEngine`] to Desktop GPUI or Android JNI host shells.
#[derive(Clone, Debug)]
pub enum CustomPanelEvent {
    Hydrated(CustomPanelsHydration),
    Snapshot(CustomPanelSnapshot),
    Unmounted {
        panel_id: u64,
    },
    PanelNav {
        panel_id: u64,
        kind: String,
        arg: String,
        label: String,
        placement: String,
    },
    ExecuteCoreAction {
        request_id: u64,
        panel_id: u64,
        action_name: String,
        input_json: String,
    },
    /// Requests the host shell to invoke `AgentEngine` for a custom panel's `ai.ask()` call.
    RunAi {
        request_id: u64,
        panel_id: u64,
        generation: u64,
        slug: String,
        title: String,
        transient: bool,
        capabilities: Vec<CustomPanelCapability>,
        from_user_gesture: bool,
        request: CustomPanelAiRequest,
    },
    /// Cancels any in-flight `AgentEngine` AI runs owned by a panel that unmounted or hot-reloaded.
    CancelPanelAi {
        panel_id: u64,
        generation: Option<u64>,
    },
    Audit {
        slug: String,
        op: String,
        detail: String,
        ok: bool,
    },
    CloseSlug {
        slug: String,
    },
    EffectOutcome {
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    },
}

#[derive(Debug)]
enum WorkerMsg {
    SyncMounts(Vec<CustomPanelMountSpec>),
    RegisterTransient(TransientCustomPanelSpec),
    DispatchEffect {
        effect_id: Option<u64>,
        effect: Effect,
    },
    NotifyDbChanged {
        reload_slug: Option<String>,
        closed_slug: Option<String>,
    },
    TablesChanged(Option<BTreeSet<String>>),
    ReactiveSqlEvalDone {
        panel_id: u64,
        generation: u64,
        sub_id: u64,
        eval_seq: u64,
        eval_dv: Option<i64>,
        is_initial_fire: bool,
        result: Result<(serde_json::Value, BTreeSet<String>), String>,
    },
    AsyncComplete {
        panel_id: u64,
        generation: u64,
        req_id: u64,
        ok: bool,
        result_json: String,
    },
    Shutdown,
}

/// Low-priority coalesced timer tick carrying its per-timer `pending` flag so each repeating
/// timer can have at most ONE pending tick in flight regardless of JS callback latency.
#[derive(Debug)]
struct TimerTick {
    panel_id: u64,
    generation: u64,
    timer_id: u64,
    pending: Arc<AtomicBool>,
}

#[derive(Clone)]
struct WorkerChannels {
    ctrl_tx: mpsc::UnboundedSender<WorkerMsg>,
    timer_tx: mpsc::UnboundedSender<TimerTick>,
}

const MAX_TIMERS_PER_INSTANCE: usize = 8;
const MAX_CONCURRENT_EXEC_PER_INSTANCE: usize = 4;
const MAX_CONCURRENT_AI_PER_INSTANCE: usize = 2;
const MAX_REACTIVE_SUBS_PER_INSTANCE: usize = 16;
const MAX_REACTIVE_FIRES_PER_WINDOW: usize = 20;
const REACTIVE_LOOP_WINDOW: Duration = Duration::from_secs(10);
const MIN_REACTIVE_DEBOUNCE_MS: u64 = 50;
const MAX_REACTIVE_DEBOUNCE_MS: u64 = 10_000;
const DATA_VERSION_POLL_INTERVAL: Duration = Duration::from_millis(750);
const AI_RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_AI_CALLS_PER_MIN_AUTO: usize = 10;
const MAX_AI_CALLS_PER_MIN_GESTURE: usize = 30;
const MIN_ONESHOT_TIMER_MS: u64 = 50;
const MIN_REPEATING_TIMER_MS: u64 = 500;
const MAX_TIMER_MS: u64 = 3_600_000;

struct ReactiveSqlSub {
    sql: String,
    params: Vec<serde_json::Value>,
    tables: BTreeSet<String>,
    last_hash: Option<u128>,
    last_error: Option<String>,
    /// Last `PRAGMA main.data_version` at which this subscription was evaluated so
    /// `DataVersionPoll` skips subscriptions already refreshed by targeted `TablesChanged`
    /// while still evaluating subscriptions covering un-notified external writes.
    last_eval_dv: Option<i64>,
    pending_eval_dv: Option<i64>,
    debounce_ms: u64,
    eval_seq: u64,
    eval_in_flight: bool,
    re_eval_requested: bool,
    eval_handle: Option<tokio::task::JoinHandle<()>>,
    fire_timestamps: VecDeque<Instant>,
}

impl ReactiveSqlSub {
    fn cancel_eval(&mut self) {
        if let Some(h) = self.eval_handle.take() {
            h.abort();
        }
        self.eval_in_flight = false;
        self.re_eval_requested = false;
    }

    fn matches_tables(&self, changed: Option<&BTreeSet<String>>) -> bool {
        let Some(changed_set) = changed else {
            return !self.tables.is_empty();
        };
        self.tables.iter().any(|t| changed_set.contains(t))
    }

    fn check_and_record_fire(&mut self) -> bool {
        let now = Instant::now();
        while let Some(&front) = self.fire_timestamps.front() {
            if now.duration_since(front) > REACTIVE_LOOP_WINDOW {
                self.fire_timestamps.pop_front();
            } else {
                break;
            }
        }
        if self.fire_timestamps.len() >= MAX_REACTIVE_FIRES_PER_WINDOW {
            return false;
        }
        self.fire_timestamps.push_back(now);
        true
    }
}

#[derive(Default)]
struct AiRateTracker {
    /// slug -> (automatic call timestamps, user-gesture call timestamps)
    by_slug: HashMap<String, (VecDeque<Instant>, VecDeque<Instant>)>,
}

impl AiRateTracker {
    fn check_and_record(&mut self, slug: &str, from_user_gesture: bool) -> Result<(), String> {
        let now = Instant::now();
        let entry = self.by_slug.entry(slug.to_string()).or_default();
        let (bucket, limit, label) = if from_user_gesture {
            (&mut entry.1, MAX_AI_CALLS_PER_MIN_GESTURE, "user-gesture")
        } else {
            (&mut entry.0, MAX_AI_CALLS_PER_MIN_AUTO, "automatic/reactive")
        };
        while let Some(&front) = bucket.front() {
            if now.duration_since(front) > AI_RATE_WINDOW {
                bucket.pop_front();
            } else {
                break;
            }
        }
        if bucket.len() >= limit {
            return Err(format!(
                "AI rate limit exceeded for custom.{slug}: max {limit} {label} calls per minute"
            ));
        }
        bucket.push_back(now);
        Ok(())
    }
}

struct TransientEntry {
    spec: TransientCustomPanelSpec,
    version: i64,
    seq: u64,
    kv: Arc<Mutex<HashMap<String, String>>>,
}

const MAX_TRANSIENT_DEFS: usize = 64;

struct MountedInstance {
    spec: CustomPanelMountSpec,
    title: String,
    capabilities: Vec<CustomPanelCapability>,
    vm: Option<QuickJsPanelVm>,
    last_good_snapshot: Option<CustomPanelSnapshot>,
    generation: u64,
    timer_handles: HashMap<u64, tokio::task::JoinHandle<()>>,
    one_shot_timers: HashSet<u64>,
    async_handles: HashMap<u64, tokio::task::JoinHandle<()>>,
    exec_in_flight: HashSet<u64>,
    ai_in_flight: HashMap<u64, u64>,
    reactive_subs: HashMap<u64, ReactiveSqlSub>,
}

impl MountedInstance {
    fn cancel_timers(&mut self) {
        for (_, h) in self.timer_handles.drain() {
            h.abort();
        }
        self.one_shot_timers.clear();
    }

    fn cancel_async_tasks(&mut self, shared: &SharedEngine) {
        for (_, h) in self.async_handles.drain() {
            h.abort();
        }
        self.exec_in_flight.clear();
        if !self.ai_in_flight.is_empty() {
            let mut waiters = shared
                .ai_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (_, ai_req_id) in self.ai_in_flight.drain() {
                waiters.remove(&ai_req_id);
            }
            drop(waiters);
            shared.push(CustomPanelEvent::CancelPanelAi {
                panel_id: self.spec.panel_id,
                generation: if self.generation != 0 {
                    Some(self.generation)
                } else {
                    None
                },
            });
        }
    }

    fn cancel_reactive_subs(&mut self) {
        for (_, mut sub) in self.reactive_subs.drain() {
            sub.cancel_eval();
        }
    }

    fn close(&mut self, shared: &SharedEngine) {
        self.cancel_timers();
        self.cancel_async_tasks(shared);
        self.cancel_reactive_subs();
        if let Some(vm) = self.vm.take() {
            vm.close();
        }
    }
}

/// Decrements `IdleTracker` automatically if an async task is aborted before sending `AsyncComplete`.
struct PendingIdle {
    shared: Arc<SharedEngine>,
    disarmed: bool,
}

impl PendingIdle {
    fn new(shared: Arc<SharedEngine>) -> Self {
        shared.idle.inc();
        Self {
            shared,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for PendingIdle {
    fn drop(&mut self) {
        if !self.disarmed {
            self.shared.idle.dec();
        }
    }
}

struct IdleTracker {
    active: AtomicUsize,
    mu: Mutex<()>,
    cv: Condvar,
}

impl IdleTracker {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            mu: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    fn inc(&self) {
        self.active.fetch_add(1, Ordering::AcqRel);
    }

    fn dec(&self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
            self.cv.notify_all();
        }
    }

    #[cfg(any(test, feature = "test-harness"))]
    fn wait_idle(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        while self.active.load(Ordering::Acquire) > 0 {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "CustomPanelEngine timed out waiting for idle ({} active jobs)",
                    self.active.load(Ordering::Acquire)
                ));
            }
            let (next_g, _) = self
                .cv
                .wait_timeout(g, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            g = next_g;
        }
        Ok(())
    }
}

struct SharedEngine {
    db_path: PathBuf,
    allow_exec: bool,
    events: Mutex<Vec<CustomPanelEvent>>,
    on_wake: Arc<dyn Fn() + Send + Sync>,
    core_action_waiters: Mutex<HashMap<u64, oneshot::Sender<(bool, String)>>>,
    next_core_req_id: AtomicU64,
    ai_waiters: Mutex<HashMap<u64, oneshot::Sender<(CustomPanelAiOutcome, PendingIdle)>>>,
    next_ai_req_id: AtomicU64,
    idle: IdleTracker,
    http: reqwest::Client,
    /// Out-of-band shutdown flag checked at the top of every worker iteration AND inside
    /// QuickJS's bytecode interrupt handler so `shutdown()` / `Cmd+Q` never stalls behind queues.
    shutdown: Arc<AtomicBool>,
    /// Shared hooks invoked synchronously right before explicit JS `superapp.sql(...)` queries
    /// (including debounced-writer flushes such as `NotesEngine::flush_blocking`).
    before_sql_hook: BeforeSqlHook,
    /// Read-only write fences (zero write side-effects, e.g. `RssEngine::after_local_writes_blocking`)
    /// used by background reactive SQL re-evaluation so typing in Notes never causes flush churn.
    before_sql_read_fence: BeforeSqlHook,
}

impl SharedEngine {
    fn push(&self, ev: CustomPanelEvent) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ev);
        (self.on_wake)();
    }

    fn emit_hydration(&self) {
        if let Ok(db) = CustomPanelsDb::open(&self.db_path)
            && let Ok(h) = db.load_hydration()
        {
            self.push(CustomPanelEvent::Hydrated(h));
        }
    }
}

pub struct CustomPanelEngine {
    shared: Arc<SharedEngine>,
    tx: mpsc::UnboundedSender<WorkerMsg>,
    worker_thread: Mutex<Option<JoinHandle<()>>>,
}

impl CustomPanelEngine {
    pub fn start(
        config: CustomPanelConfig,
        on_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let db_path =
            ensure_unified_db(&config.data_dir).map_err(|e| format!("ensure superapp.db: {e}"))?;
        // Ensure custom_panels tables exist immediately at boot.
        let _ = CustomPanelsDb::open(&db_path)?;

        let http = reqwest::Client::builder()
            .user_agent("Superapp/2.0 CustomPanels")
            .build()
            .map_err(|e| format!("build reqwest client: {e}"))?;

        let shared = Arc::new(SharedEngine {
            db_path,
            allow_exec: config.allow_exec,
            events: Mutex::new(Vec::new()),
            on_wake: Arc::new(on_wake),
            core_action_waiters: Mutex::new(HashMap::new()),
            next_core_req_id: AtomicU64::new(1),
            ai_waiters: Mutex::new(HashMap::new()),
            next_ai_req_id: AtomicU64::new(1),
            idle: IdleTracker::new(),
            http,
            shutdown: Arc::new(AtomicBool::new(false)),
            before_sql_hook: BeforeSqlHook::default(),
            before_sql_read_fence: BeforeSqlHook::default(),
        });

        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<WorkerMsg>();
        let (timer_tx, timer_rx) = mpsc::unbounded_channel::<TimerTick>();
        let shared_for_thread = Arc::clone(&shared);
        let channels_for_thread = WorkerChannels {
            ctrl_tx: ctrl_tx.clone(),
            timer_tx,
        };

        // Count initial hydration as active work until pushed so `wait_idle` waits for it.
        shared.idle.inc();
        let handle = std::thread::Builder::new()
            .name("superapp-custom-panels".into())
            .spawn(move || {
                run_worker_thread(shared_for_thread, channels_for_thread, ctrl_rx, timer_rx);
            })
            .map_err(|e| format!("spawn custom panels worker thread: {e}"))?;

        Ok(Self {
            shared,
            tx: ctrl_tx,
            worker_thread: Mutex::new(Some(handle)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.shared.db_path
    }

    pub fn allow_exec(&self) -> bool {
        self.shared.allow_exec
    }

    /// Registers a hook invoked right before every `superapp.sql(...)` query (e.g. flushing
    /// debounced `NotesEngine` edits to SQLite WAL so Custom Panels always read fresh notes).
    pub fn set_before_sql_hook(&self, hook: Arc<dyn Fn() -> Result<(), String> + Send + Sync>) {
        self.shared.before_sql_hook.push(hook);
    }

    /// Registers an infallible FIFO write fence invoked before every `superapp.sql(...)` query
    /// and background reactive SQL re-evaluation (e.g. `RssEngine::after_local_writes_blocking`).
    pub fn set_before_sql_read_fence(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let wrapped: Arc<dyn Fn() -> Result<(), String> + Send + Sync> = Arc::new(move || {
            hook();
            Ok(())
        });
        self.shared.before_sql_hook.push(Arc::clone(&wrapped));
        self.shared.before_sql_read_fence.push(wrapped);
    }

    pub fn drain_events(&self) -> Vec<CustomPanelEvent> {
        let mut g = self.shared.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }

    pub fn sync_mounts(&self, mounts: Vec<CustomPanelMountSpec>) {
        self.shared.idle.inc();
        if self.tx.send(WorkerMsg::SyncMounts(mounts)).is_err() {
            self.shared.idle.dec();
        }
    }

    pub fn dispatch_effect(&self, effect_id: Option<u64>, effect: Effect) {
        if let Effect::CustomPanelCoreActionResult {
            request_id,
            ok,
            output_json,
        } = effect
        {
            if let Some(waiter) = self
                .shared
                .core_action_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id)
            {
                let _ = waiter.send((ok, output_json));
            }
            return;
        }
        self.shared.idle.inc();
        if self
            .tx
            .send(WorkerMsg::DispatchEffect { effect_id, effect })
            .is_err()
        {
            self.shared.idle.dec();
        }
    }

    /// Registers or hot-updates an ephemeral in-memory transient custom panel (never persisted to
    /// `superapp.db`), immediately reloading any open instances of `spec.slug`.
    pub fn register_transient(&self, spec: TransientCustomPanelSpec) {
        self.shared.idle.inc();
        if self.tx.send(WorkerMsg::RegisterTransient(spec)).is_err() {
            self.shared.idle.dec();
        }
    }

    /// Triggers immediate re-hydration and optional atomic hot-reload of a modified panel `slug`
    /// (called right after `AgentEngine` executes `custom_panels.create/update/rollback/set_enabled/delete`).
    pub fn notify_db_changed(&self, reload_slug: Option<String>, closed_slug: Option<String>) {
        self.shared.idle.inc();
        if self
            .tx
            .send(WorkerMsg::NotifyDbChanged {
                reload_slug,
                closed_slug,
            })
            .is_err()
        {
            self.shared.idle.dec();
        }
    }

    /// Notifies active reactive SQL subscriptions that one or more `superapp.db` tables were
    /// committed (`None` = wildcard all tables; `Some(tables)` = exact lowercased table names).
    pub fn notify_tables_changed(&self, tables: Option<BTreeSet<String>>) {
        self.shared.idle.inc();
        if self.tx.send(WorkerMsg::TablesChanged(tables)).is_err() {
            self.shared.idle.dec();
        }
    }

    /// Convenience helper for notifying a static slice of changed table names.
    pub fn notify_table_slice_changed(&self, tables: &[&str]) {
        let set: BTreeSet<String> = tables.iter().map(|t| t.to_ascii_lowercase()).collect();
        self.notify_tables_changed(Some(set));
    }

    /// Delivers the terminal outcome of a custom panel `ai.ask()` run back to the waiting panel VM.
    pub fn resolve_ai_request(&self, request_id: u64, outcome: CustomPanelAiOutcome) {
        if let Some(waiter) = self
            .shared
            .ai_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id)
        {
            // Transfer an RAII `PendingIdle` token across the oneshot channel so `wait_idle()`
            // waits for JS promise resolution AND any task abort/channel drop automatically
            // decrements `idle` without leaking.
            let idle_token = PendingIdle::new(Arc::clone(&self.shared));
            let _ = waiter.send((outcome, idle_token));
        }
    }

    #[cfg(any(test, feature = "test-harness"))]
    pub fn wait_idle(&self, timeout: Duration) -> Result<(), String> {
        self.shared.idle.wait_idle(timeout)
    }

    pub fn shutdown(&self) {
        // Flip out-of-band shutdown flag FIRST so any running QuickJS turn aborts immediately
        // and the worker loop exits on its next check without draining queued timer ticks.
        self.shared.shutdown.store(true, Ordering::Release);
        let _ = self.tx.send(WorkerMsg::Shutdown);
        if let Some(h) = self
            .worker_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = h.join();
        }
    }
}

impl Drop for CustomPanelEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker_thread(
    shared: Arc<SharedEngine>,
    channels: WorkerChannels,
    mut ctrl_rx: mpsc::UnboundedReceiver<WorkerMsg>,
    mut timer_rx: mpsc::UnboundedReceiver<TimerTick>,
) {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("superapp-cp-io")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            shared.push(CustomPanelEvent::EffectOutcome {
                effect_id: None,
                ok: false,
                message: format!("CustomPanelEngine failed to start Tokio IO runtime: {err}"),
            });
            shared.idle.dec();
            return;
        }
    };

    shared.emit_hydration();
    shared.idle.dec();

    let mut mounted: HashMap<u64, MountedInstance> = HashMap::new();
    let mut transient_defs: HashMap<String, TransientEntry> = HashMap::new();
    let mut transient_seq: u64 = 1;
    let mut next_generation: u64 = 1;
    let mut ai_rates = AiRateTracker::default();
    let mut watcher_conn: Option<rusqlite::Connection> = None;
    let mut last_data_version: Option<i64> = None;
    let mut data_ver_interval = {
        let _g = rt.enter();
        let mut iv = tokio::time::interval(DATA_VERSION_POLL_INTERVAL);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        iv
    };

    enum NextWork {
        Ctrl(WorkerMsg),
        Timer(TimerTick),
        DataVersionPoll,
        Closed,
    }

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            for (_, mut inst) in mounted.drain() {
                inst.close(&shared);
            }
            break;
        }
        let has_reactive_subs = mounted.values().any(|i| !i.reactive_subs.is_empty());
        if has_reactive_subs && watcher_conn.is_none() {
            if let Ok(conn) = open_ro(&shared.db_path) {
                last_data_version = read_data_version(&conn).ok();
                watcher_conn = Some(conn);
            }
        } else if !has_reactive_subs && watcher_conn.is_some() {
            watcher_conn = None;
            last_data_version = None;
        }

        // Always prioritize high-priority control/UI/close/shutdown messages over timer ticks.
        let next = if let Ok(msg) = ctrl_rx.try_recv() {
            NextWork::Ctrl(msg)
        } else {
            rt.block_on(async {
                tokio::select! {
                    biased;
                    msg = ctrl_rx.recv() => match msg {
                        Some(m) => NextWork::Ctrl(m),
                        None => NextWork::Closed,
                    },
                    tick = timer_rx.recv() => match tick {
                        Some(t) => NextWork::Timer(t),
                        None => NextWork::Closed,
                    },
                    _ = data_ver_interval.tick(), if has_reactive_subs => NextWork::DataVersionPoll,
                }
            })
        };

        if shared.shutdown.load(Ordering::Acquire) {
            for (_, mut inst) in mounted.drain() {
                inst.close(&shared);
            }
            break;
        }

        match next {
            NextWork::Closed | NextWork::Ctrl(WorkerMsg::Shutdown) => {
                for (_, mut inst) in mounted.drain() {
                    inst.close(&shared);
                }
                break;
            }
            NextWork::DataVersionPoll => {
                if let Some(ref conn) = watcher_conn
                    && let Ok(ver) = read_data_version(conn)
                    && last_data_version != Some(ver)
                {
                    last_data_version = Some(ver);
                    trigger_reactive_tables_changed_with_dv(
                        None,
                        Some(ver),
                        true,
                        &mut mounted,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
            }
            NextWork::Ctrl(WorkerMsg::TablesChanged(tables)) => {
                let current_dv = watcher_conn
                    .as_ref()
                    .and_then(|conn| read_data_version(conn).ok());
                // NEVER advance `last_data_version` on a partial `TablesChanged(Some(...))` —
                // doing so would swallow concurrent external commits to unrelated tables!
                // Only a wildcard `TablesChanged(None)` covers every table.
                if tables.is_none() && current_dv.is_some() {
                    last_data_version = current_dv;
                }
                trigger_reactive_tables_changed_with_dv(
                    tables.as_ref(),
                    current_dv,
                    false,
                    &mut mounted,
                    &shared,
                    &rt,
                    &channels,
                );
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::ReactiveSqlEvalDone {
                panel_id,
                generation,
                sub_id,
                eval_seq,
                eval_dv,
                is_initial_fire,
                result,
            }) => {
                let mut kv_mutated = false;
                if let Some(inst) = mounted.get_mut(&panel_id)
                    && inst.generation == generation
                    && let Some(sub) = inst.reactive_subs.get_mut(&sub_id)
                    && sub.eval_seq == eval_seq
                {
                    sub.eval_in_flight = false;
                    sub.eval_handle = None;
                    if eval_dv.is_some() {
                        sub.last_eval_dv = eval_dv;
                    }
                    let re_eval = sub.re_eval_requested;
                    let re_eval_dv = sub.pending_eval_dv.take();
                    sub.re_eval_requested = false;

                    let delivery: Option<(bool, String)> = match result {
                        Ok((val, tables)) => {
                            sub.tables = tables;
                            let new_hash = Some(hash_json_value(&val));
                            let changed = is_initial_fire
                                || sub.last_hash != new_hash
                                || sub.last_error.is_some();
                            if changed {
                                if sub.check_and_record_fire() {
                                    sub.last_hash = new_hash;
                                    sub.last_error = None;
                                    Some((true, val.to_string()))
                                } else {
                                    shared.push(CustomPanelEvent::Audit {
                                        slug: inst.spec.slug.clone(),
                                        op: "sql.reactive".into(),
                                        detail: "Reactive SQL loop guard tripped (>20 updates in 10s); update suppressed".into(),
                                        ok: false,
                                    });
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        Err(err) => {
                            let changed = is_initial_fire
                                || sub.last_error.as_deref() != Some(err.as_str());
                            if changed && sub.check_and_record_fire() {
                                sub.last_error = Some(err.clone());
                                Some((false, err))
                            } else {
                                None
                            }
                        }
                    };

                    if let Some((ok, payload_json)) = delivery
                        && let Some(ref vm) = inst.vm
                    {
                        match vm.deliver_sql_update(sub_id, ok, &payload_json, is_initial_fire) {
                            Ok(turn) => {
                                kv_mutated = turn.kv_mutated;
                                process_turn_output(
                                    inst,
                                    turn,
                                    &mut ai_rates,
                                    &shared,
                                    &rt,
                                    &channels,
                                );
                            }
                            Err(err) => publish_runtime_error(inst, err, &shared),
                        }
                    }

                    if re_eval {
                        schedule_reactive_eval(
                            inst,
                            sub_id,
                            false,
                            false,
                            re_eval_dv,
                            &shared,
                            &rt,
                            &channels,
                        );
                    }
                }
                if kv_mutated {
                    let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
                    trigger_reactive_tables_changed(
                        Some(&kv_set),
                        &mut mounted,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::SyncMounts(specs)) => {
                let desired_ids: HashMap<u64, CustomPanelMountSpec> =
                    specs.into_iter().map(|s| (s.panel_id, s)).collect();

                // Unmount panels no longer open.
                let stale_ids: Vec<u64> = mounted
                    .keys()
                    .copied()
                    .filter(|id| !desired_ids.contains_key(id))
                    .collect();
                for id in stale_ids {
                    if let Some(mut inst) = mounted.remove(&id) {
                        inst.close(&shared);
                        shared.push(CustomPanelEvent::Unmounted { panel_id: id });
                    }
                }

                // Mount new panels or update viewport/re-mount changed slug/transient/arg.
                let mut any_kv_mutated = false;
                for (panel_id, spec) in desired_ids {
                    let needs_mount = match mounted.get(&panel_id) {
                        None => true,
                        Some(existing) => {
                            existing.spec.slug != spec.slug
                                || existing.spec.transient != spec.transient
                                || existing.spec.arg != spec.arg
                        }
                    };
                    if needs_mount {
                        if let Some(mut prev) = mounted.remove(&panel_id) {
                            prev.close(&shared);
                        }
                        let mut inst = MountedInstance {
                            spec,
                            title: String::new(),
                            capabilities: Vec::new(),
                            vm: None,
                            last_good_snapshot: None,
                            generation: 0,
                            timer_handles: HashMap::new(),
                            one_shot_timers: HashSet::new(),
                            async_handles: HashMap::new(),
                            exec_in_flight: HashSet::new(),
                            ai_in_flight: HashMap::new(),
                            reactive_subs: HashMap::new(),
                        };
                        if mount_or_reload_instance(
                            &mut inst,
                            &transient_defs,
                            &mut next_generation,
                            &mut ai_rates,
                            &shared,
                            &rt,
                            &channels,
                        ) {
                            any_kv_mutated = true;
                        }
                        mounted.insert(panel_id, inst);
                    } else if let Some(existing) = mounted.get_mut(&panel_id)
                        && existing.spec.viewport != spec.viewport
                    {
                        existing.spec.viewport = spec.viewport.clone();
                        let changed = existing
                            .vm
                            .as_ref()
                            .is_some_and(|vm| vm.set_viewport(spec.viewport));
                        if changed
                            && render_and_publish(existing, &mut ai_rates, &shared, &rt, &channels)
                        {
                            any_kv_mutated = true;
                        }
                    }
                }
                if any_kv_mutated {
                    let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
                    trigger_reactive_tables_changed(
                        Some(&kv_set),
                        &mut mounted,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::RegisterTransient(spec)) => {
                let slug = spec.slug.clone();
                if !transient_defs.contains_key(&slug) && transient_defs.len() >= MAX_TRANSIENT_DEFS
                {
                    let open_transient_slugs: HashSet<&str> = mounted
                        .values()
                        .filter(|i| i.spec.transient)
                        .map(|i| i.spec.slug.as_str())
                        .collect();
                    let evict = transient_defs
                        .iter()
                        .filter(|(k, _)| !open_transient_slugs.contains(k.as_str()))
                        .min_by_key(|(_, e)| e.seq)
                        .map(|(k, _)| k.clone());
                    if let Some(old_slug) = evict {
                        transient_defs.remove(&old_slug);
                    }
                }
                let seq = transient_seq;
                transient_seq = transient_seq.wrapping_add(1);
                if let Some(existing) = transient_defs.get_mut(&slug) {
                    existing.spec = spec;
                    existing.version += 1;
                    existing.seq = seq;
                } else {
                    transient_defs.insert(
                        slug.clone(),
                        TransientEntry {
                            spec,
                            version: 1,
                            seq,
                            kv: Arc::new(Mutex::new(HashMap::new())),
                        },
                    );
                }
                reload_mounted_slug(
                    &slug,
                    true,
                    &mut mounted,
                    &transient_defs,
                    &mut next_generation,
                    &mut ai_rates,
                    &shared,
                    &rt,
                    &channels,
                );
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::NotifyDbChanged {
                reload_slug,
                closed_slug,
            }) => {
                shared.emit_hydration();
                if let Some(slug) = closed_slug {
                    let to_remove: Vec<u64> = mounted
                        .iter()
                        .filter_map(|(&pid, inst)| {
                            (!inst.spec.transient && inst.spec.slug == slug).then_some(pid)
                        })
                        .collect();
                    for pid in to_remove {
                        if let Some(mut inst) = mounted.remove(&pid) {
                            inst.close(&shared);
                            shared.push(CustomPanelEvent::Unmounted { panel_id: pid });
                        }
                    }
                    shared.push(CustomPanelEvent::CloseSlug { slug });
                }
                if let Some(slug) = reload_slug {
                    reload_mounted_slug(
                        &slug,
                        false,
                        &mut mounted,
                        &transient_defs,
                        &mut next_generation,
                        &mut ai_rates,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
                let cp_tables = BTreeSet::from([
                    "custom_panels".to_string(),
                    "custom_panel_revisions".to_string(),
                    "custom_panel_kv".to_string(),
                ]);
                trigger_reactive_tables_changed(
                    Some(&cp_tables),
                    &mut mounted,
                    &shared,
                    &rt,
                    &channels,
                );
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::DispatchEffect { effect_id, effect }) => {
                handle_effect(
                    effect_id,
                    effect,
                    &mut mounted,
                    &transient_defs,
                    &mut next_generation,
                    &mut ai_rates,
                    &shared,
                    &rt,
                    &channels,
                );
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::AsyncComplete {
                panel_id,
                generation,
                req_id,
                ok,
                result_json,
            }) => {
                let mut kv_mutated = false;
                if let Some(inst) = mounted.get_mut(&panel_id)
                    && inst.generation == generation
                {
                    inst.async_handles.remove(&req_id);
                    inst.exec_in_flight.remove(&req_id);
                    inst.ai_in_flight.remove(&req_id);
                    if let Some(ref vm) = inst.vm {
                        match vm.resolve_async(req_id, ok, &result_json) {
                            Ok(turn) => {
                                kv_mutated = turn.kv_mutated;
                                process_turn_output(
                                    inst,
                                    turn,
                                    &mut ai_rates,
                                    &shared,
                                    &rt,
                                    &channels,
                                );
                            }
                            Err(err) => publish_runtime_error(inst, err, &shared),
                        }
                    }
                }
                if kv_mutated {
                    let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
                    trigger_reactive_tables_changed(
                        Some(&kv_set),
                        &mut mounted,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
                shared.idle.dec();
            }
            NextWork::Timer(TimerTick {
                panel_id,
                generation,
                timer_id,
                pending,
            }) => {
                pending.store(false, Ordering::Release);
                let mut kv_mutated = false;
                if let Some(inst) = mounted.get_mut(&panel_id)
                    && inst.generation == generation
                {
                    if inst.one_shot_timers.remove(&timer_id) {
                        inst.timer_handles.remove(&timer_id);
                    }
                    if let Some(ref vm) = inst.vm {
                        match vm.fire_timer(timer_id) {
                            Ok(turn) => {
                                kv_mutated = turn.kv_mutated;
                                process_turn_output(
                                    inst,
                                    turn,
                                    &mut ai_rates,
                                    &shared,
                                    &rt,
                                    &channels,
                                );
                            }
                            Err(err) => publish_runtime_error(inst, err, &shared),
                        }
                    }
                }
                if kv_mutated {
                    let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
                    trigger_reactive_tables_changed(
                        Some(&kv_set),
                        &mut mounted,
                        &shared,
                        &rt,
                        &channels,
                    );
                }
            }
        }
    }

    rt.shutdown_timeout(Duration::from_secs(2));
}

#[allow(clippy::too_many_arguments)]
fn handle_effect(
    effect_id: Option<u64>,
    effect: Effect,
    mounted: &mut HashMap<u64, MountedInstance>,
    transient_defs: &HashMap<String, TransientEntry>,
    next_generation: &mut u64,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    match effect {
        Effect::CustomPanelEvent {
            panel_id,
            slug,
            generation,
            callback_id,
            payload_json,
        }
        | Effect::CustomPanelAction {
            panel_id,
            slug,
            generation,
            callback_id,
            payload_json,
            ..
        } => {
            let mut kv_mutated = false;
            if let Some(inst) = mounted.get_mut(&panel_id)
                && inst.spec.slug == slug
                && generation != 0
                && inst.generation == generation
                && let Some(ref vm) = inst.vm
            {
                match vm.dispatch_callback(callback_id, &payload_json) {
                    Ok(turn) => {
                        kv_mutated = turn.kv_mutated;
                        process_turn_output(inst, turn, ai_rates, shared, rt, channels);
                    }
                    Err(err) => publish_runtime_error(inst, err, shared),
                }
            }
            if kv_mutated {
                let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
                trigger_reactive_tables_changed(Some(&kv_set), mounted, shared, rt, channels);
            }
        }
        Effect::CustomPanelReload { slug, transient } => {
            reload_mounted_slug(
                &slug,
                transient,
                mounted,
                transient_defs,
                next_generation,
                ai_rates,
                shared,
                rt,
                channels,
            );
            if !transient {
                shared.emit_hydration();
            }
            shared.push(CustomPanelEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: if transient {
                    format!("Reloaded custom.transient.{slug}")
                } else {
                    format!("Reloaded custom.{slug}")
                },
            });
        }
        Effect::CustomPanelSetEnabled { slug, enabled } => {
            let res = CustomPanelsDb::open(&shared.db_path)
                .and_then(|db| db.set_enabled(&slug, enabled));
            match res {
                Ok(_) => {
                    shared.emit_hydration();
                    if !enabled {
                        // Keep `mounted` entries (with VMs closed) so re-enabling or reloading can
                        // remount open panels cleanly instead of getting stuck on "Loading…".
                        for inst in mounted
                            .values_mut()
                            .filter(|i| !i.spec.transient && i.spec.slug == slug)
                        {
                            inst.close(shared);
                            inst.last_good_snapshot = None;
                            shared.push(CustomPanelEvent::Unmounted {
                                panel_id: inst.spec.panel_id,
                            });
                        }
                    } else {
                        reload_mounted_slug(
                            &slug,
                            false,
                            mounted,
                            transient_defs,
                            next_generation,
                            ai_rates,
                            shared,
                            rt,
                            channels,
                        );
                    }
                    let cp_tables = BTreeSet::from(["custom_panels".to_string()]);
                    trigger_reactive_tables_changed(Some(&cp_tables), mounted, shared, rt, channels);
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: format!(
                            "{} custom.{slug}",
                            if enabled { "Enabled" } else { "Disabled" }
                        ),
                    });
                }
                Err(err) => {
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: err,
                    });
                }
            }
        }
        Effect::CustomPanelRollback { slug, version } => {
            let res = CustomPanelsDb::open(&shared.db_path)
                .and_then(|db| db.rollback_panel(&slug, version));
            match res {
                Ok(_) => {
                    shared.emit_hydration();
                    reload_mounted_slug(
                        &slug,
                        false,
                        mounted,
                        transient_defs,
                        next_generation,
                        ai_rates,
                        shared,
                        rt,
                        channels,
                    );
                    let cp_tables = BTreeSet::from([
                        "custom_panels".to_string(),
                        "custom_panel_revisions".to_string(),
                    ]);
                    trigger_reactive_tables_changed(Some(&cp_tables), mounted, shared, rt, channels);
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: format!("Rolled back custom.{slug} to v{version}"),
                    });
                }
                Err(err) => {
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: err,
                    });
                }
            }
        }
        Effect::CustomPanelDelete { slug, .. } => {
            let res = CustomPanelsDb::open(&shared.db_path)
                .and_then(|db| db.delete_panel(&slug));
            match res {
                Ok(_) => {
                    let to_remove: Vec<u64> = mounted
                        .iter()
                        .filter_map(|(&pid, inst)| {
                            (!inst.spec.transient && inst.spec.slug == slug).then_some(pid)
                        })
                        .collect();
                    for pid in to_remove {
                        if let Some(mut inst) = mounted.remove(&pid) {
                            inst.close(shared);
                            shared.push(CustomPanelEvent::Unmounted { panel_id: pid });
                        }
                    }
                    shared.emit_hydration();
                    shared.push(CustomPanelEvent::CloseSlug { slug: slug.clone() });
                    let cp_tables = BTreeSet::from([
                        "custom_panels".to_string(),
                        "custom_panel_revisions".to_string(),
                        "custom_panel_kv".to_string(),
                    ]);
                    trigger_reactive_tables_changed(Some(&cp_tables), mounted, shared, rt, channels);
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: format!("Deleted custom.{slug}"),
                    });
                }
                Err(err) => {
                    shared.push(CustomPanelEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: err,
                    });
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn reload_mounted_slug(
    slug: &str,
    transient: bool,
    mounted: &mut HashMap<u64, MountedInstance>,
    transient_defs: &HashMap<String, TransientEntry>,
    next_generation: &mut u64,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let matching: Vec<u64> = mounted
        .iter()
        .filter_map(|(&pid, inst)| {
            (inst.spec.transient == transient && inst.spec.slug == slug).then_some(pid)
        })
        .collect();
    let mut any_kv = false;
    for pid in matching {
        if let Some(inst) = mounted.get_mut(&pid)
            && mount_or_reload_instance(
                inst,
                transient_defs,
                next_generation,
                ai_rates,
                shared,
                rt,
                channels,
            )
        {
            any_kv = true;
        }
    }
    if any_kv {
        let kv_set = BTreeSet::from(["custom_panel_kv".to_string()]);
        trigger_reactive_tables_changed(Some(&kv_set), mounted, shared, rt, channels);
    }
}

/// Atomically mounts or hot-reloads one panel instance (persistent SQLite OR in-memory transient).
///
/// If compiling, `init()`, or initial `render()` fails during hot-reload, the previous VM and
/// `last_good_snapshot` stay alive and the error is attached cleanly to the snapshot banner (and
/// persisted to `custom_panels.last_error` for persistent panels only).
/// Returns `true` if `kv.set`/`kv.delete` mutated persistent SQLite KV during mount.
#[allow(clippy::too_many_arguments)]
fn mount_or_reload_instance(
    inst: &mut MountedInstance,
    transient_defs: &HashMap<String, TransientEntry>,
    next_generation: &mut u64,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) -> bool {
    let (title, version, default_width, capabilities, code_js, transient_kv) = if inst.spec.transient
    {
        let Some(entry) = transient_defs.get(&inst.spec.slug) else {
            // Do not push an error snapshot when an expired transient panel is opened; `ShellState`
            // already renders a clean "Transient panel expired" callout without a snapshot.
            return false;
        };
        (
            entry.spec.title.clone(),
            entry.version,
            entry.spec.default_width,
            entry.spec.capabilities.clone(),
            entry.spec.code_js.clone(),
            Some(Arc::clone(&entry.kv)),
        )
    } else {
        let loaded = CustomPanelsDb::open(&shared.db_path)
            .and_then(|db| db.get_panel(&inst.spec.slug));
        let (summary, code_js) = match loaded {
            Ok(Some((s, code))) => (s, code),
            Ok(None) => {
                publish_runtime_error(
                    inst,
                    format!(
                        "Custom panel 'custom.{}' not found in superapp.db",
                        inst.spec.slug
                    ),
                    shared,
                );
                return false;
            }
            Err(err) => {
                publish_runtime_error(inst, err, shared);
                return false;
            }
        };

        if !summary.enabled {
            inst.close(shared);
            shared.push(CustomPanelEvent::Unmounted {
                panel_id: inst.spec.panel_id,
            });
            return false;
        }
        (
            summary.title,
            summary.version,
            summary.default_width,
            summary.capabilities,
            code_js,
            None,
        )
    };

    let generation = *next_generation;
    *next_generation += 1;

    let cfg = VmHostConfig {
        panel_id: inst.spec.panel_id,
        slug: inst.spec.slug.clone(),
        arg: inst.spec.arg.clone(),
        version,
        title: title.clone(),
        default_width,
        capabilities: capabilities.clone(),
        db_path: shared.db_path.clone(),
        transient_kv,
        viewport: inst.spec.viewport.clone(),
        allow_exec: shared.allow_exec,
        checking: false,
        shutdown_flag: Arc::clone(&shared.shutdown),
        before_sql_hook: shared.before_sql_hook.clone(),
    };

    let (new_vm, init_turn) = match QuickJsPanelVm::mount(cfg, &code_js, generation) {
        Ok(pair) => pair,
        Err(err) => {
            if !shared.shutdown.load(Ordering::Acquire) {
                if !inst.spec.transient {
                    record_db_error(&shared.db_path, &inst.spec.slug, Some(&err));
                    shared.emit_hydration();
                }
                publish_runtime_error(inst, format!("Reload failed: {err}"), shared);
            }
            return false;
        }
    };

    let (decoded, render_turn) = match new_vm.render_snapshot() {
        Ok(pair) => pair,
        Err(err) => {
            new_vm.close();
            if !shared.shutdown.load(Ordering::Acquire) {
                if !inst.spec.transient {
                    record_db_error(&shared.db_path, &inst.spec.slug, Some(&err));
                    shared.emit_hydration();
                }
                publish_runtime_error(inst, format!("Render failed: {err}"), shared);
            }
            return false;
        }
    };

    // Atomic swap: retire old VM + timers + reactive subs + AI runs ONLY after new VM succeeded!
    inst.close(shared);
    inst.title = title;
    inst.capabilities = capabilities;
    inst.vm = Some(new_vm);
    inst.generation = generation;
    inst.last_good_snapshot = Some(decoded.snapshot.clone());

    if !inst.spec.transient {
        record_db_error(&shared.db_path, &inst.spec.slug, None);
    }
    shared.push(CustomPanelEvent::Snapshot(decoded.snapshot));

    // Process async ops / navs queued during init() and initial render().
    let kv_mutated = init_turn.kv_mutated || render_turn.kv_mutated;
    let mut combined = init_turn;
    combined.dirty = false; // We just rendered above.
    combined.async_ops.extend(render_turn.async_ops);
    combined.navs.extend(render_turn.navs);
    combined.warnings.extend(render_turn.warnings);
    process_turn_output(inst, combined, ai_rates, shared, rt, channels);
    kv_mutated
}

fn render_and_publish(
    inst: &mut MountedInstance,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) -> bool {
    let Some(ref vm) = inst.vm else {
        return false;
    };
    match vm.render_snapshot() {
        Ok((decoded, render_turn)) => {
            let kv_mutated = render_turn.kv_mutated;
            inst.last_good_snapshot = Some(decoded.snapshot.clone());
            shared.push(CustomPanelEvent::Snapshot(decoded.snapshot));
            if !render_turn.async_ops.is_empty() || !render_turn.navs.is_empty() {
                let mut follow = render_turn;
                follow.dirty = false;
                process_turn_output(inst, follow, ai_rates, shared, rt, channels);
            }
            kv_mutated
        }
        Err(err) => {
            if !shared.shutdown.load(Ordering::Acquire) {
                if !inst.spec.transient {
                    record_db_error(&shared.db_path, &inst.spec.slug, Some(&err));
                }
                publish_runtime_error(inst, format!("Render error: {err}"), shared);
            }
            false
        }
    }
}

fn process_turn_output(
    inst: &mut MountedInstance,
    turn: VmTurnOutput,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    for nav in turn.navs {
        shared.push(CustomPanelEvent::PanelNav {
            panel_id: inst.spec.panel_id,
            kind: nav.kind,
            arg: nav.arg,
            label: nav.label,
            placement: nav.placement,
        });
    }

    // Reconcile reactive SQL ops atomically within a turn:
    // 1. Cancel out any `SqlSubscribe` / `SqlUpdateSubscription` / `SqlRefresh` whose `sub_id`
    //    is subsequently unsubscribed in the same turn (e.g. cap enforcement at end of `render()`).
    // 2. Process all remaining `SqlUnsubscribe` ops BEFORE `SqlSubscribe` ops so replacing up to
    //    all 16 `cx.sql.use()` queries in one render pass never hits the 16-subscription cap.
    let mut last_unsub_idx: HashMap<u64, usize> = HashMap::new();
    for (idx, op) in turn.async_ops.iter().enumerate() {
        if let AsyncHostOp::SqlUnsubscribe { sub_id } = op {
            last_unsub_idx.insert(*sub_id, idx);
        }
    }
    let mut sql_unsubs = Vec::new();
    let mut other_ops = Vec::with_capacity(turn.async_ops.len());
    for (idx, op) in turn.async_ops.into_iter().enumerate() {
        match &op {
            AsyncHostOp::SqlUnsubscribe { .. } => sql_unsubs.push(op),
            AsyncHostOp::SqlSubscribe { sub_id, .. }
            | AsyncHostOp::SqlUpdateSubscription { sub_id, .. }
            | AsyncHostOp::SqlRefresh { sub_id }
                if last_unsub_idx.get(sub_id).is_some_and(|&u_idx| u_idx > idx) =>
            {
                // Net-zero within the same turn: closed before leaving this turn.
            }
            _ => other_ops.push(op),
        }
    }
    for op in sql_unsubs.into_iter().chain(other_ops) {
        dispatch_async_op(inst, op, ai_rates, shared, rt, channels);
    }

    if turn.dirty {
        render_and_publish(inst, ai_rates, shared, rt, channels);
    }
}

fn trigger_reactive_tables_changed(
    changed_tables: Option<&BTreeSet<String>>,
    mounted: &mut HashMap<u64, MountedInstance>,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    trigger_reactive_tables_changed_with_dv(changed_tables, None, false, mounted, shared, rt, channels);
}

fn trigger_reactive_tables_changed_with_dv(
    changed_tables: Option<&BTreeSet<String>>,
    eval_dv: Option<i64>,
    skip_if_already_at_dv: bool,
    mounted: &mut HashMap<u64, MountedInstance>,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    for inst in mounted.values_mut() {
        let matching_subs: Vec<u64> = inst
            .reactive_subs
            .iter()
            .filter_map(|(&sub_id, sub)| {
                if !sub.matches_tables(changed_tables) {
                    return None;
                }
                if skip_if_already_at_dv && eval_dv.is_some() && sub.last_eval_dv == eval_dv {
                    return None;
                }
                Some(sub_id)
            })
            .collect();
        for sub_id in matching_subs {
            schedule_reactive_eval(inst, sub_id, false, false, eval_dv, shared, rt, channels);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn schedule_reactive_eval(
    inst: &mut MountedInstance,
    sub_id: u64,
    immediate: bool,
    is_initial_fire: bool,
    eval_dv: Option<i64>,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let panel_id = inst.spec.panel_id;
    let generation = inst.generation;
    let Some(sub) = inst.reactive_subs.get_mut(&sub_id) else {
        return;
    };
    if sub.eval_in_flight {
        sub.re_eval_requested = true;
        if eval_dv.is_some() {
            sub.pending_eval_dv = eval_dv;
        }
        return;
    }
    sub.eval_seq = sub.eval_seq.wrapping_add(1);
    let eval_seq = sub.eval_seq;
    sub.eval_in_flight = true;
    sub.re_eval_requested = false;
    sub.pending_eval_dv = None;
    let sql = sub.sql.clone();
    let params = sub.params.clone();
    let debounce_ms = if immediate { 0 } else { sub.debounce_ms };

    let shared_c = Arc::clone(shared);
    let tx = channels.ctrl_tx.clone();
    let mut idle_guard = PendingIdle::new(Arc::clone(&shared_c));
    let handle = rt.spawn(async move {
        if debounce_ms > 0 {
            tokio::time::sleep(Duration::from_millis(debounce_ms)).await;
        }
        if shared_c.shutdown.load(Ordering::Acquire) {
            return;
        }
        let db_path = shared_c.db_path.clone();
        // Use read-only write fences (never debounced Notes flush hooks) during background reactive
        // re-evaluation so live queries on `notes` never force premature saves mid-typing.
        let read_fence = shared_c.before_sql_read_fence.clone();
        let eval_res = tokio::task::spawn_blocking(move || {
            read_fence.run()?;
            run_sql_query_with_deps(&db_path, &sql, &params)
        })
        .await
        .map_err(|e| format!("reactive SQL worker panicked: {e}"))
        .and_then(|r| r);

        if tx
            .send(WorkerMsg::ReactiveSqlEvalDone {
                panel_id,
                generation,
                sub_id,
                eval_seq,
                eval_dv,
                is_initial_fire,
                result: eval_res,
            })
            .is_ok()
        {
            idle_guard.disarm();
        }
    });
    sub.eval_handle = Some(handle);
}

#[allow(clippy::too_many_arguments)]
fn dispatch_async_op(
    inst: &mut MountedInstance,
    op: AsyncHostOp,
    ai_rates: &mut AiRateTracker,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let panel_id = inst.spec.panel_id;
    let generation = inst.generation;
    let slug = inst.spec.slug.clone();

    match op {
        AsyncHostOp::SqlSubscribe {
            sub_id,
            sql,
            params,
            tables,
            initial_hash,
            initial_error,
            debounce_ms,
            mode,
            fire_immediately,
        } => {
            if !inst.reactive_subs.contains_key(&sub_id)
                && inst.reactive_subs.len() >= MAX_REACTIVE_SUBS_PER_INSTANCE
            {
                let msg = format!(
                    "Max {MAX_REACTIVE_SUBS_PER_INSTANCE} active reactive SQL queries per panel instance exceeded"
                );
                if let Some(ref vm) = inst.vm {
                    match vm.deliver_sql_update(sub_id, false, &msg, false) {
                        Ok(turn) => {
                            process_turn_output(inst, turn, ai_rates, shared, rt, channels);
                        }
                        Err(err) => publish_runtime_error(inst, err, shared),
                    }
                }
                return;
            }
            if let Some(mut old) = inst.reactive_subs.remove(&sub_id) {
                old.cancel_eval();
            }
            inst.reactive_subs.insert(
                sub_id,
                ReactiveSqlSub {
                    sql,
                    params,
                    tables,
                    last_hash: initial_hash,
                    last_error: initial_error,
                    last_eval_dv: None,
                    pending_eval_dv: None,
                    debounce_ms: debounce_ms.clamp(MIN_REACTIVE_DEBOUNCE_MS, MAX_REACTIVE_DEBOUNCE_MS),
                    eval_seq: 0,
                    eval_in_flight: false,
                    re_eval_requested: false,
                    eval_handle: None,
                    fire_timestamps: VecDeque::new(),
                },
            );
            if fire_immediately && mode == ReactiveSqlMode::WatchCallback {
                schedule_reactive_eval(inst, sub_id, true, true, None, shared, rt, channels);
            }
        }
        AsyncHostOp::SqlUpdateSubscription {
            sub_id,
            sql,
            params,
            tables,
            initial_hash,
            initial_error,
        } => {
            if let Some(sub) = inst.reactive_subs.get_mut(&sub_id) {
                sub.cancel_eval();
                sub.eval_seq = sub.eval_seq.wrapping_add(1);
                sub.sql = sql;
                sub.params = params;
                sub.tables = tables;
                sub.last_hash = initial_hash;
                sub.last_error = initial_error;
                sub.last_eval_dv = None;
                sub.pending_eval_dv = None;
            }
        }
        AsyncHostOp::SqlUnsubscribe { sub_id } => {
            if let Some(mut sub) = inst.reactive_subs.remove(&sub_id) {
                sub.cancel_eval();
            }
        }
        AsyncHostOp::SqlRefresh { sub_id } => {
            schedule_reactive_eval(inst, sub_id, true, false, None, shared, rt, channels);
        }
        AsyncHostOp::ScheduleTimer {
            timer_id,
            interval_ms,
            repeating,
        } => {
            if !inst.timer_handles.contains_key(&timer_id)
                && inst.timer_handles.len() >= MAX_TIMERS_PER_INSTANCE
            {
                return;
            }
            if let Some(prev) = inst.timer_handles.remove(&timer_id) {
                prev.abort();
            }
            inst.one_shot_timers.remove(&timer_id);
            let clamped_ms = if repeating {
                interval_ms.clamp(MIN_REPEATING_TIMER_MS, MAX_TIMER_MS)
            } else {
                interval_ms.clamp(MIN_ONESHOT_TIMER_MS, MAX_TIMER_MS)
            };
            let tx = channels.timer_tx.clone();
            let shutdown = Arc::clone(&shared.shutdown);
            let pending = Arc::new(AtomicBool::new(false));
            let handle = rt.spawn(async move {
                if repeating {
                    let mut interval = tokio::time::interval(Duration::from_millis(clamped_ms));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    interval.tick().await; // skip immediate tick
                    loop {
                        interval.tick().await;
                        if shutdown.load(Ordering::Acquire) {
                            break;
                        }
                        // Coalesce: at most ONE pending tick per timer in flight so slow JS
                        // callbacks can never accumulate an unbounded backlog.
                        if pending.swap(true, Ordering::AcqRel) {
                            continue;
                        }
                        if tx
                            .send(TimerTick {
                                panel_id,
                                generation,
                                timer_id,
                                pending: Arc::clone(&pending),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(clamped_ms)).await;
                    if shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    pending.store(true, Ordering::Release);
                    let _ = tx.send(TimerTick {
                        panel_id,
                        generation,
                        timer_id,
                        pending,
                    });
                }
            });
            inst.timer_handles.insert(timer_id, handle);
            if !repeating {
                inst.one_shot_timers.insert(timer_id);
            }
        }
        AsyncHostOp::CancelTimer { timer_id } => {
            inst.one_shot_timers.remove(&timer_id);
            if let Some(h) = inst.timer_handles.remove(&timer_id) {
                h.abort();
            }
        }
        AsyncHostOp::Fetch { req_id, args_json } => {
            let shared_c = Arc::clone(shared);
            let tx = channels.ctrl_tx.clone();
            let mut idle_guard = PendingIdle::new(Arc::clone(&shared_c));
            let handle = rt.spawn(async move {
                let parsed: Result<FetchRequest, String> =
                    serde_json::from_str(&args_json).map_err(|e| format!("invalid fetch args: {e}"));
                let (ok, out_json, detail) = match parsed {
                    Ok(req) => {
                        let url_summary = req.url.clone();
                        match run_fetch(&shared_c.http, req).await {
                            Ok(res) => {
                                let d = format!("{} → HTTP {}", url_summary, res.status);
                                (
                                    true,
                                    serde_json::to_string(&res).unwrap_or_else(|_| "{}".into()),
                                    d,
                                )
                            }
                            Err(err) => (false, err.clone(), format!("{url_summary} · {err}")),
                        }
                    }
                    Err(err) => (false, err.clone(), err),
                };
                shared_c.push(CustomPanelEvent::Audit {
                    slug,
                    op: "fetch".into(),
                    detail,
                    ok,
                });
                if tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok,
                        result_json: out_json,
                    })
                    .is_ok()
                {
                    idle_guard.disarm();
                }
            });
            inst.async_handles.insert(req_id, handle);
        }
        AsyncHostOp::Exec { req_id, args_json } => {
            if inst.exec_in_flight.len() >= MAX_CONCURRENT_EXEC_PER_INSTANCE {
                let err_msg = format!(
                    "Max {MAX_CONCURRENT_EXEC_PER_INSTANCE} concurrent exec() processes per panel exceeded"
                );
                shared.idle.inc();
                if channels
                    .ctrl_tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok: false,
                        result_json: err_msg,
                    })
                    .is_err()
                {
                    shared.idle.dec();
                }
                return;
            }
            let shared_c = Arc::clone(shared);
            let tx = channels.ctrl_tx.clone();
            let mut idle_guard = PendingIdle::new(Arc::clone(&shared_c));
            let handle = rt.spawn(async move {
                let parsed: Result<ExecRequest, String> =
                    serde_json::from_str(&args_json).map_err(|e| format!("invalid exec args: {e}"));
                let (ok, out_json, detail) = match parsed {
                    Ok(req) => {
                        let summary = format!("{} {}", req.program, req.args.join(" "));
                        match run_exec(req, shared_c.allow_exec).await {
                            Ok(res) => {
                                let d = format!("{} (exit {})", summary.trim(), res.code);
                                (
                                    true,
                                    serde_json::to_string(&res).unwrap_or_else(|_| "{}".into()),
                                    d,
                                )
                            }
                            Err(err) => (false, err.clone(), format!("{} · {err}", summary.trim())),
                        }
                    }
                    Err(err) => (false, err.clone(), err),
                };
                shared_c.push(CustomPanelEvent::Audit {
                    slug,
                    op: "exec".into(),
                    detail,
                    ok,
                });
                if tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok,
                        result_json: out_json,
                    })
                    .is_ok()
                {
                    idle_guard.disarm();
                }
            });
            inst.exec_in_flight.insert(req_id);
            inst.async_handles.insert(req_id, handle);
        }
        AsyncHostOp::ActionCall {
            req_id,
            action_name,
            input_json,
        } => {
            let shared_c = Arc::clone(shared);
            let tx = channels.ctrl_tx.clone();
            let core_req_id = shared_c.next_core_req_id.fetch_add(1, Ordering::Relaxed);
            let (reply_tx, reply_rx) = oneshot::channel::<(bool, String)>();
            shared_c
                .core_action_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(core_req_id, reply_tx);
            let mut idle_guard = PendingIdle::new(Arc::clone(&shared_c));
            shared_c.push(CustomPanelEvent::ExecuteCoreAction {
                request_id: core_req_id,
                panel_id,
                action_name: action_name.clone(),
                input_json,
            });
            let handle = rt.spawn(async move {
                let (ok, result_json) =
                    match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(_)) => (false, "UI shell dropped action reply".into()),
                        Err(_) => {
                            shared_c
                                .core_action_waiters
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&core_req_id);
                            (false, "Timed out waiting for UI shell action".into())
                        }
                    };
                shared_c.push(CustomPanelEvent::Audit {
                    slug,
                    op: format!("action:{action_name}"),
                    detail: if ok {
                        "ok".into()
                    } else {
                        result_json.chars().take(120).collect()
                    },
                    ok,
                });
                if tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok,
                        result_json,
                    })
                    .is_ok()
                {
                    idle_guard.disarm();
                }
            });
            inst.async_handles.insert(req_id, handle);
        }
        AsyncHostOp::AiAsk {
            req_id,
            request,
            from_user_gesture,
        } => {
            if inst.ai_in_flight.len() >= MAX_CONCURRENT_AI_PER_INSTANCE {
                let err_json = serde_json::json!({
                    "code": "rate_limited",
                    "message": format!("Max {MAX_CONCURRENT_AI_PER_INSTANCE} concurrent ai.ask() calls per panel exceeded")
                })
                .to_string();
                shared.idle.inc();
                if channels
                    .ctrl_tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok: false,
                        result_json: err_json,
                    })
                    .is_err()
                {
                    shared.idle.dec();
                }
                return;
            }
            if let Err(rate_err) = ai_rates.check_and_record(&slug, from_user_gesture) {
                let err_json = serde_json::json!({
                    "code": "rate_limited",
                    "message": rate_err
                })
                .to_string();
                shared.push(CustomPanelEvent::Audit {
                    slug,
                    op: "ai.ask".into(),
                    detail: rate_err,
                    ok: false,
                });
                shared.idle.inc();
                if channels
                    .ctrl_tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok: false,
                        result_json: err_json,
                    })
                    .is_err()
                {
                    shared.idle.dec();
                }
                return;
            }

            let shared_c = Arc::clone(shared);
            let tx = channels.ctrl_tx.clone();
            let ai_req_id = shared_c.next_ai_req_id.fetch_add(1, Ordering::Relaxed);
            let (reply_tx, reply_rx) = oneshot::channel::<(CustomPanelAiOutcome, PendingIdle)>();
            shared_c
                .ai_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(ai_req_id, reply_tx);

            let prompt_summary: String = request.prompt.chars().take(80).collect();
            shared_c.push(CustomPanelEvent::RunAi {
                request_id: ai_req_id,
                panel_id,
                generation,
                slug: slug.clone(),
                title: inst.title.clone(),
                transient: inst.spec.transient,
                capabilities: inst.capabilities.clone(),
                from_user_gesture,
                request,
            });

            // Intentionally do NOT hold `PendingIdle` while awaiting external `AgentEngine` /
            // interactive user approval; `resolve_ai_request` transfers an RAII `PendingIdle`
            // token inside the oneshot payload so both normal resolution AND task aborts balance
            // the idle counter cleanly with zero leaks.
            let handle = rt.spawn(async move {
                let (outcome, mut idle_guard) = match reply_rx.await {
                    Ok(pair) => pair,
                    Err(_) => (
                        CustomPanelAiOutcome::err(
                            "cancelled",
                            "AI request was cancelled before completion",
                        ),
                        PendingIdle::new(Arc::clone(&shared_c)),
                    ),
                };
                let (ok, result_json, detail) = if outcome.ok {
                    let data_val: serde_json::Value = outcome
                        .data_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or(serde_json::Value::Null);
                    let js_payload = serde_json::json!({
                        "text": outcome.text,
                        "data": data_val,
                        "model": outcome.model,
                        "chatId": outcome.chat_id,
                        "runId": outcome.run_id,
                        "runLink": outcome.run_link,
                        "toolCalls": outcome.tool_calls,
                        "usage": {
                            "inputTokens": outcome.usage.input_tokens,
                            "outputTokens": outcome.usage.output_tokens,
                            "cacheReadTokens": outcome.usage.cache_read_tokens,
                        },
                    });
                    (
                        true,
                        js_payload.to_string(),
                        format!(
                            "{} · {} ({} tools)",
                            outcome.model, prompt_summary, outcome.tool_calls
                        ),
                    )
                } else {
                    let code = outcome.error_code.unwrap_or_else(|| "ai_error".into());
                    let msg = outcome
                        .error_message
                        .unwrap_or_else(|| "AI request failed".into());
                    let err_payload = serde_json::json!({
                        "code": code,
                        "message": msg,
                    });
                    (false, err_payload.to_string(), format!("{prompt_summary} · {msg}"))
                };

                shared_c.push(CustomPanelEvent::Audit {
                    slug,
                    op: "ai.ask".into(),
                    detail,
                    ok,
                });
                if tx
                    .send(WorkerMsg::AsyncComplete {
                        panel_id,
                        generation,
                        req_id,
                        ok,
                        result_json,
                    })
                    .is_ok()
                {
                    idle_guard.disarm();
                }
            });
            inst.ai_in_flight.insert(req_id, ai_req_id);
            inst.async_handles.insert(req_id, handle);
        }
    }
}

fn publish_runtime_error(inst: &mut MountedInstance, err: String, shared: &Arc<SharedEngine>) {
    let snap = if let Some(mut good) = inst.last_good_snapshot.clone() {
        good.error = Some(err);
        good
    } else {
        CustomPanelSnapshot {
            panel_id: inst.spec.panel_id,
            slug: inst.spec.slug.clone(),
            arg: inst.spec.arg.clone(),
            generation: inst.generation,
            version: 0,
            title: format!("custom.{}", inst.spec.slug),
            about: format!("Error in custom.{}", inst.spec.slug),
            width_units: inst.spec.viewport.width_units,
            bricks: vec![],
            actions: vec![],
            sql_queries: vec![],
            error: Some(err),
        }
    };
    shared.push(CustomPanelEvent::Snapshot(snap));
}

fn record_db_error(db_path: &Path, slug: &str, err: Option<&str>) {
    if let Ok(db) = CustomPanelsDb::open(db_path) {
        let _ = db.set_last_error(slug, err);
    }
}
