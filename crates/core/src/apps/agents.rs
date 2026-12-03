//! Agents application panels: Session directory and live conversation transcript.

use crate::effects::EffectLog;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, FeedEntry, InlineStat, MetaEntry, NavTarget, Tone, UiDocument};

use super::{ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

pub(super) fn from_key(key: &PanelKey) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "agent.sessions" => (
            PanelWidth::new(4),
            PanelState::AgentSessions {
                list: ListState::new("agents", "Filter (@status: @model:)"),
            },
        ),
        _ => (
            PanelWidth::new(7),
            PanelState::AgentConversation {
                session_id: key.arg.clone(),
            },
        ),
    }
}

pub(super) fn sessions_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = store
        .agent_sessions
        .iter()
        .map(|s| {
            ListRow::new(&s.id, &s.title)
                .subtitle(&s.summary)
                .meta(&s.model)
                .badge(&s.status, Tone::Neutral)
                .target(NavTarget::new("agent.session", &s.id, &s.title))
                .search_blob(&s.attached_context)
                .with_field_tag("status", &s.status)
                .with_field_tag("model", &s.model)
        })
        .collect();
    let tags = vec![
        FilterTagDef::valued("status", "Status", vec!["Ready".into(), "Idle".into()]),
        FilterTagDef::valued("model", "Model", vec!["Claude".into(), "Gemini".into()]),
    ];
    (rows, tags)
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    let PanelState::AgentConversation { session_id } = &panel.state else {
        return ActionOutcome::none();
    };
    if action_id == "agent.ask_followup"
        && let Some(s) = store.agent_sessions.iter_mut().find(|s| s.id == *session_id)
    {
        let n = s.turns.len() + 1;
        s.turns.push(FeedEntry {
            id: format!("at-{}", n),
            author: "Shell Auditor".into(),
            role: Some("Live check".into()),
            timestamp: "Just now".into(),
            body: "All invariants verified: semantic bricks, true monochrome, live sidebar navigation, isolated effects.".into(),
            emphasized: true,
        });
    }
    ActionOutcome::none()
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
    effects: &EffectLog,
) -> PanelView {
    match &panel.state {
        PanelState::AgentSessions { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Agents".into(),
                eyebrow: "AGENTS".into(),
                title: "agents".into(),
                about: "Context-aware sessions".into(),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("AGENTS".into()),
                        title: "agents".into(),
                        stats: vec![InlineStat {
                            label: "sessions".into(),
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
                    name: "list_sessions".into(),
                    sql: "SELECT id, title, model, status FROM agent_sessions;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::AgentConversation { session_id } => {
            let Some(s) = store.agent_sessions.iter().find(|s| s.id == *session_id) else {
                return empty_panel_view(panel, "Session not found");
            };
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Agent".into(),
                eyebrow: "AGENT".into(),
                title: s.title.clone(),
                about: s.summary.clone(),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some(s.model.to_uppercase()),
                        title: s.title.clone(),
                        stats: vec![InlineStat {
                            label: "status".into(),
                            value: s.status.clone(),
                            tone: Tone::Neutral,
                        }],
                    },
                    Brick::Meta(vec![MetaEntry {
                        key: "CONTEXT".into(),
                        value: s.attached_context.clone(),
                        link: None,
                    }]),
                    Brick::Feed(s.turns.clone()),
                ]),
                actions: vec![
                    PanelAction::new("agent.ask_followup", "Run Audit")
                        .shortcut("r")
                        .preview_shortcut("⇧R")
                        .tone(Tone::Strong),
                ],
                sql_queries: vec![SqlQuery {
                    name: "load_turns".into(),
                    sql: format!(
                        "SELECT author, body FROM agent_turns WHERE session_id = '{}';",
                        sql_escape(&s.id)
                    ),
                    rows_returned: s.turns.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "Agents panel"),
    }
}
