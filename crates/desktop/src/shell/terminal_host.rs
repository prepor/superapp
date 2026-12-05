//! Desktop `TerminalHost` wiring `superapp-terminal::TerminalManager` into `SuperappShell`:
//! - Reconciles mounted `terminal.session` panels with live PTY/Demo sessions
//! - Coalesced wakeup channel (0% idle CPU, sub-ms response to PTY bursts)
//! - Hydrates dynamic titles, CWD, exit status, and find counts into `ShellState`
//! - Captures bounded `PanelContext` excerpts right before `Cmd+I` / `Shift+Cmd+I` / `Shift+Cmd+A`
//! - Reaps all child PTYs cleanly on panel close and app quit (`Cmd+Q` / window close)

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gpui::Context;
use superapp_agents::{
    TerminalExecPollResponse, TerminalExecRequest, TerminalExecStartResponse,
    TerminalInspectResponse, TerminalReadBridge, TerminalReadRequest, TerminalReadResponse,
};
use superapp_core::{Effect, PanelId, TerminalExcerpt, TerminalRuntimeMeta};
use superapp_terminal::{EngineMode, TerminalManager, TerminalSession};

use super::SuperappShell;
use super::deps::TerminalRuntimeMode;

/// Desktop bridge connecting `superapp-agents`'s `terminal.read` and approval-gated
/// `terminal.exec` tools to live `superapp-terminal` sessions without leaking terminal crates
/// into `superapp-agents`.
pub(super) struct DesktopTerminalReadBridge {
    manager: Arc<TerminalManager>,
    panel_map: Arc<RwLock<HashMap<u64, String>>>,
}

impl DesktopTerminalReadBridge {
    fn resolve_session(
        &self,
        session_id: Option<String>,
        panel_id: Option<u64>,
    ) -> Result<Arc<TerminalSession>, String> {
        let map_guard = self.panel_map.read().unwrap_or_else(|e| e.into_inner());
        let resolved_sid = match (session_id, panel_id) {
            (Some(sid), Some(pid)) => {
                if let Some(mapped) = map_guard.get(&pid) {
                    if mapped != &sid {
                        return Err(format!(
                            "Target mismatch: session_id '{sid}' does not match panel_id {pid} (which maps to '{mapped}')."
                        ));
                    }
                } else {
                    return Err(format!(
                        "No open terminal found for panel_id {pid} (call terminal.list first)."
                    ));
                }
                sid
            }
            (Some(sid), None) => sid,
            (None, Some(pid)) => map_guard.get(&pid).cloned().ok_or_else(|| {
                format!("No open terminal found for panel_id {pid} (call terminal.list first).")
            })?,
            (None, None) => {
                return Err(
                    "Either session_id or panel_id is required (call terminal.list first).".into(),
                );
            }
        };
        drop(map_guard);

        self.manager.get(&resolved_sid).ok_or_else(|| {
            format!(
                "Terminal session '{resolved_sid}' is not open (call terminal.list first)."
            )
        })
    }
}

impl TerminalReadBridge for DesktopTerminalReadBridge {
    fn read_terminal(&self, req: TerminalReadRequest) -> Result<TerminalReadResponse, String> {
        let sess = self.resolve_session(req.session_id, req.panel_id)?;
        let out = sess.read_output(req.tail_lines, req.max_bytes, req.screen_only)?;
        let snap = sess.snapshot();
        Ok(TerminalReadResponse {
            session_id: snap.meta.session_id,
            title: snap.meta.title,
            cwd: snap.meta.cwd.to_string_lossy().into_owned(),
            running: !snap.meta.finished,
            status: snap.meta.status,
            cols: snap.meta.cols,
            rows: snap.meta.rows,
            total_rows: out.total_rows,
            returned_rows: out.returned_rows,
            truncated: out.truncated,
            password_input: out.password_input,
            text: out.text,
        })
    }

    fn inspect_terminal(
        &self,
        session_id: Option<String>,
        panel_id: Option<u64>,
    ) -> Result<TerminalInspectResponse, String> {
        let sess = self.resolve_session(session_id, panel_id)?;
        let info = sess.inspect()?;
        Ok(TerminalInspectResponse {
            session_id: info.session_id,
            title: info.title,
            foreground_command: info.foreground_command,
            cwd: info.cwd.to_string_lossy().into_owned(),
            cols: info.cols,
            rows: info.rows,
            running: info.running,
            status: info.status,
            alt_screen: info.alt_screen,
            password_input: info.password_input,
            foreground_is_child: info.foreground_is_child,
        })
    }

