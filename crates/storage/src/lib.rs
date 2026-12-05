//! Unified `superapp.db` SQLite substrate for Superapp v2.
//!
//! Responsibilities:
//! - Single unified WAL database (`superapp.db`) shared across Mail, Agents, SQL Explorer, and
//!   future domain apps, with per-app migration versions in `app_migrations`.
//! - Lossless one-time automatic migration from legacy `mail.db` -> `superapp.db` via SQLite's
//!   `VACUUM INTO` (preserving WAL frames cleanly and keeping `mail.db.migrated.bak`).
//! - Safe read-only SQLite query engine (`query.rs`) for Agents (`sql.query`) and Panel Context
//!   snapshots (`PRAGMA query_only = ON`, `stmt.readonly()`, 2s interrupt timeout, 200-row / 64 KiB caps).
//! - Live SQL Explorer snapshot loader + automated `PRAGMA table_info` schema parity verification
//!   against declarative [`superapp_core::TableSchemaDoc`]s (`explorer.rs`).
//! - Strict recursive JSON Schema input validator (`validator.rs`) for [`superapp_core::AppActionSpec`].

pub mod explorer;
pub mod query;
pub mod sync_meta;
pub mod validator;
pub mod vault;
pub mod workspace;

use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use thiserror::Error;

pub use explorer::{
    EXPLORER_PAGE_SIZE, SqlPageRequest, SqlRowDetailRequest, format_ddl, load_sql_explorer_snapshot,
    load_sql_row_detail, load_sql_table_page, verify_schema_parity,
};
pub use query::{
    ReadOnlyQueryOpts, SqlQueryOutput, SqlQueryWithDeps, execute_readonly_sql,
    execute_readonly_sql_with_deps, format_query_markdown_table, read_data_version,
};
pub use sync_meta::{
    ApplyBatchInput, ApplyBatchOutcome, ApplyReport, BackfillStep, CommitOutcome, LwwCell,
    MAX_VALID_HLC, MonotonicUuidV7Gen, RelayPresenceSet, SyncBatch, SyncOp, SyncSelfRow, SyncTx,
    init_sync_schema, load_sync_self, new_uuidv7,
};
pub use validator::{validate_json_schema, validate_supported_json_schema};
pub use vault::{
    LegacySecretBridge, MasterKeyStore, NoopLegacyBridge, SecretVault, VAULT_FILENAME,
    VAULT_KEYCHAIN_ACCOUNT, VAULT_KEYCHAIN_SERVICE, Zeroizing, default_macos_data_dir,
};
pub use workspace::{
    WorkspaceSnapshotWriter, clear_workspace_snapshot, global_workspace_writer,
    init_workspace_table, load_workspace_snapshot, load_workspace_snapshot_fast,
    load_workspace_snapshot_from_conn, save_workspace_snapshot, save_workspace_snapshot_to_conn,
};

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("sync clock exhausted: {0}")]
    ClockExhausted(String),
    #[error("{0}")]
    Message(String),
}

pub type StorageResult<T> = Result<T, StorageError>;

pub const UNIFIED_DB_FILENAME: &str = "superapp.db";
pub const LEGACY_MAIL_DB_FILENAME: &str = "mail.db";
pub const LEGACY_MAIL_BACKUP_FILENAME: &str = "mail.db.migrated.bak";

/// Canonical path to the unified database inside `data_dir`.
pub fn unified_db_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UNIFIED_DB_FILENAME)
}

/// Ensures `data_dir/superapp.db` exists (migrating legacy `mail.db` losslessly if present)
/// and initializes the `app_migrations` bookkeeping table.
pub fn ensure_unified_db(data_dir: &Path) -> StorageResult<PathBuf> {
    std::fs::create_dir_all(data_dir)?;
    let target = unified_db_path(data_dir);
    let legacy = data_dir.join(LEGACY_MAIL_DB_FILENAME);

    if !target.exists() && legacy.exists() {
        migrate_legacy_mail_db(&legacy, &target)?;
    }

    let conn = open_rw(&target)?;
    init_meta_tables(&conn)?;
    Ok(target)
}

/// Opens a read-write WAL connection to `db_path` with standard pragmas (`synchronous = NORMAL`).
pub fn open_rw(db_path: &Path) -> StorageResult<Connection> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    init_meta_tables(&conn)?;
    Ok(conn)
}

