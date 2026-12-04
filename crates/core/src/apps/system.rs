//! System introspection panels: Isolated Effects log, Effect detail inspector,
//! and Navigation History timeline panel.

use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::history::{NavEventKind, NavHistory};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::{ActionEffect, ActionOutcome, PanelInstance, PanelState, empty_panel_view};

pub(super) fn from_key(key: &PanelKey) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "system.effects" => (
            PanelWidth::new(5),
            PanelState::EffectsLog {
                list: ListState::new(
                    "effects",
                    "Filter (@mail @agent @clipboard @system @failed @applied @kind:)",
                ),
            },
        ),
        "system.history" => (
            PanelWidth::new(5),
            PanelState::NavHistoryLog {
                list: ListState::new(
                    "history",
                    "Filter (@current @past @future @kind: @locus:)",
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

fn nav_kind_slug(kind: NavEventKind) -> &'static str {
    match kind {
        NavEventKind::Boot => "start",
        NavEventKind::OpenedPanel => "opened",
        NavEventKind::PreviewedPanel => "previewed",
        NavEventKind::PromotedPreview => "promoted",
        NavEventKind::ClosedPanel => "closed",
        NavEventKind::FocusedPanel => "focused",
        NavEventKind::SwitchedHierarchy => "chain",
        NavEventKind::SwitchedLocus => "locus",
        NavEventKind::ExtractedToLocus => "extracted",
        NavEventKind::MovedToSidebar => "sidebar",
    }
}

pub(super) fn history_list_source(history: &NavHistory) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let entries = history.entries();
    let cursor = history.cursor();
    let mut locus_vals: Vec<String> = Vec::new();

    let rows = entries
        .iter()
        .enumerate()
        .rev()
        .map(|(idx, entry)| {
            let is_cur = idx == cursor;
            let is_past = idx < cursor;
            let is_future = idx > cursor;
            let locus_num = (entry.locus_index + 1).to_string();
            if !locus_vals.contains(&locus_num) {
                locus_vals.push(locus_num.clone());
            }
            let slug = nav_kind_slug(entry.kind);
            let mut row = ListRow::new(format!("nav-{}", entry.seq), &entry.title)
                .subtitle(format!("{} · {}", entry.kind.label(), entry.panel_key.display()))
                .meta(format!("locus {}", locus_num))
                .unread(is_cur)
                .search_blob(format!(
                    "{} {} {} locus {}",
                    entry.title,
                    entry.kind.label(),
                    entry.panel_key.display(),
                    locus_num
                ))
                .with_bool_tag("current", is_cur)
                .with_bool_tag("past", is_past)
                .with_bool_tag("future", is_future)
                .with_field_tag("kind", slug)
                .with_field_tag("locus", &locus_num);
            if is_cur {
                row = row.badge("NOW", Tone::Strong);
            } else if is_future {
                row = row.badge("FWD", Tone::Neutral);
            }
            row
        })
        .collect();

    locus_vals.sort_by_key(|v| v.parse::<usize>().unwrap_or(0));
    let tags = vec![
        FilterTagDef::boolean("current", "Current history position"),
        FilterTagDef::boolean("past", "Earlier steps (Back)"),
        FilterTagDef::boolean("future", "Forward steps"),
        FilterTagDef::valued(
            "kind",
            "Navigation event kind",
            vec![
                "opened".into(),
                "focused".into(),
                "previewed".into(),
                "promoted".into(),
                "closed".into(),
                "locus".into(),
                "sidebar".into(),
                "extracted".into(),
            ],
        ),
        FilterTagDef::valued("locus", "Locus number", locus_vals),
    ];
    (rows, tags)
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
        FilterTagDef::boolean("agent", "Agent effects"),
        FilterTagDef::boolean("custom_panel", "Custom panel effects & audits"),
        FilterTagDef::boolean("clipboard", "Clipboard effects"),
        FilterTagDef::boolean("system", "System effects"),
        FilterTagDef::valued(
            "kind",
            "Effect kind",
            vec![
                "clipboard.copy".into(),
                "mail.send".into(),
                "mail.archive".into(),
                "agent.send".into(),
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
    history: &NavHistory,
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
        PanelState::NavHistoryLog { list } => match action_id {
            "history.jump" => {
                let (rows, tags) = history_list_source(history);
                let vm = list.project(&rows, &tags);
                let key = vm
                    .rows
                    .iter()
                    .find(|r| r.is_cursor)
                    .or_else(|| vm.rows.first())
                    .map(|r| r.key.as_str());
                if let Some(seq) = key
                    .and_then(|k| k.strip_prefix("nav-"))
                    .and_then(|s| s.parse::<u64>().ok())
                    && let Some(idx) = history.entries().iter().position(|e| e.seq == seq)
                {
                    return ActionOutcome {
                        effect_action: ActionEffect::JumpHistory(idx),
                        emitted: Vec::new(),
                    };
                }
                ActionOutcome::none()
            }
            "history.back" => ActionOutcome {
                effect_action: ActionEffect::NavBack,
                emitted: Vec::new(),
            },
            "history.forward" => ActionOutcome {
                effect_action: ActionEffect::NavForward,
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
    effects: &EffectLog,
    history: &NavHistory,
) -> PanelView {
    match &panel.state {
        PanelState::EffectsLog { list } => {
            let (rows, tags) = effects_list_source(effects);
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
                custom_panel_generation: 0,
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
                    .preview_shortcut("c"),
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
                custom_panel_generation: 0,
            }
        }
        PanelState::NavHistoryLog { list } => {
            let (rows, tags) = history_list_source(history);
            let vm = list.project(&rows, &tags);
            let total = history.entries().len();
            let pos = if total == 0 {
                0
            } else {
                (history.cursor() + 1).min(total)
            };

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "History".into(),
                eyebrow: "SYSTEM".into(),
                title: "navigation history".into(),
                about: format!("Navigational timeline ({}/{} entries)", pos, total),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("SYSTEM".into()),
                        title: "navigation history".into(),
                        stats: vec![
                            InlineStat {
                                label: "entries".into(),
                                value: total.to_string(),
                                tone: Tone::Neutral,
                            },
                            InlineStat {
                                label: "position".into(),
                                value: format!("{}/{}", pos, total),
                                tone: Tone::Strong,
                            },
                        ],
                    },
                    Brick::ListView(vm),
                ]),
                actions: vec![
                    PanelAction::new("history.jump", "Jump")
                        .shortcut("⏎")
                        .tone(Tone::Strong)
                        .enabled(total > 0),
                    PanelAction::new("history.back", "Back")
                        .shortcut("⌘[")
                        .enabled(history.can_back()),
                    PanelAction::new("history.forward", "Forward")
                        .shortcut("⌘]")
                        .enabled(history.can_forward()),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ],
                sql_queries: vec![SqlQuery {
                    name: "list_nav_history".into(),
                    sql: "SELECT seq, kind, title, locus_index, panel_key FROM nav_history ORDER BY seq DESC;".into(),
                    rows_returned: total,
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        _ => empty_panel_view(panel, "System panel"),
    }
}
