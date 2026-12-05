//! Production Mail application panels:
//! - `mail.inbox` (5-folder unified mailbox + Drafts, live Gmail/Fastmail & demo fallback)
//! - `mail.thread` (Omamail-based Reader/Original `V` toggle, collapsible messages & quotes,
//!   attachments, `O` open HTML in browser, `X` 1-click List-Unsubscribe, Rich Reply/Forward)
//! - `mail.draft` (From alias picker, To/Cc autocomplete, Subject, Attachments, plain-text Editor,
//!   preserved rich Reply/Forward quote preview, server draft sync, 10s Undo-Send)
//! - `mail.accounts` (Connected Gmail & Fastmail accounts, sync status, disconnect)
//! - `mail.account_setup` (Fastmail JMAP API token / Gmail OAuth 2.0 PKCE setup form)

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LOCAL_DRAFT_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn allocate_unique_draft_id(prefix: &str, store: &DemoStore) -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    loop {
        let seq = NEXT_LOCAL_DRAFT_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("{prefix}-{ts}-{seq}");
        if !store.mail.drafts.iter().any(|d| d.id == candidate) {
            return candidate;
        }
    }
}

use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::mail_model::{
    DraftLifecycle, MailDraftRecord, MailFolder, MailProviderKind, MailSyncPhase, MailThreadRecord,
    QuotedKind, QuotedRichContent,
};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Brick, DocBlock, FeedEntry, FormField, InlineStat, MetaEntry, NavTarget, RichDoc,
    SelectOption, TextKind, TextRunBlock, Tone, UiDocument,
};

use super::{
    ActionOutcome, DemoStore, PanelInstance, PanelState, dedup_preserve_order, empty_panel_view,
    sql_escape,
};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "mail.inbox" => {
            let folder = MailFolder::from_arg(&key.arg);
            let placeholder = if store.mail_live_mode {
                "Filter (@in: @account: @unread @has:attachment @from:)"
            } else {
                "Filter (@unread @from:)"
            };
            (
                PanelWidth::new(5),
                PanelState::MailInbox {
                    folder,
                    list: ListState::new(folder.as_str(), placeholder),
                },
            )
        }
        "mail.thread" => (
            PanelWidth::new(6),
            PanelState::MailThread {
                thread_id: key.arg.clone(),
                expanded_msgs: HashMap::new(),
                expanded_quotes: HashSet::new(),
            },
        ),
        "mail.accounts" | "accounts.list" => (
            PanelWidth::new(5),
            PanelState::MailAccounts {
                list: ListState::new("accounts", "Filter accounts..."),
            },
        ),
        "accounts.detail" => (
            PanelWidth::new(5),
            PanelState::AccountDetail {
                account_id: key.arg.clone(),
                confirm_disconnect: false,
            },
        ),
        "mail.account_setup" | "accounts.setup" => {
            let (provider, enable_mail, enable_calendar, reconnect_account_id) =
                if let Some(aid) = key.arg.strip_prefix("reconnect_mail:") {
                    let existing = store.mail.accounts.iter().find(|a| a.id == aid);
                    let cal_on = existing.is_some_and(|a| a.calendar_enabled);
                    (MailProviderKind::Gmail, true, cal_on, Some(aid.to_string()))
                } else if let Some(aid) = key.arg.strip_prefix("reconnect:") {
                    let existing = store.mail.accounts.iter().find(|a| a.id == aid);
                    let mail_on = existing.is_none_or(|a| a.mail_enabled);
                    (MailProviderKind::Gmail, mail_on, true, Some(aid.to_string()))
                } else if key.arg.eq_ignore_ascii_case("google")
                    || key.arg.eq_ignore_ascii_case("google_both")
                {
                    (MailProviderKind::Gmail, true, true, None)
                } else if key.arg.eq_ignore_ascii_case("gmail") {
                    (MailProviderKind::Gmail, true, false, None)
                } else if key.arg.eq_ignore_ascii_case("google_calendar") {
                    (MailProviderKind::Gmail, false, true, None)
                } else {
                    (MailProviderKind::Fastmail, true, false, None)
                };
            (
                PanelWidth::new(5),
                PanelState::MailAccountSetup {
                    provider,
                    token_or_client_id: String::new(),
                    client_secret: String::new(),
                    display_name: provider.label().to_string(),
                    enable_mail,
                    enable_calendar,
                    reconnect_account_id,
                    submitted: false,
                },
            )
        }
        _ => {
            let draft = build_initial_draft(&key.arg, store);
            let sent = matches!(
                draft.lifecycle,
                DraftLifecycle::Sent | DraftLifecycle::QueuedSend | DraftLifecycle::Sending
            );
            let body = draft.body_plain.clone();
            // Apple Mail / Gmail-style quote default:
            // - Forward: expanded so the user sees what is being forwarded.
            // - Short plain-text Reply: expanded directly under the compose area like Mail.app.
            // - Rich HTML / long thread Reply: collapsed quietly behind `⋯ On ..., Sender wrote:`.
            let quote_expanded = match draft.quoted.kind {
                QuotedKind::Forward => true,
                QuotedKind::Reply => {
                    draft.quoted.html.is_none() && draft.quoted.plain.chars().count() <= 1500
                }
                QuotedKind::None => false,
            };
            (
                PanelWidth::new(6),
                PanelState::MailDraft {
                    draft: Box::new(draft),
                    body: LocalUndoStack::new(body),
                    sent,
                    dirty: false,
                    quote_expanded,
                    undo_requested: false,
                    restore_state: super::DraftRestoreState::Ready,
                },
            )
        }
    }
}

fn default_alias(store: &DemoStore, preferred_account: Option<&str>) -> (String, String, String, String) {
    let chosen = preferred_account
        .and_then(|aid| {
            store
                .mail
                .all_aliases()
                .find(|a| a.account_id == aid && a.is_default)
                .or_else(|| store.mail.all_aliases().find(|a| a.account_id == aid))
        })
        .or_else(|| store.mail.all_aliases().find(|a| a.is_default))
        .or_else(|| store.mail.all_aliases().next());
    if let Some(a) = chosen {
        (
            a.account_id.clone(),
            a.id.clone(),
            a.email.clone(),
            a.display_name.clone(),
        )
    } else if let Some(acc) = store.mail.accounts.first() {
        (
            acc.id.clone(),
            String::new(),
            acc.email.clone(),
            acc.display_name.clone(),
        )
    } else {
        (String::new(), String::new(), String::new(), String::new())
    }
}

fn build_initial_draft(arg: &str, store: &DemoStore) -> MailDraftRecord {
    // 1. Existing hydrated draft (`draft:<id>`)
    if let Some(did) = arg.strip_prefix("draft:")
        && let Some(existing) = store.mail.drafts.iter().find(|d| d.id == did)
    {
        return existing.clone();
    }

    let draft_id = allocate_unique_draft_id("draft-local", store);

    // 2. Live mode reply fallback or new compose
    if store.mail_live_mode {
        if let Some(t) = store.mail.threads.iter().find(|t| t.id == arg) {
            let (account_id, alias_id, from_address, from_name) =
                default_alias(store, Some(&t.account_id));
            let subject = if t.subject.to_ascii_lowercase().starts_with("re:") {
                t.subject.clone()
            } else {
                format!("Re: {}", t.subject)
            };
            let last_msg = t
                .messages
                .iter()
                .rev()
                .find(|m| !m.is_draft)
                .or_else(|| t.messages.last());
            return MailDraftRecord {
                id: draft_id,
                account_id,
                alias_id,
                from_address,
                from_name,
                remote_draft_id: None,
                remote_thread_id: Some(t.remote_thread_id.clone()),
                thread_id: Some(t.id.clone()),
                in_reply_to: last_msg.and_then(|m| m.rfc_message_id.clone()),
                references: last_msg.and_then(|m| m.references.clone()),
                to: t.from_email.clone(),
                cc: String::new(),
                subject,
                body_plain: String::new(),
                include_quoted: false,
                quoted: QuotedRichContent::default(),
                attachments: Vec::new(),
                forwarding_attachments_pending: false,
                lifecycle: DraftLifecycle::Editing,
                send_after_ms: None,
                last_error: None,
            };
        }
        let (account_id, alias_id, from_address, from_name) = default_alias(store, None);
        let to = arg.strip_prefix("to:").unwrap_or("").to_string();
        return MailDraftRecord {
            id: draft_id,
            account_id,
            alias_id,
            from_address,
            from_name,
            remote_draft_id: None,
            remote_thread_id: None,
            thread_id: None,
            in_reply_to: None,
            references: None,
            to,
            cc: String::new(),
            subject: String::new(),
            body_plain: String::new(),
            include_quoted: false,
            quoted: QuotedRichContent::default(),
            attachments: Vec::new(),
            forwarding_attachments_pending: false,
            lifecycle: DraftLifecycle::Editing,
            send_after_ms: None,
            last_error: None,
        };
    }

    // 3. Demo mode (preserves all deterministic demo & E2E tests)
    let (to, subject, body) = if let Some(t) = store.threads.iter().find(|t| t.id == arg) {
        (
            t.from_email.clone(),
            format!("Re: {}", t.subject),
            format!(
                "Hi {},\n\nIterating on the v2 prototype now.\n",
                t.from_name.split_whitespace().next().unwrap_or("there")
            ),
        )
    } else if let Some(recipient) = arg.strip_prefix("to:") {
        let first_name = store
            .mail
            .threads
            .iter()
            .find(|t| t.from_email.eq_ignore_ascii_case(recipient))
            .and_then(|t| t.from_name.split_whitespace().next())
            .or_else(|| {
                store
                    .threads
                    .iter()
                    .find(|t| t.from_email.eq_ignore_ascii_case(recipient))
                    .and_then(|t| t.from_name.split_whitespace().next())
            })
            .unwrap_or("there");
        (
            recipient.to_string(),
            "Superapp v2 — Follow-up".into(),
            format!("Hi {},\n\n", first_name),
        )
    } else if let Some(group) = arg.strip_prefix("group:") {
        (
            group.to_string(),
            "Superapp v2 — Update".into(),
            "Sharing the latest progress across the team.\n".into(),
        )
    } else {
        (
            "elena@atelier.studio".into(),
            "Superapp v2 — Review".into(),
            "Notes on the semantic UI language and live sidebar.\n".into(),
        )
    };
    MailDraftRecord {
        id: draft_id,
        account_id: "demo".into(),
        alias_id: "demo".into(),
        from_address: "you@superapp.dev".into(),
        from_name: "You".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to,
        cc: String::new(),
        subject,
        body_plain: body,
        include_quoted: false,
        quoted: QuotedRichContent::default(),
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::MailInbox { folder, .. } => folder.as_str().to_string(),
        PanelState::MailThread { thread_id, .. } => {
            if store.mail_live_mode {
                store
                    .mail
                    .threads
                    .iter()
                    .find(|t| t.id == *thread_id)
                    .map(|t| t.subject.clone())
                    .unwrap_or_else(|| "Thread not found".into())
            } else {
                store
                    .threads
                    .iter()
                    .find(|t| t.id == *thread_id)
                    .map(|t| t.subject.clone())
                    .unwrap_or_else(|| "Thread not found".into())
            }
        }
        PanelState::MailDraft {
            draft,
            restore_state,
            ..
        } => match restore_state {
            super::DraftRestoreState::Loading => "loading draft".into(),
            super::DraftRestoreState::Missing => "draft unavailable".into(),
            super::DraftRestoreState::Ready => {
                if draft.subject.trim().is_empty() {
                    "new draft".into()
                } else {
                    draft.subject.clone()
                }
            }
        },
        PanelState::MailAccounts { .. } => "accounts".into(),
        PanelState::AccountDetail { account_id, .. } => store
            .mail
            .accounts
            .iter()
            .find(|a| a.id == *account_id)
            .map(|a| a.email.clone())
            .unwrap_or_else(|| "account".into()),
        PanelState::MailAccountSetup { provider, .. } => {
            format!("connect {}", provider.label().to_ascii_lowercase())
        }
        _ => "mail".into(),
    }
}

pub(super) fn inbox_list_source(
    folder: MailFolder,
    filter_text: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    if store.mail_live_mode {
        return live_inbox_list_source(folder, filter_text, store);
    }
    demo_inbox_list_source(folder, store)
}

