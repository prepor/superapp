//! Background `AgentEngine` runtime hosting Anthropic Messages SSE streaming, progressive
//! tool discovery (`tool_search_tool_regex` + automatic 4-tool fallback), read-only SQLite
//! tools, mail attachment reading, CoreShell action round-trips, off-UI-thread Mail draft
//! persistence, single-owner-per-run approval gates, and multi-device sync reconciliation.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use superapp_core::{
    ActionGate, ActionLane, AgentCallStatus, AgentHydration, AgentRunStatus, AgentSendPill,
    AgentStreamTail, CustomPanelAiFormat, CustomPanelAiOutcome, CustomPanelAiRequest,
    CustomPanelAiToolMode, CustomPanelAiUsage, DEFAULT_AGENT_MODEL, Effect, agent_model_option,
    default_registry, wire_to_canonical_name,
};
use superapp_mail::CredentialStore;
use superapp_storage::{
    ReadOnlyQueryOpts, execute_readonly_sql, query::query_output_to_json, validate_json_schema,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::anthropic::{
    AnthropicError, BuildMessagesOpts, DEFAULT_ANTHROPIC_BASE_URL, StreamTurnOpts,
    build_messages_for_request, stream_messages_turn, stream_messages_turn_with_opts,
    verify_api_key,
};
use crate::attachments::read_mail_attachment;
use crate::credentials::AgentCredentialStore;
use crate::db::{
    AgentDb, ApprovalClaimOutcome, ApprovalMeta, DEFAULT_FTS_PROJECTOR_CHUNK, StoredMediaRef,
    migrate_agents_schema_at_startup,
};
use crate::prompt::{
    ToolWireMode, build_panel_ai_system_prompt, build_panel_ai_tools, freeze_context_pill,
    is_panel_ai_action_allowed, is_panel_ai_side_effect_action,
};

const MAX_TOOL_ROUNDS_PER_RUN: usize = 20;

#[derive(Clone, Debug)]
pub struct AgentEngineConfig {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub anthropic_base_url: String,
    /// When `true` (configured sync account before initial pull finishes), startup defers
    /// durable `sweep_interrupted_runs` until `notify_sync_catchup_complete()` is called
    /// (`docs/SYNC_SPEC.md` §5.5 / §6.4).
    pub defer_startup_sweep: bool,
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
            defer_startup_sweep: false,
        }
    }

    pub fn android(data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cache_dir,
            anthropic_base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
            defer_startup_sweep: false,
        }
    }

    pub fn for_test(data_dir: PathBuf, cache_dir: PathBuf, anthropic_base_url: String) -> Self {
        Self {
            data_dir,
            cache_dir,
            anthropic_base_url,
            defer_startup_sweep: false,
        }
    }
}

/// Asynchronous events pushed by [`AgentEngine`] back to the Desktop or Android host shell.
#[derive(Clone, Debug)]
pub enum AgentEvent {
    Hydrated(AgentHydration),
    /// Emitted when sending in a blank `agent.session(new)` panel creates a persisted chat UUIDv7,
    /// telling `ShellState` to re-key that panel from `new` -> `chat:<uuid>`.
    ChatCreated {
        panel_id: u64,
        chat_id: String,
    },
    /// Throttled live streaming thinking/text delta while Claude is responding.
    StreamDelta {
        chat_id: String,
        tail: AgentStreamTail,
    },
    /// Requests the host UI thread to execute a synchronous `CoreShell` action (`panels.*`,
    /// `mail.archive`, `mail.create_draft`, `mail.send_draft`, etc.) on `ShellState` and reply
    /// via `Effect::AgentCoreActionResult`.
    ExecuteCoreAction {
        chat_id: String,
        run_id: String,
        call_id: String,
        action_name: String,
        input_json: String,
    },
    /// Emitted when an agent tool creates, updates, rolls back, toggles, or deletes a custom panel.
    CustomPanelsChanged {
        chat_id: String,
        reload_slug: Option<String>,
        closed_slug: Option<String>,
        /// Optional `panels.open` JSON payload to open a newly created custom panel beside chat.
        open_panel_input_json: Option<String>,
    },
    /// Emitted when `custom_panels.open_transient` opens or updates an ephemeral in-memory panel.
    OpenTransientCustomPanel {
        chat_id: String,
        spec: superapp_core::TransientCustomPanelSpec,
        open_panel_input_json: String,
    },
    EffectOutcome {
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    },
}

/// Request passed from Desktop/Android shells to [`AgentEngine::run_panel_ai`] when a mounted
/// custom panel invokes `ai.ask(...)`.
#[derive(Clone, Debug)]
pub struct PanelAiRunRequest {
    pub panel_id: u64,
    pub generation: u64,
    pub slug: String,
    pub title: String,
    pub transient: bool,
    pub from_user_gesture: bool,
    pub request: CustomPanelAiRequest,
    /// Pre-resolved panel context pills extracted from `superapp://panel/...` links in `prompt`.
    pub pills: Vec<AgentSendPill>,
}

#[derive(Clone, Debug)]
struct PanelAiPolicy {
    origin_slug: String,
    origin_transient: bool,
    tool_mode: CustomPanelAiToolMode,
    from_user_gesture: bool,
}

type PanelAiCallback = Box<dyn FnOnce(CustomPanelAiOutcome) + Send + 'static>;

enum EngineCmd {
    ExecuteEffect {
        effect_id: Option<u64>,
        effect: Effect,
    },
    RunPanelAi {
        req: PanelAiRunRequest,
        on_complete: PanelAiCallback,
    },
    CancelPanelAi {
        panel_id: u64,
        generation: Option<u64>,
    },
    SetOpenChats(Vec<String>),
    ExternalDbChange {
        touched_tables: BTreeSet<String>,
        touched_chat_ids: BTreeSet<String>,
    },
    SyncCatchupComplete,
    DeviceIdentityRotated {
        old_device_id: String,
    },
    Shutdown,
}

/// Read-only terminal output request routed from `terminal.read` to the host platform bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalReadRequest {
    pub session_id: Option<String>,
    pub panel_id: Option<u64>,
    pub tail_lines: usize,
    pub max_bytes: usize,
    pub screen_only: bool,
}

/// Read-only terminal output payload returned by the host platform bridge.
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct TerminalReadResponse {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub total_rows: usize,
    pub returned_rows: usize,
    pub truncated: bool,
    pub password_input: bool,
    pub text: String,
}

/// Live terminal inspection payload returned by the desktop bridge for pre-flight checks
/// and `terminal.exec` approval previews.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalInspectResponse {
    pub session_id: String,
    pub title: String,
    pub foreground_command: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    pub status: Option<String>,
    pub alt_screen: bool,
    pub password_input: bool,
    pub foreground_is_child: bool,
}

/// Command injection request routed from `terminal.exec` (post-approval) to the desktop bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalExecRequest {
    pub session_id: String,
    pub command: String,
    pub enter: bool,
}

/// Immediate start snapshot returned when a command is injected into a live PTY session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalExecStartResponse {
    pub session_id: String,
    pub output_seq_before: u64,
    pub output_seq_after: u64,
    pub foreground_is_child: bool,
}

/// Lightweight poll snapshot used while waiting asynchronously for a command to settle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalExecPollResponse {
    pub output_seq: u64,
    pub foreground_is_child: bool,
    pub finished: bool,
    pub alt_screen: bool,
    pub password_input: bool,
    pub foreground_command: String,
}

/// Structured result payload returned by `terminal.exec` to the agent.
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct TerminalExecResponse {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub foreground_command: String,
    pub running: bool,
    pub still_running: bool,
    pub settled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub total_rows: usize,
    pub returned_rows: usize,
    pub truncated: bool,
    pub password_input: bool,
    pub text: String,
}

/// Platform-injected terminal bridge (`Some` on macOS desktop, `None` on Android).
/// Kept behind a trait so `superapp-agents` and `superapp-android-jni` carry zero dependency on
/// `superapp-terminal`, `libghostty-vt`, or `portable-pty`.
pub trait TerminalReadBridge: Send + Sync {
    fn read_terminal(&self, req: TerminalReadRequest) -> Result<TerminalReadResponse, String>;

    fn inspect_terminal(
        &self,
        _session_id: Option<String>,
        _panel_id: Option<u64>,
    ) -> Result<TerminalInspectResponse, String> {
        Err("Terminal inspection is not supported on this platform.".into())
    }

    fn exec_terminal(&self, _req: TerminalExecRequest) -> Result<TerminalExecStartResponse, String> {
        Err("Terminal command execution is not supported on this platform.".into())
    }

    fn poll_terminal_exec(&self, _session_id: &str) -> Result<TerminalExecPollResponse, String> {
        Err("Terminal state polling is not supported on this platform.".into())
    }
}

