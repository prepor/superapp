//! Custom Panels domain views:
//! - `custom.panels` (`CustomPanelList`): filterable `ListView` of all agent-authored custom panels
//! - `custom.panel_detail` (`CustomPanelDetail`): metadata, capabilities, source code, and revisions
//! - `custom.<slug>` (`CustomPanel`): live snapshot renderer mixing Tier-1 native Bricks (including
//!   Rust-backed `ListView` with `@tag` filtering & multi-select) and Tier-2 curated monochrome
//!   `Brick::Custom(CustomUiNode)` trees.

use std::collections::HashMap;

use serde_json::json;

use crate::custom_panel_model::{
    CustomListDef, CustomNodeKind, CustomPanelBrick, CustomPanelSnapshot, CustomUiNode,
    custom_panel_kind, custom_panel_slug_from_kind, transient_custom_panel_slug_from_kind,
};
use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Brick, InlineStat, MetaEntry, NavTarget, PanelApprovalCard, TextKind, TextRunBlock, Tone,
    UiDocument,
};

use super::store::DemoStore;
use super::{ActionOutcome, CustomInputDraft, PanelInstance, PanelState};

pub fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "custom.panels" => (
            PanelWidth::new(4),
            PanelState::CustomPanelList {
                list: ListState::new("custom-panels", "Filter panels · @enabled @error @cap:"),
            },
        ),
        "custom.panel_detail" => (
            PanelWidth::new(6),
            PanelState::CustomPanelDetail {
                slug: key.arg.clone(),
            },
        ),
        other => {
            if let Some(slug) = transient_custom_panel_slug_from_kind(other) {
                let width = store
                    .transient_custom_panels
                    .get(slug)
                    .map(|p| PanelWidth::new(p.default_width))
                    .unwrap_or_else(|| PanelWidth::new(6));
                return (
                    width,
                    PanelState::CustomPanel {
                        slug: slug.to_string(),
                        transient: true,
                        arg: key.arg.clone(),
                        list_states: HashMap::new(),
                        active_list_id: None,
                        input_drafts: HashMap::new(),
                    },
                );
            }
            let slug = custom_panel_slug_from_kind(other)
                .unwrap_or("unknown")
                .to_string();
            let width = store
                .custom_panels
                .panels
                .iter()
                .find(|p| p.slug == slug)
                .map(|p| PanelWidth::new(p.default_width))
                .unwrap_or_else(|| PanelWidth::new(6));
            (
                width,
                PanelState::CustomPanel {
                    slug,
                    transient: false,
                    arg: key.arg.clone(),
                    list_states: HashMap::new(),
                    active_list_id: None,
                    input_drafts: HashMap::new(),
                },
            )
        }
    }
}

pub fn panel_title(panel: &PanelInstance, store: &DemoStore) -> String {
    match &panel.state {
        PanelState::CustomPanelList { .. } => "custom panels".into(),
        PanelState::CustomPanelDetail { slug, .. } => store
            .custom_panels
            .panels
            .iter()
            .find(|p| p.slug == *slug)
            .map(|p| p.title.clone())
            .unwrap_or_else(|| format!("custom.{slug}")),
        PanelState::CustomPanel {
            slug, transient, ..
        } => {
            if let Some(snap) = store.custom_snapshots.get(&panel.id.0)
                && !snap.title.trim().is_empty()
            {
                return snap.title.clone();
            }
            if *transient {
                return store
                    .transient_custom_panels
                    .get(slug)
                    .map(|p| p.title.clone())
                    .unwrap_or_else(|| format!("custom.transient.{slug}"));
            }
            store
                .custom_panels
                .panels
                .iter()
                .find(|p| p.slug == *slug)
                .map(|p| p.title.clone())
                .unwrap_or_else(|| format!("custom.{slug}"))
        }
        _ => String::new(),
    }
}

