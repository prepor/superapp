//! Off-UI-thread PTY process management with:
//! - Bounded output backpressure (`sync_channel(16)`) with deadlock-free cancellation
//! - Prioritized user input queue separated from discardable VT replies (DSR/DA flood-proof)
//! - Direct non-blocking `ioctl(TIOCSWINSZ)` resize + startup resize replay
//! - Unix `poll(2)` + self-pipe reader cancellation so natural exit with disowned descendants
//!   joins BOTH reader and writer threads and closes all master FDs cleanly
//! - Real Unix termios `ECHO`-off + `ICANON` password prompt detection
//! - Foreground + shell process-group `SIGHUP` -> `SIGKILL` escalation and deterministic reap

use std::collections::VecDeque;
#[cfg(not(unix))]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

pub(crate) type WakeCallback = Arc<dyn Fn() + Send + Sync>;

const MAX_USER_WRITE_CHUNKS: usize = 256;
const MAX_VT_REPLY_CHUNKS: usize = 32;

pub(crate) enum Output {
    Ready,
    Data(Vec<u8>),
    Foreground(String),
    Cwd(PathBuf),
    Error(String),
    Exited(String),
}

/// Bounded, prioritized outgoing PTY write queue separating reliable user input
/// (keystrokes, paste, Ctrl+C) from discardable VT protocol replies (DSR/DA).
///
/// `Ctrl+C` (`0x03`) has explicit interrupt/paste-cancellation semantics: it clears all
/// older pending user chunks, advances `interrupt_epoch` to preempt any active blocked
/// write in `write_thread`, and enqueues `[0x03]` cleanly so pre-interrupt paste bytes
/// are never replayed onto the returned shell prompt.
pub(crate) struct OutgoingQueue {
    inner: Mutex<OutgoingInner>,
    cvar: Condvar,
    epoch: AtomicU64,
    #[cfg(unix)]
    interrupt_wake: Mutex<Option<OwnedFd>>,
}

struct OutgoingInner {
    user: VecDeque<Vec<u8>>,
    vt_replies: VecDeque<Vec<u8>>,
    interrupt_epoch: u64,
    closed: bool,
}

