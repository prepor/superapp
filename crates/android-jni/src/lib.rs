//! Android JNI bridge over the shared pure-Rust `superapp-core` + `superapp-mail` engines.
//!
//! Exposes a panic-safe, poison-recoverable JSON snapshot/command boundary
//! (`dev.superapp.v2.CoreBridge`) backed by a single persistent `ShellState`
//! and background `MailEngine` (Fastmail JMAP + Gmail REST API v1 + SQLite FTS5)
//! with credentials stored strictly in Android Keystore via JNI callback.

pub mod command;
pub mod dispatch;
pub mod dto;
pub mod snapshot;

#[cfg(test)]
mod tests;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use jni::JNIEnv;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jlong, jstring};
use superapp_core::{Effect, PanelId, PanelState, ShellState};
use superapp_mail::{CallbackCredentialStore, MailEngine, MailEngineConfig, MailEvent};

pub use command::{CoreCommand, LaunchDestination, OverlayTarget, RelocateDestination};
pub use dispatch::apply_command;
pub use dto::*;
pub use snapshot::{build_snapshot, build_snapshot_with_timer};

static GLOBAL_MAIL_WAKE_SEQ: LazyLock<Arc<AtomicU64>> =
    LazyLock::new(|| Arc::new(AtomicU64::new(0)));

fn refresh_mail_fts(
    state: &mut ShellState,
    engine: Option<&Arc<MailEngine>>,
    panel_id: PanelId,
) {
    if !state.store.mail_live_mode {
        return;
    }
    let Some(PanelState::MailInbox { list, .. }) = state.panels.get(&panel_id).map(|p| &p.state)
    else {
        return;
    };
    let free_text: String = list
        .filter_text
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ");
    if free_text.is_empty() {
        state.set_mail_fts_matches(None);
    } else if let Some(engine) = engine {
        let hits = engine.search_fts_blocking(free_text);
        state.set_mail_fts_matches(Some(hits));
    }
}

pub struct BridgeRuntime {
    pub state: ShellState,
    pub revision: u64,
    pub(crate) host_effects: Vec<EffectDto>,
    pub(crate) engine: Option<Arc<MailEngine>>,
    pub(crate) wake_seq: Arc<AtomicU64>,
    pub(crate) last_drained_wake_seq: u64,
    pub(crate) clock_base: Instant,
    pub(crate) window_active: bool,
    #[cfg(feature = "test-harness")]
    pub(crate) test_clock_ms: Option<u64>,
}

impl BridgeRuntime {
    pub fn fresh(revision: u64) -> Self {
        Self::fresh_with_wake(revision, Arc::new(AtomicU64::new(0)))
    }

    pub(crate) fn fresh_with_wake(revision: u64, wake_seq: Arc<AtomicU64>) -> Self {
        Self {
            state: ShellState::demo(),
            revision,
            host_effects: Vec::new(),
            engine: None,
            wake_seq,
            last_drained_wake_seq: 0,
            clock_base: Instant::now(),
            window_active: true,
            #[cfg(feature = "test-harness")]
            test_clock_ms: None,
        }
    }

    pub fn with_engine(
        revision: u64,
        engine: Arc<MailEngine>,
        wake_seq: Arc<AtomicU64>,
    ) -> Self {
        let mut rt = Self::fresh_with_wake(revision, wake_seq);
        rt.engine = Some(engine);
        rt
    }

    pub fn wake_seq(&self) -> u64 {
        self.wake_seq.load(Ordering::Acquire)
    }

    /// Deterministic virtual clock setter (available ONLY under `test-harness`).
    /// Production builds ALWAYS read the monotonic Rust `Instant` (`clock_base.elapsed()`).
    #[cfg(feature = "test-harness")]
    pub fn set_test_clock_ms(&mut self, now_ms: u64) {
        self.test_clock_ms = Some(now_ms);
    }

    pub(crate) fn current_now_ms(&self) -> u64 {
        #[cfg(feature = "test-harness")]
        if let Some(ms) = self.test_clock_ms {
            return ms;
        }
        self.clock_base.elapsed().as_millis() as u64
    }

