//! Android JNI bridge over the shared pure-Rust `superapp-core` engine.
//!
//! Exposes a panic-safe, poison-recoverable JSON snapshot/command boundary
//! (`dev.superapp.v2.CoreBridge`) backed by a single persistent `ShellState`
//! instance so 100% of Superapp v2's domain logic, semantic UI IR, ListView
//! filtering/marking, Loci, Sidebar hierarchies, Overview structural moves,
//! Local Undo, Nav History, and Isolated Effects run identically on macOS
//! desktop and Galaxy Fold 8 Android.

pub mod command;
pub mod dto;
pub mod dispatch;
pub mod snapshot;

#[cfg(test)]
mod tests;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, OnceLock};

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use superapp_core::ShellState;

pub use command::{CoreCommand, LaunchDestination, OverlayTarget, RelocateDestination};
pub use dispatch::apply_command;
pub use dto::*;
pub use snapshot::build_snapshot;

pub(crate) struct BridgeRuntime {
    pub(crate) state: ShellState,
    pub(crate) revision: u64,
}

impl BridgeRuntime {
    pub(crate) fn fresh(revision: u64) -> Self {
        Self {
            state: ShellState::demo(),
            revision,
        }
    }
}

static RUNTIME: OnceLock<Mutex<BridgeRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<BridgeRuntime> {
    RUNTIME.get_or_init(|| Mutex::new(BridgeRuntime::fresh(1)))
}

/// Acquires the runtime mutex, recovering cleanly from poison by resetting `ShellState`
/// and returning a diagnostic notice so a single panic can never crash-loop the process.
pub(crate) fn lock_runtime_with(
    mutex: &Mutex<BridgeRuntime>,
) -> (MutexGuard<'_, BridgeRuntime>, Option<String>) {
    match mutex.lock() {
        Ok(guard) => (guard, None),
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            let next_rev = guard.revision.wrapping_add(1).max(1);
            *guard = BridgeRuntime::fresh(next_rev);
            mutex.clear_poison();
            (
                guard,
                Some("Recovered native runtime after internal error; workspace reset.".into()),
            )
        }
    }
}

fn serialize_and_clear_pending(
    rt: &mut BridgeRuntime,
    last_error: Option<String>,
) -> Result<String, String> {
    let snap = build_snapshot(&rt.state, rt.revision, last_error);
    let json = serde_json::to_string(&snap)
        .map_err(|e| format!("failed to serialize AppSnapshot: {e}"))?;
    // Clear pending effects ONLY after JSON serialization succeeds so no effect is lost.
    rt.state.effects.clear_pending();
    Ok(json)
}

pub fn init_json() -> Result<String, String> {
    let (mut rt, recovery_err) = lock_runtime_with(runtime());
    serialize_and_clear_pending(&mut rt, recovery_err)
}

pub fn dispatch_json(cmd_json: &str) -> Result<String, String> {
    let (mut rt, mut last_error) = lock_runtime_with(runtime());
    match serde_json::from_str::<CoreCommand>(cmd_json) {
        Ok(cmd) => {
            apply_command(&mut rt.state, cmd);
            rt.revision = rt.revision.wrapping_add(1);
        }
        Err(err) => {
            let msg = format!("Invalid CoreCommand JSON: {err}");
            last_error = Some(match last_error {
                Some(prev) => format!("{prev}; {msg}"),
                None => msg,
            });
        }
    }
    serialize_and_clear_pending(&mut rt, last_error)
}

fn jni_throw_runtime_exception(env: &mut JNIEnv, message: &str) {
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new("java/lang/RuntimeException", message);
    }
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected native panic".into()
    }
}

fn return_jstring_or_throw(env: &mut JNIEnv, result: Result<String, String>) -> jstring {
    match result {
        Ok(json) => match env.new_string(&json) {
            Ok(s) => s.into_raw(),
            Err(err) => {
                jni_throw_runtime_exception(env, &format!("JNI new_string failed: {err}"));
                std::ptr::null_mut()
            }
        },
        Err(err) => {
            jni_throw_runtime_exception(env, &err);
            std::ptr::null_mut()
        }
    }
}

// =============================================================================
// Panic-Safe JNI Exports (`dev.superapp.v2.CoreBridge`)
// =============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    match catch_unwind(AssertUnwindSafe(init_json)) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!("nativeInit panicked: {}", panic_payload_message(payload));
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeDispatch(
    mut env: JNIEnv,
    _class: JClass,
    command_json: JString,
) -> jstring {
    if command_json.is_null() {
        jni_throw_runtime_exception(&mut env, "nativeDispatch received null command_json");
        return std::ptr::null_mut();
    }
    let cmd: String = match env.get_string(&command_json) {
        Ok(s) => s.into(),
        Err(err) => {
            jni_throw_runtime_exception(&mut env, &format!("JNI get_string failed: {err}"));
            return std::ptr::null_mut();
        }
    };
    match catch_unwind(AssertUnwindSafe(|| dispatch_json(&cmd))) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!("nativeDispatch panicked: {}", panic_payload_message(payload));
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}
