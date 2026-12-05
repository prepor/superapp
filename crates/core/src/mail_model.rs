//! Pure, platform-agnostic Mail domain model shared across `superapp-core`,
//! `superapp-mail` (SQLite/JMAP/Gmail runtime), `superapp-desktop`, and `superapp-android-jni`.

use crate::ui::{AttachmentChip, DocMode, RichDoc};

/// Supported mail providers for v1 of the Mail client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MailProviderKind {
    Gmail,
    Fastmail,
}

impl MailProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MailProviderKind::Gmail => "gmail",
            MailProviderKind::Fastmail => "fastmail",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MailProviderKind::Gmail => "Gmail",
            MailProviderKind::Fastmail => "Fastmail",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gmail" => Some(MailProviderKind::Gmail),
            "fastmail" | "jmap" => Some(MailProviderKind::Fastmail),
            _ => None,
        }
    }
}

/// 5-folder unified mailbox model plus server-synced Drafts view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MailFolder {
    #[default]
    Inbox,
    Archive,
    Sent,
    Spam,
    Trash,
    Drafts,
}

impl MailFolder {
    pub const ALL: [MailFolder; 6] = [
        MailFolder::Inbox,
        MailFolder::Archive,
        MailFolder::Sent,
        MailFolder::Spam,
        MailFolder::Trash,
        MailFolder::Drafts,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MailFolder::Inbox => "inbox",
            MailFolder::Archive => "archive",
            MailFolder::Sent => "sent",
            MailFolder::Spam => "spam",
            MailFolder::Trash => "trash",
            MailFolder::Drafts => "drafts",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            MailFolder::Inbox => "inbox",
            MailFolder::Archive => "archive",
            MailFolder::Sent => "sent",
            MailFolder::Spam => "spam",
            MailFolder::Trash => "trash",
            MailFolder::Drafts => "drafts",
        }
    }

    pub fn from_arg(arg: &str) -> Self {
        match arg.trim().to_ascii_lowercase().as_str() {
            "archive" | "archived" | "all" => MailFolder::Archive,
            "sent" => MailFolder::Sent,
            "spam" | "junk" => MailFolder::Spam,
            "trash" | "bin" | "deleted" => MailFolder::Trash,
            "drafts" | "draft" => MailFolder::Drafts,
            _ => MailFolder::Inbox,
        }
    }

    pub fn next_cycle(self) -> Self {
        match self {
            MailFolder::Inbox => MailFolder::Archive,
            MailFolder::Archive => MailFolder::Sent,
            MailFolder::Sent => MailFolder::Drafts,
            MailFolder::Drafts => MailFolder::Spam,
            MailFolder::Spam => MailFolder::Trash,
            MailFolder::Trash => MailFolder::Inbox,
        }
    }
}

/// Verified sending identity / alias (`Gmail sendAs` or `Fastmail Identity`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailAlias {
    pub id: String,
    pub account_id: String,
    pub remote_id: String,
    pub email: String,
    pub display_name: String,
    pub is_default: bool,
}

impl MailAlias {
    pub fn formatted_from(&self) -> String {
        if self.display_name.trim().is_empty() {
            self.email.clone()
        } else {
            format!("{} <{}>", self.display_name.trim(), self.email.trim())
        }
    }
}

/// Per-account live synchronization phase surfaced in `mail.inbox` and `mail.accounts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MailSyncPhase {
    #[default]
    Idle,
    Syncing,
    Backfilling,
    Error,
}

/// Connected mail account state (secrets live strictly in OS Keychain / Keystore, never here).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailAccount {
    pub id: String,
    pub provider: MailProviderKind,
    pub email: String,
    pub display_name: String,
    pub last_synced_label: String,
    pub syncing: bool,
    pub last_error: Option<String>,
    pub aliases: Vec<MailAlias>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub sync_phase: MailSyncPhase,
    #[cfg_attr(feature = "serde", serde(default))]
    pub synced_messages: u64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub synced_threads: u64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub remote_total: Option<u64>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub backfill_done: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub pending_ops: u64,
    /// Verified immutable Google OpenID subject (`sub`), empty for Fastmail or legacy unmigrated rows.
    #[cfg_attr(feature = "serde", serde(default))]
    pub google_sub: String,
    /// Space-separated granted Google OAuth scopes (empty for Fastmail).
    #[cfg_attr(feature = "serde", serde(default))]
    pub granted_scopes: String,
    /// Whether Mail service is enabled on this connection (defaults true for legacy rows).
    #[cfg_attr(feature = "serde", serde(default = "default_true_mail_acct"))]
    pub mail_enabled: bool,
    /// Whether Google Calendar service is enabled on this connection.
    #[cfg_attr(feature = "serde", serde(default))]
    pub calendar_enabled: bool,
    /// Most recent Calendar sync error on this account, if any.
    #[cfg_attr(feature = "serde", serde(default))]
    pub calendar_last_error: Option<String>,
}

#[cfg(feature = "serde")]
fn default_true_mail_acct() -> bool {
    true
}

impl MailAccount {
    pub fn supports_calendar(&self) -> bool {
        self.provider == MailProviderKind::Gmail
    }

    pub fn has_calendar_scopes(&self) -> bool {
        if self.provider != MailProviderKind::Gmail {
            return false;
        }
        let scopes = self.granted_scopes.as_str();
        if scopes.split_whitespace().any(|s| s == "https://www.googleapis.com/auth/calendar") {
            return true;
        }
        let has_list = scopes
            .split_whitespace()
            .any(|s| s == "https://www.googleapis.com/auth/calendar.calendarlist.readonly");
        let has_events = scopes
            .split_whitespace()
            .any(|s| s == "https://www.googleapis.com/auth/calendar.events");
        let has_fb = scopes
            .split_whitespace()
            .any(|s| s == "https://www.googleapis.com/auth/calendar.events.freebusy");
        has_list && has_events && has_fb
    }

