//! Thread-safe `TerminalManager` and `TerminalSession` keeping all Ghostty FFI handles
//! strictly confined to per-session background worker threads while exposing immutable
//! `Arc<TerminalFrame>` snapshots, zero-blocking cached link/excerpt/selection lookups
//! with guaranteed trailing refresh, and tracked closing-worker reaping on shutdown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libghostty_vt::{key, mouse};

use crate::engine::{
    EngineMode, MAX_CONTEXT_EXCERPT_BYTES, MouseGeometry, TerminalContextExcerpt, TerminalEngine,
    TerminalFrame, TerminalReadOutput,
};
use crate::links::{self, HoveredLink};

const FLOOD_PUBLISH_INTERVAL: Duration = Duration::from_millis(8);
const EXCERPT_REFRESH_INTERVAL: Duration = Duration::from_millis(150);
const SELECTION_DRAG_REFRESH_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Clone, Debug)]
pub struct SessionMetadata {
    pub session_id: String,
    pub title: String,
    pub foreground_command: String,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub finished: bool,
    pub status: Option<String>,
    pub found: Option<(usize, usize)>,
    pub revision: u64,
}

#[derive(Clone, Debug)]
pub struct SessionSnapshot {
    pub frame: Arc<TerminalFrame>,
    pub meta: SessionMetadata,
    /// SGR-8-redacted active selection text (lock-free read on `Cmd+C`).
    pub selection_text: Option<Arc<str>>,
    /// Highest contiguous UI selection-command sequence committed into `selection_text`
    /// under this `RwLock` (strictly separate from worker PTY output mutations).
    pub ui_sel_gen: u64,
    /// True whenever worker PTY output arrived while a selection was active and has not
    /// yet been re-copied or cleared under this `RwLock`.
    pub output_sel_dirty: bool,
    /// SGR-8-redacted bounded `PanelContext` excerpt (refreshed with trailing timer).
    pub cached_excerpt: TerminalContextExcerpt,
}

/// Live terminal inspection state returned to the agent approval card and pre-flight checks.
#[derive(Clone, Debug)]
pub struct TerminalInspectInfo {
    pub session_id: String,
    pub title: String,
    pub foreground_command: String,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    pub status: Option<String>,
    pub alt_screen: bool,
    pub password_input: bool,
    pub foreground_is_child: bool,
}

/// Snapshot returned immediately after injecting an agent command into a terminal session.
#[derive(Clone, Debug)]
pub struct TerminalExecStarted {
    pub session_id: String,
    pub output_seq_before: u64,
    pub output_seq_after: u64,
    pub foreground_is_child: bool,
}

/// Lightweight poll snapshot used while waiting asynchronously for an agent command to settle.
#[derive(Clone, Debug)]
pub struct TerminalExecPoll {
    pub output_seq: u64,
    pub foreground_is_child: bool,
    pub finished: bool,
    pub alt_screen: bool,
    pub password_input: bool,
    pub foreground_command: String,
}

/// Result of a non-blocking `Cmd+C` selection lookup: either immediately ready from the
/// generation-verified cache (0us) or pending an async worker reply (zero UI-thread blocking).
pub enum FastCopyResult {
    Ready(Option<String>),
    Pending(mpsc::Receiver<Result<String, String>>),
}

enum SessionCommand {
    PtyWake,
    Key(key::Key, key::Mods, Option<String>, u64),
    Text(String, bool, u64),
    Mouse {
        action: mouse::Action,
        button: Option<mouse::Button>,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
        any_pressed: bool,
    },
    ScrollWheel {
        delta_lines: isize,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
    },
    ScrollViewport(isize),
    Resize(u16, u16, u32, u32),
    Focus(bool),
    Select(u16, u16, bool, u32, u64),
    SelectAll(u64),
    ClearSelection(u64),
    ClearScrollback(u64),
    CopySelection(mpsc::Sender<Result<String, String>>),
    LinkAt(u16, u16, mpsc::Sender<Result<Option<HoveredLink>, String>>),
    Find(String, u64),
    FindStep(bool, u64),
    FindClear,
    ReadOutput {
        tail_lines: usize,
        max_bytes: usize,
        screen_only: bool,
        reply: mpsc::Sender<Result<TerminalReadOutput, String>>,
    },
    ContextExcerpt {
        max_bytes: usize,
        reply: mpsc::Sender<Result<TerminalContextExcerpt, String>>,
    },
    Inspect(mpsc::Sender<TerminalInspectInfo>),
    ExecCommand {
        command: String,
        enter: bool,
        reply: mpsc::Sender<Result<TerminalExecStarted, String>>,
    },
    PollExecState(mpsc::Sender<TerminalExecPoll>),
    Restart(Option<PathBuf>, u64),
    Close,
}