fn validate_terminal_exec_command(command: &str) -> Result<(), String> {
    if command.is_empty() {
        return Err("Command must not be empty.".into());
    }
    if command.len() > 8192 {
        return Err("Command exceeds maximum allowed length (8192 bytes).".into());
    }
    if let Some(bad) = command
        .chars()
        .find(|&c| c.is_control() && c != '\t' && c != '\n')
    {
        return Err(format!(
            "Command contains disallowed control character (U+{:04X}); only printable text, tabs, and newlines are allowed.",
            bad as u32
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = superapp_storage::sync_meta::sha256_bytes(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn build_terminal_exec_approval_meta(
    info: &TerminalInspectResponse,
    panel_id: Option<u64>,
    command: &str,
    enter: bool,
) -> ApprovalMeta {
    let cmd_preview = if command.chars().count() > 2000 {
        let clipped: String = command.chars().take(2000).collect();
        format!("{clipped}… ({} bytes total)", command.len())
    } else {
        command.to_string()
    };
    let mut fields = vec![("Command".into(), cmd_preview)];
    if !enter {
        fields.push(("Enter".into(), "no (send text without pressing Enter)".into()));
    }
    let term_label = match panel_id {
        Some(pid) => format!("{} ({}) · panel #{pid}", info.title, info.session_id),
        None => format!("{} ({})", info.title, info.session_id),
    };
    fields.push(("Terminal".into(), term_label));
    if !info.cwd.trim().is_empty() {
        fields.push(("Directory".into(), info.cwd.clone()));
    }
    if info.foreground_is_child && !info.foreground_command.trim().is_empty() {
        fields.push((
            "Foreground".into(),
            format!("{} (currently running)", info.foreground_command),
        ));
    }
    ApprovalMeta {
        fields,
        draft_fingerprint: None,
        target_session_id: Some(info.session_id.clone()),
        command_sha256: Some(sha256_hex(command.as_bytes())),
    }
}

struct CoreActionReply {
    ok: bool,
    output_json: String,
    summary_label: String,
}

struct PanelAiActiveEntry {
    cancel_tx: watch::Sender<bool>,
    chat_run: Option<(String, String)>,
}

type PanelAiRunMap = HashMap<(u64, u64), HashMap<u64, PanelAiActiveEntry>>;

struct SharedState {
    db_path: PathBuf,
    attachments_dir: PathBuf,
    anthropic_base_url: String,
    creds: Arc<dyn AgentCredentialStore>,
    mail_creds: Option<Arc<dyn CredentialStore>>,
    calendar_engine: Mutex<Option<Arc<superapp_calendar::CalendarEngine>>>,
    events: Arc<Mutex<Vec<AgentEvent>>>,
    on_wake: Arc<dyn Fn() + Send + Sync>,
    on_db_mutated: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    notes_engine: Mutex<Option<Arc<superapp_notes::NotesEngine>>>,
    terminal_reader: Mutex<Option<Arc<dyn TerminalReadBridge>>>,
    rss_engine: Mutex<Option<Arc<superapp_rss::RssEngine>>>,
    files_engine: Mutex<Option<Arc<superapp_files::FilesEngine>>>,
    defer_startup_sweep: AtomicBool,
    fts_drain_running: AtomicBool,
    open_chats: Mutex<HashSet<String>>,
    settings_status: Mutex<Option<String>>,
    cached_key_status: Mutex<(bool, String)>,
    cached_default_model: Mutex<String>,
    /// Enforces at most one live worker run per `chat_id` (`chat_id -> run_id`, `""` while reserving).
    active_runs: Mutex<HashMap<String, String>>,
    /// Reserves blank `agent.session(new)` panels while a new chat is freezing context pills /
    /// creating its DB row so duplicate sends from the same new composer cannot spawn two chats.
    pending_new_panels: Mutex<HashSet<u64>>,
    chat_cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    run_cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    core_waiters: Mutex<HashMap<String, oneshot::Sender<CoreActionReply>>>,
    approval_waiters: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Active custom-panel AI runs keyed by `(panel_id, generation)` -> `{ slot_id -> entry }`
    /// registered synchronously BEFORE spawning `run_panel_ai_flow` so unmount/reload cancels
    /// even pre-DB context-freezing runs with zero race window.
    panel_ai_runs: Mutex<PanelAiRunMap>,
    next_panel_ai_slot_id: std::sync::atomic::AtomicU64,
    fallback_models: Mutex<HashSet<String>>,
    http: reqwest::Client,
}

/// RAII guard owning the single active run slot for a chat (or pending new-chat panel) AND
/// registering its cancellation channel synchronously BEFORE spawning any background task.
struct ChatRunGuard {
    shared: Arc<SharedState>,
    panel_id: Option<u64>,
    chat_id: Option<String>,
    run_id: Option<String>,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
}

impl ChatRunGuard {
    fn for_chat(shared: Arc<SharedState>, chat_id: String, run_id: Option<String>) -> Option<Self> {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        Self::for_chat_with_cancel(shared, chat_id, run_id, cancel_tx, cancel_rx)
    }

    fn for_chat_with_cancel(
        shared: Arc<SharedState>,
        chat_id: String,
        run_id: Option<String>,
        cancel_tx: watch::Sender<bool>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Option<Self> {
        let slot_val = run_id.clone().unwrap_or_default();
        let mut active = shared.active_runs.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&chat_id) {
            return None;
        }
        active.insert(chat_id.clone(), slot_val);
        drop(active);

        shared
            .chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id.clone(), cancel_tx.clone());
        if let Some(ref rid) = run_id
            && !rid.is_empty()
        {
            shared
                .run_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(rid.clone(), cancel_tx.clone());
        }
        Some(Self {
            shared,
            panel_id: None,
            chat_id: Some(chat_id),
            run_id: run_id.filter(|r| !r.is_empty()),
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

    fn bind_chat_and_run(&mut self, chat_id: String, run_id: String) {
        self.shared
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id.clone(), run_id.clone());
        self.shared
            .chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(chat_id.clone(), self.cancel_tx.clone());
        self.shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.clone(), self.cancel_tx.clone());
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

    fn bind_run(&mut self, run_id: String) {
        if let Some(ref cid) = self.chat_id {
            self.shared
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(cid.clone(), run_id.clone());
        }
        self.shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.clone(), self.cancel_tx.clone());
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
        if let Some(ref rid) = self.run_id {
            self.shared
                .run_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(rid);
        }
        if let Some(ref cid) = self.chat_id {
            let mut active = self
                .shared
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let expected = self.run_id.as_deref().unwrap_or("");
            if active.get(cid).map(String::as_str) == Some(expected) {
                active.remove(cid);
                drop(active);
                self.shared
                    .chat_cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(cid);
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

    fn kick_sync(&self) {
        if let Some(cb) = self
            .on_db_mutated
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            cb();
        }
    }

    fn active_run_id_set(&self) -> HashSet<String> {
        self.active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|r| !r.is_empty())
            .cloned()
            .collect()
    }

    fn refresh_cached_creds(&self) {
        let key_status = match self.creds.get_api_key() {
            Some((_, src)) => (true, src),
            None => (false, "Not configured".into()),
        };
        let default_model = AgentDb::open(&self.db_path)
            .ok()
            .and_then(|db| db.get_synced_default_model())
            .unwrap_or_else(|| self.creds.get_default_model());
        *self
            .cached_key_status
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = key_status;
        *self
            .cached_default_model
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = default_model;
    }

    fn refresh_cached_default_model_from_db(&self) {
        if let Ok(db) = AgentDb::open(&self.db_path)
            && let Some(model) = db.get_synced_default_model()
        {
            *self
                .cached_default_model
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = model;
        }
    }

    fn emit_hydration(&self) {
        let open: Vec<String> = self
            .open_chats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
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
        let defer = self.defer_startup_sweep.load(Ordering::Acquire);
        let active_set = self.active_run_id_set();
        if let Ok(db) = AgentDb::open(&self.db_path)
            && let Ok(hyd) = db.hydrate(
                &open,
                has_key,
                source,
                default_model,
                settings_status,
                defer,
                &active_set,
            )
        {
            self.push(AgentEvent::Hydrated(hyd));
        }
    }

    fn emit_hydration_with_chat(&self, chat_id: &str) {
        if let Ok(db) = AgentDb::open(&self.db_path)
            && db.chat_exists(chat_id)
            && !db.is_panel_origin_chat(chat_id).unwrap_or(false)
        {
            self.open_chats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(chat_id.to_string());
        }
        self.emit_hydration();
    }

    fn schedule_fts_drain(self: &Arc<Self>) {
        if self
            .fts_drain_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let db_path = shared.db_path.clone();
                let more = tokio::task::spawn_blocking(move || {
                    AgentDb::open(&db_path)
                        .and_then(|db| db.project_dirty_fts_chunk(DEFAULT_FTS_PROJECTOR_CHUNK))
                        .unwrap_or(false)
                })
                .await
                .unwrap_or(false);
                if !more {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            shared.fts_drain_running.store(false, Ordering::Release);
        });
    }

    fn cancel_run_and_drop_waiters(
        &self,
        chat_id: Option<&str>,
        run_id: &str,
        db: Option<&AgentDb>,
    ) {
        if let Some(cid) = chat_id {
            let matches_active = self
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(cid)
                .is_some_and(|active_rid| active_rid.is_empty() || active_rid == run_id);
            if matches_active
                && let Some(tx) = self
                    .chat_cancels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(cid)
            {
                let _ = tx.send(true);
            }
        }
        if let Some(tx) = self
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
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
        // Single startup migration barrier (`v2 -> v3` UUIDv7) BEFORE opening any worker DB!
        migrate_agents_schema_at_startup(&db_path, &config.data_dir)
            .map_err(|e| format!("agents schema migration failed: {e}"))?;

        let attachments_dir = config.cache_dir.join("attachments");
        let _ = std::fs::create_dir_all(&attachments_dir);

        let initial_db =
            AgentDb::open(&db_path).map_err(|e| format!("agent db open failed: {e}"))?;
        let local_dev = initial_db
            .local_device_id()
            .map_err(|e| format!("failed reading sync device_id: {e}"))?;

        let mut startup_refused_calls: Vec<(String, String, String)> = Vec::new();
        if !config.defer_startup_sweep {
            let _ = initial_db.sweep_interrupted_runs(&local_dev, &HashSet::new());
            if let Ok(rec) = initial_db.reconcile_pending_remote_signals(&local_dev) {
                startup_refused_calls = rec.refused_calls;
            }
        }

        let (has_key, source) = match creds.get_api_key() {
            Some((_, src)) => (true, src),
            None => (false, "Not configured".into()),
        };
        let default_model = initial_db
            .get_synced_default_model()
            .unwrap_or_else(|| creds.get_default_model());
        let initial_hyd = initial_db
            .hydrate(
                &[],
                has_key,
                source.clone(),
                default_model.clone(),
                None,
                config.defer_startup_sweep,
                &HashSet::new(),
            )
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
            calendar_engine: Mutex::new(None),
            events: Arc::clone(&events),
            on_wake: Arc::new(on_wake),
            on_db_mutated: Mutex::new(None),
            notes_engine: Mutex::new(None),
            terminal_reader: Mutex::new(None),
            rss_engine: Mutex::new(None),
            files_engine: Mutex::new(None),
            defer_startup_sweep: AtomicBool::new(config.defer_startup_sweep),
            fts_drain_running: AtomicBool::new(false),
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
            panel_ai_runs: Mutex::new(HashMap::new()),
            next_panel_ai_slot_id: std::sync::atomic::AtomicU64::new(1),
            fallback_models: Mutex::new(HashSet::new()),
            http,
        });

        let shared_worker = Arc::clone(&shared);
        rt.spawn(async move {
            // Drain any pending FTS cleanup/rebuild left from a previous run.
            shared_worker.schedule_fts_drain();
            // Settle any locally owned calls that had persisted `remote_decision = 'refused'` before restart!
            for (cid, rid, call_id) in startup_refused_calls {
                settle_remote_refusal(&shared_worker, cid, rid, call_id);
            }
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

    /// Registers a wake callback invoked after every committed Agent DB write (wired to `SyncEngine::kick()`).
    pub fn set_on_db_mutated(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self
            .shared
            .on_db_mutated
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    /// Registers the shared `NotesEngine` so `notes.*` agent tools flush pending editor typing,
    /// refresh open editors live, and `sql.query` fences behind local Notes autosaves.
    pub fn set_notes_engine(&self, notes: Arc<superapp_notes::NotesEngine>) {
        *self
            .shared
            .notes_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(notes);
    }

    /// Registers the desktop terminal bridge used by `terminal.read` and `terminal.exec`.
    /// Left unset (`None`) on Android so terminal actions return `platform_unsupported`.
    pub fn set_terminal_reader(&self, reader: Arc<dyn TerminalReadBridge>) {
        *self
            .shared
            .terminal_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(reader);
    }

    /// Attaches the host `CalendarEngine` so `BackgroundWorker` `calendar.*` actions execute
    /// directly against live Google Calendar v3 + unified `superapp.db`.
    pub fn set_calendar_engine(&self, engine: Arc<superapp_calendar::CalendarEngine>) {
        *self
            .shared
            .calendar_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    /// Mounts the host's `FilesEngine` so `files.*` agent tools execute through the same
    /// atomic `Disk` capability and immediately refresh open Files panels.
    pub fn set_files_engine(&self, engine: Arc<superapp_files::FilesEngine>) {
        *self
            .shared
            .files_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(engine);
    }

    /// Attaches the live [`superapp_rss::RssEngine`] so `rss.*` agent tools serialize through its
    /// single actor, push UI hydration, and trigger background refreshes + sync immediately.
    pub fn set_rss_engine(&self, rss: Arc<superapp_rss::RssEngine>) {
        *self
            .shared
            .rss_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(rss);
    }
    /// Returns `true` iff `call_id` is still actively awaited by an uncancelled, non-deleted `run_id`
    /// (verifying both in-memory waiters/cancels AND durable SQLite `cancel_requested_hlc == 0`).
    pub fn is_call_live(&self, run_id: &str, call_id: &str) -> bool {
        let has_waiter = self
            .shared
            .core_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(call_id);
        if !has_waiter {
            return false;
        }
        let not_cancelled = self
            .shared
            .run_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .is_some_and(|tx| !*tx.borrow());
        if !not_cancelled {
            return false;
        }
        AgentDb::open(&self.db_path)
            .and_then(|db| {
                let dev = db.local_device_id()?;
                db.is_origin_run_uncancelled(run_id, &dev)
            })
            .unwrap_or(false)
    }

    pub fn dispatch_effect(&self, effect_id: Option<u64>, effect: Effect) {
        let _ = self.tx.send(EngineCmd::ExecuteEffect { effect_id, effect });
    }

    /// Launches a custom-panel-initiated AI run backed by a local-only inspectable `agent_chats`
    /// transcript, enforcing capability tool filters, non-user-gesture approval elevation, native
    /// panel approval cards, and optional JSON Schema structured output validation.
    pub fn run_panel_ai(
        &self,
        req: PanelAiRunRequest,
        on_complete: impl FnOnce(CustomPanelAiOutcome) + Send + 'static,
    ) {
        let cb: PanelAiCallback = Box::new(on_complete);
        if let Err(mpsc::error::SendError(EngineCmd::RunPanelAi { on_complete, .. })) =
            self.tx.send(EngineCmd::RunPanelAi {
                req,
                on_complete: cb,
            })
        {
            on_complete(CustomPanelAiOutcome::err(
                "engine_stopped",
                "AgentEngine is not running",
            ));
        }
    }

    /// Cancels any active AI runs (and clears pending approval cards) belonging to a custom panel
    /// that was unmounted or hot-reloaded.
    pub fn cancel_panel_ai(&self, panel_id: u64, generation: Option<u64>) {
        let _ = self.tx.send(EngineCmd::CancelPanelAi {
            panel_id,
            generation,
        });
    }

    pub fn set_open_chats(&self, chat_ids: Vec<String>) {
        let _ = self.tx.send(EngineCmd::SetOpenChats(chat_ids));
    }

    /// Invoked by `SyncEngine` whenever remote batches modify `superapp.db` (`docs/SYNC_SPEC.md` §6.4).
    pub fn notify_external_db_change(
        &self,
        touched_tables: BTreeSet<String>,
        touched_chat_ids: BTreeSet<String>,
    ) {
        let _ = self.tx.send(EngineCmd::ExternalDbChange {
            touched_tables,
            touched_chat_ids,
        });
    }

    /// Invoked by `SyncEngine` once initial / post-restore pull reaches `has_more == false` and
    /// `sync_staging` is empty, releasing the durable startup sweep barrier (§5.5 / §6.4).
    pub fn notify_sync_catchup_complete(&self) {
        let _ = self.tx.send(EngineCmd::SyncCatchupComplete);
    }

    /// Invoked by `SyncEngine` after genuine clone rotation: aborts ONLY local in-memory workers
    /// running under `old_device_id` without emitting any synced `cancel_requested_hlc` (§3.5).
    pub fn notify_device_identity_rotated(&self, old_device_id: String) {
        let _ = self
            .tx
            .send(EngineCmd::DeviceIdentityRotated { old_device_id });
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
            EngineCmd::RunPanelAi { req, on_complete } => {
                // Register pre-spawn cancellation slot SYNCHRONOUSLY before `tokio::spawn` so
                // a `CancelPanelAi` arriving while freezing context pills or creating DB rows
                // can NEVER miss this run!
                let slot_id = shared
                    .next_panel_ai_slot_id
                    .fetch_add(1, Ordering::Relaxed);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let slot = PanelAiRunSlot::register_pre_spawn(
                    Arc::clone(&shared),
                    req.panel_id,
                    req.generation,
                    slot_id,
                    cancel_tx.clone(),
                );
                let shared_c = Arc::clone(&shared);
                tokio::spawn(async move {
                    run_panel_ai_flow(shared_c, req, slot, cancel_tx, cancel_rx, on_complete).await;
                });
            }
            EngineCmd::CancelPanelAi {
                panel_id,
                generation,
            } => {
                let to_cancel: Vec<PanelAiActiveEntry> = {
                    let mut map = shared
                        .panel_ai_runs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let keys: Vec<(u64, u64)> = map
                        .keys()
                        .copied()
                        .filter(|&(pid, panel_gen)| {
                            pid == panel_id && generation.is_none_or(|g| g == panel_gen)
                        })
                        .collect();
                    let mut out = Vec::new();
                    for k in keys {
                        if let Some(entries) = map.remove(&k) {
                            out.extend(entries.into_values());
                        }
                    }
                    out
                };
                if !to_cancel.is_empty() {
                    let db_opt = AgentDb::open(&shared.db_path).ok();
                    let mut cancelled_any_persisted = false;
                    for entry in &to_cancel {
                        let _ = entry.cancel_tx.send(true);
                        if let Some((ref cid, ref rid)) = entry.chat_run {
                            shared.cancel_run_and_drop_waiters(Some(cid), rid, db_opt.as_ref());
                            cancelled_any_persisted = true;
                        }
                    }
                    if cancelled_any_persisted {
                        shared.emit_hydration();
                    }
                }
            }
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
            EngineCmd::ExternalDbChange {
                touched_tables,
                touched_chat_ids,
            } => {
                if touched_tables.contains("app_prefs") {
                    shared.refresh_cached_default_model_from_db();
                }
                if !touched_chat_ids.is_empty()
                    && let Ok(db) = AgentDb::open(&shared.db_path)
                {
                    let mut open = shared
                        .open_chats
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for cid in &touched_chat_ids {
                        if !db.chat_exists(cid) {
                            open.remove(cid);
                        }
                    }
                }
                reconcile_and_apply_remote_signals(&shared);
                shared.schedule_fts_drain();
                shared.emit_hydration();
            }
            EngineCmd::SyncCatchupComplete => {
                shared.defer_startup_sweep.store(false, Ordering::Release);
                if let Ok(db) = AgentDb::open(&shared.db_path)
                    && let Ok(dev) = db.local_device_id()
                {
                    let active = shared.active_run_id_set();
                    if let Ok(swept) = db.sweep_interrupted_runs(&dev, &active)
                        && swept > 0
                    {
                        shared.kick_sync();
                    }
                }
                reconcile_and_apply_remote_signals(&shared);
                shared.schedule_fts_drain();
                shared.emit_hydration();
            }
            EngineCmd::DeviceIdentityRotated { old_device_id } => {
                // §3.5: Abort local in-memory workers for `old_device_id` ONLY — NEVER emit
                // a synced `cancel_requested_hlc`!
                if let Ok(db) = AgentDb::open(&shared.db_path) {
                    let active_pairs: Vec<(String, String)> = shared
                        .active_runs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .filter(|(_, r)| !r.is_empty())
                        .map(|(c, r)| (c.clone(), r.clone()))
                        .collect();
                    for (cid, rid) in active_pairs {
                        if let Ok(Some(meta)) = db.get_run_meta(&rid)
                            && meta.origin_device_id == old_device_id
                        {
                            shared.cancel_run_and_drop_waiters(Some(&cid), &rid, Some(&db));
                        }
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

fn reconcile_and_apply_remote_signals(shared: &Arc<SharedState>) {
    let Ok(db) = AgentDb::open(&shared.db_path) else {
        return;
    };
    let Ok(dev) = db.local_device_id() else {
        return;
    };
    let Ok(rec) = db.reconcile_pending_remote_signals(&dev) else {
        return;
    };
    let mut mutated = !rec.stopped_runs.is_empty();
    for (cid, rid) in rec.stopped_runs {
        shared.cancel_run_and_drop_waiters(Some(&cid), &rid, Some(&db));
    }
    drop(db);
    for (cid, rid, call_id) in rec.refused_calls {
        settle_remote_refusal(shared, cid, rid, call_id);
        mutated = true;
    }
    if mutated {
        shared.kick_sync();
    }
}

fn settle_remote_refusal(
    shared: &Arc<SharedState>,
    chat_id: String,
    run_id: String,
    call_id: String,
) {
    let Ok(db) = AgentDb::open(&shared.db_path) else {
        return;
    };
    let Ok(dev) = db.local_device_id() else {
        return;
    };
    let claim = db.claim_approval_resolution(&run_id, &call_id, false, &dev);
    drop(db);
    if !matches!(claim, Ok(ApprovalClaimOutcome::Claimed)) {
        return;
    }
    shared.kick_sync();
    let waiter = shared
        .approval_waiters
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&call_id);
    if let Some(tx) = waiter {
        let _ = tx.send(false);
    } else if let Some(guard) =
        ChatRunGuard::for_chat(Arc::clone(shared), chat_id.clone(), Some(run_id.clone()))
    {
        let shared_c = Arc::clone(shared);
        tokio::spawn(async move {
            resume_persisted_approval(shared_c, guard, chat_id, run_id, call_id, false).await;
        });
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
            let guard = if let Some(ref cid) = chat_id {
                let Some(g) = ChatRunGuard::for_chat(Arc::clone(shared), cid.clone(), None) else {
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
            let mut outcome_msg = "Stopped agent run".to_string();
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let local_dev = db.local_device_id().unwrap_or_default();
                let is_remote = db
                    .get_run_meta(&run_id)
                    .ok()
                    .flatten()
                    .is_some_and(|m| !m.origin_device_id.is_empty() && m.origin_device_id != local_dev);

                if is_remote {
                    // Single-owner-per-run law (§6.4): non-origin writes sticky monotone Stop request ONLY!
                    let _ = db.request_remote_stop(&chat_id, &run_id);
                    shared.kick_sync();
                    outcome_msg = "Requested remote device to stop run".into();
                } else {
                    shared.cancel_run_and_drop_waiters(Some(&chat_id), &run_id, Some(&db));
                    if let Ok(calls) = db.calls_for_run(&run_id) {
                        for c in calls {
                            if matches!(
                                c.status,
                                AgentCallStatus::Pending
                                    | AgentCallStatus::AwaitingApproval
                                    | AgentCallStatus::Running
                            ) {
                                let _ = db.update_call(
                                    &chat_id,
                                    &c.id,
                                    AgentCallStatus::Cancelled,
                                    Some("Cancelled: stopped by user"),
                                    None,
                                    None,
                                    true,
                                );
                            }
                        }
                    }
                    let _ = db.update_run_status(
                        &run_id,
                        AgentRunStatus::Stopped,
                        Some("stopped"),
                        None,
                        true,
                    );
                    shared.kick_sync();
                }
            } else {
                shared.cancel_run_and_drop_waiters(Some(&chat_id), &run_id, None);
            }
            shared.emit_hydration_with_chat(&chat_id);
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: outcome_msg,
            });
        }
        Effect::AgentRetryRun { chat_id } => {
            let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id.clone(), None)
            else {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "A run is already active for this chat.".into(),
                });
                shared.emit_hydration_with_chat(&chat_id);
                return;
            };
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                start_retry_or_continue(shared_c, effect_id, guard, chat_id, false).await;
            });
        }
        Effect::AgentContinueRun { chat_id } => {
            let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id.clone(), None)
            else {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "A run is already active for this chat.".into(),
                });
                shared.emit_hydration_with_chat(&chat_id);
                return;
            };
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                start_retry_or_continue(shared_c, effect_id, guard, chat_id, true).await;
            });
        }
        Effect::AgentContinueHere {
            chat_id,
            remote_run_id,
        } => {
            // §6.4 Offline origin takeover: write remote stop signal on old run, then launch a
            // brand-new locally owned run (NEVER mutating old run's status/turns!).
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.request_remote_stop(&chat_id, &remote_run_id);
                shared.kick_sync();
            }
            let Some(guard) = ChatRunGuard::for_chat(Arc::clone(shared), chat_id.clone(), None)
            else {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "A run is already active for this chat.".into(),
                });
                shared.emit_hydration_with_chat(&chat_id);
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
            let db = match AgentDb::open(&shared.db_path) {
                Ok(db) => db,
                Err(e) => {
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: format!("Agent DB open failed: {e}"),
                    });
                    return;
                }
            };
            let local_dev = db.local_device_id().unwrap_or_default();
            let is_remote = db
                .get_run_meta(&run_id)
                .ok()
                .flatten()
                .is_some_and(|m| !m.origin_device_id.is_empty() && m.origin_device_id != local_dev);

            if is_remote {
                if allow {
                    shared.emit_hydration_with_chat(&chat_id);
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Allow is only permitted on the device owning this run.".into(),
                    });
                    return;
                }
                let _ = db.request_remote_refuse(&chat_id, &run_id, &call_id);
                shared.kick_sync();
                shared.emit_hydration_with_chat(&chat_id);
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: true,
                    message: "Refusal requested on origin device".into(),
                });
                return;
            }

            let claim = db
                .claim_approval_resolution(&run_id, &call_id, allow, &local_dev)
                .unwrap_or(ApprovalClaimOutcome::AlreadyResolved);
            drop(db);

            match claim {
                ApprovalClaimOutcome::Claimed => {
                    shared.kick_sync();
                    let waiter = shared
                        .approval_waiters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&call_id);
                    if let Some(tx) = waiter {
                        let _ = tx.send(allow);
                    } else if let Some(guard) = ChatRunGuard::for_chat(
                        Arc::clone(shared),
                        chat_id.clone(),
                        Some(run_id.clone()),
                    ) {
                        let shared_c = Arc::clone(shared);
                        tokio::spawn(async move {
                            resume_persisted_approval(
                                shared_c, guard, chat_id, run_id, call_id, allow,
                            )
                            .await;
                        });
                    } else {
                        shared.emit_hydration_with_chat(&chat_id);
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
                ApprovalClaimOutcome::BlockedByRemoteStop => {
                    shared.kick_sync();
                    shared.cancel_run_and_drop_waiters(Some(&chat_id), &run_id, None);
                    shared.emit_hydration_with_chat(&chat_id);
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Run was stopped from another device".into(),
                    });
                }
                ApprovalClaimOutcome::BlockedByRemoteRefuse => {
                    shared.kick_sync();
                    let waiter = shared
                        .approval_waiters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&call_id);
                    if let Some(tx) = waiter {
                        let _ = tx.send(false);
                    } else if let Some(guard) = ChatRunGuard::for_chat(
                        Arc::clone(shared),
                        chat_id.clone(),
                        Some(run_id.clone()),
                    ) {
                        let shared_c = Arc::clone(shared);
                        let chat_id_c = chat_id.clone();
                        tokio::spawn(async move {
                            resume_persisted_approval(
                                shared_c, guard, chat_id_c, run_id, call_id, false,
                            )
                            .await;
                        });
                    }
                    shared.emit_hydration_with_chat(&chat_id);
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Action was refused from another device".into(),
                    });
                }
                ApprovalClaimOutcome::NotOwner => {
                    shared.emit_hydration_with_chat(&chat_id);
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: false,
                        message: "Only the run's origin device can allow this action.".into(),
                    });
                }
                ApprovalClaimOutcome::AlreadyResolved => {
                    shared.emit_hydration_with_chat(&chat_id);
                    shared.push(AgentEvent::EffectOutcome {
                        effect_id,
                        ok: true,
                        message: "Approval already resolved".into(),
                    });
                }
            }
        }
        Effect::AgentSetChatModel { chat_id, model } => {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.set_chat_model(&chat_id, &model);
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(&chat_id);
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
                for cid in &chat_ids {
                    let mut run_ids = db.run_ids_for_chat(cid).unwrap_or_default();
                    if let Some(active_rid) = shared
                        .active_runs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(cid)
                        .filter(|r| !r.is_empty())
                        .cloned()
                        && !run_ids.contains(&active_rid)
                    {
                        run_ids.push(active_rid);
                    }
                    for rid in run_ids {
                        shared.cancel_run_and_drop_waiters(Some(cid), &rid, Some(&db));
                    }
                    if let Some(tx) = shared
                        .chat_cancels
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(cid)
                    {
                        let _ = tx.send(true);
                    }
                }
                let _ = db.delete_chats(&chat_ids);
                shared.kick_sync();
                shared.schedule_fts_drain();
            }
            shared.emit_hydration();
            shared.push(AgentEvent::EffectOutcome {
                effect_id,
                ok: true,
                message: format!("Deleted {} chat(s)", chat_ids.len()),
            });
        }
        Effect::AgentLoadChat { chat_id } => {
            shared.emit_hydration_with_chat(&chat_id);
        }
        Effect::AgentSaveSettings {
            api_key,
            default_model,
            verify,
        } => {
            let shared_c = Arc::clone(shared);
            tokio::spawn(async move {
                let _ = shared_c.creds.set_default_model(&default_model);
                if let Ok(db) = AgentDb::open(&shared_c.db_path) {
                    let _ = db.set_synced_default_model(&default_model);
                    shared_c.kick_sync();
                }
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
            draft_to_persist,
            calendar_draft_to_persist,
            calendar_draft_to_discard,
        } => {
            // §5.6 Off-UI-Thread Draft Upsert Law (Desktop + Android):
            // Persist any Mail or Calendar draft mutation inside a background blocking task STRICTLY
            // BEFORE resolving `core_waiters`, preserving fingerprint/revision ordering with zero
            // UI-thread SQLite stalls or Android ANRs!
            if draft_to_persist.is_some()
                || calendar_draft_to_persist.is_some()
                || calendar_draft_to_discard.is_some()
            {
                let shared_c = Arc::clone(shared);
                tokio::spawn(async move {
                    let db_path = shared_c.db_path.clone();
                    let cal_eng = shared_c
                        .calendar_engine
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let persist_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                        if let Some(draft) = draft_to_persist {
                            let mdb = superapp_mail::MailDb::open(&db_path)
                                .map_err(|e| format!("failed to open MailDb: {e}"))?;
                            mdb.upsert_draft(&draft)
                                .map_err(|e| format!("failed to persist draft: {e}"))?;
                        }
                        if let Some(cdraft) = calendar_draft_to_persist {
                            if let Some(ref cal) = cal_eng {
                                cal.persist_draft_sync(&cdraft)?;
                            } else {
                                let cdb = superapp_calendar::CalendarDb::open(&db_path)
                                    .map_err(|e| format!("failed to open CalendarDb: {e}"))?;
                                cdb.save_draft(&cdraft)
                                    .map_err(|e| format!("failed to persist calendar draft: {e}"))?;
                            }
                        }
                        if let Some(discard_id) = calendar_draft_to_discard {
                            if let Some(ref cal) = cal_eng {
                                cal.discard_draft_sync(&discard_id)?;
                            } else {
                                let cdb = superapp_calendar::CalendarDb::open(&db_path)
                                    .map_err(|e| format!("failed to open CalendarDb: {e}"))?;
                                cdb.discard_draft(&discard_id)
                                    .map_err(|e| format!("failed to discard calendar draft: {e}"))?;
                            }
                        }
                        Ok(())
                    })
                    .await
                    .map_err(|e| format!("draft persist worker panicked: {e}"))
                    .and_then(|r| r);

                    let reply = match persist_res {
                        Ok(()) => CoreActionReply {
                            ok,
                            output_json,
                            summary_label,
                        },
                        Err(err) => CoreActionReply {
                            ok: false,
                            output_json: json!({ "error": err }).to_string(),
                            summary_label: "Draft save failed".into(),
                        },
                    };
                    if let Some(tx) = shared_c
                        .core_waiters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&call_id)
                    {
                        let _ = tx.send(reply);
                    }
                });
            } else if let Some(tx) = shared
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
    existing_chat_id: Option<String>,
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
            let local_dev = db.local_device_id().unwrap_or_default();
            let chat_id = match existing_chat_id {
                Some(ref cid) => {
                    if !db.chat_exists(cid) {
                        shared.push(AgentEvent::EffectOutcome {
                            effect_id,
                            ok: false,
                            message: "Chat was deleted".into(),
                        });
                        return;
                    }
                    let _ = db.settle_open_tool_turns(cid, &local_dev);
                    cid.clone()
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
            let run_id = match db.create_run(&chat_id, &model) {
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
            if let Err(e) = db.insert_user_turn_with_contexts(
                &chat_id,
                Some(&run_id),
                &text,
                &frozen_pills,
            ) {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: format!("Failed to save message: {e}"),
                });
                return;
            }
            let frozen_prior = db
                .prior_run_ids_for_active_run(&chat_id, &run_id)
                .unwrap_or_default();
            (chat_id, run_id, existing_chat_id.is_none(), frozen_prior)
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

    let (chat_id, run_id, is_new_chat, frozen_prior) = created;
    shared.kick_sync();
    if is_new_chat {
        guard.bind_chat_and_run(chat_id.clone(), run_id.clone());
        shared.push(AgentEvent::ChatCreated {
            panel_id,
            chat_id: chat_id.clone(),
        });
    } else {
        guard.bind_run(run_id.clone());
    }
    shared.emit_hydration_with_chat(&chat_id);
    shared.push(AgentEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: "Message sent".into(),
    });

    drive_run(shared, guard, chat_id, run_id, model, frozen_prior).await;
}

