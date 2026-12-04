//! Background `AgentEngine` runtime hosting Anthropic Messages SSE streaming, progressive
//! tool discovery (`tool_search_tool_regex` + automatic 4-tool fallback), read-only SQLite
//! tools, mail attachment reading, CoreShell action round-trips, and Allow/Refuse approval gates.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use superapp_core::{
    ActionGate, ActionLane, AgentCallStatus, AgentHydration, AgentRunStatus, AgentSendPill,
    AgentStreamTail, DEFAULT_AGENT_MODEL, Effect, agent_model_option, default_registry,
    wire_to_canonical_name,
};
use superapp_mail::CredentialStore;
use superapp_storage::{
    ReadOnlyQueryOpts, execute_readonly_sql, query::query_output_to_json, validate_json_schema,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::anthropic::{
    AnthropicError, DEFAULT_ANTHROPIC_BASE_URL, build_messages_for_request, stream_messages_turn,
    verify_api_key,
};
use crate::attachments::read_mail_attachment;
use crate::credentials::AgentCredentialStore;
use crate::db::{AgentDb, ApprovalMeta, StoredMediaRef};
use crate::prompt::{ToolWireMode, freeze_context_pill};

const MAX_TOOL_ROUNDS_PER_RUN: usize = 20;

#[derive(Clone, Debug)]
pub struct AgentEngineConfig {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub anthropic_base_url: String,
}

impl AgentEngineConfig {
    pub fn macos_default() -> Self {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library")
            .join("Application Support")
            .join("dev.superapp.v2");
        let cache = base.join("cache");
        Self {
            data_dir: base,
            cache_dir: cache,
            anthropic_base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
        }
    }

    pub fn android(data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cache_dir,
            anthropic_base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
        }
    }

    pub fn for_test(data_dir: PathBuf, cache_dir: PathBuf, anthropic_base_url: String) -> Self {
        Self {
            data_dir,
            cache_dir,
            anthropic_base_url,
        }
    }
}

/// Asynchronous events pushed by [`AgentEngine`] back to the Desktop or Android host shell.
#[derive(Clone, Debug)]
pub enum AgentEvent {
    Hydrated(AgentHydration),
    /// Emitted when sending in a blank `agent.session(new)` panel creates a persisted chat id,
    /// telling `ShellState` to re-key that panel from `new` -> `chat:<id>`.
    ChatCreated {
        panel_id: u64,
        chat_id: i64,
    },
    /// Throttled live streaming thinking/text delta while Claude is responding.
    StreamDelta {
        chat_id: i64,
        tail: AgentStreamTail,
    },
    /// Requests the host UI thread to execute a synchronous `CoreShell` action (`panels.*`,
    /// `mail.archive`, `mail.create_draft`, `mail.send_draft`, etc.) on `ShellState` and reply
    /// via `Effect::AgentCoreActionResult`.
    ExecuteCoreAction {
        chat_id: i64,
        run_id: i64,
        call_id: i64,
        action_name: String,
        input_json: String,
    },
    /// Emitted when an agent tool creates, updates, rolls back, toggles, or deletes a custom panel.
    CustomPanelsChanged {
        chat_id: i64,
        reload_slug: Option<String>,
        closed_slug: Option<String>,
        /// Optional `panels.open` JSON payload to open a newly created custom panel beside chat.
        open_panel_input_json: Option<String>,
    },
    /// Emitted when `custom_panels.open_transient` opens or updates an ephemeral in-memory panel.
    OpenTransientCustomPanel {
        chat_id: i64,
        spec: superapp_core::TransientCustomPanelSpec,
        open_panel_input_json: String,
    },
    EffectOutcome {
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    },
}

#[derive(Debug)]
enum EngineCmd {
    ExecuteEffect {
        effect_id: Option<u64>,
        effect: Effect,
    },
    SetOpenChats(Vec<i64>),
    Shutdown,
}

struct CoreActionReply {
    ok: bool,
    output_json: String,
    summary_label: String,
}

struct SharedState {
    db_path: PathBuf,
    attachments_dir: PathBuf,
    anthropic_base_url: String,
    creds: Arc<dyn AgentCredentialStore>,
    mail_creds: Option<Arc<dyn CredentialStore>>,
    events: Arc<Mutex<Vec<AgentEvent>>>,
    on_wake: Arc<dyn Fn() + Send + Sync>,
    open_chats: Mutex<HashSet<i64>>,
    settings_status: Mutex<Option<String>>,
    /// Cached API key configured flag + source label (refreshed only at startup & settings writes
    /// so `emit_hydration()` never triggers macOS Keychain IPC or Android JNI calls).
    cached_key_status: Mutex<(bool, String)>,
    cached_default_model: Mutex<String>,
    /// Enforces at most one live worker run per `chat_id` (`chat_id -> run_id`, `0` while reserving).
    active_runs: Mutex<HashMap<i64, i64>>,
    /// Reserves blank `agent.session(new)` panels while a new chat is freezing context pills /
    /// creating its DB row so duplicate sends from the same new composer cannot spawn two chats.
    pending_new_panels: Mutex<HashSet<u64>>,
    /// Per-chat cancellation senders (`chat_id -> watch::Sender<bool>`) registered BEFORE spawn
    /// so `Stop` or `Delete` arriving before the spawned task runs always cancels it.
    chat_cancels: Mutex<HashMap<i64, watch::Sender<bool>>>,
    /// Per-run cancellation senders (`run_id -> watch::Sender<bool>`).
    run_cancels: Mutex<HashMap<i64, watch::Sender<bool>>>,
    /// Pending `CoreShell` action replies (`call_id -> oneshot::Sender`).
    core_waiters: Mutex<HashMap<i64, oneshot::Sender<CoreActionReply>>>,
    /// Pending `AskApproval` user resolutions (`call_id -> oneshot::Sender<bool>`).
    approval_waiters: Mutex<HashMap<i64, oneshot::Sender<bool>>>,
    /// Remembers models whose API returned 400 rejecting `tool_search` so we don't pay a 400
    /// retry more than once per process.
    fallback_models: Mutex<HashSet<String>>,
    http: reqwest::Client,
}

/// RAII guard owning the single active run slot for a chat (or pending new-chat panel) AND
/// registering its cancellation channel synchronously BEFORE spawning any background task.
struct ChatRunGuard {
    shared: Arc<SharedState>,
    panel_id: Option<u64>,
    chat_id: Option<i64>,
    run_id: Option<i64>,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
}

impl ChatRunGuard {
    fn for_chat(shared: Arc<SharedState>, chat_id: i64, run_id: i64) -> Option<Self> {
        let mut active = shared.active_runs.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&chat_id) {
            return None;
        }
        active.insert(chat_id, run_id);
        drop(active);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        shared
            .chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id, cancel_tx.clone());
        if run_id > 0 {
            shared
                .run_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(run_id, cancel_tx.clone());
        }
        Some(Self {
            shared,
            panel_id: None,
            chat_id: Some(chat_id),
            run_id: (run_id > 0).then_some(run_id),
            cancel_tx,
            cancel_rx,
        })
    }

    fn for_new_panel(shared: Arc<SharedState>, panel_id: u64) -> Option<Self> {
        let mut pending = shared
            .pending_new_panels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !pending.insert(panel_id) {
            return None;
        }
        drop(pending);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        Some(Self {
            shared,
            panel_id: Some(panel_id),
            chat_id: None,
            run_id: None,
            cancel_tx,
            cancel_rx,
        })
    }

    fn cancel_rx(&self) -> watch::Receiver<bool> {
        self.cancel_rx.clone()
    }

    fn bind_chat_and_run(&mut self, chat_id: i64, run_id: i64) {
        self.shared
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id, run_id);
        self.shared
            .chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id, self.cancel_tx.clone());
        self.shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id, self.cancel_tx.clone());
        if let Some(pid) = self.panel_id.take() {
            self.shared
                .pending_new_panels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pid);
        }
        self.chat_id = Some(chat_id);
        self.run_id = Some(run_id);
    }

    fn bind_run(&mut self, run_id: i64) {
        if let Some(cid) = self.chat_id {
            self.shared
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(cid, run_id);
        }
        self.shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id, self.cancel_tx.clone());
        self.run_id = Some(run_id);
    }
}