/// Opens a power-loss-durable read-write WAL connection (`PRAGMA synchronous = FULL`) for
/// `AgentDb` and `SyncEngine` writes (`docs/SYNC_SPEC.md` §5.4).
pub fn open_sync_rw(db_path: &Path) -> StorageResult<Connection> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;
    init_meta_tables(&conn)?;
    Ok(conn)
}

/// Opens an in-memory SQLite connection with `app_migrations` initialized (for unit tests).
pub fn open_in_memory() -> StorageResult<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    init_meta_tables(&conn)?;
    Ok(conn)
}

/// Opens a strictly read-only SQLite connection (`SQLITE_OPEN_READ_ONLY`, `PRAGMA query_only = ON`,
/// and strict `SQLITE_LIMIT_LENGTH` to prevent `zeroblob`/`printf` OOM DoS).
pub fn open_ro(db_path: &Path) -> StorageResult<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA busy_timeout = 3000;",
    )?;
    // Cap per-value length (4 MiB) + result column count (64) + SQL text length (64 KiB) so
    // `40 x randomblob(16MB)` multi-column OOM attacks fail instantly while real newsletter HTML
    // rows still read cleanly.
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 4 * 1024 * 1024)?;
    conn.set_limit(Limit::SQLITE_LIMIT_COLUMN, 64)?;
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65_536)?;
    Ok(conn)
}

pub fn init_meta_tables(conn: &Connection) -> StorageResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_migrations (
            app_id TEXT PRIMARY KEY,
            version INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );",
    )?;
    workspace::init_workspace_table(conn)?;
    Ok(())
}

