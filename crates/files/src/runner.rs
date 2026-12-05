//! Asynchronous `FilesEngine`: sequential FIFO write runner with cooperative cancellation,
//! `(dev, ino)`-verified Files-scoped Undo/Redo stack, background dir/card/completion reader
//! workers, PDF cache host, and live per-directory FS watcher.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use superapp_core::{
    FileCardAttachmentMeta, FileCardData, FileFingerprint, FilesDirListing, FilesOpKind,
    FilesRunOutcome, FilesRunProgress, FilesUndoState, GoToResolution, PathCompletionItem,
    display_basename, display_join, display_parent, fmt_file_size, is_display_root,
    normalize_opaque_display_path, normalize_user_path_input, validate_entry_name,
};

use crate::disk::{Disk, FileId, IdOpError, RealDisk};
use crate::path::{
    display_path_with_home, real_path_with_home, try_real_path_with_home, unique_same_dir_copy_name,
};
use crate::pdf::PdfDocCache;
use crate::preview::{CardLoadOutcome, load_file_card_checked};
use crate::watcher::DirWatcher;

const MAX_UNDO_DEPTH: usize = 50;
const MAX_COMPLETIONS: usize = 24;

/// Events emitted by `FilesEngine` back to the UI host (`crates/desktop` or `crates/android-jni`).
#[derive(Clone, Debug)]
pub enum FilesEvent {
    DirLoaded {
        panel_id: u64,
        request_id: u64,
        listing: FilesDirListing,
    },
    CardLoaded {
        panel_id: u64,
        request_id: u64,
        card: FileCardData,
    },
    CardUnchanged {
        panel_id: u64,
        request_id: u64,
        path: String,
    },
    GoToResolved {
        panel_id: u64,
        request_id: u64,
        resolution: GoToResolution,
    },
    PathCompletions {
        panel_id: u64,
        request_id: u64,
        input: String,
        items: Vec<PathCompletionItem>,
    },
    RunProgress(FilesRunProgress),
    RunFinished(FilesRunOutcome),
    UndoOutcome {
        origin_panel_id: u64,
        is_redo: bool,
        summary: String,
        errors: Vec<String>,
        renamed: Option<(String, String)>,
        undo: FilesUndoState,
    },
    DirsChanged {
        display_dirs: Vec<String>,
        write_counter: u64,
    },
    AgentMutated {
        renamed: Option<(String, String)>,
        trashed: Option<String>,
        touched_dirs: Vec<String>,
        write_counter: u64,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum UndoRecord {
    MakeDir {
        display_path: String,
        real_path: PathBuf,
        id: FileId,
    },
    Rename {
        from_display: String,
        from_real: PathBuf,
        to_display: String,
        to_real: PathBuf,
        id: FileId,
    },
    Move {
        from_display: String,
        from_real: PathBuf,
        to_display: String,
        to_real: PathBuf,
        id: FileId,
    },
    Copy {
        src_display: String,
        src_real: PathBuf,
        dst_display: String,
        dst_real: PathBuf,
        id: FileId,
    },
    /// Re-trashes `orig_real` on Redo; restores `trash_real -> orig_real` on Undo.
    TrashDelete {
        orig_display: String,
        orig_real: PathBuf,
        trash_real: PathBuf,
        id: FileId,
    },
    /// Distinct record pushed onto Redo stack after undoing a Copy (by trashing the copy):
    /// Redo ONLY restores `trash_real -> dst_real` (never re-trashes).
    RestoreFromTrash {
        dst_display: String,
        dst_real: PathBuf,
        trash_real: PathBuf,
        id: FileId,
    },
}

/// One reversible mutation keeping immutable user-visible semantic paths (`record`) strictly
/// separate from any temporary recovery path (`preserved_real`) where an object was parked after
/// `IdOpError::FailedPreserved`. Opposite Undo/Redo records ALWAYS use `record`'s original
/// semantic paths, never `preserved_real`.
#[derive(Clone, Debug)]
struct UndoEntry {
    record: UndoRecord,
    preserved_real: Option<PathBuf>,
}

impl UndoEntry {
    fn new(record: UndoRecord) -> Self {
        Self {
            record,
            preserved_real: None,
        }
    }
}

#[derive(Clone, Debug)]
struct UndoStep {
    label: String,
    entries: Vec<UndoEntry>,
}

struct UndoStacks {
    undo: VecDeque<UndoStep>,
    redo: VecDeque<UndoStep>,
}

impl UndoStacks {
    fn new() -> Self {
        Self {
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    fn push_undo(&mut self, step: UndoStep) {
        self.redo.clear();
        if self.undo.len() >= MAX_UNDO_DEPTH {
            self.undo.pop_front();
        }
        self.undo.push_back(step);
    }

    fn state(&self, trash_supported: bool) -> FilesUndoState {
        FilesUndoState {
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            undo_label: self.undo.back().map(|s| s.label.clone()),
            redo_label: self.redo.back().map(|s| s.label.clone()),
            trash_supported,
        }
    }
}

enum WriteJob {
    Op {
        run_id: u64,
        origin_panel_id: u64,
        origin_path: String,
        op: FilesOpKind,
    },
    Undo {
        origin_panel_id: u64,
    },
    Redo {
        origin_panel_id: u64,
    },
    AgentAction {
        task: Box<dyn FnOnce(&FilesEngine) + Send>,
    },
}

enum ReadJob {
    ListDir {
        panel_id: u64,
        request_id: u64,
        display_dir: String,
    },
    LoadCard {
        panel_id: u64,
        request_id: u64,
        display_path: String,
        attachment_meta: Option<FileCardAttachmentMeta>,
        existing_fingerprint: Option<FileFingerprint>,
    },
    CompletePath {
        panel_id: u64,
        request_id: u64,
        input: String,
    },
    ResolveGoTo {
        panel_id: u64,
        request_id: u64,
        input: String,
    },
}

struct WriteQueue {
    jobs: VecDeque<WriteJob>,
    active_run_id: u64,
    cancelled_run_id: u64,
    active_cancel: Arc<AtomicBool>,
    dropped_for_active: usize,
    shutdown: bool,
}

struct ReadQueue {
    jobs: VecDeque<ReadJob>,
    shutdown: bool,
}

/// Shared Files runtime mounted identically by macOS GPUI and Android JNI.
pub struct FilesEngine {
    disk: Arc<dyn Disk>,
    pdf_cache: Arc<PdfDocCache>,
    watcher: DirWatcher,
    write_counter: Arc<AtomicU64>,
    next_run_id: AtomicU64,
    events: Arc<Mutex<Vec<FilesEvent>>>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
    undo_stacks: Arc<Mutex<UndoStacks>>,
    write_queue: Arc<(Mutex<WriteQueue>, Condvar)>,
    read_queue: Arc<(Mutex<ReadQueue>, Condvar)>,
    storage_permission_granted: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl FilesEngine {
    /// Starts a live `FilesEngine` over the machine's real filesystem with native FS watching.
    pub fn start_real(wake_ui: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let disk: Arc<dyn Disk> = Arc::new(RealDisk::new());
        Self::start_with_disk(disk, true, wake_ui)
    }

    /// Starts a `FilesEngine` over any `Disk` backend (e.g. `MemDisk` or `TempDir` `RealDisk` in tests).
    pub fn start_with_disk(
        disk: Arc<dyn Disk>,
        enable_native_watcher: bool,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let pdf_cache = Arc::new(PdfDocCache::new());
        let write_counter = Arc::new(AtomicU64::new(1));
        let events = Arc::new(Mutex::new(Vec::new()));
        let undo_stacks = Arc::new(Mutex::new(UndoStacks::new()));
        let storage_permission_granted = Arc::new(AtomicBool::new(!cfg!(target_os = "android")));

        let watcher_cb = {
            let disk = disk.clone();
            let events = events.clone();
            let write_counter = write_counter.clone();
            let wake_ui = wake_ui.clone();
            Arc::new(move |real_dirs: Vec<PathBuf>| {
                let home = disk.home_dir();
                let display_dirs: Vec<String> = real_dirs
                    .into_iter()
                    .map(|p| display_path_with_home(&home, &p))
                    .collect();
                let wc = write_counter.fetch_add(1, Ordering::AcqRel) + 1;
                events.lock().expect("events lock").push(FilesEvent::DirsChanged {
                    display_dirs,
                    write_counter: wc,
                });
                (wake_ui)();
            })
        };

        let watcher = if enable_native_watcher {
            DirWatcher::start_native(watcher_cb)
        } else {
            DirWatcher::noop(watcher_cb)
        };

        let write_queue = Arc::new((
            Mutex::new(WriteQueue {
                jobs: VecDeque::new(),
                active_run_id: 0,
                cancelled_run_id: 0,
                active_cancel: Arc::new(AtomicBool::new(false)),
                dropped_for_active: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let read_queue = Arc::new((
            Mutex::new(ReadQueue {
                jobs: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let engine = Arc::new(Self {
            disk,
            pdf_cache,
            watcher,
            write_counter,
            next_run_id: AtomicU64::new(1),
            events,
            wake_ui,
            undo_stacks,
            write_queue,
            read_queue,
            storage_permission_granted,
            workers: Mutex::new(Vec::new()),
        });

        let mut handles = Vec::new();

        // Workers hold ONLY `Weak<FilesEngine>` + queue Arcs so dropping the caller's last
        // `Arc<FilesEngine>` invokes `Drop::drop -> shutdown()` cleanly with zero reference cycle!
        {
            let weak: Weak<FilesEngine> = Arc::downgrade(&engine);
            let wq = engine.write_queue.clone();
            if let Ok(h) = thread::Builder::new()
                .name("superapp-files-writer".into())
                .spawn(move || write_worker_loop(weak, wq))
            {
                handles.push(h);
            }
        }

        for idx in 0..2 {
            let weak: Weak<FilesEngine> = Arc::downgrade(&engine);
            let rq = engine.read_queue.clone();
            if let Ok(h) = thread::Builder::new()
                .name(format!("superapp-files-reader-{idx}"))
                .spawn(move || read_worker_loop(weak, rq))
            {
                handles.push(h);
            }
        }

        *engine.workers.lock().expect("workers lock") = handles;
        engine
    }

    pub fn disk(&self) -> &Arc<dyn Disk> {
        &self.disk
    }

    pub fn pdf_cache(&self) -> &Arc<PdfDocCache> {
        &self.pdf_cache
    }

    pub fn undo_state(&self) -> FilesUndoState {
        self.undo_stacks
            .lock()
            .expect("undo lock")
            .state(self.disk.trash_supported())
    }

    pub fn set_storage_permission_granted(&self, granted: bool) {
        self.storage_permission_granted
            .store(granted, Ordering::Release);
    }

    pub fn is_storage_permission_granted(&self) -> bool {
        self.storage_permission_granted.load(Ordering::Acquire)
    }

    pub fn bump_write_counter(&self) -> u64 {
        self.write_counter.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn write_counter(&self) -> u64 {
        self.write_counter.load(Ordering::Acquire)
    }

    pub fn push_event(&self, ev: FilesEvent) {
        self.events.lock().expect("events lock").push(ev);
        (self.wake_ui)();
    }

    pub fn drain_events(&self) -> Vec<FilesEvent> {
        let mut g = self.events.lock().expect("events lock");
        std::mem::take(&mut *g)
    }

    /// Reconciles the native watcher's watched directories to the open panels' directories.
    pub fn set_watched_display_dirs(&self, display_dirs: impl IntoIterator<Item = String>) {
        let home = self.disk.home_dir();
        let real_dirs: Vec<PathBuf> = display_dirs
            .into_iter()
            .map(|d| real_path_with_home(&home, &d))
            .collect();
        self.watcher.set_watched_dirs(real_dirs);
    }

    pub fn list_dir_async(&self, panel_id: u64, request_id: u64, display_dir: String) {
        let (lock, cv) = &*self.read_queue;
        let mut q = lock.lock().expect("read queue lock");
        // Coalesce superseded ListDir requests for the same panel.
        q.jobs.retain(|j| {
            !matches!(j, ReadJob::ListDir { panel_id: pid, .. } if *pid == panel_id)
        });
        q.jobs.push_back(ReadJob::ListDir {
            panel_id,
            request_id,
            display_dir,
        });
        cv.notify_one();
    }

    pub fn load_card_async(
        &self,
        panel_id: u64,
        request_id: u64,
        display_path: String,
        attachment_meta: Option<FileCardAttachmentMeta>,
        existing_fingerprint: Option<FileFingerprint>,
    ) {
        let (lock, cv) = &*self.read_queue;
        let mut q = lock.lock().expect("read queue lock");
        q.jobs.retain(|j| {
            !matches!(j, ReadJob::LoadCard { panel_id: pid, .. } if *pid == panel_id)
        });
        q.jobs.push_back(ReadJob::LoadCard {
            panel_id,
            request_id,
            display_path,
            attachment_meta,
            existing_fingerprint,
        });
        cv.notify_one();
    }

    pub fn close_pdf_doc(&self, doc_id: u64) {
        self.pdf_cache.close_doc(doc_id);
    }

    pub fn resolve_goto_async(&self, panel_id: u64, request_id: u64, input: String) {
        let (lock, cv) = &*self.read_queue;
        let mut q = lock.lock().expect("read queue lock");
        q.jobs.retain(|j| {
            !matches!(j, ReadJob::ResolveGoTo { panel_id: pid, .. } if *pid == panel_id)
        });
        q.jobs.push_back(ReadJob::ResolveGoTo {
            panel_id,
            request_id,
            input,
        });
        cv.notify_one();
    }

    /// Executes an approved agent write tool strictly inside `FilesEngine`'s FIFO write worker
    /// so agent mutations can NEVER race UI ops or `(dev, ino)` Undo/Redo checks!
    pub fn run_serialized_write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&FilesEngine) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<T, String>>(1);
        {
            let (lock, cv) = &*self.write_queue;
            let mut q = lock.lock().expect("write queue lock");
            if q.shutdown {
                return Err("FilesEngine is shutting down".into());
            }
            q.jobs.push_back(WriteJob::AgentAction {
                task: Box::new(move |eng| {
                    let _ = tx.send(f(eng));
                }),
            });
            cv.notify_one();
        }
        rx.recv()
            .unwrap_or_else(|_| Err("FilesEngine write worker exited".into()))
    }

    fn record_supports_undo(&self, rec: &UndoRecord) -> bool {
        match rec {
            UndoRecord::MakeDir { real_path, .. } => {
                self.disk.undo_claim_supported_for_path(real_path)
            }
            UndoRecord::Rename { to_real, .. } | UndoRecord::Move { to_real, .. } => {
                self.disk.undo_claim_supported_for_path(to_real)
            }
            UndoRecord::Copy { dst_real, .. } => {
                self.disk.trash_supported() && self.disk.undo_claim_supported_for_path(dst_real)
            }
            UndoRecord::TrashDelete { trash_real, .. }
            | UndoRecord::RestoreFromTrash { trash_real, .. } => {
                self.disk.undo_claim_supported_for_path(trash_real)
            }
        }
    }

    pub(crate) fn push_undo_records(&self, label: String, records: Vec<UndoRecord>) {
        let supported: Vec<UndoEntry> = records
            .into_iter()
            .filter(|rec| self.record_supports_undo(rec))
            .map(UndoEntry::new)
            .collect();
        if supported.is_empty() {
            return;
        }
        self.undo_stacks.lock().expect("undo lock").push_undo(UndoStep {
            label,
            entries: supported,
        });
    }

    pub fn complete_path_async(&self, panel_id: u64, request_id: u64, input: String) {
        let (lock, cv) = &*self.read_queue;
        let mut q = lock.lock().expect("read queue lock");
        q.jobs.retain(|j| {
            !matches!(j, ReadJob::CompletePath { panel_id: pid, .. } if *pid == panel_id)
        });
        q.jobs.push_back(ReadJob::CompletePath {
            panel_id,
            request_id,
            input,
        });
        cv.notify_one();
    }

    pub fn enqueue_op(&self, origin_panel_id: u64, origin_path: String, op: FilesOpKind) -> u64 {
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed);
        let (lock, cv) = &*self.write_queue;
        let mut q = lock.lock().expect("write queue lock");
        q.jobs.push_back(WriteJob::Op {
            run_id,
            origin_panel_id,
            origin_path,
            op,
        });
        cv.notify_one();
        run_id
    }

    /// Cancels `target_run_id` (aborting in-flight copies cooperatively at the next chunk)
    /// and drops subsequent queued `Op` runs (NEVER dropping Undo/Redo/AgentAction),
    /// emitting `RunFinished { cancelled: true }` for every dropped `Op` so the UI never hangs.
    pub fn cancel_run(&self, target_run_id: u64) -> usize {
        let mut dropped_ops: Vec<(u64, u64, String, String)> = Vec::new();
        {
            let (lock, _) = &*self.write_queue;
            let mut q = lock.lock().expect("write queue lock");
            if target_run_id == 0 || q.active_run_id == target_run_id {
                q.cancelled_run_id = q.active_run_id;
                q.active_cancel.store(true, Ordering::Release);
                let mut kept = VecDeque::with_capacity(q.jobs.len());
                while let Some(job) = q.jobs.pop_front() {
                    match job {
                        WriteJob::Op {
                            run_id,
                            origin_panel_id,
                            origin_path,
                            op,
                        } => {
                            dropped_ops.push((
                                run_id,
                                origin_panel_id,
                                origin_path,
                                op_short_summary(&op),
                            ));
                        }
                        other => kept.push_back(other),
                    }
                }
                q.jobs = kept;
                q.dropped_for_active += dropped_ops.len();
            } else if let Some(pos) = q.jobs.iter().position(|j| {
                matches!(j, WriteJob::Op { run_id, .. } if *run_id == target_run_id)
            }) {
                let tail = q.jobs.split_off(pos);
                for job in tail {
                    match job {
                        WriteJob::Op {
                            run_id,
                            origin_panel_id,
                            origin_path,
                            op,
                        } => {
                            dropped_ops.push((
                                run_id,
                                origin_panel_id,
                                origin_path,
                                op_short_summary(&op),
                            ));
                        }
                        other => q.jobs.push_back(other),
                    }
                }
            }
        }
        let dropped_count = dropped_ops.len();
        if dropped_count > 0 {
            let undo = self.undo_state();
            for (run_id, origin_panel_id, origin_path, op_summary) in dropped_ops {
                self.push_event(FilesEvent::RunFinished(FilesRunOutcome {
                    run_id,
                    origin_panel_id,
                    origin_path,
                    op_summary,
                    succeeded: 0,
                    failed: Vec::new(),
                    cancelled: true,
                    dropped_queued: 0,
                    renamed: None,
                    deleted_paths: Vec::new(),
                    created_dir: None,
                    clear_clipboard_if_move_of: None,
                    moved_sources: Vec::new(),
                    undo: undo.clone(),
                }));
            }
        }
        dropped_count
    }

    pub fn undo_async(&self, origin_panel_id: u64) {
        let (lock, cv) = &*self.write_queue;
        let mut q = lock.lock().expect("write queue lock");
        q.jobs.push_back(WriteJob::Undo { origin_panel_id });
        cv.notify_one();
    }

    pub fn redo_async(&self, origin_panel_id: u64) {
        let (lock, cv) = &*self.write_queue;
        let mut q = lock.lock().expect("write queue lock");
        q.jobs.push_back(WriteJob::Redo { origin_panel_id });
        cv.notify_one();
    }

    pub fn shutdown(&self) {
        self.watcher.shutdown();
        {
            let (lock, cv) = &*self.write_queue;
            let mut q = lock.lock().expect("write queue lock");
            q.shutdown = true;
            q.active_cancel.store(true, Ordering::Release);
            q.jobs.clear();
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.read_queue;
            let mut q = lock.lock().expect("read queue lock");
            q.shutdown = true;
            q.jobs.clear();
            cv.notify_all();
        }
        // Bound shutdown wait (~500ms) so ⌘Q never hangs indefinitely if a syscall is stalled.
        let handles = std::mem::take(&mut *self.workers.lock().expect("workers lock"));
        let deadline = Instant::now() + Duration::from_millis(500);
        for h in handles {
            while !h.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }

    fn handle_read_job(&self, job: ReadJob) {
        match job {
            ReadJob::ListDir {
                panel_id,
                request_id,
                display_dir,
            } => {
                let listing = self.exec_list_dir(&display_dir);
                self.push_event(FilesEvent::DirLoaded {
                    panel_id,
                    request_id,
                    listing,
                });
            }
            ReadJob::LoadCard {
                panel_id,
                request_id,
                display_path,
                attachment_meta,
                existing_fingerprint,
            } => {
                let home = self.disk.home_dir();
                let real = if let Some(stripped) = display_path.strip_prefix("att:") {
                    real_path_with_home(&home, stripped)
                } else {
                    real_path_with_home(&home, &display_path)
                };
                let rev = self.write_counter();
                match load_file_card_checked(
                    self.disk.as_ref(),
                    self.pdf_cache.as_ref(),
                    &display_path,
                    &real,
                    attachment_meta.as_ref(),
                    existing_fingerprint,
                    rev,
                ) {
                    CardLoadOutcome::Unchanged => {
                        self.push_event(FilesEvent::CardUnchanged {
                            panel_id,
                            request_id,
                            path: display_path,
                        });
                    }
                    CardLoadOutcome::Loaded(card) => {
                        self.push_event(FilesEvent::CardLoaded {
                            panel_id,
                            request_id,
                            card: *card,
                        });
                    }
                }
            }
            ReadJob::CompletePath {
                panel_id,
                request_id,
                input,
            } => {
                let items = self.exec_complete_path(&input);
                self.push_event(FilesEvent::PathCompletions {
                    panel_id,
                    request_id,
                    input,
                    items,
                });
            }
            ReadJob::ResolveGoTo {
                panel_id,
                request_id,
                input,
            } => {
                let resolution = self.exec_resolve_goto(&input);
                self.push_event(FilesEvent::GoToResolved {
                    panel_id,
                    request_id,
                    resolution,
                });
            }
        }
    }

    fn exec_resolve_goto(&self, normalized_input: &str) -> GoToResolution {
        let Some(norm) = normalize_opaque_display_path(normalized_input) else {
            return GoToResolution::Error(format!(
                "“{normalized_input}” is not a path — start with ~/ or /"
            ));
        };
        let home = self.disk.home_dir();
        let Ok(real) = try_real_path_with_home(&home, &norm) else {
            return GoToResolution::Error(format!("Invalid path: {norm}"));
        };
        match self.disk.stat(&real) {
            Ok(Some(entry)) => {
                if entry.is_dir {
                    GoToResolution::Directory(norm)
                } else {
                    GoToResolution::File(norm)
                }
            }
            Ok(None) => GoToResolution::Error(format!("Not found: {norm}")),
            Err(err) => GoToResolution::Error(err),
        }
    }

    fn exec_list_dir(&self, display_dir: &str) -> FilesDirListing {
        let home = self.disk.home_dir();
        let norm = normalize_opaque_display_path(display_dir).unwrap_or_else(|| "~".into());
        let real = real_path_with_home(&home, &norm);
        let rev = self.write_counter();

        if !self.is_storage_permission_granted() {
            return FilesDirListing {
                dir_path: norm,
                real_path: real.to_string_lossy().into_owned(),
                entries: Vec::new(),
                loading: false,
                error: Some("All files access is required to browse device storage.".into()),
                storage_permission_required: true,
                revision: rev,
            };
        }

        match self.disk.list_dir(&real) {
            Ok(entries) => FilesDirListing {
                dir_path: norm,
                real_path: real.to_string_lossy().into_owned(),
                entries,
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: rev,
            },
            Err(err) => FilesDirListing {
                dir_path: norm,
                real_path: real.to_string_lossy().into_owned(),
                entries: Vec::new(),
                loading: false,
                error: Some(err),
                storage_permission_required: false,
                revision: rev,
            },
        }
    }

    fn exec_complete_path(&self, input: &str) -> Vec<PathCompletionItem> {
        let trimmed = input.trim_start();
        if trimmed.is_empty() {
            return vec![
                PathCompletionItem {
                    value: "~/".into(),
                    label: "~/".into(),
                    detail: "Home directory".into(),
                    is_dir: true,
                },
                PathCompletionItem {
                    value: "/".into(),
                    label: "/".into(),
                    detail: "Filesystem root".into(),
                    is_dir: true,
                },
            ];
        }
        // Apply Emacs root restart semantics so `~/Downloads//tmp` completes inside `/tmp`.
        let effective = match [trimmed.rfind("//"), trimmed.rfind("/~")]
            .into_iter()
            .flatten()
            .max()
        {
            Some(i) => &trimmed[i + 1..],
            None => trimmed,
        };
        let Some(slash_idx) = effective.rfind('/') else {
            let mut roots = Vec::new();
            if "~".starts_with(effective) {
                roots.push(PathCompletionItem {
                    value: "~/".into(),
                    label: "~/".into(),
                    detail: "Home directory".into(),
                    is_dir: true,
                });
            }
            if "/".starts_with(effective) {
                roots.push(PathCompletionItem {
                    value: "/".into(),
                    label: "/".into(),
                    detail: "Filesystem root".into(),
                    is_dir: true,
                });
            }
            return roots;
        };

        let dir_part = &effective[..=slash_idx];
        let seg_prefix = &effective[slash_idx + 1..];
        let Some(norm_dir) = normalize_user_path_input(dir_part) else {
            return Vec::new();
        };
        let home = self.disk.home_dir();
        let real_dir = real_path_with_home(&home, &norm_dir);
        let Ok(entries) = self.disk.list_dir(&real_dir) else {
            return Vec::new();
        };
        let prefix_lc = seg_prefix.to_lowercase();
        let show_hidden = seg_prefix.starts_with('.');

        entries
            .into_iter()
            .filter(|e| show_hidden || !e.hidden)
            .filter(|e| e.name.to_lowercase().starts_with(&prefix_lc))
            .take(MAX_COMPLETIONS)
            .map(|e| {
                let mut val = display_join(&norm_dir, &e.name);
                if e.is_dir {
                    val.push('/');
                }
                let label = if e.is_dir {
                    format!("{}/", e.name)
                } else {
                    e.name.clone()
                };
                let detail = if e.is_dir {
                    String::new()
                } else {
                    fmt_file_size(e.size_bytes)
                };
                PathCompletionItem {
                    value: val,
                    label,
                    detail,
                    is_dir: e.is_dir,
                }
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // Write worker loop (sequential FIFO)
    // -----------------------------------------------------------------------

    fn handle_write_job(&self, job: WriteJob, cancel: Arc<AtomicBool>) {
        match job {
            WriteJob::Op {
                run_id,
                origin_panel_id,
                origin_path,
                op,
            } => {
                self.exec_write_op(run_id, origin_panel_id, origin_path, op, cancel);
            }
            WriteJob::Undo { origin_panel_id } => {
                self.exec_undo_or_redo(origin_panel_id, false);
            }
            WriteJob::Redo { origin_panel_id } => {
                self.exec_undo_or_redo(origin_panel_id, true);
            }
            WriteJob::AgentAction { task } => {
                task(self);
            }
        }
    }

    fn is_run_cancelled(&self, run_id: u64, cancel: &AtomicBool) -> bool {
        if cancel.load(Ordering::Acquire) {
            return true;
        }
        let (lock, _) = &*self.write_queue;
        let q = lock.lock().expect("write queue lock");
        q.cancelled_run_id == run_id || q.shutdown
    }

    fn exec_write_op(
        &self,
        run_id: u64,
        origin_panel_id: u64,
        origin_path: String,
        op: FilesOpKind,
        cancel: Arc<AtomicBool>,
    ) {
        let home = self.disk.home_dir();
        let mut succeeded = 0usize;
        let mut failed: Vec<(String, String)> = Vec::new();
        let mut undo_records: Vec<UndoRecord> = Vec::new();
        let mut renamed: Option<(String, String)> = None;
        let mut deleted_paths: Vec<String> = Vec::new();
        let mut created_dir: Option<String> = None;
        let mut touched_dirs: HashSet<String> = HashSet::new();
        let mut clear_clipboard_if_move_of: Option<Vec<String>> = None;
        let mut moved_sources: Vec<String> = Vec::new();
        let mut cancelled = false;
        let mut last_progress_at: Option<Instant> = None;
        let op_summary: String;

        let mut emit_progress = |op_label: &str, completed: usize, total: usize, current_name: String| {
            let now = Instant::now();
            let should_emit = completed == 0
                || last_progress_at
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(100));
            if should_emit {
                last_progress_at = Some(now);
                self.push_event(FilesEvent::RunProgress(FilesRunProgress {
                    run_id,
                    op_label: op_label.into(),
                    completed,
                    total,
                    current_name,
                }));
            }
        };

        match op {
            FilesOpKind::MakeDir { dir, name } => {
                op_summary = format!("Create folder “{name}”");
                match validate_entry_name(&name) {
                    Err(err) => failed.push((name, err)),
                    Ok(valid_name) => {
                        let target_display = display_join(&dir, &valid_name);
                        match try_real_path_with_home(&home, &target_display) {
                            Err(err) => failed.push((valid_name, err)),
                            Ok(target_real) => {
                                emit_progress("Creating folder", 0, 1, valid_name.clone());
                                match self.disk.make_dir(&target_real) {
                                    Ok(()) => {
                                        succeeded = 1;
                                        created_dir = Some(target_display.clone());
                                        touched_dirs.insert(dir);
                                        if let Ok(Some(id)) = self.disk.file_id(&target_real) {
                                            undo_records.push(UndoRecord::MakeDir {
                                                display_path: target_display,
                                                real_path: target_real,
                                                id,
                                            });
                                        }
                                    }
                                    Err(err) => failed.push((valid_name, err)),
                                }
                            }
                        }
                    }
                }
            }
            FilesOpKind::Rename { path, new_name } => {
                let old_name = display_basename(&path).to_string();
                op_summary = format!("Rename “{old_name}” → “{new_name}”");
                let Some(path_norm) = normalize_opaque_display_path(&path) else {
                    failed.push((old_name, "Invalid path".into()));
                    let undo_state = self.undo_state();
                    self.push_event(FilesEvent::RunFinished(FilesRunOutcome {
                        run_id,
                        origin_panel_id,
                        origin_path,
                        op_summary,
                        succeeded,
                        failed,
                        cancelled: false,
                        dropped_queued: 0,
                        renamed: None,
                        deleted_paths,
                        created_dir,
                        clear_clipboard_if_move_of: None,
                        moved_sources,
                        undo: undo_state,
                    }));
                    return;
                };
                if is_display_root(&path_norm) {
                    failed.push((old_name, "Cannot rename a root directory".into()));
                } else {
                    match validate_entry_name(&new_name) {
                        Err(err) => failed.push((new_name, err)),
                        Ok(valid_name) => {
                            if let Some(parent_dir) = display_parent(&path_norm) {
                                let to_display = display_join(&parent_dir, &valid_name);
                                if to_display == path_norm {
                                    // Exact same name: no-op.
                                } else if let (Ok(from_real), Ok(to_real)) = (
                                    try_real_path_with_home(&home, &path_norm),
                                    try_real_path_with_home(&home, &to_display),
                                ) {
                                    emit_progress("Renaming", 0, 1, old_name.clone());
                                    match self.disk.move_path(&from_real, &to_real) {
                                        Ok(()) => {
                                            succeeded = 1;
                                            renamed = Some((path_norm.clone(), to_display.clone()));
                                            touched_dirs.insert(parent_dir);
                                            if let Ok(Some(id)) = self.disk.file_id(&to_real) {
                                                undo_records.push(UndoRecord::Rename {
                                                    from_display: path_norm,
                                                    from_real,
                                                    to_display,
                                                    to_real,
                                                    id,
                                                });
                                            }
                                        }
                                        Err(err) => failed.push((old_name, err)),
                                    }
                                } else {
                                    failed.push((old_name, "Invalid rename path".into()));
                                }
                            } else {
                                failed.push((old_name, "Cannot rename a root directory".into()));
                            }
                        }
                    }
                }
            }
            FilesOpKind::Copy { sources, dest_dir } => {
                let total = sources.len();
                op_summary = if total == 1 {
                    format!("Copy “{}”", display_basename(&sources[0]))
                } else {
                    format!("Copy {total} items")
                };
                let mut planned_names: HashSet<String> = HashSet::new();
                for (idx, src_display) in sources.iter().enumerate() {
                    if self.is_run_cancelled(run_id, &cancel) {
                        cancelled = true;
                        break;
                    }
                    let base = display_basename(src_display).to_string();
                    emit_progress("Copying", idx, total, base.clone());
                    let Some(src_norm) = normalize_opaque_display_path(src_display) else {
                        failed.push((base, "Invalid source path".into()));
                        continue;
                    };
                    if is_display_root(&src_norm) {
                        failed.push((base, "Cannot copy a root directory".into()));
                        continue;
                    }
                    let Ok(src_real) = try_real_path_with_home(&home, &src_norm) else {
                        failed.push((base, "Invalid source path".into()));
                        continue;
                    };
                    if self.disk.stat(&src_real).ok().flatten().is_none() {
                        failed.push((base, "No longer exists".into()));
                        continue;
                    }
                    let same_dir = display_parent(&src_norm).as_deref() == Some(dest_dir.as_str());
                    let dst_name = if same_dir {
                        unique_same_dir_copy_name(&dest_dir, &base, |cand_display| {
                            if planned_names.contains(cand_display) {
                                return true;
                            }
                            let cand_real = real_path_with_home(&home, cand_display);
                            self.disk.stat(&cand_real).ok().flatten().is_some()
                        })
                    } else {
                        base.clone()
                    };
                    let dst_display = display_join(&dest_dir, &dst_name);
                    if planned_names.contains(&dst_display) {
                        failed.push((base, format!("“{dst_name}” conflicts with another item in this batch")));
                        continue;
                    }
                    let Ok(dst_real) = try_real_path_with_home(&home, &dst_display) else {
                        failed.push((base, "Invalid destination path".into()));
                        continue;
                    };
                    match self
                        .disk
                        .copy_path_cancellable(&src_real, &dst_real, Some(cancel.as_ref()))
                    {
                        Ok(()) => {
                            succeeded += 1;
                            planned_names.insert(dst_display.clone());
                            touched_dirs.insert(dest_dir.clone());
                            // Copy undo moves the created copy to Trash; only push if Trash exists!
                            if self.disk.trash_supported()
                                && let Ok(Some(id)) = self.disk.file_id(&dst_real)
                            {
                                undo_records.push(UndoRecord::Copy {
                                    src_display: src_norm,
                                    src_real,
                                    dst_display,
                                    dst_real,
                                    id,
                                });
                            }
                        }
                        Err(_) if self.is_run_cancelled(run_id, &cancel) => {
                            cancelled = true;
                            break;
                        }
                        Err(err) => failed.push((base, err)),
                    }
                }
            }
            FilesOpKind::Move { sources, dest_dir } => {
                let total = sources.len();
                op_summary = if total == 1 {
                    format!("Move “{}”", display_basename(&sources[0]))
                } else {
                    format!("Move {total} items")
                };
                let mut planned_names: HashSet<String> = HashSet::new();
                for (idx, src_display) in sources.iter().enumerate() {
                    if self.is_run_cancelled(run_id, &cancel) {
                        cancelled = true;
                        break;
                    }
                    let base = display_basename(src_display).to_string();
                    emit_progress("Moving", idx, total, base.clone());
                    let Some(src_norm) = normalize_opaque_display_path(src_display) else {
                        failed.push((base, "Invalid source path".into()));
                        continue;
                    };
                    if is_display_root(&src_norm) {
                        failed.push((base, "Cannot move a root directory".into()));
                        continue;
                    }
                    let dst_display = display_join(&dest_dir, &base);
                    if dst_display == src_norm {
                        failed.push((base, "Already in this directory".into()));
                        continue;
                    }
                    if planned_names.contains(&dst_display) {
                        failed.push((
                            base.clone(),
                            format!("“{base}” conflicts with another item in this batch"),
                        ));
                        continue;
                    }
                    let Ok(src_real) = try_real_path_with_home(&home, &src_norm) else {
                        failed.push((base, "Invalid source path".into()));
                        continue;
                    };
                    let Ok(dst_real) = try_real_path_with_home(&home, &dst_display) else {
                        failed.push((base, "Invalid destination path".into()));
                        continue;
                    };
                    match self
                        .disk
                        .move_path_cancellable(&src_real, &dst_real, Some(cancel.as_ref()))
                    {
                        Ok(()) => {
                            succeeded += 1;
                            moved_sources.push(src_display.clone());
                            planned_names.insert(dst_display.clone());
                            if let Some(sp) = display_parent(&src_norm) {
                                touched_dirs.insert(sp);
                            }
                            touched_dirs.insert(dest_dir.clone());
                            if let Ok(Some(id)) = self.disk.file_id(&dst_real) {
                                undo_records.push(UndoRecord::Move {
                                    from_display: src_norm,
                                    from_real: src_real,
                                    to_display: dst_display,
                                    to_real: dst_real,
                                    id,
                                });
                            }
                        }
                        Err(_) if self.is_run_cancelled(run_id, &cancel) => {
                            cancelled = true;
                            break;
                        }
                        Err(err) => failed.push((base, err)),
                    }
                }
                if succeeded > 0 {
                    clear_clipboard_if_move_of = Some(sources);
                }
            }
            FilesOpKind::Delete {
                paths,
                confirmed_permanent,
            } => {
                let total = paths.len();
                let use_trash = self.disk.trash_supported();
                op_summary = if total == 1 {
                    format!(
                        "{} “{}”",
                        if use_trash { "Move to Trash" } else { "Delete" },
                        display_basename(&paths[0])
                    )
                } else if use_trash {
                    format!("Move {total} items to Trash")
                } else {
                    format!("Delete {total} items permanently")
                };

                for (idx, item_display) in paths.iter().enumerate() {
                    if self.is_run_cancelled(run_id, &cancel) {
                        cancelled = true;
                        break;
                    }
                    let base = display_basename(item_display).to_string();
                    emit_progress(
                        if use_trash { "Trashing" } else { "Deleting" },
                        idx,
                        total,
                        base.clone(),
                    );
                    let Some(item_norm) = normalize_opaque_display_path(item_display) else {
                        failed.push((base, "Invalid path".into()));
                        continue;
                    };
                    if is_display_root(&item_norm) {
                        failed.push((base, "Cannot delete a root directory".into()));
                        continue;
                    }
                    let Ok(real) = try_real_path_with_home(&home, &item_norm) else {
                        failed.push((base, "Invalid path".into()));
                        continue;
                    };
                    if use_trash {
                        match self.disk.trash(&real) {
                            Ok(trash_real) => {
                                succeeded += 1;
                                deleted_paths.push(item_norm.clone());
                                if let Some(p) = display_parent(&item_norm) {
                                    touched_dirs.insert(p);
                                }
                                if let Ok(Some(id)) = self.disk.file_id(&trash_real) {
                                    undo_records.push(UndoRecord::TrashDelete {
                                        orig_display: item_norm,
                                        orig_real: real,
                                        trash_real,
                                        id,
                                    });
                                }
                            }
                            Err(err) => failed.push((base, err)),
                        }
                    } else if !confirmed_permanent {
                        failed.push((
                            base,
                            "Permanent delete requires confirmation on this device".into(),
                        ));
                    } else {
                        match self.disk.permanent_delete(&real) {
                            Ok(()) => {
                                succeeded += 1;
                                deleted_paths.push(item_norm.clone());
                                if let Some(p) = display_parent(&item_norm) {
                                    touched_dirs.insert(p);
                                }
                            }
                            Err(err) => failed.push((base, err)),
                        }
                    }
                }
            }
        }

        self.push_undo_records(op_summary.clone(), undo_records);

        let dropped_queued = {
            let (lock, _) = &*self.write_queue;
            let mut q = lock.lock().expect("write queue lock");
            std::mem::take(&mut q.dropped_for_active)
        };

        let undo_state = self.undo_state();
        if succeeded > 0 {
            let wc = self.bump_write_counter();
            if !touched_dirs.is_empty() {
                self.push_event(FilesEvent::DirsChanged {
                    display_dirs: touched_dirs.into_iter().collect(),
                    write_counter: wc,
                });
            }
        }

        self.push_event(FilesEvent::RunFinished(FilesRunOutcome {
            run_id,
            origin_panel_id,
            origin_path,
            op_summary,
            succeeded,
            failed,
            cancelled,
            dropped_queued,
            renamed,
            deleted_paths,
            created_dir,
            clear_clipboard_if_move_of,
            moved_sources,
            undo: undo_state,
        }));
    }

    /// Removes the temporary `claim-*` / `.superapp-claim-*` parent directory of a previously
    /// preserved item once it has been moved out (strictly empty-dir removal; never deletes files).
    fn cleanup_preserved_parent(&self, preserved_real: Option<&std::path::Path>) {
        if let Some(p) = preserved_real
            && let Some(parent) = p.parent()
            && let Some(name) = parent.file_name().and_then(|n| n.to_str())
            && (name.starts_with("claim-") || name.starts_with(".superapp-claim-"))
        {
            let _ = self.disk.remove_empty_dir(parent);
        }
    }

    fn exec_undo_or_redo(&self, origin_panel_id: u64, is_redo: bool) {
        let step = {
            let mut stacks = self.undo_stacks.lock().expect("undo lock");
            if is_redo {
                stacks.redo.pop_back()
            } else {
                stacks.undo.pop_back()
            }
        };
        let Some(step) = step else {
            return;
        };

        let mut errors: Vec<String> = Vec::new();
        let mut opposite_entries: Vec<UndoEntry> = Vec::new();
        let mut retained_entries: Vec<UndoEntry> = Vec::new();
        let mut touched_dirs: HashSet<String> = HashSet::new();
        let mut renamed: Option<(String, String)> = None;
        let mut reversed_count = 0usize;
        let home = self.disk.home_dir();

        if !is_redo {
            // Undo: reverse entries in LIFO order verifying exact (dev, ino) object identity!
            for entry in step.entries.into_iter().rev() {
                let UndoEntry {
                    record,
                    preserved_real,
                } = entry;
                match record {
                    UndoRecord::MakeDir {
                        display_path,
                        real_path,
                        id,
                    } => {
                        let name = display_basename(&display_path).to_string();
                        let live_path = preserved_real.as_deref().unwrap_or(&real_path);
                        match self.disk.remove_empty_dir_if_id(live_path, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&display_path) {
                                    touched_dirs.insert(p);
                                }
                                opposite_entries.push(UndoEntry::new(UndoRecord::MakeDir {
                                    display_path,
                                    real_path,
                                    id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::MakeDir {
                                        display_path,
                                        real_path,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::MakeDir {
                                            display_path,
                                            real_path,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::Rename {
                        from_display,
                        from_real,
                        to_display,
                        to_real,
                        id,
                    } => {
                        let name = display_basename(&to_display).to_string();
                        let live_src = preserved_real.as_deref().unwrap_or(&to_real);
                        match self.disk.move_if_id(live_src, &from_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                renamed = Some((to_display.clone(), from_display.clone()));
                                if let Some(p) = display_parent(&from_display) {
                                    touched_dirs.insert(p);
                                }
                                let new_id = self
                                    .disk
                                    .file_id(&from_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::Rename {
                                    from_display,
                                    from_real,
                                    to_display,
                                    to_real,
                                    id: new_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::Rename {
                                        from_display,
                                        from_real,
                                        to_display,
                                        to_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::Rename {
                                            from_display,
                                            from_real,
                                            to_display,
                                            to_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::Move {
                        from_display,
                        from_real,
                        to_display,
                        to_real,
                        id,
                    } => {
                        let name = display_basename(&to_display).to_string();
                        let live_src = preserved_real.as_deref().unwrap_or(&to_real);
                        match self.disk.move_if_id(live_src, &from_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&from_display) {
                                    touched_dirs.insert(p);
                                }
                                if let Some(p) = display_parent(&to_display) {
                                    touched_dirs.insert(p);
                                }
                                let new_id = self
                                    .disk
                                    .file_id(&from_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::Move {
                                    from_display,
                                    from_real,
                                    to_display,
                                    to_real,
                                    id: new_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::Move {
                                        from_display,
                                        from_real,
                                        to_display,
                                        to_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::Move {
                                            from_display,
                                            from_real,
                                            to_display,
                                            to_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::Copy {
                        src_display,
                        src_real,
                        dst_display,
                        dst_real,
                        id,
                    } => {
                        let name = display_basename(&dst_display).to_string();
                        if !self.disk.trash_supported() {
                            errors.push(format!("“{name}”: OS Trash is unavailable"));
                            continue;
                        }
                        let live_dst = preserved_real.as_deref().unwrap_or(&dst_real);
                        match self.disk.trash_if_id(live_dst, id) {
                            Ok(trash_real) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&dst_display) {
                                    touched_dirs.insert(p);
                                }
                                let tid = self
                                    .disk
                                    .file_id(&trash_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                // Redo restores from Trash back to original semantic `dst_real`!
                                opposite_entries.push(UndoEntry::new(
                                    UndoRecord::RestoreFromTrash {
                                        dst_display,
                                        dst_real,
                                        trash_real,
                                        id: tid,
                                    },
                                ));
                                let _ = (src_display, src_real);
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::Copy {
                                        src_display,
                                        src_real,
                                        dst_display,
                                        dst_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::Copy {
                                            src_display,
                                            src_real,
                                            dst_display,
                                            dst_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::TrashDelete {
                        orig_display,
                        orig_real,
                        trash_real,
                        id,
                    } => {
                        let name = display_basename(&orig_display).to_string();
                        let live_trash = preserved_real.as_deref().unwrap_or(&trash_real);
                        match self.disk.move_if_id(live_trash, &orig_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&orig_display) {
                                    touched_dirs.insert(p);
                                }
                                let restored_id = self
                                    .disk
                                    .file_id(&orig_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::TrashDelete {
                                    orig_display,
                                    orig_real,
                                    trash_real,
                                    id: restored_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::TrashDelete {
                                        orig_display,
                                        orig_real,
                                        trash_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::TrashDelete {
                                            orig_display,
                                            orig_real,
                                            trash_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::RestoreFromTrash { .. } => {}
                }
            }

            {
                let mut stacks = self.undo_stacks.lock().expect("undo lock");
                if !retained_entries.is_empty() {
                    retained_entries.reverse();
                    stacks.undo.push_back(UndoStep {
                        label: step.label.clone(),
                        entries: retained_entries,
                    });
                }
                if !opposite_entries.is_empty() {
                    stacks.redo.push_back(UndoStep {
                        label: step.label.clone(),
                        entries: opposite_entries,
                    });
                }
            }
        } else {
            // Redo: re-apply in original order verifying (dev, ino) where applicable.
            for entry in step.entries.into_iter().rev() {
                let UndoEntry {
                    record,
                    preserved_real,
                } = entry;
                match record {
                    UndoRecord::MakeDir {
                        display_path,
                        real_path,
                        id,
                    } => {
                        let name = display_basename(&display_path).to_string();
                        match self.disk.make_dir(&real_path) {
                            Ok(()) => {
                                reversed_count += 1;
                                if let Some(p) = display_parent(&display_path) {
                                    touched_dirs.insert(p);
                                }
                                if let Ok(Some(new_id)) = self.disk.file_id(&real_path) {
                                    opposite_entries.push(UndoEntry::new(UndoRecord::MakeDir {
                                        display_path,
                                        real_path,
                                        id: new_id,
                                    }));
                                }
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::MakeDir {
                                        display_path,
                                        real_path,
                                        id,
                                    },
                                    preserved_real,
                                });
                            }
                        }
                    }
                    UndoRecord::Rename {
                        from_display,
                        from_real,
                        to_display,
                        to_real,
                        id,
                    } => {
                        let name = display_basename(&from_display).to_string();
                        let live_src = preserved_real.as_deref().unwrap_or(&from_real);
                        match self.disk.move_if_id(live_src, &to_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                renamed = Some((from_display.clone(), to_display.clone()));
                                if let Some(p) = display_parent(&to_display) {
                                    touched_dirs.insert(p);
                                }
                                let new_id = self
                                    .disk
                                    .file_id(&to_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::Rename {
                                    from_display,
                                    from_real,
                                    to_display,
                                    to_real,
                                    id: new_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::Rename {
                                        from_display,
                                        from_real,
                                        to_display,
                                        to_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::Rename {
                                            from_display,
                                            from_real,
                                            to_display,
                                            to_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::Move {
                        from_display,
                        from_real,
                        to_display,
                        to_real,
                        id,
                    } => {
                        let name = display_basename(&from_display).to_string();
                        let live_src = preserved_real.as_deref().unwrap_or(&from_real);
                        match self.disk.move_if_id(live_src, &to_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&from_display) {
                                    touched_dirs.insert(p);
                                }
                                if let Some(p) = display_parent(&to_display) {
                                    touched_dirs.insert(p);
                                }
                                let new_id = self
                                    .disk
                                    .file_id(&to_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::Move {
                                    from_display,
                                    from_real,
                                    to_display,
                                    to_real,
                                    id: new_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::Move {
                                        from_display,
                                        from_real,
                                        to_display,
                                        to_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::Move {
                                            from_display,
                                            from_real,
                                            to_display,
                                            to_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::RestoreFromTrash {
                        dst_display,
                        dst_real,
                        trash_real,
                        id,
                    } => {
                        let name = display_basename(&dst_display).to_string();
                        let live_trash = preserved_real.as_deref().unwrap_or(&trash_real);
                        match self.disk.move_if_id(live_trash, &dst_real, id) {
                            Ok(()) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&dst_display) {
                                    touched_dirs.insert(p);
                                }
                                let new_id = self
                                    .disk
                                    .file_id(&dst_real)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::Copy {
                                    src_display: dst_display.clone(),
                                    src_real: dst_real.clone(),
                                    dst_display,
                                    dst_real,
                                    id: new_id,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::RestoreFromTrash {
                                        dst_display,
                                        dst_real,
                                        trash_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::RestoreFromTrash {
                                            dst_display,
                                            dst_real,
                                            trash_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::TrashDelete {
                        orig_display,
                        orig_real,
                        trash_real,
                        id,
                    } => {
                        let name = display_basename(&orig_display).to_string();
                        if !self.disk.trash_supported() {
                            errors.push(format!("“{name}”: OS Trash is unavailable"));
                            continue;
                        }
                        let live_orig = preserved_real.as_deref().unwrap_or(&orig_real);
                        // Redo of Delete strictly re-trashes `live_orig` (never restores from Trash!).
                        match self.disk.trash_if_id(live_orig, id) {
                            Ok(new_trash) => {
                                self.cleanup_preserved_parent(preserved_real.as_deref());
                                reversed_count += 1;
                                if let Some(p) = display_parent(&orig_display) {
                                    touched_dirs.insert(p);
                                }
                                let tid = self
                                    .disk
                                    .file_id(&new_trash)
                                    .ok()
                                    .flatten()
                                    .unwrap_or(id);
                                opposite_entries.push(UndoEntry::new(UndoRecord::TrashDelete {
                                    orig_display,
                                    orig_real,
                                    trash_real: new_trash,
                                    id: tid,
                                }));
                            }
                            Err(IdOpError::FailedPreserved {
                                reason,
                                preserved_path,
                            }) => {
                                if preserved_real.as_deref() != Some(preserved_path.as_path()) {
                                    self.cleanup_preserved_parent(preserved_real.as_deref());
                                }
                                let p_disp = display_path_with_home(&home, &preserved_path);
                                errors.push(format!(
                                    "“{name}”: {reason} — preserved at {p_disp}"
                                ));
                                retained_entries.push(UndoEntry {
                                    record: UndoRecord::TrashDelete {
                                        orig_display,
                                        orig_real,
                                        trash_real,
                                        id,
                                    },
                                    preserved_real: Some(preserved_path),
                                });
                            }
                            Err(err) => {
                                errors.push(format!("“{name}”: {err}"));
                                if !err.is_terminal_identity_mismatch() {
                                    retained_entries.push(UndoEntry {
                                        record: UndoRecord::TrashDelete {
                                            orig_display,
                                            orig_real,
                                            trash_real,
                                            id,
                                        },
                                        preserved_real,
                                    });
                                }
                            }
                        }
                    }
                    UndoRecord::Copy { .. } => {}
                }
            }
            {
                let mut stacks = self.undo_stacks.lock().expect("undo lock");
                if !retained_entries.is_empty() {
                    retained_entries.reverse();
                    stacks.redo.push_back(UndoStep {
                        label: step.label.clone(),
                        entries: retained_entries,
                    });
                }
                if !opposite_entries.is_empty() {
                    stacks.undo.push_back(UndoStep {
                        label: step.label.clone(),
                        entries: opposite_entries,
                    });
                }
            }
        }

        if reversed_count > 0 {
            let wc = self.bump_write_counter();
            if !touched_dirs.is_empty() {
                self.push_event(FilesEvent::DirsChanged {
                    display_dirs: touched_dirs.into_iter().collect(),
                    write_counter: wc,
                });
            }
        }

        let summary = if is_redo {
            format!("Redid {}", step.label)
        } else {
            format!("Undid {}", step.label)
        };
        self.push_event(FilesEvent::UndoOutcome {
            origin_panel_id,
            is_redo,
            summary,
            errors,
            renamed,
            undo: self.undo_state(),
        });
    }
}

impl Drop for FilesEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn read_worker_loop(weak: Weak<FilesEngine>, queue: Arc<(Mutex<ReadQueue>, Condvar)>) {
    loop {
        let job = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().expect("read queue lock");
            while q.jobs.is_empty() && !q.shutdown {
                q = cv.wait(q).expect("read queue cv");
            }
            if q.shutdown {
                return;
            }
            q.jobs.pop_front()
        };
        let Some(job) = job else { continue };
        let Some(eng) = weak.upgrade() else {
            return;
        };
        eng.handle_read_job(job);
    }
}

fn write_worker_loop(weak: Weak<FilesEngine>, queue: Arc<(Mutex<WriteQueue>, Condvar)>) {
    loop {
        let (job, cancel) = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().expect("write queue lock");
            q.active_run_id = 0;
            q.dropped_for_active = 0;
            while q.jobs.is_empty() && !q.shutdown {
                q = cv.wait(q).expect("write queue cv");
            }
            if q.shutdown {
                return;
            }
            let next = q.jobs.pop_front();
            let cancel = Arc::new(AtomicBool::new(false));
            if let Some(WriteJob::Op { run_id, .. }) = &next {
                q.active_run_id = *run_id;
                q.cancelled_run_id = 0;
                q.active_cancel = cancel.clone();
            }
            (next, cancel)
        };
        let Some(job) = job else { continue };
        let Some(eng) = weak.upgrade() else {
            return;
        };
        eng.handle_write_job(job, cancel);
    }
}

fn op_short_summary(op: &FilesOpKind) -> String {
    match op {
        FilesOpKind::MakeDir { name, .. } => format!("Create folder “{name}”"),
        FilesOpKind::Rename { new_name, .. } => format!("Rename → “{new_name}”"),
        FilesOpKind::Copy { sources, .. } => format!("Copy {} item(s)", sources.len()),
        FilesOpKind::Move { sources, .. } => format!("Move {} item(s)", sources.len()),
        FilesOpKind::Delete { paths, .. } => format!("Delete {} item(s)", paths.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::build_demo_disk;
    use std::time::{Duration, Instant};

    fn wait_until<T>(
        eng: &FilesEngine,
        timeout: Duration,
        mut pred: impl FnMut(&FilesEvent) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            for ev in eng.drain_events() {
                if let Some(found) = pred(&ev) {
                    return found;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for FilesEvent");
    }

    #[test]
    fn rename_copy_trash_and_undo_redo_verify_inode_identity() {
        let disk = build_demo_disk(true);
        let eng = FilesEngine::start_with_disk(disk.clone(), false, Arc::new(|| {}));

        // 1. Rename ~/notes.txt -> ~/plan.txt
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Rename {
                path: "~/notes.txt".into(),
                new_name: "plan.txt".into(),
            },
        );
        let out = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(out.succeeded, 1);
        assert_eq!(
            out.renamed,
            Some(("~/notes.txt".into(), "~/plan.txt".into()))
        );
        assert!(out.undo.can_undo);

        // Undo rename
        eng.undo_async(1);
        let undo_res = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, renamed, undo, .. } => {
                Some((errors.clone(), renamed.clone(), undo.clone()))
            }
            _ => None,
        });
        assert!(undo_res.0.is_empty());
        assert_eq!(
            undo_res.1,
            Some(("~/plan.txt".into(), "~/notes.txt".into()))
        );
        assert!(undo_res.2.can_redo);

        // 2. Trash delete + undo restores from Trash
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Delete {
                paths: vec!["~/notes.txt".into()],
                confirmed_permanent: false,
            },
        );
        let del = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(del.succeeded, 1);
        assert!(disk.stat(&disk.home_dir().join("notes.txt")).unwrap().is_none());

        eng.undo_async(1);
        let restore = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, .. } => Some(errors.clone()),
            _ => None,
        });
        assert!(restore.is_empty());
        assert!(disk.stat(&disk.home_dir().join("notes.txt")).unwrap().is_some());

        // 3. Same-dir copy creates `notes copy.txt`, and if another file replaces it, undo REFUSES!
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Copy {
                sources: vec!["~/notes.txt".into()],
                dest_dir: "~".into(),
            },
        );
        let cp = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(cp.succeeded, 1);
        let copy_path = disk.home_dir().join("notes copy.txt");
        assert!(disk.stat(&copy_path).unwrap().is_some());

        // Replace `notes copy.txt` with a brand-new inode (delete + recreate)
        disk.permanent_delete(&copy_path).unwrap();
        disk.replace_file(&copy_path, None, b"precious user file", true)
            .unwrap();

        eng.undo_async(1);
        let refused = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, .. } => Some(errors.clone()),
            _ => None,
        });
        assert!(!refused.is_empty(), "undo MUST refuse replaced inode");
        assert_eq!(
            disk.read_file(&copy_path, 64).unwrap(),
            b"precious user file",
            "precious user file must NOT be touched"
        );
        eng.shutdown();
    }

    #[test]
    fn android_no_trash_requires_permanent_confirmation_and_does_not_push_undo() {
        let disk = build_demo_disk(false);
        let eng = FilesEngine::start_with_disk(disk.clone(), false, Arc::new(|| {}));

        // Unconfirmed delete MUST fail on no-trash platform
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Delete {
                paths: vec!["~/notes.txt".into()],
                confirmed_permanent: false,
            },
        );
        let unconfirmed = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(unconfirmed.succeeded, 0);
        assert_eq!(unconfirmed.failed.len(), 1);
        assert!(disk.stat(&disk.home_dir().join("notes.txt")).unwrap().is_some());

        // Confirmed permanent delete succeeds and leaves undo empty!
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Delete {
                paths: vec!["~/notes.txt".into()],
                confirmed_permanent: true,
            },
        );
        let confirmed = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(confirmed.succeeded, 1);
        assert!(!confirmed.undo.can_undo);
        assert!(disk.stat(&disk.home_dir().join("notes.txt")).unwrap().is_none());
        eng.shutdown();
    }

    struct PreservedFaultDisk {
        inner: Arc<dyn Disk>,
        inject_next: AtomicBool,
        claim_seq: AtomicU64,
    }

    impl PreservedFaultDisk {
        fn new(inner: Arc<dyn Disk>) -> Self {
            Self {
                inner,
                inject_next: AtomicBool::new(false),
                claim_seq: AtomicU64::new(1),
            }
        }

        fn arm_preserved_fault(&self) {
            self.inject_next.store(true, Ordering::SeqCst);
        }

        fn maybe_park_preserved(&self, path: &std::path::Path) -> Option<IdOpError> {
            if !self.inject_next.swap(false, Ordering::SeqCst) {
                return None;
            }
            let seq = self.claim_seq.fetch_add(1, Ordering::Relaxed);
            let claim_dir = self
                .inner
                .home_dir()
                .join(format!(".superapp-claim-test-{seq}"));
            self.inner.make_dir(&claim_dir).expect("create claim dir");
            let name = path.file_name().expect("file name");
            let preserved_path = claim_dir.join(name);
            self.inner
                .move_path(path, &preserved_path)
                .expect("park preserved item");
            Some(IdOpError::FailedPreserved {
                reason: "simulated conflict".into(),
                preserved_path,
            })
        }
    }

    impl Disk for PreservedFaultDisk {
        fn home_dir(&self) -> PathBuf {
            self.inner.home_dir()
        }
        fn trash_supported(&self) -> bool {
            self.inner.trash_supported()
        }
        fn is_virtual_mem_disk(&self) -> bool {
            self.inner.is_virtual_mem_disk()
        }
        fn list_dir(&self, dir: &std::path::Path) -> Result<Vec<superapp_core::FileEntry>, String> {
            self.inner.list_dir(dir)
        }
        fn stat(&self, path: &std::path::Path) -> Result<Option<superapp_core::FileEntry>, String> {
            self.inner.stat(path)
        }
        fn file_id(&self, path: &std::path::Path) -> Result<Option<FileId>, String> {
            self.inner.file_id(path)
        }
        fn file_fingerprint(
            &self,
            path: &std::path::Path,
        ) -> Result<Option<FileFingerprint>, String> {
            self.inner.file_fingerprint(path)
        }
        fn read_file(&self, path: &std::path::Path, max: usize) -> Result<Vec<u8>, String> {
            self.inner.read_file(path, max)
        }
        fn make_dir(&self, path: &std::path::Path) -> Result<(), String> {
            self.inner.make_dir(path)
        }
        fn copy_path(&self, from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
            self.inner.copy_path(from, to)
        }
        fn move_path(&self, from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
            self.inner.move_path(from, to)
        }
        fn trash(&self, path: &std::path::Path) -> Result<PathBuf, String> {
            self.inner.trash(path)
        }
        fn permanent_delete(&self, path: &std::path::Path) -> Result<(), String> {
            self.inner.permanent_delete(path)
        }
        fn remove_empty_dir(&self, path: &std::path::Path) -> Result<(), String> {
            self.inner.remove_empty_dir(path)
        }
        fn move_if_id(
            &self,
            from: &std::path::Path,
            to: &std::path::Path,
            expected_id: FileId,
        ) -> Result<(), IdOpError> {
            if let Some(err) = self.maybe_park_preserved(from) {
                return Err(err);
            }
            self.inner.move_if_id(from, to, expected_id)
        }
        fn trash_if_id(
            &self,
            path: &std::path::Path,
            expected_id: FileId,
        ) -> Result<PathBuf, IdOpError> {
            if let Some(err) = self.maybe_park_preserved(path) {
                return Err(err);
            }
            self.inner.trash_if_id(path, expected_id)
        }
        fn remove_empty_dir_if_id(
            &self,
            path: &std::path::Path,
            expected_id: FileId,
        ) -> Result<(), IdOpError> {
            if let Some(err) = self.maybe_park_preserved(path) {
                return Err(err);
            }
            self.inner.remove_empty_dir_if_id(path, expected_id)
        }
        fn replace_file(
            &self,
            path: &std::path::Path,
            expected_original: Option<&[u8]>,
            bytes: &[u8],
            create_only: bool,
        ) -> Result<(), String> {
            self.inner
                .replace_file(path, expected_original, bytes, create_only)
        }
    }

    #[test]
    fn preserved_recovery_retry_keeps_semantic_paths_for_subsequent_redo_and_undo() {
        let base = build_demo_disk(true);
        let fault = Arc::new(PreservedFaultDisk::new(base.clone()));
        let disk: Arc<dyn Disk> = fault.clone();
        let eng = FilesEngine::start_with_disk(disk.clone(), false, Arc::new(|| {}));
        let home = disk.home_dir();

        let assert_no_claim_dirs = || {
            let entries = disk.list_dir(&home).unwrap();
            assert!(
                entries
                    .iter()
                    .all(|e| !e.name.starts_with(".superapp-claim-")),
                "expected zero leftover claim dirs, found: {:?}",
                entries.iter().map(|e| &e.name).collect::<Vec<_>>()
            );
        };

        // 1. Rename: Undo hits FailedPreserved -> retry Undo recovers A -> Redo MUST land at
        //    original semantic B (NOT inside `.superapp-claim-*`!), and Redo FailedPreserved ->
        //    retry Redo -> Undo MUST land back at original semantic A!
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Rename {
                path: "~/notes.txt".into(),
                new_name: "renamed.txt".into(),
            },
        );
        let r = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(r.succeeded, 1);

        fault.arm_preserved_fault();
        eng.undo_async(1);
        let (u1_errs, u1_state) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert_eq!(u1_errs.len(), 1);
        assert!(u1_errs[0].contains("preserved at"));
        assert!(u1_state.can_undo, "preserved undo must stay recoverable");
        assert!(!u1_state.can_redo);

        // Retry Undo: recovers ~/notes.txt and removes empty claim dir.
        eng.undo_async(1);
        let (u2_errs, u2_state) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(u2_errs.is_empty(), "retry undo failed: {u2_errs:?}");
        assert!(u2_state.can_redo);
        assert!(disk.stat(&home.join("notes.txt")).unwrap().is_some());
        assert!(disk.stat(&home.join("renamed.txt")).unwrap().is_none());
        assert_no_claim_dirs();

        // Redo MUST move ~/notes.txt to ORIGINAL semantic ~/renamed.txt!
        eng.redo_async(1);
        let (re1_errs, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(re1_errs.is_empty(), "redo after recovery failed: {re1_errs:?}");
        assert!(disk.stat(&home.join("renamed.txt")).unwrap().is_some());
        assert!(disk.stat(&home.join("notes.txt")).unwrap().is_none());
        assert_no_claim_dirs();

        // Symmetric check: Undo back to notes.txt, then Redo hits FailedPreserved -> retry Redo ->
        // subsequent Undo MUST land back at original semantic ~/notes.txt!
        eng.undo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        fault.arm_preserved_fault();
        eng.redo_async(1);
        let (re2_errs, re2_state) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert_eq!(re2_errs.len(), 1);
        assert!(re2_state.can_redo);
        eng.redo_async(1);
        let (re3_errs, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(re3_errs.is_empty(), "retry redo failed: {re3_errs:?}");
        assert!(disk.stat(&home.join("renamed.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        eng.undo_async(1);
        let (u3_errs, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(u3_errs.is_empty(), "undo after redo recovery failed: {u3_errs:?}");
        assert!(disk.stat(&home.join("notes.txt")).unwrap().is_some());
        assert!(disk.stat(&home.join("renamed.txt")).unwrap().is_none());
        assert_no_claim_dirs();

        // 2. Move: Undo FailedPreserved -> retry Undo -> Redo MUST land at original ~/Sub/notes.txt!
        disk.make_dir(&home.join("Sub")).unwrap();
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Move {
                sources: vec!["~/notes.txt".into()],
                dest_dir: "~/Sub".into(),
            },
        );
        let mv = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(mv.succeeded, 1);

        fault.arm_preserved_fault();
        eng.undo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        eng.undo_async(1);
        let (mv_u2, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(mv_u2.is_empty(), "move undo retry failed: {mv_u2:?}");
        assert!(disk.stat(&home.join("notes.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        eng.redo_async(1);
        let (mv_re, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(mv_re.is_empty(), "move redo after recovery failed: {mv_re:?}");
        assert!(disk.stat(&home.join("Sub/notes.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        // 3. Copy: Undo FailedPreserved -> retry Undo (trashes) -> Redo MUST restore to original
        //    semantic ~/Sub/notes copy.txt!
        eng.enqueue_op(
            1,
            "~/Sub".into(),
            FilesOpKind::Copy {
                sources: vec!["~/Sub/notes.txt".into()],
                dest_dir: "~/Sub".into(),
            },
        );
        let cp = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(cp.succeeded, 1);

        fault.arm_preserved_fault();
        eng.undo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        eng.undo_async(1);
        let (cp_u2, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(cp_u2.is_empty(), "copy undo retry failed: {cp_u2:?}");
        assert!(disk.stat(&home.join("Sub/notes copy.txt")).unwrap().is_none());
        assert_no_claim_dirs();

        eng.redo_async(1);
        let (cp_re, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(cp_re.is_empty(), "copy redo after recovery failed: {cp_re:?}");
        assert!(disk.stat(&home.join("Sub/notes copy.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        // 4. MakeDir: Undo FailedPreserved -> retry Undo -> Redo MUST recreate original ~/FreshDir!
        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::MakeDir {
                dir: "~".into(),
                name: "FreshDir".into(),
            },
        );
        let md = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(md.succeeded, 1);

        fault.arm_preserved_fault();
        eng.undo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        eng.undo_async(1);
        let (md_u2, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(md_u2.is_empty(), "mkdir undo retry failed: {md_u2:?}");
        assert!(disk.stat(&home.join("FreshDir")).unwrap().is_none());
        assert_no_claim_dirs();

        eng.redo_async(1);
        let (md_re, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(md_re.is_empty(), "mkdir redo after recovery failed: {md_re:?}");
        assert!(disk.stat(&home.join("FreshDir")).unwrap().is_some());
        assert_no_claim_dirs();

        // 5. TrashDelete: Undo FailedPreserved -> retry Undo -> Redo re-trashes original semantic
        //    ~/Sub/notes.txt -> Redo FailedPreserved -> retry Redo -> Undo restores ~/Sub/notes.txt!
        eng.enqueue_op(
            1,
            "~/Sub".into(),
            FilesOpKind::Delete {
                paths: vec!["~/Sub/notes.txt".into()],
                confirmed_permanent: false,
            },
        );
        let td = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(td.succeeded, 1);
        assert!(disk.stat(&home.join("Sub/notes.txt")).unwrap().is_none());

        fault.arm_preserved_fault();
        eng.undo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        eng.undo_async(1);
        let (td_u2, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(td_u2.is_empty(), "trash undo retry failed: {td_u2:?}");
        assert!(disk.stat(&home.join("Sub/notes.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        fault.arm_preserved_fault();
        eng.redo_async(1);
        wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { .. } => Some(()),
            _ => None,
        });
        eng.redo_async(1);
        let (td_re2, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(td_re2.is_empty(), "trash redo retry failed: {td_re2:?}");
        assert!(disk.stat(&home.join("Sub/notes.txt")).unwrap().is_none());
        assert_no_claim_dirs();

        eng.undo_async(1);
        let (td_u3, _) = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::UndoOutcome { errors, undo, .. } => Some((errors.clone(), undo.clone())),
            _ => None,
        });
        assert!(td_u3.is_empty(), "trash undo after redo recovery failed: {td_u3:?}");
        assert!(disk.stat(&home.join("Sub/notes.txt")).unwrap().is_some());
        assert_no_claim_dirs();

        eng.shutdown();
    }

    #[test]
    fn non_isolated_volume_disables_undo_upfront_instead_of_failing_after_fact() {
        struct NoUndoClaimDisk(Arc<dyn Disk>);
        impl Disk for NoUndoClaimDisk {
            fn home_dir(&self) -> PathBuf { self.0.home_dir() }
            fn trash_supported(&self) -> bool { self.0.trash_supported() }
            fn is_virtual_mem_disk(&self) -> bool { self.0.is_virtual_mem_disk() }
            fn undo_claim_supported_for_path(&self, _path: &std::path::Path) -> bool { false }
            fn list_dir(&self, dir: &std::path::Path) -> Result<Vec<superapp_core::FileEntry>, String> { self.0.list_dir(dir) }
            fn stat(&self, path: &std::path::Path) -> Result<Option<superapp_core::FileEntry>, String> { self.0.stat(path) }
            fn file_id(&self, path: &std::path::Path) -> Result<Option<FileId>, String> { self.0.file_id(path) }
            fn file_fingerprint(&self, path: &std::path::Path) -> Result<Option<FileFingerprint>, String> { self.0.file_fingerprint(path) }
            fn read_file(&self, path: &std::path::Path, max: usize) -> Result<Vec<u8>, String> { self.0.read_file(path, max) }
            fn make_dir(&self, path: &std::path::Path) -> Result<(), String> { self.0.make_dir(path) }
            fn copy_path(&self, from: &std::path::Path, to: &std::path::Path) -> Result<(), String> { self.0.copy_path(from, to) }
            fn move_path(&self, from: &std::path::Path, to: &std::path::Path) -> Result<(), String> { self.0.move_path(from, to) }
            fn trash(&self, path: &std::path::Path) -> Result<PathBuf, String> { self.0.trash(path) }
            fn permanent_delete(&self, path: &std::path::Path) -> Result<(), String> { self.0.permanent_delete(path) }
            fn remove_empty_dir(&self, path: &std::path::Path) -> Result<(), String> { self.0.remove_empty_dir(path) }
            fn move_if_id(&self, from: &std::path::Path, to: &std::path::Path, id: FileId) -> Result<(), IdOpError> { self.0.move_if_id(from, to, id) }
            fn trash_if_id(&self, path: &std::path::Path, id: FileId) -> Result<PathBuf, IdOpError> { self.0.trash_if_id(path, id) }
            fn remove_empty_dir_if_id(&self, path: &std::path::Path, id: FileId) -> Result<(), IdOpError> { self.0.remove_empty_dir_if_id(path, id) }
            fn replace_file(&self, path: &std::path::Path, orig: Option<&[u8]>, bytes: &[u8], create_only: bool) -> Result<(), String> {
                self.0.replace_file(path, orig, bytes, create_only)
            }
        }

        let base = build_demo_disk(true);
        let disk: Arc<dyn Disk> = Arc::new(NoUndoClaimDisk(base.clone()));
        let eng = FilesEngine::start_with_disk(disk.clone(), false, Arc::new(|| {}));

        eng.enqueue_op(
            1,
            "~".into(),
            FilesOpKind::Rename {
                path: "~/notes.txt".into(),
                new_name: "fat_renamed.txt".into(),
            },
        );
        let out = wait_until(&eng, Duration::from_secs(3), |ev| match ev {
            FilesEvent::RunFinished(o) => Some(o.clone()),
            _ => None,
        });
        assert_eq!(out.succeeded, 1);
        assert!(
            !out.undo.can_undo,
            "Undo must stay disabled upfront on volumes without isolated claim staging"
        );
        eng.shutdown();
    }
}