impl Drop for ChatRunGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.panel_id {
            self.shared
                .pending_new_panels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pid);
        }
        if let Some(rid) = self.run_id {
            self.shared
                .run_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&rid);
        }
        if let Some(cid) = self.chat_id {
            let mut active = self
                .shared
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let expected = self.run_id.unwrap_or(0);
            if active.get(&cid).copied() == Some(expected) {
                active.remove(&cid);
                drop(active);
                self.shared
                    .chat_cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&cid);
            }
        }
    }
}

impl SharedState {
    fn push(&self, ev: AgentEvent) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ev);
        (self.on_wake)();
    }

    fn refresh_cached_creds(&self) {
        let key_status = match self.creds.get_api_key() {
            Some((_, src)) => (true, src),
            None => (false, "Not configured".into()),
        };
        let default_model = self.creds.get_default_model();
        *self
            .cached_key_status
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = key_status;
        *self
            .cached_default_model
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = default_model;
    }

    fn emit_hydration(&self) {
        let open: Vec<i64> = self
            .open_chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        let (has_key, source) = self
            .cached_key_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let default_model = self
            .cached_default_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let settings_status = self
            .settings_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Ok(db) = AgentDb::open(&self.db_path)
            && let Ok(hyd) = db.hydrate(&open, has_key, source, default_model, settings_status)
        {
            self.push(AgentEvent::Hydrated(hyd));
        }
    }

    fn emit_hydration_with_chat(&self, chat_id: i64) {
        if let Ok(db) = AgentDb::open(&self.db_path)
            && db.chat_exists(chat_id)
        {
            self.open_chats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(chat_id);
        }
        self.emit_hydration();
    }

    fn cancel_run_and_drop_waiters(&self, chat_id: Option<i64>, run_id: i64, db: Option<&AgentDb>) {
        // Only signal `chat_cancels[cid]` if `run_id` actually owns (or is reserving) this chat,
        // so a stale Stop click with an old `run_id` can never cancel a newer run!
        if let Some(cid) = chat_id {
            let matches_active = self
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&cid)
                .copied()
                .is_some_and(|active_rid| active_rid == 0 || active_rid == run_id);
            if matches_active
                && let Some(tx) = self
                    .chat_cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cid)
            {
                let _ = tx.send(true);
            }
        }
        if let Some(tx) = self
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run_id)
        {
            let _ = tx.send(true);
        }
        if let Some(db) = db
            && let Ok(calls) = db.calls_for_run(run_id)
        {
            for c in calls {
                if let Some(tx) = self
                    .approval_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&c.id)
                {
                    let _ = tx.send(false);
                }
                self.core_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&c.id);
            }
        }
    }
}

/// Thread-safe handle owned by Desktop or Android host shells.
pub struct AgentEngine {
    tx: mpsc::UnboundedSender<EngineCmd>,
    events: Arc<Mutex<Vec<AgentEvent>>>,
    shared: Arc<SharedState>,
    db_path: PathBuf,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
}

impl AgentEngine {
    pub fn start(
        config: AgentEngineConfig,
        creds: Arc<dyn AgentCredentialStore>,
        mail_creds: Option<Arc<dyn CredentialStore>>,
        on_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("superapp-agents")
            .build()
            .map_err(|e| format!("failed to start agents tokio runtime: {e}"))?;

        let db_path = superapp_storage::ensure_unified_db(&config.data_dir)
            .map_err(|e| format!("unified db init failed: {e}"))?;
        let attachments_dir = config.cache_dir.join("attachments");
        let _ = std::fs::create_dir_all(&attachments_dir);

        let initial_db = AgentDb::open(&db_path).map_err(|e| format!("agent db open failed: {e}"))?;
        let _ = initial_db.sweep_interrupted_runs();
        let (has_key, source) = match creds.get_api_key() {
            Some((_, src)) => (true, src),
            None => (false, "Not configured".into()),
        };
        let default_model = creds.get_default_model();
        let initial_hyd = initial_db
            .hydrate(&[], has_key, source.clone(), default_model.clone(), None)
            .map_err(|e| format!("agent initial hydrate failed: {e}"))?;
        drop(initial_db);

        let events = Arc::new(Mutex::new(vec![AgentEvent::Hydrated(initial_hyd)]));
        let (tx, rx) = mpsc::unbounded_channel();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("failed to build Anthropic HTTP client: {e}"))?;

        let shared = Arc::new(SharedState {
            db_path: db_path.clone(),
            attachments_dir,
            anthropic_base_url: config.anthropic_base_url,
            creds,
            mail_creds,
            events: Arc::clone(&events),
            on_wake: Arc::new(on_wake),
            open_chats: Mutex::new(HashSet::new()),
            settings_status: Mutex::new(None),
            cached_key_status: Mutex::new((has_key, source)),
            cached_default_model: Mutex::new(default_model),
            active_runs: Mutex::new(HashMap::new()),
            pending_new_panels: Mutex::new(HashSet::new()),
            chat_cancels: Mutex::new(HashMap::new()),
            run_cancels: Mutex::new(HashMap::new()),
            core_waiters: Mutex::new(HashMap::new()),
            approval_waiters: Mutex::new(HashMap::new()),
            fallback_models: Mutex::new(HashSet::new()),
            http,
        });

        let shared_worker = Arc::clone(&shared);
        rt.spawn(async move {
            worker_loop(shared_worker, rx).await;
        });

        Ok(Self {
            tx,
            events,
            shared,
            db_path,
            runtime: Mutex::new(Some(rt)),
        })
    }

    pub fn db_path(&self) -> &std::path::Path {
        &self.db_path
    }

    /// Returns `true` iff `call_id` is still actively awaited by an uncancelled `run_id`.
    /// Hosts MUST check this right before executing a queued `ExecuteCoreAction` so timed-out,
    /// stopped, or deleted runs can never mutate Mail/workspace state after the fact.
    pub fn is_call_live(&self, run_id: i64, call_id: i64) -> bool {
        let has_waiter = self
            .shared
            .core_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&call_id);
        if !has_waiter {
            return false;
        }
        self.shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run_id)
            .is_some_and(|tx| !*tx.borrow())
    }

    pub fn dispatch_effect(&self, effect_id: Option<u64>, effect: Effect) {
        let _ = self.tx.send(EngineCmd::ExecuteEffect { effect_id, effect });
    }

    pub fn set_open_chats(&self, chat_ids: Vec<i64>) {
        let _ = self.tx.send(EngineCmd::SetOpenChats(chat_ids));
    }

    pub fn drain_events(&self) -> Vec<AgentEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl Drop for AgentEngine {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCmd::Shutdown);
        if let Ok(mut rt_slot) = self.runtime.lock()
            && let Some(rt) = rt_slot.take()
        {
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                rt.shutdown_timeout(Duration::from_secs(2));
            }
        }
    }
}

