//! Pure domain models for the live Agents application (Anthropic Claude 5.5 chats,
//! inspectable panel context pills, tool call cards, approval gates, and settings).

use crate::panel::{PanelKey, SqlQuery};
use crate::registry::ActionGate;

/// Default Claude model for all new Agent chats.
pub const DEFAULT_AGENT_MODEL: &str = "claude-opus-5-5";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentModelOption {
    pub id: &'static str,
    pub label: &'static str,
    pub effort: &'static str,
    pub supports_tool_search: bool,
}

/// Selectable Anthropic Claude 5.5 lineup (Opus 5.5 default).
pub static AGENT_MODELS: &[AgentModelOption] = &[
    AgentModelOption {
        id: "claude-opus-5-5",
        label: "Opus 5.5",
        effort: "medium",
        supports_tool_search: true,
    },
    AgentModelOption {
        id: "claude-sonnet-5-5",
        label: "Sonnet 5.5",
        effort: "medium",
        supports_tool_search: true,
    },
    AgentModelOption {
        id: "claude-haiku-5-5",
        label: "Haiku 5.5",
        effort: "low",
        supports_tool_search: true,
    },
];

pub fn agent_model_option(id: &str) -> &'static AgentModelOption {
    AGENT_MODELS
        .iter()
        .find(|m| m.id == id)
        .unwrap_or(&AGENT_MODELS[0])
}

pub fn agent_model_label(id: &str) -> String {
    AGENT_MODELS
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.label.to_string())
        .unwrap_or_else(|| id.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AgentRunStatus {
    #[default]
    Pending,
    Streaming,
    WaitingTools,
    WaitingApproval,
    Done,
    Failed,
    Stopped,
}

impl AgentRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Streaming => "streaming",
            Self::WaitingTools => "waiting_tools",
            Self::WaitingApproval => "waiting_approval",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "streaming" => Self::Streaming,
            "waiting_tools" => Self::WaitingTools,
            "waiting_approval" => Self::WaitingApproval,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "stopped" => Self::Stopped,
            _ => Self::Done,
        }
    }

    pub fn is_live(self) -> bool {
        matches!(
            self,
            Self::Pending | Self::Streaming | Self::WaitingTools | Self::WaitingApproval
        )
    }

    pub fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Pending | Self::Streaming | Self::WaitingTools => Some("running"),
            Self::WaitingApproval => Some("waiting"),
            Self::Failed => Some("failed"),
            Self::Stopped => Some("stopped"),
            Self::Done => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AgentCallStatus {
    #[default]
    Pending,
    AwaitingApproval,
    Running,
    Done,
    Failed,
    Refused,
    Cancelled,
}

impl AgentCallStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Refused => "refused",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "awaiting_approval" => Self::AwaitingApproval,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "refused" => Self::Refused,
            "cancelled" => Self::Cancelled,
            _ => Self::Done,
        }
    }
}

/// Live panel reference pill sitting in the composer before a message is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ContextPillRef {
    pub key: PanelKey,
    pub title: String,
    pub kind_label: String,
}

/// Captured metadata passed from `ShellState` to `AgentEngine` at send time so the background
/// worker can evaluate backing SQL queries against `superapp.db` and freeze the context snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentSendPill {
    pub key: PanelKey,
    pub title: String,
    pub kind_label: String,
    pub about: String,
    pub locus_index: Option<usize>,
    pub sql_queries: Vec<SqlQuery>,
    pub recent_effects: Vec<String>,
    pub fallback_markdown: String,
}

/// Frozen panel context snapshot persisted with a sent user turn so clicking the pill
/// always reveals the exact context Claude saw.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FrozenContextPill {
    pub id: String,
    pub key: PanelKey,
    pub title: String,
    pub about: String,
    pub rendered_markdown: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub sql_queries: Vec<SqlQuery>,
}

/// One client-executed tool call rendered as a collapsible card (or inline approval card).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentToolCallRecord {
    pub id: String,
    pub run_id: String,
    pub tool_use_id: String,
    pub action_name: String,
    pub input_json: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub input_fields: Vec<(String, String)>,
    pub gate: ActionGate,
    pub status: AgentCallStatus,
    pub summary_label: String,
    pub output_preview: Option<String>,
    pub writes: bool,
    /// True iff this device owns the call's run (so `Allow` is permitted here).
    #[cfg_attr(feature = "serde", serde(default = "default_true"))]
    pub allow_enabled: bool,
    /// Optional provenance note (e.g. remote refusal requested, or executed before remote refusal synced).
    #[cfg_attr(feature = "serde", serde(default))]
    pub remote_decision_note: Option<String>,
}

#[cfg(feature = "serde")]
fn default_true() -> bool {
    true
}

