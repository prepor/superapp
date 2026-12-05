//! Background worker (`NotesEngine`) for Superapp v2 Notes.
//!
//! Responsibilities:
//! - Coalesced debounced autosaves (`250ms` idle / `1.5s` max-wait ceiling) per note with
//!   optimistic `base_revision` CAS, retained conflict buffers (updated across post-conflict
//!   typing and rescued durably on close, Android `onPause`, or macOS `Cmd+Q`), and automatic
//!   retry backoff on transient SQLite errors.
//! - One persistent SQLite connection inside a dedicated OS thread (`current_thread` Tokio
//!   runtime created and dropped strictly on that OS thread so dropping `Arc<NotesEngine>` from
//!   another Tokio worker thread never panics).
//! - Background CommonMark span parsing for large notes (`>32 KiB`) strictly off the UI thread.
//! - Result-returning immediate flush & shutdown barriers (`flush_blocking`, `flush_blocking_for_pause`,
//!   `flush_async`, `shutdown_blocking`, `after_local_writes`) so dependent operations fail closed
//!   and teardown never silently drops pending/conflicted edits.
//! - `SyncEngine` wakeups (`set_sync_kick`) and post-remote-sync hydration (`notify_external_db_change`).
//! - 10-second Trash Undo alert expiry notifications.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use superapp_core::{
    NOTES_TRASH_UNDO_ALERT_MS, NoteRecord, NotesHydration, NotesScope, SourceStyleSpan,
    SYNC_SPAN_PARSE_MAX_BYTES, derive_note_title, markdown_source_spans, validate_note_body,
};
use tokio::sync::{mpsc, oneshot};

use crate::db::{NotesDb, NotesDbError, NotesToolOutcome, execute_notes_tool_with_db};

/// Idle debounce before writing coalesced keystrokes to SQLite WAL + `sync_outbox`.
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(250);
/// Maximum delay from the first unsaved edit during continuous typing before forcing a commit.
const AUTOSAVE_MAX_WAIT: Duration = Duration::from_millis(1_500);
/// Retry backoff when a transient SQLite/storage error interrupts an autosave.
const AUTOSAVE_RETRY_BACKOFF: Duration = Duration::from_millis(500);
/// Maximum automatic background retries per edit burst before pausing until the next edit/flush.
const AUTOSAVE_MAX_AUTO_RETRIES: u32 = 20;

fn maybe_precompute_spans(body: &str) -> Option<Vec<SourceStyleSpan>> {
    if body.len() > SYNC_SPAN_PARSE_MAX_BYTES {
        Some(markdown_source_spans(body))
    } else {
        None
    }
}

/// Formats a conflict-copy body with a `(Conflict Copy)` title label when it stays within note
/// size caps; falls back to the exact accepted body verbatim for near-limit notes so valid 256 KiB
/// notes are NEVER silently discarded during conflict rescue.
fn make_conflict_copy_body(body: &str) -> String {
    let title = derive_note_title(body);
    let labeled = if body.trim_start().starts_with('#')
        && let Some(nl) = body.find('\n')
    {
        let first = body[..nl].trim_end();
        let rest = &body[nl..];
        if !first.ends_with("(Conflict Copy)") {
            format!("{first} (Conflict Copy){rest}")
        } else {
            body.to_string()
        }
    } else if title == "Untitled" {
        format!("# Conflict Copy\n\n{body}")
    } else if body.trim_start().starts_with('#') {
        format!("{} (Conflict Copy)", body.trim_end())
    } else {
        format!("# {title} (Conflict Copy)\n\n{body}")
    };

    if validate_note_body(&labeled).is_ok() {
        labeled
    } else {
        body.to_string()
    }
}

#[derive(Clone, Debug)]
pub enum NotesEvent {
    Hydrated(NotesHydration),
    Created {
        note: NoteRecord,
    },
    NoteLoaded {
        note_id: String,
        note: Option<NoteRecord>,
        permanently_deleted: bool,
        load_error: Option<String>,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    },
    Saved {
        note_id: String,
        seq: u64,
        title: String,
        excerpt: String,
        revision: String,
        updated_ms: i64,
        time_label: String,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    },
    SaveFailed {
        note_id: String,
        seq: u64,
        error: String,
        /// Populated on `StaleRevision` CAS conflicts with `(live_revision, live_body)` so the
        /// editor can offer non-destructive `Overwrite Remote` / `Reload External` recovery.
        conflict_remote: Option<(String, String)>,
    },
    ExternalNoteUpdated {
        note_id: String,
        note: Option<NoteRecord>,
        permanently_deleted: bool,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    },
    SearchResults {
        scope: NotesScope,
        query: String,
        request_id: u64,
        matching_ids: Vec<String>,
    },
    TrashUndoExpired {
        note_ids: Vec<String>,
    },
    EffectOutcome {
        effect_id: u64,
        ok: bool,
        detail: String,
    },
}

type FenceFn = Box<dyn FnOnce(Result<(), String>) + Send + 'static>;

struct FenceCallback(Option<FenceFn>);

impl FenceCallback {
    fn new(f: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
        Self(Some(Box::new(f)))
    }
    fn run(mut self, res: Result<(), String>) {
        if let Some(f) = self.0.take() {
            f(res);
        }
    }
}

impl Drop for FenceCallback {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(Err("Notes worker stopped before local write fence completed".into()));
        }
    }
}

enum NotesCmd {
    Hydrate {
        open_note_ids: Vec<String>,
    },
    Create {
        effect_id: u64,
        note_id: String,
        body: String,
    },
    Load {
        note_id: String,
    },
    SaveBody {
        note_id: String,
        body: String,
        seq: u64,
        base_revision: Option<String>,
    },
    UpdateConflict {
        note_id: String,
        body: String,
        seq: u64,
    },
    DiscardConflict {
        note_id: String,
    },
    FlushNote {
        note_id: String,
        on_close: bool,
        reply: Option<std_mpsc::SyncSender<Result<(), String>>>,
    },
    FlushNoteAsync {
        note_id: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    FlushAll {
        for_pause: bool,
        reply: Option<std_mpsc::SyncSender<Result<(), String>>>,
    },
    FlushAllAsync {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Trash {
        effect_id: u64,
        note_ids: Vec<String>,
    },
    Restore {
        effect_id: u64,
        note_ids: Vec<String>,
    },
    PermanentDelete {
        effect_id: u64,
        note_ids: Vec<String>,
    },
    EmptyTrash {
        effect_id: u64,
        note_ids: Vec<String>,
    },
    Search {
        scope: NotesScope,
        query: String,
        request_id: u64,
    },
    ExternalDbChanged {
        open_note_ids: Vec<String>,
    },
    ExecuteAgentTool {
        action_name: String,
        input: Value,
        expected_delete_revision: Option<String>,
        reply: oneshot::Sender<NotesToolOutcome>,
    },
    LocalWriteFence {
        on_done: FenceCallback,
    },
    Shutdown {
        handshake: Arc<Mutex<ShutdownHandshake>>,
        force_recovery_fallback: bool,
        reply: std_mpsc::SyncSender<Result<(), String>>,
    },
}

/// Race-free two-phase shutdown handshake between the UI caller and the Notes worker thread.
/// Guarantees that if `shutdown_blocking` times out and the UI cancels quit, the worker will NEVER
/// terminate afterwards and leave the live UI with a dead engine.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShutdownHandshake {
    Pending,
    CallerTimedOut,
    WorkerTerminated,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct NotesRecoveryFile {
    version: u32,
    pending: Vec<RecoveredPending>,
    conflicted: Vec<RecoveredConflict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveredPending {
    note_id: String,
    body: String,
    base_revision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveredConflict {
    note_id: String,
    body: String,
    copy_note_id: Option<String>,
    copy_base_revision: Option<String>,
}

fn recovery_file_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".notes_recovery.json");
    PathBuf::from(os)
}

fn write_recovery_file_atomic(path: &Path, data: &NotesRecoveryFile) -> Result<(), String> {
    if data.pending.is_empty() && data.conflicted.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    let json = serde_json::to_vec_pretty(data)
        .map_err(|e| format!("Failed to serialize Notes recovery journal: {e}"))?;
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("Failed to create Notes recovery journal: {e}"))?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|e| format!("Failed to create Notes recovery journal: {e}"))?;

    file.write_all(&json)
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("Failed to write Notes recovery journal: {e}"))?;
    drop(file);

    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("Failed to commit Notes recovery journal: {e}"))?;
    Ok(())
}

fn persist_unsaved_to_recovery_file(shared: &SharedState, ws: &mut WorkerState) -> Result<(), String> {
    let Ok(mut shadow) = shared.unsaved_shadow.lock() else {
        return Err("Notes shadow lock poisoned".into());
    };
    let path = recovery_file_path(&shared.db_path);
    let mut merged: NotesRecoveryFile = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(NotesRecoveryFile {
            version: 1,
            pending: Vec::new(),
            conflicted: Vec::new(),
        });
    merged.version = 1;

    // Merge WorkerState AND authoritative UnsavedShadow by monotonic `seq` so shadow-only or
    // newer entries (e.g. failed Create or concurrent pre-timeout keystroke) are NEVER dropped.
    let pending_ids: HashSet<String> = ws
        .pending_saves
        .keys()
        .chain(shadow.pending.keys())
        .cloned()
        .collect();
    for note_id in pending_ids {
        let chosen = match (ws.pending_saves.get(&note_id), shadow.pending.get(&note_id)) {
            (Some(w), Some(s)) if s.seq > w.seq => (&s.body, s.base_revision.as_deref()),
            (Some(w), _) => (&w.body, w.base_revision.as_deref()),
            (None, Some(s)) => (&s.body, s.base_revision.as_deref()),
            (None, None) => continue,
        };
        let effective_base = match chosen.1 {
            Some(req_base) => {
                if let Some((ancestors, latest)) = ws.local_save_chain.get(&note_id)
                    && ancestors.contains(req_base)
                {
                    Some(latest.clone())
                } else if let Some((ancestors, latest)) = shadow.local_save_chain.get(&note_id)
                    && ancestors.contains(req_base)
                {
                    Some(latest.clone())
                } else {
                    Some(req_base.to_string())
                }
            }
            None => None,
        };
        merged.pending.retain(|p| p.note_id != note_id);
        merged.pending.push(RecoveredPending {
            note_id,
            body: chosen.0.clone(),
            base_revision: effective_base,
        });
    }

    let conflict_ids: HashSet<String> = ws
        .conflicted_saves
        .keys()
        .chain(shadow.conflicted.keys())
        .cloned()
        .collect();
    for note_id in conflict_ids {
        let (body, needs_cp, copy_id, copy_rev) = match (
            ws.conflicted_saves.get(&note_id),
            shadow.conflicted.get(&note_id),
        ) {
            (Some(w), Some(s)) if s.seq > w.seq => (
                &s.body,
                s.needs_checkpoint,
                s.copy_note_id.clone().or_else(|| w.copy_note_id.clone()),
                s.copy_base_revision
                    .clone()
                    .or_else(|| w.copy_base_revision.clone()),
            ),
            (Some(w), _) => (
                &w.body,
                w.needs_checkpoint,
                w.copy_note_id.clone(),
                w.copy_base_revision.clone(),
            ),
            (None, Some(s)) => (
                &s.body,
                s.needs_checkpoint,
                s.copy_note_id.clone(),
                s.copy_base_revision.clone(),
            ),
            (None, None) => continue,
        };
        if !needs_cp || body.trim().is_empty() {
            continue;
        }
        merged.conflicted.retain(|c| c.note_id != note_id);
        merged.conflicted.push(RecoveredConflict {
            note_id,
            body: body.clone(),
            copy_note_id: copy_id,
            copy_base_revision: copy_rev,
        });
    }

    write_recovery_file_atomic(&path, &merged)?;
    ws.pending_saves.clear();
    ws.conflicted_saves.clear();
    shadow.clear_all();
    Ok(())
}

