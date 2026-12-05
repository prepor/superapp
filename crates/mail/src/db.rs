//! Local SQLite persistence (WAL + FTS5) for accounts, aliases, threads, messages,
//! attachments, server-synced drafts, offline `pending_ops`, and cached remote images.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use superapp_core::mail_model::{
    DraftLifecycle, MailAccount, MailAlias, MailDraftRecord, MailFolder, MailHydration,
    MailInlinePart, MailMessageRecord, MailProviderKind, MailSyncPhase, MailThreadRecord,
    QuotedRichContent,
};
use superapp_core::ui::{AttachmentChip, DocMode, RichDoc};
use thiserror::Error;

use crate::html::DOC_VERSION;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type DbResult<T> = Result<T, DbError>;

#[derive(Clone, Debug)]
pub struct StoredAccountRow {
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
}

#[derive(Clone, Debug)]
pub struct PendingOpRow {
    pub id: i64,
    pub account_id: String,
    pub op_type: String,
    pub payload_json: String,
    pub effect_id: Option<u64>,
    pub attempts: i64,
    pub next_retry_at: i64,
}

pub type AttachmentLookup = (String, String, String, Option<String>);
pub type ReplyMessageContext = (String, String, MailMessageRecord, Option<String>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftSyncOutcome {
    /// Draft was updated to `SavedServer` (or only safe `remote_draft_id` updated on stale gen).
    Committed,
    /// Draft is currently `Sending` with the SAME `remote_draft_id` (e.g. Gmail in-place PUT):
    /// leave remote draft untouched so in-flight `drafts/send` is never deleted!
    IgnoreActiveSend,
    /// Draft was deleted, or is `Sending` with a DIFFERENT `remote_draft_id` (e.g. JMAP created a
    /// brand-new unused draft id): caller should discard the unused `remote_id`.
    DiscardOrphanRemote,
}

/// Result of [`MailDb::begin_draft_sync`].
#[derive(Debug, Clone)]
pub enum BeginDraftSyncOutcome {
    /// Draft persisted locally as `SyncingDraft` and ready to upload at generation `sync_gen`.
    ReadyToSync(Box<MailDraftRecord>, i64),
    /// Draft edits persisted locally as `Editing`; server upload deferred until forwarded
    /// attachments finish downloading.
    SavedLocallyPendingAttachments,
    /// Draft is already `QueuedSend` or `Sending`; save skipped.
    SkippedActiveSend,
}

pub struct MailDb {
    conn: Connection,
}

#[derive(Clone, Debug)]
pub struct MissingCidAttachment {
    pub account_id: String,
    pub message_id: String,
    pub remote_message_id: String,
    pub attachment_id: String,
    pub part_id: String,
    pub content_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ExternalBodyPart {
    pub id: String,
    pub account_id: String,
    pub message_id: String,
    pub remote_message_id: String,
    pub part_id: String,
    pub attachment_id: String,
    pub mime_type: String,
    pub content_type: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ImageCacheEntry {
    pub local_path: Option<String>,
    pub width: u16,
    pub height: u16,
    pub status: String,
}

impl MailDb {
    pub fn open(path: &Path) -> DbResult<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        let db = Self { conn };
        db.init_pragmas_and_schema()?;
        Ok(db)
    }

    pub fn open_in_memory() -> DbResult<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.init_pragmas_and_schema()?;
        Ok(db)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn init_pragmas_and_schema(&self) -> DbResult<()> {
        self.conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;

        superapp_accounts::migrate_accounts_schema(&self.conn)?;

        self.conn.execute_batch(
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
                resync_active INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS aliases (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                remote_id TEXT NOT NULL DEFAULT '',
                email TEXT NOT NULL,
                display_name TEXT NOT NULL DEFAULT '',
                is_default INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                remote_thread_id TEXT NOT NULL,
                folder TEXT NOT NULL DEFAULT 'inbox',
                subject TEXT NOT NULL DEFAULT '',
                snippet TEXT NOT NULL DEFAULT '',
                from_name TEXT NOT NULL DEFAULT '',
                from_email TEXT NOT NULL DEFAULT '',
                last_message_at INTEGER NOT NULL DEFAULT 0,
                unread INTEGER NOT NULL DEFAULT 0,
                starred INTEGER NOT NULL DEFAULT 0,
                has_attachments INTEGER NOT NULL DEFAULT 0,
                has_draft INTEGER NOT NULL DEFAULT 0,
                synced_gen INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_threads_folder_time ON threads(folder, last_message_at DESC);
            CREATE INDEX IF NOT EXISTS idx_threads_account_remote ON threads(account_id, remote_thread_id);

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                remote_message_id TEXT NOT NULL,
                rfc_message_id TEXT,
                in_reply_to TEXT,
                references_hdr TEXT,
                from_name TEXT NOT NULL DEFAULT '',
                from_email TEXT NOT NULL DEFAULT '',
                reply_to TEXT,
                to_json TEXT NOT NULL DEFAULT '[]',
                cc_json TEXT NOT NULL DEFAULT '[]',
                date_ms INTEGER NOT NULL DEFAULT 0,
                is_unread INTEGER NOT NULL DEFAULT 0,
                is_starred INTEGER NOT NULL DEFAULT 0,
                is_draft INTEGER NOT NULL DEFAULT 0,
                folder TEXT NOT NULL DEFAULT '',
                subject TEXT NOT NULL DEFAULT '',
                body_plain TEXT NOT NULL DEFAULT '',
                body_html_raw TEXT,
                reader_doc_json TEXT,
                original_doc_json TEXT,
                doc_version INTEGER NOT NULL DEFAULT 0,
                list_unsubscribe TEXT,
                list_unsubscribe_post TEXT,
                synced_gen INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_messages_thread_date ON messages(thread_id, date_ms ASC);
            CREATE INDEX IF NOT EXISTS idx_messages_account_remote ON messages(account_id, remote_message_id);

            CREATE TABLE IF NOT EXISTS attachments (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                part_id TEXT NOT NULL DEFAULT '',
                content_id TEXT,
                filename TEXT NOT NULL DEFAULT '',
                mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
                size_bytes INTEGER NOT NULL DEFAULT 0,
                is_inline INTEGER NOT NULL DEFAULT 0,
                local_path TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_attachments_msg ON attachments(message_id);

            CREATE TABLE IF NOT EXISTS external_body_parts (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                part_id TEXT NOT NULL DEFAULT '',
                attachment_id TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                content_type TEXT NOT NULL DEFAULT '',
                size_bytes INTEGER NOT NULL DEFAULT 0,
                resolved INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_ext_body_msg ON external_body_parts(message_id);

            CREATE TABLE IF NOT EXISTS drafts (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                alias_id TEXT NOT NULL DEFAULT '',
                from_address TEXT NOT NULL DEFAULT '',
                from_name TEXT NOT NULL DEFAULT '',
                remote_draft_id TEXT,
                remote_thread_id TEXT,
                thread_id TEXT,
                in_reply_to TEXT,
                references_hdr TEXT,
                to_addrs TEXT NOT NULL DEFAULT '',
                cc_addrs TEXT NOT NULL DEFAULT '',
                subject TEXT NOT NULL DEFAULT '',
                body_plain TEXT NOT NULL DEFAULT '',
                quoted_json TEXT NOT NULL DEFAULT '{}',
                include_quoted INTEGER NOT NULL DEFAULT 1,
                attachments_json TEXT NOT NULL DEFAULT '[]',
                lifecycle TEXT NOT NULL DEFAULT 'editing',
                send_after_ms INTEGER,
                updated_at INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );

            CREATE TABLE IF NOT EXISTS pending_ops (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                account_id TEXT NOT NULL,
                op_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                effect_id INTEGER,
                created_at INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                next_retry_at INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_pending_ops_retry ON pending_ops(next_retry_at ASC);

            CREATE TABLE IF NOT EXISTS images (
                url_hash TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                local_path TEXT,
                width INTEGER NOT NULL DEFAULT 0,
                height INTEGER NOT NULL DEFAULT 0,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'pending',
                last_accessed_at INTEGER NOT NULL DEFAULT 0
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                message_id UNINDEXED,
                thread_id UNINDEXED,
                subject,
                from_name,
                from_email,
                to_text,
                body_plain
            );",
        )?;
        // Gate one-time schema migrations via per-app `app_migrations` (unified superapp.db)
        // with legacy `PRAGMA user_version` fallback so migrated mail.db files stay seamless.
        let _ = superapp_storage::init_meta_tables(&self.conn);
        let pragma_ver: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        let app_ver: i64 = superapp_storage::app_migration_version(&self.conn, "mail").unwrap_or(0);
        let user_version = pragma_ver.max(app_ver);
        if user_version < 2 {
            let _ = self.conn.execute(
                "ALTER TABLE messages ADD COLUMN folder TEXT NOT NULL DEFAULT ''",
                [],
            );
            let _ = self.conn.execute(
                "UPDATE messages
                 SET folder = COALESCE((SELECT folder FROM threads WHERE threads.id = messages.thread_id), '')
                 WHERE folder = ''",
                [],
            );
            let _ = self.conn.execute("PRAGMA user_version = 2", []);
        }
        if user_version < 3 {
            let _ = self.conn.execute(
                "ALTER TABLE accounts ADD COLUMN backfill_cursor TEXT NOT NULL DEFAULT ''",
                [],
            );
            let _ = self.conn.execute(
                "ALTER TABLE accounts ADD COLUMN backfill_done INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute(
                "ALTER TABLE accounts ADD COLUMN remote_total INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute("PRAGMA user_version = 3", []);
        }
        if user_version < 4 {
            let _ = self.conn.execute(
                "ALTER TABLE accounts ADD COLUMN resync_gen INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute(
                "ALTER TABLE accounts ADD COLUMN resync_active INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute(
                "ALTER TABLE threads ADD COLUMN synced_gen INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute(
                "ALTER TABLE messages ADD COLUMN synced_gen INTEGER NOT NULL DEFAULT 0",
                [],
            );
            let _ = self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS external_body_parts (
                    id TEXT PRIMARY KEY,
                    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                    part_id TEXT NOT NULL DEFAULT '',
                    attachment_id TEXT NOT NULL,
                    mime_type TEXT NOT NULL,
                    content_type TEXT NOT NULL DEFAULT '',
                    size_bytes INTEGER NOT NULL DEFAULT 0,
                    resolved INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_ext_body_msg ON external_body_parts(message_id);",
            );
            let _ = self.conn.execute("PRAGMA user_version = 4", []);
        }
        if user_version < 5 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS db_rev (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    seq INTEGER NOT NULL DEFAULT 0
                );
                INSERT OR IGNORE INTO db_rev (id, seq) VALUES (1, 0);
                CREATE TRIGGER IF NOT EXISTS trg_rev_accounts_ins AFTER INSERT ON accounts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_accounts_upd AFTER UPDATE ON accounts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_accounts_del AFTER DELETE ON accounts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_aliases_ins AFTER INSERT ON aliases BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_aliases_upd AFTER UPDATE ON aliases BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_aliases_del AFTER DELETE ON aliases BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_threads_ins AFTER INSERT ON threads BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_threads_upd AFTER UPDATE ON threads BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_threads_del AFTER DELETE ON threads BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_messages_ins AFTER INSERT ON messages BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_messages_upd AFTER UPDATE ON messages BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_messages_del AFTER DELETE ON messages BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_attachments_ins AFTER INSERT ON attachments BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_attachments_upd AFTER UPDATE ON attachments BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_attachments_del AFTER DELETE ON attachments BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_ext_body_ins AFTER INSERT ON external_body_parts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_ext_body_upd AFTER UPDATE ON external_body_parts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_ext_body_del AFTER DELETE ON external_body_parts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_drafts_ins AFTER INSERT ON drafts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_drafts_upd AFTER UPDATE ON drafts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_drafts_del AFTER DELETE ON drafts BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_pending_ops_ins AFTER INSERT ON pending_ops BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_pending_ops_upd AFTER UPDATE ON pending_ops BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_pending_ops_del AFTER DELETE ON pending_ops BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_images_ins AFTER INSERT ON images BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_images_upd AFTER UPDATE ON images BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;
                CREATE TRIGGER IF NOT EXISTS trg_rev_images_del AFTER DELETE ON images BEGIN UPDATE db_rev SET seq = seq + 1 WHERE id = 1; END;",
            )?;
            let _ = self.conn.execute("PRAGMA user_version = 5", []);
        }
        if user_version < 6 {
            let _ = self.conn.execute(
                "ALTER TABLE messages ADD COLUMN subject TEXT NOT NULL DEFAULT ''",
                [],
            );
            self.with_transaction(|tx| {
                // Backfill per-message subject from existing FTS index.
                tx.conn.execute(
                    "UPDATE messages
                     SET subject = COALESCE(
                         (SELECT f.subject FROM messages_fts f WHERE f.message_id = messages.id),
                         ''
                     )
                     WHERE subject = ''",
                    [],
                )?;
                // Repair root messages whose subject was previously clobbered by a reply/draft's
                // `Re:` / `AW:` / `Fwd:` subject (when the thread had >1 message or a draft, and
                // the earliest non-draft message itself had no `in_reply_to`).
                let mut repair_stmt = tx.conn.prepare(
                    "SELECT m.id, m.subject
                     FROM messages m
                     WHERE m.is_draft = 0
                       AND (m.in_reply_to IS NULL OR TRIM(m.in_reply_to) = '')
                       AND m.id = (
                           SELECT m2.id FROM messages m2
                           WHERE m2.thread_id = m.thread_id AND m2.is_draft = 0
                           ORDER BY m2.date_ms ASC, m2.id ASC
                           LIMIT 1
                       )
                       AND (
                           (SELECT COUNT(*) FROM messages m3 WHERE m3.thread_id = m.thread_id) > 1
                           OR EXISTS (SELECT 1 FROM threads t WHERE t.id = m.thread_id AND t.has_draft = 1)
                       )",
                )?;
                let to_repair: Vec<(String, String)> = repair_stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(repair_stmt);
                for (mid, subj) in to_repair {
                    let stripped = strip_reply_or_fwd_prefix(&subj);
                    if !stripped.is_empty() && stripped != subj {
                        tx.conn.execute(
                            "UPDATE messages SET subject = ?2 WHERE id = ?1",
                            params![&mid, &stripped],
                        )?;
                        tx.conn.execute(
                            "UPDATE messages_fts SET subject = ?2 WHERE message_id = ?1",
                            params![&mid, &stripped],
                        )?;
                    }
                }
                // Re-aggregate all existing threads cleanly (drafts never overwrite thread title/sender/snippet/date;
                // root message subject stays canonical; Inbox threads show external correspondent).
                let mut tids_stmt = tx.conn.prepare("SELECT id FROM threads")?;
                let tids: Vec<String> = tids_stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(tids_stmt);
                for tid in tids {
                    tx.recompute_thread_metadata(&tid)?;
                }
                Ok(())
            })?;
            let _ = self.conn.execute("PRAGMA user_version = 6", []);
        }
        if user_version < 7 {
            // Re-run clean snippet & thread metadata normalization (strips raw markdown `[View in Your Browser](https://...)`
            // links and bare image URLs out of Inbox snippets across all cached threads).
            self.with_transaction(|tx| {
                let mut tids_stmt = tx.conn.prepare("SELECT id FROM threads")?;
                let tids: Vec<String> = tids_stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(tids_stmt);
                for tid in tids {
                    tx.recompute_thread_metadata(&tid)?;
                }
                Ok(())
            })?;
            let _ = self.conn.execute("PRAGMA user_version = 7", []);
            let _ = superapp_storage::set_app_migration_version(&self.conn, "mail", 7);
        }
        if user_version < 8 {
            // Migrate persisted RichDocs to the strict v6 schema (`DOC_VERSION = 6`, no legacy serde defaults):
            // 1) Invalidate stale cached message RichDoc JSON so rows with `body_html_raw` rebuild cleanly
            //    from source HTML (top-25 on startup + lazily on open/hydrate/reply) and plain-only rows
            //    advance to `DOC_VERSION`.
            // 2) Re-parse persisted `drafts.quoted_json` `preview_doc` fields from `quoted.html` so no
            //    draft loses its quoted content on strict deserialization.
            self.with_transaction(|tx| {
                tx.conn.execute(
                    "UPDATE messages
                     SET reader_doc_json = NULL,
                         original_doc_json = NULL,
                         doc_version = CASE WHEN body_html_raw IS NULL THEN ?1 ELSE doc_version END
                     WHERE doc_version < ?1
                       AND (reader_doc_json IS NOT NULL OR original_doc_json IS NOT NULL OR body_html_raw IS NULL)",
                    params![DOC_VERSION as i64],
                )?;

                let ready_cache = tx.ready_images_map()?;
                let mut draft_stmt = tx.conn.prepare(
                    "SELECT id, quoted_json FROM drafts WHERE quoted_json != '{}' AND quoted_json != ''",
                )?;
                let draft_rows: Vec<(String, String)> = draft_stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(draft_stmt);

                for (draft_id, raw_quoted) in draft_rows {
                    if serde_json::from_str::<QuotedRichContent>(&raw_quoted).is_ok() {
                        continue;
                    }
                    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw_quoted) else {
                        continue;
                    };
                    let Some(obj) = val.as_object_mut() else {
                        continue;
                    };
                    if obj.get("preview_doc").is_some_and(|v| !v.is_null()) {
                        let cid_paths: HashMap<String, String> = obj
                            .get("inline_parts")
                            .and_then(|v| {
                                serde_json::from_value::<Vec<MailInlinePart>>(v.clone()).ok()
                            })
                            .unwrap_or_default()
                            .into_iter()
                            .map(|p| (crate::html::normalize_cid(&p.content_id), p.local_path))
                            .collect();
                        let html_opt = obj
                            .get("html")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let new_preview = if let Some(html) = html_opt {
                            let resolver = crate::html::ImageResolver {
                                cid_paths,
                                remote_cache: ready_cache.clone(),
                            };
                            let doc =
                                crate::html::parse_email_html(html, DocMode::Original, &resolver)
                                    .doc;
                            serde_json::to_value(&doc)?
                        } else {
                            serde_json::Value::Null
                        };
                        obj.insert("preview_doc".to_string(), new_preview);
                        if serde_json::from_value::<QuotedRichContent>(val.clone()).is_ok() {
                            let updated_json = serde_json::to_string(&val)?;
                            tx.conn.execute(
                                "UPDATE drafts SET quoted_json = ?2 WHERE id = ?1",
                                params![draft_id, updated_json],
                            )?;
                        }
                    }
                }
                superapp_storage::set_app_migration_version(&tx.conn, "mail", 8)
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                Ok(())
            })?;
            let _ = self.conn.execute("PRAGMA user_version = 8", []);
        } else if app_ver < user_version {
            let _ = superapp_storage::set_app_migration_version(&self.conn, "mail", user_version);
        }
        Ok(())
    }

    /// Returns the monotonic SQLite DB write revision incremented automatically via triggers on
    /// every INSERT/UPDATE/DELETE to any snapshot-visible table (`accounts`, `aliases`, `threads`,
    /// `messages`, `attachments`, `external_body_parts`, `drafts`, `pending_ops`, `images`).
    pub fn current_write_rev(&self) -> DbResult<u64> {
        let rev: i64 = self
            .conn
            .query_row("SELECT seq FROM db_rev WHERE id = 1", [], |r| r.get(0))?;
        Ok(rev.max(0) as u64)
    }

    /// Executes `f` inside a single SQLite WAL MVCC read transaction (`BEGIN DEFERRED`) paired
    /// atomically with `current_write_rev()` from that exact snapshot.
    pub fn with_read_snapshot<T>(
        &self,
        f: impl FnOnce(&Self) -> DbResult<T>,
    ) -> DbResult<(u64, T)> {
        self.conn.execute_batch("BEGIN DEFERRED;")?;
        let res = (|| {
            let rev = self.current_write_rev()?;
            let val = f(self)?;
            Ok((rev, val))
        })();
        match res {
            Ok(ok) => {
                let _ = self.conn.execute_batch("COMMIT;");
                Ok(ok)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }

    pub fn upsert_account(&self, acc: &StoredAccountRow) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO accounts (
                id, provider, email, display_name, api_url, upload_url, download_url,
                remote_account_id, sync_cursor, folder_map_json, last_synced_at, last_error,
                backfill_cursor, backfill_done, remote_total, resync_gen, resync_active
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(id) DO UPDATE SET
                provider=excluded.provider,
                email=excluded.email,
                display_name=excluded.display_name,
                api_url=excluded.api_url,
                upload_url=excluded.upload_url,
                download_url=excluded.download_url,
                remote_account_id=excluded.remote_account_id,
                folder_map_json=CASE
                    WHEN excluded.folder_map_json != '' AND excluded.folder_map_json != '{}' THEN excluded.folder_map_json
                    ELSE accounts.folder_map_json
                END,
                last_error=NULL",
            params![
                acc.id,
                acc.provider.as_str(),
                acc.email,
                acc.display_name,
                acc.api_url,
                acc.upload_url,
                acc.download_url,
                acc.remote_account_id,
                acc.sync_cursor,
                acc.folder_map_json,
                acc.last_synced_at,
                acc.last_error,
                acc.backfill_cursor,
                if acc.backfill_done { 1i64 } else { 0i64 },
                acc.remote_total as i64,
                acc.resync_gen,
                if acc.resync_active { 1i64 } else { 0i64 },
            ],
        )?;
        Ok(())
    }

    pub fn update_account_sync(
        &self,
        account_id: &str,
        sync_cursor: &str,
        last_synced_at: i64,
        last_error: Option<&str>,
    ) -> DbResult<()> {
        self.conn.execute(
            "UPDATE accounts SET sync_cursor = ?2, last_synced_at = ?3, last_error = ?4 WHERE id = ?1",
            params![account_id, sync_cursor, last_synced_at, last_error],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_account_backfill(
        &self,
        account_id: &str,
        backfill_cursor: &str,
        backfill_done: bool,
        remote_total: u64,
        sync_cursor: Option<&str>,
        last_synced_at: i64,
        last_error: Option<&str>,
    ) -> DbResult<()> {
        if let Some(sc) = sync_cursor {
            self.conn.execute(
                "UPDATE accounts
                 SET backfill_cursor = ?2,
                     backfill_done = ?3,
                     remote_total = CASE WHEN ?4 > 0 THEN ?4 ELSE remote_total END,
                     sync_cursor = ?5,
                     last_synced_at = ?6,
                     last_error = ?7
                 WHERE id = ?1",
                params![
                    account_id,
                    backfill_cursor,
                    if backfill_done { 1i64 } else { 0i64 },
                    remote_total as i64,
                    sc,
                    last_synced_at,
                    last_error,
                ],
            )?;
        } else {
            self.conn.execute(
                "UPDATE accounts
                 SET backfill_cursor = ?2,
                     backfill_done = ?3,
                     remote_total = CASE WHEN ?4 > 0 THEN ?4 ELSE remote_total END,
                     last_synced_at = ?5,
                     last_error = ?6
                 WHERE id = ?1",
                params![
                    account_id,
                    backfill_cursor,
                    if backfill_done { 1i64 } else { 0i64 },
                    remote_total as i64,
                    last_synced_at,
                    last_error,
                ],
            )?;
        }
        Ok(())
    }

    pub fn update_account_error(
        &self,
        account_id: &str,
        last_synced_at: i64,
        last_error: Option<&str>,
    ) -> DbResult<()> {
        self.conn.execute(
            "UPDATE accounts SET last_synced_at = ?2, last_error = ?3 WHERE id = ?1",
            params![account_id, last_synced_at, last_error],
        )?;
        Ok(())
    }

    /// Persistent, resumable non-destructive cursor reset for `NeedFullResync`:
    /// increments `resync_gen`, sets `resync_active = 1`, and resets cursors while keeping cached
    /// threads & all user/edited/failed drafts intact until the full resync finishes and prunes
    /// any message/thread with `synced_gen < resync_gen`.
    pub fn begin_full_resync(&self, account_id: &str) -> DbResult<i64> {
        self.conn.execute(
            "UPDATE accounts
             SET sync_cursor = '',
                 backfill_cursor = '',
                 backfill_done = 0,
                 resync_gen = resync_gen + 1,
                 resync_active = 1
             WHERE id = ?1",
            params![account_id],
        )?;
        let resync_gen: i64 = self
            .conn
            .query_row(
                "SELECT resync_gen FROM accounts WHERE id = ?1",
                params![account_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(resync_gen)
    }

    /// Backwards-compatible alias for `begin_full_resync`.
    pub fn reset_account_sync_cursors(&self, account_id: &str) -> DbResult<()> {
        let _ = self.begin_full_resync(account_id)?;
        Ok(())
    }

    /// Returns true if ANY remote message ID in `remote_ids` is present in `messages` with
    /// `synced_gen >= min_gen` (used by JMAP `anchorNotFound` to prove overlap).
    pub fn has_any_remote_message_synced(
        &self,
        account_id: &str,
        remote_ids: &[String],
        min_gen: i64,
    ) -> DbResult<bool> {
        if remote_ids.is_empty() {
            return Ok(false);
        }
        for chunk in remote_ids.chunks(250) {
            let placeholders = (0..chunk.len()).map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT 1 FROM messages WHERE account_id = ? AND synced_gen >= ? AND remote_message_id IN ({placeholders}) LIMIT 1"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 2);
            bind.push(&account_id);
            bind.push(&min_gen);
            for id in chunk {
                bind.push(id);
            }
            if stmt.query_row(bind.as_slice(), |_| Ok(())).optional()?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Resets sync cursors and clears ONLY clean server-mirror rows (`SavedServer` with no error),
    /// preserving locally created drafts and any edited/failed/in-flight server drafts.
    pub fn reset_account_sync_state(&self, account_id: &str) -> DbResult<()> {
        self.with_transaction(|tx| {
            tx.conn.execute(
                "DELETE FROM messages_fts WHERE thread_id IN (SELECT id FROM threads WHERE account_id = ?1)",
                params![account_id],
            )?;
            tx.conn.execute(
                "DELETE FROM threads WHERE account_id = ?1",
                params![account_id],
            )?;
            tx.conn.execute(
                "DELETE FROM drafts WHERE account_id = ?1 AND id LIKE 'srv-%'
                 AND lifecycle = '\"SavedServer\"' AND last_error IS NULL",
                params![account_id],
            )?;
            tx.conn.execute(
                "UPDATE accounts SET sync_cursor = '', backfill_cursor = '', backfill_done = 0 WHERE id = ?1",
                params![account_id],
            )?;
            Ok(())
        })
    }

    pub fn filter_missing_remote_message_ids(
        &self,
        account_id: &str,
        remote_ids: &[String],
    ) -> DbResult<Vec<String>> {
        if remote_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut present = HashSet::new();
        for chunk in remote_ids.chunks(250) {
            let placeholders = (0..chunk.len()).map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT remote_message_id FROM messages WHERE account_id = ? AND remote_message_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            bind.push(&account_id);
            for id in chunk {
                bind.push(id);
            }
            let rows = stmt.query_map(bind.as_slice(), |r| r.get::<_, String>(0))?;
            for row in rows {
                present.insert(row?);
            }
        }
        Ok(remote_ids
            .iter()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect())
    }

    pub fn filter_missing_remote_thread_ids(
        &self,
        account_id: &str,
        remote_ids: &[String],
    ) -> DbResult<Vec<String>> {
        if remote_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut present = HashSet::new();
        for chunk in remote_ids.chunks(250) {
            let placeholders = (0..chunk.len()).map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT remote_thread_id FROM threads WHERE account_id = ? AND remote_thread_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            bind.push(&account_id);
            for id in chunk {
                bind.push(id);
            }
            let rows = stmt.query_map(bind.as_slice(), |r| r.get::<_, String>(0))?;
            for row in rows {
                present.insert(row?);
            }
        }
        Ok(remote_ids
            .iter()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect())
    }

    pub fn count_account_stats(&self, account_id: &str) -> DbResult<(u64, u64, u64)> {
        let msgs: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE account_id = ?1",
            params![account_id],
            |r| r.get(0),
        )?;
        let threads: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM threads WHERE account_id = ?1",
            params![account_id],
            |r| r.get(0),
        )?;
        let pending: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pending_ops WHERE account_id = ?1",
            params![account_id],
            |r| r.get(0),
        )?;
        Ok((msgs.max(0) as u64, threads.max(0) as u64, pending.max(0) as u64))
    }

    /// Returns inline `cid:` parts for `thread_id` that have not yet been downloaded locally.
    pub fn get_missing_cid_attachments(
        &self,
        thread_id: &str,
    ) -> DbResult<Vec<MissingCidAttachment>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.account_id, m.id, m.remote_message_id, a.id, a.part_id, a.content_id, a.filename, a.mime_type, a.size_bytes
             FROM attachments a
             JOIN messages m ON m.id = a.message_id
             WHERE m.thread_id = ?1
               AND a.is_inline = 1
               AND a.content_id IS NOT NULL
               AND (a.local_path IS NULL OR a.local_path = '')",
        )?;
        let rows = stmt.query_map(params![thread_id], |r| {
            Ok(MissingCidAttachment {
                account_id: r.get(0)?,
                message_id: r.get(1)?,
                remote_message_id: r.get(2)?,
                attachment_id: r.get(3)?,
                part_id: r.get(4)?,
                content_id: r.get(5)?,
                filename: r.get(6)?,
                mime_type: r.get(7)?,
                size_bytes: r.get::<_, i64>(8)?.max(0) as u64,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn set_attachment_local_path(
        &self,
        attachment_id: &str,
        local_path: &str,
        fresh_part_id: Option<&str>,
    ) -> DbResult<()> {
        if let Some(pid) = fresh_part_id {
            self.conn.execute(
                "UPDATE attachments SET local_path = ?2, part_id = ?3 WHERE id = ?1",
                params![attachment_id, local_path, pid],
            )?;
        } else {
            self.conn.execute(
                "UPDATE attachments SET local_path = ?2 WHERE id = ?1",
                params![attachment_id, local_path],
            )?;
        }
        Ok(())
    }

    /// Re-parses stored raw HTML for `thread_id` only if any message in the thread was cached
    /// with an older `doc_version < DOC_VERSION`.
    pub fn rebuild_thread_rich_docs_if_stale(
        &self,
        thread_id: &str,
        images_dir: Option<&Path>,
    ) -> DbResult<bool> {
        let stale: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND body_html_raw IS NOT NULL AND doc_version < ?2",
            params![thread_id, DOC_VERSION as i64],
            |r| r.get(0),
        )?;
        if stale > 0 {
            self.rebuild_thread_rich_docs(thread_id, images_dir)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Rebuilds the newest `limit` threads whose messages have `doc_version < DOC_VERSION` so
    /// parser upgrades immediately refresh visible Inbox previews on startup.
    pub fn rebuild_recent_stale_docs(
        &self,
        limit: usize,
        images_dir: Option<&Path>,
    ) -> DbResult<usize> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT t.id FROM threads t
             JOIN messages m ON m.thread_id = t.id
             WHERE m.body_html_raw IS NOT NULL AND m.doc_version < ?1
             ORDER BY t.last_message_at DESC
             LIMIT ?2",
        )?;
        let tids: Vec<String> = stmt
            .query_map(params![DOC_VERSION as i64, limit as i64], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for tid in &tids {
            self.rebuild_thread_rich_docs(tid, images_dir)?;
        }
        Ok(tids.len())
    }

    /// Re-parses stored raw HTML for `thread_id` after on-demand `cid:` inline parts finish downloading
    /// (and re-caches any evicted inline `data:image/...` rasters when `images_dir` is provided).
    pub fn rebuild_thread_rich_docs(
        &self,
        thread_id: &str,
        images_dir: Option<&Path>,
    ) -> DbResult<()> {
        let mut ready_cache = self.ready_images_map()?;
        let mut stmt = self.conn.prepare(
            "SELECT id, body_plain, body_html_raw FROM messages WHERE thread_id = ?1 AND body_html_raw IS NOT NULL",
        )?;
        let msgs: Vec<(String, String, String)> = stmt
            .query_map(params![thread_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (mid, body_plain, raw_html) in msgs {
            // Clean up historical JMAP plain-text messages where RFC 8621 `htmlBody` mirrored `text/plain`.
            if !crate::html::looks_like_html(&raw_html) && raw_html.trim() == body_plain.trim() {
                self.conn.execute(
                    "UPDATE messages SET body_html_raw = NULL, reader_doc_json = NULL, original_doc_json = NULL, doc_version = ?2 WHERE id = ?1",
                    params![mid, DOC_VERSION as i64],
                )?;
                continue;
            }
            let parts = self.get_message_inline_parts(&mid)?;
            let cid_paths: HashMap<String, String> = parts
                .into_iter()
                .map(|p| (crate::html::normalize_cid(&p.content_id), p.local_path))
                .collect();
            let resolver = crate::html::ImageResolver {
                cid_paths: cid_paths.clone(),
                remote_cache: ready_cache.clone(),
            };
            let mut orig = crate::html::parse_email_html(&raw_html, DocMode::Original, &resolver);
            if let Some(img_dir) = images_dir {
                let mut re_cached = false;
                for (hash, data_uri) in &orig.inline_data_uris {
                    if ready_cache.contains_key(hash) {
                        continue;
                    }
                    if let crate::images::ImageFetchOutcome::Ready {
                        local_path,
                        width,
                        height,
                        size_bytes,
                        ..
                    } = crate::images::cache_data_raster_uri(hash, data_uri, img_dir)
                    {
                        let lp = local_path.to_string_lossy().into_owned();
                        let _ = self.upsert_image_cache(
                            hash,
                            "data:image",
                            Some(&lp),
                            width,
                            height,
                            size_bytes,
                            "ready",
                        );
                        ready_cache.insert(hash.clone(), (lp, width, height));
                        re_cached = true;
                    }
                }
                if re_cached {
                    let resolver2 = crate::html::ImageResolver {
                        cid_paths,
                        remote_cache: ready_cache.clone(),
                    };
                    orig = crate::html::parse_email_html(&raw_html, DocMode::Original, &resolver2);
                }
            }
            let orig_json = serde_json::to_string(&orig.doc)?;
            self.conn.execute(
                "UPDATE messages SET reader_doc_json = NULL, original_doc_json = ?2, doc_version = ?3 WHERE id = ?1",
                params![mid, orig_json, DOC_VERSION as i64],
            )?;
        }
        Ok(())
    }

    pub fn delete_account(&self, account_id: &str) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM drafts WHERE account_id = ?1", params![account_id])?;
        self.conn.execute(
            "DELETE FROM pending_ops WHERE account_id = ?1",
            params![account_id],
        )?;
        self.conn.execute(
            "DELETE FROM messages_fts WHERE thread_id IN (SELECT id FROM threads WHERE account_id = ?1)",
            params![account_id],
        )?;
        self.conn
            .execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
        Ok(())
    }

    pub fn list_accounts(&self) -> DbResult<Vec<StoredAccountRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, provider, email, display_name, api_url, upload_url, download_url,
                    remote_account_id, sync_cursor, folder_map_json, last_synced_at, last_error,
                    backfill_cursor, backfill_done, remote_total, resync_gen, resync_active
             FROM accounts ORDER BY email ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let p_str: String = row.get(1)?;
            Ok(StoredAccountRow {
                id: row.get(0)?,
                provider: MailProviderKind::from_str_lossy(&p_str)
                    .unwrap_or(MailProviderKind::Fastmail),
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
                resync_gen: row.get::<_, i64>(15)?,
                resync_active: row.get::<_, i64>(16)? != 0,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_account(&self, account_id: &str) -> DbResult<Option<StoredAccountRow>> {
        Ok(self
            .list_accounts()?
            .into_iter()
            .find(|a| a.id == account_id))
    }

    pub fn replace_aliases(&self, account_id: &str, aliases: &[MailAlias]) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM aliases WHERE account_id = ?1", params![account_id])?;
        for al in aliases {
            self.conn.execute(
                "INSERT INTO aliases (id, account_id, remote_id, email, display_name, is_default)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    al.id,
                    account_id,
                    al.remote_id,
                    al.email,
                    al.display_name,
                    i64::from(al.is_default),
                ],
            )?;
        }
        Ok(())
    }

    pub fn list_aliases(&self, account_id: Option<&str>) -> DbResult<Vec<MailAlias>> {
        let mut out = Vec::new();
        let sql = if account_id.is_some() {
            "SELECT id, account_id, remote_id, email, display_name, is_default FROM aliases WHERE account_id = ?1 ORDER BY is_default DESC, email ASC"
        } else {
            "SELECT id, account_id, remote_id, email, display_name, is_default FROM aliases ORDER BY is_default DESC, email ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| {
            Ok(MailAlias {
                id: row.get(0)?,
                account_id: row.get(1)?,
                remote_id: row.get(2)?,
                email: row.get(3)?,
                display_name: row.get(4)?,
                is_default: row.get::<_, i64>(5)? != 0,
            })
        };
        if let Some(aid) = account_id {
            for r in stmt.query_map(params![aid], map_row)? {
                out.push(r?);
            }
        } else {
            for r in stmt.query_map([], map_row)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn upsert_thread(&self, thread: &MailThreadRecord) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO threads (
                id, account_id, remote_thread_id, folder, subject, snippet,
                from_name, from_email, last_message_at, unread, starred, has_attachments, has_draft, synced_gen
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                COALESCE((SELECT resync_gen FROM accounts WHERE id = ?2), 0)
             )
             ON CONFLICT(id) DO UPDATE SET
                folder=excluded.folder,
                subject=CASE
                    WHEN threads.subject = '' OR threads.subject = '(no subject)' THEN excluded.subject
                    ELSE threads.subject
                END,
                snippet=excluded.snippet,
                from_name=excluded.from_name,
                from_email=excluded.from_email,
                last_message_at=excluded.last_message_at,
                unread=excluded.unread,
                starred=excluded.starred,
                has_attachments=excluded.has_attachments,
                has_draft=excluded.has_draft,
                synced_gen=MAX(threads.synced_gen, excluded.synced_gen)",
            params![
                thread.id,
                thread.account_id,
                thread.remote_thread_id,
                thread.folder.as_str(),
                thread.subject,
                thread.snippet,
                thread.from_name,
                thread.from_email,
                thread.last_message_at,
                i64::from(thread.unread),
                i64::from(thread.starred),
                i64::from(thread.has_attachments),
                i64::from(thread.has_draft),
            ],
        )?;
        Ok(())
    }

    pub fn upsert_message(
        &self,
        msg: &MailMessageRecord,
        thread_subject: &str,
        body_html_raw: Option<&str>,
        msg_folder: Option<MailFolder>,
    ) -> DbResult<()> {
        let to_json = serde_json::to_string(&msg.to)?;
        let cc_json = serde_json::to_string(&msg.cc)?;
        let reader_json = msg
            .reader_doc
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let orig_json = msg
            .original_doc
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let folder_str = msg_folder.map(MailFolder::as_str).unwrap_or("");

        self.conn.execute(
            "INSERT INTO messages (
                id, thread_id, account_id, remote_message_id, rfc_message_id, in_reply_to, references_hdr,
                from_name, from_email, reply_to, to_json, cc_json, date_ms, is_unread, is_starred, is_draft,
                folder, subject, body_plain, body_html_raw, reader_doc_json, original_doc_json, doc_version,
                list_unsubscribe, list_unsubscribe_post, synced_gen
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21, ?22, ?23,
                ?24, ?25,
                COALESCE((SELECT resync_gen FROM accounts WHERE id = ?3), 0)
             )
             ON CONFLICT(id) DO UPDATE SET
                thread_id=excluded.thread_id,
                rfc_message_id=excluded.rfc_message_id,
                in_reply_to=excluded.in_reply_to,
                references_hdr=excluded.references_hdr,
                from_name=excluded.from_name,
                from_email=excluded.from_email,
                reply_to=excluded.reply_to,
                to_json=excluded.to_json,
                cc_json=excluded.cc_json,
                date_ms=excluded.date_ms,
                is_unread=excluded.is_unread,
                is_starred=excluded.is_starred,
                is_draft=excluded.is_draft,
                folder=CASE WHEN excluded.folder != '' THEN excluded.folder ELSE messages.folder END,
                subject=CASE WHEN excluded.subject != '' THEN excluded.subject ELSE messages.subject END,
                body_plain=CASE WHEN excluded.body_plain != '' THEN excluded.body_plain ELSE messages.body_plain END,
                body_html_raw=COALESCE(excluded.body_html_raw, messages.body_html_raw),
                reader_doc_json=COALESCE(excluded.reader_doc_json, messages.reader_doc_json),
                original_doc_json=COALESCE(excluded.original_doc_json, messages.original_doc_json),
                doc_version=excluded.doc_version,
                list_unsubscribe=excluded.list_unsubscribe,
                list_unsubscribe_post=excluded.list_unsubscribe_post,
                synced_gen=MAX(messages.synced_gen, excluded.synced_gen)",
            params![
                msg.id,
                msg.thread_id,
                msg.account_id,
                msg.remote_message_id,
                msg.rfc_message_id,
                msg.in_reply_to,
                msg.references,
                msg.from_name,
                msg.from_email,
                msg.reply_to,
                to_json,
                cc_json,
                msg.date_ms,
                i64::from(msg.unread),
                i64::from(msg.starred),
                i64::from(msg.is_draft),
                folder_str,
                thread_subject.trim(),
                msg.body_plain,
                body_html_raw,
                reader_json,
                orig_json,
                i64::from(DOC_VERSION),
                msg.list_unsubscribe,
                msg.list_unsubscribe_post,
            ],
        )?;

        // Refresh FTS5 row for this message.
        self.conn.execute(
            "DELETE FROM messages_fts WHERE message_id = ?1",
            params![msg.id],
        )?;
        let to_text = msg.to.join(" ");
        self.conn.execute(
            "INSERT INTO messages_fts (message_id, thread_id, subject, from_name, from_email, to_text, body_plain)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                msg.id,
                msg.thread_id,
                thread_subject,
                msg.from_name,
                msg.from_email,
                to_text,
                msg.body_plain,
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_attachment(
        &self,
        id: &str,
        message_id: &str,
        part_id: &str,
        content_id: Option<&str>,
        filename: &str,
        mime_type: &str,
        size_bytes: u64,
        is_inline: bool,
        local_path: Option<&str>,
    ) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO attachments (id, message_id, part_id, content_id, filename, mime_type, size_bytes, is_inline, local_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                part_id=excluded.part_id,
                content_id=excluded.content_id,
                filename=excluded.filename,
                mime_type=excluded.mime_type,
                size_bytes=excluded.size_bytes,
                is_inline=excluded.is_inline,
                local_path=COALESCE(excluded.local_path, attachments.local_path)",
            params![
                id,
                message_id,
                part_id,
                content_id,
                filename,
                mime_type,
                size_bytes as i64,
                i64::from(is_inline),
                local_path,
            ],
        )?;
        Ok(())
    }

    pub fn get_message_raw_html(&self, message_id: &str) -> DbResult<Option<(String, String)>> {
        let row = self
            .conn
            .query_row(
                "SELECT t.subject, m.body_html_raw
                 FROM messages m JOIN threads t ON t.id = m.thread_id
                 WHERE m.id = ?1",
                params![message_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        Ok(row.and_then(|(s, h)| h.map(|html| (s, html))))
    }

    pub fn with_transaction<T>(&self, f: impl FnOnce(&Self) -> DbResult<T>) -> DbResult<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn delete_account_and_collect_files(&self, account_id: &str) -> DbResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.local_path FROM attachments a
             JOIN messages m ON m.id = a.message_id
             WHERE m.account_id = ?1 AND a.local_path IS NOT NULL",
        )?;
        let paths: Vec<String> = stmt
            .query_map(params![account_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        self.delete_account(account_id)?;
        Ok(paths)
    }

    pub fn set_thread_folder(&self, thread_ids: &[String], folder: MailFolder) -> DbResult<()> {
        for tid in thread_ids {
            self.conn.execute(
                "UPDATE threads SET folder = ?2 WHERE id = ?1",
                params![tid, folder.as_str()],
            )?;
            // Keep per-message folder in sync (preserving `sent` copies when archiving/restoring).
            if matches!(folder, MailFolder::Archive | MailFolder::Inbox) {
                self.conn.execute(
                    "UPDATE messages SET folder = ?2 WHERE thread_id = ?1 AND is_draft = 0 AND folder != 'sent'",
                    params![tid, folder.as_str()],
                )?;
            } else {
                self.conn.execute(
                    "UPDATE messages SET folder = ?2 WHERE thread_id = ?1 AND is_draft = 0",
                    params![tid, folder.as_str()],
                )?;
            }
        }
        Ok(())
    }

    pub fn set_thread_flags(
        &self,
        thread_ids: &[String],
        unread: Option<bool>,
        starred: Option<bool>,
    ) -> DbResult<()> {
        for tid in thread_ids {
            if let Some(u) = unread {
                self.conn.execute(
                    "UPDATE threads SET unread = ?2 WHERE id = ?1",
                    params![tid, i64::from(u)],
                )?;
                self.conn.execute(
                    "UPDATE messages SET is_unread = ?2 WHERE thread_id = ?1",
                    params![tid, i64::from(u)],
                )?;
            }
            if let Some(s) = starred {
                self.conn.execute(
                    "UPDATE threads SET starred = ?2 WHERE id = ?1",
                    params![tid, i64::from(s)],
                )?;
            }
        }
        Ok(())
    }

    pub fn delete_threads(&self, thread_ids: &[String]) -> DbResult<()> {
        for tid in thread_ids {
            self.conn
                .execute("DELETE FROM messages_fts WHERE thread_id = ?1", params![tid])?;
            self.conn
                .execute("DELETE FROM threads WHERE id = ?1", params![tid])?;
        }
        Ok(())
    }

    /// Reconciles cached threads & messages for `account_id` after a persistent full resync
    /// (`resync_gen`), pruning ANY message or thread with `synced_gen < resync_gen` (including
    /// deleted messages inside surviving threads!), recomputing surviving thread metadata,
    /// protecting all active/edited/failed/in-flight drafts, and clearing `resync_active = 0`.
    pub fn finish_full_resync_prune(&self, account_id: &str, resync_gen: i64) -> DbResult<()> {
        let mut msg_stmt = self.conn.prepare(
            "SELECT id, thread_id, remote_message_id FROM messages
             WHERE account_id = ?1 AND synced_gen < ?2",
        )?;
        let stale_msgs: Vec<(String, String, String)> = msg_stmt
            .query_map(params![account_id, resync_gen], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut affected_threads: HashSet<String> = HashSet::new();
        for (local_mid, tid, remote_mid) in stale_msgs {
            self.conn.execute(
                "DELETE FROM messages_fts WHERE message_id = ?1",
                params![&local_mid],
            )?;
            self.conn
                .execute("DELETE FROM messages WHERE id = ?1", params![&local_mid])?;
            self.cleanup_destroyed_remote_draft(account_id, &remote_mid);
            affected_threads.insert(tid);
        }
        for tid in affected_threads {
            self.recompute_thread_metadata(&tid)?;
        }

        let mut thr_stmt = self
            .conn
            .prepare("SELECT id FROM threads WHERE account_id = ?1 AND synced_gen < ?2")?;
        let stale_threads: Vec<String> = thr_stmt
            .query_map(params![account_id, resync_gen], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if !stale_threads.is_empty() {
            self.delete_threads(&stale_threads)?;
        }
        self.conn.execute(
            "UPDATE accounts SET resync_active = 0 WHERE id = ?1",
            params![account_id],
        )?;
        Ok(())
    }

    /// Removes local messages inside `thread_id` that are absent from an authoritative remote
    /// thread listing (e.g. Gmail `threads.get`), protecting active/edited/failed drafts.
    pub fn prune_thread_messages_not_in(
        &self,
        account_id: &str,
        thread_id: &str,
        keep_remote_mids: &HashSet<String>,
    ) -> DbResult<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, remote_message_id FROM messages WHERE thread_id = ?1")?;
        let stale: Vec<(String, String)> = stmt
            .query_map(params![thread_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, rmid)| !keep_remote_mids.contains(rmid))
            .collect();
        for (local_mid, remote_mid) in stale {
            self.conn.execute(
                "DELETE FROM messages_fts WHERE message_id = ?1",
                params![&local_mid],
            )?;
            self.conn
                .execute("DELETE FROM messages WHERE id = ?1", params![&local_mid])?;
            self.cleanup_destroyed_remote_draft(account_id, &remote_mid);
        }
        Ok(())
    }

    fn cleanup_destroyed_remote_draft(&self, account_id: &str, remote_msg_id: &str) {
        // Only remove clean, unmodified server mirrors (`SavedServer` with no error); NEVER delete
        // Editing, Failed, SyncingDraft, QueuedSend, Sending, or errored drafts!
        let _ = self.conn.execute(
            "DELETE FROM drafts WHERE account_id = ?1 AND (remote_draft_id = ?2 OR id = ?3)
             AND lifecycle = '\"SavedServer\"' AND last_error IS NULL",
            params![
                account_id,
                remote_msg_id,
                format!("srv-{account_id}-{remote_msg_id}")
            ],
        );
        // Clear stale remote_draft_id on protected Editing/Failed drafts so next autosave recreates cleanly.
        let _ = self.conn.execute(
            "UPDATE drafts SET remote_draft_id = NULL
             WHERE account_id = ?1 AND remote_draft_id = ?2
             AND lifecycle IN ('\"Editing\"', '\"Failed\"')",
            params![account_id, remote_msg_id],
        );
    }

    /// Deletes a single message by `(account_id, remote_msg_id)`, cleans up any clean mirror draft
    /// (protecting edited/failed/in-flight drafts), and recomputes (or deletes if empty) its parent thread.
    pub fn delete_message_and_recompute_thread(
        &self,
        account_id: &str,
        remote_msg_id: &str,
    ) -> DbResult<()> {
        let local_mid = format!("{account_id}:m:{remote_msg_id}");
        let thread_id: Option<String> = self
            .conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                params![&local_mid],
                |r| r.get(0),
            )
            .optional()?;
        self.conn
            .execute("DELETE FROM messages_fts WHERE message_id = ?1", params![&local_mid])?;
        self.conn
            .execute("DELETE FROM messages WHERE id = ?1", params![&local_mid])?;
        self.cleanup_destroyed_remote_draft(account_id, remote_msg_id);
        if let Some(tid) = thread_id {
            self.recompute_thread_metadata(&tid)?;
        }
        Ok(())
    }

    /// Immediately removes a locally cached draft message (`is_draft = 1`) matching
    /// `(account_id, remote_msg_id)` (e.g. upon user Discard) and recomputes its parent thread.
    pub fn delete_draft_message_if_present(
        &self,
        account_id: &str,
        remote_msg_id: &str,
    ) -> DbResult<()> {
        let local_mid = format!("{account_id}:m:{remote_msg_id}");
        let thread_id: Option<String> = self
            .conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1 AND is_draft = 1",
                params![&local_mid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(tid) = thread_id {
            self.conn.execute(
                "DELETE FROM messages_fts WHERE message_id = ?1",
                params![&local_mid],
            )?;
            self.conn.execute(
                "DELETE FROM messages WHERE id = ?1 AND is_draft = 1",
                params![&local_mid],
            )?;
            self.recompute_thread_metadata(&tid)?;
        }
        Ok(())
    }

    /// Re-aggregates thread metadata (`unread`, `starred`, `has_draft`, `has_attachments`,
    /// `last_message_at`, `subject`, `from_name`, `from_email`, `snippet`, `folder`) across ALL
    /// cached messages in `thread_id`, or deletes the thread if zero messages remain.
    ///
    /// Invariants:
    /// - Unsent drafts (`is_draft = 1`) NEVER alter `subject`, `from_name`, `from_email`, `snippet`,
    ///   `last_message_at`, `unread`, or `folder` whenever at least one non-draft message exists.
    /// - Thread `subject` stays canonical from the earliest non-draft message — never overwritten to
    ///   `Re:` / `AW:` / `Fwd:` by either a draft or a sent reply.
    /// - In non-`Sent` folders, `from_name` / `from_email` prefer the latest non-draft external
    ///   correspondent over the user's own account/alias address.
    pub fn recompute_thread_metadata(&self, thread_id: &str) -> DbResult<()> {
        struct MsgSummary {
            from_name: String,
            from_email: String,
            date_ms: i64,
            is_unread: bool,
            is_starred: bool,
            is_draft: bool,
            folder: String,
            subject: String,
            body_plain: String,
        }

        let mut stmt = self.conn.prepare(
            "SELECT from_name, from_email, date_ms, is_unread, is_starred, is_draft,
                    folder, subject, body_plain
             FROM messages
             WHERE thread_id = ?1
             ORDER BY date_ms ASC, id ASC",
        )?;
        let msgs: Vec<MsgSummary> = stmt
            .query_map(params![thread_id], |r| {
                Ok(MsgSummary {
                    from_name: r.get(0)?,
                    from_email: r.get(1)?,
                    date_ms: r.get(2)?,
                    is_unread: r.get::<_, i64>(3)? != 0,
                    is_starred: r.get::<_, i64>(4)? != 0,
                    is_draft: r.get::<_, i64>(5)? != 0,
                    folder: r.get(6)?,
                    subject: r.get(7)?,
                    body_plain: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        if msgs.is_empty() {
            self.delete_threads(&[thread_id.to_string()])?;
            return Ok(());
        }

        let non_drafts: Vec<&MsgSummary> = msgs.iter().filter(|m| !m.is_draft).collect();
        let has_non_draft = !non_drafts.is_empty();
        let effective: Vec<&MsgSummary> = if has_non_draft {
            non_drafts
        } else {
            msgs.iter().collect()
        };

        let has_draft = i64::from(msgs.iter().any(|m| m.is_draft));
        let unread = i64::from(if has_non_draft {
            effective.iter().any(|m| m.is_unread)
        } else {
            false
        });
        let starred = i64::from(effective.iter().any(|m| m.is_starred));
        let max_date = effective.iter().map(|m| m.date_ms).max().unwrap_or(0);

        let has_att: i64 = if has_non_draft {
            self.conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM attachments a JOIN messages m ON m.id = a.message_id
                    WHERE m.thread_id = ?1 AND m.is_draft = 0 AND a.is_inline = 0
                 )",
                params![thread_id],
                |r| r.get(0),
            )?
        } else {
            self.conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM attachments a JOIN messages m ON m.id = a.message_id
                    WHERE m.thread_id = ?1 AND a.is_inline = 0
                 )",
                params![thread_id],
                |r| r.get(0),
            )?
        };

        // Derive canonical thread folder from effective (non-draft when available) messages
        // so a JMAP delta containing only a new Sent reply or Draft never moves an Inbox thread out of Inbox.
        let folders: Vec<&str> = effective
            .iter()
            .map(|m| m.folder.as_str())
            .filter(|f| !f.is_empty())
            .collect();
        let computed_folder: Option<&'static str> = if folders.contains(&"inbox") {
            Some("inbox")
        } else if folders.contains(&"spam") {
            Some("spam")
        } else if folders.contains(&"trash") {
            Some("trash")
        } else if folders.contains(&"archive") {
            Some("archive")
        } else if folders.contains(&"sent") {
            Some("sent")
        } else if folders.contains(&"drafts") {
            Some("drafts")
        } else {
            None
        };

        // Canonical thread title: earliest non-empty subject in `effective` (never overwritten by
        // later `Re:` / `AW:` / `Fwd:` replies or unsent drafts).
        let canonical_subject: Option<&str> = effective
            .iter()
            .map(|m| m.subject.trim())
            .find(|s| !s.is_empty() && *s != "(no subject)");

        // Gather the account's own addresses so Inbox/Archive threads prefer the external
        // correspondent over the user's own name when the user sent a reply or forward.
        let account_id: Option<String> = self
            .conn
            .query_row(
                "SELECT account_id FROM threads WHERE id = ?1",
                params![thread_id],
                |r| r.get(0),
            )
            .optional()?;
        let mut own_emails: HashSet<String> = HashSet::new();
        if let Some(ref aid) = account_id {
            if let Ok(Some(acc_email)) = self
                .conn
                .query_row(
                    "SELECT email FROM accounts WHERE id = ?1",
                    params![aid],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            {
                let e = acc_email.trim().to_ascii_lowercase();
                if !e.is_empty() {
                    own_emails.insert(e);
                }
            }
            if let Ok(mut al_stmt) = self
                .conn
                .prepare("SELECT email FROM aliases WHERE account_id = ?1")
                && let Ok(rows) = al_stmt.query_map(params![aid], |r| r.get::<_, String>(0))
            {
                for e in rows.flatten() {
                    let e = e.trim().to_ascii_lowercase();
                    if !e.is_empty() {
                        own_emails.insert(e);
                    }
                }
            }
        }

        let latest_effective = effective.last().copied().unwrap();
        let sender_msg = if has_non_draft && computed_folder != Some("sent") && !own_emails.is_empty() {
            effective
                .iter()
                .rev()
                .copied()
                .find(|m| !own_emails.contains(&m.from_email.trim().to_ascii_lowercase()))
                .unwrap_or(latest_effective)
        } else {
            latest_effective
        };
        let snippet = extract_clean_snippet(&latest_effective.body_plain);

        self.conn.execute(
            "UPDATE threads
             SET unread = ?2, starred = ?3, has_draft = ?4, has_attachments = ?5,
                 last_message_at = ?6, from_name = ?7, from_email = ?8,
                 snippet = CASE WHEN ?9 != '' THEN ?9 ELSE snippet END,
                 folder = COALESCE(?10, folder),
                 subject = COALESCE(?11, subject)
             WHERE id = ?1",
            params![
                thread_id,
                unread,
                starred,
                has_draft,
                has_att,
                max_date,
                sender_msg.from_name,
                sender_msg.from_email,
                snippet,
                computed_folder,
                canonical_subject,
            ],
        )?;
        Ok(())
    }

    pub fn get_attachment_lookup(
        &self,
        message_id: &str,
        attachment_id: &str,
    ) -> DbResult<Option<AttachmentLookup>> {
        self.conn
            .query_row(
                "SELECT m.remote_message_id, a.part_id, a.mime_type, a.local_path
                 FROM attachments a JOIN messages m ON m.id = a.message_id
                 WHERE a.message_id = ?1 AND a.id = ?2",
                params![message_id, attachment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_message_inline_parts(&self, message_id: &str) -> DbResult<Vec<MailInlinePart>> {
        let mut stmt = self.conn.prepare(
            "SELECT content_id, mime_type, local_path FROM attachments
             WHERE message_id = ?1 AND is_inline = 1 AND content_id IS NOT NULL AND local_path IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![message_id], |r| {
            Ok(MailInlinePart {
                content_id: r.get(0)?,
                mime_type: r.get(1)?,
                local_path: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_message_attachments(&self, message_id: &str) -> DbResult<Vec<AttachmentChip>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, filename, mime_type, size_bytes, local_path FROM attachments
             WHERE message_id = ?1 AND is_inline = 0 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![message_id], |r| {
            let local_path: Option<String> = r.get(4)?;
            Ok(AttachmentChip {
                id: r.get(0)?,
                filename: r.get(1)?,
                mime_type: r.get(2)?,
                size_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                downloaded: local_path.is_some(),
                local_path,
                removable: false,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Loads just one thread's subject/remote_thread_id + one message + raw HTML for Reply/Forward
    /// without hydrating the entire mailbox.
    pub fn get_message_for_reply(
        &self,
        message_id: &str,
    ) -> DbResult<Option<ReplyMessageContext>> {
        if let Some(stale_tid) = self
            .conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1 AND body_html_raw IS NOT NULL AND doc_version < ?2",
                params![message_id, DOC_VERSION as i64],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            self.rebuild_thread_rich_docs(&stale_tid, None)?;
        }
        let row = self
            .conn
            .query_row(
                "SELECT t.subject, t.remote_thread_id,
                        m.id, m.thread_id, m.account_id, m.remote_message_id,
                        m.rfc_message_id, m.in_reply_to, m.references_hdr,
                        m.from_name, m.from_email, m.reply_to, m.to_json, m.cc_json,
                        m.date_ms, m.is_unread, m.is_starred, m.is_draft,
                        m.body_plain, m.body_html_raw, m.reader_doc_json, m.original_doc_json,
                        m.list_unsubscribe, m.list_unsubscribe_post
                 FROM messages m JOIN threads t ON t.id = m.thread_id
                 WHERE m.id = ?1",
                params![message_id],
                |r| {
                    let date_ms: i64 = r.get(14)?;
                    let to_str: String = r.get(12)?;
                    let cc_str: String = r.get(13)?;
                    let raw_html: Option<String> = r.get(19)?;
                    let rd_str: Option<String> = r.get(20)?;
                    let od_str: Option<String> = r.get(21)?;
                    let msg = MailMessageRecord {
                        id: r.get(2)?,
                        thread_id: r.get(3)?,
                        account_id: r.get(4)?,
                        remote_message_id: r.get(5)?,
                        rfc_message_id: r.get(6)?,
                        in_reply_to: r.get(7)?,
                        references: r.get(8)?,
                        from_name: r.get(9)?,
                        from_email: r.get(10)?,
                        reply_to: r.get(11)?,
                        to: serde_json::from_str(&to_str).unwrap_or_default(),
                        cc: serde_json::from_str(&cc_str).unwrap_or_default(),
                        date_ms,
                        date_label: format_message_timestamp(date_ms),
                        unread: r.get::<_, i64>(15)? != 0,
                        starred: r.get::<_, i64>(16)? != 0,
                        is_draft: r.get::<_, i64>(17)? != 0,
                        body_plain: r.get(18)?,
                        has_html: raw_html.is_some(),
                        reader_doc: rd_str.and_then(|s| serde_json::from_str(&s).ok()),
                        original_doc: od_str.and_then(|s| serde_json::from_str(&s).ok()),
                        attachments: Vec::new(),
                        inline_parts: Vec::new(),
                        list_unsubscribe: r.get(22)?,
                        list_unsubscribe_post: r.get(23)?,
                    };
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, msg, raw_html))
                },
            )
            .optional()?;
        let Some((subject, remote_tid, mut msg, raw_html)) = row else {
            return Ok(None);
        };
        msg.attachments = self.get_message_attachments(&msg.id)?;
        msg.inline_parts = self.get_message_inline_parts(&msg.id)?;
        Ok(Some((subject, remote_tid, msg, raw_html)))
    }

    pub fn collect_remote_ids_for_threads(
        &self,
        thread_ids: &[String],
        exclude_drafts: bool,
        trash_spam_only: bool,
    ) -> DbResult<(Vec<String>, Vec<String>)> {
        let mut r_tids = Vec::new();
        let mut r_mids = Vec::new();
        for tid in thread_ids {
            if let Some(rtid) = self
                .conn
                .query_row(
                    "SELECT remote_thread_id FROM threads WHERE id = ?1",
                    params![tid],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                r_tids.push(rtid);
            }
            if trash_spam_only {
                let mut stmt = self.conn.prepare(
                    "SELECT remote_message_id FROM messages
                     WHERE thread_id = ?1 AND is_draft = 0 AND folder IN ('trash', 'spam')",
                )?;
                let targeted: Vec<String> = stmt
                    .query_map(params![tid], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                if !targeted.is_empty() {
                    r_mids.extend(targeted);
                    continue;
                }
            }
            let sql = if exclude_drafts {
                "SELECT remote_message_id FROM messages WHERE thread_id = ?1 AND is_draft = 0"
            } else {
                "SELECT remote_message_id FROM messages WHERE thread_id = ?1"
            };
            let mut stmt = self.conn.prepare(sql)?;
            let mids: Vec<String> = stmt
                .query_map(params![tid], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            r_mids.extend(mids);
        }
        Ok((r_tids, r_mids))
    }

    /// Full-text search via SQLite FTS5 returning matching `thread_id`s ranked by BM25.
    pub fn search_threads_fts(&self, query: &str, limit: usize) -> DbResult<Vec<String>> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .filter_map(|t| {
                let clean: String = t
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, '@' | '.' | '_' | '-'))
                    .collect();
                (!clean.is_empty()).then(|| format!("\"{}\"*", clean.replace('"', "")))
            })
            .collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = tokens.join(" AND ");
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT thread_id FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY bm25(messages_fts) LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![match_expr, limit as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn upsert_draft(&self, draft: &MailDraftRecord) -> DbResult<()> {
        let quoted_json = serde_json::to_string(&draft.quoted)?;
        let attachments_json = serde_json::to_string(&draft.attachments)?;
        let lifecycle = serde_json::to_string(&draft.lifecycle)?;
        let now = Utc::now().timestamp_millis();
        let prev_ts: i64 = self
            .conn
            .query_row(
                "SELECT updated_at FROM drafts WHERE id = ?1",
                params![&draft.id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        // Strictly monotonic per-draft revision timestamp so every mutation advances generation cleanly.
        let rev_ts = now.max(prev_ts.saturating_add(1));
        self.conn.execute(
            "INSERT INTO drafts (
                id, account_id, alias_id, from_address, from_name, remote_draft_id, remote_thread_id,
                thread_id, in_reply_to, references_hdr, to_addrs, cc_addrs, subject, body_plain,
                quoted_json, include_quoted, attachments_json, lifecycle, send_after_ms, updated_at, last_error
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20, ?21
             )
             ON CONFLICT(id) DO UPDATE SET
                account_id=excluded.account_id,
                alias_id=excluded.alias_id,
                from_address=excluded.from_address,
                from_name=excluded.from_name,
                remote_draft_id=CASE
                    WHEN excluded.account_id != drafts.account_id THEN excluded.remote_draft_id
                    ELSE COALESCE(excluded.remote_draft_id, drafts.remote_draft_id)
                END,
                remote_thread_id=excluded.remote_thread_id,
                thread_id=excluded.thread_id,
                in_reply_to=excluded.in_reply_to,
                references_hdr=excluded.references_hdr,
                to_addrs=excluded.to_addrs,
                cc_addrs=excluded.cc_addrs,
                subject=excluded.subject,
                body_plain=excluded.body_plain,
                quoted_json=excluded.quoted_json,
                include_quoted=excluded.include_quoted,
                attachments_json=excluded.attachments_json,
                lifecycle=excluded.lifecycle,
                send_after_ms=excluded.send_after_ms,
                updated_at=excluded.updated_at,
                last_error=excluded.last_error",
            params![
                draft.id,
                draft.account_id,
                draft.alias_id,
                draft.from_address,
                draft.from_name,
                draft.remote_draft_id,
                draft.remote_thread_id,
                draft.thread_id,
                draft.in_reply_to,
                draft.references,
                draft.to,
                draft.cc,
                draft.subject,
                draft.body_plain,
                quoted_json,
                i64::from(draft.include_quoted),
                attachments_json,
                lifecycle,
                draft.send_after_ms.map(|v| v as i64),
                rev_ts,
                draft.last_error,
            ],
        )?;
        Ok(())
    }

    pub fn delete_draft(&self, draft_id: &str) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM drafts WHERE id = ?1", params![draft_id])?;
        Ok(())
    }

    pub fn get_draft_by_id(&self, draft_id: &str) -> DbResult<Option<MailDraftRecord>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, account_id, alias_id, from_address, from_name, remote_draft_id, remote_thread_id,
                        thread_id, in_reply_to, references_hdr, to_addrs, cc_addrs, subject, body_plain,
                        quoted_json, include_quoted, attachments_json, lifecycle, send_after_ms, last_error
                 FROM drafts WHERE id = ?1",
                params![draft_id],
                Self::decode_draft_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Reconciles an incoming server `$draft` / Gmail Draft into SQLite without creating duplicate
    /// `srv-*` rows, without overwriting local drafts or unsynced/failed/queued edits, and while
    /// preserving downloaded `local_path` entries on synced attachment chips.
    pub fn reconcile_server_draft(&self, server_draft: &MailDraftRecord) -> DbResult<()> {
        let existing: Option<MailDraftRecord> = if let Some(ref rid) = server_draft.remote_draft_id
        {
            self.conn
                .query_row(
                    "SELECT id, account_id, alias_id, from_address, from_name, remote_draft_id, remote_thread_id,
                            thread_id, in_reply_to, references_hdr, to_addrs, cc_addrs, subject, body_plain,
                            quoted_json, include_quoted, attachments_json, lifecycle, send_after_ms, last_error
                     FROM drafts WHERE account_id = ?1 AND (remote_draft_id = ?2 OR id = ?3) LIMIT 1",
                    params![&server_draft.account_id, rid, &server_draft.id],
                    Self::decode_draft_row,
                )
                .optional()?
        } else {
            self.conn
                .query_row(
                    "SELECT id, account_id, alias_id, from_address, from_name, remote_draft_id, remote_thread_id,
                            thread_id, in_reply_to, references_hdr, to_addrs, cc_addrs, subject, body_plain,
                            quoted_json, include_quoted, attachments_json, lifecycle, send_after_ms, last_error
                     FROM drafts WHERE id = ?1 LIMIT 1",
                    params![&server_draft.id],
                    Self::decode_draft_row,
                )
                .optional()?
        };

        let mut to_store = server_draft.clone();
        if let Some(cur) = existing {
            // NEVER overwrite locally created drafts (`draft-*`) or any draft with unsynced/failed/in-flight state!
            if !cur.id.starts_with("srv-")
                || cur.last_error.is_some()
                || matches!(
                    cur.lifecycle,
                    DraftLifecycle::QueuedSend
                        | DraftLifecycle::Sending
                        | DraftLifecycle::SyncingDraft
                        | DraftLifecycle::Failed
                        | DraftLifecycle::Editing
                )
            {
                return Ok(());
            }
            // Existing `srv-*` draft in clean `SavedServer` state: preserve existing local attachment paths & alias_id.
            to_store.id = cur.id;
            if to_store.alias_id.is_empty() {
                to_store.alias_id = cur.alias_id;
            }
            merge_preserved_attachment_paths(&mut to_store.attachments, &cur.attachments);
            to_store.forwarding_attachments_pending = to_store
                .attachments
                .iter()
                .any(|a| !a.downloaded || a.local_path.is_none());
        }
        self.upsert_draft(&to_store)
    }

    /// Atomically transitions an editable draft to `SyncingDraft` inside an immediate SQLite transaction,
    /// returning [`BeginDraftSyncOutcome::ReadyToSync`] with `(merged_draft, sync_generation)` for
    /// strict CAS on completion.
    /// Returns [`BeginDraftSyncOutcome::SkippedActiveSend`] if the draft is already `QueuedSend`/`Sending`,
    /// or [`BeginDraftSyncOutcome::SavedLocallyPendingAttachments`] if forwarded attachments are still
    /// pending (in which case local edits are saved as `Editing`, never stuck in `SyncingDraft`).
    pub fn begin_draft_sync(&self, draft: &MailDraftRecord) -> DbResult<BeginDraftSyncOutcome> {
        self.with_transaction(|tx| {
            let mut merged = draft.clone();
            if let Some(cur) = tx.get_draft_by_id(&draft.id)? {
                if matches!(
                    cur.lifecycle,
                    DraftLifecycle::QueuedSend | DraftLifecycle::Sending
                ) {
                    return Ok(BeginDraftSyncOutcome::SkippedActiveSend);
                }
                if cur.account_id == merged.account_id && cur.remote_draft_id.is_some() {
                    merged.remote_draft_id = cur.remote_draft_id;
                }
                merge_preserved_attachment_paths(&mut merged.attachments, &cur.attachments);
                // If attachment finalization already completed on the DB row (e.g. stripping an
                // oversized >25 MiB forwarded attachment), never let a stale pre-hydration save
                // resurrect that removed undownloaded attachment!
                if !cur.forwarding_attachments_pending {
                    merged.attachments.retain(|a| {
                        (a.downloaded && a.local_path.is_some())
                            || cur.attachments.iter().any(|c| c.id == a.id)
                    });
                }
            }
            merged.forwarding_attachments_pending = merged
                .attachments
                .iter()
                .any(|a| !a.downloaded || a.local_path.is_none());
            if merged.forwarding_attachments_pending {
                merged.lifecycle = DraftLifecycle::Editing;
                tx.upsert_draft(&merged)?;
                return Ok(BeginDraftSyncOutcome::SavedLocallyPendingAttachments);
            }
            merged.lifecycle = DraftLifecycle::SyncingDraft;
            tx.upsert_draft(&merged)?;
            let gen_ts: i64 = tx.conn.query_row(
                "SELECT updated_at FROM drafts WHERE id = ?1",
                params![&merged.id],
                |r| r.get(0),
            )?;
            Ok(BeginDraftSyncOutcome::ReadyToSync(Box::new(merged), gen_ts))
        })
    }

    /// Atomically completes a server draft sync using strict generation CAS (`expected_gen`).
    /// - Returns `DiscardOrphanRemote` if the draft was deleted or is `Sending` with a DIFFERENT
    ///   `remote_draft_id` (JMAP newly created draft).
    /// - Returns `IgnoreActiveSend` if the draft is `Sending` with the SAME `remote_draft_id`
    ///   (Gmail in-place PUT): caller MUST NOT delete the active draft being sent!
    /// - If the draft moved to a newer edit/QueuedSend/Undo (`updated_at != expected_gen` or
    ///   `lifecycle != SyncingDraft`), updates ONLY `remote_draft_id` (if same account) and preserves
    ///   current content and lifecycle untouched!
    /// - Only writes `SavedServer` when the row is still at the exact `SyncingDraft` generation.
    pub fn finish_draft_sync(
        &self,
        draft: &MailDraftRecord,
        expected_gen: i64,
        remote_id: &str,
    ) -> DbResult<DraftSyncOutcome> {
        self.with_transaction(|tx| {
            let row: Option<(String, Option<String>, String, i64)> = tx
                .conn
                .query_row(
                    "SELECT account_id, remote_draft_id, lifecycle, updated_at FROM drafts WHERE id = ?1",
                    params![&draft.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((cur_account, cur_remote_id, lc_json, cur_gen)) = row else {
                return Ok(DraftSyncOutcome::DiscardOrphanRemote);
            };
            let cur_lc: DraftLifecycle = serde_json::from_str(&lc_json).unwrap_or_default();
            if cur_lc == DraftLifecycle::Sending {
                if cur_account == draft.account_id && cur_remote_id.as_deref() == Some(remote_id) {
                    return Ok(DraftSyncOutcome::IgnoreActiveSend);
                }
                return Ok(DraftSyncOutcome::DiscardOrphanRemote);
            }
            if cur_lc != DraftLifecycle::SyncingDraft || cur_gen != expected_gen {
                // Row changed while upload was in flight (e.g. edited, queued, or undone):
                // record only the new remote_draft_id (when same account) and preserve newer content/lifecycle!
                if cur_account == draft.account_id {
                    tx.conn.execute(
                        "UPDATE drafts SET remote_draft_id = ?2 WHERE id = ?1",
                        params![&draft.id, remote_id],
                    )?;
                }
                return Ok(DraftSyncOutcome::Committed);
            }
            let Some(cur) = tx.get_draft_by_id(&draft.id)? else {
                return Ok(DraftSyncOutcome::DiscardOrphanRemote);
            };
            let mut updated = draft.clone();
            merge_preserved_attachment_paths(&mut updated.attachments, &cur.attachments);
            updated.forwarding_attachments_pending = updated
                .attachments
                .iter()
                .any(|a| !a.downloaded || a.local_path.is_none());
            updated.remote_draft_id = Some(remote_id.to_string());
            updated.lifecycle = DraftLifecycle::SavedServer;
            updated.last_error = None;
            tx.upsert_draft(&updated)?;
            Ok(DraftSyncOutcome::Committed)
        })
    }

    /// Atomically records a draft sync error ONLY if the draft is still at `SyncingDraft` generation `expected_gen`.
    pub fn fail_draft_sync(&self, draft_id: &str, expected_gen: i64, err: &str) -> DbResult<()> {
        self.with_transaction(|tx| {
            let row: Option<(String, i64)> = tx
                .conn
                .query_row(
                    "SELECT lifecycle, updated_at FROM drafts WHERE id = ?1",
                    params![draft_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((lc_json, cur_gen)) = row else {
                return Ok(());
            };
            let cur_lc: DraftLifecycle = serde_json::from_str(&lc_json).unwrap_or_default();
            if cur_lc == DraftLifecycle::SyncingDraft
                && cur_gen == expected_gen
                && let Some(mut cur) = tx.get_draft_by_id(draft_id)?
            {
                cur.lifecycle = DraftLifecycle::Editing;
                cur.last_error = Some(err.to_string());
                tx.upsert_draft(&cur)?;
            }
            Ok(())
        })
    }

    /// Atomically queues a draft for 10-second Undo-Send unless it is already `Sending`.
    pub fn queue_draft_send(
        &self,
        draft: &MailDraftRecord,
        due_ms: i64,
    ) -> DbResult<Option<MailDraftRecord>> {
        self.with_transaction(|tx| {
            let mut queued = draft.clone();
            if let Some(cur) = tx.get_draft_by_id(&draft.id)? {
                if cur.lifecycle == DraftLifecycle::Sending {
                    return Ok(None);
                }
                if cur.account_id == queued.account_id && cur.remote_draft_id.is_some() {
                    queued.remote_draft_id = cur.remote_draft_id;
                }
                merge_preserved_attachment_paths(&mut queued.attachments, &cur.attachments);
            }
            queued.forwarding_attachments_pending = queued
                .attachments
                .iter()
                .any(|a| !a.downloaded || a.local_path.is_none());
            queued.lifecycle = DraftLifecycle::QueuedSend;
            queued.send_after_ms = Some(due_ms as u64);
            queued.last_error = None;
            tx.upsert_draft(&queued)?;
            Ok(Some(queued))
        })
    }

    /// Atomically promotes a `QueuedSend` draft to `Sending` (single-submission CAS).
    pub fn promote_draft_to_sending(&self, draft_id: &str) -> DbResult<Option<MailDraftRecord>> {
        self.with_transaction(|tx| {
            let Some(mut cur) = tx.get_draft_by_id(draft_id)? else {
                return Ok(None);
            };
            if cur.lifecycle != DraftLifecycle::QueuedSend {
                return Ok(None);
            }
            cur.lifecycle = DraftLifecycle::Sending;
            tx.upsert_draft(&cur)?;
            Ok(Some(cur))
        })
    }

    /// Atomically cancels a `QueuedSend` draft back to `Editing`.
    pub fn cancel_queued_draft(&self, draft_id: &str) -> DbResult<bool> {
        self.with_transaction(|tx| {
            let Some(mut cur) = tx.get_draft_by_id(draft_id)? else {
                return Ok(false);
            };
            if cur.lifecycle != DraftLifecycle::QueuedSend {
                return Ok(false);
            }
            cur.lifecycle = DraftLifecycle::Editing;
            cur.send_after_ms = None;
            tx.upsert_draft(&cur)?;
            Ok(true)
        })
    }

    /// Atomically merges newly downloaded attachment paths into an existing draft row,
    /// optionally removes oversized (>25 MiB) attachments on newly created local forward drafts.
    /// Deliberately leaves `drafts.last_error` untouched so transient attachment fetch failures
    /// never freeze server-draft reconciliation or pruning!
    pub fn finalize_draft_attachment_fetch(
        &self,
        draft_id: &str,
        downloaded: &HashMap<String, String>,
        remove_ids: &HashSet<String>,
    ) -> DbResult<bool> {
        if downloaded.is_empty() && remove_ids.is_empty() {
            return Ok(false);
        }
        self.with_transaction(|tx| {
            let Some(mut d) = tx.get_draft_by_id(draft_id)? else {
                return Ok(false);
            };
            let mut changed = false;
            if !remove_ids.is_empty() {
                let before = d.attachments.len();
                d.attachments.retain(|a| !remove_ids.contains(&a.id));
                if d.attachments.len() != before {
                    changed = true;
                }
            }
            for a in &mut d.attachments {
                if let Some(lp) = downloaded.get(&a.id)
                    && a.local_path.as_deref() != Some(lp.as_str())
                {
                    a.local_path = Some(lp.clone());
                    a.downloaded = true;
                    changed = true;
                }
            }
            if changed {
                d.forwarding_attachments_pending = d
                    .attachments
                    .iter()
                    .any(|a| !a.downloaded || a.local_path.is_none());
                tx.upsert_draft(&d)?;
            }
            Ok(changed)
        })
    }

    /// Backwards-compatible wrapper updating downloaded attachment paths on a draft.
    pub fn update_draft_attachment_paths(
        &self,
        draft_id: &str,
        downloaded: &HashMap<String, String>,
    ) -> DbResult<bool> {
        self.finalize_draft_attachment_fetch(draft_id, downloaded, &HashSet::new())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_external_body_part(
        &self,
        id: &str,
        message_id: &str,
        part_id: &str,
        attachment_id: &str,
        mime_type: &str,
        content_type: &str,
        size_bytes: u64,
    ) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO external_body_parts (id, message_id, part_id, attachment_id, mime_type, content_type, size_bytes, resolved)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)
             ON CONFLICT(id) DO UPDATE SET
                part_id=excluded.part_id,
                attachment_id=excluded.attachment_id,
                mime_type=excluded.mime_type,
                content_type=excluded.content_type,
                size_bytes=excluded.size_bytes",
            params![
                id,
                message_id,
                part_id,
                attachment_id,
                mime_type,
                content_type,
                size_bytes as i64,
            ],
        )?;
        Ok(())
    }

    pub fn get_unresolved_external_body_parts(
        &self,
        thread_id: &str,
    ) -> DbResult<Vec<ExternalBodyPart>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.id, m.account_id, m.id, m.remote_message_id, e.part_id, e.attachment_id,
                    e.mime_type, e.content_type, e.size_bytes
             FROM external_body_parts e
             JOIN messages m ON m.id = e.message_id
             WHERE m.thread_id = ?1 AND e.resolved = 0
             ORDER BY e.id ASC",
        )?;
        let rows = stmt.query_map(params![thread_id], |r| {
            Ok(ExternalBodyPart {
                id: r.get(0)?,
                account_id: r.get(1)?,
                message_id: r.get(2)?,
                remote_message_id: r.get(3)?,
                part_id: r.get(4)?,
                attachment_id: r.get(5)?,
                mime_type: r.get(6)?,
                content_type: r.get(7)?,
                size_bytes: r.get::<_, i64>(8)?.max(0) as u64,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn apply_resolved_external_body_part(
        &self,
        part_row_id: &str,
        message_id: &str,
        mime_type: &str,
        decoded_text: &str,
        images_dir: Option<&Path>,
    ) -> DbResult<()> {
        let thread_id: Option<String> = self
            .conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                params![message_id],
                |r| r.get(0),
            )
            .optional()?;
        if mime_type.eq_ignore_ascii_case("text/html") {
            let existing: Option<String> = self
                .conn
                .query_row(
                    "SELECT body_html_raw FROM messages WHERE id = ?1",
                    params![message_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let combined = match existing {
                Some(prev) if !prev.is_empty() && prev != decoded_text => {
                    format!("{prev}\n{decoded_text}")
                }
                _ => decoded_text.to_string(),
            };
            self.conn.execute(
                "UPDATE messages SET body_html_raw = ?2 WHERE id = ?1",
                params![message_id, combined],
            )?;
        } else {
            let existing: String = self
                .conn
                .query_row(
                    "SELECT body_plain FROM messages WHERE id = ?1",
                    params![message_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            let combined = if !existing.is_empty() && existing != decoded_text {
                format!("{existing}\n{decoded_text}")
            } else {
                decoded_text.to_string()
            };
            self.conn.execute(
                "UPDATE messages SET body_plain = ?2 WHERE id = ?1",
                params![message_id, combined],
            )?;
            self.conn.execute(
                "UPDATE messages_fts SET body_plain = ?2 WHERE message_id = ?1",
                params![message_id, combined],
            )?;
        }
        self.conn.execute(
            "UPDATE external_body_parts SET resolved = 1 WHERE id = ?1",
            params![part_row_id],
        )?;
        if mime_type.eq_ignore_ascii_case("text/html")
            && let Some(tid) = thread_id
        {
            self.rebuild_thread_rich_docs(&tid, images_dir)?;
        }
        Ok(())
    }

    /// Removes `srv-*` draft rows for `account_id` whose `remote_draft_id` no longer exists on the server.
    pub fn prune_stale_server_drafts(
        &self,
        account_id: &str,
        active_remote_ids: &std::collections::HashSet<String>,
    ) -> DbResult<()> {
        let mut stmt = self.conn.prepare(
            "SELECT id, remote_draft_id, lifecycle, last_error FROM drafts WHERE account_id = ?1 AND id LIKE 'srv-%'",
        )?;
        let rows: Vec<(String, Option<String>, String, Option<String>)> = stmt
            .query_map(params![account_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, rid, lc_json, last_err) in rows {
            let lc: DraftLifecycle = serde_json::from_str(&lc_json).unwrap_or_default();
            if last_err.is_some()
                || matches!(
                    lc,
                    DraftLifecycle::QueuedSend
                        | DraftLifecycle::Sending
                        | DraftLifecycle::Editing
                        | DraftLifecycle::Failed
                        | DraftLifecycle::SyncingDraft
                )
            {
                continue;
            }
            let keep = rid.as_ref().is_some_and(|r| active_remote_ids.contains(r));
            if !keep {
                let _ = self.delete_draft(&id);
            }
        }
        Ok(())
    }

    fn decode_draft_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MailDraftRecord> {
        let quoted_str: String = r.get(14)?;
        let att_str: String = r.get(16)?;
        let lc_str: String = r.get(17)?;
        let quoted: QuotedRichContent = serde_json::from_str(&quoted_str).unwrap_or_default();
        let attachments: Vec<AttachmentChip> = serde_json::from_str(&att_str).unwrap_or_default();
        let lifecycle: DraftLifecycle = serde_json::from_str(&lc_str).unwrap_or_default();
        let pending = attachments
            .iter()
            .any(|a| !a.downloaded || a.local_path.is_none());
        Ok(MailDraftRecord {
            id: r.get(0)?,
            account_id: r.get(1)?,
            alias_id: r.get(2)?,
            from_address: r.get(3)?,
            from_name: r.get(4)?,
            remote_draft_id: r.get(5)?,
            remote_thread_id: r.get(6)?,
            thread_id: r.get(7)?,
            in_reply_to: r.get(8)?,
            references: r.get(9)?,
            to: r.get(10)?,
            cc: r.get(11)?,
            subject: r.get(12)?,
            body_plain: r.get(13)?,
            quoted,
            include_quoted: r.get::<_, i64>(15)? != 0,
            attachments,
            forwarding_attachments_pending: pending,
            lifecycle,
            send_after_ms: r.get::<_, Option<i64>>(18)?.map(|v| v.max(0) as u64),
            last_error: r.get(19)?,
        })
    }

    pub fn list_drafts(&self) -> DbResult<Vec<MailDraftRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, alias_id, from_address, from_name, remote_draft_id, remote_thread_id,
                    thread_id, in_reply_to, references_hdr, to_addrs, cc_addrs, subject, body_plain,
                    quoted_json, include_quoted, attachments_json, lifecycle, send_after_ms, last_error
             FROM drafts ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], Self::decode_draft_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Clears persisted `effect_id`s from prior app sessions at `MailEngine::start` so old
    /// retry rows can never collide with this session's fresh `EffectLog` IDs.
    pub fn clear_stale_pending_op_effect_ids(&self) -> DbResult<()> {
        self.conn.execute(
            "UPDATE pending_ops SET effect_id = NULL WHERE effect_id IS NOT NULL",
            [],
        )?;
        Ok(())
    }

    /// Strips or removes older queued `set_flags` retry ops superseded by a newer flag mutation
    /// on the same account/threads and flag axis (`unread` / `starred`), preventing stale retries
    /// from replaying over a newer user decision.
    pub fn supersede_pending_flag_ops(
        &self,
        account_id: &str,
        thread_ids: &[String],
        has_unread: bool,
        has_starred: bool,
    ) -> DbResult<()> {
        if thread_ids.is_empty() || (!has_unread && !has_starred) {
            return Ok(());
        }
        let target_set: HashSet<&str> = thread_ids.iter().map(String::as_str).collect();
        self.with_transaction(|tx| {
            let mut stmt = tx.conn.prepare(
                "SELECT id, payload_json FROM pending_ops WHERE account_id = ?1 AND op_type = 'set_flags'",
            )?;
            let rows: Vec<(i64, String)> = stmt
                .query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            for (id, payload_json) in rows {
                let Ok(mut payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                    continue;
                };
                let op_has_unread = payload["unread"].is_boolean();
                let op_has_starred = payload["starred"].is_boolean();
                let supersedes_unread = has_unread && op_has_unread;
                let supersedes_starred = has_starred && op_has_starred;
                if !supersedes_unread && !supersedes_starred {
                    continue;
                }
                let Some(arr) = payload["thread_ids"].as_array() else {
                    continue;
                };
                let old_tids: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                let overlaps = old_tids.iter().any(|t| target_set.contains(t.as_str()));
                if !overlaps {
                    continue;
                }
                let remaining_unread = op_has_unread && !supersedes_unread;
                let remaining_starred = op_has_starred && !supersedes_starred;
                let non_overlapping: Vec<String> = old_tids
                    .into_iter()
                    .filter(|t| !target_set.contains(t.as_str()))
                    .collect();

                if !remaining_unread && !remaining_starred {
                    if non_overlapping.is_empty() {
                        tx.conn.execute("DELETE FROM pending_ops WHERE id = ?1", params![id])?;
                    } else {
                        payload["thread_ids"] = serde_json::json!(non_overlapping);
                        let updated = payload.to_string();
                        tx.conn.execute(
                            "UPDATE pending_ops SET payload_json = ?2 WHERE id = ?1",
                            params![id, updated],
                        )?;
                    }
                } else {
                    // Mixed unread+starred op where only one axis was superseded: preserve BOTH
                    // original axes for any non-overlapping threads, and keep ONLY the remaining
                    // orthogonal axis for overlapping threads so unaffected threads are never dropped!
                    let overlapping: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str())
                        .filter(|t| target_set.contains(*t))
                        .map(String::from)
                        .collect();
                    let mut overlap_payload = payload.clone();
                    overlap_payload["thread_ids"] = serde_json::json!(overlapping);
                    if supersedes_unread {
                        overlap_payload["unread"] = serde_json::Value::Null;
                    }
                    if supersedes_starred {
                        overlap_payload["starred"] = serde_json::Value::Null;
                    }
                    if non_overlapping.is_empty() {
                        let updated = overlap_payload.to_string();
                        tx.conn.execute(
                            "UPDATE pending_ops SET payload_json = ?2 WHERE id = ?1",
                            params![id, updated],
                        )?;
                    } else {
                        payload["thread_ids"] = serde_json::json!(non_overlapping);
                        let keep_non_overlap = payload.to_string();
                        tx.conn.execute(
                            "UPDATE pending_ops SET payload_json = ?2 WHERE id = ?1",
                            params![id, keep_non_overlap],
                        )?;
                        let now = Utc::now().timestamp_millis();
                        let split_json = overlap_payload.to_string();
                        tx.conn.execute(
                            "INSERT INTO pending_ops (account_id, op_type, payload_json, effect_id, created_at, attempts, next_retry_at)
                             VALUES (?1, 'set_flags', ?2, NULL, ?3, 0, ?3)",
                            params![account_id, split_json, now],
                        )?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Removes or strips older queued `move_folder` retry ops superseded by a newer folder move
    /// on the same account/threads so stale retries cannot move a thread back to an old folder.
    pub fn supersede_pending_move_ops(
        &self,
        account_id: &str,
        thread_ids: &[String],
    ) -> DbResult<()> {
        if thread_ids.is_empty() {
            return Ok(());
        }
        let target_set: HashSet<&str> = thread_ids.iter().map(String::as_str).collect();
        self.with_transaction(|tx| {
            let mut stmt = tx.conn.prepare(
                "SELECT id, payload_json FROM pending_ops WHERE account_id = ?1 AND op_type = 'move_folder'",
            )?;
            let rows: Vec<(i64, String)> = stmt
                .query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);

            for (id, payload_json) in rows {
                let Ok(mut payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                    continue;
                };
                let Some(arr) = payload["thread_ids"].as_array() else {
                    continue;
                };
                let old_tids: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                if !old_tids.iter().any(|t| target_set.contains(t.as_str())) {
                    continue;
                }
                let remaining: Vec<String> = old_tids
                    .into_iter()
                    .filter(|t| !target_set.contains(t.as_str()))
                    .collect();
                if remaining.is_empty() {
                    tx.conn
                        .execute("DELETE FROM pending_ops WHERE id = ?1", params![id])?;
                } else {
                    payload["thread_ids"] = serde_json::json!(remaining);
                    let updated = payload.to_string();
                    tx.conn.execute(
                        "UPDATE pending_ops SET payload_json = ?2 WHERE id = ?1",
                        params![id, updated],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn enqueue_pending_op(
        &self,
        account_id: &str,
        op_type: &str,
        payload_json: &str,
        effect_id: Option<u64>,
    ) -> DbResult<i64> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
            "INSERT INTO pending_ops (account_id, op_type, payload_json, effect_id, created_at, attempts, next_retry_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?5)",
            params![account_id, op_type, payload_json, effect_id.map(|v| v as i64), now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn due_pending_ops(&self, now_ms: i64, limit: usize) -> DbResult<Vec<PendingOpRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, op_type, payload_json, effect_id, attempts, next_retry_at
             FROM pending_ops WHERE next_retry_at <= ?1 ORDER BY id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![now_ms, limit as i64], |r| {
            Ok(PendingOpRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                op_type: r.get(2)?,
                payload_json: r.get(3)?,
                effect_id: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
                attempts: r.get(5)?,
                next_retry_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn complete_pending_op(&self, id: i64) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM pending_ops WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn fail_pending_op(&self, id: i64, error: &str, next_retry_at: i64) -> DbResult<()> {
        self.conn.execute(
            "UPDATE pending_ops SET attempts = attempts + 1, next_retry_at = ?2, last_error = ?3 WHERE id = ?1",
            params![id, next_retry_at, error],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_image_cache(
        &self,
        url_hash: &str,
        url: &str,
        local_path: Option<&str>,
        width: u16,
        height: u16,
        size_bytes: u64,
        status: &str,
    ) -> DbResult<()> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
            "INSERT INTO images (url_hash, url, local_path, width, height, size_bytes, status, last_accessed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(url_hash) DO UPDATE SET
                local_path=COALESCE(excluded.local_path, images.local_path),
                width=excluded.width,
                height=excluded.height,
                size_bytes=excluded.size_bytes,
                status=excluded.status,
                last_accessed_at=excluded.last_accessed_at",
            params![
                url_hash,
                url,
                local_path,
                i64::from(width),
                i64::from(height),
                size_bytes as i64,
                status,
                now
            ],
        )?;
        Ok(())
    }

    pub fn delete_image_cache_key(&self, url_hash: &str) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM images WHERE url_hash = ?1", params![url_hash])?;
        Ok(())
    }

    pub fn ready_images_map(&self) -> DbResult<HashMap<String, (String, u16, u16)>> {
        let mut stmt = self.conn.prepare(
            "SELECT url_hash, local_path, width, height FROM images WHERE status = 'ready' AND local_path IS NOT NULL",
        )?;
        let mut out = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.clamp(0, u16::MAX as i64) as u16,
                r.get::<_, i64>(3)?.clamp(0, u16::MAX as i64) as u16,
            ))
        })?;
        for row in rows {
            let (hash, path, w, h) = row?;
            if Path::new(&path).exists() {
                out.insert(hash, (path, w, h));
            }
        }
        Ok(out)
    }

    pub fn all_images_map(&self) -> DbResult<HashMap<String, ImageCacheEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT url_hash, local_path, width, height, status FROM images",
        )?;
        let mut out = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?.clamp(0, u16::MAX as i64) as u16,
                r.get::<_, i64>(3)?.clamp(0, u16::MAX as i64) as u16,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (hash, local_path, width, height, status) = row?;
            if status == "ready"
                && !local_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).exists())
            {
                // Cached file evicted/deleted on disk: omit so image re-fetches cleanly.
                continue;
            }
            out.insert(
                hash,
                ImageCacheEntry {
                    local_path,
                    width,
                    height,
                    status,
                },
            );
        }
        Ok(out)
    }

    /// Evicts oldest cached image entries when total bytes exceed `max_bytes`.
    pub fn evict_images_lru(&self, max_bytes: u64) -> DbResult<Vec<String>> {
        let total: i64 = self
            .conn
            .query_row("SELECT COALESCE(SUM(size_bytes), 0) FROM images WHERE status = 'ready'", [], |r| r.get(0))?;
        if (total as u64) <= max_bytes {
            return Ok(Vec::new());
        }
        let mut over = (total as u64).saturating_sub(max_bytes);
        let mut stmt = self.conn.prepare(
            "SELECT url_hash, local_path, size_bytes FROM images WHERE status = 'ready' ORDER BY last_accessed_at ASC",
        )?;
        let rows: Vec<(String, Option<String>, u64)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut removed_paths = Vec::new();
        for (hash, path, sz) in rows {
            if over == 0 {
                break;
            }
            self.conn
                .execute("DELETE FROM images WHERE url_hash = ?1", params![hash])?;
            if let Some(p) = path {
                removed_paths.push(p);
            }
            over = over.saturating_sub(sz);
        }
        Ok(removed_paths)
    }

    /// Loads a single thread with full messages, attachments, and image-patched `RichDoc`s (<1ms),
    /// paired atomically with the exact SQLite WAL snapshot revision (`db_rev.seq`).
    pub fn load_thread_with_messages_with_rev(
        &self,
        thread_id: &str,
    ) -> DbResult<Option<(u64, MailThreadRecord)>> {
        self.rebuild_thread_rich_docs_if_stale(thread_id, None)?;
        let (rev, opt) =
            self.with_read_snapshot(|db| db.load_thread_with_messages_inner(thread_id))?;
        Ok(opt.map(|t| (rev, t)))
    }

    /// Loads a single thread with full messages, attachments, and image-patched `RichDoc`s (<1ms).
    pub fn load_thread_with_messages(&self, thread_id: &str) -> DbResult<Option<MailThreadRecord>> {
        self.rebuild_thread_rich_docs_if_stale(thread_id, None)?;
        self.load_thread_with_messages_inner(thread_id)
    }

    fn load_thread_with_messages_inner(&self, thread_id: &str) -> DbResult<Option<MailThreadRecord>> {
        let account_label_map: HashMap<String, String> = self
            .list_accounts()?
            .into_iter()
            .map(|a| {
                let label = if !a.display_name.trim().is_empty() {
                    a.display_name
                } else {
                    a.email
                };
                (a.id, label)
            })
            .collect();

        let thread_opt: Option<MailThreadRecord> = self
            .conn
            .query_row(
                "SELECT id, account_id, remote_thread_id, folder, subject, snippet,
                        from_name, from_email, last_message_at, unread, starred, has_attachments, has_draft
                 FROM threads WHERE id = ?1",
                params![thread_id],
                |r| {
                    let id: String = r.get(0)?;
                    let account_id: String = r.get(1)?;
                    let folder_str: String = r.get(3)?;
                    let ts: i64 = r.get(8)?;
                    Ok(MailThreadRecord {
                        id,
                        account_label: account_label_map
                            .get(&account_id)
                            .cloned()
                            .unwrap_or_default(),
                        account_id,
                        remote_thread_id: r.get(2)?,
                        folder: MailFolder::from_arg(&folder_str),
                        subject: r.get(4)?,
                        snippet: r.get(5)?,
                        from_name: r.get(6)?,
                        from_email: r.get(7)?,
                        last_message_at: ts,
                        time_label: format_relative_time(ts),
                        unread: r.get::<_, i64>(9)? != 0,
                        starred: r.get::<_, i64>(10)? != 0,
                        has_attachments: r.get::<_, i64>(11)? != 0,
                        has_draft: r.get::<_, i64>(12)? != 0,
                        message_count: 0,
                        messages_loaded: true,
                        messages: Vec::new(),
                    })
                },
            )
            .optional()?;
        let Some(mut thread) = thread_opt else {
            return Ok(None);
        };

        let image_map = self.all_images_map()?;
        let messages = self.load_messages_for_thread(thread_id, &image_map)?;
        thread.message_count = messages.len() as u32;
        thread.messages = messages;
        thread.messages_loaded = true;
        Ok(Some(thread))
    }

    fn load_messages_for_thread(
        &self,
        thread_id: &str,
        image_map: &HashMap<String, ImageCacheEntry>,
    ) -> DbResult<Vec<MailMessageRecord>> {
        let mut att_by_msg: HashMap<String, (Vec<AttachmentChip>, Vec<MailInlinePart>)> =
            HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT a.id, a.message_id, a.content_id, a.filename, a.mime_type, a.size_bytes, a.is_inline, a.local_path
                 FROM attachments a
                 JOIN messages m ON m.id = a.message_id
                 WHERE m.thread_id = ?1
                 ORDER BY a.id ASC",
            )?;
            let rows = stmt.query_map(params![thread_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?.max(0) as u64,
                    r.get::<_, i64>(6)? != 0,
                    r.get::<_, Option<String>>(7)?,
                ))
            })?;
            for row in rows {
                let (id, msg_id, cid, filename, mime_type, size_bytes, is_inline, local_path) =
                    row?;
                let existing_path = local_path.filter(|p| !p.is_empty() && Path::new(p).exists());
                let entry = att_by_msg.entry(msg_id).or_default();
                if is_inline {
                    if let (Some(content_id), Some(lp)) = (cid, existing_path) {
                        entry.1.push(MailInlinePart {
                            content_id,
                            mime_type,
                            local_path: lp,
                        });
                    }
                } else {
                    entry.0.push(AttachmentChip {
                        id,
                        filename,
                        mime_type,
                        size_bytes,
                        downloaded: existing_path.is_some(),
                        local_path: existing_path,
                        removable: false,
                    });
                }
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT id, thread_id, account_id, remote_message_id, rfc_message_id, in_reply_to, references_hdr,
                    from_name, from_email, reply_to, to_json, cc_json, date_ms, is_unread, is_starred, is_draft,
                    body_plain, body_html_raw IS NOT NULL, reader_doc_json, original_doc_json,
                    list_unsubscribe, list_unsubscribe_post
             FROM messages WHERE thread_id = ?1 ORDER BY date_ms ASC",
        )?;
        let rows = stmt.query_map(params![thread_id], |r| {
            let id: String = r.get(0)?;
            let tid: String = r.get(1)?;
            let to_str: String = r.get(10)?;
            let cc_str: String = r.get(11)?;
            let date_ms: i64 = r.get(12)?;
            let reader_str: Option<String> = r.get(18)?;
            let orig_str: Option<String> = r.get(19)?;
            let mut reader_doc: Option<RichDoc> = reader_str
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            let mut original_doc: Option<RichDoc> = orig_str
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            if let Some(d) = &mut reader_doc {
                patch_doc_image_paths(d, image_map, false);
            }
            if let Some(d) = &mut original_doc {
                patch_doc_image_paths(d, image_map, false);
            }
            Ok(MailMessageRecord {
                id,
                thread_id: tid,
                account_id: r.get(2)?,
                remote_message_id: r.get(3)?,
                rfc_message_id: r.get(4)?,
                in_reply_to: r.get(5)?,
                references: r.get(6)?,
                from_name: r.get(7)?,
                from_email: r.get(8)?,
                reply_to: r.get(9)?,
                to: serde_json::from_str(&to_str).unwrap_or_default(),
                cc: serde_json::from_str(&cc_str).unwrap_or_default(),
                date_ms,
                date_label: format_message_timestamp(date_ms),
                unread: r.get::<_, i64>(13)? != 0,
                starred: r.get::<_, i64>(14)? != 0,
                is_draft: r.get::<_, i64>(15)? != 0,
                body_plain: r.get(16)?,
                has_html: r.get::<_, i64>(17)? != 0,
                reader_doc,
                original_doc,
                attachments: Vec::new(),
                inline_parts: Vec::new(),
                list_unsubscribe: r.get(20)?,
                list_unsubscribe_post: r.get(21)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            let mut m = row?;
            if let Some((atts, inlines)) = att_by_msg.remove(&m.id) {
                m.attachments = atts;
                m.inline_parts = inlines;
            }
            // Build per-message `cid:` map: scoped failure/tracker entries (`cid:{msg_id}:{norm_cid}`)
            // first, overridden by real downloaded `m.inline_parts` so one message's failure or
            // tracker NEVER poisons another message sharing the same Content-ID (e.g. `logo`).
            let scoped_prefix = format!("cid:{}:", m.id);
            let mut cid_cache = HashMap::new();
            for (k, v) in image_map {
                if let Some(norm) = k.strip_prefix(&scoped_prefix) {
                    cid_cache.insert(format!("cid:{norm}"), v.clone());
                }
            }
            for p in &m.inline_parts {
                if !p.local_path.is_empty() && Path::new(&p.local_path).exists() {
                    cid_cache.insert(
                        format!("cid:{}", crate::html::normalize_cid(&p.content_id)),
                        ImageCacheEntry {
                            local_path: Some(p.local_path.clone()),
                            width: 0,
                            height: 0,
                            status: "ready".into(),
                        },
                    );
                }
            }
            if !cid_cache.is_empty() {
                if let Some(d) = &mut m.reader_doc {
                    patch_doc_image_paths(d, &cid_cache, true);
                }
                if let Some(d) = &mut m.original_doc {
                    patch_doc_image_paths(d, &cid_cache, true);
                }
            }
            out.push(m);
        }
        Ok(out)
    }

    fn rebuild_stale_for_hydration(
        &self,
        open_thread_ids: &HashSet<String>,
        images_dir: Option<&Path>,
    ) -> DbResult<()> {
        for tid in open_thread_ids {
            self.rebuild_thread_rich_docs_if_stale(tid, images_dir)?;
        }
        let first_inbox: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM threads WHERE LOWER(folder) = 'inbox' ORDER BY last_message_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(tid) = first_inbox
            && !open_thread_ids.contains(&tid)
        {
            self.rebuild_thread_rich_docs_if_stale(&tid, images_dir)?;
        }
        Ok(())
    }

    /// Convenience snapshot hydrator (loads all thread headers + full messages for top Inbox thread).
    pub fn hydrate_snapshot(&self, syncing: bool) -> DbResult<MailHydration> {
        self.hydrate_snapshot_scoped(syncing, &HashMap::new(), &HashSet::new())
    }

    /// Atomic MVCC WAL snapshot hydrator pairing the exact `db_rev.seq` with the hydrated rows.
    pub fn hydrate_snapshot_scoped_with_rev(
        &self,
        syncing: bool,
        active_phases: &HashMap<String, MailSyncPhase>,
        open_thread_ids: &HashSet<String>,
    ) -> DbResult<(u64, MailHydration)> {
        self.rebuild_stale_for_hydration(open_thread_ids, None)?;
        self.with_read_snapshot(|db| {
            db.hydrate_snapshot_scoped_inner(syncing, active_phases, open_thread_ids)
        })
    }

    /// Scalable, ZERO-limit `MailHydration` snapshot:
    /// - Loads ALL synced thread summary headers (no arbitrary 500 cap!)
    /// - Loads full message bodies + attachments + `RichDoc` ONLY for `open_thread_ids` (plus top Inbox thread on cold boot)
    /// - Includes exact per-account sync progress (`synced_messages`, `synced_threads`, `remote_total`, `sync_phase`, `backfill_done`)
    pub fn hydrate_snapshot_scoped(
        &self,
        syncing: bool,
        active_phases: &HashMap<String, MailSyncPhase>,
        open_thread_ids: &HashSet<String>,
    ) -> DbResult<MailHydration> {
        self.rebuild_stale_for_hydration(open_thread_ids, None)?;
        self.hydrate_snapshot_scoped_inner(syncing, active_phases, open_thread_ids)
    }

    fn hydrate_snapshot_scoped_inner(
        &self,
        syncing: bool,
        active_phases: &HashMap<String, MailSyncPhase>,
        open_thread_ids: &HashSet<String>,
    ) -> DbResult<MailHydration> {
        let stored_accounts = self.list_accounts()?;
        let all_aliases = self.list_aliases(None)?;
        let mut account_label_map: HashMap<String, String> = HashMap::new();

        let mut accounts: Vec<MailAccount> = Vec::with_capacity(stored_accounts.len());
        for a in stored_accounts {
            let label = if !a.display_name.trim().is_empty() {
                a.display_name.clone()
            } else {
                a.email.clone()
            };
            account_label_map.insert(a.id.clone(), label);
            let aliases = all_aliases
                .iter()
                .filter(|al| al.account_id == a.id)
                .cloned()
                .collect();
            let (synced_messages, synced_threads, pending_ops) =
                self.count_account_stats(&a.id).unwrap_or((0, 0, 0));
            let phase = active_phases.get(&a.id).copied().unwrap_or_else(|| {
                if a.last_error.is_some() {
                    MailSyncPhase::Error
                } else if syncing {
                    if a.backfill_done {
                        MailSyncPhase::Syncing
                    } else {
                        MailSyncPhase::Backfilling
                    }
                } else {
                    MailSyncPhase::Idle
                }
            });
            let shared = superapp_accounts::get_account(&self.conn, &a.id)
                .ok()
                .flatten();
            accounts.push(MailAccount {
                id: a.id,
                provider: a.provider,
                email: a.email,
                display_name: a.display_name,
                last_synced_label: format_relative_time(a.last_synced_at),
                syncing: matches!(phase, MailSyncPhase::Syncing | MailSyncPhase::Backfilling),
                last_error: a.last_error,
                aliases,
                sync_phase: phase,
                synced_messages,
                synced_threads,
                remote_total: (a.remote_total > 0).then_some(a.remote_total),
                backfill_done: a.backfill_done,
                pending_ops,
                google_sub: shared.as_ref().map(|s| s.google_sub.clone()).unwrap_or_default(),
                granted_scopes: shared.as_ref().map(|s| s.granted_scopes.clone()).unwrap_or_default(),
                mail_enabled: shared.as_ref().is_none_or(|s| s.mail_enabled),
                calendar_enabled: shared.as_ref().is_some_and(|s| s.calendar_enabled),
                calendar_last_error: shared.and_then(|s| s.calendar_last_error),
            });
        }

        // Count messages per thread in one fast grouped scan (no JSON deserialization!).
        let mut msg_counts: HashMap<String, u32> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT thread_id, COUNT(*) FROM messages GROUP BY thread_id")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32,
                ))
            })?;
            for row in rows {
                let (tid, cnt) = row?;
                msg_counts.insert(tid, cnt);
            }
        }

        // Load ALL thread summary headers ordered by most recent message (ZERO arbitrary row cap!).
        let mut threads = Vec::new();
        let mut first_inbox_tid: Option<String> = None;
        let mut known_contacts_set: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, account_id, remote_thread_id, folder, subject, snippet,
                        from_name, from_email, last_message_at, unread, starred, has_attachments, has_draft
                 FROM threads ORDER BY last_message_at DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id: String = r.get(0)?;
                let account_id: String = r.get(1)?;
                let folder_str: String = r.get(3)?;
                let ts: i64 = r.get(8)?;
                Ok(MailThreadRecord {
                    id,
                    account_label: account_label_map
                        .get(&account_id)
                        .cloned()
                        .unwrap_or_default(),
                    account_id,
                    remote_thread_id: r.get(2)?,
                    folder: MailFolder::from_arg(&folder_str),
                    subject: r.get(4)?,
                    snippet: r.get(5)?,
                    from_name: r.get(6)?,
                    from_email: r.get(7)?,
                    last_message_at: ts,
                    time_label: format_relative_time(ts),
                    unread: r.get::<_, i64>(9)? != 0,
                    starred: r.get::<_, i64>(10)? != 0,
                    has_attachments: r.get::<_, i64>(11)? != 0,
                    has_draft: r.get::<_, i64>(12)? != 0,
                    message_count: 0,
                    messages_loaded: false,
                    messages: Vec::new(),
                })
            })?;
            for row in rows {
                let mut t = row?;
                t.message_count = msg_counts.get(&t.id).copied().unwrap_or(0);
                if first_inbox_tid.is_none() && t.folder == MailFolder::Inbox {
                    first_inbox_tid = Some(t.id.clone());
                }
                if known_contacts_set.len() < 500 && !t.from_email.is_empty() {
                    let display = if t.from_name.is_empty() || t.from_name == t.from_email {
                        t.from_email.clone()
                    } else {
                        format!("{} <{}>", t.from_name, t.from_email)
                    };
                    known_contacts_set
                        .entry(t.from_email.to_ascii_lowercase())
                        .or_insert(display);
                }
                threads.push(t);
            }
        }

        // Hydrate full message bodies ONLY for active open threads (plus top Inbox thread on cold boot).
        let mut to_hydrate: HashSet<String> = open_thread_ids.clone();
        if let Some(first) = first_inbox_tid {
            to_hydrate.insert(first);
        }
        if !to_hydrate.is_empty() {
            let image_map = self.all_images_map()?;
            for t in &mut threads {
                if to_hydrate.contains(&t.id) {
                    t.messages = self.load_messages_for_thread(&t.id, &image_map)?;
                    t.message_count = t.messages.len() as u32;
                    t.messages_loaded = true;
                }
            }
        }

        let drafts = self.list_drafts()?;
        let mut known_contacts: Vec<String> = known_contacts_set.into_values().collect();
        known_contacts.sort();

        Ok(MailHydration {
            live_mode: true,
            accounts,
            threads,
            drafts,
            known_contacts,
            syncing,
        })
    }
}

fn patch_doc_image_paths(
    doc: &mut RichDoc,
    cache: &HashMap<String, ImageCacheEntry>,
    include_cid: bool,
) {
    patch_blocks(&mut doc.blocks, cache, include_cid);
}

fn patch_span_vec(
    spans: &mut Vec<superapp_core::ui::InlineSpan>,
    cache: &HashMap<String, ImageCacheEntry>,
    include_cid: bool,
) {
    use superapp_core::ui::InlineSpan;
    spans.retain_mut(|s| {
        if let InlineSpan::InlineImage {
            hash,
            local_path,
            width,
            height,
            failed,
            ..
        } = s
        {
            if !include_cid && hash.starts_with("cid:") {
                return true;
            }
            if let Some(entry) = cache.get(hash.as_str()) {
                match entry.status.as_str() {
                    "blocked_tracker" => return false,
                    "failed" => {
                        *failed = true;
                    }
                    "ready" => {
                        if let Some(ref p) = entry.local_path {
                            *local_path = Some(p.clone());
                            *failed = false;
                            if entry.width > 0 && entry.height > 0 {
                                if *width == 0 && *height == 0 {
                                    *width = entry.width;
                                    *height = entry.height;
                                } else if *width > 0 && *height == 0 {
                                    *height = ((*width as f64) * (entry.height as f64)
                                        / (entry.width as f64))
                                        .round()
                                        .clamp(1.0, u16::MAX as f64)
                                        as u16;
                                } else if *width == 0 && *height > 0 {
                                    *width = ((*height as f64) * (entry.width as f64)
                                        / (entry.height as f64))
                                        .round()
                                        .clamp(1.0, u16::MAX as f64)
                                        as u16;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            } else if local_path
                .as_deref()
                .is_some_and(|p| !p.is_empty() && !Path::new(p).exists())
            {
                *local_path = None;
            }
        }
        true
    });
}

fn patch_blocks(
    blocks: &mut Vec<superapp_core::ui::DocBlock>,
    cache: &HashMap<String, ImageCacheEntry>,
    include_cid: bool,
) {
    use superapp_core::ui::DocBlock;
    blocks.retain_mut(|block| {
        match block {
            DocBlock::Image {
                hash,
                local_path,
                width,
                height,
                failed,
                ..
            } => {
                if !include_cid && hash.starts_with("cid:") {
                    return true;
                }
                if let Some(entry) = cache.get(hash.as_str()) {
                    match entry.status.as_str() {
                        "blocked_tracker" => return false,
                        "failed" => {
                            *failed = true;
                        }
                        "ready" => {
                            if let Some(ref p) = entry.local_path {
                                *local_path = Some(p.clone());
                                *failed = false;
                                if entry.width > 0 && entry.height > 0 {
                                    match (*width, *height) {
                                        (None, None) => {
                                            *width = Some(entry.width);
                                            *height = Some(entry.height);
                                        }
                                        (Some(w), None) if w > 0 => {
                                            *height = Some(
                                                ((w as f64) * (entry.height as f64)
                                                    / (entry.width as f64))
                                                    .round()
                                                    .clamp(1.0, u16::MAX as f64)
                                                    as u16,
                                            );
                                        }
                                        (None, Some(h)) if h > 0 => {
                                            *width = Some(
                                                ((h as f64) * (entry.width as f64)
                                                    / (entry.height as f64))
                                                    .round()
                                                    .clamp(1.0, u16::MAX as f64)
                                                    as u16,
                                            );
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else if local_path
                    .as_deref()
                    .is_some_and(|p| !p.is_empty() && !Path::new(p).exists())
                {
                    *local_path = None;
                }
            }
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                patch_span_vec(spans, cache, include_cid);
            }
            DocBlock::Table { headers, rows, .. } => {
                for cell in headers.iter_mut() {
                    patch_span_vec(cell, cache, include_cid);
                }
                for row in rows.iter_mut() {
                    for cell in row.iter_mut() {
                        patch_span_vec(cell, cache, include_cid);
                    }
                }
            }
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                patch_blocks(blocks, cache, include_cid);
            }
            DocBlock::List { items, .. } => {
                for item in items.iter_mut() {
                    patch_blocks(item, cache, include_cid);
                }
            }
            DocBlock::Columns { cols } => {
                for col in cols.iter_mut() {
                    patch_blocks(col, cache, include_cid);
                }
            }
            _ => {}
        }
        true
    });
}

pub fn format_relative_time(ms: i64) -> String {
    if ms <= 0 {
        return "Never".into();
    }
    let Some(dt) = Utc.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let local: DateTime<Local> = dt.with_timezone(&Local);
    let now = Local::now();
    if local.date_naive() == now.date_naive() {
        local.format("%H:%M").to_string()
    } else if local.format("%Y").to_string() == now.format("%Y").to_string() {
        local.format("%b %d").to_string()
    } else {
        local.format("%Y-%m-%d").to_string()
    }
}

fn merge_preserved_attachment_paths(
    target: &mut [AttachmentChip],
    existing: &[AttachmentChip],
) {
    for chip in target.iter_mut() {
        if chip.downloaded && chip.local_path.is_some() {
            continue;
        }
        let matched = existing
            .iter()
            .find(|e| e.id == chip.id && e.downloaded && e.local_path.is_some())
            .or_else(|| {
                existing.iter().find(|e| {
                    e.downloaded
                        && e.local_path.is_some()
                        && e.filename == chip.filename
                        && (chip.size_bytes == 0 || e.size_bytes == chip.size_bytes)
                })
            });
        if let Some(m) = matched
            && let Some(ref lp) = m.local_path
            && Path::new(lp).exists()
        {
            chip.local_path = Some(lp.clone());
            chip.downloaded = true;
        }
    }
}

pub fn format_message_timestamp(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let Some(dt) = Utc.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let local: DateTime<Local> = dt.with_timezone(&Local);
    local.format("%b %d, %Y %H:%M").to_string()
}

/// Strips leading reply/forward prefixes (`Re:`, `AW:`, `Sv:`, `Antw:`, `Fwd:`, `Fw:`)
/// when normalizing a root message's subject; returns the original string if stripping would empty it.
pub fn strip_reply_or_fwd_prefix(subject: &str) -> String {
    let mut cur = subject.trim();
    loop {
        let lower = cur.to_ascii_lowercase();
        let rest = if let Some(after) = strip_single_prefix(&lower, cur) {
            after.trim_start()
        } else {
            break;
        };
        if rest.is_empty() {
            break;
        }
        cur = rest;
    }
    cur.to_string()
}

fn strip_single_prefix<'a>(lower: &str, orig: &'a str) -> Option<&'a str> {
    const PREFIXES: &[&str] = &["re", "aw", "sv", "antw", "fwd", "fw"];
    for p in PREFIXES {
        if let Some(after_p) = lower.strip_prefix(p) {
            let mut idx = p.len();
            let rest_lower = if after_p.starts_with('[') {
                if let Some(close) = after_p.find(']') {
                    if after_p[1..close].chars().all(|c| c.is_ascii_digit()) {
                        idx += close + 1;
                        &lower[idx..]
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            } else {
                after_p
            };
            if rest_lower.starts_with(':') {
                idx += 1;
                return orig.get(idx..);
            }
        }
    }
    None
}

/// Builds a clean single-line Inbox snippet, stripping invisible email preheader filler characters
/// and markdown link wrappers (`[Label](https://...)` -> `Label`).
pub fn clean_snippet(raw: &str) -> String {
    let unlinked = strip_markdown_links_and_urls(raw);
    let mut out = String::new();
    let mut prev_ws = true;
    for ch in unlinked.chars() {
        if matches!(
            ch,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}' | '\u{034F}'
        ) {
            continue;
        }
        if ch.is_whitespace() || ch == '\u{00A0}' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
            if out.chars().count() >= 180 {
                break;
            }
        }
    }
    out.trim().to_string()
}

/// Extracts a readable Inbox snippet from `body_plain`, skipping leading `"View in Your Browser"`,
/// `"Onlineversion"`, bare URLs, and 1-word logo alt-text lines when genuine email prose follows.
pub fn extract_clean_snippet(body_plain: &str) -> String {
    let mut candidates: Vec<String> = Vec::new();
    let mut fallback = String::new();
    for raw_line in body_plain.lines().take(24) {
        let line = clean_snippet(raw_line);
        if line.is_empty() {
            continue;
        }
        if fallback.is_empty() {
            fallback = line.clone();
        }
        if is_snippet_boilerplate(&line) {
            continue;
        }
        candidates.push(line);
        let joined_len: usize = candidates.iter().map(|s| s.chars().count()).sum();
        if joined_len >= 140 || candidates.len() >= 3 {
            break;
        }
    }
    let joined = if candidates.is_empty() {
        fallback
    } else {
        candidates.join(" · ")
    };
    joined.chars().take(180).collect()
}

fn is_snippet_boilerplate(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let trimmed = lower.trim_matches(|c: char| !c.is_alphanumeric() && c != ' ');
    if trimmed.is_empty() {
        return true;
    }
    const BOILERPLATE: &[&str] = &[
        "view in your browser",
        "view in browser",
        "view online",
        "open in browser",
        "onlineversion",
        "online version",
        "unsubscribe",
        "abmelden",
        "datenschutzhinweis",
        "logo",
        "логотип",
    ];
    if BOILERPLATE.iter().any(|b| trimmed == *b || lower.contains(b)) && line.chars().count() < 80 {
        return true;
    }
    // Single-word image alt label like `dbrand`, `tso`, `Makera`, `Galaxus`
    if !line.contains(' ') && line.chars().count() <= 16 && !line.contains('@') {
        return true;
    }
    false
}

fn strip_markdown_links_and_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input.trim_start_matches('#').trim_start();
    while !rest.is_empty() {
        if rest.starts_with('[')
            && let Some(close_b) = rest.find(']')
        {
            let inner = &rest[1..close_b];
            let after_b = &rest[close_b + 1..];
            if after_b.starts_with('(')
                && let Some(close_p) = after_b.find(')')
            {
                let url = &after_b[1..close_p];
                if url.starts_with("http://")
                    || url.starts_with("https://")
                    || url.starts_with("mailto:")
                {
                    if !inner.starts_with("http://") && !inner.starts_with("https://") {
                        out.push_str(inner);
                    }
                    rest = &after_b[close_p + 1..];
                    continue;
                }
            }
            // Bare `[https://...]` image URL fallback emitted by html2text
            if inner.starts_with("http://") || inner.starts_with("https://") {
                rest = after_b;
                continue;
            }
        }
        // Parenthesized bare URL `(https://...)` or empty `( )` emitted by plain-text extractors
        if rest.starts_with('(')
            && let Some(close_p) = rest.find(')')
        {
            let inner = rest[1..close_p].trim();
            if inner.is_empty()
                || inner.starts_with("http://")
                || inner.starts_with("https://")
                || inner.starts_with("mailto:")
            {
                rest = &rest[close_p + 1..];
                continue;
            }
        }
        if (rest.starts_with("http://") || rest.starts_with("https://"))
            && (out.is_empty() || out.ends_with(char::is_whitespace))
        {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ')' || c == ']')
                .unwrap_or(rest.len());
            rest = &rest[end..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_schema_fts5_drafts_and_hydration_roundtrip() {
        let db = MailDb::open_in_memory().expect("open in-memory db");
        db.upsert_account(&StoredAccountRow {
            id: "acc-fm".into(),
            provider: MailProviderKind::Fastmail,
            email: "andrey@fastmail.com".into(),
            display_name: "Fastmail".into(),
            api_url: "https://api.fastmail.com/jmap/api/".into(),
            upload_url: String::new(),
            download_url: String::new(),
            remote_account_id: "u123".into(),
            sync_cursor: "s1".into(),
            folder_map_json: "{}".into(),
            last_synced_at: Utc::now().timestamp_millis(),
            last_error: None,
            backfill_cursor: String::new(),
            backfill_done: true,
            remote_total: 1,
            resync_gen: 0,
            resync_active: false,
        })
        .unwrap();

        let thread = MailThreadRecord {
            id: "thr-1".into(),
            account_id: "acc-fm".into(),
            account_label: "Fastmail".into(),
            remote_thread_id: "T1".into(),
            folder: MailFolder::Inbox,
            subject: "Quarterly Hardware Prototype".into(),
            snippet: "Metal shader benchmarks hit 120 FPS.".into(),
            from_name: "Elena".into(),
            from_email: "elena@atelier.studio".into(),
            last_message_at: Utc::now().timestamp_millis(),
            time_label: String::new(),
            unread: true,
            starred: false,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: false,
            messages: Vec::new(),
        };
        db.upsert_thread(&thread).unwrap();

        let msg = MailMessageRecord {
            id: "msg-1".into(),
            thread_id: "thr-1".into(),
            account_id: "acc-fm".into(),
            remote_message_id: "M1".into(),
            rfc_message_id: Some("<m1@atelier.studio>".into()),
            in_reply_to: None,
            references: None,
            from_name: "Elena".into(),
            from_email: "elena@atelier.studio".into(),
            reply_to: None,
            to: vec!["andrey@fastmail.com".into()],
            cc: Vec::new(),
            date_ms: Utc::now().timestamp_millis(),
            date_label: String::new(),
            unread: true,
            starred: false,
            is_draft: false,
            body_plain: "Metal shader benchmarks hit 120 FPS on Fold 8.".into(),
            has_html: true,
            reader_doc: Some(RichDoc::plain_text("Metal shader benchmarks hit 120 FPS.")),
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &msg,
            &thread.subject,
            Some("<p>Metal shader benchmarks</p>"),
            Some(MailFolder::Inbox),
        )
        .unwrap();

        let hits = db.search_threads_fts("benchmarks Fold", 10).unwrap();
        assert_eq!(hits, vec!["thr-1"]);

        let hydrated = db.hydrate_snapshot(false).unwrap();
        assert_eq!(hydrated.accounts.len(), 1);
        assert_eq!(hydrated.threads.len(), 1);
        assert_eq!(hydrated.threads[0].messages.len(), 1);
    }

    #[test]
    fn delete_single_message_recomputes_thread_and_reconcile_preserves_queued_send() {
        let db = MailDb::open_in_memory().expect("open in-memory db");
        db.upsert_account(&StoredAccountRow {
            id: "acc-fm".into(),
            provider: MailProviderKind::Fastmail,
            email: "andrey@fastmail.com".into(),
            display_name: "Fastmail".into(),
            api_url: String::new(),
            upload_url: String::new(),
            download_url: String::new(),
            remote_account_id: "u1".into(),
            sync_cursor: "s1".into(),
            folder_map_json: "{}".into(),
            last_synced_at: 1000,
            last_error: None,
            backfill_cursor: String::new(),
            backfill_done: true,
            remote_total: 2,
            resync_gen: 0,
            resync_active: false,
        })
        .unwrap();
        db.upsert_thread(&MailThreadRecord {
            id: "acc-fm:t:T1".into(),
            account_id: "acc-fm".into(),
            account_label: "Fastmail".into(),
            remote_thread_id: "T1".into(),
            folder: MailFolder::Inbox,
            subject: "Two message thread".into(),
            snippet: "Latest".into(),
            from_name: "Bob".into(),
            from_email: "bob@example.com".into(),
            last_message_at: 2000,
            time_label: String::new(),
            unread: true,
            starred: true,
            has_attachments: false,
            has_draft: false,
            message_count: 2,
            messages_loaded: false,
            messages: Vec::new(),
        })
        .unwrap();
        let make_msg = |rmid: &str, date_ms: i64, unread: bool, starred: bool| MailMessageRecord {
            id: format!("acc-fm:m:{rmid}"),
            thread_id: "acc-fm:t:T1".into(),
            account_id: "acc-fm".into(),
            remote_message_id: rmid.into(),
            rfc_message_id: None,
            in_reply_to: None,
            references: None,
            from_name: "Alice".into(),
            from_email: "alice@example.com".into(),
            reply_to: None,
            to: vec!["andrey@fastmail.com".into()],
            cc: Vec::new(),
            date_ms,
            date_label: String::new(),
            unread,
            starred,
            is_draft: false,
            body_plain: format!("Body {rmid}"),
            has_html: false,
            reader_doc: None,
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &make_msg("M1", 1000, false, false),
            "Two message thread",
            None,
            Some(MailFolder::Inbox),
        )
        .unwrap();
        db.upsert_message(
            &make_msg("M2", 2000, true, true),
            "Two message thread",
            None,
            Some(MailFolder::Sent),
        )
        .unwrap();

        // Replying with a Sent message must keep the thread in Inbox!
        db.recompute_thread_metadata("acc-fm:t:T1").unwrap();
        let snap_before = db.hydrate_snapshot(false).unwrap();
        assert_eq!(snap_before.threads[0].folder, MailFolder::Inbox);

        // Deleting M2 keeps M1 and recomputes unread/starred back to false.
        db.delete_message_and_recompute_thread("acc-fm", "M2")
            .unwrap();
        let snap = db.hydrate_snapshot(false).unwrap();
        assert_eq!(snap.threads.len(), 1);
        assert_eq!(snap.threads[0].messages.len(), 1);
        assert_eq!(snap.threads[0].messages[0].remote_message_id, "M1");
        assert!(!snap.threads[0].unread);
        assert!(!snap.threads[0].starred);

        // Reconciling a server draft matches by remote_draft_id and never clobbers QueuedSend.
        let mut local_draft = MailDraftRecord {
            id: "draft-local-99".into(),
            account_id: "acc-fm".into(),
            remote_draft_id: Some("D42".into()),
            body_plain: "Final queued text".into(),
            lifecycle: DraftLifecycle::QueuedSend,
            send_after_ms: Some(999_999),
            ..Default::default()
        };
        let _ = &mut local_draft;
        db.upsert_draft(&local_draft).unwrap();

        let server_draft = MailDraftRecord {
            id: "srv-acc-fm-D42".into(),
            account_id: "acc-fm".into(),
            remote_draft_id: Some("D42".into()),
            body_plain: "Older server text".into(),
            lifecycle: DraftLifecycle::SavedServer,
            ..Default::default()
        };
        db.reconcile_server_draft(&server_draft).unwrap();

        let loaded = db.get_draft_by_id("draft-local-99").unwrap().unwrap();
        assert_eq!(loaded.lifecycle, DraftLifecycle::QueuedSend);
        assert_eq!(loaded.body_plain, "Final queued text");
        assert!(db.get_draft_by_id("srv-acc-fm-D42").unwrap().is_none());

        // Local draft with attachments must NOT lose its attachment paths when server draft syncs back!
        let tmp_att = std::env::temp_dir().join("superapp-test-att-r2.bin");
        let _ = std::fs::write(&tmp_att, b"pdf-bytes");
        let mut local_att_draft = MailDraftRecord {
            id: "draft-local-100".into(),
            account_id: "acc-fm".into(),
            remote_draft_id: Some("D55".into()),
            body_plain: "Local edit with attachment".into(),
            attachments: vec![AttachmentChip {
                id: "local-att-1".into(),
                filename: "spec.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 9,
                downloaded: true,
                local_path: Some(tmp_att.to_string_lossy().into_owned()),
                removable: true,
            }],
            lifecycle: DraftLifecycle::SavedServer,
            ..Default::default()
        };
        db.upsert_draft(&local_att_draft).unwrap();
        let srv_no_path = MailDraftRecord {
            id: "srv-acc-fm-D55".into(),
            account_id: "acc-fm".into(),
            remote_draft_id: Some("D55".into()),
            body_plain: "Stale server copy".into(),
            attachments: vec![AttachmentChip {
                id: "acc-fm:m:D55:att:p1".into(),
                filename: "spec.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 9,
                downloaded: false,
                local_path: None,
                removable: true,
            }],
            forwarding_attachments_pending: true,
            lifecycle: DraftLifecycle::SavedServer,
            ..Default::default()
        };
        db.reconcile_server_draft(&srv_no_path).unwrap();
        let after_sync = db.get_draft_by_id("draft-local-100").unwrap().unwrap();
        assert_eq!(after_sync.body_plain, "Local edit with attachment");
        assert!(!after_sync.forwarding_attachments_pending);
        assert!(after_sync.attachments[0].local_path.is_some());

        // Late finish_draft_sync after Send -> Undo must NOT overwrite newer body B with stale A!
        let mut draft_a = local_att_draft.clone();
        draft_a.body_plain = "Body A".into();
        let (syncing_a, gen_a) = match db.begin_draft_sync(&draft_a).unwrap() {
            BeginDraftSyncOutcome::ReadyToSync(d, g) => (*d, g),
            other => panic!("expected ReadyToSync, got {other:?}"),
        };
        let mut draft_b = syncing_a.clone();
        draft_b.body_plain = "Body B".into();
        db.queue_draft_send(&draft_b, 999_999).unwrap().unwrap();
        assert!(db.cancel_queued_draft(&draft_b.id).unwrap());
        // Now stale upload A finishes: body B and Editing lifecycle MUST survive!
        assert_eq!(
            db.finish_draft_sync(&syncing_a, gen_a, "D56").unwrap(),
            DraftSyncOutcome::Committed
        );
        let after_undo = db.get_draft_by_id(&draft_b.id).unwrap().unwrap();
        assert_eq!(after_undo.body_plain, "Body B");
        assert_eq!(after_undo.lifecycle, DraftLifecycle::Editing);
        assert_eq!(after_undo.remote_draft_id.as_deref(), Some("D56"));

        // Sending + late save returning SAME remote_draft_id (Gmail PUT in-place) MUST return
        // IgnoreActiveSend (never DELETE the active draft!), while a DIFFERENT id returns DiscardOrphanRemote.
        db.queue_draft_send(&after_undo, 999_999).unwrap().unwrap();
        let sending_row = db.promote_draft_to_sending(&after_undo.id).unwrap().unwrap();
        assert_eq!(
            db.finish_draft_sync(&sending_row, gen_a, "D56").unwrap(),
            DraftSyncOutcome::IgnoreActiveSend
        );
        assert_eq!(
            db.finish_draft_sync(&sending_row, gen_a, "D-NEW-JMAP").unwrap(),
            DraftSyncOutcome::DiscardOrphanRemote
        );

        // Late finish_draft_sync must NEVER resurrect a discarded draft!
        db.delete_draft("draft-local-100").unwrap();
        local_att_draft.body_plain = "late save".into();
        assert_eq!(
            db.finish_draft_sync(&local_att_draft, gen_a, "D55").unwrap(),
            DraftSyncOutcome::DiscardOrphanRemote
        );
        assert!(db.get_draft_by_id("draft-local-100").unwrap().is_none());
        let _ = std::fs::remove_file(&tmp_att);
    }

    #[test]
    fn unlimited_hydration_selective_loading_and_table_image_patching() {
        use superapp_core::ui::{Align, DocBlock, InlineSpan};

        let db = MailDb::open_in_memory().unwrap();
        let acc = StoredAccountRow {
            id: "fm:big@fastmail.com".into(),
            provider: MailProviderKind::Fastmail,
            email: "big@fastmail.com".into(),
            display_name: "Big".into(),
            api_url: "https://api.fastmail.com/jmap/api/".into(),
            upload_url: String::new(),
            download_url: String::new(),
            remote_account_id: "u1".into(),
            sync_cursor: "s1".into(),
            folder_map_json: "{}".into(),
            last_synced_at: 1000,
            last_error: None,
            backfill_cursor: "anchor:m100|100".into(),
            backfill_done: false,
            remote_total: 1200,
            resync_gen: 0,
            resync_active: false,
        };
        db.upsert_account(&acc).unwrap();

        // Insert 620 threads (> old 500 cap!) in one transaction to verify ZERO artificial limit.
        db.with_transaction(|tx| {
            for i in 0..620i64 {
                let tid = format!("fm:big@fastmail.com:t:T{i}");
                let mid = format!("fm:big@fastmail.com:m:M{i}");
                let folder = if i % 5 == 0 {
                    MailFolder::Inbox
                } else {
                    MailFolder::Archive
                };
                tx.upsert_thread(&MailThreadRecord {
                    id: tid.clone(),
                    account_id: acc.id.clone(),
                    account_label: "Big".into(),
                    remote_thread_id: format!("T{i}"),
                    folder,
                    subject: format!("Thread #{i}"),
                    snippet: format!("Snippet {i}"),
                    from_name: "Alice".into(),
                    from_email: "alice@example.com".into(),
                    last_message_at: 10_000 + i,
                    time_label: String::new(),
                    unread: i % 2 == 0,
                    starred: false,
                    has_attachments: false,
                    has_draft: false,
                    message_count: 1,
                    messages_loaded: true,
                    messages: Vec::new(),
                })?;
                tx.upsert_message(
                    &MailMessageRecord {
                        id: mid,
                        thread_id: tid,
                        account_id: acc.id.clone(),
                        remote_message_id: format!("M{i}"),
                        rfc_message_id: None,
                        in_reply_to: None,
                        references: None,
                        from_name: "Alice".into(),
                        from_email: "alice@example.com".into(),
                        reply_to: None,
                        to: vec!["big@fastmail.com".into()],
                        cc: Vec::new(),
                        date_ms: 10_000 + i,
                        date_label: String::new(),
                        unread: i % 2 == 0,
                        starred: false,
                        is_draft: false,
                        body_plain: format!("Body text {i}"),
                        has_html: false,
                        reader_doc: None,
                        original_doc: None,
                        attachments: Vec::new(),
                        inline_parts: Vec::new(),
                        list_unsubscribe: None,
                        list_unsubscribe_post: None,
                    },
                    &format!("Thread #{i}"),
                    None,
                    Some(folder),
                )?;
            }
            Ok(())
        })
        .unwrap();

        // Hydrate scoped with one explicitly open old thread T5.
        let mut open = HashSet::new();
        open.insert("fm:big@fastmail.com:t:T5".into());
        let mut phases = HashMap::new();
        phases.insert(acc.id.clone(), MailSyncPhase::Backfilling);
        let snap = db.hydrate_snapshot_scoped(true, &phases, &open).unwrap();

        // ALL 620 threads must be present (no 500 cap!), with exact stats.
        assert_eq!(snap.threads.len(), 620);
        assert_eq!(snap.accounts[0].synced_messages, 620);
        assert_eq!(snap.accounts[0].synced_threads, 620);
        assert_eq!(snap.accounts[0].remote_total, Some(1200));
        assert_eq!(snap.accounts[0].sync_phase, MailSyncPhase::Backfilling);

        // Only top Inbox thread (T615) and open thread (T5) have full messages loaded!
        let loaded_ids: Vec<&str> = snap
            .threads
            .iter()
            .filter(|t| t.messages_loaded)
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(loaded_ids.len(), 2);
        assert!(loaded_ids.contains(&"fm:big@fastmail.com:t:T615"));
        assert!(loaded_ids.contains(&"fm:big@fastmail.com:t:T5"));

        // Older unhydrated thread T0 still knows message_count == 1 and loads on demand in full.
        let t0_summary = snap
            .threads
            .iter()
            .find(|t| t.id == "fm:big@fastmail.com:t:T0")
            .unwrap();
        assert!(!t0_summary.messages_loaded);
        assert_eq!(t0_summary.message_count, 1);
        let t0_full = db
            .load_thread_with_messages("fm:big@fastmail.com:t:T0")
            .unwrap()
            .unwrap();
        assert!(t0_full.messages_loaded);
        assert_eq!(t0_full.messages.len(), 1);
        assert_eq!(t0_full.messages[0].body_plain, "Body text 0");

        // Missing ID filter skips cached IDs and returns only genuinely new remote IDs.
        let missing = db
            .filter_missing_remote_message_ids(
                &acc.id,
                &["M0".into(), "M619".into(), "M9999".into()],
            )
            .unwrap();
        assert_eq!(missing, vec!["M9999".to_string()]);

        // Verify patch_doc_image_paths handles DocBlock::Table, aspect ratios, blocked trackers, and failed flags.
        let mut cache = HashMap::new();
        cache.insert(
            "h_ready".into(),
            ImageCacheEntry {
                local_path: Some("/tmp/hero.png".into()),
                width: 800,
                height: 400,
                status: "ready".into(),
            },
        );
        cache.insert(
            "h_tracker".into(),
            ImageCacheEntry {
                local_path: None,
                width: 1,
                height: 1,
                status: "blocked_tracker".into(),
            },
        );
        cache.insert(
            "h_failed".into(),
            ImageCacheEntry {
                local_path: None,
                width: 0,
                height: 0,
                status: "failed".into(),
            },
        );
        let mut doc = RichDoc {
            mode: DocMode::Reader,
            fallback_note: None,
            blocks: vec![
                DocBlock::Image {
                    hash: "h_ready".into(),
                    source_url: Some("https://a.test/1.png".into()),
                    local_path: None,
                    alt: "Hero".into(),
                    width: Some(400),
                    height: None,
                    link: None,
                    align: Align::Center,
                    is_avatar: false,
                    failed: false,
                },
                DocBlock::Image {
                    hash: "h_tracker".into(),
                    source_url: Some("https://a.test/pixel.gif".into()),
                    local_path: None,
                    alt: String::new(),
                    width: None,
                    height: None,
                    link: None,
                    align: Align::Left,
                    is_avatar: false,
                    failed: false,
                },
                DocBlock::Table {
                    headers: Vec::new(),
                    rows: vec![vec![vec![
                        InlineSpan::InlineImage {
                            hash: "h_ready".into(),
                            source_url: Some("https://a.test/1.png".into()),
                            local_path: None,
                            alt: "Cell".into(),
                            width: 0,
                            height: 0,
                            link: None,
                            failed: false,
                        },
                        InlineSpan::InlineImage {
                            hash: "h_tracker".into(),
                            source_url: Some("https://a.test/pixel.gif".into()),
                            local_path: None,
                            alt: String::new(),
                            width: 0,
                            height: 0,
                            link: None,
                            failed: false,
                        },
                        InlineSpan::InlineImage {
                            hash: "h_failed".into(),
                            source_url: Some("https://a.test/404.png".into()),
                            local_path: None,
                            alt: "Broken".into(),
                            width: 0,
                            height: 0,
                            link: None,
                            failed: false,
                        },
                    ]]],
                    col_aligns: Vec::new(),
                },
            ],
        };
        patch_doc_image_paths(&mut doc, &cache, false);
        // Tracker block removed; 2 blocks remain (Hero + Table).
        assert_eq!(doc.blocks.len(), 2);
        match &doc.blocks[0] {
            DocBlock::Image {
                local_path,
                width,
                height,
                failed,
                ..
            } => {
                assert_eq!(local_path.as_deref(), Some("/tmp/hero.png"));
                assert_eq!(*width, Some(400));
                // Proportional height for 800x400 scaled to width 400 -> 200!
                assert_eq!(*height, Some(200));
                assert!(!failed);
            }
            other => panic!("expected patched hero image, got {other:?}"),
        }
        match &doc.blocks[1] {
            DocBlock::Table { rows, .. } => {
                // Tracker removed from table cell; Ready + Failed remain.
                assert_eq!(rows[0][0].len(), 2);
                assert!(matches!(
                    &rows[0][0][0],
                    InlineSpan::InlineImage {
                        local_path: Some(p),
                        failed: false,
                        ..
                    } if p == "/tmp/hero.png"
                ));
                assert!(matches!(
                    &rows[0][0][1],
                    InlineSpan::InlineImage {
                        local_path: None,
                        failed: true,
                        ..
                    }
                ));
            }
            other => panic!("expected patched table, got {other:?}"),
        }

        // Full resync reset clears stale threads/srv drafts while preserving local user drafts.
        db.upsert_draft(&MailDraftRecord {
            id: "draft-user-1".into(),
            account_id: acc.id.clone(),
            body_plain: "Keep my local draft".into(),
            ..Default::default()
        })
        .unwrap();
        db.upsert_draft(&MailDraftRecord {
            id: "srv-stale-1".into(),
            account_id: acc.id.clone(),
            remote_draft_id: Some("D9".into()),
            body_plain: "Server copy".into(),
            lifecycle: DraftLifecycle::SavedServer,
            ..Default::default()
        })
        .unwrap();
        db.reset_account_sync_state(&acc.id).unwrap();
        let after_reset = db.hydrate_snapshot(false).unwrap();
        assert!(after_reset.threads.is_empty());
        assert!(db.get_draft_by_id("draft-user-1").unwrap().is_some());
        assert!(db.get_draft_by_id("srv-stale-1").unwrap().is_none());
        let reset_acc = db.get_account(&acc.id).unwrap().unwrap();
        assert!(reset_acc.sync_cursor.is_empty());
        assert!(reset_acc.backfill_cursor.is_empty());
        assert!(!reset_acc.backfill_done);

        // Verify mixed-axis bulk `supersede_pending_flag_ops` splits overlapping vs non-overlapping
        // threads cleanly without dropping unaffected threads' flags!
        db.enqueue_pending_op(
            &acc.id,
            "set_flags",
            &serde_json::json!({
                "thread_ids": ["tA", "tB"],
                "unread": false,
                "starred": true,
            })
            .to_string(),
            Some(99),
        )
        .unwrap();
        db.supersede_pending_flag_ops(&acc.id, &["tA".into()], true, false)
            .unwrap();
        let ops = db.due_pending_ops(i64::MAX, 20).unwrap();
        assert_eq!(ops.len(), 2, "mixed-axis partial overlap must split into 2 rows");
        let parsed: Vec<serde_json::Value> = ops
            .iter()
            .map(|o| serde_json::from_str(&o.payload_json).unwrap())
            .collect();
        assert!(
            parsed.iter().any(|p| p["thread_ids"] == serde_json::json!(["tB"])
                && p["unread"].as_bool() == Some(false)
                && p["starred"].as_bool() == Some(true)),
            "unaffected thread tB must retain BOTH unread and starred flags: {parsed:?}"
        );
        assert!(
            parsed.iter().any(|p| p["thread_ids"] == serde_json::json!(["tA"])
                && p["unread"].is_null()
                && p["starred"].as_bool() == Some(true)),
            "overlapping thread tA must drop superseded unread while retaining starred: {parsed:?}"
        );
    }

    #[test]
    fn drafts_and_sent_replies_never_corrupt_thread_title_sender_snippet_or_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let db = MailDb::open(&dir.path().join("mail.db")).unwrap();
        let acc = StoredAccountRow {
            id: "fm:ceo@prepor.ru".into(),
            provider: MailProviderKind::Fastmail,
            email: "ceo@prepor.ru".into(),
            display_name: "Fastmail".into(),
            api_url: String::new(),
            upload_url: String::new(),
            download_url: String::new(),
            folder_map_json: "{}".into(),
            remote_account_id: "u1".into(),
            sync_cursor: String::new(),
            backfill_cursor: String::new(),
            backfill_done: true,
            remote_total: 1,
            resync_active: false,
            resync_gen: 0,
            last_synced_at: 0,
            last_error: None,
        };
        db.upsert_account(&acc).unwrap();
        db.replace_aliases(
            &acc.id,
            &[MailAlias {
                id: "fm:id:1".into(),
                account_id: acc.id.clone(),
                remote_id: "1".into(),
                email: "me@prepor.dev".into(),
                display_name: "Andrey Rudenko".into(),
                is_default: true,
            }],
        )
        .unwrap();

        let tid = "fm:ceo@prepor.ru:t:sale";
        db.upsert_thread(&MailThreadRecord {
            id: tid.into(),
            account_id: acc.id.clone(),
            account_label: "Fastmail".into(),
            remote_thread_id: "sale".into(),
            folder: MailFolder::Inbox,
            subject: "One last email about the sale.".into(),
            snippet: "I promise, this is it.".into(),
            from_name: "Peak Design".into(),
            from_email: "info@peakdesign.com".into(),
            last_message_at: 1000,
            time_label: String::new(),
            unread: false,
            starred: false,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: false,
            messages: Vec::new(),
        })
        .unwrap();

        let orig_msg = MailMessageRecord {
            id: "fm:ceo@prepor.ru:m:M1".into(),
            thread_id: tid.into(),
            account_id: acc.id.clone(),
            remote_message_id: "M1".into(),
            rfc_message_id: Some("<orig@peakdesign.com>".into()),
            in_reply_to: None,
            references: None,
            from_name: "Peak Design".into(),
            from_email: "info@peakdesign.com".into(),
            reply_to: None,
            to: vec!["me@prepor.dev".into()],
            cc: Vec::new(),
            date_ms: 1000,
            date_label: String::new(),
            unread: false,
            starred: false,
            is_draft: false,
            body_plain: "I promise, this is it. Up to 40% off ends tonight.\u{200C}\u{00A0}\u{200C}".into(),
            has_html: true,
            reader_doc: None,
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &orig_msg,
            "One last email about the sale.",
            None,
            Some(MailFolder::Inbox),
        )
        .unwrap();

        // Add an unsent draft reply from user's own alias with `Re:` subject, `asd` body, newer timestamp!
        let draft_msg = MailMessageRecord {
            id: "fm:ceo@prepor.ru:m:D1".into(),
            thread_id: tid.into(),
            account_id: acc.id.clone(),
            remote_message_id: "D1".into(),
            rfc_message_id: None,
            in_reply_to: Some("<orig@peakdesign.com>".into()),
            references: Some("<orig@peakdesign.com>".into()),
            from_name: "Andrey Rudenko".into(),
            from_email: "me@prepor.dev".into(),
            reply_to: None,
            to: vec!["info@peakdesign.com".into()],
            cc: Vec::new(),
            date_ms: 9000,
            date_label: String::new(),
            unread: true,
            starred: false,
            is_draft: true,
            body_plain: "asd".into(),
            has_html: false,
            reader_doc: None,
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &draft_msg,
            "Re: One last email about the sale.",
            None,
            Some(MailFolder::Drafts),
        )
        .unwrap();
        db.recompute_thread_metadata(tid).unwrap();

        let snap1 = db.hydrate_snapshot(false).unwrap();
        let t1 = &snap1.threads[0];
        assert_eq!(t1.subject, "One last email about the sale.");
        assert_eq!(t1.from_name, "Peak Design");
        assert_eq!(t1.from_email, "info@peakdesign.com");
        assert_eq!(t1.snippet, "I promise, this is it. Up to 40% off ends tonight.");
        assert_eq!(t1.last_message_at, 1000, "draft must never bump thread timestamp");
        assert_eq!(t1.folder, MailFolder::Inbox);
        assert!(t1.has_draft);
        assert!(!t1.unread, "draft must never mark thread unread");

        // Discarding the draft removes it immediately and clears has_draft.
        db.delete_draft_message_if_present(&acc.id, "D1").unwrap();
        let snap_after_discard = db.hydrate_snapshot(false).unwrap();
        assert!(!snap_after_discard.threads[0].has_draft);

        // Sending a reply (`is_draft = false`, `Re:` subject, from own alias) ALSO preserves
        // canonical title and external correspondent in Inbox!
        let sent_reply = MailMessageRecord {
            id: "fm:ceo@prepor.ru:m:S1".into(),
            thread_id: tid.into(),
            account_id: acc.id.clone(),
            remote_message_id: "S1".into(),
            rfc_message_id: Some("<reply@prepor.dev>".into()),
            in_reply_to: Some("<orig@peakdesign.com>".into()),
            references: Some("<orig@peakdesign.com>".into()),
            from_name: "Andrey Rudenko".into(),
            from_email: "me@prepor.dev".into(),
            reply_to: None,
            to: vec!["info@peakdesign.com".into()],
            cc: Vec::new(),
            date_ms: 9500,
            date_label: String::new(),
            unread: false,
            starred: false,
            is_draft: false,
            body_plain: "Thanks, ordered!".into(),
            has_html: false,
            reader_doc: None,
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &sent_reply,
            "Re: One last email about the sale.",
            None,
            Some(MailFolder::Sent),
        )
        .unwrap();
        db.recompute_thread_metadata(tid).unwrap();

        let snap2 = db.hydrate_snapshot(false).unwrap();
        let t2 = &snap2.threads[0];
        assert_eq!(
            t2.subject, "One last email about the sale.",
            "sent reply must never mutate canonical thread title to Re:"
        );
        assert_eq!(
            t2.from_name, "Peak Design",
            "inbox thread must still show external correspondent after user replies"
        );
        assert_eq!(t2.folder, MailFolder::Inbox);
        assert!(!t2.has_draft);

        // Prefix stripping helper sanity checks.
        assert_eq!(
            strip_reply_or_fwd_prefix("Re: One last email about the sale."),
            "One last email about the sale."
        );
        assert_eq!(strip_reply_or_fwd_prefix("AW: Re[2]: Fwd: Contract"), "Contract");
        assert_eq!(strip_reply_or_fwd_prefix("Re:"), "Re:");
    }

    #[test]
    fn clean_snippet_strips_markdown_urls_and_boilerplate() {
        let bambu = "[View in Your Browser](https://manage.kmail-lists.com/subscriptions/web-view?a=1)\n\n[Bambu](https://bambulab.com)\n\nCrowdfunding project: PlayBook'd - Book Board Games";
        assert_eq!(
            extract_clean_snippet(bambu),
            "Crowdfunding project: PlayBook'd - Book Board Games"
        );

        let tf_bank = "(https://track.tfbank.de/click/abc)\nIhre Rechnung\nIhre Kundennummer: 7537852";
        assert_eq!(
            extract_clean_snippet(tf_bank),
            "Ihre Rechnung · Ihre Kundennummer: 7537852"
        );

        let multi = "MultiBuild Community logo\nThis week on MultiBuild Community\nNovember 26 - December 3, 2026";
        assert_eq!(
            extract_clean_snippet(multi),
            "This week on MultiBuild Community · November 26 - December 3, 2026"
        );
    }

    #[test]
    fn migration_v8_migrates_stale_messages_and_draft_quoted_preview_docs() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let db = MailDb::open(&db_path).unwrap();

        let acc = StoredAccountRow {
            id: "gm:test@example.com".into(),
            provider: MailProviderKind::Gmail,
            email: "test@example.com".into(),
            display_name: "Test".into(),
            api_url: String::new(),
            upload_url: String::new(),
            download_url: String::new(),
            remote_account_id: String::new(),
            sync_cursor: String::new(),
            folder_map_json: "{}".into(),
            last_synced_at: 1000,
            last_error: None,
            backfill_cursor: String::new(),
            backfill_done: true,
            remote_total: 2,
            resync_gen: 0,
            resync_active: false,
        };
        db.upsert_account(&acc).unwrap();

        // Seed an Inbox HTML message, an Archived HTML message, and a plain-only message.
        let make_thread = |id: &str, subject: &str, folder: MailFolder, ts: i64| MailThreadRecord {
            id: id.into(),
            account_id: acc.id.clone(),
            account_label: "Test".into(),
            remote_thread_id: id.into(),
            folder,
            subject: subject.into(),
            snippet: "Weekly report summary".into(),
            from_name: "Sentry".into(),
            from_email: "noreply@sentry.io".into(),
            last_message_at: ts,
            time_label: String::new(),
            unread: true,
            starred: false,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: false,
            messages: Vec::new(),
        };
        db.upsert_thread(&make_thread("t-inbox", "Weekly Report", MailFolder::Inbox, 2000))
            .unwrap();
        db.upsert_thread(&make_thread(
            "t-archive",
            "Archived Report",
            MailFolder::Archive,
            1000,
        ))
        .unwrap();
        db.upsert_thread(&make_thread("t-plain", "Plain Note", MailFolder::Archive, 500))
            .unwrap();

        let make_msg = |id: &str, tid: &str, date_ms: i64, has_html: bool| MailMessageRecord {
            id: id.into(),
            thread_id: tid.into(),
            account_id: acc.id.clone(),
            remote_message_id: id.into(),
            rfc_message_id: None,
            in_reply_to: None,
            references: None,
            from_name: "Sentry".into(),
            from_email: "noreply@sentry.io".into(),
            reply_to: None,
            to: vec!["test@example.com".into()],
            cc: Vec::new(),
            date_ms,
            date_label: String::new(),
            unread: true,
            starred: false,
            is_draft: false,
            body_plain: "Weekly report summary".into(),
            has_html,
            reader_doc: None,
            original_doc: None,
            attachments: Vec::new(),
            inline_parts: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        db.upsert_message(
            &make_msg("m-inbox", "t-inbox", 2000, true),
            "Weekly Report",
            Some("<p>Inbox <b>HTML</b></p><table><tr><td>A</td></tr></table>"),
            Some(MailFolder::Inbox),
        )
        .unwrap();
        db.upsert_message(
            &make_msg("m-archive", "t-archive", 1000, true),
            "Archived Report",
            Some("<p>Archived <b>HTML</b></p>"),
            Some(MailFolder::Archive),
        )
        .unwrap();
        db.upsert_message(
            &make_msg("m-plain", "t-plain", 500, false),
            "Plain Note",
            None,
            Some(MailFolder::Archive),
        )
        .unwrap();

        // Pre-v6 RichDoc JSON (missing `truncate` on Paragraph and `col_aligns` on Table).
        let v5_doc_json = r#"{"mode":"Original","blocks":[{"Paragraph":{"align":"Left","spans":[{"Text":{"text":"Old"}}]}},{"Table":{"headers":[],"rows":[[]]}}],"fallback_note":null}"#;
        assert!(
            serde_json::from_str::<RichDoc>(v5_doc_json).is_err(),
            "strict RichDoc schema must reject legacy v5 JSON without serde defaults"
        );

        let v5_quoted_html = format!(
            r#"{{"kind":"Reply","header":"On Dec 1, Sentry wrote:","plain":"Old quote","html":"<p>Quoted <b>HTML</b></p>","preview_doc":{v5_doc_json},"inline_parts":[],"source_message_id":"m-inbox"}}"#
        );
        let v5_quoted_plain = format!(
            r#"{{"kind":"Reply","header":"On Dec 1, Bob wrote:","plain":"Plain quote","html":null,"preview_doc":{v5_doc_json},"inline_parts":[],"source_message_id":"m-plain"}}"#
        );
        assert!(serde_json::from_str::<QuotedRichContent>(&v5_quoted_html).is_err());

        db.conn()
            .execute(
                "INSERT INTO drafts (id, account_id, subject, body_plain, quoted_json, include_quoted, lifecycle, updated_at)
                 VALUES ('d-html', ?1, 'Re: Weekly Report', 'Reply text', ?2, 1, 'editing', 2100)",
                params![&acc.id, &v5_quoted_html],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO drafts (id, account_id, subject, body_plain, quoted_json, include_quoted, lifecycle, updated_at)
                 VALUES ('d-plain', ?1, 'Re: Plain Note', 'Plain reply', ?2, 1, 'editing', 2050)",
                params![&acc.id, &v5_quoted_plain],
            )
            .unwrap();

        // Downgrade DB state to v7 with v5 message RichDoc JSON.
        db.conn()
            .execute(
                "UPDATE messages SET original_doc_json = ?1, reader_doc_json = ?1, doc_version = 5",
                params![v5_doc_json],
            )
            .unwrap();
        db.conn().execute("PRAGMA user_version = 7", []).unwrap();
        superapp_storage::set_app_migration_version(db.conn(), "mail", 7).unwrap();
        drop(db);

        // Re-opening runs migration v8 automatically.
        let db2 = MailDb::open(&db_path).unwrap();
        assert_eq!(
            superapp_storage::app_migration_version(db2.conn(), "mail").unwrap(),
            8
        );

        // No stale v5 JSON remains in `messages`; plain-only row advanced to DOC_VERSION.
        let stale_json_count: i64 = db2
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE original_doc_json IS NOT NULL OR reader_doc_json IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stale_json_count, 0);
        let plain_ver: i64 = db2
            .conn()
            .query_row(
                "SELECT doc_version FROM messages WHERE id = 'm-plain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plain_ver, DOC_VERSION as i64);

        // Both drafts migrated losslessly with strict QuotedRichContent deserialization.
        let drafts = db2.list_drafts().unwrap();
        let d_html = drafts.iter().find(|d| d.id == "d-html").unwrap();
        assert_eq!(d_html.quoted.header, "On Dec 1, Sentry wrote:");
        assert_eq!(d_html.quoted.plain, "Old quote");
        assert!(d_html.quoted.preview_doc.is_some());
        let d_plain = drafts.iter().find(|d| d.id == "d-plain").unwrap();
        assert_eq!(d_plain.quoted.header, "On Dec 1, Bob wrote:");
        assert_eq!(d_plain.quoted.plain, "Plain quote");
        assert!(d_plain.quoted.preview_doc.is_none());

        // Hydrating rebuilds the top Inbox thread cleanly on demand.
        let snap = db2.hydrate_snapshot(false).unwrap();
        let inbox_thread = snap.threads.iter().find(|t| t.id == "t-inbox").unwrap();
        assert!(inbox_thread.messages_loaded);
        assert!(inbox_thread.messages[0].original_doc.is_some());

        // Replying to an unopened older message rebuilds its RichDoc cleanly on demand too.
        let (_, _, reply_msg, _) = db2.get_message_for_reply("m-archive").unwrap().unwrap();
        assert!(reply_msg.original_doc.is_some());
        let arch_ver: i64 = db2
            .conn()
            .query_row(
                "SELECT doc_version FROM messages WHERE id = 'm-archive'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(arch_ver, DOC_VERSION as i64);
    }

    #[test]
    fn mail_sqlite_schema_matches_declarative_registry_100_percent() {
        let db = MailDb::open_in_memory().unwrap();
        let reg = superapp_core::default_registry();
        if let Err(errs) = superapp_storage::verify_schema_parity(db.conn(), reg, "mail") {
            panic!(
                "Mail SQLite schema drifted from declarative MAIL_TABLES in crates/core/src/registry.rs:\n{}",
                errs.join("\n")
            );
        }
        if let Err(errs) = superapp_storage::verify_schema_parity(db.conn(), reg, "accounts") {
            panic!(
                "Accounts SQLite schema drifted from declarative ACCOUNTS_TABLES in crates/core/src/registry.rs:\n{}",
                errs.join("\n")
            );
        }
    }
}
