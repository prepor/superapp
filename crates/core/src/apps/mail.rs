//! Mail application panels: Inbox, Thread viewer, and Draft composer.

use crate::effects::{Effect, EffectLog};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, FeedEntry, InlineStat, MetaEntry, NavTarget, Tone, UiDocument};

use super::{
    ActionOutcome, DemoStore, PanelInstance, PanelState, dedup_preserve_order, empty_panel_view,
    sql_escape,
};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "mail.inbox" => (
            PanelWidth::new(5),
            PanelState::MailInbox {
                list: ListState::new("inbox", "Filter (@unread @from: @starred)"),
            },
        ),
        "mail.thread" => (
            PanelWidth::new(6),
            PanelState::MailThread {
                thread_id: key.arg.clone(),
            },
        ),
        _ => {
            let (to, subject, body) = if let Some(t) = store.threads.iter().find(|t| t.id == key.arg)
            {
                (
                    t.from_email.clone(),
                    format!("Re: {}", t.subject),
                    format!(
                        "Hi {},\n\nIterating on the v2 prototype now.\n",
                        t.from_name.split_whitespace().next().unwrap_or("there")
                    ),
                )
            } else if let Some(recipient) = key.arg.strip_prefix("to:") {
                let first_name = store
                    .contacts
                    .iter()
                    .find(|c| c.email.eq_ignore_ascii_case(recipient))
                    .and_then(|c| c.name.split_whitespace().next())
                    .unwrap_or("there");
                (
                    recipient.to_string(),
                    "Superapp v2 — Follow-up".into(),
                    format!("Hi {},\n\n", first_name),
                )
            } else if let Some(group) = key.arg.strip_prefix("group:") {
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
            (
                PanelWidth::new(6),
                PanelState::MailDraft {
                    to,
                    subject,
                    body: LocalUndoStack::new(body),
                    sent: false,
                },
            )
        }
    }
}

