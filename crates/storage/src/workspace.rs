//! Local device-only SQLite persistence for [`superapp_core::WorkspaceSnapshot`] in `superapp.db`.
//!
//! Stores the single-row `workspace_state` table (`id = 1`, `LocalOnly`, never replicated via E2EE
//! sync) so macOS Desktop and Galaxy Fold 8 each preserve their own spatial layout, per-panel UI
//! state, and scroll positions across restarts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use superapp_core::{WORKSPACE_SNAPSHOT_VERSION, WorkspaceSnapshot};

use crate::{StorageResult, ensure_unified_db, init_meta_tables, open_ro, open_rw};

/// Maximum accepted payload size (4 MiB) when loading `workspace_state` defensively.
const MAX_WORKSPACE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Ensures the `workspace_state` singleton table exists on `conn`.
pub fn init_workspace_table(conn: &Connection) -> StorageResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS workspace_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            version INTEGER NOT NULL,
            payload_json TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );",
    )?;
    Ok(())
}

/// Loads the persisted [`WorkspaceSnapshot`] from an open SQLite connection.
///
/// Returns `Ok(None)` when no row exists, when the schema version is unsupported, or when the
/// stored JSON is corrupted/oversized (never bricking startup).
pub fn load_workspace_snapshot_from_conn(
    conn: &Connection,
) -> StorageResult<Option<WorkspaceSnapshot>> {
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'workspace_state')",
        [],
        |r| r.get(0),
    )?;
    if !table_exists {
        return Ok(None);
    }

    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT version, payload_json FROM workspace_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((version, payload_json)) = row else {
        return Ok(None);
    };
    if version != i64::from(WORKSPACE_SNAPSHOT_VERSION)
        || payload_json.len() > MAX_WORKSPACE_PAYLOAD_BYTES
    {
        return Ok(None);
    }

    match serde_json::from_str::<WorkspaceSnapshot>(&payload_json) {
        Ok(snap) if snap.version == WORKSPACE_SNAPSHOT_VERSION => Ok(Some(snap)),
        _ => Ok(None),
    }
}

/// Loads the persisted [`WorkspaceSnapshot`] from `db_path` (read-only; returns `Ok(None)` if
/// the DB file does not exist yet or contains no valid snapshot).
pub fn load_workspace_snapshot(db_path: &Path) -> StorageResult<Option<WorkspaceSnapshot>> {
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = open_ro(db_path)?;
    load_workspace_snapshot_from_conn(&conn)
}

/// Fast read-only loader suitable for startup paths (such as Android `CoreStore.init`) where
/// blocking for a 5-second SQLite busy timeout or running legacy migrations is unacceptable.
///
/// Returns `Ok(None)` immediately when `db_path` does not exist yet. Propagates `Err` on real
/// SQLite/IO/lock failures so callers can disable saves rather than overwriting a saved layout.
pub fn load_workspace_snapshot_fast(db_path: &Path) -> StorageResult<Option<WorkspaceSnapshot>> {
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA busy_timeout = 250;",
    )?;
    load_workspace_snapshot_from_conn(&conn)
}

/// Latest-wins serialized background writer for `workspace_state`.
///
/// Keeps SQLite writes off the GPUI UI thread and Android main thread while preserving strict
/// causal ordering (older snapshots can never overwrite newer ones) and supporting synchronous
/// or bounded-timeout flushes on app quit / Activity finishing destroy.
pub struct WorkspaceSnapshotWriter {
    inner: Arc<(Mutex<WriterState>, Condvar)>,
}

struct WriterState {
    pending: HashMap<PathBuf, (u64, WorkspaceSnapshot)>,
    next_seq: u64,
    done_seq: HashMap<PathBuf, u64>,
    spawned: bool,
}

