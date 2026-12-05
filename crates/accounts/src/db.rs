//! Shared `accounts` table schema migration and queries in unified `superapp.db`.
//!
//! Preserves 100% compatibility with existing Mail accounts while adding shared Google identity
//! and per-service toggles (`google_sub`, `granted_scopes`, `mail_enabled`, `calendar_enabled`,
//! `calendar_last_error`).

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use superapp_core::mail_model::MailProviderKind;
use superapp_storage::{app_migration_version, set_app_migration_version};

pub const ACCOUNTS_SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Debug)]
pub struct SharedAccountRow {
    pub id: String,
    pub provider: MailProviderKind,
    pub email: String,
    pub display_name: String,
    pub api_url: String,
    pub upload_url: String,
    pub download_url: String,
    pub remote_account_id: String,
    pub sync_cursor: String,
    pub folder_map_json: String,
    pub last_synced_at: i64,
    pub last_error: Option<String>,
    pub backfill_cursor: String,
    pub backfill_done: bool,
    pub remote_total: u64,
    pub resync_gen: i64,
    pub resync_active: bool,
    pub google_sub: String,
    pub granted_scopes: String,
    pub mail_enabled: bool,
    pub calendar_enabled: bool,
    pub calendar_last_error: Option<String>,
}

/// Idempotently creates or migrates the shared `accounts` table in `superapp.db`.
/// Safe to call from `MailDb::open`, `CalendarDb::open`, or `AccountsDb::open` in any order.
pub fn migrate_accounts_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    // Execute table creation and incremental ALTERs inside a single IMMEDIATE transaction when
    // outside a transaction (or savepoint when nested) so concurrent MailDb::open + CalendarDb::open
    // on first upgrade never race on duplicate ALTER COLUMN errors.
    let use_savepoint = !conn.is_autocommit();
    if use_savepoint {
        conn.execute_batch("SAVEPOINT accounts_migrate;")?;
    } else {
        conn.execute_batch("BEGIN IMMEDIATE;")?;
    }

    let mig_res = (|| -> Result<(), rusqlite::Error> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS accounts (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                email TEXT NOT NULL,
                display_name TEXT NOT NULL DEFAULT '',
                api_url TEXT NOT NULL DEFAULT '',
                upload_url TEXT NOT NULL DEFAULT '',
                download_url TEXT NOT NULL DEFAULT '',
                remote_account_id TEXT NOT NULL DEFAULT '',
                sync_cursor TEXT NOT NULL DEFAULT '',
                folder_map_json TEXT NOT NULL DEFAULT '{}',
                last_synced_at INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                backfill_cursor TEXT NOT NULL DEFAULT '',
                backfill_done INTEGER NOT NULL DEFAULT 0,
                remote_total INTEGER NOT NULL DEFAULT 0,
                resync_gen INTEGER NOT NULL DEFAULT 0,
                resync_active INTEGER NOT NULL DEFAULT 0,
                google_sub TEXT NOT NULL DEFAULT '',
                granted_scopes TEXT NOT NULL DEFAULT '',
                mail_enabled INTEGER NOT NULL DEFAULT 1,
                calendar_enabled INTEGER NOT NULL DEFAULT 0,
                calendar_last_error TEXT
            );",
        )?;

        let mut existing_cols = HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(accounts)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for col in rows.flatten() {
                existing_cols.insert(col);
            }
        }

        let required_migrations = [
            (
                "backfill_cursor",
                "ALTER TABLE accounts ADD COLUMN backfill_cursor TEXT NOT NULL DEFAULT ''",
            ),
            (
                "backfill_done",
                "ALTER TABLE accounts ADD COLUMN backfill_done INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "remote_total",
                "ALTER TABLE accounts ADD COLUMN remote_total INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "resync_gen",
                "ALTER TABLE accounts ADD COLUMN resync_gen INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "resync_active",
                "ALTER TABLE accounts ADD COLUMN resync_active INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "google_sub",
                "ALTER TABLE accounts ADD COLUMN google_sub TEXT NOT NULL DEFAULT ''",
            ),
            (
                "granted_scopes",
                "ALTER TABLE accounts ADD COLUMN granted_scopes TEXT NOT NULL DEFAULT ''",
            ),
            (
                "mail_enabled",
                "ALTER TABLE accounts ADD COLUMN mail_enabled INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "calendar_enabled",
                "ALTER TABLE accounts ADD COLUMN calendar_enabled INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "calendar_last_error",
                "ALTER TABLE accounts ADD COLUMN calendar_last_error TEXT",
            ),
        ];

        for (col, ddl) in required_migrations {
            if !existing_cols.contains(col)
                && let Err(err) = conn.execute_batch(ddl)
                && !err.to_string().to_ascii_lowercase().contains("duplicate column")
            {
                return Err(err);
            }
        }

        let cur_ver = app_migration_version(conn, "accounts").unwrap_or(0);
        if cur_ver < ACCOUNTS_SCHEMA_VERSION {
            let _ = set_app_migration_version(conn, "accounts", ACCOUNTS_SCHEMA_VERSION);
        }

        Ok(())
    })();

    match mig_res {
        Ok(()) => {
            if use_savepoint {
                conn.execute_batch("RELEASE SAVEPOINT accounts_migrate;")?;
            } else {
                conn.execute_batch("COMMIT;")?;
            }
            Ok(())
        }
        Err(e) => {
            if use_savepoint {
                let _ = conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT accounts_migrate; RELEASE SAVEPOINT accounts_migrate;",
                );
            } else {
                let _ = conn.execute_batch("ROLLBACK;");
            }
            Err(e)
        }
    }
}

