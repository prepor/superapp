//! Tasks application panels: Roadmap overview and checkable Milestone detail.

use crate::effects::EffectLog;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, NavTarget, Tone, UiDocument};

use super::{
    ActionOutcome, DemoStore, PanelInstance, PanelState, TaskEntry, empty_panel_view, sql_escape,
};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "tasks.roadmap" => (
            PanelWidth::new(5),
            PanelState::RoadmapIndex {
                list: ListState::new("roadmap", "Filter (@phase: @owner:)"),
            },
        ),
        _ => {
            let ms = store.milestones.iter().find(|m| m.id == key.arg);
            let (milestone_id, tasks) = match ms {
                Some(m) => (m.id.clone(), m.initial_tasks.clone()),
                None => (key.arg.clone(), Vec::new()),
            };
            (
                PanelWidth::new(6),
                PanelState::MilestoneDetail {
                    milestone_id,
                    list: ListState::new("tasks", "Filter (@done @open @area:)"),
                    tasks: LocalUndoStack::new(tasks),
                },
            )
        }
    }
}

pub(super) fn roadmap_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .milestones
        .iter()
        .map(|m| {
            ListRow::new(&m.id, &m.title)
                .subtitle(&m.summary)
                .meta(&m.owner)
                .badge(&m.phase, Tone::Strong)
                .target(NavTarget::new("tasks.milestone", &m.id, &m.title))
                .with_field_tag("phase", &m.phase)
                .with_field_tag("owner", &m.owner)
        })
        .collect();
    let tags = vec![
        FilterTagDef::valued("phase", "Phase", vec!["Active".into(), "Review".into()]),
        FilterTagDef::valued("owner", "Owner", vec!["Shell".into(), "Spec".into()]),
    ];
    (rows, tags)
}

pub(super) fn milestone_list_source(tasks: &[TaskEntry]) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = tasks
        .iter()
        .map(|t| {
            ListRow::new(&t.id, &t.label)
                .subtitle(&t.detail)
                .checked(t.checked)
                .badge(&t.area, Tone::Neutral)
                .with_bool_tag("done", t.checked)
                .with_bool_tag("open", !t.checked)
                .with_field_tag("area", &t.area)
        })
        .collect();
    let tags = vec![
        FilterTagDef::boolean("done", "Completed tasks"),
        FilterTagDef::boolean("open", "Open tasks"),
        FilterTagDef::valued(
            "area",
            "Area",
            vec![
                "macOS".into(),
                "Visual".into(),
                "Sidebar".into(),
                "Overview".into(),
                "Testing".into(),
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
    if !matches!(panel.state, PanelState::MilestoneDetail { .. }) {
        return ActionOutcome::none();
    }
    let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
    let targets = panel
        .list_state()
        .map(|ls| ls.action_target_keys(&rows, &tags))
        .unwrap_or_default();

    let PanelState::MilestoneDetail { tasks, list, .. } = &mut panel.state else {
        return ActionOutcome::none();
    };
    match action_id {
        "milestone.toggle_task" => {
            list.retain_cursor_for(&rows, &tags);
            let mut next = tasks.current().clone();
            let mut toggled = 0;
            for item in &mut next {
                if targets.contains(&item.id) {
                    item.checked = !item.checked;
                    toggled += 1;
                }
            }
            if toggled > 0 {
                tasks.commit(next);
                list.clear_marks();
            }
            ActionOutcome::none()
        }
        "milestone.add_task" => {
            let mut next = tasks.current().clone();
            let n = next.len() + 1;
            next.push(TaskEntry {
                id: format!("t-new-{}", n),
                label: format!("Iteration item #{}", n),
                detail: "Supports panel-local Cmd+Z".into(),
                checked: false,
                area: "Next".into(),
            });
            tasks.commit(next);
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
        PanelState::RoadmapIndex { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Roadmap".into(),
                eyebrow: "TASKS".into(),
                title: "roadmap".into(),
                about: "Milestones and deliverables".into(),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("PLANNING".into()),
                        title: "roadmap".into(),
                        stats: vec![InlineStat {
                            label: "milestones".into(),
                            value: rows.len().to_string(),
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
                    name: "list_milestones".into(),
                    sql: "SELECT id, title, phase, owner FROM milestones;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::MilestoneDetail {
            milestone_id,
            list,
            tasks,
        } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let ms = store.milestones.iter().find(|m| m.id == *milestone_id);
            let title = ms
                .map(|m| m.title.clone())
                .unwrap_or_else(|| "Milestone".into());
            let done = tasks.current().iter().filter(|t| t.checked).count();
            let total = tasks.current().len();
            let marks = vm.marked_count;

            let actions = vec![
                PanelAction::new(
                    "milestone.toggle_task",
                    if marks > 0 {
                        format!("Toggle ({})", marks)
                    } else {
                        "Toggle Done".into()
                    },
                )
                .shortcut("t")
                .tone(Tone::Strong),
                PanelAction::new("milestone.add_task", "Add Task").shortcut("n"),
                PanelAction::new("milestone.undo", "Undo")
                    .shortcut("⌘Z")
                    .enabled(tasks.can_undo()),
                PanelAction::new("milestone.redo", "Redo")
                    .shortcut("⇧⌘Z")
                    .enabled(tasks.can_redo()),
            ];

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Milestone".into(),
                eyebrow: "MILESTONE".into(),
                title: title.clone(),
                about: format!("{} ({}/{})", title, done, total),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("MILESTONE · LOCAL ⌘Z".into()),
                        title,
                        stats: vec![
                            InlineStat {
                                label: "done".into(),
                                value: format!("{}/{}", done, total),
                                tone: Tone::Strong,
                            },
                            InlineStat {
                                label: "undo".into(),
                                value: tasks.undo_depth().to_string(),
                                tone: Tone::Neutral,
                            },
                        ],
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "load_tasks".into(),
                    sql: format!(
                        "SELECT id, label, checked FROM tasks WHERE milestone_id = '{}';",
                        sql_escape(milestone_id)
                    ),
                    rows_returned: total,
                }],
                supports_local_undo: true,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "Tasks panel"),
    }
}
