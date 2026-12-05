//! SQLite persistence (`superapp.db`), declarative migrations, `SyncTx` replication writes,
//! FTS5 indexing/search, and optimistic revision CAS for Superapp v2 Notes.

use std::collections::HashMap;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use superapp_core::{
    NOTE_READ_PAGE_BYTES, NoteRecord, NoteSummary, NotesHydration, NotesScope,
    compute_note_revision, derive_note_excerpt, derive_note_title, format_note_time_label,
    normalize_note_body, validate_note_body,
};
use superapp_storage::{
    StorageError, SyncTx, app_migration_version, init_sync_schema, new_uuidv7, open_in_memory,
    open_sync_rw, set_app_migration_version,
};
use thiserror::Error;

/// Current schema migration version for `notes` inside `superapp.db`.
pub const NOTES_APP_MIGRATION_VERSION: i64 = 1;

type NoteCoreRow = (String, String, i64, i64, Option<i64>, Option<i64>);
type NoteFullRow = (
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
);

#[derive(Debug, Error)]
pub enum NotesDbError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("note not found or permanently deleted")]
    NotFound,
    #[error("note is in Trash — restore it before editing")]
    Trashed,
    #[error("note was permanently deleted")]
    Deleted,
    #[error("stale revision (expected {expected}, current {actual}); read the note again before updating")]
    StaleRevision { expected: String, actual: String },
    #[error("{0}")]
    InvalidInput(String),
}

pub type NotesDbResult<T> = Result<T, NotesDbError>;

/// Paginated UTF-8 page returned by [`NotesDb::read_note_page`] for `notes.read`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteReadPage {
    pub id: String,
    pub title: String,
    pub body: String,
    pub offset: usize,
    pub total_bytes: usize,
    pub next_offset: Option<usize>,
    pub revision: String,
    pub trashed_ms: Option<i64>,
    pub updated_ms: i64,
}

/// Outcome of executing a `notes.*` agent tool against SQLite.
#[derive(Clone, Debug)]
pub struct NotesToolOutcome {
    pub ok: bool,
    pub output_json: String,
    pub summary_label: String,
    /// Set when the tool mutated SQLite so callers can trigger sync & UI hydration.
    pub mutated_note_id: Option<String>,
    pub permanently_deleted: bool,
}

pub struct NotesDb {
    conn: Connection,
}

impl NotesDb {
    /// Opens unified `superapp.db` with `PRAGMA synchronous = FULL` and runs pending migrations.
    pub fn open(db_path: &Path) -> NotesDbResult<Self> {
        let conn = open_sync_rw(db_path)?;
        init_sync_schema(&conn, "", "")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    /// Opens an in-memory SQLite database with sync metadata & notes schema initialized (tests).
    pub fn open_in_memory() -> NotesDbResult<Self> {
        let conn = open_in_memory()?;
        init_sync_schema(&conn, "", "")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn migrate(&self) -> NotesDbResult<()> {
        let ver = app_migration_version(&self.conn, "notes")?;
        if ver < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS notes (
                    id TEXT PRIMARY KEY NOT NULL,
                    title TEXT NOT NULL DEFAULT 'Untitled',
                    body TEXT NOT NULL DEFAULT '',
                    revision TEXT NOT NULL DEFAULT '',
                    created_ms INTEGER NOT NULL DEFAULT 0,
                    updated_ms INTEGER NOT NULL DEFAULT 0,
                    trashed_ms INTEGER,
                    deleted_ms INTEGER
                );
                CREATE INDEX IF NOT EXISTS idx_notes_active_order
                    ON notes(updated_ms DESC, id DESC)
                    WHERE trashed_ms IS NULL AND deleted_ms IS NULL;
                CREATE INDEX IF NOT EXISTS idx_notes_trashed_order
                    ON notes(trashed_ms DESC, id DESC)
                    WHERE trashed_ms IS NOT NULL AND deleted_ms IS NULL;
                CREATE TABLE IF NOT EXISTS notes_local_state (
                    note_id TEXT PRIMARY KEY NOT NULL,
                    fts_dirty INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE IF NOT EXISTS notes_fts_map (
                    rowid_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    note_id TEXT NOT NULL UNIQUE
                );
                CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
                    title,
                    body,
                    tokenize = 'unicode61 remove_diacritics 2'
                );",
            )?;
            set_app_migration_version(&self.conn, "notes", NOTES_APP_MIGRATION_VERSION)?;
        }
        Ok(())
    }

    /// Creates a new synced note with a fresh RFC 9562 UUIDv7 primary key.
    pub fn create_note(&self, raw_body: &str) -> NotesDbResult<NoteRecord> {
        let id = new_uuidv7();
        self.create_note_with_id(&id, raw_body)
    }

    /// Creates a new synced note with a caller-supplied primary key (used so UI editors bind to
    /// the real UUIDv7 immediately with zero pending-id rebinding window).
    pub fn create_note_with_id(&self, id: &str, raw_body: &str) -> NotesDbResult<NoteRecord> {
        if id.trim().is_empty() || id.contains('\0') {
            return Err(NotesDbError::InvalidInput("note id must be non-empty".into()));
        }
        let body = normalize_note_body(raw_body);
        validate_note_body(&body).map_err(NotesDbError::InvalidInput)?;
        let title = derive_note_title(&body);
        let revision = compute_note_revision(id, &body);
        let now = Utc::now().timestamp_millis();

        let mut stx = SyncTx::begin(&self.conn, now)?;
        stx.conn().execute(
            "INSERT INTO notes (id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)",
            params![id, &title, &body, &revision, now],
        )?;
        // Omit explicit `trashed_ms: NULL` / `deleted_ms: NULL` cells (columns default NULL) so a
        // buffered create can never overwrite a remote trash or tombstone cell during rebase.
        stx.record_set_cols_atomic(
            "notes",
            id,
            vec![
                ("title", Value::String(title.clone())),
                ("body", Value::String(body.clone())),
                ("revision", Value::String(revision.clone())),
                ("created_ms", Value::from(now)),
                ("updated_ms", Value::from(now)),
            ],
            None,
        )?;
        upsert_fts_on_conn(stx.conn(), id, &title, &body)?;
        stx.commit()?;

        Ok(build_note_record(
            id.to_string(),
            title,
            body,
            revision,
            now,
            now,
            None,
            None,
            now,
        ))
    }

