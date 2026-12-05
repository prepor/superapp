//! Agent tool handlers & dynamic `exec`/`net` approval gate resolution for `custom_panels.*`.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use superapp_core::{
    ActionGate, CustomPanelCapability, TransientCustomPanelSpec, capabilities_require_approval,
    custom_panel_kind, transient_custom_panel_kind, validate_custom_panel_slug,
};
use superapp_custom_panels::{
    CreateCustomPanelInput, CustomPanelsDb, UpdateCustomPanelInput, check_panel, normalize_caps,
    parse_caps_json, render_authoring_guide,
};

static NEXT_TRANSIENT_SLUG_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct CustomPanelToolOutcome {
    pub ok: bool,
    pub output_json: String,
    pub summary_label: String,
    /// If set, notify `CustomPanelEngine` to re-hydrate and optionally reload/close a slug.
    pub notify_db: Option<(Option<String>, Option<String>)>,
    /// Optional follow-up `panels.open` payload to display the newly created panel beside chat.
    pub open_panel_input: Option<Value>,
    /// Optional ephemeral in-memory transient panel definition + `panels.open` payload.
    pub transient_panel: Option<(TransientCustomPanelSpec, Value)>,
}

fn generate_transient_slug(title: &str) -> String {
    let seq = NEXT_TRANSIENT_SLUG_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            base.push(lower);
            prev_dash = false;
        } else if !base.is_empty() && !prev_dash {
            base.push('-');
            prev_dash = true;
        }
        if base.len() >= 34 {
            break;
        }
    }
    let trimmed = base.trim_matches('-');
    let prefix = if trimmed.is_empty() || matches!(trimmed, "panels" | "panel_detail" | "transient")
    {
        "view"
    } else {
        trimmed
    };
    format!("{prefix}-{seq}")
}

/// Authorization context passed into [`execute_custom_panel_tool`] for fail-closed TOCTOU defense.
#[derive(Clone, Debug)]
pub enum CustomPanelExecAuth {
    AutoRun,
    Approved { expected_fingerprint: Option<String> },
}

fn parse_capabilities_array(v: Option<&Value>) -> Option<Vec<CustomPanelCapability>> {
    let arr = v?.as_array()?;
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str()
            && let Some(c) = CustomPanelCapability::parse(s)
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    Some(out)
}