/// Replays any emergency recovery journal left by a prior non-cancelable OS termination where
/// SQLite writes were unavailable. Uses single-transaction atomic DB helpers so source tombstone
/// checks and copy/save writes have zero TOCTOU race, and removes the file once fully replayed.
fn replay_notes_recovery_file(db_path: &Path, db: &NotesDb) -> bool {
    let path = recovery_file_path(db_path);
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    let Ok(rec) = serde_json::from_slice::<NotesRecoveryFile>(&bytes) else {
        return false;
    };

    let mut remaining_pending = Vec::new();
    let mut remaining_conflicted = Vec::new();
    let mut recovered_any = false;

    for p in rec.pending {
        let copy_body = make_conflict_copy_body(&p.body);
        match db.replay_pending_note_atomic(
            &p.note_id,
            &p.body,
            p.base_revision.as_deref(),
            &copy_body,
        ) {
            Ok(changed) => {
                if changed {
                    recovered_any = true;
                }
            }
            Err(NotesDbError::Sql(_) | NotesDbError::Storage(_)) => remaining_pending.push(p),
            Err(_) => {}
        }
    }

    for c in rec.conflicted {
        if c.body.trim().is_empty() {
            continue;
        }
        let copy_body = make_conflict_copy_body(&c.body);
        match db.rescue_conflict_copy_atomic(
            &c.note_id,
            &copy_body,
            c.copy_note_id.as_deref(),
            c.copy_base_revision.as_deref(),
        ) {
            Ok(Some(_)) => {
                recovered_any = true;
            }
            Ok(None) => {} // Source permanently tombstoned inside the write tx: never resurrect!
            Err(NotesDbError::Sql(_) | NotesDbError::Storage(_)) => remaining_conflicted.push(c),
            Err(_) => {}
        }
    }

    let leftover = NotesRecoveryFile {
        version: 1,
        pending: remaining_pending,
        conflicted: remaining_conflicted,
    };
    let _ = write_recovery_file_atomic(&path, &leftover);
    recovered_any
}

struct PendingSave {
    body: String,
    seq: u64,
    base_revision: Option<String>,
    first_dirty_at: Instant,
    last_edit_at: Instant,
    retry_after: Option<Instant>,
    attempts: u32,
}

impl PendingSave {
    fn deadline(&self) -> Instant {
        if let Some(retry) = self.retry_after {
            retry
        } else {
            let idle = self.last_edit_at + AUTOSAVE_DEBOUNCE;
            let max = self.first_dirty_at + AUTOSAVE_MAX_WAIT;
            idle.min(max)
        }
    }
}

#[derive(Debug, Default)]
struct UnsavedShadow {
    pending: HashMap<String, ShadowPending>,
    conflicted: HashMap<String, ShadowConflict>,
    local_save_chain: HashMap<String, (HashSet<String>, String)>,
}

#[derive(Debug, Clone)]
struct ShadowPending {
    body: String,
    seq: u64,
    base_revision: Option<String>,
}

#[derive(Debug, Clone)]
struct ShadowConflict {
    body: String,
    seq: u64,
    copy_note_id: Option<String>,
    copy_base_revision: Option<String>,
    needs_checkpoint: bool,
}

impl UnsavedShadow {
    fn record_save_body(
        &mut self,
        note_id: &str,
        body: String,
        seq: u64,
        base_revision: Option<String>,
    ) {
        if self.conflicted.get(note_id).is_some_and(|c| seq < c.seq) {
            return;
        }
        let resolving_conflict = self.conflicted.contains_key(note_id);
        self.pending
            .entry(note_id.to_string())
            .and_modify(|p| {
                if seq >= p.seq {
                    p.body = body.clone();
                    p.seq = seq;
                    if (p.base_revision.is_none() || resolving_conflict)
                        && base_revision.is_some()
                    {
                        p.base_revision = base_revision.clone();
                    }
                }
            })
            .or_insert_with(|| ShadowPending {
                body,
                seq,
                base_revision,
            });
    }

    fn record_conflict(&mut self, note_id: &str, body: String, seq: u64) {
        if self.pending.get(note_id).is_some_and(|p| p.seq <= seq) {
            self.pending.remove(note_id);
        }
        self.conflicted
            .entry(note_id.to_string())
            .and_modify(|c| {
                if seq < c.seq {
                    return;
                }
                c.seq = seq;
                if c.body != body {
                    c.body = body.clone();
                    c.needs_checkpoint = true;
                }
            })
            .or_insert_with(|| ShadowConflict {
                body,
                seq,
                copy_note_id: None,
                copy_base_revision: None,
                needs_checkpoint: true,
            });
    }

    fn mark_saved(
        &mut self,
        note_id: &str,
        seq: u64,
        req_base: Option<&str>,
        eff_base: Option<&str>,
        new_rev: &str,
    ) {
        if self.pending.get(note_id).is_some_and(|p| p.seq <= seq) {
            self.pending.remove(note_id);
        }
        if self.conflicted.get(note_id).is_some_and(|c| c.seq <= seq) {
            self.conflicted.remove(note_id);
        }
        let entry = self
            .local_save_chain
            .entry(note_id.to_string())
            .or_insert_with(|| (HashSet::new(), new_rev.to_string()));
        if entry.0.len() > 64 {
            entry.0.clear();
        }
        if let Some(b) = req_base {
            entry.0.insert(b.to_string());
        }
        if let Some(e) = eff_base {
            entry.0.insert(e.to_string());
        }
        entry.0.insert(new_rev.to_string());
        entry.1 = new_rev.to_string();
    }

    fn mark_conflict_rescued(
        &mut self,
        note_id: &str,
        rescued_seq: u64,
        remove_after: bool,
        copy_id: String,
        copy_rev: String,
    ) {
        if remove_after {
            if self
                .conflicted
                .get(note_id)
                .is_some_and(|c| c.seq <= rescued_seq)
            {
                self.conflicted.remove(note_id);
            }
        } else if let Some(c) = self.conflicted.get_mut(note_id) {
            c.copy_note_id = Some(copy_id);
            c.copy_base_revision = Some(copy_rev);
            if c.seq <= rescued_seq {
                c.needs_checkpoint = false;
            }
        }
    }

    fn has_unsaved(&self) -> bool {
        !self.pending.is_empty()
            || self
                .conflicted
                .values()
                .any(|c| c.needs_checkpoint && !c.body.trim().is_empty())
    }

    fn clear_note(&mut self, note_id: &str) {
        self.pending.remove(note_id);
        self.conflicted.remove(note_id);
        self.local_save_chain.remove(note_id);
    }

    fn clear_all(&mut self) {
        self.pending.clear();
        self.conflicted.clear();
    }
}

fn persist_shadow_to_recovery_file(shared: &SharedState) -> Result<(), String> {
    let Ok(mut shadow) = shared.unsaved_shadow.lock() else {
        return Err("Notes shadow lock poisoned".into());
    };
    if shadow.pending.is_empty()
        && shadow
            .conflicted
            .values()
            .all(|c| !c.needs_checkpoint || c.body.trim().is_empty())
    {
        return Ok(());
    }
    let path = recovery_file_path(&shared.db_path);
    let mut merged: NotesRecoveryFile = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(NotesRecoveryFile {
            version: 1,
            pending: Vec::new(),
            conflicted: Vec::new(),
        });
    merged.version = 1;

    for (note_id, pending) in &shadow.pending {
        let effective_base = match pending.base_revision.as_deref() {
            Some(req_base) => {
                if let Some((ancestors, latest)) = shadow.local_save_chain.get(note_id)
                    && ancestors.contains(req_base)
                {
                    Some(latest.clone())
                } else {
                    Some(req_base.to_string())
                }
            }
            None => None,
        };
        merged.pending.retain(|p| p.note_id != *note_id);
        merged.pending.push(RecoveredPending {
            note_id: note_id.clone(),
            body: pending.body.clone(),
            base_revision: effective_base,
        });
    }
    for (note_id, draft) in &shadow.conflicted {
        if !draft.needs_checkpoint || draft.body.trim().is_empty() {
            continue;
        }
        merged.conflicted.retain(|c| c.note_id != *note_id);
        merged.conflicted.push(RecoveredConflict {
            note_id: note_id.clone(),
            body: draft.body.clone(),
            copy_note_id: draft.copy_note_id.clone(),
            copy_base_revision: draft.copy_base_revision.clone(),
        });
    }
    write_recovery_file_atomic(&path, &merged)?;
    shadow.clear_all();
    Ok(())
}

struct SharedState {
    db_path: PathBuf,
    sync_kick: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    open_note_ids: Mutex<Vec<String>>,
    emit: Arc<dyn Fn(NotesEvent) + Send + Sync>,
    shut_down: AtomicBool,
    recovered_on_start: AtomicBool,
    /// Caller-accessible mirror of unsaved pending & conflicted drafts so even a non-cancelable
    /// OS quit (`on_app_quit` / force-quit) when the worker is blocked in a long SQLite lock can
    /// still write `.notes_recovery.json` atomically before process exit.
    unsaved_shadow: Mutex<UnsavedShadow>,
    #[cfg(test)]
    fail_db_for_test: AtomicBool,
}

impl SharedState {
    fn emit(&self, ev: NotesEvent) {
        (self.emit)(ev);
    }

    fn kick_sync(&self) {
        let cb = self.sync_kick.lock().ok().and_then(|g| g.clone());
        if let Some(f) = cb {
            f();
        }
    }

    fn current_open_ids(&self) -> Vec<String> {
        self.open_note_ids
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

/// Asynchronous Notes runtime shared by macOS Desktop and Android Fold 8.
///
/// Deliberately does NOT own a `tokio::runtime::Runtime` field: the single-threaded Tokio
/// runtime lives strictly on the dedicated `superapp-notes` OS thread so dropping the final
/// `Arc<NotesEngine>` from an Agent/Sync Tokio worker thread can never panic.
pub struct NotesEngine {
    tx: mpsc::UnboundedSender<NotesCmd>,
    shared: Arc<SharedState>,
}

impl NotesEngine {
    /// Starts the Notes engine on `db_path` (running `app_migrations('notes')` synchronously so
    /// the `notes` table exists before `SyncEngine` begins pulling).
    pub fn start(
        db_path: PathBuf,
        emit: impl Fn(NotesEvent) + Send + Sync + 'static,
    ) -> Result<Arc<Self>, NotesDbError> {
        let initial_db = NotesDb::open(&db_path)?;
        let recovered_any = replay_notes_recovery_file(&db_path, &initial_db);
        drop(initial_db);

        let shared = Arc::new(SharedState {
            db_path,
            sync_kick: Mutex::new(None),
            open_note_ids: Mutex::new(Vec::new()),
            emit: Arc::new(emit),
            shut_down: AtomicBool::new(false),
            recovered_on_start: AtomicBool::new(recovered_any),
            unsaved_shadow: Mutex::new(UnsavedShadow::default()),
            #[cfg(test)]
            fail_db_for_test: AtomicBool::new(false),
        });

        let (tx, rx) = mpsc::unbounded_channel();
        let worker_shared = Arc::clone(&shared);

        std::thread::Builder::new()
            .name("superapp-notes".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                else {
                    return;
                };
                rt.block_on(run_worker(worker_shared, rx));
            })
            .map_err(|e| NotesDbError::InvalidInput(format!("notes worker thread: {e}")))?;

        let engine = Arc::new(Self { tx, shared });
        engine.hydrate(Vec::new());
        Ok(engine)
    }

    pub fn db_path(&self) -> &Path {
        &self.shared.db_path
    }

    /// Registers a wakeup callback invoked after every committed `SyncTx` write (`SyncEngine::kick`).
    pub fn set_sync_kick(&self, kick: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut g) = self.shared.sync_kick.lock() {
            *g = Some(kick);
        }
        if self.shared.recovered_on_start.swap(false, Ordering::AcqRel) {
            self.shared.kick_sync();
        }
    }

    /// Updates the set of currently open/previewed note IDs so hydrations load their full bodies.
    pub fn set_open_note_ids(&self, ids: Vec<String>) {
        if let Ok(mut g) = self.shared.open_note_ids.lock() {
            *g = ids;
        }
    }

    pub fn hydrate(&self, open_note_ids: Vec<String>) {
        self.set_open_note_ids(open_note_ids.clone());
        let _ = self.tx.send(NotesCmd::Hydrate { open_note_ids });
    }

    pub fn create_note(&self, effect_id: u64, note_id: String, body: String) {
        if !body.trim().is_empty()
            && let Ok(mut shadow) = self.shared.unsaved_shadow.lock()
        {
            shadow.record_save_body(&note_id, body.clone(), 0, None);
        }
        if self
            .tx
            .send(NotesCmd::Create {
                effect_id,
                note_id,
                body,
            })
            .is_err()
            && effect_id > 0
        {
            self.shared.emit(NotesEvent::EffectOutcome {
                effect_id,
                ok: false,
                detail: "Notes background worker is not running".into(),
            });
        }
    }

