//! System introspection & control panels: Isolated Effects log, Effect detail inspector,
//! Navigation History timeline, and E2EE Device Sync (`system.sync`).

use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::history::{NavEventKind, NavHistory};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::sync_model::SyncConnectionState;
use crate::ui::{
    Brick, FormField, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument,
};

use super::{ActionEffect, ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view};

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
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
        "system.sync" => (
            PanelWidth::new(5),
            PanelState::SystemSync {
                device_name_input: store.sync.device_name.clone(),
                relay_url_input: if store.sync.relay_host.is_empty() {
                    String::new()
                } else {
                    format!("https://{}", store.sync.relay_host)
                },
                relay_token_handle: None,
                relay_token_len: 0,
                pairing_token_handle: None,
                pairing_token_len: 0,
                submitted: false,
                confirm_rotate: false,
                confirm_disconnect: false,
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
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
    effects: &EffectLog,
    history: &NavHistory,
) -> ActionOutcome {
    match &mut panel.state {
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
        PanelState::SystemSync {
            device_name_input,
            relay_url_input,
            relay_token_handle,
            relay_token_len,
            pairing_token_handle,
            pairing_token_len,
            submitted,
            confirm_rotate,
            confirm_disconnect,
        } => match action_id {
            "sync.now" => ActionOutcome::none().with_effect(Effect::SyncNow),
            "sync.copy_token" => ActionOutcome::none().with_effect(Effect::SyncCopyPairingToken),
            "sync.retry_quarantined" => {
                ActionOutcome::none().with_effect(Effect::SyncRetryQuarantined)
            }
            "sync.import_rebase_buffer" => {
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::SyncImportRebaseBuffer)
            }
            "sync.discard_rebase_buffer" => {
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::SyncDiscardRebaseBuffer)
            }
            "sync.save_name" => {
                let name = device_name_input.trim().to_string();
                if name.is_empty() {
                    return ActionOutcome::none();
                }
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::SyncSaveDeviceName { name })
            }
            "sync.create_account" => {
                let url = relay_url_input.trim().to_string();
                if url.is_empty() {
                    return ActionOutcome::none();
                }
                let tok_handle = relay_token_handle.take();
                *relay_token_len = 0;
                *pairing_token_handle = None;
                *pairing_token_len = 0;
                *submitted = true;
                *confirm_rotate = false;
                *confirm_disconnect = false;
                let dev_name = if device_name_input.trim().is_empty() {
                    store.sync.device_name.clone()
                } else {
                    device_name_input.trim().to_string()
                };
                ActionOutcome::none().with_effect(Effect::SyncCreateAccount {
                    relay_url: url,
                    relay_token_handle: tok_handle,
                    device_name: dev_name,
                })
            }
            "sync.preview_join" => {
                let Some(tok_handle) = pairing_token_handle.take() else {
                    return ActionOutcome::none();
                };
                *pairing_token_len = 0;
                *submitted = true;
                *confirm_rotate = false;
                *confirm_disconnect = false;
                ActionOutcome::none().with_effect(Effect::SyncPreviewJoin {
                    token_handle: tok_handle,
                })
            }
            "sync.confirm_join_upload" | "sync.confirm_join_download_only" => {
                let Some(preview) = store.sync.join_preview.take() else {
                    return ActionOutcome::none();
                };
                let upload_local_chats = action_id == "sync.confirm_join_upload";
                *submitted = true;
                let dev_name = if device_name_input.trim().is_empty() {
                    store.sync.device_name.clone()
                } else {
                    device_name_input.trim().to_string()
                };
                ActionOutcome::none().with_effect(Effect::SyncConfirmJoin {
                    token_handle: preview.preview_token_handle,
                    upload_local_chats,
                    device_name: dev_name,
                })
            }
            "sync.cancel_join_preview" => {
                store.sync.join_preview = None;
                *submitted = false;
                ActionOutcome::none()
            }
            "sync.rotate_key" => {
                *confirm_rotate = true;
                *confirm_disconnect = false;
                ActionOutcome::none()
            }
            "sync.confirm_rotate_key" => {
                *confirm_rotate = false;
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::SyncRotateKey {
                    retire_old_account: true,
                    rebase_clocks: false,
                })
            }
            "sync.confirm_rotate_rebase" => {
                *confirm_rotate = false;
                *submitted = true;
                ActionOutcome::none().with_effect(Effect::SyncRotateKey {
                    retire_old_account: true,
                    rebase_clocks: true,
                })
            }
            "sync.disconnect" => {
                *confirm_disconnect = true;
                *confirm_rotate = false;
                ActionOutcome::none()
            }
            "sync.confirm_disconnect" => {
                *confirm_disconnect = false;
                *confirm_rotate = false;
                *submitted = true;
                store.sync.join_preview = None;
                ActionOutcome::none().with_effect(Effect::SyncDisconnect)
            }
            "sync.cancel_confirm" => {
                *confirm_rotate = false;
                *confirm_disconnect = false;
                ActionOutcome::none()
            }
            _ => ActionOutcome::none(),
        },
        _ => ActionOutcome::none(),
    }
}