/// One visible turn in an Agent conversation transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentTurnRecord {
    pub id: String,
    pub run_id: Option<String>,
    pub seq: i64,
    /// `"user"` or `"assistant"`.
    pub role: String,
    pub text: String,
    pub thinking: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub server_searches: Vec<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub contexts: Vec<FrozenContextPill>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub calls: Vec<AgentToolCallRecord>,
    pub stop_reason: Option<String>,
    pub usage_label: Option<String>,
    pub created_label: String,
}

/// Summary row for the `agent.sessions` list.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentChatSummary {
    pub id: String,
    pub title: String,
    pub model: String,
    pub status: AgentRunStatus,
    pub last_preview: String,
    pub updated_ms: i64,
    pub updated_label: String,
    pub turn_count: usize,
    pub awaiting_approval: bool,
    pub last_error: Option<String>,
    /// True when excluded from sync via "Join & Download Only" (`agent_chat_sync_scope`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub sync_excluded: bool,
    /// Display name of the remote device owning a currently live/waiting run, if not this device.
    #[cfg_attr(feature = "serde", serde(default))]
    pub active_origin_label: Option<String>,
    /// Set when this chat was initiated programmatically by a custom panel (`ai.ask`).
    /// Hidden from the default `agent.sessions` list unless filtered with `@panel` or opened directly.
    #[cfg_attr(feature = "serde", serde(default))]
    pub panel_origin_slug: Option<String>,
    /// Mounted panel instance ID that initiated this chat (if initiated by a custom panel).
    #[cfg_attr(feature = "serde", serde(default))]
    pub panel_origin_id: Option<u64>,
}

/// Live streaming tail while an Anthropic SSE response is arriving.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentStreamTail {
    pub run_id: String,
    pub thinking: String,
    pub text: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub server_searches: Vec<String>,
}

/// Full hydrated transcript for an open `agent.session` chat.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentChatDetail {
    pub summary: AgentChatSummary,
    pub active_run_id: Option<String>,
    pub active_status: AgentRunStatus,
    pub active_stop_reason: Option<String>,
    pub active_error: Option<String>,
    pub turns: Vec<AgentTurnRecord>,
    pub stream_tail: Option<AgentStreamTail>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub active_run_is_remote: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub active_origin_device_name: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub sync_excluded: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub remote_cancel_requested: bool,
}

/// Pending user-approval request originating from a custom panel's `ai.ask()` run.
/// Hydrated directly by `AgentDb` and rendered as a Rust-owned native card outside JS control.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelApprovalItem {
    pub panel_id: u64,
    pub panel_slug: String,
    pub panel_title: String,
    pub transient: bool,
    pub from_user_gesture: bool,
    pub prompt_preview: String,
    pub chat_id: String,
    pub run_id: String,
    pub call_id: String,
    pub action_name: String,
    pub summary_label: String,
    pub input_fields: Vec<(String, String)>,
    pub input_json: String,
    pub allow_enabled: bool,
}

/// Full Agents cache hydrated from `superapp.db` into `DemoStore`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AgentHydration {
    pub chats: Vec<AgentChatSummary>,
    pub chat_details: Vec<AgentChatDetail>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub panel_approvals: Vec<PanelApprovalItem>,
    pub api_key_configured: bool,
    pub api_key_source: String,
    pub default_model: String,
    pub settings_status: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub local_device_id: String,
}

/// Unified context inspector payload (supports focused panel, live composer pill, or frozen sent pill).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InspectedContext {
    pub source_label: String,
    pub is_frozen: bool,
    pub key: PanelKey,
    pub kind_label: String,
    pub title: String,
    pub about: String,
    pub rendered_markdown: String,
    pub sql_queries: Vec<SqlQuery>,
    pub can_jump_to_panel: bool,
}

/// Option displayed in the inline `+ Context` (`⌘P`) open-panel picker inside the chat composer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelPickerOption {
    pub panel_id: u64,
    pub key: PanelKey,
    pub title: String,
    pub kind_label: String,
    pub location_label: String,
    pub already_attached: bool,
}

/// Deterministic content fingerprint (FNV-1a 64-bit, length-delimited) binding an approval card
/// for `mail.send_draft` to the exact effective outgoing draft contents inspected by the user
/// (recipients, subject, body, quoted reply/forward content, and attachment identities).
#[allow(clippy::too_many_arguments)]
pub fn mail_draft_fingerprint(
    from_address: &str,
    to: &str,
    cc: &str,
    subject: &str,
    body_plain: &str,
    include_quoted: bool,
    quoted_plain: &str,
    quoted_html: Option<&str>,
    attachment_identities: &[String],
) -> String {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET;
    let mut feed = |s: &str| {
        for &b in &(s.len() as u64).to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        for &b in s.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    };
    feed(from_address.trim());
    feed(to.trim());
    feed(cc.trim());
    feed(subject.trim());
    feed(body_plain);
    feed(if include_quoted { "1" } else { "0" });
    if include_quoted {
        feed(quoted_plain);
        feed(quoted_html.unwrap_or(""));
    }
    for a in attachment_identities {
        feed(a);
    }
    format!("{h:016x}")
}
