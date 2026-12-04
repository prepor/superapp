//! SQLite persistence for the Agents app inside unified `superapp.db` (`agent_chats`,
//! `agent_runs`, `agent_turns`, `agent_calls`, `agent_turn_contexts`, `agent_turns_fts`).

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use superapp_core::{
    ActionGate, AgentCallStatus, AgentChatDetail, AgentChatSummary, AgentHydration,
    AgentRunStatus, AgentToolCallRecord, AgentTurnRecord, DEFAULT_AGENT_MODEL, FrozenContextPill,
    PanelKey, SqlQuery, default_registry, mail_draft_fingerprint,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentDbError {
    #[error("storage error: {0}")]
    Storage(#[from] superapp_storage::StorageError),
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type AgentDbResult<T> = Result<T, AgentDbError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredMediaRef {
    pub path: String,
    pub mime_type: String,
    pub filename: String,
    /// `"image"` or `"document"`
    pub block_kind: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApprovalMeta {
    pub fields: Vec<(String, String)>,
    pub draft_fingerprint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct StoredCallRow {
    pub id: i64,
    pub run_id: i64,
    pub turn_id: Option<i64>,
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
}

#[derive(Clone, Debug)]
pub struct StoredTurnRow {
    pub id: i64,
    pub chat_id: i64,
    pub run_id: Option<i64>,
    pub seq: i64,
    pub role: String,
    pub text_preview: String,
    pub content_json: String,
    pub created_ms: i64,
}

pub struct AgentDb {
    conn: Connection,
}

impl AgentDb {
    pub fn open(path: &Path) -> AgentDbResult<Self> {
        let conn = superapp_storage::open_rw(path)?;
        let db = Self { conn };
        db.init_schema()?;
        // Ensure custom_panels tables exist on unified superapp.db before approval previews read them.
        let _ = superapp_custom_panels::CustomPanelsDb::open(path);
        Ok(db)
    }

    pub fn open_in_memory() -> AgentDbResult<Self> {
        let conn = superapp_storage::open_in_memory()?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn init_schema(&self) -> AgentDbResult<()> {
        let ver = superapp_storage::app_migration_version(&self.conn, "agents")?;
        if ver < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS agent_chats (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL DEFAULT 'New Chat',
                    model TEXT NOT NULL DEFAULT 'claude-opus-5-5',
                    created_ms INTEGER NOT NULL,
                    updated_ms INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_agent_chats_updated ON agent_chats(updated_ms DESC, id DESC);

                CREATE TABLE IF NOT EXISTS agent_runs (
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
                CREATE INDEX IF NOT EXISTS idx_agent_runs_chat ON agent_runs(chat_id, id DESC);

                CREATE TABLE IF NOT EXISTS agent_turns (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chat_id INTEGER NOT NULL REFERENCES agent_chats(id) ON DELETE CASCADE,
                    run_id INTEGER REFERENCES agent_runs(id) ON DELETE SET NULL,
                    seq INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    text_preview TEXT NOT NULL DEFAULT '',
                    content_json TEXT NOT NULL DEFAULT '[]',
                    created_ms INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_agent_turns_chat_seq ON agent_turns(chat_id, seq ASC, id ASC);

                CREATE TABLE IF NOT EXISTS agent_calls (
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
                CREATE INDEX IF NOT EXISTS idx_agent_calls_run ON agent_calls(run_id, id ASC);

                CREATE TABLE IF NOT EXISTS agent_turn_contexts (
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
                CREATE INDEX IF NOT EXISTS idx_agent_turn_contexts_turn ON agent_turn_contexts(turn_id, id ASC);

                CREATE VIRTUAL TABLE IF NOT EXISTS agent_turns_fts USING fts5(
                    chat_id UNINDEXED,
                    turn_id UNINDEXED,
                    title,
                    text_preview
                );",
            )?;
            superapp_storage::set_app_migration_version(&self.conn, "agents", 2)?;
        } else if ver < 2 {
            let mut has_col = false;
            if let Ok(mut stmt) = self.conn.prepare("PRAGMA table_info(agent_calls)") {
                let iter = stmt.query_map([], |r| r.get::<_, String>(1));
                if let Ok(rows) = iter {
                    for name in rows.flatten() {
                        if name == "approval_meta_json" {
                            has_col = true;
                        }
                    }
                }
            }
            if !has_col {
                self.conn
                    .execute("ALTER TABLE agent_calls ADD COLUMN approval_meta_json TEXT", [])?;
            }
            // Backfill approval preview metadata for any legacy v1 calls still awaiting approval.
            let pending_legacy: Vec<(i64, String, String)> = {
                let mut stmt = self.conn.prepare(
                    "SELECT id, action_name, input_json FROM agent_calls
                     WHERE status = 'awaiting_approval' AND approval_meta_json IS NULL",
                )?;
                stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };
            for (cid, act, inp) in pending_legacy {
                let meta = self.build_approval_meta(&act, &inp);
                let _ = self.set_call_approval_meta(cid, &meta);
            }
            superapp_storage::set_app_migration_version(&self.conn, "agents", 2)?;
        }
        Ok(())
    }

    /// Crash-recovery sweep run once at startup:
    /// - Any run stuck in `streaming`, `pending`, or `waiting_tools` from a previous dead process
    ///   becomes `failed: Interrupted when app closed`.
    /// - Any `waiting_approval` run that has ZERO calls still in `awaiting_approval` (e.g. crashed
    ///   mid-approval resolution) is ALSO settled to `failed` so chats never wedge permanently!
    /// - Genuine `waiting_approval` runs with an `awaiting_approval` call stay resumable!
    pub fn sweep_interrupted_runs(&self) -> AgentDbResult<usize> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
            "UPDATE agent_calls
             SET status = 'cancelled', output_json = COALESCE(output_json, '{\"error\":\"Interrupted when app closed\"}'), ended_ms = COALESCE(ended_ms, ?1)
             WHERE status IN ('running', 'pending')
               AND run_id IN (
                   SELECT r.id FROM agent_runs r
                   WHERE r.status IN ('streaming', 'pending', 'waiting_tools')
                      OR (r.status = 'waiting_approval'
                          AND NOT EXISTS (
                              SELECT 1 FROM agent_calls c
                              WHERE c.run_id = r.id AND c.status = 'awaiting_approval'
                          ))
               )",
            params![now],
        )?;
        let count = self.conn.execute(
            "UPDATE agent_runs
             SET status = 'failed',
                 error = COALESCE(error, 'Interrupted when app closed'),
                 ended_ms = COALESCE(ended_ms, ?1)
             WHERE status IN ('streaming', 'pending', 'waiting_tools')
                OR (status = 'waiting_approval'
                    AND NOT EXISTS (
                        SELECT 1 FROM agent_calls c
                        WHERE c.run_id = agent_runs.id AND c.status = 'awaiting_approval'
                    ))",
            params![now],
        )?;
        Ok(count)
    }

    pub fn create_chat(&self, title: &str, model: &str) -> AgentDbResult<i64> {
        let now = Utc::now().timestamp_millis();
        let clean_title = derive_chat_title(title);
        let model = if model.trim().is_empty() {
            DEFAULT_AGENT_MODEL
        } else {
            model.trim()
        };
        self.conn.execute(
            "INSERT INTO agent_chats (title, model, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?3)",
            params![clean_title, model, now],
        )?;
        let id = self.conn.last_insert_rowid();
        let _ = self.conn.execute(
            "INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview) VALUES (?1, 0, ?2, '')",
            params![id, clean_title],
        );
        Ok(id)
    }

    pub fn get_chat_model(&self, chat_id: i64) -> AgentDbResult<Option<String>> {
        let model = self
            .conn
            .query_row(
                "SELECT model FROM agent_chats WHERE id = ?1",
                params![chat_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(model)
    }

    pub fn set_chat_model(&self, chat_id: i64, model: &str) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
            "UPDATE agent_chats SET model = ?2, updated_ms = ?3 WHERE id = ?1",
            params![chat_id, model, now],
        )?;
        Ok(())
    }

    pub fn delete_chats(&self, chat_ids: &[i64]) -> AgentDbResult<()> {
        for &cid in chat_ids {
            self.conn.execute("DELETE FROM agent_turns_fts WHERE chat_id = ?1", params![cid])?;
            self.conn.execute("DELETE FROM agent_chats WHERE id = ?1", params![cid])?;
        }
        Ok(())
    }

    pub fn chat_exists(&self, chat_id: i64) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM agent_chats WHERE id = ?1",
                params![chat_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn run_ids_for_chat(&self, chat_id: i64) -> AgentDbResult<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM agent_runs WHERE chat_id = ?1 ORDER BY id DESC")?;
        let rows = stmt
            .query_map(params![chat_id], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_run_status(&self, run_id: i64) -> AgentDbResult<Option<AgentRunStatus>> {
        self.conn
            .query_row(
                "SELECT status FROM agent_runs WHERE id = ?1",
                params![run_id],
                |r| Ok(AgentRunStatus::from_db(&r.get::<_, String>(0)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Atomically claims an `awaiting_approval` call for Allow (`running`) or Refuse (`refused`)
    /// AND transitions the parent `waiting_approval` run to `waiting_tools` in a single IMMEDIATE
    /// transaction — preventing both double-click races and crash gaps leaving a stuck run.
    pub fn claim_approval_resolution(
        &self,
        run_id: i64,
        call_id: i64,
        allow: bool,
    ) -> AgentDbResult<bool> {
        let now = Utc::now().timestamp_millis();
        let (new_status, output, ended) = if allow {
            ("running", None, false)
        } else {
            ("refused", Some("Refused by user"), true)
        };
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let n = tx.execute(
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
        if n == 1 {
            let _ = tx.execute(
                "UPDATE agent_runs
                 SET status = 'waiting_tools'
                 WHERE id = ?1 AND status = 'waiting_approval'",
                params![run_id],
            );
        }
        tx.commit()?;
        Ok(n == 1)
    }

    pub fn set_call_approval_meta(&self, call_id: i64, meta: &ApprovalMeta) -> AgentDbResult<()> {
        let json = serde_json::to_string(meta)?;
        self.conn.execute(
            "UPDATE agent_calls SET approval_meta_json = ?2 WHERE id = ?1",
            params![call_id, json],
        )?;
        Ok(())
    }

    pub fn get_call(&self, call_id: i64) -> AgentDbResult<Option<StoredCallRow>> {
        self.conn
            .query_row(
                "SELECT id, run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                        gate, status, summary_label, output_json, media_refs_json, approval_meta_json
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
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Resolves human-readable approval preview fields (and a TOCTOU content fingerprint for
    /// `mail.send_draft`) directly from unified `superapp.db` so the user never approves opaque IDs.
    pub fn build_approval_meta(&self, action_name: &str, input_json: &str) -> ApprovalMeta {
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
                            // Hash stable attachment identity (`id:filename:size`) rather than
                            // volatile `local_path` which transitions `None -> Some(path)` when a
                            // forwarded attachment finishes downloading asynchronously.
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
                    fields.push(("More".into(), format!("+{} additional thread(s)", ids.len() - shown)));
                }
                ApprovalMeta {
                    fields,
                    draft_fingerprint: None,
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
            _ => ApprovalMeta {
                fields: extract_input_fields(input_json),
                draft_fingerprint: None,
            },
        }
    }

    pub fn next_seq(&self, chat_id: i64) -> AgentDbResult<i64> {
        let max_seq: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM agent_turns WHERE chat_id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        Ok(max_seq + 1)
    }

    pub fn create_run(&self, chat_id: i64, model: &str) -> AgentDbResult<i64> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
            "INSERT INTO agent_runs (chat_id, model, status, started_ms)
             VALUES (?1, ?2, 'pending', ?3)",
            params![chat_id, model, now],
        )?;
        let rid = self.conn.last_insert_rowid();
        self.conn.execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        Ok(rid)
    }

    pub fn update_run_status(
        &self,
        run_id: i64,
        status: AgentRunStatus,
        stop_reason: Option<&str>,
        error: Option<&str>,
        ended: bool,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        self.conn.execute(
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
        let _ = self.conn.execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = (SELECT chat_id FROM agent_runs WHERE id = ?1)",
            params![run_id, now],
        );
        Ok(())
    }

    pub fn add_run_usage(
        &self,
        run_id: i64,
        input_tokens: i64,
        cache_read_tokens: i64,
        cache_create_tokens: i64,
        output_tokens: i64,
    ) -> AgentDbResult<()> {
        self.conn.execute(
            "UPDATE agent_runs
             SET input_tokens = input_tokens + ?2,
                 cache_read_tokens = cache_read_tokens + ?3,
                 cache_create_tokens = cache_create_tokens + ?4,
                 output_tokens = output_tokens + ?5
             WHERE id = ?1",
            params![
                run_id,
                input_tokens,
                cache_read_tokens,
                cache_create_tokens,
                output_tokens
            ],
        )?;
        Ok(())
    }

    pub fn insert_user_turn_with_contexts(
        &self,
        chat_id: i64,
        run_id: Option<i64>,
        user_text: &str,
        contexts: &[FrozenContextPill],
    ) -> AgentDbResult<i64> {
        let now = Utc::now().timestamp_millis();
        let seq = self.next_seq(chat_id)?;
        let content_blocks = vec![serde_json::json!({ "type": "text", "text": user_text })];
        let content_json = serde_json::to_string(&content_blocks)?;

        self.conn.execute(
            "INSERT INTO agent_turns (chat_id, run_id, seq, role, text_preview, content_json, created_ms)
             VALUES (?1, ?2, ?3, 'user', ?4, ?5, ?6)",
            params![chat_id, run_id, seq, user_text, content_json, now],
        )?;
        let turn_id = self.conn.last_insert_rowid();

        for ctx in contexts {
            let queries_json = serde_json::to_string(&ctx.sql_queries)?;
            self.conn.execute(
                "INSERT INTO agent_turn_contexts
                 (turn_id, panel_kind, panel_arg, panel_title, about, rendered_markdown, sql_queries_json, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    turn_id,
                    ctx.key.kind,
                    ctx.key.arg,
                    ctx.title,
                    ctx.about,
                    ctx.rendered_markdown,
                    queries_json,
                    now
                ],
            )?;
        }

        let _ = self.conn.execute(
            "INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview) VALUES (?1, ?2, '', ?3)",
            params![chat_id, turn_id, user_text],
        );
        self.conn.execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        Ok(turn_id)
    }

    pub fn insert_turn_raw(
        &self,
        chat_id: i64,
        run_id: Option<i64>,
        role: &str,
        text_preview: &str,
        content_blocks: &[Value],
    ) -> AgentDbResult<i64> {
        let now = Utc::now().timestamp_millis();
        let seq = self.next_seq(chat_id)?;
        let content_json = serde_json::to_string(content_blocks)?;
        self.conn.execute(
            "INSERT INTO agent_turns (chat_id, run_id, seq, role, text_preview, content_json, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![chat_id, run_id, seq, role, text_preview, content_json, now],
        )?;
        let turn_id = self.conn.last_insert_rowid();
        if !text_preview.trim().is_empty() && role != "tool_results" {
            let _ = self.conn.execute(
                "INSERT INTO agent_turns_fts (chat_id, turn_id, title, text_preview) VALUES (?1, ?2, '', ?3)",
                params![chat_id, turn_id, text_preview],
            );
        }
        self.conn.execute(
            "UPDATE agent_chats SET updated_ms = ?2 WHERE id = ?1",
            params![chat_id, now],
        )?;
        Ok(turn_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_call(
        &self,
        run_id: i64,
        turn_id: Option<i64>,
        tool_use_id: &str,
        action_name: &str,
        wire_name: &str,
        input_json: &str,
        gate: ActionGate,
        summary_label: &str,
    ) -> AgentDbResult<i64> {
        let now = Utc::now().timestamp_millis();
        let gate_s = match gate {
            ActionGate::AutoRun => "auto",
            ActionGate::AskApproval => "ask",
        };
        self.conn.execute(
            "INSERT INTO agent_calls
             (run_id, turn_id, tool_use_id, action_name, wire_name, input_json, gate, status, summary_label, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
            params![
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
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_call_gate(&self, call_id: i64, gate: ActionGate) -> AgentDbResult<()> {
        let gate_s = match gate {
            ActionGate::AutoRun => "auto",
            ActionGate::AskApproval => "ask",
        };
        self.conn.execute(
            "UPDATE agent_calls SET gate = ?2 WHERE id = ?1",
            params![call_id, gate_s],
        )?;
        Ok(())
    }

    pub fn update_call(
        &self,
        call_id: i64,
        status: AgentCallStatus,
        output_json: Option<&str>,
        summary_label: Option<&str>,
        media_refs: Option<&[StoredMediaRef]>,
        ended: bool,
    ) -> AgentDbResult<()> {
        let now = Utc::now().timestamp_millis();
        let media_json = media_refs
            .map(serde_json::to_string)
            .transpose()?;
        self.conn.execute(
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
                output_json,
                summary_label,
                media_json,
                if ended { 1i64 } else { 0i64 },
                now
            ],
        )?;
        Ok(())
    }

    pub fn calls_for_run(&self, run_id: i64) -> AgentDbResult<Vec<StoredCallRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, turn_id, tool_use_id, action_name, wire_name, input_json,
                    gate, status, summary_label, output_json, media_refs_json, approval_meta_json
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
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn turns_for_chat(&self, chat_id: i64) -> AgentDbResult<Vec<StoredTurnRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, chat_id, run_id, seq, role, text_preview, content_json, created_ms
             FROM agent_turns
             WHERE chat_id = ?1
             ORDER BY seq ASC, id ASC",
        )?;
        let rows = stmt
            .query_map(params![chat_id], |r| {
                Ok(StoredTurnRow {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    run_id: r.get(2)?,
                    seq: r.get(3)?,
                    role: r.get(4)?,
                    text_preview: r.get(5)?,
                    content_json: r.get(6)?,
                    created_ms: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn contexts_for_turn(&self, turn_id: i64) -> AgentDbResult<Vec<FrozenContextPill>> {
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

    /// Settles any trailing assistant `tool_use` turn that has no matching `tool_results` turn
    /// (e.g. after Stop or crash mid-tool-round) so Anthropic's wire contract (every `tool_use`
    /// MUST be followed by a `tool_result` with the same `tool_use_id`) is never violated!
    pub fn settle_open_tool_turns(&self, chat_id: i64) -> AgentDbResult<bool> {
        let turns = self.turns_for_chat(chat_id)?;
        let Some(last) = turns.last() else {
            return Ok(false);
        };
        if last.role != "assistant" {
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
        if let Some(rid) = last.run_id {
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
                            call.id,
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

        self.insert_turn_raw(chat_id, last.run_id, "tool_results", "", &result_blocks)?;
        Ok(true)
    }

    pub fn hydrate(
        &self,
        open_chat_ids: &[i64],
        api_key_configured: bool,
        api_key_source: String,
        default_model: String,
        settings_status: Option<String>,
    ) -> AgentDbResult<AgentHydration> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.title, c.model, c.updated_ms,
                    COALESCE((SELECT r.status FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.id DESC LIMIT 1), 'done'),
                    (SELECT r.error FROM agent_runs r WHERE r.chat_id = c.id ORDER BY r.id DESC LIMIT 1),
                    COALESCE((SELECT t.text_preview FROM agent_turns t WHERE t.chat_id = c.id AND t.role IN ('user','assistant') AND TRIM(t.text_preview, char(9, 10, 13, 32)) != '' ORDER BY t.seq DESC, t.id DESC LIMIT 1), ''),
                    (SELECT COUNT(*) FROM agent_turns t WHERE t.chat_id = c.id AND t.role IN ('user','assistant'))
             FROM agent_chats c
             ORDER BY c.updated_ms DESC, c.id DESC",
        )?;

        let chats: Vec<AgentChatSummary> = stmt
            .query_map([], |r| {
                let status_s: String = r.get(4)?;
                let status = AgentRunStatus::from_db(&status_s);
                let updated_ms: i64 = r.get(3)?;
                Ok(AgentChatSummary {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    model: r.get(2)?,
                    status,
                    last_preview: collapse_preview(&r.get::<_, String>(6)?, 120),
                    updated_ms,
                    updated_label: format_short_time(updated_ms),
                    turn_count: r.get::<_, i64>(7)?.max(0) as usize,
                    awaiting_approval: status == AgentRunStatus::WaitingApproval,
                    last_error: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut chat_details = Vec::new();
        for &cid in open_chat_ids {
            if let Some(detail) = self.load_chat_detail(cid)? {
                chat_details.push(detail);
            }
        }

        Ok(AgentHydration {
            chats,
            chat_details,
            api_key_configured,
            api_key_source,
            default_model,
            settings_status,
        })
    }

    pub fn load_chat_detail(&self, chat_id: i64) -> AgentDbResult<Option<AgentChatDetail>> {
        let Some((id, title, model, updated_ms)) = self
            .conn
            .query_row(
                "SELECT id, title, model, updated_ms FROM agent_chats WHERE id = ?1",
                params![chat_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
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
                "SELECT id, status, stop_reason, error, input_tokens, cache_read_tokens, cache_create_tokens, output_tokens
                 FROM agent_runs WHERE chat_id = ?1 ORDER BY id DESC LIMIT 1",
                params![chat_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        AgentRunStatus::from_db(&r.get::<_, String>(1)?),
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()?;

        let mut run_usage: HashMap<i64, (Option<String>, Option<String>)> = HashMap::new();
        {
            let mut rstmt = self.conn.prepare(
                "SELECT id, stop_reason, input_tokens, cache_read_tokens, output_tokens
                 FROM agent_runs WHERE chat_id = ?1",
            )?;
            let iter = rstmt.query_map(params![chat_id], |r| {
                let rid: i64 = r.get(0)?;
                let sr: Option<String> = r.get(1)?;
                let inp: i64 = r.get(2)?;
                let cread: i64 = r.get(3)?;
                let outp: i64 = r.get(4)?;
                let usage = if inp + cread + outp > 0 {
                    Some(format_usage_line(inp, cread, outp))
                } else {
                    None
                };
                Ok((rid, sr, usage))
            })?;
            for item in iter.flatten() {
                run_usage.insert(item.0, (item.1, item.2));
            }
        }

        let raw_turns = self.turns_for_chat(chat_id)?;
        let mut calls_by_turn: HashMap<i64, Vec<AgentToolCallRecord>> = HashMap::new();
        {
            let mut cstmt = self.conn.prepare(
                "SELECT c.id, c.run_id, c.turn_id, c.tool_use_id, c.action_name, c.input_json,
                        c.gate, c.status, c.summary_label, c.output_json, c.approval_meta_json
                 FROM agent_calls c
                 JOIN agent_runs r ON r.id = c.run_id
                 WHERE r.chat_id = ?1
                 ORDER BY c.id ASC",
            )?;
            let reg = default_registry();
            let iter = cstmt.query_map(params![chat_id], |r| {
                let action_name: String = r.get(4)?;
                let input_json: String = r.get(5)?;
                let gate_s: String = r.get(6)?;
                let status_s: String = r.get(7)?;
                let output: Option<String> = r.get(9)?;
                let approval_meta_json: Option<String> = r.get(10)?;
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
                let rec = AgentToolCallRecord {
                    id: r.get(0)?,
                    run_id: r.get(1)?,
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
                };
                Ok((r.get::<_, Option<i64>>(2)?, rec))
            })?;
            for item in iter.flatten() {
                if let Some(tid) = item.0 {
                    calls_by_turn.entry(tid).or_default().push(item.1);
                }
            }
        }

        // Identify the last assistant turn of each run so we only display usage once per run.
        let mut last_asst_turn_for_run: HashMap<i64, i64> = HashMap::new();
        for t in &raw_turns {
            if t.role == "assistant"
                && let Some(rid) = t.run_id
            {
                last_asst_turn_for_run.insert(rid, t.id);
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
                self.contexts_for_turn(t.id)?
            } else {
                Vec::new()
            };
            let calls = calls_by_turn.remove(&t.id).unwrap_or_default();
            let (stop_reason, usage_label) = if t.role == "assistant"
                && let Some(rid) = t.run_id
                && last_asst_turn_for_run.get(&rid) == Some(&t.id)
            {
                run_usage.get(&rid).cloned().unwrap_or((None, None))
            } else {
                (None, None)
            };

            turns.push(AgentTurnRecord {
                id: t.id,
                run_id: t.run_id,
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

        let (active_run_id, active_status, active_stop_reason, active_error) = match latest_run {
            Some((rid, st, sr, err, _, _, _, _)) => (Some(rid), st, sr, err),
            None => (None, AgentRunStatus::Done, None, None),
        };
        let last_preview = turns
            .iter()
            .rev()
            .find_map(|t| {
                let preview = collapse_preview(&t.text, 120);
                (!preview.is_empty()).then_some(preview)
            })
            .unwrap_or_default();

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
        };

        Ok(Some(AgentChatDetail {
            summary,
            active_run_id,
            active_status,
            active_stop_reason,
            active_error,
            turns,
            stream_tail: None,
        }))
    }
}

pub fn derive_chat_title(first_message: &str) -> String {
    first_message
        .split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])
        .map(|l| collapse_preview(l, 60))
        .find(|l| !l.is_empty())
        .unwrap_or_else(|| "New Chat".to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_sqlite_schema_matches_declarative_registry_100_percent() {
        let db = AgentDb::open_in_memory().unwrap();
        let reg = superapp_core::default_registry();
        if let Err(errs) = superapp_storage::verify_schema_parity(db.conn(), reg, "agents") {
            panic!(
                "Agents SQLite schema drifted from declarative AGENTS_TABLES in crates/core/src/registry.rs:\n{}",
                errs.join("\n")
            );
        }
    }

    #[test]
    fn crash_sweep_marks_streaming_failed_but_preserves_waiting_approval() {
        let db = AgentDb::open_in_memory().unwrap();
        let c1 = db.create_chat("Streaming chat", DEFAULT_AGENT_MODEL).unwrap();
        let r1 = db.create_run(c1, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(r1, AgentRunStatus::Streaming, None, None, false)
            .unwrap();

        let c2 = db.create_chat("Approval chat", DEFAULT_AGENT_MODEL).unwrap();
        let r2 = db.create_run(c2, DEFAULT_AGENT_MODEL).unwrap();
        db.insert_call(
            r2,
            None,
            "tu-await",
            "mail.send_draft",
            "mail__send_draft",
            r#"{"draft_id":"d1"}"#,
            ActionGate::AskApproval,
            "Send draft",
        )
        .unwrap();
        db.update_call(1, AgentCallStatus::AwaitingApproval, None, None, None, false)
            .unwrap();
        db.update_run_status(r2, AgentRunStatus::WaitingApproval, None, None, false)
            .unwrap();

        // A waiting_approval run with ZERO awaiting_approval calls (e.g. crashed mid-claim) MUST be swept!
        let c3 = db.create_chat("Orphan approval chat", DEFAULT_AGENT_MODEL).unwrap();
        let r3 = db.create_run(c3, DEFAULT_AGENT_MODEL).unwrap();
        db.update_run_status(r3, AgentRunStatus::WaitingApproval, None, None, false)
            .unwrap();

        let swept = db.sweep_interrupted_runs().unwrap();
        assert_eq!(swept, 2);

        let d1 = db.load_chat_detail(c1).unwrap().unwrap();
        assert_eq!(d1.active_status, AgentRunStatus::Failed);
        assert!(d1.active_error.as_deref().unwrap().contains("Interrupted"));

        let d2 = db.load_chat_detail(c2).unwrap().unwrap();
        assert_eq!(d2.active_status, AgentRunStatus::WaitingApproval);

        let d3 = db.load_chat_detail(c3).unwrap().unwrap();
        assert_eq!(d3.active_status, AgentRunStatus::Failed);
    }

    #[test]
    fn multiline_previews_and_titles_collapse_to_single_line() {
        let db = AgentDb::open_in_memory().unwrap();
        let chat_id = db
            .create_chat("\r\n\t  Translate DHL email\u{2028}second line", DEFAULT_AGENT_MODEL)
            .unwrap();
        let run_id = db.create_run(chat_id, DEFAULT_AGENT_MODEL).unwrap();
        let reply = "Here's the DHL email in English:\n\n---\n\n**Subject:** Your parcel arrives tomorrow\r\nTracking: 12345";
        db.insert_turn_raw(
            chat_id,
            Some(run_id),
            "assistant",
            reply,
            &[serde_json::json!({ "type": "text", "text": reply })],
        )
        .unwrap();
        // A trailing whitespace/newline-only turn must NOT shadow the real preview!
        db.insert_turn_raw(
            chat_id,
            Some(run_id),
            "assistant",
            "\n\n  \t \r\n",
            &[serde_json::json!({ "type": "text", "text": "\n\n  \t \r\n" })],
        )
        .unwrap();

        let expected = "Here's the DHL email in English: --- **Subject:** Your parcel arrives tomorrow Tracking: 12345";
        let hydrated = db
            .hydrate(&[chat_id], true, "env".into(), DEFAULT_AGENT_MODEL.into(), None)
            .unwrap();
        let summary = &hydrated.chats[0];
        assert_eq!(summary.title, "Translate DHL email");
        assert_eq!(summary.last_preview, expected);
        assert!(!summary.last_preview.contains('\n'));
        assert!(!summary.last_preview.contains('\r'));

        let detail = db.load_chat_detail(chat_id).unwrap().unwrap();
        assert_eq!(detail.summary.last_preview, expected);

        // Truncation with ellipsis never leaves a trailing space or splits UTF-8 boundaries.
        assert_eq!(collapse_preview("abcd ef", 6), "abcd…");
        assert_eq!(collapse_preview("abcde   \n\t", 5), "abcde");
        assert_eq!(collapse_preview("Привет\n\nмир!", 9), "Привет м…");
        assert_eq!(derive_chat_title("\x07\n\n  Hello\tworld\rnext"), "Hello world");
    }
}