async fn worker_loop(shared: Arc<SharedState>, mut rx: mpsc::UnboundedReceiver<EngineCmd>) {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            EngineCmd::Shutdown => break,
            EngineCmd::SetOpenChats(ids) => {
                {
                    let mut guard = shared.open_chats.lock().unwrap_or_else(|e| e.into_inner());
                    guard.clear();
                    for id in ids {
                        guard.insert(id);
                    }
                }
                shared.emit_hydration();
            }
            EngineCmd::ExecuteEffect { effect_id, effect } => {
                handle_effect(&shared, effect_id, effect).await;
            }
        }
    }
}

async fn handle_effect(shared: &Arc<SharedState>, effect_id: Option<u64>, effect: Effect) {
    match effect {
        Effect::AgentSendMessage {
            panel_id,
            chat_id,
            model,
            text,
            pills,
        } => {
            let guard = if let Some(cid) = chat_id {
                let Some(g) = ChatRunGuard::for_chat(Arc::clone(shared), cid, 0) else {
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Wait for the current response to finish or press Stop first."
                            .into(),
                    });
                    shared.emit_hydration_with_chat(cid);
                    return;
                };
                g
            } else {
                let Some(g) = ChatRunGuard::for_new_panel(Arc::clone(shared), panel_id) else {
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Message is already being sent from this chat.".into(),
                    });
                    return;
                };
                g
            };
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                start_send_flow(
                    shared_c, effect_id, guard, panel_id, chat_id, model, text, pills,
                )
                .await;
            });
        }
        Effect::AgentStopRun { chat_id, run_id } => {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                shared.cancel_run_and_drop_waiters(Some(chat_id), run_id, Some(&db));
                if let Ok(calls) = db.calls_for_run(run_id) {
                    for c in calls {
                        if matches!(
                            c.status,
                            AgentCallStatus::Pending
                                | AgentCallStatus::AwaitingApproval
                                | AgentCallStatus::Running
                        ) {
                            let _ = db.update_call(
                                c.id,
                                AgentCallStatus::Cancelled,
                                Some("Cancelled: stopped by user"),
                                None,
                                None,
                                true,
                            );
                        }
                    }
                }
                if db
                    .get_run_status(run_id)
                    .ok()
                    .flatten()
                    .is_some_and(|st| st.is_live())
                {
                    let _ = db.update_run_status(
                        run_id,
                        AgentRunStatus::Stopped,
                        Some("stopped"),
                        None,
                        true,
                    );
                }
            } else {
                shared.cancel_run_and_drop_waiters(Some(chat_id), run_id, None);
            }
            shared.emit_hydration_with_chat(chat_id);
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: "Stopped agent run".into(),
            });
        }
        Effect::AgentRetryRun { chat_id } => {
            let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id, 0) else {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "A run is already active for this chat.".into(),
                });
                shared.emit_hydration_with_chat(chat_id);
                return;
            };
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                start_retry_or_continue(shared_c, effect_id, guard, chat_id, false).await;
            });
        }
        Effect::AgentContinueRun { chat_id } => {
            let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id, 0) else {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "A run is already active for this chat.".into(),
                });
                shared.emit_hydration_with_chat(chat_id);
                return;
            };
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                start_retry_or_continue(shared_c, effect_id, guard, chat_id, true).await;
            });
        }
        Effect::AgentResolveApproval {
            chat_id,
            run_id,
            call_id,
            allow,
        } => {
            // Atomic SQLite CAS (IMMEDIATE transaction): claims `awaiting_approval` call AND
            // transitions parent run `waiting_approval -> waiting_tools` together!
            let claimed = AgentDb::open(&shared.db_path)
                .and_then(|db| db.claim_approval_resolution(run_id, call_id, allow))
                .unwrap_or(false);
            if !claimed {
                shared.emit_hydration_with_chat(chat_id);
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: true,
                    message: "Approval already resolved".into(),
                });
                return;
            }

            let waiter = shared
                .approval_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&call_id);
            if let Some(tx) = waiter {
                let _ = tx.send(allow);
            } else if let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id, run_id)
            {
                // Run resumed after app restart while in `waiting_approval` (no live worker active).
                let shared_c = Arc::clone(shared);
                tokio::spawn(async move {
                    resume_persisted_approval(shared_c, guard, chat_id, run_id, call_id, allow)
                        .await;
                });
            } else {
                // Live run already owns this chat — never clobber its run_cancels or spawn a duplicate!
                shared.emit_hydration_with_chat(chat_id);
            }
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: if allow {
                    "Action approved".into()
                } else {
                    "Action refused".into()
                },
            });
        }
        Effect::AgentSetChatModel { chat_id, model } => {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.set_chat_model(chat_id, &model);
            }
            shared.emit_hydration_with_chat(chat_id);
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: format!("Model set to {model}"),
            });
        }
        Effect::AgentDeleteChats { chat_ids } => {
            {
                let mut open = shared.open_chats.lock().unwrap_or_else(|e| e.into_inner());
                for cid in &chat_ids {
                    open.remove(cid);
                }
            }
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                // Cancel any active workers & settle/drop waiters BEFORE deleting rows from SQLite!
                for &cid in &chat_ids {
                    let mut run_ids = db.run_ids_for_chat(cid).unwrap_or_default();
                    if let Some(&active_rid) = shared
                        .active_runs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&cid)
                        && active_rid > 0
                        && !run_ids.contains(&active_rid)
                    {
                        run_ids.push(active_rid);
                    }
                    for rid in run_ids {
                        shared.cancel_run_and_drop_waiters(Some(cid), rid, Some(&db));
                    }
                    // Also cancel any in-flight run that hadn't created its run_id yet.
                    if let Some(tx) = shared
                        .chat_cancels
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&cid)
                    {
                        let _ = tx.send(true);
                    }
                }
                let _ = db.delete_chats(&chat_ids);
            }
            shared.emit_hydration();
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: format!("Deleted {} chat(s)", chat_ids.len()),
            });
        }
        Effect::AgentLoadChat { chat_id } => {
            shared.emit_hydration_with_chat(chat_id);
        }
        Effect::AgentSaveSettings {
            api_key,
            default_model,
            verify,
        } => {
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                let _ = shared_c.creds.set_default_model(&default_model);
                if let Some(ref key) = api_key
                    && !key.trim().is_empty()
                    && let Err(e) = shared_c.creds.set_api_key(key)
                {
                    shared_c.refresh_cached_creds();
                    *shared_c
                        .settings_status
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(format!("Error: {e}"));
                    shared_c.emit_hydration();
                    shared_c.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: e,
                    });
                    return;
                }
                shared_c.refresh_cached_creds();
                if verify {
                    if let Some((key, _)) = shared_c.creds.get_api_key() {
                        match verify_api_key(&shared_c.anthropic_base_url, &key).await {
                            Ok(()) => {
                                *shared_c
                                    .settings_status
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner()) =
                                    Some("Verified with Anthropic API".into());
                                shared_c.emit_hydration();
                                shared_c.push(AgentEvent::EffectOutcome {
                                    effect_id,
                                    ok: true,
                                    message: "Anthropic API key saved and verified".into(),
                                });
                            }
                            Err(e) => {
                                *shared_c
                                    .settings_status
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
                                shared_c.emit_hydration();
                                shared_c.push(AgentEvent::EffectOutcome {
                                    effect_id,
                                    ok: false,
                                    message: e,
                                });
                            }
                        }
                    } else {
                        let msg = "No Anthropic API key configured".to_string();
                        *shared_c
                            .settings_status
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                        shared_c.emit_hydration();
                        shared_c.push(AgentEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: msg,
                        });
                    }
                } else {
                    *shared_c
                        .settings_status
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some("Settings saved".into());
                    shared_c.emit_hydration();
                    shared_c.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: "Agent settings saved".into(),
                    });
                }
            });
        }
        Effect::AgentClearApiKey => {
            let _ = shared.creds.clear_api_key();
            shared.refresh_cached_creds();
            *shared
                .settings_status
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some("API key cleared from Keychain".into());
            shared.emit_hydration();
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: "Cleared Anthropic API key".into(),
            });
        }
        Effect::AgentCoreActionResult {
            call_id,
            ok,
            output_json,
            summary_label,
        } => {
            if let Some(tx) = shared
                .core_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&call_id)
            {
                let _ = tx.send(CoreActionReply {
                    ok,
                    output_json,
                    summary_label,
                });
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_send_flow(
    shared: Arc<SharedState>,
    effect_id: Option<u64>,
    mut guard: ChatRunGuard,
    panel_id: u64,
    existing_chat_id: Option<i64>,
    model: String,
    text: String,
    pills: Vec<AgentSendPill>,
) {
    let model = if model.trim().is_empty() {
        shared
            .cached_default_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    } else {
        model
    };

    // Freeze live context pills off the UI thread against unified `superapp.db`.
    let db_path_c = shared.db_path.clone();
    let frozen_pills = tokio::task::spawn_blocking(move || {
        pills
            .iter()
            .map(|p| freeze_context_pill(&db_path_c, p))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    if *guard.cancel_rx().borrow() {
        shared.push(AgentEvent::EffectOutcome {
            effect_id,
            ok: true,
            message: "Cancelled before send".into(),
        });
        return;
    }

    let created = match AgentDb::open(&shared.db_path) {
        Ok(db) => {
            let chat_id = match existing_chat_id {
                Some(cid) => {
                    if !db.chat_exists(cid) {
                        shared.push(AgentEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: "Chat was deleted".into(),
                        });
                        return;
                    }
                    let _ = db.settle_open_tool_turns(cid);
                    cid
                }
                None => match db.create_chat(&text, &model) {
                    Ok(cid) => cid,
                    Err(e) => {
                        shared.push(AgentEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: format!("Failed to create chat: {e}"),
                        });
                        return;
                    }
                },
            };
            let run_id = match db.create_run(chat_id, &model) {
                Ok(rid) => rid,
                Err(e) => {
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: format!("Failed to create run: {e}"),
                    });
                    return;
                }
            };
            if let Err(e) =
                db.insert_user_turn_with_contexts(chat_id, Some(run_id), &text, &frozen_pills)
            {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: format!("Failed to save message: {e}"),
                });
                return;
            }
            (chat_id, run_id, existing_chat_id.is_none())
        }
        Err(e) => {
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: format!("Failed to open agent DB: {e}"),
            });
            return;
        }
    };

    let (chat_id, run_id, is_new_chat) = created;
    if is_new_chat {
        guard.bind_chat_and_run(chat_id, run_id);
        shared.push(AgentEvent::ChatCreated { panel_id, chat_id });
    } else {
        guard.bind_run(run_id);
    }
    shared.emit_hydration_with_chat(chat_id);
    shared.push(AgentEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: "Message sent".into(),
    });

    drive_run(shared, guard, chat_id, run_id, model).await;
}