impl WorkspaceSnapshotWriter {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(WriterState {
                    pending: HashMap::new(),
                    next_seq: 0,
                    done_seq: HashMap::new(),
                    spawned: false,
                }),
                Condvar::new(),
            )),
        }
    }

    fn ensure_worker_locked(&self, state: &mut WriterState) -> bool {
        if state.spawned {
            return true;
        }
        let pair = Arc::clone(&self.inner);
        match std::thread::Builder::new()
            .name("superapp-ws-save".into())
            .spawn(move || {
                let (lock, cv) = &*pair;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_empty() {
                            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        let next_path = guard.pending.keys().next().cloned();
                        next_path.and_then(|p| {
                            guard.pending.remove(&p).map(|(seq, snap)| (seq, p, snap))
                        })
                    };
                    if let Some((seq, db_path, snap)) = job {
                        let ready_to_write = if db_path.exists() {
                            true
                        } else if let Some(parent) = db_path.parent() {
                            match ensure_unified_db(parent) {
                                Ok(_) => db_path.exists(),
                                Err(err) => {
                                    eprintln!(
                                        "[superapp-storage] workspace save skipped: ensure_unified_db failed (never creating empty superapp.db over pending migration): {err}"
                                    );
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        if ready_to_write
                            && let Err(err) = save_workspace_snapshot(&db_path, &snap)
                        {
                            eprintln!(
                                "[superapp-storage] failed to save workspace_state to {}: {err}",
                                db_path.display()
                            );
                        }
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let entry = guard.done_seq.entry(db_path).or_insert(0);
                        if seq > *entry {
                            *entry = seq;
                        }
                        cv.notify_all();
                    }
                }
            })
        {
            Ok(_) => {
                state.spawned = true;
                true
            }
            Err(err) => {
                eprintln!("[superapp-storage] failed to spawn workspace writer thread: {err}");
                state.spawned = false;
                false
            }
        }
    }

    /// Non-blocking latest-wins enqueue (per `db_path`) onto the serialized background writer thread.
    /// Returns `0` if the worker thread could not be spawned.
    pub fn enqueue(&self, db_path: PathBuf, snapshot: WorkspaceSnapshot) -> u64 {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.ensure_worker_locked(&mut guard) {
            return 0;
        }
        guard.next_seq = guard.next_seq.wrapping_add(1).max(1);
        let seq = guard.next_seq;
        guard.pending.insert(db_path, (seq, snapshot));
        cv.notify_all();
        seq
    }

    /// Enqueues `snapshot` and waits for the background writer to finish persisting it (or up to
    /// `timeout` if provided). Returns `true` if persisted before returning.
    pub fn save_and_wait(
        &self,
        db_path: PathBuf,
        snapshot: WorkspaceSnapshot,
        timeout: Option<Duration>,
    ) -> bool {
        let target_seq = self.enqueue(db_path.clone(), snapshot);
        if target_seq == 0 {
            return false;
        }
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = timeout.map(|d| Instant::now() + d);
        while guard.done_seq.get(&db_path).copied().unwrap_or(0) < target_seq {
            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    return false;
                }
                let (next_guard, res) = cv
                    .wait_timeout(guard, dl - now)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
                if res.timed_out()
                    && guard.done_seq.get(&db_path).copied().unwrap_or(0) < target_seq
                {
                    return false;
                }
            } else {
                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
        true
    }
}

impl Default for WorkspaceSnapshotWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide serialized background writer shared across Desktop/Android runtime saves.
pub fn global_workspace_writer() -> &'static WorkspaceSnapshotWriter {
    static WRITER: OnceLock<WorkspaceSnapshotWriter> = OnceLock::new();
    WRITER.get_or_init(WorkspaceSnapshotWriter::new)
}

/// Atomically upserts `snapshot` into `workspace_state` (`id = 1`) on `conn`.
pub fn save_workspace_snapshot_to_conn(
    conn: &Connection,
    snapshot: &WorkspaceSnapshot,
) -> StorageResult<()> {
    init_meta_tables(conn)?;
    let payload_json = serde_json::to_string(snapshot)?;
    let now_ms = Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO workspace_state (id, version, payload_json, updated_at_ms)
         VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
            version = excluded.version,
            payload_json = excluded.payload_json,
            updated_at_ms = excluded.updated_at_ms",
        params![i64::from(snapshot.version), payload_json, now_ms],
    )?;
    Ok(())
}

/// Atomically upserts `snapshot` into `workspace_state` (`id = 1`) inside `db_path`.
pub fn save_workspace_snapshot(db_path: &Path, snapshot: &WorkspaceSnapshot) -> StorageResult<()> {
    let conn = open_rw(db_path)?;
    save_workspace_snapshot_to_conn(&conn, snapshot)
}