    pub(crate) fn next_timer_delay_ms(&self, now_ms: u64) -> Option<u64> {
        let dwell_dl = if self.window_active {
            self.state.next_auto_read_deadline_ms()
        } else {
            None
        };
        let autosave_dl = self.state.next_draft_autosave_deadline_ms();
        let earliest = match (dwell_dl, autosave_dl) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        earliest.map(|dl| dl.saturating_sub(now_ms))
    }

    pub fn drain_mail_into_state(&mut self) -> bool {
        let now_ms = self.current_now_ms();
        let active = self.window_active;
        self.drain_mail_into_state_at(now_ms, active)
    }

    fn drain_mail_into_state_at(&mut self, now_ms: u64, window_active: bool) -> bool {
        let mut changed = false;
        if let Some(engine) = self.engine.clone() {
            // Sample `wake_seq` BEFORE draining events so any event emitted concurrently or
            // immediately after `drain_events()` advances `wake_seq` past `last_drained_wake_seq`,
            // guaranteeing Kotlin's `pollMailIfNeeded` never loses a startup or mid-drain wake!
            let seq_before_drain = self.wake_seq.load(Ordering::Acquire);
            for ev in engine.drain_events() {
                match ev {
                    MailEvent::Hydrated(hydration) => {
                        self.state.apply_mail_hydration(hydration);
                        changed = true;
                    }
                    MailEvent::EffectOutcome {
                        effect_id,
                        ok,
                        message,
                    } => {
                        self.state.apply_mail_effect_outcome(effect_id, ok, message);
                        changed = true;
                    }
                    MailEvent::PendingSendTick {
                        draft_id,
                        to,
                        remaining_secs,
                    } => {
                        self.state
                            .apply_pending_send_tick(draft_id, to, remaining_secs);
                        changed = true;
                    }
                    MailEvent::PendingSendCleared { draft_id } => {
                        self.state.clear_pending_send(&draft_id);
                        changed = true;
                    }
                    MailEvent::DraftSynced { .. } => {}
                    MailEvent::OpenBrowserPath(path) => {
                        self.host_effects.push(EffectDto {
                            kind: "openFile".into(),
                            label: "text/html".into(),
                            text: Some(path.to_string_lossy().into_owned()),
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::OpenUrl(url) => {
                        self.host_effects.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Open URL".into(),
                            text: Some(url),
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::GmailOAuthLaunch { auth_url, state } => {
                        self.host_effects.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Gmail OAuth".into(),
                            text: Some(auth_url),
                            extra: Some(state),
                        });
                        changed = true;
                    }
                    MailEvent::OpenMailto(payload) => {
                        self.state.open_mailto_draft(payload);
                        changed = true;
                    }
                    MailEvent::AttachmentReady {
                        mime_type,
                        local_path,
                        ..
                    } => {
                        self.host_effects.push(EffectDto {
                            kind: "openFile".into(),
                            label: if mime_type.is_empty() {
                                "*/*".into()
                            } else {
                                mime_type
                            },
                            text: Some(local_path.to_string_lossy().into_owned()),
                            extra: None,
                        });
                        changed = true;
                    }
                    MailEvent::DraftCreated { draft } => {
                        self.state.open_prepared_draft(*draft);
                        changed = true;
                    }
                    MailEvent::ThreadLoaded(thread) => {
                        self.state.apply_mail_thread_loaded(*thread);
                        changed = true;
                    }
                    MailEvent::ThreadLoadFailed { thread_id } => {
                        self.state.apply_mail_thread_load_failed(&thread_id);
                        changed = true;
                    }
                }
            }
            self.last_drained_wake_seq = seq_before_drain;
        }

        if self.state.tick_draft_autosave(now_ms) > 0 {
            changed = true;
        }
        if self.state.tick_auto_read(now_ms, window_active) {
            changed = true;
        }
        changed
    }

    fn forward_mail_effects(&mut self) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let mut remaining_host = Vec::new();
        for (eid, eff) in self.state.effects.drain_pending_with_ids() {
            match eff {
                Effect::MailMoveFolder { .. }
                | Effect::MailSetFlags { .. }
                | Effect::MailPermanentDelete { .. }
                | Effect::MailSaveDraft { .. }
                | Effect::MailDiscardDraft { .. }
                | Effect::MailQueueSend { .. }
                | Effect::MailCancelSend { .. }
                | Effect::MailSync { .. }
                | Effect::MailUnsubscribe { .. }
                | Effect::MailDownloadAttachment { .. }
                | Effect::MailEnsureDraftAttachments { .. }
                | Effect::MailPrepareDraft { .. }
                | Effect::MailOpenOriginalHtml { .. }
                | Effect::MailFetchImages { .. }
                | Effect::MailLoadThread { .. }
                | Effect::MailAddFastmailAccount { .. }
                | Effect::MailStartGmailOAuth { .. }
                | Effect::MailDisconnectAccount { .. } => {
                    engine.dispatch_effect(Some(eid), eff);
                }
                Effect::CopyToClipboard { label, text } => {
                    remaining_host.push(EffectDto {
                        kind: "copyToClipboard".into(),
                        label,
                        text: Some(text),
                        extra: None,
                    });
                }
                Effect::OpenUrl { url } => {
                    if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
                        if let Some(payload) = superapp_mail::parse_mailto_uri(&url) {
                            self.state.open_mailto_draft(payload);
                        }
                    } else {
                        remaining_host.push(EffectDto {
                            kind: "openUrl".into(),
                            label: "Open URL".into(),
                            text: Some(url),
                            extra: None,
                        });
                    }
                }
                Effect::PickAttachment { panel_id, draft_id } => {
                    remaining_host.push(EffectDto {
                        kind: "pickAttachment".into(),
                        label: panel_id.to_string(),
                        text: Some(draft_id),
                        extra: None,
                    });
                }
                _ => {}
            }
        }
        self.host_effects.extend(remaining_host);
    }
}

