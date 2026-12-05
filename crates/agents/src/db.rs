//! SQLite v3 persistence for the Agents app inside unified `superapp.db` with UUIDv7 primary
//! keys, lossless startup `v2 -> v3` migration, declarative `SyncTx` capture, soft-delete
//! tombstones, O(50) indexed FTS5 (`secure-delete`) projector, single-owner-per-run guards,
//! and durable Stop/Refuse admission CAS (`docs/SYNC_SPEC.md` §6).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use superapp_core::{
    ActionGate, AgentCallStatus, AgentChatDetail, AgentChatSummary, AgentHydration,
    AgentRunStatus, AgentToolCallRecord, AgentTurnRecord, DEFAULT_AGENT_MODEL, FrozenContextPill,
    PanelApprovalItem, PanelKey, SqlQuery, default_registry, mail_draft_fingerprint,
};
use superapp_storage::sync_meta::{
    MonotonicUuidV7Gen, SyncTx, causal_next_hlc, hlc_pack, init_sync_schema, load_sync_self,
    new_uuidv7, next_hlc,
};
use thiserror::Error;

/// Current Agents schema migration version (`v4` = UUIDv7 + multi-device sync + local `agent_panel_origins`).
pub const AGENTS_SCHEMA_VERSION: i64 = 4;
const MAX_RETAINED_PANEL_CHATS_PER_SLUG: i64 = 50;

/// Pre-commit size bounds (`docs/SYNC_SPEC.md` §3.3).
pub const MAX_USER_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_SYNCED_OUTPUT_JSON_BYTES: usize = 256 * 1024;
pub const DEFAULT_FTS_PROJECTOR_CHUNK: usize = 50;

pub const APP_PREF_DEFAULT_MODEL: &str = "agents.default_model";