    pub fn load_note(&self, note_id: String) {
        if self
            .tx
            .send(NotesCmd::Load {
                note_id: note_id.clone(),
            })
            .is_err()
        {
            self.shared.emit(NotesEvent::NoteLoaded {
                note_id,
                note: None,
                permanently_deleted: false,
                load_error: Some("Notes background worker is not running".into()),
                precomputed_spans: None,
            });
        }
    }

    pub fn save_body(
        &self,
        note_id: String,
        body: String,
        seq: u64,
        base_revision: Option<String>,
    ) {
        if let Ok(mut shadow) = self.shared.unsaved_shadow.lock() {
            shadow.record_save_body(&note_id, body.clone(), seq, base_revision.clone());
        }
        if self
            .tx
            .send(NotesCmd::SaveBody {
                note_id: note_id.clone(),
                body,
                seq,
                base_revision,
            })
            .is_err()
        {
            self.shared.emit(NotesEvent::SaveFailed {
                note_id,
                seq,
                error: "Notes background worker is not running".into(),
                conflict_remote: None,
            });
        }
    }

    /// Updates the worker-retained conflicted draft body as the user continues typing after a CAS
    /// conflict, superseding any older queued `SaveBody` and ensuring close / `onPause` / `Cmd+Q`
    /// always rescues the very latest keystrokes.
    pub fn update_conflict_body(&self, note_id: String, body: String, seq: u64) {
        if let Ok(mut shadow) = self.shared.unsaved_shadow.lock() {
            shadow.record_conflict(&note_id, body.clone(), seq);
        }
        let _ = self.tx.send(NotesCmd::UpdateConflict { note_id, body, seq });
    }

    /// Clears the worker-retained conflicted draft after the user explicitly chooses `Reload External`.
    pub fn discard_conflict(&self, note_id: String) {
        if let Ok(mut shadow) = self.shared.unsaved_shadow.lock() {
            shadow.clear_note(&note_id);
        }
        let _ = self.tx.send(NotesCmd::DiscardConflict { note_id });
    }

    pub fn flush_note(&self, note_id: String, on_close: bool) {
        let _ = self.tx.send(NotesCmd::FlushNote {
            note_id,
            on_close,
            reply: None,
        });
    }

    /// Async per-note flush barrier (used by `notes.permanent_delete` approval fingerprinting).
    /// Fails closed if THIS specific note has an unflushed write error OR an active unresolved
    /// conflict, without letting unrelated conflicted notes poison other notes.
    pub async fn flush_note_async(&self, note_id: String) -> Result<(), String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(NotesCmd::FlushNoteAsync {
                note_id,
                reply: reply_tx,
            })
            .is_err()
        {
            return Err("Notes worker is shut down".into());
        }
        reply_rx
            .await
            .map_err(|_| "Notes worker disconnected during note flush".to_string())?
    }

    pub fn flush_all(&self) {
        let _ = self.tx.send(NotesCmd::FlushAll {
            for_pause: false,
            reply: None,
        });
    }

    /// Blocks up to `timeout` until every queued debounced edit has committed to SQLite WAL.
    /// Returns `Err` if the worker stopped, timed out, any pending write failed, or an unresolved
    /// conflict remains unpersisted.
    pub fn flush_blocking(&self, timeout: Duration) -> Result<(), String> {
        self.flush_blocking_inner(timeout, false)
    }

    /// Blocking flush for Android `onPause`: commits all pending edits AND durably checkpoints any
    /// conflicted drafts into a single reusable conflict-copy note per conflicted note (preventing
    /// data loss if Android kills the process while avoiding duplicate copies across repeated pauses).
    pub fn flush_blocking_for_pause(&self, timeout: Duration) -> Result<(), String> {
        self.flush_blocking_inner(timeout, true)
    }

    fn flush_blocking_inner(&self, timeout: Duration, for_pause: bool) -> Result<(), String> {
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        if self
            .tx
            .send(NotesCmd::FlushAll {
                for_pause,
                reply: Some(reply_tx),
            })
            .is_err()
        {
            return Err("Notes worker is shut down".into());
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                Err("Timed out flushing pending Notes edits".into())
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                Err("Notes worker disconnected during flush".into())
            }
        }
    }

    /// Async flush barrier for Tokio callers (e.g. `AgentEngine` approval preview & `sql.query`).
    /// Returns `Err` if any pending local note write fails to commit or an unresolved conflict exists.
    pub async fn flush_async(&self) -> Result<(), String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(NotesCmd::FlushAllAsync { reply: reply_tx })
            .is_err()
        {
            return Err("Notes worker is shut down".into());
        }
        reply_rx
            .await
            .map_err(|_| "Notes worker disconnected during async flush".to_string())?
    }

    /// Flushes all pending edits and durably rescues all conflicted drafts into conflict-copy
    /// notes before terminating the worker loop. If ANY pending or conflicted edit fails to
    /// persist, OR if `timeout` elapses before the worker finishes, returns `Err` AND guarantees
    /// via a two-phase handshake that the worker + in-memory buffers STAY ALIVE so teardown can
    /// abort and subsequent edits / retries continue without data loss.
    pub fn shutdown_blocking(&self, timeout: Duration) -> Result<(), String> {
        self.shutdown_blocking_inner(timeout, false)
    }

    /// Non-cancelable teardown flush (macOS `on_app_quit` / OS logout / second-press force quit).
    /// First attempts normal SQLite flush + conflict-copy rescue; if SQLite is unavailable or
    /// locked, atomically persists all remaining unsaved/conflicted drafts to
    /// `<db_path>.notes_recovery.json` (`0600`) for automatic replay on the very next startup.
    pub fn force_shutdown_blocking(&self, timeout: Duration) -> Result<(), String> {
        self.shutdown_blocking_inner(timeout, true)
    }

    fn shutdown_blocking_inner(
        &self,
        timeout: Duration,
        force_recovery_fallback: bool,
    ) -> Result<(), String> {
        if self.shared.shut_down.load(Ordering::Acquire) {
            return Ok(());
        }
        let handshake = Arc::new(Mutex::new(ShutdownHandshake::Pending));
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        if self
            .tx
            .send(NotesCmd::Shutdown {
                handshake: Arc::clone(&handshake),
                force_recovery_fallback,
                reply: reply_tx,
            })
            .is_err()
        {
            if self.shared.shut_down.load(Ordering::Acquire) {
                return Ok(());
            }
            if force_recovery_fallback {
                return persist_shadow_to_recovery_file(self.shared.as_ref());
            }
            return Err("Notes worker is not running".into());
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                if force_recovery_fallback {
                    persist_shadow_to_recovery_file(self.shared.as_ref())
                } else {
                    Err(err)
                }
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut state) = handshake.lock() {
                    if *state == ShutdownHandshake::WorkerTerminated {
                        return Ok(());
                    }
                    *state = ShutdownHandshake::CallerTimedOut;
                }
                if force_recovery_fallback {
                    persist_shadow_to_recovery_file(self.shared.as_ref())
                } else {
                    Err("Timed out shutting down Notes worker".into())
                }
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                if self.shared.shut_down.load(Ordering::Acquire) {
                    Ok(())
                } else if force_recovery_fallback {
                    persist_shadow_to_recovery_file(self.shared.as_ref())
                } else {
                    Err("Notes worker disconnected during shutdown".into())
                }
            }
        }
    }

    pub fn trash_notes(&self, effect_id: u64, note_ids: Vec<String>) {
        if self
            .tx
            .send(NotesCmd::Trash {
                effect_id,
                note_ids,
            })
            .is_err()
            && effect_id > 0
        {
            self.shared.emit(NotesEvent::EffectOutcome {
                effect_id,
                ok: false,
                detail: "Notes background worker is not running".into(),
            });
        }
    }

    pub fn restore_notes(&self, effect_id: u64, note_ids: Vec<String>) {
        if self
            .tx
            .send(NotesCmd::Restore {
                effect_id,
                note_ids,
            })
            .is_err()
            && effect_id > 0
        {
            self.shared.emit(NotesEvent::EffectOutcome {
                effect_id,
                ok: false,
                detail: "Notes background worker is not running".into(),
            });
        }
    }

    pub fn permanent_delete_notes(&self, effect_id: u64, note_ids: Vec<String>) {
        if self
            .tx
            .send(NotesCmd::PermanentDelete {
                effect_id,
                note_ids,
            })
            .is_err()
            && effect_id > 0
        {
            self.shared.emit(NotesEvent::EffectOutcome {
                effect_id,
                ok: false,
                detail: "Notes background worker is not running".into(),
            });
        }
    }

    pub fn empty_trash(&self, effect_id: u64, note_ids: Vec<String>) {
        if self
            .tx
            .send(NotesCmd::EmptyTrash {
                effect_id,
                note_ids,
            })
            .is_err()
            && effect_id > 0
        {
            self.shared.emit(NotesEvent::EffectOutcome {
                effect_id,
                ok: false,
                detail: "Notes background worker is not running".into(),
            });
        }
    }

    pub fn search(&self, scope: NotesScope, query: String, request_id: u64) {
        let _ = self.tx.send(NotesCmd::Search {
            scope,
            query,
            request_id,
        });
    }

    /// Invoked by host shell on `SyncEvent::RemoteApplied`.
    pub fn notify_external_db_change(&self, touched_tables: HashSet<String>) {
        if !touched_tables.contains("notes") {
            return;
        }
        let open_note_ids = self.shared.current_open_ids();
        let _ = self.tx.send(NotesCmd::ExternalDbChanged { open_note_ids });
    }

    /// FIFO barrier: flushes all queued debounced edits and prior write commands before invoking
    /// `on_done` with the flush `Result<(), String>`.
    pub fn after_local_writes(&self, on_done: impl FnOnce(Result<(), String>) + Send + 'static) {
        let cb = FenceCallback::new(on_done);
        let _ = self.tx.send(NotesCmd::LocalWriteFence { on_done: cb });
    }

    /// Convenience wrapper accepting raw JSON string input (for host shells without `serde_json`).
    pub async fn execute_agent_tool_json(
        &self,
        action_name: String,
        input_json: &str,
        expected_delete_revision: Option<String>,
    ) -> NotesToolOutcome {
        let parsed: Value = serde_json::from_str(input_json).unwrap_or(Value::Null);
        self.execute_agent_tool(action_name, parsed, expected_delete_revision)
            .await
    }

    /// Blocking wrapper for non-Tokio background threads (e.g. Android JNI Custom Panel calls).
    pub fn execute_agent_tool_json_blocking(
        &self,
        action_name: String,
        input_json: &str,
        expected_delete_revision: Option<String>,
    ) -> NotesToolOutcome {
        let parsed: Value = serde_json::from_str(input_json).unwrap_or(Value::Null);
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(NotesCmd::ExecuteAgentTool {
                action_name: action_name.clone(),
                input: parsed,
                expected_delete_revision,
                reply: reply_tx,
            })
            .is_err()
        {
            return NotesToolOutcome {
                ok: false,
                output_json: serde_json::json!({ "error": "NotesEngine is shut down" }).to_string(),
                summary_label: format!("{action_name} failed"),
                mutated_note_id: None,
                permanently_deleted: false,
            };
        }
        reply_rx.blocking_recv().unwrap_or_else(|_| NotesToolOutcome {
            ok: false,
            output_json: serde_json::json!({ "error": "NotesEngine dropped tool reply" })
                .to_string(),
            summary_label: format!("{action_name} failed"),
            mutated_note_id: None,
            permanently_deleted: false,
        })
    }

    /// Executes an Agent `notes.*` action through the Notes worker so pending editor typing is
    /// flushed before reading/CAS-checking, and open editors + `SyncEngine` update immediately!
    pub async fn execute_agent_tool(
        &self,
        action_name: String,
        input: Value,
        expected_delete_revision: Option<String>,
    ) -> NotesToolOutcome {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(NotesCmd::ExecuteAgentTool {
                action_name: action_name.clone(),
                input,
                expected_delete_revision,
                reply: reply_tx,
            })
            .is_err()
        {
            return NotesToolOutcome {
                ok: false,
                output_json: serde_json::json!({ "error": "NotesEngine is shut down" }).to_string(),
                summary_label: format!("{action_name} failed"),
                mutated_note_id: None,
                permanently_deleted: false,
            };
        }
        reply_rx.await.unwrap_or_else(|_| NotesToolOutcome {
            ok: false,
            output_json: serde_json::json!({ "error": "NotesEngine dropped tool reply" })
                .to_string(),
            summary_label: format!("{action_name} failed"),
            mutated_note_id: None,
            permanently_deleted: false,
        })
    }
}

