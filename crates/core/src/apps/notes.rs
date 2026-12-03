//! Notes application panels: Index, local-undo Editor, and Backlinks.

use crate::effects::{Effect, EffectLog};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, NavTarget, Tone, UiDocument};

use super::{ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "notes.index" => (
            PanelWidth::new(4),
            PanelState::NotesIndex {
                list: ListState::new("notes", "Filter (@tag: @linked)"),
            },
        ),
        "notes.doc" => {
            let meta = store.notes.iter().find(|n| n.id == key.arg);
            let (note_id, title, body) = match meta {
                Some(m) => (m.id.clone(), m.title.clone(), m.initial_body.clone()),
                None => (key.arg.clone(), "Untitled".into(), String::new()),
            };
            (
                PanelWidth::new(7),
                PanelState::NoteEditor {
                    note_id,
                    title,
                    saved_body: body.clone(),
                    body: LocalUndoStack::new(body),
                },
            )
        }
        _ => (
            PanelWidth::new(4),
            PanelState::NoteBacklinks {
                note_id: key.arg.clone(),
                list: ListState::new("backlinks", "Filter (@kind:)"),
            },
        ),
    }
}

pub(super) fn notes_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .notes
        .iter()
        .map(|n| {
            let mut row = ListRow::new(&n.id, &n.title)
                .subtitle(
                    n.tags
                        .iter()
                        .map(|t| format!("#{}", t))
                        .collect::<Vec<_>>()
                        .join("  "),
                )
                .meta(&n.updated)
                .badge(format!("{} links", n.backlinks.len()), Tone::Neutral)
                .target(NavTarget::new("notes.doc", &n.id, &n.title))
                .search_blob(&n.initial_body)
                .with_bool_tag("linked", !n.backlinks.is_empty());
            for t in &n.tags {
                row = row.with_field_tag("tag", t);
            }
            row
        })
        .collect();
    let tags = vec![
        FilterTagDef::boolean("linked", "With backlinks"),
        FilterTagDef::valued(
            "tag",
            "Tag",
            vec![
                "core".into(),
                "ui-language".into(),
                "visual".into(),
                "testing".into(),
            ],
        ),
    ];
    (rows, tags)
}

pub(super) fn backlinks_list_source(
    note_id: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let backlinks = store
        .notes
        .iter()
        .find(|n| n.id == note_id)
        .map(|n| n.backlinks.clone())
        .unwrap_or_default();
    let rows = backlinks
        .iter()
        .enumerate()
        .map(|(i, (title, kind, arg))| {
            let group = kind.split('.').next().unwrap_or("link").to_string();
            ListRow::new(format!("bl-{}", i), title)
                .subtitle(format!("{}({})", kind, arg))
                .meta("ref")
                .badge(group.to_uppercase(), Tone::Neutral)
                .target(NavTarget::new(kind, arg, title))
                .with_field_tag("kind", &group)
        })
        .collect();
    let tags = vec![FilterTagDef::valued(
        "kind",
        "App kind",
        vec!["mail".into(), "tasks".into(), "agent".into()],
    )];
    (rows, tags)
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    let PanelState::NoteEditor {
        note_id,
        title,
        body,
        saved_body,
    } = &mut panel.state
    else {
        return ActionOutcome::none();
    };
    match action_id {
        "note.save" => {
            *saved_body = body.current().clone();
            let bytes = saved_body.len();
            if let Some(n) = store.notes.iter_mut().find(|n| n.id == *note_id) {
                n.initial_body = saved_body.clone();
                n.updated = "Just now".into();
            }
            ActionOutcome::none().with_effect(Effect::SaveNote {
                note_id: note_id.clone(),
                title: title.clone(),
                bytes,
            })
        }
        "note.append_thought" => {
            let mut next = body.current().clone();
            next.push_str("\n\n— Added revision (Cmd+Z undoes locally).");
            body.commit(next);
            ActionOutcome::none()
        }
        "note.backlinks" => ActionOutcome::open_child(
            NavTarget::new("notes.backlinks", note_id.clone(), "Backlinks"),
            true,
        ),
        _ => ActionOutcome::none(),
    }
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
    effects: &EffectLog,
) -> PanelView {
    match &panel.state {
        PanelState::NotesIndex { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Notes".into(),
                eyebrow: "NOTES".into(),
                title: "notes".into(),
                about: format!("{} documents", store.notes.len()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("NOTES".into()),
                        title: "notes".into(),
                        stats: vec![InlineStat {
                            label: "docs".into(),
                            value: store.notes.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions: vec![
                    PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ],
                sql_queries: vec![SqlQuery {
                    name: "list_notes".into(),
                    sql: "SELECT id, title, updated_at FROM notes ORDER BY updated_at DESC;".into(),
                    rows_returned: store.notes.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::NoteEditor {
            note_id,
            title,
            body,
            saved_body,
        } => {
            let dirty = body.current() != saved_body;
            let words = body.current().split_whitespace().count();
            let status = format!(
                "{} words · {} · undo {} / redo {}",
                words,
                if dirty { "modified" } else { "saved" },
                body.undo_depth(),
                body.redo_depth()
            );

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Note".into(),
                eyebrow: "NOTE".into(),
                title: title.clone(),
                about: format!("Note '{}' ({} words)", title, words),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("NOTE · LOCAL ⌘Z".into()),
                        title: title.clone(),
                        stats: vec![InlineStat {
                            label: "words".into(),
                            value: words.to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Editor {
                        label: "DOCUMENT".into(),
                        content: body.current().clone(),
                        placeholder: "Write...".into(),
                        status,
                        can_undo: body.can_undo(),
                        can_redo: body.can_redo(),
                    },
                ]),
                actions: vec![
                    PanelAction::new("note.save", if dirty { "Save *" } else { "Saved" })
                        .shortcut("⌘S")
                        .tone(if dirty { Tone::Strong } else { Tone::Neutral })
                        .enabled(dirty),
                    PanelAction::new("note.append_thought", "Append").shortcut("a"),
                    PanelAction::new("note.backlinks", "Backlinks")
                        .shortcut("b")
                        .preview_shortcut("⇧B"),
                    PanelAction::new("note.undo", "Undo")
                        .shortcut("⌘Z")
                        .enabled(body.can_undo()),
                    PanelAction::new("note.redo", "Redo")
                        .shortcut("⇧⌘Z")
                        .enabled(body.can_redo()),
                ],
                sql_queries: vec![SqlQuery {
                    name: "load_note".into(),
                    sql: format!(
                        "SELECT id, title, body FROM notes WHERE id = '{}';",
                        sql_escape(note_id)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: true,
                is_editable: true,
            }
        }
        PanelState::NoteBacklinks { note_id, list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Backlinks".into(),
                eyebrow: "LINKS".into(),
                title: "backlinks".into(),
                about: format!("{} backlinks to {}", rows.len(), note_id),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("REFERENCES".into()),
                        title: "backlinks".into(),
                        stats: vec![InlineStat {
                            label: "refs".into(),
                            value: rows.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions: vec![
                    PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                ],
                sql_queries: vec![SqlQuery {
                    name: "load_backlinks".into(),
                    sql: format!(
                        "SELECT source_key, title FROM links WHERE target_id = '{}';",
                        sql_escape(note_id)
                    ),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "Notes panel"),
    }
}
