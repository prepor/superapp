//! Per-directory non-recursive filesystem watcher:
//! - macOS: CoreServices `FSEvents` (coalesced 80ms latency, filtered strictly to direct children
//!   and watched directories themselves — never recursive into deep subtrees).
//! - Android / Linux: `inotify` (inherently non-recursive, self-pipe wakeup, `IN_Q_OVERFLOW` recovery).
//! - Tests / headless: `Unwatched` no-op watcher (deterministic, unaffected by host disk noise).

use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};

/// Callback fired whenever one or more watched directories experienced a coalesced burst of changes.
pub type WatchCallback = Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>;

/// Per-directory non-recursive filesystem watcher handle.
pub struct DirWatcher {
    state: Arc<WatcherShared>,
    backend: Backend,
}

struct WatcherShared {
    /// Original requested directory paths -> canonical resolved target at watch registration time.
    wanted: Mutex<HashMap<PathBuf, Option<PathBuf>>>,
    stop: AtomicBool,
    on_changed: WatchCallback,
}

enum Backend {
    Noop,
    #[cfg(target_os = "macos")]
    Mac(mac_impl::MacWatcher),
    #[cfg(any(target_os = "android", target_os = "linux"))]
    Linux(linux_impl::LinuxWatcher),
}

impl DirWatcher {
    /// Creates an inert watcher for tests and headless scripts (never watches the real OS disk).
    pub fn noop(on_changed: WatchCallback) -> Self {
        Self {
            state: Arc::new(WatcherShared {
                wanted: Mutex::new(HashMap::new()),
                stop: AtomicBool::new(false),
                on_changed,
            }),
            backend: Backend::Noop,
        }
    }

    /// Starts the platform native watcher (`FSEvents` on macOS, `inotify` on Android/Linux).
    pub fn start_native(on_changed: WatchCallback) -> Self {
        let state = Arc::new(WatcherShared {
            wanted: Mutex::new(HashMap::new()),
            stop: AtomicBool::new(false),
            on_changed,
        });
        #[cfg(target_os = "macos")]
        let backend = Backend::Mac(mac_impl::MacWatcher::start(state.clone()));
        #[cfg(any(target_os = "android", target_os = "linux"))]
        let backend = Backend::Linux(linux_impl::LinuxWatcher::start(state.clone()));
        #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "linux")))]
        let backend = Backend::Noop;
        Self { state, backend }
    }

    /// Replaces the exact set of directories to watch (deduplicated).
    /// Canonicalization happens asynchronously on the watcher thread so UI callers never block on disk.
    pub fn set_watched_dirs(&self, dirs: impl IntoIterator<Item = PathBuf>) {
        let wanted_set: HashSet<PathBuf> = dirs.into_iter().collect();
        let changed = {
            let mut g = self.state.wanted.lock().expect("watcher wanted lock");
            let same_keys = g.len() == wanted_set.len() && g.keys().all(|k| wanted_set.contains(k));
            if same_keys {
                false
            } else {
                let mut next: HashMap<PathBuf, Option<PathBuf>> = HashMap::with_capacity(wanted_set.len());
                for d in wanted_set {
                    let prev = g.get(&d).cloned().flatten();
                    next.insert(d, prev);
                }
                *g = next;
                true
            }
        };
        if changed {
            self.wake();
        }
    }

    /// Explicitly reports a directory change (used in tests or after internal writes).
    pub fn notify_changed(&self, dir: PathBuf) {
        (self.state.on_changed)(vec![dir]);
    }

    fn wake(&self) {
        match &self.backend {
            Backend::Noop => {}
            #[cfg(target_os = "macos")]
            Backend::Mac(m) => m.wake(),
            #[cfg(any(target_os = "android", target_os = "linux"))]
            Backend::Linux(l) => l.wake(),
        }
    }