struct ConflictedDraft {
    body: String,
    /// Monotonic edit sequence number (`seq`) matching `NotesSaveBody`/`NotesUpdateConflict` so an
    /// older queued `SaveBody` that later fails CAS can NEVER overwrite newer post-conflict text.
    seq: u64,
    /// If already checkpointed to a conflict-copy note during an earlier `onPause`, stores its
    /// note ID and committed revision so subsequent pauses update that SAME copy via CAS (and
    /// create a fresh recovery copy instead of clobbering if the user/remote edited that copy).
    copy_note_id: Option<String>,
    copy_base_revision: Option<String>,
    /// True whenever `body` has local changes not yet written to `copy_note_id`.
    needs_checkpoint: bool,
}

struct WorkerState {
    db: Option<NotesDb>,
    pending_saves: HashMap<String, PendingSave>,
    /// Tracks note IDs minted locally whose `NotesCmd::Create` failed transiently (SQL/Storage) so
    /// subsequent retries or `SaveBody` `NotFound` errors transparently create the row via
    /// `create_note_with_id` once SQLite reconnects.
    failed_creates: HashSet<String>,
    /// Retains conflicted local buffers (`note_id -> ConflictedDraft`) from initial `StaleRevision`
    /// through any subsequent typing until explicitly resolved (`Overwrite Remote` / `Reload External`)
    /// or durably rescued into a conflict-copy note on close / `onPause` / `Shutdown`.
    conflicted_saves: HashMap<String, ConflictedDraft>,
    /// Tracks chains of locally committed revisions `(ancestor_revs, latest_rev)` per `note_id`
    /// so back-to-back keystrokes that leave the UI before the prior `Saved` event arrives still
    /// chain cleanly, while any external Agent or Sync revision change breaks CAS and prevents
    /// silent overwrite.
    local_save_chain: HashMap<String, (HashSet<String>, String)>,
    /// Tracks the last `(revision, trashed_ms, permanently_deleted)` observed/emitted for each
    /// open `note_id` so `ExternalDbChanged` only emits `ExternalNoteUpdated` when a note truly
    /// changed externally.
    last_emitted_state: HashMap<String, (String, Option<i64>, bool)>,
}

impl WorkerState {
    fn new(db_path: &Path) -> Self {
        Self {
            db: NotesDb::open(db_path).ok(),
            pending_saves: HashMap::new(),
            failed_creates: HashSet::new(),
            conflicted_saves: HashMap::new(),
            local_save_chain: HashMap::new(),
            last_emitted_state: HashMap::new(),
        }
    }