/// Removes the persisted workspace row if present (useful for explicit resets and tests).
pub fn clear_workspace_snapshot(db_path: &Path) -> StorageResult<()> {
    if !db_path.exists() {
        return Ok(());
    }
    let conn = open_rw(db_path)?;
    conn.execute("DELETE FROM workspace_state WHERE id = 1", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{open_in_memory, verify_schema_parity};
    use superapp_core::{
        HostWorkspaceCapture, PanelKey, SavedListScroll, SavedPanelScroll, ShellState,
        default_registry,
    };

    #[test]
    fn shell_schema_including_workspace_state_passes_verify_schema_parity() {
        let conn = open_in_memory().unwrap();
        verify_schema_parity(&conn, default_registry(), "shell")
            .expect("shell tables (app_migrations + workspace_state) must match registry 1:1");
    }

    #[test]
    fn workspace_snapshot_roundtrips_through_sqlite_and_handles_missing_or_corrupt_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("superapp.db");

        // Missing DB file returns Ok(None) cleanly without creating an empty file.
        assert!(load_workspace_snapshot(&db).unwrap().is_none());
        assert!(!db.exists());

        let mut state = ShellState::fresh_start(true, false);
        let inbox_pid = state.focused_panel_id().unwrap();
        let mut host = HostWorkspaceCapture::default();
        host.panel_scrolls.insert(
            inbox_pid,
            SavedPanelScroll {
                body_y: 0.0,
                body_x: 0.0,
                at_bottom: None,
                lists: vec![(
                    "primary".into(),
                    SavedListScroll {
                        offset_y: 420.5,
                        first_item_index: 9,
                        first_item_offset: 18.0,
                    },
                )],
            },
        );
        state.launch_into_new_locus(PanelKey::new("notes.list", "active"));
        let snap = state.export_workspace_snapshot(&host);
        save_workspace_snapshot(&db, &snap).unwrap();

        let loaded = load_workspace_snapshot(&db)
            .unwrap()
            .expect("saved snapshot must reload");
        assert_eq!(loaded, snap);

        // Corrupt JSON fails open to Ok(None) instead of crashing startup.
        {
            let conn = open_rw(&db).unwrap();
            conn.execute(
                "UPDATE workspace_state SET payload_json = '{corrupt' WHERE id = 1",
                [],
            )
            .unwrap();
        }
        assert!(load_workspace_snapshot(&db).unwrap().is_none());

        // Unsupported future schema version returns Ok(None).
        {
            let conn = open_rw(&db).unwrap();
            conn.execute(
                "UPDATE workspace_state SET version = 999, payload_json = '{}' WHERE id = 1",
                [],
            )
            .unwrap();
        }
        assert!(load_workspace_snapshot(&db).unwrap().is_none());

        clear_workspace_snapshot(&db).unwrap();
        assert!(load_workspace_snapshot(&db).unwrap().is_none());
    }

    #[test]
    fn corrupt_non_sqlite_file_propagates_err_and_background_writer_coalesces_latest() {
        let dir = tempfile::tempdir().unwrap();
        let bad_db = dir.path().join("corrupt.db");
        std::fs::write(&bad_db, b"not a sqlite file at all").unwrap();

        // Real SQLite open/query errors must propagate `Err` (NOT masquerade as `Ok(None)`).
        assert!(load_workspace_snapshot(&bad_db).is_err());
        assert!(load_workspace_snapshot_fast(&bad_db).is_err());

        // Background writer persists latest-wins in strict order and flushes via `save_and_wait`.
        let db = dir.path().join("superapp.db");
        let writer = WorkspaceSnapshotWriter::new();
        let s1 = ShellState::fresh_start(true, false);
        let mut s2 = ShellState::fresh_start(true, false);
        s2.launch_into_new_locus(PanelKey::new("notes.list", "active"));
        let snap1 = s1.export_workspace_snapshot(&HostWorkspaceCapture::default());
        let snap2 = s2.export_workspace_snapshot(&HostWorkspaceCapture::default());

        writer.enqueue(db.clone(), snap1);
        assert!(writer.save_and_wait(db.clone(), snap2.clone(), Some(Duration::from_secs(5))));
        let loaded = load_workspace_snapshot_fast(&db)
            .unwrap()
            .expect("saved snapshot must reload");
        assert_eq!(loaded, snap2);
        assert_eq!(loaded.loci.len(), 2);
    }
}
