//! Direct Anthropic Messages API (`/v1/messages`) streaming SSE client for Claude 5.5
//! (`claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`).
//!
//! Strictly adheres to Claude 5.5 Messages API rules:
//! - Uses `output_config.effort` (never sends legacy `temperature`, `top_p`, `top_k`, or manual
//!   `thinking: { type: "enabled", budget_tokens }` which Claude 5.5 rejects).
//! - Sends `anthropic-beta: advanced-tool-use-2025-11-20` + `tool_search_tool_regex_20251119`
//!   in `AnthropicDeferredSearch` mode, and falls back seamlessly to `MetaFourToolFallback`.
//! - Preserves `thinking` + cryptographic `signature`, `redacted_thinking`, `server_tool_use`,
//!   and `tool_search_tool_result` blocks verbatim across multi-turn tool loops.
//! - Injects native Anthropic `image` and `document` (PDF) blocks for attachments within a
//!   bounded per-request media budget (never storing raw base64 in SQLite).

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};
use superapp_core::{AgentStreamTail, AppRegistry, agent_model_option};
use tokio::sync::watch;

use crate::db::{AgentDb, StoredMediaRef};
use crate::prompt::{
    ANTHROPIC_TOOL_SEARCH_BETA, ToolWireMode, build_anthropic_tools, build_system_prompt,
};

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
const MAX_OUTPUT_TOKENS: u32 = 16_384;
const MAX_MEDIA_ITEMS_PER_REQUEST: usize = 6;
const MAX_MEDIA_BYTES_PER_REQUEST: usize = 15 * 1024 * 1024;
/// Raw image byte limit before base64 encoding (~4.8 MiB encoded, strictly under Anthropic's 5 MB cap).
const MAX_IMAGE_RAW_BYTES: usize = 3_600_000;
const MAX_IMAGE_LONG_EDGE: u32 = 1600;
const STREAM_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// Sniffs supported Anthropic binary media MIME types strictly from magic bytes (never trusting
/// email Content-Type headers or file extensions alone).
pub fn sniff_media_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    None
}

#[derive(Clone, Debug, Default)]
pub struct UsageStats {
    pub input_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_create_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Clone, Debug)]
pub struct StreamedMessage {
    pub content_blocks: Vec<Value>,
    pub stop_reason: Option<String>,
    pub usage: UsageStats,
}

#[derive(Debug)]
pub enum AnthropicError {
    /// API returned 400 indicating `tool_search` / `defer_loading` is unsupported by this model.
    ToolSearchUnsupported(String),
    /// API returned 400 indicating `output_config.format` (`json_schema`) is unsupported for this schema/model.
    StructuredOutputUnsupported(String),
    HttpStatus { status: u16, message: String },
    Cancelled {
        partial_text: String,
        partial_thinking: String,
    },
    Transport(String),
}

impl std::fmt::Display for AnthropicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ToolSearchUnsupported(m) => write!(f, "tool search unsupported: {m}"),
            Self::StructuredOutputUnsupported(m) => {
                write!(f, "structured output unsupported: {m}")
            }
            Self::HttpStatus { status, message } => write!(f, "Anthropic HTTP {status}: {message}"),
            Self::Cancelled { .. } => write!(f, "stopped by user"),
            Self::Transport(m) => write!(f, "{m}"),
        }
    }
}

/// Optional overrides for [`stream_messages_turn_with_opts`] (used by panel-initiated AI calls
/// for scoped tool lists, custom system prompts, and native JSON Schema structured output).
#[derive(Clone, Debug, Default)]
pub struct StreamTurnOpts {
    pub custom_system: Option<String>,
    /// When `Some`, replaces the default workspace tool list (empty `Vec` omits `tools` & beta header).
    pub custom_tools: Option<Vec<Value>>,
    /// When `true` and `tools` is non-empty, passes `tool_choice: { "type": "none" }` so the model
    /// produces a final answer without dropping `tools` (preserving validity when message history
    /// already contains `tool_use` / `tool_result` blocks).
    pub tool_choice_none: bool,
    /// When `Some`, sends Anthropic native `output_config.format = { type: "json_schema", schema }`.
    pub output_json_schema: Option<Value>,
}

/// Verifies an Anthropic API key with a lightweight `GET /v1/models?limit=1` request.
pub async fn verify_api_key(base_url: &str, api_key: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let url = format!("{}/v1/models?limit=1", base_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .header("x-api-key", api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .send()
        .await
        .map_err(|e| format!("Network error verifying Anthropic API key: {e}"))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    Err(format!(
        "Anthropic rejected key (HTTP {}): {}",
        status.as_u16(),
        extract_anthropic_error(&body)
    ))
}

/// Options controlling run-grouped turn projection and preserved-thinking prefix safety
/// for [`build_messages_for_request`] (`docs/SYNC_SPEC.md` §6.5).
#[derive(Clone, Debug)]
pub struct BuildMessagesOpts<'a> {
    pub active_run_id: Option<&'a str>,
    pub frozen_prior_run_ids: Option<&'a HashSet<String>>,
    pub pause_turn_turn_id: Option<&'a str>,
    pub mode: ToolWireMode,
    pub strip_prior_thinking: bool,
}

impl Default for BuildMessagesOpts<'_> {
    fn default() -> Self {
        Self {
            active_run_id: None,
            frozen_prior_run_ids: None,
            pause_turn_turn_id: None,
            mode: ToolWireMode::AnthropicDeferredSearch,
            strip_prior_thinking: false,
        }
    }
}