    pub fn shutdown(&self) {
        self.state.stop.store(true, Ordering::Release);
        self.wake();
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Checks if any watched directory's resolved symlink target changed since registration.
/// Returns `true` whenever at least one canonical target changed (requiring stream/watch rebuild).
#[allow(dead_code)]
fn collect_repointed_dirs(
    wanted: &mut HashMap<PathBuf, Option<PathBuf>>,
    out: &mut HashSet<PathBuf>,
) -> bool {
    let mut any_changed = false;
    for (req, prev_resolved) in wanted.iter_mut() {
        let now_resolved = std::fs::canonicalize(req).ok();
        if *prev_resolved != now_resolved {
            *prev_resolved = now_resolved;
            out.insert(req.clone());
            any_changed = true;
        }
    }
    any_changed
}

// ---------------------------------------------------------------------------
// macOS CoreServices FSEvents backend
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod mac_impl {
    use super::*;
    use std::ffi::{CStr, CString, c_void};
    use std::thread::{self, JoinHandle};

    type CFIndex = isize;
    type CFTimeInterval = f64;
    type CFAllocatorRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFRunLoopRef = *mut c_void;
    type FSEventStreamRef = *mut c_void;
    type FSEventStreamEventFlags = u32;
    type FSEventStreamEventId = u64;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: u64 = 0xFFFF_FFFF_FFFF_FFFF;
    const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: u32 = 0x0000_0002;
    const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: u32 = 0x0000_0010;
    const K_FS_EVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
    const K_FS_EVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
    const K_FS_EVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;

    #[repr(C)]
    struct FSEventStreamContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<extern "C" fn(*const c_void)>,
        copy_description: Option<extern "C" fn(*const c_void) -> CFStringRef>,
    }

    type FSEventStreamCallback = extern "C" fn(
        stream_ref: FSEventStreamRef,
        client_call_back_info: *mut c_void,
        num_events: usize,
        event_paths: *mut c_void,
        event_flags: *const FSEventStreamEventFlags,
        event_ids: *const FSEventStreamEventId,
    );

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: CFStringRef;
        static kCFTypeArrayCallBacks: c_void;
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const libc::c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFArrayCreate(
            alloc: CFAllocatorRef,
            values: *const *const c_void,
            num_values: CFIndex,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFRelease(cf: *const c_void);
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopRunInMode(
            mode: CFStringRef,
            seconds: CFTimeInterval,
            return_after_source_handled: u8,
        ) -> i32;
        fn CFRunLoopStop(rl: CFRunLoopRef);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: CFAllocatorRef,
            callback: FSEventStreamCallback,
            context: *mut FSEventStreamContext,
            paths_to_watch: CFArrayRef,
            since_when: FSEventStreamEventId,
            latency: CFTimeInterval,
            flags: u32,
        ) -> FSEventStreamRef;
        fn FSEventStreamScheduleWithRunLoop(
            stream_ref: FSEventStreamRef,
            run_loop: CFRunLoopRef,
            run_loop_mode: CFStringRef,
        );
        fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> u8;
        fn FSEventStreamStop(stream_ref: FSEventStreamRef);
        fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
        fn FSEventStreamRelease(stream_ref: FSEventStreamRef);
    }

    struct RunLoopSlot(usize);
    unsafe impl Send for RunLoopSlot {}

    pub struct MacWatcher {
        run_loop: Arc<Mutex<Option<RunLoopSlot>>>,
        dirty_set: Arc<AtomicBool>,
        wake_pair: Arc<(Mutex<bool>, Condvar)>,
        join: Option<JoinHandle<()>>,
    }

    struct CallbackEnv {
        shared: Arc<WatcherShared>,
        /// Map from resolved/canonical path -> original requested dir(s).
        rev_map: HashMap<PathBuf, Vec<PathBuf>>,
    }

    /// Returns `true` for shallow system roots where attaching a parent `FILE_EVENTS` FSEvents
    /// stream would flood callbacks with unrelated system/home writes.
    fn is_shallow_noisy_parent(p: &Path) -> bool {
        let comps = p.components().count();
        comps <= 2 // `/` (1) or `/Users`, `/Volumes`, `/private`, `/System` (2)
    }

    extern "C" fn fs_callback(
        _stream: FSEventStreamRef,
        info: *mut c_void,
        num_events: usize,
        event_paths: *mut c_void,
        event_flags: *const FSEventStreamEventFlags,
        _event_ids: *const FSEventStreamEventId,
    ) {
        if info.is_null() || event_paths.is_null() || event_flags.is_null() {
            return;
        }
        let env = unsafe { &*(info as *const CallbackEnv) };
        let paths_ptr = event_paths as *const *const libc::c_char;
        let mut hit: HashSet<PathBuf> = HashSet::new();
        let mut overflow = false;

        for i in 0..num_events {
            let flags = unsafe { *event_flags.add(i) };
            if flags
                & (K_FS_EVENT_FLAG_MUST_SCAN_SUBDIRS
                    | K_FS_EVENT_FLAG_USER_DROPPED
                    | K_FS_EVENT_FLAG_KERNEL_DROPPED)
                != 0
            {
                overflow = true;
                break;
            }
            let c_ptr = unsafe { *paths_ptr.add(i) };
            if c_ptr.is_null() {
                continue;
            }
            let raw = unsafe { CStr::from_ptr(c_ptr) }.to_string_lossy();
            let ev_path = Path::new(raw.as_ref());
            // Match exact watched directory OR its direct children (non-recursive!).
            if let Some(reqs) = env.rev_map.get(ev_path) {
                hit.extend(reqs.iter().cloned());
            }
            if let Some(parent) = ev_path.parent()
                && let Some(reqs) = env.rev_map.get(parent)
            {
                hit.extend(reqs.iter().cloned());
            }
        }

        if overflow {
            let g = env.shared.wanted.lock().expect("watcher wanted lock");
            hit.extend(g.keys().cloned());
        }

        if !hit.is_empty() {
            (env.shared.on_changed)(hit.into_iter().collect());
        }
    }