pub fn panels_list_source(store: &DemoStore) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let tags = vec![
        FilterTagDef::boolean("enabled", "Enabled custom panels"),
        FilterTagDef::boolean("disabled", "Disabled custom panels"),
        FilterTagDef::boolean("error", "Panels with latest load/runtime error"),
        FilterTagDef::valued(
            "cap",
            "Declared capability (sql_read, kv, actions, net, exec, ai, ai_actions)",
            vec![
                "sql_read".into(),
                "kv".into(),
                "actions".into(),
                "net".into(),
                "exec".into(),
                "ai".into(),
                "ai_actions".into(),
            ],
        ),
    ];

    let rows = store
        .custom_panels
        .panels
        .iter()
        .map(|p| {
            let mut bool_tags = Vec::new();
            let mut field_tags: HashMap<String, Vec<String>> = HashMap::new();
            if p.enabled {
                bool_tags.push("enabled".into());
            } else {
                bool_tags.push("disabled".into());
            }
            if p.last_error.is_some() {
                bool_tags.push("error".into());
            }
            let cap_strs: Vec<String> = p
                .capabilities
                .iter()
                .map(|c| c.as_str().to_string())
                .collect();
            if !cap_strs.is_empty() {
                field_tags.insert("cap".into(), cap_strs.clone());
            }

            let badge = if p.last_error.is_some() {
                Some(("error".into(), Tone::Alert))
            } else if !p.enabled {
                Some(("disabled".into(), Tone::Neutral))
            } else if p.capabilities.iter().any(|c| c.requires_approval()) {
                Some((
                    p.capabilities
                        .iter()
                        .filter(|c| c.requires_approval())
                        .map(|c| c.as_str())
                        .collect::<Vec<_>>()
                        .join("+"),
                    Tone::Strong,
                ))
            } else {
                None
            };

            let subtitle = if !p.subtitle.is_empty() {
                p.subtitle.clone()
            } else if !p.description.is_empty() {
                p.description.clone()
            } else {
                format!("custom.{} · {}", p.slug, cap_strs.join(", "))
            };

            ListRow {
                key: p.slug.clone(),
                title: p.title.clone(),
                subtitle,
                meta: format!("v{}", p.version),
                badge,
                unread: false,
                starred: false,
                checked: None,
                cells: vec![],
                cell_nulls: vec![],
                bool_tags,
                field_tags,
                numeric_tags: HashMap::new(),
                date_tags: HashMap::new(),
                search_blob: format!(
                    "{} {} {} {} {}",
                    p.slug,
                    p.title,
                    p.subtitle,
                    p.description,
                    cap_strs.join(" ")
                ),
                target: Some(NavTarget::new(
                    "custom.panel_detail",
                    &p.slug,
                    p.title.clone(),
                )),
                section_header: None,
                server_matched: false,
                server_ordered: false,
            }
        })
        .collect();

    (rows, tags)
}

fn find_snapshot_list_by_id<'a>(
    snap: &'a CustomPanelSnapshot,
    list_id: Option<&str>,
) -> Option<&'a CustomListDef> {
    if let Some(id) = list_id {
        return snap.bricks.iter().find_map(|b| match b {
            CustomPanelBrick::ListView(def) if def.id == id => Some(def),
            _ => None,
        });
    }
    snap.bricks.iter().find_map(|b| match b {
        CustomPanelBrick::ListView(def) => Some(def),
        _ => None,
    })
}

fn project_custom_list_rows(def: &CustomListDef) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let rows = def
        .rows
        .iter()
        .map(|r| ListRow {
            key: r.key.clone(),
            title: r.title.clone(),
            subtitle: r.subtitle.clone(),
            meta: r.meta.clone(),
            badge: r.badge.clone(),
            unread: r.unread,
            starred: r.starred,
            checked: r.checked,
            cells: r.cells.clone(),
            cell_nulls: Vec::new(),
            bool_tags: r.bool_tags.clone(),
            field_tags: r.field_tags.clone(),
            numeric_tags: HashMap::new(),
            date_tags: HashMap::new(),
            search_blob: if r.search_blob.is_empty() {
                format!("{} {} {} {}", r.title, r.subtitle, r.meta, r.cells.join(" "))
            } else {
                r.search_blob.clone()
            },
            target: r.target.clone(),
            section_header: None,
            server_matched: false,
            server_ordered: false,
        })
        .collect();
    (rows, def.tags.clone())
}

pub fn custom_panel_list_source(
    panel_id: u64,
    active_list_id: Option<&str>,
    store: &DemoStore,
) -> Option<(Vec<ListRow>, Vec<FilterTagDef>)> {
    let snap = store.custom_snapshots.get(&panel_id)?;
    let def = find_snapshot_list_by_id(snap, active_list_id)?;
    Some(project_custom_list_rows(def))
}