pub struct TerminalSession {
    pub id: String,
    tx: mpsc::Sender<SessionCommand>,
    snapshot: Arc<RwLock<SessionSnapshot>>,
    closed: Arc<AtomicBool>,
    worker_done: Arc<AtomicBool>,
    /// Monotonic UI-thread-only sequence counter for queued selection-mutating commands.
    ui_sel_req_gen: Arc<AtomicU64>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TerminalSession {
    pub fn start(
        session_id: String,
        mode: EngineMode,
        initial_cwd: Option<PathBuf>,
        on_notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<SessionCommand>();
        let init_cwd = initial_cwd
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));

        let initial_snapshot = SessionSnapshot {
            frame: Arc::new(TerminalFrame::default()),
            meta: SessionMetadata {
                session_id: session_id.clone(),
                title: if mode == EngineMode::Demo {
                    "demo shell".into()
                } else {
                    "shell".into()
                },
                foreground_command: if mode == EngineMode::Demo {
                    "demo shell".into()
                } else {
                    "shell".into()
                },
                cwd: init_cwd,
                cols: 80,
                rows: 24,
                finished: false,
                status: None,
                found: None,
                revision: 0,
            },
            selection_text: None,
            ui_sel_gen: 0,
            output_sel_dirty: false,
            cached_excerpt: TerminalContextExcerpt::default(),
        };