    /// Saves updated body text from an editor autosave.
    ///
    /// - Refuses permanently deleted notes (`deleted_ms IS NOT NULL`).
    /// - Allows saving edits on trashed notes (`trashed_ms IS NOT NULL`) so in-flight typing
    ///   when a peer moves the note to Trash preserves user edits (SPEC §3.2 zero-data-loss rule).
    /// - When `base_revision` is `Some`, enforces optimistic CAS inside the write transaction so
    ///   stale editor state cannot silently clobber concurrent remote/agent edits.
    pub fn save_note_body(
        &self,
        id: &str,
        raw_body: &str,
        base_revision: Option<&str>,
    ) -> NotesDbResult<NoteRecord> {
        let body = normalize_note_body(raw_body);
        validate_note_body(&body).map_err(NotesDbError::InvalidInput)?;
        let now = Utc::now().timestamp_millis();

        let mut stx = SyncTx::begin(&self.conn, now)?;
        let row: Option<NoteCoreRow> = stx
            .conn()
            .query_row(
                "SELECT title, body, created_ms, updated_ms, trashed_ms, deleted_ms
                 FROM notes WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;

        let Some((existing_title, existing_body, created_ms, existing_updated_ms, trashed_ms, deleted_ms)) = row
        else {
            return Err(NotesDbError::NotFound);
        };
        if deleted_ms.is_some() {
            return Err(NotesDbError::Deleted);
        }

        let live_rev = compute_note_revision(id, &existing_body);
        if existing_body == body {
            return Ok(build_note_record(
                id.to_string(),
                existing_title,
                existing_body,
                live_rev,
                created_ms,
                existing_updated_ms,
                trashed_ms,
                None,
                now,
            ));
        }
        if let Some(base_rev) = base_revision
            && !base_rev.is_empty()
            && live_rev != base_rev
        {
            return Err(NotesDbError::StaleRevision {
                expected: base_rev.to_string(),
                actual: live_rev,
            });
        }

        let title = derive_note_title(&body);
        let revision = compute_note_revision(id, &body);
        let updated_ms = now.max(existing_updated_ms);

        stx.conn().execute(
            "UPDATE notes SET title = ?1, body = ?2, revision = ?3, updated_ms = ?4
             WHERE id = ?5 AND deleted_ms IS NULL",
            params![&title, &body, &revision, updated_ms, id],
        )?;
        stx.record_set_cols_atomic(
            "notes",
            id,
            vec![
                ("title", Value::String(title.clone())),
                ("body", Value::String(body.clone())),
                ("revision", Value::String(revision.clone())),
                ("updated_ms", Value::from(updated_ms)),
            ],
            None,
        )?;
        upsert_fts_on_conn(stx.conn(), id, &title, &body)?;
        stx.commit()?;

        Ok(build_note_record(
            id.to_string(),
            title,
            body,
            revision,
            created_ms,
            updated_ms,
            trashed_ms,
            None,
            now,
        ))
    }

    /// Atomically rescues a conflicted draft into a conflict-copy note inside ONE `SyncTx`:
    /// 1. Validates `source_note_id` is NOT permanently deleted (`deleted_ms IS NOT NULL`) under
    ///    the SQLite write lock (zero TOCTOU race with concurrent remote tombstone apply).
    ///    Returns `Ok(None)` when `source_note_id` is permanently tombstoned.
    /// 2. If `existing_copy_id` is `Some(cid)` AND that copy is still active (`trashed_ms IS NULL`
    ///    and `deleted_ms IS NULL`) AND either already has identical body OR matches
    ///    `existing_copy_base_rev`, updates `cid` in place inside the same `SyncTx`.
    /// 3. Otherwise inserts a brand new active UUIDv7 recovery copy inside the same `SyncTx`
    ///    (preserving any user/remote edits or trashed copy untouched).
    pub fn rescue_conflict_copy_atomic(
        &self,
        source_note_id: &str,
        raw_body: &str,
        existing_copy_id: Option<&str>,
        existing_copy_base_rev: Option<&str>,
    ) -> NotesDbResult<Option<NoteRecord>> {
        let body = normalize_note_body(raw_body);
        validate_note_body(&body).map_err(NotesDbError::InvalidInput)?;
        let now = Utc::now().timestamp_millis();

        let mut stx = SyncTx::begin(&self.conn, now)?;
        let source_deleted: Option<Option<i64>> = stx
            .conn()
            .query_row(
                "SELECT deleted_ms FROM notes WHERE id = ?1",
                params![source_note_id],
                |r| r.get(0),
            )
            .optional()?;
        if matches!(source_deleted, Some(Some(_))) {
            return Ok(None);
        }

        if let Some(cid) = existing_copy_id {
            let copy_row: Option<NoteCoreRow> = stx
                .conn()
                .query_row(
                    "SELECT title, body, created_ms, updated_ms, trashed_ms, deleted_ms
                     FROM notes WHERE id = ?1",
                    params![cid],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional()?;
            // Only reuse an active (non-trashed, non-deleted) copy whose revision matches CAS!
            if let Some((existing_title, existing_body, created_ms, existing_updated_ms, None, None)) =
                copy_row
            {
                let live_rev = compute_note_revision(cid, &existing_body);
                if existing_body == body {
                    return Ok(Some(build_note_record(
                        cid.to_string(),
                        existing_title,
                        existing_body,
                        live_rev,
                        created_ms,
                        existing_updated_ms,
                        None,
                        None,
                        now,
                    )));
                }
                if existing_copy_base_rev
                    .is_some_and(|base_rev| !base_rev.is_empty() && base_rev == live_rev)
                {
                    let title = derive_note_title(&body);
                    let revision = compute_note_revision(cid, &body);
                    let updated_ms = now.max(existing_updated_ms);
                    stx.conn().execute(
                        "UPDATE notes SET title = ?1, body = ?2, revision = ?3, updated_ms = ?4
                         WHERE id = ?5 AND trashed_ms IS NULL AND deleted_ms IS NULL",
                        params![&title, &body, &revision, updated_ms, cid],
                    )?;
                    stx.record_set_cols_atomic(
                        "notes",
                        cid,
                        vec![
                            ("title", Value::String(title.clone())),
                            ("body", Value::String(body.clone())),
                            ("revision", Value::String(revision.clone())),
                            ("updated_ms", Value::from(updated_ms)),
                        ],
                        None,
                    )?;
                    upsert_fts_on_conn(stx.conn(), cid, &title, &body)?;
                    stx.commit()?;
                    return Ok(Some(build_note_record(
                        cid.to_string(),
                        title,
                        body,
                        revision,
                        created_ms,
                        updated_ms,
                        None,
                        None,
                        now,
                    )));
                }
            }
        }

        let new_id = new_uuidv7();
        let title = derive_note_title(&body);
        let revision = compute_note_revision(&new_id, &body);
        stx.conn().execute(
            "INSERT INTO notes (id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)",
            params![&new_id, &title, &body, &revision, now],
        )?;
        stx.record_set_cols_atomic(
            "notes",
            &new_id,
            vec![
                ("title", Value::String(title.clone())),
                ("body", Value::String(body.clone())),
                ("revision", Value::String(revision.clone())),
                ("created_ms", Value::from(now)),
                ("updated_ms", Value::from(now)),
            ],
            None,
        )?;
        upsert_fts_on_conn(stx.conn(), &new_id, &title, &body)?;
        stx.commit()?;

        Ok(Some(build_note_record(
            new_id,
            title,
            body,
            revision,
            now,
            now,
            None,
            None,
            now,
        )))
    }

    /// Atomically replays a pending note edit from the recovery journal inside ONE `SyncTx`:
    /// - If `note_id` is permanently tombstoned (`deleted_ms IS NOT NULL`), does nothing (`Ok(false)`).
    /// - If `note_id` does not exist yet (failed `Create`), inserts it with `note_id` (`Ok(true)`).
    /// - If `note_id` already has the exact same body, does nothing (`Ok(false)`).
    /// - If `base_revision` matches (or is `None`), updates `note_id` in place (`Ok(true)`).
    /// - Otherwise (`StaleRevision` while source is confirmed non-tombstoned in the SAME write
    ///   transaction), inserts a fresh UUIDv7 conflict copy with `conflict_copy_raw_body` (`Ok(true)`).
    pub fn replay_pending_note_atomic(
        &self,
        note_id: &str,
        raw_body: &str,
        base_revision: Option<&str>,
        conflict_copy_raw_body: &str,
    ) -> NotesDbResult<bool> {
        if note_id.trim().is_empty() || note_id.contains('\0') {
            return Err(NotesDbError::InvalidInput("note id must be non-empty".into()));
        }
        let body = normalize_note_body(raw_body);
        validate_note_body(&body).map_err(NotesDbError::InvalidInput)?;
        let now = Utc::now().timestamp_millis();

        let mut stx = SyncTx::begin(&self.conn, now)?;
        let row: Option<NoteCoreRow> = stx
            .conn()
            .query_row(
                "SELECT title, body, created_ms, updated_ms, trashed_ms, deleted_ms
                 FROM notes WHERE id = ?1",
                params![note_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;

        match row {
            None => {
                let title = derive_note_title(&body);
                let revision = compute_note_revision(note_id, &body);
                stx.conn().execute(
                    "INSERT INTO notes (id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)",
                    params![note_id, &title, &body, &revision, now],
                )?;
                stx.record_set_cols_atomic(
                    "notes",
                    note_id,
                    vec![
                        ("title", Value::String(title.clone())),
                        ("body", Value::String(body.clone())),
                        ("revision", Value::String(revision.clone())),
                        ("created_ms", Value::from(now)),
                        ("updated_ms", Value::from(now)),
                    ],
                    None,
                )?;
                upsert_fts_on_conn(stx.conn(), note_id, &title, &body)?;
                stx.commit()?;
                Ok(true)
            }
            Some((_, _, _, _, _, Some(_))) => Ok(false), // Permanently tombstoned: never resurrect!
            Some((_, existing_body, _, existing_updated_ms, _, None)) => {
                if existing_body == body {
                    return Ok(false);
                }
                let live_rev = compute_note_revision(note_id, &existing_body);
                let cas_ok = base_revision
                    .map(|b| b.is_empty() || b == live_rev)
                    .unwrap_or(true);
                if cas_ok {
                    let title = derive_note_title(&body);
                    let revision = compute_note_revision(note_id, &body);
                    let updated_ms = now.max(existing_updated_ms);
                    stx.conn().execute(
                        "UPDATE notes SET title = ?1, body = ?2, revision = ?3, updated_ms = ?4
                         WHERE id = ?5 AND deleted_ms IS NULL",
                        params![&title, &body, &revision, updated_ms, note_id],
                    )?;
                    stx.record_set_cols_atomic(
                        "notes",
                        note_id,
                        vec![
                            ("title", Value::String(title.clone())),
                            ("body", Value::String(body.clone())),
                            ("revision", Value::String(revision.clone())),
                            ("updated_ms", Value::from(updated_ms)),
                        ],
                        None,
                    )?;
                    upsert_fts_on_conn(stx.conn(), note_id, &title, &body)?;
                    stx.commit()?;
                    Ok(true)
                } else {
                    if body.trim().is_empty() {
                        return Ok(false);
                    }
                    let copy_body = normalize_note_body(conflict_copy_raw_body);
                    validate_note_body(&copy_body).map_err(NotesDbError::InvalidInput)?;
                    let new_id = new_uuidv7();
                    let title = derive_note_title(&copy_body);
                    let revision = compute_note_revision(&new_id, &copy_body);
                    stx.conn().execute(
                        "INSERT INTO notes (id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)",
                        params![&new_id, &title, &copy_body, &revision, now],
                    )?;
                    stx.record_set_cols_atomic(
                        "notes",
                        &new_id,
                        vec![
                            ("title", Value::String(title.clone())),
                            ("body", Value::String(copy_body.clone())),
                            ("revision", Value::String(revision.clone())),
                            ("created_ms", Value::from(now)),
                            ("updated_ms", Value::from(now)),
                        ],
                        None,
                    )?;
                    upsert_fts_on_conn(stx.conn(), &new_id, &title, &copy_body)?;
                    stx.commit()?;
                    Ok(true)
                }
            }
        }
    }

    /// Replaces an active note's body only if `expected_revision` matches the live stored body
    /// inside the SQLite write transaction (optimistic CAS for Agent `notes.update`).
    pub fn update_note_cas(
        &self,
        id: &str,
        raw_body: &str,
        expected_revision: &str,
    ) -> NotesDbResult<NoteRecord> {
        let body = normalize_note_body(raw_body);
        validate_note_body(&body).map_err(NotesDbError::InvalidInput)?;
        let now = Utc::now().timestamp_millis();

        let mut stx = SyncTx::begin(&self.conn, now)?;
        let row: Option<NoteCoreRow> = stx
            .conn()
            .query_row(
                "SELECT title, body, created_ms, updated_ms, trashed_ms, deleted_ms
                 FROM notes WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;

        let Some((existing_title, existing_body, created_ms, existing_updated_ms, trashed_ms, deleted_ms)) = row
        else {
            return Err(NotesDbError::NotFound);
        };
        if deleted_ms.is_some() {
            return Err(NotesDbError::Deleted);
        }
        if trashed_ms.is_some() {
            return Err(NotesDbError::Trashed);
        }

        let actual_rev = compute_note_revision(id, &existing_body);
        if actual_rev != expected_revision {
            return Err(NotesDbError::StaleRevision {
                expected: expected_revision.to_string(),
                actual: actual_rev,
            });
        }

        if existing_body == body {
            return Ok(build_note_record(
                id.to_string(),
                existing_title,
                existing_body,
                actual_rev,
                created_ms,
                existing_updated_ms,
                None,
                None,
                now,
            ));
        }

        let title = derive_note_title(&body);
        let revision = compute_note_revision(id, &body);
        let updated_ms = now.max(existing_updated_ms);

        stx.conn().execute(
            "UPDATE notes SET title = ?1, body = ?2, revision = ?3, updated_ms = ?4
             WHERE id = ?5 AND trashed_ms IS NULL AND deleted_ms IS NULL",
            params![&title, &body, &revision, updated_ms, id],
        )?;
        stx.record_set_cols_atomic(
            "notes",
            id,
            vec![
                ("title", Value::String(title.clone())),
                ("body", Value::String(body.clone())),
                ("revision", Value::String(revision.clone())),
                ("updated_ms", Value::from(updated_ms)),
            ],
            None,
        )?;
        upsert_fts_on_conn(stx.conn(), id, &title, &body)?;
        stx.commit()?;

        Ok(build_note_record(
            id.to_string(),
            title,
            body,
            revision,
            created_ms,
            updated_ms,
            None,
            None,
            now,
        ))
    }

    /// Reads a UTF-8 safe 64 KiB page of a non-deleted note (active or trashed) for `notes.read`.
    pub fn read_note_page(&self, id: &str, offset: usize) -> NotesDbResult<NoteReadPage> {
        let Some(note) = self.get_live_note(id)? else {
            return Err(NotesDbError::NotFound);
        };
        let total_bytes = note.body.len();
        if offset > total_bytes || !note.body.is_char_boundary(offset) {
            return Err(NotesDbError::InvalidInput(
                "offset must be a valid UTF-8 byte boundary within the note body; use next_offset"
                    .into(),
            ));
        }
        let mut end = offset.saturating_add(NOTE_READ_PAGE_BYTES).min(total_bytes);
        while end > offset && !note.body.is_char_boundary(end) {
            end -= 1;
        }
        let next_offset = (end < total_bytes).then_some(end);
        let live_rev = compute_note_revision(&note.id, &note.body);
        Ok(NoteReadPage {
            id: note.id,
            title: note.title,
            body: note.body[offset..end].to_string(),
            offset,
            total_bytes,
            next_offset,
            revision: live_rev,
            trashed_ms: note.trashed_ms,
            updated_ms: note.updated_ms,
        })
    }

    /// Soft-moves active non-deleted note(s) to Trash (`trashed_ms = now`).
    pub fn trash_notes(&self, ids: &[String]) -> NotesDbResult<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let mut trashed = Vec::new();
        for id in ids {
            let changed = stx.conn().execute(
                "UPDATE notes SET trashed_ms = ?1
                 WHERE id = ?2 AND trashed_ms IS NULL AND deleted_ms IS NULL",
                params![now, id],
            )?;
            if changed > 0 {
                stx.record_set_cols("notes", id, vec![("trashed_ms", Value::from(now))], None)?;
                trashed.push(id.clone());
            }
        }
        if !trashed.is_empty() {
            stx.commit()?;
        }
        Ok(trashed)
    }

    /// Restores trashed non-deleted note(s) back to Active (`trashed_ms = NULL`).
    pub fn restore_notes(&self, ids: &[String]) -> NotesDbResult<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let mut restored = Vec::new();
        for id in ids {
            let changed = stx.conn().execute(
                "UPDATE notes SET trashed_ms = NULL
                 WHERE id = ?1 AND trashed_ms IS NOT NULL AND deleted_ms IS NULL",
                params![id],
            )?;
            if changed > 0 {
                stx.record_set_cols("notes", id, vec![("trashed_ms", Value::Null)], None)?;
                restored.push(id.clone());
            }
        }
        if !restored.is_empty() {
            stx.commit()?;
        }
        Ok(restored)
    }

    /// Permanently tombstones and scrubs note(s) (`deleted_ms = now`, `title = ''`, `body = ''`),
    /// purging FTS immediately.
    ///
    /// - When `expected_revision` is `Some` (Agent `AskApproval` TOCTOU guard for single-note
    ///   delete), verifies live body revision before deleting.
    /// - When `require_trashed` is `true` (UI Delete Forever), skips any note that is not
    ///   currently in Trash inside the write transaction so a note restored on another device
    ///   cannot be accidentally scrubbed.
    pub fn permanent_delete_notes(
        &self,
        ids: &[String],
        expected_revision: Option<&str>,
        require_trashed: bool,
    ) -> NotesDbResult<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let mut deleted = Vec::new();

        for id in ids {
            let row: Option<(String, Option<i64>, Option<i64>)> = stx
                .conn()
                .query_row(
                    "SELECT body, trashed_ms, deleted_ms FROM notes WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((live_body, trashed_ms, deleted_ms)) = row else {
                continue;
            };
            if deleted_ms.is_some() {
                continue;
            }
            if require_trashed && trashed_ms.is_none() {
                continue;
            }
            if let Some(exp_rev) = expected_revision {
                let actual_rev = compute_note_revision(id, &live_body);
                let live_state = if trashed_ms.is_some() {
                    "trashed"
                } else {
                    "active"
                };
                let matches = if let Some((want_rev, want_state)) = exp_rev.split_once(':') {
                    actual_rev == want_rev && live_state == want_state
                } else {
                    actual_rev == exp_rev
                };
                if !matches {
                    return Err(NotesDbError::StaleRevision {
                        expected: exp_rev.to_string(),
                        actual: format!("{actual_rev}:{live_state}"),
                    });
                }
            }

            let sql = if require_trashed {
                "UPDATE notes
                 SET title = '', body = '', revision = '', trashed_ms = NULL, deleted_ms = ?1
                 WHERE id = ?2 AND trashed_ms IS NOT NULL AND deleted_ms IS NULL"
            } else {
                "UPDATE notes
                 SET title = '', body = '', revision = '', trashed_ms = NULL, deleted_ms = ?1
                 WHERE id = ?2 AND deleted_ms IS NULL"
            };
            let changed = stx.conn().execute(sql, params![now, id])?;
            if changed == 0 {
                continue;
            }
            stx.record_set_cols_atomic(
                "notes",
                id,
                vec![
                    ("title", Value::String(String::new())),
                    ("body", Value::String(String::new())),
                    ("revision", Value::String(String::new())),
                    ("trashed_ms", Value::Null),
                    ("deleted_ms", Value::from(now)),
                ],
                None,
            )?;
            delete_fts_on_conn(stx.conn(), id)?;
            deleted.push(id.clone());
        }

        if !deleted.is_empty() {
            stx.commit()?;
        }
        Ok(deleted)
    }

    /// Permanently deletes and scrubs notes currently in Trash atomically inside one `SyncTx`.
    /// When `confirmed_ids` is `Some`, only notes that are BOTH in `confirmed_ids` and still
    /// trashed inside the transaction are permanently deleted.
    pub fn empty_trash(&self, confirmed_ids: Option<&[String]>) -> NotesDbResult<Vec<String>> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let trashed_ids: Vec<String> = {
            let mut stmt = stx.conn().prepare(
                "SELECT id FROM notes WHERE trashed_ms IS NOT NULL AND deleted_ms IS NULL",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        let confirmed_set: Option<std::collections::HashSet<&str>> =
            confirmed_ids.map(|ids| ids.iter().map(String::as_str).collect());
        let mut deleted = Vec::new();
        for id in trashed_ids {
            if let Some(ref allowed) = confirmed_set
                && !allowed.contains(id.as_str())
            {
                continue;
            }
            let changed = stx.conn().execute(
                "UPDATE notes
                 SET title = '', body = '', revision = '', trashed_ms = NULL, deleted_ms = ?1
                 WHERE id = ?2 AND trashed_ms IS NOT NULL AND deleted_ms IS NULL",
                params![now, &id],
            )?;
            if changed == 0 {
                continue;
            }
            stx.record_set_cols_atomic(
                "notes",
                &id,
                vec![
                    ("title", Value::String(String::new())),
                    ("body", Value::String(String::new())),
                    ("revision", Value::String(String::new())),
                    ("trashed_ms", Value::Null),
                    ("deleted_ms", Value::from(now)),
                ],
                None,
            )?;
            delete_fts_on_conn(stx.conn(), &id)?;
            deleted.push(id);
        }
        if !deleted.is_empty() {
            stx.commit()?;
        }
        Ok(deleted)
    }

    /// Rebuilds FTS5 index rows flagged dirty by remote sync apply, and removes any tombstoned rows.
    /// Does not mutate replicated columns on `notes` outside `SyncTx`.
    pub fn rebuild_dirty_fts(&self) -> NotesDbResult<usize> {
        let dirty_ids: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT note_id FROM notes_local_state WHERE fts_dirty = 1")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        if dirty_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut updated = 0usize;
        for id in &dirty_ids {
            let row: Option<(String, String, Option<i64>)> = tx
                .query_row(
                    "SELECT title, body, deleted_ms FROM notes WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match row {
                Some((title, body, None)) => {
                    let final_title = if title.is_empty() && !body.trim().is_empty() {
                        derive_note_title(&body)
                    } else {
                        title
                    };
                    upsert_fts_on_conn(&tx, id, &final_title, &body)?;
                    updated += 1;
                }
                _ => {
                    delete_fts_on_conn(&tx, id)?;
                }
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Loads one non-deleted note (`deleted_ms IS NULL`).
    pub fn get_live_note(&self, id: &str) -> NotesDbResult<Option<NoteRecord>> {
        let now = Utc::now().timestamp_millis();
        let row: Option<NoteFullRow> =
            self.conn
                .query_row(
                    "SELECT id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms
                     FROM notes WHERE id = ?1 AND deleted_ms IS NULL",
                    params![id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()?;
        Ok(row.map(|(id, title, body, revision, created_ms, updated_ms, trashed_ms, deleted_ms)| {
            let rev = if revision.is_empty() {
                compute_note_revision(&id, &body)
            } else {
                revision
            };
            build_note_record(
                id, title, body, rev, created_ms, updated_ms, trashed_ms, deleted_ms, now,
            )
        }))
    }

    /// Checks whether `id` exists as a permanently-deleted tombstone (`deleted_ms IS NOT NULL`).
    pub fn is_permanently_deleted(&self, id: &str) -> NotesDbResult<bool> {
        let deleted: Option<bool> = self
            .conn
            .query_row(
                "SELECT deleted_ms IS NOT NULL FROM notes WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(deleted.unwrap_or(false))
    }

    /// Searches active or trashed notes using SQLite FTS5 prefix tokens with clean substring fallback.
    pub fn search_notes(&self, scope: NotesScope, raw_query: &str) -> NotesDbResult<Vec<String>> {
        let _ = self.rebuild_dirty_fts();
        let trimmed = raw_query.trim();
        let (scope_where, order_by) = match scope {
            NotesScope::Active => ("n.trashed_ms IS NULL AND n.deleted_ms IS NULL", "n.updated_ms DESC, n.id DESC"),
            NotesScope::Trash => ("n.trashed_ms IS NOT NULL AND n.deleted_ms IS NULL", "n.trashed_ms DESC, n.id DESC"),
        };

        if trimmed.is_empty() {
            let sql = format!("SELECT n.id FROM notes n WHERE {scope_where} ORDER BY {order_by}");
            let mut stmt = self.conn.prepare(&sql)?;
            let ids = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            return Ok(ids);
        }

        if let Some(fts_query) = build_fts5_prefix_query(trimmed) {
            let sql = format!(
                "SELECT n.id
                 FROM notes_fts f
                 JOIN notes_fts_map m ON m.rowid_id = f.rowid
                 JOIN notes n ON n.id = m.note_id
                 WHERE notes_fts MATCH ?1 AND {scope_where}
                 ORDER BY {order_by}"
            );
            if let Ok(mut stmt) = self.conn.prepare(&sql)
                && let Ok(rows) = stmt.query_map(params![&fts_query], |r| r.get::<_, String>(0))
            {
                let ids: Vec<String> = rows.flatten().collect();
                if !ids.is_empty() {
                    return Ok(ids);
                }
            }
        }

        // Substring fallback for punctuation/symbols or non-tokenized fragments (e.g. "C++", "foo_bar").
        let sql = format!(
            "SELECT n.id FROM notes n
             WHERE {scope_where}
               AND (INSTR(lower(n.title), lower(?1)) > 0 OR INSTR(lower(n.body), lower(?1)) > 0)
             ORDER BY {order_by}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let ids = stmt
            .query_map(params![trimmed], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Hydrates full active & trashed note summaries plus full records for requested open IDs.
    pub fn hydrate(&self, open_note_ids: &[String]) -> NotesDbResult<NotesHydration> {
        let _ = self.rebuild_dirty_fts();
        let now = Utc::now().timestamp_millis();

        let active_notes = self.list_summaries(NotesScope::Active, now)?;
        let trashed_notes = self.list_summaries(NotesScope::Trash, now)?;

        let mut loaded_notes = HashMap::new();
        for id in open_note_ids {
            if let Some(note) = self.get_live_note(id)? {
                loaded_notes.insert(id.clone(), note);
            }
        }

        Ok(NotesHydration {
            active_notes,
            trashed_notes,
            loaded_notes,
        })
    }

    fn list_summaries(&self, scope: NotesScope, now_ms: i64) -> NotesDbResult<Vec<NoteSummary>> {
        let (where_clause, order_clause) = match scope {
            NotesScope::Active => (
                "trashed_ms IS NULL AND deleted_ms IS NULL",
                "updated_ms DESC, id DESC",
            ),
            NotesScope::Trash => (
                "trashed_ms IS NOT NULL AND deleted_ms IS NULL",
                "trashed_ms DESC, id DESC",
            ),
        };
        let sql = format!(
            "SELECT id, title, substr(body, 1, 512), length(CAST(body AS BLOB)), revision, created_ms, updated_ms, trashed_ms
             FROM notes
             WHERE {where_clause}
             ORDER BY {order_clause}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let title: String = r.get(1)?;
                let body_head: String = r.get(2)?;
                let body_bytes: i64 = r.get(3)?;
                let revision: String = r.get(4)?;
                let created_ms: i64 = r.get(5)?;
                let updated_ms: i64 = r.get(6)?;
                let trashed_ms: Option<i64> = r.get(7)?;
                let display_ts = match scope {
                    NotesScope::Active => updated_ms,
                    NotesScope::Trash => trashed_ms.unwrap_or(updated_ms),
                };
                Ok(NoteSummary {
                    id,
                    title,
                    excerpt: derive_note_excerpt(&body_head),
                    revision,
                    created_ms,
                    updated_ms,
                    trashed_ms,
                    time_label: format_note_time_label(display_ts, now_ms),
                    body_bytes: body_bytes.max(0) as usize,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_note_record(
    id: String,
    title: String,
    body: String,
    revision: String,
    created_ms: i64,
    updated_ms: i64,
    trashed_ms: Option<i64>,
    deleted_ms: Option<i64>,
    now_ms: i64,
) -> NoteRecord {
    let excerpt = derive_note_excerpt(&body);
    let display_ts = trashed_ms.unwrap_or(updated_ms);
    let time_label = format_note_time_label(display_ts, now_ms);
    NoteRecord {
        id,
        title,
        body,
        excerpt,
        revision,
        created_ms,
        updated_ms,
        trashed_ms,
        deleted_ms,
        time_label,
    }
}

fn upsert_fts_on_conn(
    conn: &Connection,
    note_id: &str,
    title: &str,
    body: &str,
) -> Result<(), rusqlite::Error> {
    let existing_rowid: Option<i64> = conn
        .query_row(
            "SELECT rowid_id FROM notes_fts_map WHERE note_id = ?1",
            params![note_id],
            |r| r.get(0),
        )
        .optional()?;

    let rowid = match existing_rowid {
        Some(rid) => {
            conn.execute("DELETE FROM notes_fts WHERE rowid = ?1", params![rid])?;
            rid
        }
        None => {
            conn.execute(
                "INSERT INTO notes_fts_map (note_id) VALUES (?1)",
                params![note_id],
            )?;
            conn.last_insert_rowid()
        }
    };
    conn.execute(
        "INSERT INTO notes_fts (rowid, title, body) VALUES (?1, ?2, ?3)",
        params![rowid, title, body],
    )?;
    conn.execute(
        "DELETE FROM notes_local_state WHERE note_id = ?1",
        params![note_id],
    )?;
    Ok(())
}

fn delete_fts_on_conn(conn: &Connection, note_id: &str) -> Result<(), rusqlite::Error> {
    if let Some(rid) = conn
        .query_row(
            "SELECT rowid_id FROM notes_fts_map WHERE note_id = ?1",
            params![note_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        conn.execute("DELETE FROM notes_fts WHERE rowid = ?1", params![rid])?;
        conn.execute(
            "DELETE FROM notes_fts_map WHERE note_id = ?1",
            params![note_id],
        )?;
    }
    conn.execute(
        "DELETE FROM notes_local_state WHERE note_id = ?1",
        params![note_id],
    )?;
    Ok(())
}

fn build_fts5_prefix_query(raw: &str) -> Option<String> {
    let mut clauses = Vec::new();
    for word in raw.split_whitespace() {
        let cleaned: String = word
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        let escaped = cleaned.replace('"', "\"\"");
        clauses.push(format!("\"{escaped}\"*"));
    }
    if clauses.is_empty() {
        None
    } else {
        Some(clauses.join(" AND "))
    }
}

/// Executes any `notes.*` agent action synchronously against `db_path` (call inside `spawn_blocking`).
pub fn execute_notes_tool_on_db(
    db_path: &Path,
    action_name: &str,
    input: &Value,
    expected_delete_revision: Option<&str>,
) -> NotesToolOutcome {
    let db = match NotesDb::open(db_path) {
        Ok(db) => db,
        Err(e) => {
            return NotesToolOutcome {
                ok: false,
                output_json: json!({ "error": format!("Failed to open notes DB: {e}") }).to_string(),
                summary_label: format!("{action_name} failed"),
                mutated_note_id: None,
                permanently_deleted: false,
            };
        }
    };
    execute_notes_tool_with_db(&db, action_name, input, expected_delete_revision)
}

/// Executes any `notes.*` agent action directly against an already-open `NotesDb`.
pub fn execute_notes_tool_with_db(
    db: &NotesDb,
    action_name: &str,
    input: &Value,
    expected_delete_revision: Option<&str>,
) -> NotesToolOutcome {

    match action_name {
        "notes.create" => {
            let Some(body) = input.get("body").and_then(Value::as_str) else {
                return err_outcome("notes.create", "missing required string field `body`");
            };
            match db.create_note(body) {
                Ok(note) => {
                    let link = format!("superapp://panel/notes.editor/{}", note.id);
                    NotesToolOutcome {
                        ok: true,
                        output_json: json!({
                            "id": note.id,
                            "title": note.title,
                            "revision": note.revision,
                            "updated_ms": note.updated_ms,
                            "panel_link": link,
                        })
                        .to_string(),
                        summary_label: format!("Created note “{}”", note.title),
                        mutated_note_id: Some(note.id),
                        permanently_deleted: false,
                    }
                }
                Err(e) => err_outcome("notes.create", &e.to_string()),
            }
        }
        "notes.read" => {
            let Some(id) = input.get("id").and_then(Value::as_str) else {
                return err_outcome("notes.read", "missing required string field `id`");
            };
            let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            match db.read_note_page(id, offset) {
                Ok(page) => {
                    let link = format!("superapp://panel/notes.editor/{}", page.id);
                    NotesToolOutcome {
                        ok: true,
                        output_json: json!({
                            "id": page.id,
                            "title": page.title,
                            "body": page.body,
                            "offset": page.offset,
                            "total_bytes": page.total_bytes,
                            "next_offset": page.next_offset,
                            "revision": page.revision,
                            "trashed_ms": page.trashed_ms,
                            "updated_ms": page.updated_ms,
                            "panel_link": link,
                        })
                        .to_string(),
                        summary_label: format!("Read note “{}”", page.title),
                        mutated_note_id: None,
                        permanently_deleted: false,
                    }
                }
                Err(e) => err_outcome("notes.read", &e.to_string()),
            }
        }
        "notes.update" => {
            let Some(id) = input.get("id").and_then(Value::as_str) else {
                return err_outcome("notes.update", "missing required string field `id`");
            };
            let Some(body) = input.get("body").and_then(Value::as_str) else {
                return err_outcome("notes.update", "missing required string field `body`");
            };
            let Some(revision) = input.get("revision").and_then(Value::as_str) else {
                return err_outcome("notes.update", "missing required string field `revision`");
            };
            match db.update_note_cas(id, body, revision) {
                Ok(note) => {
                    let link = format!("superapp://panel/notes.editor/{}", note.id);
                    NotesToolOutcome {
                        ok: true,
                        output_json: json!({
                            "id": note.id,
                            "title": note.title,
                            "revision": note.revision,
                            "updated_ms": note.updated_ms,
                            "panel_link": link,
                        })
                        .to_string(),
                        summary_label: format!("Updated note “{}”", note.title),
                        mutated_note_id: Some(note.id),
                        permanently_deleted: false,
                    }
                }
                Err(e) => err_outcome("notes.update", &e.to_string()),
            }
        }
        "notes.trash" => {
            let Some(id) = input.get("id").and_then(Value::as_str) else {
                return err_outcome("notes.trash", "missing required string field `id`");
            };
            match db.trash_notes(&[id.to_string()]) {
                Ok(trashed) if !trashed.is_empty() => {
                    let note = db.get_live_note(id).ok().flatten();
                    let title = note
                        .as_ref()
                        .map(|n| n.title.clone())
                        .unwrap_or_else(|| id.to_string());
                    let trashed_ms = note.and_then(|n| n.trashed_ms);
                    NotesToolOutcome {
                        ok: true,
                        output_json: json!({
                            "id": id,
                            "trashed_ms": trashed_ms,
                        })
                        .to_string(),
                        summary_label: format!("Moved “{title}” to Trash"),
                        mutated_note_id: Some(id.to_string()),
                        permanently_deleted: false,
                    }
                }
                Ok(_) => err_outcome("notes.trash", "note not found, already in Trash, or permanently deleted"),
                Err(e) => err_outcome("notes.trash", &e.to_string()),
            }
        }
        "notes.restore" => {
            let Some(id) = input.get("id").and_then(Value::as_str) else {
                return err_outcome("notes.restore", "missing required string field `id`");
            };
            match db.restore_notes(&[id.to_string()]) {
                Ok(restored) if !restored.is_empty() => {
                    let note = db.get_live_note(id).ok().flatten();
                    let title = note.as_ref().map(|n| n.title.clone()).unwrap_or_else(|| id.to_string());
                    let link = format!("superapp://panel/notes.editor/{id}");
                    NotesToolOutcome {
                        ok: true,
                        output_json: json!({
                            "id": id,
                            "title": title,
                            "panel_link": link,
                        })
                        .to_string(),
                        summary_label: format!("Restored note “{title}”"),
                        mutated_note_id: Some(id.to_string()),
                        permanently_deleted: false,
                    }
                }
                Ok(_) => err_outcome("notes.restore", "note not found in Trash"),
                Err(e) => err_outcome("notes.restore", &e.to_string()),
            }
        }
        "notes.permanent_delete" => {
            let Some(id) = input.get("id").and_then(Value::as_str).map(str::trim) else {
                return err_outcome("notes.permanent_delete", "missing required string field `id`");
            };
            if id.is_empty() {
                return err_outcome("notes.permanent_delete", "field `id` must be non-empty");
            }
            let Some(expected_rev) = expected_delete_revision.filter(|s| !s.trim().is_empty()) else {
                return err_outcome(
                    "notes.permanent_delete",
                    "missing approval revision fingerprint; cannot permanently delete without verified snapshot",
                );
            };
            let short_id: String = id.chars().take(8).collect();
            match db.permanent_delete_notes(&[id.to_string()], Some(expected_rev), false) {
                Ok(deleted) if !deleted.is_empty() => NotesToolOutcome {
                    ok: true,
                    output_json: json!({
                        "id": id,
                        "permanently_deleted": true,
                    })
                    .to_string(),
                    summary_label: format!("Permanently deleted note {short_id}"),
                    mutated_note_id: Some(id.to_string()),
                    permanently_deleted: true,
                },
                Ok(_) => err_outcome("notes.permanent_delete", "note not found or already deleted"),
                Err(e) => err_outcome("notes.permanent_delete", &e.to_string()),
            }
        }
        other => err_outcome(other, &format!("unsupported notes action: {other}")),
    }
}

fn err_outcome(action: &str, msg: &str) -> NotesToolOutcome {
    NotesToolOutcome {
        ok: false,
        output_json: json!({ "error": msg }).to_string(),
        summary_label: format!("{action} failed"),
        mutated_note_id: None,
        permanently_deleted: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use superapp_core::{MAX_NOTE_BYTES, default_registry};
    use superapp_storage::explorer::verify_schema_parity;
    use superapp_storage::query::{ReadOnlyQueryOpts, execute_readonly_sql};
    use superapp_storage::sync_meta::{
        ApplyBatchInput, MAX_BATCH_DECOMPRESSED_BYTES, apply_verified_batch,
        decompress_batch_bounded,
    };

    #[test]
    fn notes_schema_passes_registry_and_sync_parity() {
        let db = NotesDb::open_in_memory().unwrap();
        let reg = default_registry();
        verify_schema_parity(db.conn(), reg, "notes").expect("notes schema & sync parity");
    }

    #[test]
    fn create_save_cas_trash_restore_and_permanent_delete_lifecycle() {
        let db = NotesDb::open_in_memory().unwrap();
        let created = db.create_note("# First Note\n\nBody text").unwrap();
        assert_eq!(created.title, "First Note");
        assert_eq!(created.excerpt, "Body text");
        assert_eq!(created.revision, compute_note_revision(&created.id, &created.body));

        // FTS5 prefix search finds it immediately
        let found = db.search_notes(NotesScope::Active, "Firs").unwrap();
        assert_eq!(found, vec![created.id.clone()]);

        // Stale revision fails CAS without altering DB
        let stale = db.update_note_cas(&created.id, "# Hijack", "deadbeef");
        assert!(matches!(stale, Err(NotesDbError::StaleRevision { .. })));

        // Valid revision updates body & derived title
        let updated = db
            .update_note_cas(&created.id, "## Renamed\n\nUpdated details", &created.revision)
            .unwrap();
        assert_eq!(updated.title, "Renamed");
        assert_ne!(updated.revision, created.revision);

        // Trash preserves body/title and moves out of Active into Trash
        assert_eq!(db.trash_notes(std::slice::from_ref(&created.id)).unwrap(), vec![created.id.clone()]);
        assert!(db.search_notes(NotesScope::Active, "Renamed").unwrap().is_empty());
        assert_eq!(db.search_notes(NotesScope::Trash, "Renamed").unwrap(), vec![created.id.clone()]);
        // Concurrent edit on a trashed note is preserved (SPEC §3.2 zero-data-loss rule) while
        // keeping trashed_ms intact; stale base_revision is rejected.
        assert!(matches!(
            db.save_note_body(&created.id, "stale", Some("wrong-rev")),
            Err(NotesDbError::StaleRevision { .. })
        ));
        let updated_trashed = db
            .save_note_body(&created.id, "## Renamed\n\nUpdated details + saved", Some(&updated.revision))
            .unwrap();
        assert!(updated_trashed.trashed_ms.is_some());
        assert!(updated_trashed.body.ends_with("+ saved"));

        // Restore brings it back to Active with the saved text intact
        assert_eq!(db.restore_notes(std::slice::from_ref(&created.id)).unwrap(), vec![created.id.clone()]);
        assert_eq!(db.search_notes(NotesScope::Active, "Renamed").unwrap(), vec![created.id.clone()]);

        // UI permanent delete (require_trashed=true) refuses active notes (TOCTOU guard)
        assert!(
            db.permanent_delete_notes(std::slice::from_ref(&created.id), None, true)
                .unwrap()
                .is_empty(),
            "require_trashed=true must not delete an active note"
        );
        assert!(db.get_live_note(&created.id).unwrap().is_some());

        // Agent permanent delete with wrong TOCTOU revision fails
        assert!(matches!(
            db.permanent_delete_notes(std::slice::from_ref(&created.id), Some("wrong"), false),
            Err(NotesDbError::StaleRevision { .. })
        ));
        // Agent permanent delete without fingerprint fails closed
        let fail_closed = execute_notes_tool_with_db(
            &db,
            "notes.permanent_delete",
            &json!({ "id": created.id }),
            None,
        );
        assert!(!fail_closed.ok, "permanent_delete must fail closed without fingerprint");
        assert!(db.get_live_note(&created.id).unwrap().is_some());

        // Permanent delete with matching revision scrubs plaintext & FTS
        assert_eq!(
            db.permanent_delete_notes(
                std::slice::from_ref(&created.id),
                Some(&updated_trashed.revision),
                false,
            )
            .unwrap(),
            vec![created.id.clone()]
        );
        assert!(db.get_live_note(&created.id).unwrap().is_none());
        assert!(db.is_permanently_deleted(&created.id).unwrap());
        assert!(db.search_notes(NotesScope::Active, "Renamed").unwrap().is_empty());
        assert!(db.search_notes(NotesScope::Trash, "Renamed").unwrap().is_empty());
    }

    #[test]
    fn empty_trash_respects_confirmed_snapshot_and_atomic_group_hlc() {
        let dir = tempfile::tempdir().unwrap();
        let db = NotesDb::open(&dir.path().join("superapp.db")).unwrap();
        db.conn()
            .execute(
                "UPDATE sync_self SET account_id = 'acct-test', relay_url = 'https://relay.test' WHERE id = 1",
                [],
            )
            .unwrap();
        let a = db.create_note("# Note A\n\nBody A").unwrap();
        let b = db.create_note("# Note B\n\nBody B").unwrap();

        // Verify atomic single HLC across content group columns on create, and no NULL trashed/deleted cells
        let distinct_hlcs: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(DISTINCT hlc) FROM sync_col_hlc
                 WHERE tbl = 'notes' AND row_id = ?1
                   AND col IN ('title', 'body', 'revision', 'created_ms', 'updated_ms')",
                params![&a.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(distinct_hlcs, 1, "content group columns must share one atomic HLC");
        let null_state_cells: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sync_col_hlc
                 WHERE tbl = 'notes' AND row_id = ?1
                   AND col IN ('trashed_ms', 'deleted_ms')",
                params![&a.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(null_state_cells, 0, "create must not emit explicit NULL trashed_ms/deleted_ms cells");

        // Trash both A and B, then confirm Empty Trash for [A] only -> B remains in Trash
        db.trash_notes(&[a.id.clone(), b.id.clone()]).unwrap();
        let deleted = db.empty_trash(Some(std::slice::from_ref(&a.id))).unwrap();
        assert_eq!(deleted, vec![a.id.clone()]);
        assert!(db.is_permanently_deleted(&a.id).unwrap());
        assert!(db.get_live_note(&b.id).unwrap().is_some());

        // Skewed remote cell near MAX_VALID_HLC must NOT poison global sync_self.last_hlc!
        let skewed_hlc = superapp_storage::sync_meta::MAX_VALID_HLC - 1;
        db.conn()
            .execute(
                "UPDATE sync_col_hlc SET hlc = ?1 WHERE tbl = 'notes' AND row_id = ?2 AND col = 'body'",
                params![skewed_hlc, &b.id],
            )
            .unwrap();
        let last_hlc_before: i64 = db
            .conn()
            .query_row("SELECT last_hlc FROM sync_self WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        db.save_note_body(&b.id, "# Note B\n\nEdited over skewed cell", Some(&b.revision))
            .unwrap();
        let last_hlc_after: i64 = db
            .conn()
            .query_row("SELECT last_hlc FROM sync_self WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert!(
            last_hlc_after < skewed_hlc,
            "local atomic note write must not raise global last_hlc ({last_hlc_after}) to skewed remote clock ({skewed_hlc}); before={last_hlc_before}"
        );
        // Subsequent writes to unrelated notes must continue succeeding normally!
        let _c = db.create_note("# Note C\n\nStill works").unwrap();
    }

    #[test]
    fn permanent_delete_tombstone_is_hidden_from_readonly_sql_query() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let db = NotesDb::open(&db_path).unwrap();

        let live = db.create_note("# Visible\n\nKeep me").unwrap();
        let gone = db.create_note("# Secret\n\nErase me completely").unwrap();
        db.permanent_delete_notes(std::slice::from_ref(&gone.id), None, false)
            .unwrap();

        // Standard query via guarded TEMP VIEW returns only live note
        let out = execute_readonly_sql(
            &db_path,
            "SELECT id, title, body FROM notes",
            &[],
            &ReadOnlyQueryOpts::default(),
        )
        .unwrap();
        assert_eq!(out.rows_returned, 1);
        assert_eq!(out.rows[0][0], Value::String(live.id.clone()));

        // Direct main.notes bypass is denied by SQLite authorizer
        let bypass = execute_readonly_sql(
            &db_path,
            "SELECT id FROM main.notes",
            &[],
            &ReadOnlyQueryOpts::default(),
        );
        assert!(bypass.is_err(), "direct main.notes bypass must fail closed");

        // Internal FTS tables are denied
        let fts_bypass = execute_readonly_sql(
            &db_path,
            "SELECT * FROM notes_fts",
            &[],
            &ReadOnlyQueryOpts::default(),
        );
        assert!(fts_bypass.is_err(), "notes_fts must be unconditionally denied");
    }

    #[test]
    fn multi_device_lww_sync_converges_and_scrubs_remote_tombstones() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let db_a = NotesDb::open(&dir_a.path().join("superapp.db")).unwrap();
        let db_b = NotesDb::open(&dir_b.path().join("superapp.db")).unwrap();

        // Configure both devices into the same account
        for db in [&db_a, &db_b] {
            db.conn()
                .execute(
                    "UPDATE sync_self SET account_id = 'acct-test', relay_url = 'https://relay.test' WHERE id = 1",
                    [],
                )
                .unwrap();
        }
        let reg = default_registry();

        // Helper to transfer pending outbox batches from src -> dst
        let mut seq_counter = 0i64;
        let mut push_outbox = |src: &NotesDb, dst: &NotesDb| {
            let rows: Vec<(i64, Vec<u8>)> = {
                let mut stmt = src
                    .conn()
                    .prepare(
                        "SELECT seq, payload_compressed FROM sync_outbox
                         WHERE account_id = 'acct-test' ORDER BY seq ASC",
                    )
                    .unwrap();
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            };
            assert!(!rows.is_empty());
            for (seq, compressed) in rows {
                seq_counter += 1;
                let (batch, _) = decompress_batch_bounded(&compressed, MAX_BATCH_DECOMPRESSED_BYTES)
                    .unwrap();
                let input = ApplyBatchInput {
                    account_id: "acct-test",
                    sync_epoch: 1,
                    log_gen: 1,
                    server_seq: seq_counter,
                    batch: &batch,
                    compressed_bytes: &compressed,
                    raw_ciphertext: &compressed,
                    now_ms: Utc::now().timestamp_millis(),
                    rebase_apply_mode: false,
                    force_apply_as_remote: false,
                    advance_cursor: true,
                };
                apply_verified_batch(dst.conn(), reg, &input).unwrap();
                src.conn()
                    .execute("DELETE FROM sync_outbox WHERE seq = ?1", params![seq])
                    .unwrap();
            }
        };

        // Device A creates a note & syncs A -> B
        let note = db_a.create_note("# Synced Idea\n\nHello from Mac").unwrap();
        push_outbox(&db_a, &db_b);

        // B sees note & rebuilds FTS cleanly
        db_b.rebuild_dirty_fts().unwrap();
        let on_b = db_b.get_live_note(&note.id).unwrap().expect("note synced to B");
        assert_eq!(on_b.title, "Synced Idea");
        assert_eq!(on_b.body, "# Synced Idea\n\nHello from Mac");
        assert_eq!(db_b.search_notes(NotesScope::Active, "Synced").unwrap(), vec![note.id.clone()]);

        // Now A permanently deletes the note -> tombstone syncs & scrubs B!
        db_a.permanent_delete_notes(std::slice::from_ref(&note.id), None, false)
            .unwrap();
        push_outbox(&db_a, &db_b);

        assert!(db_b.get_live_note(&note.id).unwrap().is_none());
        assert!(db_b.is_permanently_deleted(&note.id).unwrap());
        let (scrubbed_title, scrubbed_body): (String, String) = db_b
            .conn()
            .query_row(
                "SELECT title, body FROM notes WHERE id = ?1",
                params![&note.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(scrubbed_title.is_empty() && scrubbed_body.is_empty());
        assert!(db_b.search_notes(NotesScope::Active, "Synced").unwrap().is_empty());
    }

    #[test]
    fn rebase_buffer_create_never_resurrects_tombstoned_note() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let db_a = NotesDb::open(&dir_a.path().join("superapp.db")).unwrap();
        let db_b = NotesDb::open(&dir_b.path().join("superapp.db")).unwrap();
        for db in [&db_a, &db_b] {
            db.conn()
                .execute(
                    "UPDATE sync_self SET account_id = 'acct-test', relay_url = 'https://relay.test' WHERE id = 1",
                    [],
                )
                .unwrap();
        }
        let reg = default_registry();

        // A creates a note; buffer that outbox batch before it is applied on B.
        let note = db_a.create_note("# Secret\n\nBuffered create").unwrap();
        let buffered_rows: Vec<(i64, Vec<u8>)> = {
            let mut stmt = db_a
                .conn()
                .prepare(
                    "SELECT seq, payload_compressed FROM sync_outbox
                     WHERE account_id = 'acct-test' ORDER BY seq ASC",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let mut buffered_batches = Vec::new();
        for (_, compressed) in &buffered_rows {
            let (batch, _) =
                decompress_batch_bounded(compressed, MAX_BATCH_DECOMPRESSED_BYTES).unwrap();
            buffered_batches.push(batch);
        }

        // Suppose B already holds a tombstoned copy of the same note id from a peer baseline.
        db_b.create_note_with_id(&note.id, "# Secret\n\nPeer copy")
            .unwrap();
        db_b.permanent_delete_notes(std::slice::from_ref(&note.id), None, false)
            .unwrap();
        assert!(db_b.is_permanently_deleted(&note.id).unwrap());

        // Replaying A's buffered create during rebase must NOT resurrect the tombstoned note.
        let now_ms = Utc::now().timestamp_millis();
        for batch in &buffered_batches {
            let payload_json = serde_json::to_string(&batch.ops).unwrap();
            db_b.conn()
                .execute(
                    "INSERT INTO sync_rebase_buffer (target_account_id, payload_json, created_ms)
                     VALUES ('acct-test', ?1, ?2)",
                    params![payload_json, now_ms],
                )
                .unwrap();
        }
        superapp_storage::sync_meta::import_rebase_buffer_with_fresh_clocks(
            db_b.conn(),
            reg,
            now_ms + 10_000,
        )
        .unwrap();

        assert!(db_b.is_permanently_deleted(&note.id).unwrap());
        assert!(db_b.get_live_note(&note.id).unwrap().is_none());
        let (title, body): (String, String) = db_b
            .conn()
            .query_row(
                "SELECT title, body FROM notes WHERE id = ?1",
                params![&note.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(title.is_empty() && body.is_empty());
    }

    #[test]
    fn read_note_page_paginates_on_utf8_boundaries_and_enforces_256_kib_limit() {
        let db = NotesDb::open_in_memory().unwrap();
        // Multi-byte UTF-8 body > 64 KiB
        let chunk = "café — 🚀\n";
        let big = chunk.repeat(7_000); // ~98 KiB
        assert!(big.len() > NOTE_READ_PAGE_BYTES && big.len() <= MAX_NOTE_BYTES);
        let note = db.create_note(&big).unwrap();

        let mut assembled = String::new();
        let mut offset = 0usize;
        loop {
            let page = db.read_note_page(&note.id, offset).unwrap();
            assert_eq!(page.revision, note.revision);
            assembled.push_str(&page.body);
            match page.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert_eq!(assembled, big);
    }
}
