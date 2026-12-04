//! Scripting engine isolation seam (inspired by `herdr-shell/src/engine/mod.rs`).
//!
//! No module above `engine/` names a QuickJS type. Everything above exchanges pure Rust structs
//! ([`CustomPanelSnapshot`], [`AsyncHostOp`], [`NavDirective`], and JSON strings).

pub mod quickjs;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use superapp_core::{CustomPanelCapability, CustomViewport};

pub use quickjs::QuickJsPanelVm;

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
    ScheduleTimer {
        timer_id: u64,
        interval_ms: u64,
        repeating: bool,
    },
    CancelTimer {
        timer_id: u64,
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
}
