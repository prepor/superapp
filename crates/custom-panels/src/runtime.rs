//! Background `CustomPanelEngine` runtime:
//! - Dedicated single-threaded QuickJS-NG worker owning all mounted [`QuickJsPanelVm`] instances
//! - Shared Tokio runtime executing async `fetch`, `exec`, `actions.call`, and scoped timers
//! - Atomic hot-reload: broken updates preserve the last good [`CustomPanelSnapshot`] and surface
//!   the error cleanly (mirroring `herdr-app`)
//! - Lock-free wakeup callback (`on_wake`) + event drain mirroring `MailEngine` & `AgentEngine`
//! - Deterministic `wait_idle()` and `shutdown()` under `test-harness` / tests.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
#[cfg(any(test, feature = "test-harness"))]
use std::time::Instant;

use superapp_core::{
    CustomPanelMountSpec, CustomPanelSnapshot, CustomPanelsHydration, Effect,
    TransientCustomPanelSpec,
};
use superapp_storage::ensure_unified_db;
use tokio::sync::{mpsc, oneshot};

use crate::db::CustomPanelsDb;
use crate::engine::{AsyncHostOp, BeforeSqlHook, QuickJsPanelVm, VmHostConfig, VmTurnOutput};
use crate::host::{ExecRequest, FetchRequest, run_exec, run_fetch};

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
const MIN_ONESHOT_TIMER_MS: u64 = 50;
const MIN_REPEATING_TIMER_MS: u64 = 500;
const MAX_TIMER_MS: u64 = 3_600_000;

struct TransientEntry {
    spec: TransientCustomPanelSpec,
    version: i64,
    seq: u64,
    kv: Arc<Mutex<HashMap<String, String>>>,
}

const MAX_TRANSIENT_DEFS: usize = 64;

struct MountedInstance {
    spec: CustomPanelMountSpec,
    vm: Option<QuickJsPanelVm>,
    last_good_snapshot: Option<CustomPanelSnapshot>,
    generation: u64,
    timer_handles: HashMap<u64, tokio::task::JoinHandle<()>>,
    one_shot_timers: HashSet<u64>,
    async_handles: HashMap<u64, tokio::task::JoinHandle<()>>,
    exec_in_flight: HashSet<u64>,
}

impl MountedInstance {
    fn cancel_timers(&mut self) {
        for (_, h) in self.timer_handles.drain() {
            h.abort();
        }
        self.one_shot_timers.clear();
    }

    fn cancel_async_tasks(&mut self) {
        for (_, h) in self.async_handles.drain() {
            h.abort();
        }
        self.exec_in_flight.clear();
    }

    fn close(&mut self) {
        self.cancel_timers();
        self.cancel_async_tasks();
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
    idle: IdleTracker,
    http: reqwest::Client,
    /// Out-of-band shutdown flag checked at the top of every worker iteration AND inside
    /// QuickJS's bytecode interrupt handler so `shutdown()` / `Cmd+Q` never stalls behind queues.
    shutdown: Arc<AtomicBool>,
    /// Shared hooks invoked synchronously right before every `superapp.sql(...)` query.
    before_sql_hook: BeforeSqlHook,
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
            idle: IdleTracker::new(),
            http,
            shutdown: Arc::new(AtomicBool::new(false)),
            before_sql_hook: BeforeSqlHook::default(),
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
    /// (e.g. `RssEngine::after_local_writes_blocking`).
    pub fn set_before_sql_read_fence(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.shared.before_sql_hook.push(Arc::new(move || {
            hook();
            Ok(())
        }));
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

    enum NextWork {
        Ctrl(WorkerMsg),
        Timer(TimerTick),
        Closed,
    }

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            for (_, mut inst) in mounted.drain() {
                inst.close();
            }
            break;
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
                }
            })
        };

        if shared.shutdown.load(Ordering::Acquire) {
            for (_, mut inst) in mounted.drain() {
                inst.close();
            }
            break;
        }

        match next {
            NextWork::Closed | NextWork::Ctrl(WorkerMsg::Shutdown) => {
                for (_, mut inst) in mounted.drain() {
                    inst.close();
                }
                break;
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
                        inst.close();
                        shared.push(CustomPanelEvent::Unmounted { panel_id: id });
                    }
                }

                // Mount new panels or update viewport/re-mount changed slug/transient/arg.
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
                            prev.close();
                        }
                        let mut inst = MountedInstance {
                            spec,
                            vm: None,
                            last_good_snapshot: None,
                            generation: 0,
                            timer_handles: HashMap::new(),
                            one_shot_timers: HashSet::new(),
                            async_handles: HashMap::new(),
                            exec_in_flight: HashSet::new(),
                        };
                        mount_or_reload_instance(
                            &mut inst,
                            &transient_defs,
                            &mut next_generation,
                            &shared,
                            &rt,
                            &channels,
                        );
                        mounted.insert(panel_id, inst);
                    } else if let Some(existing) = mounted.get_mut(&panel_id)
                        && existing.spec.viewport != spec.viewport
                    {
                        existing.spec.viewport = spec.viewport.clone();
                        let changed = existing
                            .vm
                            .as_ref()
                            .is_some_and(|vm| vm.set_viewport(spec.viewport));
                        if changed {
                            render_and_publish(existing, &shared, &rt, &channels);
                        }
                    }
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
                            inst.close();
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
                        &shared,
                        &rt,
                        &channels,
                    );
                }
                shared.idle.dec();
            }
            NextWork::Ctrl(WorkerMsg::DispatchEffect { effect_id, effect }) => {
                handle_effect(
                    effect_id,
                    effect,
                    &mut mounted,
                    &transient_defs,
                    &mut next_generation,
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
                if let Some(inst) = mounted.get_mut(&panel_id)
                    && inst.generation == generation
                {
                    inst.async_handles.remove(&req_id);
                    inst.exec_in_flight.remove(&req_id);
                    if let Some(ref vm) = inst.vm {
                        match vm.resolve_async(req_id, ok, &result_json) {
                            Ok(turn) => process_turn_output(inst, turn, &shared, &rt, &channels),
                            Err(err) => publish_runtime_error(inst, err, &shared),
                        }
                    }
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
                if let Some(inst) = mounted.get_mut(&panel_id)
                    && inst.generation == generation
                {
                    if inst.one_shot_timers.remove(&timer_id) {
                        inst.timer_handles.remove(&timer_id);
                    }
                    if let Some(ref vm) = inst.vm {
                        match vm.fire_timer(timer_id) {
                            Ok(turn) => process_turn_output(inst, turn, &shared, &rt, &channels),
                            Err(err) => publish_runtime_error(inst, err, &shared),
                        }
                    }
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
            if let Some(inst) = mounted.get_mut(&panel_id)
                && inst.spec.slug == slug
                && generation != 0
                && inst.generation == generation
                && let Some(ref vm) = inst.vm
            {
                match vm.dispatch_callback(callback_id, &payload_json) {
                    Ok(turn) => process_turn_output(inst, turn, shared, rt, channels),
                    Err(err) => publish_runtime_error(inst, err, shared),
                }
            }
        }
        Effect::CustomPanelReload { slug, transient } => {
            reload_mounted_slug(
                &slug,
                transient,
                mounted,
                transient_defs,
                next_generation,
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
                            inst.close();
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
                            shared,
                            rt,
                            channels,
                        );
                    }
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
                        shared,
                        rt,
                        channels,
                    );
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
                            inst.close();
                            shared.push(CustomPanelEvent::Unmounted { panel_id: pid });
                        }
                    }
                    shared.emit_hydration();
                    shared.push(CustomPanelEvent::CloseSlug { slug: slug.clone() });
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
    for pid in matching {
        if let Some(inst) = mounted.get_mut(&pid) {
            mount_or_reload_instance(
                inst,
                transient_defs,
                next_generation,
                shared,
                rt,
                channels,
            );
        }
    }
}