    fn exec_terminal(&self, req: TerminalExecRequest) -> Result<TerminalExecStartResponse, String> {
        let sess = self.resolve_session(Some(req.session_id), None)?;
        let started = sess.exec_command(req.command, req.enter)?;
        Ok(TerminalExecStartResponse {
            session_id: started.session_id,
            output_seq_before: started.output_seq_before,
            output_seq_after: started.output_seq_after,
            foreground_is_child: started.foreground_is_child,
        })
    }

    fn poll_terminal_exec(&self, session_id: &str) -> Result<TerminalExecPollResponse, String> {
        let sess = self.resolve_session(Some(session_id.to_string()), None)?;
        if sess.is_closed() {
            return Err(format!("Terminal session '{session_id}' is closed."));
        }
        let poll = sess.poll_exec_state()?;
        Ok(TerminalExecPollResponse {
            output_seq: poll.output_seq,
            foreground_is_child: poll.foreground_is_child,
            finished: poll.finished,
            alt_screen: poll.alt_screen,
            password_input: poll.password_input,
            foreground_command: poll.foreground_command,
        })
    }
}

impl SuperappShell {
    pub(super) fn init_terminal_host(
        &mut self,
        mode: TerminalRuntimeMode,
        cx: &mut Context<Self>,
    ) {
        let engine_mode = match mode {
            TerminalRuntimeMode::Production => EngineMode::Real,
            TerminalRuntimeMode::Demo => EngineMode::Demo,
            TerminalRuntimeMode::Disabled => return,
        };

        let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
        let notify_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = wake_tx.try_send(());
        });
        let manager = Arc::new(TerminalManager::new(engine_mode, notify_fn));
        self.terminal_manager = Some(Arc::clone(&manager));

        // Coalesced background listener: wakes GPUI whenever any terminal emits output/metadata.
        self._terminal_host_task = Some(cx.spawn(async move |this, cx| {
            while wake_rx.recv().await.is_ok() {
                // Coalesce bursty wakeups into ~120Hz frame cadence (~4ms micro-batch).
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
                while wake_rx.try_recv().is_ok() {}
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_terminal_metadata(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));

        self.reconcile_terminal_sessions();
        self.wire_agent_terminal_reader();
    }

    pub(super) fn wire_agent_terminal_reader(&self) {
        if let (Some(engine), Some(mgr)) = (&self.agent_engine, &self.terminal_manager) {
            engine.set_terminal_reader(Arc::new(DesktopTerminalReadBridge {
                manager: Arc::clone(mgr),
                panel_map: Arc::clone(&self.terminal_panel_map),
            }));
        }
    }

    pub(super) fn terminal_session_for(&self, session_id: &str) -> Option<Arc<TerminalSession>> {
        self.terminal_manager
            .as_ref()
            .and_then(|mgr| mgr.get(session_id))
    }

    pub(super) fn reconcile_terminal_sessions(&mut self) {
        let Some(ref mgr) = self.terminal_manager else {
            return;
        };
        let mounts = self.state.open_terminal_mounts();
        let mut live_ids = HashSet::with_capacity(mounts.len());
        let mut live_panel_ids = HashSet::with_capacity(mounts.len());
        let mut panel_map = HashMap::with_capacity(mounts.len());
        for m in &mounts {
            live_ids.insert(m.session_id.clone());
            live_panel_ids.insert(m.panel_id);
            panel_map.insert(m.panel_id.0, m.session_id.clone());
            // Directory existence is verified off the UI thread inside `Process::spawn_at`.
            let cwd_path = m.cwd.as_deref().map(Path::new);
            mgr.ensure_session(&m.session_id, cwd_path);
        }
        *self
            .terminal_panel_map
            .write()
            .unwrap_or_else(|e| e.into_inner()) = panel_map;
        mgr.retain_only(&live_ids);
        self.terminal_views
            .borrow_mut()
            .retain(|pid, _| live_panel_ids.contains(pid));

        // Sync focus notifications (DECSET 1004) when the focused terminal changes.
        let focused_sid = if self.window_active
            && self.state.overlay == superapp_core::OverlayMode::None
            && !self.state.overview_open
            && !self.state.focused_terminal_find_focused()
        {
            self.state.focused_terminal_session().map(|(_, sid)| sid)
        } else {
            None
        };
        if focused_sid != self.last_focused_terminal_session {
            if let Some(ref prev) = self.last_focused_terminal_session
                && let Some(sess) = mgr.get(prev)
            {
                sess.set_focus(false);
            }
            if let Some(ref next) = focused_sid
                && let Some(sess) = mgr.get(next)
            {
                sess.set_focus(true);
            }
            self.last_focused_terminal_session = focused_sid;
        }
    }

    pub(super) fn poll_terminal_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(ref mgr) = self.terminal_manager else {
            return;
        };
        let mounted_ids: HashSet<String> = self
            .state
            .open_terminal_mounts()
            .into_iter()
            .map(|m| m.session_id)
            .collect();
        let metas = mgr.list_metadata();
        let mut ui_meta_changed = false;
        for m in metas {
            if !mounted_ids.contains(&m.session_id) {
                continue;
            }
            let snap = mgr.get(&m.session_id).map(|s| s.snapshot());
            let password_input = snap.as_ref().is_some_and(|s| s.frame.password_input);
            let context_excerpt = snap.as_ref().map(|s| TerminalExcerpt {
                is_selection: s.cached_excerpt.is_selection,
                truncated: s.cached_excerpt.truncated,
                password_input: s.cached_excerpt.password_input,
                text: s.cached_excerpt.text.clone(),
            });
            let runtime_meta = TerminalRuntimeMeta {
                session_id: m.session_id,
                title: m.title,
                foreground_command: m.foreground_command,
                cwd: m.cwd.to_string_lossy().into_owned(),
                cols: m.cols,
                rows: m.rows,
                finished: m.finished,
                status: m.status,
                found: m.found,
                password_input,
                context_excerpt,
            };
            if self.state.sync_terminal_metadata(runtime_meta) {
                ui_meta_changed = true;
            }
        }
        if ui_meta_changed || self.state.overlay == superapp_core::OverlayMode::ContextInspector {
            self.notify_state_changed(cx);
        } else {
            // Frame-only PTY output: repaint GPUI without blowing PanelView/Launcher caches!
            cx.notify();
        }
    }

    /// Captures the latest cached bounded terminal excerpt (lock-free, zero UI-thread blocking!)
    /// right before `Cmd+I` Copy Context, `Shift+Cmd+I` Context Inspector, or `Shift+Cmd+A`.
    pub(super) fn refresh_terminal_context_excerpt(&mut self, panel_id: PanelId) {
        let Some(ref mgr) = self.terminal_manager else {
            return;
        };
        let session_id = match self.state.panels.get(&panel_id).map(|p| &p.state) {
            Some(superapp_core::PanelState::Terminal { session_id, .. }) => session_id.clone(),
            _ => return,
        };
        let Some(sess) = mgr.get(&session_id) else {
            return;
        };
        let ex = sess.cached_context_excerpt();
        self.state.set_terminal_context_excerpt(
            &session_id,
            Some(TerminalExcerpt {
                is_selection: ex.is_selection,
                truncated: ex.truncated,
                password_input: ex.password_input,
                text: ex.text,
            }),
        );
    }

    /// Refreshes excerpts for every open terminal panel (e.g. before sending an Agent message with
    /// attached terminal context pills so frozen snapshots capture the latest output).
    pub(super) fn refresh_all_terminal_context_excerpts(&mut self) {
        let pids: Vec<PanelId> = self
            .state
            .open_terminal_mounts()
            .into_iter()
            .map(|m| m.panel_id)
            .collect();
        for pid in pids {
            self.refresh_terminal_context_excerpt(pid);
        }
    }

    pub(super) fn dispatch_terminal_effect(&mut self, effect: &Effect) -> bool {
        let Some(ref mgr) = self.terminal_manager else {
            return false;
        };
        match effect {
            Effect::TerminalClear { session_id } => {
                if let Some(sess) = mgr.get(session_id) {
                    sess.clear_scrollback();
                }
                true
            }
            Effect::TerminalRestart { session_id, cwd } => {
                if let Some(sess) = mgr.get(session_id) {
                    // Directory existence is verified off the UI thread inside `Process::spawn_at`.
                    let dir = cwd.as_deref().map(std::path::PathBuf::from);
                    sess.restart(dir);
                }
                true
            }
            Effect::TerminalClose { session_id } => {
                mgr.close_session(session_id);
                true
            }
            _ => false,
        }
    }

    pub(super) fn shutdown_terminals(&self) {
        if let Some(ref mgr) = self.terminal_manager {
            mgr.shutdown();
        }
    }
}