#[derive(Debug, Error)]
pub enum AgentDbError {
    #[error("storage error: {0}")]
    Storage(#[from] superapp_storage::StorageError),
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Message(String),
}

pub type AgentDbResult<T> = Result<T, AgentDbError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredMediaRef {
    pub path: String,
    pub mime_type: String,
    pub filename: String,
    /// `"image"` or `"document"`
    pub block_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApprovalMeta {
    pub fields: Vec<(String, String)>,
    pub draft_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StoredCallRow {
    pub id: String,
    pub run_id: String,
    pub turn_id: Option<String>,
    pub tool_use_id: String,
    pub action_name: String,
    pub wire_name: String,
    pub input_json: String,
    pub gate: ActionGate,
    pub status: AgentCallStatus,
    pub summary_label: String,
    pub output_json: Option<String>,
    pub media_refs_json: String,
    pub approval_meta_json: Option<String>,
    pub remote_decision: Option<String>,
    pub remote_decision_hlc: i64,
    pub remote_decision_by: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StoredTurnRow {
    pub id: String,
    pub chat_id: String,
    pub run_id: Option<String>,
    pub seq: i64,
    pub role: String,
    pub stop_reason: Option<String>,
    pub text_preview: String,
    pub content_json: String,
    pub created_hlc: i64,
    pub created_ms: i64,
}

#[derive(Clone, Debug)]
pub struct StoredRunMeta {
    pub id: String,
    pub chat_id: String,
    pub origin_device_id: String,
    pub model: String,
    pub status: AgentRunStatus,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    pub created_hlc: i64,
    pub cancel_requested_hlc: i64,
    pub cancel_requested_by: Option<String>,
}

/// Outcome of [`AgentDb::claim_approval_resolution`] durable atomic CAS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalClaimOutcome {
    Claimed,
    AlreadyResolved,
    NotOwner,
    /// A persisted remote Stop signal arrived before Allow; run was stopped instead!
    BlockedByRemoteStop,
    /// A persisted remote Refuse signal arrived before Allow; call was refused instead!
    BlockedByRemoteRefuse,
}

/// Persisted remote signals reconciled by [`AgentDb::reconcile_pending_remote_signals`].
#[derive(Clone, Debug, Default)]
pub struct RemoteSignalReconciliation {
    /// Locally owned live runs stopped due to `cancel_requested_hlc > 0`.
    pub stopped_runs: Vec<(String, String)>, // (chat_id, run_id)
    /// Locally owned `awaiting_approval` calls with `remote_decision == 'refused'`.
    pub refused_calls: Vec<(String, String, String)>, // (chat_id, run_id, call_id)
}

/// Startup barrier: runs the lossless `v2 -> v3` UUIDv7 migration strictly ONCE under an OS
/// advisory file lock BEFORE any engine (`MailEngine`, `AgentEngine`, `SyncEngine`) starts.
pub fn migrate_agents_schema_at_startup(db_path: &Path, data_dir: &Path) -> AgentDbResult<()> {
    let lock_path = db_path.with_file_name(".superapp.agents_migrate.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(superapp_storage::StorageError::from)?;

    let mut acquired = false;
    for _ in 0..100 {
        match lock_file.try_lock() {
            Ok(()) => {
                acquired = true;
                break;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(superapp_storage::StorageError::from(e).into());
            }
        }
    }
    if !acquired {
        return Err(AgentDbError::Message(
            "timed out waiting for agents v2->v3 startup migration lock".into(),
        ));
    }
    struct LockGuard(std::fs::File);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }
    let _guard = LockGuard(lock_file);

    let conn = superapp_storage::open_sync_rw(db_path)?;
    init_sync_schema(&conn, "", "")?;
    let prefs_path = data_dir.join("agent_prefs.json");
    ensure_v3_schema_on_conn(&conn, Some(&prefs_path))?;
    Ok(())
}

pub struct AgentDb {
    conn: Connection,
}

impl AgentDb {
    /// Opens unified `superapp.db` with `PRAGMA synchronous = FULL; WAL; foreign_keys = ON`.
    /// Verifies `app_migrations('agents') == 3` (bootstrapping clean v3 tables on a brand-new DB
    /// and safely migrating if called directly in tests without `migrate_agents_schema_at_startup`).
    pub fn open(path: &Path) -> AgentDbResult<Self> {
        let conn = superapp_storage::open_sync_rw(path)?;
        init_sync_schema(&conn, "", "")?;
        let ver = superapp_storage::app_migration_version(&conn, "agents")?;
        if ver != AGENTS_SCHEMA_VERSION {
            let prefs = path.parent().map(|p| p.join("agent_prefs.json"));
            ensure_v3_schema_on_conn(&conn, prefs.as_deref())?;
        }
        // Ensure custom_panels and notes tables exist on unified superapp.db before approval previews read them.
        let _ = superapp_custom_panels::CustomPanelsDb::open(path);
        let _ = superapp_notes::NotesDb::open(path);
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> AgentDbResult<Self> {
        let conn = superapp_storage::open_in_memory()?;
        init_sync_schema(&conn, "InMemory", "mem-fp")?;
        ensure_v3_schema_on_conn(&conn, None)?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn local_device_id(&self) -> AgentDbResult<String> {
        Ok(load_sync_self(&self.conn)?.device_id)
    }

    // -------------------------------------------------------------------------
    // Synced `app_prefs` (`agents.default_model`)
    // -------------------------------------------------------------------------

    pub fn get_synced_default_model(&self) -> Option<String> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_prefs WHERE key = ?1",
                params![APP_PREF_DEFAULT_MODEL],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        raw.and_then(|j| serde_json::from_str::<String>(&j).ok())
            .filter(|m| !m.trim().is_empty())
    }

    pub fn set_synced_default_model(&self, model: &str) -> AgentDbResult<()> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        let val_json = serde_json::to_string(trimmed)?;
        let mut stx = SyncTx::begin(&self.conn, now)?;
        stx.conn().execute(
            "INSERT INTO app_prefs (key, value_json, updated_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value_json = excluded.value_json,
                updated_ms = excluded.updated_ms",
            params![APP_PREF_DEFAULT_MODEL, &val_json, now],
        )?;
        stx.record_set_cols(
            "app_prefs",
            APP_PREF_DEFAULT_MODEL,
            vec![
                ("value_json", Value::String(val_json)),
                ("updated_ms", Value::from(now)),
            ],
            None,
        )?;
        stx.commit()?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Origin-Scoped Crash Sweep & Level-Triggered Remote Signal Reconciliation
    // -------------------------------------------------------------------------

    /// Origin-scoped crash recovery sweep (`docs/SYNC_SPEC.md` §6.4):
    /// ONLY sweeps runs owned by `this_device_id` (or legacy empty origin) that are NOT
    /// currently live in `active_run_ids`. Writes through `SyncTx` so peers observe settlement.
    pub fn sweep_interrupted_runs(
        &self,
        this_device_id: &str,
        active_run_ids: &HashSet<String>,
    ) -> AgentDbResult<usize> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;

        let candidate_runs: Vec<(String, String)> = {
            let mut stmt = stx.conn().prepare(
                "SELECT r.id, r.chat_id FROM agent_runs r
                 JOIN agent_chats c ON c.id = r.chat_id AND c.deleted_ms IS NULL
                 WHERE (r.origin_device_id = ?1 OR r.origin_device_id = '')
                   AND (
                       r.status IN ('streaming', 'pending', 'waiting_tools')
                       OR (r.status = 'waiting_approval'
                           AND (
                               EXISTS (SELECT 1 FROM agent_panel_origins o WHERE o.chat_id = r.chat_id)
                               OR NOT EXISTS (
                                   SELECT 1 FROM agent_calls cl
                                   WHERE cl.run_id = r.id AND cl.status = 'awaiting_approval'
                               )
                           ))
                   )",
            )?;
            stmt.query_map(params![this_device_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let mut swept = 0usize;
        for (run_id, chat_id) in candidate_runs {
            if active_run_ids.contains(&run_id) {
                continue;
            }
            let open_calls: Vec<String> = {
                let mut cstmt = stx.conn().prepare(
                    "SELECT id FROM agent_calls
                     WHERE run_id = ?1 AND status IN ('running', 'pending', 'awaiting_approval')",
                )?;
                cstmt
                    .query_map(params![&run_id], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            let err_out = r#"{"error":"Interrupted when app closed"}"#;
            for cid in open_calls {
                stx.conn().execute(
                    "UPDATE agent_calls
                     SET status = 'cancelled',
                         output_json = COALESCE(output_json, ?2),
                         ended_ms = COALESCE(ended_ms, ?3)
                     WHERE id = ?1",
                    params![&cid, err_out, now],
                )?;
                stx.record_set_cols(
                    "agent_calls",
                    &cid,
                    vec![
                        ("status", Value::String("cancelled".into())),
                        ("output_json", Value::String(err_out.into())),
                        ("ended_ms", Value::from(now)),
                    ],
                    Some(&chat_id),
                )?;
            }

            let err_msg = "Interrupted when app closed";
            stx.conn().execute(
                "UPDATE agent_runs
                 SET status = 'failed',
                     error = COALESCE(error, ?2),
                     ended_ms = COALESCE(ended_ms, ?3)
                 WHERE id = ?1",
                params![&run_id, err_msg, now],
            )?;
            stx.record_set_cols(
                "agent_runs",
                &run_id,
                vec![
                    ("status", Value::String("failed".into())),
                    ("error", Value::String(err_msg.into())),
                    ("ended_ms", Value::from(now)),
                ],
                Some(&chat_id),
            )?;
            swept += 1;
        }

        stx.commit()?;
        Ok(swept)
    }

    /// Level-triggered startup & event reconciliation (`docs/SYNC_SPEC.md` §6.4):
    /// Processes any persisted remote `cancel_requested_hlc > 0` or `remote_decision == 'refused'`
    /// on locally owned runs so signals arriving before restart or during offline periods are
    /// NEVER dropped!
    pub fn reconcile_pending_remote_signals(
        &self,
        this_device_id: &str,
    ) -> AgentDbResult<RemoteSignalReconciliation> {
        let now = Utc::now().timestamp_millis();
        let mut out = RemoteSignalReconciliation::default();
        let mut stx = SyncTx::begin(&self.conn, now)?;

        // 1. Locally owned live runs with `cancel_requested_hlc > 0` -> stop run & cancel open calls!
        let to_stop: Vec<(String, String)> = {
            let mut stmt = stx.conn().prepare(
                "SELECT id, chat_id FROM agent_runs
                 WHERE (origin_device_id = ?1 OR origin_device_id = '')
                   AND status IN ('pending', 'streaming', 'waiting_tools', 'waiting_approval')
                   AND cancel_requested_hlc > 0",
            )?;
            stmt.query_map(params![this_device_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        for (run_id, chat_id) in to_stop {
            let open_calls: Vec<String> = {
                let mut cstmt = stx.conn().prepare(
                    "SELECT id FROM agent_calls
                     WHERE run_id = ?1 AND status IN ('pending', 'awaiting_approval', 'running')",
                )?;
                cstmt
                    .query_map(params![&run_id], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for cid in open_calls {
                stx.conn().execute(
                    "UPDATE agent_calls
                     SET status = 'cancelled',
                         output_json = COALESCE(output_json, 'Cancelled: stopped remotely'),
                         ended_ms = COALESCE(ended_ms, ?2)
                     WHERE id = ?1",
                    params![&cid, now],
                )?;
                stx.record_set_cols(
                    "agent_calls",
                    &cid,
                    vec![
                        ("status", Value::String("cancelled".into())),
                        ("output_json", Value::String("Cancelled: stopped remotely".into())),
                        ("ended_ms", Value::from(now)),
                    ],
                    Some(&chat_id),
                )?;
            }

            stx.conn().execute(
                "UPDATE agent_runs
                 SET status = 'stopped',
                     stop_reason = COALESCE(stop_reason, 'stopped'),
                     ended_ms = COALESCE(ended_ms, ?2)
                 WHERE id = ?1",
                params![&run_id, now],
            )?;
            stx.record_set_cols(
                "agent_runs",
                &run_id,
                vec![
                    ("status", Value::String("stopped".into())),
                    ("stop_reason", Value::String("stopped".into())),
                    ("ended_ms", Value::from(now)),
                ],
                Some(&chat_id),
            )?;
            out.stopped_runs.push((chat_id, run_id));
        }

        // 2. Locally owned `waiting_approval` runs with an `awaiting_approval` call whose
        //    `remote_decision == 'refused'` -> collect for `AgentEngine` to settle cleanly!
        let to_refuse: Vec<(String, String, String)> = {
            let mut stmt = stx.conn().prepare(
                "SELECT r.chat_id, r.id, c.id
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 JOIN agent_chats ch ON ch.id = r.chat_id AND ch.deleted_ms IS NULL
                 WHERE (r.origin_device_id = ?1 OR r.origin_device_id = '')
                   AND r.status = 'waiting_approval'
                   AND r.cancel_requested_hlc = 0
                   AND c.status = 'awaiting_approval'
                   AND c.remote_decision = 'refused'",
            )?;
            stmt.query_map(params![this_device_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        out.refused_calls = to_refuse;

        stx.commit()?;
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Chat CRUD, Soft Delete & Indexed Resumable FTS Projector
    // -------------------------------------------------------------------------

    pub fn create_chat(&self, title: &str, model: &str) -> AgentDbResult<String> {
        let now = Utc::now().timestamp_millis();
        let id = new_uuidv7();
        let clean_title = derive_chat_title(title);
        let model = if model.trim().is_empty() {
            DEFAULT_AGENT_MODEL
        } else {
            model.trim()
        };

        let mut stx = SyncTx::begin(&self.conn, now)?;
        stx.conn().execute(
            "INSERT INTO agent_chats (id, title, model, created_ms, updated_ms, deleted_ms)
             VALUES (?1, ?2, ?3, ?4, ?4, NULL)",
            params![&id, &clean_title, model, now],
        )?;
        stx.record_set_cols(
            "agent_chats",
            &id,
            vec![
                ("title", Value::String(clean_title.clone())),
                ("model", Value::String(model.to_string())),
                ("created_ms", Value::from(now)),
                ("updated_ms", Value::from(now)),
                ("deleted_ms", Value::Null),
            ],
            Some(&id),
        )?;
        // O(1) indexed FTS title row insert.
        insert_fts_entry(stx.conn(), &id, "", &clean_title, "")?;
        stx.commit()?;
        Ok(id)
    }

    /// Creates a local-only, sync-excluded agent chat originating from a custom panel's `ai.ask()`
    /// call, records its provenance in `agent_panel_origins`, and prunes old completed chats for
    /// that slug beyond `MAX_RETAINED_PANEL_CHATS_PER_SLUG`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_panel_ai_chat(
        &self,
        panel_id: u64,
        panel_slug: &str,
        panel_title: &str,
        transient: bool,
        from_user_gesture: bool,
        prompt_preview: &str,
        model: &str,
        open_chat_ids: &HashSet<String>,
    ) -> AgentDbResult<String> {
        let now = Utc::now().timestamp_millis();
        let id = new_uuidv7();
        let clean_slug = panel_slug.trim();
        let clean_panel_title = if panel_title.trim().is_empty() {
            format!("custom.{clean_slug}")
        } else {
            panel_title.trim().to_string()
        };
        let chat_title = format!(
            "{} · {}",
            clean_panel_title,
            derive_chat_title(prompt_preview)
        );
        let clean_prompt: String = prompt_preview
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        let model = if model.trim().is_empty() {
            DEFAULT_AGENT_MODEL
        } else {
            model.trim()
        };

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO agent_chats (id, title, model, created_ms, updated_ms, deleted_ms)
             VALUES (?1, ?2, ?3, ?4, ?4, NULL)",
            params![&id, &chat_title, model, now],
        )?;
        tx.execute(
            "INSERT INTO agent_chat_sync_scope (chat_id, sync_excluded) VALUES (?1, 1)
             ON CONFLICT(chat_id) DO UPDATE SET sync_excluded = 1",
            params![&id],
        )?;
        tx.execute(
            "INSERT INTO agent_panel_origins
                (chat_id, panel_id, panel_slug, panel_title, transient, from_user_gesture, prompt_preview, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &id,
                panel_id as i64,
                clean_slug,
                &clean_panel_title,
                i64::from(transient),
                i64::from(from_user_gesture),
                &clean_prompt,
                now
            ],
        )?;
        // Prune old completed local-only panel runs beyond retention cap (never pruning live/waiting
        // runs or chats currently open via Inspect Run, and cleaning `agent_turns_fts` cleanly).
        let prune_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT o.chat_id
                 FROM agent_panel_origins o
                 WHERE o.panel_slug = ?1
                   AND o.chat_id != ?2
                   AND NOT EXISTS (
                       SELECT 1 FROM agent_runs r
                       WHERE r.chat_id = o.chat_id
                         AND r.status IN ('pending', 'streaming', 'waiting_tools', 'waiting_approval')
                   )
                 ORDER BY o.created_ms DESC, o.chat_id DESC
                 LIMIT -1 OFFSET ?3",
            )?;
            let rows = stmt.query_map(
                params![clean_slug, &id, MAX_RETAINED_PANEL_CHATS_PER_SLUG],
                |r| r.get::<_, String>(0),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for cid in prune_ids {
            if open_chat_ids.contains(&cid) {
                continue;
            }
            let _ = tx.execute(
                "DELETE FROM agent_turns_fts
                 WHERE rowid IN (SELECT fts_rowid FROM agent_turns_fts_map WHERE chat_id = ?1)",
                params![&cid],
            );
            let _ = tx.execute(
                "DELETE FROM agent_turns_fts_map WHERE chat_id = ?1",
                params![&cid],
            );
            let _ = tx.execute("DELETE FROM agent_chats WHERE id = ?1", params![&cid]);
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn is_panel_origin_chat(&self, chat_id: &str) -> AgentDbResult<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM agent_panel_origins WHERE chat_id = ?1 LIMIT 1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn get_chat_model(&self, chat_id: &str) -> AgentDbResult<Option<String>> {
        let model = self
            .conn
            .query_row(
                "SELECT model FROM agent_chats WHERE id = ?1 AND deleted_ms IS NULL",
                params![chat_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(model)
    }

    pub fn set_chat_model(&self, chat_id: &str, model: &str) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let n = stx.conn().execute(
            "UPDATE agent_chats SET model = ?2, updated_ms = ?3 WHERE id = ?1 AND deleted_ms IS NULL",
            params![chat_id, model, now],
        )?;
        if n > 0 {
            stx.record_set_cols(
                "agent_chats",
                chat_id,
                vec![
                    ("model", Value::String(model.to_string())),
                    ("updated_ms", Value::from(now)),
                ],
                Some(chat_id),
            )?;
        }
        stx.commit()?;
        Ok(())
    }

    /// Soft-deletes chats by setting `deleted_ms = now` and flagging `agent_chat_local_state`
    /// `(fts_dirty = 1, fts_gen = fts_gen + 1)` in strictly O(1) time (never scanning `agent_turns_fts`!).
    pub fn delete_chats(&self, chat_ids: &[String]) -> AgentDbResult<()> {
        if chat_ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        for cid in chat_ids {
            let n = stx.conn().execute(
                "UPDATE agent_chats SET deleted_ms = ?2, updated_ms = ?2 WHERE id = ?1 AND deleted_ms IS NULL",
                params![cid, now],
            )?;
            if n > 0 {
                stx.record_set_cols(
                    "agent_chats",
                    cid,
                    vec![
                        ("deleted_ms", Value::from(now)),
                        ("updated_ms", Value::from(now)),
                    ],
                    Some(cid),
                )?;
                stx.conn().execute(
                    "INSERT INTO agent_chat_local_state (chat_id, thinking_invalid_up_to_hlc, fts_dirty, fts_gen)
                     VALUES (?1, 0, 1, 1)
                     ON CONFLICT(chat_id) DO UPDATE SET
                        fts_dirty = 1,
                        fts_gen = fts_gen + 1",
                    params![cid],
                )?;
            }
        }
        stx.commit()?;
        Ok(())
    }

    /// Resurrects a soft-deleted chat (`deleted_ms = NULL`) and flags O(1) FTS rebuild.
    pub fn restore_chat(&self, chat_id: &str) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let n = stx.conn().execute(
            "UPDATE agent_chats SET deleted_ms = NULL, updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        if n > 0 {
            stx.record_set_cols(
                "agent_chats",
                chat_id,
                vec![
                    ("deleted_ms", Value::Null),
                    ("updated_ms", Value::from(now)),
                ],
                Some(chat_id),
            )?;
            stx.conn().execute(
                "INSERT INTO agent_chat_local_state (chat_id, thinking_invalid_up_to_hlc, fts_dirty, fts_gen)
                 VALUES (?1, 0, 1, 1)
                 ON CONFLICT(chat_id) DO UPDATE SET
                    fts_dirty = 1,
                    fts_gen = fts_gen + 1",
                params![chat_id],
            )?;
        }
        stx.commit()?;
        Ok(())
    }

    /// Bounded O(50) resumable FTS5 projector (`docs/SYNC_SPEC.md` §6.3):
    /// - For deleted chats: seeks up to `max_rows` rowids in indexed `agent_turns_fts_map` and
    ///   deletes them from `agent_turns_fts` (`secure-delete` enabled!) + map.
    /// - For live resurrected/renamed chats: indexes up to `max_rows` unindexed turns (+ title row).
    ///
    /// Returns `true` if more dirty work remains.
    pub fn project_dirty_fts_chunk(&self, max_rows: usize) -> AgentDbResult<bool> {
        let limit = max_rows.max(1) as i64;
        let dirty: Option<(String, i64, Option<i64>, String)> = self
            .conn
            .query_row(
                "SELECT s.chat_id, s.fts_gen, c.deleted_ms, c.title
                 FROM agent_chat_local_state s
                 JOIN agent_chats c ON c.id = s.chat_id
                 WHERE s.fts_dirty = 1
                 ORDER BY s.chat_id ASC
                 LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((chat_id, expected_gen, deleted_ms, title)) = dirty else {
            return Ok(false);
        };

        let tx = superapp_storage::sync_meta::begin_immediate_retry(&self.conn)?;
        if deleted_ms.is_some() {
            let chunk: Vec<(String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT turn_id, fts_rowid FROM agent_turns_fts_map
                     WHERE chat_id = ?1
                     ORDER BY turn_id ASC
                     LIMIT ?2",
                )?;
                stmt.query_map(params![&chat_id, limit], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for (tid, fts_rowid) in &chunk {
                tx.execute(
                    "DELETE FROM agent_turns_fts WHERE rowid = ?1",
                    params![fts_rowid],
                )?;
                tx.execute(
                    "DELETE FROM agent_turns_fts_map WHERE chat_id = ?1 AND turn_id = ?2",
                    params![&chat_id, tid],
                )?;
            }
            let remaining: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM agent_turns_fts_map WHERE chat_id = ?1",
                    params![&chat_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if remaining == 0 {
                tx.execute(
                    "UPDATE agent_chat_local_state SET fts_dirty = 0
                     WHERE chat_id = ?1 AND fts_gen = ?2",
                    params![&chat_id, expected_gen],
                )?;
            }
        } else {
            // Live chat: ensure title entry is up-to-date, then index up to `limit` unmapped turns.
            let existing_title_rowid: Option<i64> = tx
                .query_row(
                    "SELECT fts_rowid FROM agent_turns_fts_map WHERE chat_id = ?1 AND turn_id = ''",
                    params![&chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(rid) = existing_title_rowid {
                tx.execute("DELETE FROM agent_turns_fts WHERE rowid = ?1", params![rid])?;
                tx.execute(
                    "DELETE FROM agent_turns_fts_map WHERE chat_id = ?1 AND turn_id = ''",
                    params![&chat_id],
                )?;
            }
            insert_fts_entry(&tx, &chat_id, "", &title, "")?;

            let missing_turns: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT t.id, t.text_preview
                     FROM agent_turns t
                     WHERE t.chat_id = ?1
                       AND t.role IN ('user', 'assistant')
                       AND TRIM(t.text_preview) != ''
                       AND NOT EXISTS (
                           SELECT 1 FROM agent_turns_fts_map m
                           WHERE m.chat_id = t.chat_id AND m.turn_id = t.id
                       )
                     ORDER BY t.id ASC
                     LIMIT ?2",
                )?;
                stmt.query_map(params![&chat_id, limit], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            for (tid, preview) in &missing_turns {
                insert_fts_entry(&tx, &chat_id, tid, &title, preview)?;
            }
            if (missing_turns.len() as i64) < limit {
                tx.execute(
                    "UPDATE agent_chat_local_state SET fts_dirty = 0
                     WHERE chat_id = ?1 AND fts_gen = ?2",
                    params![&chat_id, expected_gen],
                )?;
            }
        }
        tx.commit()?;

        let still_dirty: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM agent_chat_local_state WHERE fts_dirty = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        Ok(still_dirty > 0)
    }

    /// UI FTS5 search strictly joined against live `agent_chats.deleted_ms IS NULL` so deleted
    /// chats disappear immediately at 0 ms even before background FTS cleanup finishes!
    pub fn search_chats_fts(&self, query: &str, limit: usize) -> AgentDbResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT f.chat_id
             FROM agent_turns_fts f
             JOIN agent_chats c ON c.id = f.chat_id AND c.deleted_ms IS NULL
             WHERE agent_turns_fts MATCH ?1
             ORDER BY c.updated_ms DESC, c.id DESC
             LIMIT ?2",
        )?;
        let ids = stmt
            .query_map(params![query, limit.max(1) as i64], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    pub fn chat_exists(&self, chat_id: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM agent_chats WHERE id = ?1 AND deleted_ms IS NULL",
                params![chat_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn run_ids_for_chat(&self, chat_id: &str) -> AgentDbResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM agent_runs WHERE chat_id = ?1 ORDER BY created_hlc DESC, id DESC",
        )?;
        let rows = stmt
            .query_map(params![chat_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Returns all settled/prior run IDs in `chat_id` strictly preceding `active_run_id`
    /// (`created_hlc < active_run.created_hlc`) to freeze the prompt prefix at run start (§6.5).
    pub fn prior_run_ids_for_active_run(
        &self,
        chat_id: &str,
        active_run_id: &str,
    ) -> AgentDbResult<HashSet<String>> {
        let active_hlc: i64 = self
            .conn
            .query_row(
                "SELECT created_hlc FROM agent_runs WHERE id = ?1",
                params![active_run_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let mut stmt = self.conn.prepare(
            "SELECT id FROM agent_runs
             WHERE chat_id = ?1 AND id != ?2 AND created_hlc < ?3",
        )?;
        let ids: HashSet<String> = stmt
            .query_map(params![chat_id, active_run_id, active_hlc], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(ids)
    }

    pub fn get_run_meta(&self, run_id: &str) -> AgentDbResult<Option<StoredRunMeta>> {
        self.conn
            .query_row(
                "SELECT id, chat_id, origin_device_id, model, status, stop_reason, error,
                        created_hlc, cancel_requested_hlc, cancel_requested_by
                 FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| {
                    Ok(StoredRunMeta {
                        id: r.get(0)?,
                        chat_id: r.get(1)?,
                        origin_device_id: r.get(2)?,
                        model: r.get(3)?,
                        status: AgentRunStatus::from_db(&r.get::<_, String>(4)?),
                        stop_reason: r.get(5)?,
                        error: r.get(6)?,
                        created_hlc: r.get(7)?,
                        cancel_requested_hlc: r.get(8)?,
                        cancel_requested_by: r.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_run_status(&self, run_id: &str) -> AgentDbResult<Option<AgentRunStatus>> {
        self.conn
            .query_row(
                "SELECT status FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| Ok(AgentRunStatus::from_db(&r.get::<_, String>(0)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Returns true iff `run_id` is owned by `this_device_id` (or empty legacy origin), its parent
    /// chat is not deleted, its status is non-terminal, and `cancel_requested_hlc == 0`.
    pub fn is_origin_run_uncancelled(
        &self,
        run_id: &str,
        this_device_id: &str,
    ) -> AgentDbResult<bool> {
        let row: Option<(String, String, i64, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT r.origin_device_id, r.status, r.cancel_requested_hlc, c.deleted_ms
                 FROM agent_runs r
                 JOIN agent_chats c ON c.id = r.chat_id
                 WHERE r.id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((origin, status_s, cancel_hlc, deleted_ms)) = row else {
            return Ok(false);
        };
        if deleted_ms.is_some() || cancel_hlc > 0 {
            return Ok(false);
        }
        if !origin.is_empty() && origin != this_device_id {
            return Ok(false);
        }
        Ok(AgentRunStatus::from_db(&status_s).is_live())
    }

    /// Durable single-owner-per-run approval admission CAS (`docs/SYNC_SPEC.md` §6.4):
    /// Atomically verifies live chat, origin ownership, `waiting_approval`, `cancel_requested_hlc == 0`,
    /// `awaiting_approval`, AND (when `allow == true`) `remote_decision IS NULL`!
    pub fn claim_approval_resolution(
        &self,
        run_id: &str,
        call_id: &str,
        allow: bool,
        this_device_id: &str,
    ) -> AgentDbResult<ApprovalClaimOutcome> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;

        let run_row: Option<(String, String, String, i64, Option<i64>)> = stx
            .conn()
            .query_row(
                "SELECT r.chat_id, r.origin_device_id, r.status, r.cancel_requested_hlc, c.deleted_ms
                 FROM agent_runs r
                 JOIN agent_chats c ON c.id = r.chat_id
                 WHERE r.id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((chat_id, origin_dev, run_status_s, cancel_hlc, deleted_ms)) = run_row else {
            return Ok(ApprovalClaimOutcome::AlreadyResolved);
        };
        if deleted_ms.is_some() {
            return Ok(ApprovalClaimOutcome::AlreadyResolved);
        }
        if !origin_dev.is_empty() && origin_dev != this_device_id {
            return Ok(ApprovalClaimOutcome::NotOwner);
        }
        if run_status_s != "waiting_approval" {
            return Ok(ApprovalClaimOutcome::AlreadyResolved);
        }

        // Check persisted remote Stop signal BEFORE allowing!
        if cancel_hlc > 0 {
            let cancelled_call = stx.conn().execute(
                "UPDATE agent_calls
                 SET status = 'cancelled',
                     output_json = COALESCE(output_json, 'Cancelled: stopped remotely'),
                     ended_ms = COALESCE(ended_ms, ?3)
                 WHERE id = ?1 AND run_id = ?2 AND status = 'awaiting_approval'",
                params![call_id, run_id, now],
            )?;
            if cancelled_call > 0 {
                stx.record_set_cols(
                    "agent_calls",
                    call_id,
                    vec![
                        ("status", Value::String("cancelled".into())),
                        ("output_json", Value::String("Cancelled: stopped remotely".into())),
                        ("ended_ms", Value::from(now)),
                    ],
                    Some(&chat_id),
                )?;
            }
            stx.conn().execute(
                "UPDATE agent_runs
                 SET status = 'stopped', stop_reason = COALESCE(stop_reason, 'stopped'), ended_ms = COALESCE(ended_ms, ?2)
                 WHERE id = ?1",
                params![run_id, now],
            )?;
            stx.record_set_cols(
                "agent_runs",
                run_id,
                vec![
                    ("status", Value::String("stopped".into())),
                    ("stop_reason", Value::String("stopped".into())),
                    ("ended_ms", Value::from(now)),
                ],
                Some(&chat_id),
            )?;
            stx.commit()?;
            return Ok(ApprovalClaimOutcome::BlockedByRemoteStop);
        }

        let call_row: Option<(String, Option<String>)> = stx
            .conn()
            .query_row(
                "SELECT status, remote_decision FROM agent_calls WHERE id = ?1 AND run_id = ?2",
                params![call_id, run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((call_status_s, remote_decision)) = call_row else {
            return Ok(ApprovalClaimOutcome::AlreadyResolved);
        };
        if call_status_s != "awaiting_approval" {
            return Ok(ApprovalClaimOutcome::AlreadyResolved);
        }

        // Check persisted remote Refuse signal BEFORE allowing!
        if allow && remote_decision.as_deref() == Some("refused") {
            stx.conn().execute(
                "UPDATE agent_calls
                 SET status = 'refused',
                     output_json = COALESCE(output_json, 'Refused remotely'),
                     ended_ms = COALESCE(ended_ms, ?2)
                 WHERE id = ?1",
                params![call_id, now],
            )?;
            stx.record_set_cols(
                "agent_calls",
                call_id,
                vec![
                    ("status", Value::String("refused".into())),
                    ("output_json", Value::String("Refused remotely".into())),
                    ("ended_ms", Value::from(now)),
                ],
                Some(&chat_id),
            )?;
            stx.conn().execute(
                "UPDATE agent_runs SET status = 'waiting_tools' WHERE id = ?1",
                params![run_id],
            )?;
            stx.record_set_cols(
                "agent_runs",
                run_id,
                vec![("status", Value::String("waiting_tools".into()))],
                Some(&chat_id),
            )?;
            stx.commit()?;
            return Ok(ApprovalClaimOutcome::BlockedByRemoteRefuse);
        }

        let (new_status, output, ended) = if allow {
            ("running", None, false)
        } else {
            ("refused", Some("Refused by user"), true)
        };
        stx.conn().execute(
            "UPDATE agent_calls
             SET status = ?2,
                 output_json = COALESCE(?3, output_json),
                 ended_ms = CASE WHEN ?4 = 1 THEN COALESCE(ended_ms, ?5) ELSE ended_ms END
             WHERE id = ?1 AND run_id = ?6 AND status = 'awaiting_approval'",
            params![
                call_id,
                new_status,
                output,
                if ended { 1i64 } else { 0i64 },
                now,
                run_id
            ],
        )?;
        let mut call_cells = vec![("status", Value::String(new_status.into()))];
        if let Some(out_s) = output {
            call_cells.push(("output_json", Value::String(out_s.into())));
        }
        if ended {
            call_cells.push(("ended_ms", Value::from(now)));
        }
        stx.record_set_cols("agent_calls", call_id, call_cells, Some(&chat_id))?;

        stx.conn().execute(
            "UPDATE agent_runs SET status = 'waiting_tools' WHERE id = ?1 AND status = 'waiting_approval'",
            params![run_id],
        )?;
        stx.record_set_cols(
            "agent_runs",
            run_id,
            vec![("status", Value::String("waiting_tools".into()))],
            Some(&chat_id),
        )?;

        stx.commit()?;
        Ok(ApprovalClaimOutcome::Claimed)
    }

    /// Non-origin sticky monotone remote Stop request (§6.4):
    /// Writes ONLY `cancel_requested_hlc` and `cancel_requested_by` — NEVER mutates `agent_runs.status`!
    pub fn request_remote_stop(&self, chat_id: &str, run_id: &str) -> AgentDbResult<bool> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let cur: Option<i64> = stx
            .conn()
            .query_row(
                "SELECT cancel_requested_hlc FROM agent_runs WHERE id = ?1 AND chat_id = ?2",
                params![run_id, chat_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(existing_hlc) = cur else {
            return Ok(false);
        };
        let req_hlc = stx.issue_causal_hlc(&[existing_hlc])?;
        let dev = stx.device_id().to_string();
        stx.conn().execute(
            "UPDATE agent_runs
             SET cancel_requested_hlc = ?2, cancel_requested_by = ?3
             WHERE id = ?1",
            params![run_id, req_hlc, &dev],
        )?;
        stx.record_set_cols(
            "agent_runs",
            run_id,
            vec![
                ("cancel_requested_hlc", Value::from(req_hlc)),
                ("cancel_requested_by", Value::String(dev)),
            ],
            Some(chat_id),
        )?;
        stx.commit()?;
        Ok(true)
    }

    /// Non-origin sticky monotone remote Refuse request (§6.4):
    /// Writes ONLY `remote_decision = 'refused'`, `remote_decision_hlc`, `remote_decision_by` —
    /// NEVER mutates `agent_calls.status` or inserts a `tool_results` turn!
    pub fn request_remote_refuse(
        &self,
        chat_id: &str,
        run_id: &str,
        call_id: &str,
    ) -> AgentDbResult<bool> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let cur: Option<i64> = stx
            .conn()
            .query_row(
                "SELECT remote_decision_hlc FROM agent_calls WHERE id = ?1 AND run_id = ?2",
                params![call_id, run_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(existing_hlc) = cur else {
            return Ok(false);
        };
        let req_hlc = stx.issue_causal_hlc(&[existing_hlc])?;
        let dev = stx.device_id().to_string();
        stx.conn().execute(
            "UPDATE agent_calls
             SET remote_decision = 'refused',
                 remote_decision_hlc = ?2,
                 remote_decision_by = ?3
             WHERE id = ?1",
            params![call_id, req_hlc, &dev],
        )?;
        stx.record_set_cols(
            "agent_calls",
            call_id,
            vec![
                ("remote_decision", Value::String("refused".into())),
                ("remote_decision_hlc", Value::from(req_hlc)),
                ("remote_decision_by", Value::String(dev)),
            ],
            Some(chat_id),
        )?;
        stx.commit()?;
        Ok(true)
    }

    pub fn set_call_approval_meta(
        &self,
        chat_id: &str,
        call_id: &str,
        meta: &ApprovalMeta,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let json = serde_json::to_string(meta)?;
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let this_dev = stx.device_id().to_string();
        let origin_dev: Option<String> = stx
            .conn()
            .query_row(
                "SELECT r.origin_device_id
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE c.id = ?1",
                params![call_id],
                |r| r.get(0),
            )
            .optional()?;
        match origin_dev {
            Some(ref o) if !o.is_empty() && o != &this_dev => return Ok(()),
            None => return Ok(()),
            _ => {}
        }
        stx.conn().execute(
            "UPDATE agent_calls SET approval_meta_json = ?2 WHERE id = ?1",
            params![call_id, &json],
        )?;
        stx.record_set_cols(
            "agent_calls",
            call_id,
            vec![("approval_meta_json", Value::String(json))],
            Some(chat_id),
        )?;
        stx.commit()?;
        Ok(())
    }

    pub fn get_call(&self, call_id: &str) -> AgentDbResult<Option<StoredCallRow>> {
        self.conn
            .query_row(
                "SELECT id, run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                        gate, status, summary_label, output_json, media_refs_json, approval_meta_json,
                        remote_decision, remote_decision_hlc, remote_decision_by
                 FROM agent_calls WHERE id = ?1",
                params![call_id],
                |r| {
                    let gate_s: String = r.get(7)?;
                    let status_s: String = r.get(8)?;
                    Ok(StoredCallRow {
                        id: r.get(0)?,
                        run_id: r.get(1)?,
                        turn_id: r.get(2)?,
                        tool_use_id: r.get(3)?,
                        action_name: r.get(4)?,
                        wire_name: r.get(5)?,
                        input_json: r.get(6)?,
                        gate: if gate_s == "ask" {
                            ActionGate::AskApproval
                        } else {
                            ActionGate::AutoRun
                        },
                        status: AgentCallStatus::from_db(&status_s),
                        summary_label: r.get(9)?,
                        output_json: r.get(10)?,
                        media_refs_json: r.get(11)?,
                        approval_meta_json: r.get(12)?,
                        remote_decision: r.get(13)?,
                        remote_decision_hlc: r.get(14)?,
                        remote_decision_by: r.get(15)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Resolves human-readable approval preview fields (and a TOCTOU content fingerprint for
    /// `mail.send_draft`) directly from unified `superapp.db` so the user never approves opaque IDs.
    pub fn build_approval_meta(&self, action_name: &str, input_json: &str) -> ApprovalMeta {
        let home = superapp_files::default_home_dir();
        self.build_approval_meta_with_context(action_name, input_json, &home, None)
    }

    /// Resolves rich human-readable approval metadata including real resolved OS paths and
    /// sensitive-path reasons for `files.*` tools (preventing approval UI path spoofing).
    pub fn build_approval_meta_with_context(
        &self,
        action_name: &str,
        input_json: &str,
        files_home: &std::path::Path,
        app_data_dir: Option<&std::path::Path>,
    ) -> ApprovalMeta {
        let parsed: Value = serde_json::from_str(input_json).unwrap_or(Value::Null);
        match action_name {
            "mail.send_draft" => {
                let draft_id = parsed
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let row = self
                    .conn
                    .query_row(
                        "SELECT from_address, from_name, to_addrs, cc_addrs, subject, body_plain, include_quoted, quoted_json, attachments_json
                         FROM drafts WHERE id = ?1",
                        params![draft_id],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, i64>(6)? != 0,
                                r.get::<_, String>(7)?,
                                r.get::<_, String>(8)?,
                            ))
                        },
                    )
                    .optional()
                    .ok()
                    .flatten();

                if let Some((
                    from_addr,
                    from_name,
                    to,
                    cc,
                    subject,
                    body_plain,
                    include_quoted,
                    quoted_json,
                    att_json,
                )) = row
                {
                    let from_disp = if from_name.trim().is_empty() {
                        from_addr.clone()
                    } else if from_addr.trim().is_empty() {
                        from_name.clone()
                    } else {
                        format!("{from_name} <{from_addr}>")
                    };
                    let quoted: superapp_core::QuotedRichContent =
                        serde_json::from_str(&quoted_json).unwrap_or_default();
                    let mut att_identities: Vec<String> = Vec::new();
                    let mut att_display: Vec<String> = Vec::new();
                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&att_json) {
                        for item in arr {
                            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
                            let fname = item
                                .get("filename")
                                .and_then(Value::as_str)
                                .unwrap_or("attachment");
                            let size = item.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                            let pending = item
                                .get("local_path")
                                .and_then(Value::as_str)
                                .is_none_or(|p| p.trim().is_empty());
                            att_identities.push(format!("{id}:{fname}:{size}"));
                            let suffix = if pending { " · downloading" } else { "" };
                            if size >= 1024 {
                                att_display.push(format!(
                                    "{fname} ({} KB{suffix})",
                                    (size + 512) / 1024
                                ));
                            } else if size > 0 {
                                att_display.push(format!("{fname} ({size} B{suffix})"));
                            } else {
                                att_display.push(format!("{fname}{suffix}"));
                            }
                        }
                    }
                    let fp = mail_draft_fingerprint(
                        &from_addr,
                        &to,
                        &cc,
                        &subject,
                        &body_plain,
                        include_quoted,
                        &quoted.plain,
                        quoted.html.as_deref(),
                        &att_identities,
                    );
                    let mut fields = Vec::new();
                    if !from_disp.trim().is_empty() {
                        fields.push(("From".into(), from_disp));
                    }
                    fields.push((
                        "To".into(),
                        if to.trim().is_empty() {
                            "(missing recipient)".into()
                        } else {
                            to
                        },
                    ));
                    if !cc.trim().is_empty() {
                        fields.push(("Cc".into(), cc));
                    }
                    fields.push((
                        "Subject".into(),
                        if subject.trim().is_empty() {
                            "(no subject)".into()
                        } else {
                            subject
                        },
                    ));
                    let body_preview = clip_chars(body_plain.trim(), 360);
                    fields.push((
                        "Body".into(),
                        if body_preview.is_empty() {
                            "(empty body)".into()
                        } else {
                            body_preview
                        },
                    ));
                    if !att_display.is_empty() {
                        fields.push(("Attachments".into(), att_display.join(", ")));
                    }
                    fields.push(("Draft".into(), draft_id.to_string()));
                    return ApprovalMeta {
                        fields,
                        draft_fingerprint: Some(fp),
                        ..Default::default()
                    };
                }

                ApprovalMeta {
                    fields: vec![
                        (
                            "Warning".into(),
                            format!("Draft '{draft_id}' not found in local database"),
                        ),
                        ("Draft".into(), draft_id.to_string()),
                    ],
                    draft_fingerprint: Some("__draft_not_found_at_approval__".into()),
                    ..Default::default()
                }
            }
            "mail.permanent_delete" => {
                let ids: Vec<String> = parsed
                    .get("thread_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|s| s.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let mut fields = vec![(
                    "Action".into(),
                    format!(
                        "Permanently delete {} thread(s) — cannot be undone",
                        ids.len()
                    ),
                )];
                let shown = ids.len().min(8);
                for tid in &ids[..shown] {
                    let row = self
                        .conn
                        .query_row(
                            "SELECT subject, from_name, from_email, folder FROM threads WHERE id = ?1",
                            params![tid],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, String>(2)?,
                                    r.get::<_, String>(3)?,
                                ))
                            },
                        )
                        .optional()
                        .ok()
                        .flatten();
                    if let Some((subj, fname, femail, folder)) = row {
                        let sender = if fname.trim().is_empty() {
                            femail
                        } else {
                            format!("{fname} <{femail}>")
                        };
                        let clean_subj = if subj.trim().is_empty() {
                            "(no subject)".to_string()
                        } else {
                            clip_chars(subj.trim(), 90)
                        };
                        fields.push((
                            "Thread".into(),
                            format!("{clean_subj} — {sender} [{folder}]"),
                        ));
                    } else {
                        fields.push(("Thread".into(), format!("{tid} (not found in local DB)")));
                    }
                }
                if ids.len() > shown {
                    fields.push((
                        "More".into(),
                        format!("+{} additional thread(s)", ids.len() - shown),
                    ));
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "notes.permanent_delete" => {
                let id = parsed
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let mut fields = Vec::new();
                let mut fingerprint = None;
                if let Ok(Some((title, body, trashed_ms))) = self
                    .conn
                    .query_row(
                        "SELECT title, body, trashed_ms FROM notes WHERE id = ?1 AND deleted_ms IS NULL",
                        params![id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?)),
                    )
                    .optional()
                {
                    let rev = superapp_core::compute_note_revision(id, &body);
                    let excerpt = superapp_core::derive_note_excerpt(&body);
                    let status_tag = if trashed_ms.is_some() {
                        "trashed"
                    } else {
                        "active"
                    };
                    fields.push(("Note".into(), clip_chars(&title, 100)));
                    fields.push((
                        "Status".into(),
                        if trashed_ms.is_some() {
                            "In Trash".into()
                        } else {
                            "Active".into()
                        },
                    ));
                    fields.push(("Length".into(), format!("{} bytes", body.len())));
                    if !excerpt.is_empty() {
                        fields.push(("Excerpt".into(), clip_chars(&excerpt, 120)));
                    }
                    // Bind approval fingerprint to BOTH body revision AND trashed/active state so a
                    // remote restore from Trash before clicking Allow fails closed!
                    fingerprint = Some(format!("{rev}:{status_tag}"));
                } else {
                    fields.push(("Note".into(), format!("{id} (not found or already deleted)")));
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: fingerprint,
                    ..Default::default()
                }
            }
            "rss.import_opml" => {
                let xml = parsed
                    .get("opml_xml")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut fields = Vec::new();
                match superapp_rss::opml::parse_opml(xml.as_bytes()) {
                    Ok(doc) => {
                        fields.push((
                            "Action".into(),
                            format!(
                                "Import {} RSS feed subscription(s) ({} skipped)",
                                doc.feeds.len(),
                                doc.skipped
                            ),
                        ));
                        for f in doc.feeds.iter().take(6) {
                            let label = if f.title.is_empty() {
                                f.url.clone()
                            } else {
                                format!("{} ({})", clip_chars(&f.title, 48), clip_chars(&f.url, 60))
                            };
                            fields.push(("Feed".into(), label));
                        }
                        if doc.feeds.len() > 6 {
                            fields.push((
                                "More".into(),
                                format!("+{} additional feed(s)", doc.feeds.len() - 6),
                            ));
                        }
                    }
                    Err(err) => {
                        fields.push(("Error".into(), format!("Invalid OPML XML: {err}")));
                    }
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    command_sha256: None,
                    target_session_id: None,
                }
            }
            "custom_panels.open_transient"
            | "custom_panels.create"
            | "custom_panels.update"
            | "custom_panels.rollback"
            | "custom_panels.set_enabled"
            | "custom_panels.delete" => {
                crate::custom_panel_tools::build_custom_panel_approval_meta(
                    &self.conn,
                    action_name,
                    &parsed,
                )
            }
            "calendar.commit_draft" => {
                let draft_id = parsed.get("draft_id").and_then(Value::as_str).unwrap_or("");
                let loaded = superapp_calendar::db::load_draft_for_approval(&self.conn, draft_id);
                let mut fields = Vec::new();
                if let Some((draft, fp)) = loaded {
                    let cal_title: String = self
                        .conn
                        .query_row(
                            "SELECT title FROM calendar_sources WHERE id = ?1",
                            params![draft.form.source_id],
                            |r| r.get(0),
                        )
                        .unwrap_or_else(|_| draft.form.source_id.clone());
                    fields.push(("Calendar".into(), cal_title));
                    fields.push((
                        "Event".into(),
                        if draft.form.title.trim().is_empty() {
                            "(untitled)".into()
                        } else {
                            draft.form.title.clone()
                        },
                    ));
                    fields.push((
                        "When".into(),
                        if draft.form.all_day {
                            format!("{} → {} (All day)", draft.form.start, draft.form.end)
                        } else {
                            format!(
                                "{} → {} ({})",
                                draft.form.start, draft.form.end, draft.form.zone
                            )
                        },
                    ));
                    if draft.is_recurring_event {
                        fields.push(("Scope".into(), draft.form.scope.as_str().to_string()));
                    }
                    if !draft.form.recurrence.trim().is_empty() {
                        fields.push((
                            "Recurrence".into(),
                            clip_chars(draft.form.recurrence.trim(), 120),
                        ));
                    }
                    if !draft.form.location.trim().is_empty() {
                        fields.push((
                            "Location".into(),
                            clip_chars(draft.form.location.trim(), 120),
                        ));
                    }
                    if draft.form.meet {
                        fields.push(("Video call".into(), "Google Meet".into()));
                    }
                    if !draft.form.guests.trim().is_empty() {
                        fields.push(("Guests".into(), clip_chars(draft.form.guests.trim(), 400)));
                    }
                    if !draft.form.notes.trim().is_empty() {
                        fields.push(("Notes".into(), clip_chars(draft.form.notes.trim(), 240)));
                    }
                    fields.push((
                        "Notify guests".into(),
                        if draft.form.notify {
                            "Yes (send invites)"
                        } else {
                            "No"
                        }
                        .into(),
                    ));
                    fields.push(("Revision".into(), draft.revision.to_string()));
                    ApprovalMeta {
                        fields,
                        draft_fingerprint: Some(fp),
                        ..Default::default()
                    }
                } else {
                    fields.push(("Warning".into(), format!("Calendar draft `{draft_id}` not found")));
                    ApprovalMeta {
                        fields,
                        draft_fingerprint: Some("__draft_not_found_at_approval__".into()),
                        ..Default::default()
                    }
                }
            }
            "calendar.create_event" => {
                let source_id = parsed.get("source_id").and_then(Value::as_str).unwrap_or("");
                let cal_title: String = self
                    .conn
                    .query_row(
                        "SELECT title FROM calendar_sources WHERE id = ?1",
                        params![source_id],
                        |r| r.get(0),
                    )
                    .unwrap_or_else(|_| source_id.to_string());
                let all_day = parsed.get("all_day").and_then(Value::as_bool).unwrap_or(false);
                let mut fields = vec![
                    ("Calendar".into(), cal_title),
                    (
                        "Event".into(),
                        parsed.get("title").and_then(Value::as_str).unwrap_or("").into(),
                    ),
                    (
                        "When".into(),
                        if all_day {
                            format!(
                                "{} → {} (All day)",
                                parsed.get("start").and_then(Value::as_str).unwrap_or(""),
                                parsed.get("end").and_then(Value::as_str).unwrap_or(""),
                            )
                        } else {
                            format!(
                                "{} → {} ({})",
                                parsed.get("start").and_then(Value::as_str).unwrap_or(""),
                                parsed.get("end").and_then(Value::as_str).unwrap_or(""),
                                parsed.get("zone").and_then(Value::as_str).unwrap_or("UTC"),
                            )
                        },
                    ),
                ];
                if let Some(rec) = parsed.get("recurrence").and_then(Value::as_str)
                    && !rec.trim().is_empty()
                {
                    fields.push(("Recurrence".into(), clip_chars(rec.trim(), 120)));
                }
                if let Some(loc) = parsed.get("location").and_then(Value::as_str)
                    && !loc.trim().is_empty()
                {
                    fields.push(("Location".into(), clip_chars(loc.trim(), 120)));
                }
                if parsed.get("meet").and_then(Value::as_bool) == Some(true) {
                    fields.push(("Video call".into(), "Google Meet".into()));
                }
                if let Some(g) = parsed.get("guests").and_then(Value::as_str)
                    && !g.trim().is_empty()
                {
                    fields.push(("Guests".into(), clip_chars(g.trim(), 400)));
                }
                if let Some(notes) = parsed.get("notes").and_then(Value::as_str)
                    && !notes.trim().is_empty()
                {
                    fields.push(("Notes".into(), clip_chars(notes.trim(), 240)));
                }
                if let Some(rem) = parsed.get("reminders").and_then(Value::as_str)
                    && !rem.trim().is_empty()
                    && rem.trim() != "default"
                {
                    fields.push(("Reminders".into(), rem.trim().to_string()));
                }
                if let Some(vis) = parsed.get("visibility").and_then(Value::as_str)
                    && !vis.trim().is_empty()
                    && vis.trim() != "default"
                {
                    fields.push(("Visibility".into(), vis.trim().to_string()));
                }
                if parsed.get("busy").and_then(Value::as_bool) == Some(false) {
                    fields.push(("Show as".into(), "Free".into()));
                }
                let notify = parsed.get("notify").and_then(Value::as_bool).unwrap_or(true);
                fields.push((
                    "Notify guests".into(),
                    if notify { "Yes" } else { "No" }.into(),
                ));
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "calendar.update_event" | "calendar.delete_event" | "calendar.respond" => {
                let eid = parsed.get("event_id").and_then(Value::as_str).unwrap_or("");
                let ev_row: Option<(String, String, String, String)> = self
                    .conn
                    .query_row(
                        "SELECT e.title, e.start_date, s.title, e.event_tz
                         FROM calendar_events e
                         JOIN calendar_sources s ON s.id = e.source_id
                         WHERE e.id = ?1",
                        params![eid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                    .ok()
                    .flatten();
                let mut fields = Vec::new();
                let ev_tz = ev_row
                    .as_ref()
                    .map(|(_, _, _, tz)| tz.clone())
                    .unwrap_or_default();
                if let Some((title, date, cal_title, _)) = ev_row {
                    fields.push(("Event".into(), format!("{title} ({date})")));
                    fields.push(("Calendar".into(), cal_title));
                } else {
                    fields.push(("Event ID".into(), eid.to_string()));
                }
                if action_name == "calendar.update_event" {
                    if let Some(t) = parsed.get("title").and_then(Value::as_str) {
                        fields.push(("New title".into(), clip_chars(t.trim(), 120)));
                    }
                    if parsed.get("start").is_some() || parsed.get("end").is_some() {
                        let s = parsed.get("start").and_then(Value::as_str).unwrap_or("");
                        let e = parsed.get("end").and_then(Value::as_str).unwrap_or("");
                        let explicit_z = parsed
                            .get("zone")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        let resolved_z = if !explicit_z.is_empty() {
                            explicit_z
                        } else {
                            ev_tz.as_str()
                        };
                        let when = if resolved_z.is_empty() {
                            format!("{s} → {e}")
                        } else {
                            format!("{s} → {e} ({resolved_z})")
                        };
                        fields.push(("New time".into(), when));
                    }
                    if let Some(all_day) = parsed.get("all_day").and_then(Value::as_bool) {
                        fields.push(("All day".into(), if all_day { "Yes" } else { "No" }.into()));
                    }
                    if let Some(loc) = parsed.get("location").and_then(Value::as_str) {
                        fields.push(("Location".into(), clip_chars(loc.trim(), 120)));
                    }
                    if let Some(g) = parsed.get("guests").and_then(Value::as_str) {
                        fields.push(("Guests".into(), clip_chars(g.trim(), 400)));
                    }
                    if let Some(notes) = parsed.get("notes").and_then(Value::as_str) {
                        fields.push(("Notes".into(), clip_chars(notes.trim(), 240)));
                    }
                    if let Some(rec) = parsed.get("recurrence").and_then(Value::as_str) {
                        fields.push(("Recurrence".into(), clip_chars(rec.trim(), 120)));
                    }
                    if let Some(rem) = parsed.get("reminders").and_then(Value::as_str) {
                        fields.push(("Reminders".into(), rem.trim().to_string()));
                    }
                    if let Some(vis) = parsed.get("visibility").and_then(Value::as_str) {
                        fields.push(("Visibility".into(), vis.trim().to_string()));
                    }
                    if let Some(busy) = parsed.get("busy").and_then(Value::as_bool) {
                        fields.push(("Show as".into(), if busy { "Busy" } else { "Free" }.into()));
                    }
                    if let Some(meet) = parsed.get("meet").and_then(Value::as_bool) {
                        fields.push(("Google Meet".into(), if meet { "Add" } else { "No" }.into()));
                    }
                }
                if let Some(scope) = parsed.get("scope").and_then(Value::as_str) {
                    fields.push(("Scope".into(), scope.to_string()));
                }
                if let Some(resp) = parsed.get("response").and_then(Value::as_str) {
                    fields.push(("RSVP".into(), resp.to_string()));
                }
                if let Some(notify) = parsed.get("notify").and_then(Value::as_bool) {
                    fields.push(("Notify guests".into(), if notify { "Yes" } else { "No" }.into()));
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "calendar.retry_op" => {
                let op_id = parsed.get("op_id").and_then(Value::as_str).unwrap_or("");
                let row: Option<(String, String, Option<String>, Option<String>)> = self
                    .conn
                    .query_row(
                        "SELECT op_kind, state, event_id, last_error FROM calendar_pending_ops WHERE id = ?1",
                        params![op_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                    .ok()
                    .flatten();
                let mut fields = vec![("Op ID".into(), op_id.to_string())];
                if let Some((kind, state, ev_id, err)) = row {
                    fields.push(("Operation".into(), format!("{kind} ({state})")));
                    if let Some(eid) = ev_id {
                        fields.push(("Event ID".into(), eid));
                    }
                    if let Some(e) = err {
                        fields.push(("Last error".into(), clip_chars(&e, 140)));
                    }
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "files.read" | "files.list" => {
                let key = if action_name == "files.list" { "dir" } else { "path" };
                let raw = parsed.get(key).and_then(Value::as_str).unwrap_or("");
                let resolved = superapp_files::resolve_display_to_real_for_approval(files_home, raw);
                let reason = superapp_files::classify_sensitive_read_path(files_home, raw, app_data_dir)
                    .unwrap_or_else(|| "Sensitive filesystem read".into());
                ApprovalMeta {
                    fields: vec![
                        ("Reason".into(), reason),
                        ("Requested".into(), raw.to_string()),
                        ("Resolved path".into(), resolved),
                    ],
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "files.mkdir" | "files.rename" | "files.move" | "files.copy" => {
                let mut fields = Vec::new();
                if let Some(raw_p) = parsed.get("path").and_then(Value::as_str) {
                    fields.push((
                        "Path".into(),
                        superapp_files::resolve_display_to_real_for_approval(files_home, raw_p),
                    ));
                }
                if let Some(raw_d) = parsed.get("dest_dir").and_then(Value::as_str) {
                    fields.push((
                        "Destination".into(),
                        superapp_files::resolve_display_to_real_for_approval(files_home, raw_d),
                    ));
                }
                if let Some(name) = parsed.get("name").and_then(Value::as_str) {
                    fields.push(("New name".into(), name.to_string()));
                }
                if fields.is_empty() {
                    fields = extract_input_fields(input_json);
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "files.trash" => {
                let raw = parsed.get("path").and_then(Value::as_str).unwrap_or("");
                let resolved = superapp_files::resolve_display_to_real_for_approval(files_home, raw);
                let mut fields = vec![
                    #[cfg(target_os = "android")]
                    (
                        "Warning".into(),
                        "PERMANENT DELETE (Android has no Trash — cannot be undone)".into(),
                    ),
                    #[cfg(not(target_os = "android"))]
                    ("Action".into(), "Move to OS Trash".into()),
                    ("Resolved path".into(), resolved),
                ];
                if !raw.is_empty() {
                    fields.push(("Requested".into(), raw.to_string()));
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            "files.write" => {
                let path = parsed
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let resolved = superapp_files::resolve_display_to_real_for_approval(files_home, &path);
                let create_only = parsed
                    .get("create_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let content = parsed
                    .get("text")
                    .or_else(|| parsed.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let preview: String = content.chars().take(160).collect();
                let preview = if content.chars().count() > 160 {
                    format!("{preview}… ({} bytes)", content.len())
                } else {
                    format!("{preview} ({} bytes)", content.len())
                };
                ApprovalMeta {
                    fields: vec![
                        ("Resolved path".into(), resolved),
                        ("Requested".into(), path),
                        (
                            "Mode".into(),
                            if create_only {
                                "Create new file only (refuse if exists)".into()
                            } else {
                                "Create or replace file (atomic, refuses symlinks)".into()
                            },
                        ),
                        ("Content".into(), preview),
                    ],
                    draft_fingerprint: None,
                    ..Default::default()
                }
            }
            _ => ApprovalMeta {
                fields: extract_input_fields(input_json),
                draft_fingerprint: None,
                ..Default::default()
            },
        }
    }

    /// Creates a new locally owned `agent_runs` row with causally monotone `created_hlc`
    /// (`> max_existing_run_created_hlc_in_chat`, enforcing `<= MAX_VALID_HLC`).
    pub fn create_run(&self, chat_id: &str, model: &str) -> AgentDbResult<String> {
        let now = Utc::now().timestamp_millis();
        let run_id = new_uuidv7();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let origin_dev = stx.device_id().to_string();
        let max_run_hlc: i64 = stx
            .conn()
            .query_row(
                "SELECT COALESCE(MAX(created_hlc), 0) FROM agent_runs WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let created_hlc = stx.issue_causal_hlc(&[max_run_hlc])?;

        stx.conn().execute(
            "INSERT INTO agent_runs (
                id, chat_id, origin_device_id, model, status, created_hlc, started_ms, cancel_requested_hlc
             ) VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, 0)",
            params![&run_id, chat_id, &origin_dev, model, created_hlc, now],
        )?;
        stx.record_set_cols(
            "agent_runs",
            &run_id,
            vec![
                ("chat_id", Value::String(chat_id.to_string())),
                ("origin_device_id", Value::String(origin_dev)),
                ("model", Value::String(model.to_string())),
                ("status", Value::String("pending".into())),
                ("created_hlc", Value::from(created_hlc)),
                ("started_ms", Value::from(now)),
                ("cancel_requested_hlc", Value::from(0i64)),
            ],
            Some(chat_id),
        )?;

        stx.conn().execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        stx.record_set_cols(
            "agent_chats",
            chat_id,
            vec![("updated_ms", Value::from(now))],
            Some(chat_id),
        )?;

        stx.commit()?;
        Ok(run_id)
    }

    /// Updates a locally owned run's status inside `SyncTx` with legal terminal-state CAS
    /// (terminal `done`/`failed`/`stopped` are NEVER overwritten; non-terminal transitions
    /// refuse to proceed if `cancel_requested_hlc > 0`!).
    pub fn update_run_status(
        &self,
        run_id: &str,
        status: AgentRunStatus,
        stop_reason: Option<&str>,
        error: Option<&str>,
        ended: bool,
    ) -> AgentDbResult<bool> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let this_dev = stx.device_id().to_string();

        let existing: Option<(String, String, String, i64)> = stx
            .conn()
            .query_row(
                "SELECT chat_id, origin_device_id, status, cancel_requested_hlc
                 FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((chat_id, origin_dev, cur_status_s, cancel_hlc)) = existing else {
            return Ok(false);
        };
        if !origin_dev.is_empty() && origin_dev != this_dev {
            return Ok(false);
        }
        let cur_status = AgentRunStatus::from_db(&cur_status_s);
        // Legal terminal-state CAS: never overwrite `done`, `failed`, or `stopped`!
        if !cur_status.is_live() {
            return Ok(false);
        }
        // Never advance to a live non-terminal status after a remote Stop signal arrived!
        if status.is_live() && cancel_hlc > 0 {
            return Ok(false);
        }

        stx.conn().execute(
            "UPDATE agent_runs
             SET status = ?2,
                 stop_reason = COALESCE(?3, stop_reason),
                 error = COALESCE(?4, error),
                 ended_ms = CASE WHEN ?5 = 1 THEN COALESCE(ended_ms, ?6) ELSE ended_ms END
             WHERE id = ?1",
            params![
                run_id,
                status.as_str(),
                stop_reason,
                error,
                if ended { 1i64 } else { 0i64 },
                now
            ],
        )?;

        let mut cells = vec![("status", Value::String(status.as_str().into()))];
        if let Some(sr) = stop_reason {
            cells.push(("stop_reason", Value::String(sr.to_string())));
        }
        if let Some(err) = error {
            cells.push(("error", Value::String(err.to_string())));
        }
        if ended {
            cells.push(("ended_ms", Value::from(now)));
        }
        stx.record_set_cols("agent_runs", run_id, cells, Some(&chat_id))?;

        stx.conn().execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![&chat_id, now],
        )?;
        stx.record_set_cols(
            "agent_chats",
            &chat_id,
            vec![("updated_ms", Value::from(now))],
            Some(&chat_id),
        )?;

        stx.commit()?;
        Ok(true)
    }

    /// Returns true if `run_id` exists and is owned by the current local `sync_self.device_id`
    /// (or has an empty legacy `origin_device_id`).
    pub fn is_run_owned_by_local(&self, run_id: &str) -> bool {
        let Ok(dev) = self.local_device_id() else {
            return false;
        };
        let origin: Option<String> = self
            .conn
            .query_row(
                "SELECT origin_device_id FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        match origin {
            Some(o) => o.is_empty() || o == dev,
            None => false,
        }
    }

    pub fn add_run_usage(
        &self,
        run_id: &str,
        input_tokens: i64,
        cache_read_tokens: i64,
        cache_create_tokens: i64,
        output_tokens: i64,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let this_dev = stx.device_id().to_string();
        let row: Option<(String, String, i64, i64, i64, i64)> = stx
            .conn()
            .query_row(
                "SELECT chat_id, origin_device_id, input_tokens, cache_read_tokens, cache_create_tokens, output_tokens
                 FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((chat_id, origin_dev, in_t, cr_t, cc_t, out_t)) = row else {
            return Ok(());
        };
        if !origin_dev.is_empty() && origin_dev != this_dev {
            return Ok(());
        }
        let new_in = in_t + input_tokens;
        let new_cr = cr_t + cache_read_tokens;
        let new_cc = cc_t + cache_create_tokens;
        let new_out = out_t + output_tokens;

        stx.conn().execute(
            "UPDATE agent_runs
             SET input_tokens = ?2,
                 cache_read_tokens = ?3,
                 cache_create_tokens = ?4,
                 output_tokens = ?5
             WHERE id = ?1",
            params![run_id, new_in, new_cr, new_cc, new_out],
        )?;
        stx.record_set_cols(
            "agent_runs",
            run_id,
            vec![
                ("input_tokens", Value::from(new_in)),
                ("cache_read_tokens", Value::from(new_cr)),
                ("cache_create_tokens", Value::from(new_cc)),
                ("output_tokens", Value::from(new_out)),
            ],
            Some(&chat_id),
        )?;
        stx.commit()?;
        Ok(())
    }

    pub fn insert_user_turn_with_contexts(
        &self,
        chat_id: &str,
        run_id: Option<&str>,
        user_text: &str,
        contexts: &[FrozenContextPill],
    ) -> AgentDbResult<String> {
        let clipped_text = clip_utf8_with_marker(user_text, MAX_USER_TEXT_BYTES, "\n…[truncated at 256 KiB]");
        let now = Utc::now().timestamp_millis();
        let turn_id = new_uuidv7();
        let content_blocks = vec![serde_json::json!({ "type": "text", "text": &clipped_text })];
        let content_json = serde_json::to_string(&content_blocks)?;

        let mut stx = SyncTx::begin(&self.conn, now)?;
        // Enforce single-owner-per-run inside SyncTx (§3.5 / §6.4): a retired/clone identity
        // must NEVER append turns into another device's run!
        if let Some(rid) = run_id {
            let this_dev = stx.device_id().to_string();
            let origin_dev: Option<String> = stx
                .conn()
                .query_row(
                    "SELECT origin_device_id FROM agent_runs WHERE id = ?1",
                    params![rid],
                    |r| r.get(0),
                )
                .optional()?;
            match origin_dev {
                Some(ref o) if !o.is_empty() && o != &this_dev => return Ok(String::new()),
                None => return Ok(String::new()),
                _ => {}
            }
        }
        let seq = next_per_run_seq(stx.conn(), chat_id, run_id)?;
        let created_hlc = issue_turn_hlc(&mut stx, chat_id)?;

        stx.conn().execute(
            "INSERT INTO agent_turns (
                id, chat_id, run_id, seq, role, stop_reason, text_preview, content_json, created_hlc, created_ms
             ) VALUES (?1, ?2, ?3, ?4, 'user', NULL, ?5, ?6, ?7, ?8)",
            params![
                &turn_id,
                chat_id,
                run_id,
                seq,
                &clipped_text,
                &content_json,
                created_hlc,
                now
            ],
        )?;
        stx.record_insert_row(
            "agent_turns",
            &turn_id,
            BTreeMap::from([
                ("chat_id".into(), Value::String(chat_id.to_string())),
                (
                    "run_id".into(),
                    run_id.map_or(Value::Null, |r| Value::String(r.to_string())),
                ),
                ("seq".into(), Value::from(seq)),
                ("role".into(), Value::String("user".into())),
                ("stop_reason".into(), Value::Null),
                ("text_preview".into(), Value::String(clipped_text.clone())),
                ("content_json".into(), Value::String(content_json)),
                ("created_hlc".into(), Value::from(created_hlc)),
                ("created_ms".into(), Value::from(now)),
            ]),
            Some(chat_id),
        )?;

        for ctx in contexts {
            let ctx_id = new_uuidv7();
            let queries_json = serde_json::to_string(&ctx.sql_queries)?;
            stx.conn().execute(
                "INSERT INTO agent_turn_contexts (
                    id, turn_id, panel_kind, panel_arg, panel_title, about,
                    rendered_markdown, sql_queries_json, created_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    &ctx_id,
                    &turn_id,
                    &ctx.key.kind,
                    &ctx.key.arg,
                    &ctx.title,
                    &ctx.about,
                    &ctx.rendered_markdown,
                    &queries_json,
                    now
                ],
            )?;
            stx.record_insert_row(
                "agent_turn_contexts",
                &ctx_id,
                BTreeMap::from([
                    ("turn_id".into(), Value::String(turn_id.clone())),
                    ("panel_kind".into(), Value::String(ctx.key.kind.clone())),
                    ("panel_arg".into(), Value::String(ctx.key.arg.clone())),
                    ("panel_title".into(), Value::String(ctx.title.clone())),
                    ("about".into(), Value::String(ctx.about.clone())),
                    (
                        "rendered_markdown".into(),
                        Value::String(ctx.rendered_markdown.clone()),
                    ),
                    ("sql_queries_json".into(), Value::String(queries_json)),
                    ("created_ms".into(), Value::from(now)),
                ]),
                Some(chat_id),
            )?;
        }

        if !clipped_text.trim().is_empty() {
            let title: String = stx
                .conn()
                .query_row(
                    "SELECT title FROM agent_chats WHERE id = ?1",
                    params![chat_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            insert_fts_entry(stx.conn(), chat_id, &turn_id, &title, &clipped_text)?;
        }

        stx.conn().execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        stx.record_set_cols(
            "agent_chats",
            chat_id,
            vec![("updated_ms", Value::from(now))],
            Some(chat_id),
        )?;

        stx.commit()?;
        Ok(turn_id)
    }

    pub fn insert_turn_raw(
        &self,
        chat_id: &str,
        run_id: Option<&str>,
        role: &str,
        stop_reason: Option<&str>,
        text_preview: &str,
        content_blocks: &[Value],
    ) -> AgentDbResult<String> {
        let now = Utc::now().timestamp_millis();
        let turn_id = new_uuidv7();
        let content_json = serde_json::to_string(content_blocks)?;

        let mut stx = SyncTx::begin(&self.conn, now)?;
        // Enforce single-owner-per-run inside SyncTx (§3.5 / §6.4): a retired/clone identity
        // must NEVER append turns into another device's run!
        if let Some(rid) = run_id {
            let this_dev = stx.device_id().to_string();
            let origin_dev: Option<String> = stx
                .conn()
                .query_row(
                    "SELECT origin_device_id FROM agent_runs WHERE id = ?1",
                    params![rid],
                    |r| r.get(0),
                )
                .optional()?;
            match origin_dev {
                Some(ref o) if !o.is_empty() && o != &this_dev => return Ok(String::new()),
                None => return Ok(String::new()),
                _ => {}
            }
        }
        let seq = next_per_run_seq(stx.conn(), chat_id, run_id)?;
        let created_hlc = issue_turn_hlc(&mut stx, chat_id)?;

        stx.conn().execute(
            "INSERT INTO agent_turns (
                id, chat_id, run_id, seq, role, stop_reason, text_preview, content_json, created_hlc, created_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                &turn_id,
                chat_id,
                run_id,
                seq,
                role,
                stop_reason,
                text_preview,
                &content_json,
                created_hlc,
                now
            ],
        )?;
        stx.record_insert_row(
            "agent_turns",
            &turn_id,
            BTreeMap::from([
                ("chat_id".into(), Value::String(chat_id.to_string())),
                (
                    "run_id".into(),
                    run_id.map_or(Value::Null, |r| Value::String(r.to_string())),
                ),
                ("seq".into(), Value::from(seq)),
                ("role".into(), Value::String(role.to_string())),
                (
                    "stop_reason".into(),
                    stop_reason.map_or(Value::Null, |s| Value::String(s.to_string())),
                ),
                ("text_preview".into(), Value::String(text_preview.to_string())),
                ("content_json".into(), Value::String(content_json)),
                ("created_hlc".into(), Value::from(created_hlc)),
                ("created_ms".into(), Value::from(now)),
            ]),
            Some(chat_id),
        )?;

        if !text_preview.trim().is_empty() && role != "tool_results" {
            let title: String = stx
                .conn()
                .query_row(
                    "SELECT title FROM agent_chats WHERE id = ?1",
                    params![chat_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            insert_fts_entry(stx.conn(), chat_id, &turn_id, &title, text_preview)?;
        }

        stx.conn().execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        stx.record_set_cols(
            "agent_chats",
            chat_id,
            vec![("updated_ms", Value::from(now))],
            Some(chat_id),
        )?;

        stx.commit()?;
        Ok(turn_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_call(
        &self,
        chat_id: &str,
        run_id: &str,
        turn_id: Option<&str>,
        tool_use_id: &str,
        action_name: &str,
        wire_name: &str,
        input_json: &str,
        gate: ActionGate,
        summary_label: &str,
    ) -> AgentDbResult<String> {
        let now = Utc::now().timestamp_millis();
        let call_id = new_uuidv7();
        let gate_s = match gate {
            ActionGate::AutoRun => "auto",
            ActionGate::AskApproval => "ask",
        };
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let this_dev = stx.device_id().to_string();
        let origin_dev: Option<String> = stx
            .conn()
            .query_row(
                "SELECT origin_device_id FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()?;
        match origin_dev {
            Some(ref o) if !o.is_empty() && o != &this_dev => return Ok(String::new()),
            None => return Ok(String::new()),
            _ => {}
        }
        stx.conn().execute(
            "INSERT INTO agent_calls (
                id, run_id, turn_id, tool_use_id, action_name, wire_name,
                input_json, gate, status, summary_label, media_refs_json,
                created_ms, remote_decision_hlc
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, '[]', ?10, 0)",
            params![
                &call_id,
                run_id,
                turn_id,
                tool_use_id,
                action_name,
                wire_name,
                input_json,
                gate_s,
                summary_label,
                now
            ],
        )?;
        stx.record_set_cols(
            "agent_calls",
            &call_id,
            vec![
                ("run_id", Value::String(run_id.to_string())),
                (
                    "turn_id",
                    turn_id.map_or(Value::Null, |t| Value::String(t.to_string())),
                ),
                ("tool_use_id", Value::String(tool_use_id.to_string())),
                ("action_name", Value::String(action_name.to_string())),
                ("wire_name", Value::String(wire_name.to_string())),
                ("input_json", Value::String(input_json.to_string())),
                ("gate", Value::String(gate_s.into())),
                ("status", Value::String("pending".into())),
                ("summary_label", Value::String(summary_label.to_string())),
                ("media_refs_json", Value::String("[]".into())),
                ("created_ms", Value::from(now)),
                ("remote_decision_hlc", Value::from(0i64)),
            ],
            Some(chat_id),
        )?;
        stx.commit()?;
        Ok(call_id)
    }

    pub fn update_call_gate(
        &self,
        chat_id: &str,
        call_id: &str,
        gate: ActionGate,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let gate_s = match gate {
            ActionGate::AutoRun => "auto",
            ActionGate::AskApproval => "ask",
        };
        let mut stx = SyncTx::begin(&self.conn, now)?;
        let local_dev = stx.device_id().to_string();
        let owner_ok: bool = stx
            .conn()
            .query_row(
                "SELECT r.origin_device_id
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE c.id = ?1",
                params![call_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some_and(|origin| origin.is_empty() || origin == local_dev);
        if !owner_ok {
            return Ok(());
        }
        stx.conn().execute(
            "UPDATE agent_calls SET gate = ?2 WHERE id = ?1",
            params![call_id, gate_s],
        )?;
        stx.record_set_cols(
            "agent_calls",
            call_id,
            vec![("gate", Value::String(gate_s.to_string()))],
            Some(chat_id),
        )?;
        stx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_call(
        &self,
        chat_id: &str,
        call_id: &str,
        status: AgentCallStatus,
        output_json: Option<&str>,
        summary_label: Option<&str>,
        media_refs: Option<&[StoredMediaRef]>,
        ended: bool,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let clipped_output = output_json.map(|s| {
            clip_utf8_with_marker(
                s,
                MAX_SYNCED_OUTPUT_JSON_BYTES,
                "\n…[output truncated at 256 KiB]",
            )
        });
        let media_json = media_refs.map(serde_json::to_string).transpose()?;

        let mut stx = SyncTx::begin(&self.conn, now)?;
        let this_dev = stx.device_id().to_string();
        let origin_dev: Option<String> = stx
            .conn()
            .query_row(
                "SELECT r.origin_device_id
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE c.id = ?1",
                params![call_id],
                |r| r.get(0),
            )
            .optional()?;
        match origin_dev {
            Some(ref o) if !o.is_empty() && o != &this_dev => return Ok(()),
            None => return Ok(()),
            _ => {}
        }
        stx.conn().execute(
            "UPDATE agent_calls
             SET status = ?2,
                 output_json = COALESCE(?3, output_json),
                 summary_label = COALESCE(?4, summary_label),
                 media_refs_json = COALESCE(?5, media_refs_json),
                 ended_ms = CASE WHEN ?6 = 1 THEN COALESCE(ended_ms, ?7) ELSE ended_ms END
             WHERE id = ?1",
            params![
                call_id,
                status.as_str(),
                clipped_output.as_deref(),
                summary_label,
                media_json.as_deref(),
                if ended { 1i64 } else { 0i64 },
                now
            ],
        )?;

        let mut cells = vec![("status", Value::String(status.as_str().into()))];
        if let Some(out) = clipped_output {
            cells.push(("output_json", Value::String(out)));
        }
        if let Some(lbl) = summary_label {
            cells.push(("summary_label", Value::String(lbl.to_string())));
        }
        if let Some(mjson) = media_json {
            // Note: `SyncTx::record_set_cols` automatically strips local `path` on wire emit!
            cells.push(("media_refs_json", Value::String(mjson)));
        }
        if ended {
            cells.push(("ended_ms", Value::from(now)));
        }
        stx.record_set_cols("agent_calls", call_id, cells, Some(chat_id))?;
        stx.commit()?;
        Ok(())
    }

    pub fn calls_for_run(&self, run_id: &str) -> AgentDbResult<Vec<StoredCallRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                    gate, status, summary_label, output_json, media_refs_json, approval_meta_json,
                    remote_decision, remote_decision_hlc, remote_decision_by
             FROM agent_calls
             WHERE run_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![run_id], |r| {
                let gate_s: String = r.get(7)?;
                let status_s: String = r.get(8)?;
                Ok(StoredCallRow {
                    id: r.get(0)?,
                    run_id: r.get(1)?,
                    turn_id: r.get(2)?,
                    tool_use_id: r.get(3)?,
                    action_name: r.get(4)?,
                    wire_name: r.get(5)?,
                    input_json: r.get(6)?,
                    gate: if gate_s == "ask" {
                        ActionGate::AskApproval
                    } else {
                        ActionGate::AutoRun
                    },
                    status: AgentCallStatus::from_db(&status_s),
                    summary_label: r.get(9)?,
                    output_json: r.get(10)?,
                    media_refs_json: r.get(11)?,
                    approval_meta_json: r.get(12)?,
                    remote_decision: r.get(13)?,
                    remote_decision_hlc: r.get(14)?,
                    remote_decision_by: r.get(15)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Run-atomic turn ordering (`docs/SYNC_SPEC.md` §6.5):
    /// Orders turns grouped by their parent run's `created_hlc`, then `run_id`, then per-run `seq`,
    /// then `id` so concurrent offline runs on two devices NEVER interleave mid-tool-loop!
    pub fn turns_for_chat(&self, chat_id: &str) -> AgentDbResult<Vec<StoredTurnRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.chat_id, t.run_id, t.seq, t.role, t.stop_reason,
                    t.text_preview, t.content_json, t.created_hlc, t.created_ms
             FROM agent_turns t
             LEFT JOIN agent_runs r ON r.id = t.run_id
             WHERE t.chat_id = ?1
             ORDER BY COALESCE(r.created_hlc, t.created_hlc) ASC,
                      COALESCE(t.run_id, '') ASC,
                      t.seq ASC,
                      t.id ASC",
        )?;
        let rows = stmt
            .query_map(params![chat_id], |r| {
                Ok(StoredTurnRow {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    run_id: r.get(2)?,
                    seq: r.get(3)?,
                    role: r.get(4)?,
                    stop_reason: r.get(5)?,
                    text_preview: r.get(6)?,
                    content_json: r.get(7)?,
                    created_hlc: r.get(8)?,
                    created_ms: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn thinking_watermark_for_chat(&self, chat_id: &str) -> i64 {
        self.conn
            .query_row(
                "SELECT thinking_invalid_up_to_hlc FROM agent_chat_local_state WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    pub fn lookup_mail_attachment_local_path(
        &self,
        message_id: &str,
        attachment_id: &str,
    ) -> Option<String> {
        self.conn
            .query_row(
                "SELECT local_path FROM attachments WHERE message_id = ?1 AND id = ?2",
                params![message_id, attachment_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
            .filter(|p| !p.trim().is_empty())
    }

    pub fn contexts_for_turn(&self, turn_id: &str) -> AgentDbResult<Vec<FrozenContextPill>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, panel_kind, panel_arg, panel_title, about, rendered_markdown, sql_queries_json
             FROM agent_turn_contexts
             WHERE turn_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![turn_id], |r| {
                let q_json: String = r.get(6)?;
                let sql_queries: Vec<SqlQuery> =
                    serde_json::from_str(&q_json).unwrap_or_default();
                Ok(FrozenContextPill {
                    id: r.get(0)?,
                    key: PanelKey::new(r.get::<_, String>(1)?, r.get::<_, String>(2)?),
                    title: r.get(3)?,
                    about: r.get(4)?,
                    rendered_markdown: r.get(5)?,
                    sql_queries,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Origin-scoped settling of trailing open assistant `tool_use` turns (§6.4):
    /// ONLY persists synthetic `tool_results` when the trailing run is owned by `this_device_id`
    /// (or empty legacy origin). Unresolved remote `tool_use` turns are NEVER mutated in SQLite
    /// and are settled cleanly in-memory inside `build_messages_for_request`.
    pub fn settle_open_tool_turns(
        &self,
        chat_id: &str,
        this_device_id: &str,
    ) -> AgentDbResult<bool> {
        let turns = self.turns_for_chat(chat_id)?;
        let Some(last) = turns.last() else {
            return Ok(false);
        };
        if last.role != "assistant" {
            return Ok(false);
        }
        // Check single-owner-per-run invariant before writing synthetic tool_results!
        if let Some(ref rid) = last.run_id
            && let Some(meta) = self.get_run_meta(rid)?
            && !meta.origin_device_id.is_empty()
            && meta.origin_device_id != this_device_id
        {
            return Ok(false);
        }

        let blocks: Vec<Value> = serde_json::from_str(&last.content_json).unwrap_or_default();
        let tool_use_ids: Vec<String> = blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .filter_map(|b| b.get("id").and_then(Value::as_str).map(|s| s.to_string()))
            .collect();
        if tool_use_ids.is_empty() {
            return Ok(false);
        }

        let mut results_by_id: HashMap<String, (bool, String)> = HashMap::new();
        if let Some(ref rid) = last.run_id {
            for call in self.calls_for_run(rid)? {
                match call.status {
                    AgentCallStatus::Done => {
                        results_by_id.insert(
                            call.tool_use_id,
                            (false, call.output_json.unwrap_or_else(|| "{}".into())),
                        );
                    }
                    AgentCallStatus::Failed => {
                        results_by_id.insert(
                            call.tool_use_id,
                            (true, call.output_json.unwrap_or_else(|| "Tool failed".into())),
                        );
                    }
                    AgentCallStatus::Refused => {
                        results_by_id
                            .insert(call.tool_use_id, (true, "Refused by user".into()));
                    }
                    _ => {
                        let _ = self.update_call(
                            chat_id,
                            &call.id,
                            AgentCallStatus::Cancelled,
                            Some("Cancelled: round was stopped"),
                            None,
                            None,
                            true,
                        );
                        results_by_id.insert(
                            call.tool_use_id,
                            (true, "Cancelled: round was stopped".into()),
                        );
                    }
                }
            }
        }

        let result_blocks: Vec<Value> = tool_use_ids
            .into_iter()
            .map(|id| {
                let (is_err, text) = results_by_id
                    .remove(&id)
                    .unwrap_or((true, "Cancelled: round was stopped".into()));
                serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "is_error": is_err,
                    "content": text,
                })
            })
            .collect();

        self.insert_turn_raw(
            chat_id,
            last.run_id.as_deref(),
            "tool_results",
            None,
            "",
            &result_blocks,
        )?;
        Ok(true)
    }

    // -------------------------------------------------------------------------
    // Hydration & Detail Loading (Latest Run by `created_hlc DESC, id DESC`)
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn hydrate(
        &self,
        open_chat_ids: &[String],
        api_key_configured: bool,
        api_key_source: String,
        default_model: String,
        settings_status: Option<String>,
        defer_startup_sweep: bool,
        active_run_ids: &HashSet<String>,
    ) -> AgentDbResult<AgentHydration> {
        let local_device_id = self.local_device_id()?;
        let device_names = self.load_device_name_map();

        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.title, c.model, c.updated_ms,
                    COALESCE((SELECT r.id FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.created_hlc DESC, r.id DESC LIMIT 1), ''),
                    COALESCE((SELECT r.status FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.created_hlc DESC, r.id DESC LIMIT 1), 'done'),
                    (SELECT r.error FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.created_hlc DESC, r.id DESC LIMIT 1),
                    COALESCE((SELECT r.origin_device_id FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.created_hlc DESC, r.id DESC LIMIT 1), ''),
                    COALESCE((SELECT t.text_preview FROM agent_turns t
                              LEFT JOIN agent_runs r ON r.id = t.run_id
                              WHERE t.chat_id = c.id AND t.role IN ('user','assistant') AND TRIM(t.text_preview, char(9, 10, 13, 32)) != ''
                              ORDER BY COALESCE(r.created_hlc, t.created_hlc) DESC, COALESCE(t.run_id, '') DESC, t.seq DESC, t.id DESC
                              LIMIT 1), ''),
                    (SELECT COUNT(*) FROM agent_turns t WHERE t.chat_id = c.id AND t.role IN ('user','assistant')),
                    COALESCE((SELECT s.sync_excluded FROM agent_chat_sync_scope s WHERE s.chat_id = c.id), 0),
                    (SELECT o.panel_slug FROM agent_panel_origins o WHERE o.chat_id = c.id),
                    (SELECT o.panel_id FROM agent_panel_origins o WHERE o.chat_id = c.id)
             FROM agent_chats c
             WHERE c.deleted_ms IS NULL
             ORDER BY c.updated_ms DESC, c.id DESC",
        )?;

        let chats: Vec<AgentChatSummary> = stmt
            .query_map([], |r| {
                let latest_run_id: String = r.get(4)?;
                let status_s: String = r.get(5)?;
                let mut status = AgentRunStatus::from_db(&status_s);
                let mut last_error: Option<String> = r.get(6)?;
                let origin_dev: String = r.get(7)?;
                let updated_ms: i64 = r.get(3)?;
                let sync_excluded = r.get::<_, i64>(10)? != 0;
                let panel_origin_slug: Option<String> = r.get(11)?;
                let panel_origin_id: Option<u64> =
                    r.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64);

                let is_remote = !origin_dev.is_empty() && origin_dev != local_device_id;
                // Read-only UI projection while startup catch-up barrier defers durable sweep (§5.5).
                if defer_startup_sweep
                    && !is_remote
                    && !latest_run_id.is_empty()
                    && !active_run_ids.contains(&latest_run_id)
                    && matches!(
                        status,
                        AgentRunStatus::Pending | AgentRunStatus::Streaming | AgentRunStatus::WaitingTools
                    )
                {
                    status = AgentRunStatus::Failed;
                    if last_error.is_none() {
                        last_error = Some("Interrupted (awaiting initial sync catch-up)".into());
                    }
                }

                let active_origin_label = if status.is_live() && is_remote {
                    Some(
                        device_names
                            .get(&origin_dev)
                            .cloned()
                            .unwrap_or_else(|| short_dev_label(&origin_dev)),
                    )
                } else {
                    None
                };

                Ok(AgentChatSummary {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    model: r.get(2)?,
                    status,
                    last_preview: collapse_preview(&r.get::<_, String>(8)?, 120),
                    updated_ms,
                    updated_label: format_short_time(updated_ms),
                    turn_count: r.get::<_, i64>(9)?.max(0) as usize,
                    awaiting_approval: status == AgentRunStatus::WaitingApproval,
                    last_error,
                    sync_excluded,
                    active_origin_label,
                    panel_origin_slug,
                    panel_origin_id,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut chat_details = Vec::new();
        for cid in open_chat_ids {
            if let Some(detail) = self.load_chat_detail_inner(
                cid,
                &local_device_id,
                &device_names,
                defer_startup_sweep,
                active_run_ids,
            )? {
                chat_details.push(detail);
            }
        }

        let panel_approvals = self.load_pending_panel_approvals(&local_device_id)?;

        Ok(AgentHydration {
            chats,
            chat_details,
            panel_approvals,
            api_key_configured,
            api_key_source,
            default_model,
            settings_status,
            local_device_id,
        })
    }

    fn load_pending_panel_approvals(
        &self,
        local_device_id: &str,
    ) -> AgentDbResult<Vec<PanelApprovalItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT o.panel_id, o.panel_slug, o.panel_title, o.transient, o.from_user_gesture,
                    o.prompt_preview, r.chat_id, cl.run_id, cl.id, cl.action_name,
                    cl.summary_label, cl.input_json, cl.approval_meta_json, r.origin_device_id
             FROM agent_calls cl
             JOIN agent_runs r ON r.id = cl.run_id
             JOIN agent_panel_origins o ON o.chat_id = r.chat_id
             JOIN agent_chats c ON c.id = r.chat_id AND c.deleted_ms IS NULL
             WHERE cl.status = 'awaiting_approval'
               AND r.status = 'waiting_approval'
             ORDER BY cl.created_ms ASC, cl.id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let meta_json: Option<String> = r.get(12)?;
                let input_fields = meta_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok())
                    .map(|m| m.fields)
                    .unwrap_or_default();
                let origin_dev: String = r.get(13)?;
                let allow_enabled = origin_dev.is_empty() || origin_dev == local_device_id;
                Ok(PanelApprovalItem {
                    panel_id: r.get::<_, i64>(0)?.max(0) as u64,
                    panel_slug: r.get(1)?,
                    panel_title: r.get(2)?,
                    transient: r.get::<_, i64>(3)? != 0,
                    from_user_gesture: r.get::<_, i64>(4)? != 0,
                    prompt_preview: r.get(5)?,
                    chat_id: r.get(6)?,
                    run_id: r.get(7)?,
                    call_id: r.get(8)?,
                    action_name: r.get(9)?,
                    summary_label: r.get(10)?,
                    input_fields,
                    input_json: r.get(11)?,
                    allow_enabled,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn load_chat_detail(&self, chat_id: &str) -> AgentDbResult<Option<AgentChatDetail>> {
        let local_device_id = self.local_device_id()?;
        let device_names = self.load_device_name_map();
        let empty = HashSet::new();
        self.load_chat_detail_inner(chat_id, &local_device_id, &device_names, false, &empty)
    }

    fn load_chat_detail_inner(
        &self,
        chat_id: &str,
        local_device_id: &str,
        device_names: &HashMap<String, String>,
        defer_startup_sweep: bool,
        active_run_ids: &HashSet<String>,
    ) -> AgentDbResult<Option<AgentChatDetail>> {
        let Some((id, title, model, updated_ms, sync_excluded)) = self
            .conn
            .query_row(
                "SELECT c.id, c.title, c.model, c.updated_ms,
                        COALESCE((SELECT s.sync_excluded FROM agent_chat_sync_scope s WHERE s.chat_id = c.id), 0)
                 FROM agent_chats c
                 WHERE c.id = ?1 AND c.deleted_ms IS NULL",
                params![chat_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)? != 0,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };

        let latest_run = self
            .conn
            .query_row(
                "SELECT id, origin_device_id, status, stop_reason, error, cancel_requested_hlc
                 FROM agent_runs
                 WHERE chat_id = ?1
                 ORDER BY created_hlc DESC, id DESC
                 LIMIT 1",
                params![chat_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        AgentRunStatus::from_db(&r.get::<_, String>(2)?),
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;

        let mut run_usage: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        let mut run_origins: HashMap<String, String> = HashMap::new();
        {
            let mut rstmt = self.conn.prepare(
                "SELECT id, origin_device_id, stop_reason, input_tokens, cache_read_tokens, output_tokens
                 FROM agent_runs WHERE chat_id = ?1",
            )?;
            let iter = rstmt.query_map(params![chat_id], |r| {
                let rid: String = r.get(0)?;
                let origin_dev: String = r.get(1)?;
                let sr: Option<String> = r.get(2)?;
                let inp: i64 = r.get(3)?;
                let cread: i64 = r.get(4)?;
                let outp: i64 = r.get(5)?;
                let usage = if inp + cread + outp > 0 {
                    Some(format_usage_line(inp, cread, outp))
                } else {
                    None
                };
                Ok((rid, origin_dev, sr, usage))
            })?;
            for item in iter.flatten() {
                run_origins.insert(item.0.clone(), item.1);
                run_usage.insert(item.0, (item.2, item.3));
            }
        }

        let raw_turns = self.turns_for_chat(chat_id)?;
        let mut calls_by_turn: HashMap<String, Vec<AgentToolCallRecord>> = HashMap::new();
        {
            let mut cstmt = self.conn.prepare(
                "SELECT c.id, c.run_id, c.turn_id, c.tool_use_id, c.action_name, c.input_json,
                        c.gate, c.status, c.summary_label, c.output_json, c.approval_meta_json,
                        c.remote_decision, c.remote_decision_by
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE r.chat_id = ?1
                 ORDER BY c.id ASC",
            )?;
            let reg = default_registry();
            let iter = cstmt.query_map(params![chat_id], |r| {
                let cid: String = r.get(0)?;
                let rid: String = r.get(1)?;
                let tid: Option<String> = r.get(2)?;
                let action_name: String = r.get(4)?;
                let input_json: String = r.get(5)?;
                let gate_s: String = r.get(6)?;
                let status_s: String = r.get(7)?;
                let output: Option<String> = r.get(9)?;
                let approval_meta_json: Option<String> = r.get(10)?;
                let remote_decision: Option<String> = r.get(11)?;
                let remote_decision_by: Option<String> = r.get(12)?;
                let writes = reg.action(&action_name).is_some_and(|a| a.writes);
                let status = AgentCallStatus::from_db(&status_s);
                let input_fields = approval_meta_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ApprovalMeta>(s).ok())
                    .filter(|m| !m.fields.is_empty())
                    .map(|m| m.fields)
                    .unwrap_or_else(|| {
                        if status == AgentCallStatus::AwaitingApproval {
                            self.build_approval_meta(&action_name, &input_json).fields
                        } else {
                            extract_input_fields(&input_json)
                        }
                    });
                let run_origin = run_origins.get(&rid).map(String::as_str).unwrap_or("");
                let run_is_remote = !run_origin.is_empty() && run_origin != local_device_id;
                let allow_enabled = !run_is_remote;

                let remote_decision_note = if remote_decision.as_deref() == Some("refused") {
                    let origin_lbl = device_names
                        .get(run_origin)
                        .cloned()
                        .unwrap_or_else(|| short_dev_label(run_origin));
                    let by_lbl = remote_decision_by
                        .as_deref()
                        .map(|d| {
                            device_names
                                .get(d)
                                .cloned()
                                .unwrap_or_else(|| short_dev_label(d))
                        })
                        .unwrap_or_else(|| "remote device".into());
                    match status {
                        AgentCallStatus::Done => Some(format!(
                            "Executed on {origin_lbl} before remote refusal from {by_lbl} synced"
                        )),
                        AgentCallStatus::AwaitingApproval => {
                            Some(format!("Refusal requested from {by_lbl}…"))
                        }
                        _ => None,
                    }
                } else {
                    None
                };

                let rec = AgentToolCallRecord {
                    id: cid,
                    run_id: rid,
                    tool_use_id: r.get(3)?,
                    action_name,
                    input_fields,
                    input_json,
                    gate: if gate_s == "ask" {
                        ActionGate::AskApproval
                    } else {
                        ActionGate::AutoRun
                    },
                    status,
                    summary_label: r.get(8)?,
                    output_preview: output.map(|s| clip_chars(&s, 2000)),
                    writes,
                    allow_enabled,
                    remote_decision_note,
                };
                Ok((tid, rec))
            })?;
            for item in iter.flatten() {
                if let Some(tid) = item.0 {
                    calls_by_turn.entry(tid).or_default().push(item.1);
                }
            }
        }

        let mut last_asst_turn_for_run: HashMap<String, String> = HashMap::new();
        for t in &raw_turns {
            if t.role == "assistant"
                && let Some(ref rid) = t.run_id
            {
                last_asst_turn_for_run.insert(rid.clone(), t.id.clone());
            }
        }

        let mut turns = Vec::new();
        for t in &raw_turns {
            if t.role == "tool_results" {
                continue;
            }
            let blocks: Vec<Value> = serde_json::from_str(&t.content_json).unwrap_or_default();
            let mut text_parts = Vec::new();
            let mut thinking_parts = Vec::new();
            let mut server_searches = Vec::new();
            for b in &blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(txt) = b.get("text").and_then(Value::as_str)
                            && !txt.is_empty()
                        {
                            text_parts.push(txt.to_string());
                        }
                    }
                    Some("thinking") => {
                        if let Some(th) = b.get("thinking").and_then(Value::as_str)
                            && !th.trim().is_empty()
                        {
                            thinking_parts.push(th.trim().to_string());
                        }
                    }
                    Some("server_tool_use") => {
                        if let Some(q) = b
                            .get("input")
                            .and_then(|i| i.get("query"))
                            .and_then(Value::as_str)
                        {
                            server_searches.push(q.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let text = if text_parts.is_empty() {
                t.text_preview.clone()
            } else {
                text_parts.join("\n\n")
            };
            let thinking = if thinking_parts.is_empty() {
                None
            } else {
                Some(thinking_parts.join("\n\n"))
            };
            let contexts = if t.role == "user" {
                self.contexts_for_turn(&t.id)?
            } else {
                Vec::new()
            };
            let calls = calls_by_turn.remove(&t.id).unwrap_or_default();
            let (stop_reason, usage_label) = if t.role == "assistant"
                && let Some(ref rid) = t.run_id
                && last_asst_turn_for_run.get(rid) == Some(&t.id)
            {
                run_usage.get(rid).cloned().unwrap_or((None, None))
            } else {
                (None, None)
            };

            turns.push(AgentTurnRecord {
                id: t.id.clone(),
                run_id: t.run_id.clone(),
                seq: t.seq,
                role: t.role.clone(),
                text,
                thinking,
                server_searches,
                contexts,
                calls,
                stop_reason,
                usage_label,
                created_label: format_short_time(t.created_ms),
            });
        }

        let (
            active_run_id,
            mut active_status,
            active_stop_reason,
            mut active_error,
            active_run_is_remote,
            active_origin_device_name,
            remote_cancel_requested,
        ) = match latest_run {
            Some((rid, origin_dev, st, sr, err, cancel_hlc)) => {
                let is_remote = !origin_dev.is_empty() && origin_dev != local_device_id;
                let origin_name = if is_remote {
                    Some(
                        device_names
                            .get(&origin_dev)
                            .cloned()
                            .unwrap_or_else(|| short_dev_label(&origin_dev)),
                    )
                } else {
                    None
                };
                (
                    Some(rid),
                    st,
                    sr,
                    err,
                    is_remote,
                    origin_name,
                    cancel_hlc > 0,
                )
            }
            None => (None, AgentRunStatus::Done, None, None, false, None, false),
        };

        if defer_startup_sweep
            && !active_run_is_remote
            && let Some(ref rid) = active_run_id
            && !active_run_ids.contains(rid)
            && matches!(
                active_status,
                AgentRunStatus::Pending | AgentRunStatus::Streaming | AgentRunStatus::WaitingTools
            )
        {
            active_status = AgentRunStatus::Failed;
            if active_error.is_none() {
                active_error = Some("Interrupted (awaiting initial sync catch-up)".into());
            }
        }

        let last_preview = turns
            .iter()
            .rev()
            .find_map(|t| {
                let preview = collapse_preview(&t.text, 120);
                (!preview.is_empty()).then_some(preview)
            })
            .unwrap_or_default();

        let (panel_origin_slug, panel_origin_id): (Option<String>, Option<u64>) = self
            .conn
            .query_row(
                "SELECT panel_slug, panel_id FROM agent_panel_origins WHERE chat_id = ?1",
                params![&id],
                |r| {
                    Ok((
                        Some(r.get::<_, String>(0)?),
                        Some(r.get::<_, i64>(1)?.max(0) as u64),
                    ))
                },
            )
            .optional()?
            .unwrap_or((None, None));

        let summary = AgentChatSummary {
            id,
            title,
            model,
            status: active_status,
            last_preview,
            updated_ms,
            updated_label: format_short_time(updated_ms),
            turn_count: turns.len(),
            awaiting_approval: active_status == AgentRunStatus::WaitingApproval,
            last_error: active_error.clone(),
            sync_excluded,
            active_origin_label: if active_status.is_live() {
                active_origin_device_name.clone()
            } else {
                None
            },
            panel_origin_slug,
            panel_origin_id,
        };

        Ok(Some(AgentChatDetail {
            summary,
            active_run_id,
            active_status,
            active_stop_reason,
            active_error,
            turns,
            stream_tail: None,
            active_run_is_remote,
            active_origin_device_name,
            sync_excluded,
            remote_cancel_requested,
        }))
    }

    fn load_device_name_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(mut stmt) = self
            .conn
            .prepare("SELECT device_id, name FROM sync_devices")
            && let Ok(iter) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
        {
            for (id, name) in iter.flatten() {
                if !name.trim().is_empty() {
                    map.insert(id, name);
                }
            }
        }
        map
    }
}

// =============================================================================
// Schema Creation & Lossless `v2 -> v3` UUIDv7 Migration (`docs/SYNC_SPEC.md` §6.1)
// =============================================================================

fn ensure_v3_schema_on_conn(
    conn: &Connection,
    legacy_prefs_path: Option<&Path>,
) -> AgentDbResult<()> {
    let ver = superapp_storage::app_migration_version(conn, "agents")?;
    if ver >= AGENTS_SCHEMA_VERSION {
        return Ok(());
    }

    let has_legacy_agent_chats: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agent_chats'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .is_some();

    if ver == 0 && !has_legacy_agent_chats {
        create_fresh_v3_tables(conn)?;
        import_legacy_prefs_if_present(conn, legacy_prefs_path)?;
        superapp_storage::set_app_migration_version(conn, "agents", AGENTS_SCHEMA_VERSION)?;
        return Ok(());
    }

    if ver < 3 {
        // Lossless `v1/v2 -> v3` migration (`INTEGER AUTOINCREMENT -> UUIDv7 TEXT`).
        migrate_agents_v2_to_v3_on_conn(conn, legacy_prefs_path)?;
    }

    // `v3 -> v4`: add local-only `agent_panel_origins` table for custom panel `ai.ask()` provenance.
    ensure_v4_panel_origins_table(conn)?;
    superapp_storage::set_app_migration_version(conn, "agents", AGENTS_SCHEMA_VERSION)?;
    Ok(())
}

fn ensure_v4_panel_origins_table(conn: &Connection) -> AgentDbResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_panel_origins (
            chat_id           TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
            panel_id          INTEGER NOT NULL DEFAULT 0,
            panel_slug        TEXT NOT NULL DEFAULT '',
            panel_title       TEXT NOT NULL DEFAULT '',
            transient         INTEGER NOT NULL DEFAULT 0,
            from_user_gesture INTEGER NOT NULL DEFAULT 0,
            prompt_preview    TEXT NOT NULL DEFAULT '',
            created_ms        INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    Ok(())
}

fn create_fresh_v3_tables(conn: &Connection) -> AgentDbResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_chats (
            id         TEXT PRIMARY KEY,
            title      TEXT NOT NULL DEFAULT 'New Chat',
            model      TEXT NOT NULL DEFAULT 'claude-opus-5-5',
            created_ms INTEGER NOT NULL DEFAULT 0,
            updated_ms INTEGER NOT NULL DEFAULT 0,
            deleted_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_agent_chats_live_updated
            ON agent_chats(updated_ms DESC, id DESC) WHERE deleted_ms IS NULL;

        CREATE TABLE IF NOT EXISTS agent_runs (
            id                   TEXT PRIMARY KEY,
            chat_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
            origin_device_id     TEXT NOT NULL DEFAULT '',
            model                TEXT NOT NULL DEFAULT 'claude-opus-5-5',
            status               TEXT NOT NULL DEFAULT 'pending',
            stop_reason          TEXT,
            error                TEXT,
            input_tokens         INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens    INTEGER NOT NULL DEFAULT 0,
            cache_create_tokens  INTEGER NOT NULL DEFAULT 0,
            output_tokens        INTEGER NOT NULL DEFAULT 0,
            created_hlc          INTEGER NOT NULL DEFAULT 0,
            started_ms           INTEGER NOT NULL DEFAULT 0,
            ended_ms             INTEGER,
            cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,
            cancel_requested_by  TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_agent_runs_chat_hlc
            ON agent_runs(chat_id, created_hlc DESC, id DESC);

        CREATE TABLE IF NOT EXISTS agent_turns (
            id           TEXT PRIMARY KEY,
            chat_id      TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
            run_id       TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,
            seq          INTEGER NOT NULL DEFAULT 0,
            role         TEXT NOT NULL DEFAULT 'user',
            stop_reason  TEXT,
            text_preview TEXT NOT NULL DEFAULT '',
            content_json TEXT NOT NULL DEFAULT '[]',
            created_hlc  INTEGER NOT NULL DEFAULT 0,
            created_ms   INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_agent_turns_chat_run_seq
            ON agent_turns(chat_id, run_id, seq ASC, id ASC);

        CREATE TABLE IF NOT EXISTS agent_calls (
            id                  TEXT PRIMARY KEY,
            run_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_runs(id) ON DELETE CASCADE,
            turn_id             TEXT REFERENCES agent_turns(id) ON DELETE SET NULL,
            tool_use_id         TEXT NOT NULL DEFAULT '',
            action_name         TEXT NOT NULL DEFAULT '',
            wire_name           TEXT NOT NULL DEFAULT '',
            input_json          TEXT NOT NULL DEFAULT '{}',
            gate                TEXT NOT NULL DEFAULT 'auto',
            status              TEXT NOT NULL DEFAULT 'pending',
            summary_label       TEXT NOT NULL DEFAULT '',
            output_json         TEXT,
            media_refs_json     TEXT NOT NULL DEFAULT '[]',
            approval_meta_json  TEXT,
            created_ms          INTEGER NOT NULL DEFAULT 0,
            ended_ms            INTEGER,
            remote_decision     TEXT,
            remote_decision_hlc INTEGER NOT NULL DEFAULT 0,
            remote_decision_by  TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_agent_calls_run ON agent_calls(run_id, id ASC);

        CREATE TABLE IF NOT EXISTS agent_turn_contexts (
            id                TEXT PRIMARY KEY,
            turn_id           TEXT NOT NULL DEFAULT '' REFERENCES agent_turns(id) ON DELETE CASCADE,
            panel_kind        TEXT NOT NULL DEFAULT '',
            panel_arg         TEXT NOT NULL DEFAULT '',
            panel_title       TEXT NOT NULL DEFAULT '',
            about             TEXT NOT NULL DEFAULT '',
            rendered_markdown TEXT NOT NULL DEFAULT '',
            sql_queries_json  TEXT NOT NULL DEFAULT '[]',
            created_ms        INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_agent_turn_contexts_turn ON agent_turn_contexts(turn_id, id ASC);

        CREATE VIRTUAL TABLE IF NOT EXISTS agent_turns_fts USING fts5(
            chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview
        );
        INSERT INTO agent_turns_fts(agent_turns_fts, rank) VALUES('secure-delete', 1);

        CREATE TABLE IF NOT EXISTS agent_turns_fts_map (
            chat_id   TEXT NOT NULL,
            turn_id   TEXT NOT NULL,
            fts_rowid INTEGER NOT NULL,
            PRIMARY KEY (chat_id, turn_id)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS agent_chat_local_state (
            chat_id                    TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
            thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0,
            fts_dirty                  INTEGER NOT NULL DEFAULT 0,
            fts_gen                    INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
            chat_id       TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
            sync_excluded INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS agent_panel_origins (
            chat_id           TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
            panel_id          INTEGER NOT NULL DEFAULT 0,
            panel_slug        TEXT NOT NULL DEFAULT '',
            panel_title       TEXT NOT NULL DEFAULT '',
            transient         INTEGER NOT NULL DEFAULT 0,
            from_user_gesture INTEGER NOT NULL DEFAULT 0,
            prompt_preview    TEXT NOT NULL DEFAULT '',
            created_ms        INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    Ok(())
}

/// Exact lossless `v2 -> v3` UUIDv7 migration (`docs/SYNC_SPEC.md` §6.1).
/// Public so Layer-2/Layer-3 migration tests can run it directly on populated legacy v2 DBs.
pub fn migrate_agents_v2_to_v3_on_conn(
    conn: &Connection,
    legacy_prefs_path: Option<&Path>,
) -> AgentDbResult<()> {
    // Step 1: MUST disable foreign_keys BEFORE BEGIN IMMEDIATE (SQLite ignores it inside a txn!).
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let fk_state: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    if fk_state != 0 {
        let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
        return Err(AgentDbError::Message(
            "PRAGMA foreign_keys = OFF did not take effect before v2->v3 migration".into(),
        ));
    }

    let res = (|| -> AgentDbResult<()> {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        // Step 2: Idempotent re-check inside transaction.
        let ver = superapp_storage::app_migration_version(&tx, "agents")?;
        if ver >= 3 {
            ensure_v4_panel_origins_table(&tx)?;
            superapp_storage::set_app_migration_version(&tx, "agents", AGENTS_SCHEMA_VERSION)?;
            tx.commit()?;
            return Ok(());
        }

        init_sync_schema(&tx, "", "")?;
        let this_device_id = load_sync_self(&tx)?.device_id;

        // Ensure v1 -> v2 `approval_meta_json` column exists on legacy `agent_calls` if migrating from v1.
        let has_approval_meta = {
            let mut stmt = tx.prepare("PRAGMA table_info('agent_calls')")?;
            stmt.query_map([], |r| r.get::<_, String>(1))?
                .flatten()
                .any(|c| c == "approval_meta_json")
        };

        // Step 3: Create all `*_v3` tables referencing canonical names!
        tx.execute_batch(
            "CREATE TABLE agent_chats_v3 (
                id         TEXT PRIMARY KEY,
                title      TEXT NOT NULL DEFAULT 'New Chat',
                model      TEXT NOT NULL DEFAULT 'claude-opus-5-5',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
            );
            CREATE TABLE agent_runs_v3 (
                id                   TEXT PRIMARY KEY,
                chat_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
                origin_device_id     TEXT NOT NULL DEFAULT '',
                model                TEXT NOT NULL DEFAULT 'claude-opus-5-5',
                status               TEXT NOT NULL DEFAULT 'pending',
                stop_reason          TEXT,
                error                TEXT,
                input_tokens         INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens    INTEGER NOT NULL DEFAULT 0,
                cache_create_tokens  INTEGER NOT NULL DEFAULT 0,
                output_tokens        INTEGER NOT NULL DEFAULT 0,
                created_hlc          INTEGER NOT NULL DEFAULT 0,
                started_ms           INTEGER NOT NULL DEFAULT 0,
                ended_ms             INTEGER,
                cancel_requested_hlc INTEGER NOT NULL DEFAULT 0,
                cancel_requested_by  TEXT
            );
            CREATE TABLE agent_turns_v3 (
                id           TEXT PRIMARY KEY,
                chat_id      TEXT NOT NULL DEFAULT '' REFERENCES agent_chats(id) ON DELETE CASCADE,
                run_id       TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,
                seq          INTEGER NOT NULL DEFAULT 0,
                role         TEXT NOT NULL DEFAULT 'user',
                stop_reason  TEXT,
                text_preview TEXT NOT NULL DEFAULT '',
                content_json TEXT NOT NULL DEFAULT '[]',
                created_hlc  INTEGER NOT NULL DEFAULT 0,
                created_ms   INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE agent_calls_v3 (
                id                  TEXT PRIMARY KEY,
                run_id              TEXT NOT NULL DEFAULT '' REFERENCES agent_runs(id) ON DELETE CASCADE,
                turn_id             TEXT REFERENCES agent_turns(id) ON DELETE SET NULL,
                tool_use_id         TEXT NOT NULL DEFAULT '',
                action_name         TEXT NOT NULL DEFAULT '',
                wire_name           TEXT NOT NULL DEFAULT '',
                input_json          TEXT NOT NULL DEFAULT '{}',
                gate                TEXT NOT NULL DEFAULT 'auto',
                status              TEXT NOT NULL DEFAULT 'pending',
                summary_label       TEXT NOT NULL DEFAULT '',
                output_json         TEXT,
                media_refs_json     TEXT NOT NULL DEFAULT '[]',
                approval_meta_json  TEXT,
                created_ms          INTEGER NOT NULL DEFAULT 0,
                ended_ms            INTEGER,
                remote_decision     TEXT,
                remote_decision_hlc INTEGER NOT NULL DEFAULT 0,
                remote_decision_by  TEXT
            );
            CREATE TABLE agent_turn_contexts_v3 (
                id                TEXT PRIMARY KEY,
                turn_id           TEXT NOT NULL DEFAULT '' REFERENCES agent_turns(id) ON DELETE CASCADE,
                panel_kind        TEXT NOT NULL DEFAULT '',
                panel_arg         TEXT NOT NULL DEFAULT '',
                panel_title       TEXT NOT NULL DEFAULT '',
                about             TEXT NOT NULL DEFAULT '',
                rendered_markdown TEXT NOT NULL DEFAULT '',
                sql_queries_json  TEXT NOT NULL DEFAULT '[]',
                created_ms        INTEGER NOT NULL DEFAULT 0
            );",
        )?;

        // Step 4-6: Migrate each table in `id ASC` order with monotonic UUIDv7s & HLCs!
        let mut chat_map: HashMap<i64, String> = HashMap::new();
        let mut chat_titles: HashMap<String, String> = HashMap::new();
        let mut chat_uuid_gen = MonotonicUuidV7Gen::new();
        let legacy_chats: Vec<(i64, String, String, i64, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT id, title, model, created_ms, updated_ms FROM agent_chats ORDER BY id ASC",
            )?;
            stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for (old_id, title, model, created_ms, updated_ms) in &legacy_chats {
            let new_id = chat_uuid_gen.next_for_ms(*created_ms)?;
            tx.execute(
                "INSERT INTO agent_chats_v3 (id, title, model, created_ms, updated_ms, deleted_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                params![&new_id, title, model, created_ms, updated_ms],
            )?;
            chat_map.insert(*old_id, new_id.clone());
            chat_titles.insert(new_id, title.clone());
        }

        let mut run_map: HashMap<i64, String> = HashMap::new();
        let mut run_uuid_gen = MonotonicUuidV7Gen::new();
        let mut hlc_state = 0i64;
        struct LegacyRun {
            id: i64,
            chat_id: i64,
            model: String,
            status: String,
            stop_reason: Option<String>,
            error: Option<String>,
            input_tokens: i64,
            cache_read_tokens: i64,
            cache_create_tokens: i64,
            output_tokens: i64,
            started_ms: i64,
            ended_ms: Option<i64>,
        }
        let legacy_runs: Vec<LegacyRun> = {
            let mut stmt = tx.prepare(
                "SELECT id, chat_id, model, status, stop_reason, error,
                        input_tokens, cache_read_tokens, cache_create_tokens, output_tokens,
                        started_ms, ended_ms
                 FROM agent_runs ORDER BY id ASC",
            )?;
            stmt.query_map([], |r| {
                Ok(LegacyRun {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    model: r.get(2)?,
                    status: r.get(3)?,
                    stop_reason: r.get(4)?,
                    error: r.get(5)?,
                    input_tokens: r.get(6)?,
                    cache_read_tokens: r.get(7)?,
                    cache_create_tokens: r.get(8)?,
                    output_tokens: r.get(9)?,
                    started_ms: r.get(10)?,
                    ended_ms: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for r in &legacy_runs {
            let new_chat_id = chat_map.get(&r.chat_id).ok_or_else(|| {
                AgentDbError::Message(format!(
                    "v2->v3 migration: unmapped agent_runs.chat_id {}",
                    r.chat_id
                ))
            })?;
            let new_id = run_uuid_gen.next_for_ms(r.started_ms)?;
            hlc_state = next_hlc(hlc_state, r.started_ms)?;
            tx.execute(
                "INSERT INTO agent_runs_v3 (
                    id, chat_id, origin_device_id, model, status, stop_reason, error,
                    input_tokens, cache_read_tokens, cache_create_tokens, output_tokens,
                    created_hlc, started_ms, ended_ms, cancel_requested_hlc, cancel_requested_by
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, NULL)",
                params![
                    &new_id,
                    new_chat_id,
                    &this_device_id,
                    &r.model,
                    &r.status,
                    &r.stop_reason,
                    &r.error,
                    r.input_tokens,
                    r.cache_read_tokens,
                    r.cache_create_tokens,
                    r.output_tokens,
                    hlc_state,
                    r.started_ms,
                    r.ended_ms,
                ],
            )?;
            run_map.insert(r.id, new_id);
        }

        let mut turn_map: HashMap<i64, String> = HashMap::new();
        let mut turn_uuid_gen = MonotonicUuidV7Gen::new();
        let mut per_run_seq_counter: HashMap<(String, String), i64> = HashMap::new();
        let mut migrated_fts_turns: Vec<(String, String, String)> = Vec::new();
        struct LegacyTurn {
            id: i64,
            chat_id: i64,
            run_id: Option<i64>,
            role: String,
            text_preview: String,
            content_json: String,
            created_ms: i64,
        }
        let legacy_turns: Vec<LegacyTurn> = {
            let mut stmt = tx.prepare(
                "SELECT id, chat_id, run_id, role, text_preview, content_json, created_ms
                 FROM agent_turns ORDER BY seq ASC, id ASC",
            )?;
            stmt.query_map([], |r| {
                Ok(LegacyTurn {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    run_id: r.get(2)?,
                    role: r.get(3)?,
                    text_preview: r.get(4)?,
                    content_json: r.get(5)?,
                    created_ms: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for t in &legacy_turns {
            let new_chat_id = chat_map.get(&t.chat_id).ok_or_else(|| {
                AgentDbError::Message(format!(
                    "v2->v3 migration: unmapped agent_turns.chat_id {}",
                    t.chat_id
                ))
            })?;
            let new_run_id: Option<&String> = match t.run_id {
                Some(old_rid) => Some(run_map.get(&old_rid).ok_or_else(|| {
                    AgentDbError::Message(format!(
                        "v2->v3 migration: unmapped agent_turns.run_id {old_rid}"
                    ))
                })?),
                None => None,
            };
            let seq_key = (
                new_chat_id.clone(),
                new_run_id.cloned().unwrap_or_default(),
            );
            let seq_entry = per_run_seq_counter.entry(seq_key).or_insert(0);
            *seq_entry += 1;
            let new_seq = *seq_entry;

            let new_id = turn_uuid_gen.next_for_ms(t.created_ms)?;
            hlc_state = next_hlc(hlc_state, t.created_ms)?;
            tx.execute(
                "INSERT INTO agent_turns_v3 (
                    id, chat_id, run_id, seq, role, stop_reason, text_preview, content_json, created_hlc, created_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9)",
                params![
                    &new_id,
                    new_chat_id,
                    new_run_id.map(String::as_str),
                    new_seq,
                    &t.role,
                    &t.text_preview,
                    &t.content_json,
                    hlc_state,
                    t.created_ms,
                ],
            )?;
            if matches!(t.role.as_str(), "user" | "assistant") && !t.text_preview.trim().is_empty() {
                migrated_fts_turns.push((
                    new_chat_id.clone(),
                    new_id.clone(),
                    t.text_preview.clone(),
                ));
            }
            turn_map.insert(t.id, new_id);
        }

        let mut call_uuid_gen = MonotonicUuidV7Gen::new();
        struct LegacyCall {
            run_id: i64,
            turn_id: Option<i64>,
            tool_use_id: String,
            action_name: String,
            wire_name: String,
            input_json: String,
            gate: String,
            status: String,
            summary_label: String,
            output_json: Option<String>,
            media_refs_json: String,
            approval_meta_json: Option<String>,
            created_ms: i64,
            ended_ms: Option<i64>,
        }
        let legacy_calls: Vec<LegacyCall> = {
            let sql = if has_approval_meta {
                "SELECT run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                        gate, status, summary_label, output_json, media_refs_json,
                        approval_meta_json, created_ms, ended_ms
                 FROM agent_calls ORDER BY id ASC"
            } else {
                "SELECT run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                        gate, status, summary_label, output_json, media_refs_json,
                        NULL, created_ms, ended_ms
                 FROM agent_calls ORDER BY id ASC"
            };
            let mut stmt = tx.prepare(sql)?;
            stmt.query_map([], |r| {
                Ok(LegacyCall {
                    run_id: r.get(0)?,
                    turn_id: r.get(1)?,
                    tool_use_id: r.get(2)?,
                    action_name: r.get(3)?,
                    wire_name: r.get(4)?,
                    input_json: r.get(5)?,
                    gate: r.get(6)?,
                    status: r.get(7)?,
                    summary_label: r.get(8)?,
                    output_json: r.get(9)?,
                    media_refs_json: r.get(10)?,
                    approval_meta_json: r.get(11)?,
                    created_ms: r.get(12)?,
                    ended_ms: r.get(13)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for c in &legacy_calls {
            let new_run_id = run_map.get(&c.run_id).ok_or_else(|| {
                AgentDbError::Message(format!(
                    "v2->v3 migration: unmapped agent_calls.run_id {}",
                    c.run_id
                ))
            })?;
            let new_turn_id = match c.turn_id {
                Some(old_tid) => Some(turn_map.get(&old_tid).ok_or_else(|| {
                    AgentDbError::Message(format!(
                        "v2->v3 migration: unmapped agent_calls.turn_id {old_tid}"
                    ))
                })?),
                None => None,
            };
            let new_id = call_uuid_gen.next_for_ms(c.created_ms)?;
            tx.execute(
                "INSERT INTO agent_calls_v3 (
                    id, run_id, turn_id, tool_use_id, action_name, wire_name,
                    input_json, gate, status, summary_label, output_json, media_refs_json,
                    approval_meta_json, created_ms, ended_ms,
                    remote_decision, remote_decision_hlc, remote_decision_by
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, NULL, 0, NULL)",
                params![
                    &new_id,
                    new_run_id,
                    new_turn_id.map(String::as_str),
                    &c.tool_use_id,
                    &c.action_name,
                    &c.wire_name,
                    &c.input_json,
                    &c.gate,
                    &c.status,
                    &c.summary_label,
                    &c.output_json,
                    &c.media_refs_json,
                    &c.approval_meta_json,
                    c.created_ms,
                    c.ended_ms,
                ],
            )?;
        }

        let mut ctx_uuid_gen = MonotonicUuidV7Gen::new();
        struct LegacyCtx {
            turn_id: i64,
            panel_kind: String,
            panel_arg: String,
            panel_title: String,
            about: String,
            rendered_markdown: String,
            sql_queries_json: String,
            created_ms: i64,
        }
        let legacy_ctxs: Vec<LegacyCtx> = {
            let mut stmt = tx.prepare(
                "SELECT turn_id, panel_kind, panel_arg, panel_title, about,
                        rendered_markdown, sql_queries_json, created_ms
                 FROM agent_turn_contexts ORDER BY id ASC",
            )?;
            stmt.query_map([], |r| {
                Ok(LegacyCtx {
                    turn_id: r.get(0)?,
                    panel_kind: r.get(1)?,
                    panel_arg: r.get(2)?,
                    panel_title: r.get(3)?,
                    about: r.get(4)?,
                    rendered_markdown: r.get(5)?,
                    sql_queries_json: r.get(6)?,
                    created_ms: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for ctx in &legacy_ctxs {
            let new_turn_id = turn_map.get(&ctx.turn_id).ok_or_else(|| {
                AgentDbError::Message(format!(
                    "v2->v3 migration: unmapped agent_turn_contexts.turn_id {}",
                    ctx.turn_id
                ))
            })?;
            let new_id = ctx_uuid_gen.next_for_ms(ctx.created_ms)?;
            // Rewrite `agent.session` `chat:<old_int>` panel args -> `chat:<new_uuid>`!
            let rewritten_arg = if ctx.panel_kind == "agent.session"
                && let Some(old_int) = ctx
                    .panel_arg
                    .strip_prefix("chat:")
                    .and_then(|s| s.parse::<i64>().ok())
                && let Some(mapped_uuid) = chat_map.get(&old_int)
            {
                format!("chat:{mapped_uuid}")
            } else {
                ctx.panel_arg.clone()
            };
            tx.execute(
                "INSERT INTO agent_turn_contexts_v3 (
                    id, turn_id, panel_kind, panel_arg, panel_title, about,
                    rendered_markdown, sql_queries_json, created_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    &new_id,
                    new_turn_id,
                    &ctx.panel_kind,
                    &rewritten_arg,
                    &ctx.panel_title,
                    &ctx.about,
                    &ctx.rendered_markdown,
                    &ctx.sql_queries_json,
                    ctx.created_ms,
                ],
            )?;
        }

        // Step 7: Assert exact row-count parity BEFORE dropping any legacy table!
        for (tbl, expected) in [
            ("agent_chats_v3", legacy_chats.len()),
            ("agent_runs_v3", legacy_runs.len()),
            ("agent_turns_v3", legacy_turns.len()),
            ("agent_calls_v3", legacy_calls.len()),
            ("agent_turn_contexts_v3", legacy_ctxs.len()),
        ] {
            let actual: i64 =
                tx.query_row(&format!("SELECT COUNT(*) FROM {tbl}"), [], |r| r.get(0))?;
            if actual as usize != expected {
                return Err(AgentDbError::Message(format!(
                    "v2->v3 migration row-count mismatch on {tbl}: expected {expected}, got {actual}"
                )));
            }
        }

        // Step 8: Drop old tables strictly children-first (NEVER rename old tables away!).
        tx.execute_batch(
            "DROP TABLE IF EXISTS agent_turns_fts;
             DROP TABLE IF EXISTS agent_turn_contexts;
             DROP TABLE IF EXISTS agent_calls;
             DROP TABLE IF EXISTS agent_turns;
             DROP TABLE IF EXISTS agent_runs;
             DROP TABLE IF EXISTS agent_chats;",
        )?;

        // Step 9: Rename `*_v3` -> canonical names, recreate indexes, FTS5 (`secure-delete`),
        // map & local state tables, and populate FTS cleanly!
        tx.execute_batch(
            "ALTER TABLE agent_chats_v3 RENAME TO agent_chats;
             ALTER TABLE agent_runs_v3 RENAME TO agent_runs;
             ALTER TABLE agent_turns_v3 RENAME TO agent_turns;
             ALTER TABLE agent_calls_v3 RENAME TO agent_calls;
             ALTER TABLE agent_turn_contexts_v3 RENAME TO agent_turn_contexts;

             CREATE INDEX IF NOT EXISTS idx_agent_chats_live_updated
                ON agent_chats(updated_ms DESC, id DESC) WHERE deleted_ms IS NULL;
             CREATE INDEX IF NOT EXISTS idx_agent_runs_chat_hlc
                ON agent_runs(chat_id, created_hlc DESC, id DESC);
             CREATE INDEX IF NOT EXISTS idx_agent_turns_chat_run_seq
                ON agent_turns(chat_id, run_id, seq ASC, id ASC);
             CREATE INDEX IF NOT EXISTS idx_agent_calls_run
                ON agent_calls(run_id, id ASC);
             CREATE INDEX IF NOT EXISTS idx_agent_turn_contexts_turn
                ON agent_turn_contexts(turn_id, id ASC);

             CREATE VIRTUAL TABLE agent_turns_fts USING fts5(
                chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview
             );
             INSERT INTO agent_turns_fts(agent_turns_fts, rank) VALUES('secure-delete', 1);

             CREATE TABLE IF NOT EXISTS agent_turns_fts_map (
                chat_id   TEXT NOT NULL,
                turn_id   TEXT NOT NULL,
                fts_rowid INTEGER NOT NULL,
                PRIMARY KEY (chat_id, turn_id)
             ) WITHOUT ROWID;

             CREATE TABLE IF NOT EXISTS agent_chat_local_state (
                chat_id                    TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
                thinking_invalid_up_to_hlc INTEGER NOT NULL DEFAULT 0,
                fts_dirty                  INTEGER NOT NULL DEFAULT 0,
                fts_gen                    INTEGER NOT NULL DEFAULT 0
             );

             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id       TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );

             CREATE TABLE IF NOT EXISTS agent_panel_origins (
                chat_id           TEXT PRIMARY KEY REFERENCES agent_chats(id) ON DELETE CASCADE,
                panel_id          INTEGER NOT NULL DEFAULT 0,
                panel_slug        TEXT NOT NULL DEFAULT '',
                panel_title       TEXT NOT NULL DEFAULT '',
                transient         INTEGER NOT NULL DEFAULT 0,
                from_user_gesture INTEGER NOT NULL DEFAULT 0,
                prompt_preview    TEXT NOT NULL DEFAULT '',
                created_ms        INTEGER NOT NULL DEFAULT 0
             );",
        )?;

        for (cid, title) in &chat_titles {
            insert_fts_entry(&tx, cid, "", title, "")?;
        }
        for (cid, tid, preview) in &migrated_fts_turns {
            let title = chat_titles.get(cid).map(String::as_str).unwrap_or("");
            insert_fts_entry(&tx, cid, tid, title, preview)?;
        }

        // Advance `sync_self.last_hlc` to at least our migrated max HLC.
        if hlc_state > 0 {
            tx.execute(
                "UPDATE sync_self SET last_hlc = MAX(last_hlc, ?1) WHERE id = 1",
                params![hlc_state],
            )?;
        }

        // Import legacy `agent_prefs.json` `default_model` into `app_prefs`.
        import_legacy_prefs_if_present(&tx, legacy_prefs_path)?;

        // Step 10: Verify 0 foreign key violations across the entire migrated database!
        let fk_violations: usize = {
            let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
            stmt.query_map([], |_| Ok(()))?.count()
        };
        if fk_violations > 0 {
            return Err(AgentDbError::Message(format!(
                "v2->v3 migration detected {fk_violations} foreign_key_check violation(s)"
            )));
        }

        superapp_storage::set_app_migration_version(&tx, "agents", AGENTS_SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    })();

    // Step 11: ALWAYS re-enable foreign_keys after commit or rollback!
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

fn import_legacy_prefs_if_present(
    conn: &Connection,
    legacy_prefs_path: Option<&Path>,
) -> AgentDbResult<()> {
    let Some(path) = legacy_prefs_path else {
        return Ok(());
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(model) = val
        .get("default_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let existing: Option<String> = conn
        .query_row(
            "SELECT value_json FROM app_prefs WHERE key = ?1",
            params![APP_PREF_DEFAULT_MODEL],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_none() {
        let now = Utc::now().timestamp_millis();
        let val_json = serde_json::to_string(model)?;
        let hlc = hlc_pack(now.max(1), 0).unwrap_or(1 << 16);
        let dev = load_sync_self(conn)?.device_id;
        conn.execute(
            "INSERT INTO app_prefs (key, value_json, updated_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO NOTHING",
            params![APP_PREF_DEFAULT_MODEL, &val_json, now],
        )?;
        conn.execute(
            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin)
             VALUES ('app_prefs', ?1, 'value_json', ?2, ?3)
             ON CONFLICT(tbl, row_id, col) DO NOTHING",
            params![APP_PREF_DEFAULT_MODEL, hlc, &dev],
        )?;
        conn.execute(
            "INSERT INTO sync_col_hlc (tbl, row_id, col, hlc, writer_origin)
             VALUES ('app_prefs', ?1, 'updated_ms', ?2, ?3)
             ON CONFLICT(tbl, row_id, col) DO NOTHING",
            params![APP_PREF_DEFAULT_MODEL, hlc, &dev],
        )?;
    }
    Ok(())
}

// =============================================================================
// Internal Helpers
// =============================================================================

fn next_per_run_seq(
    conn: &Connection,
    chat_id: &str,
    run_id: Option<&str>,
) -> AgentDbResult<i64> {
    let max_seq: i64 = match run_id {
        Some(rid) => conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM agent_turns WHERE chat_id = ?1 AND run_id = ?2",
                params![chat_id, rid],
                |r| r.get(0),
            )
            .unwrap_or(0),
        None => conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM agent_turns WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .unwrap_or(0),
    };
    Ok(max_seq + 1)
}

/// Stamps a causally monotone `agent_turns.created_hlc` strictly greater than BOTH
/// `thinking_invalid_up_to_hlc` and any existing turn HLC in `chat_id` (§5.3 / §6.5).
fn issue_turn_hlc(stx: &mut SyncTx<'_>, chat_id: &str) -> AgentDbResult<i64> {
    let watermark: i64 = stx
        .conn()
        .query_row(
            "SELECT thinking_invalid_up_to_hlc FROM agent_chat_local_state WHERE chat_id = ?1",
            params![chat_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let max_turn_hlc: i64 = stx
        .conn()
        .query_row(
            "SELECT COALESCE(MAX(created_hlc), 0) FROM agent_turns WHERE chat_id = ?1",
            params![chat_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let base = stx.issue_hlc()?;
    Ok(causal_next_hlc(base, &[watermark, max_turn_hlc])?)
}

fn insert_fts_entry(
    conn: &Connection,
    chat_id: &str,
    turn_id: &str,
    title: &str,
    text_preview: &str,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview)
         VALUES (?1, ?2, ?3, ?4)",
        params![chat_id, turn_id, title, text_preview],
    )?;
    let fts_rowid = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO agent_turns_fts_map (chat_id, turn_id, fts_rowid)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(chat_id, turn_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
        params![chat_id, turn_id, fts_rowid],
    )?;
    Ok(())
}

pub fn derive_chat_title(first_message: &str) -> String {
    first_message
        .split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])
        .map(|l| collapse_preview(l, 60))
        .find(|l| !l.is_empty())
        .unwrap_or_else(|| "New Chat".to_string())
}

fn short_dev_label(dev_id: &str) -> String {
    let short: String = dev_id.chars().take(8).collect();
    format!("Device {short}")
}

fn format_usage_line(input: i64, cache_read: i64, output: i64) -> String {
    let fmt_k = |n: i64| -> String {
        if n >= 1000 {
            format!("{:.1}k", n as f64 / 1000.0)
        } else {
            n.to_string()
        }
    };
    let total_in = input + cache_read;
    if cache_read > 0 {
        format!(
            "{} in ({} cached) · {} out",
            fmt_k(total_in),
            fmt_k(cache_read),
            fmt_k(output)
        )
    } else {
        format!("{} in · {} out", fmt_k(total_in), fmt_k(output))
    }
}

fn format_short_time(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let dt: DateTime<Local> = Local
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Local::now);
    let now = Local::now();
    if dt.date_naive() == now.date_naive() {
        dt.format("%H:%M").to_string()
    } else {
        dt.format("%b %d").to_string()
    }
}

fn extract_input_fields(input_json: &str) -> Vec<(String, String)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(input_json) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| {
            let v = match &map[k] {
                Value::String(s) => clip_chars(s, 220),
                other => clip_chars(&other.to_string(), 220),
            };
            (k.clone(), v)
        })
        .collect()
}

fn collapse_preview(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;

    for ch in s.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count == max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }

    if truncated {
        if let Some((last_idx, _)) = out.char_indices().last() {
            out.truncate(last_idx);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
    }
    out
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn clip_utf8_with_marker(s: &str, max_bytes: usize, marker: &str) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let content_budget = max_bytes.saturating_sub(marker.len());
    let mut end = content_budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{marker}", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_sqlite_schema_matches_declarative_registry_100_percent() {
        let db = AgentDb::open_in_memory().unwrap();
        let reg = superapp_core::default_registry();
        if let Err(errs) = superapp_storage::verify_schema_parity(db.conn(), reg, "agents") {
            panic!(
                "Agents SQLite v3 schema drifted from declarative AGENTS_TABLES in crates/core/src/registry.rs:\n{}",
                errs.join("\n")
            );
        }
        if let Err(errs) = superapp_storage::verify_schema_parity(db.conn(), reg, "sync") {
            panic!("Sync schema parity failed:\n{}", errs.join("\n"));
        }
    }

    #[test]
    fn lossless_v2_to_v3_migration_preserves_counts_order_fks_and_panel_args() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let prefs_path = dir.path().join("agent_prefs.json");
        std::fs::write(&prefs_path, r#"{"default_model":"claude-sonnet-5-5"}"#).unwrap();

        // Build a populated legacy v2 database with same-millisecond rows & chat:<int> context pills!
        {
            let conn = superapp_storage::open_rw(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE agent_chats (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL DEFAULT 'New Chat',
                    model TEXT NOT NULL DEFAULT 'claude-opus-5-5',
                    created_ms INTEGER NOT NULL,
                    updated_ms INTEGER NOT NULL
                 );
                 CREATE TABLE agent_runs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chat_id INTEGER NOT NULL REFERENCES agent_chats(id) ON DELETE CASCADE,
                    model TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending',
                    stop_reason TEXT,
                    error TEXT,
                    input_tokens INTEGER NOT NULL DEFAULT 0,
                    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                    cache_create_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0,
                    started_ms INTEGER NOT NULL,
                    ended_ms INTEGER
                 );
                 CREATE TABLE agent_turns (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chat_id INTEGER NOT NULL REFERENCES agent_chats(id) ON DELETE CASCADE,
                    run_id INTEGER REFERENCES agent_runs(id) ON DELETE SET NULL,
                    seq INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    text_preview TEXT NOT NULL DEFAULT '',
                    content_json TEXT NOT NULL DEFAULT '[]',
                    created_ms INTEGER NOT NULL
                 );
                 CREATE TABLE agent_calls (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    run_id INTEGER NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
                    turn_id INTEGER REFERENCES agent_turns(id) ON DELETE SET NULL,
                    tool_use_id TEXT NOT NULL,
                    action_name TEXT NOT NULL,
                    wire_name TEXT NOT NULL,
                    input_json TEXT NOT NULL DEFAULT '{}',
                    gate TEXT NOT NULL DEFAULT 'auto',
                    status TEXT NOT NULL DEFAULT 'pending',
                    summary_label TEXT NOT NULL DEFAULT '',
                    output_json TEXT,
                    media_refs_json TEXT NOT NULL DEFAULT '[]',
                    approval_meta_json TEXT,
                    created_ms INTEGER NOT NULL,
                    ended_ms INTEGER
                 );
                 CREATE TABLE agent_turn_contexts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    turn_id INTEGER NOT NULL REFERENCES agent_turns(id) ON DELETE CASCADE,
                    panel_kind TEXT NOT NULL,
                    panel_arg TEXT NOT NULL,
                    panel_title TEXT NOT NULL,
                    about TEXT NOT NULL DEFAULT '',
                    rendered_markdown TEXT NOT NULL,
                    sql_queries_json TEXT NOT NULL DEFAULT '[]',
                    created_ms INTEGER NOT NULL
                 );
                 CREATE VIRTUAL TABLE agent_turns_fts USING fts5(chat_id UNINDEXED, turn_id UNINDEXED, title, text_preview);

                 INSERT INTO agent_chats (id, title, model, created_ms, updated_ms) VALUES
                    (1, 'Alpha Chat', 'claude-opus-5-5', 1700000000000, 1700000000000),
                    (2, 'Beta Chat', 'claude-sonnet-5-5', 1700000000000, 1700000000001);
                 INSERT INTO agent_runs (id, chat_id, model, status, started_ms) VALUES
                    (10, 1, 'claude-opus-5-5', 'done', 1700000000000),
                    (11, 2, 'claude-sonnet-5-5', 'done', 1700000000000);
                 INSERT INTO agent_turns (id, chat_id, run_id, seq, role, text_preview, content_json, created_ms) VALUES
                    (100, 1, 10, 1, 'user', 'First alpha question', '[{\"type\":\"text\",\"text\":\"First alpha question\"}]', 1700000000000),
                    (101, 1, 10, 2, 'assistant', 'Alpha answer', '[{\"type\":\"text\",\"text\":\"Alpha answer\"}]', 1700000000000),
                    (102, 2, 11, 1, 'user', 'Reference alpha chat', '[{\"type\":\"text\",\"text\":\"Reference alpha chat\"}]', 1700000000000);
                 INSERT INTO agent_calls (id, run_id, turn_id, tool_use_id, action_name, wire_name, status, created_ms) VALUES
                    (200, 10, 101, 'tu_1', 'sql.query', 'sql__query', 'done', 1700000000000),
                    (201, 10, 101, 'tu_2', 'mail.archive', 'mail__archive', 'done', 1700000000000);
                 INSERT INTO agent_turn_contexts (id, turn_id, panel_kind, panel_arg, panel_title, rendered_markdown, created_ms) VALUES
                    (300, 102, 'agent.session', 'chat:1', 'Alpha Chat', '<panel>alpha</panel>', 1700000000000);",
            )
            .unwrap();
            superapp_storage::set_app_migration_version(&conn, "agents", 2).unwrap();
        }

        // Run startup barrier migration!
        migrate_agents_schema_at_startup(&db_path, dir.path()).unwrap();
        // Idempotent second call must be a clean no-op!
        migrate_agents_schema_at_startup(&db_path, dir.path()).unwrap();

        let db = AgentDb::open(&db_path).unwrap();
        let reg = default_registry();
        superapp_storage::verify_schema_parity(db.conn(), reg, "agents").unwrap();

        // Check SQLite integrity & FKs.
        let integrity: String = db
            .conn()
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");

        // Verify legacy agent_prefs.json was imported into app_prefs.
        assert_eq!(
            db.get_synced_default_model().as_deref(),
            Some("claude-sonnet-5-5")
        );

        // Verify all 2 chats migrated with strictly monotonic UUIDv7s preserving order.
        let mut stmt = db
            .conn()
            .prepare("SELECT id, title FROM agent_chats ORDER BY id ASC")
            .unwrap();
        let chats: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(chats.len(), 2);
        assert_eq!(chats[0].1, "Alpha Chat");
        assert_eq!(chats[1].1, "Beta Chat");
        assert!(chats[0].0 < chats[1].0, "same-ms chats must preserve UUIDv7 order");

        // Verify `agent_turn_contexts.panel_arg` `chat:1` was rewritten to `chat:<alpha_uuid>`!
        let rewritten_arg: String = db
            .conn()
            .query_row("SELECT panel_arg FROM agent_turn_contexts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rewritten_arg, format!("chat:{}", chats[0].0));

        // Verify same-ms call order preserved (`tu_1` before `tu_2`).
        let run_ids = db.run_ids_for_chat(&chats[0].0).unwrap();
        let calls = db.calls_for_run(&run_ids[0]).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].tool_use_id, "tu_1");
        assert_eq!(calls[1].tool_use_id, "tu_2");

        // Verify FTS search works immediately post-migration!
        let first_hits = db.search_chats_fts("First", 10).unwrap();
        assert_eq!(first_hits, vec![chats[0].0.clone()]);
        let alpha_hits = db.search_chats_fts("Alpha", 10).unwrap();
        assert_eq!(alpha_hits.len(), 2);
    }

    #[test]
    fn crash_sweep_is_origin_scoped_and_preserves_waiting_approval() {
        let db = AgentDb::open_in_memory().unwrap();
        let dev = db.local_device_id().unwrap();
        let c1 = db.create_chat("Streaming chat", DEFAULT_AGENT_MODEL).unwrap();
        let r1 = db.create_run(&c1, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(&r1, AgentRunStatus::Streaming, None, None, false)
            .unwrap();

        let c2 = db.create_chat("Approval chat", DEFAULT_AGENT_MODEL).unwrap();
        let r2 = db.create_run(&c2, DEFAULT_AGENT_MODEL).unwrap();
        let call2 = db
            .insert_call(
                &c2,
                &r2,
                None,
                "tu-await",
                "mail.send_draft",
                "mail__send_draft",
                r#"{"draft_id":"d1"}"#,
                ActionGate::AskApproval,
                "Send draft",
            )
            .unwrap();
        db.update_call(
            &c2,
            &call2,
            AgentCallStatus::AwaitingApproval,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        db.update_run_status(&r2, AgentRunStatus::WaitingApproval, None, None, false)
            .unwrap();

        let c3 = db
            .create_chat("Orphan approval chat", DEFAULT_AGENT_MODEL)
            .unwrap();
        let r3 = db.create_run(&c3, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(&r3, AgentRunStatus::WaitingApproval, None, None, false)
            .unwrap();

        // Remote-owned streaming run MUST NEVER be swept by this device!
        let c4 = db.create_chat("Remote run chat", DEFAULT_AGENT_MODEL).unwrap();
        let r4 = db.create_run(&c4, DEFAULT_AGENT_MODEL).unwrap();
        db.conn()
            .execute(
                "UPDATE agent_runs SET origin_device_id = 'ffffffffffffffffffffffffffffffff', status = 'streaming' WHERE id = ?1",
                params![&r4],
            )
            .unwrap();

        let swept = db.sweep_interrupted_runs(&dev, &HashSet::new()).unwrap();
        assert_eq!(swept, 2);

        assert_eq!(
            db.load_chat_detail(&c1).unwrap().unwrap().active_status,
            AgentRunStatus::Failed
        );
        assert_eq!(
            db.load_chat_detail(&c2).unwrap().unwrap().active_status,
            AgentRunStatus::WaitingApproval
        );
        assert_eq!(
            db.load_chat_detail(&c3).unwrap().unwrap().active_status,
            AgentRunStatus::Failed
        );
        assert_eq!(
            db.load_chat_detail(&c4).unwrap().unwrap().active_status,
            AgentRunStatus::Streaming,
            "remote-owned live run must NOT be swept by non-origin device"
        );
    }

    #[test]
    fn soft_delete_and_resumable_fts_projector_hide_and_restore_cleanly() {
        let db = AgentDb::open_in_memory().unwrap();
        let cid = db.create_chat("Quarterly Invoice", DEFAULT_AGENT_MODEL).unwrap();
        let rid = db.create_run(&cid, DEFAULT_AGENT_MODEL).unwrap();
        db.insert_user_turn_with_contexts(&cid, Some(&rid), "Find invoice 420 EUR", &[])
            .unwrap();

        assert_eq!(db.search_chats_fts("invoice", 10).unwrap(), vec![cid.clone()]);

        // Soft delete hides from FTS search IMMEDIATELY (0 ms) via JOIN before projector runs!
        db.delete_chats(std::slice::from_ref(&cid)).unwrap();
        assert!(db.search_chats_fts("invoice", 10).unwrap().is_empty());

        // Background projector drains map entries in bounded chunks and scrubs FTS rows!
        while db.project_dirty_fts_chunk(1).unwrap() {}
        let map_left: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM agent_turns_fts_map WHERE chat_id = ?1",
                params![&cid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(map_left, 0);

        // Resurrection rebuilds FTS cleanly!
        db.restore_chat(&cid).unwrap();
        while db.project_dirty_fts_chunk(1).unwrap() {}
        assert_eq!(db.search_chats_fts("invoice", 10).unwrap(), vec![cid]);
    }

    #[test]
    fn multiline_previews_and_titles_collapse_to_single_line() {
        let db = AgentDb::open_in_memory().unwrap();
        let chat_id = db
            .create_chat("\r\n\t  Translate DHL email\u{2028}second line", DEFAULT_AGENT_MODEL)
            .unwrap();
        let run_id = db.create_run(&chat_id, DEFAULT_AGENT_MODEL).unwrap();
        let reply = "Here's the DHL email in English:\n\n---\n\n**Subject:** Your parcel arrives tomorrow\r\nTracking: 12345";
        db.insert_turn_raw(
            &chat_id,
            Some(&run_id),
            "assistant",
            None,
            reply,
            &[serde_json::json!({ "type": "text", "text": reply })],
        )
        .unwrap();
        // A trailing whitespace/newline-only turn must NOT shadow the real preview!
        db.insert_turn_raw(
            &chat_id,
            Some(&run_id),
            "assistant",
            None,
            "\n\n  \t \r\n",
            &[serde_json::json!({ "type": "text", "text": "\n\n  \t \r\n" })],
        )
        .unwrap();

        let expected = "Here's the DHL email in English: --- **Subject:** Your parcel arrives tomorrow Tracking: 12345";
        let hydrated = db
            .hydrate(
                std::slice::from_ref(&chat_id),
                true,
                "env".into(),
                DEFAULT_AGENT_MODEL.into(),
                None,
                false,
                &HashSet::new(),
            )
            .unwrap();
        let summary = &hydrated.chats[0];
        assert_eq!(summary.title, "Translate DHL email");
        assert_eq!(summary.last_preview, expected);
        assert!(!summary.last_preview.contains('\n'));
        assert!(!summary.last_preview.contains('\r'));

        let detail = db.load_chat_detail(&chat_id).unwrap().unwrap();
        assert_eq!(detail.summary.last_preview, expected);

        // Truncation with ellipsis never leaves a trailing space or splits UTF-8 boundaries.
        assert_eq!(collapse_preview("abcd ef", 6), "abcd…");
        assert_eq!(collapse_preview("abcde   \n\t", 5), "abcde");
        assert_eq!(collapse_preview("Привет\n\nмир!", 9), "Привет м…");
        assert_eq!(derive_chat_title("\x07\n\n  Hello\tworld\rnext"), "Hello world");
    }
}