    impl MacWatcher {
        pub fn start(shared: Arc<WatcherShared>) -> Self {
            let run_loop: Arc<Mutex<Option<RunLoopSlot>>> = Arc::new(Mutex::new(None));
            let dirty_set = Arc::new(AtomicBool::new(true));
            let wake_pair = Arc::new((Mutex::new(false), Condvar::new()));
            let rl_bg = run_loop.clone();
            let dirty_bg = dirty_set.clone();
            let wake_bg = wake_pair.clone();

            let join = thread::Builder::new()
                .name("superapp-files-fsevents".into())
                .spawn(move || {
                    let rl = unsafe { CFRunLoopGetCurrent() };
                    *rl_bg.lock().expect("rl lock") = Some(RunLoopSlot(rl as usize));

                    let mut active_stream: Option<(FSEventStreamRef, Box<CallbackEnv>)> = None;

                    while !shared.stop.load(Ordering::Acquire) {
                        if dirty_bg.swap(false, Ordering::AcqRel) {
                            // Tear down old stream before rebuilding for updated watch set.
                            if let Some((stream, _env)) = active_stream.take() {
                                unsafe {
                                    FSEventStreamStop(stream);
                                    FSEventStreamInvalidate(stream);
                                    FSEventStreamRelease(stream);
                                }
                            }
                            // Canonicalize on the watcher thread (never on the UI thread).
                            let snapshot: HashMap<PathBuf, Option<PathBuf>> = {
                                let mut g = shared.wanted.lock().expect("wanted lock");
                                for (req, resolved) in g.iter_mut() {
                                    *resolved = std::fs::canonicalize(req).ok();
                                }
                                g.clone()
                            };
                            if !snapshot.is_empty() {
                                let mut watch_roots: HashSet<PathBuf> = HashSet::new();
                                let mut rev_map: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
                                for (req, resolved) in snapshot {
                                    let target = resolved.unwrap_or_else(|| req.clone());
                                    rev_map.entry(target.clone()).or_default().push(req.clone());
                                    rev_map.entry(req.clone()).or_default().push(req.clone());
                                    watch_roots.insert(target.clone());
                                    // Watch direct parent for rename/remove unless parent is a shallow root (`/`, `/Users`).
                                    if let Some(p) = target.parent()
                                        && !p.as_os_str().is_empty()
                                        && !is_shallow_noisy_parent(p)
                                    {
                                        watch_roots.insert(p.to_path_buf());
                                    }
                                }
                                let mut cf_strings: Vec<CFStringRef> = Vec::new();
                                for p in &watch_roots {
                                    if let Ok(cstr) = CString::new(p.to_string_lossy().as_bytes()) {
                                        let s = unsafe {
                                            CFStringCreateWithCString(
                                                std::ptr::null(),
                                                cstr.as_ptr(),
                                                K_CF_STRING_ENCODING_UTF8,
                                            )
                                        };
                                        if !s.is_null() {
                                            cf_strings.push(s);
                                        }
                                    }
                                }
                                if !cf_strings.is_empty() {
                                    let arr = unsafe {
                                        CFArrayCreate(
                                            std::ptr::null(),
                                            cf_strings.as_ptr(),
                                            cf_strings.len() as CFIndex,
                                            &kCFTypeArrayCallBacks as *const c_void,
                                        )
                                    };
                                    let mut env = Box::new(CallbackEnv {
                                        shared: shared.clone(),
                                        rev_map,
                                    });
                                    let mut ctx = FSEventStreamContext {
                                        version: 0,
                                        info: (&mut *env as *mut CallbackEnv) as *mut c_void,
                                        retain: None,
                                        release: None,
                                        copy_description: None,
                                    };
                                    let stream = unsafe {
                                        FSEventStreamCreate(
                                            std::ptr::null(),
                                            fs_callback,
                                            &mut ctx,
                                            arr,
                                            K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW,
                                            0.08,
                                            K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER
                                                | K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS,
                                        )
                                    };
                                    unsafe {
                                        CFRelease(arr);
                                        for s in cf_strings {
                                            CFRelease(s);
                                        }
                                    }
                                    if !stream.is_null() {
                                        unsafe {
                                            FSEventStreamScheduleWithRunLoop(
                                                stream,
                                                rl,
                                                kCFRunLoopDefaultMode,
                                            );
                                            FSEventStreamStart(stream);
                                        }
                                        active_stream = Some((stream, env));
                                    }
                                }
                            }
                        }

                        // When no FSEventStream is scheduled, CFRunLoopRunInMode returns immediately
                        // with kCFRunLoopRunFinished — sleep cleanly on the Condvar (0% idle CPU!).
                        if active_stream.is_none() {
                            let (lock, cv) = &*wake_bg;
                            let mut woken = lock.lock().expect("watcher wake lock");
                            while !*woken
                                && !dirty_bg.load(Ordering::Acquire)
                                && !shared.stop.load(Ordering::Acquire)
                            {
                                woken = cv.wait(woken).expect("watcher wake cv");
                            }
                            *woken = false;
                            continue;
                        }

                        // Wait up to 1s per turn so symlink repoint checks & stop checks stay responsive.
                        unsafe {
                            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0);
                        }
                        if !shared.stop.load(Ordering::Acquire) {
                            let mut repointed = HashSet::new();
                            let changed = {
                                let mut g = shared.wanted.lock().expect("wanted lock");
                                collect_repointed_dirs(&mut g, &mut repointed)
                            };
                            if changed {
                                dirty_bg.store(true, Ordering::Release);
                                (shared.on_changed)(repointed.into_iter().collect());
                            }
                        }
                    }

                    if let Some((stream, _env)) = active_stream.take() {
                        unsafe {
                            FSEventStreamStop(stream);
                            FSEventStreamInvalidate(stream);
                            FSEventStreamRelease(stream);
                        }
                    }
                    *rl_bg.lock().expect("rl lock") = None;
                })
                .ok();

