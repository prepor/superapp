//! Scripting engine isolation seam (inspired by `herdr-shell/src/engine/mod.rs`).
//!
//! No module above `engine/` names a QuickJS type. Everything above exchanges pure Rust structs
//! ([`CustomPanelSnapshot`], [`AsyncHostOp`], [`NavDirective`], and JSON strings).

pub mod quickjs;

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use superapp_core::{CustomPanelAiRequest, CustomPanelCapability, CustomViewport};

pub use quickjs::QuickJsPanelVm;

/// Delivery mode for a reactive SQL subscription registered by a custom panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReactiveSqlMode {
    /// Updates a live handle (or `cx.sql.use` cache) and automatically triggers `render(cx)`.
    LiveUi,
    /// Fires a JS callback `cb(cx, next, prev)` with `from_user_gesture = false`.
    WatchCallback,
}

/// Outbound asynchronous operation queued by a panel instance during a JS turn.
#[derive(Clone, Debug)]
pub enum AsyncHostOp {
    Fetch {
        req_id: u64,
        args_json: String,
    },
    Exec {
        req_id: u64,
        args_json: String,
    },
    ActionCall {
        req_id: u64,
        action_name: String,
        input_json: String,
    },
    AiAsk {
        req_id: u64,
        request: CustomPanelAiRequest,
        from_user_gesture: bool,
    },
    ScheduleTimer {
        timer_id: u64,
        interval_ms: u64,
        repeating: bool,
    },
    CancelTimer {
        timer_id: u64,
    },
    SqlSubscribe {
        sub_id: u64,
        sql: String,
        params: Vec<serde_json::Value>,
        tables: BTreeSet<String>,
        initial_hash: Option<u128>,
        initial_error: Option<String>,
        debounce_ms: u64,
        mode: ReactiveSqlMode,
        fire_immediately: bool,
    },
    SqlUpdateSubscription {
        sub_id: u64,
        sql: String,
        params: Vec<serde_json::Value>,
        tables: BTreeSet<String>,
        initial_hash: Option<u128>,
        initial_error: Option<String>,
    },
    SqlUnsubscribe {
        sub_id: u64,
    },
    SqlRefresh {
        sub_id: u64,
    },
}

/// Panel navigation directive queued by JS (`panel.openChild`, `panel.preview`, etc.).
#[derive(Clone, Debug)]
pub struct NavDirective {
    pub kind: String,
    pub arg: String,
    pub label: String,
    pub placement: String,
}

/// Outcome of one synchronous VM turn (init, callback, timer fire, async resolution, viewport update).
#[derive(Default)]
pub struct VmTurnOutput {
    pub dirty: bool,
    pub async_ops: Vec<AsyncHostOp>,
    pub navs: Vec<NavDirective>,
    pub warnings: Vec<String>,
    /// True if `kv.set` or `kv.delete` wrote to persistent `custom_panel_kv` during this turn.
    pub kv_mutated: bool,
}

type BeforeSqlFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Optional host hooks invoked synchronously before every `superapp.sql(...)` query so
/// debounced or queued local writers (e.g. `NotesEngine`, `RssEngine`) flush to SQLite WAL
/// before Custom Panels read.
#[derive(Clone, Default)]
pub struct BeforeSqlHook(Arc<Mutex<Vec<BeforeSqlFn>>>);

impl std::fmt::Debug for BeforeSqlHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BeforeSqlHook(..)")
    }
}

impl BeforeSqlHook {
    pub fn push(&self, hook: BeforeSqlFn) {
        if let Ok(mut g) = self.0.lock() {
            g.push(hook);
        }
    }

    pub fn set(&self, hook: BeforeSqlFn) {
        self.push(hook);
    }

    pub fn run(&self) -> Result<(), String> {
        let cbs: Vec<BeforeSqlFn> = self
            .0
            .lock()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default();
        for f in cbs {
            f()?;
        }
        Ok(())
    }
}

/// Per-instance host configuration injected into the JS VM.
#[derive(Clone, Debug)]
pub struct VmHostConfig {
    pub panel_id: u64,
    pub slug: String,
    pub arg: String,
    pub version: i64,
    pub title: String,
    pub default_width: u8,
    pub capabilities: Vec<CustomPanelCapability>,
    pub db_path: PathBuf,
    /// When `Some`, `kv.*` operates strictly in memory (used by transient panels; never writes to SQLite).
    pub transient_kv: Option<Arc<Mutex<HashMap<String, String>>>>,
    pub viewport: CustomViewport,
    pub allow_exec: bool,
    pub checking: bool,
    /// Shared out-of-band cancellation flag checked by QuickJS's interrupt handler so engine
    /// shutdown interrupts an in-flight JS turn immediately instead of waiting for `TURN_BUDGET_MS`.
    pub shutdown_flag: Arc<AtomicBool>,
    /// Shared pre-SQL flush/fence hooks (e.g. `NotesEngine::flush_blocking`, `RssEngine::after_local_writes_blocking`).
    pub before_sql_hook: BeforeSqlHook,
}