/// Builds the Anthropic `messages` array from persisted `agent_turns` + `agent_turn_contexts`
/// + sticky oldest-first bounded media references on `agent_calls`.
///
/// Multi-device & Claude 5.5 safety (`docs/SYNC_SPEC.md` §6.5–§6.6):
/// - Freezes prior `run_id`s at active run start so concurrent/late offline runs never mutate
///   the active run's prompt prefix mid-tool-loop.
/// - Enforces per-turn `thinking_invalid_up_to_hlc` watermark while exempting the active run's
///   own open tool-loop turns (unless `strip_prior_thinking` is set on 400 self-heal).
/// - Normalizes concurrent offline runs, deduplicates duplicate client `tool_result`s, drops
///   orphans, synthesizes in-memory `tool_result(is_error: true)` for unresolved remote `tool_use`s,
///   preserves matching `pause_turn` trailing assistant turns, keeps `tool_results` strictly
///   `tool_result`-only after unresolved `server_tool_use`, and orders `tool_result` blocks first
///   when coalescing pure client-tool boundaries.
pub fn build_messages_for_request(
    db: &AgentDb,
    chat_id: &str,
    opts: &BuildMessagesOpts<'_>,
) -> Result<Vec<Value>, String> {
    let all_turns = db.turns_for_chat(chat_id).map_err(|e| e.to_string())?;
    let watermark = db.thinking_watermark_for_chat(chat_id);

    // 1. Freeze active-run prefix: include frozen prior runs first, then strictly append
    //    `active_run_id`'s own turns at the tail (§6.5).
    let turns: Vec<crate::db::StoredTurnRow> = if let Some(active_rid) = opts.active_run_id
        && let Some(prior_set) = opts.frozen_prior_run_ids
    {
        let active_run_hlc = db
            .get_run_meta(active_rid)
            .ok()
            .flatten()
            .map(|r| r.created_hlc)
            .unwrap_or(i64::MAX);
        let mut prefix = Vec::with_capacity(all_turns.len());
        let mut active_tail = Vec::new();
        for t in all_turns {
            if t.run_id.as_deref() == Some(active_rid) {
                active_tail.push(t);
            } else if let Some(ref rid) = t.run_id {
                if prior_set.contains(rid) {
                    prefix.push(t);
                }
            } else if t.created_hlc < active_run_hlc {
                prefix.push(t);
            }
        }
        prefix.extend(active_tail);
        prefix
    } else {
        all_turns
    };

    // Map tool_use_id -> StoredMediaRef list across this chat's included runs.
    let mut media_by_tool_use_id: HashMap<String, Vec<StoredMediaRef>> = HashMap::new();
    let mut run_ids: Vec<String> = turns.iter().filter_map(|t| t.run_id.clone()).collect();
    run_ids.sort_unstable();
    run_ids.dedup();
    for rid in &run_ids {
        if let Ok(calls) = db.calls_for_run(rid) {
            for c in calls {
                if let Ok(refs) = serde_json::from_str::<Vec<StoredMediaRef>>(&c.media_refs_json)
                    && !refs.is_empty()
                {
                    media_by_tool_use_id.insert(c.tool_use_id, refs);
                }
            }
        }
    }

    // Track the earliest turn index where prior history/wire format mutated so we drop any
    // bound thinking blocks from that point onward (Anthropic preserved-thinking prefix rule).
    let mut first_mutated_turn_idx: Option<usize> = if opts.strip_prior_thinking {
        Some(0)
    } else {
        None
    };

    // If we switched to MetaFourToolFallback mid-chat, system/tools changed and any prior
    // server_tool_use / tool_search_tool_result blocks will be stripped — drop bound thinking.
    if opts.mode == ToolWireMode::MetaFourToolFallback {
        for (idx, t) in turns.iter().enumerate() {
            if t.role == "assistant"
                && (t.content_json.contains("\"server_tool_use\"")
                    || t.content_json.contains("\"tool_search_tool_result\""))
            {
                first_mutated_turn_idx = Some(first_mutated_turn_idx.map_or(0, |m| m.min(idx)));
                break;
            }
        }
    }

    // Sticky oldest-first media budget: earlier tool_results keep their exact attached blocks
    // across subsequent requests so prompt caches and preserved-thinking prefixes stay intact.
    let mut allowed_media: HashMap<String, Vec<Value>> = HashMap::new();
    let mut evicted_media: HashMap<String, Vec<String>> = HashMap::new();
    let mut missing_media: HashMap<String, Vec<String>> = HashMap::new();
    let mut used_items = 0usize;
    let mut used_bytes = 0usize;

    let mut seen_media_tids: HashSet<String> = HashSet::new();
    for (turn_idx, t) in turns.iter().enumerate() {
        if t.role != "tool_results" {
            continue;
        }
        let blocks: Vec<Value> = serde_json::from_str(&t.content_json).unwrap_or_default();
        for b in &blocks {
            let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            if !seen_media_tids.insert(tid.to_string()) {
                continue;
            }
            let Some(refs) = media_by_tool_use_id.get(tid) else {
                continue;
            };
            for mref in refs {
                // Cross-device attachment lookup: if synced `path` was stripped to `""`, check
                // this device's local Mail `attachments.local_path` by `(message_id, attachment_id)`.
                let resolved_path: Option<String> = if !mref.path.is_empty()
                    && Path::new(&mref.path).exists()
                {
                    Some(mref.path.clone())
                } else if let (Some(mid), Some(aid)) =
                    (mref.message_id.as_deref(), mref.attachment_id.as_deref())
                {
                    db.lookup_mail_attachment_local_path(mid, aid)
                        .filter(|p| Path::new(p).exists())
                } else {
                    None
                };

                let Some(local_path) = resolved_path else {
                    first_mutated_turn_idx =
                        Some(first_mutated_turn_idx.map_or(turn_idx, |m| m.min(turn_idx)));
                    missing_media
                        .entry(tid.to_string())
                        .or_default()
                        .push(mref.filename.clone());
                    continue;
                };

                let mut effective_ref = mref.clone();
                effective_ref.path = local_path;
                if used_items < MAX_MEDIA_ITEMS_PER_REQUEST
                    && let Some((block, raw_len)) = encode_media_block(&effective_ref)
                    && used_bytes + raw_len <= MAX_MEDIA_BYTES_PER_REQUEST
                {
                    used_items += 1;
                    used_bytes += raw_len;
                    allowed_media.entry(tid.to_string()).or_default().push(block);
                } else {
                    evicted_media
                        .entry(tid.to_string())
                        .or_default()
                        .push(mref.filename.clone());
                }
            }
        }
    }

    struct BuiltMsg {
        role: &'static str,
        content: Vec<Value>,
        /// True when this `user` message carries `tool_result`s directly following an assistant
        /// turn with unresolved `server_tool_use` — MUST stay strictly `tool_result`-only!
        strict_tool_result_only: bool,
    }

    let mut built: Vec<BuiltMsg> = Vec::new();
    let mut pending_client_tool_ids: Vec<String> = Vec::new();
    let mut prev_asst_unresolved_server_tool = false;
    let mut synthetic_mutation_occurred = false;

    let synth_cancelled_blocks = |ids: &[String]| -> Vec<Value> {
        ids.iter()
            .map(|id| {
                json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "is_error": true,
                    "content": "Cancelled: round interrupted",
                })
            })
            .collect()
    };

    let push_user_blocks = |built: &mut Vec<BuiltMsg>,
                            new_blocks: Vec<Value>,
                            is_tool_result_msg: bool,
                            strict_only: bool| {
        if new_blocks.is_empty() {
            return;
        }
        if let Some(last) = built.last_mut()
            && last.role == "user"
        {
            if last.strict_tool_result_only || strict_only {
                // Never coalesce ordinary user text into a strict `tool_result`-only message
                // following an unresolved `server_tool_use`!
                built.push(BuiltMsg {
                    role: "assistant",
                    content: vec![json!({ "type": "text", "text": "(Continuing.)" })],
                    strict_tool_result_only: false,
                });
                built.push(BuiltMsg {
                    role: "user",
                    content: new_blocks,
                    strict_tool_result_only: strict_only,
                });
            } else if is_tool_result_msg {
                // Place all `tool_result` blocks FIRST before any existing text blocks!
                let mut combined = new_blocks;
                combined.append(&mut last.content);
                last.content = combined;
            } else {
                // Existing `last.content` already has any `tool_result`s first; append user text after!
                last.content.extend(new_blocks);
            }
        } else {
            built.push(BuiltMsg {
                role: "user",
                content: new_blocks,
                strict_tool_result_only: strict_only,
            });
        }
    };

    for (turn_idx, t) in turns.iter().enumerate() {
        let raw_blocks: Vec<Value> = serde_json::from_str(&t.content_json).unwrap_or_default();
        let is_active_run_turn =
            opts.active_run_id.is_some() && t.run_id.as_deref() == opts.active_run_id;
        // Per-turn thinking watermark: drop thinking for turns <= watermark or at/after mutation,
        // ALWAYS exempting the active run's own open turns unless `strip_prior_thinking` is set!
        let drop_thinking = opts.strip_prior_thinking
            || (!is_active_run_turn
                && ((watermark > 0 && t.created_hlc > 0 && t.created_hlc <= watermark)
                    || synthetic_mutation_occurred
                    || first_mutated_turn_idx.is_some_and(|m| turn_idx >= m)));

        match t.role.as_str() {
            "user" => {
                if !pending_client_tool_ids.is_empty() {
                    let synth = synth_cancelled_blocks(&pending_client_tool_ids);
                    pending_client_tool_ids.clear();
                    let strict = prev_asst_unresolved_server_tool;
                    prev_asst_unresolved_server_tool = false;
                    synthetic_mutation_occurred = true;
                    push_user_blocks(&mut built, synth, true, strict);
                } else {
                    prev_asst_unresolved_server_tool = false;
                }

                let mut content: Vec<Value> = Vec::new();
                if let Ok(ctxs) = db.contexts_for_turn(&t.id) {
                    for ctx in ctxs {
                        content.push(json!({
                            "type": "text",
                            "text": ctx.rendered_markdown,
                        }));
                    }
                }
                for b in raw_blocks {
                    content.push(b);
                }
                if content.is_empty() {
                    content.push(json!({ "type": "text", "text": t.text_preview }));
                }
                push_user_blocks(&mut built, content, false, false);
            }
            "assistant" => {
                if !pending_client_tool_ids.is_empty() {
                    let synth = synth_cancelled_blocks(&pending_client_tool_ids);
                    pending_client_tool_ids.clear();
                    let strict = prev_asst_unresolved_server_tool;
                    prev_asst_unresolved_server_tool = false;
                    synthetic_mutation_occurred = true;
                    push_user_blocks(&mut built, synth, true, strict);
                }

                let filtered: Vec<Value> = raw_blocks
                    .into_iter()
                    .filter(|b| {
                        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                        match ty {
                            "server_tool_use" | "tool_search_tool_result" => {
                                opts.mode == ToolWireMode::AnthropicDeferredSearch
                            }
                            "thinking" => {
                                !drop_thinking
                                    && b.get("signature")
                                        .and_then(Value::as_str)
                                        .is_some_and(|s| !s.is_empty())
                            }
                            "redacted_thinking" => !drop_thinking,
                            "text" => b
                                .get("text")
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty()),
                            "tool_use" => true,
                            _ => false,
                        }
                    })
                    .collect();

                if !filtered.is_empty() {
                    let unresolved_server = assistant_has_unresolved_server_tool(&filtered);
                    let client_uses: Vec<String> = filtered
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                        .filter_map(|b| b.get("id").and_then(Value::as_str).map(String::from))
                        .collect();

                    if built.last().is_some_and(|m| m.role == "assistant") {
                        built.push(BuiltMsg {
                            role: "user",
                            content: vec![json!({ "type": "text", "text": "Continue." })],
                            strict_tool_result_only: false,
                        });
                    }
                    built.push(BuiltMsg {
                        role: "assistant",
                        content: filtered,
                        strict_tool_result_only: false,
                    });
                    pending_client_tool_ids = client_uses;
                    prev_asst_unresolved_server_tool = unresolved_server;
                }
            }
            "tool_results" => {
                if pending_client_tool_ids.is_empty() {
                    // Orphan `tool_results` turn with no preceding client `tool_use` -> drop cleanly!
                    synthetic_mutation_occurred = true;
                    continue;
                }
                let expected_set: HashSet<&str> =
                    pending_client_tool_ids.iter().map(String::as_str).collect();
                let mut seen_ids: HashSet<String> = HashSet::new();
                let mut content: Vec<Value> = Vec::new();

                for mut b in raw_blocks {
                    if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(tid) = b
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(|s| s.to_string())
                    else {
                        continue;
                    };
                    // Drop orphan or duplicate `tool_result` blocks!
                    if !expected_set.contains(tid.as_str()) || !seen_ids.insert(tid.clone()) {
                        synthetic_mutation_occurred = true;
                        continue;
                    }

                    let media_blocks = allowed_media.remove(&tid).unwrap_or_default();
                    let evicted = evicted_media.remove(&tid).unwrap_or_default();
                    let missing = missing_media.remove(&tid).unwrap_or_default();
                    if !media_blocks.is_empty() || !evicted.is_empty() || !missing.is_empty() {
                        let existing_text = b
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let mut parts = Vec::new();
                        if !existing_text.is_empty() {
                            parts.push(json!({ "type": "text", "text": existing_text }));
                        }
                        for mb in media_blocks {
                            parts.push(mb);
                        }
                        if !evicted.is_empty() {
                            parts.push(json!({
                                "type": "text",
                                "text": format!(
                                    "Attachment(s) ({}) exceeded this chat's media budget ({} items / {} MiB); start a new chat to inspect additional attachments.",
                                    evicted.join(", "),
                                    MAX_MEDIA_ITEMS_PER_REQUEST,
                                    MAX_MEDIA_BYTES_PER_REQUEST / (1024 * 1024)
                                ),
                            }));
                        }
                        if !missing.is_empty() {
                            parts.push(json!({
                                "type": "text",
                                "text": format!(
                                    "Cached attachment(s) ({}) are no longer on disk; call mail.read_attachment again if needed.",
                                    missing.join(", ")
                                ),
                            }));
                        }
                        if let Some(m) = b.as_object_mut() {
                            m.insert("content".into(), Value::Array(parts));
                        }
                    }
                    content.push(b);
                }

                // Synthesize missing `tool_result`s for any unresolved client `tool_use` from the same turn.
                let missing_ids: Vec<String> = pending_client_tool_ids
                    .iter()
                    .filter(|id| !seen_ids.contains(*id))
                    .cloned()
                    .collect();
                if !missing_ids.is_empty() {
                    synthetic_mutation_occurred = true;
                    content.extend(synth_cancelled_blocks(&missing_ids));
                }

                let strict = prev_asst_unresolved_server_tool;
                pending_client_tool_ids.clear();
                prev_asst_unresolved_server_tool = false;
                push_user_blocks(&mut built, content, true, strict);
            }
            _ => {}
        }
    }

    // Preserve a matching trailing `pause_turn` assistant turn verbatim; otherwise settle any
    // dangling client `tool_use` IDs in-memory before sending!
    let is_matching_pause_turn_tail = opts.pause_turn_turn_id.is_some()
        && turns.last().is_some_and(|last| {
            last.role == "assistant"
                && Some(last.id.as_str()) == opts.pause_turn_turn_id
                && last.stop_reason.as_deref() == Some("pause_turn")
        });
    if !is_matching_pause_turn_tail && !pending_client_tool_ids.is_empty() {
        let synth = synth_cancelled_blocks(&pending_client_tool_ids);
        let strict = prev_asst_unresolved_server_tool;
        push_user_blocks(&mut built, synth, true, strict);
    }

    let mut messages: Vec<Value> = built
        .into_iter()
        .map(|m| {
            json!({
                "role": m.role,
                "content": m.content,
            })
        })
        .collect();

    // Place an ephemeral prompt-cache breakpoint on the final message block so multi-turn
    // tool loops cache the growing conversation prefix automatically.
    if let Some(last_msg) = messages.last_mut()
        && let Some(Value::Array(blocks)) = last_msg.get_mut("content")
        && let Some(Value::Object(last_block)) = blocks.last_mut()
    {
        last_block.insert(
            "cache_control".into(),
            json!({ "type": "ephemeral" }),
        );
    }

    Ok(messages)
}