    fn db_mut(&mut self, shared: &SharedState) -> Result<&NotesDb, NotesDbError> {
        #[cfg(test)]
        if shared.fail_db_for_test.load(Ordering::Acquire) {
            return Err(NotesDbError::Sql(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("simulated SQLite failure for test".into()),
            )));
        }
        if self.db.is_none() {
            self.db = Some(NotesDb::open(&shared.db_path)?);
        }
        Ok(self.db.as_ref().expect("db just initialized"))
    }

    fn reset_db(&mut self) {
        self.db = None;
    }

    fn record_observed(&mut self, note_id: &str, note: Option<&NoteRecord>, perm_del: bool) {
        let state = match note {
            Some(n) => (n.revision.clone(), n.trashed_ms, false),
            None => (String::new(), None, perm_del),
        };
        self.last_emitted_state.insert(note_id.to_string(), state);
    }

    fn record_conflict(&mut self, note_id: &str, body: String, seq: u64) {
        self.conflicted_saves
            .entry(note_id.to_string())
            .and_modify(|c| {
                if seq < c.seq {
                    return;
                }
                c.seq = seq;
                if c.body != body {
                    c.body = body.clone();
                    c.needs_checkpoint = true;
                }
            })
            .or_insert_with(|| ConflictedDraft {
                body,
                seq,
                copy_note_id: None,
                copy_base_revision: None,
                needs_checkpoint: true,
            });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlushMode {
    Scheduled,
    Explicit,
    Close,
    Pause,
    Shutdown { fast_fail_on_db_err: bool },
}

enum SingleFlushResult {
    Clean,
    Conflict(String),
    Failed(String),
}

async fn run_worker(shared: Arc<SharedState>, mut rx: mpsc::UnboundedReceiver<NotesCmd>) {
    let mut ws = WorkerState::new(&shared.db_path);
    let mut trash_expiry_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    loop {
        let next_deadline = ws
            .pending_saves
            .values()
            .filter(|p| p.attempts < AUTOSAVE_MAX_AUTO_RETRIES)
            .map(PendingSave::deadline)
            .min();

        let cmd = match next_deadline {
            Some(deadline) => {
                let now = Instant::now();
                if deadline <= now {
                    let _ = flush_due_saves(&shared, &mut ws, FlushMode::Scheduled);
                    continue;
                }
                let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
                tokio::pin!(sleep);
                tokio::select! {
                    biased;
                    maybe_cmd = rx.recv() => match maybe_cmd {
                        Some(c) => c,
                        None => break,
                    },
                    _ = &mut sleep => {
                        let _ = flush_due_saves(&shared, &mut ws, FlushMode::Scheduled);
                        continue;
                    }
                }
            }
            None => match rx.recv().await {
                Some(c) => c,
                None => break,
            },
        };

        match cmd {
            NotesCmd::Hydrate { open_note_ids } => {
                if let Ok(db) = ws.db_mut(shared.as_ref())
                    && let Ok(hyd) = db.hydrate(&open_note_ids)
                {
                    let observed: Vec<(String, NoteRecord)> = hyd
                        .loaded_notes
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    for (id, rec) in &observed {
                        ws.record_observed(id, Some(rec), false);
                    }
                    shared.emit(NotesEvent::Hydrated(hyd));
                }
            }
            NotesCmd::Create {
                effect_id,
                note_id,
                body,
            } => {
                let res = ws
                    .db_mut(shared.as_ref())
                    .and_then(|db| db.create_note_with_id(&note_id, &body));
                match res {
                    Ok(note) => {
                        ws.failed_creates.remove(&note.id);
                        ws.record_observed(&note.id, Some(&note), false);
                        if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                            shadow.mark_saved(&note.id, 0, None, None, &note.revision);
                        }
                        shared.kick_sync();
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                detail: format!("Created note “{}”", note.title),
                            });
                        }
                        shared.emit(NotesEvent::Created { note });
                        emit_hydrated(&shared, &mut ws);
                    }
                    Err(e) => {
                        let retryable = matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_));
                        if retryable {
                            ws.reset_db();
                            ws.failed_creates.insert(note_id.clone());
                            if !body.trim().is_empty() && !ws.pending_saves.contains_key(&note_id) {
                                let now = Instant::now();
                                ws.pending_saves.insert(
                                    note_id.clone(),
                                    PendingSave {
                                        body: body.clone(),
                                        seq: 0,
                                        base_revision: None,
                                        first_dirty_at: now,
                                        last_edit_at: now,
                                        retry_after: Some(now + AUTOSAVE_RETRY_BACKOFF),
                                        attempts: 1,
                                    },
                                );
                            }
                        } else if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                            shadow.clear_note(&note_id);
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                detail: e.to_string(),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                }
            }
            NotesCmd::Load { note_id } => {
                let _ = flush_single_save(&shared, &mut ws, &note_id, FlushMode::Explicit);
                match ws.db_mut(shared.as_ref()) {
                    Ok(db) => match db.get_live_note(&note_id) {
                        Ok(Some(note)) => {
                            let precomputed_spans = maybe_precompute_spans(&note.body);
                            ws.record_observed(&note_id, Some(&note), false);
                            shared.emit(NotesEvent::NoteLoaded {
                                note_id,
                                note: Some(note),
                                permanently_deleted: false,
                                load_error: None,
                                precomputed_spans,
                            });
                        }
                        Ok(None) => match db.is_permanently_deleted(&note_id) {
                            Ok(perm_del) => {
                                ws.record_observed(&note_id, None, perm_del);
                                shared.emit(NotesEvent::NoteLoaded {
                                    note_id,
                                    note: None,
                                    permanently_deleted: perm_del,
                                    load_error: None,
                                    precomputed_spans: None,
                                });
                            }
                            Err(e) => {
                                ws.reset_db();
                                shared.emit(NotesEvent::NoteLoaded {
                                    note_id,
                                    note: None,
                                    permanently_deleted: false,
                                    load_error: Some(e.to_string()),
                                    precomputed_spans: None,
                                });
                            }
                        },
                        Err(e) => {
                            ws.reset_db();
                            shared.emit(NotesEvent::NoteLoaded {
                                note_id,
                                note: None,
                                permanently_deleted: false,
                                load_error: Some(e.to_string()),
                                precomputed_spans: None,
                            });
                        }
                    },
                    Err(e) => {
                        ws.reset_db();
                        shared.emit(NotesEvent::NoteLoaded {
                            note_id,
                            note: None,
                            permanently_deleted: false,
                            load_error: Some(e.to_string()),
                            precomputed_spans: None,
                        });
                    }
                }
            }
            NotesCmd::SaveBody {
                note_id,
                body,
                seq,
                base_revision,
            } => {
                // Ignore stale SaveBody older than an already-retained post-conflict edit.
                if ws
                    .conflicted_saves
                    .get(&note_id)
                    .is_some_and(|c| seq < c.seq)
                {
                    continue;
                }
                let now = Instant::now();
                let resolving_conflict = ws.conflicted_saves.contains_key(&note_id);
                ws.pending_saves
                    .entry(note_id)
                    .and_modify(|p| {
                        if seq >= p.seq {
                            p.body = body.clone();
                            p.seq = seq;
                            // Preserve the initial committed `base_revision` of an uncommitted
                            // typing burst UNLESS we are explicitly rebasing to resolve a conflict.
                            if (p.base_revision.is_none() || resolving_conflict)
                                && base_revision.is_some()
                            {
                                p.base_revision = base_revision.clone();
                            }
                            p.last_edit_at = now;
                            p.retry_after = None;
                            p.attempts = 0;
                        }
                    })
                    .or_insert_with(|| PendingSave {
                        body,
                        seq,
                        base_revision,
                        first_dirty_at: now,
                        last_edit_at: now,
                        retry_after: None,
                        attempts: 0,
                    });
            }
            NotesCmd::UpdateConflict { note_id, body, seq } => {
                // Supersede any older queued SaveBody so a delayed pre-banner keystroke failing
                // CAS can NEVER overwrite newer post-conflict text.
                if ws
                    .pending_saves
                    .get(&note_id)
                    .is_some_and(|p| p.seq <= seq)
                {
                    ws.pending_saves.remove(&note_id);
                }
                ws.record_conflict(&note_id, body, seq);
            }
            NotesCmd::DiscardConflict { note_id } => {
                ws.conflicted_saves.remove(&note_id);
                ws.pending_saves.remove(&note_id);
            }
            NotesCmd::FlushNote {
                note_id,
                on_close,
                reply,
            } => {
                let mode = if on_close {
                    FlushMode::Close
                } else {
                    FlushMode::Explicit
                };
                let single_res = flush_single_save(&shared, &mut ws, &note_id, mode);
                let mut res = match single_res {
                    SingleFlushResult::Clean => Ok(()),
                    SingleFlushResult::Conflict(e) | SingleFlushResult::Failed(e) => Err(e),
                };
                if on_close {
                    // Rescue any conflicted draft (whether discovered just now OR earlier) into a
                    // durable conflict-copy note before closing!
                    let rescue_res = rescue_conflict_copy(&shared, &mut ws, &note_id, true, true);
                    match (res.is_ok(), rescue_res) {
                        (_, Ok(())) if !ws.pending_saves.contains_key(&note_id) => {
                            res = Ok(());
                        }
                        (true, Err(e)) => {
                            res = Err(e);
                        }
                        _ => {}
                    }
                }
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            NotesCmd::FlushNoteAsync { note_id, reply } => {
                let res = match flush_single_save(&shared, &mut ws, &note_id, FlushMode::Explicit) {
                    SingleFlushResult::Clean => Ok(()),
                    SingleFlushResult::Conflict(e) | SingleFlushResult::Failed(e) => Err(e),
                };
                let _ = reply.send(res);
            }
            NotesCmd::FlushAll { for_pause, reply } => {
                let mode = if for_pause {
                    FlushMode::Pause
                } else {
                    FlushMode::Explicit
                };
                let res = flush_due_saves(&shared, &mut ws, mode);
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            NotesCmd::FlushAllAsync { reply } => {
                let res = flush_due_saves(&shared, &mut ws, FlushMode::Explicit);
                let _ = reply.send(res);
            }
            NotesCmd::Trash {
                effect_id,
                note_ids,
            } => {
                for id in &note_ids {
                    let _ = flush_single_save(&shared, &mut ws, id, FlushMode::Close);
                    let _ = rescue_conflict_copy(&shared, &mut ws, id, true, true);
                }
                let res = ws
                    .db_mut(shared.as_ref())
                    .and_then(|db| db.trash_notes(&note_ids));
                match res {
                    Ok(trashed) => {
                        if !trashed.is_empty() {
                            shared.kick_sync();
                            let expiry_shared = Arc::clone(&shared);
                            let expiry_ids = trashed.clone();
                            trash_expiry_tasks.retain(|h| !h.is_finished());
                            trash_expiry_tasks.push(tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(
                                    NOTES_TRASH_UNDO_ALERT_MS,
                                ))
                                .await;
                                expiry_shared.emit(NotesEvent::TrashUndoExpired {
                                    note_ids: expiry_ids,
                                });
                            }));
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                detail: format!("Moved {} note(s) to Trash", trashed.len()),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                    Err(e) => {
                        if matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_)) {
                            ws.reset_db();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                detail: e.to_string(),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                }
            }
            NotesCmd::Restore {
                effect_id,
                note_ids,
            } => {
                let res = ws
                    .db_mut(shared.as_ref())
                    .and_then(|db| db.restore_notes(&note_ids));
                match res {
                    Ok(restored) => {
                        if !restored.is_empty() {
                            shared.kick_sync();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                detail: format!("Restored {} note(s)", restored.len()),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                    Err(e) => {
                        if matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_)) {
                            ws.reset_db();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                detail: e.to_string(),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                }
            }
            NotesCmd::PermanentDelete {
                effect_id,
                note_ids,
            } => {
                let res = ws
                    .db_mut(shared.as_ref())
                    .and_then(|db| db.permanent_delete_notes(&note_ids, None, true));
                match res {
                    Ok(deleted) => {
                        for id in &deleted {
                            ws.pending_saves.remove(id);
                            ws.conflicted_saves.remove(id);
                            ws.local_save_chain.remove(id);
                            ws.record_observed(id, None, true);
                            if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                                shadow.clear_note(id);
                            }
                        }
                        if !deleted.is_empty() {
                            shared.kick_sync();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                detail: format!("Deleted {} note(s) forever", deleted.len()),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                    Err(e) => {
                        if matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_)) {
                            ws.reset_db();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                detail: e.to_string(),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                }
            }
            NotesCmd::EmptyTrash {
                effect_id,
                note_ids,
            } => {
                let res = if note_ids.is_empty() {
                    Ok(Vec::new())
                } else {
                    ws.db_mut(shared.as_ref())
                        .and_then(|db| db.empty_trash(Some(note_ids.as_slice())))
                };
                match res {
                    Ok(deleted) => {
                        for id in &deleted {
                            ws.pending_saves.remove(id);
                            ws.conflicted_saves.remove(id);
                            ws.local_save_chain.remove(id);
                            ws.record_observed(id, None, true);
                            if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                                shadow.clear_note(id);
                            }
                        }
                        if !deleted.is_empty() {
                            shared.kick_sync();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: true,
                                detail: format!("Emptied Trash ({} note(s))", deleted.len()),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                    Err(e) => {
                        if matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_)) {
                            ws.reset_db();
                        }
                        if effect_id > 0 {
                            shared.emit(NotesEvent::EffectOutcome {
                                effect_id,
                                ok: false,
                                detail: e.to_string(),
                            });
                        }
                        emit_hydrated(&shared, &mut ws);
                    }
                }
            }
            NotesCmd::Search {
                scope,
                query,
                request_id,
            } => {
                let _ = flush_due_saves(&shared, &mut ws, FlushMode::Explicit);
                if let Ok(db) = ws.db_mut(shared.as_ref())
                    && let Ok(matching_ids) = db.search_notes(scope, &query)
                {
                    shared.emit(NotesEvent::SearchResults {
                        scope,
                        query,
                        request_id,
                        matching_ids,
                    });
                }
            }
            NotesCmd::ExternalDbChanged { open_note_ids } => {
                // Scan the UNION of pending_saves AND conflicted_saves so a remote permanent
                // tombstone ALWAYS drops retained conflict buffers and can never resurrect deleted
                // content into a fresh synced recovery copy.
                let tracked_ids: HashSet<String> = ws
                    .pending_saves
                    .keys()
                    .chain(ws.conflicted_saves.keys())
                    .cloned()
                    .collect();
                let chain_snapshot: Vec<(String, String)> = ws
                    .local_save_chain
                    .iter()
                    .map(|(k, (_, latest))| (k.clone(), latest.clone()))
                    .collect();
                let mut tombstoned = Vec::new();
                let mut chain_stale = Vec::new();
                if let Ok(db) = ws.db_mut(shared.as_ref()) {
                    let _ = db.rebuild_dirty_fts();
                    for id in &tracked_ids {
                        if db.is_permanently_deleted(id).unwrap_or(false) {
                            tombstoned.push(id.clone());
                        }
                    }
                    for (id, latest) in &chain_snapshot {
                        let live_rev = db
                            .get_live_note(id)
                            .ok()
                            .flatten()
                            .map(|n| n.revision);
                        if live_rev.as_deref() != Some(latest.as_str()) {
                            chain_stale.push(id.clone());
                        }
                    }
                }
                for id in tombstoned {
                    ws.pending_saves.remove(&id);
                    ws.conflicted_saves.remove(&id);
                    ws.local_save_chain.remove(&id);
                    if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                        shadow.clear_note(&id);
                    }
                }
                for id in chain_stale {
                    ws.local_save_chain.remove(&id);
                    if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                        shadow.local_save_chain.remove(&id);
                    }
                }
                for id in &open_note_ids {
                    if ws.pending_saves.contains_key(id) {
                        let _ = flush_single_save(&shared, &mut ws, id, FlushMode::Explicit);
                    }
                }
                let prev_emitted_snapshot = ws.last_emitted_state.clone();
                let mut external_updates = Vec::new();
                let mut hyd_out = None;
                if let Ok(db) = ws.db_mut(shared.as_ref()) {
                    for id in &open_note_ids {
                        let note = db.get_live_note(id).ok().flatten();
                        let perm_del =
                            note.is_none() && db.is_permanently_deleted(id).unwrap_or(false);
                        let cur_state = match &note {
                            Some(n) => (n.revision.clone(), n.trashed_ms, false),
                            None => (String::new(), None, perm_del),
                        };
                        let prev_state = prev_emitted_snapshot.get(id);
                        if prev_state != Some(&cur_state) {
                            let precomputed_spans =
                                note.as_ref().and_then(|n| maybe_precompute_spans(&n.body));
                            external_updates.push((
                                id.clone(),
                                note,
                                perm_del,
                                cur_state,
                                precomputed_spans,
                            ));
                        }
                    }
                    if let Ok(hyd) = db.hydrate(&open_note_ids) {
                        hyd_out = Some(hyd);
                    }
                }
                for (id, note, perm_del, cur_state, precomputed_spans) in external_updates {
                    ws.last_emitted_state.insert(id.clone(), cur_state);
                    shared.emit(NotesEvent::ExternalNoteUpdated {
                        note_id: id,
                        note,
                        permanently_deleted: perm_del,
                        precomputed_spans,
                    });
                }
                if let Some(hyd) = hyd_out {
                    shared.emit(NotesEvent::Hydrated(hyd));
                }
            }
            NotesCmd::ExecuteAgentTool {
                action_name,
                input,
                expected_delete_revision,
                reply,
            } => {
                if let Some(id) = input.get("id").and_then(Value::as_str).map(str::trim)
                    && !id.is_empty()
                {
                    match flush_single_save(&shared, &mut ws, id, FlushMode::Explicit) {
                        SingleFlushResult::Clean => {}
                        SingleFlushResult::Conflict(flush_err)
                        | SingleFlushResult::Failed(flush_err) => {
                            let _ = reply.send(NotesToolOutcome {
                                ok: false,
                                output_json: serde_json::json!({
                                    "error": format!("Cannot execute {action_name}: pending local edits failed to flush ({flush_err})")
                                })
                                .to_string(),
                                summary_label: format!("{action_name} blocked by unflushed local edits"),
                                mutated_note_id: None,
                                permanently_deleted: false,
                            });
                            continue;
                        }
                    }
                }
                let outcome = match ws.db_mut(shared.as_ref()) {
                    Ok(db) => execute_notes_tool_with_db(
                        db,
                        &action_name,
                        &input,
                        expected_delete_revision.as_deref(),
                    ),
                    Err(e) => NotesToolOutcome {
                        ok: false,
                        output_json: serde_json::json!({ "error": e.to_string() }).to_string(),
                        summary_label: format!("{action_name} failed"),
                        mutated_note_id: None,
                        permanently_deleted: false,
                    },
                };
                if outcome.ok
                    && let Some(ref mutated_id) = outcome.mutated_note_id
                {
                    ws.local_save_chain.remove(mutated_id);
                    if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                        shadow.local_save_chain.remove(mutated_id);
                        if outcome.permanently_deleted {
                            shadow.clear_note(mutated_id);
                        }
                    }
                    if outcome.permanently_deleted {
                        ws.pending_saves.remove(mutated_id);
                        ws.conflicted_saves.remove(mutated_id);
                    }
                    shared.kick_sync();
                    let loaded_note = ws
                        .db_mut(shared.as_ref())
                        .ok()
                        .and_then(|db| db.get_live_note(mutated_id).ok().flatten());
                    let precomputed_spans = loaded_note
                        .as_ref()
                        .and_then(|n| maybe_precompute_spans(&n.body));
                    ws.record_observed(mutated_id, loaded_note.as_ref(), outcome.permanently_deleted);
                    shared.emit(NotesEvent::ExternalNoteUpdated {
                        note_id: mutated_id.clone(),
                        note: loaded_note,
                        permanently_deleted: outcome.permanently_deleted,
                        precomputed_spans,
                    });
                    emit_hydrated(&shared, &mut ws);
                }
                let _ = reply.send(outcome);
            }
            NotesCmd::LocalWriteFence { on_done } => {
                let res = flush_due_saves(&shared, &mut ws, FlushMode::Explicit);
                on_done.run(res);
            }
            NotesCmd::Shutdown {
                handshake,
                force_recovery_fallback,
                reply,
            } => {
                let res = flush_due_saves(
                    &shared,
                    &mut ws,
                    FlushMode::Shutdown {
                        fast_fail_on_db_err: force_recovery_fallback,
                    },
                );
                let shadow_still_unsaved = shared
                    .unsaved_shadow
                    .lock()
                    .map(|s| s.has_unsaved())
                    .unwrap_or(false);
                let mut still_unsaved = !ws.pending_saves.is_empty()
                    || !ws.conflicted_saves.is_empty()
                    || shadow_still_unsaved;
                let mut final_err = if res.is_err() || still_unsaved {
                    Some(res.err().unwrap_or_else(|| {
                        "Unsaved or conflicted note edits could not be persisted".into()
                    }))
                } else {
                    None
                };

                if final_err.is_some() && force_recovery_fallback {
                    match persist_unsaved_to_recovery_file(shared.as_ref(), &mut ws) {
                        Ok(()) => {
                            still_unsaved = false;
                            final_err = None;
                        }
                        Err(fallback_err) => {
                            let orig = final_err.take().unwrap_or_default();
                            final_err = Some(format!("{orig}; fallback failed: {fallback_err}"));
                        }
                    }
                }

                if let Some(err_msg) = final_err {
                    // NEVER tear down and drop unsaved/unrescued buffers on SQL/disk failure:
                    // keep the worker alive for retries and tell the host to cancel quit!
                    let _ = still_unsaved;
                    let _ = reply.send(Err(err_msg));
                    continue;
                }

                // Race-free handshake: ONLY terminate the worker if the waiting caller has NOT
                // already timed out and cancelled quit!
                let caller_timed_out = if let Ok(mut state) = handshake.lock() {
                    if *state == ShutdownHandshake::CallerTimedOut {
                        true
                    } else {
                        *state = ShutdownHandshake::WorkerTerminated;
                        false
                    }
                } else {
                    false
                };
                if caller_timed_out {
                    continue;
                }

                shared.shut_down.store(true, Ordering::Release);
                for h in trash_expiry_tasks.drain(..) {
                    h.abort();
                }
                let _ = reply.send(Ok(()));
                break;
            }
        }
    }

    // Final safety flush if channel closed unexpectedly; write emergency recovery journal if DB fails.
    let shadow_unsaved = shared
        .unsaved_shadow
        .lock()
        .map(|s| s.has_unsaved())
        .unwrap_or(false);
    if flush_due_saves(
        &shared,
        &mut ws,
        FlushMode::Shutdown {
            fast_fail_on_db_err: true,
        },
    )
    .is_err()
        || !ws.pending_saves.is_empty()
        || !ws.conflicted_saves.is_empty()
        || shadow_unsaved
    {
        let _ = persist_unsaved_to_recovery_file(shared.as_ref(), &mut ws);
    }
}