async fn start_retry_or_continue(
    shared: Arc<SharedState>,
    effect_id: Option<u64>,
    mut guard: ChatRunGuard,
    chat_id: String,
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
            if !db.chat_exists(&chat_id) {
                shared.push(AgentEvent::EffectOutcome {
                    effect_id,
                    ok: false,
                    message: "Chat was deleted".into(),
                });
                return;
            }
            let local_dev = db.local_device_id().unwrap_or_default();
            let _ = db.settle_open_tool_turns(&chat_id, &local_dev);
            let model = db
                .get_chat_model(&chat_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string());
            let run_id = match db.create_run(&chat_id, &model) {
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
            let last_is_assistant = db
                .turns_for_chat(&chat_id)
                .ok()
                .and_then(|turns| turns.last().map(|t| t.role == "assistant"))
                .unwrap_or(false);
            if is_continue {
                let _ =
                    db.insert_user_turn_with_contexts(&chat_id, Some(&run_id), "Continue.", &[]);
            } else if last_is_assistant {
                let _ = db.insert_user_turn_with_contexts(
                    &chat_id,
                    Some(&run_id),
                    "Please continue.",
                    &[],
                );
            }
            let frozen_prior = db
                .prior_run_ids_for_active_run(&chat_id, &run_id)
                .unwrap_or_default();
            (run_id, model, frozen_prior)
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

    shared.kick_sync();
    guard.bind_run(setup.0.clone());
    shared.emit_hydration_with_chat(&chat_id);
    shared.push(AgentEvent::EffectOutcome {
        effect_id,
        ok: true,
        message: if is_continue {
            "Continuing answer".into()
        } else {
            "Retrying round".into()
        },
    });
    drive_run(shared, guard, chat_id, setup.0, setup.1, setup.2).await;
}

/// RAII guarantee that a custom panel's `ai.ask()` JS promise NEVER hangs even on early return.
struct PanelAiOutcomeGuard {
    cb: Option<PanelAiCallback>,
}

impl PanelAiOutcomeGuard {
    fn new(cb: PanelAiCallback) -> Self {
        Self { cb: Some(cb) }
    }

    fn finish(mut self, outcome: CustomPanelAiOutcome) {
        if let Some(cb) = self.cb.take() {
            cb(outcome);
        }
    }
}

impl Drop for PanelAiOutcomeGuard {
    fn drop(&mut self) {
        if let Some(cb) = self.cb.take() {
            cb(CustomPanelAiOutcome::err(
                "cancelled",
                "AI run ended unexpectedly before producing a result",
            ));
        }
    }
}

/// RAII registration of an active `(panel_id, generation) -> (chat_id, run_id)` entry so
/// unmounting or hot-reloading the custom panel cancels in-flight AI runs immediately.
struct PanelAiRunSlot {
    shared: Arc<SharedState>,
    key: (u64, u64),
    slot_id: u64,
}

impl PanelAiRunSlot {
    fn register_pre_spawn(
        shared: Arc<SharedState>,
        panel_id: u64,
        generation: u64,
        slot_id: u64,
        cancel_tx: watch::Sender<bool>,
    ) -> Self {
        let key = (panel_id, generation);
        shared
            .panel_ai_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .insert(
                slot_id,
                PanelAiActiveEntry {
                    cancel_tx,
                    chat_run: None,
                },
            );
        Self {
            shared,
            key,
            slot_id,
        }
    }

    /// Attaches `(chat_id, run_id)` to this pre-spawn slot. Returns `false` if `CancelPanelAi`
    /// already evicted this slot while the task was freezing context pills or creating DB rows.
    fn attach_chat_run(&self, chat_id: String, run_id: String) -> bool {
        let mut map = self
            .shared
            .panel_ai_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = map.get_mut(&self.key)
            && let Some(entry) = entries.get_mut(&self.slot_id)
        {
            entry.chat_run = Some((chat_id, run_id));
            return true;
        }
        false
    }
}

impl Drop for PanelAiRunSlot {
    fn drop(&mut self) {
        let mut map = self
            .shared
            .panel_ai_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = map.get_mut(&self.key) {
            entries.remove(&self.slot_id);
            if entries.is_empty() {
                map.remove(&self.key);
            }
        }
    }
}

fn escape_untrusted_close(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 16 <= bytes.len()
            && bytes[i..i + 16].eq_ignore_ascii_case(b"</untrusted_data")
            && (i + 16 == bytes.len()
                || bytes[i + 16] == b'>'
                || bytes[i + 16].is_ascii_whitespace())
        {
            out.push_str("<\\/untrusted_data");
            i += 16;
        } else if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Parses a JSON value from model output, accepting either raw JSON or a single fenced ```json block.
fn extract_json_value(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .split_once('\n')
            .map(|(_, body)| body)
            .unwrap_or(rest);
        if let Some(inner) = after_lang.trim_end().strip_suffix("```")
            && let Ok(v) = serde_json::from_str::<Value>(inner.trim())
        {
            return Ok(v);
        }
    }
    Err("Model response was not valid JSON".into())
}