fn assistant_has_unresolved_server_tool(blocks: &[Value]) -> bool {
    let mut server_use_ids: HashSet<&str> = HashSet::new();
    let mut server_res_ids: HashSet<&str> = HashSet::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("server_tool_use") => {
                if let Some(id) = b.get("id").and_then(Value::as_str) {
                    server_use_ids.insert(id);
                }
            }
            Some("tool_search_tool_result") => {
                if let Some(id) = b.get("tool_use_id").and_then(Value::as_str) {
                    server_res_ids.insert(id);
                }
            }
            _ => {}
        }
    }
    server_use_ids.iter().any(|id| !server_res_ids.contains(id))
}

/// Streams one Anthropic Messages API turn over SSE, invoking `on_tail` with live thinking/text
/// deltas and returning the complete parsed content blocks, stop_reason, and token usage.
#[allow(clippy::too_many_arguments)]
pub async fn stream_messages_turn<F>(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    run_id: &str,
    registry: &AppRegistry,
    mode: ToolWireMode,
    messages: Vec<Value>,
    cancel_rx: watch::Receiver<bool>,
    on_tail: F,
) -> Result<StreamedMessage, AnthropicError>
where
    F: FnMut(AgentStreamTail),
{
    stream_messages_turn_with_opts(
        client,
        base_url,
        api_key,
        model,
        run_id,
        registry,
        mode,
        messages,
        StreamTurnOpts::default(),
        cancel_rx,
        on_tail,
    )
    .await
}