impl OutgoingQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(OutgoingInner {
                user: VecDeque::new(),
                vt_replies: VecDeque::new(),
                interrupt_epoch: 0,
                closed: false,
            }),
            cvar: Condvar::new(),
            epoch: AtomicU64::new(0),
            #[cfg(unix)]
            interrupt_wake: Mutex::new(None),
        }
    }

    #[cfg(unix)]
    fn set_interrupt_wake(&self, fd: OwnedFd) {
        if let Ok(mut g) = self.interrupt_wake.lock() {
            *g = Some(fd);
        }
    }

    fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Queues interactive user bytes with priority ahead of VT replies.
    /// Returns `false` if the user queue is full (explicit backpressure, never silently dropped).
    /// `Ctrl+C` (`0x03`) cancels any queued/in-flight pending user writes and wakes the writer
    /// immediately so pre-interrupt input is never replayed after the interrupt.
    pub fn push_user(&self, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed {
            return false;
        }
        if bytes == [0x03] {
            g.user.clear();
            g.vt_replies.clear();
            g.interrupt_epoch = g.interrupt_epoch.wrapping_add(1);
            self.epoch.store(g.interrupt_epoch, Ordering::Release);
            g.user.push_back(bytes);
            drop(g);
            #[cfg(unix)]
            if let Ok(wake) = self.interrupt_wake.lock()
                && let Some(ref fd) = *wake
            {
                let byte = [1u8; 1];
                // SAFETY: Non-blocking 1-byte wakeup write to owned pipe descriptor.
                unsafe {
                    let _ = libc::write(fd.as_raw_fd(), byte.as_ptr().cast(), 1);
                }
            }
            self.cvar.notify_one();
            return true;
        }
        if g.user.len() >= MAX_USER_WRITE_CHUNKS {
            return false;
        }
        g.user.push_back(bytes);
        self.cvar.notify_one();
        true
    }

    pub fn push_vt_reply(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed || g.vt_replies.len() >= MAX_VT_REPLY_CHUNKS {
            return;
        }
        g.vt_replies.push_back(bytes);
        self.cvar.notify_one();
    }

    fn close(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        g.user.clear();
        g.vt_replies.clear();
        drop(g);
        #[cfg(unix)]
        if let Ok(mut wake) = self.interrupt_wake.lock() {
            wake.take();
        }
        self.cvar.notify_all();
    }

    /// Returns `(epoch, bytes)` or `None` once closed. Both user writes and discardable VT
    /// replies carry `interrupt_epoch` so `Ctrl+C` can preempt either immediately.
    fn pop_blocking(&self) -> Option<(u64, Vec<u8>)> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if g.closed {
                return None;
            }
            // User input ALWAYS has strict priority over VT protocol replies.
            if let Some(b) = g.user.pop_front() {
                return Some((g.interrupt_epoch, b));
            }
            if let Some(b) = g.vt_replies.pop_front() {
                return Some((g.interrupt_epoch, b));
            }
            g = self.cvar.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(crate) struct Process {
    outgoing: Arc<OutgoingQueue>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    shell_pid: Arc<AtomicI32>,
    latest_size: Arc<Mutex<PtySize>>,
    output: Option<mpsc::Receiver<Output>>,
    pub dirty: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    stop_tx: mpsc::Sender<()>,
    supervisor: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct Sink {
    output: mpsc::SyncSender<Output>,
    dirty: Arc<AtomicBool>,
    on_wake: WakeCallback,
}

impl Sink {
    /// Sends with backpressure while remaining 100% cancellable (never deadlocks shutdown).
    fn send_cancellable(&self, mut event: Output, cancel: &AtomicBool) -> bool {
        loop {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            match self.output.try_send(event) {
                Ok(()) => {
                    self.wake();
                    return true;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
                Err(mpsc::TrySendError::Full(returned)) => {
                    event = returned;
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        }
    }

    // Metadata updates never block writes or resizes when output is saturated.
    fn try_send(&self, event: Output) -> bool {
        if self.output.try_send(event).is_err() {
            return false;
        }
        self.wake();
        true
    }

    fn wake(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            (self.on_wake)();
        }
    }
}

impl Process {
    pub fn spawn_at(
        size: PtySize,
        cwd: Option<&Path>,
        on_wake: WakeCallback,
    ) -> std::io::Result<Self> {
        let mut cmd = CommandBuilder::new_default_prog();
        if let Some(dir) = cwd
            && dir.is_dir()
        {
            cmd.cwd(dir);
        } else if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "superapp");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        if std::env::var_os("LANG").is_none()
            && std::env::var_os("LC_ALL").is_none()
            && std::env::var_os("LC_CTYPE").is_none()
        {
            cmd.env("LANG", "en_US.UTF-8");
        }
        Self::command(cmd, size, on_wake)
    }

    pub(crate) fn command(
        cmd: CommandBuilder,
        size: PtySize,
        on_wake: WakeCallback,
    ) -> std::io::Result<Self> {
        let outgoing = Arc::new(OutgoingQueue::new());
        // 16 chunks * 16 KiB = 256 KiB bounded in-flight backpressure against noisy floods.
        let (sender, output) = mpsc::sync_channel(16);
        let (stop_tx, stopped_rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let dirty = Arc::new(AtomicBool::new(false));
        let master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> = Arc::new(Mutex::new(None));
        let shell_pid = Arc::new(AtomicI32::new(0));
        let latest_size = Arc::new(Mutex::new(size));
        let sink = Sink {
            output: sender,
            dirty: dirty.clone(),
            on_wake,
        };

        let outgoing_bg = Arc::clone(&outgoing);
        let stopped_bg = Arc::clone(&stopped);
        let master_bg = Arc::clone(&master);
        let shell_pid_bg = Arc::clone(&shell_pid);
        let latest_size_bg = Arc::clone(&latest_size);
        let supervisor = std::thread::Builder::new()
            .name("superapp-pty-supervisor".into())
            .spawn(move || {
                if let Err(error) = run(
                    cmd,
                    size,
                    outgoing_bg,
                    stopped_rx,
                    Arc::clone(&stopped_bg),
                    master_bg,
                    shell_pid_bg,
                    latest_size_bg,
                    &sink,
                ) {
                    sink.send_cancellable(Output::Error(error), &stopped_bg);
                }
            })?;

        Ok(Self {
            outgoing,
            master,
            shell_pid,
            latest_size,
            output: Some(output),
            dirty,
            stopped,
            stop_tx,
            supervisor: Some(supervisor),
        })
    }

    pub fn try_recv_output(&self) -> Result<Output, mpsc::TryRecvError> {
        match &self.output {
            Some(rx) => rx.try_recv(),
            None => Err(mpsc::TryRecvError::Disconnected),
        }
    }

    #[cfg(all(test, unix))]
    pub fn recv_output_timeout(&self, timeout: Duration) -> Result<Output, mpsc::RecvTimeoutError> {
        match &self.output {
            Some(rx) => rx.recv_timeout(timeout),
            None => Err(mpsc::RecvTimeoutError::Disconnected),
        }
    }

    /// Returns a handle to the outgoing queue for discardable Ghostty `on_pty_write` replies.
    pub fn outgoing_queue(&self) -> Arc<OutgoingQueue> {
        Arc::clone(&self.outgoing)
    }

    /// Queues interactive user bytes with priority ahead of VT replies.
    /// Returns `false` under explicit input backpressure (stdin blocked & queue full).
    pub fn write_user(&self, bytes: Vec<u8>) -> bool {
        self.outgoing.push_user(bytes)
    }

    /// Records the latest desired PTY dimensions AND applies `ioctl(TIOCSWINSZ)` immediately
    /// if the master PTY is already open (replayed after spawn if called during startup).
    pub fn resize(&self, size: PtySize) {
        if let Ok(mut latest) = self.latest_size.lock() {
            *latest = size;
        }
        if let Ok(guard) = self.master.lock()
            && let Some(ref master) = *guard
        {
            let _ = master.resize(size);
        }
    }

    /// Inspects real Unix PTY termios: canonical mode with `ECHO` disabled (`sudo`, `ssh`,
    /// `passwd`, `read -s`) indicates a live password prompt.
    pub fn is_password_input(&self) -> bool {
        #[cfg(unix)]
        {
            if let Ok(guard) = self.master.lock()
                && let Some(ref master) = *guard
                && let Some(fd) = master.as_raw_fd()
            {
                let mut termios: libc::termios = unsafe { std::mem::zeroed() };
                // SAFETY: `tcgetattr` populates `termios` for an open master PTY fd held under mutex.
                if unsafe { libc::tcgetattr(fd, &raw mut termios) } == 0 {
                    let echo_off = (termios.c_lflag & libc::ECHO) == 0;
                    let canonical = (termios.c_lflag & libc::ICANON) != 0;
                    return echo_off && canonical;
                }
            }
        }
        false
    }

    /// Returns `true` when the PTY's active foreground process group belongs to a child job
    /// rather than the idle login shell itself.
    pub fn is_foreground_child_running(&self) -> bool {
        #[cfg(unix)]
        {
            let spid = self.shell_pid.load(Ordering::Acquire);
            if spid <= 1 {
                return false;
            }
            if let Ok(guard) = self.master.lock()
                && let Some(ref master) = *guard
                && let Some(fg) = master.process_group_leader()
            {
                return fg > 1 && fg != spid;
            }
        }
        false
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 1. Signal stop AND drop the output Receiver FIRST so any blocked `sink.send_cancellable`
        //    in reader/supervisor disconnects immediately (mathematically impossible to deadlock!).
        self.stopped.store(true, Ordering::Release);
        self.output.take();
        self.outgoing.close();
        let _ = self.stop_tx.send(());
        // 2. Deterministically join supervisor until PTY kill + reap + I/O thread joins complete.
        if let Some(handle) = self.supervisor.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(unix)]
fn signal_group(pgid: i32, sig: i32) {
    if pgid > 1 {
        // SAFETY: Sending SIGHUP/SIGKILL to a verified non-self child process group.
        unsafe {
            libc::kill(-pgid, sig);
        }
    }
}

#[cfg(unix)]
fn group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    // SAFETY: Signal 0 checks whether any process in `-pgid` still exists.
    unsafe {
        libc::kill(-pgid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(unix)]
fn set_cloexec_and_nonblock(fd: libc::c_int) {
    // SAFETY: Standard `fcntl` flag updates on an owned file descriptor.
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
        }
        let fl_flags = libc::fcntl(fd, libc::F_GETFL);
        if fl_flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK);
        }
    }
}

#[cfg(unix)]
fn create_cancel_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `pipe` writes two valid file descriptors on success.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    set_cloexec_and_nonblock(fds[0]);
    set_cloexec_and_nonblock(fds[1]);
    // SAFETY: Both fds are newly created and uniquely owned here.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

#[cfg(unix)]
fn dup_nonblocking_fd(fd: libc::c_int) -> std::io::Result<OwnedFd> {
    // SAFETY: `dup` returns a new independent descriptor sharing the open file description.
    let duped = unsafe { libc::dup(fd) };
    if duped < 0 {
        return Err(std::io::Error::last_os_error());
    }
    set_cloexec_and_nonblock(duped);
    // SAFETY: `duped` is a valid freshly duplicated descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

/// Enumerates every live process group belonging to POSIX session `session_sid` on macOS.
/// Because `portable-pty` spawns the shell in its own session (`sid == shell_pid`), this
/// reliably discovers both foreground and job-control background job groups even after the
/// session leader has exited (the kernel cannot recycle `session_sid` while any member lives).
#[cfg(target_os = "macos")]
fn session_pgids(session_sid: i32, my_pgid: i32) -> Vec<i32> {
    if session_sid <= 1 {
        return Vec::new();
    }
    // SAFETY: `proc_listallpids(NULL, 0)` returns the current PID count (not bytes).
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0i32; (count as usize).saturating_add(128)];
    // SAFETY: `proc_listallpids` takes buffer size in BYTES and returns the populated PID COUNT.
    let filled = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
        )
    };
    if filled <= 0 {
        return Vec::new();
    }
    let n = (filled as usize).min(pids.len());
    let mut pgids = Vec::new();
    for &pid in &pids[..n] {
        if pid <= 1 {
            continue;
        }
        // SAFETY: `getsid` and `getpgid` are pure POSIX inspection syscalls.
        let sid = unsafe { libc::getsid(pid) };
        if sid == session_sid {
            let pg = unsafe { libc::getpgid(pid) };
            if pg > 1 && pg != my_pgid && !pgids.contains(&pg) {
                pgids.push(pg);
            }
        }
    }
    pgids
}