async fn start_retry_or_continue(
    shared: Arc<SharedState>,
    effect_id: Option<u64>,
    mut guard: ChatRunGuard,
    chat_id: i64,
    is_continue: bool,
) {
    if *guard.cancel_rx().borrow() {
        shared.push(AgentEvent::EffectOutcome {
            effect_id,
            ok: true,
            message: "Cancelled before retry".into(),
        });
        return;
    }
    let setup = match AgentDb::open(&shared.db_path) {
        Ok(db) => {
            if !db.chat_exists(chat_id) {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Chat was deleted".into(),
                });
                return;
            }
            let _ = db.settle_open_tool_turns(chat_id);
            let model = db
                .get_chat_model(chat_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string());
            let run_id = match db.create_run(chat_id, &model) {
                Ok(r) => r,
                Err(e) => {
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: format!("Failed to create run: {e}"),
                    });
                    return;
                }
            };
            // Never send an assistant-ending prefill to Claude 5.5 (which rejects assistant prefills
            // with HTTP 400). Insert a clean user continuation turn whenever the last turn is assistant.
            let last_is_assistant = db
                .turns_for_chat(chat_id)
                .ok()
                .and_then(|turns| turns.last().map(|t| t.role == "assistant"))
                .unwrap_or(false);
            if is_continue {
                let _ = db.insert_user_turn_with_contexts(chat_id, Some(run_id), "Continue.", &[]);
            } else if last_is_assistant {
                let _ = db.insert_user_turn_with_contexts(
                    chat_id,
                    Some(run_id),
                    "Please continue.",
                    &[],
                );
            }
            (run_id, model)
        }
        Err(e) => {
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: false,
                message: format!("Agent DB open failed: {e}"),
            });
            return;
        }
    };

    guard.bind_run(setup.0);
    shared.emit_hydration_with_chat(chat_id);
    shared.push(AgentEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: if is_continue {
            "Continuing answer".into()
        } else {
            "Retrying round".into()
        },
    });
    drive_run(shared, guard, chat_id, setup.0, setup.1).await;
}

async fn resume_persisted_approval(
    shared: Arc<SharedState>,
    guard: ChatRunGuard,
    chat_id: i64,
    run_id: i64,
    call_id: i64,
    allow: bool,
) {
    // Use the cancellation receiver registered SYNCHRONOUSLY inside `handle_effect` before spawn
    // so an intervening `Stop` or `Delete` is never lost!
    let cancel_rx = guard.cancel_rx();
    if *cancel_rx.borrow() {
        return;
    }

    let calls = match AgentDb::open(&shared.db_path) {
        Ok(db) => {
            if !db.chat_exists(chat_id) {
                return;
            }
            // Never resurrect a run that was stopped/cancelled before this task began executing.
            if matches!(
                db.get_run_status(run_id).ok().flatten(),
                Some(AgentRunStatus::Stopped | AgentRunStatus::Done | AgentRunStatus::Failed)
            ) {
                return;
            }
            match db.calls_for_run(run_id) {
                Ok(c) => c,
                Err(_) => return,
            }
        }
        Err(_) => return,
    };

    let mut remaining_started = false;
    for call in calls {
        if *cancel_rx.borrow() {
            finish_stopped(&shared, chat_id, run_id);
            return;
        }
        if call.id == call_id {
            remaining_started = true;
            if call.status == AgentCallStatus::Cancelled {
                finish_stopped(&shared, chat_id, run_id);
                return;
            }
            if allow {
                execute_single_call(&shared, chat_id, run_id, &call, &cancel_rx).await;
            } else if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    call.id,
                    AgentCallStatus::Refused,
                    Some("Refused by user"),
                    None,
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(chat_id);
            continue;
        }
        if !remaining_started
            || !matches!(
                call.status,
                AgentCallStatus::Pending | AgentCallStatus::AwaitingApproval
            )
        {
            continue;
        }
        if !run_call_with_gate(&shared, chat_id, run_id, &call, &cancel_rx).await {
            finish_stopped(&shared, chat_id, run_id);
            return;
        }
    }

    if *cancel_rx.borrow() {
        finish_stopped(&shared, chat_id, run_id);
        return;
    }

    if let Ok(db) = AgentDb::open(&shared.db_path) {
        if !db.chat_exists(chat_id) {
            return;
        }
        if matches!(
            db.get_run_status(run_id).ok().flatten(),
            Some(AgentRunStatus::Stopped)
        ) {
            return;
        }
        let _ = write_tool_results_turn_for_run(&db, chat_id, run_id);
        let model = db
            .get_chat_model(chat_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string());
        drop(db);
        drive_run_with_cancel(shared, chat_id, run_id, model, cancel_rx).await;
    }
    drop(guard);
}