fn demo_inbox_list_source(folder: MailFolder, store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .threads
        .iter()
        .filter(|t| match folder {
            MailFolder::Archive => t.archived,
            MailFolder::Inbox => !t.archived,
            _ => false,
        })
        .map(|t| {
            let snippet = t.messages.last().map(|m| m.body.as_str()).unwrap_or("");
            let mut row = ListRow::new(&t.id, &t.subject)
                .subtitle(format!("{} — {}", t.from_name, snippet))
                .meta(&t.time)
                .unread(t.unread)
                .target(NavTarget::new("mail.thread", &t.id, &t.subject))
                .search_blob(format!("{} {} {}", t.from_email, t.from_name, snippet))
                .with_bool_tag("unread", t.unread)
                .with_field_tag("from", &t.from_name)
                .with_field_tag("from", &t.from_email);
            if let Some(tag) = &t.tag {
                row = row.badge(tag, Tone::Neutral).with_field_tag("tag", tag);
            }
            row
        })
        .collect();
    let senders = dedup_preserve_order(
        store
            .threads
            .iter()
            .filter(|t| !t.archived)
            .map(|t| {
                t.from_name
                    .split_whitespace()
                    .next()
                    .unwrap_or(&t.from_name)
                    .to_string()
            }),
    );
    let tags = vec![
        FilterTagDef::boolean("unread", "Unread threads"),
        FilterTagDef::valued("from", "Sender", senders),
        FilterTagDef::valued(
            "tag",
            "Category",
            vec![
                "Design".into(),
                "Engine".into(),
                "Architecture".into(),
                "Data".into(),
            ],
        ),
    ];
    (rows, tags)
}

fn live_inbox_list_source(
    folder: MailFolder,
    filter_text: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let multi_account = store.mail.accounts.len() > 1;
    let explicit_in = filter_text.to_ascii_lowercase().contains("@in:");

    if folder == MailFolder::Drafts && !explicit_in {
        let rows = store
            .mail
            .drafts
            .iter()
            .map(|d| {
                let subj = if d.subject.trim().is_empty() {
                    "(no subject)"
                } else {
                    d.subject.as_str()
                };
                let to_disp = if d.to.trim().is_empty() {
                    "(no recipient)"
                } else {
                    d.to.as_str()
                };
                let status = match d.lifecycle {
                    DraftLifecycle::Editing => "local",
                    DraftLifecycle::SyncingDraft => "syncing",
                    DraftLifecycle::SavedServer => "saved",
                    DraftLifecycle::QueuedSend => "sending (10s)",
                    DraftLifecycle::Sending => "sending",
                    DraftLifecycle::Sent => "sent",
                    DraftLifecycle::Failed => "failed",
                };
                let mut row = ListRow::new(&d.id, subj)
                    .subtitle(format!("To: {} — {}", to_disp, d.body_plain.lines().next().unwrap_or("")))
                    .meta(status)
                    .target(NavTarget::new("mail.draft", format!("draft:{}", d.id), subj))
                    .search_blob(format!("{} {} {} {}", d.to, d.cc, d.subject, d.body_plain))
                    .with_bool_tag("draft", true)
                    .with_field_tag("in", "drafts");
                if d.has_rich_quote() {
                    row = row.badge("rich", Tone::Neutral);
                }
                row
            })
            .collect();
        let tags = vec![
            FilterTagDef::boolean("draft", "Unsent drafts"),
            FilterTagDef::valued(
                "in",
                "Folder",
                MailFolder::ALL.iter().map(|f| f.as_str().into()).collect(),
            ),
        ];
        return (rows, tags);
    }

    let fts_set: Option<HashSet<&str>> = store
        .mail_fts_matches
        .as_ref()
        .map(|ids| ids.iter().map(String::as_str).collect());
    let fts_free_text: String = filter_text
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ");

    let rows = store
        .mail
        .threads
        .iter()
        .filter(|t| {
            if explicit_in {
                true
            } else {
                t.folder == folder
            }
        })
        .map(|t| {
            let mut body_blob = String::new();
            for m in &t.messages {
                if body_blob.len() < 1600 {
                    body_blob.push(' ');
                    body_blob.push_str(&m.body_plain.chars().take(600).collect::<String>());
                }
            }
            let fts_boost = if !fts_free_text.is_empty()
                && fts_set.as_ref().is_some_and(|set| set.contains(t.id.as_str()))
            {
                format!(" {fts_free_text}")
            } else {
                String::new()
            };
            let has_draft = t.has_draft || !find_thread_drafts(store, t).is_empty();
            let mut row = ListRow::new(&t.id, &t.subject)
                .subtitle(format!("{} — {}", t.from_name, t.snippet))
                .meta(&t.time_label)
                .unread(t.unread)
                .target(NavTarget::new("mail.thread", &t.id, &t.subject))
                .search_blob(format!(
                    "{} {} {} {}{}{}",
                    t.from_email,
                    t.from_name,
                    t.account_label,
                    t.snippet,
                    body_blob,
                    fts_boost
                ))
                .with_bool_tag("unread", t.unread)
                .with_bool_tag("draft", has_draft)
                .with_field_tag("in", t.folder.as_str())
                .with_field_tag("in", "all")
                .with_field_tag("account", &t.account_label)
                .with_field_tag("from", &t.from_name)
                .with_field_tag("from", &t.from_email);
            if t.has_attachments {
                row = row.with_field_tag("has", "attachment");
            }
            if has_draft {
                row = row.badge("draft", Tone::Alert);
            } else if t.has_attachments {
                row = row.badge("att", Tone::Neutral);
            } else if multi_account {
                row = row.badge(&t.account_label, Tone::Neutral);
            }
            let non_draft_count = if t.messages_loaded {
                t.messages.iter().filter(|m| !m.is_draft).count()
            } else if t.has_draft {
                t.message_count.saturating_sub(1) as usize
            } else {
                t.message_count as usize
            };
            if non_draft_count > 1 {
                row = row.meta(format!("{} · {}", non_draft_count, t.time_label));
            }
            row
        })
        .collect();

    let account_labels = dedup_preserve_order(
        store
            .mail
            .accounts
            .iter()
            .map(|a| a.display_name.clone()),
    );
    let senders = dedup_preserve_order(
        store
            .mail
            .threads
            .iter()
            .take(80)
            .map(|t| {
                t.from_name
                    .split_whitespace()
                    .next()
                    .unwrap_or(&t.from_name)
                    .to_string()
            }),
    );
    let tags = vec![
        FilterTagDef::valued(
            "in",
            "Folder",
            vec![
                "inbox".into(),
                "archive".into(),
                "sent".into(),
                "drafts".into(),
                "spam".into(),
                "trash".into(),
                "all".into(),
            ],
        ),
        FilterTagDef::valued("account", "Account", account_labels),
        FilterTagDef::boolean("unread", "Unread threads"),
        FilterTagDef::valued("has", "Contains", vec!["attachment".into()]),
        FilterTagDef::boolean("draft", "Has draft"),
        FilterTagDef::valued("from", "Sender", senders),
    ];
    (rows, tags)
}

fn draft_status_label(lc: DraftLifecycle) -> &'static str {
    match lc {
        DraftLifecycle::Editing => "Unsent draft · local",
        DraftLifecycle::SyncingDraft => "Unsent draft · saving",
        DraftLifecycle::SavedServer => "Unsent draft · saved",
        DraftLifecycle::QueuedSend => "Sending (10s)…",
        DraftLifecycle::Sending => "Sending…",
        DraftLifecycle::Sent => "Sent",
        DraftLifecycle::Failed => "Unsent draft · send failed",
    }
}

fn find_thread_drafts<'a>(
    store: &'a DemoStore,
    t: &MailThreadRecord,
) -> Vec<&'a MailDraftRecord> {
    store
        .mail
        .drafts
        .iter()
        .filter(|d| {
            if d.lifecycle == DraftLifecycle::Sent {
                return false;
            }
            if d.thread_id.as_deref() == Some(t.id.as_str()) {
                return true;
            }
            if d.account_id == t.account_id
                && !t.remote_thread_id.is_empty()
                && d.remote_thread_id.as_deref() == Some(t.remote_thread_id.as_str())
            {
                return true;
            }
            if d.account_id == t.account_id
                && let Some(ref rdid) = d.remote_draft_id
                && t.messages
                    .iter()
                    .any(|m| m.is_draft && m.remote_message_id == *rdid)
            {
                return true;
            }
            false
        })
        .collect()
}

/// Immediately removes a discarded draft from in-memory `store.mail.drafts` and strips any
/// matching unsent `is_draft` message from parent threads so Inbox/Thread/Drafts update at 0ms.
pub(crate) fn remove_draft_optimistically(
    store: &mut DemoStore,
    draft_id: &str,
    remote_draft_id: Option<&str>,
) {
    let mut remote_ids: Vec<String> = Vec::new();
    if let Some(rid) = remote_draft_id.filter(|s| !s.trim().is_empty()) {
        remote_ids.push(rid.to_string());
    }
    let mut touched_tids: Vec<String> = Vec::new();
    store.mail.drafts.retain(|d| {
        let matches = d.id == draft_id
            || (remote_draft_id.is_some()
                && d.remote_draft_id.as_deref() == remote_draft_id);
        if matches {
            if let Some(ref rid) = d.remote_draft_id
                && !rid.trim().is_empty()
                && !remote_ids.contains(rid)
            {
                remote_ids.push(rid.clone());
            }
            if let Some(ref tid) = d.thread_id {
                touched_tids.push(tid.clone());
            }
            false
        } else {
            true
        }
    });

    for t in &mut store.mail.threads {
        let before = t.messages.len();
        if !remote_ids.is_empty() {
            t.messages.retain(|m| {
                !(m.is_draft && remote_ids.contains(&m.remote_message_id))
            });
        }
        let msg_removed = t.messages.len() != before;
        let touched = msg_removed || touched_tids.contains(&t.id);
        if touched {
            let has_remaining_msg_draft = t.messages.iter().any(|m| m.is_draft);
            let has_remaining_store_draft = store.mail.drafts.iter().any(|d| {
                d.lifecycle != DraftLifecycle::Sent
                    && (d.thread_id.as_deref() == Some(t.id.as_str())
                        || (d.account_id == t.account_id
                            && !t.remote_thread_id.is_empty()
                            && d.remote_thread_id.as_deref()
                                == Some(t.remote_thread_id.as_str())))
            });
            t.has_draft = has_remaining_msg_draft || has_remaining_store_draft;
        }
    }
}

fn find_draft_for_message<'a>(
    store: &'a DemoStore,
    t: &MailThreadRecord,
    m: &crate::mail_model::MailMessageRecord,
    thread_drafts: &[&'a MailDraftRecord],
) -> Option<&'a MailDraftRecord> {
    // 1. Exact remote_draft_id == remote_message_id match (JMAP / Fastmail).
    if let Some(d) = thread_drafts
        .iter()
        .copied()
        .find(|d| d.account_id == t.account_id && d.remote_draft_id.as_deref() == Some(m.remote_message_id.as_str()))
    {
        return Some(d);
    }
    // 2. Same in_reply_to match (Gmail where remote_draft_id != remote_message_id).
    if let Some(ref irt) = m.in_reply_to
        && !irt.is_empty()
        && let Some(d) = thread_drafts
            .iter()
            .copied()
            .find(|d| d.in_reply_to.as_deref() == Some(irt.as_str()))
    {
        return Some(d);
    }
    // 3. Single active draft on this thread.
    if thread_drafts.len() == 1 {
        return Some(thread_drafts[0]);
    }
    // 4. Fallback scan across all store drafts by remote_draft_id.
    store.mail.drafts.iter().find(|d| {
        d.lifecycle != DraftLifecycle::Sent
            && d.account_id == t.account_id
            && d.remote_draft_id.as_deref() == Some(m.remote_message_id.as_str())
    })
}