pub(super) fn render_view(
    panel: &PanelInstance,
    store: &DemoStore,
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
        PanelState::SystemSync {
            device_name_input,
            relay_url_input,
            relay_token_len,
            pairing_token_handle,
            pairing_token_len,
            submitted,
            confirm_rotate,
            confirm_disconnect,
            ..
        } => render_sync_view(
            panel,
            store,
            device_name_input,
            relay_url_input,
            *relay_token_len,
            pairing_token_handle.is_some(),
            *pairing_token_len,
            *submitted,
            *confirm_rotate,
            *confirm_disconnect,
        ),
        _ => empty_panel_view(panel, "System panel"),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_sync_view(
    panel: &PanelInstance,
    store: &DemoStore,
    device_name_input: &str,
    relay_url_input: &str,
    relay_token_len: usize,
    has_pairing_token: bool,
    pairing_token_len: usize,
    submitted: bool,
    confirm_rotate: bool,
    confirm_disconnect: bool,
) -> PanelView {
    let sync = &store.sync;
    let state_tone = if sync.state.is_alert() {
        Tone::Alert
    } else if sync.state == SyncConnectionState::Syncing {
        Tone::Signal
    } else {
        Tone::Neutral
    };

    let mut stats = vec![InlineStat {
        label: "status".into(),
        value: sync.state.label(),
        tone: state_tone,
    }];
    if sync.configured {
        let visible_devices = sync.devices.iter().filter(|d| !d.hidden).count().max(1);
        stats.push(InlineStat {
            label: "devices".into(),
            value: visible_devices.to_string(),
            tone: Tone::Neutral,
        });
        if sync.pending_outbox_count > 0 {
            stats.push(InlineStat {
                label: "pending".into(),
                value: sync.pending_outbox_count.to_string(),
                tone: Tone::Strong,
            });
        }
        if sync.quarantined_count > 0 {
            stats.push(InlineStat {
                label: "quarantined".into(),
                value: sync.quarantined_count.to_string(),
                tone: Tone::Alert,
            });
        }
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: Some("SYSTEM".into()),
        title: "device sync".into(),
        stats,
    }];
    let mut actions = Vec::new();

    // Step-2 Join Preview (shown BEFORE any local data is uploaded — works both from initial
    // setup and during inline re-pair after key rotation / account retirement!).
    if let Some(ref preview) = sync.join_preview {
        bricks.push(Brick::Text(vec![TextRunBlock {
            kind: TextKind::Callout(if preview.clock_rebase {
                Tone::Strong
            } else {
                Tone::Neutral
            }),
            content: if preview.clock_rebase {
                "Verified clock-rebase pairing token. Confirm below to adopt the authoritative rebased baseline."
                    .into()
            } else {
                "Verified pairing token. Review the target account below before choosing whether to upload local chats."
                    .into()
            },
        }]));
        bricks.push(Brick::Meta(vec![
            MetaEntry {
                key: "ACCOUNT FINGERPRINT".into(),
                value: preview.account_fingerprint.clone(),
                link: None,
            },
            MetaEntry {
                key: "RELAY HOST".into(),
                value: preview.relay_host.clone(),
                link: None,
            },
            MetaEntry {
                key: "LOCAL CHATS".into(),
                value: preview.local_chat_count.to_string(),
                link: None,
            },
            MetaEntry {
                key: "PAIRED DEVICES".into(),
                value: if preview.paired_devices.is_empty() {
                    "None reported yet".into()
                } else {
                    preview
                        .paired_devices
                        .iter()
                        .map(|d| format!("{} ({})", d.name, d.platform))
                        .collect::<Vec<_>>()
                        .join(" · ")
                },
                link: None,
            },
        ]));
        bricks.push(Brick::Form(vec![FormField::TextLine {
            id: "device_name".into(),
            label: "DEVICE NAME".into(),
            value: device_name_input.to_string(),
            placeholder: "This device's display name".into(),
            secret: false,
            read_only: submitted,
            suggestions: Vec::new(),
        }]));
        actions.push(
            PanelAction::new(
                "sync.confirm_join_upload",
                format!("Join & Upload {} Chat(s)", preview.local_chat_count),
            )
            .shortcut("⏎")
            .tone(Tone::Strong)
            .enabled(!submitted),
        );
        actions.push(
            PanelAction::new("sync.confirm_join_download_only", "Join & Download Only")
                .enabled(!submitted),
        );
        actions.push(PanelAction::new("sync.cancel_join_preview", "Cancel"));
    } else if !sync.configured {
        bricks.push(Brick::Meta(vec![
            MetaEntry {
                key: "ENCRYPTION".into(),
                value: "End-to-End Encrypted (XChaCha20-Poly1305 · Zero-Knowledge Relay)".into(),
                link: None,
            },
            MetaEntry {
                key: "THIS DEVICE".into(),
                value: if sync.device_short_id.is_empty() {
                    "Initializing local identity…".into()
                } else {
                    format!("{} ({})", sync.device_name, sync.device_short_id)
                },
                link: None,
            },
            MetaEntry {
                key: "SCOPE".into(),
                value: "Syncs Agents chats, runs, turns, tool history, and preferences. Mail caches & layout stay local.".into(),
                link: None,
            },
        ]));
        if let Some(ref detail) = sync.status_detail {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(if sync.state.is_alert() {
                    Tone::Alert
                } else {
                    Tone::Neutral
                }),
                content: detail.clone(),
            }]));
        }
        bricks.push(Brick::Form(vec![
            FormField::TextLine {
                id: "device_name".into(),
                label: "DEVICE NAME".into(),
                value: device_name_input.to_string(),
                placeholder: "MacBook Pro / Galaxy Fold 8".into(),
                secret: false,
                read_only: submitted,
                suggestions: Vec::new(),
            },
            FormField::TextLine {
                id: "relay_url".into(),
                label: "RELAY URL".into(),
                value: relay_url_input.to_string(),
                placeholder: "https://sync.example.com".into(),
                secret: false,
                read_only: submitted,
                suggestions: Vec::new(),
            },
            FormField::TextLine {
                id: "relay_token".into(),
                label: "RELAY TOKEN".into(),
                value: "•".repeat(relay_token_len),
                placeholder: "Optional relay access token (Keychain only)".into(),
                secret: true,
                read_only: submitted,
                suggestions: Vec::new(),
            },
            FormField::TextLine {
                id: "pairing_token".into(),
                label: "PAIRING TOKEN".into(),
                value: "•".repeat(pairing_token_len),
                placeholder: "Paste superapp-sync-v1:… token to join existing account".into(),
                secret: true,
                read_only: submitted,
                suggestions: Vec::new(),
            },
        ]));
        if has_pairing_token {
            actions.push(
                PanelAction::new("sync.preview_join", "Preview Account")
                    .shortcut("⏎")
                    .tone(Tone::Strong)
                    .enabled(!submitted),
            );
        }
        actions.push(
            PanelAction::new("sync.create_account", "Create Account")
                .tone(if has_pairing_token {
                    Tone::Neutral
                } else {
                    Tone::Strong
                })
                .enabled(!relay_url_input.trim().is_empty() && !submitted),
        );
    } else {
        // Configured sync account view.
        bricks.push(Brick::Meta(vec![
            MetaEntry {
                key: "ACCOUNT".into(),
                value: sync.account_fingerprint.clone(),
                link: None,
            },
            MetaEntry {
                key: "RELAY".into(),
                value: sync.relay_host.clone(),
                link: None,
            },
            MetaEntry {
                key: "THIS DEVICE".into(),
                value: format!("{} ({})", sync.device_name, sync.device_short_id),
                link: None,
            },
            MetaEntry {
                key: "PROGRESS".into(),
                value: format!(
                    "seq {} · {} pending · last sync {}",
                    sync.applied_server_seq, sync.pending_outbox_count, sync.last_sync_label
                ),
                link: None,
            },
        ]));

        if let Some(ref detail) = sync.status_detail {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(if sync.state.is_alert() {
                    Tone::Alert
                } else {
                    Tone::Neutral
                }),
                content: detail.clone(),
            }]));
        }
        if sync.high_water_warning {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Alert),
                content: "Relay account storage is above 80% capacity.".into(),
            }]));
        }
        if let Some(ref skew) = sync.clock_skew_notice {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Neutral),
                content: skew.clone(),
            }]));
        }
        if sync.quarantined_count > 0 {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Alert),
                content: format!(
                    "{} remote batch(es) quarantined. Update Superapp and run Retry Quarantined.",
                    sync.quarantined_count
                ),
            }]));
        }
        if sync.local_dead_letter_count > 0 {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Alert),
                content: format!(
                    "{} local batch(es) permanently rejected and moved to dead-letter.",
                    sync.local_dead_letter_count
                ),
            }]));
        }
        if sync.rebase_buffer_count > 0 {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Strong),
                content: format!(
                    "{} local pre-rebase edit(s) buffered before adopting the rebased baseline. Import them with fresh clocks or discard.",
                    sync.rebase_buffer_count
                ),
            }]));
        }

        // Paired devices list.
        let device_entries: Vec<MetaEntry> = sync
            .devices
            .iter()
            .filter(|d| !d.hidden)
            .map(|d| MetaEntry {
                key: if d.is_this_device {
                    format!("{} (THIS)", d.name.to_uppercase())
                } else {
                    d.name.to_uppercase()
                },
                value: format!("{} · {} · {}", d.platform, d.short_id, d.last_seen_label),
                link: None,
            })
            .collect();
        if !device_entries.is_empty() {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Subheading,
                content: "Paired Devices".into(),
            }]));
            bricks.push(Brick::Meta(device_entries));
        }

        // Rename form (+ inline re-pair token field if account retired / key mismatch).
        let needs_repair = matches!(
            sync.state,
            SyncConnectionState::AccountRetired
                | SyncConnectionState::WrongSyncKey
                | SyncConnectionState::RelayKeycheckTampered
        );
        let mut form_fields = vec![FormField::TextLine {
            id: "device_name".into(),
            label: "DEVICE NAME".into(),
            value: device_name_input.to_string(),
            placeholder: "Display name shown to paired devices".into(),
            secret: false,
            read_only: submitted,
            suggestions: Vec::new(),
        }];
        if needs_repair {
            form_fields.push(FormField::TextLine {
                id: "pairing_token".into(),
                label: "NEW TOKEN".into(),
                value: "•".repeat(pairing_token_len),
                placeholder: "Paste new superapp-sync-v1:… pairing token to re-pair".into(),
                secret: true,
                read_only: submitted,
                suggestions: Vec::new(),
            });
        }
        bricks.push(Brick::Form(form_fields));

        if confirm_rotate {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Alert),
                content: "Rotating generates a new E2EE sync key and permanently retires the old relay account. Other devices must re-pair with the new pairing token. Choose Rebase Clocks only if recovering from clock exhaustion.".into(),
            }]));
            actions.push(
                PanelAction::new("sync.confirm_rotate_key", "Confirm Rotate Key")
                    .tone(Tone::Alert)
                    .enabled(!submitted),
            );
            actions.push(
                PanelAction::new("sync.confirm_rotate_rebase", "Rotate & Rebase Clocks")
                    .tone(Tone::Alert)
                    .enabled(!submitted),
            );
            actions.push(PanelAction::new("sync.cancel_confirm", "Cancel"));
        } else if confirm_disconnect {
            bricks.push(Brick::Text(vec![TextRunBlock {
                kind: TextKind::Callout(Tone::Alert),
                content: "Disconnect stops syncing and wipes the local sync key from Keychain/Keystore. Local chats remain intact.".into(),
            }]));
            actions.push(
                PanelAction::new("sync.confirm_disconnect", "Confirm Disconnect")
                    .tone(Tone::Alert)
                    .enabled(!submitted),
            );
            actions.push(PanelAction::new("sync.cancel_confirm", "Cancel"));
        } else {
            if needs_repair && has_pairing_token {
                actions.push(
                    PanelAction::new("sync.preview_join", "Preview Re-Pair")
                        .shortcut("⏎")
                        .tone(Tone::Strong)
                        .enabled(!submitted),
                );
            }
            actions.push(
                PanelAction::new("sync.now", "Sync Now")
                    .shortcut("r")
                    .tone(if needs_repair {
                        Tone::Neutral
                    } else {
                        Tone::Strong
                    }),
            );
            actions.push(
                PanelAction::new("sync.copy_token", "Copy Pairing Token").shortcut("c"),
            );
            let name_changed = !device_name_input.trim().is_empty()
                && device_name_input.trim() != sync.device_name;
            if name_changed {
                actions.push(
                    PanelAction::new("sync.save_name", "Save Name").enabled(!submitted),
                );
            }
            if sync.quarantined_count > 0 {
                actions.push(
                    PanelAction::new(
                        "sync.retry_quarantined",
                        format!("Retry Quarantined ({})", sync.quarantined_count),
                    )
                    .tone(Tone::Alert),
                );
            }
            if sync.rebase_buffer_count > 0 {
                actions.push(
                    PanelAction::new(
                        "sync.import_rebase_buffer",
                        format!("Import Local Edits ({})", sync.rebase_buffer_count),
                    )
                    .tone(Tone::Strong)
                    .enabled(!submitted),
                );
                actions.push(
                    PanelAction::new("sync.discard_rebase_buffer", "Discard Local Buffer")
                        .enabled(!submitted),
                );
            }
            actions.push(PanelAction::new("sync.rotate_key", "Rotate Sync Key"));
            actions.push(PanelAction::new("sync.disconnect", "Disconnect").tone(Tone::Alert));
        }
    }

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Sync".into(),
        eyebrow: "SYSTEM".into(),
        title: "device sync".into(),
        about: format!("Zero-knowledge E2EE device sync ({})", sync.state.label()),
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions,
        sql_queries: vec![SqlQuery {
            name: "list_sync_devices".into(),
            sql: "SELECT device_id, name, platform, last_seen_ms FROM sync_devices WHERE hidden = 0 ORDER BY last_seen_ms DESC;".into(),
            rows_returned: sync.devices.iter().filter(|d| !d.hidden).count(),
        }],
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}