async fn drive_run(
    shared: Arc<SharedState>,
    guard: ChatRunGuard,
    chat_id: i64,
    run_id: i64,
    model: String,
) {
    let cancel_rx = guard.cancel_rx();
    drive_run_with_cancel(shared, chat_id, run_id, model, cancel_rx).await;
    drop(guard);
}

async fn drive_run_with_cancel(
    shared: Arc<SharedState>,
    chat_id: i64,
    run_id: i64,
    model: String,
    cancel_rx: watch::Receiver<bool>,
) {
    let Some((api_key, _)) = shared.creds.get_api_key() else {
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let _ = db.update_run_status(
                run_id,
                AgentRunStatus::Failed,
                None,
                Some("Anthropic API key is not configured. Open Agent Settings to add your key (or set ANTHROPIC_API_KEY)."),
                true,
            );
        }
        shared.emit_hydration_with_chat(chat_id);
        return;
    };

    let registry = default_registry();
    let mut mode = if agent_model_option(&model).supports_tool_search
        && !shared
            .fallback_models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&model)
    {
        ToolWireMode::AnthropicDeferredSearch
    } else {
        ToolWireMode::MetaFourToolFallback
    };
    let mut strip_prior_thinking = false;
    let mut retried_thinking_400 = false;

    for round in 0..MAX_TOOL_ROUNDS_PER_RUN {
        if *cancel_rx.borrow() {
            finish_stopped(&shared, chat_id, run_id);
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            if !db.chat_exists(chat_id) {
                return;
            }
            let _ = db.update_run_status(run_id, AgentRunStatus::Streaming, None, None, false);
        }
        shared.emit_hydration_with_chat(chat_id);

        let messages = match AgentDb::open(&shared.db_path)
            .map_err(|e| e.to_string())
            .and_then(|db| build_messages_for_request(&db, chat_id, mode, strip_prior_thinking))
        {
            Ok(m) => m,
            Err(e) => {
                finish_failed(&shared, chat_id, run_id, &e);
                return;
            }
        };

        let mut last_emit = Instant::now() - Duration::from_millis(100);
        let shared_delta = Arc::clone(&shared);
        let stream_res = stream_messages_turn(
            &shared.http,
            &shared.anthropic_base_url,
            &api_key,
            &model,
            run_id,
            registry,
            mode,
            messages,
            cancel_rx.clone(),
            move |tail| {
                if last_emit.elapsed() >= Duration::from_millis(24) {
                    last_emit = Instant::now();
                    shared_delta.push(AgentEvent::StreamDelta { chat_id, tail });
                }
            },
        )
        .await;

        let streamed = match stream_res {
            Ok(s) => s,
            Err(AnthropicError::ToolSearchUnsupported(_))
                if mode == ToolWireMode::AnthropicDeferredSearch =>
            {
                shared
                    .fallback_models
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(model.clone());
                mode = ToolWireMode::MetaFourToolFallback;
                continue;
            }
            Err(AnthropicError::HttpStatus {
                status: 400,
                ref message,
            }) if !retried_thinking_400
                && (message.to_ascii_lowercase().contains("thinking")
                    || message.to_ascii_lowercase().contains("signature")) =>
            {
                // Self-heal if preserved-thinking prefix checks reject an older turn after a
                // fallback or external cache eviction.
                strip_prior_thinking = true;
                retried_thinking_400 = true;
                continue;
            }
            Err(AnthropicError::Cancelled { partial_text, .. }) => {
                if !partial_text.trim().is_empty()
                    && let Ok(db) = AgentDb::open(&shared.db_path)
                    && db.chat_exists(chat_id)
                {
                    let partial_blocks = vec![json!({ "type": "text", "text": partial_text })];
                    let _ = db.insert_turn_raw(
                        chat_id,
                        Some(run_id),
                        "assistant",
                        &partial_text,
                        &partial_blocks,
                    );
                }
                finish_stopped(&shared, chat_id, run_id);
                return;
            }
            Err(e) => {
                finish_failed(&shared, chat_id, run_id, &e.to_string());
                return;
            }
        };

        let is_non_exec_stop = matches!(
            streamed.stop_reason.as_deref(),
            Some("max_tokens") | Some("refusal")
        );
        let is_pause_turn = streamed.stop_reason.as_deref() == Some("pause_turn");

        let text_preview: String = streamed
            .content_blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n");

        // On `max_tokens` or `refusal`, NEVER execute client tool calls.
        let client_tool_uses: Vec<(String, String, Value)> = if is_non_exec_stop {
            Vec::new()
        } else {
            streamed
                .content_blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                .map(|b| {
                    (
                        b.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                        b.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        b.get("input").cloned().unwrap_or_else(|| json!({})),
                    )
                })
                .collect()
        };

        let (turn_id, call_rows) = match AgentDb::open(&shared.db_path) {
            Ok(db) => {
                if !db.chat_exists(chat_id) {
                    return;
                }
                let _ = db.add_run_usage(
                    run_id,
                    streamed.usage.input_tokens,
                    streamed.usage.cache_read_tokens,
                    streamed.usage.cache_create_tokens,
                    streamed.usage.output_tokens,
                );
                let tid = match db.insert_turn_raw(
                    chat_id,
                    Some(run_id),
                    "assistant",
                    &text_preview,
                    &streamed.content_blocks,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        finish_failed(&shared, chat_id, run_id, &e.to_string());
                        return;
                    }
                };

                let mut inserted_calls = Vec::new();
                for (tool_use_id, wire_name, raw_input) in client_tool_uses {
                    let (canonical_name, effective_input) =
                        unwrap_meta_call(&wire_name, raw_input);
                    let default_gate = registry
                        .action(&canonical_name)
                        .map(|a| a.gate)
                        .unwrap_or(ActionGate::AutoRun);
                    let gate = crate::custom_panel_tools::resolve_effective_action_gate(
                        &shared.db_path,
                        &canonical_name,
                        &effective_input,
                        default_gate,
                    );
                    let summary = format_initial_call_label(&canonical_name, &effective_input);
                    let input_json = serde_json::to_string(&effective_input)
                        .unwrap_or_else(|_| "{}".into());
                    if let Ok(cid) = db.insert_call(
                        run_id,
                        Some(tid),
                        &tool_use_id,
                        &canonical_name,
                        &wire_name,
                        &input_json,
                        gate,
                        &summary,
                    ) {
                        inserted_calls.push((
                            cid,
                            tool_use_id,
                            canonical_name,
                            wire_name,
                            input_json,
                            gate,
                            summary,
                        ));
                    }
                }
                (tid, inserted_calls)
            }
            Err(e) => {
                finish_failed(&shared, chat_id, run_id, &e.to_string());
                return;
            }
        };

        if call_rows.is_empty() {
            if is_pause_turn && round + 1 < MAX_TOOL_ROUNDS_PER_RUN {
                // Server-side tool execution (e.g. tool_search_tool_regex) paused the turn —
                // loop back immediately so Claude resumes from the persisted server blocks.
                shared.emit_hydration_with_chat(chat_id);
                continue;
            }
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_run_status(
                    run_id,
                    AgentRunStatus::Done,
                    streamed.stop_reason.as_deref().or(Some("end_turn")),
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(chat_id);
            return;
        }

        // Execute tool calls strictly in order.
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let _ = db.update_run_status(
                run_id,
                AgentRunStatus::WaitingTools,
                streamed.stop_reason.as_deref(),
                None,
                false,
            );
        }
        shared.emit_hydration_with_chat(chat_id);

        for (cid, tool_use_id, action_name, wire_name, input_json, gate, summary_label) in call_rows
        {
            let call = crate::db::StoredCallRow {
                id: cid,
                run_id,
                turn_id: Some(turn_id),
                tool_use_id,
                action_name,
                wire_name,
                input_json,
                gate,
                status: AgentCallStatus::Pending,
                summary_label,
                output_json: None,
                media_refs_json: "[]".into(),
                approval_meta_json: None,
            };
            if !run_call_with_gate(&shared, chat_id, run_id, &call, &cancel_rx).await {
                finish_stopped(&shared, chat_id, run_id);
                return;
            }
        }

        // Commit `tool_results` turn for this assistant turn's calls, then loop back to Claude.
        if *cancel_rx.borrow() {
            finish_stopped(&shared, chat_id, run_id);
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            if !db.chat_exists(chat_id) {
                return;
            }
            let _ = write_tool_results_turn_for_turn(&db, chat_id, run_id, turn_id);
        }
        shared.emit_hydration_with_chat(chat_id);

        if round + 1 >= MAX_TOOL_ROUNDS_PER_RUN {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_run_status(
                    run_id,
                    AgentRunStatus::Done,
                    Some("max_rounds"),
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(chat_id);
            break;
        }
    }
}