fn strip_trailing_plain_quote(body: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('>')
            || (trimmed.starts_with("On ") && trimmed.ends_with("wrote:"))
            || trimmed == "---------- Forwarded message ---------"
        {
            break;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn aggregate_sync_stat(store: &DemoStore) -> Option<InlineStat> {
    if store.mail.accounts.is_empty() {
        return None;
    }
    let any_error = store
        .mail
        .accounts
        .iter()
        .any(|a| a.last_error.is_some() || a.sync_phase == MailSyncPhase::Error);
    if any_error {
        return Some(InlineStat {
            value: "sync error".into(),
            label: "press ⇧A".into(),
            tone: Tone::Alert,
        });
    }
    let total_synced: u64 = store.mail.accounts.iter().map(|a| a.synced_messages).sum();
    let total_remote: u64 = store
        .mail
        .accounts
        .iter()
        .filter_map(|a| a.remote_total)
        .sum();
    let pending_ops: u64 = store.mail.accounts.iter().map(|a| a.pending_ops).sum();
    let any_backfilling = store
        .mail
        .accounts
        .iter()
        .any(|a| a.sync_phase == MailSyncPhase::Backfilling || (!a.backfill_done && store.mail.syncing));
    let any_checking = store.mail.syncing
        || store
            .mail
            .accounts
            .iter()
            .any(|a| a.sync_phase == MailSyncPhase::Syncing);
    let any_incomplete = store.mail.accounts.iter().any(|a| !a.backfill_done);

    if any_backfilling {
        if total_remote > 0 {
            let shown_total = total_remote.max(total_synced);
            let pct = ((total_synced * 100) / shown_total.max(1)).min(99);
            return Some(InlineStat {
                value: format!("{} / {}", format_count(total_synced), format_count(shown_total)),
                label: format!("syncing {pct}%"),
                tone: Tone::Signal,
            });
        }
        return Some(InlineStat {
            value: format_count(total_synced),
            label: "syncing…".into(),
            tone: Tone::Signal,
        });
    }
    if any_checking {
        return Some(InlineStat {
            value: format_count(total_synced),
            label: "checking…".into(),
            tone: Tone::Signal,
        });
    }
    if any_incomplete {
        let shown_total = total_remote.max(total_synced);
        let value = if shown_total > 0 {
            format!("{} / {}", format_count(total_synced), format_count(shown_total))
        } else {
            format_count(total_synced)
        };
        return Some(InlineStat {
            value,
            label: "sync paused · R".into(),
            tone: Tone::Signal,
        });
    }
    if pending_ops > 0 {
        return Some(InlineStat {
            value: format!("{} queued", pending_ops),
            label: "offline".into(),
            tone: Tone::Signal,
        });
    }
    let last_label = store
        .mail
        .accounts
        .iter()
        .map(|a| a.last_synced_label.as_str())
        .find(|s| !s.is_empty() && *s != "Never")
        .unwrap_or("up to date");
    Some(InlineStat {
        value: format_count(total_synced),
        label: format!("synced · {last_label}"),
        tone: Tone::Neutral,
    })
}

pub(super) fn accounts_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .mail
        .accounts
        .iter()
        .map(|acc| {
            let pending_suffix = if acc.pending_ops > 0 {
                format!(" · {} queued", acc.pending_ops)
            } else {
                String::new()
            };
            let (sub, badge_label, badge_tone) = if let Some(ref err) = acc.last_error {
                (
                    format!("{} · Error: {}", acc.email, err),
                    "error".to_string(),
                    Tone::Alert,
                )
            } else if acc.sync_phase == MailSyncPhase::Backfilling
                || (!acc.backfill_done && (acc.syncing || store.mail.syncing))
            {
                let progress = if let Some(total) = acc.remote_total.filter(|&t| t > 0) {
                    let shown_total = total.max(acc.synced_messages);
                    let pct = ((acc.synced_messages * 100) / shown_total.max(1)).min(99);
                    format!(
                        "Syncing history {} / {} ({}%)",
                        format_count(acc.synced_messages),
                        format_count(shown_total),
                        pct
                    )
                } else {
                    format!("Syncing history · {} msgs", format_count(acc.synced_messages))
                };
                (
                    format!("{} · {}{}", acc.email, progress, pending_suffix),
                    "syncing".to_string(),
                    Tone::Signal,
                )
            } else if acc.sync_phase == MailSyncPhase::Syncing || acc.syncing || store.mail.syncing
            {
                (
                    format!(
                        "{} · Checking updates · {} msgs{}",
                        acc.email,
                        format_count(acc.synced_messages),
                        pending_suffix
                    ),
                    "checking".to_string(),
                    Tone::Signal,
                )
            } else if !acc.backfill_done {
                let total_str = acc
                    .remote_total
                    .filter(|&t| t > 0)
                    .map(|t| format!(" / {}", format_count(t.max(acc.synced_messages))))
                    .unwrap_or_default();
                (
                    format!(
                        "{} · {}{} msgs · Press R to continue sync{}",
                        acc.email,
                        format_count(acc.synced_messages),
                        total_str,
                        pending_suffix
                    ),
                    "partial".to_string(),
                    Tone::Signal,
                )
            } else {
                (
                    format!(
                        "{} · {} msgs ({} threads) · Last sync {}{}",
                        acc.email,
                        format_count(acc.synced_messages),
                        format_count(acc.synced_threads),
                        acc.last_synced_label,
                        pending_suffix
                    ),
                    "synced".to_string(),
                    Tone::Neutral,
                )
            };
            let service_summary = match (acc.mail_enabled, acc.calendar_enabled) {
                (true, true) => format!("{} · Mail + Calendar", acc.provider.label()),
                (true, false) => format!("{} · Mail", acc.provider.label()),
                (false, true) => format!("{} · Calendar", acc.provider.label()),
                (false, false) => format!("{} · paused", acc.provider.label()),
            };
            ListRow::new(&acc.id, &acc.display_name)
                .subtitle(sub)
                .meta(service_summary)
                .badge(badge_label, badge_tone)
                .target(NavTarget::new("accounts.detail", &acc.id, &acc.display_name))
                .search_blob(format!(
                    "{} {} {} {}",
                    acc.display_name,
                    acc.email,
                    acc.provider.label(),
                    if acc.calendar_enabled { "calendar" } else { "" }
                ))
                .with_field_tag("provider", acc.provider.as_str())
                .with_bool_tag("calendar", acc.calendar_enabled)
                .with_bool_tag("mail", acc.mail_enabled)
        })
        .collect();
    let tags = vec![
        FilterTagDef::valued(
            "provider",
            "Provider",
            vec!["fastmail".into(), "gmail".into()],
        ),
        FilterTagDef::boolean("mail", "Accounts with Mail enabled"),
        FilterTagDef::boolean("calendar", "Accounts with Google Calendar enabled"),
    ];
    (rows, tags)
}

fn group_threads_by_account(threads: &[MailThreadRecord], targets: &[String]) -> HashMap<String, Vec<String>> {
    let mut by_acc: HashMap<String, Vec<String>> = HashMap::new();
    for t in threads {
        if targets.contains(&t.id) {
            by_acc
                .entry(t.account_id.clone())
                .or_default()
                .push(t.id.clone());
        }
    }
    by_acc
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    match &mut panel.state {
        PanelState::MailInbox { folder, .. } => {
            let current_folder = *folder;
            let filter_text = panel
                .list_state()
                .map(|ls| ls.filter_text.clone())
                .unwrap_or_default();
            let (rows, tags) = inbox_list_source(current_folder, &filter_text, store);
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();

            match action_id {
                "inbox.compose" => ActionOutcome::open_child(
                    NavTarget::new("mail.draft", "new", "New Email Draft"),
                    false,
                ),
                "inbox.accounts" => ActionOutcome::open_child(
                    NavTarget::new("mail.accounts", "all", "Mail Accounts"),
                    false,
                ),
                "inbox.sync" => ActionOutcome::none().with_effect(Effect::MailSync {
                    account_id: None,
                }),
                "inbox.cycle_folder" => {
                    let next_folder = match current_folder {
                        MailFolder::Inbox => MailFolder::Archive,
                        MailFolder::Archive => MailFolder::Sent,
                        MailFolder::Sent => MailFolder::Drafts,
                        MailFolder::Drafts => MailFolder::Spam,
                        MailFolder::Spam => MailFolder::Trash,
                        MailFolder::Trash => MailFolder::Inbox,
                    };
                    if let PanelState::MailInbox { folder, list } = &mut panel.state {
                        *folder = next_folder;
                        list.clear_marks();
                        list.cursor_index = 0;
                        list.cursor_key = None;
                        panel.key.arg = next_folder.as_str().to_string();
                    }
                    ActionOutcome::none()
                }
                "inbox.batch_archive" => {
                    if store.mail_live_mode {
                        let dest = if current_folder == MailFolder::Archive {
                            MailFolder::Inbox
                        } else {
                            MailFolder::Archive
                        };
                        let by_acc = group_threads_by_account(&store.mail.threads, &targets);
                        if by_acc.is_empty() {
                            return ActionOutcome::none();
                        }
                        let mut moved_ids = Vec::new();
                        for t in &mut store.mail.threads {
                            if targets.contains(&t.id) {
                                t.folder = dest;
                                moved_ids.push(t.id.clone());
                            }
                        }
                        let next_target = panel
                            .list_state_mut()
                            .and_then(|ls| ls.advance_past_removed(&moved_ids, &rows, &tags));
                        let mut outcome = ActionOutcome::advance_preview(next_target);
                        for (account_id, thread_ids) in by_acc {
                            outcome = outcome.with_effect(Effect::MailMoveFolder {
                                account_id,
                                thread_ids,
                                folder: dest,
                            });
                        }
                        return outcome;
                    }
                    // Demo mode (exact compatibility)
                    let mut archived_ids = Vec::new();
                    for t in &mut store.threads {
                        if targets.contains(&t.id) && !t.archived {
                            t.archived = true;
                            t.unread = false;
                            archived_ids.push(t.id.clone());
                        }
                    }
                    let next_target = panel
                        .list_state_mut()
                        .and_then(|ls| ls.advance_past_removed(&archived_ids, &rows, &tags));
                    if archived_ids.is_empty() {
                        ActionOutcome::none()
                    } else {
                        ActionOutcome::advance_preview(next_target).with_effect(
                            Effect::ArchiveThreads {
                                thread_ids: archived_ids,
                            },
                        )
                    }
                }
                "inbox.batch_spam" if store.mail_live_mode => {
                    let by_acc = group_threads_by_account(&store.mail.threads, &targets);
                    if by_acc.is_empty() {
                        return ActionOutcome::none();
                    }
                    let mut moved_ids = Vec::new();
                    for t in &mut store.mail.threads {
                        if targets.contains(&t.id) {
                            t.folder = MailFolder::Spam;
                            moved_ids.push(t.id.clone());
                        }
                    }
                    let next_target = panel
                        .list_state_mut()
                        .and_then(|ls| ls.advance_past_removed(&moved_ids, &rows, &tags));
                    let mut outcome = ActionOutcome::advance_preview(next_target);
                    for (account_id, thread_ids) in by_acc {
                        outcome = outcome.with_effect(Effect::MailMoveFolder {
                            account_id,
                            thread_ids,
                            folder: MailFolder::Spam,
                        });
                    }
                    outcome
                }
                "inbox.batch_trash" if store.mail_live_mode => {
                    let by_acc = group_threads_by_account(&store.mail.threads, &targets);
                    if by_acc.is_empty() {
                        return ActionOutcome::none();
                    }
                    let permanent =
                        matches!(current_folder, MailFolder::Trash | MailFolder::Spam);
                    let mut removed_ids = Vec::new();
                    if permanent {
                        store.mail.threads.retain(|t| {
                            if targets.contains(&t.id) {
                                removed_ids.push(t.id.clone());
                                false
                            } else {
                                true
                            }
                        });
                    } else {
                        for t in &mut store.mail.threads {
                            if targets.contains(&t.id) {
                                t.folder = MailFolder::Trash;
                                removed_ids.push(t.id.clone());
                            }
                        }
                    }
                    let next_target = panel
                        .list_state_mut()
                        .and_then(|ls| ls.advance_past_removed(&removed_ids, &rows, &tags));
                    let mut outcome = ActionOutcome::advance_preview(next_target);
                    for (account_id, thread_ids) in by_acc {
                        if permanent {
                            outcome = outcome.with_effect(Effect::MailPermanentDelete {
                                account_id,
                                thread_ids,
                            });
                        } else {
                            outcome = outcome.with_effect(Effect::MailMoveFolder {
                                account_id,
                                thread_ids,
                                folder: MailFolder::Trash,
                            });
                        }
                    }
                    outcome
                }
                "inbox.batch_discard_drafts" if store.mail_live_mode => {
                    let chosen: Vec<(String, String, Option<String>)> = store
                        .mail
                        .drafts
                        .iter()
                        .filter(|d| targets.contains(&d.id))
                        .map(|d| (d.account_id.clone(), d.id.clone(), d.remote_draft_id.clone()))
                        .collect();
                    if chosen.is_empty() {
                        return ActionOutcome::none();
                    }
                    let removed_ids: Vec<String> =
                        chosen.iter().map(|(_, id, _)| id.clone()).collect();
                    for (_, draft_id, remote_draft_id) in &chosen {
                        remove_draft_optimistically(store, draft_id, remote_draft_id.as_deref());
                    }
                    let next_target = panel
                        .list_state_mut()
                        .and_then(|ls| ls.advance_past_removed(&removed_ids, &rows, &tags));
                    let mut outcome = ActionOutcome::advance_preview(next_target);
                    for (account_id, draft_id, remote_draft_id) in chosen {
                        outcome = outcome.with_effect(Effect::MailDiscardDraft {
                            account_id,
                            draft_id,
                            remote_draft_id,
                        });
                    }
                    outcome
                }
                "inbox.batch_read" => {
                    if let Some(ls) = panel.list_state_mut() {
                        ls.retain_cursor_for(&rows, &tags);
                    }
                    if store.mail_live_mode {
                        let any_unread = store
                            .mail
                            .threads
                            .iter()
                            .any(|t| targets.contains(&t.id) && t.unread);
                        let new_unread = !any_unread;
                        let by_acc = group_threads_by_account(&store.mail.threads, &targets);
                        for t in &mut store.mail.threads {
                            if targets.contains(&t.id) {
                                t.unread = new_unread;
                                if !new_unread {
                                    for m in &mut t.messages {
                                        m.unread = false;
                                    }
                                } else if !t.messages.iter().any(|m| m.unread)
                                    && let Some(last) = t.messages.last_mut()
                                {
                                    last.unread = true;
                                }
                            }
                        }
                        if let Some(ls) = panel.list_state_mut() {
                            for k in &targets {
                                ls.marks.remove(k);
                            }
                        }
                        let mut outcome = ActionOutcome::none();
                        for (account_id, thread_ids) in by_acc {
                            outcome = outcome.with_effect(Effect::MailSetFlags {
                                account_id,
                                thread_ids,
                                unread: Some(new_unread),
                                starred: None,
                            });
                        }
                        return outcome;
                    }
                    let any_unread = store
                        .threads
                        .iter()
                        .any(|t| targets.contains(&t.id) && t.unread);
                    let new_unread = !any_unread;
                    for t in &mut store.threads {
                        if targets.contains(&t.id) {
                            t.unread = new_unread;
                        }
                    }
                    if let Some(ls) = panel.list_state_mut() {
                        for k in &targets {
                            ls.marks.remove(k);
                        }
                    }
                    ActionOutcome::none()
                }
                "inbox.restore_archived" => {
                    for t in &mut store.threads {
                        if t.archived {
                            t.archived = false;
                        }
                    }
                    ActionOutcome::none()
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::MailThread {
            thread_id, ..
        } => {
            let tid = thread_id.clone();

            if store.mail_live_mode {
                let Some(idx) = store.mail.threads.iter().position(|t| t.id == tid) else {
                    return ActionOutcome::none();
                };
                let account_id = store.mail.threads[idx].account_id.clone();
                let latest_msg_id = store.mail.threads[idx]
                    .messages
                    .iter()
                    .rev()
                    .find(|m| !m.is_draft)
                    .or_else(|| store.mail.threads[idx].messages.last())
                    .map(|m| m.id.clone());

                return match action_id {
                    "thread.edit_draft" => {
                        if let Some(d) = find_thread_drafts(store, &store.mail.threads[idx])
                            .into_iter()
                            .next()
                        {
                            let title = if d.subject.trim().is_empty() {
                                "Draft"
                            } else {
                                d.subject.as_str()
                            };
                            ActionOutcome::open_child(
                                NavTarget::new("mail.draft", format!("draft:{}", d.id), title),
                                false,
                            )
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    id if id == "thread.discard_draft"
                        || id.starts_with("thread.discard_draft:") =>
                    {
                        let specific_id = id.strip_prefix("thread.discard_draft:");
                        let target_draft = find_thread_drafts(store, &store.mail.threads[idx])
                            .into_iter()
                            .find(|d| specific_id.is_none_or(|sid| d.id == sid))
                            .map(|d| (d.account_id.clone(), d.id.clone(), d.remote_draft_id.clone()))
                            .or_else(|| {
                                store.mail.threads[idx]
                                    .messages
                                    .iter()
                                    .rev()
                                    .find(|m| m.is_draft)
                                    .map(|m| {
                                        (
                                            m.account_id.clone(),
                                            format!("srv-{}-{}", m.account_id, m.remote_message_id),
                                            Some(m.remote_message_id.clone()),
                                        )
                                    })
                            });
                        if let Some((acc_id, draft_id, remote_draft_id)) = target_draft {
                            remove_draft_optimistically(
                                store,
                                &draft_id,
                                remote_draft_id.as_deref(),
                            );
                            ActionOutcome::item_mutated(tid).with_effect(Effect::MailDiscardDraft {
                                account_id: acc_id,
                                draft_id,
                                remote_draft_id,
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.reply" => {
                        if let Some(mid) = latest_msg_id {
                            ActionOutcome::none().with_effect(Effect::MailPrepareDraft {
                                message_id: mid,
                                mode: "reply".into(),
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.reply_all" => {
                        if let Some(mid) = latest_msg_id {
                            ActionOutcome::none().with_effect(Effect::MailPrepareDraft {
                                message_id: mid,
                                mode: "reply_all".into(),
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.forward" => {
                        if let Some(mid) = latest_msg_id {
                            ActionOutcome::none().with_effect(Effect::MailPrepareDraft {
                                message_id: mid,
                                mode: "forward".into(),
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.open_html" => {
                        let html_mid = store.mail.threads[idx]
                            .messages
                            .iter()
                            .rev()
                            .find(|m| !m.is_draft && m.has_html)
                            .or_else(|| {
                                store.mail.threads[idx]
                                    .messages
                                    .iter()
                                    .rev()
                                    .find(|m| m.has_html)
                            })
                            .map(|m| m.id.clone());
                        if let Some(mid) = html_mid {
                            ActionOutcome::none()
                                .with_effect(Effect::MailOpenOriginalHtml { message_id: mid })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.unsubscribe" => {
                        let unsub = store.mail.threads[idx]
                            .messages
                            .iter()
                            .rev()
                            .filter(|m| !m.is_draft)
                            .find_map(|m| {
                                m.list_unsubscribe.as_ref().map(|hdr| {
                                    (m.id.clone(), hdr.clone(), m.list_unsubscribe_post.clone())
                                })
                            });
                        if let Some((mid, header_value, post_header)) = unsub {
                            ActionOutcome::none().with_effect(Effect::MailUnsubscribe {
                                account_id,
                                thread_id: tid,
                                message_id: mid,
                                header_value,
                                post_header,
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.toggle_read" => {
                        let next = !store.mail.threads[idx].unread;
                        store.mail.threads[idx].unread = next;
                        if !next {
                            for m in &mut store.mail.threads[idx].messages {
                                m.unread = false;
                            }
                        } else if !store.mail.threads[idx].messages.iter().any(|m| !m.is_draft && m.unread)
                            && let Some(last) = store.mail.threads[idx]
                                .messages
                                .iter_mut()
                                .rev()
                                .find(|m| !m.is_draft)
                        {
                            last.unread = true;
                        }
                        ActionOutcome::item_mutated(tid.clone()).with_effect(Effect::MailSetFlags {
                            account_id,
                            thread_ids: vec![tid],
                            unread: Some(next),
                            starred: None,
                        })
                    }
                    "thread.archive" => {
                        let dest = if store.mail.threads[idx].folder == MailFolder::Archive {
                            MailFolder::Inbox
                        } else {
                            MailFolder::Archive
                        };
                        store.mail.threads[idx].folder = dest;
                        ActionOutcome::item_removed(tid.clone()).with_effect(Effect::MailMoveFolder {
                            account_id,
                            thread_ids: vec![tid],
                            folder: dest,
                        })
                    }
                    "thread.spam" => {
                        store.mail.threads[idx].folder = MailFolder::Spam;
                        ActionOutcome::item_removed(tid.clone()).with_effect(Effect::MailMoveFolder {
                            account_id,
                            thread_ids: vec![tid],
                            folder: MailFolder::Spam,
                        })
                    }
                    "thread.trash" => {
                        let permanent = matches!(
                            store.mail.threads[idx].folder,
                            MailFolder::Trash | MailFolder::Spam
                        );
                        if permanent {
                            store.mail.threads.remove(idx);
                            ActionOutcome::item_removed(tid.clone()).with_effect(
                                Effect::MailPermanentDelete {
                                    account_id,
                                    thread_ids: vec![tid],
                                },
                            )
                        } else {
                            store.mail.threads[idx].folder = MailFolder::Trash;
                            ActionOutcome::item_removed(tid.clone()).with_effect(
                                Effect::MailMoveFolder {
                                    account_id,
                                    thread_ids: vec![tid],
                                    folder: MailFolder::Trash,
                                },
                            )
                        }
                    }
                    _ => ActionOutcome::none(),
                };
            }

            // Demo mode thread actions
            match action_id {
                "thread.reply" => ActionOutcome::open_child(
                    NavTarget::new("mail.draft", &tid, "Reply Draft"),
                    false,
                ),
                "thread.toggle_read" => {
                    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                        t.unread = !t.unread;
                        ActionOutcome::item_mutated(tid)
                    } else {
                        ActionOutcome::none()
                    }
                }
                "thread.archive" => {
                    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid && !t.archived) {
                        t.archived = true;
                        t.unread = false;
                        ActionOutcome::item_removed(tid.clone()).with_effect(
                            Effect::ArchiveThreads {
                                thread_ids: vec![tid],
                            },
                        )
                    } else {
                        ActionOutcome::none()
                    }
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::MailDraft {
            draft,
            body,
            sent,
            dirty,
            quote_expanded,
            undo_requested,
            restore_state,
        } => {
            match *restore_state {
                super::DraftRestoreState::Loading => return ActionOutcome::none(),
                super::DraftRestoreState::Missing => {
                    return if action_id == "draft.close_missing" {
                        ActionOutcome::close_self()
                    } else {
                        ActionOutcome::none()
                    };
                }
                super::DraftRestoreState::Ready => {}
            }
            if action_id == "draft.toggle_quote" && draft.quoted.kind != QuotedKind::None {
                *quote_expanded = !*quote_expanded;
                return ActionOutcome::none();
            }
            if *sent {
                return ActionOutcome::none();
            }
            match action_id {
                "draft.send" => {
                    draft.body_plain = body.current().clone();
                    if store.mail_live_mode {
                        if draft.forwarding_attachments_pending
                            || draft.to.trim().is_empty()
                            || draft.account_id.trim().is_empty()
                        {
                            return ActionOutcome::none();
                        }
                        *sent = true;
                        *dirty = false;
                        *undo_requested = false;
                        draft.lifecycle = DraftLifecycle::QueuedSend;
                        draft.last_error = None;
                        return ActionOutcome::none().with_effect(Effect::MailQueueSend {
                            draft: draft.clone(),
                            delay_secs: 10,
                        });
                    }
                    *sent = true;
                    *dirty = false;
                    *undo_requested = false;
                    draft.lifecycle = DraftLifecycle::Sent;
                    ActionOutcome::none().with_effect(Effect::SendMail {
                        to: draft.to.clone(),
                        subject: draft.subject.clone(),
                        body: body.current().clone(),
                    })
                }
                "draft.save" if store.mail_live_mode => {
                    draft.body_plain = body.current().clone();
                    *dirty = false;
                    draft.lifecycle = DraftLifecycle::SyncingDraft;
                    ActionOutcome::none().with_effect(Effect::MailSaveDraft {
                        draft: draft.clone(),
                    })
                }
                "draft.attach" => ActionOutcome::none().with_effect(Effect::PickAttachment {
                    panel_id: panel.id.0,
                    draft_id: draft.id.clone(),
                }),
                "draft.attach_system" => ActionOutcome::none().with_effect(Effect::PickAttachment {
                    panel_id: panel.id.0,
                    draft_id: draft.id.clone(),
                }),
                "draft.drop_quote" => {
                    draft.include_quoted = false;
                    draft.quoted = QuotedRichContent::default();
                    *quote_expanded = false;
                    *dirty = true;
                    ActionOutcome::none()
                }
                "draft.discard" => {
                    // Clear dirty and mark locked BEFORE closing so `close_panel`
                    // never flushes a trailing `MailSaveDraft` after `MailDiscardDraft`.
                    *dirty = false;
                    *sent = true;
                    let draft_id = draft.id.clone();
                    let eff = if store.mail_live_mode {
                        remove_draft_optimistically(
                            store,
                            &draft.id,
                            draft.remote_draft_id.as_deref(),
                        );
                        Some(Effect::MailDiscardDraft {
                            account_id: draft.account_id.clone(),
                            draft_id: draft.id.clone(),
                            remote_draft_id: draft.remote_draft_id.clone(),
                        })
                    } else {
                        None
                    };
                    // `item_removed` advances to the next draft when opened from the Drafts folder
                    // and cleanly closes self when opened from a Thread or Compose.
                    let mut out = ActionOutcome::item_removed(draft_id);
                    if let Some(e) = eff {
                        out = out.with_effect(e);
                    }
                    out
                }
                "draft.append_bullet" => {
                    let mut next = body.current().clone();
                    next.push_str("\n- Follow-up: verified headless suite & monochrome layout.");
                    body.commit(next);
                    draft.body_plain = body.current().clone();
                    *dirty = true;
                    ActionOutcome::none()
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::MailAccounts { .. } => {
            let (rows, tags) = accounts_list_source(store);
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();
            match action_id {
                "accounts.add_fastmail" => ActionOutcome::open_child(
                    NavTarget::new("accounts.setup", "fastmail", "Connect Fastmail"),
                    false,
                ),
                "accounts.add_gmail" => ActionOutcome::open_child(
                    NavTarget::new("accounts.setup", "google", "Connect Google"),
                    false,
                ),
                "accounts.sync" => {
                    let mut out = ActionOutcome::none();
                    out.emitted.push(Effect::MailSync { account_id: None });
                    out.emitted.push(Effect::CalendarSync { account_id: None });
                    out
                }
                "accounts.disconnect" => {
                    let Some(acc_id) = targets.first().cloned() else {
                        return ActionOutcome::none();
                    };
                    if !store.mail_live_mode {
                        store.mail.accounts.retain(|a| a.id != acc_id);
                    }
                    ActionOutcome::none().with_effect(Effect::AccountDisconnect {
                        account_id: acc_id,
                        force_discard_pending: false,
                    })
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::AccountDetail {
            account_id,
            confirm_disconnect,
        } => {
            let Some(acc) = store
                .mail
                .accounts
                .iter()
                .find(|a| a.id == *account_id)
                .cloned()
            else {
                return ActionOutcome::none();
            };
            match action_id {
                "account_detail.reconnect" if acc.provider == MailProviderKind::Gmail => {
                    ActionOutcome::open_child(
                        NavTarget::new(
                            "accounts.setup",
                            format!("reconnect:{}", acc.id),
                            format!("Reconnect {}", acc.email),
                        ),
                        false,
                    )
                }
                "account_detail.toggle_mail" => {
                    let next_mail = !acc.mail_enabled;
                    if acc.provider == MailProviderKind::Gmail
                        && next_mail
                        && !acc.has_mail_scopes()
                    {
                        return ActionOutcome::open_child(
                            NavTarget::new(
                                "accounts.setup",
                                format!("reconnect_mail:{}", acc.id),
                                format!("Enable Mail · {}", acc.email),
                            ),
                            false,
                        );
                    }
                    if let Some(m) = store.mail.accounts.iter_mut().find(|a| a.id == acc.id) {
                        m.mail_enabled = next_mail;
                    }
                    ActionOutcome::none().with_effect(Effect::AccountSetServices {
                        account_id: acc.id,
                        mail_enabled: next_mail,
                        calendar_enabled: acc.calendar_enabled,
                    })
                }
                "account_detail.toggle_calendar" if acc.provider == MailProviderKind::Gmail => {
                    let next_cal = !acc.calendar_enabled;
                    if next_cal && !acc.has_calendar_scopes() {
                        return ActionOutcome::open_child(
                            NavTarget::new(
                                "accounts.setup",
                                format!("reconnect:{}", acc.id),
                                format!("Enable Calendar · {}", acc.email),
                            ),
                            false,
                        );
                    }
                    if let Some(m) = store.mail.accounts.iter_mut().find(|a| a.id == acc.id) {
                        m.calendar_enabled = next_cal;
                    }
                    let mut out = ActionOutcome::none().with_effect(Effect::AccountSetServices {
                        account_id: acc.id.clone(),
                        mail_enabled: acc.mail_enabled,
                        calendar_enabled: next_cal,
                    });
                    if next_cal {
                        out.emitted.push(Effect::CalendarSync {
                            account_id: Some(acc.id),
                        });
                    }
                    out
                }
                "account_detail.disconnect_prompt" => {
                    *confirm_disconnect = !*confirm_disconnect;
                    ActionOutcome::none()
                }
                "account_detail.disconnect_cancel" => {
                    *confirm_disconnect = false;
                    ActionOutcome::none()
                }
                "account_detail.disconnect_confirm" => {
                    *confirm_disconnect = false;
                    let aid = acc.id.clone();
                    if !store.mail_live_mode {
                        store.mail.accounts.retain(|a| a.id != aid);
                    }
                    ActionOutcome::close_self().with_effect(Effect::AccountDisconnect {
                        account_id: aid,
                        force_discard_pending: false,
                    })
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::MailAccountSetup {
            provider,
            token_or_client_id,
            client_secret,
            display_name,
            enable_mail,
            enable_calendar,
            reconnect_account_id,
            submitted,
        } => match action_id {
            "setup.connect_fastmail" if *provider == MailProviderKind::Fastmail => {
                if token_or_client_id.trim().is_empty() {
                    return ActionOutcome::none();
                }
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::MailAddFastmailAccount {
                    token: token_or_client_id.trim().to_string(),
                    display_name: if display_name.trim().is_empty() {
                        "Fastmail".into()
                    } else {
                        display_name.trim().to_string()
                    },
                })
            }
            "setup.start_gmail_oauth" if *provider == MailProviderKind::Gmail => {
                if !*enable_mail && !*enable_calendar {
                    return ActionOutcome::none();
                }
                *submitted = true;
                let cid = token_or_client_id.trim();
                let csec = client_secret.trim();
                let client_id = (!cid.is_empty()).then(|| cid.to_string());
                let client_secret = (!csec.is_empty()).then(|| csec.to_string());
                if reconnect_account_id.is_none() && *enable_mail && !*enable_calendar {
                    ActionOutcome::none().with_effect(Effect::MailStartGmailOAuth {
                        client_id,
                        client_secret,
                    })
                } else {
                    ActionOutcome::none().with_effect(Effect::AccountStartGoogleOAuth {
                        account_id: reconnect_account_id.clone(),
                        client_id,
                        client_secret,
                        enable_mail: *enable_mail,
                        enable_calendar: *enable_calendar,
                    })
                }
            }
            _ => ActionOutcome::none(),
        },
        _ => ActionOutcome::none(),
    }
}

fn apply_expanded_quotes(doc: &RichDoc, expanded: &HashSet<String>, msg_id: &str) -> RichDoc {
    fn walk(blocks: &[DocBlock], expanded: &HashSet<String>, msg_id: &str) -> Vec<DocBlock> {
        blocks
            .iter()
            .map(|b| match b {
                DocBlock::Quote {
                    toggle_id,
                    collapsed_label,
                    expanded: default_exp,
                    blocks: inner,
                } => {
                    let key = format!("{msg_id}:{toggle_id}");
                    let is_exp = if expanded.contains(&key) {
                        !*default_exp
                    } else {
                        *default_exp
                    };
                    DocBlock::Quote {
                        toggle_id: key,
                        collapsed_label: collapsed_label.clone(),
                        expanded: is_exp,
                        blocks: walk(inner, expanded, msg_id),
                    }
                }
                DocBlock::Card {
                    bg,
                    fg,
                    border,
                    padding_px,
                    radius_px,
                    max_width_px,
                    align,
                    blocks: inner,
                } => DocBlock::Card {
                    bg: *bg,
                    fg: *fg,
                    border: *border,
                    padding_px: *padding_px,
                    radius_px: *radius_px,
                    max_width_px: *max_width_px,
                    align: *align,
                    blocks: walk(inner, expanded, msg_id),
                },
                DocBlock::Columns { cols } => DocBlock::Columns {
                    cols: cols.iter().map(|c| walk(c, expanded, msg_id)).collect(),
                },
                DocBlock::List { ordered, items } => DocBlock::List {
                    ordered: *ordered,
                    items: items.iter().map(|i| walk(i, expanded, msg_id)).collect(),
                },
                other => other.clone(),
            })
            .collect()
    }

    RichDoc {
        mode: doc.mode,
        fallback_note: doc.fallback_note.clone(),
        blocks: walk(&doc.blocks, expanded, msg_id),
    }
}

pub(super) fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::MailInbox { folder, list } => {
            let (rows, tags) = inbox_list_source(*folder, &list.filter_text, store);
            let vm = list.project(&rows, &tags);
            let marks = vm.marked_count;
            let has_visible = !vm.rows.is_empty();

            if store.mail_live_mode {
                let unread_count = store
                    .mail
                    .threads
                    .iter()
                    .filter(|t| t.folder == *folder && t.unread)
                    .count();
                let mut stats = vec![
                    InlineStat {
                        label: "unread".into(),
                        value: unread_count.to_string(),
                        tone: if unread_count > 0 {
                            Tone::Signal
                        } else {
                            Tone::Neutral
                        },
                    },
                    InlineStat {
                        label: "shown".into(),
                        value: format!("{}/{}", vm.matched_count, vm.total_count),
                        tone: Tone::Neutral,
                    },
                ];
                if let Some(sync_stat) = aggregate_sync_stat(store) {
                    stats.push(sync_stat);
                }

                let mut bricks = vec![Brick::Header {
                    eyebrow: Some(format!("MAIL · {}", folder.title().to_uppercase())),
                    title: folder.as_str().to_string(),
                    stats,
                }];

                if store.mail.accounts.is_empty() {
                    bricks.push(Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Callout(Tone::Signal),
                        content: "No mail accounts connected yet. Press ⇧A (Accounts) to add Gmail (OAuth 2.0 PKCE) or Fastmail (JMAP API token).".into(),
                    }]));
                }
                bricks.push(Brick::ListView(vm));

                let archive_label = if *folder == MailFolder::Archive {
                    "To Inbox"
                } else {
                    "Archive"
                };
                let trash_label = if matches!(folder, MailFolder::Trash | MailFolder::Spam) {
                    "Delete Forever"
                } else {
                    "Trash"
                };

                let mut actions = vec![
                    PanelAction::new("list.open", "Open")
                        .shortcut("⏎")
                        .tone(Tone::Strong)
                        .enabled(has_visible),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                    PanelAction::new("inbox.compose", "Compose").shortcut("c"),
                ];
                // Single-email actions (Archive, Read/Unread, Spam, Trash) live on the email panel
                // itself (zero footer duplication!). Show batch actions here ONLY when multiselecting.
                if marks > 0 && has_visible && *folder == MailFolder::Drafts {
                    let suffix = format!(" ({marks})");
                    actions.push(
                        PanelAction::new("inbox.batch_discard_drafts", format!("Discard{suffix}"))
                            .shortcut("⌫")
                            .tone(Tone::Alert),
                    );
                }
                if marks > 0 && has_visible && *folder != MailFolder::Drafts {
                    let suffix = format!(" ({marks})");
                    let target_keys = list.action_target_keys(&rows, &tags);
                    let any_target_unread = store
                        .mail
                        .threads
                        .iter()
                        .any(|t| target_keys.contains(&t.id) && t.unread);
                    let read_verb = if any_target_unread { "Read" } else { "Unread" };
                    actions.push(
                        PanelAction::new(
                            "inbox.batch_archive",
                            format!("{archive_label}{suffix}"),
                        )
                        .shortcut("e"),
                    );
                    actions.push(
                        PanelAction::new("inbox.batch_read", format!("{read_verb}{suffix}"))
                            .shortcut("m"),
                    );
                    if *folder != MailFolder::Spam {
                        actions.push(
                            PanelAction::new("inbox.batch_spam", format!("Spam{suffix}"))
                                .shortcut("!"),
                        );
                    }
                    actions.push(
                        PanelAction::new("inbox.batch_trash", format!("{trash_label}{suffix}"))
                            .shortcut("⌫")
                            .tone(Tone::Alert),
                    );
                }
                actions.push(
                    PanelAction::new("inbox.cycle_folder", format!("Folder: {}", folder.title()))
                        .shortcut("g"),
                );
                actions.push(PanelAction::new("inbox.sync", "Sync").shortcut("⇧R"));
                actions.push(
                    PanelAction::new("inbox.accounts", "Accounts")
                        .shortcut("⇧A")
                        .tone(if store.mail.accounts.is_empty() {
                            Tone::Strong
                        } else {
                            Tone::Neutral
                        }),
                );

                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label: format!("Mail · {}", folder.title()),
                    eyebrow: "MAIL".into(),
                    title: folder.as_str().to_string(),
                    about: format!(
                        "{} ({} unread, {} account(s))",
                        folder.title(),
                        unread_count,
                        store.mail.accounts.len()
                    ),
                    max_width: panel.max_width,
                    document: UiDocument::new(bricks),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_mail_threads".into(),
                        sql: format!(
                            "SELECT id, subject, from_name, unread, last_message_at FROM threads WHERE folder = '{}' ORDER BY last_message_at DESC;",
                            sql_escape(folder.as_str())
                        ),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            }

            // Demo mode inbox rendering (preserves all existing tests & E2E scripts)
            let unread_count = store
                .threads
                .iter()
                .filter(|t| !t.archived && t.unread)
                .count();
            let archived_count = store.threads.iter().filter(|t| t.archived).count();

            let stats = vec![
                InlineStat {
                    label: "unread".into(),
                    value: unread_count.to_string(),
                    tone: if unread_count > 0 {
                        Tone::Signal
                    } else {
                        Tone::Neutral
                    },
                },
                InlineStat {
                    label: "shown".into(),
                    value: format!("{}/{}", vm.matched_count, vm.total_count),
                    tone: Tone::Neutral,
                },
            ];

            let mut actions = vec![
                PanelAction::new("list.open", "Open")
                    .shortcut("⏎")
                    .tone(Tone::Strong),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
                PanelAction::new("inbox.compose", "Compose").shortcut("c"),
            ];
            let demo_targets = list.action_target_keys(&rows, &tags);
            let demo_any_unread = store
                .threads
                .iter()
                .any(|t| demo_targets.contains(&t.id) && t.unread);
            let demo_read_verb = if demo_any_unread { "Read" } else { "Unread" };
            if marks > 0 {
                actions.push(
                    PanelAction::new("inbox.batch_archive", format!("Archive ({})", marks))
                        .shortcut("e")
                        .tone(Tone::Alert),
                );
                actions.push(
                    PanelAction::new("inbox.batch_read", format!("{demo_read_verb} ({})", marks))
                        .shortcut("m"),
                );
            } else {
                actions.push(PanelAction::new("list.mark_all", "Mark All").shortcut("⌘A"));
            }
            if archived_count > 0 {
                actions.push(
                    PanelAction::new(
                        "inbox.restore_archived",
                        format!("Restore ({})", archived_count),
                    )
                    .shortcut("x"),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Mail Inbox".into(),
                eyebrow: "MAIL".into(),
                title: folder.as_str().to_string(),
                about: format!("Primary inbox ({} unread, {} marked)", unread_count, marks),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("MAIL".into()),
                        title: folder.as_str().to_string(),
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_inbox_threads".into(),
                    sql: "SELECT id, subject, sender_id, unread, updated_at FROM mail_threads WHERE archived = 0 ORDER BY updated_at DESC;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::MailThread {
            thread_id,
            expanded_msgs,
            expanded_quotes,
        } => {
            if store.mail_live_mode {
                let Some(t) = store.mail.threads.iter().find(|t| t.id == *thread_id) else {
                    return empty_panel_view(panel, "Thread not found");
                };
                let thread_drafts = find_thread_drafts(store, t);
                let primary_draft = thread_drafts.first().copied();
                let any_html = t.messages.iter().any(|m| !m.is_draft && m.has_html);
                let has_unsubscribe = t
                    .messages
                    .iter()
                    .any(|m| !m.is_draft && m.list_unsubscribe.is_some());
                let last_non_draft_idx = t.messages.iter().rposition(|m| !m.is_draft);
                let real_msg_count = if t.messages_loaded || !t.messages.is_empty() {
                    t.messages.iter().filter(|m| !m.is_draft).count()
                } else if t.has_draft {
                    t.message_count.saturating_sub(1) as usize
                } else {
                    t.message_count.max(1) as usize
                };

                let mut matched_draft_ids: HashSet<String> = HashSet::new();
                let mut feed: Vec<FeedEntry> = t
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(idx, m)| {
                        if m.is_draft {
                            let draft_opt = find_draft_for_message(store, t, m, &thread_drafts);
                            if let Some(d) = draft_opt {
                                matched_draft_ids.insert(d.id.clone());
                            }
                            let is_expanded = expanded_msgs.get(&m.id).copied().unwrap_or(true);
                            let body = draft_opt
                                .map(|d| d.body_plain.clone())
                                .unwrap_or_else(|| strip_trailing_plain_quote(&m.body_plain));
                            let mut recipients = Vec::new();
                            if let Some(d) = draft_opt {
                                if !d.to.trim().is_empty() {
                                    recipients.push(format!("to {}", d.to.trim()));
                                }
                                if !d.cc.trim().is_empty() {
                                    recipients.push(format!("cc {}", d.cc.trim()));
                                }
                            } else {
                                if !m.to.is_empty() {
                                    recipients.push(format!("to {}", m.to.join(", ")));
                                }
                                if !m.cc.is_empty() {
                                    recipients.push(format!("cc {}", m.cc.join(", ")));
                                }
                            }
                            let preview_snippet = body
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("Empty draft")
                                .chars()
                                .take(120)
                                .collect();
                            let author = draft_opt
                                .map(|d| d.from_name.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or(m.from_name.as_str())
                                .to_string();
                            let role_email = draft_opt
                                .map(|d| d.from_address.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or(m.from_email.as_str())
                                .to_string();
                            let draft_status = Some(
                                draft_opt
                                    .map(|d| draft_status_label(d.lifecycle))
                                    .unwrap_or("Unsent draft")
                                    .to_string(),
                            );
                            let draft_target = draft_opt.map(|d| {
                                let title = if d.subject.trim().is_empty() {
                                    "Draft"
                                } else {
                                    d.subject.as_str()
                                };
                                NavTarget::new("mail.draft", format!("draft:{}", d.id), title)
                            });
                            return FeedEntry {
                                id: m.id.clone(),
                                author,
                                role: (!role_email.is_empty()).then_some(role_email),
                                timestamp: m.date_label.clone(),
                                body,
                                emphasized: false,
                                rich_body: None,
                                collapsed: !is_expanded,
                                preview_snippet,
                                recipients_summary: (!recipients.is_empty())
                                    .then(|| recipients.join(" · ")),
                                attachments: draft_opt
                                    .map(|d| d.attachments.clone())
                                    .unwrap_or_else(|| m.attachments.clone()),
                                is_draft: true,
                                draft_status,
                                draft_target,
                            };
                        }

                        let is_last_real = Some(idx) == last_non_draft_idx;
                        let default_open = is_last_real || m.unread;
                        let is_expanded = expanded_msgs.get(&m.id).copied().unwrap_or(default_open);
                        let raw_doc = m.original_doc.as_ref().or(m.reader_doc.as_ref());
                        let is_spam_or_trash = matches!(t.folder, MailFolder::Spam | MailFolder::Trash);
                        let rich_body = raw_doc.map(|d| {
                            let mut projected = apply_expanded_quotes(d, expanded_quotes, &m.id);
                            if is_spam_or_trash {
                                mask_blocked_remote_images(&mut projected.blocks);
                            }
                            projected
                        });
                        let mut recipients = Vec::new();
                        if !m.to.is_empty() {
                            recipients.push(format!("to {}", m.to.join(", ")));
                        }
                        if !m.cc.is_empty() {
                            recipients.push(format!("cc {}", m.cc.join(", ")));
                        }
                        let preview_snippet = m
                            .body_plain
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect();
                        FeedEntry {
                            id: m.id.clone(),
                            author: m.from_name.clone(),
                            role: Some(m.from_email.clone()),
                            timestamp: m.date_label.clone(),
                            body: m.body_plain.clone(),
                            emphasized: is_last_real,
                            rich_body,
                            collapsed: !is_expanded,
                            preview_snippet,
                            recipients_summary: (!recipients.is_empty()).then(|| recipients.join(" · ")),
                            attachments: m.attachments.clone(),
                            is_draft: false,
                            draft_status: None,
                            draft_target: None,
                        }
                    })
                    .collect();

                // Append any active local-only drafts linked to this thread that haven't synced
                // back as server `messages` rows yet.
                for d in &thread_drafts {
                    if matched_draft_ids.contains(&d.id) {
                        continue;
                    }
                    let entry_id = format!("draft:{}", d.id);
                    let is_expanded = expanded_msgs.get(&entry_id).copied().unwrap_or(true);
                    let mut recipients = Vec::new();
                    if !d.to.trim().is_empty() {
                        recipients.push(format!("to {}", d.to.trim()));
                    }
                    if !d.cc.trim().is_empty() {
                        recipients.push(format!("cc {}", d.cc.trim()));
                    }
                    let preview_snippet = d
                        .body_plain
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("Empty draft")
                        .chars()
                        .take(120)
                        .collect();
                    let title = if d.subject.trim().is_empty() {
                        "Draft"
                    } else {
                        d.subject.as_str()
                    };
                    feed.push(FeedEntry {
                        id: entry_id,
                        author: if d.from_name.trim().is_empty() {
                            "You".into()
                        } else {
                            d.from_name.clone()
                        },
                        role: (!d.from_address.trim().is_empty()).then(|| d.from_address.clone()),
                        timestamp: String::new(),
                        body: d.body_plain.clone(),
                        emphasized: false,
                        rich_body: None,
                        collapsed: !is_expanded,
                        preview_snippet,
                        recipients_summary: (!recipients.is_empty()).then(|| recipients.join(" · ")),
                        attachments: d.attachments.clone(),
                        is_draft: true,
                        draft_status: Some(draft_status_label(d.lifecycle).to_string()),
                        draft_target: Some(NavTarget::new(
                            "mail.draft",
                            format!("draft:{}", d.id),
                            title,
                        )),
                    });
                }

                let draft_count = feed.iter().filter(|e| e.is_draft).count();
                let has_any_draft = draft_count > 0 || t.has_draft;
                let mut stats = vec![InlineStat {
                    label: if real_msg_count == 1 {
                        "message".into()
                    } else {
                        "messages".into()
                    },
                    value: real_msg_count.to_string(),
                    tone: Tone::Neutral,
                }];
                if has_any_draft {
                    let shown_drafts = draft_count.max(1);
                    stats.push(InlineStat {
                        label: "not sent".into(),
                        value: if shown_drafts == 1 {
                            "1 draft".into()
                        } else {
                            format!("{shown_drafts} drafts")
                        },
                        tone: Tone::Alert,
                    });
                }

                let status_text = format!(
                    "{}{}{}",
                    t.folder.title(),
                    if t.unread { " · Unread" } else { "" },
                    if has_any_draft { " · Unsent draft" } else { "" },
                );
                let mut meta = vec![
                    MetaEntry {
                        key: "FROM".into(),
                        value: format!("{} <{}>", t.from_name, t.from_email),
                        link: None,
                    },
                    MetaEntry {
                        key: "ACCOUNT".into(),
                        value: t.account_label.clone(),
                        link: None,
                    },
                    MetaEntry {
                        key: "STATUS".into(),
                        value: status_text,
                        link: None,
                    },
                ];
                if let Some(last) = t
                    .messages
                    .iter()
                    .rev()
                    .find(|m| !m.is_draft)
                    .or_else(|| t.messages.last())
                    && !last.to.is_empty()
                {
                    meta.push(MetaEntry {
                        key: "TO".into(),
                        value: last.to.join(", "),
                        link: None,
                    });
                }

                let mut actions = Vec::new();
                if primary_draft.is_some() {
                    actions.push(
                        PanelAction::new("thread.edit_draft", "Edit Draft")
                            .shortcut("d")
                            .preview_shortcut("d")
                            .tone(Tone::Strong),
                    );
                }
                if has_any_draft {
                    actions.push(
                        PanelAction::new("thread.discard_draft", "Discard Draft")
                            .shortcut("⇧⌘⌫")
                            .preview_shortcut("⇧⌘⌫")
                            .tone(Tone::Alert),
                    );
                }
                actions.push(
                    PanelAction::new("thread.reply", "Reply")
                        .shortcut("r")
                        .preview_shortcut("r")
                        .tone(if primary_draft.is_some() {
                            Tone::Neutral
                        } else {
                            Tone::Strong
                        }),
                );
                actions.push(
                    PanelAction::new("thread.reply_all", "Reply All")
                        .shortcut("a")
                        .preview_shortcut("a"),
                );
                actions.push(
                    PanelAction::new("thread.forward", "Forward")
                        .shortcut("f")
                        .preview_shortcut("f"),
                );
                if any_html {
                    actions.push(
                        PanelAction::new("thread.open_html", "Open HTML")
                            .shortcut("o")
                            .preview_shortcut("o"),
                    );
                }
                if has_unsubscribe {
                    actions.push(
                        PanelAction::new("thread.unsubscribe", "Unsubscribe")
                            .shortcut("x")
                            .preview_shortcut("x"),
                    );
                }
                actions.push(
                    PanelAction::new(
                        "thread.toggle_read",
                        if t.unread { "Read" } else { "Unread" },
                    )
                    .shortcut("m")
                    .preview_shortcut("m"),
                );
                actions.push(
                    PanelAction::new(
                        "thread.archive",
                        if t.folder == MailFolder::Archive {
                            "To Inbox"
                        } else {
                            "Archive"
                        },
                    )
                    .shortcut("e")
                    .preview_shortcut("e"),
                );
                if t.folder != MailFolder::Spam {
                    actions.push(
                        PanelAction::new("thread.spam", "Spam")
                            .shortcut("!")
                            .preview_shortcut("!"),
                    );
                }
                actions.push(
                    PanelAction::new(
                        "thread.trash",
                        if matches!(t.folder, MailFolder::Trash | MailFolder::Spam) {
                            "Delete Forever"
                        } else {
                            "Trash"
                        },
                    )
                    .shortcut("⌫")
                    .preview_shortcut("⌫")
                    .tone(Tone::Alert),
                );

                let esc_id = sql_escape(&t.id);
                let mut doc_bricks = vec![
                    Brick::Header {
                        eyebrow: Some(format!(
                            "{} · {}",
                            t.account_label.to_uppercase(),
                            t.folder.title().to_uppercase()
                        )),
                        title: t.subject.clone(),
                        stats,
                    },
                    Brick::Meta(meta),
                ];
                if !t.messages_loaded && !t.messages.iter().any(|m| !m.is_draft) {
                    doc_bricks.push(Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Body,
                        content: if t.snippet.is_empty() {
                            "Loading message…".into()
                        } else {
                            t.snippet.clone()
                        },
                    }]));
                }
                if !feed.is_empty() {
                    doc_bricks.push(Brick::Feed(feed));
                }
                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label: "Mail Thread".into(),
                    eyebrow: t.account_label.to_uppercase(),
                    title: t.subject.clone(),
                    about: format!("Thread from {} ({} messages)", t.from_name, real_msg_count),
                    max_width: panel.max_width,
                    document: UiDocument::new(doc_bricks),
                    actions,
                    sql_queries: vec![
                        SqlQuery {
                            name: "load_thread".into(),
                            sql: format!("SELECT * FROM threads WHERE id = '{}';", esc_id),
                            rows_returned: 1,
                        },
                        SqlQuery {
                            name: "load_messages".into(),
                            sql: format!(
                                "SELECT id, from_email, date_ms, has_html FROM messages WHERE thread_id = '{}' ORDER BY date_ms;",
                                esc_id
                            ),
                            rows_returned: real_msg_count,
                        },
                    ],
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            }

            // Demo mode thread view
            let Some(t) = store.threads.iter().find(|t| t.id == *thread_id) else {
                return empty_panel_view(panel, "Thread not found");
            };
            let status_text = match (t.archived, t.unread) {
                (true, _) => "Archived",
                (false, true) => "Unread",
                (false, false) => "Read",
            };
            let feed: Vec<FeedEntry> = t
                .messages
                .iter()
                .map(|m| {
                    FeedEntry::plain(
                        m.id.clone(),
                        m.sender.clone(),
                        Some(m.role.clone()),
                        m.timestamp.clone(),
                        m.body.clone(),
                        m.sender == "You",
                    )
                })
                .collect();
            let esc_id = sql_escape(&t.id);

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Mail Thread".into(),
                eyebrow: "THREAD".into(),
                title: t.subject.clone(),
                about: format!("Thread from {} ({} messages)", t.from_name, t.messages.len()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(t.tag.as_deref().unwrap_or("THREAD").to_uppercase()),
                        title: t.subject.clone(),
                        stats: vec![InlineStat {
                            label: "messages".into(),
                            value: t.messages.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Meta(vec![
                        MetaEntry {
                            key: "FROM".into(),
                            value: format!("{} <{}>", t.from_name, t.from_email),
                            link: None,
                        },
                        MetaEntry {
                            key: "STATUS".into(),
                            value: status_text.into(),
                            link: None,
                        },
                    ]),
                    Brick::Feed(feed),
                ]),
                actions: vec![
                    PanelAction::new("thread.reply", "Reply")
                        .shortcut("r")
                        .preview_shortcut("r")
                        .tone(Tone::Strong),
                    PanelAction::new(
                        "thread.toggle_read",
                        if t.unread { "Read" } else { "Unread" },
                    )
                    .shortcut("m")
                    .preview_shortcut("m"),
                    PanelAction::new("thread.archive", "Archive")
                        .shortcut("e")
                        .preview_shortcut("e")
                        .tone(Tone::Alert)
                        .enabled(!t.archived),
                ],
                sql_queries: vec![
                    SqlQuery {
                        name: "load_thread".into(),
                        sql: format!("SELECT * FROM mail_threads WHERE id = '{}';", esc_id),
                        rows_returned: 1,
                    },
                    SqlQuery {
                        name: "load_messages".into(),
                        sql: format!(
                            "SELECT id, sender, body, sent_at FROM mail_messages WHERE thread_id = '{}' ORDER BY sent_at;",
                            esc_id
                        ),
                        rows_returned: t.messages.len(),
                    },
                ],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::MailDraft {
            draft,
            body,
            sent,
            dirty,
            quote_expanded,
            restore_state,
            ..
        } => {
            if *restore_state != super::DraftRestoreState::Ready {
                let is_missing = *restore_state == super::DraftRestoreState::Missing;
                let bricks = vec![
                    Brick::Header {
                        eyebrow: Some("DRAFT".into()),
                        title: if is_missing {
                            "Draft unavailable".into()
                        } else {
                            "Loading draft...".into()
                        },
                        stats: vec![InlineStat {
                            label: "state".into(),
                            value: if is_missing {
                                "unavailable".into()
                            } else {
                                "loading".into()
                            },
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Text(vec![TextRunBlock {
                        kind: if is_missing {
                            TextKind::Callout(Tone::Neutral)
                        } else {
                            TextKind::Body
                        },
                        content: if is_missing {
                            "This draft is no longer available — it may have been sent or deleted."
                                .into()
                        } else {
                            "Waiting for Mail sync to load this draft...".into()
                        },
                    }]),
                ];
                let actions = if is_missing {
                    vec![PanelAction::new("draft.close_missing", "Close")]
                } else {
                    Vec::new()
                };
                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label: "Draft".into(),
                    eyebrow: "DRAFT".into(),
                    title: if is_missing {
                        "draft unavailable".into()
                    } else {
                        "loading draft".into()
                    },
                    about: if is_missing {
                        "Draft unavailable".into()
                    } else {
                        "Loading restored draft".into()
                    },
                    max_width: panel.max_width,
                    document: UiDocument::new(bricks),
                    actions,
                    sql_queries: Vec::new(),
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            }
            let state_label = match draft.lifecycle {
                DraftLifecycle::QueuedSend => "sending (10s)",
                DraftLifecycle::Sending => "sending",
                DraftLifecycle::Sent => "sent",
                DraftLifecycle::Failed => "failed",
                _ if *sent => "sent",
                _ if *dirty => "unsaved",
                DraftLifecycle::SyncingDraft => "saving",
                DraftLifecycle::SavedServer => "saved",
                DraftLifecycle::Editing => "draft",
            };
            let state_tone = match draft.lifecycle {
                DraftLifecycle::QueuedSend | DraftLifecycle::Sending => Tone::Signal,
                DraftLifecycle::Failed => Tone::Alert,
                _ => Tone::Neutral,
            };
            let eyebrow = match draft.quoted.kind {
                QuotedKind::Reply => "REPLY",
                QuotedKind::Forward => "FORWARD",
                QuotedKind::None => "COMPOSE",
            };
            let title = if draft.subject.trim().is_empty() {
                "(no subject)".to_string()
            } else {
                draft.subject.clone()
            };

            let mut bricks = vec![Brick::Header {
                eyebrow: Some(eyebrow.into()),
                title: title.clone(),
                stats: vec![InlineStat {
                    label: "state".into(),
                    value: state_label.into(),
                    tone: state_tone,
                }],
            }];

            // Interactive Form in live mode (and clean editable form in demo mode too!)
            let mut form_fields = Vec::new();
            let aliases: Vec<_> = store.mail.all_aliases().collect();
            if !aliases.is_empty() {
                let options: Vec<SelectOption> = aliases
                    .iter()
                    .map(|a| {
                        let acc_name = store
                            .mail
                            .accounts
                            .iter()
                            .find(|acc| acc.id == a.account_id)
                            .map(|acc| acc.display_name.clone());
                        let label = if a.display_name.is_empty() {
                            a.email.clone()
                        } else {
                            format!("{} <{}>", a.display_name, a.email)
                        };
                        SelectOption {
                            value: a.id.clone(),
                            label,
                            detail: acc_name,
                        }
                    })
                    .collect();
                form_fields.push(FormField::Select {
                    id: "from".into(),
                    label: "FROM".into(),
                    selected_value: draft.alias_id.clone(),
                    options,
                });
            }

            let mut suggestions = store.mail.known_contacts.clone();
            if !store.mail_live_mode {
                for t in &store.threads {
                    if !suggestions
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&t.from_email))
                    {
                        suggestions.push(t.from_email.clone());
                    }
                }
            }

            form_fields.push(FormField::TextLine {
                id: "to".into(),
                label: "TO".into(),
                value: draft.to.clone(),
                placeholder: "recipient@example.com".into(),
                secret: false,
                read_only: *sent,
                suggestions: suggestions.clone(),
            });
            form_fields.push(FormField::TextLine {
                id: "cc".into(),
                label: "CC".into(),
                value: draft.cc.clone(),
                placeholder: "Optional Cc".into(),
                secret: false,
                read_only: *sent,
                suggestions,
            });
            form_fields.push(FormField::TextLine {
                id: "subject".into(),
                label: "SUBJECT".into(),
                value: draft.subject.clone(),
                placeholder: "Subject".into(),
                secret: false,
                read_only: *sent,
                suggestions: Vec::new(),
            });
            if store.mail_live_mode || !draft.attachments.is_empty() {
                form_fields.push(FormField::AttachmentList {
                    id: "attachments".into(),
                    label: if draft.forwarding_attachments_pending {
                        "ATTACHMENTS (downloading...)".into()
                    } else {
                        "ATTACHMENTS".into()
                    },
                    items: draft.attachments.clone(),
                    can_add: !*sent,
                });
            }
            bricks.push(Brick::Form(form_fields));

            if let Some(ref err) = draft.last_error {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.clone(),
                }]));
            }

            bricks.push(Brick::Editor {
                label: "BODY".into(),
                content: body.current().clone(),
                placeholder: "Write message...".into(),
                status: if *sent { state_label.into() } else { String::new() },
                can_undo: body.can_undo() && !*sent,
                can_redo: body.can_redo() && !*sent,
                presentation: crate::notes_model::EditorPresentation::Card,
                syntax: crate::notes_model::EditorSyntax::Plain,
                style_spans: Vec::new(),
                read_only: *sent,
                error: None,
                restored_selection: None,
                restored_selection_epoch: 0,
            });

            if draft.include_quoted && draft.quoted.kind != QuotedKind::None {
                let first_hdr_line = draft
                    .quoted
                    .header
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(match draft.quoted.kind {
                        QuotedKind::Forward => "Forwarded message",
                        _ => "Quoted message",
                    })
                    .trim()
                    .to_string();
                let mut quote_blocks = Vec::new();
                if !draft.quoted.header.trim().is_empty() {
                    let mut hdr_spans = Vec::new();
                    for (idx, line) in draft.quoted.header.lines().enumerate() {
                        if idx > 0 {
                            hdr_spans.push(crate::ui::InlineSpan::LineBreak);
                        }
                        hdr_spans.push(crate::ui::InlineSpan::plain(line));
                    }
                    quote_blocks.push(DocBlock::Paragraph {
                        align: crate::ui::Align::Left,
                        truncate: false,
                        spans: hdr_spans,
                    });
                }
                let body_doc = draft.quoted.preview_doc.clone().unwrap_or_else(|| {
                    // Strip leading RFC `> ` markers since `DocBlock::Quote` renders a clean vertical quote bar.
                    let clean_plain: String = draft
                        .quoted
                        .plain
                        .lines()
                        .map(|l| l.strip_prefix("> ").or_else(|| l.strip_prefix('>')).unwrap_or(l))
                        .collect::<Vec<_>>()
                        .join("\n");
                    RichDoc::plain_text(&clean_plain)
                });
                quote_blocks.extend(body_doc.blocks);
                bricks.push(Brick::RichDocument(RichDoc {
                    mode: crate::ui::DocMode::Original,
                    fallback_note: None,
                    blocks: vec![DocBlock::Quote {
                        toggle_id: "draft_quote".into(),
                        collapsed_label: Some(first_hdr_line),
                        expanded: *quote_expanded,
                        blocks: quote_blocks,
                    }],
                }));
            }

            let mut actions = vec![PanelAction::new(
                "draft.send",
                if *sent {
                    match draft.lifecycle {
                        DraftLifecycle::QueuedSend | DraftLifecycle::Sending => "Sending...",
                        _ => "Sent",
                    }
                } else {
                    "Send"
                },
            )
            .shortcut("⌘⏎")
            .tone(Tone::Strong)
            .enabled(!*sent && !draft.forwarding_attachments_pending)];

            if store.mail_live_mode {
                actions.push(
                    PanelAction::new("draft.attach", "Attach")
                        .shortcut("⇧⌘A")
                        .enabled(!*sent),
                );
                if let Some(ref clip) = store.files.clipboard
                    && !clip.paths.is_empty()
                {
                    let n = clip.paths.len();
                    actions.push(
                        PanelAction::new(
                            "draft.attach_clipboard",
                            if n == 1 {
                                "Attach from Files".into()
                            } else {
                                format!("Attach {n} from Files")
                            },
                        )
                        .enabled(!*sent),
                    );
                }
                actions.push(
                    PanelAction::new("draft.attach_system", "System Picker")
                        .enabled(!*sent),
                );
                actions.push(
                    PanelAction::new("draft.save", "Save Draft")
                        .shortcut("⌘S")
                        .enabled(!*sent),
                );
                if draft.quoted.kind != QuotedKind::None {
                    actions.push(
                        PanelAction::new(
                            "draft.toggle_quote",
                            if *quote_expanded {
                                "Hide Quote"
                            } else {
                                "Show Quote"
                            },
                        )
                        .shortcut("q"),
                    );
                    if draft.include_quoted && !*sent {
                        actions.push(PanelAction::new("draft.drop_quote", "Remove Quote"));
                    }
                }
                actions.push(
                    PanelAction::new("draft.discard", "Discard")
                        .shortcut("⇧⌘⌫")
                        .preview_shortcut("⌫")
                        .tone(Tone::Alert)
                        .enabled(!*sent),
                );
            } else {
                actions.push(
                    PanelAction::new("draft.append_bullet", "Append")
                        .shortcut("a")
                        .enabled(!*sent),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Draft".into(),
                eyebrow: eyebrow.into(),
                title,
                about: format!("Draft to {}", draft.to),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_draft".into(),
                    sql: format!(
                        "SELECT to_addr, cc_addr, subject, lifecycle FROM drafts WHERE id = '{}';",
                        sql_escape(&draft.id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: !*sent,
                is_editable: !*sent,
                custom_panel_generation: 0,
            }
        }
        PanelState::MailAccounts { list } => {
            let (rows, tags) = accounts_list_source(store);
            let vm = list.project(&rows, &tags);
            let has_accounts = !store.mail.accounts.is_empty();
            let mut acc_stats = vec![InlineStat {
                label: "connected".into(),
                value: store.mail.accounts.len().to_string(),
                tone: Tone::Neutral,
            }];
            if let Some(sync_stat) = aggregate_sync_stat(store) {
                acc_stats.push(sync_stat);
            }
            let mut bricks = vec![Brick::Header {
                eyebrow: Some("MAIL".into()),
                title: "accounts".into(),
                stats: acc_stats,
            }];
            if !has_accounts {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: "Connect Google (Mail + Calendar via OAuth 2.0 PKCE) or Fastmail (JMAP API token). Credentials stay strictly in OS Keychain / Android Keystore.".into(),
                }]));
            }
            bricks.push(Brick::ListView(vm));

            let mut actions = vec![
                PanelAction::new("accounts.add_gmail", "Add Google")
                    .shortcut("g")
                    .tone(Tone::Strong),
                PanelAction::new("accounts.add_fastmail", "Add Fastmail")
                    .shortcut("f")
                    .tone(Tone::Strong),
            ];
            if has_accounts {
                actions.push(PanelAction::new("accounts.sync", "Sync All").shortcut("r"));
                actions.push(
                    PanelAction::new("accounts.disconnect", "Disconnect")
                        .shortcut("⌘⌫")
                        .tone(Tone::Alert),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Accounts".into(),
                eyebrow: "ACCOUNTS".into(),
                title: "accounts".into(),
                about: format!("{} connected account(s)", store.mail.accounts.len()),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_accounts".into(),
                    sql: "SELECT id, provider, email, display_name, mail_enabled, calendar_enabled, last_synced_at FROM accounts ORDER BY email;".into(),
                    rows_returned: store.mail.accounts.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::AccountDetail {
            account_id,
            confirm_disconnect,
        } => {
            let Some(acc) = store.mail.accounts.iter().find(|a| a.id == *account_id) else {
                return empty_panel_view(panel, "Account not found");
            };
            let is_google = acc.provider == MailProviderKind::Gmail;
            let mut meta = vec![
                MetaEntry {
                    key: "Email".into(),
                    value: acc.email.clone(),
                    link: None,
                },
                MetaEntry {
                    key: "Provider".into(),
                    value: acc.provider.label().into(),
                    link: None,
                },
            ];
            if is_google {
                meta.push(MetaEntry {
                    key: "Identity".into(),
                    value: if acc.google_sub.is_empty() {
                        "Legacy grant (reconnect to bind verified Google sub)".into()
                    } else {
                        format!("Verified sub {}", acc.google_sub)
                    },
                    link: None,
                });
                meta.push(MetaEntry {
                    key: "Scopes".into(),
                    value: if acc.granted_scopes.is_empty() {
                        "Gmail (legacy)".into()
                    } else {
                        let mut labels = Vec::new();
                        if acc.has_mail_scopes() {
                            labels.push("Gmail");
                        }
                        if acc.has_calendar_scopes() {
                            labels.push("Google Calendar + FreeBusy");
                        }
                        if labels.is_empty() {
                            acc.granted_scopes.clone()
                        } else {
                            labels.join(" · ")
                        }
                    },
                    link: None,
                });
            }
            if let Some(ref err) = acc.last_error {
                meta.push(MetaEntry {
                    key: "Mail error".into(),
                    value: err.clone(),
                    link: None,
                });
            }
            if let Some(ref err) = acc.calendar_last_error {
                meta.push(MetaEntry {
                    key: "Calendar error".into(),
                    value: err.clone(),
                    link: None,
                });
            }

            let mut form_fields = vec![FormField::Toggle {
                id: "svc_mail".into(),
                label: "MAIL".into(),
                checked: acc.mail_enabled,
                detail: Some(if acc.mail_enabled {
                    format!("{} msgs synced", format_count(acc.synced_messages))
                } else {
                    "Paused (cache preserved)".into()
                }),
                read_only: false,
            }];
            if is_google {
                form_fields.push(FormField::Toggle {
                    id: "svc_calendar".into(),
                    label: "CALENDAR".into(),
                    checked: acc.calendar_enabled,
                    detail: Some(if acc.calendar_enabled {
                        "Google Calendar v3 active".into()
                    } else if acc.has_calendar_scopes() {
                        "Paused (Calendar scope already granted)".into()
                    } else {
                        "Enabling opens union-scope Google consent".into()
                    }),
                    read_only: false,
                });
            } else {
                form_fields.push(FormField::Toggle {
                    id: "svc_calendar_ro".into(),
                    label: "CALENDAR".into(),
                    checked: false,
                    detail: Some("Fastmail Calendar requires CalDAV (planned for v2)".into()),
                    read_only: true,
                });
            }

            let mut bricks = vec![
                Brick::Header {
                    eyebrow: Some("ACCOUNT".into()),
                    title: acc.display_name.clone(),
                    stats: vec![InlineStat {
                        label: "provider".into(),
                        value: acc.provider.label().into(),
                        tone: Tone::Neutral,
                    }],
                },
                Brick::Meta(meta),
                Brick::Form(form_fields),
            ];
            if *confirm_disconnect {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: "Removing this connection deletes local Mail & Calendar caches and credentials on this device. Remote data is untouched.".into(),
                }]));
            }

            let mut actions = Vec::new();
            if *confirm_disconnect {
                actions.push(
                    PanelAction::new("account_detail.disconnect_confirm", "Confirm Disconnect")
                        .shortcut("⌘⏎")
                        .tone(Tone::Alert),
                );
                actions.push(
                    PanelAction::new("account_detail.disconnect_cancel", "Cancel").shortcut("Esc"),
                );
            } else {
                if is_google {
                    actions.push(
                        PanelAction::new(
                            "account_detail.toggle_calendar",
                            if acc.calendar_enabled {
                                "Disable Calendar"
                            } else {
                                "Enable Calendar"
                            },
                        )
                        .shortcut("c")
                        .preview_shortcut("c")
                        .tone(Tone::Strong),
                    );
                    actions.push(
                        PanelAction::new("account_detail.reconnect", "Reconnect / Scopes")
                            .shortcut("r")
                            .preview_shortcut("r"),
                    );
                }
                actions.push(
                    PanelAction::new(
                        "account_detail.toggle_mail",
                        if acc.mail_enabled {
                            "Disable Mail"
                        } else {
                            "Enable Mail"
                        },
                    )
                    .shortcut("m")
                    .preview_shortcut("m"),
                );
                actions.push(
                    PanelAction::new("account_detail.disconnect_prompt", "Disconnect")
                        .shortcut("⌫")
                        .tone(Tone::Alert),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Account".into(),
                eyebrow: "ACCOUNT".into(),
                title: acc.email.clone(),
                about: format!(
                    "Account {} ({}) mail={} calendar={}",
                    acc.email,
                    acc.provider.label(),
                    acc.mail_enabled,
                    acc.calendar_enabled
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_account".into(),
                    sql: format!(
                        "SELECT id, provider, email, google_sub, mail_enabled, calendar_enabled FROM accounts WHERE id = '{}';",
                        sql_escape(&acc.id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::MailAccountSetup {
            provider,
            token_or_client_id,
            client_secret,
            display_name,
            enable_mail,
            enable_calendar,
            reconnect_account_id,
            submitted,
        } => {
            let (eyebrow, title, instructions, fields, primary_action) = match provider {
                MailProviderKind::Fastmail => (
                    "FASTMAIL · JMAP",
                    "connect fastmail".to_string(),
                    "Generate an API token in Fastmail Settings → Privacy & Security → Integrations → API tokens (Mail read/write scope). The token is stored in OS Keychain / Android Keystore.",
                    vec![
                        FormField::TextLine {
                            id: "display_name".into(),
                            label: "LABEL".into(),
                            value: display_name.clone(),
                            placeholder: "Fastmail".into(),
                            secret: false,
                            read_only: false,
                            suggestions: Vec::new(),
                        },
                        FormField::TextLine {
                            id: "token".into(),
                            label: "API TOKEN".into(),
                            value: token_or_client_id.clone(),
                            placeholder: "fmu1-...".into(),
                            secret: true,
                            read_only: false,
                            suggestions: Vec::new(),
                        },
                    ],
                    PanelAction::new(
                        "setup.connect_fastmail",
                        if *submitted {
                            "Connecting..."
                        } else {
                            "Connect Fastmail"
                        },
                    )
                    .shortcut("⌘⏎")
                    .tone(Tone::Strong),
                ),
                MailProviderKind::Gmail => (
                    "GOOGLE · OAUTH 2.0 PKCE",
                    if reconnect_account_id.is_some() {
                        "reconnect google".to_string()
                    } else {
                        "connect google".to_string()
                    },
                    "Sign in via Google OAuth 2.0 PKCE in your system browser. Select Mail and/or Calendar — union scopes are requested together so enabling Calendar never breaks Mail.",
                    vec![
                        FormField::Toggle {
                            id: "setup_enable_mail".into(),
                            label: "MAIL".into(),
                            checked: *enable_mail,
                            detail: Some("Gmail REST API v1".into()),
                            read_only: false,
                        },
                        FormField::Toggle {
                            id: "setup_enable_calendar".into(),
                            label: "CALENDAR".into(),
                            checked: *enable_calendar,
                            detail: Some("Google Calendar v3 + Meet + FreeBusy".into()),
                            read_only: false,
                        },
                        FormField::TextLine {
                            id: "client_id".into(),
                            label: "CLIENT ID".into(),
                            value: token_or_client_id.clone(),
                            placeholder: "xxxx.apps.googleusercontent.com (or paste OAuth JSON)"
                                .into(),
                            secret: false,
                            read_only: false,
                            suggestions: Vec::new(),
                        },
                        FormField::TextLine {
                            id: "client_secret".into(),
                            label: "CLIENT SECRET".into(),
                            value: client_secret.clone(),
                            placeholder: "GOCSPX-... (required for Google Desktop clients)".into(),
                            secret: true,
                            read_only: false,
                            suggestions: Vec::new(),
                        },
                    ],
                    PanelAction::new(
                        "setup.start_gmail_oauth",
                        if *submitted {
                            "Waiting for Browser..."
                        } else {
                            "Sign in with Google"
                        },
                    )
                    .shortcut("⌘⏎")
                    .tone(Tone::Strong)
                    .enabled(*enable_mail || *enable_calendar),
                ),
            };

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: format!("Connect {}", provider.label()),
                eyebrow: eyebrow.into(),
                title: title.clone(),
                about: format!("Configure {} account", provider.label()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(eyebrow.into()),
                        title,
                        stats: Vec::new(),
                    },
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Callout(Tone::Neutral),
                        content: instructions.into(),
                    }]),
                    Brick::Form(fields),
                ]),
                actions: vec![primary_action],
                sql_queries: Vec::new(),
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        _ => empty_panel_view(panel, "Mail panel"),
    }
}

fn mask_blocked_remote_images(blocks: &mut [DocBlock]) {
    for block in blocks {
        match block {
            DocBlock::Image {
                source_url: Some(_),
                local_path: None,
                alt,
                failed,
                ..
            } => {
                *failed = true;
                if alt.is_empty() {
                    *alt = "Remote image hidden in Spam/Trash".into();
                }
            }
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                mask_blocked_remote_spans(spans);
            }
            DocBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    mask_blocked_remote_spans(cell);
                }
                for row in rows {
                    for cell in row {
                        mask_blocked_remote_spans(cell);
                    }
                }
            }
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                mask_blocked_remote_images(blocks);
            }
            DocBlock::List { items, .. } => {
                for item in items {
                    mask_blocked_remote_images(item);
                }
            }
            DocBlock::Columns { cols } => {
                for col in cols {
                    mask_blocked_remote_images(col);
                }
            }
            _ => {}
        }
    }
}

fn mask_blocked_remote_spans(spans: &mut [crate::ui::InlineSpan]) {
    for s in spans {
        if let crate::ui::InlineSpan::InlineImage {
            source_url: Some(_),
            local_path: None,
            alt,
            failed,
            ..
        } = s
        {
            *failed = true;
            if alt.is_empty() {
                *alt = "Image hidden".into();
            }
        }
    }
}

/// Extracts `(client_id, client_secret)` if the user pastes Google Cloud Console's
/// downloaded OAuth 2.0 client JSON (`{"installed":{"client_id":...,"client_secret":...}}`,
/// `{"web":{...}}`, or a flat object).
pub(super) fn parse_google_oauth_client_json(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let client_id = extract_json_string_field(trimmed, "client_id")?;
    if client_id.is_empty() {
        return None;
    }
    let client_secret =
        extract_json_string_field(trimmed, "client_secret").filter(|s| !s.is_empty());
    Some((client_id, client_secret))
}

fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let (parsed_key, next_i) = parse_json_string(json, i)?;
        i = next_i;
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b':' {
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if parsed_key == key && j < bytes.len() && bytes[j] == b'"' {
                let (val, _) = parse_json_string(json, j)?;
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

fn parse_json_string(s: &str, start_quote: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start_quote) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                i += 1;
                let esc = *bytes.get(i)?;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => {
                        out.push('\\');
                        out.push(esc as char);
                    }
                }
                i += 1;
            }
            _ => {
                let ch = s[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}