/// Streams one Anthropic Messages API turn over SSE with optional custom system prompt, filtered
/// tool definitions, and structured JSON Schema output (`output_config.format`).
#[allow(clippy::too_many_arguments)]
pub async fn stream_messages_turn_with_opts<F>(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    run_id: &str,
    registry: &AppRegistry,
    mode: ToolWireMode,
    messages: Vec<Value>,
    turn_opts: StreamTurnOpts,
    mut cancel_rx: watch::Receiver<bool>,
    mut on_tail: F,
) -> Result<StreamedMessage, AnthropicError>
where
    F: FnMut(AgentStreamTail),
{
    if *cancel_rx.borrow() {
        return Err(AnthropicError::Cancelled {
            partial_text: String::new(),
            partial_thinking: String::new(),
        });
    }

    let system_text = turn_opts
        .custom_system
        .unwrap_or_else(|| build_system_prompt(registry, mode));
    let tools = turn_opts
        .custom_tools
        .unwrap_or_else(|| build_anthropic_tools(registry, mode));
    let model_opt = agent_model_option(model);
    let has_tools = !tools.is_empty();
    let has_json_schema = turn_opts.output_json_schema.is_some();

    let mut output_config = serde_json::Map::new();
    output_config.insert("effort".into(), json!(model_opt.effort));
    if let Some(schema) = turn_opts.output_json_schema {
        output_config.insert(
            "format".into(),
            json!({
                "type": "json_schema",
                "schema": schema,
            }),
        );
    }

    // Claude 5.5 safe request body:
    // - Uses adaptive thinking with `display: "summarized"` so the Thinking drawer shows summaries
    //   (default on Claude 5.5 is `"omitted"`).
    // - Uses `output_config.effort` (NO `temperature`, NO `top_p`, NO `top_k`, NO `budget_tokens`).
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_OUTPUT_TOKENS,
        "stream": true,
        "thinking": {
            "type": "adaptive",
            "display": "summarized",
        },
        "output_config": Value::Object(output_config),
        "system": [{
            "type": "text",
            "text": system_text,
            "cache_control": { "type": "ephemeral" },
        }],
        "messages": messages,
    });
    if has_tools
        && let Some(m) = body.as_object_mut()
    {
        m.insert("tools".into(), Value::Array(tools));
        if turn_opts.tool_choice_none {
            m.insert("tool_choice".into(), json!({ "type": "none" }));
        }
    }

    let url = format!("{}/v1/messages", base_url.trim_end_matches('/'));
    let mut req = client
        .post(&url)
        .header("x-api-key", api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .header("content-type", "application/json");
    if has_tools && mode == ToolWireMode::AnthropicDeferredSearch {
        req = req.header("anthropic-beta", ANTHROPIC_TOOL_SEARCH_BETA);
    }

    let resp = tokio::select! {
        res = cancel_rx.changed() => {
            if res.is_err() || *cancel_rx.borrow() {
                return Err(AnthropicError::Cancelled {
                    partial_text: String::new(),
                    partial_thinking: String::new(),
                });
            }
            return Err(AnthropicError::Cancelled {
                partial_text: String::new(),
                partial_thinking: String::new(),
            });
        }
        r = req.json(&body).send() => {
            r.map_err(|e| AnthropicError::Transport(format!("Anthropic request failed: {e}")))?
        }
    };

    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        let msg = extract_anthropic_error(&err_body);
        let lower = msg.to_ascii_lowercase();
        if code == 400
            && has_json_schema
            && (lower.contains("output_config")
                || lower.contains("json_schema")
                || lower.contains("structured output"))
        {
            return Err(AnthropicError::StructuredOutputUnsupported(msg));
        }
        if code == 400
            && has_tools
            && mode == ToolWireMode::AnthropicDeferredSearch
            && (msg.contains("tool_search")
                || msg.contains("defer_loading")
                || msg.contains("tool_reference")
                || msg.contains("advanced-tool-use"))
        {
            return Err(AnthropicError::ToolSearchUnsupported(msg));
        }
        return Err(AnthropicError::HttpStatus {
            status: code,
            message: msg,
        });
    }

    let mut resp = resp;
    let mut parser = SseStreamAccumulator::new(run_id.to_string());
    // Buffer raw bytes until complete `\n`-terminated SSE lines so multibyte UTF-8 characters
    // (Cyrillic, CJK, emoji) split across HTTP chunks are NEVER corrupted into U+FFFD.
    let mut raw_buf: Vec<u8> = Vec::new();
    let mut current_event = String::new();
    let mut current_data = String::new();

    loop {
        let chunk_opt = tokio::select! {
            res = cancel_rx.changed() => {
                if res.is_err() || *cancel_rx.borrow() {
                    return Err(AnthropicError::Cancelled {
                        partial_text: parser.tail_text,
                        partial_thinking: parser.tail_thinking,
                    });
                }
                continue;
            }
            c = tokio::time::timeout(STREAM_CHUNK_IDLE_TIMEOUT, resp.chunk()) => {
                match c {
                    Ok(Ok(opt)) => opt,
                    Ok(Err(e)) => {
                        return Err(AnthropicError::Transport(format!(
                            "Anthropic stream error: {e}"
                        )));
                    }
                    Err(_) => {
                        return Err(AnthropicError::Transport(
                            "Anthropic stream timed out after 90s with no data".into(),
                        ));
                    }
                }
            }
        };

        let Some(chunk) = chunk_opt else {
            break;
        };
        raw_buf.extend_from_slice(&chunk);

        while let Some(nl) = raw_buf.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = raw_buf.drain(..=nl).collect();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            process_sse_line(
                &line,
                &mut current_event,
                &mut current_data,
                &mut parser,
                &mut on_tail,
            )?;
        }
    }

    // Flush any final line without trailing newline.
    if !raw_buf.is_empty() {
        if raw_buf.last() == Some(&b'\r') {
            raw_buf.pop();
        }
        let line = String::from_utf8_lossy(&raw_buf);
        process_sse_line(
            &line,
            &mut current_event,
            &mut current_data,
            &mut parser,
            &mut on_tail,
        )?;
    }
    if !current_data.is_empty() {
        let tail_changed = parser.apply_event(&current_event, &current_data)?;
        if tail_changed {
            on_tail(parser.snapshot_tail());
        }
    }

    parser.finish()
}