pub fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    match &panel.state {
        PanelState::CustomPanelList { list } => {
            let (rows, tags) = panels_list_source(store);
            let selected_slug = list.cursor_key_resolved(&rows, &tags);
            match action_id {
                "custom_panels.open_live" => {
                    let Some(slug) = selected_slug else {
                        return ActionOutcome::none();
                    };
                    let title = store
                        .custom_panels
                        .panels
                        .iter()
                        .find(|p| p.slug == slug)
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| slug.clone());
                    ActionOutcome::open_child(NavTarget::new(custom_panel_kind(&slug), "", title), false)
                }
                "custom_panels.reload" => {
                    let Some(slug) = selected_slug else {
                        return ActionOutcome::none();
                    };
                    ActionOutcome::none().with_effect(Effect::CustomPanelReload {
                        slug,
                        transient: false,
                    })
                }
                "custom_panels.toggle_enabled" => {
                    let Some(slug) = selected_slug else {
                        return ActionOutcome::none();
                    };
                    let currently_enabled = store
                        .custom_panels
                        .panels
                        .iter()
                        .find(|p| p.slug == slug)
                        .is_none_or(|p| p.enabled);
                    ActionOutcome::none().with_effect(Effect::CustomPanelSetEnabled {
                        slug,
                        enabled: !currently_enabled,
                    })
                }
                "custom_panels.delete" => {
                    let Some(slug) = selected_slug else {
                        return ActionOutcome::none();
                    };
                    ActionOutcome::none().with_effect(Effect::CustomPanelDelete {
                        slug,
                        delete_kv: true,
                    })
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CustomPanelDetail { slug } => {
            let slug = slug.clone();
            let prev_ver = store
                .custom_panels
                .details
                .iter()
                .find(|d| d.summary.slug == slug)
                .and_then(|d| {
                    d.revisions
                        .iter()
                        .find(|r| r.version < d.summary.version)
                        .map(|r| r.version)
                });
            match action_id {
                "custom_panel.open_live" => {
                    let title = store
                        .custom_panels
                        .panels
                        .iter()
                        .find(|p| p.slug == slug)
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| slug.clone());
                    ActionOutcome::open_child(NavTarget::new(custom_panel_kind(&slug), "", title), false)
                }
                "custom_panel.reload" => ActionOutcome::none().with_effect(
                    Effect::CustomPanelReload {
                        slug,
                        transient: false,
                    },
                ),
                "custom_panel.toggle_enabled" => {
                    let currently_enabled = store
                        .custom_panels
                        .panels
                        .iter()
                        .find(|p| p.slug == slug)
                        .is_none_or(|p| p.enabled);
                    ActionOutcome::none().with_effect(Effect::CustomPanelSetEnabled {
                        slug,
                        enabled: !currently_enabled,
                    })
                }
                "custom_panel.rollback" => {
                    let Some(version) = prev_ver else {
                        return ActionOutcome::none();
                    };
                    ActionOutcome::none()
                        .with_effect(Effect::CustomPanelRollback { slug, version })
                }
                "custom_panel.delete" => ActionOutcome::none().with_effect(
                    Effect::CustomPanelDelete {
                        slug,
                        delete_kv: true,
                    },
                ),
                _ => ActionOutcome::none(),
            }
        }
        PanelState::CustomPanel {
            slug,
            transient,
            list_states,
            active_list_id,
            ..
        } => {
            let slug = slug.clone();
            let transient = *transient;
            let panel_id = panel.id.0;
            let active_id = active_list_id.as_deref();
            let active_list = active_id.and_then(|id| list_states.get(id));
            let marked: Vec<String> = active_list
                .map(|l| l.marks.iter().cloned().collect())
                .unwrap_or_default();

            if action_id == "custom_panel.reload" {
                return ActionOutcome::none()
                    .with_effect(Effect::CustomPanelReload { slug, transient });
            }
            if action_id == "custom_panel.inspect" {
                if transient {
                    return ActionOutcome::none();
                }
                let title = panel_title(panel, store);
                return ActionOutcome::open_child(
                    NavTarget::new("custom.panel_detail", &slug, title),
                    false,
                );
            }
            // Resolve the ACTUAL visible cursor against the active list's projected rows+tags
            // (so first Enter after mount resolves row 0 instead of `null`, filtered-out rows
            // never leak stale cursor keys, and empty filtered lists suppress `list.open`).
            let resolved_cursor_key = store.custom_snapshots.get(&panel_id).and_then(|snap| {
                let def = find_snapshot_list_by_id(snap, active_id)?;
                let ls = active_list?;
                let (rows, tags) = project_custom_list_rows(def);
                ls.cursor_key_resolved(&rows, &tags)
            });

            if action_id == "list.open" {
                if let Some(snap) = store.custom_snapshots.get(&panel_id)
                    && let Some(def) = find_snapshot_list_by_id(snap, active_id)
                    && let Some(cb_id) = def.on_open
                    && let Some(key) = resolved_cursor_key
                {
                    let payload = json!({
                        "list_id": def.id,
                        "key": key,
                        "marked": marked,
                    });
                    return ActionOutcome::none().with_effect(Effect::CustomPanelEvent {
                        panel_id,
                        slug,
                        generation: snap.generation,
                        callback_id: cb_id,
                        payload_json: payload.to_string(),
                    });
                }
                return ActionOutcome::none();
            }

            if let Some(snap) = store.custom_snapshots.get(&panel_id)
                && let Some(act) = snap.actions.iter().find(|a| a.id == action_id && a.enabled)
            {
                let payload = json!({
                    "cursor": resolved_cursor_key,
                    "marked": marked,
                });
                return ActionOutcome::none().with_effect(Effect::CustomPanelAction {
                    panel_id,
                    slug,
                    generation: snap.generation,
                    action_id: act.id.clone(),
                    callback_id: act.callback_id,
                    payload_json: payload.to_string(),
                });
            }
            ActionOutcome::none()
        }
        _ => ActionOutcome::none(),
    }
}