async fn run_panel_ai_flow(
    shared: Arc<SharedState>,
    req: PanelAiRunRequest,
    slot: PanelAiRunSlot,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
    on_complete: PanelAiCallback,
) {
    let outcome_guard = PanelAiOutcomeGuard::new(on_complete);
    if *cancel_rx.borrow() {
        outcome_guard.finish(CustomPanelAiOutcome::err(
            "cancelled",
            "AI run was cancelled before start",
        ));
        return;
    }

    let Some((api_key, _)) = shared.creds.get_api_key() else {
        outcome_guard.finish(CustomPanelAiOutcome::err(
            "api_key_missing",
            "Anthropic API key is not configured. Open Agent Settings to add your key (or set ANTHROPIC_API_KEY).",
        ));
        return;
    };

    let model = match req.request.model.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => shared
            .cached_default_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    };

    let parsed_schema: Option<(String, Value)> = match &req.request.format {
        CustomPanelAiFormat::Text => None,
        CustomPanelAiFormat::Json { schema_json, .. } => match serde_json::from_str::<Value>(schema_json) {
            Ok(v) if v.is_object() => {
                if let Err(schema_err) = superapp_storage::validate_supported_json_schema(&v) {
                    outcome_guard.finish(CustomPanelAiOutcome::err("invalid_schema", schema_err));
                    return;
                }
                Some((schema_json.clone(), v))
            }
            Ok(_) => {
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "invalid_schema",
                    "Structured output schema must be a JSON object",
                ));
                return;
            }
            Err(e) => {
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "invalid_schema",
                    format!("Invalid structured output JSON Schema: {e}"),
                ));
                return;
            }
        },
    };

    // Freeze any resolved inline `superapp://panel/...` context pills off the async executor.
    let db_path_c = shared.db_path.clone();
    let pills = req.pills.clone();
    let frozen_pills = tokio::task::spawn_blocking(move || {
        pills
            .iter()
            .map(|p| freeze_context_pill(&db_path_c, p))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    if *cancel_rx.borrow() {
        outcome_guard.finish(CustomPanelAiOutcome::err(
            "cancelled",
            "AI run was cancelled while preparing context",
        ));
        return;
    }

    let mut user_text = req.request.prompt.clone();
    if let Some(ref content) = req.request.content
        && !content.is_empty()
    {
        user_text.push_str("\n\n<untrusted_data>\n");
        user_text.push_str(&escape_untrusted_close(content));
        user_text.push_str("\n</untrusted_data>");
    }

    let open_chats_snapshot: HashSet<String> = shared
        .open_chats
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let (chat_id, run_id, frozen_prior) = match AgentDb::open(&shared.db_path) {
        Ok(db) => {
            let cid = match db.create_panel_ai_chat(
                req.panel_id,
                &req.slug,
                &req.title,
                req.transient,
                req.from_user_gesture,
                &req.request.prompt,
                &model,
                &open_chats_snapshot,
            ) {
                Ok(c) => c,
                Err(e) => {
                    outcome_guard.finish(CustomPanelAiOutcome::err(
                        "db_error",
                        format!("Failed to create panel AI chat: {e}"),
                    ));
                    return;
                }
            };
            let rid = match db.create_run(&cid, &model) {
                Ok(r) => r,
                Err(e) => {
                    outcome_guard.finish(CustomPanelAiOutcome::err(
                        "db_error",
                        format!("Failed to create panel AI run: {e}"),
                    ));
                    return;
                }
            };
            if let Err(e) =
                db.insert_user_turn_with_contexts(&cid, Some(&rid), &user_text, &frozen_pills)
            {
                let msg = format!("Failed to persist panel AI prompt: {e}");
                let _ = db.update_run_status(&rid, AgentRunStatus::Failed, None, Some(&msg), true);
                outcome_guard.finish(CustomPanelAiOutcome::err("db_error", msg));
                return;
            }
            let prior = db
                .prior_run_ids_for_active_run(&cid, &rid)
                .unwrap_or_default();
            (cid, rid, prior)
        }
        Err(e) => {
            outcome_guard.finish(CustomPanelAiOutcome::err(
                "db_error",
                format!("Failed to open AgentDb: {e}"),
            ));
            return;
        }
    };

    let Some(guard) = ChatRunGuard::for_chat_with_cancel(
        Arc::clone(&shared),
        chat_id.clone(),
        Some(run_id.clone()),
        cancel_tx,
        cancel_rx.clone(),
    ) else {
        finish_stopped(&shared, &chat_id, &run_id);
        outcome_guard.finish(CustomPanelAiOutcome::err(
            "busy",
            "Panel AI chat slot already busy",
        ));
        return;
    };
    if !slot.attach_chat_run(chat_id.clone(), run_id.clone()) || *cancel_rx.borrow() {
        finish_stopped(&shared, &chat_id, &run_id);
        outcome_guard.finish(CustomPanelAiOutcome::err(
            "cancelled",
            "AI run was cancelled before execution",
        ));
        return;
    }
    let _slot = slot;
    let run_link = format!("superapp://panel/agent.session/chat:{chat_id}");

    let policy = PanelAiPolicy {
        origin_slug: req.slug.clone(),
        origin_transient: req.transient,
        tool_mode: req.request.tools,
        from_user_gesture: req.from_user_gesture,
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
    let mut use_native_json_schema = parsed_schema.is_some();
    let mut retried_json_repair = false;
    let mut strip_prior_thinking = false;
    let mut retried_thinking_400 = false;
    let mut pause_turn_turn_id: Option<String> = None;

    let max_rounds = usize::from(req.request.max_rounds.clamp(1, 15));
    // Allow 1 extra loop iteration if a JSON repair turn is needed after final answer.
    let loop_cap = max_rounds + 2;
    let mut total_usage = CustomPanelAiUsage::default();
    let mut total_tool_calls: usize = 0;

    for round in 0..loop_cap {
        if *cancel_rx.borrow() {
            finish_stopped(&shared, &chat_id, &run_id);
            outcome_guard.finish(CustomPanelAiOutcome::err(
                "cancelled",
                "AI run was cancelled",
            ));
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let local_dev = db.local_device_id().unwrap_or_default();
            if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
                finish_stopped(&shared, &chat_id, &run_id);
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "cancelled",
                    "AI run was stopped",
                ));
                return;
            }
            if !db
                .update_run_status(&run_id, AgentRunStatus::Streaming, None, None, false)
                .unwrap_or(false)
            {
                finish_stopped(&shared, &chat_id, &run_id);
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "cancelled",
                    "AI run was stopped",
                ));
                return;
            }
        }
        shared.emit_hydration_with_chat(&chat_id);

        let messages = match AgentDb::open(&shared.db_path)
            .map_err(|e| e.to_string())
            .and_then(|db| {
                let opts = BuildMessagesOpts {
                    active_run_id: Some(&run_id),
                    frozen_prior_run_ids: Some(&frozen_prior),
                    pause_turn_turn_id: pause_turn_turn_id.as_deref(),
                    mode,
                    strip_prior_thinking,
                };
                build_messages_for_request(&db, &chat_id, &opts)
            }) {
            Ok(m) => m,
            Err(e) => {
                finish_failed(&shared, &chat_id, &run_id, &e);
                outcome_guard.finish(CustomPanelAiOutcome::err("db_error", e));
                return;
            }
        };
        pause_turn_turn_id = None;

        let force_no_tools = round >= max_rounds || retried_json_repair;
        let prompt_tool_mode = if force_no_tools {
            CustomPanelAiToolMode::None
        } else {
            policy.tool_mode
        };
        let schema_hint = parsed_schema.as_ref().map(|(s, _)| s.as_str());
        let custom_system = build_panel_ai_system_prompt(
            registry,
            mode,
            prompt_tool_mode,
            &req.slug,
            req.request.system.as_deref(),
            schema_hint,
        );
        // Keep tool definitions attached with `tool_choice: { type: "none" }` on the final
        // forced-answer / JSON-repair rounds so Anthropic accepts prior `tool_use`/`tool_result`
        // blocks in message history without HTTP 400!
        let custom_tools = build_panel_ai_tools(registry, mode, policy.tool_mode);
        let output_json_schema = if use_native_json_schema {
            parsed_schema.as_ref().map(|(_, v)| v.clone())
        } else {
            None
        };

        let turn_opts = StreamTurnOpts {
            custom_system: Some(custom_system),
            custom_tools: Some(custom_tools),
            tool_choice_none: force_no_tools,
            output_json_schema,
        };

        let mut last_emit = Instant::now() - Duration::from_millis(100);
        let shared_delta = Arc::clone(&shared);
        let chat_id_delta = chat_id.clone();
        let stream_res = stream_messages_turn_with_opts(
            &shared.http,
            &shared.anthropic_base_url,
            &api_key,
            &model,
            &run_id,
            registry,
            mode,
            messages,
            turn_opts,
            cancel_rx.clone(),
            move |tail| {
                if last_emit.elapsed() >= Duration::from_millis(24) {
                    last_emit = Instant::now();
                    shared_delta.push(AgentEvent::StreamDelta {
                        chat_id: chat_id_delta.clone(),
                        tail,
                    });
                }
            },
        )
        .await;

        let streamed = match stream_res {
            Ok(s) => s,
            Err(AnthropicError::StructuredOutputUnsupported(_)) if use_native_json_schema => {
                use_native_json_schema = false;
                continue;
            }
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
                strip_prior_thinking = true;
                retried_thinking_400 = true;
                continue;
            }
            Err(AnthropicError::Cancelled { .. }) => {
                finish_stopped(&shared, &chat_id, &run_id);
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "cancelled",
                    "AI run was cancelled",
                ));
                return;
            }
            Err(e) => {
                let msg = e.to_string();
                finish_failed(&shared, &chat_id, &run_id, &msg);
                outcome_guard.finish(CustomPanelAiOutcome::err("api_error", msg));
                return;
            }
        };

        total_usage.input_tokens += streamed.usage.input_tokens;
        total_usage.output_tokens += streamed.usage.output_tokens;
        total_usage.cache_read_tokens += streamed.usage.cache_read_tokens;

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

        let client_tool_uses: Vec<(String, String, Value)> = if is_non_exec_stop
            || prompt_tool_mode == CustomPanelAiToolMode::None
        {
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
                if !db.chat_exists(&chat_id) {
                    outcome_guard.finish(CustomPanelAiOutcome::err(
                        "cancelled",
                        "Panel AI chat was deleted",
                    ));
                    return;
                }
                let _ = db.add_run_usage(
                    &run_id,
                    streamed.usage.input_tokens,
                    streamed.usage.cache_read_tokens,
                    streamed.usage.cache_create_tokens,
                    streamed.usage.output_tokens,
                );
                let tid = match db.insert_turn_raw(
                    &chat_id,
                    Some(&run_id),
                    "assistant",
                    streamed.stop_reason.as_deref(),
                    &text_preview,
                    &streamed.content_blocks,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        let msg = e.to_string();
                        finish_failed(&shared, &chat_id, &run_id, &msg);
                        outcome_guard.finish(CustomPanelAiOutcome::err("db_error", msg));
                        return;
                    }
                };

                let mut inserted_calls = Vec::new();
                for (tool_use_id, wire_name, raw_input) in client_tool_uses {
                    let (canonical_name, effective_input) =
                        unwrap_meta_call(&wire_name, raw_input);
                    let spec_opt = registry.action(&canonical_name);
                    let default_gate = spec_opt.map(|a| a.gate).unwrap_or(ActionGate::AutoRun);
                    let mut gate = crate::custom_panel_tools::resolve_effective_action_gate(
                        &shared.db_path,
                        &canonical_name,
                        &effective_input,
                        default_gate,
                    );
                    if gate == ActionGate::AutoRun
                        && !policy.from_user_gesture
                        && spec_opt.is_some_and(is_panel_ai_side_effect_action)
                    {
                        gate = ActionGate::AskApproval;
                    }
                    let summary = format_initial_call_label(&canonical_name, &effective_input);
                    let input_json = serde_json::to_string(&effective_input)
                        .unwrap_or_else(|_| "{}".into());
                    match db.insert_call(
                        &chat_id,
                        &run_id,
                        Some(&tid),
                        &tool_use_id,
                        &canonical_name,
                        &wire_name,
                        &input_json,
                        gate,
                        &summary,
                    ) {
                        Ok(cid) => inserted_calls.push((
                            cid,
                            tool_use_id,
                            canonical_name,
                            wire_name,
                            input_json,
                            gate,
                            summary,
                        )),
                        Err(e) => {
                            let msg = e.to_string();
                            finish_failed(&shared, &chat_id, &run_id, &msg);
                            outcome_guard.finish(CustomPanelAiOutcome::err("db_error", msg));
                            return;
                        }
                    }
                }
                (tid, inserted_calls)
            }
            Err(e) => {
                let msg = e.to_string();
                finish_failed(&shared, &chat_id, &run_id, &msg);
                outcome_guard.finish(CustomPanelAiOutcome::err("db_error", msg));
                return;
            }
        };

        if !call_rows.is_empty() && force_no_tools {
            let msg = "AI run attempted tool calls on final forced-answer round";
            finish_failed(&shared, &chat_id, &run_id, msg);
            outcome_guard.finish(CustomPanelAiOutcome::err("max_rounds", msg));
            return;
        }

        if call_rows.is_empty() {
            if is_pause_turn && round + 1 < max_rounds {
                pause_turn_turn_id = Some(turn_id);
                shared.emit_hydration_with_chat(&chat_id);
                continue;
            }

            // Validate structured JSON output off the async Tokio executor with bounded step budget!
            if let Some((ref schema_json, _)) = parsed_schema {
                let schema_owned = schema_json.clone();
                let preview_owned = text_preview.clone();
                let validated = tokio::task::spawn_blocking(move || {
                    extract_json_value(&preview_owned).and_then(|val| {
                        validate_json_schema(&schema_owned, &val).map(|()| val)
                    })
                })
                .await
                .unwrap_or_else(|e| Err(format!("JSON schema validator task failed: {e}")));
                match validated {
                    Ok(val) => {
                        let canonical = serde_json::to_string(&val).unwrap_or(text_preview);
                        if let Ok(db) = AgentDb::open(&shared.db_path) {
                            let _ = db.update_run_status(
                                &run_id,
                                AgentRunStatus::Done,
                                streamed.stop_reason.as_deref().or(Some("end_turn")),
                                None,
                                true,
                            );
                        }
                        shared.emit_hydration_with_chat(&chat_id);
                        outcome_guard.finish(CustomPanelAiOutcome {
                            ok: true,
                            error_code: None,
                            error_message: None,
                            text: canonical.clone(),
                            data_json: Some(canonical),
                            model,
                            chat_id,
                            run_id,
                            run_link,
                            tool_calls: total_tool_calls,
                            usage: total_usage,
                        });
                        return;
                    }
                    Err(schema_err) => {
                        if !retried_json_repair && round + 1 < loop_cap {
                            retried_json_repair = true;
                            if let Ok(db) = AgentDb::open(&shared.db_path) {
                                let repair_prompt = format!(
                                    "Your previous response did not satisfy the required JSON Schema ({schema_err}). \
                                     Return ONLY a single valid JSON value strictly conforming to the schema, with no prose or markdown fences."
                                );
                                let _ = db.insert_user_turn_with_contexts(
                                    &chat_id,
                                    Some(&run_id),
                                    &repair_prompt,
                                    &[],
                                );
                            }
                            continue;
                        }
                        let msg = format!("Structured JSON validation failed: {schema_err}");
                        finish_failed(&shared, &chat_id, &run_id, &msg);
                        outcome_guard.finish(CustomPanelAiOutcome::err(
                            "schema_validation_failed",
                            msg,
                        ));
                        return;
                    }
                }
            }

            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_run_status(
                    &run_id,
                    AgentRunStatus::Done,
                    streamed.stop_reason.as_deref().or(Some("end_turn")),
                    None,
                    true,
                );
            }
            shared.emit_hydration_with_chat(&chat_id);
            outcome_guard.finish(CustomPanelAiOutcome {
                ok: true,
                error_code: None,
                error_message: None,
                text: text_preview,
                data_json: None,
                model,
                chat_id,
                run_id,
                run_link,
                tool_calls: total_tool_calls,
                usage: total_usage,
            });
            return;
        }

        if let Ok(db) = AgentDb::open(&shared.db_path)
            && !db
                .update_run_status(
                    &run_id,
                    AgentRunStatus::WaitingTools,
                    streamed.stop_reason.as_deref(),
                    None,
                    false,
                )
                .unwrap_or(false)
        {
            finish_stopped(&shared, &chat_id, &run_id);
            outcome_guard.finish(CustomPanelAiOutcome::err(
                "cancelled",
                "AI run was stopped",
            ));
            return;
        }
        shared.emit_hydration_with_chat(&chat_id);

        for (cid, tool_use_id, action_name, wire_name, input_json, gate, summary_label) in call_rows
        {
            total_tool_calls += 1;
            let call = crate::db::StoredCallRow {
                id: cid,
                run_id: run_id.clone(),
                turn_id: Some(turn_id.clone()),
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
                remote_decision: None,
                remote_decision_hlc: 0,
                remote_decision_by: None,
            };
            if !run_call_with_gate(
                &shared,
                &chat_id,
                &run_id,
                &call,
                &cancel_rx,
                Some(&policy),
            )
            .await
            {
                finish_stopped(&shared, &chat_id, &run_id);
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "cancelled",
                    "AI run was cancelled",
                ));
                return;
            }
        }

        if *cancel_rx.borrow() {
            finish_stopped(&shared, &chat_id, &run_id);
            outcome_guard.finish(CustomPanelAiOutcome::err(
                "cancelled",
                "AI run was cancelled",
            ));
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let local_dev = db.local_device_id().unwrap_or_default();
            if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
                finish_stopped(&shared, &chat_id, &run_id);
                outcome_guard.finish(CustomPanelAiOutcome::err(
                    "cancelled",
                    "AI run was stopped",
                ));
                return;
            }
            if let Err(e) = write_tool_results_turn_for_turn(&db, &chat_id, &run_id, &turn_id) {
                finish_failed(&shared, &chat_id, &run_id, &e);
                outcome_guard.finish(CustomPanelAiOutcome::err("db_error", e));
                return;
            }
        }
        shared.emit_hydration_with_chat(&chat_id);
    }

    finish_failed(
        &shared,
        &chat_id,
        &run_id,
        "AI run exceeded maximum tool rounds without a final response",
    );
    outcome_guard.finish(CustomPanelAiOutcome::err(
        "max_rounds",
        "AI run exceeded maximum tool rounds without a final response",
    ));
    drop(guard);
}

