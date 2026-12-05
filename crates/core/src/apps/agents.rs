//! Agents application panels: Session directory (`agent.sessions`), live interactive chat
//! (`agent.session`), and Anthropic API settings (`agent.settings`).

use std::collections::HashSet;

use crate::agent_model::{
    AGENT_MODELS, AgentCallStatus, AgentRunStatus, DEFAULT_AGENT_MODEL, agent_model_label,
};
use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState, filter_mentions_tag};
use crate::panel::{LocalUndoStack, PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Brick, ComposerView, ConversationTurnView, ConversationView, FormField, InlineStat, MetaEntry,
    NavTarget, SelectOption, TextKind, TextRunBlock, Tone, ToolCallCardView, UiDocument,
};

use super::{ActionOutcome, DemoStore, PanelInstance, PanelState, empty_panel_view, sql_escape};

pub fn parse_chat_id(arg: &str) -> Option<&str> {
    arg.strip_prefix("chat:").filter(|s| !s.is_empty())
}

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "agent.sessions" => (
            PanelWidth::new(4),
            PanelState::AgentSessions {
                list: ListState::new("agents", "Filter (@waiting @failed @model:)"),
            },
        ),
        "agent.settings" => (
            PanelWidth::new(5),
            PanelState::AgentSettings {
                api_key_input: String::new(),
                default_model: if store.agents.default_model.is_empty() {
                    DEFAULT_AGENT_MODEL.to_string()
                } else {
                    store.agents.default_model.clone()
                },
                submitted: false,
            },
        ),
        _ => {
            let model = parse_chat_id(&key.arg)
                .and_then(|cid| store.agents.chats.iter().find(|c| c.id == cid))
                .map(|c| c.model.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| {
                    if store.agents.default_model.is_empty() {
                        DEFAULT_AGENT_MODEL.to_string()
                    } else {
                        store.agents.default_model.clone()
                    }
                });
            (
                PanelWidth::new(6),
                PanelState::AgentConversation {
                    session_id: key.arg.clone(),
                    draft_input: LocalUndoStack::new(String::new()),
                    model,
                    pills: Vec::new(),
                    picker_open: false,
                    picker_query: String::new(),
                    picker_selected: 0,
                    expanded_thinking: HashSet::new(),
                    expanded_calls: HashSet::new(),
                },
            )
        }
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::AgentSessions { .. } => "agents".into(),
        PanelState::AgentSettings { .. } => "Agent Settings".into(),
        PanelState::AgentConversation { session_id, .. } => {
            if session_id == "new" {
                return "New Chat".into();
            }
            if let Some(cid) = parse_chat_id(session_id) {
                return store
                    .agents
                    .chats
                    .iter()
                    .find(|c| c.id == cid)
                    .map(|c| c.title.clone())
                    .unwrap_or_else(|| format!("Chat #{cid}"));
            }
            store
                .agent_sessions
                .iter()
                .find(|s| s.id == *session_id)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "New Chat".into())
        }
        _ => "agents".into(),
    }
}