static RUNTIME: OnceLock<Mutex<BridgeRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<BridgeRuntime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(BridgeRuntime::fresh_with_wake(
            1,
            Arc::clone(&GLOBAL_MAIL_WAKE_SEQ),
        ))
    })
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
            let prev_engine = guard.engine.clone();
            let prev_wake = Arc::clone(&guard.wake_seq);
            let mut fresh = BridgeRuntime::fresh_with_wake(next_rev, prev_wake);
            fresh.engine = prev_engine;
            *guard = fresh;
            mutex.clear_poison();
            (
                guard,
                Some("Recovered native runtime after internal error; workspace reset.".into()),
            )
        }
    }
}

pub(crate) fn serialize_and_clear_pending(
    rt: &mut BridgeRuntime,
    last_error: Option<String>,
) -> Result<String, String> {
    if rt.engine.is_some() {
        rt.forward_mail_effects();
    }
    let now_ms = rt.current_now_ms();
    let timer_delay = rt.next_timer_delay_ms(now_ms);
    let mut snap = build_snapshot_with_timer(
        &rt.state,
        rt.revision,
        rt.last_drained_wake_seq,
        timer_delay,
        last_error,
    );
    if !rt.host_effects.is_empty() {
        snap.pending_effects.extend(rt.host_effects.iter().cloned());
    }
    let json = serde_json::to_string(&snap)
        .map_err(|e| format!("failed to serialize AppSnapshot: {e}"))?;
    // Clear pending effects ONLY after JSON serialization succeeds so no effect is lost.
    rt.state.effects.clear_pending();
    rt.host_effects.clear();
    Ok(json)
}

pub fn init_json() -> Result<String, String> {
    let (mut rt, recovery_err) = lock_runtime_with(runtime());
    if rt.drain_mail_into_state() {
        rt.revision = rt.revision.wrapping_add(1);
    }
    serialize_and_clear_pending(&mut rt, recovery_err)
}