    pub fn has_mail_scopes(&self) -> bool {
        match self.provider {
            MailProviderKind::Fastmail => true,
            MailProviderKind::Gmail => {
                let scopes = self.granted_scopes.as_str();
                if scopes.is_empty() {
                    // Legacy pre-shared-accounts Gmail connections already held Mail scopes.
                    return self.mail_enabled;
                }
                scopes.split_whitespace().any(|s| {
                    s == "https://mail.google.com/"
                        || s == "https://www.googleapis.com/auth/gmail.modify"
                })
            }
        }
    }
}

/// Inline MIME part referenced via `cid:` inside rich HTML emails and preserved on reply/forward.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailInlinePart {
    pub content_id: String,
    pub mime_type: String,
    pub local_path: String,
}

/// Full message record inside a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailMessageRecord {
    pub id: String,
    pub thread_id: String,
    pub account_id: String,
    pub remote_message_id: String,
    pub rfc_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub from_name: String,
    pub from_email: String,
    pub reply_to: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub date_ms: i64,
    pub date_label: String,
    pub unread: bool,
    pub starred: bool,
    pub is_draft: bool,
    pub body_plain: String,
    pub has_html: bool,
    pub reader_doc: Option<RichDoc>,
    pub original_doc: Option<RichDoc>,
    pub attachments: Vec<AttachmentChip>,
    pub inline_parts: Vec<MailInlinePart>,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
}

impl MailMessageRecord {
    pub fn doc_for_mode(&self, mode: DocMode) -> RichDoc {
        match mode {
            DocMode::Original => self
                .original_doc
                .clone()
                .or_else(|| self.reader_doc.clone())
                .unwrap_or_else(|| RichDoc::plain_text(&self.body_plain)),
            DocMode::Reader => self
                .reader_doc
                .clone()
                .unwrap_or_else(|| RichDoc::plain_text(&self.body_plain)),
        }
    }

    pub fn has_unsubscribe(&self) -> bool {
        self.list_unsubscribe
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Thread record shown in `mail.inbox` and opened in `mail.thread`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailThreadRecord {
    pub id: String,
    pub account_id: String,
    pub account_label: String,
    pub remote_thread_id: String,
    pub folder: MailFolder,
    pub subject: String,
    pub snippet: String,
    pub from_name: String,
    pub from_email: String,
    pub last_message_at: i64,
    pub time_label: String,
    pub unread: bool,
    pub starred: bool,
    pub has_attachments: bool,
    pub has_draft: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub message_count: u32,
    #[cfg_attr(feature = "serde", serde(default))]
    pub messages_loaded: bool,
    pub messages: Vec<MailMessageRecord>,
}

/// Kind of preserved rich quote attached to a reply or forward draft.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum QuotedKind {
    #[default]
    None,
    Reply,
    Forward,
}

/// Immutable preserved original message payload carried by a Reply or Forward draft so
/// plain-text editing never destroys rich HTML newsletters, tables, or inline `cid:` images.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QuotedRichContent {
    pub kind: QuotedKind,
    /// Human-readable attribution line ("On …, Alice wrote:" or "---------- Forwarded message ----------...").
    pub header: String,
    /// Clean plain-text fallback quote (prefixed with `> ` for replies, verbatim for forwards).
    pub plain: String,
    /// Sanitized original HTML preserved inside `<div class="gmail_quote">` when sending.
    pub html: Option<String>,
    /// Pre-parsed native preview shown in the collapsible quote block below the draft editor.
    pub preview_doc: Option<RichDoc>,
    /// Inline `cid:` images referenced by `html` that must ride in `multipart/related`.
    pub inline_parts: Vec<MailInlinePart>,
    /// Source message id (used when fetching missing forwarded attachments).
    pub source_message_id: Option<String>,
}

/// Lifecycle state of a draft / queued outbox send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DraftLifecycle {
    #[default]
    Editing,
    SyncingDraft,
    SavedServer,
    QueuedSend,
    Sending,
    Sent,
    Failed,
}

/// Complete draft record synced between local SQLite, `mail.draft` UI, and server Drafts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailDraftRecord {
    pub id: String,
    pub account_id: String,
    pub alias_id: String,
    pub from_address: String,
    pub from_name: String,
    pub remote_draft_id: Option<String>,
    pub remote_thread_id: Option<String>,
    pub thread_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body_plain: String,
    pub quoted: QuotedRichContent,
    pub include_quoted: bool,
    pub attachments: Vec<AttachmentChip>,
    pub forwarding_attachments_pending: bool,
    pub lifecycle: DraftLifecycle,
    pub send_after_ms: Option<u64>,
    pub last_error: Option<String>,
}

impl MailDraftRecord {
    pub fn has_rich_quote(&self) -> bool {
        self.include_quoted
            && self.quoted.kind != QuotedKind::None
            && (self.quoted.html.is_some() || !self.quoted.plain.is_empty())
    }
}

/// Parsed RFC 6068 `mailto:` URI payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailtoPayload {
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
}

/// Snapshot hydrated from `crates/mail` SQLite into `superapp-core` for live rendering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MailHydration {
    pub live_mode: bool,
    pub accounts: Vec<MailAccount>,
    pub threads: Vec<MailThreadRecord>,
    pub drafts: Vec<MailDraftRecord>,
    pub known_contacts: Vec<String>,
    pub syncing: bool,
}

impl MailHydration {
    pub fn all_aliases(&self) -> impl Iterator<Item = &MailAlias> {
        self.accounts.iter().flat_map(|a| a.aliases.iter())
    }
}