        let snapshot = Arc::new(RwLock::new(initial_snapshot));
        let closed = Arc::new(AtomicBool::new(false));
        let worker_done = Arc::new(AtomicBool::new(false));
        let ui_sel_req_gen = Arc::new(AtomicU64::new(0));
        let wake_tx = tx.clone();
        let pty_wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = wake_tx.send(SessionCommand::PtyWake);
        });

        let sid_bg = session_id.clone();
        let snap_bg = Arc::clone(&snapshot);
        let closed_bg = Arc::clone(&closed);
        let done_bg = Arc::clone(&worker_done);
        let notify_bg = Arc::clone(&on_notify);

        let worker = std::thread::Builder::new()
            .name(format!("superapp-vt-{session_id}"))
            .spawn(move || {
                run_session_loop(
                    sid_bg,
                    mode,
                    initial_cwd,
                    rx,
                    pty_wake,
                    snap_bg,
                    closed_bg,
                    notify_bg,
                );
                done_bg.store(true, Ordering::Release);
            })
            .ok();

        Arc::new(Self {
            id: session_id,
            tx,
            snapshot,
            closed,
            worker_done,
            ui_sel_req_gen,
            worker: Mutex::new(worker),
        })
    }

    pub fn is_worker_done(&self) -> bool {
        self.worker_done.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn metadata(&self) -> SessionMetadata {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .meta
            .clone()
    }

    /// Lock-free read of cached SGR-8-redacted selection text.
    pub fn cached_selection_text(&self) -> Option<String> {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .selection_text
            .as_deref()
            .map(str::to_owned)
    }

    /// Non-blocking `Cmd+C` lookup with strictly separated UI sequence + output dirty check:
    /// - Returns `FastCopyResult::Ready` in 0us ONLY when all queued UI selection commands
    ///   (`ui_sel_gen >= ui_sel_req_gen`) have been applied AND no uncopied PTY output arrived
    ///   over the selection (`!output_sel_dirty`).
    /// - Otherwise returns `FastCopyResult::Pending(rx)` without blocking the UI thread.
    pub fn copy_selection_nonblocking(&self) -> FastCopyResult {
        {
            let guard = self.snapshot.read().unwrap_or_else(|e| e.into_inner());
            let req_gen = self.ui_sel_req_gen.load(Ordering::Acquire);
            if guard.ui_sel_gen >= req_gen && !guard.output_sel_dirty {
                return FastCopyResult::Ready(guard.selection_text.as_deref().map(str::to_owned));
            }
        }
        let (reply, rx) = mpsc::channel();
        if self.tx.send(SessionCommand::CopySelection(reply)).is_ok() {
            FastCopyResult::Pending(rx)
        } else {
            FastCopyResult::Ready(None)
        }
    }

    /// Lock-free read of the bounded SGR-8-redacted `PanelContext` excerpt (always kept fresh
    /// via trailing background timer, zero UI-thread blocking).
    pub fn cached_context_excerpt(&self) -> TerminalContextExcerpt {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cached_excerpt
            .clone()
    }

    /// Lock-free hyperlink resolution directly on the latest immutable `TerminalFrame`
    /// (zero worker round-trip, <10 microseconds on UI thread).
    pub fn link_at_cached(&self, viewport_x: u16, viewport_y: u16) -> Option<HoveredLink> {
        let frame = Arc::clone(
            &self
                .snapshot
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .frame,
        );
        links::link_at_in_frame(&frame, viewport_x, viewport_y)
    }

    pub fn send_key(&self, key_code: key::Key, mods: key::Mods, text: Option<String>) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::Key(key_code, mods, text, seq));
    }

    pub fn send_text(&self, text: String, is_paste: bool) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::Text(text, is_paste, seq));
    }

    pub fn send_mouse(
        &self,
        action: mouse::Action,
        button: Option<mouse::Button>,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
        any_pressed: bool,
    ) {
        let _ = self.tx.send(SessionCommand::Mouse {
            action,
            button,
            mods,
            pos,
            geom,
            any_pressed,
        });
    }

    pub fn scroll_wheel(
        &self,
        delta_lines: isize,
        mods: key::Mods,
        pos: mouse::Position,
        geom: MouseGeometry,
    ) {
        let _ = self.tx.send(SessionCommand::ScrollWheel {
            delta_lines,
            mods,
            pos,
            geom,
        });
    }

    pub fn scroll_viewport(&self, delta_lines: isize) {
        let _ = self.tx.send(SessionCommand::ScrollViewport(delta_lines));
    }

    pub fn resize(&self, cols: u16, rows: u16, cell_w: u32, cell_h: u32) {
        let _ = self
            .tx
            .send(SessionCommand::Resize(cols, rows, cell_w, cell_h));
    }

    pub fn set_focus(&self, focused: bool) {
        let _ = self.tx.send(SessionCommand::Focus(focused));
    }

    pub fn select(&self, x: u16, y: u16, start: bool, clicks: u32) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self
            .tx
            .send(SessionCommand::Select(x, y, start, clicks, seq));
    }

    pub fn select_all(&self) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::SelectAll(seq));
    }

    pub fn clear_selection(&self) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::ClearSelection(seq));
    }

    pub fn clear_scrollback(&self) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::ClearScrollback(seq));
    }

    pub fn copy_selection(&self) -> Result<String, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::CopySelection(reply))
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Terminal copy timed out".to_string())?
    }

    pub fn link_at(&self, viewport_x: u16, viewport_y: u16) -> Result<Option<HoveredLink>, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::LinkAt(viewport_x, viewport_y, reply))
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_millis(500))
            .map_err(|_| "Terminal link lookup timed out".to_string())?
    }

    pub fn find(&self, query: String) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::Find(query, seq));
    }

    pub fn find_step(&self, older: bool) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::FindStep(older, seq));
    }

    pub fn find_clear(&self) {
        let _ = self.tx.send(SessionCommand::FindClear);
    }

    pub fn read_output(
        &self,
        tail_lines: usize,
        max_bytes: usize,
        screen_only: bool,
    ) -> Result<TerminalReadOutput, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::ReadOutput {
                tail_lines,
                max_bytes,
                screen_only,
                reply,
            })
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Terminal read timed out".to_string())?
    }

    pub fn context_excerpt(&self, max_bytes: usize) -> Result<TerminalContextExcerpt, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::ContextExcerpt { max_bytes, reply })
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Terminal context snapshot timed out".to_string())?
    }

    pub fn inspect(&self) -> Result<TerminalInspectInfo, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::Inspect(reply))
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Terminal inspection timed out".to_string())
    }

    pub fn exec_command(&self, command: String, enter: bool) -> Result<TerminalExecStarted, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::ExecCommand {
                command,
                enter,
                reply,
            })
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Terminal command dispatch timed out".to_string())?
    }

    pub fn poll_exec_state(&self) -> Result<TerminalExecPoll, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(SessionCommand::PollExecState(reply))
            .map_err(|_| "Terminal session is closed".to_string())?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Terminal state poll timed out".to_string())
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn restart(&self, cwd: Option<PathBuf>) {
        let seq = self.ui_sel_req_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.tx.send(SessionCommand::Restart(cwd, seq));
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.tx.send(SessionCommand::Close);
    }

    pub fn close_and_join(&self) {
        self.close();
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

/// Polls pending PTY output and immediately marks `snapshot.output_sel_dirty` when output
/// arrives while a selection is active (shared across main loop, `ReadOutput`, `ContextExcerpt`,
/// and `CopySelection` so no poll site can leave a stale selection cache marked clean).
fn poll_and_track_output(
    eng: &mut TerminalEngine,
    changed: &mut bool,
    excerpt_dirty: &mut bool,
    output_sel_dirty: &mut bool,
    snapshot: &Arc<RwLock<SessionSnapshot>>,
) -> bool {
    let (polled, more_pending) = eng.poll();
    if polled {
        *changed = true;
        *excerpt_dirty = true;
        if eng.has_selection() && !*output_sel_dirty {
            *output_sel_dirty = true;
            let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
            guard.output_sel_dirty = true;
        }
    }
    more_pending
}

#[allow(clippy::too_many_arguments)]
fn run_session_loop(
    session_id: String,
    mode: EngineMode,
    initial_cwd: Option<PathBuf>,
    rx: mpsc::Receiver<SessionCommand>,
    pty_wake: Arc<dyn Fn() + Send + Sync>,
    snapshot: Arc<RwLock<SessionSnapshot>>,
    closed: Arc<AtomicBool>,
    on_notify: Arc<dyn Fn() + Send + Sync>,
) {
    let mut engine = match TerminalEngine::new(
        mode,
        80,
        24,
        initial_cwd.as_deref(),
        Arc::clone(&pty_wake),
    ) {
        Ok(engine) => Some(engine),
        Err(err) => {
            publish_error(&session_id, &snapshot, err.to_string(), &on_notify);
            None
        }
    };

    let mut last_publish = Instant::now() - FLOOD_PUBLISH_INTERVAL;
    let mut last_excerpt = Instant::now() - EXCERPT_REFRESH_INTERVAL;
    let mut last_selection = Instant::now() - SELECTION_DRAG_REFRESH_INTERVAL;
    let mut deferred_publish = false;
    let mut excerpt_dirty = false;
    let mut selection_dirty = false;
    let mut had_cached_selection = false;
    let mut latest_processed_gen = 0u64;
    let mut output_sel_dirty = false;

    if let Some(ref mut eng) = engine {
        (had_cached_selection, output_sel_dirty) = publish_snapshot(
            &session_id,
            eng,
            None,
            SelectionRefresh::None,
            false,
            0,
            false,
            true,
            &snapshot,
            &on_notify,
        );
        last_publish = Instant::now();
        last_excerpt = last_publish;
    }

    loop {
        if closed.load(Ordering::Acquire) {
            break;
        }
        let need_timer = deferred_publish
            || excerpt_dirty
            || selection_dirty
            || engine
                .as_ref()
                .is_some_and(TerminalEngine::has_pending_search_rescan);
        let first_opt = if need_timer {
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        let mut pending = Vec::new();
        if let Some(first) = first_opt {
            pending.push(first);
            while let Ok(next) = rx.try_recv() {
                pending.push(next);
                if pending.len() >= 128 {
                    break;
                }
            }
        }

        let mut should_close = false;
        let mut changed = deferred_publish;
        let mut interactive_urgent = false;
        let mut selection_cleared_fast = false;
        let mut selection_urgent = false;
        let mut last_error: Option<String> = None;

        for cmd in pending {
            match cmd {
                SessionCommand::Close => {
                    should_close = true;
                    break;
                }
                SessionCommand::PtyWake => {}
                SessionCommand::Restart(override_cwd, seq) => {
                    latest_processed_gen = latest_processed_gen.max(seq);
                    let target_cwd = override_cwd
                        .or_else(|| engine.as_ref().map(|e| e.cwd()))
                        .or_else(|| initial_cwd.clone());
                    let (cols, rows) = engine.as_ref().map_or((80, 24), |e| (e.cols(), e.rows()));
                    drop(engine.take());
                    match TerminalEngine::new(
                        mode,
                        cols,
                        rows,
                        target_cwd.as_deref(),
                        Arc::clone(&pty_wake),
                    ) {
                        Ok(new_eng) => {
                            engine = Some(new_eng);
                            changed = true;
                            interactive_urgent = true;
                            selection_cleared_fast = true;
                            selection_dirty = false;
                            excerpt_dirty = true;
                        }
                        Err(err) => {
                            last_error = Some(format!("could not restart terminal: {err}"));
                            changed = true;
                            interactive_urgent = true;
                        }
                    }
                }
                other => {
                    let Some(ref mut eng) = engine else {
                        reply_closed_if_needed(other);
                        continue;
                    };
                    match other {
                        SessionCommand::Key(k, m, t, seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            let had_sel = eng.has_selection();
                            if let Err(e) = eng.key(k, m, t.as_deref()) {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            if had_sel && !eng.has_selection() {
                                selection_cleared_fast = true;
                                selection_dirty = false;
                                excerpt_dirty = true;
                            } else if mode == EngineMode::Demo {
                                excerpt_dirty = true;
                            }
                        }
                        SessionCommand::Text(t, p, seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            let had_sel = eng.has_selection();
                            if let Err(e) = eng.text(&t, p) {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            if had_sel && !eng.has_selection() {
                                selection_cleared_fast = true;
                                selection_dirty = false;
                                excerpt_dirty = true;
                            } else if mode == EngineMode::Demo {
                                excerpt_dirty = true;
                            }
                        }
                        SessionCommand::Mouse {
                            action,
                            button,
                            mods,
                            pos,
                            geom,
                            any_pressed,
                        } => {
                            if let Err(e) =
                                eng.send_mouse(action, button, mods, pos, geom, any_pressed)
                            {
                                last_error = Some(e.to_string());
                            }
                        }
                        SessionCommand::ScrollWheel {
                            delta_lines,
                            mods,
                            pos,
                            geom,
                        } => match eng.scroll_wheel(delta_lines, mods, pos, geom) {
                            Ok(true) => {
                                changed = true;
                                interactive_urgent = true;
                            }
                            Ok(false) => {}
                            Err(e) => last_error = Some(e.to_string()),
                        },
                        SessionCommand::ScrollViewport(delta_lines) => {
                            eng.scroll(delta_lines);
                            changed = true;
                            interactive_urgent = true;
                        }
                        SessionCommand::Resize(cols, rows, cw, ch) => {
                            match eng.resize(cols, rows, cw, ch) {
                                Ok(true) => {
                                    changed = true;
                                    interactive_urgent = true;
                                }
                                Ok(false) => {}
                                Err(e) => last_error = Some(e.to_string()),
                            }
                        }
                        SessionCommand::Focus(focused) => {
                            if let Err(e) = eng.focus(focused) {
                                last_error = Some(e.to_string());
                            }
                        }
                        SessionCommand::Select(x, y, start, clicks, seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.select(x, y, start, clicks) {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_dirty = true;
                            // Multi-click (word/line) finishes immediately; drag coalesces via timer.
                            if clicks >= 2 {
                                selection_urgent = true;
                            }
                            excerpt_dirty = true;
                        }
                        SessionCommand::SelectAll(seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.select_all() {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_dirty = true;
                            selection_urgent = true;
                            excerpt_dirty = true;
                        }
                        SessionCommand::ClearSelection(seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.clear_selection() {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_cleared_fast = true;
                            selection_dirty = false;
                            excerpt_dirty = true;
                        }
                        SessionCommand::ClearScrollback(seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.clear_scrollback() {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_cleared_fast = true;
                            selection_dirty = false;
                            excerpt_dirty = true;
                        }
                        SessionCommand::CopySelection(reply) => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let res = eng.copy_selection().map_err(|e| e.to_string());
                            if let Ok(ref text) = res {
                                let mut guard =
                                    snapshot.write().unwrap_or_else(|e| e.into_inner());
                                guard.selection_text =
                                    (!text.is_empty()).then(|| Arc::<str>::from(text.as_str()));
                                guard.ui_sel_gen = guard.ui_sel_gen.max(latest_processed_gen);
                                guard.output_sel_dirty = false;
                                had_cached_selection = guard.selection_text.is_some();
                                output_sel_dirty = false;
                                selection_dirty = false;
                            }
                            let _ = reply.send(res);
                        }
                        SessionCommand::LinkAt(x, y, reply) => {
                            let _ = reply.send(eng.link_at(x, y).map_err(|e| e.to_string()));
                        }
                        SessionCommand::Find(query, seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.find(&query) {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_dirty = true;
                            selection_urgent = true;
                            excerpt_dirty = true;
                        }
                        SessionCommand::FindStep(older, seq) => {
                            latest_processed_gen = latest_processed_gen.max(seq);
                            if let Err(e) = eng.find_step(older) {
                                last_error = Some(e.to_string());
                            }
                            changed = true;
                            interactive_urgent = true;
                            selection_dirty = true;
                            selection_urgent = true;
                            excerpt_dirty = true;
                        }
                        SessionCommand::FindClear => {
                            eng.find_clear();
                            changed = true;
                            interactive_urgent = true;
                        }
                        SessionCommand::ReadOutput {
                            tail_lines,
                            max_bytes,
                            screen_only,
                            reply,
                        } => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let res = eng
                                .read_output(tail_lines, max_bytes, screen_only)
                                .map_err(|e| e.to_string());
                            let _ = reply.send(res);
                        }
                        SessionCommand::ContextExcerpt { max_bytes, reply } => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let res = eng.context_excerpt(max_bytes).map_err(|e| e.to_string());
                            let _ = reply.send(res);
                        }
                        SessionCommand::Inspect(reply) => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let _ = reply.send(TerminalInspectInfo {
                                session_id: session_id.clone(),
                                title: eng.title(),
                                foreground_command: eng.foreground_command().to_string(),
                                cwd: eng.cwd(),
                                cols: eng.cols(),
                                rows: eng.rows(),
                                running: !eng.finished(),
                                status: eng.status().map(str::to_owned),
                                alt_screen: eng.is_alt_screen(),
                                password_input: eng.is_password_input(),
                                foreground_is_child: eng.is_foreground_child_running(),
                            });
                        }
                        SessionCommand::ExecCommand {
                            command,
                            enter,
                            reply,
                        } => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let seq_before = eng.output_seq();
                            let res = eng.exec_command(&command, enter).map(|()| {
                                changed = true;
                                interactive_urgent = true;
                                selection_cleared_fast = true;
                                selection_dirty = false;
                                excerpt_dirty = true;
                                TerminalExecStarted {
                                    session_id: session_id.clone(),
                                    output_seq_before: seq_before,
                                    output_seq_after: eng.output_seq(),
                                    foreground_is_child: eng.is_foreground_child_running(),
                                }
                            });
                            let _ = reply.send(res);
                        }
                        SessionCommand::PollExecState(reply) => {
                            let _ = poll_and_track_output(
                                eng,
                                &mut changed,
                                &mut excerpt_dirty,
                                &mut output_sel_dirty,
                                &snapshot,
                            );
                            let _ = reply.send(TerminalExecPoll {
                                output_seq: eng.output_seq(),
                                foreground_is_child: eng.is_foreground_child_running(),
                                finished: eng.finished(),
                                alt_screen: eng.is_alt_screen(),
                                password_input: eng.is_password_input(),
                                foreground_command: eng.foreground_command().to_string(),
                            });
                        }
                        SessionCommand::PtyWake
                        | SessionCommand::Restart(_, _)
                        | SessionCommand::Close => {}
                    }
                }
            }
        }

        if should_close || closed.load(Ordering::Acquire) {
            break;
        }

        if let Some(ref mut eng) = engine {
            let more_pending = poll_and_track_output(
                eng,
                &mut changed,
                &mut excerpt_dirty,
                &mut output_sel_dirty,
                &snapshot,
            );
            if had_cached_selection && !eng.has_selection() {
                selection_cleared_fast = true;
                selection_dirty = false;
                changed = true;
            }
            let search_due = eng.has_pending_search_rescan();
            let sel_due = selection_dirty
                && (selection_urgent || last_selection.elapsed() >= SELECTION_DRAG_REFRESH_INTERVAL);
            let excerpt_due = excerpt_dirty
                && (eng.finished()
                    || selection_urgent
                    || last_excerpt.elapsed() >= EXCERPT_REFRESH_INTERVAL);

            if changed || last_error.is_some() || search_due || sel_due || excerpt_due {
                let publish_due = interactive_urgent
                    || !more_pending
                    || last_error.is_some()
                    || eng.finished()
                    || sel_due
                    || excerpt_due
                    || last_publish.elapsed() >= FLOOD_PUBLISH_INTERVAL;
                if publish_due {
                    let sel_mode = if sel_due {
                        SelectionRefresh::Recompute
                    } else if selection_cleared_fast {
                        SelectionRefresh::Clear
                    } else {
                        SelectionRefresh::None
                    };
                    let advance_ui_gen_if_clean = !selection_dirty;
                    let next_output_dirty = if matches!(
                        sel_mode,
                        SelectionRefresh::Recompute | SelectionRefresh::Clear
                    ) {
                        false
                    } else {
                        output_sel_dirty
                    };
                    (had_cached_selection, output_sel_dirty) = publish_snapshot(
                        &session_id,
                        eng,
                        last_error,
                        sel_mode,
                        advance_ui_gen_if_clean,
                        latest_processed_gen,
                        next_output_dirty,
                        excerpt_due,
                        &snapshot,
                        &on_notify,
                    );
                    last_publish = Instant::now();
                    if sel_due {
                        selection_dirty = false;
                        last_selection = last_publish;
                    }
                    if excerpt_due {
                        excerpt_dirty = false;
                        last_excerpt = last_publish;
                    }
                    deferred_publish = false;
                } else {
                    deferred_publish = true;
                }
            }
        } else if let Some(err) = last_error {
            publish_error(&session_id, &snapshot, err, &on_notify);
            deferred_publish = false;
        }
    }

    // Drop engine: `Process::drop` disconnects output, closes I/O, and joins supervisor kill+reap!
    drop(engine);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionRefresh {
    None,
    Clear,
    Recompute,
}

fn reply_closed_if_needed(cmd: SessionCommand) {
    match cmd {
        SessionCommand::CopySelection(reply) => {
            let _ = reply.send(Err("Terminal is not running".into()));
        }
        SessionCommand::LinkAt(_, _, reply) => {
            let _ = reply.send(Ok(None));
        }
        SessionCommand::ReadOutput { reply, .. } => {
            let _ = reply.send(Err("Terminal is not running".into()));
        }
        SessionCommand::ContextExcerpt { reply, .. } => {
            let _ = reply.send(Err("Terminal is not running".into()));
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_snapshot(
    session_id: &str,
    engine: &mut TerminalEngine,
    error: Option<String>,
    selection_refresh: SelectionRefresh,
    advance_ui_gen_if_clean: bool,
    processed_ui_gen: u64,
    next_output_sel_dirty: bool,
    refresh_excerpt: bool,
    snapshot: &Arc<RwLock<SessionSnapshot>>,
    on_notify: &Arc<dyn Fn() + Send + Sync>,
) -> (bool, bool) {
    let frame_res = engine.frame();
    let search_reselected = engine.take_selection_changed_by_search();
    let title = engine.title();
    let fg_cmd = engine.foreground_command().to_string();
    let cwd = engine.cwd();
    let cols = engine.cols();
    let rows = engine.rows();
    let finished = engine.finished();
    let found = engine.found();
    let engine_status = engine.status().map(str::to_owned);

    let effective_sel_refresh = if search_reselected {
        if engine.has_selection() {
            SelectionRefresh::Recompute
        } else {
            SelectionRefresh::Clear
        }
    } else {
        selection_refresh
    };
    let (new_selection, stamp_ui_gen, clear_output_dirty) = match effective_sel_refresh {
        SelectionRefresh::None => (None, advance_ui_gen_if_clean, false),
        SelectionRefresh::Clear => (Some(None), true, true),
        SelectionRefresh::Recompute => {
            let sel = engine.copy_selection().unwrap_or_default();
            (
                Some((!sel.is_empty()).then(|| Arc::<str>::from(sel))),
                true,
                true,
            )
        }
    };

    let new_excerpt = if refresh_excerpt || search_reselected {
        engine.context_excerpt(MAX_CONTEXT_EXCERPT_BYTES).ok()
    } else {
        None
    };

    {
        let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
        let next_rev = guard.meta.revision.wrapping_add(1);
        match frame_res {
            Ok(frame) => {
                guard.frame = Arc::new(frame);
                guard.meta.status = error.or(engine_status);
            }
            Err(e) => {
                guard.meta.status = Some(e.to_string());
            }
        }
        // Commit selection text, UI watermark, and output-dirty state atomically under one lock!
        if let Some(sel_opt) = new_selection {
            guard.selection_text = sel_opt;
        }
        if stamp_ui_gen {
            guard.ui_sel_gen = guard.ui_sel_gen.max(processed_ui_gen);
        }
        guard.output_sel_dirty = if clear_output_dirty || guard.selection_text.is_none() {
            false
        } else {
            next_output_sel_dirty
        };
        if let Some(ex) = new_excerpt {
            guard.cached_excerpt = ex;
        }
        guard.meta.session_id = session_id.to_string();
        guard.meta.title = title;
        guard.meta.foreground_command = fg_cmd;
        guard.meta.cwd = cwd;
        guard.meta.cols = cols;
        guard.meta.rows = rows;
        guard.meta.finished = finished;
        guard.meta.found = found;
        guard.meta.revision = next_rev;
        let has_sel = guard.selection_text.is_some();
        let out_dirty = guard.output_sel_dirty;
        drop(guard);
        (on_notify)();
        (has_sel, out_dirty)
    }
}

fn publish_error(
    session_id: &str,
    snapshot: &Arc<RwLock<SessionSnapshot>>,
    error: String,
    on_notify: &Arc<dyn Fn() + Send + Sync>,
) {
    {
        let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
        guard.meta.session_id = session_id.to_string();
        guard.meta.finished = true;
        guard.meta.status = Some(error);
        guard.meta.revision = guard.meta.revision.wrapping_add(1);
    }
    (on_notify)();
}

/// Process-wide manager owning all live local PTY sessions on macOS Desktop.
pub struct TerminalManager {
    mode: EngineMode,
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
    /// Closing sessions retained until their VT worker + PTY supervisor finish reaping so
    /// closing a panel right before `Cmd+Q` still waits for full kill+reap on shutdown.
    closing: Mutex<Vec<Arc<TerminalSession>>>,
    on_notify: Arc<dyn Fn() + Send + Sync>,
}

impl TerminalManager {
    pub fn new(mode: EngineMode, on_notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            mode,
            sessions: Mutex::new(HashMap::new()),
            closing: Mutex::new(Vec::new()),
            on_notify,
        }
    }

    fn reap_finished_closing(&self) {
        let finished: Vec<Arc<TerminalSession>> = {
            let mut g = self.closing.lock().unwrap_or_else(|e| e.into_inner());
            let mut done = Vec::new();
            let mut i = 0;
            while i < g.len() {
                if g[i].is_worker_done() {
                    done.push(g.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            done
        };
        for s in finished {
            s.close_and_join();
        }
    }

    fn track_closing(&self, sessions: Vec<Arc<TerminalSession>>) {
        if sessions.is_empty() {
            return;
        }
        for s in &sessions {
            s.close();
        }
        self.closing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(sessions);
        self.reap_finished_closing();
    }

    pub fn ensure_session(
        &self,
        session_id: &str,
        cwd: Option<&Path>,
    ) -> Arc<TerminalSession> {
        self.reap_finished_closing();
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(session_id) {
            return Arc::clone(existing);
        }
        let session = TerminalSession::start(
            session_id.to_string(),
            self.mode,
            cwd.map(Path::to_path_buf),
            Arc::clone(&self.on_notify),
        );
        guard.insert(session_id.to_string(), Arc::clone(&session));
        session
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<TerminalSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    pub fn close_session(&self, session_id: &str) -> bool {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        if let Some(session) = removed {
            self.track_closing(vec![session]);
            true
        } else {
            false
        }
    }

    /// Closes any session whose ID is not present in `live_ids`.
    pub fn retain_only(&self, live_ids: &std::collections::HashSet<String>) {
        let stale: Vec<Arc<TerminalSession>> = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<String> = guard
                .keys()
                .filter(|k| !live_ids.contains(*k))
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|k| guard.remove(&k))
                .collect()
        };
        self.track_closing(stale);
    }

    pub fn list_metadata(&self) -> Vec<SessionMetadata> {
        let sessions: Vec<Arc<TerminalSession>> = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        sessions.into_iter().map(|s| s.metadata()).collect()
    }

    /// Kills and reaps every live AND previously-closing session cleanly on app shutdown.
    pub fn shutdown(&self) {
        let mut all: Vec<Arc<TerminalSession>> = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, s)| s).collect()
        };
        {
            let mut closing = self.closing.lock().unwrap_or_else(|e| e.into_inner());
            all.extend(closing.drain(..));
        }
        for session in &all {
            session.close();
        }
        for session in all {
            session.close_and_join();
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn session_manager_runs_demo_io_reads_and_reaps_cleanly() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_ref = Arc::clone(&wakes);
        let mgr = TerminalManager::new(
            EngineMode::Demo,
            Arc::new(move || {
                wakes_ref.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let sess = mgr.ensure_session("term-1", None);
        sess.send_text("echo manager works\r".into(), false);
        let out = sess.read_output(50, 4096, false).unwrap();
        assert!(out.text.contains("manager works"), "got: {}", out.text);
        assert!(wakes.load(Ordering::Relaxed) >= 1);

        // Close session then immediately shutdown: closing worker MUST be joined by shutdown!
        assert!(mgr.close_session("term-1"));
        mgr.shutdown();
        assert!(sess.is_worker_done());
        assert!(mgr.get("term-1").is_none());
    }

    #[test]
    fn trailing_excerpt_timer_updates_cache_after_burst() {
        let mgr = TerminalManager::new(EngineMode::Demo, Arc::new(|| {}));
        let sess = mgr.ensure_session("term-ex", None);
        // Send quick burst right after boot (within 150ms of initial snapshot).
        sess.send_text("echo burst_value_99\r".into(), false);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let ex = sess.cached_context_excerpt();
            if ex.text.contains("burst_value_99") {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "cached_context_excerpt stayed stale: {:?}",
            sess.cached_context_excerpt().text
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_exec_command_tracks_foreground_child_and_returns_output() {
        let mgr = TerminalManager::new(EngineMode::Real, Arc::new(|| {}));
        let sess = mgr.ensure_session("term-real-exec", None);

        // Give the real login shell a brief moment to emit its initial prompt.
        let boot_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < boot_deadline {
            let poll = sess.poll_exec_state().unwrap();
            if poll.output_seq > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let info = sess.inspect().unwrap();
        assert!(info.running);
        assert!(!info.alt_screen);

        let started = sess
            .exec_command(
                "sleep 0.35 && printf 'REAL_PTY_AGENT_%s\\n' EXEC_777".into(),
                true,
            )
            .unwrap();
        let mut saw_child = started.foreground_is_child;
        let mut saw_output = false;
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let poll = sess.poll_exec_state().unwrap();
            if poll.foreground_is_child {
                saw_child = true;
            }
            let out = sess.read_output(40, 8192, false).unwrap();
            if out.text.contains("REAL_PTY_AGENT_EXEC_777") && !poll.foreground_is_child {
                saw_output = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_output, "real PTY exec_command output never appeared");
        assert!(
            saw_child,
            "expected foreground_is_child=true while `sleep 0.35` held the PTY foreground PGID"
        );
        mgr.shutdown();
    }
}