fn map_account_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SharedAccountRow> {
    let p_str: String = row.get(1)?;
    Ok(SharedAccountRow {
        id: row.get(0)?,
        provider: MailProviderKind::from_str_lossy(&p_str).unwrap_or(MailProviderKind::Fastmail),
        email: row.get(2)?,
        display_name: row.get(3)?,
        api_url: row.get(4)?,
        upload_url: row.get(5)?,
        download_url: row.get(6)?,
        remote_account_id: row.get(7)?,
        sync_cursor: row.get(8)?,
        folder_map_json: row.get(9)?,
        last_synced_at: row.get(10)?,
        last_error: row.get(11)?,
        backfill_cursor: row.get(12)?,
        backfill_done: row.get::<_, i64>(13)? != 0,
        remote_total: row.get::<_, i64>(14)?.max(0) as u64,
        resync_gen: row.get(15)?,
        resync_active: row.get::<_, i64>(16)? != 0,
        google_sub: row.get(17)?,
        granted_scopes: row.get(18)?,
        mail_enabled: row.get::<_, i64>(19)? != 0,
        calendar_enabled: row.get::<_, i64>(20)? != 0,
        calendar_last_error: row.get(21)?,
    })
}

const SELECT_ACCOUNTS_SQL: &str = "SELECT id, provider, email, display_name, api_url, upload_url, download_url,
    remote_account_id, sync_cursor, folder_map_json, last_synced_at, last_error,
    backfill_cursor, backfill_done, remote_total, resync_gen, resync_active,
    google_sub, granted_scopes, mail_enabled, calendar_enabled, calendar_last_error
 FROM accounts";