fn process_sse_line<F>(
    line: &str,
    current_event: &mut String,
    current_data: &mut String,
    parser: &mut SseStreamAccumulator,
    on_tail: &mut F,
) -> Result<(), AnthropicError>
where
    F: FnMut(AgentStreamTail),
{
    if line.is_empty() {
        if !current_data.is_empty() {
            let tail_changed = parser.apply_event(current_event, current_data)?;
            if tail_changed {
                on_tail(parser.snapshot_tail());
            }
            current_event.clear();
            current_data.clear();
        }
        return Ok(());
    }
    if let Some(ev) = line.strip_prefix("event:") {
        *current_event = ev.trim().to_string();
    } else if let Some(dat) = line.strip_prefix("data:") {
        if !current_data.is_empty() {
            current_data.push('\n');
        }
        current_data.push_str(dat.trim_start());
    }
    Ok(())
}

enum ActiveBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        partial_json: String,
        initial_input: Option<Value>,
    },
    ServerToolUse {
        id: String,
        name: String,
        partial_json: String,
        initial_input: Option<Value>,
    },
    Raw(Value),
}

struct SseStreamAccumulator {
    run_id: String,
    /// `(index, block, received_content_block_stop)`
    blocks: Vec<(usize, ActiveBlock, bool)>,
    stop_reason: Option<String>,
    saw_message_stop: bool,
    usage: UsageStats,
    tail_thinking: String,
    tail_text: String,
    tail_searches: Vec<String>,
}