async fn run_call_with_gate(
    shared: &Arc<SharedState>,
    chat_id: i64,
    run_id: i64,
    call: &crate::db::StoredCallRow,
    cancel_rx: &watch::Receiver<bool>,
) -> bool {
    if *cancel_rx.borrow() {
        return false;
    }

    // Validate action existence & JSON Schema BEFORE asking for approval (no approval card for broken calls!).
    let registry = default_registry();
    if call.action_name != "actions.describe" {
        let Some(spec) = registry.action(&call.action_name) else {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    call.id,
                    AgentCallStatus::Failed,
                    Some(&format!(
                        "Unknown action '{}'. Check the Available Actions Index.",
                        call.action_name
                    )),
                    None,
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(chat_id);
            return true;
        };
        let parsed: Value = serde_json::from_str(&call.input_json).unwrap_or_else(|_| json!({}));
        if let Err(err) = validate_json_schema(spec.input_schema_json, &parsed) {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    call.id,
                    AgentCallStatus::Failed,
                    Some(&format!("Invalid arguments for '{}': {err}", call.action_name)),
                    None,
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(chat_id);
            return true;
        }
    }

    // Re-resolve effective gate right before execution against live DB state!
    // Prevents same-batch TOCTOU bypasses (e.g. `[create x with exec, update x without caps]`):
    // when call 1 creates `x` with `exec`, call 2 dynamically elevates to `AskApproval` here!
    let mut effective_call = call.clone();
    if effective_call.action_name != "actions.describe" {
        let parsed: Value =
            serde_json::from_str(&effective_call.input_json).unwrap_or_else(|_| json!({}));
        let default_gate = registry
            .action(&effective_call.action_name)
            .map(|a| a.gate)
            .unwrap_or(ActionGate::AutoRun);
        let live_gate = crate::custom_panel_tools::resolve_effective_action_gate(
            &shared.db_path,
            &effective_call.action_name,
            &parsed,
            default_gate,
        );
        if live_gate == ActionGate::AskApproval && effective_call.gate != ActionGate::AskApproval {
            effective_call.gate = ActionGate::AskApproval;
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call_gate(effective_call.id, ActionGate::AskApproval);
            }
        }
    }

    // Approval Gate: resolve human-readable preview + content fingerprint from unified `superapp.db`,
    // then pause run until the user clicks Allow or Refuse (or stops/deletes the run).
    if effective_call.gate == ActionGate::AskApproval {
        let (tx, rx) = oneshot::channel::<bool>();
        shared
            .approval_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(effective_call.id, tx);
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let meta = db.build_approval_meta(&effective_call.action_name, &effective_call.input_json);
            effective_call.approval_meta_json = serde_json::to_string(&meta).ok();
            let _ = db.set_call_approval_meta(effective_call.id, &meta);
            let _ = db.update_call(
                effective_call.id,
                AgentCallStatus::AwaitingApproval,
                None,
                None,
                None,
                false,
            );
            let _ = db.update_run_status(
                run_id,
                AgentRunStatus::WaitingApproval,
                None,
                None,
                false,
            );
        }
        shared.emit_hydration_with_chat(chat_id);

        let mut cancel_watch = cancel_rx.clone();
        let decision = tokio::select! {
            _ = cancel_watch.changed() => {
                shared.approval_waiters.lock().unwrap_or_else(|e| e.into_inner()).remove(&effective_call.id);
                return false;
            }
            res = rx => res.unwrap_or(false)
        };

        if *cancel_rx.borrow() {
            return false;
        }
        if !decision {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    effective_call.id,
                    AgentCallStatus::Refused,
                    Some("Refused by user"),
                    None,
                    None,
                    true,
                );
                let _ = db.update_run_status(run_id, AgentRunStatus::WaitingTools, None, None, false);
            }
            shared.emit_hydration_with_chat(chat_id);
            return true;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let _ = db.update_run_status(run_id, AgentRunStatus::WaitingTools, None, None, false);
        }
    }

    execute_single_call(shared, chat_id, run_id, &effective_call, cancel_rx).await;
    true
}