pub fn dispatch_on_runtime(
    rt: &mut BridgeRuntime,
    cmd_json: &str,
    mut last_error: Option<String>,
) -> Result<String, String> {
    match serde_json::from_str::<CoreCommand>(cmd_json) {
        Ok(CoreCommand::CompleteGmailOAuth { code, state }) => {
            if let Some(engine) = rt.engine.clone() {
                engine.complete_android_gmail_oauth(code, state);
            }
            if rt.drain_mail_into_state() {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::PollMailEvents) => {
            if rt.drain_mail_into_state() {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::SetWindowActive { active }) => {
            let prev = rt.window_active;
            rt.window_active = active;
            let now_ms = rt.current_now_ms();
            let mut changed = active != prev;
            if !active {
                rt.state.pause_auto_read_dwell();
                // Immediately flush dirty draft edits when backgrounded/unfocused so a quick
                // Home press within the 1500ms autosave debounce window never loses user edits!
                if rt.state.enqueue_dirty_draft_autosaves() > 0 {
                    changed = true;
                }
                if rt.drain_mail_into_state_at(now_ms, false) {
                    changed = true;
                }
            } else if !prev {
                rt.state.schedule_auto_read_dwell(now_ms);
                if rt.drain_mail_into_state_at(now_ms, true) {
                    changed = true;
                }
            }
            if changed {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(CoreCommand::Tick {
            now_ms,
            window_active,
        }) => {
            let prev_active = rt.window_active;
            rt.window_active = window_active;
            #[cfg(feature = "test-harness")]
            let eval_now = match now_ms {
                Some(ms) => {
                    rt.test_clock_ms = Some(ms);
                    ms
                }
                None => rt.current_now_ms(),
            };
            #[cfg(not(feature = "test-harness"))]
            let eval_now = {
                let _ = now_ms;
                rt.current_now_ms()
            };
            if !window_active {
                rt.state.pause_auto_read_dwell();
            } else if !prev_active {
                rt.state.schedule_auto_read_dwell(eval_now);
            }
            if rt.drain_mail_into_state_at(eval_now, window_active) {
                rt.revision = rt.revision.wrapping_add(1);
            }
        }
        Ok(cmd) => {
            let marks_draft_dirty = matches!(
                cmd,
                CoreCommand::SetFormField { .. }
                    | CoreCommand::SelectFormOption { .. }
                    | CoreCommand::EditPanelText { .. }
                    | CoreCommand::EditFocusedText { .. }
                    | CoreCommand::AddDraftAttachment { .. }
                    | CoreCommand::RemoveDraftAttachment { .. }
            );
            let fts_panel_id = match &cmd {
                CoreCommand::SetListFilter { panel_id, .. }
                | CoreCommand::ClearListFilter { panel_id }
                | CoreCommand::InsertListTag { panel_id, .. } => Some(PanelId(*panel_id)),
                _ => None,
            };
            let now_ms = rt.current_now_ms();
            rt.state.note_user_interaction(now_ms);
            apply_command(&mut rt.state, cmd);
            if rt.window_active {
                rt.state.schedule_auto_read_dwell(now_ms);
            } else {
                rt.state.pause_auto_read_dwell();
            }
            if let Some(pid) = fts_panel_id {
                let eng = rt.engine.clone();
                refresh_mail_fts(&mut rt.state, eng.as_ref(), pid);
            }
            if marks_draft_dirty {
                rt.state.note_draft_edited(now_ms);
            }
            let active = rt.window_active;
            rt.drain_mail_into_state_at(now_ms, active);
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
    serialize_and_clear_pending(rt, last_error)
}

pub fn dispatch_json(cmd_json: &str) -> Result<String, String> {
    let (mut rt, last_error) = lock_runtime_with(runtime());
    dispatch_on_runtime(&mut rt, cmd_json, last_error)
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

fn build_android_cred_store(
    jvm: Arc<jni::JavaVM>,
    bridge: Arc<GlobalRef>,
) -> Arc<CallbackCredentialStore> {
    let jvm_g = Arc::clone(&jvm);
    let br_g = Arc::clone(&bridge);
    let jvm_s = Arc::clone(&jvm);
    let br_s = Arc::clone(&bridge);
    let jvm_d = Arc::clone(&jvm);
    let br_d = Arc::clone(&bridge);

    Arc::new(CallbackCredentialStore::new(
        move |key: &str| {
            let mut env = jvm_g
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let res = env
                .call_method(
                    br_g.as_obj(),
                    "getSecret",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&jkey)],
                )
                .map_err(|e| {
                    let _ = env.exception_clear();
                    format!("Android Keystore getSecret failed: {e}")
                })?;
            let obj = res.l().map_err(|e| e.to_string())?;
            if obj.is_null() {
                return Ok(None);
            }
            let jstr = JString::from(obj);
            let s: String = env
                .get_string(&jstr)
                .map_err(|e| format!("JNI get_string failed: {e}"))?
                .into();
            Ok(Some(s))
        },
        move |key: &str, value: &str| {
            let mut env = jvm_s
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            let jval = env
                .new_string(value)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            env.call_method(
                br_s.as_obj(),
                "setSecret",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&jkey), JValue::Object(&jval)],
            )
            .map_err(|e| {
                let _ = env.exception_clear();
                format!("Android Keystore setSecret failed: {e}")
            })?;
            Ok(())
        },
        move |key: &str| {
            let mut env = jvm_d
                .attach_current_thread()
                .map_err(|e| format!("JNI attach failed: {e}"))?;
            let jkey = env
                .new_string(key)
                .map_err(|e| format!("JNI new_string failed: {e}"))?;
            env.call_method(
                br_d.as_obj(),
                "deleteSecret",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jkey)],
            )
            .map_err(|e| {
                let _ = env.exception_clear();
                format!("Android Keystore deleteSecret failed: {e}")
            })?;
            Ok(())
        },
    ))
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
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInitMail(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    cache_dir: JString,
    gmail_client_id: JString,
    creds_bridge: JObject,
) -> jstring {
    match catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let data: String = env
            .get_string(&data_dir)
            .map_err(|e| format!("bad data_dir: {e}"))?
            .into();
        let cache: String = env
            .get_string(&cache_dir)
            .map_err(|e| format!("bad cache_dir: {e}"))?
            .into();
        let client_id_opt = if gmail_client_id.is_null() {
            None
        } else {
            let s: String = env
                .get_string(&gmail_client_id)
                .map_err(|e| format!("bad gmail_client_id: {e}"))?
                .into();
            (!s.trim().is_empty()).then_some(s)
        };
        let jvm = Arc::new(
            env.get_java_vm()
                .map_err(|e| format!("get_java_vm failed: {e}"))?,
        );
        let bridge_ref = Arc::new(
            env.new_global_ref(creds_bridge)
                .map_err(|e| format!("new_global_ref failed: {e}"))?,
        );
        let creds = build_android_cred_store(jvm, bridge_ref);
        let config =
            MailEngineConfig::android(PathBuf::from(data), PathBuf::from(cache), client_id_opt);

        let (mut rt, recovery_err) = lock_runtime_with(runtime());
        if rt.engine.is_none() {
            let wake_seq = Arc::clone(&rt.wake_seq);
            let engine = MailEngine::start(config, creds, move || {
                wake_seq.fetch_add(1, Ordering::Release);
            })?;
            rt.engine = Some(Arc::new(engine));
        }
        if rt.drain_mail_into_state() {
            rt.revision = rt.revision.wrapping_add(1);
        }
        serialize_and_clear_pending(&mut rt, recovery_err)
    })) {
        Ok(res) => return_jstring_or_throw(&mut env, res),
        Err(payload) => {
            let msg = format!(
                "nativeInitMail panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeMailWakeSeq(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    GLOBAL_MAIL_WAKE_SEQ.load(Ordering::Acquire) as jlong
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
            let msg = format!(
                "nativeDispatch panicked: {}",
                panic_payload_message(payload)
            );
            jni_throw_runtime_exception(&mut env, &msg);
            std::ptr::null_mut()
        }
    }
}