fn trimmed_slug(input: &Value) -> &str {
    input
        .get("slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn hash_128_fields(fields: &[&str]) -> String {
    const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut h = FNV128_OFFSET;
    for field in fields {
        for &b in &(field.len() as u64).to_le_bytes() {
            h ^= u128::from(b);
            h = h.wrapping_mul(FNV128_PRIME);
        }
        for &b in field.as_bytes() {
            h ^= u128::from(b);
            h = h.wrapping_mul(FNV128_PRIME);
        }
    }
    format!("{h:032x}")
}

fn canonical_caps_key(caps: &[CustomPanelCapability]) -> String {
    let mut names: Vec<&str> = caps.iter().map(|c| c.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    names.join(",")
}

use crate::db::ApprovalMeta;

const MISSING_AT_APPROVAL_SENTINEL: &str = "__custom_panel_missing_at_approval__";

/// Immutable snapshot of a custom panel (and optional target revision) read inside ONE SQLite
/// transaction/savepoint so gate resolution, approval preview rendering, fingerprint hashing,
/// and fail-closed authorization checks ALWAYS observe the exact same DB state (zero TOCTOU).
#[derive(Clone, Debug)]
struct PanelRowSnapshot {
    title: String,
    capabilities: Vec<CustomPanelCapability>,
    code_js: String,
    version: i64,
    enabled: bool,
    created_ms: i64,
    updated_ms: i64,
}

#[derive(Clone, Debug)]
struct RevisionRowSnapshot {
    title: String,
    capabilities: Vec<CustomPanelCapability>,
    code_js: String,
}

#[derive(Clone, Debug)]
struct CustomPanelAuthSnapshot {
    existing: Option<PanelRowSnapshot>,
    target_rev: Option<RevisionRowSnapshot>,
}

fn sanitize_code_for_approval_display(code: &str) -> String {
    // Normalize CRLF -> LF first so any remaining lone `\r` (a JS line terminator that GPUI
    // and `str::lines()` do NOT split!) gets visibly escaped as `\u{000D}`.
    let normalized = code.trim().replace("\r\n", "\n");
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        let code_pt = ch as u32;
        // Escape ASCII control chars (except \n, \t — bare \r IS escaped!), DEL/C1 controls,
        // JS line/paragraph separators (U+2028/U+2029 which break `//` comments in JS while
        // rendering inline!), bidi overrides/isolates, zero-width & soft-hyphen/invisible fillers,
        // variation selectors, and Unicode tag characters so approval cards cannot visually spoof code.
        let is_hidden_or_spoof = matches!(
            code_pt,
            0x007F..=0x009F
                | 0x00AD
                | 0x061C
                | 0x115F..=0x1160
                | 0x180E
                | 0x200B..=0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x2069
                | 0x3164
                | 0xFE00..=0xFE0F
                | 0xFEFF
                | 0xFFA0
                | 0xE0000..=0xE01EF
        ) || (code_pt < 0x20 && ch != '\n' && ch != '\t');
        if is_hidden_or_spoof {
            out.push_str(&format!("\\u{{{code_pt:04X}}}"));
        } else {
            out.push(ch);
        }
    }
    out
}

fn format_cap_labels(caps: &[CustomPanelCapability]) -> String {
    caps.iter()
        .map(|c| match c {
            CustomPanelCapability::Exec => "exec (LOCAL SHELL COMMANDS)",
            CustomPanelCapability::Net => "net (OUTBOUND HTTP/HTTPS FETCH incl. LAN/localhost)",
            CustomPanelCapability::Ai => "ai (ANTHROPIC AI CALLS + READ-ONLY AGENT TOOLS)",
            CustomPanelCapability::AiActions => "ai_actions (ANTHROPIC AI CALLS + FULL AGENT TOOLS)",
            other => other.as_str(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn clip_preview_note(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}

impl CustomPanelAuthSnapshot {
    /// Reads panel + optional target revision directly from an already-open connection or transaction.
    /// Propagates SQLite read errors so callers ALWAYS fail closed rather than treating DB errors
    /// as a missing panel (`AutoRun`).
    fn read_from_conn(conn: &Connection, action_name: &str, input: &Value) -> Result<Self, String> {
        let slug = trimmed_slug(input);
        if slug.is_empty()
            || action_name == "custom_panels.create"
            || action_name == "custom_panels.open_transient"
        {
            return Ok(Self {
                existing: None,
                target_rev: None,
            });
        }
        let existing = conn
            .query_row(
                "SELECT title, capabilities_json, code_js, version, enabled, created_ms, updated_ms
                 FROM custom_panels WHERE slug = ?1",
                params![slug],
                |r| {
                    Ok(PanelRowSnapshot {
                        title: r.get(0)?,
                        capabilities: parse_caps_json(&r.get::<_, String>(1)?),
                        code_js: r.get(2)?,
                        version: r.get(3)?,
                        enabled: r.get::<_, i64>(4)? != 0,
                        created_ms: r.get(5)?,
                        updated_ms: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("read custom_panels snapshot: {e}"))?;

        let target_rev = if action_name == "custom_panels.rollback" {
            if let Some(target_ver) = input.get("version").and_then(Value::as_i64) {
                conn.query_row(
                    "SELECT title, capabilities_json, code_js FROM custom_panel_revisions
                     WHERE slug = ?1 AND version = ?2 ORDER BY id DESC LIMIT 1",
                    params![slug, target_ver],
                    |r| {
                        Ok(RevisionRowSnapshot {
                            title: r.get(0)?,
                            capabilities: parse_caps_json(&r.get::<_, String>(1)?),
                            code_js: r.get(2)?,
                        })
                    },
                )
                .optional()
                .map_err(|e| format!("read custom_panel_revisions snapshot: {e}"))?
            } else {
                None
            }
        } else {
            None
        };

        Ok(Self {
            existing,
            target_rev,
        })
    }

    /// Reads panel + optional target revision inside one SQLite `SAVEPOINT` so multi-query reads
    /// (e.g., panel + revision for `rollback`) share a single consistent WAL read snapshot.
    fn read_consistent(
        conn: &Connection,
        action_name: &str,
        input: &Value,
    ) -> Result<Self, String> {
        let has_sp = conn
            .execute_batch("SAVEPOINT custom_panel_auth_snap;")
            .is_ok();
        let snap = Self::read_from_conn(conn, action_name, input);
        if has_sp {
            let _ = conn.execute_batch("RELEASE SAVEPOINT custom_panel_auth_snap;");
        }
        snap
    }

    fn live_gate(
        &self,
        canonical_name: &str,
        input: &Value,
        default_gate: ActionGate,
    ) -> ActionGate {
        if default_gate == ActionGate::AskApproval {
            return ActionGate::AskApproval;
        }
        match canonical_name {
            "custom_panels.create" | "custom_panels.open_transient" => {
                let caps = parse_capabilities_array(input.get("capabilities"))
                    .unwrap_or_else(|| CustomPanelCapability::DEFAULT_SET.to_vec());
                if capabilities_require_approval(&caps) {
                    ActionGate::AskApproval
                } else {
                    ActionGate::AutoRun
                }
            }
            "custom_panels.update" => {
                if let Some(caps) = parse_capabilities_array(input.get("capabilities"))
                    && capabilities_require_approval(&caps)
                {
                    return ActionGate::AskApproval;
                }
                if let Some(ref existing) = self.existing
                    && capabilities_require_approval(&existing.capabilities)
                {
                    return ActionGate::AskApproval;
                }
                ActionGate::AutoRun
            }
            "custom_panels.rollback" => {
                if let Some(ref existing) = self.existing
                    && capabilities_require_approval(&existing.capabilities)
                {
                    return ActionGate::AskApproval;
                }
                if let Some(ref rev) = self.target_rev
                    && capabilities_require_approval(&rev.capabilities)
                {
                    return ActionGate::AskApproval;
                }
                ActionGate::AutoRun
            }
            "custom_panels.set_enabled" => {
                let enabling = input
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if enabling
                    && let Some(ref existing) = self.existing
                    && capabilities_require_approval(&existing.capabilities)
                {
                    return ActionGate::AskApproval;
                }
                ActionGate::AutoRun
            }
            _ => default_gate,
        }
    }

    /// Computes a deterministic 128-bit TOCTOU approval fingerprint strictly from THIS in-memory
    /// snapshot (zero additional DB queries). Includes `version`, `created_ms`, `updated_ms`,
    /// effective sorted capabilities, and full raw effective `code_js` so concurrent edits or
    /// delete+recreate ABA cannot match a previously approved card.
    fn fingerprint(&self, action_name: &str, input: &Value) -> Option<(String, Option<i64>)> {
        let slug = trimmed_slug(input);
        match action_name {
            "custom_panels.create" | "custom_panels.open_transient" => {
                let caps = normalize_caps(
                    parse_capabilities_array(input.get("capabilities")).unwrap_or_default(),
                );
                let code_js = input.get("code_js").and_then(Value::as_str).unwrap_or("");
                let caps_key = canonical_caps_key(&caps);
                let title = input.get("title").and_then(Value::as_str).unwrap_or("").trim();
                let ident = if slug.is_empty() { title } else { slug };
                let fp = hash_128_fields(&[action_name, ident, "0", &caps_key, code_js]);
                Some((fp, None))
            }
            "custom_panels.update" => {
                let existing = self.existing.as_ref()?;
                let eff_caps = parse_capabilities_array(input.get("capabilities"))
                    .map(normalize_caps)
                    .unwrap_or_else(|| existing.capabilities.clone());
                let eff_code = input
                    .get("code_js")
                    .and_then(Value::as_str)
                    .unwrap_or(&existing.code_js);
                let caps_key = canonical_caps_key(&eff_caps);
                let ver_s = format!(
                    "{}:{}:{}",
                    existing.version, existing.created_ms, existing.updated_ms
                );
                let fp = hash_128_fields(&[action_name, slug, &ver_s, &caps_key, eff_code]);
                Some((fp, Some(existing.version)))
            }
            "custom_panels.rollback" => {
                let target_ver = input.get("version").and_then(Value::as_i64)?;
                let existing = self.existing.as_ref()?;
                let rev = self.target_rev.as_ref()?;
                let caps_key = canonical_caps_key(&rev.capabilities);
                let ver_s = format!(
                    "{}:{}:{}->{target_ver}",
                    existing.version, existing.created_ms, existing.updated_ms
                );
                let fp = hash_128_fields(&[action_name, slug, &ver_s, &caps_key, &rev.code_js]);
                Some((fp, Some(existing.version)))
            }
            "custom_panels.set_enabled" => {
                let enabled = input
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let existing = self.existing.as_ref()?;
                let caps_key = canonical_caps_key(&existing.capabilities);
                let ver_s = format!(
                    "{}:{}:{}:enabled={enabled}:was={}",
                    existing.version, existing.created_ms, existing.updated_ms, existing.enabled
                );
                let fp = hash_128_fields(&[
                    action_name,
                    slug,
                    &ver_s,
                    &caps_key,
                    &existing.code_js,
                ]);
                Some((fp, Some(existing.version)))
            }
            "custom_panels.delete" => {
                let existing = self.existing.as_ref()?;
                let ver_s = format!(
                    "{}:{}:{}",
                    existing.version, existing.created_ms, existing.updated_ms
                );
                let fp = hash_128_fields(&[action_name, slug, &ver_s, &existing.code_js]);
                Some((fp, Some(existing.version)))
            }
            _ => None,
        }
    }

    /// Fail-closed authorization verification against THIS single snapshot (must be called inside
    /// a `BEGIN IMMEDIATE` transaction right before executing the mutation in that same transaction).
    fn verify_auth(
        &self,
        action_name: &str,
        input: &Value,
        auth: &CustomPanelExecAuth,
    ) -> Result<Option<i64>, String> {
        let default_gate = if action_name == "custom_panels.delete" {
            ActionGate::AskApproval
        } else {
            ActionGate::AutoRun
        };
        let live_gate = self.live_gate(action_name, input, default_gate);
        let live_fp_and_ver = self.fingerprint(action_name, input);

        if live_gate == ActionGate::AskApproval {
            match auth {
                CustomPanelExecAuth::AutoRun => {
                    return Err(format!(
                        "Action '{action_name}' requires interactive user approval for elevated capabilities (exec/net/ai/ai_actions) or destructive delete"
                    ));
                }
                CustomPanelExecAuth::Approved {
                    expected_fingerprint,
                } => {
                    let Some(expected) = expected_fingerprint
                        .as_deref()
                        .filter(|s| !s.is_empty() && *s != MISSING_AT_APPROVAL_SENTINEL)
                    else {
                        return Err(
                            "Approval fingerprint missing or target panel did not exist at approval time — please request approval again."
                                .into(),
                        );
                    };
                    let Some((live_fp, live_ver)) = live_fp_and_ver else {
                        return Err(
                            "Target custom panel or revision no longer exists — please request approval again."
                                .into(),
                        );
                    };
                    if live_fp != expected {
                        return Err(
                            "Custom panel code, capabilities, or version changed since approval was requested (TOCTOU guard) — please request approval again."
                                .into(),
                        );
                    }
                    return Ok(live_ver);
                }
            }
        }
        Ok(live_fp_and_ver.and_then(|(_, v)| v))
    }
}

/// Builds `ApprovalMeta` (human-readable review fields + TOCTOU `draft_fingerprint`) from ONE
/// consistent SQLite `SAVEPOINT` snapshot so the displayed code/capabilities ALWAYS match the
/// exact bytes bound by `draft_fingerprint`.
pub fn build_custom_panel_approval_meta(
    conn: &Connection,
    action_name: &str,
    parsed: &Value,
) -> ApprovalMeta {
    let snap = match CustomPanelAuthSnapshot::read_consistent(conn, action_name, parsed) {
        Ok(s) => s,
        Err(_) => {
            return ApprovalMeta {
                fields: vec![(
                    "Warning".into(),
                    "Failed to read custom panel snapshot for approval verification".into(),
                )],
                draft_fingerprint: Some(MISSING_AT_APPROVAL_SENTINEL.into()),
                ..Default::default()
            };
        }
    };
    let slug = trimmed_slug(parsed);
    let fp = snap
        .fingerprint(action_name, parsed)
        .map(|(fp, _)| fp)
        .unwrap_or_else(|| MISSING_AT_APPROVAL_SENTINEL.into());

    let mut fields = Vec::new();
    match action_name {
        "custom_panels.create" | "custom_panels.open_transient" | "custom_panels.update" => {
            let is_transient = action_name == "custom_panels.open_transient";
            let is_create = action_name == "custom_panels.create";
            fields.push((
                "Action".into(),
                if is_transient {
                    "Open transient custom panel with elevated capabilities".into()
                } else if is_create {
                    "Create custom panel with elevated capabilities".into()
                } else {
                    "Update custom panel with elevated capabilities".into()
                },
            ));
            if is_transient {
                let slug_display = if slug.is_empty() {
                    "custom.transient.<auto>".into()
                } else {
                    transient_custom_panel_kind(slug)
                };
                fields.push(("Panel".into(), format!("{slug_display} (ephemeral, not saved)")));
            } else {
                fields.push(("Slug".into(), format!("custom.{slug}")));
            }
            let title = parsed
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| snap.existing.as_ref().map(|e| e.title.clone()))
                .unwrap_or_else(|| slug.to_string());
            fields.push(("Title".into(), title));

            let eff_caps = parse_capabilities_array(parsed.get("capabilities"))
                .map(normalize_caps)
                .or_else(|| snap.existing.as_ref().map(|e| e.capabilities.clone()))
                .unwrap_or_else(|| CustomPanelCapability::DEFAULT_SET.to_vec());
            fields.push(("Capabilities".into(), format_cap_labels(&eff_caps)));

            if let Some(ref existing) = snap.existing {
                fields.push(("Current Version".into(), format!("v{}", existing.version)));
            }
            if let Some(note) = parsed.get("note").and_then(Value::as_str)
                && !note.trim().is_empty()
            {
                fields.push(("Note".into(), clip_preview_note(note.trim(), 240)));
            }
            let effective_code = parsed
                .get("code_js")
                .and_then(Value::as_str)
                .or_else(|| snap.existing.as_ref().map(|e| e.code_js.as_str()));
            if let Some(code) = effective_code {
                let lines = code.lines().count();
                let label = if parsed.get("code_js").is_some() {
                    format!("Code ({lines} lines)")
                } else {
                    format!("Existing Code ({lines} lines)")
                };
                fields.push((label, sanitize_code_for_approval_display(code)));
            }
        }
        "custom_panels.rollback" => {
            let ver = parsed.get("version").and_then(Value::as_i64).unwrap_or(0);
            fields.push((
                "Action".into(),
                "Rollback custom panel with elevated capabilities".into(),
            ));
            fields.push(("Slug".into(), format!("custom.{slug}")));
            fields.push(("Restore Version".into(), format!("v{ver}")));
            if let Some(ref existing) = snap.existing {
                fields.push(("Current Version".into(), format!("v{}", existing.version)));
            }
            if let Some(ref rev) = snap.target_rev {
                fields.push(("Title".into(), rev.title.clone()));
                fields.push(("Target Capabilities".into(), format_cap_labels(&rev.capabilities)));
                let lines = rev.code_js.lines().count();
                fields.push((
                    format!("Restored Code ({lines} lines)"),
                    sanitize_code_for_approval_display(&rev.code_js),
                ));
            }
        }
        "custom_panels.set_enabled" => {
            let enabled = parsed
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            fields.push((
                "Action".into(),
                if enabled {
                    "Enable custom panel with elevated capabilities".into()
                } else {
                    "Disable custom panel".into()
                },
            ));
            fields.push(("Slug".into(), format!("custom.{slug}")));
            if let Some(ref existing) = snap.existing {
                fields.push((
                    "Title".into(),
                    format!("{} (v{})", existing.title, existing.version),
                ));
                fields.push(("Capabilities".into(), format_cap_labels(&existing.capabilities)));
                let lines = existing.code_js.lines().count();
                fields.push((
                    format!("Code ({lines} lines)"),
                    sanitize_code_for_approval_display(&existing.code_js),
                ));
            }
        }
        "custom_panels.delete" => {
            fields.push((
                "Action".into(),
                "Permanently delete custom panel, revision history, and KV state".into(),
            ));
            fields.push(("Slug".into(), format!("custom.{slug}")));
            if let Some(ref existing) = snap.existing {
                fields.push((
                    "Title".into(),
                    format!("{} (v{})", existing.title, existing.version),
                ));
            }
        }
        _ => {}
    }

    ApprovalMeta {
        fields,
        draft_fingerprint: Some(fp),
        ..Default::default()
    }
}

/// Computes the effective approval gate for an action, dynamically elevating `custom_panels.create`,
/// `custom_panels.update`, `custom_panels.rollback`, and `custom_panels.set_enabled` (when enabling)
/// to `ActionGate::AskApproval` whenever `exec` or `net` capabilities are requested OR already held
/// by the target panel. Always normalizes `slug` with `.trim()` and reads from ONE consistent snapshot.
pub fn resolve_effective_action_gate(
    db_path: &Path,
    canonical_name: &str,
    input: &Value,
    default_gate: ActionGate,
) -> ActionGate {
    if default_gate == ActionGate::AskApproval {
        return ActionGate::AskApproval;
    }
    match canonical_name {
        "custom_panels.create" | "custom_panels.open_transient" => {
            let snap = CustomPanelAuthSnapshot {
                existing: None,
                target_rev: None,
            };
            snap.live_gate(canonical_name, input, default_gate)
        }
        "custom_panels.update" | "custom_panels.rollback" | "custom_panels.set_enabled" => {
            let Ok(db) = CustomPanelsDb::open(db_path) else {
                // Fail closed on DB open error so an existing exec/net panel never silently runs.
                return ActionGate::AskApproval;
            };
            let Ok(snap) =
                CustomPanelAuthSnapshot::read_consistent(db.connection(), canonical_name, input)
            else {
                return ActionGate::AskApproval;
            };
            snap.live_gate(canonical_name, input, default_gate)
        }
        _ => default_gate,
    }
}

/// Executes any `custom_panels.*` background agent tool synchronously (call inside `spawn_blocking`).
pub fn execute_custom_panel_tool(
    db_path: &Path,
    action_name: &str,
    input: &Value,
    auth: &CustomPanelExecAuth,
) -> CustomPanelToolOutcome {
    match action_name {
        "custom_panels.guide" => CustomPanelToolOutcome {
            ok: true,
            output_json: render_authoring_guide(),
            summary_label: "Read custom panels API guide".into(),
            notify_db: None,
            open_panel_input: None,
            transient_panel: None,
        },
        "custom_panels.list" => match CustomPanelsDb::open(db_path).and_then(|db| db.list_summaries())
        {
            Ok(panels) => {
                let count = panels.len();
                let payload = json!({
                    "count": count,
                    "panels": panels.iter().map(|p| json!({
                        "slug": p.slug,
                        "kind": custom_panel_kind(&p.slug),
                        "title": p.title,
                        "subtitle": p.subtitle,
                        "version": p.version,
                        "enabled": p.enabled,
                        "default_width": p.default_width,
                        "capabilities": p.capabilities.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                        "last_error": p.last_error,
                        "updated_ms": p.updated_ms,
                    })).collect::<Vec<_>>(),
                });
                CustomPanelToolOutcome {
                    ok: true,
                    output_json: payload.to_string(),
                    summary_label: format!("List custom panels ({count})"),
                    notify_db: None,
                    open_panel_input: None,
                    transient_panel: None,
                }
            }
            Err(e) => fail_outcome("List custom panels failed", e),
        },
        "custom_panels.get" => {
            let slug = trimmed_slug(input);
            match CustomPanelsDb::open(db_path).and_then(|db| db.get_detail(slug)) {
                Ok(Some(detail)) => {
                    let payload = json!({
                        "slug": detail.summary.slug,
                        "kind": custom_panel_kind(&detail.summary.slug),
                        "title": detail.summary.title,
                        "subtitle": detail.summary.subtitle,
                        "description": detail.summary.description,
                        "kind_label": detail.summary.kind_label,
                        "default_width": detail.summary.default_width,
                        "launcher_visible": detail.summary.launcher_visible,
                        "capabilities": detail.summary.capabilities.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                        "version": detail.summary.version,
                        "enabled": detail.summary.enabled,
                        "last_error": detail.summary.last_error,
                        "code_js": detail.code_js,
                        "revisions": detail.revisions.iter().map(|r| json!({
                            "version": r.version,
                            "title": r.title,
                            "note": r.note,
                            "capabilities": r.capabilities.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                            "created_ms": r.created_ms,
                        })).collect::<Vec<_>>(),
                    });
                    CustomPanelToolOutcome {
                        ok: true,
                        output_json: payload.to_string(),
                        summary_label: format!("Read custom.{slug} (v{})", detail.summary.version),
                        notify_db: None,
                        open_panel_input: None,
                        transient_panel: None,
                    }
                }
                Ok(None) => fail_outcome(
                    "Read custom panel failed",
                    format!("Custom panel '{slug}' not found"),
                ),
                Err(e) => fail_outcome("Read custom panel failed", e),
            }
        }
        "custom_panels.check" => {
            let code_js = input.get("code_js").and_then(Value::as_str).unwrap_or("");
            let slug = input.get("slug").and_then(Value::as_str).unwrap_or("preview");
            let arg = input.get("arg").and_then(Value::as_str).unwrap_or("");
            let caps = normalize_caps(
                parse_capabilities_array(input.get("capabilities")).unwrap_or_default(),
            );
            let _ = CustomPanelsDb::open(db_path);
            let res = check_panel(
                db_path,
                slug,
                arg,
                slug,
                6,
                code_js,
                &caps,
                !cfg!(target_os = "android"),
            );
            let summary = if res.ok {
                format!(
                    "Check passed ({} bricks, {} nodes)",
                    res.brick_count, res.node_count
                )
            } else {
                format!(
                    "Check failed: {}",
                    res.diagnostics
                        .first()
                        .map(String::as_str)
                        .unwrap_or("error")
                )
            };
            CustomPanelToolOutcome {
                ok: res.ok,
                output_json: serde_json::to_string(&res).unwrap_or_else(|_| "{}".into()),
                summary_label: summary,
                notify_db: None,
                open_panel_input: None,
                transient_panel: None,
            }
        }
        "custom_panels.open_transient" => {
            let title = input
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                return fail_outcome(
                    "Open transient panel failed",
                    "title must be non-empty".into(),
                );
            }
            let raw_slug = trimmed_slug(input);
            let slug = if raw_slug.is_empty() {
                generate_transient_slug(&title)
            } else {
                if let Err(e) = validate_custom_panel_slug(raw_slug) {
                    return fail_outcome("Open transient panel failed", e);
                }
                raw_slug.to_string()
            };
            let kind_label = input
                .get("kind_label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Transient")
                .to_string();
            let default_width = input
                .get("default_width")
                .and_then(Value::as_u64)
                .unwrap_or(6)
                .clamp(4, 12) as u8;
            let caps = normalize_caps(
                parse_capabilities_array(input.get("capabilities")).unwrap_or_default(),
            );
            let code_js = input
                .get("code_js")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if code_js.trim().is_empty() {
                return fail_outcome(
                    "Open transient panel failed",
                    "code_js must be non-empty".into(),
                );
            }
            if code_js.len() > 512 * 1024 {
                return fail_outcome(
                    "Open transient panel failed",
                    "code_js exceeds 512 KiB limit".into(),
                );
            }
            let placement = input
                .get("placement")
                .and_then(Value::as_str)
                .unwrap_or("child");
            let arg = input.get("arg").and_then(Value::as_str).unwrap_or("");

            // Fail-closed authorization check for elevated capabilities (`exec`/`net`).
            let pre_snap = CustomPanelAuthSnapshot {
                existing: None,
                target_rev: None,
            };
            if let Err(err) = pre_snap.verify_auth(action_name, input, auth) {
                return fail_outcome("Open transient panel blocked", err);
            }

            // Auto-check before mounting!
            let check = check_panel(
                db_path,
                &slug,
                arg,
                &title,
                default_width,
                &code_js,
                &caps,
                !cfg!(target_os = "android"),
            );
            if !check.ok {
                return CustomPanelToolOutcome {
                    ok: false,
                    output_json: json!({
                        "error": "custom_panels.check failed; transient panel was NOT opened",
                        "check": check,
                    })
                    .to_string(),
                    summary_label: format!("Transient panel '{title}' rejected by check"),
                    notify_db: None,
                    open_panel_input: None,
                    transient_panel: None,
                };
            }

            let kind = transient_custom_panel_kind(&slug);
            let panel_link = if arg.is_empty() {
                format!("superapp://panel/{kind}")
            } else {
                format!("superapp://panel/{kind}/{arg}")
            };
            let spec = TransientCustomPanelSpec {
                slug: slug.clone(),
                title: title.clone(),
                kind_label,
                default_width,
                capabilities: caps.clone(),
                code_js,
            };
            let open_input = json!({
                "kind": kind,
                "arg": arg,
                "placement": placement,
                "focus": false,
            });
            CustomPanelToolOutcome {
                ok: true,
                output_json: json!({
                    "opened": true,
                    "transient": true,
                    "persisted": false,
                    "slug": slug,
                    "kind": kind,
                    "panel_link": panel_link,
                    "title": title,
                    "capabilities": caps.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                    "check": check,
                })
                .to_string(),
                summary_label: format!("Opened transient panel · {title}"),
                notify_db: None,
                open_panel_input: None,
                transient_panel: Some((spec, open_input)),
            }
        }
        "custom_panels.create" => {
            let slug = input
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let title = input
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let subtitle = input
                .get("subtitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let description = input
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let kind_label = input
                .get("kind_label")
                .and_then(Value::as_str)
                .unwrap_or("Custom")
                .to_string();
            let default_width = input
                .get("default_width")
                .and_then(Value::as_u64)
                .unwrap_or(6)
                .clamp(4, 12) as u8;
            let launcher_visible = input
                .get("launcher_visible")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let caps = normalize_caps(
                parse_capabilities_array(input.get("capabilities")).unwrap_or_default(),
            );
            let code_js = input
                .get("code_js")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let note = input
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let open_placement = input
                .get("open_placement")
                .and_then(Value::as_str)
                .unwrap_or("child");
            let open_arg = input.get("open_arg").and_then(Value::as_str).unwrap_or("");

            let db = match CustomPanelsDb::open(db_path) {
                Ok(db) => db,
                Err(e) => return fail_outcome("Create custom panel failed", e),
            };
            // Pre-flight auth check before running QuickJS check (re-verified atomically inside
            // the `BEGIN IMMEDIATE` commit transaction below so zero TOCTOU window exists).
            let pre_snap =
                match CustomPanelAuthSnapshot::read_consistent(db.connection(), action_name, input)
                {
                    Ok(s) => s,
                    Err(e) => return fail_outcome("Create custom panel failed", e),
                };
            if let Err(err) = pre_snap.verify_auth(action_name, input, auth) {
                return fail_outcome("Create custom panel blocked", err);
            }
            // Auto-check before saving!
            let check = check_panel(
                db_path,
                &slug,
                open_arg,
                &title,
                default_width,
                &code_js,
                &caps,
                !cfg!(target_os = "android"),
            );
            if !check.ok {
                return CustomPanelToolOutcome {
                    ok: false,
                    output_json: json!({
                        "error": "custom_panels.check failed; panel was NOT saved",
                        "check": check,
                    })
                    .to_string(),
                    summary_label: format!("Create custom.{slug} rejected by check"),
                    notify_db: None,
                    open_panel_input: None,
                    transient_panel: None,
                };
            }

            let tx = match db.immediate_transaction() {
                Ok(tx) => tx,
                Err(e) => return fail_outcome(&format!("Create custom.{slug} failed"), e),
            };
            let tx_snap = match CustomPanelAuthSnapshot::read_from_conn(&tx, action_name, input) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Create custom.{slug} failed"), e),
            };
            if let Err(err) = tx_snap.verify_auth(action_name, input, auth) {
                return fail_outcome("Create custom panel blocked", err);
            }
            let summary = match CustomPanelsDb::create_panel_in_tx(
                &tx,
                CreateCustomPanelInput {
                    slug: slug.clone(),
                    title: title.clone(),
                    subtitle,
                    description,
                    kind_label,
                    default_width,
                    launcher_visible,
                    capabilities: caps,
                    code_js,
                    note,
                },
            ) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Create custom.{slug} failed"), e),
            };
            if let Err(e) = tx.commit() {
                return fail_outcome(&format!("Create custom.{slug} failed"), e.to_string());
            }
            let open_panel_input = if open_placement == "none" {
                None
            } else {
                Some(json!({
                    "kind": custom_panel_kind(&summary.slug),
                    "arg": open_arg,
                    "placement": open_placement,
                    "focus": false,
                }))
            };
            let kind = custom_panel_kind(&summary.slug);
            let panel_link = if open_arg.is_empty() {
                format!("superapp://panel/{kind}")
            } else {
                format!("superapp://panel/{kind}/{open_arg}")
            };
            CustomPanelToolOutcome {
                ok: true,
                output_json: json!({
                    "created": true,
                    "slug": summary.slug,
                    "kind": kind,
                    "panel_link": panel_link,
                    "title": summary.title,
                    "version": summary.version,
                    "capabilities": summary.capabilities.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                    "check": check,
                })
                .to_string(),
                summary_label: format!("Created custom.{} ({})", summary.slug, summary.title),
                notify_db: Some((Some(summary.slug), None)),
                open_panel_input,
                transient_panel: None,
            }
        }
        "custom_panels.update" => {
            let slug = input
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let db = match CustomPanelsDb::open(db_path) {
                Ok(db) => db,
                Err(e) => return fail_outcome("Update custom panel failed", e),
            };
            let pre_snap =
                match CustomPanelAuthSnapshot::read_consistent(db.connection(), action_name, input)
                {
                    Ok(s) => s,
                    Err(e) => return fail_outcome("Update custom panel failed", e),
                };
            if let Err(err) = pre_snap.verify_auth(action_name, input, auth) {
                return fail_outcome("Update custom panel blocked", err);
            }
            let Some((existing, existing_code)) = db.get_panel(&slug).ok().flatten() else {
                return fail_outcome(
                    "Update custom panel failed",
                    format!("Custom panel '{slug}' not found"),
                );
            };
            let next_title = input
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string);
            let next_caps = parse_capabilities_array(input.get("capabilities"));
            let next_code = input
                .get("code_js")
                .and_then(Value::as_str)
                .map(str::to_string);
            let next_width = input
                .get("default_width")
                .and_then(Value::as_u64)
                .map(|w| w.clamp(4, 12) as u8);

            let checked_code = next_code.as_deref().unwrap_or(&existing_code).to_string();
            let checked_caps = next_caps
                .clone()
                .map(normalize_caps)
                .unwrap_or_else(|| existing.capabilities.clone());
            let effective_title = next_title.as_deref().unwrap_or(&existing.title);
            let effective_width = next_width.unwrap_or(existing.default_width);

            let check = check_panel(
                db_path,
                &slug,
                "",
                effective_title,
                effective_width,
                &checked_code,
                &checked_caps,
                !cfg!(target_os = "android"),
            );
            if !check.ok {
                return CustomPanelToolOutcome {
                    ok: false,
                    output_json: json!({
                        "error": "custom_panels.check failed; update was NOT saved",
                        "check": check,
                    })
                    .to_string(),
                    summary_label: format!("Update custom.{slug} rejected by check"),
                    notify_db: None,
                    open_panel_input: None,
                    transient_panel: None,
                };
            }

            // Atomic `BEGIN IMMEDIATE` transaction: re-read panel, re-verify gate & fingerprint
            // from that exact snapshot, verify checked code/caps still match, and commit update!
            let tx = match db.immediate_transaction() {
                Ok(tx) => tx,
                Err(e) => return fail_outcome(&format!("Update custom.{slug} failed"), e),
            };
            let tx_snap = match CustomPanelAuthSnapshot::read_from_conn(&tx, action_name, input) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Update custom.{slug} failed"), e),
            };
            let expected_version = match tx_snap.verify_auth(action_name, input, auth) {
                Ok(ver) => ver,
                Err(err) => return fail_outcome("Update custom panel blocked", err),
            };
            let Some(ref tx_existing) = tx_snap.existing else {
                return fail_outcome(
                    "Update custom panel failed",
                    format!("Custom panel '{slug}' not found"),
                );
            };
            let tx_eff_code = next_code.as_deref().unwrap_or(&tx_existing.code_js);
            let tx_eff_caps = next_caps
                .clone()
                .map(normalize_caps)
                .unwrap_or_else(|| tx_existing.capabilities.clone());
            if tx_eff_code != checked_code
                || canonical_caps_key(&tx_eff_caps) != canonical_caps_key(&checked_caps)
            {
                return fail_outcome(
                    "Update custom panel blocked",
                    format!(
                        "Custom panel '{slug}' changed concurrently during verification; reload and retry"
                    ),
                );
            }

            let summary = match CustomPanelsDb::update_panel_in_tx(
                &tx,
                UpdateCustomPanelInput {
                    slug: slug.clone(),
                    expected_version: expected_version.or(Some(tx_existing.version)),
                    title: next_title,
                    subtitle: input
                        .get("subtitle")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    description: input
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    kind_label: input
                        .get("kind_label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    default_width: next_width,
                    launcher_visible: input.get("launcher_visible").and_then(Value::as_bool),
                    capabilities: next_caps,
                    code_js: next_code,
                    note: input
                        .get("note")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                },
            ) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Update custom.{slug} failed"), e),
            };
            if let Err(e) = tx.commit() {
                return fail_outcome(&format!("Update custom.{slug} failed"), e.to_string());
            }
            CustomPanelToolOutcome {
                ok: true,
                output_json: json!({
                    "updated": true,
                    "slug": summary.slug,
                    "version": summary.version,
                    "title": summary.title,
                    "hot_reloaded": true,
                    "check": check,
                })
                .to_string(),
                summary_label: format!("Updated custom.{} → v{}", summary.slug, summary.version),
                notify_db: Some((Some(summary.slug), None)),
                open_panel_input: None,
                transient_panel: None,
            }
        }
        "custom_panels.rollback" => {
            let slug = trimmed_slug(input);
            let version = input.get("version").and_then(Value::as_i64).unwrap_or(0);
            let db = match CustomPanelsDb::open(db_path) {
                Ok(db) => db,
                Err(e) => return fail_outcome(&format!("Rollback custom.{slug} failed"), e),
            };
            let tx = match db.immediate_transaction() {
                Ok(tx) => tx,
                Err(e) => return fail_outcome(&format!("Rollback custom.{slug} failed"), e),
            };
            let tx_snap = match CustomPanelAuthSnapshot::read_from_conn(&tx, action_name, input) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Rollback custom.{slug} failed"), e),
            };
            let expected_version = match tx_snap.verify_auth(action_name, input, auth) {
                Ok(ver) => ver,
                Err(err) => return fail_outcome("Rollback custom panel blocked", err),
            };
            let Some(cur_ver) = expected_version.or_else(|| tx_snap.existing.as_ref().map(|e| e.version)) else {
                return fail_outcome(
                    &format!("Rollback custom.{slug} failed"),
                    format!("custom panel '{slug}' not found"),
                );
            };
            let summary = match CustomPanelsDb::rollback_panel_in_tx(&tx, slug, version, Some(cur_ver)) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Rollback custom.{slug} failed"), e),
            };
            if let Err(e) = tx.commit() {
                return fail_outcome(&format!("Rollback custom.{slug} failed"), e.to_string());
            }
            CustomPanelToolOutcome {
                ok: true,
                output_json: json!({
                    "rolled_back": true,
                    "slug": summary.slug,
                    "restored_from": version,
                    "version": summary.version,
                })
                .to_string(),
                summary_label: format!("Rolled back custom.{slug} to v{version}"),
                notify_db: Some((Some(summary.slug), None)),
                open_panel_input: None,
                transient_panel: None,
            }
        }
        "custom_panels.set_enabled" => {
            let slug = trimmed_slug(input);
            let enabled = input
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let db = match CustomPanelsDb::open(db_path) {
                Ok(db) => db,
                Err(e) => return fail_outcome("Toggle custom panel failed", e),
            };
            let tx = match db.immediate_transaction() {
                Ok(tx) => tx,
                Err(e) => return fail_outcome("Toggle custom panel failed", e),
            };
            let tx_snap = match CustomPanelAuthSnapshot::read_from_conn(&tx, action_name, input) {
                Ok(s) => s,
                Err(e) => return fail_outcome("Toggle custom panel failed", e),
            };
            let expected_version = match tx_snap.verify_auth(action_name, input, auth) {
                Ok(ver) => ver,
                Err(err) => return fail_outcome("Toggle custom panel blocked", err),
            };
            let Some(cur_ver) = expected_version.or_else(|| tx_snap.existing.as_ref().map(|e| e.version)) else {
                return fail_outcome(
                    "Toggle custom panel failed",
                    format!("custom panel '{slug}' not found"),
                );
            };
            let summary = match CustomPanelsDb::set_enabled_in_tx(&tx, slug, enabled, Some(cur_ver)) {
                Ok(s) => s,
                Err(e) => return fail_outcome("Toggle custom panel failed", e),
            };
            if let Err(e) = tx.commit() {
                return fail_outcome("Toggle custom panel failed", e.to_string());
            }
            CustomPanelToolOutcome {
                ok: true,
                output_json: json!({
                    "slug": summary.slug,
                    "enabled": summary.enabled,
                })
                .to_string(),
                summary_label: format!(
                    "{} custom.{slug}",
                    if enabled { "Enabled" } else { "Disabled" }
                ),
                notify_db: Some((Some(summary.slug), None)),
                open_panel_input: None,
                transient_panel: None,
            }
        }
        "custom_panels.delete" => {
            let slug = trimmed_slug(input);
            let db = match CustomPanelsDb::open(db_path) {
                Ok(db) => db,
                Err(e) => return fail_outcome(&format!("Delete custom.{slug} failed"), e),
            };
            let tx = match db.immediate_transaction() {
                Ok(tx) => tx,
                Err(e) => return fail_outcome(&format!("Delete custom.{slug} failed"), e),
            };
            let tx_snap = match CustomPanelAuthSnapshot::read_from_conn(&tx, action_name, input) {
                Ok(s) => s,
                Err(e) => return fail_outcome(&format!("Delete custom.{slug} failed"), e),
            };
            let expected_version = match tx_snap.verify_auth(action_name, input, auth) {
                Ok(ver) => ver,
                Err(err) => return fail_outcome("Delete custom panel blocked", err),
            };
            let Some(cur_ver) = expected_version.or_else(|| tx_snap.existing.as_ref().map(|e| e.version)) else {
                return fail_outcome(
                    &format!("Delete custom.{slug} failed"),
                    format!("custom panel '{slug}' not found"),
                );
            };
            let deleted = match CustomPanelsDb::delete_panel_in_tx(&tx, slug, Some(cur_ver)) {
                Ok(d) => d,
                Err(e) => return fail_outcome(&format!("Delete custom.{slug} failed"), e),
            };
            if let Err(e) = tx.commit() {
                return fail_outcome(&format!("Delete custom.{slug} failed"), e.to_string());
            }
            CustomPanelToolOutcome {
                ok: deleted,
                output_json: json!({ "slug": slug, "deleted": deleted }).to_string(),
                summary_label: if deleted {
                    format!("Deleted custom.{slug}")
                } else {
                    format!("custom.{slug} not found")
                },
                notify_db: deleted.then(|| (None, Some(slug.to_string()))),
                open_panel_input: None,
                transient_panel: None,
            }
        }
        other => fail_outcome(
            "Unknown custom panel tool",
            format!("Unhandled custom panel action '{other}'"),
        ),
    }
}

fn fail_outcome(summary: &str, err: String) -> CustomPanelToolOutcome {
    CustomPanelToolOutcome {
        ok: false,
        output_json: json!({ "error": err }).to_string(),
        summary_label: summary.to_string(),
        notify_db: None,
        open_panel_input: None,
        transient_panel: None,
    }
}