pub fn list_accounts(conn: &Connection) -> Result<Vec<SharedAccountRow>, rusqlite::Error> {
    let sql = format!("{SELECT_ACCOUNTS_SQL} ORDER BY email ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_account_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_calendar_enabled_accounts(
    conn: &Connection,
) -> Result<Vec<SharedAccountRow>, rusqlite::Error> {
    let sql = format!(
        "{SELECT_ACCOUNTS_SQL} WHERE provider = 'gmail' AND calendar_enabled = 1 ORDER BY email ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_account_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_account(
    conn: &Connection,
    account_id: &str,
) -> Result<Option<SharedAccountRow>, rusqlite::Error> {
    let sql = format!("{SELECT_ACCOUNTS_SQL} WHERE id = ?1");
    conn.query_row(&sql, params![account_id], map_account_row)
        .optional()
}

pub fn find_account_by_google_sub(
    conn: &Connection,
    google_sub: &str,
) -> Result<Option<SharedAccountRow>, rusqlite::Error> {
    if google_sub.trim().is_empty() {
        return Ok(None);
    }
    let sql = format!("{SELECT_ACCOUNTS_SQL} WHERE provider = 'gmail' AND google_sub = ?1 LIMIT 1");
    conn.query_row(&sql, params![google_sub], map_account_row)
        .optional()
}

pub fn find_account_by_email(
    conn: &Connection,
    provider: MailProviderKind,
    email: &str,
) -> Result<Option<SharedAccountRow>, rusqlite::Error> {
    let sql = format!(
        "{SELECT_ACCOUNTS_SQL} WHERE provider = ?1 AND lower(email) = lower(?2) LIMIT 1"
    );
    conn.query_row(&sql, params![provider.as_str(), email], map_account_row)
        .optional()
}

/// Inserts or updates a Google account while preserving existing Mail sync cursors and IDs.
#[allow(clippy::too_many_arguments)]
pub fn upsert_google_account(
    conn: &Connection,
    account_id: &str,
    email: &str,
    display_name: &str,
    google_sub: &str,
    granted_scopes: &str,
    mail_enabled: bool,
    calendar_enabled: bool,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO accounts (
            id, provider, email, display_name, google_sub, granted_scopes,
            mail_enabled, calendar_enabled, calendar_last_error
         ) VALUES (?1, 'gmail', ?2, ?3, ?4, ?5, ?6, ?7, NULL)
         ON CONFLICT(id) DO UPDATE SET
            email = excluded.email,
            display_name = CASE
                WHEN excluded.display_name <> '' THEN excluded.display_name
                ELSE accounts.display_name
            END,
            google_sub = CASE
                WHEN excluded.google_sub <> '' THEN excluded.google_sub
                ELSE accounts.google_sub
            END,
            granted_scopes = CASE
                WHEN excluded.granted_scopes <> '' THEN excluded.granted_scopes
                ELSE accounts.granted_scopes
            END,
            mail_enabled = excluded.mail_enabled,
            calendar_enabled = excluded.calendar_enabled,
            calendar_last_error = NULL",
        params![
            account_id,
            email,
            display_name,
            google_sub,
            granted_scopes,
            i64::from(mail_enabled),
            i64::from(calendar_enabled),
        ],
    )?;
    Ok(())
}

pub fn set_account_services(
    conn: &Connection,
    account_id: &str,
    mail_enabled: bool,
    calendar_enabled: bool,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE accounts SET mail_enabled = ?2, calendar_enabled = ?3 WHERE id = ?1",
        params![
            account_id,
            i64::from(mail_enabled),
            i64::from(calendar_enabled)
        ],
    )?;
    Ok(())
}

pub fn set_account_calendar_error(
    conn: &Connection,
    account_id: &str,
    err: Option<&str>,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE accounts SET calendar_last_error = ?2 WHERE id = ?1",
        params![account_id, err],
    )?;
    Ok(())
}

/// Counts pending outgoing operations across Mail and Calendar (if those tables exist)
/// so disconnecting an account never silently drops queued sends/event mutations.
pub fn count_pending_ops_for_account(conn: &Connection, account_id: &str) -> (u64, u64) {
    let mail_ops: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pending_ops WHERE account_id = ?1",
            params![account_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as u64;
    let cal_ops: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM calendar_pending_ops
             WHERE account_id = ?1
               AND (state IN ('pending', 'running') OR (state = 'failed' AND uncertain = 1))",
            params![account_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as u64;
    (mail_ops, cal_ops)
}