pub(super) fn inbox_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .threads
        .iter()
        .filter(|t| !t.archived)
        .map(|t| {
            let snippet = t.messages.last().map(|m| m.body.as_str()).unwrap_or("");
            let mut row = ListRow::new(&t.id, &t.subject)
                .subtitle(format!("{} — {}", t.from_name, snippet))
                .meta(&t.time)
                .unread(t.unread)
                .starred(t.starred)
                .target(NavTarget::new("mail.thread", &t.id, &t.subject))
                .search_blob(format!("{} {} {}", t.from_email, t.from_name, snippet))
                .with_bool_tag("unread", t.unread)
                .with_bool_tag("starred", t.starred)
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
        FilterTagDef::boolean("starred", "Starred threads"),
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

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
    effects: &EffectLog,
) -> ActionOutcome {
    match &mut panel.state {
        PanelState::MailInbox { .. } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();

            match action_id {
                "inbox.compose" => ActionOutcome::open_child(
                    NavTarget::new("mail.draft", "new", "New Email Draft"),
                    false,
                ),
                "inbox.batch_archive" => {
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
                        ActionOutcome::advance_preview(next_target)
                            .with_effect(Effect::ArchiveThreads {
                                thread_ids: archived_ids,
                            })
                    }
                }
                "inbox.batch_read" => {
                    if let Some(ls) = panel.list_state_mut() {
                        ls.retain_cursor_for(&rows, &tags);
                    }
                    for t in &mut store.threads {
                        if targets.contains(&t.id) {
                            t.unread = false;
                        }
                    }
                    if let Some(ls) = panel.list_state_mut() {
                        for k in &targets {
                            ls.marks.remove(k);
                        }
                    }
                    ActionOutcome::none()
                }
                "inbox.batch_star" => {
                    if let Some(ls) = panel.list_state_mut() {
                        ls.retain_cursor_for(&rows, &tags);
                    }
                    for t in &mut store.threads {
                        if targets.contains(&t.id) {
                            t.starred = !t.starred;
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
        PanelState::MailThread { thread_id } => {
            let tid = thread_id.clone();
            match action_id {
                "thread.reply" => ActionOutcome::open_child(
                    NavTarget::new("mail.draft", &tid, "Reply Draft"),
                    false,
                ),
                "thread.contact" => store
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| {
                        ActionOutcome::open_child(
                            NavTarget::new("contacts.card", &t.from_contact_id, &t.from_name),
                            false,
                        )
                    })
                    .unwrap_or_else(ActionOutcome::none),
                "thread.toggle_star" => {
                    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                        t.starred = !t.starred;
                        ActionOutcome::item_mutated(tid)
                    } else {
                        ActionOutcome::none()
                    }
                }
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
                        ActionOutcome::item_removed(tid.clone())
                            .with_effect(Effect::ArchiveThreads {
                                thread_ids: vec![tid],
                            })
                    } else {
                        ActionOutcome::none()
                    }
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::MailDraft {
            to,
            subject,
            body,
            sent,
        } => {
            if *sent {
                return ActionOutcome::none();
            }
            match action_id {
                "draft.send" => {
                    *sent = true;
                    ActionOutcome::none().with_effect(Effect::SendMail {
                        to: to.clone(),
                        subject: subject.clone(),
                        body: body.current().clone(),
                    })
                }
                "draft.append_bullet" => {
                    let mut next = body.current().clone();
                    next.push_str("\n- Follow-up: verified headless suite & monochrome layout.");
                    body.commit(next);
                    ActionOutcome::none()
                }
                _ => ActionOutcome::none(),
            }
        }
        _ => ActionOutcome::none(),
    }
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
    effects: &EffectLog,
) -> PanelView {
    match &panel.state {
        PanelState::MailInbox { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let unread_count = store.threads.iter().filter(|t| !t.archived && t.unread).count();
            let archived_count = store.threads.iter().filter(|t| t.archived).count();
            let marks = vm.marked_count;
            let has_visible = !vm.rows.is_empty();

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
            if marks > 0 {
                stats.push(InlineStat {
                    label: "marked".into(),
                    value: marks.to_string(),
                    tone: Tone::Strong,
                });
            }

            let mut actions = vec![
                PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
                PanelAction::new("inbox.compose", "Compose").shortcut("c"),
            ];
            if marks > 0 {
                actions.push(
                    PanelAction::new("inbox.batch_archive", format!("Archive ({})", marks))
                        .shortcut("e")
                        .tone(Tone::Alert),
                );
                actions.push(
                    PanelAction::new("inbox.batch_read", format!("Read ({})", marks)).shortcut("m"),
                );
                actions.push(
                    PanelAction::new("inbox.batch_star", format!("Star ({})", marks)).shortcut("s"),
                );
            } else {
                if has_visible {
                    actions.push(
                        PanelAction::new("inbox.batch_archive", "Archive")
                            .shortcut("e")
                            .tone(Tone::Alert),
                    );
                    actions.push(PanelAction::new("inbox.batch_read", "Read").shortcut("m"));
                    actions.push(PanelAction::new("inbox.batch_star", "Star").shortcut("s"));
                }
                actions.push(PanelAction::new("list.mark_all", "Mark All").shortcut("⌘A"));
            }
            if archived_count > 0 {
                actions.push(
                    PanelAction::new("inbox.restore_archived", format!("Restore ({})", archived_count))
                        .shortcut("x"),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Mail Inbox".into(),
                eyebrow: "MAIL".into(),
                title: "inbox".into(),
                about: format!("Primary inbox ({} unread, {} marked)", unread_count, marks),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("MAIL".into()),
                        title: "inbox".into(),
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_inbox_threads".into(),
                    sql: "SELECT id, subject, sender_id, unread, starred, updated_at FROM mail_threads WHERE archived = 0 ORDER BY updated_at DESC;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::MailThread { thread_id } => {
            let Some(t) = store.threads.iter().find(|t| t.id == *thread_id) else {
                return empty_panel_view(panel, "Thread not found");
            };
            let status_text = match (t.archived, t.unread, t.starred) {
                (true, _, _) => "Archived",
                (false, true, true) => "Unread · Starred",
                (false, true, false) => "Unread",
                (false, false, true) => "Read · Starred",
                (false, false, false) => "Read",
            };
            let feed: Vec<FeedEntry> = t
                .messages
                .iter()
                .map(|m| FeedEntry {
                    id: m.id.clone(),
                    author: m.sender.clone(),
                    role: Some(m.role.clone()),
                    timestamp: m.timestamp.clone(),
                    body: m.body.clone(),
                    emphasized: m.sender == "You",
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
                            link: Some(NavTarget::new("contacts.card", &t.from_contact_id, &t.from_name)),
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
                        .preview_shortcut("⇧R")
                        .tone(Tone::Strong),
                    PanelAction::new("thread.toggle_star", if t.starred { "Unstar" } else { "Star" })
                        .shortcut("s")
                        .preview_shortcut("⇧S"),
                    PanelAction::new("thread.toggle_read", if t.unread { "Read" } else { "Unread" })
                        .shortcut("m")
                        .preview_shortcut("⇧M"),
                    PanelAction::new("thread.contact", "Sender")
                        .shortcut("p")
                        .preview_shortcut("⇧P"),
                    PanelAction::new("thread.archive", "Archive")
                        .shortcut("e")
                        .preview_shortcut("⇧E")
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
                        sql: format!("SELECT id, sender, body, sent_at FROM mail_messages WHERE thread_id = '{}' ORDER BY sent_at;", esc_id),
                        rows_returned: t.messages.len(),
                    },
                ],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::MailDraft {
            to,
            subject,
            body,
            sent,
        } => {
            let status = if *sent {
                "Sent".into()
            } else {
                format!("undo {} · redo {}", body.undo_depth(), body.redo_depth())
            };
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Draft".into(),
                eyebrow: "DRAFT".into(),
                title: subject.clone(),
                about: format!("Draft to {}", to),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("COMPOSE".into()),
                        title: subject.clone(),
                        stats: vec![InlineStat {
                            label: "state".into(),
                            value: if *sent { "sent".into() } else { "draft".into() },
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Meta(vec![MetaEntry {
                        key: "TO".into(),
                        value: to.clone(),
                        link: None,
                    }]),
                    Brick::Editor {
                        label: "BODY".into(),
                        content: body.current().clone(),
                        placeholder: "Write message...".into(),
                        status,
                        can_undo: body.can_undo() && !*sent,
                        can_redo: body.can_redo() && !*sent,
                    },
                ]),
                actions: vec![
                    PanelAction::new("draft.send", if *sent { "Sent" } else { "Send" })
                        .shortcut("⌘⏎")
                        .tone(Tone::Strong)
                        .enabled(!*sent),
                    PanelAction::new("draft.append_bullet", "Append")
                        .shortcut("a")
                        .enabled(!*sent),
                    PanelAction::new("draft.undo", "Undo")
                        .shortcut("⌘Z")
                        .enabled(body.can_undo() && !*sent),
                    PanelAction::new("draft.redo", "Redo")
                        .shortcut("⇧⌘Z")
                        .enabled(body.can_redo() && !*sent),
                ],
                sql_queries: vec![SqlQuery {
                    name: "load_draft".into(),
                    sql: format!(
                        "SELECT to_addr, subject, body FROM mail_drafts WHERE key = '{}';",
                        sql_escape(&panel.key.arg)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: !*sent,
                is_editable: !*sent,
            }
        }
        _ => empty_panel_view(panel, "Mail panel"),
    }
}