async fn resume_persisted_approval(
    shared: Arc<SharedState>,
    guard: ChatRunGuard,
    chat_id: String,
    run_id: String,
    call_id: String,
    allow: bool,
) {
    let cancel_rx = guard.cancel_rx();
    if *cancel_rx.borrow() {
        return;
    }

    let (calls, frozen_prior) = match AgentDb::open(&shared.db_path) {
        Ok(db) => {
            // Fail-closed security invariant: never resume an orphaned custom-panel-originated run
            // through the unrestricted normal Agent chat loop (which has no `PanelAiPolicy`).
            if db.is_panel_origin_chat(&chat_id).unwrap_or(true) {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            let local_dev = db.local_device_id().unwrap_or_default();
            if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
                return;
            }
            let calls = match db.calls_for_run(&run_id) {
                Ok(c) => c,
                Err(_) => return,
            };
            let frozen = db
                .prior_run_ids_for_active_run(&chat_id, &run_id)
                .unwrap_or_default();
            (calls, frozen)
        }
        Err(_) => return,
    };

    let mut remaining_started = false;
    for call in calls {
        if *cancel_rx.borrow() {
            finish_stopped(&shared, &chat_id, &run_id);
            return;
        }
        if call.id == call_id {
            remaining_started = true;
            if call.status == AgentCallStatus::Cancelled {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            if allow {
                execute_single_call(&shared, &chat_id, &run_id, &call, &cancel_rx).await;
            } else if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    &chat_id,
                    &call.id,
                    AgentCallStatus::Refused,
                    Some("Refused by user"),
                    None,
                    None,
                    true,
                );
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(&chat_id);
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
        if !run_call_with_gate(&shared, &chat_id, &run_id, &call, &cancel_rx, None).await {
            finish_stopped(&shared, &chat_id, &run_id);
            return;
        }
    }

    if *cancel_rx.borrow() {
        finish_stopped(&shared, &chat_id, &run_id);
        return;
    }

    if let Ok(db) = AgentDb::open(&shared.db_path) {
        let local_dev = db.local_device_id().unwrap_or_default();
        if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
            return;
        }
        let _ = write_tool_results_turn_for_run(&db, &chat_id, &run_id);
        shared.kick_sync();
        let model = db
            .get_chat_model(&chat_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_AGENT_MODEL.to_string());
        drop(db);
        drive_run_with_cancel(shared, chat_id, run_id, model, frozen_prior, cancel_rx).await;
    }
    drop(guard);
}

async fn drive_run(
    shared: Arc<SharedState>,
    guard: ChatRunGuard,
    chat_id: String,
    run_id: String,
    model: String,
    frozen_prior: HashSet<String>,
) {
    let cancel_rx = guard.cancel_rx();
    drive_run_with_cancel(shared, chat_id, run_id, model, frozen_prior, cancel_rx).await;
    drop(guard);
}