/// Atomically mounts or hot-reloads one panel instance (persistent SQLite OR in-memory transient).
///
/// If compiling, `init()`, or initial `render()` fails during hot-reload, the previous VM and
/// `last_good_snapshot` stay alive and the error is attached cleanly to the snapshot banner (and
/// persisted to `custom_panels.last_error` for persistent panels only).
fn mount_or_reload_instance(
    inst: &mut MountedInstance,
    transient_defs: &HashMap<String, TransientEntry>,
    next_generation: &mut u64,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let (title, version, default_width, capabilities, code_js, transient_kv) = if inst.spec.transient
    {
        let Some(entry) = transient_defs.get(&inst.spec.slug) else {
            // Do not push an error snapshot when an expired transient panel is opened; `ShellState`
            // already renders a clean "Transient panel expired" callout without a snapshot.
            return;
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
                return;
            }
            Err(err) => {
                publish_runtime_error(inst, err, shared);
                return;
            }
        };

        if !summary.enabled {
            inst.close();
            shared.push(CustomPanelEvent::Unmounted {
                panel_id: inst.spec.panel_id,
            });
            return;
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
        title,
        default_width,
        capabilities,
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
            return;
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
            return;
        }
    };

    // Atomic swap: retire old VM + timers ONLY after new VM compiled, initialized, and rendered!
    inst.close();
    inst.vm = Some(new_vm);
    inst.generation = generation;
    inst.last_good_snapshot = Some(decoded.snapshot.clone());

    if !inst.spec.transient {
        record_db_error(&shared.db_path, &inst.spec.slug, None);
    }
    shared.push(CustomPanelEvent::Snapshot(decoded.snapshot));

    // Process async ops / navs queued during init() and initial render().
    let mut combined = init_turn;
    combined.dirty = false; // We just rendered above.
    combined.async_ops.extend(render_turn.async_ops);
    combined.navs.extend(render_turn.navs);
    combined.warnings.extend(render_turn.warnings);
    process_turn_output(inst, combined, shared, rt, channels);
}

fn render_and_publish(
    inst: &mut MountedInstance,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let Some(ref vm) = inst.vm else {
        return;
    };
    match vm.render_snapshot() {
        Ok((decoded, render_turn)) => {
            inst.last_good_snapshot = Some(decoded.snapshot.clone());
            shared.push(CustomPanelEvent::Snapshot(decoded.snapshot));
            if !render_turn.async_ops.is_empty() || !render_turn.navs.is_empty() {
                let mut follow = render_turn;
                follow.dirty = false;
                process_turn_output(inst, follow, shared, rt, channels);
            }
        }
        Err(err) => {
            if !shared.shutdown.load(Ordering::Acquire) {
                if !inst.spec.transient {
                    record_db_error(&shared.db_path, &inst.spec.slug, Some(&err));
                }
                publish_runtime_error(inst, format!("Render error: {err}"), shared);
            }
        }
    }
}

fn process_turn_output(
    inst: &mut MountedInstance,
    turn: VmTurnOutput,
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

    for op in turn.async_ops {
        dispatch_async_op(inst, op, shared, rt, channels);
    }

    if turn.dirty {
        render_and_publish(inst, shared, rt, channels);
    }
}

fn dispatch_async_op(
    inst: &mut MountedInstance,
    op: AsyncHostOp,
    shared: &Arc<SharedEngine>,
    rt: &tokio::runtime::Runtime,
    channels: &WorkerChannels,
) {
    let panel_id = inst.spec.panel_id;
    let generation = inst.generation;
    let slug = inst.spec.slug.clone();

    match op {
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
