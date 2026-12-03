//! Files application panels: Directory browser and File inspector.

use crate::effects::{Effect, EffectLog};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::{ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

pub(super) fn normalize_dir_path(raw: &str) -> String {
    if raw.is_empty() {
        return "/superapp".into();
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn dir_title(dir_path: &str) -> String {
    let trimmed = dir_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".into();
    }
    let name = trimmed.rsplit('/').next().unwrap_or("files");
    format!("{}/", name)
}

pub(super) fn from_key(key: &PanelKey) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "files.dir" => {
            let dir_path = normalize_dir_path(&key.arg);
            (
                PanelWidth::new(5),
                PanelState::FilesDir {
                    dir_path: dir_path.clone(),
                    list: ListState::new(format!("dir-{}", dir_path), "Filter (@dir @ext:rs @recent)"),
                },
            )
        }
        _ => (
            PanelWidth::new(6),
            PanelState::FileCard {
                file_path: key.arg.clone(),
            },
        ),
    }
}

pub(super) fn dir_list_source(dir_path: &str, store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .files
        .iter()
        .filter(|f| !f.deleted && f.parent_dir == dir_path)
        .map(|f| {
            let target = if f.is_dir {
                NavTarget::new("files.dir", &f.path, &f.name)
            } else {
                NavTarget::new("files.card", &f.path, &f.name)
            };
            let mut row = ListRow::new(&f.path, &f.name)
                .subtitle(&f.summary)
                .meta(format!("{} · {}", f.size, f.modified))
                .target(target)
                .search_blob(format!("{} {}", f.path, f.preview_content))
                .with_bool_tag("dir", f.is_dir)
                .with_bool_tag("recent", f.modified_recently);
            if f.is_dir {
                row = row.badge("DIR", Tone::Strong);
            } else if let Some(ext) = &f.ext {
                row = row
                    .badge(ext.to_uppercase(), Tone::Neutral)
                    .with_field_tag("ext", ext);
            }
            row
        })
        .collect();
    let tags = vec![
        FilterTagDef::boolean("dir", "Directories"),
        FilterTagDef::boolean("recent", "Modified recently"),
        FilterTagDef::valued(
            "ext",
            "Extension",
            vec!["rs".into(), "md".into(), "toml".into()],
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
    if !matches!(panel.state, PanelState::FilesDir { .. }) {
        return ActionOutcome::none();
    }
    let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
    let targets = panel
        .list_state()
        .map(|ls| ls.action_target_keys(&rows, &tags))
        .unwrap_or_default();

    match action_id {
        "files.batch_delete" => {
            let mut removed = Vec::new();
            for f in &mut store.files {
                if targets.contains(&f.path) && !f.is_dir && !f.deleted {
                    f.deleted = true;
                    removed.push(f.path.clone());
                }
            }
            let next_target = panel
                .list_state_mut()
                .and_then(|ls| ls.advance_past_removed(&removed, &rows, &tags));
            if removed.is_empty() {
                ActionOutcome::none()
            } else {
                ActionOutcome::advance_preview(next_target)
                    .with_effect(Effect::DeleteFiles { paths: removed })
            }
        }
        "files.restore_all" => {
            for f in &mut store.files {
                if f.deleted {
                    f.deleted = false;
                }
            }
            ActionOutcome::none()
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
        PanelState::FilesDir { dir_path, list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let marks = vm.marked_count;
            let has_visible = !vm.rows.is_empty();
            let deleted_count = store.files.iter().filter(|f| f.deleted).count();
            let title = dir_title(dir_path);

            let mut actions = vec![
                PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
            ];
            if marks > 0 {
                actions.push(
                    PanelAction::new("files.batch_delete", format!("Remove ({})", marks))
                        .shortcut("d")
                        .tone(Tone::Alert),
                );
            } else {
                if has_visible {
                    actions.push(
                        PanelAction::new("files.batch_delete", "Remove")
                            .shortcut("d")
                            .tone(Tone::Alert),
                    );
                }
                actions.push(PanelAction::new("list.mark_all", "Mark All").shortcut("⌘A"));
            }
            if deleted_count > 0 {
                actions.push(
                    PanelAction::new("files.restore_all", format!("Restore ({})", deleted_count))
                        .shortcut("x"),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Files".into(),
                eyebrow: "FILES".into(),
                title: title.clone(),
                about: format!("Directory {} ({} entries)", dir_path, rows.len()),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(dir_path.to_uppercase()),
                        title,
                        stats: vec![InlineStat {
                            label: "entries".into(),
                            value: rows.len().to_string(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "dir_entries".into(),
                    sql: format!(
                        "SELECT path, is_dir, ext, size FROM fs_entries WHERE parent = '{}';",
                        sql_escape(dir_path)
                    ),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::FileCard { file_path } => {
            let Some(f) = store.files.iter().find(|f| f.path == *file_path) else {
                return empty_panel_view(panel, "File not found");
            };
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "File".into(),
                eyebrow: "FILE".into(),
                title: f.name.clone(),
                about: format!("{} ({})", f.path, f.size),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(f.ext.as_deref().unwrap_or("FILE").to_uppercase()),
                        title: f.name.clone(),
                        stats: vec![
                            InlineStat {
                                label: "size".into(),
                                value: f.size.clone(),
                                tone: Tone::Neutral,
                            },
                            InlineStat {
                                label: "mod".into(),
                                value: f.modified.clone(),
                                tone: Tone::Neutral,
                            },
                        ],
                    },
                    Brick::Meta(vec![
                        MetaEntry {
                            key: "PATH".into(),
                            value: f.path.clone(),
                            link: None,
                        },
                        MetaEntry {
                            key: "NOTE".into(),
                            value: f.summary.clone(),
                            link: None,
                        },
                    ]),
                    Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Code {
                            language: f.ext.clone().unwrap_or_else(|| "TXT".into()).to_uppercase(),
                            caption: Some("SOURCE".into()),
                        },
                        content: f.preview_content.clone(),
                    }]),
                ]),
                actions: Vec::new(),
                sql_queries: vec![SqlQuery {
                    name: "stat_file".into(),
                    sql: format!(
                        "SELECT * FROM fs_entries WHERE path = '{}';",
                        sql_escape(&f.path)
                    ),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "Files panel"),
    }
}
