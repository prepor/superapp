//! Unified `superapp.db` SQLite persistence for Agent-Authored Custom Panels:
//! - `custom_panels` (metadata, ES2023 `code_js`, capabilities, version, enabled, `last_error`)
//! - `custom_panel_revisions` (immutable last-20 revision history per slug)
//! - `custom_panel_kv` (per-panel scoped JSON key-value store, 64 KiB/key, 4 MiB/slug)

use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use superapp_core::{
    CustomPanelCapability, CustomPanelDetail, CustomPanelRevision, CustomPanelSummary,
    CustomPanelsHydration, validate_custom_panel_slug,
};
use superapp_storage::{app_migration_version, open_rw, set_app_migration_version};

pub const CUSTOM_PANELS_APP_ID: &str = "custom_panels";
pub const CUSTOM_PANELS_SCHEMA_VERSION: i64 = 1;
const MAX_REVISIONS_PER_SLUG: usize = 20;
const MAX_KV_VALUE_BYTES: usize = 64 * 1024;
const MAX_KV_TOTAL_BYTES_PER_SLUG: usize = 4 * 1024 * 1024;
const MAX_CODE_JS_BYTES: usize = 512 * 1024;

pub struct CreateCustomPanelInput {
    pub slug: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub kind_label: String,
    pub default_width: u8,
    pub launcher_visible: bool,
    pub capabilities: Vec<CustomPanelCapability>,
    pub code_js: String,
    pub note: String,
}

pub struct UpdateCustomPanelInput {
    pub slug: String,
    pub expected_version: Option<i64>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub kind_label: Option<String>,
    pub default_width: Option<u8>,
    pub launcher_visible: Option<bool>,
    pub capabilities: Option<Vec<CustomPanelCapability>>,
    pub code_js: Option<String>,
    pub note: String,
}

pub struct CustomPanelsDb {
    conn: Connection,
}