impl SseStreamAccumulator {
    fn new(run_id: String) -> Self {
        Self {
            run_id,
            blocks: Vec::new(),
            stop_reason: None,
            saw_message_stop: false,
            usage: UsageStats::default(),
            tail_thinking: String::new(),
            tail_text: String::new(),
            tail_searches: Vec::new(),
        }
    }

    fn snapshot_tail(&self) -> AgentStreamTail {
        AgentStreamTail {
            run_id: self.run_id.clone(),
            thinking: self.tail_thinking.clone(),
            text: self.tail_text.clone(),
            server_searches: self.tail_searches.clone(),
        }
    }

    fn apply_event(&mut self, event_name: &str, data: &str) -> Result<bool, AnthropicError> {
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return Ok(false),
        };
        let ev = v
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(event_name);

        match ev {
            "error" => {
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Anthropic stream error")
                    .to_string();
                Err(AnthropicError::Transport(msg))
            }
            "message_start" => {
                if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
                    self.usage.input_tokens +=
                        u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.usage.cache_read_tokens += u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    self.usage.cache_create_tokens += u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    self.usage.output_tokens +=
                        u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                }
                Ok(false)
            }
            "content_block_start" => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let cb = v.get("content_block").cloned().unwrap_or(Value::Null);
                let ty = cb.get("type").and_then(Value::as_str).unwrap_or("");
                let mut changed = false;
                let active = match ty {
                    "text" => {
                        let initial = cb
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !initial.is_empty() {
                            self.tail_text.push_str(&initial);
                            changed = true;
                        }
                        ActiveBlock::Text { text: initial }
                    }
                    "thinking" => {
                        let initial = cb
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let sig = cb
                            .get("signature")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !initial.is_empty() {
                            self.tail_thinking.push_str(&initial);
                            changed = true;
                        }
                        ActiveBlock::Thinking {
                            thinking: initial,
                            signature: sig,
                        }
                    }
                    "redacted_thinking" => ActiveBlock::RedactedThinking {
                        data: cb
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    },
                    "tool_use" => ActiveBlock::ToolUse {
                        id: cb.get("id").and_then(Value::as_str).unwrap_or("").into(),
                        name: cb.get("name").and_then(Value::as_str).unwrap_or("").into(),
                        partial_json: String::new(),
                        initial_input: cb.get("input").cloned(),
                    },
                    "server_tool_use" => {
                        let name = cb.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                        if let Some(q) = cb
                            .get("input")
                            .and_then(|i| i.get("query"))
                            .and_then(Value::as_str)
                            && !q.is_empty()
                        {
                            self.tail_searches.push(q.to_string());
                            changed = true;
                        }
                        ActiveBlock::ServerToolUse {
                            id: cb.get("id").and_then(Value::as_str).unwrap_or("").into(),
                            name,
                            partial_json: String::new(),
                            initial_input: cb.get("input").cloned(),
                        }
                    }
                    _ => ActiveBlock::Raw(cb),
                };
                self.blocks.push((idx, active, false));
                Ok(changed)
            }
            "content_block_delta" => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let delta = v.get("delta").cloned().unwrap_or(Value::Null);
                let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
                let mut changed = false;
                if let Some((_, blk, _)) = self.blocks.iter_mut().rev().find(|(i, _, _)| *i == idx) {
                    match (blk, dty) {
                        (ActiveBlock::Text { text }, "text_delta") => {
                            if let Some(s) = delta.get("text").and_then(Value::as_str) {
                                text.push_str(s);
                                self.tail_text.push_str(s);
                                changed = true;
                            }
                        }
                        (ActiveBlock::Thinking { thinking, .. }, "thinking_delta") => {
                            if let Some(s) = delta.get("thinking").and_then(Value::as_str) {
                                thinking.push_str(s);
                                self.tail_thinking.push_str(s);
                                changed = true;
                            }
                        }
                        (ActiveBlock::Thinking { signature, .. }, "signature_delta") => {
                            if let Some(s) = delta.get("signature").and_then(Value::as_str) {
                                signature.push_str(s);
                            }
                        }
                        (
                            ActiveBlock::ToolUse { partial_json, .. }
                            | ActiveBlock::ServerToolUse { partial_json, .. },
                            "input_json_delta",
                        ) => {
                            if let Some(s) = delta.get("partial_json").and_then(Value::as_str) {
                                partial_json.push_str(s);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(changed)
            }
            "content_block_stop" => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some((_, blk, stopped)) =
                    self.blocks.iter_mut().rev().find(|(i, _, _)| *i == idx)
                {
                    *stopped = true;
                    if let ActiveBlock::ServerToolUse { partial_json, .. } = blk
                        && let Ok(parsed) = serde_json::from_str::<Value>(partial_json)
                        && let Some(q) = parsed.get("query").and_then(Value::as_str)
                        && !q.is_empty()
                        && !self.tail_searches.iter().any(|s| s == q)
                    {
                        self.tail_searches.push(q.to_string());
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(sr.to_string());
                }
                if let Some(u) = v.get("usage")
                    && let Some(out_tok) = u.get("output_tokens").and_then(Value::as_i64)
                {
                    self.usage.output_tokens = out_tok;
                }
                Ok(false)
            }
            "message_stop" => {
                self.saw_message_stop = true;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn finish(self) -> Result<StreamedMessage, AnthropicError> {
        if !self.saw_message_stop {
            return Err(AnthropicError::Transport(
                "Anthropic stream ended prematurely before message_stop".into(),
            ));
        }
        let is_truncated_stop = matches!(
            self.stop_reason.as_deref(),
            Some("max_tokens") | Some("refusal")
        );
        let mut blocks = self.blocks;
        blocks.sort_by_key(|(idx, _, _)| *idx);

        // On `max_tokens`/`refusal`, preserve strictly matched, completed `server_tool_use` +
        // `tool_search_tool_result` pairs so replay never orphans a server tool result or call!
        let completed_server_result_ids: std::collections::HashSet<String> = blocks
            .iter()
            .filter_map(|(_, blk, stopped)| {
                if !stopped && is_truncated_stop {
                    return None;
                }
                if let ActiveBlock::Raw(val) = blk
                    && val.get("type").and_then(Value::as_str) == Some("tool_search_tool_result")
                {
                    return val
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(String::from);
                }
                None
            })
            .collect();
        let mut retained_server_use_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        let mut content_blocks: Vec<Value> = Vec::with_capacity(blocks.len());
        for (_, b, stopped) in blocks {
            match b {
                ActiveBlock::Text { text } => {
                    content_blocks.push(json!({ "type": "text", "text": text }));
                }
                ActiveBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    let mut m = Map::new();
                    m.insert("type".into(), Value::from("thinking"));
                    m.insert("thinking".into(), Value::from(thinking));
                    if !signature.is_empty() {
                        m.insert("signature".into(), Value::from(signature));
                    }
                    content_blocks.push(Value::Object(m));
                }
                ActiveBlock::RedactedThinking { data } => {
                    content_blocks.push(json!({
                        "type": "redacted_thinking",
                        "data": data,
                    }));
                }
                ActiveBlock::ToolUse {
                    id,
                    name,
                    partial_json,
                    initial_input,
                } => {
                    if is_truncated_stop {
                        // On max_tokens or refusal, never emit or execute client tool calls.
                        continue;
                    }
                    let input = parse_tool_input_strict(&name, &partial_json, initial_input)?;
                    content_blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    }));
                }
                ActiveBlock::ServerToolUse {
                    id,
                    name,
                    partial_json,
                    initial_input,
                } => {
                    if is_truncated_stop {
                        if !stopped || !completed_server_result_ids.contains(&id) {
                            continue;
                        }
                        let Ok(input) =
                            parse_tool_input_strict(&name, &partial_json, initial_input)
                        else {
                            continue;
                        };
                        retained_server_use_ids.insert(id.clone());
                        content_blocks.push(json!({
                            "type": "server_tool_use",
                            "id": id,
                            "name": name,
                            "input": input,
                        }));
                    } else {
                        let input = parse_tool_input_strict(&name, &partial_json, initial_input)?;
                        retained_server_use_ids.insert(id.clone());
                        content_blocks.push(json!({
                            "type": "server_tool_use",
                            "id": id,
                            "name": name,
                            "input": input,
                        }));
                    }
                }
                ActiveBlock::Raw(val) => {
                    if is_truncated_stop
                        && val.get("type").and_then(Value::as_str)
                            == Some("tool_search_tool_result")
                    {
                        let matches_call = val
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .is_some_and(|tid| retained_server_use_ids.contains(tid));
                        if !matches_call {
                            continue;
                        }
                    }
                    content_blocks.push(val);
                }
            }
        }

        Ok(StreamedMessage {
            content_blocks,
            stop_reason: self.stop_reason,
            usage: self.usage,
        })
    }
}