/// Persists a retained conflicted draft for `note_id` into a durable conflict-copy note in SQLite.
/// - Checks `is_permanently_deleted(note_id)` first so a remote permanent tombstone can NEVER be
///   resurrected into a fresh synced recovery copy (even across a race before `ExternalDbChanged`).
/// - On `remove_after_rescue == true` (close / shutdown / trash): removes from `conflicted_saves`
///   ONLY after SQLite commit succeeds.
/// - On `remove_after_rescue == false` (Android `onPause`): checkpoints into a single reusable
///   `copy_note_id` using transactional CAS on `copy_base_revision` — updating in place when
///   unchanged, or creating a fresh recovery copy (preserving user/remote edits) on `StaleRevision`.
fn rescue_conflict_copy(
    shared: &Arc<SharedState>,
    ws: &mut WorkerState,
    note_id: &str,
    remove_after_rescue: bool,
    allow_retry: bool,
) -> Result<(), String> {
    let Some(entry) = ws.conflicted_saves.get(note_id) else {
        return Ok(());
    };
    if entry.body.trim().is_empty() {
        let seq = entry.seq;
        if remove_after_rescue {
            ws.conflicted_saves.remove(note_id);
            if let Ok(mut shadow) = shared.unsaved_shadow.lock()
                && shadow.conflicted.get(note_id).is_some_and(|c| c.seq <= seq)
            {
                shadow.conflicted.remove(note_id);
            }
        }
        return Ok(());
    }
    if !entry.needs_checkpoint {
        let seq = entry.seq;
        if remove_after_rescue {
            ws.conflicted_saves.remove(note_id);
            if let Ok(mut shadow) = shared.unsaved_shadow.lock()
                && shadow.conflicted.get(note_id).is_some_and(|c| c.seq <= seq)
            {
                shadow.conflicted.remove(note_id);
            }
        }
        return Ok(());
    }

    let copy_body = make_conflict_copy_body(&entry.body);
    let rescued_seq = entry.seq;
    let existing_copy_id = entry.copy_note_id.clone();
    let existing_copy_base_rev = entry.copy_base_revision.clone();

    let attempt_write = |ws: &mut WorkerState| -> Result<Option<NoteRecord>, NotesDbError> {
        let db = ws.db_mut(shared.as_ref())?;
        // Single-transaction atomic tombstone validation + active-copy CAS or fresh copy create!
        db.rescue_conflict_copy_atomic(
            note_id,
            &copy_body,
            existing_copy_id.as_deref(),
            existing_copy_base_rev.as_deref(),
        )
    };

    let mut res = attempt_write(ws);
    if allow_retry && matches!(res, Err(NotesDbError::Sql(_) | NotesDbError::Storage(_))) {
        ws.reset_db();
        res = attempt_write(ws);
    }

    match res {
        Ok(None) => {
            // Source note was permanently tombstoned: drop local conflict buffer without resurrecting.
            ws.conflicted_saves.remove(note_id);
            ws.pending_saves.remove(note_id);
            ws.local_save_chain.remove(note_id);
            if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                shadow.clear_note(note_id);
            }
            ws.record_observed(note_id, None, true);
            shared.emit(NotesEvent::ExternalNoteUpdated {
                note_id: note_id.to_string(),
                note: None,
                permanently_deleted: true,
                precomputed_spans: None,
            });
            emit_hydrated(shared, ws);
            Ok(())
        }
        Ok(Some(saved_copy)) => {
            shared.kick_sync();
            if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                shadow.mark_conflict_rescued(
                    note_id,
                    rescued_seq,
                    remove_after_rescue,
                    saved_copy.id.clone(),
                    saved_copy.revision.clone(),
                );
            }
            if remove_after_rescue {
                ws.conflicted_saves.remove(note_id);
            } else if let Some(c) = ws.conflicted_saves.get_mut(note_id) {
                c.copy_note_id = Some(saved_copy.id);
                c.copy_base_revision = Some(saved_copy.revision);
                c.needs_checkpoint = false;
            }
            emit_hydrated(shared, ws);
            Ok(())
        }
        Err(e) => {
            if matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_)) {
                ws.reset_db();
            }
            Err(format!("Failed to persist conflict copy: {e}"))
        }
    }
}

fn flush_due_saves(
    shared: &Arc<SharedState>,
    ws: &mut WorkerState,
    mode: FlushMode,
) -> Result<(), String> {
    let force_all = mode != FlushMode::Scheduled;
    let fast_fail_on_db_err = matches!(
        mode,
        FlushMode::Shutdown {
            fast_fail_on_db_err: true
        }
    );
    let now = Instant::now();
    let due_ids: Vec<String> = ws
        .pending_saves
        .iter()
        .filter(|(_, p)| {
            if force_all {
                true
            } else {
                p.attempts < AUTOSAVE_MAX_AUTO_RETRIES && p.deadline() <= now
            }
        })
        .map(|(k, _)| k.clone())
        .collect();

    let mut first_hard_err: Option<String> = None;
    for id in due_ids {
        match flush_single_save(shared, ws, &id, mode) {
            SingleFlushResult::Clean | SingleFlushResult::Conflict(_) => {}
            SingleFlushResult::Failed(e) => {
                if first_hard_err.is_none() {
                    first_hard_err = Some(e);
                }
                if fast_fail_on_db_err {
                    // SQLite is unavailable/locked during non-cancelable shutdown: bail out
                    // immediately instead of burning busy_timeout per remaining note so the
                    // emergency recovery journal captures all remaining drafts promptly!
                    return Err(first_hard_err.unwrap_or_else(|| "SQLite unavailable".into()));
                }
            }
        }
    }

    match mode {
        FlushMode::Shutdown { .. } | FlushMode::Close | FlushMode::Pause => {
            let remove_after = mode != FlushMode::Pause;
            let conflicted_ids: Vec<String> = ws.conflicted_saves.keys().cloned().collect();
            let mut rescue_err: Option<String> = None;
            for id in conflicted_ids {
                if let Err(e) =
                    rescue_conflict_copy(shared, ws, &id, remove_after, !fast_fail_on_db_err)
                {
                    if rescue_err.is_none() {
                        rescue_err = Some(e);
                    }
                    if fast_fail_on_db_err {
                        return Err(rescue_err.unwrap_or_else(|| "SQLite unavailable".into()));
                    }
                }
            }
            if let Some(e) = rescue_err {
                return Err(e);
            }
            if ws.pending_saves.is_empty() {
                if remove_after && !ws.conflicted_saves.is_empty() {
                    return Err("Conflicted edits remain unrescued".into());
                }
                return Ok(());
            }
            Err(first_hard_err
                .unwrap_or_else(|| "Pending note edits could not be persisted".into()))
        }
        // In Explicit mode (global fences, sql.query, Custom Panel superapp.sql, unrelated
        // approval previews), fail ONLY on real pending-write persistence errors — NEVER let an
        // unresolved UI conflict banner in one note poison unrelated app-wide queries or falsely
        // report already-committed agent/custom-panel actions as failed!
        FlushMode::Explicit | FlushMode::Scheduled => match first_hard_err {
            Some(e) => Err(e),
            None => Ok(()),
        },
    }
}

fn flush_single_save(
    shared: &Arc<SharedState>,
    ws: &mut WorkerState,
    note_id: &str,
    mode: FlushMode,
) -> SingleFlushResult {
    let Some(mut pending) = ws.pending_saves.remove(note_id) else {
        if mode == FlushMode::Explicit && ws.conflicted_saves.contains_key(note_id) {
            return SingleFlushResult::Conflict("Note has unresolved conflicting local edits".into());
        }
        return SingleFlushResult::Clean;
    };

    let effective_base: Option<String> = match pending.base_revision.as_deref() {
        Some(req_base) => {
            if let Some((ancestors, latest)) = ws.local_save_chain.get(note_id)
                && ancestors.contains(req_base)
            {
                Some(latest.clone())
            } else {
                Some(req_base.to_string())
            }
        }
        None => None,
    };

    let was_failed_create = ws.failed_creates.contains(note_id);
    let attempt_save = |ws: &mut WorkerState| {
        let db = ws.db_mut(shared.as_ref())?;
        match db.save_note_body(note_id, &pending.body, effective_base.as_deref()) {
            Ok(saved) => Ok((saved, false)),
            Err(NotesDbError::NotFound) if was_failed_create => {
                // Earlier `NotesCmd::Create` failed transiently while SQLite was unavailable; now
                // that DB is reachable, materialize the newly minted note cleanly!
                db.create_note_with_id(note_id, &pending.body)
                    .map(|created| (created, true))
            }
            Err(e) => Err(e),
        }
    };

    let mut res = attempt_save(ws);
    let allow_immediate_retry = !matches!(
        mode,
        FlushMode::Scheduled
            | FlushMode::Shutdown {
                fast_fail_on_db_err: true
            }
    );
    if allow_immediate_retry && matches!(res, Err(NotesDbError::Sql(_) | NotesDbError::Storage(_))) {
        ws.reset_db();
        res = attempt_save(ws);
    }

    match res {
        Ok((saved, recovered_from_create)) => {
            ws.failed_creates.remove(note_id);
            ws.conflicted_saves.remove(note_id);
            let entry = ws
                .local_save_chain
                .entry(note_id.to_string())
                .or_insert_with(|| (HashSet::new(), saved.revision.clone()));
            if entry.0.len() > 64 {
                entry.0.clear();
            }
            if let Some(ref req_base) = pending.base_revision {
                entry.0.insert(req_base.clone());
            }
            if let Some(ref eff) = effective_base {
                entry.0.insert(eff.clone());
            }
            entry.0.insert(saved.revision.clone());
            entry.1 = saved.revision.clone();
            if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                shadow.mark_saved(
                    note_id,
                    pending.seq,
                    pending.base_revision.as_deref(),
                    effective_base.as_deref(),
                    &saved.revision,
                );
            }

            let precomputed_spans = maybe_precompute_spans(&saved.body);
            let was_trashed = saved.trashed_ms.is_some();
            ws.record_observed(note_id, Some(&saved), false);
            shared.kick_sync();
            if recovered_from_create {
                shared.emit(NotesEvent::Created {
                    note: saved.clone(),
                });
            }
            shared.emit(NotesEvent::Saved {
                note_id: note_id.to_string(),
                seq: pending.seq,
                title: saved.title,
                excerpt: saved.excerpt,
                revision: saved.revision,
                updated_ms: saved.updated_ms,
                time_label: saved.time_label,
                precomputed_spans,
            });
            if was_trashed || recovered_from_create {
                emit_hydrated(shared, ws);
            }
            SingleFlushResult::Clean
        }
        Err(e) => {
            let err_str = e.to_string();
            let seq = pending.seq;
            let retryable = matches!(e, NotesDbError::Sql(_) | NotesDbError::Storage(_));
            let is_conflict = matches!(e, NotesDbError::StaleRevision { .. });
            let mut conflict_remote = None;
            if retryable {
                ws.reset_db();
                pending.attempts = pending.attempts.saturating_add(1);
                pending.retry_after = Some(Instant::now() + AUTOSAVE_RETRY_BACKOFF);
                ws.pending_saves.insert(note_id.to_string(), pending);
            } else if is_conflict {
                ws.local_save_chain.remove(note_id);
                // Retain the conflicted buffer in `ws.conflicted_saves` with its monotonic `seq`
                // so close / pause / quit NEVER loses it and older pending saves can never
                // overwrite newer post-conflict text!
                if let Ok(mut shadow) = shared.unsaved_shadow.lock() {
                    shadow.local_save_chain.remove(note_id);
                    shadow.record_conflict(note_id, pending.body.clone(), seq);
                }
                ws.record_conflict(note_id, pending.body, seq);
                if let Ok(db) = ws.db_mut(shared.as_ref()) {
                    let live = db.get_live_note(note_id).ok().flatten();
                    let perm_del =
                        live.is_none() && db.is_permanently_deleted(note_id).unwrap_or(false);
                    if let Some(ref rec) = live {
                        conflict_remote = Some((rec.revision.clone(), rec.body.clone()));
                    }
                    let precomputed_spans = live
                        .as_ref()
                        .and_then(|n| maybe_precompute_spans(&n.body));
                    ws.record_observed(note_id, live.as_ref(), perm_del);
                    shared.emit(NotesEvent::ExternalNoteUpdated {
                        note_id: note_id.to_string(),
                        note: live,
                        permanently_deleted: perm_del,
                        precomputed_spans,
                    });
                }
            } else if let Ok(mut shadow) = shared.unsaved_shadow.lock()
                && shadow.pending.get(note_id).is_some_and(|p| p.seq <= seq)
            {
                // Permanent non-retryable, non-conflict failure (Deleted / InvalidInput /
                // non-failed-create NotFound): keep shadow coherent with WorkerState.
                shadow.pending.remove(note_id);
            }
            shared.emit(NotesEvent::SaveFailed {
                note_id: note_id.to_string(),
                seq,
                error: err_str.clone(),
                conflict_remote,
            });
            if is_conflict {
                SingleFlushResult::Conflict(err_str)
            } else {
                SingleFlushResult::Failed(err_str)
            }
        }
    }
}