async fn execute_single_call(
    shared: &Arc<SharedState>,
    chat_id: i64,
    run_id: i64,
    call: &crate::db::StoredCallRow,
    cancel_rx: &watch::Receiver<bool>,
) {
    if *cancel_rx.borrow() {
        return;
    }
    if let Ok(db) = AgentDb::open(&shared.db_path) {
        if !db.chat_exists(chat_id) {
            return;
        }
        // Never execute a call belonging to a stopped run or already-cancelled call row.
        if matches!(
            db.get_run_status(run_id).ok().flatten(),
            Some(AgentRunStatus::Stopped)
        ) {
            return;
        }
        if matches!(
            db.get_call(call.id).ok().flatten().map(|c| c.status),
            Some(AgentCallStatus::Cancelled | AgentCallStatus::Refused)
        ) {
            return;
        }
        let _ = db.update_call(call.id, AgentCallStatus::Running, None, None, None, false);
    }
    shared.emit_hydration_with_chat(chat_id);

    let input: Value = serde_json::from_str(&call.input_json).unwrap_or_else(|_| json!({}));
    let registry = default_registry();

    // 1. Meta fallback: `actions.describe`
    if call.action_name == "actions.describe" {
        let names: Vec<String> = input
            .get("names")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let doc = registry.describe_actions(&names);
        record_call_outcome(shared, chat_id, call.id, true, &doc, None, &[]);
        return;
    }

    let Some(spec) = registry.action(&call.action_name) else {
        record_call_outcome(
            shared,
            chat_id,
            call.id,
            false,
            &format!("Unknown action '{}'", call.action_name),
            None,
            &[],
        );
        return;
    };

    match spec.lane {
        ActionLane::BackgroundWorker => match call.action_name.as_str() {
            "sql.query" => {
                let sql = input
                    .get("sql")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params: Vec<Value> = input
                    .get("params")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let db_path = shared.db_path.clone();
                let res = tokio::task::spawn_blocking(move || {
                    execute_readonly_sql(&db_path, &sql, &params, &ReadOnlyQueryOpts::default())
                })
                .await
                .map_err(|e| format!("SQL worker error: {e}"))
                .and_then(|r| r);
                match res {
                    Ok(out) => {
                        let summary = format!("SQL query ({} rows)", out.rows_returned);
                        let body = serde_json::to_string(&query_output_to_json(&out))
                            .unwrap_or_else(|_| "{}".into());
                        record_call_outcome(shared, chat_id, call.id, true, &body, Some(&summary), &[]);
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, call.id, false, &e, None, &[]);
                    }
                }
            }
            "sql.schema" => {
                let app = input.get("app").and_then(Value::as_str);
                let tables: Option<Vec<String>> =
                    input.get("tables").and_then(Value::as_array).map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|s| s.to_string())
                            .collect()
                    });
                let doc = registry.describe_schema(app, tables.as_deref());
                record_call_outcome(
                    shared,
                    chat_id,
                    call.id,
                    true,
                    &doc,
                    Some("Inspect SQL schema"),
                    &[],
                );
            }
            "mail.read_attachment" => {
                let message_id = input
                    .get("message_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let attachment_id = input
                    .get("attachment_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let offset = input
                    .get("offset")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                match read_mail_attachment(
                    &shared.db_path,
                    &shared.attachments_dir,
                    shared.mail_creds.as_ref(),
                    message_id,
                    attachment_id,
                    offset,
                )
                .await
                {
                    Ok(outcome) => {
                        let out_str = serde_json::to_string(&outcome.json_output)
                            .unwrap_or_else(|_| "{}".into());
                        record_call_outcome(
                            shared,
                            chat_id,
                            call.id,
                            true,
                            &out_str,
                            Some(&outcome.summary_label),
                            &outcome.media_refs,
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, call.id, false, &e, None, &[]);
                    }
                }
            }
            name if name.starts_with("custom_panels.") => {
                let db_path = shared.db_path.clone();
                let action_name = name.to_string();
                let input_owned = input.clone();
                let auth = if call.gate == ActionGate::AskApproval {
                    let meta_json = call.approval_meta_json.clone().or_else(|| {
                        AgentDb::open(&shared.db_path)
                            .ok()
                            .and_then(|db| db.get_call(call.id).ok().flatten())
                            .and_then(|c| c.approval_meta_json)
                    });
                    let expected_fingerprint = meta_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok())
                        .and_then(|m| m.draft_fingerprint);
                    crate::custom_panel_tools::CustomPanelExecAuth::Approved {
                        expected_fingerprint,
                    }
                } else {
                    crate::custom_panel_tools::CustomPanelExecAuth::AutoRun
                };
                let outcome = tokio::task::spawn_blocking(move || {
                    crate::custom_panel_tools::execute_custom_panel_tool(
                        &db_path,
                        &action_name,
                        &input_owned,
                        &auth,
                    )
                })
                .await;
                match outcome {
                    Ok(res) => {
                        if let Some((spec, open_input)) = res.transient_panel {
                            shared.push(AgentEvent::OpenTransientCustomPanel {
                                chat_id,
                                spec,
                                open_panel_input_json: open_input.to_string(),
                            });
                        }
                        if let Some((reload_slug, closed_slug)) = res.notify_db {
                            shared.push(AgentEvent::CustomPanelsChanged {
                                chat_id,
                                reload_slug,
                                closed_slug,
                                open_panel_input_json: res
                                    .open_panel_input
                                    .as_ref()
                                    .map(|v| v.to_string()),
                            });
                        }
                        record_call_outcome(
                            shared,
                            chat_id,
                            call.id,
                            res.ok,
                            &res.output_json,
                            Some(&res.summary_label),
                            &[],
                        );
                    }
                    Err(e) => {
                        record_call_outcome(
                            shared,
                            chat_id,
                            call.id,
                            false,
                            &format!("Custom panel worker error: {e}"),
                            None,
                            &[],
                        );
                    }
                }
            }
            other => {
                record_call_outcome(
                    shared,
                    chat_id,
                    call.id,
                    false,
                    &format!("Unhandled background action '{other}'"),
                    None,
                    &[],
                );
            }
        },
        ActionLane::CoreShell => {
            if *cancel_rx.borrow() {
                return;
            }
            // 1) FAIL CLOSED on `mail.send_draft`: require valid ApprovalMeta + draft_fingerprint
            //    so legacy v1 approvals or unverified drafts can NEVER be sent blind!
            let effective_input_json = if call.action_name == "mail.send_draft"
                && call.gate == ActionGate::AskApproval
            {
                let meta_json = call.approval_meta_json.clone().or_else(|| {
                    AgentDb::open(&shared.db_path)
                        .ok()
                        .and_then(|db| db.get_call(call.id).ok().flatten())
                        .and_then(|c| c.approval_meta_json)
                });
                let valid_fp = meta_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok())
                    .and_then(|m| m.draft_fingerprint)
                    .filter(|fp| !fp.is_empty() && fp != "__draft_not_found_at_approval__");
                let Some(fp) = valid_fp else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        call.id,
                        false,
                        "Approval metadata missing or draft could not be inspected at approval time — please request approval again before sending.",
                        Some("Send blocked (unverified approval)"),
                        &[],
                    );
                    return;
                };
                if let Ok(mut obj) = serde_json::from_str::<Value>(&call.input_json)
                    && let Some(map) = obj.as_object_mut()
                {
                    map.insert("_expected_fingerprint".into(), Value::String(fp));
                    serde_json::to_string(&obj).unwrap_or_else(|_| call.input_json.clone())
                } else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        call.id,
                        false,
                        "Malformed mail.send_draft arguments",
                        Some("Send blocked"),
                        &[],
                    );
                    return;
                }
            } else if call.action_name == "mail.create_draft"
                && (input.get("reply_to_message_id").is_some()
                    || input.get("forward_message_id").is_some())
            {
                // 2) Reuse the real `superapp_mail` rich Reply/Reply-All/Forward preparation
                //    pipeline (preserving original sanitized HTML, inline cid: parts, full
                //    reply-all To+Cc minus self, and forwarded attachments!).
                if let Some(prepared) = prepare_mail_reply_or_forward(&shared.db_path, &input)
                    && let Ok(mut obj) = serde_json::from_str::<Value>(&call.input_json)
                    && let Some(map) = obj.as_object_mut()
                    && let Ok(prep_val) = serde_json::to_value(&prepared)
                {
                    map.insert("_prepared_draft".into(), prep_val);
                    serde_json::to_string(&obj).unwrap_or_else(|_| call.input_json.clone())
                } else {
                    call.input_json.clone()
                }
            } else {
                call.input_json.clone()
            };

            let (tx, rx) = oneshot::channel::<CoreActionReply>();
            shared
                .core_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(call.id, tx);
            shared.push(AgentEvent::ExecuteCoreAction {
                chat_id,
                run_id,
                call_id: call.id,
                action_name: call.action_name.clone(),
                input_json: effective_input_json,
            });

            let mut cancel_watch = cancel_rx.clone();
            let reply = tokio::select! {
                _ = cancel_watch.changed() => {
                    shared.core_waiters.lock().unwrap_or_else(|e| e.into_inner()).remove(&call.id);
                    return;
                }
                res = tokio::time::timeout(Duration::from_secs(30), rx) => {
                    match res {
                        Ok(Ok(r)) => r,
                        Ok(Err(_)) => CoreActionReply {
                            ok: false,
                            output_json: "UI shell dropped action reply".into(),
                            summary_label: call.summary_label.clone(),
                        },
                        Err(_) => {
                            shared.core_waiters.lock().unwrap_or_else(|e| e.into_inner()).remove(&call.id);
                            CoreActionReply {
                                ok: false,
                                output_json: "Timed out waiting for UI shell to execute action".into(),
                                summary_label: call.summary_label.clone(),
                            }
                        }
                    }
                }
            };
            if *cancel_rx.borrow() {
                return;
            }
            record_call_outcome(
                shared,
                chat_id,
                call.id,
                reply.ok,
                &reply.output_json,
                (!reply.summary_label.is_empty()).then_some(reply.summary_label.as_str()),
                &[],
            );
        }
    }
}

