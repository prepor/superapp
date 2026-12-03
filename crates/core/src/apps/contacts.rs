//! People application panels: Contacts directory and Contact card.

use crate::effects::EffectLog;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::{
    ActionOutcome, DemoStore, PanelInstance, PanelState, dedup_preserve_order, empty_panel_view,
    sql_escape,
};

pub(super) fn from_key(key: &PanelKey) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "contacts.list" => (
            PanelWidth::new(4),
            PanelState::ContactsList {
                list: ListState::new("contacts", "Filter (@loc: @role:)"),
            },
        ),
        _ => (
            PanelWidth::new(5),
            PanelState::ContactCard {
                contact_id: key.arg.clone(),
            },
        ),
    }
}

pub(super) fn contacts_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .contacts
        .iter()
        .map(|c| {
            ListRow::new(&c.id, &c.name)
                .subtitle(&c.role)
                .meta(&c.location)
                .target(NavTarget::new("contacts.card", &c.id, &c.name))
                .search_blob(format!("{} {}", c.email, c.notes))
                .with_field_tag("loc", &c.location)
                .with_field_tag("role", &c.role)
        })
        .collect();
    let locs = dedup_preserve_order(store.contacts.iter().map(|c| c.location.clone()));
    let tags = vec![
        FilterTagDef::valued("loc", "City", locs),
        FilterTagDef::valued(
            "role",
            "Role",
            vec![
                "Design".into(),
                "Systems".into(),
                "Database".into(),
                "Mobile".into(),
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
    match &panel.state {
        PanelState::ContactsList { .. } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();
            match action_id {
                "contacts.batch_email" => {
                    let emails: Vec<String> = store
                        .contacts
                        .iter()
                        .filter(|c| targets.contains(&c.id))
                        .map(|c| c.email.clone())
                        .collect();
                    if emails.is_empty() {
                        return ActionOutcome::none();
                    }
                    if let Some(ls) = panel.list_state_mut() {
                        ls.clear_marks();
                    }
                    let arg = if emails.len() == 1 {
                        format!("to:{}", emails[0])
                    } else {
                        format!("group:{}", emails.join(", "))
                    };
                    ActionOutcome::open_child(
                        NavTarget::new("mail.draft", arg, format!("Draft ({})", emails.len())),
                        false,
                    )
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::ContactCard { contact_id } => {
            let cid = contact_id.clone();
            match action_id {
                "contact.open_thread" => store
                    .contacts
                    .iter()
                    .find(|c| c.id == cid)
                    .and_then(|c| c.primary_thread_id.as_ref())
                    .map(|tid| {
                        ActionOutcome::open_child(
                            NavTarget::new("mail.thread", tid, "Recent Thread"),
                            false,
                        )
                    })
                    .unwrap_or_else(ActionOutcome::none),
                "contact.compose" => store
                    .contacts
                    .iter()
                    .find(|c| c.id == cid)
                    .map(|c| {
                        ActionOutcome::open_child(
                            NavTarget::new(
                                "mail.draft",
                                format!("to:{}", c.email),
                                format!("Mail {}", c.name),
                            ),
                            false,
                        )
                    })
                    .unwrap_or_else(ActionOutcome::none),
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
        PanelState::ContactsList { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let marks = vm.marked_count;
            let has_visible = !vm.rows.is_empty();

            let mut actions = vec![
                PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
            ];
            if marks > 0 {
                actions.push(
                    PanelAction::new("contacts.batch_email", format!("Email ({})", marks))
                        .shortcut("c")
                        .tone(Tone::Strong),
                );
            } else if has_visible {
                actions.push(
                    PanelAction::new("contacts.batch_email", "Email")
                        .shortcut("c")
                        .tone(Tone::Strong),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Contacts".into(),
                eyebrow: "PEOPLE".into(),
                title: "contacts".into(),
                about: format!("{} people", store.contacts.len()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("PEOPLE".into()),
                        title: "contacts".into(),
                        stats: vec![InlineStat {
                            label: "total".into(),
                            value: store.contacts.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_contacts".into(),
                    sql: "SELECT id, name, role, email, location FROM contacts ORDER BY name;".into(),
                    rows_returned: store.contacts.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::ContactCard { contact_id } => {
            let Some(c) = store.contacts.iter().find(|c| c.id == *contact_id) else {
                return empty_panel_view(panel, "Unknown contact");
            };
            let mut actions = vec![
                PanelAction::new("contact.compose", "Mail")
                    .shortcut("c")
                    .preview_shortcut("⇧C")
                    .tone(Tone::Strong),
            ];
            if c.primary_thread_id.is_some() {
                actions.push(
                    PanelAction::new("contact.open_thread", "Thread")
                        .shortcut("t")
                        .preview_shortcut("⇧T"),
                );
            }
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Contact".into(),
                eyebrow: "PERSON".into(),
                title: c.name.clone(),
                about: format!("{} ({})", c.role, c.email),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("PERSON".into()),
                        title: c.name.clone(),
                        stats: Vec::new(),
                    },
                    Brick::Meta(vec![
                        MetaEntry {
                            key: "ROLE".into(),
                            value: c.role.clone(),
                            link: None,
                        },
                        MetaEntry {
                            key: "EMAIL".into(),
                            value: c.email.clone(),
                            link: None,
                        },
                        MetaEntry {
                            key: "CITY".into(),
                            value: c.location.clone(),
                            link: None,
                        },
                    ]),
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Body,
                        content: c.notes.clone(),
                    }]),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_contact".into(),
                    sql: format!(
                        "SELECT * FROM contacts WHERE id = '{}';",
                        sql_escape(&c.id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "Contacts panel"),
    }
}