fn parse_tool_input_strict(
    tool_name: &str,
    partial_json: &str,
    initial_input: Option<Value>,
) -> Result<Value, AnthropicError> {
    let trimmed = partial_json.trim();
    if !trimmed.is_empty() {
        return serde_json::from_str::<Value>(trimmed).map_err(|e| {
            AnthropicError::Transport(format!(
                "Incomplete or malformed tool JSON for '{tool_name}': {e}"
            ))
        });
    }
    Ok(match initial_input {
        Some(v) if v.is_object() => v,
        _ => json!({}),
    })
}

fn encode_media_block(mref: &StoredMediaRef) -> Option<(Value, usize)> {
    let path = Path::new(&mref.path);
    let raw = std::fs::read(path).ok()?;
    let magic = sniff_media_magic(&raw);
    if mref.block_kind == "document" {
        if magic != Some("application/pdf") || raw.len() > MAX_MEDIA_BYTES_PER_REQUEST {
            return None;
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let block = json!({
            "type": "document",
            "source": {
                "type": "base64",
                "media_type": "application/pdf",
                "data": b64,
            }
        });
        return Some((block, raw.len()));
    }

    // Image block: validate via magic bytes + decode, downscale to <= 1600px AND <= 3.6 MiB raw
    // (~4.8 MiB base64, strictly below Anthropic's 5 MB per-image cap). Never send raw unknown bytes.
    let (bytes, media_type) = prepare_image_for_anthropic(&raw, magic)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let block = json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": media_type,
            "data": b64,
        }
    });
    Some((block, bytes.len()))
}