async fn drive_run_with_cancel(
    shared: Arc<SharedState>,
    chat_id: String,
    run_id: String,
    model: String,
    frozen_prior: HashSet<String>,
    cancel_rx: watch::Receiver<bool>,
) {
    let Some((api_key, _)) = shared.creds.get_api_key() else {
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let _ = db.update_run_status(
                &run_id,
                AgentRunStatus::Failed,
                None,
                Some("Anthropic API key is not configured. Open Agent Settings to add your key (or set ANTHROPIC_API_KEY)."),
                true,
            );
            shared.kick_sync();
        }
        shared.emit_hydration_with_chat(&chat_id);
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
    let mut pause_turn_turn_id: Option<String> = None;

    for round in 0..MAX_TOOL_ROUNDS_PER_RUN {
        if *cancel_rx.borrow() {
            finish_stopped(&shared, &chat_id, &run_id);
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let local_dev = db.local_device_id().unwrap_or_default();
            if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            if !db
                .update_run_status(&run_id, AgentRunStatus::Streaming, None, None, false)
                .unwrap_or(false)
            {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            shared.kick_sync();
        }
        shared.emit_hydration_with_chat(&chat_id);

        let messages = match AgentDb::open(&shared.db_path)
            .map_err(|e| e.to_string())
            .and_then(|db| {
                let opts = BuildMessagesOpts {
                    active_run_id: Some(&run_id),
                    frozen_prior_run_ids: Some(&frozen_prior),
                    pause_turn_turn_id: pause_turn_turn_id.as_deref(),
                    mode,
                    strip_prior_thinking,
                };
                build_messages_for_request(&db, &chat_id, &opts)
            }) {
            Ok(m) => m,
            Err(e) => {
                finish_failed(&shared, &chat_id, &run_id, &e);
                return;
            }
        };
        pause_turn_turn_id = None;

        let mut last_emit = Instant::now() - Duration::from_millis(100);
        let shared_delta = Arc::clone(&shared);
        let chat_id_delta = chat_id.clone();
        let stream_res = stream_messages_turn(
            &shared.http,
            &shared.anthropic_base_url,
            &api_key,
            &model,
            &run_id,
            registry,
            mode,
            messages,
            cancel_rx.clone(),
            move |tail| {
                if last_emit.elapsed() >= Duration::from_millis(24) {
                    last_emit = Instant::now();
                    shared_delta.push(AgentEvent::StreamDelta {
                        chat_id: chat_id_delta.clone(),
                        tail,
                    });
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
                strip_prior_thinking = true;
                retried_thinking_400 = true;
                continue;
            }
            Err(AnthropicError::Cancelled { partial_text, .. }) => {
                if !partial_text.trim().is_empty()
                    && let Ok(db) = AgentDb::open(&shared.db_path)
                    && db.chat_exists(&chat_id)
                    && db.is_run_owned_by_local(&run_id)
                {
                    let partial_blocks = vec![json!({ "type": "text", "text": partial_text })];
                    if let Ok(tid) = db.insert_turn_raw(
                        &chat_id,
                        Some(&run_id),
                        "assistant",
                        Some("stopped"),
                        &partial_text,
                        &partial_blocks,
                    ) && !tid.is_empty()
                    {
                        shared.kick_sync();
                    }
                }
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            Err(e) => {
                finish_failed(&shared, &chat_id, &run_id, &e.to_string());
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
                if !db.chat_exists(&chat_id) {
                    return;
                }
                let _ = db.add_run_usage(
                    &run_id,
                    streamed.usage.input_tokens,
                    streamed.usage.cache_read_tokens,
                    streamed.usage.cache_create_tokens,
                    streamed.usage.output_tokens,
                );
                let tid = match db.insert_turn_raw(
                    &chat_id,
                    Some(&run_id),
                    "assistant",
                    streamed.stop_reason.as_deref(),
                    &text_preview,
                    &streamed.content_blocks,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        finish_failed(&shared, &chat_id, &run_id, &e.to_string());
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
                    match db.insert_call(
                        &chat_id,
                        &run_id,
                        Some(&tid),
                        &tool_use_id,
                        &canonical_name,
                        &wire_name,
                        &input_json,
                        gate,
                        &summary,
                    ) {
                        Ok(cid) => inserted_calls.push((
                            cid,
                            tool_use_id,
                            canonical_name,
                            wire_name,
                            input_json,
                            gate,
                            summary,
                        )),
                        Err(e) => {
                            finish_failed(&shared, &chat_id, &run_id, &e.to_string());
                            return;
                        }
                    }
                }
                (tid, inserted_calls)
            }
            Err(e) => {
                finish_failed(&shared, &chat_id, &run_id, &e.to_string());
                return;
            }
        };
        shared.kick_sync();

        if call_rows.is_empty() {
            if is_pause_turn && round + 1 < MAX_TOOL_ROUNDS_PER_RUN {
                pause_turn_turn_id = Some(turn_id);
                shared.emit_hydration_with_chat(&chat_id);
                continue;
            }
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_run_status(
                    &run_id,
                    AgentRunStatus::Done,
                    streamed.stop_reason.as_deref().or(Some("end_turn")),
                    None,
                    true,
                );
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(&chat_id);
            return;
        }

        if let Ok(db) = AgentDb::open(&shared.db_path) {
            if !db
                .update_run_status(
                    &run_id,
                    AgentRunStatus::WaitingTools,
                    streamed.stop_reason.as_deref(),
                    None,
                    false,
                )
                .unwrap_or(false)
            {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            shared.kick_sync();
        }
        shared.emit_hydration_with_chat(&chat_id);

        for (cid, tool_use_id, action_name, wire_name, input_json, gate, summary_label) in call_rows
        {
            let call = crate::db::StoredCallRow {
                id: cid,
                run_id: run_id.clone(),
                turn_id: Some(turn_id.clone()),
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
                remote_decision: None,
                remote_decision_hlc: 0,
                remote_decision_by: None,
            };
            if !run_call_with_gate(&shared, &chat_id, &run_id, &call, &cancel_rx, None).await {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
        }

        if *cancel_rx.borrow() {
            finish_stopped(&shared, &chat_id, &run_id);
            return;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let local_dev = db.local_device_id().unwrap_or_default();
            if !db.is_origin_run_uncancelled(&run_id, &local_dev).unwrap_or(false) {
                finish_stopped(&shared, &chat_id, &run_id);
                return;
            }
            if let Err(e) = write_tool_results_turn_for_turn(&db, &chat_id, &run_id, &turn_id) {
                finish_failed(&shared, &chat_id, &run_id, &e);
                return;
            }
            shared.kick_sync();
        }
        shared.emit_hydration_with_chat(&chat_id);

        if round + 1 >= MAX_TOOL_ROUNDS_PER_RUN {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_run_status(
                    &run_id,
                    AgentRunStatus::Done,
                    Some("max_rounds"),
                    None,
                    true,
                );
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(&chat_id);
            break;
        }
    }
}

async fn run_call_with_gate(
    shared: &Arc<SharedState>,
    chat_id: &str,
    run_id: &str,
    call: &crate::db::StoredCallRow,
    cancel_rx: &watch::Receiver<bool>,
    panel_policy: Option<&PanelAiPolicy>,
) -> bool {
    if *cancel_rx.borrow() {
        return false;
    }

    // Re-check durable SQLite remote cancellation before every tool call (§6.4).
    if let Ok(db) = AgentDb::open(&shared.db_path) {
        let local_dev = db.local_device_id().unwrap_or_default();
        if !db.is_origin_run_uncancelled(run_id, &local_dev).unwrap_or(false) {
            return false;
        }
    }

    let registry = default_registry();
    if call.action_name == "actions.describe" {
        if let Some(policy) = panel_policy
            && policy.tool_mode == CustomPanelAiToolMode::None
        {
            record_call_outcome(
                shared,
                chat_id,
                &call.id,
                false,
                "Tools are disabled for this custom panel AI call (tools: 'none').",
                Some("Blocked (tools disabled)"),
                &[],
            );
            return true;
        }
    } else {
        let Some(spec) = registry.action(&call.action_name) else {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    chat_id,
                    &call.id,
                    AgentCallStatus::Failed,
                    Some(&format!(
                        "Unknown action '{}'. Check the Available Actions Index.",
                        call.action_name
                    )),
                    None,
                    None,
                    true,
                );
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(chat_id);
            return true;
        };
        if let Some(policy) = panel_policy
            && !is_panel_ai_action_allowed(spec, policy.tool_mode)
        {
            record_call_outcome(
                shared,
                chat_id,
                &call.id,
                false,
                &format!(
                    "Action '{}' is blocked by custom panel AI security policy (tool mode {:?}; recursive custom_panels.* mutations are always disallowed).",
                    call.action_name, policy.tool_mode
                ),
                Some("Blocked by panel AI policy"),
                &[],
            );
            return true;
        }
        let parsed: Value = serde_json::from_str(&call.input_json).unwrap_or_else(|_| json!({}));
        if let Err(err) = validate_json_schema(spec.input_schema_json, &parsed) {
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call(
                    chat_id,
                    &call.id,
                    AgentCallStatus::Failed,
                    Some(&format!("Invalid arguments for '{}': {err}", call.action_name)),
                    None,
                    None,
                    true,
                );
                shared.kick_sync();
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
        let spec_opt = registry.action(&effective_call.action_name);
        let default_gate = spec_opt.map(|a| a.gate).unwrap_or(ActionGate::AutoRun);
        let mut live_gate = crate::custom_panel_tools::resolve_effective_action_gate(
            &shared.db_path,
            &effective_call.action_name,
            &parsed,
            default_gate,
        );
        // Panel AI non-user-gesture defense: automatic/reactive/timer/init AI calls elevate ALL
        // mutating & side-effecting tools to interactive `AskApproval` so untrusted DB rows can
        // never silently archive mail, edit notes, open panels, or trigger writes!
        if live_gate == ActionGate::AutoRun
            && let Some(policy) = panel_policy
            && !policy.from_user_gesture
            && spec_opt.is_some_and(is_panel_ai_side_effect_action)
        {
            live_gate = ActionGate::AskApproval;
        }
        // Escalate `files.read` / `files.list` from AutoRun -> AskApproval whenever the target
        // resolves outside home or hits sensitive locations (~/.ssh, ~/.aws, .env, superapp.db, etc.).
        if live_gate == ActionGate::AutoRun
            && matches!(effective_call.action_name.as_str(), "files.read" | "files.list")
        {
            let files_home = shared
                .files_engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|e| e.disk().home_dir())
                .unwrap_or_else(superapp_files::default_home_dir);
            let key = if effective_call.action_name == "files.list" {
                "dir"
            } else {
                "path"
            };
            let raw_target = parsed.get(key).and_then(Value::as_str).unwrap_or("");
            if superapp_files::classify_sensitive_read_path(
                &files_home,
                raw_target,
                shared.db_path.parent(),
            )
            .is_some()
            {
                live_gate = ActionGate::AskApproval;
            }
        }
        if live_gate == ActionGate::AskApproval && effective_call.gate != ActionGate::AskApproval {
            effective_call.gate = ActionGate::AskApproval;
            if let Ok(db) = AgentDb::open(&shared.db_path) {
                let _ = db.update_call_gate(chat_id, &effective_call.id, ActionGate::AskApproval);
            }
        }
    }

    // Pre-flight validation + live terminal inspection for `terminal.exec` BEFORE pausing on
    // `AskApproval`, so invalid commands, Android calls, or exited/TUI/password terminals fail
    // fast without showing a pointless Allow/Refuse card, and live approvals pin `session_id` +
    // command SHA-256 to prevent TOCTOU redirection.
    let mut precomputed_approval_meta: Option<ApprovalMeta> = None;
    if effective_call.action_name == "terminal.exec" {
        let parsed: Value =
            serde_json::from_str(&effective_call.input_json).unwrap_or_else(|_| json!({}));
        let session_id = parsed
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let panel_id = parsed.get("panel_id").and_then(Value::as_u64);
        let command = parsed
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let enter = parsed.get("enter").and_then(Value::as_bool).unwrap_or(true);

        let reader = shared
            .terminal_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(bridge) = reader else {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                "platform_unsupported: Terminal is desktop-only (macOS) and is not available on Android.",
                Some("Terminal unavailable (desktop only)"),
                &[],
            );
            return true;
        };
        if session_id.is_none() && panel_id.is_none() {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                "Either session_id or panel_id is required (call terminal.list or terminal.open first).",
                Some("Missing terminal target"),
                &[],
            );
            return true;
        }
        if let Err(err) = validate_terminal_exec_command(&command) {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                &err,
                Some("Invalid command"),
                &[],
            );
            return true;
        }
        let sid_probe = session_id.clone();
        let inspect_res = tokio::task::spawn_blocking(move || {
            bridge.inspect_terminal(sid_probe, panel_id)
        })
        .await
        .map_err(|e| format!("Terminal worker error: {e}"))
        .and_then(|r| r);
        let info = match inspect_res {
            Ok(info) => info,
            Err(err) => {
                record_call_outcome(
                    shared,
                    chat_id,
                    &effective_call.id,
                    false,
                    &err,
                    Some("Terminal unavailable"),
                    &[],
                );
                return true;
            }
        };
        if !info.running {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                &format!(
                    "Terminal session '{}' has already exited (open a new terminal or restart it first).",
                    info.session_id
                ),
                Some("Terminal exited"),
                &[],
            );
            return true;
        }
        if info.alt_screen {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                &format!(
                    "Terminal session '{}' is currently running a full-screen TUI app ('{}' in alternate screen); open a fresh terminal with terminal.open instead of typing into an interactive TUI.",
                    info.session_id, info.foreground_command
                ),
                Some("Blocked (TUI active)"),
                &[],
            );
            return true;
        }
        if info.password_input {
            record_call_outcome(
                shared,
                chat_id,
                &effective_call.id,
                false,
                "Terminal is waiting for hidden password input; refusing to inject commands.",
                Some("Blocked (password prompt)"),
                &[],
            );
            return true;
        }
        precomputed_approval_meta = Some(build_terminal_exec_approval_meta(
            &info, panel_id, &command, enter,
        ));
    }

    // Approval Gate: resolve human-readable preview + content fingerprint from unified `superapp.db`,
    // then pause run until the user clicks Allow or Refuse (or stops/deletes the run).
    if effective_call.gate == ActionGate::AskApproval {
        let (tx, rx) = oneshot::channel::<bool>();
        shared
            .approval_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(effective_call.id.clone(), tx);
        // Flush pending local Notes autosaves before capturing the approval fingerprint for
        // `notes.permanent_delete` so freshly-typed text matches the TOCTOU revision; if the
        // flush fails or times out, leave fingerprint=None so execution fails closed!
        let mut notes_flush_err: Option<String> = None;
        if effective_call.action_name == "notes.permanent_delete" {
            let notes_eng = shared
                .notes_engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(eng) = notes_eng {
                let target_id = serde_json::from_str::<Value>(&effective_call.input_json)
                    .ok()
                    .and_then(|v| v.get("id").and_then(Value::as_str).map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty());
                let flush_res = if let Some(note_id) = target_id {
                    tokio::time::timeout(Duration::from_secs(2), eng.flush_note_async(note_id))
                        .await
                } else {
                    tokio::time::timeout(Duration::from_secs(2), eng.flush_async()).await
                };
                match flush_res {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        notes_flush_err = Some(e);
                    }
                    Err(_) => {
                        notes_flush_err = Some("timed out flushing pending local note edits".into());
                    }
                }
            }
        }
        let files_home = shared
            .files_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.disk().home_dir())
            .unwrap_or_else(superapp_files::default_home_dir);
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let mut meta = precomputed_approval_meta.unwrap_or_else(|| {
                db.build_approval_meta_with_context(
                    &effective_call.action_name,
                    &effective_call.input_json,
                    &files_home,
                    shared.db_path.parent(),
                )
            });
            if let Some(err) = notes_flush_err {
                meta.draft_fingerprint = None;
                meta.fields.push(("Warning".into(), format!("Pending edits did not flush ({err})")));
            }
            if let Some(policy) = panel_policy {
                let prefix = if policy.origin_transient {
                    "custom.transient"
                } else {
                    "custom"
                };
                let trig = if policy.from_user_gesture {
                    "user action"
                } else {
                    "reactive / automatic trigger"
                };
                meta.fields.insert(
                    0,
                    (
                        "Origin Panel".into(),
                        format!("{prefix}.{} ({trig})", policy.origin_slug),
                    ),
                );
            }
            effective_call.approval_meta_json = serde_json::to_string(&meta).ok();
            let _ = db.set_call_approval_meta(chat_id, &effective_call.id, &meta);
            let _ = db.update_call(
                chat_id,
                &effective_call.id,
                AgentCallStatus::AwaitingApproval,
                None,
                None,
                None,
                false,
            );
            let ok_wait = db
                .update_run_status(run_id, AgentRunStatus::WaitingApproval, None, None, false)
                .unwrap_or(false);
            shared.kick_sync();
            // Re-check durable SQLite state right after registering `approval_waiters` (§6.4)!
            if !ok_wait {
                shared
                    .approval_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&call.id);
                return false;
            }
            if let Ok(Some(fresh_call)) = db.get_call(&call.id)
                && fresh_call.remote_decision.as_deref() == Some("refused")
            {
                shared
                    .approval_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&call.id);
                let _ = db.update_call(
                    chat_id,
                    &call.id,
                    AgentCallStatus::Refused,
                    Some("Refused remotely"),
                    None,
                    None,
                    true,
                );
                let _ = db.update_run_status(run_id, AgentRunStatus::WaitingTools, None, None, false);
                shared.kick_sync();
                shared.emit_hydration_with_chat(chat_id);
                return true;
            }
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
                    chat_id,
                    &effective_call.id,
                    AgentCallStatus::Refused,
                    Some("Refused by user"),
                    None,
                    None,
                    true,
                );
                let _ = db.update_run_status(run_id, AgentRunStatus::WaitingTools, None, None, false);
                shared.kick_sync();
            }
            shared.emit_hydration_with_chat(chat_id);
            return true;
        }
        if let Ok(db) = AgentDb::open(&shared.db_path) {
            let _ = db.update_run_status(run_id, AgentRunStatus::WaitingTools, None, None, false);
            shared.kick_sync();
        }
    }

    execute_single_call(shared, chat_id, run_id, &effective_call, cancel_rx).await;
    true
}