pub fn app_migration_version(conn: &Connection, app_id: &str) -> StorageResult<i64> {
    init_meta_tables(conn)?;
    let ver: Option<i64> = conn
        .query_row(
            "SELECT version FROM app_migrations WHERE app_id = ?1",
            params![app_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ver.unwrap_or(0))
}

pub fn set_app_migration_version(
    conn: &Connection,
    app_id: &str,
    version: i64,
) -> StorageResult<()> {
    init_meta_tables(conn)?;
    let now_ms = Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO app_migrations (app_id, version, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(app_id) DO UPDATE SET
            version = excluded.version,
            updated_at_ms = excluded.updated_at_ms",
        params![app_id, version, now_ms],
    )?;
    Ok(())
}

/// Losslessly copies legacy `mail.db` (including active WAL frames) into `superapp.db` via
/// `VACUUM INTO`, guarded by a crash-safe OS advisory file lock (`File::try_lock`, released
/// automatically by the kernel on process crash/SIGKILL) so concurrent launches can never race
/// and an interrupted migration can NEVER leave a stale lock bricking future startups.
fn migrate_legacy_mail_db(legacy: &Path, target: &Path) -> StorageResult<()> {
    let lock_path = target.with_file_name(".superapp.migrate.lock");
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;

    let mut acquired = false;
    for _ in 0..100 {
        match lock_file.try_lock() {
            Ok(()) => {
                acquired = true;
                break;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if target.exists() {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    if !acquired {
        if target.exists() {
            return Ok(());
        }
        return Err(StorageError::Message(
            "timed out waiting for superapp.db migration lock".into(),
        ));
    }

    // Hold the open OS-locked descriptor until return (do NOT unlink the lock path while active
    // so concurrent waiters always contend on the same inode; OS releases lock on exit/SIGKILL).
    struct AdvisoryLockGuard(std::fs::File);
    impl Drop for AdvisoryLockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }
    let _lock = AdvisoryLockGuard(lock_file);

    // Clean up any orphaned `superapp.db.migrating.*.tmp` left behind by a previously killed process.
    if let Some(parent) = target.parent()
        && let Ok(entries) = std::fs::read_dir(parent)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("superapp.db.migrating.") && s.ends_with(".tmp") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    // Re-check under the lock so a second launcher never clobbers a finished migration.
    if target.exists() || !legacy.exists() {
        return Ok(());
    }

    let tmp = target.with_extension(format!("db.migrating.{}.tmp", std::process::id()));
    if tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
    }

    let legacy_user_version: i64 = {
        // Open legacy DB strictly WITHOUT SQLITE_OPEN_CREATE so a vanished file can never spawn an empty DB.
        let src = Connection::open_with_flags(
            legacy,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src.execute_batch("PRAGMA busy_timeout = 5000;")?;
        let uv: i64 = src
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        let tmp_str = tmp
            .to_str()
            .ok_or_else(|| StorageError::Message("non-UTF-8 db migration path".into()))?;
        src.execute("VACUUM INTO ?1", params![tmp_str])?;
        uv
    };

    // Preserve legacy user_version inside `superapp.db.migrating.<pid>.tmp` (both PRAGMA user_version
    // and app_migrations('mail', uv)) so MailDb's migration ladder knows where it left off.
    {
        let dst = Connection::open(&tmp)?;
        dst.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;",
        )?;
        if legacy_user_version > 0 {
            dst.execute(&format!("PRAGMA user_version = {legacy_user_version}"), [])?;
        }
        init_meta_tables(&dst)?;
        set_app_migration_version(&dst, "mail", legacy_user_version)?;
        // Checkpoint WAL cleanly and switch to DELETE journal mode so zero uncheckpointed sidecar
        // frames are lost when moving the single `.db` file into place.
        let (busy, _, _): (i64, i64, i64) =
            dst.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        if busy != 0 {
            return Err(StorageError::Message(
                "migration WAL checkpoint reported busy frames".into(),
            ));
        }
        dst.execute_batch("PRAGMA journal_mode = DELETE;")?;
    }

    if !target.exists() {
        std::fs::rename(&tmp, target)?;
    } else {
        let _ = std::fs::remove_file(&tmp);
    }

    // Keep legacy mail.db as `.migrated.bak` (along with any WAL sidecar so backup stays lossless).
    let backup = legacy.with_file_name(LEGACY_MAIL_BACKUP_FILENAME);
    let legacy_wal = PathBuf::from(format!("{}-wal", legacy.display()));
    let backup_wal = PathBuf::from(format!("{}-wal", backup.display()));
    if !backup.exists() {
        let _ = std::fs::rename(legacy, &backup);
        if legacy_wal.exists() && !backup_wal.exists() {
            let _ = std::fs::rename(&legacy_wal, &backup_wal);
        }
    }
    let _ = std::fs::remove_file(format!("{}-shm", legacy.display()));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_lockfile_and_orphan_tmp_from_crash_never_brick_migration() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(LEGACY_MAIL_DB_FILENAME);
        {
            let conn = Connection::open(&legacy).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (id TEXT PRIMARY KEY, email TEXT NOT NULL);
                 INSERT INTO accounts (id, email) VALUES ('acc-1', 'a@b.com');",
            )
            .unwrap();
        }
        // Simulate SIGKILL leaving behind both `.superapp.migrate.lock` and an orphaned `.tmp` file!
        std::fs::write(dir.path().join(".superapp.migrate.lock"), b"").unwrap();
        let orphan = dir.path().join("superapp.db.migrating.999999.tmp");
        std::fs::write(&orphan, b"partial-junk").unwrap();

        let unified = ensure_unified_db(dir.path()).unwrap();
        assert!(unified.exists());
        assert!(!orphan.exists(), "orphan temp file must be cleaned up");
        let conn = open_ro(&unified).unwrap();
        let email: String = conn
            .query_row("SELECT email FROM accounts WHERE id = 'acc-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(email, "a@b.com");
    }

    #[test]
    fn lossless_legacy_mail_db_migrates_into_superapp_db() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("mail.db");
        {
            let conn = Connection::open(&legacy).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE accounts (id TEXT PRIMARY KEY, email TEXT NOT NULL);
                 INSERT INTO accounts (id, email) VALUES ('fm:a@b.com', 'a@b.com');
                 PRAGMA user_version = 7;",
            )
            .unwrap();
        }

        let unified = ensure_unified_db(dir.path()).unwrap();
        assert_eq!(unified, dir.path().join("superapp.db"));
        assert!(unified.exists());
        assert!(dir.path().join(LEGACY_MAIL_BACKUP_FILENAME).exists());
        assert!(!legacy.exists());

        let conn = open_rw(&unified).unwrap();
        let email: String = conn
            .query_row("SELECT email FROM accounts WHERE id = 'fm:a@b.com'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(email, "a@b.com");
        assert_eq!(app_migration_version(&conn, "mail").unwrap(), 7);
    }
}
