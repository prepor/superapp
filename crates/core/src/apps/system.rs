//! System introspection panels: Isolated Effects log and Effect detail inspector.

use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::{ActionEffect, ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view};

pub(super) fn from_key(key: &PanelKey) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "system.effects" => (
            PanelWidth::new(5),
            PanelState::EffectsLog {
                list: ListState::new(
                    "effects",
                    "Filter (@mail @note @files @clipboard @failed @applied @kind:)",
                ),
            },
        ),
        _ => (
            PanelWidth::new(6),
            PanelState::EffectDetail {
                effect_id: key.arg.parse::<u64>().unwrap_or(1),
            },
        ),
    }
}

pub(super) fn effects_list_source(effects: &EffectLog) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = effects
        .records()
        .iter()
        .rev()
        .map(|rec| {
            let failed = rec.status.is_failed();
            let subtitle = match &rec.status {
                EffectStatus::Applied => rec.subtitle.clone(),
                EffectStatus::Failed(err) => format!("ERROR · {}", err),
            };
            ListRow::new(format!("eff-{}", rec.id), &rec.summary)
                .subtitle(subtitle)
                .meta(format!("#{}", rec.id))
                .badge(
                    rec.status.badge_label(),
                    if failed { Tone::Alert } else { Tone::Neutral },
                )
                .target(NavTarget::new(
                    "system.effect_detail",
                    rec.id.to_string(),
                    format!("Effect #{}", rec.id),
                ))
                .search_blob(format!(
                    "{} {} {} {}",
                    rec.kind, rec.category, rec.summary, rec.subtitle
                ))
                .with_bool_tag("failed", failed)
                .with_bool_tag("applied", !failed)
                .with_bool_tag(&rec.category, true)
                .with_field_tag("kind", &rec.kind)
        })
        .collect();
    let tags = vec![
        FilterTagDef::boolean("failed", "Failed effects"),
        FilterTagDef::boolean("applied", "Applied effects"),
        FilterTagDef::boolean("mail", "Mail effects"),
        FilterTagDef::boolean("note", "Note effects"),
        FilterTagDef::boolean("files", "File effects"),
        FilterTagDef::boolean("clipboard", "Clipboard effects"),
        FilterTagDef::boolean("system", "System effects"),
        FilterTagDef::valued(
            "kind",
            "Effect kind",
            vec![
                "clipboard.copy".into(),
                "mail.send".into(),
                "mail.archive".into(),
                "note.save".into(),
                "files.delete".into(),
                "system.sync".into(),
            ],
        ),
    ];
    (rows, tags)
}

pub(super) fn execute_action(
    panel: &PanelInstance,
    action_id: &str,
    effects: &EffectLog,
) -> ActionOutcome {
    match &panel.state {
        PanelState::EffectsLog { .. } => match action_id {
            "effects.retry_failed" => ActionOutcome {
                effect_action: ActionEffect::RetryAllFailedEffects,
                emitted: Vec::new(),
            },
            "effects.simulate_error" => ActionOutcome {
                effect_action: ActionEffect::SimulateSyncError,
                emitted: Vec::new(),
            },
            _ => ActionOutcome::none(),
        },
        PanelState::EffectDetail { effect_id } => {
            let eid = *effect_id;
            match action_id {
                "effect.retry" => ActionOutcome {
                    effect_action: ActionEffect::RetryEffect(eid),
                    emitted: Vec::new(),
                },
                "effect.copy_payload" => {
                    if let Some(rec) = effects.record_by_id(eid) {
                        ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                            label: format!("Effect #{}", eid),
                            text: rec.effect.payload_text(),
                        })
                    } else {
                        ActionOutcome::none()
                    }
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
        PanelState::EffectsLog { list } => {
            let (rows, tags) = panel.list_source(store, effects).unwrap_or_default();
            let vm = list.project(&rows, &tags);
            let total = effects.records().len();
            let failed = effects.failed_count();

            let mut stats = vec![InlineStat {
                label: "recorded".into(),
                value: total.to_string(),
                tone: Tone::Neutral,
            }];
            if failed > 0 {
                stats.push(InlineStat {
                    label: "failed".into(),
                    value: failed.to_string(),
                    tone: Tone::Alert,
                });
            }

            let mut actions = vec![
                PanelAction::new("list.open", "Inspect").shortcut("⏎").tone(Tone::Strong),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
            ];
            if failed > 0 {
                actions.push(
                    PanelAction::new("effects.retry_failed", format!("Retry Failed ({})", failed))
                        .shortcut("r")
                        .tone(Tone::Alert),
                );
            }
            actions.push(PanelAction::new("effects.simulate_error", "Test Error").shortcut("x"));

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Effects".into(),
                eyebrow: "SYSTEM".into(),
                title: "effects".into(),
                about: format!("Isolated side-effect log ({} recorded, {} failed)", total, failed),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("SYSTEM".into()),
                        title: "effects".into(),
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_effects".into(),
                    sql: "SELECT id, kind, category, status, summary FROM system_effects ORDER BY id DESC;".into(),
                    rows_returned: total,
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        PanelState::EffectDetail { effect_id } => {
            let Some(rec) = effects.record_by_id(*effect_id) else {
                return empty_panel_view(panel, "Effect not found");
            };
            let failed_msg = match &rec.status {
                EffectStatus::Applied => None,
                EffectStatus::Failed(err) => Some(err.clone()),
            };
            let mut bricks = vec![
                Brick::Header {
                    eyebrow: Some(rec.category.to_uppercase()),
                    title: format!("effect #{}", rec.id),
                    stats: vec![InlineStat {
                        label: "status".into(),
                        value: rec.status.badge_label().into(),
                        tone: if failed_msg.is_some() {
                            Tone::Alert
                        } else {
                            Tone::Neutral
                        },
                    }],
                },
                Brick::Meta(vec![
                    MetaEntry {
                        key: "KIND".into(),
                        value: rec.kind.clone(),
                        link: None,
                    },
                    MetaEntry {
                        key: "SUMMARY".into(),
                        value: rec.summary.clone(),
                        link: None,
                    },
                ]),
            ];
            if let Some(err) = &failed_msg {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.clone(),
                }]));
            }
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Code {
                    language: "EFFECT".into(),
                    caption: Some("PAYLOAD".into()),
                },
                content: rec.effect.payload_text(),
            }]));

            let mut actions = vec![
                PanelAction::new("effect.copy_payload", "Copy Payload")
                    .shortcut("c")
                    .preview_shortcut("⇧C"),
            ];
            if failed_msg.is_some() {
                actions.insert(
                    0,
                    PanelAction::new("effect.retry", "Retry Effect")
                        .shortcut("r")
                        .preview_shortcut("⇧R")
                        .tone(Tone::Alert),
                );
            } else {
                actions.insert(
                    0,
                    PanelAction::new("effect.retry", "Replay Effect")
                        .shortcut("r")
                        .preview_shortcut("⇧R")
                        .tone(Tone::Strong),
                );
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Effect".into(),
                eyebrow: "EFFECT".into(),
                title: format!("effect #{}", rec.id),
                about: rec.summary.clone(),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "inspect_effect".into(),
                    sql: format!("SELECT * FROM system_effects WHERE id = {};", rec.id),
                    rows_returned: 1,
                }],
                supports_local_undo: false,
                is_editable: false,
            }
        }
        _ => empty_panel_view(panel, "System panel"),
    }
}