fn prepare_image_for_anthropic(raw: &[u8], magic: Option<&'static str>) -> Option<(Vec<u8>, String)> {
    let img = image::load_from_memory(raw).ok()?;
    let supported_magic = magic.filter(|m| {
        matches!(
            *m,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        )
    });

    if let Some(mime) = supported_magic
        && img.width() <= MAX_IMAGE_LONG_EDGE
        && img.height() <= MAX_IMAGE_LONG_EDGE
        && raw.len() <= MAX_IMAGE_RAW_BYTES
    {
        return Some((raw.to_vec(), mime.to_string()));
    }

    // Re-encode as JPEG progressively downscaling until <= MAX_IMAGE_RAW_BYTES.
    for max_edge in [MAX_IMAGE_LONG_EDGE, 1200, 900, 640] {
        let candidate = if img.width() > max_edge || img.height() > max_edge {
            img.resize(max_edge, max_edge, image::imageops::FilterType::Triangle)
        } else {
            img.clone()
        };
        let rgb = candidate.to_rgb8();
        let mut buf = Cursor::new(Vec::new());
        if image::DynamicImage::ImageRgb8(rgb)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .is_ok()
        {
            let bytes = buf.into_inner();
            if bytes.len() <= MAX_IMAGE_RAW_BYTES {
                return Some((bytes, "image/jpeg".to_string()));
            }
        }
    }
    None
}

fn extract_anthropic_error(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
    {
        return msg.to_string();
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty error response".into()
    } else {
        trimmed.chars().take(280).collect()
    }
}