fn emit_hydrated(shared: &Arc<SharedState>, ws: &mut WorkerState) {
    let open_ids = shared.current_open_ids();
    if let Ok(db) = ws.db_mut(shared.as_ref())
        && let Ok(hyd) = db.hydrate(&open_ids)
    {
        shared.emit(NotesEvent::Hydrated(hyd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn coalesced_autosave_flush_and_fifo_fence_preserve_latest_edits() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let events = Arc::new(Mutex::new(Vec::<NotesEvent>::new()));
        let ev_clone = Arc::clone(&events);

        let engine = NotesEngine::start(db_path.clone(), move |ev| {
            ev_clone.lock().unwrap().push(ev);
        })
        .unwrap();

        let kicks = Arc::new(AtomicUsize::new(0));
        let kicks_c = Arc::clone(&kicks);
        engine.set_sync_kick(Arc::new(move || {
            kicks_c.fetch_add(1, Ordering::SeqCst);
        }));

        let note = NotesDb::open(&db_path)
            .unwrap()
            .create_note("# Initial")
            .unwrap();
        engine.save_body(
            note.id.clone(),
            "# Typing 1".into(),
            1,
            Some(note.revision.clone()),
        );
        engine.save_body(
            note.id.clone(),
            "# Typing 12".into(),
            2,
            Some(note.revision.clone()),
        );
        engine.save_body(
            note.id.clone(),
            "# Final Title\n\nBody".into(),
            3,
            Some(note.revision.clone()),
        );

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        engine.after_local_writes(move |res| {
            let _ = done_tx.send(res);
        });
        done_rx.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();

        let reloaded = NotesDb::open(&db_path)
            .unwrap()
            .get_live_note(&note.id)
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.title, "Final Title");
        assert_eq!(reloaded.body, "# Final Title\n\nBody");
        assert!(kicks.load(Ordering::SeqCst) >= 1);

        let evs = events.lock().unwrap();
        assert!(
            evs.iter()
                .any(|e| matches!(e, NotesEvent::Saved { seq: 3, .. }))
        );
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn stale_editor_save_rejected_after_agent_update_and_remote_trash_preserves_typing() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let events = Arc::new(Mutex::new(Vec::<NotesEvent>::new()));
        let ev_clone = Arc::clone(&events);

        let engine = NotesEngine::start(db_path.clone(), move |ev| {
            ev_clone.lock().unwrap().push(ev);
        })
        .unwrap();

        let note = NotesDb::open(&db_path)
            .unwrap()
            .create_note("# Original\n\nV1")
            .unwrap();

        // Agent updates the note to V2
        let outcome = engine.execute_agent_tool_json_blocking(
            "notes.update".into(),
            &serde_json::json!({
                "id": note.id,
                "body": "# Agent Edit\n\nV2",
                "revision": note.revision,
            })
            .to_string(),
            None,
        );
        assert!(outcome.ok);

        // Stale editor keystroke based on old V1 revision must NOT clobber V2:
        // - Global `flush_blocking` is NOT poisoned by a UI conflict (so unrelated sql.query /
        //   custom panels / other notes' actions keep working cleanly).
        // - Target-note `ExecuteAgentTool` & `flush_note_async` STILL fail closed!
        engine.save_body(
            note.id.clone(),
            "# Stale Clobber".into(),
            1,
            Some(note.revision.clone()),
        );
        engine.flush_blocking(Duration::from_secs(2)).unwrap();
        let blocked = engine.execute_agent_tool_json_blocking(
            "notes.update".into(),
            &serde_json::json!({
                "id": note.id,
                "body": "# Agent Edit 2",
            })
            .to_string(),
            None,
        );
        assert!(
            !blocked.ok,
            "target-note ExecuteAgentTool must fail closed while note has an unresolved conflict"
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(
            rt.block_on(engine.flush_note_async(note.id.clone()))
                .is_err(),
            "per-note flush_note_async must fail closed on unresolved conflict"
        );
        // Explicitly discard the conflict before continuing normal edits:
        engine.discard_conflict(note.id.clone());

        let live = NotesDb::open(&db_path)
            .unwrap()
            .get_live_note(&note.id)
            .unwrap()
            .unwrap();
        assert_eq!(live.body, "# Agent Edit\n\nV2");

        // Now queue typing on live revision V2 while a remote sync trashes the note:
        engine.set_open_note_ids(vec![note.id.clone()]);
        engine.save_body(
            note.id.clone(),
            "# Agent Edit\n\nV2 + my in-flight edits".into(),
            2,
            Some(live.revision.clone()),
        );
        NotesDb::open(&db_path)
            .unwrap()
            .trash_notes(std::slice::from_ref(&note.id))
            .unwrap();
        let mut tables = HashSet::new();
        tables.insert("notes".to_string());
        engine.notify_external_db_change(tables);
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        let trashed_with_edits = NotesDb::open(&db_path)
            .unwrap()
            .get_live_note(&note.id)
            .unwrap()
            .unwrap();
        assert!(trashed_with_edits.is_trashed());
        assert_eq!(
            trashed_with_edits.body,
            "# Agent Edit\n\nV2 + my in-flight edits",
            "in-flight typing must survive concurrent remote Trash"
        );

        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn conflict_detected_before_quit_plus_more_typing_and_256kib_cap_and_pause_are_all_rescued() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        // 1. Conflict detected during normal flush -> user keeps typing -> pause twice (1 copy) -> quit rescues latest!
        let note = NotesDb::open(&db_path)
            .unwrap()
            .create_note("# Plan\n\nInitial")
            .unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note.id, "# Plan\n\nRemote edit", &note.revision)
            .unwrap();

        engine.save_body(
            note.id.clone(),
            "# Plan\n\nFirst conflicting edit".into(),
            1,
            Some(note.revision.clone()),
        );
        // Normal flush discovers conflict BEFORE shutdown (and leaves global Explicit unpoisoned):
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        // User continues typing while conflict banner is up:
        engine.update_conflict_body(
            note.id.clone(),
            "# Plan\n\nFirst conflicting edit + more typing".into(),
            2,
        );
        // Android onPause #1 -> checkpoints into ONE conflict copy:
        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();
        // User types even more and pauses again -> updates the SAME copy (no duplicate spam!):
        engine.update_conflict_body(
            note.id.clone(),
            "# Plan\n\nFinal post-conflict text".into(),
            3,
        );
        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();

        // 2. Exact 256 KiB conflicted note (adding "(Conflict Copy)" would exceed MAX_NOTE_BYTES):
        //    must still be rescued verbatim without silently skipping!
        let max_note = NotesDb::open(&db_path)
            .unwrap()
            .create_note("# Big")
            .unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&max_note.id, "# Big Remote", &max_note.revision)
            .unwrap();
        let exact_256k = "x".repeat(superapp_core::MAX_NOTE_BYTES);
        engine.save_body(
            max_note.id.clone(),
            exact_256k.clone(),
            1,
            Some(max_note.revision.clone()),
        );
        // Close panel BEFORE debounce discovers conflict -> on_close rescues verbatim 256 KiB copy!
        engine.flush_note(max_note.id.clone(), true);

        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        let db = NotesDb::open(&db_path).unwrap();
        let hyd = db.hydrate(&[]).unwrap();
        // Original Plan + 1 (not 2!) conflict copy of Plan + Original Big + 1 verbatim 256 KiB copy = 4 notes!
        assert_eq!(hyd.active_notes.len(), 4, "got notes: {:?}", hyd.active_notes);
        let plan_copy = hyd
            .active_notes
            .iter()
            .find(|n| n.title.contains("Conflict Copy"))
            .expect("Plan conflict copy must exist");
        let plan_copy_rec = db.get_live_note(&plan_copy.id).unwrap().unwrap();
        assert!(plan_copy_rec.body.contains("Final post-conflict text"));

        let big_copy_found = hyd.active_notes.iter().any(|n| {
            n.id != max_note.id
                && db
                    .get_live_note(&n.id)
                    .unwrap()
                    .is_some_and(|r| r.body == exact_256k)
        });
        assert!(
            big_copy_found,
            "exact 256 KiB conflicted note must be rescued verbatim without truncation or skip"
        );
    }

    #[test]
    fn dropping_notes_engine_inside_tokio_worker_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path, |_| {}).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            tokio::spawn(async move {
                drop(engine);
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn update_conflict_supersedes_older_pending_save_and_ignores_stale_cas() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        let note = NotesDb::open(&db_path)
            .unwrap()
            .create_note("# Doc\n\nV1")
            .unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note.id, "# Doc\n\nRemote V2", &note.revision)
            .unwrap();

        // 1. First save discovers conflict (seq 1).
        engine.save_body(note.id.clone(), "# Doc\n\nDraft A".into(), 1, Some(note.revision.clone()));
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        // 2. Pre-banner keystroke B (seq 2) queued as SaveBody BEFORE banner opened.
        engine.save_body(note.id.clone(), "# Doc\n\nPre-banner B".into(), 2, Some(note.revision.clone()));
        // 3. Post-banner keystroke C (seq 3) arrives as UpdateConflict — MUST supersede pending B!
        engine.update_conflict_body(note.id.clone(), "# Doc\n\nNewer Post-Banner C".into(), 3);
        // 4. Even a late stale SaveBody (seq 2) arriving after UpdateConflict must be ignored!
        engine.save_body(note.id.clone(), "# Doc\n\nLate Stale B".into(), 2, Some(note.revision.clone()));

        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        let db = NotesDb::open(&db_path).unwrap();
        let hyd = db.hydrate(&[]).unwrap();
        let copy = hyd
            .active_notes
            .iter()
            .find(|n| n.id != note.id)
            .expect("conflict copy must exist");
        let rec = db.get_live_note(&copy.id).unwrap().unwrap();
        assert!(
            rec.body.contains("Newer Post-Banner C"),
            "newer UpdateConflict C must NOT be overwritten by older pending B, got: {}",
            rec.body
        );
    }

    #[test]
    fn remote_permanent_tombstone_clears_retained_conflict_and_blocks_rescue_race() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        // Case A: ExternalDbChanged arrives after conflict -> clears retained conflict.
        let note_a = NotesDb::open(&db_path).unwrap().create_note("# Secret A").unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note_a.id, "# Secret A Remote", &note_a.revision)
            .unwrap();
        engine.save_body(note_a.id.clone(), "# Secret A Local".into(), 1, Some(note_a.revision.clone()));
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        // Remote permanently deletes note_a (trash + perm delete) and notifies ExternalDbChanged:
        let db = NotesDb::open(&db_path).unwrap();
        db.trash_notes(std::slice::from_ref(&note_a.id)).unwrap();
        db.permanent_delete_notes(std::slice::from_ref(&note_a.id), None, true)
            .unwrap();
        let mut tables = HashSet::new();
        tables.insert("notes".to_string());
        engine.notify_external_db_change(tables);

        // Case B: Race — note_b is in conflict, remote permanently deletes note_b, and pause/quit
        // runs BEFORE ExternalDbChanged is ever dispatched!
        let note_b = NotesDb::open(&db_path).unwrap().create_note("# Secret B").unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note_b.id, "# Secret B Remote", &note_b.revision)
            .unwrap();
        engine.save_body(note_b.id.clone(), "# Secret B Local".into(), 1, Some(note_b.revision.clone()));
        engine.flush_blocking(Duration::from_secs(2)).unwrap();
        db.trash_notes(std::slice::from_ref(&note_b.id)).unwrap();
        db.permanent_delete_notes(std::slice::from_ref(&note_b.id), None, true)
            .unwrap();

        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        let hyd = db.hydrate(&[]).unwrap();
        assert!(
            hyd.active_notes.is_empty() && hyd.trashed_notes.is_empty(),
            "permanently deleted conflicted notes must NEVER resurrect as recovery copies, got: {:?}",
            hyd.active_notes
        );
    }

    #[test]
    fn reusable_checkpoint_copy_uses_cas_and_preserves_independent_edits() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        let note = NotesDb::open(&db_path).unwrap().create_note("# Draft\n\nV1").unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note.id, "# Draft\n\nRemote", &note.revision)
            .unwrap();
        engine.save_body(note.id.clone(), "# Draft\n\nConflict B".into(), 1, Some(note.revision.clone()));
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        // Pause #1 creates recovery copy with B:
        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();

        let db = NotesDb::open(&db_path).unwrap();
        let copy1_id = db
            .hydrate(&[])
            .unwrap()
            .active_notes
            .into_iter()
            .find(|n| n.id != note.id)
            .expect("first checkpoint copy")
            .id;
        let copy1 = db.get_live_note(&copy1_id).unwrap().unwrap();
        // User (or remote sync) independently edits the recovery note from B -> C!
        db.save_note_body(&copy1_id, "# User Edited Copy C", Some(&copy1.revision))
            .unwrap();

        // Original conflicted draft continues to D, then Pause #2 runs:
        engine.update_conflict_body(note.id.clone(), "# Draft\n\nConflict D".into(), 2);
        engine
            .flush_blocking_for_pause(Duration::from_secs(2))
            .unwrap();
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        // copy1 MUST still contain "# User Edited Copy C" untouched, AND a fresh recovery copy
        // MUST exist containing "Conflict D"!
        let copy1_after = db.get_live_note(&copy1_id).unwrap().unwrap();
        assert_eq!(
            copy1_after.body, "# User Edited Copy C",
            "reusable checkpoint copy must NOT overwrite independent user/remote edits"
        );
        let hyd = db.hydrate(&[]).unwrap();
        assert_eq!(hyd.active_notes.len(), 3, "original + edited copy C + new copy D");
        let has_d = hyd.active_notes.iter().any(|n| {
            n.id != note.id
                && n.id != copy1_id
                && db
                    .get_live_note(&n.id)
                    .unwrap()
                    .is_some_and(|r| r.body.contains("Conflict D"))
        });
        assert!(has_d, "fresh recovery copy with Conflict D must be created");
    }

    #[test]
    fn timed_out_shutdown_keeps_worker_alive_for_subsequent_edits_and_quit() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        let note = NotesDb::open(&db_path).unwrap().create_note("# Lock Test").unwrap();

        // Hold an exclusive SQLite lock so shutdown_blocking times out past 80ms:
        let locker = rusqlite::Connection::open(&db_path).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        engine.save_body(
            note.id.clone(),
            "# Lock Test\n\nDuring lock".into(),
            1,
            Some(note.revision.clone()),
        );
        assert!(
            engine.shutdown_blocking(Duration::from_millis(80)).is_err(),
            "shutdown_blocking must time out while SQLite is locked"
        );

        // Release the lock: worker finishes the flush, sees CallerTimedOut, and MUST STAY ALIVE!
        locker.execute_batch("ROLLBACK;").unwrap();
        drop(locker);

        // Post-timeout typing and subsequent flush + clean shutdown MUST succeed!
        engine.save_body(
            note.id.clone(),
            "# Lock Test\n\nPost-timeout edit".into(),
            2,
            Some(note.revision.clone()),
        );
        engine.flush_blocking(Duration::from_secs(3)).unwrap();
        engine.shutdown_blocking(Duration::from_secs(3)).unwrap();
        // Idempotent second shutdown after clean exit must NOT fail/lock out quit:
        engine.shutdown_blocking(Duration::from_secs(1)).unwrap();

        let saved = NotesDb::open(&db_path)
            .unwrap()
            .get_live_note(&note.id)
            .unwrap()
            .unwrap();
        assert_eq!(saved.body, "# Lock Test\n\nPost-timeout edit");
    }

    #[test]
    fn force_shutdown_writes_recovery_journal_on_db_failure_and_replays_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        let note_clean = NotesDb::open(&db_path).unwrap().create_note("# Clean\n\nV1").unwrap();
        let note_conflict = NotesDb::open(&db_path).unwrap().create_note("# Conf\n\nV1").unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note_conflict.id, "# Conf\n\nRemote V2", &note_conflict.revision)
            .unwrap();
        let note_deleted = NotesDb::open(&db_path).unwrap().create_note("# Del\n\nV1").unwrap();

        // Trigger a real conflict on note_conflict first:
        engine.save_body(
            note_conflict.id.clone(),
            "# Conf\n\nUnsaved conflict draft".into(),
            1,
            Some(note_conflict.revision.clone()),
        );
        engine.flush_blocking(Duration::from_secs(2)).unwrap();

        // Simulate SQLite outage right before non-cancelable OS quit (on_app_quit):
        engine.shared.fail_db_for_test.store(true, Ordering::Release);
        engine.save_body(
            note_clean.id.clone(),
            "# Clean\n\nSaved via recovery journal".into(),
            1,
            Some(note_clean.revision.clone()),
        );
        engine.save_body(
            note_deleted.id.clone(),
            "# Del\n\nShould not resurrect".into(),
            1,
            Some(note_deleted.revision.clone()),
        );

        // Cancelable shutdown fails & keeps worker alive!
        assert!(engine.shutdown_blocking(Duration::from_secs(2)).is_err());

        // Non-cancelable force_shutdown_blocking writes atomic recovery journal & succeeds!
        engine.force_shutdown_blocking(Duration::from_secs(2)).unwrap();
        assert!(
            recovery_file_path(&db_path).exists(),
            "recovery journal must exist after force_shutdown_blocking during DB outage"
        );

        // Meanwhile, before next startup, note_deleted gets permanently deleted remotely:
        let db = NotesDb::open(&db_path).unwrap();
        db.trash_notes(std::slice::from_ref(&note_deleted.id)).unwrap();
        db.permanent_delete_notes(std::slice::from_ref(&note_deleted.id), None, true)
            .unwrap();

        // Next app startup automatically replays recovery journal into SQLite and removes file!
        let kicks = Arc::new(AtomicUsize::new(0));
        let kicks_c = Arc::clone(&kicks);
        let engine2 = NotesEngine::start(db_path.clone(), |_| {}).unwrap();
        engine2.set_sync_kick(Arc::new(move || {
            kicks_c.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(
            !recovery_file_path(&db_path).exists(),
            "recovery journal must be removed once fully replayed"
        );
        assert!(kicks.load(Ordering::SeqCst) >= 1, "replay must kick SyncEngine");

        let clean_after = db.get_live_note(&note_clean.id).unwrap().unwrap();
        assert_eq!(clean_after.body, "# Clean\n\nSaved via recovery journal");
        assert!(
            db.get_live_note(&note_deleted.id).unwrap().is_none(),
            "permanently deleted note must not be resurrected by recovery replay"
        );
        let hyd = db.hydrate(&[]).unwrap();
        let has_conf_copy = hyd.active_notes.iter().any(|n| {
            n.id != note_conflict.id
                && db
                    .get_live_note(&n.id)
                    .unwrap()
                    .is_some_and(|r| r.body.contains("Unsaved conflict draft"))
        });
        assert!(has_conf_copy, "conflicted draft must be replayed as conflict copy");

        engine2.shutdown_blocking(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn failed_create_recovers_on_reconnect_save_body_not_found_and_persists_through_quit() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        // 1. SQLite outage while creating a brand-new note:
        let new_id = superapp_storage::new_uuidv7();
        engine.shared.fail_db_for_test.store(true, Ordering::Release);
        engine.create_note(1, new_id.clone(), "# Early Draft".into());
        // Cancelable shutdown while Create failed must return Err (NEVER silently drop shadow draft!):
        assert!(engine.shutdown_blocking(Duration::from_secs(2)).is_err());

        // 2. DB reconnects -> subsequent SaveBody hits NotFound on the missing row -> MUST
        //    materialize via create_note_with_id instead of discarding text!
        engine.shared.fail_db_for_test.store(false, Ordering::Release);
        engine.save_body(new_id.clone(), "# Early Draft\n\n+ Typed After Reconnect".into(), 1, None);
        engine.flush_blocking(Duration::from_secs(2)).unwrap();
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        let db = NotesDb::open(&db_path).unwrap();
        let saved = db.get_live_note(&new_id).unwrap().expect("note must exist after reconnect");
        assert_eq!(saved.body, "# Early Draft\n\n+ Typed After Reconnect");

        // 3. Also cover failed Create when DB NEVER reconnects before force_shutdown -> journal -> replay:
        let engine2 = NotesEngine::start(db_path.clone(), |_| {}).unwrap();
        let offline_id = superapp_storage::new_uuidv7();
        engine2.shared.fail_db_for_test.store(true, Ordering::Release);
        engine2.create_note(2, offline_id.clone(), "# Offline Created Note".into());
        assert!(engine2.shutdown_blocking(Duration::from_secs(2)).is_err());
        engine2.force_shutdown_blocking(Duration::from_secs(2)).unwrap();

        let engine3 = NotesEngine::start(db_path.clone(), |_| {}).unwrap();
        let recovered = db
            .get_live_note(&offline_id)
            .unwrap()
            .expect("offline created note must replay from recovery journal");
        assert_eq!(recovered.body, "# Offline Created Note");
        engine3.shutdown_blocking(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn trashed_reusable_checkpoint_copy_is_not_reused_and_allocates_fresh_active_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let engine = NotesEngine::start(db_path.clone(), |_| {}).unwrap();

        let note = NotesDb::open(&db_path).unwrap().create_note("# Base\n\nV1").unwrap();
        NotesDb::open(&db_path)
            .unwrap()
            .update_note_cas(&note.id, "# Base\n\nRemote", &note.revision)
            .unwrap();
        engine.save_body(note.id.clone(), "# Base\n\nConflict 1".into(), 1, Some(note.revision.clone()));
        engine.flush_blocking(Duration::from_secs(2)).unwrap();
        engine.flush_blocking_for_pause(Duration::from_secs(2)).unwrap();

        let db = NotesDb::open(&db_path).unwrap();
        let copy1_id = db
            .hydrate(&[])
            .unwrap()
            .active_notes
            .into_iter()
            .find(|n| n.id != note.id)
            .expect("checkpoint copy 1")
            .id;
        // User trashes the earlier pause checkpoint copy:
        db.trash_notes(std::slice::from_ref(&copy1_id)).unwrap();

        // User edits conflicted draft again and closes/quits -> MUST allocate a fresh ACTIVE copy,
        // NOT silently write into the trashed note!
        engine.update_conflict_body(note.id.clone(), "# Base\n\nConflict 2".into(), 2);
        engine.shutdown_blocking(Duration::from_secs(2)).unwrap();

        let hyd = db.hydrate(&[]).unwrap();
        let fresh_active = hyd.active_notes.iter().any(|n| {
            n.id != note.id
                && n.id != copy1_id
                && db
                    .get_live_note(&n.id)
                    .unwrap()
                    .is_some_and(|r| !r.is_trashed() && r.body.contains("Conflict 2"))
        });
        assert!(
            fresh_active,
            "trashing an earlier pause copy must cause next rescue to create a fresh active copy"
        );
    }
}