pub(crate) fn sessions_list_source(
    store: &DemoStore,
    filter_text: &str,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    if store.agents_live_mode {
        let include_panel_runs = filter_mentions_tag(filter_text, "panel");
        let rows = store
            .agents
            .chats
            .iter()
            .filter(|c| include_panel_runs || c.panel_origin_slug.is_none())
            .map(|c| {
                let model_lbl = agent_model_label(&c.model);
                let is_panel_run = c.panel_origin_slug.is_some();
                let mut row = ListRow::new(format!("chat:{}", c.id), &c.title)
                    .subtitle(if c.last_preview.is_empty() {
                        format!("{model_lbl} · {} turns", c.turn_count)
                    } else {
                        c.last_preview.clone()
                    })
                    .meta(format!("{} · {}", model_lbl, c.updated_label))
                    .target(NavTarget::new(
                        "agent.session",
                        format!("chat:{}", c.id),
                        &c.title,
                    ))
                    .search_blob(format!(
                        "{} {} {} {}",
                        c.title,
                        c.last_preview,
                        model_lbl,
                        c.panel_origin_slug.as_deref().unwrap_or("")
                    ))
                    .with_bool_tag("waiting", c.awaiting_approval)
                    .with_bool_tag("failed", c.status == AgentRunStatus::Failed)
                    .with_bool_tag("panel", is_panel_run)
                    .with_field_tag("model", &model_lbl);
                if let Some(badge) = c.status.badge_label() {
                    let label = if c.status.is_live()
                        && let Some(ref origin_lbl) = c.active_origin_label
                    {
                        format!("{badge} · {origin_lbl}")
                    } else {
                        badge.to_string()
                    };
                    let tone = match c.status {
                        AgentRunStatus::Failed => Tone::Alert,
                        AgentRunStatus::WaitingApproval => Tone::Strong,
                        AgentRunStatus::Pending
                        | AgentRunStatus::Streaming
                        | AgentRunStatus::WaitingTools => Tone::Signal,
                        _ => Tone::Neutral,
                    };
                    row = row.badge(label, tone);
                } else if is_panel_run {
                    row = row.badge("panel", Tone::Neutral);
                } else if c.sync_excluded {
                    row = row.badge("local only", Tone::Neutral);
                }
                row
            })
            .collect();
        let models: Vec<String> = AGENT_MODELS.iter().map(|m| m.label.to_string()).collect();
        let tags = vec![
            FilterTagDef::boolean("waiting", "Chats awaiting approval"),
            FilterTagDef::boolean("failed", "Chats whose last run failed"),
            FilterTagDef::boolean("panel", "Hidden AI runs initiated by custom panels"),
            FilterTagDef::valued("model", "Claude model", models),
        ];
        return (rows, tags);
    }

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
    match &mut panel.state {
        PanelState::AgentSessions { list } => {
            let filter_text = list.filter_text.clone();
            let (rows, tags) = sessions_list_source(store, &filter_text);
            let targets = panel
                .list_state()
                .map(|ls| ls.action_target_keys(&rows, &tags))
                .unwrap_or_default();
            match action_id {
                "agents.new_chat" => ActionOutcome::open_child(
                    NavTarget::new("agent.session", "new", "New Chat"),
                    false,
                ),
                "agents.settings" => ActionOutcome::open_child(
                    NavTarget::new("agent.settings", "anthropic", "Agent Settings"),
                    false,
                ),
                "agents.delete" if store.agents_live_mode => {
                    let chat_ids: Vec<String> = targets
                        .iter()
                        .filter_map(|k| parse_chat_id(k).map(str::to_string))
                        .collect();
                    if chat_ids.is_empty() {
                        return ActionOutcome::none();
                    }
                    let removed_keys: Vec<String> =
                        chat_ids.iter().map(|id| format!("chat:{id}")).collect();
                    store.agents.chats.retain(|c| !chat_ids.contains(&c.id));
                    store
                        .agents
                        .chat_details
                        .retain(|d| !chat_ids.contains(&d.summary.id));
                    let next_target = panel
                        .list_state_mut()
                        .and_then(|ls| ls.advance_past_removed(&removed_keys, &rows, &tags));
                    ActionOutcome::advance_preview(next_target)
                        .with_effect(Effect::AgentDeleteChats { chat_ids })
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::AgentSettings {
            api_key_input,
            default_model,
            submitted,
        } => match action_id {
            "agent_settings.save_verify" | "agent_settings.save" => {
                let verify = action_id == "agent_settings.save_verify";
                let key = (!api_key_input.trim().is_empty()).then(|| api_key_input.trim().to_string());
                *submitted = true;
                api_key_input.clear();
                ActionOutcome::none().with_effect(Effect::AgentSaveSettings {
                    api_key: key,
                    default_model: default_model.clone(),
                    verify,
                })
            }
            "agent_settings.clear_key" => {
                api_key_input.clear();
                *submitted = false;
                ActionOutcome::none().with_effect(Effect::AgentClearApiKey)
            }
            _ => ActionOutcome::none(),
        },
        PanelState::AgentConversation {
            session_id,
            picker_open,
            picker_query,
            picker_selected,
            ..
        } => {
            if !store.agents_live_mode && action_id == "agent.ask_followup" {
                if let Some(s) = store.agent_sessions.iter_mut().find(|s| s.id == *session_id) {
                    let n = s.turns.len() + 1;
                    s.turns.push(crate::ui::FeedEntry::plain(
                        format!("at-{}", n),
                        "Shell Auditor",
                        Some("Live check".into()),
                        "Just now",
                        "All invariants verified: semantic bricks, true monochrome, live sidebar navigation, isolated effects.",
                        true,
                    ));
                }
                return ActionOutcome::none();
            }

            let cid = parse_chat_id(session_id).map(str::to_string);
            match action_id {
                "agent.settings" => ActionOutcome::open_child(
                    NavTarget::new("agent.settings", "anthropic", "Agent Settings"),
                    false,
                ),
                "agent.add_context" => {
                    *picker_open = !*picker_open;
                    picker_query.clear();
                    *picker_selected = 0;
                    ActionOutcome::none()
                }
                "agent.stop" => {
                    if let Some(chat_id) = cid
                        && let Some(run_id) = store
                            .agents
                            .chat_details
                            .iter()
                            .find(|d| d.summary.id == chat_id && d.active_status.is_live())
                            .and_then(|d| d.active_run_id.clone())
                    {
                        ActionOutcome::none()
                            .with_effect(Effect::AgentStopRun { chat_id, run_id })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "agent.retry" => {
                    if let Some(chat_id) = cid {
                        ActionOutcome::none().with_effect(Effect::AgentRetryRun { chat_id })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "agent.continue" => {
                    if let Some(chat_id) = cid {
                        ActionOutcome::none().with_effect(Effect::AgentContinueRun { chat_id })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "agent.continue_here" => {
                    if let Some(chat_id) = cid
                        && let Some(remote_run_id) = store
                            .agents
                            .chat_details
                            .iter()
                            .find(|d| d.summary.id == chat_id && d.active_run_is_remote)
                            .and_then(|d| d.active_run_id.clone())
                    {
                        ActionOutcome::none().with_effect(Effect::AgentContinueHere {
                            chat_id,
                            remote_run_id,
                        })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "agent.share_to_sync" => {
                    if let Some(chat_id) = cid {
                        ActionOutcome::none().with_effect(Effect::SyncShareLocalChat { chat_id })
                    } else {
                        ActionOutcome::none()
                    }
                }
                "agent.approve_pending" | "agent.refuse_pending" => {
                    let allow = action_id == "agent.approve_pending";
                    if let Some(chat_id) = cid
                        && let Some((run_id, call_id, allow_enabled)) =
                            find_awaiting_approval_call(store, &chat_id)
                    {
                        // Single-owner-per-run law: non-origin devices cannot execute Allow!
                        if allow && !allow_enabled {
                            return ActionOutcome::none();
                        }
                        // Optimistically flip call status on origin (or note refusal request on non-origin).
                        if let Some(detail) = store
                            .agents
                            .chat_details
                            .iter_mut()
                            .find(|d| d.summary.id == chat_id)
                        {
                            for turn in &mut detail.turns {
                                for c in &mut turn.calls {
                                    if c.id == call_id
                                        && c.status == AgentCallStatus::AwaitingApproval
                                    {
                                        if allow_enabled {
                                            c.status = if allow {
                                                AgentCallStatus::Running
                                            } else {
                                                AgentCallStatus::Refused
                                            };
                                        } else {
                                            c.remote_decision_note =
                                                Some("Refusal requested…".into());
                                        }
                                    }
                                }
                            }
                        }
                        ActionOutcome::none().with_effect(Effect::AgentResolveApproval {
                            chat_id,
                            run_id,
                            call_id,
                            allow,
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

fn find_awaiting_approval_call(
    store: &DemoStore,
    chat_id: &str,
) -> Option<(String, String, bool)> {
    let detail = store
        .agents
        .chat_details
        .iter()
        .find(|d| d.summary.id == chat_id)?;
    for t in &detail.turns {
        for c in &t.calls {
            if c.status == AgentCallStatus::AwaitingApproval {
                return Some((c.run_id.clone(), c.id.clone(), c.allow_enabled));
            }
        }
    }
    None
}

pub(super) fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::AgentSessions { list } => {
            let (rows, tags) = sessions_list_source(store, &list.filter_text);
            let vm = list.project(&rows, &tags);
            let has_visible = !vm.rows.is_empty();
            let marks = vm.marked_count;
            let mut actions = vec![
                PanelAction::new("list.open", "Open")
                    .shortcut("⏎")
                    .tone(Tone::Strong)
                    .enabled(has_visible),
                PanelAction::new("agents.new_chat", "New Chat").shortcut("c"),
                PanelAction::new("list.filter", "Filter").shortcut("/"),
            ];
            if store.agents_live_mode && has_visible {
                let del_label = if marks > 0 {
                    format!("Delete ({marks})")
                } else {
                    "Delete".into()
                };
                actions.push(
                    PanelAction::new("agents.delete", del_label)
                        .shortcut("⌫")
                        .tone(Tone::Alert),
                );
            }
            if store.agents_live_mode {
                actions.push(
                    PanelAction::new("agents.settings", "Settings")
                        .shortcut("⇧S")
                        .tone(if !store.agents.api_key_configured {
                            Tone::Strong
                        } else {
                            Tone::Neutral
                        }),
                );
            }
            let waiting_count = store
                .agents
                .chats
                .iter()
                .filter(|c| c.panel_origin_slug.is_none() && c.awaiting_approval)
                .count();
            let mut stats = vec![InlineStat {
                label: "chats".into(),
                value: rows.len().to_string(),
                tone: Tone::Neutral,
            }];
            if waiting_count > 0 {
                stats.push(InlineStat {
                    label: "waiting".into(),
                    value: waiting_count.to_string(),
                    tone: Tone::Alert,
                });
            }
            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Agents".into(),
                eyebrow: "AGENTS".into(),
                title: "agents".into(),
                about: "Anthropic Claude 5.5 context-aware agent chats".into(),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("AGENTS".into()),
                        title: "agents".into(),
                        stats,
                    },
                    Brick::ListView(vm),
                ]),
                actions,
                sql_queries: vec![SqlQuery {
                    name: "list_chats".into(),
                    sql: "SELECT id, title, model, updated_ms FROM agent_chats ORDER BY updated_ms DESC LIMIT 50;".into(),
                    rows_returned: rows.len(),
                }],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::AgentSettings {
            api_key_input,
            default_model,
            submitted,
        } => {
            let model_options: Vec<SelectOption> = AGENT_MODELS
                .iter()
                .map(|m| SelectOption {
                    value: m.id.to_string(),
                    label: m.label.to_string(),
                    detail: Some(format!("effort: {}", m.effort)),
                })
                .collect();
            let status_summary = if store.agents.api_key_configured {
                format!("Configured via {}", store.agents.api_key_source)
            } else {
                "Not configured — paste your sk-ant-… key below (or set ANTHROPIC_API_KEY)".into()
            };
            let mut bricks = vec![
                Brick::Header {
                    eyebrow: Some("AGENTS".into()),
                    title: "Agent Settings".into(),
                    stats: vec![InlineStat {
                        label: "Anthropic API".into(),
                        value: if store.agents.api_key_configured {
                            store.agents.api_key_source.clone()
                        } else {
                            "missing".into()
                        },
                        tone: if store.agents.api_key_configured {
                            Tone::Neutral
                        } else {
                            Tone::Alert
                        },
                    }],
                },
                Brick::Meta(vec![
                    MetaEntry {
                        key: "PROVIDER".into(),
                        value: "Anthropic Messages API (direct HTTPS)".into(),
                        link: None,
                    },
                    MetaEntry {
                        key: "KEY STATUS".into(),
                        value: status_summary,
                        link: None,
                    },
                    MetaEntry {
                        key: "TOOL MODE".into(),
                        value: "Native defer_loading + tool_search_tool_regex (auto 4-tool fallback)".into(),
                        link: None,
                    },
                ]),
            ];
            if let Some(ref st) = store.agents.settings_status {
                let tone = if st.starts_with("Error") || st.contains("rejected") || st.contains("No Anthropic") {
                    Tone::Alert
                } else {
                    Tone::Neutral
                };
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(tone),
                    content: st.clone(),
                }]));
            }
            bricks.push(Brick::Form(vec![
                FormField::TextLine {
                    id: "api_key".into(),
                    label: "API KEY".into(),
                    value: api_key_input.clone(),
                    placeholder: if store.agents.api_key_configured {
                        "Enter new sk-ant-… key to replace stored key".into()
                    } else {
                        "sk-ant-api03-…".into()
                    },
                    secret: true,
                    read_only: false,
                    suggestions: Vec::new(),
                },
                FormField::Select {
                    id: "default_model".into(),
                    label: "DEFAULT MODEL".into(),
                    selected_value: default_model.clone(),
                    options: model_options,
                },
            ]));

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Agent Settings".into(),
                eyebrow: "AGENTS".into(),
                title: "Agent Settings".into(),
                about: "Configure Anthropic API key (macOS Keychain / Android Keystore) and default Claude 5.5 model".into(),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions: vec![
                    PanelAction::new("agent_settings.save_verify", "Save & Verify")
                        .shortcut("⌘⏎")
                        .tone(Tone::Strong)
                        .enabled(!*submitted),
                    PanelAction::new("agent_settings.save", "Save").enabled(!*submitted),
                    PanelAction::new("agent_settings.clear_key", "Clear Key")
                        .shortcut("⌘⌫")
                        .tone(Tone::Alert)
                        .enabled(store.agents.api_key_configured),
                ],
                sql_queries: Vec::new(),
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::AgentConversation {
            session_id,
            draft_input,
            model,
            pills,
            picker_open,
            picker_query,
            picker_selected,
            expanded_thinking,
            expanded_calls,
        } => {
            if !store.agents_live_mode && session_id != "new" && parse_chat_id(session_id).is_none()
            {
                let Some(s) = store.agent_sessions.iter().find(|s| s.id == *session_id) else {
                    return empty_panel_view(panel, "Session not found");
                };
                return PanelView {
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
                            .preview_shortcut("r")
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
                    custom_panel_generation: 0,
                };
            }

            let cid = parse_chat_id(session_id);
            let detail = cid.and_then(|id| {
                store
                    .agents
                    .chat_details
                    .iter()
                    .find(|d| d.summary.id == id)
            });

            let title = detail
                .map(|d| d.summary.title.clone())
                .or_else(|| {
                    cid.and_then(|id| store.agents.chats.iter().find(|c| c.id == id))
                        .map(|c| c.title.clone())
                })
                .unwrap_or_else(|| "New Chat".into());

            let active_model = detail
                .map(|d| d.summary.model.clone())
                .unwrap_or_else(|| model.clone());
            let active_status = detail
                .map(|d| d.active_status)
                .unwrap_or(AgentRunStatus::Done);
            let is_live = active_status.is_live();
            let waiting_approval = active_status == AgentRunStatus::WaitingApproval;
            let active_run_is_remote = detail.is_some_and(|d| d.active_run_is_remote);
            let active_origin_device_name = detail.and_then(|d| d.active_origin_device_name.clone());
            let sync_excluded = detail.is_some_and(|d| d.sync_excluded);

            let turns: Vec<ConversationTurnView> = detail
                .map(|d| {
                    d.turns
                        .iter()
                        .map(|t| {
                            let stop_reason_label = match t.stop_reason.as_deref() {
                                Some("max_tokens") => Some("cut short (max tokens)".into()),
                                Some("max_rounds") => Some("paused at 20 tool rounds".into()),
                                Some("refusal") => Some("filtered".into()),
                                _ => None,
                            };
                            let is_user = t.role == "user";
                            let rich_body = if !is_user && !t.text.trim().is_empty() {
                                Some(crate::markdown::parse_markdown_to_rich_doc(&t.text))
                            } else {
                                None
                            };
                            ConversationTurnView {
                                id: t.id.clone(),
                                is_user,
                                text: t.text.clone(),
                                rich_body,
                                contexts: t.contexts.clone(),
                                thinking: t.thinking.clone(),
                                thinking_expanded: expanded_thinking.contains(&t.id),
                                server_searches: t.server_searches.clone(),
                                calls: t
                                    .calls
                                    .iter()
                                    .map(|c| ToolCallCardView {
                                        call_id: c.id.clone(),
                                        run_id: c.run_id.clone(),
                                        action_name: c.action_name.clone(),
                                        summary_label: c.summary_label.clone(),
                                        input_fields: c.input_fields.clone(),
                                        input_json: c.input_json.clone(),
                                        output_preview: c.output_preview.clone(),
                                        gate: c.gate,
                                        status: c.status,
                                        writes: c.writes,
                                        expanded: expanded_calls.contains(&c.id)
                                            || c.status == AgentCallStatus::AwaitingApproval,
                                        allow_enabled: c.allow_enabled,
                                        remote_decision_note: c.remote_decision_note.clone(),
                                    })
                                    .collect(),
                                usage_label: t.usage_label.clone(),
                                stop_reason_label,
                                created_label: t.created_label.clone(),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut stats = vec![InlineStat {
                label: "model".into(),
                value: agent_model_label(&active_model),
                tone: Tone::Neutral,
            }];
            if let Some(badge) = active_status.badge_label() {
                let status_val = if is_live
                    && active_run_is_remote
                    && let Some(ref origin_name) = active_origin_device_name
                {
                    format!("{badge} on {origin_name}")
                } else {
                    badge.to_string()
                };
                stats.push(InlineStat {
                    label: "status".into(),
                    value: status_val,
                    tone: match active_status {
                        AgentRunStatus::Failed => Tone::Alert,
                        AgentRunStatus::WaitingApproval => Tone::Strong,
                        _ => Tone::Signal,
                    },
                });
            }
            if sync_excluded {
                stats.push(InlineStat {
                    label: "sync".into(),
                    value: "Local only".into(),
                    tone: Tone::Neutral,
                });
            }

            let model_options: Vec<SelectOption> = AGENT_MODELS
                .iter()
                .map(|m| SelectOption {
                    value: m.id.to_string(),
                    label: m.label.to_string(),
                    detail: Some(format!("effort: {}", m.effort)),
                })
                .collect();

            let stream_tail = detail.and_then(|d| d.stream_tail.clone());
            let stream_rich_body = stream_tail
                .as_ref()
                .filter(|st| !st.text.trim().is_empty())
                .map(|st| crate::markdown::parse_markdown_to_rich_doc(&st.text));

            let conversation = ConversationView {
                chat_id: cid.map(str::to_string),
                turns,
                stream_tail,
                stream_rich_body,
                error_banner: detail.and_then(|d| {
                    (d.active_status == AgentRunStatus::Failed)
                        .then(|| d.active_error.clone())
                        .flatten()
                }),
                api_key_missing: !store.agents.api_key_configured,
                empty_hint: "Ask about your emails, query superapp.db, open panels, or paste panel context (⌘I → ⌘V).".into(),
                active_run_is_remote,
                active_origin_device_name,
                sync_excluded,
            };

            let composer = ComposerView {
                text: draft_input.current().clone(),
                placeholder: "Ask Claude… (Enter to send · ⇧Enter newline · ⌘V pastes panel context)".into(),
                pills: pills.clone(),
                model_id: active_model.clone(),
                model_label: agent_model_label(&active_model),
                model_options,
                model_locked: is_live,
                picker_open: *picker_open,
                picker_query: picker_query.clone(),
                picker_selected: *picker_selected,
                picker_options: Vec::new(), // populated by `ShellState::panel_view` with live open panels across all Loci!
                busy: is_live,
            };

            let mut actions = Vec::new();
            if waiting_approval {
                actions.push(
                    PanelAction::new("agent.approve_pending", "Allow")
                        .tone(Tone::Strong)
                        .enabled(!active_run_is_remote),
                );
                actions.push(
                    PanelAction::new("agent.refuse_pending", "Refuse")
                        .shortcut("⌘⌫")
                        .tone(Tone::Alert),
                );
                if active_run_is_remote {
                    actions.push(PanelAction::new("agent.continue_here", "Continue Here"));
                }
            } else if is_live {
                actions.push(
                    PanelAction::new("agent.stop", "Stop")
                        .shortcut("⌘.")
                        .tone(Tone::Alert),
                );
                if active_run_is_remote {
                    actions.push(PanelAction::new("agent.continue_here", "Continue Here"));
                }
            } else {
                actions.push(
                    PanelAction::new("agent.send", "Send")
                        .shortcut("⌘⏎")
                        .tone(Tone::Strong)
                        .enabled(!draft_input.current().trim().is_empty()),
                );
                if matches!(active_status, AgentRunStatus::Failed | AgentRunStatus::Stopped) {
                    actions.push(PanelAction::new("agent.retry", "Retry").shortcut("r"));
                }
                if matches!(
                    detail.and_then(|d| d.active_stop_reason.as_deref()),
                    Some("max_tokens" | "max_rounds")
                ) {
                    actions.push(PanelAction::new("agent.continue", "Continue"));
                }
            }
            if sync_excluded {
                actions.push(PanelAction::new("agent.share_to_sync", "Share to Sync"));
            }
            actions.push(PanelAction::new("agent.add_context", "Add Context").shortcut("⌘P"));
            actions.push(PanelAction::new("agent.settings", "Settings"));

            let sql_queries = cid
                .map(|id| {
                    vec![SqlQuery {
                        name: "load_chat_turns".into(),
                        sql: format!(
                            "SELECT seq, role, text_preview, created_ms FROM agent_turns WHERE chat_id = '{}' ORDER BY seq ASC;",
                            sql_escape(id)
                        ),
                        rows_returned: conversation.turns.len(),
                    }]
                })
                .unwrap_or_default();

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Agent Chat".into(),
                eyebrow: "AGENT".into(),
                title,
                about: format!("Anthropic {} agent conversation", agent_model_label(&active_model)),
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: Some("AGENT".into()),
                        title: panel_title(&panel.state, store),
                        stats,
                    },
                    Brick::Conversation(conversation),
                    Brick::Composer(composer),
                ]),
                actions,
                sql_queries,
                supports_local_undo: true,
                is_editable: true,
                custom_panel_generation: 0,
            }
        }
        _ => empty_panel_view(panel, "Agents panel"),
    }
}