fn record_call_outcome(
    shared: &Arc<SharedState>,
    chat_id: i64,
    call_id: i64,
    ok: bool,
    output: &str,
    summary: Option<&str>,
    media_refs: &[StoredMediaRef],
) {
    if let Ok(db) = AgentDb::open(&shared.db_path) {
        let _ = db.update_call(
            call_id,
            if ok {
                AgentCallStatus::Done
            } else {
                AgentCallStatus::Failed
            },
            Some(output),
            summary,
            (!media_refs.is_empty()).then_some(media_refs),
            true,
        );
    }
    shared.emit_hydration_with_chat(chat_id);
}

fn write_tool_results_turn_for_turn(
    db: &AgentDb,
    chat_id: i64,
    run_id: i64,
    turn_id: i64,
) -> Result<(), String> {
    let calls: Vec<_> = db
        .calls_for_run(run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|c| c.turn_id == Some(turn_id))
        .collect();
    if calls.is_empty() {
        return Ok(());
    }
    let blocks: Vec<Value> = calls
        .into_iter()
        .map(|c| {
            let is_err = !matches!(c.status, AgentCallStatus::Done);
            let content = c
                .output_json
                .unwrap_or_else(|| if is_err { "Action did not complete".into() } else { "{}".into() });
            json!({
                "type": "tool_result",
                "tool_use_id": c.tool_use_id,
                "is_error": is_err,
                "content": content,
            })
        })
        .collect();
    db.insert_turn_raw(chat_id, Some(run_id), "tool_results", "", &blocks)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_tool_results_turn_for_run(
    db: &AgentDb,
    chat_id: i64,
    run_id: i64,
) -> Result<(), String> {
    let calls = db.calls_for_run(run_id).map_err(|e| e.to_string())?;
    if let Some(last_tid) = calls.iter().rev().find_map(|c| c.turn_id) {
        write_tool_results_turn_for_turn(db, chat_id, run_id, last_tid)?;
    }
    Ok(())
}

fn finish_failed(shared: &Arc<SharedState>, chat_id: i64, run_id: i64, err: &str) {
    if let Ok(db) = AgentDb::open(&shared.db_path)
        && db.chat_exists(chat_id)
    {
        let _ = db.update_run_status(run_id, AgentRunStatus::Failed, None, Some(err), true);
    }
    shared.emit_hydration_with_chat(chat_id);
}

fn finish_stopped(shared: &Arc<SharedState>, chat_id: i64, run_id: i64) {
    if let Ok(db) = AgentDb::open(&shared.db_path)
        && db.chat_exists(chat_id)
    {
        let _ = db.update_run_status(run_id, AgentRunStatus::Stopped, Some("stopped"), None, true);
    }
    shared.emit_hydration_with_chat(chat_id);
}

fn prepare_mail_reply_or_forward(
    db_path: &std::path::Path,
    input: &Value,
) -> Option<superapp_core::MailDraftRecord> {
    let reply_mid = input.get("reply_to_message_id").and_then(Value::as_str);
    let fwd_mid = input.get("forward_message_id").and_then(Value::as_str);
    let src_mid = reply_mid.or(fwd_mid)?;
    let is_fwd = fwd_mid.is_some();
    let reply_all = input
        .get("reply_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let db = superapp_mail::MailDb::open(db_path).ok()?;
    let (thread_subject, remote_tid, msg, raw_html) = db.get_message_for_reply(src_mid).ok()??;
    let aliases = db.list_aliases(None).unwrap_or_default();
    let image_cache = db.ready_images_map().unwrap_or_default();
    let cid_paths: HashMap<String, String> = msg
        .inline_parts
        .iter()
        .map(|p| {
            (
                superapp_mail::html::policy::normalize_cid(&p.content_id),
                p.local_path.clone(),
            )
        })
        .collect();
    let resolver = superapp_mail::html::ImageResolver {
        cid_paths,
        remote_cache: image_cache,
    };

    let mut draft = if is_fwd {
        superapp_mail::mime::prepare_forward_draft(
            &msg,
            raw_html.as_deref(),
            &thread_subject,
            &aliases,
            &resolver,
        )
    } else {
        superapp_mail::mime::prepare_reply_draft(
            &msg,
            raw_html.as_deref(),
            &thread_subject,
            Some(remote_tid),
            reply_all,
            &aliases,
            &resolver,
        )
    };

    // Apply any explicit overrides Claude supplied (keeping rich quoted HTML + attachments intact).
    if let Some(to) = input.get("to").and_then(Value::as_str)
        && !to.trim().is_empty()
    {
        draft.to = to.to_string();
    }
    if let Some(cc) = input.get("cc").and_then(Value::as_str) {
        draft.cc = cc.to_string();
    }
    if let Some(subject) = input.get("subject").and_then(Value::as_str)
        && !subject.trim().is_empty()
    {
        draft.subject = subject.to_string();
    }
    if let Some(body) = input.get("body").and_then(Value::as_str) {
        draft.body_plain = body.to_string();
    }
    Some(draft)
}

fn unwrap_meta_call(wire_name: &str, raw_input: Value) -> (String, Value) {
    if wire_name == "actions__call"
        && let Some(inner_name) = raw_input.get("name").and_then(Value::as_str)
    {
        let canonical = wire_to_canonical_name(inner_name);
        let inner_input = raw_input
            .get("input")
            .cloned()
            .unwrap_or_else(|| json!({}));
        return (canonical, inner_input);
    }
    (wire_to_canonical_name(wire_name), raw_input)
}

fn format_initial_call_label(canonical_name: &str, input: &Value) -> String {
    match canonical_name {
        "sql.query" => {
            let q = input
                .get("sql")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let short: String = q.chars().take(60).collect();
            format!("SQL · {short}")
        }
        "sql.schema" => "Inspect SQL schema".into(),
        "panels.open" => {
            let kind = input.get("kind").and_then(Value::as_str).unwrap_or("panel");
            format!("Open {kind}")
        }
        "panels.close" => "Close panel".into(),
        "panels.move_to_sidebar" => "Move panel to sidebar".into(),
        "panels.list" => "List open panels".into(),
        "panels.context" => "Read panel context".into(),
        "mail.archive" => "Archive mail".into(),
        "mail.trash" => "Move mail to Trash".into(),
        "mail.spam" => "Mark mail as Spam".into(),
        "mail.set_read" => {
            if input.get("unread").and_then(Value::as_bool) == Some(true) {
                "Mark mail unread".into()
            } else {
                "Mark mail read".into()
            }
        }
        "mail.create_draft" => "Create email draft".into(),
        "mail.update_draft" => "Update email draft".into(),
        "mail.discard_draft" => "Discard email draft".into(),
        "mail.send_draft" => "Send email draft".into(),
        "mail.permanent_delete" => "Permanently delete mail".into(),
        "mail.read_attachment" => "Read mail attachment".into(),
        "custom_panels.guide" => "Read custom panels guide".into(),
        "custom_panels.list" => "List custom panels".into(),
        "custom_panels.get" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Read custom.{slug}")
        }
        "custom_panels.check" => "Check custom panel".into(),
        "custom_panels.open_transient" => {
            let title = input.get("title").and_then(Value::as_str).unwrap_or("");
            if title.is_empty() {
                "Open transient panel".into()
            } else {
                format!("Open transient · {title}")
            }
        }
        "custom_panels.create" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Create custom.{slug}")
        }
        "custom_panels.update" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Update custom.{slug}")
        }
        "custom_panels.rollback" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Rollback custom.{slug}")
        }
        "custom_panels.set_enabled" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Toggle custom.{slug}")
        }
        "custom_panels.delete" => {
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("");
            format!("Delete custom.{slug}")
        }
        other => other.to_string(),
    }
}