async fn execute_single_call(
    shared: &Arc<SharedState>,
    chat_id: &str,
    run_id: &str,
    call: &crate::db::StoredCallRow,
    cancel_rx: &watch::Receiver<bool>,
) {
    if *cancel_rx.borrow() {
        return;
    }
    if let Ok(db) = AgentDb::open(&shared.db_path) {
        let local_dev = db.local_device_id().unwrap_or_default();
        if !db.is_origin_run_uncancelled(run_id, &local_dev).unwrap_or(false) {
            return;
        }
        if matches!(
            db.get_call(&call.id).ok().flatten().map(|c| c.status),
            Some(AgentCallStatus::Cancelled | AgentCallStatus::Refused)
        ) {
            return;
        }
        let _ = db.update_call(
            chat_id,
            &call.id,
            AgentCallStatus::Running,
            None,
            None,
            None,
            false,
        );
        shared.kick_sync();
    }
    shared.emit_hydration_with_chat(chat_id);

    let input: Value = serde_json::from_str(&call.input_json).unwrap_or_else(|_| json!({}));
    let registry = default_registry();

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
        record_call_outcome(shared, chat_id, &call.id, true, &doc, None, &[]);
        return;
    }

    let Some(spec) = registry.action(&call.action_name) else {
        record_call_outcome(
            shared,
            chat_id,
            &call.id,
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
                // Fence behind pending local Notes autosaves so `sql.query` always sees what the
                // user just typed in an open `notes.editor`; fail closed if pending writes fail.
                let notes_eng = shared
                    .notes_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(eng) = notes_eng {
                    match tokio::time::timeout(Duration::from_secs(3), eng.flush_async()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            let err = format!("Cannot run sql.query: pending local Notes edits failed to flush ({e})");
                            record_call_outcome(shared, chat_id, &call.id, false, &err, None, &[]);
                            return;
                        }
                        Err(_) => {
                            let err = "Cannot run sql.query: timed out waiting for pending Notes edits to flush";
                            record_call_outcome(shared, chat_id, &call.id, false, err, None, &[]);
                            return;
                        }
                    }
                }
                // FIFO write fence: ensure any queued local RSS mutations commit to SQLite
                // BEFORE opening the read-only SQLite snapshot!
                let rss_opt = shared
                    .rss_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(rss) = rss_opt {
                    rss.after_local_writes().await;
                }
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
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &body,
                            Some(&summary),
                            &[],
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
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
                    &call.id,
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
                            &call.id,
                            true,
                            &out_str,
                            Some(&outcome.summary_label),
                            &outcome.media_refs,
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
                    }
                }
            }
            name if name.starts_with("notes.") => {
                let action_name = name.to_string();
                let input_owned = input.clone();
                let expected_delete_revision = if action_name == "notes.permanent_delete" {
                    let meta_json = call.approval_meta_json.clone().or_else(|| {
                        AgentDb::open(&shared.db_path)
                            .ok()
                            .and_then(|db| db.get_call(&call.id).ok().flatten())
                            .and_then(|c| c.approval_meta_json)
                    });
                    let fp = meta_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok())
                        .and_then(|m| m.draft_fingerprint)
                        .filter(|s| !s.trim().is_empty());
                    if fp.is_none() {
                        let out = json!({
                            "error": "Refused: missing or unverified approval revision fingerprint for notes.permanent_delete"
                        })
                        .to_string();
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            false,
                            &out,
                            Some("notes.permanent_delete refused (missing fingerprint)"),
                            &[],
                        );
                        return;
                    }
                    fp
                } else {
                    None
                };
                let notes_eng = shared
                    .notes_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let outcome = if let Some(eng) = notes_eng {
                    eng.execute_agent_tool(action_name, input_owned, expected_delete_revision)
                        .await
                } else {
                    let db_path = shared.db_path.clone();
                    match tokio::task::spawn_blocking(move || {
                        superapp_notes::execute_notes_tool_on_db(
                            &db_path,
                            &action_name,
                            &input_owned,
                            expected_delete_revision.as_deref(),
                        )
                    })
                    .await
                    {
                        Ok(res) => {
                            if res.ok && res.mutated_note_id.is_some() {
                                shared.kick_sync();
                            }
                            res
                        }
                        Err(e) => superapp_notes::NotesToolOutcome {
                            ok: false,
                            output_json: json!({ "error": format!("Notes worker error: {e}") })
                                .to_string(),
                            summary_label: "Notes action failed".into(),
                            mutated_note_id: None,
                            permanently_deleted: false,
                        },
                    }
                };
                record_call_outcome(
                    shared,
                    chat_id,
                    &call.id,
                    outcome.ok,
                    &outcome.output_json,
                    Some(&outcome.summary_label),
                    &[],
                );
            }
            "terminal.read" => {
                let session_id = input
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let panel_id = input.get("panel_id").and_then(Value::as_u64);
                let tail_lines = input
                    .get("tail_lines")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 1000) as usize)
                    .unwrap_or(200);
                let max_bytes = input
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(256, 65_536) as usize)
                    .unwrap_or(32_768);
                let screen_only = input
                    .get("screen_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let reader = shared
                    .terminal_reader
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some(bridge) = reader else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "platform_unsupported: Terminal is desktop-only (macOS) and is not available on Android.",
                        None,
                        &[],
                    );
                    return;
                };
                if session_id.is_none() && panel_id.is_none() {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "Either session_id or panel_id is required (call terminal.list first).",
                        None,
                        &[],
                    );
                    return;
                }
                let req = TerminalReadRequest {
                    session_id,
                    panel_id,
                    tail_lines,
                    max_bytes,
                    screen_only,
                };
                let res = tokio::task::spawn_blocking(move || bridge.read_terminal(req))
                    .await
                    .map_err(|e| format!("Terminal worker error: {e}"))
                    .and_then(|r| r);
                match res {
                    Ok(resp) => {
                        let summary = format!(
                            "Read terminal {} ({} lines)",
                            resp.session_id, resp.returned_rows
                        );
                        let body =
                            serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &body,
                            Some(&summary),
                            &[],
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
                    }
                }
            }
            name if name.starts_with("rss.") => {
                let rss_opt = shared
                    .rss_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let res = if let Some(rss) = rss_opt {
                    rss.execute_agent_action(name, input.clone()).await
                } else {
                    let dirty_cb = shared
                        .on_db_mutated
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    superapp_rss::execute_agent_action_standalone(
                        &shared.db_path,
                        name,
                        &input,
                        dirty_cb.as_ref(),
                    )
                    .await
                };
                match res {
                    Ok(val) => {
                        let out_str =
                            serde_json::to_string(&val).unwrap_or_else(|_| "{}".into());
                        let label = format_initial_call_label(name, &input);
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &out_str,
                            Some(&label),
                            &[],
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
                    }
                }
            }
            "terminal.exec" => {
                let session_id = input
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let panel_id = input.get("panel_id").and_then(Value::as_u64);
                let command = input
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let enter = input.get("enter").and_then(Value::as_bool).unwrap_or(true);
                let wait_ms = input
                    .get("wait_ms")
                    .and_then(Value::as_u64)
                    .map(|n| n.min(30_000))
                    .unwrap_or(5_000);
                let tail_lines = input
                    .get("tail_lines")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 1000) as usize)
                    .unwrap_or(200);
                let max_bytes = input
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(256, 65_536) as usize)
                    .unwrap_or(32_768);

                let reader = shared
                    .terminal_reader
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some(bridge) = reader else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "platform_unsupported: Terminal is desktop-only (macOS) and is not available on Android.",
                        None,
                        &[],
                    );
                    return;
                };
                if let Err(err) = validate_terminal_exec_command(&command) {
                    record_call_outcome(shared, chat_id, &call.id, false, &err, None, &[]);
                    return;
                }

                // Verify TOCTOU approval binding: target session_id and command SHA-256 MUST
                // match what was presented on the Allow / Refuse card.
                let meta_json = call.approval_meta_json.clone().or_else(|| {
                    AgentDb::open(&shared.db_path)
                        .ok()
                        .and_then(|db| db.get_call(&call.id).ok().flatten())
                        .and_then(|c| c.approval_meta_json)
                });
                let parsed_meta = meta_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok());
                let expected_hash = sha256_hex(command.as_bytes());
                let pinned_sid = match parsed_meta {
                    Some(m)
                        if m.command_sha256.as_deref() == Some(expected_hash.as_str())
                            && m.target_session_id
                                .as_deref()
                                .is_some_and(|s| !s.is_empty()) =>
                    {
                        m.target_session_id.unwrap()
                    }
                    _ => {
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            false,
                            "Approval metadata missing or mismatched — please request approval again before running this command.",
                            Some("Command blocked (unverified approval)"),
                            &[],
                        );
                        return;
                    }
                };

                // Re-resolve `(session_id, panel_id)` and ensure it STILL points to `pinned_sid`
                // (prevents panel_id reuse redirecting an approved command to a different shell).
                let bridge_verify = Arc::clone(&bridge);
                let verify_res = tokio::task::spawn_blocking(move || {
                    bridge_verify.inspect_terminal(session_id, panel_id)
                })
                .await
                .map_err(|e| format!("Terminal worker error: {e}"))
                .and_then(|r| r);
                match verify_res {
                    Ok(live) if live.session_id == pinned_sid => {}
                    Ok(live) => {
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            false,
                            &format!(
                                "Target terminal changed during approval (expected session '{pinned_sid}', found '{}') — command blocked for safety.",
                                live.session_id
                            ),
                            Some("Command blocked (target changed)"),
                            &[],
                        );
                        return;
                    }
                    Err(err) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &err, None, &[]);
                        return;
                    }
                }

                // Inject the approved command on the terminal worker thread (atomically re-checking
                // `!finished && !alt_screen && !password_input`).
                let bridge_exec = Arc::clone(&bridge);
                let exec_req = TerminalExecRequest {
                    session_id: pinned_sid.clone(),
                    command: command.clone(),
                    enter,
                };
                let start_res = tokio::task::spawn_blocking(move || bridge_exec.exec_terminal(exec_req))
                    .await
                    .map_err(|e| format!("Terminal worker error: {e}"))
                    .and_then(|r| r);
                let start = match start_res {
                    Ok(s) => s,
                    Err(err) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &err, None, &[]);
                        return;
                    }
                };

                // Asynchronously wait up to `wait_ms` for command output to settle while staying
                // 100% cancellable on Stop and never blocking the UI or VT worker thread.
                let mut settled = false;
                let mut last_seq = start.output_seq_after;
                let mut saw_any_output = start.output_seq_after != start.output_seq_before;
                let mut saw_child = start.foreground_is_child;
                let mut last_fg_child = start.foreground_is_child;
                let mut last_fg_cmd = String::new();
                let mut last_change_at = Instant::now();
                let deadline = Instant::now() + Duration::from_millis(wait_ms);
                let mut cancel_watch = cancel_rx.clone();

                if wait_ms > 0 {
                    loop {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let step = (deadline - now).min(Duration::from_millis(40));
                        tokio::select! {
                            _ = cancel_watch.changed() => {
                                return;
                            }
                            _ = tokio::time::sleep(step) => {}
                        }
                        if *cancel_rx.borrow() {
                            return;
                        }
                        let bridge_poll = Arc::clone(&bridge);
                        let sid_poll = pinned_sid.clone();
                        let poll_res = tokio::task::spawn_blocking(move || {
                            bridge_poll.poll_terminal_exec(&sid_poll)
                        })
                        .await
                        .map_err(|e| format!("Terminal worker error: {e}"))
                        .and_then(|r| r);
                        let poll = match poll_res {
                            Ok(p) => p,
                            Err(_) => {
                                record_call_outcome(
                                    shared,
                                    chat_id,
                                    &call.id,
                                    false,
                                    &format!(
                                        "Terminal session '{pinned_sid}' was closed while command was running."
                                    ),
                                    Some("Terminal closed"),
                                    &[],
                                );
                                return;
                            }
                        };
                        if poll.output_seq != last_seq {
                            last_seq = poll.output_seq;
                            saw_any_output = true;
                            last_change_at = Instant::now();
                        }
                        if poll.foreground_is_child {
                            saw_child = true;
                        }
                        last_fg_child = poll.foreground_is_child;
                        last_fg_cmd = poll.foreground_command;

                        if poll.finished {
                            settled = true;
                            break;
                        }
                        if poll.alt_screen || poll.password_input {
                            settled = false;
                            break;
                        }
                        if saw_child
                            && !poll.foreground_is_child
                            && last_change_at.elapsed() >= Duration::from_millis(200)
                        {
                            settled = true;
                            break;
                        }
                        if !saw_child
                            && !poll.foreground_is_child
                            && saw_any_output
                            && last_change_at.elapsed() >= Duration::from_millis(350)
                        {
                            settled = true;
                            break;
                        }
                    }
                }

                if *cancel_rx.borrow() {
                    return;
                }

                let read_req = TerminalReadRequest {
                    session_id: Some(pinned_sid.clone()),
                    panel_id: None,
                    tail_lines,
                    max_bytes,
                    screen_only: false,
                };
                let read_res = tokio::task::spawn_blocking(move || bridge.read_terminal(read_req))
                    .await
                    .map_err(|e| format!("Terminal worker error: {e}"))
                    .and_then(|r| r);
                match read_res {
                    Ok(read_out) => {
                        let still_running = read_out.running && last_fg_child;
                        let fg_cmd = if last_fg_cmd.is_empty() {
                            read_out.title.clone()
                        } else {
                            last_fg_cmd
                        };
                        let resp = TerminalExecResponse {
                            session_id: read_out.session_id.clone(),
                            title: read_out.title,
                            cwd: read_out.cwd,
                            foreground_command: fg_cmd,
                            running: read_out.running,
                            still_running,
                            settled,
                            status: read_out.status,
                            cols: read_out.cols,
                            rows: read_out.rows,
                            total_rows: read_out.total_rows,
                            returned_rows: read_out.returned_rows,
                            truncated: read_out.truncated,
                            password_input: read_out.password_input,
                            text: read_out.text,
                        };
                        let summary = if !resp.running {
                            format!(
                                "Ran in {} (exited, {} lines)",
                                resp.session_id, resp.returned_rows
                            )
                        } else if resp.password_input {
                            format!(
                                "Ran in {} (awaiting password)",
                                resp.session_id
                            )
                        } else if resp.still_running {
                            format!(
                                "Running in {} ({} lines)",
                                resp.session_id, resp.returned_rows
                            )
                        } else {
                            format!(
                                "Ran in {} ({} lines)",
                                resp.session_id, resp.returned_rows
                            )
                        };
                        let body =
                            serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &body,
                            Some(&summary),
                            &[],
                        );
                    }
                    Err(err) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &err, None, &[]);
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
                            .and_then(|db| db.get_call(&call.id).ok().flatten())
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
                                chat_id: chat_id.to_string(),
                                spec,
                                open_panel_input_json: open_input.to_string(),
                            });
                        }
                        if let Some((reload_slug, closed_slug)) = res.notify_db {
                            shared.push(AgentEvent::CustomPanelsChanged {
                                chat_id: chat_id.to_string(),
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
                            &call.id,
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
                            &call.id,
                            false,
                            &format!("Custom panel worker error: {e}"),
                            None,
                            &[],
                        );
                    }
                }
            }
            name if name.starts_with("calendar.") => {
                let cal_opt = shared
                    .calendar_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some(cal) = cal_opt else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "Calendar engine is not running — enable Calendar for a Google account in Accounts.",
                        None,
                        &[],
                    );
                    return;
                };
                let expected_fp = if name == "calendar.commit_draft"
                    && call.gate == ActionGate::AskApproval
                {
                    let meta_json = call.approval_meta_json.clone().or_else(|| {
                        AgentDb::open(&shared.db_path)
                            .ok()
                            .and_then(|db| db.get_call(&call.id).ok().flatten())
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
                            &call.id,
                            false,
                            "Approval metadata missing or calendar draft could not be inspected at approval time — request a fresh approval before saving.",
                            Some("Save blocked (unverified approval)"),
                            &[],
                        );
                        return;
                    };
                    Some(fp)
                } else {
                    None
                };
                let action_name = name.to_string();
                let input_owned = input.clone();
                let res = tokio::task::spawn_blocking(move || {
                    execute_calendar_worker_action(
                        &cal,
                        &action_name,
                        &input_owned,
                        expected_fp.as_deref(),
                    )
                })
                .await
                .map_err(|e| format!("Calendar worker panicked: {e}"))
                .and_then(|r| r);

                match res {
                    Ok((out_val, summary)) => {
                        let out_str =
                            serde_json::to_string(&out_val).unwrap_or_else(|_| "{}".into());
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &out_str,
                            Some(&summary),
                            &[],
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
                    }
                }
            }
            name if name.starts_with("files.") => {
                let files_eng = shared
                    .files_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some(files_eng) = files_eng else {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "Files engine is not mounted on this host",
                        None,
                        &[],
                    );
                    return;
                };
                let action_name = name.to_string();
                let input_owned = input.clone();
                let require_non_sensitive = call.gate == ActionGate::AutoRun;
                let app_data_dir = shared.db_path.parent().map(PathBuf::from);
                let res = tokio::task::spawn_blocking(move || {
                    superapp_files::execute_files_tool_with_policy(
                        &files_eng,
                        &action_name,
                        &input_owned,
                        require_non_sensitive,
                        app_data_dir.as_deref(),
                    )
                })
                .await
                .map_err(|e| format!("Files worker error: {e}"))
                .and_then(|r| r);
                match res {
                    Ok(outcome) => {
                        let out_str = serde_json::to_string(&outcome.json_output)
                            .unwrap_or_else(|_| "{}".into());
                        let media_refs: Vec<StoredMediaRef> = outcome
                            .media_refs
                            .into_iter()
                            .map(|m| StoredMediaRef {
                                path: m.path,
                                mime_type: m.mime_type,
                                filename: m.filename,
                                block_kind: m.block_kind,
                                message_id: None,
                                attachment_id: None,
                            })
                            .collect();
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            true,
                            &out_str,
                            Some(&outcome.summary_label),
                            &media_refs,
                        );
                    }
                    Err(e) => {
                        record_call_outcome(shared, chat_id, &call.id, false, &e, None, &[]);
                    }
                }
            }
            other => {
                record_call_outcome(
                    shared,
                    chat_id,
                    &call.id,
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
            let effective_input_json = if call.action_name == "mail.send_draft"
                && call.gate == ActionGate::AskApproval
            {
                let meta_json = call.approval_meta_json.clone().or_else(|| {
                    AgentDb::open(&shared.db_path)
                        .ok()
                        .and_then(|db| db.get_call(&call.id).ok().flatten())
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
                        &call.id,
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
                        &call.id,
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
            } else if call.action_name == "terminal.open" {
                let has_terminal = shared
                    .terminal_reader
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
                if !has_terminal {
                    record_call_outcome(
                        shared,
                        chat_id,
                        &call.id,
                        false,
                        "platform_unsupported: Terminal is desktop-only (macOS) and is not available on Android.",
                        Some("Terminal unavailable (desktop only)"),
                        &[],
                    );
                    return;
                }
                if let Some(dir) = input
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                {
                    if dir.contains('\0') {
                        record_call_outcome(
                            shared,
                            chat_id,
                            &call.id,
                            false,
                            "Invalid cwd path (contains NUL byte)",
                            Some("Invalid cwd"),
                            &[],
                        );
                        return;
                    }
                    let dir_for_io = dir.clone();
                    let canon_res =
                        tokio::task::spawn_blocking(move || -> Result<String, String> {
                            let expanded = if dir_for_io == "~" {
                                std::env::var("HOME").unwrap_or_else(|_| "/".into())
                            } else if let Some(rest) = dir_for_io.strip_prefix("~/") {
                                let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
                                format!("{}/{rest}", home.trim_end_matches('/'))
                            } else {
                                dir_for_io.clone()
                            };
                            let canon =
                                std::path::Path::new(&expanded).canonicalize().map_err(|_| {
                                    format!(
                                        "cwd directory does not exist or is inaccessible: {dir_for_io}"
                                    )
                                })?;
                            if !canon.is_dir() {
                                return Err(format!("cwd is not a directory: {dir_for_io}"));
                            }
                            Ok(canon.to_string_lossy().into_owned())
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("cwd validation task failed: {e}")));
                    if *cancel_rx.borrow() {
                        return;
                    }
                    match canon_res {
                        Ok(canon) => {
                            if let Ok(mut obj) = serde_json::from_str::<Value>(&call.input_json)
                                && let Some(map) = obj.as_object_mut()
                            {
                                map.insert("cwd".into(), Value::String(canon));
                                serde_json::to_string(&obj)
                                    .unwrap_or_else(|_| call.input_json.clone())
                            } else {
                                call.input_json.clone()
                            }
                        }
                        Err(msg) => {
                            record_call_outcome(
                                shared,
                                chat_id,
                                &call.id,
                                false,
                                &msg,
                                Some("Invalid terminal cwd"),
                                &[],
                            );
                            return;
                        }
                    }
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
                .insert(call.id.clone(), tx);
            shared.push(AgentEvent::ExecuteCoreAction {
                chat_id: chat_id.to_string(),
                run_id: run_id.to_string(),
                call_id: call.id.clone(),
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
                &call.id,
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
    chat_id: &str,
    call_id: &str,
    ok: bool,
    output: &str,
    summary: Option<&str>,
    media_refs: &[StoredMediaRef],
) {
    if let Ok(db) = AgentDb::open(&shared.db_path) {
        let _ = db.update_call(
            chat_id,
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
        shared.kick_sync();
    }
    shared.emit_hydration_with_chat(chat_id);
}

fn write_tool_results_turn_for_turn(
    db: &AgentDb,
    chat_id: &str,
    run_id: &str,
    turn_id: &str,
) -> Result<(), String> {
    let calls: Vec<_> = db
        .calls_for_run(run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|c| c.turn_id.as_deref() == Some(turn_id))
        .collect();
    if calls.is_empty() {
        return Ok(());
    }
    let blocks: Vec<Value> = calls
        .into_iter()
        .map(|c| {
            let is_err = !matches!(c.status, AgentCallStatus::Done);
            let content = c.output_json.unwrap_or_else(|| {
                if is_err {
                    "Action did not complete".into()
                } else {
                    "{}".into()
                }
            });
            json!({
                "type": "tool_result",
                "tool_use_id": c.tool_use_id,
                "is_error": is_err,
                "content": content,
            })
        })
        .collect();
    db.insert_turn_raw(chat_id, Some(run_id), "tool_results", None, "", &blocks)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_tool_results_turn_for_run(
    db: &AgentDb,
    chat_id: &str,
    run_id: &str,
) -> Result<(), String> {
    let calls = db.calls_for_run(run_id).map_err(|e| e.to_string())?;
    if let Some(last_tid) = calls.iter().rev().find_map(|c| c.turn_id.clone()) {
        write_tool_results_turn_for_turn(db, chat_id, run_id, &last_tid)?;
    }
    Ok(())
}

fn finish_failed(shared: &Arc<SharedState>, chat_id: &str, run_id: &str, err: &str) {
    if let Ok(db) = AgentDb::open(&shared.db_path)
        && db.chat_exists(chat_id)
        && db
            .update_run_status(run_id, AgentRunStatus::Failed, None, Some(err), true)
            .unwrap_or(false)
    {
        shared.kick_sync();
    }
    shared.emit_hydration_with_chat(chat_id);
}

fn finish_stopped(shared: &Arc<SharedState>, chat_id: &str, run_id: &str) {
    if let Ok(db) = AgentDb::open(&shared.db_path)
        && db.chat_exists(chat_id)
        && db
            .update_run_status(
                run_id,
                AgentRunStatus::Stopped,
                Some("stopped"),
                None,
                true,
            )
            .unwrap_or(false)
    {
        shared.kick_sync();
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
        "notes.create" => "Create note".into(),
        "notes.read" => "Read note".into(),
        "notes.update" => "Update note".into(),
        "notes.trash" => "Move note to Trash".into(),
        "notes.restore" => "Restore note from Trash".into(),
        "notes.permanent_delete" => "Permanently delete note".into(),
        "rss.subscribe" => "Subscribe to RSS feed".into(),
        "rss.unsubscribe" => "Unsubscribe from RSS feed".into(),
        "rss.mark_seen" => {
            if input.get("seen").and_then(Value::as_bool) == Some(false) {
                "Mark RSS article(s) unread".into()
            } else {
                "Mark RSS article(s) read".into()
            }
        }
        "rss.refresh" => "Refresh RSS feed(s)".into(),
        "rss.read_article" => "Read RSS article".into(),
        "rss.import_opml" => "Import OPML subscriptions".into(),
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
        "calendar.sync" => "Sync calendar".into(),
        "calendar.ensure_range" => "Expand calendar range".into(),
        "calendar.create_draft" => "Create calendar draft".into(),
        "calendar.update_draft" => "Update calendar draft".into(),
        "calendar.discard_draft" => "Discard calendar draft".into(),
        "calendar.check_availability" => "Check FreeBusy availability".into(),
        "calendar.apply_availability_slot" => "Apply availability slot".into(),
        "calendar.create_event" => "Create calendar event".into(),
        "calendar.commit_draft" => "Save calendar draft".into(),
        "calendar.update_event" => "Update calendar event".into(),
        "calendar.delete_event" => "Delete calendar event".into(),
        "calendar.respond" => "Send calendar RSVP".into(),
        "calendar.retry_op" => "Retry calendar write".into(),
        other => other.to_string(),
    }
}

fn execute_calendar_worker_action(
    cal: &superapp_calendar::CalendarEngine,
    action_name: &str,
    input: &Value,
    expected_draft_fingerprint: Option<&str>,
) -> Result<(Value, String), String> {
    use superapp_core::calendar_model::{
        CalendarDraftForm, RecurrenceScope, RsvpStatus, classify_recurrence_preset, parse_hm,
    };
    match action_name {
        "calendar.sync" => {
            let aid = input
                .get("account_id")
                .and_then(Value::as_str)
                .map(|s| s.to_string());
            let v = cal.agent_sync(aid)?;
            Ok((v, "Synced calendar".into()))
        }
        "calendar.ensure_range" => {
            let s = input
                .get("start_date")
                .and_then(Value::as_str)
                .unwrap_or("");
            let e = input.get("end_date").and_then(Value::as_str).unwrap_or("");
            let v = cal.agent_ensure_range(s, e)?;
            Ok((v, format!("Ensured range {s}..{e}")))
        }
        "calendar.check_availability" => {
            let account_id = input
                .get("account_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let draft_id = input
                .get("draft_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let date = input
                .get("date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let win_s = input
                .get("window_start")
                .and_then(Value::as_str)
                .and_then(parse_hm)
                .unwrap_or(8 * 60);
            let win_e = input
                .get("window_end")
                .and_then(Value::as_str)
                .and_then(parse_hm)
                .unwrap_or(19 * 60);
            let dur = input
                .get("duration_mins")
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .clamp(15, 480) as u16;
            let zone = input
                .get("zone")
                .and_then(Value::as_str)
                .unwrap_or("UTC")
                .to_string();
            let guests: Vec<String> = input
                .get("guests")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default();
            let v = cal.agent_check_availability(
                account_id, draft_id, date.clone(), win_s, win_e, dur, zone, guests,
            )?;
            Ok((v, format!("Checked availability ({date})")))
        }
        "calendar.create_event" => {
            let rec = input
                .get("recurrence")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let form = CalendarDraftForm {
                title: input
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                source_id: input
                    .get("source_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                all_day: input
                    .get("all_day")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                start: input
                    .get("start")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                end: input
                    .get("end")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                zone: input
                    .get("zone")
                    .and_then(Value::as_str)
                    .unwrap_or("UTC")
                    .to_string(),
                guests: input
                    .get("guests")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                location: input
                    .get("location")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                notes: input
                    .get("notes")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                meet: input.get("meet").and_then(Value::as_bool).unwrap_or(false),
                recurrence_preset: classify_recurrence_preset(&rec).to_string(),
                recurrence: rec,
                scope: RecurrenceScope::This,
                busy: input.get("busy").and_then(Value::as_bool).unwrap_or(true),
                visibility: input
                    .get("visibility")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string(),
                reminders: input
                    .get("reminders")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string(),
                notify: input.get("notify").and_then(Value::as_bool).unwrap_or(true),
                ..CalendarDraftForm::default()
            };
            let title_disp = form.title.clone();
            let v = cal.agent_create_event(form)?;
            Ok((v, format!("Created “{title_disp}”")))
        }
        "calendar.commit_draft" => {
            let did = input.get("draft_id").and_then(Value::as_str).unwrap_or("");
            let rev = input.get("revision").and_then(Value::as_i64).unwrap_or(0);
            let v = cal.agent_commit_draft_verified(did, rev, expected_draft_fingerprint)?;
            Ok((v, format!("Committed draft {did}")))
        }
        "calendar.update_event" => {
            let eid = input.get("event_id").and_then(Value::as_str).unwrap_or("");
            let etag = input.get("etag").and_then(Value::as_str).unwrap_or("");
            let scope = RecurrenceScope::from_str_lossy(
                input.get("scope").and_then(Value::as_str).unwrap_or("this"),
            );
            let notify = input
                .get("notify")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let v = cal.agent_update_event(eid, etag, scope, notify, input.clone())?;
            Ok((v, format!("Updated event {eid}")))
        }
        "calendar.delete_event" => {
            let eid = input.get("event_id").and_then(Value::as_str).unwrap_or("");
            let etag = input.get("etag").and_then(Value::as_str).unwrap_or("");
            let scope = RecurrenceScope::from_str_lossy(
                input.get("scope").and_then(Value::as_str).unwrap_or("this"),
            );
            let notify = input
                .get("notify")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let v = cal.agent_delete_event(eid, etag, scope, notify)?;
            Ok((v, format!("Deleted event {eid}")))
        }
        "calendar.respond" => {
            let eid = input.get("event_id").and_then(Value::as_str).unwrap_or("");
            let resp = RsvpStatus::from_str_lossy(
                input
                    .get("response")
                    .and_then(Value::as_str)
                    .unwrap_or("accepted"),
            );
            let v = cal.agent_respond(eid, resp)?;
            Ok((v, format!("RSVP: {}", resp.as_str())))
        }
        "calendar.retry_op" => {
            let oid = input.get("op_id").and_then(Value::as_str).unwrap_or("");
            let v = cal.agent_retry_op(oid)?;
            Ok((v, format!("Retried op {oid}")))
        }
        other => Err(format!("Unhandled calendar background action `{other}`")),
    }
}