/// Overlays live core `input_drafts` onto any `CustomNodeKind::Input` nodes so typing stays
/// immediately responsive before the async QuickJS snapshot echoes back.
fn overlay_input_drafts(
    node: &CustomUiNode,
    drafts: &HashMap<String, CustomInputDraft>,
) -> CustomUiNode {
    let mut out = node.clone();
    if let CustomNodeKind::Input {
        input_id, value, ..
    } = &mut out.kind
        && let Some(draft) = drafts.get(input_id)
    {
        *value = draft.value.clone();
    }
    out.children = out
        .children
        .iter()
        .map(|c| overlay_input_drafts(c, drafts))
        .collect();
    out
}

pub fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::CustomPanelList { list } => {
            let (rows, tags) = panels_list_source(store);
            let vm = list.project(&rows, &tags);
            let total = store.custom_panels.panels.len();
            let errors = store
                .custom_panels
                .panels
                .iter()
                .filter(|p| p.last_error.is_some())
                .count();
            let mut stats = vec![InlineStat {
                label: "installed".into(),
                value: total.to_string(),
                tone: Tone::Neutral,
            }];
            if errors > 0 {
                stats.push(InlineStat {
                    label: "errors".into(),
                    value: errors.to_string(),
                    tone: Tone::Alert,
                });
            }
            let has_sel = !rows.is_empty();
            let mut bricks = vec![
                Brick::Header {
                    eyebrow: None,
                    title: "custom panels".into(),
                    stats,
                },
                Brick::ListView(vm),
            ];
            if rows.is_empty() {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: "No custom panels yet. Ask Claude in Agents (⌘K → New Agent Chat) to create one — e.g. \"Build me a custom panel showing unread mail stats by sender\".".into(),
                }]));
            }
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Custom".into(),
                eyebrow: "CUSTOM".into(),
                title: "custom panels".into(),
                about: format!("Agent-authored custom panels stored in superapp.db ({total} installed)"),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions: vec![
                    PanelAction::new("custom_panels.open_live", "Run")
                        .shortcut("o")
                        .tone(Tone::Strong)
                        .enabled(has_sel),
                    PanelAction::new("list.open", "Inspect")
                        .shortcut("⏎")
                        .enabled(has_sel),
                    PanelAction::new("custom_panels.reload", "Reload")
                        .shortcut("r")
                        .enabled(has_sel),
                    PanelAction::new("custom_panels.toggle_enabled", "Enable/Disable")
                        .shortcut("e")
                        .enabled(has_sel),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                    PanelAction::new("custom_panels.delete", "Delete")
                        .shortcut("⌫")
                        .tone(Tone::Alert)
                        .enabled(has_sel),
                ],
                sql_queries: vec![SqlQuery {
                    name: "list_custom_panels".into(),
                    sql: "SELECT slug, title, version, enabled, capabilities_json, last_error FROM custom_panels ORDER BY updated_ms DESC;".into(),
                    rows_returned: total,
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CustomPanelDetail { slug } => {
            let Some(summary) = store
                .custom_panels
                .panels
                .iter()
                .find(|p| p.slug == *slug)
            else {
                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label: "Custom".into(),
                    eyebrow: "CUSTOM".into(),
                    title: format!("custom.{slug}"),
                    about: format!("Custom panel '{slug}' not found"),
                    max_width: panel.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: None,
                            title: format!("custom.{slug}"),
                            stats: vec![],
                        },
                        Brick::Text(vec![TextRunBlock {
                            kind: TextKind::Callout(Tone::Alert),
                            content: format!("Custom panel '{slug}' was not found in superapp.db."),
                        }]),
                    ]),
                    actions: vec![],
                    sql_queries: vec![],
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            };

            let detail = store
                .custom_panels
                .details
                .iter()
                .find(|d| d.summary.slug == *slug);
            let caps_str = summary
                .capabilities
                .iter()
                .map(|c| {
                    if c.is_desktop_only() {
                        format!("{} (desktop only)", c.as_str())
                    } else {
                        c.as_str().to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");

            let mut bricks = vec![
                Brick::Header {
                    eyebrow: None,
                    title: summary.title.clone(),
                    stats: vec![
                        InlineStat {
                            label: "version".into(),
                            value: format!("v{}", summary.version),
                            tone: Tone::Neutral,
                        },
                        InlineStat {
                            label: "status".into(),
                            value: if summary.last_error.is_some() {
                                "error".into()
                            } else if summary.enabled {
                                "enabled".into()
                            } else {
                                "disabled".into()
                            },
                            tone: if summary.last_error.is_some() {
                                Tone::Alert
                            } else {
                                Tone::Neutral
                            },
                        },
                    ],
                },
                Brick::Meta(vec![
                    MetaEntry {
                        key: "Kind".into(),
                        value: custom_panel_kind(&summary.slug),
                        link: Some(NavTarget::new(
                            custom_panel_kind(&summary.slug),
                            "",
                            summary.title.clone(),
                        )),
                    },
                    MetaEntry {
                        key: "Capabilities".into(),
                        value: caps_str,
                        link: None,
                    },
                    MetaEntry {
                        key: "Width".into(),
                        value: format!("{}u", summary.default_width),
                        link: None,
                    },
                ]),
            ];

            if let Some(ref err) = summary.last_error {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: format!("Last error:\n{err}"),
                }]));
            }
            if !summary.description.is_empty() {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Body,
                    content: summary.description.clone(),
                }]));
            }
            if let Some(d) = detail {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Code {
                        language: "javascript".into(),
                        caption: Some(format!("custom.{}.js (v{})", summary.slug, summary.version)),
                    },
                    content: d.code_js.clone(),
                }]));
            }

            let has_prev_rev = detail.is_some_and(|d| {
                d.revisions.iter().any(|r| r.version < d.summary.version)
            });
            if let Some(d) = detail
                && !d.revisions.is_empty()
            {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Subheading,
                    content: format!("Revisions ({})", d.revisions.len()),
                }]));
                bricks.push(Brick::Meta(
                    d.revisions
                        .iter()
                        .map(|r| {
                            let caps = r
                                .capabilities
                                .iter()
                                .map(|c| c.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            let note = if r.note.trim().is_empty() {
                                r.title.clone()
                            } else {
                                format!("{} — {}", r.title, r.note)
                            };
                            MetaEntry {
                                key: format!("v{}", r.version),
                                value: format!("{note} [{caps}]"),
                                link: None,
                            }
                        })
                        .collect(),
                ));
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Custom".into(),
                eyebrow: "CUSTOM".into(),
                title: summary.title.clone(),
                about: format!(
                    "Inspector for custom.{} (v{}) — press ⇧⌘A to ask Claude to edit this panel",
                    summary.slug, summary.version
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions: vec![
                    PanelAction::new("custom_panel.open_live", "Run Panel")
                        .shortcut("⏎")
                        .tone(Tone::Strong),
                    PanelAction::new("custom_panel.reload", "Reload").shortcut("r"),
                    PanelAction::new(
                        "custom_panel.toggle_enabled",
                        if summary.enabled { "Disable" } else { "Enable" },
                    )
                    .shortcut("e"),
                    PanelAction::new("custom_panel.rollback", "Rollback Previous")
                        .shortcut("b")
                        .enabled(has_prev_rev),
                    PanelAction::new("custom_panel.delete", "Delete")
                        .shortcut("⌫")
                        .tone(Tone::Alert),
                ],
                sql_queries: vec![
                    SqlQuery {
                        name: "load_custom_panel".into(),
                        sql: format!(
                            "SELECT slug, title, version, enabled, capabilities_json, last_error, code_js FROM custom_panels WHERE slug = '{}';",
                            super::sql_escape(slug)
                        ),
                        rows_returned: 1,
                    },
                    SqlQuery {
                        name: "load_revisions".into(),
                        sql: format!(
                            "SELECT version, title, note, created_ms FROM custom_panel_revisions WHERE slug = '{}' ORDER BY version DESC;",
                            super::sql_escape(slug)
                        ),
                        rows_returned: detail.map(|d| d.revisions.len()).unwrap_or(0),
                    },
                ],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::CustomPanel {
            slug,
            transient,
            arg,
            list_states,
            input_drafts,
            ..
        } => {
            let transient = *transient;
            let persistent_summary = if transient {
                None
            } else {
                store.custom_panels.panels.iter().find(|p| p.slug == *slug)
            };
            let transient_meta = if transient {
                store.transient_custom_panels.get(slug)
            } else {
                None
            };
            let kind_label = if transient {
                transient_meta
                    .map(|p| p.kind_label.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Transient".into())
            } else {
                persistent_summary
                    .map(|p| p.kind_label.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Custom".into())
            };
            let eyebrow: String = if transient {
                "TRANSIENT".into()
            } else {
                "CUSTOM".into()
            };

            let Some(snap) = store.custom_snapshots.get(&panel.id.0) else {
                let title = if transient {
                    transient_meta
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| format!("custom.transient.{slug}"))
                } else {
                    persistent_summary
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| format!("custom.{slug}"))
                };
                let (msg, tone) = if transient {
                    if transient_meta.is_some() {
                        ("Loading transient panel…".into(), Tone::Neutral)
                    } else {
                        (
                            format!(
                                "Transient panel 'custom.transient.{slug}' is no longer in memory (transient panels aren't saved across restarts — ask the agent to open it again)."
                            ),
                            Tone::Alert,
                        )
                    }
                } else if let Some(s) = persistent_summary {
                    if !s.enabled {
                        (
                            format!("Custom panel '{}' is disabled.", s.title),
                            Tone::Neutral,
                        )
                    } else if let Some(ref err) = s.last_error {
                        (format!("Failed to load custom.{slug}:\n{err}"), Tone::Alert)
                    } else {
                        ("Loading custom panel…".into(), Tone::Neutral)
                    }
                } else {
                    (
                        format!("Custom panel 'custom.{slug}' was not found in superapp.db."),
                        Tone::Alert,
                    )
                };
                let mut actions = Vec::new();
                if !transient || transient_meta.is_some() {
                    actions.push(PanelAction::new("custom_panel.reload", "Reload").shortcut("r"));
                }
                if !transient {
                    actions
                        .push(PanelAction::new("custom_panel.inspect", "Inspect Code").shortcut("i"));
                }
                return PanelView {
                    id: panel.id,
                    key: panel.key.clone(),
                    kind_label,
                    eyebrow,
                    title: title.clone(),
                    about: if transient {
                        format!("Transient custom panel custom.transient.{slug}({arg})")
                    } else {
                        format!("Custom panel custom.{slug}({arg})")
                    },
                    max_width: panel.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: None,
                            title,
                            stats: vec![],
                        },
                        Brick::Text(vec![TextRunBlock {
                            kind: TextKind::Callout(tone),
                            content: msg,
                        }]),
                    ]),
                    actions,
                    sql_queries: vec![],
                    supports_local_undo: false,
                    is_editable: false,
                    custom_panel_generation: 0,
                };
            };

            let mut bricks: Vec<Brick> = Vec::with_capacity(snap.bricks.len() + 1);
            if let Some(ref err) = snap.error {
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: err.clone(),
                }]));
            }
            for b in &snap.bricks {
                match b {
                    CustomPanelBrick::Header { title, stats } => {
                        bricks.push(Brick::Header {
                            eyebrow: None,
                            title: title.clone(),
                            stats: stats.clone(),
                        });
                    }
                    CustomPanelBrick::ListView(def) => {
                        let (rows, tags) = project_custom_list_rows(def);
                        let fallback;
                        let ls = match list_states.get(&def.id) {
                            Some(existing) => existing,
                            None => {
                                fallback = ListState::new(def.id.clone(), def.placeholder.clone());
                                &fallback
                            }
                        };
                        let vm = ls.project(&rows, &tags);
                        bricks.push(Brick::ListView(vm));
                    }
                    CustomPanelBrick::Meta(entries) => bricks.push(Brick::Meta(entries.clone())),
                    CustomPanelBrick::Text(runs) => bricks.push(Brick::Text(runs.clone())),
                    CustomPanelBrick::RichDocument(doc) => {
                        bricks.push(Brick::RichDocument(doc.clone()))
                    }
                    CustomPanelBrick::Feed(entries) => bricks.push(Brick::Feed(entries.clone())),
                    CustomPanelBrick::Custom(node) => {
                        bricks.push(Brick::Custom(overlay_input_drafts(node, input_drafts)));
                    }
                }
            }
            if bricks.is_empty() {
                bricks.push(Brick::Header {
                    eyebrow: None,
                    title: snap.title.clone(),
                    stats: vec![],
                });
            }

            // Inject Rust-owned native AI Approval Cards strictly outside JS's render tree so
            // custom panel code can never spoof, obscure parameters, or auto-click approvals.
            let pending_approvals: Vec<PanelApprovalCard> = store
                .agents
                .panel_approvals
                .iter()
                .filter(|a| {
                    a.panel_id == panel.id.0 && a.panel_slug == *slug && a.transient == transient
                })
                .map(|a| {
                    let kind_prefix = if a.transient {
                        "custom.transient"
                    } else {
                        "custom"
                    };
                    let trigger = if a.from_user_gesture {
                        "user action"
                    } else {
                        "reactive / automatic"
                    };
                    PanelApprovalCard {
                        chat_id: a.chat_id.clone(),
                        run_id: a.run_id.clone(),
                        call_id: a.call_id.clone(),
                        action_name: a.action_name.clone(),
                        summary_label: a.summary_label.clone(),
                        origin_label: format!("{kind_prefix}.{} · {trigger}", a.panel_slug),
                        prompt_preview: a.prompt_preview.clone(),
                        input_fields: a.input_fields.clone(),
                        input_json: a.input_json.clone(),
                        allow_enabled: a.allow_enabled,
                    }
                })
                .collect();
            if !pending_approvals.is_empty() {
                let insert_pos = if matches!(bricks.first(), Some(Brick::Header { .. })) {
                    1
                } else {
                    0
                };
                bricks.insert(insert_pos, Brick::PanelApprovals(pending_approvals));
            }

            let mut actions: Vec<PanelAction> = snap
                .actions
                .iter()
                .map(|a| {
                    let mut pa = PanelAction::new(&a.id, &a.label)
                        .tone(a.tone)
                        .enabled(a.enabled)
                        .description(&a.description);
                    if let Some(ref sc) = a.shortcut {
                        pa = pa.shortcut(sc);
                    }
                    pa
                })
                .collect();

            if find_snapshot_list_by_id(snap, None).is_some()
                && !actions.iter().any(|a| a.id == "list.filter")
            {
                actions.push(PanelAction::new("list.filter", "Filter").shortcut("/"));
            }
            if !actions.iter().any(|a| a.id == "custom_panel.reload") {
                actions.push(PanelAction::new("custom_panel.reload", "Reload"));
            }
            if !transient && !actions.iter().any(|a| a.id == "custom_panel.inspect") {
                actions.push(PanelAction::new("custom_panel.inspect", "Code"));
            }

            let mut sql_queries = snap.sql_queries.clone();
            if !transient {
                sql_queries.push(SqlQuery {
                    name: "custom_panel_source".into(),
                    sql: format!(
                        "SELECT slug, title, version, capabilities_json, last_error FROM custom_panels WHERE slug = '{}';",
                        super::sql_escape(slug)
                    ),
                    rows_returned: usize::from(persistent_summary.is_some()),
                });
            }

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label,
                eyebrow,
                title: snap.title.clone(),
                about: if snap.about.is_empty() {
                    if transient {
                        format!("Transient custom panel custom.transient.{slug}")
                    } else {
                        format!("Custom panel custom.{slug} (v{})", snap.version)
                    }
                } else {
                    snap.about.clone()
                },
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries,
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: snap.generation,
            }
        }
        _ => super::empty_panel_view(panel, "Custom Panel"),
    }
}