            Self {
                run_loop,
                dirty_set,
                wake_pair,
                join,
            }
        }

        pub fn wake(&self) {
            self.dirty_set.store(true, Ordering::Release);
            {
                let (lock, cv) = &*self.wake_pair;
                let mut woken = lock.lock().expect("watcher wake lock");
                *woken = true;
                cv.notify_all();
            }
            if let Some(slot) = self.run_loop.lock().expect("rl lock").as_ref() {
                unsafe {
                    CFRunLoopStop(slot.0 as CFRunLoopRef);
                }
            }
        }
    }

    impl Drop for MacWatcher {
        fn drop(&mut self) {
            self.wake();
            if let Some(h) = self.join.take() {
                let _ = h.join();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Android / Linux inotify backend
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "android", target_os = "linux"))]
mod linux_impl {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::thread::{self, JoinHandle};

    const WATCH_MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_ATTRIB
        | libc::IN_MODIFY
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;

    pub struct LinuxWatcher {
        wake_write_fd: libc::c_int,
        dirty_set: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl LinuxWatcher {
        pub fn start(shared: Arc<WatcherShared>) -> Self {
            let mut pipe_fds = [-1 as libc::c_int; 2];
            let pipe_ok = unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } == 0;
            let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            let dirty_set = Arc::new(AtomicBool::new(true));

            if !pipe_ok || inotify_fd < 0 {
                if pipe_ok {
                    unsafe {
                        libc::close(pipe_fds[0]);
                        libc::close(pipe_fds[1]);
                    }
                }
                if inotify_fd >= 0 {
                    unsafe { libc::close(inotify_fd); }
                }
                return Self {
                    wake_write_fd: -1,
                    dirty_set,
                    join: None,
                };
            }

            let wake_read = pipe_fds[0];
            let wake_write = pipe_fds[1];
            let dirty_bg = dirty_set.clone();

            let join = thread::Builder::new()
                .name("superapp-files-inotify".into())
                .spawn(move || {
                    let mut wd_to_req: HashMap<libc::c_int, Vec<PathBuf>> = HashMap::new();
                    let mut req_to_wd: HashMap<PathBuf, libc::c_int> = HashMap::new();
                    let mut buf = [0u8; 8192];

                    let rebuild_watches = |wd_to_req: &mut HashMap<libc::c_int, Vec<PathBuf>>,
                                           req_to_wd: &mut HashMap<PathBuf, libc::c_int>| {
                        for wd in wd_to_req.keys() {
                            #[cfg(target_os = "android")]
                            unsafe {
                                libc::inotify_rm_watch(inotify_fd, *wd as u32);
                            }
                            #[cfg(not(target_os = "android"))]
                            unsafe {
                                libc::inotify_rm_watch(inotify_fd, *wd);
                            }
                        }
                        wd_to_req.clear();
                        req_to_wd.clear();
                        let snap: HashMap<PathBuf, Option<PathBuf>> = {
                            let mut g = shared.wanted.lock().expect("wanted lock");
                            for (req, resolved) in g.iter_mut() {
                                *resolved = std::fs::canonicalize(req).ok();
                            }
                            g.clone()
                        };
                        for (req, resolved) in snap {
                            let target = resolved.unwrap_or_else(|| req.clone());
                            if let Ok(cstr) = CString::new(target.as_os_str().as_bytes()) {
                                let wd = unsafe { libc::inotify_add_watch(inotify_fd, cstr.as_ptr(), WATCH_MASK) };
                                if wd >= 0 {
                                    wd_to_req.entry(wd).or_default().push(req.clone());
                                    req_to_wd.insert(req, wd);
                                }
                            }
                        }
                    };

                    while !shared.stop.load(Ordering::Acquire) {
                        if dirty_bg.swap(false, Ordering::AcqRel) {
                            rebuild_watches(&mut wd_to_req, &mut req_to_wd);
                        }
                        let mut fds = [
                            libc::pollfd {
                                fd: inotify_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: wake_read,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];
                        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, 1000) };
                        if rc < 0 {
                            continue;
                        }
                        if fds[1].revents & libc::POLLIN != 0 {
                            let mut drain = [0u8; 64];
                            while unsafe { libc::read(wake_read, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
                        }
                        let mut hit: HashSet<PathBuf> = HashSet::new();
                        let mut need_rebuild = false;
                        if fds[0].revents & libc::POLLIN != 0 {
                            loop {
                                let n = unsafe {
                                    libc::read(inotify_fd, buf.as_mut_ptr().cast(), buf.len())
                                };
                                if n <= 0 {
                                    break;
                                }
                                let mut offset = 0usize;
                                let ev_size = std::mem::size_of::<libc::inotify_event>();
                                while offset + ev_size <= n as usize {
                                    let ev = unsafe {
                                        std::ptr::read_unaligned(
                                            buf.as_ptr().add(offset) as *const libc::inotify_event
                                        )
                                    };
                                    if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                                        let g = shared.wanted.lock().expect("wanted lock");
                                        hit.extend(g.keys().cloned());
                                        need_rebuild = true;
                                    } else if let Some(reqs) = wd_to_req.get(&ev.wd) {
                                        hit.extend(reqs.iter().cloned());
                                        if ev.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED) != 0 {
                                            need_rebuild = true;
                                        }
                                    }
                                    offset += ev_size + ev.len as usize;
                                }
                            }
                        }
                        {
                            let mut g = shared.wanted.lock().expect("wanted lock");
                            if collect_repointed_dirs(&mut g, &mut hit) {
                                need_rebuild = true;
                            }
                        }
                        if need_rebuild {
                            dirty_bg.store(true, Ordering::Release);
                        }
                        if !hit.is_empty() {
                            (shared.on_changed)(hit.into_iter().collect());
                        }
                    }

                    unsafe {
                        libc::close(inotify_fd);
                        libc::close(wake_read);
                    }
                })
                .ok();

            Self {
                wake_write_fd: wake_write,
                dirty_set,
                join,
            }
        }

        pub fn wake(&self) {
            self.dirty_set.store(true, Ordering::Release);
            if self.wake_write_fd >= 0 {
                let b = [1u8];
                unsafe {
                    let _ = libc::write(self.wake_write_fd, b.as_ptr().cast(), 1);
                }
            }
        }
    }

    impl Drop for LinuxWatcher {
        fn drop(&mut self) {
            self.wake();
            if let Some(h) = self.join.take() {
                let _ = h.join();
            }
            if self.wake_write_fd >= 0 {
                unsafe { libc::close(self.wake_write_fd); }
                self.wake_write_fd = -1;
            }
        }
    }
}