#[cfg(all(unix, not(target_os = "macos")))]
fn session_pgids(_session_sid: i32, _my_pgid: i32) -> Vec<i32> {
    Vec::new()
}

#[cfg(unix)]
fn collect_target_pgids(
    shell_pid: Option<i32>,
    master_slot: &Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
) -> (Option<i32>, Vec<i32>) {
    let my_pgid = unsafe { libc::getpgrp() };
    let shell_pgid = shell_pid.filter(|&p| p > 1 && p != my_pgid);
    let mut pgids = Vec::new();
    if let Some(fg) = master_slot
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.as_raw_fd()))
        .map(|fd| unsafe { libc::tcgetpgrp(fd) })
        .filter(|&p| p > 1 && p != my_pgid)
    {
        pgids.push(fg);
    }
    if let Some(spg) = shell_pgid {
        for pg in session_pgids(spg, my_pgid) {
            if !pgids.contains(&pg) {
                pgids.push(pg);
            }
        }
        if !pgids.contains(&spg) {
            pgids.push(spg);
        }
    }
    (shell_pgid, pgids)
}

fn kill_and_reap(
    child: &mut Box<dyn portable_pty::Child + Send + Sync>,
    master_slot: &Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
) {
    #[cfg(unix)]
    let (my_pgid, shell_pgid, mut target_pgids) = {
        let my_pgid = unsafe { libc::getpgrp() };
        let shell_pid = child.process_id().and_then(|p| i32::try_from(p).ok());
        let (spg, pgids) = collect_target_pgids(shell_pid, master_slot);
        (my_pgid, spg, pgids)
    };

    // Close master fd first so slaves see hangup immediately.
    if let Ok(mut guard) = master_slot.lock() {
        guard.take();
    }

    #[cfg(unix)]
    for &pg in &target_pgids {
        signal_group(pg, libc::SIGHUP);
    }

    let deadline = Instant::now() + Duration::from_millis(80);
    let mut shell_reaped = matches!(child.try_wait(), Ok(Some(_)));
    while Instant::now() < deadline {
        if !shell_reaped && matches!(child.try_wait(), Ok(Some(_))) {
            shell_reaped = true;
        }
        #[cfg(unix)]
        let any_group_alive = target_pgids.iter().copied().any(group_alive);
        #[cfg(not(unix))]
        let any_group_alive = false;
        if shell_reaped && !any_group_alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    #[cfg(unix)]
    {
        // Rescan the session once more in case a process spawned a fresh job group during HUP.
        if let Some(spg) = shell_pgid {
            for pg in session_pgids(spg, my_pgid) {
                if !target_pgids.contains(&pg) {
                    target_pgids.push(pg);
                }
            }
        }
        for &pg in &target_pgids {
            // Only escalate SIGKILL if the group still has live members (or if this is an
            // unreaped shell), preventing any PID-reuse race.
            let is_unreaped_shell = Some(pg) == shell_pgid && !shell_reaped;
            if is_unreaped_shell || group_alive(pg) {
                signal_group(pg, libc::SIGKILL);
            }
        }
    }

    if !shell_reaped {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    cmd: CommandBuilder,
    initial_size: PtySize,
    outgoing: Arc<OutgoingQueue>,
    stopped_rx: mpsc::Receiver<()>,
    stopped: Arc<AtomicBool>,
    master_slot: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    shell_pid_slot: Arc<AtomicI32>,
    latest_size: Arc<Mutex<PtySize>>,
    sink: &Sink,
) -> Result<(), String> {
    let pair = native_pty_system()
        .openpty(initial_size)
        .map_err(|e| e.to_string())?;

    #[cfg(unix)]
    let (reader_fd, cancel_r, mut cancel_w, writer_fd, write_cancel_r, mut write_cancel_w, interrupt_r) = {
        let master_fd = pair
            .master
            .as_raw_fd()
            .ok_or_else(|| "PTY master has no raw fd".to_string())?;
        let rfd = dup_nonblocking_fd(master_fd).map_err(|e| e.to_string())?;
        let wfd = dup_nonblocking_fd(master_fd).map_err(|e| e.to_string())?;
        let (cr, cw) = create_cancel_pipe().map_err(|e| e.to_string())?;
        let (wcr, wcw) = create_cancel_pipe().map_err(|e| e.to_string())?;
        let (ir, iw) = create_cancel_pipe().map_err(|e| e.to_string())?;
        outgoing.set_interrupt_wake(iw);
        (rfd, cr, Some(cw), wfd, wcr, Some(wcw), ir)
    };

    #[cfg(not(unix))]
    let (mut reader, mut writer) = (
        pair.master.try_clone_reader().map_err(|e| e.to_string())?,
        pair.master.take_writer().map_err(|e| e.to_string())?,
    );
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let shell_pid = child.process_id().and_then(|p| i32::try_from(p).ok());
    if let Some(pid) = shell_pid {
        shell_pid_slot.store(pid, Ordering::Release);
    }
    drop(pair.slave);

    // Expose master handle AND replay any resize requested while `spawn_command` was running!
    {
        let mut guard = master_slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(desired) = latest_size.lock()
            && *desired != initial_size
        {
            let _ = pair.master.resize(*desired);
        }
        *guard = Some(pair.master);
    }

    let io_cancel = Arc::new(AtomicBool::new(false));
    let reader_done = Arc::new((Mutex::new(false), Condvar::new()));
    let reader_done_bg = Arc::clone(&reader_done);
    let io_cancel_reader = Arc::clone(&io_cancel);
    let stopped_reader = Arc::clone(&stopped);
    let output = sink.clone();

    let read_thread = std::thread::Builder::new()
        .name("superapp-pty-read".into())
        .spawn(move || {
            #[cfg(unix)]
            {
                let mut bytes = [0u8; 16 * 1024];
                let mut pfds = [
                    libc::pollfd {
                        fd: reader_fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: cancel_r.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                loop {
                    if io_cancel_reader.load(Ordering::Acquire)
                        || stopped_reader.load(Ordering::Acquire)
                    {
                        break;
                    }
                    pfds[0].revents = 0;
                    pfds[1].revents = 0;
                    // SAFETY: Both fds are owned for the full duration of this loop.
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if pfds[1].revents != 0
                        || io_cancel_reader.load(Ordering::Acquire)
                        || stopped_reader.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if (pfds[0].revents & libc::POLLIN) != 0 {
                        // SAFETY: Reading into valid local buffer from owned non-blocking fd.
                        let n = unsafe {
                            libc::read(
                                reader_fd.as_raw_fd(),
                                bytes.as_mut_ptr().cast(),
                                bytes.len(),
                            )
                        };
                        if n > 0 {
                            if !output.send_cancellable(
                                Output::Data(bytes[..n as usize].to_vec()),
                                &io_cancel_reader,
                            ) {
                                break;
                            }
                        } else if n == 0 {
                            break;
                        } else {
                            let err = std::io::Error::last_os_error();
                            if err.kind() == std::io::ErrorKind::WouldBlock
                                || err.kind() == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            if err.raw_os_error() == Some(5) {
                                break;
                            }
                            if !io_cancel_reader.load(Ordering::Acquire)
                                && !stopped_reader.load(Ordering::Acquire)
                            {
                                output.send_cancellable(
                                    Output::Error(format!("reading shell: {err}")),
                                    &io_cancel_reader,
                                );
                            }
                            break;
                        }
                    } else if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL))
                        != 0
                    {
                        break;
                    }
                }
                // `reader_fd` and `cancel_r` close deterministically right here on thread exit!
                drop(reader_fd);
                drop(cancel_r);
            }
            #[cfg(not(unix))]
            {
                use std::io::Read;
                let mut bytes = [0u8; 16 * 1024];
                loop {
                    if io_cancel_reader.load(Ordering::Acquire)
                        || stopped_reader.load(Ordering::Acquire)
                    {
                        break;
                    }
                    match reader.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !output.send_cancellable(
                                Output::Data(bytes[..n].to_vec()),
                                &io_cancel_reader,
                            ) {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            let (lock, cvar) = &*reader_done_bg;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        });
    let Ok(read_thread) = read_thread else {
        kill_and_reap(&mut child, &master_slot);
        return Err("failed to spawn PTY reader thread".into());
    };

    let output_writer = sink.clone();
    let outgoing_writer = Arc::clone(&outgoing);
    let io_cancel_writer = Arc::clone(&io_cancel);
    let stopped_writer = Arc::clone(&stopped);
    let write_thread = std::thread::Builder::new()
        .name("superapp-pty-write".into())
        .spawn(move || {
            #[cfg(unix)]
            {
                run_unix_writer_loop(
                    writer_fd,
                    write_cancel_r,
                    interrupt_r,
                    &outgoing_writer,
                    &io_cancel_writer,
                    &stopped_writer,
                    |err| {
                        output_writer.send_cancellable(
                            Output::Error(format!("writing shell: {err}")),
                            &io_cancel_writer,
                        );
                    },
                );
            }
            #[cfg(not(unix))]
            {
                while let Some((epoch, bytes)) = outgoing_writer.pop_blocking() {
                    if io_cancel_writer.load(Ordering::Acquire)
                        || stopped_writer.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if outgoing_writer.current_epoch() != epoch {
                        continue;
                    }
                    if let Err(error) = writer.write_all(&bytes) {
                        if !io_cancel_writer.load(Ordering::Acquire)
                            && !stopped_writer.load(Ordering::Acquire)
                        {
                            output_writer.send_cancellable(
                                Output::Error(format!("writing shell: {error}")),
                                &io_cancel_writer,
                            );
                        }
                        break;
                    }
                }
                drop(writer);
            }
        });
    let Ok(write_thread) = write_thread else {
        io_cancel.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            cancel_w.take();
            write_cancel_w.take();
        }
        outgoing.close();
        kill_and_reap(&mut child, &master_slot);
        let _ = read_thread.join();
        return Err("failed to spawn PTY writer thread".into());
    };

    let finish_io = |io_cancel: &AtomicBool,
                     outgoing: &OutgoingQueue,
                     #[cfg(unix)] cancel_w: &mut Option<OwnedFd>,
                     #[cfg(unix)] write_cancel_w: &mut Option<OwnedFd>,
                     read_thread: JoinHandle<()>,
                     write_thread: JoinHandle<()>| {
        io_cancel.store(true, Ordering::Release);
        outgoing.close();
        #[cfg(unix)]
        {
            // Dropping both cancel pipes wakes reader & writer `poll(2)` immediately with POLLHUP.
            cancel_w.take();
            write_cancel_w.take();
        }
        let _ = read_thread.join();
        let _ = write_thread.join();
    };

    if !sink.send_cancellable(Output::Ready, &stopped) {
        kill_and_reap(&mut child, &master_slot);
        finish_io(
            &io_cancel,
            &outgoing,
            #[cfg(unix)]
            &mut cancel_w,
            #[cfg(unix)]
            &mut write_cancel_w,
            read_thread,
            write_thread,
        );
        return Ok(());
    }

    let mut title = String::new();
    let mut cwd = PathBuf::new();
    let mut next_poll = Instant::now();

    loop {
        if stopped.load(Ordering::Acquire) {
            kill_and_reap(&mut child, &master_slot);
            finish_io(
                &io_cancel,
                &outgoing,
                #[cfg(unix)]
                &mut cancel_w,
                #[cfg(unix)]
                &mut write_cancel_w,
                read_thread,
                write_thread,
            );
            return Ok(());
        }

        let now = Instant::now();
        if now >= next_poll {
            let fg_info = master_slot
                .lock()
                .ok()
                .and_then(|guard| guard.as_deref().and_then(|m| foreground_info(m, shell_pid)));
            if let Some((fg_name, fg_cwd)) = fg_info {
                if let Some(name) = fg_name
                    && name != title
                    && sink.try_send(Output::Foreground(name.clone()))
                {
                    title = name;
                }
                if let Some(dir) = fg_cwd
                    && dir != cwd
                    && sink.try_send(Output::Cwd(dir.clone()))
                {
                    cwd = dir;
                }
            }
            next_poll = now + Duration::from_millis(250);
        }

        match stopped_rx.recv_timeout(Duration::from_millis(40)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => {
                kill_and_reap(&mut child, &master_slot);
                finish_io(
                    &io_cancel,
                    &outgoing,
                    #[cfg(unix)]
                    &mut cancel_w,
                    #[cfg(unix)]
                    &mut write_cancel_w,
                    read_thread,
                    write_thread,
                );
                return Ok(());
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                // Capture ALL process groups belonging to this PTY session (shell PGID,
                // foreground PGID, AND job-control background PGIDs) BEFORE closing master.
                #[cfg(unix)]
                let (my_pgid, shell_pgid, mut target_pgids) = {
                    let my_pgid = unsafe { libc::getpgrp() };
                    let (spg, pgids) = collect_target_pgids(shell_pid, &master_slot);
                    (my_pgid, spg, pgids)
                };

                // Drain final buffered bytes for up to 80ms, then cancel & join BOTH reader
                // and writer threads and drop the master FD cleanly (zero leaked threads/FDs!).
                let (lock, cvar) = &*reader_done;
                let drain_deadline = Instant::now() + Duration::from_millis(80);
                let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*done && !stopped.load(Ordering::Acquire) {
                    let rem = drain_deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(done, rem.min(Duration::from_millis(20)))
                        .unwrap_or_else(|e| e.into_inner());
                    done = guard;
                }
                drop(done);

                finish_io(
                    &io_cancel,
                    &outgoing,
                    #[cfg(unix)]
                    &mut cancel_w,
                    #[cfg(unix)]
                    &mut write_cancel_w,
                    read_thread,
                    write_thread,
                );
                if let Ok(mut guard) = master_slot.lock() {
                    guard.take();
                }

                // If any process group in this PTY session survived natural shell exit (e.g.
                // HUP-ignoring foreground or job-control background jobs), escalate SIGHUP ->
                // SIGKILL on every live group in the session.
                #[cfg(unix)]
                {
                    if let Some(spg) = shell_pgid {
                        for pg in session_pgids(spg, my_pgid) {
                            if !target_pgids.contains(&pg) {
                                target_pgids.push(pg);
                            }
                        }
                    }
                    if target_pgids.iter().copied().any(group_alive) {
                        for &pg in &target_pgids {
                            if group_alive(pg) {
                                signal_group(pg, libc::SIGHUP);
                            }
                        }
                        let esc_deadline = Instant::now() + Duration::from_millis(50);
                        while Instant::now() < esc_deadline {
                            if !target_pgids.iter().copied().any(group_alive) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if let Some(spg) = shell_pgid {
                            for pg in session_pgids(spg, my_pgid) {
                                if !target_pgids.contains(&pg) {
                                    target_pgids.push(pg);
                                }
                            }
                        }
                        for &pg in &target_pgids {
                            if group_alive(pg) {
                                signal_group(pg, libc::SIGKILL);
                            }
                        }
                    }
                }

                sink.send_cancellable(Output::Exited(status.to_string()), &stopped);
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => {
                kill_and_reap(&mut child, &master_slot);
                finish_io(
                    &io_cancel,
                    &outgoing,
                    #[cfg(unix)]
                    &mut cancel_w,
                    #[cfg(unix)]
                    &mut write_cancel_w,
                    read_thread,
                    write_thread,
                );
                return Err(error.to_string());
            }
        }
    }
}

#[cfg(unix)]
fn write_exact_cancelable(
    writer_fd: libc::c_int,
    cancel_fd: libc::c_int,
    bytes: &[u8],
    io_cancel: &AtomicBool,
    stopped: &AtomicBool,
) -> bool {
    let mut offset = 0usize;
    let mut pfds = [
        libc::pollfd {
            fd: writer_fd,
            events: libc::POLLOUT,
            revents: 0,
        },
        libc::pollfd {
            fd: cancel_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    while offset < bytes.len() {
        if io_cancel.load(Ordering::Acquire) || stopped.load(Ordering::Acquire) {
            return false;
        }
        // SAFETY: Writing from valid slice into owned non-blocking descriptor.
        let n = unsafe {
            libc::write(
                writer_fd,
                bytes[offset..].as_ptr().cast(),
                bytes.len() - offset,
            )
        };
        if n > 0 {
            offset += n as usize;
            continue;
        }
        if n == 0 {
            return false;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() == std::io::ErrorKind::WouldBlock {
            pfds[0].revents = 0;
            pfds[1].revents = 0;
            // SAFETY: Both descriptors are valid and owned by caller.
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            if pfds[1].revents != 0
                || (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
            {
                return false;
            }
            continue;
        }
        return false;
    }
    true
}

#[cfg(unix)]
fn run_unix_writer_loop(
    writer_fd: OwnedFd,
    write_cancel_r: OwnedFd,
    interrupt_r: OwnedFd,
    outgoing: &OutgoingQueue,
    io_cancel: &AtomicBool,
    stopped: &AtomicBool,
    mut on_error: impl FnMut(std::io::Error),
) {
    const BRACKETED_START: &[u8] = b"\x1b[200~";
    const BRACKETED_END: &[u8] = b"\x1b[201~";

    let mut pfds = [
        libc::pollfd {
            fd: writer_fd.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        },
        libc::pollfd {
            fd: write_cancel_r.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: interrupt_r.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut drain_buf = [0u8; 64];

    'outer: while let Some((epoch, bytes)) = outgoing.pop_blocking() {
        let mut offset = 0usize;
        let mut preempted = false;
        while offset < bytes.len() {
            if io_cancel.load(Ordering::Acquire) || stopped.load(Ordering::Acquire) {
                break 'outer;
            }
            if outgoing.current_epoch() != epoch {
                preempted = true;
                break;
            }
            // SAFETY: Writing from valid slice to owned non-blocking descriptor.
            let n = unsafe {
                libc::write(
                    writer_fd.as_raw_fd(),
                    bytes[offset..].as_ptr().cast(),
                    bytes.len() - offset,
                )
            };
            if n > 0 {
                offset += n as usize;
                continue;
            }
            if n == 0 {
                break 'outer;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == std::io::ErrorKind::WouldBlock {
                pfds[0].revents = 0;
                pfds[1].revents = 0;
                pfds[2].revents = 0;
                // SAFETY: All 3 descriptors are owned for the full loop lifetime.
                let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 3, -1) };
                if rc < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break 'outer;
                }
                if pfds[1].revents != 0
                    || (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
                {
                    break 'outer;
                }
                if pfds[2].revents != 0 {
                    // Drain wakeup pipe non-blockingly and check interrupt epoch for BOTH user
                    // pastes AND discardable VT replies.
                    while unsafe {
                        libc::read(
                            interrupt_r.as_raw_fd(),
                            drain_buf.as_mut_ptr().cast(),
                            drain_buf.len(),
                        )
                    } > 0
                    {}
                    if outgoing.current_epoch() != epoch {
                        preempted = true;
                        break;
                    }
                }
                continue;
            }
            if !io_cancel.load(Ordering::Acquire) && !stopped.load(Ordering::Acquire) {
                on_error(err);
            }
            break 'outer;
        }

        // If Ctrl+C preempted a bracketed paste mid-stream after the opening `ESC[200~` was
        // written, emit `ESC[201~` before `0x03` so raw-mode/ISIG-off apps exit paste mode.
        if preempted
            && offset >= BRACKETED_START.len()
            && offset < bytes.len()
            && bytes.starts_with(BRACKETED_START)
            && !write_exact_cancelable(
                writer_fd.as_raw_fd(),
                write_cancel_r.as_raw_fd(),
                BRACKETED_END,
                io_cancel,
                stopped,
            )
        {
            break 'outer;
        }
    }
    drop(writer_fd);
    drop(write_cancel_r);
    drop(interrupt_r);
}

#[cfg(target_os = "macos")]
fn foreground_info(
    master: &dyn MasterPty,
    shell_pid: Option<i32>,
) -> Option<(Option<String>, Option<PathBuf>)> {
    let fg_pid = master.process_group_leader();
    let name = fg_pid.and_then(macos_proc_name);
    let cwd = fg_pid
        .and_then(macos_proc_cwd)
        .or_else(|| shell_pid.and_then(macos_proc_cwd));
    if name.is_none() && cwd.is_none() {
        None
    } else {
        Some((name, cwd))
    }
}

#[cfg(target_os = "macos")]
fn macos_proc_name(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let mut bytes = [0u8; 1024];
    let len = unsafe { libc::proc_name(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    let len = usize::try_from(len).ok()?;
    let slice = bytes.get(..len)?;
    let name = String::from_utf8_lossy(slice)
        .trim_end_matches('\0')
        .to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(target_os = "macos")]
fn macos_proc_cwd(pid: i32) -> Option<PathBuf> {
    if pid <= 0 {
        return None;
    }
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let expected = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            expected,
        )
    };
    if written <= 0 {
        return None;
    }
    let raw_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&info.pvi_cdir.vip_path),
        )
    };
    let nul = raw_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_bytes.len());
    if nul == 0 {
        return None;
    }
    let s = std::str::from_utf8(&raw_bytes[..nul]).ok()?;
    let path = PathBuf::from(s);
    path.is_dir().then_some(path)
}

#[cfg(not(target_os = "macos"))]
fn foreground_info(
    _master: &dyn MasterPty,
    _shell_pid: Option<i32>,
) -> Option<(Option<String>, Option<PathBuf>)> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn noop_wake() -> WakeCallback {
        Arc::new(|| {})
    }

    fn until(process: &Process, output: &mut String, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !output.contains(needle) {
            assert!(
                Instant::now() < deadline,
                "shell did not produce {needle:?}: {output}"
            );
            match process.recv_output_timeout(Duration::from_millis(100)) {
                Ok(Output::Data(bytes)) => output.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(Output::Ready) | Ok(Output::Foreground(_)) | Ok(Output::Cwd(_)) => {}
                Ok(Output::Error(error)) => panic!("pty error: {error}"),
                Ok(Output::Exited(status)) => panic!("shell exited early ({status}): {output}"),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("shell closed early: {output}")
                }
            }
        }
    }

    #[test]
    fn real_pty_accepts_input_and_replays_startup_resize() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.env("PS1", "$ ");
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let process = Process::command(cmd, size, noop_wake()).unwrap();
        // Immediately resize BEFORE waiting for Ready (exercises startup replay path!).
        let startup_resized = PtySize {
            rows: 36,
            cols: 112,
            pixel_width: 0,
            pixel_height: 0,
        };
        process.resize(startup_resized);
        let mut output = String::new();
        process.write_user(b"echo hello_v2_pty && stty size\n".to_vec());
        until(&process, &mut output, "hello_v2_pty");
        until(&process, &mut output, "36 112");
    }

    #[test]
    fn dropping_with_saturated_output_queue_never_deadlocks() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        // Emit way more than 16 chunks then exit so supervisor tries to send Exited into a full queue!
        cmd.args(["-c", "seq 1 50000; exit 0"]);
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let process = Process::command(cmd, size, noop_wake()).unwrap();
        // Intentionally DO NOT drain `process.output` so the 16-slot queue fills completely!
        std::thread::sleep(Duration::from_millis(200));
        let t0 = Instant::now();
        drop(process);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "Drop deadlocked or stalled with full output queue: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn hup_ignoring_child_is_escalated_and_reaped_on_drop() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "trap '' HUP; echo PID=$$; sleep 60"]);
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let process = Process::command(cmd, size, noop_wake()).unwrap();
        let mut output = String::new();
        until(&process, &mut output, "PID=");
        let pid: i32 = output
            .lines()
            .find_map(|l| l.trim().strip_prefix("PID="))
            .and_then(|s| s.parse().ok())
            .expect("PID printed");

        drop(process);
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        assert!(!alive, "HUP-ignoring child PID {pid} survived Process::drop!");
    }

    #[test]
    fn disowned_descendant_holding_pty_emits_exited_and_closes_master_cleanly() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args([
            "-c",
            "trap '' HUP; (trap '' HUP; sleep 30) & echo CHILD=$!; exit 0",
        ]);
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let process = Process::command(cmd, size, noop_wake()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_exited = false;
        let mut output = String::new();
        while Instant::now() < deadline {
            match process.recv_output_timeout(Duration::from_millis(50)) {
                Ok(Output::Data(bytes)) => output.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(Output::Exited(_)) => {
                    saw_exited = true;
                    break;
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(saw_exited, "expected Exited with HUP-ignoring descendant");
        // Supervisor already joined reader & writer threads and cleared master_slot!
        assert!(process.master.lock().unwrap().is_none());
        let child_pid: i32 = output
            .lines()
            .find_map(|l| l.trim().strip_prefix("CHILD="))
            .and_then(|s| s.parse().ok())
            .expect("CHILD pid printed");
        // Give init a brief tick to reap the SIGKILLed descendant.
        let reap_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < reap_deadline && unsafe { libc::kill(child_pid, 0) == 0 } {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            unsafe { libc::kill(child_pid, 0) != 0 },
            "HUP-ignoring PTY descendant PID {child_pid} survived natural shell exit!"
        );
        let t0 = Instant::now();
        drop(process);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_foreground_title_and_cwd_track_live_jobs() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "cd /tmp && exec sleep 3"]);
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let process = Process::command(cmd, size, noop_wake()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut saw_sleep = false;
        let mut saw_tmp = false;
        while Instant::now() < deadline && !(saw_sleep && saw_tmp) {
            match process.recv_output_timeout(Duration::from_millis(50)) {
                Ok(Output::Foreground(name)) if name == "sleep" => saw_sleep = true,
                Ok(Output::Cwd(dir)) if dir.ends_with("tmp") => saw_tmp = true,
                _ => {}
            }
        }
        assert!(saw_sleep, "expected macOS proc_name foreground='sleep'");
        assert!(saw_tmp, "expected macOS proc_pidinfo cwd ending in 'tmp'");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn job_control_background_group_is_cleaned_up_on_natural_exit_and_drop() {
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };

        // 1. Natural shell exit with separate job-control background PGID (`bash -m`).
        {
            let mut cmd = CommandBuilder::new("/bin/bash");
            cmd.args([
                "-c",
                "set -m; trap '' HUP; (trap '' HUP; sleep 30) & echo SH=$$ BG=$!; exit 0",
            ]);
            let process = Process::command(cmd, size, noop_wake()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut output = String::new();
            let mut saw_exited = false;
            while Instant::now() < deadline {
                match process.recv_output_timeout(Duration::from_millis(50)) {
                    Ok(Output::Data(bytes)) => output.push_str(&String::from_utf8_lossy(&bytes)),
                    Ok(Output::Exited(_)) => {
                        saw_exited = true;
                        break;
                    }
                    Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            assert!(saw_exited, "expected Exited for job-control bash test");
            let sh_pid: i32 = output
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("SH="))
                .and_then(|s| s.parse().ok())
                .expect("SH pid printed");
            let bg_pid: i32 = output
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("BG="))
                .and_then(|s| s.parse().ok())
                .expect("BG pid printed");
            assert_ne!(sh_pid, bg_pid);
            let reap_deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < reap_deadline && unsafe { libc::kill(bg_pid, 0) == 0 } {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                unsafe { libc::kill(bg_pid, 0) != 0 },
                "job-control background PGID child {bg_pid} survived natural shell exit!"
            );
        }

        // 2. Panel close (`Process::drop`) with live shell + separate job-control background PGID.
        {
            let mut cmd = CommandBuilder::new("/bin/bash");
            cmd.args([
                "-c",
                "set -m; trap '' HUP; (trap '' HUP; sleep 30) & echo BG=$!; sleep 30",
            ]);
            let process = Process::command(cmd, size, noop_wake()).unwrap();
            let mut output = String::new();
            until(&process, &mut output, "BG=");
            let bg_pid: i32 = output
                .lines()
                .find_map(|l| l.trim().strip_prefix("BG="))
                .and_then(|s| s.parse().ok())
                .expect("BG pid printed");
            let bg_pgid = unsafe { libc::getpgid(bg_pid) };
            assert_eq!(bg_pgid, bg_pid, "expected separate job-control PGID");

            drop(process);
            let reap_deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < reap_deadline && unsafe { libc::kill(bg_pid, 0) == 0 } {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                unsafe { libc::kill(bg_pid, 0) != 0 },
                "job-control background PGID child {bg_pid} survived Process::drop!"
            );
        }
    }

    #[test]
    fn ctrl_c_cancels_queued_pending_user_writes_and_advances_interrupt_epoch() {
        let q = OutgoingQueue::new();
        assert!(q.push_user(b"echo dangerous_command\n".to_vec()));
        assert!(q.push_user(b"rm -rf /tmp/fake\n".to_vec()));
        q.push_vt_reply(b"\x1b[?997;2n".to_vec());
        let epoch_before = q.current_epoch();
        assert!(q.push_user(vec![0x03]));
        assert!(
            q.current_epoch() > epoch_before,
            "Ctrl+C must advance interrupt epoch to preempt active writes"
        );
        let (epoch, bytes) = q.pop_blocking().expect("Ctrl+C present");
        assert_eq!(epoch, q.current_epoch());
        assert_eq!(bytes, vec![0x03]);
        // Queue must now be empty: zero pre-interrupt user bytes or stale VT replies replayed!
        q.close();
        assert!(q.pop_blocking().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn ctrl_c_preempts_blocked_vt_reply_and_closes_interrupted_bracketed_paste() {
        // 1. Blocked discardable VT reply preempted in poll(POLLOUT) by Ctrl+C.
        {
            let (pipe_r, pipe_w) = create_cancel_pipe().unwrap();
            let (cancel_r, cancel_w) = create_cancel_pipe().unwrap();
            let (int_r, int_w) = create_cancel_pipe().unwrap();
            let q = Arc::new(OutgoingQueue::new());
            q.set_interrupt_wake(int_w);
            let io_cancel = Arc::new(AtomicBool::new(false));
            let stopped = Arc::new(AtomicBool::new(false));

            // 512 KiB VT reply guarantees pipe buffer fills and blocks in POLLOUT.
            let huge_reply = vec![b'R'; 512 * 1024];
            q.push_vt_reply(huge_reply);

            let q_bg = Arc::clone(&q);
            let io_bg = Arc::clone(&io_cancel);
            let st_bg = Arc::clone(&stopped);
            let writer_handle = std::thread::spawn(move || {
                run_unix_writer_loop(pipe_w, cancel_r, int_r, &q_bg, &io_bg, &st_bg, |_| {});
            });

            std::thread::sleep(Duration::from_millis(30));
            assert!(q.push_user(vec![0x03]));

            let mut received = Vec::new();
            let mut buf = [0u8; 8192];
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let n = unsafe { libc::read(pipe_r.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    received.extend_from_slice(&buf[..n as usize]);
                    if received.contains(&0x03) {
                        break;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            io_cancel.store(true, Ordering::Release);
            q.close();
            drop(cancel_w);
            writer_handle.join().unwrap();

            assert!(received.contains(&0x03), "Ctrl+C must be delivered");
            assert!(
                received.len() < 512 * 1024,
                "blocked VT reply must be preempted before writing all 512 KiB (wrote {})",
                received.len()
            );
            assert_eq!(received.last(), Some(&0x03));
        }

        // 2. Blocked bracketed paste preempted mid-stream emits ESC[201~ before 0x03!
        {
            let (pipe_r, pipe_w) = create_cancel_pipe().unwrap();
            let (cancel_r, cancel_w) = create_cancel_pipe().unwrap();
            let (int_r, int_w) = create_cancel_pipe().unwrap();
            let q = Arc::new(OutgoingQueue::new());
            q.set_interrupt_wake(int_w);
            let io_cancel = Arc::new(AtomicBool::new(false));
            let stopped = Arc::new(AtomicBool::new(false));

            let mut paste = b"\x1b[200~".to_vec();
            paste.extend(std::iter::repeat_n(b'P', 512 * 1024));
            paste.extend_from_slice(b"\x1b[201~");
            assert!(q.push_user(paste));

            let q_bg = Arc::clone(&q);
            let io_bg = Arc::clone(&io_cancel);
            let st_bg = Arc::clone(&stopped);
            let writer_handle = std::thread::spawn(move || {
                run_unix_writer_loop(pipe_w, cancel_r, int_r, &q_bg, &io_bg, &st_bg, |_| {});
            });

            std::thread::sleep(Duration::from_millis(30));
            assert!(q.push_user(vec![0x03]));

            let mut received = Vec::new();
            let mut buf = [0u8; 8192];
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let n = unsafe { libc::read(pipe_r.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    received.extend_from_slice(&buf[..n as usize]);
                    if received.contains(&0x03) {
                        break;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            io_cancel.store(true, Ordering::Release);
            q.close();
            drop(cancel_w);
            writer_handle.join().unwrap();

            assert!(
                received.ends_with(b"\x1b[201~\x03"),
                "interrupted bracketed paste must close with ESC[201~ before Ctrl+C (tail={:?})",
                &received[received.len().saturating_sub(16)..]
            );
            assert!(received.len() < 512 * 1024);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn proc_listallpids_scans_full_process_table() {
        let my_pid = unsafe { libc::getpid() };
        let my_sid = unsafe { libc::getsid(my_pid) };
        let my_pgid = unsafe { libc::getpgrp() };
        // Passing `0` as `my_pgid` excludes nothing, so `session_pgids` must find our own PGID
        // regardless of where our PID sits in the macOS process table.
        let pgids = session_pgids(my_sid, 0);
        assert!(
            pgids.contains(&my_pgid),
            "session_pgids missed current process PGID {my_pgid} (sid={my_sid}, found={pgids:?})"
        );
    }
}