impl CustomPanelsDb {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        let conn = open_rw(db_path).map_err(|e| format!("open superapp.db: {e}"))?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn from_connection(conn: Connection) -> Result<Self, String> {
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    fn migrate(&self) -> Result<(), String> {
        let ver = app_migration_version(&self.conn, CUSTOM_PANELS_APP_ID)
            .map_err(|e| format!("read custom_panels migration version: {e}"))?;
        if ver < 1 {
            self.conn
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS custom_panels (
                        slug TEXT PRIMARY KEY,
                        title TEXT NOT NULL,
                        subtitle TEXT NOT NULL DEFAULT '',
                        description TEXT NOT NULL DEFAULT '',
                        kind_label TEXT NOT NULL DEFAULT 'Custom',
                        default_width INTEGER NOT NULL DEFAULT 6,
                        launcher_visible INTEGER NOT NULL DEFAULT 1,
                        capabilities_json TEXT NOT NULL DEFAULT '[\"sql_read\",\"kv\",\"actions\"]',
                        code_js TEXT NOT NULL,
                        version INTEGER NOT NULL DEFAULT 1,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        last_error TEXT,
                        created_ms INTEGER NOT NULL,
                        updated_ms INTEGER NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS custom_panel_revisions (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE,
                        version INTEGER NOT NULL,
                        title TEXT NOT NULL,
                        capabilities_json TEXT NOT NULL,
                        code_js TEXT NOT NULL,
                        note TEXT NOT NULL DEFAULT '',
                        created_ms INTEGER NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_custom_panel_revisions_slug_ver
                        ON custom_panel_revisions(slug, version DESC);
                    CREATE TABLE IF NOT EXISTS custom_panel_kv (
                        slug TEXT NOT NULL REFERENCES custom_panels(slug) ON DELETE CASCADE,
                        key TEXT NOT NULL,
                        value_json TEXT NOT NULL,
                        updated_ms INTEGER NOT NULL,
                        PRIMARY KEY (slug, key)
                    );",
                )
                .map_err(|e| format!("apply custom_panels v1 migration: {e}"))?;
            set_app_migration_version(&self.conn, CUSTOM_PANELS_APP_ID, CUSTOM_PANELS_SCHEMA_VERSION)
                .map_err(|e| format!("record custom_panels migration version: {e}"))?;
        }
        Ok(())
    }

    pub fn list_summaries(&self) -> Result<Vec<CustomPanelSummary>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT slug, title, subtitle, description, kind_label, default_width,
                        launcher_visible, capabilities_json, version, enabled, last_error,
                        created_ms, updated_ms
                 FROM custom_panels
                 ORDER BY updated_ms DESC, slug ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_summary)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_panel(&self, slug: &str) -> Result<Option<(CustomPanelSummary, String)>, String> {
        let row = self
            .conn
            .query_row(
                "SELECT slug, title, subtitle, description, kind_label, default_width,
                        launcher_visible, capabilities_json, version, enabled, last_error,
                        created_ms, updated_ms, code_js
                 FROM custom_panels
                 WHERE slug = ?1",
                params![slug],
                |r| {
                    let summary = row_to_summary(r)?;
                    let code_js: String = r.get(13)?;
                    Ok((summary, code_js))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row)
    }

    pub fn get_revisions(&self, slug: &str) -> Result<Vec<CustomPanelRevision>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, slug, version, title, capabilities_json, code_js, note, created_ms
                 FROM custom_panel_revisions
                 WHERE slug = ?1
                 ORDER BY version DESC, id DESC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![slug, MAX_REVISIONS_PER_SLUG as i64], |r| {
                let caps_raw: String = r.get(4)?;
                Ok(CustomPanelRevision {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    version: r.get(2)?,
                    title: r.get(3)?,
                    capabilities: parse_caps_json(&caps_raw),
                    code_js: r.get(5)?,
                    note: r.get(6)?,
                    created_ms: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Lightweight revision metadata without full `code_js` blobs (used for `ShellState` hydration).
    pub fn get_revisions_meta(&self, slug: &str) -> Result<Vec<CustomPanelRevision>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, slug, version, title, capabilities_json, note, created_ms
                 FROM custom_panel_revisions
                 WHERE slug = ?1
                 ORDER BY version DESC, id DESC
                 LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![slug, MAX_REVISIONS_PER_SLUG as i64], |r| {
                let caps_json: String = r.get(4)?;
                Ok(CustomPanelRevision {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    version: r.get(2)?,
                    title: r.get(3)?,
                    capabilities: parse_caps_json(&caps_json),
                    code_js: String::new(),
                    note: r.get(5)?,
                    created_ms: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_detail(&self, slug: &str) -> Result<Option<CustomPanelDetail>, String> {
        let Some((summary, code_js)) = self.get_panel(slug)? else {
            return Ok(None);
        };
        let revisions = self.get_revisions(slug)?;
        Ok(Some(CustomPanelDetail {
            summary,
            code_js,
            revisions,
        }))
    }

    pub fn load_hydration(&self) -> Result<CustomPanelsHydration, String> {
        let panels = self.list_summaries()?;
        let mut details = Vec::with_capacity(panels.len());
        for s in &panels {
            if let Some((summary, code_js)) = self.get_panel(&s.slug)? {
                let revisions = self.get_revisions_meta(&s.slug)?;
                details.push(CustomPanelDetail {
                    summary,
                    code_js,
                    revisions,
                });
            }
        }
        Ok(CustomPanelsHydration { panels, details })
    }

    /// Starts a `BEGIN IMMEDIATE` write transaction on the underlying SQLite connection so callers
    /// can atomically verify authorization/fingerprints and commit panel mutations without TOCTOU.
    pub fn immediate_transaction(&self) -> Result<rusqlite::Transaction<'_>, String> {
        rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("begin immediate tx: {e}"))
    }

    pub fn get_panel_in_tx(
        tx: &rusqlite::Transaction<'_>,
        slug: &str,
    ) -> Result<Option<(CustomPanelSummary, String)>, String> {
        tx.query_row(
            "SELECT slug, title, subtitle, description, kind_label, default_width,
                    launcher_visible, capabilities_json, version, enabled, last_error,
                    created_ms, updated_ms, code_js
             FROM custom_panels WHERE slug = ?1",
            params![slug],
            |r| Ok((row_to_summary(r)?, r.get::<_, String>(13)?)),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn create_panel(&self, input: CreateCustomPanelInput) -> Result<CustomPanelSummary, String> {
        let tx = self.immediate_transaction()?;
        let summary = Self::create_panel_in_tx(&tx, input)?;
        tx.commit().map_err(|e| format!("commit create_panel tx: {e}"))?;
        Ok(summary)
    }

    pub fn create_panel_in_tx(
        tx: &rusqlite::Transaction<'_>,
        input: CreateCustomPanelInput,
    ) -> Result<CustomPanelSummary, String> {
        let slug = input.slug.trim().to_string();
        validate_custom_panel_slug(&slug)?;
        if input.title.trim().is_empty() {
            return Err("title cannot be empty".into());
        }
        if input.code_js.len() > MAX_CODE_JS_BYTES {
            return Err(format!("code_js exceeds {} KiB limit", MAX_CODE_JS_BYTES / 1024));
        }

        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM custom_panels WHERE slug = ?1",
                params![&slug],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if exists.is_some() {
            return Err(format!(
                "custom panel '{slug}' already exists; use custom_panels.update instead"
            ));
        }
        let now = Utc::now().timestamp_millis();
        let caps = normalize_caps(input.capabilities);
        let caps_json = encode_caps_json(&caps);
        let width = input.default_width.clamp(4, 12) as i64;
        let kind_label = if input.kind_label.trim().is_empty() {
            "Custom".to_string()
        } else {
            input.kind_label.trim().to_string()
        };

        tx.execute(
            "INSERT INTO custom_panels
                (slug, title, subtitle, description, kind_label, default_width,
                 launcher_visible, capabilities_json, code_js, version, enabled,
                 last_error, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, 1, NULL, ?10, ?10)",
            params![
                &slug,
                input.title.trim(),
                input.subtitle.trim(),
                input.description.trim(),
                kind_label,
                width,
                i64::from(input.launcher_visible),
                caps_json,
                input.code_js,
                now
            ],
        )
        .map_err(|e| format!("insert custom_panel: {e}"))?;

        tx.execute(
            "INSERT INTO custom_panel_revisions
                (slug, version, title, capabilities_json, code_js, note, created_ms)
             VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &slug,
                input.title.trim(),
                caps_json,
                input.code_js,
                if input.note.trim().is_empty() {
                    "Initial version"
                } else {
                    input.note.trim()
                },
                now
            ],
        )
        .map_err(|e| format!("insert revision: {e}"))?;

        Self::get_panel_in_tx(tx, &slug)?
            .map(|(s, _)| s)
            .ok_or_else(|| "created custom panel disappeared".into())
    }

    pub fn update_panel(&self, input: UpdateCustomPanelInput) -> Result<CustomPanelSummary, String> {
        let tx = self.immediate_transaction()?;
        let summary = Self::update_panel_in_tx(&tx, input)?;
        tx.commit().map_err(|e| format!("commit update_panel tx: {e}"))?;
        Ok(summary)
    }

    pub fn update_panel_in_tx(
        tx: &rusqlite::Transaction<'_>,
        input: UpdateCustomPanelInput,
    ) -> Result<CustomPanelSummary, String> {
        let slug = input.slug.trim().to_string();
        let Some((existing, existing_code)) = Self::get_panel_in_tx(tx, &slug)? else {
            return Err(format!("custom panel '{slug}' not found"));
        };
        if let Some(expected) = input.expected_version
            && existing.version != expected
        {
            return Err(format!(
                "concurrent modification on custom panel '{slug}': expected v{expected}, found v{}",
                existing.version
            ));
        }

        let title = input
            .title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(existing.title);
        let subtitle = input
            .subtitle
            .map(|s| s.trim().to_string())
            .unwrap_or(existing.subtitle);
        let description = input
            .description
            .map(|s| s.trim().to_string())
            .unwrap_or(existing.description);
        let kind_label = input
            .kind_label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(existing.kind_label);
        let width = input
            .default_width
            .unwrap_or(existing.default_width)
            .clamp(4, 12) as i64;
        let launcher_visible = input.launcher_visible.unwrap_or(existing.launcher_visible);
        let caps = input
            .capabilities
            .map(normalize_caps)
            .unwrap_or(existing.capabilities);
        let caps_json = encode_caps_json(&caps);
        let code_js = input.code_js.unwrap_or(existing_code);
        if code_js.len() > MAX_CODE_JS_BYTES {
            return Err(format!("code_js exceeds {} KiB limit", MAX_CODE_JS_BYTES / 1024));
        }
        let next_ver = existing.version + 1;
        let now = Utc::now().timestamp_millis();

        let updated_rows = tx
            .execute(
                "UPDATE custom_panels
                 SET title = ?2, subtitle = ?3, description = ?4, kind_label = ?5,
                     default_width = ?6, launcher_visible = ?7, capabilities_json = ?8,
                     code_js = ?9, version = ?10, last_error = NULL, updated_ms = ?11
                 WHERE slug = ?1 AND version = ?12",
                params![
                    &slug,
                    title,
                    subtitle,
                    description,
                    kind_label,
                    width,
                    i64::from(launcher_visible),
                    caps_json,
                    code_js,
                    next_ver,
                    now,
                    existing.version
                ],
            )
            .map_err(|e| format!("update custom_panel: {e}"))?;
        if updated_rows == 0 {
            return Err(format!(
                "concurrent modification on custom panel '{slug}' during update"
            ));
        }

        tx.execute(
            "INSERT INTO custom_panel_revisions
                (slug, version, title, capabilities_json, code_js, note, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &slug,
                next_ver,
                &title,
                &caps_json,
                &code_js,
                input.note.trim(),
                now
            ],
        )
        .map_err(|e| format!("insert revision: {e}"))?;

        tx.execute(
            "DELETE FROM custom_panel_revisions
             WHERE slug = ?1
               AND id NOT IN (
                   SELECT id FROM custom_panel_revisions
                   WHERE slug = ?1
                   ORDER BY version DESC, id DESC
                   LIMIT ?2
               )",
            params![&slug, MAX_REVISIONS_PER_SLUG as i64],
        )
        .map_err(|e| format!("prune revisions: {e}"))?;

        Self::get_panel_in_tx(tx, &slug)?
            .map(|(s, _)| s)
            .ok_or_else(|| "updated custom panel disappeared".into())
    }

    pub fn rollback_panel(&self, slug: &str, target_version: i64) -> Result<CustomPanelSummary, String> {
        self.rollback_panel_checked(slug, target_version, None)
    }

    pub fn rollback_panel_checked(
        &self,
        slug: &str,
        target_version: i64,
        expected_version: Option<i64>,
    ) -> Result<CustomPanelSummary, String> {
        let tx = self.immediate_transaction()?;
        let summary = Self::rollback_panel_in_tx(&tx, slug, target_version, expected_version)?;
        tx.commit().map_err(|e| format!("commit rollback_panel tx: {e}"))?;
        Ok(summary)
    }

    pub fn rollback_panel_in_tx(
        tx: &rusqlite::Transaction<'_>,
        slug: &str,
        target_version: i64,
        expected_version: Option<i64>,
    ) -> Result<CustomPanelSummary, String> {
        let slug = slug.trim();
        let existing_ver: Option<i64> = tx
            .query_row(
                "SELECT version FROM custom_panels WHERE slug = ?1",
                params![slug],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(current_ver) = existing_ver else {
            return Err(format!("custom panel '{slug}' not found"));
        };
        if let Some(expected) = expected_version
            && current_ver != expected
        {
            return Err(format!(
                "concurrent modification on custom panel '{slug}': expected v{expected}, found v{current_ver}"
            ));
        }

        let rev: Option<(String, String, String)> = tx
            .query_row(
                "SELECT title, capabilities_json, code_js
                 FROM custom_panel_revisions
                 WHERE slug = ?1 AND version = ?2
                 ORDER BY id DESC
                 LIMIT 1",
                params![slug, target_version],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((title, caps_json, code_js)) = rev else {
            return Err(format!(
                "revision v{target_version} not found for custom panel '{slug}'"
            ));
        };
        let next_ver = current_ver + 1;
        let now = Utc::now().timestamp_millis();
        let updated_rows = tx
            .execute(
                "UPDATE custom_panels
                 SET title = ?2, capabilities_json = ?3, code_js = ?4,
                     version = ?5, last_error = NULL, updated_ms = ?6
                 WHERE slug = ?1 AND version = ?7",
                params![slug, title, caps_json, code_js, next_ver, now, current_ver],
            )
            .map_err(|e| format!("rollback custom_panel: {e}"))?;
        if updated_rows == 0 {
            return Err(format!(
                "concurrent modification on custom panel '{slug}' during rollback"
            ));
        }

        let note = format!("Rollback to v{target_version}");
        tx.execute(
            "INSERT INTO custom_panel_revisions
                (slug, version, title, capabilities_json, code_js, note, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![slug, next_ver, &title, &caps_json, &code_js, &note, now],
        )
        .map_err(|e| format!("insert rollback revision: {e}"))?;

        tx.execute(
            "DELETE FROM custom_panel_revisions
             WHERE slug = ?1
               AND id NOT IN (
                   SELECT id FROM custom_panel_revisions
                   WHERE slug = ?1
                   ORDER BY version DESC, id DESC
                   LIMIT ?2
               )",
            params![slug, MAX_REVISIONS_PER_SLUG as i64],
        )
        .map_err(|e| format!("prune revisions: {e}"))?;

        Self::get_panel_in_tx(tx, slug)?
            .map(|(s, _)| s)
            .ok_or_else(|| "rolled-back custom panel disappeared".into())
    }

    pub fn set_enabled(&self, slug: &str, enabled: bool) -> Result<CustomPanelSummary, String> {
        self.set_enabled_checked(slug, enabled, None)
    }

    pub fn set_enabled_checked(
        &self,
        slug: &str,
        enabled: bool,
        expected_version: Option<i64>,
    ) -> Result<CustomPanelSummary, String> {
        let tx = self.immediate_transaction()?;
        let summary = Self::set_enabled_in_tx(&tx, slug, enabled, expected_version)?;
        tx.commit().map_err(|e| format!("commit set_enabled tx: {e}"))?;
        Ok(summary)
    }

    pub fn set_enabled_in_tx(
        tx: &rusqlite::Transaction<'_>,
        slug: &str,
        enabled: bool,
        expected_version: Option<i64>,
    ) -> Result<CustomPanelSummary, String> {
        let slug = slug.trim();
        let existing_ver: Option<i64> = tx
            .query_row(
                "SELECT version FROM custom_panels WHERE slug = ?1",
                params![slug],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(current_ver) = existing_ver else {
            return Err(format!("custom panel '{slug}' not found"));
        };
        if let Some(expected) = expected_version
            && current_ver != expected
        {
            return Err(format!(
                "concurrent modification on custom panel '{slug}': expected v{expected}, found v{current_ver}"
            ));
        }
        let now = Utc::now().timestamp_millis();
        let changed = tx
            .execute(
                "UPDATE custom_panels SET enabled = ?2, updated_ms = ?3 WHERE slug = ?1 AND version = ?4",
                params![slug, i64::from(enabled), now, current_ver],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!(
                "concurrent modification on custom panel '{slug}' during set_enabled"
            ));
        }
        Self::get_panel_in_tx(tx, slug)?
            .map(|(s, _)| s)
            .ok_or_else(|| format!("custom panel '{slug}' not found"))
    }

    pub fn set_last_error(&self, slug: &str, err: Option<&str>) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE custom_panels SET last_error = ?2 WHERE slug = ?1",
                params![slug, err],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_panel(&self, slug: &str) -> Result<bool, String> {
        self.delete_panel_checked(slug, None)
    }

    pub fn delete_panel_checked(
        &self,
        slug: &str,
        expected_version: Option<i64>,
    ) -> Result<bool, String> {
        let tx = self.immediate_transaction()?;
        let deleted = Self::delete_panel_in_tx(&tx, slug, expected_version)?;
        tx.commit().map_err(|e| format!("commit delete_panel tx: {e}"))?;
        Ok(deleted)
    }

    pub fn delete_panel_in_tx(
        tx: &rusqlite::Transaction<'_>,
        slug: &str,
        expected_version: Option<i64>,
    ) -> Result<bool, String> {
        let slug = slug.trim();
        if let Some(expected) = expected_version {
            let existing_ver: Option<i64> = tx
                .query_row(
                    "SELECT version FROM custom_panels WHERE slug = ?1",
                    params![slug],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let Some(current_ver) = existing_ver else {
                return Ok(false);
            };
            if current_ver != expected {
                return Err(format!(
                    "concurrent modification on custom panel '{slug}': expected v{expected}, found v{current_ver}"
                ));
            }
            let changed = tx
                .execute(
                    "DELETE FROM custom_panels WHERE slug = ?1 AND version = ?2",
                    params![slug, expected],
                )
                .map_err(|e| e.to_string())?;
            return Ok(changed > 0);
        }
        let changed = tx
            .execute("DELETE FROM custom_panels WHERE slug = ?1", params![slug])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    // -------------------------------------------------------------------------
    // Scoped Per-Slug KV Store
    // -------------------------------------------------------------------------

    pub fn kv_get(&self, slug: &str, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT value_json FROM custom_panel_kv WHERE slug = ?1 AND key = ?2",
                params![slug, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn kv_set(&self, slug: &str, key: &str, value_json: &str) -> Result<(), String> {
        if key.is_empty() || key.len() > 256 {
            return Err("kv key must be 1..=256 bytes".into());
        }
        if value_json.len() > MAX_KV_VALUE_BYTES {
            return Err(format!(
                "kv value exceeds {} KiB limit",
                MAX_KV_VALUE_BYTES / 1024
            ));
        }
        let current_other_bytes: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(CAST(value_json AS BLOB))), 0)
                 FROM custom_panel_kv
                 WHERE slug = ?1 AND key != ?2",
                params![slug, key],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if (current_other_bytes as usize).saturating_add(value_json.len())
            > MAX_KV_TOTAL_BYTES_PER_SLUG
        {
            return Err(format!(
                "kv storage quota exceeded ({} MiB max per panel)",
                MAX_KV_TOTAL_BYTES_PER_SLUG / (1024 * 1024)
            ));
        }
        let now = Utc::now().timestamp_millis();
        self.conn
            .execute(
                "INSERT INTO custom_panel_kv (slug, key, value_json, updated_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(slug, key) DO UPDATE SET
                    value_json = excluded.value_json,
                    updated_ms = excluded.updated_ms",
                params![slug, key, value_json, now],
            )
            .map_err(|e| format!("kv_set failed: {e}"))?;
        Ok(())
    }

    pub fn kv_delete(&self, slug: &str, key: &str) -> Result<bool, String> {
        let changed = self
            .conn
            .execute(
                "DELETE FROM custom_panel_kv WHERE slug = ?1 AND key = ?2",
                params![slug, key],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    pub fn kv_keys(&self, slug: &str) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT key FROM custom_panel_kv WHERE slug = ?1 ORDER BY key ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![slug], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

fn row_to_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<CustomPanelSummary> {
    let caps_raw: String = r.get(7)?;
    let width: i64 = r.get(5)?;
    let launcher_vis: i64 = r.get(6)?;
    let enabled: i64 = r.get(9)?;
    Ok(CustomPanelSummary {
        slug: r.get(0)?,
        title: r.get(1)?,
        subtitle: r.get(2)?,
        description: r.get(3)?,
        kind_label: r.get(4)?,
        default_width: width.clamp(4, 12) as u8,
        launcher_visible: launcher_vis != 0,
        capabilities: parse_caps_json(&caps_raw),
        version: r.get(8)?,
        enabled: enabled != 0,
        last_error: r.get(10)?,
        created_ms: r.get(11)?,
        updated_ms: r.get(12)?,
    })
}

pub fn normalize_caps(caps: Vec<CustomPanelCapability>) -> Vec<CustomPanelCapability> {
    let source = if caps.is_empty() {
        CustomPanelCapability::DEFAULT_SET.to_vec()
    } else {
        caps
    };
    let mut out = Vec::new();
    for c in source {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

pub fn parse_caps_json(raw: &str) -> Vec<CustomPanelCapability> {
    let parsed: Vec<String> = serde_json::from_str(raw).unwrap_or_default();
    let mut out = Vec::new();
    for s in parsed {
        if let Some(c) = CustomPanelCapability::parse(&s)
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

pub fn encode_caps_json(caps: &[CustomPanelCapability]) -> String {
    let strs: Vec<&str> = caps.iter().map(|c| c.as_str()).collect();
    serde_json::to_string(&strs).unwrap_or_else(|_| r#"["sql_read","kv","actions"]"#.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use superapp_core::default_registry;
    use superapp_storage::{open_in_memory, verify_schema_parity};

    #[test]
    fn custom_panels_schema_matches_declarative_table_docs() {
        let conn = open_in_memory().unwrap();
        let db = CustomPanelsDb::from_connection(conn).unwrap();
        verify_schema_parity(db.connection(), default_registry(), "custom_panels")
            .expect("custom_panels tables must match TableSchemaDoc");
    }

    #[test]
    fn crud_revisions_rollback_and_scoped_kv_work() {
        let conn = open_in_memory().unwrap();
        let db = CustomPanelsDb::from_connection(conn).unwrap();

        let created = db
            .create_panel(CreateCustomPanelInput {
                slug: "pulse".into(),
                title: "Pulse".into(),
                subtitle: "Stats".into(),
                description: "Daily pulse".into(),
                kind_label: "Custom".into(),
                default_width: 6,
                launcher_visible: true,
                capabilities: vec![CustomPanelCapability::SqlRead, CustomPanelCapability::Kv],
                code_js: "export default class P {}".into(),
                note: "v1".into(),
            })
            .unwrap();
        assert_eq!(created.version, 1);

        let updated = db
            .update_panel(UpdateCustomPanelInput {
                slug: "pulse".into(),
                expected_version: Some(1),
                title: Some("Pulse v2".into()),
                subtitle: None,
                description: None,
                kind_label: None,
                default_width: None,
                launcher_visible: None,
                capabilities: None,
                code_js: Some("export default class P { /* v2 */ }".into()),
                note: "v2".into(),
            })
            .unwrap();
        assert_eq!(updated.version, 2);
        assert_eq!(updated.title, "Pulse v2");

        let rolled = db.rollback_panel("pulse", 1).unwrap();
        assert_eq!(rolled.version, 3);
        assert_eq!(rolled.title, "Pulse");

        // KV is isolated per slug.
        db.kv_set("pulse", "count", "42").unwrap();
        assert_eq!(db.kv_get("pulse", "count").unwrap().as_deref(), Some("42"));
        assert_eq!(db.kv_keys("pulse").unwrap(), vec!["count"]);
        assert!(db.kv_delete("pulse", "count").unwrap());
        assert!(db.kv_get("pulse", "count").unwrap().is_none());

        // Cascade delete cleans revisions and KV.
        db.kv_set("pulse", "k", "1").unwrap();
        assert!(db.delete_panel("pulse").unwrap());
        assert!(db.get_revisions("pulse").unwrap().is_empty());
        assert!(db.kv_keys("pulse").unwrap().is_empty());
    }
}
